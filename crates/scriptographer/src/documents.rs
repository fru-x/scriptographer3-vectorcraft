//! The natives core's `src/documents.js` talks through: each project's document's name, file and
//! modified state, as the app last gave them, and the app's export formats. Opening, making,
//! saving, exporting, showing and closing documents are the app's to do: each queues an action
//! for it ([`Documents::take_actions`]) and returns a Promise, which its answer settles
//! ([`Documents::settle`]).

use std::sync::Arc;

use serde_json::{Value as Json, json};

use crate::binding::{bound_uid, project_host};
use crate::{Call, DocumentFile, Engine, Error, HostFunction, Value, handle, method, object, state, state_mut};

/// What a script asked the app to do with its documents, by the document's `uid`.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Opens the file, in front unless `activate` is false: its document's project.
    Open { path: String, activate: bool },
    /// A new document, of the app's default size without `size`: its project.
    Create { size: Option<(f64, f64)>, activate: bool },
    /// Saves the document, as `path`.
    Save { uid: u64, path: String },
    /// Writes a copy of the document in `format`, one of the export formats' ids.
    Export { uid: u64, path: String, format: String },
    /// Brings the document to the front.
    Show { uid: u64 },
    /// Closes the document without asking.
    Close { uid: u64 },
}

/// The formats `document.formats` lists as writable, as `Project.exportFormats` lists them:
/// `[{ format, extensions, name }]`.
pub fn export_formats(document_formats: &Json) -> Json {
    let formats = document_formats["formats"].as_array().into_iter().flatten();
    let writable = formats.filter(|format| format["write"].as_bool() == Some(true));
    Json::Array(writable.map(|format| json!({ "format": format["id"], "extensions": format["extensions"], "name": format["label"] })).collect())
}

/// The actions waiting for the app, by the ids its answers name, and the Promises they settle.
pub(crate) struct Queue<H> {
    next: u64,
    actions: Vec<(u64, Action)>,
    waiting: Vec<(u64, H, H)>,
    /// The app's export formats, `[{ format, extensions, name }]`.
    formats: Arc<Json>,
    /// The realm's `Promise` and `Error`.
    globals: Option<(H, H)>,
}

impl<H> Default for Queue<H> {
    fn default() -> Self {
        Self { next: 0, actions: Vec::new(), waiting: Vec::new(), formats: Arc::new(json!([])), globals: None }
    }
}

impl<H> Queue<H> {
    pub(crate) fn set_formats(&mut self, formats: Arc<Json>) {
        self.formats = formats;
    }

    pub(crate) fn take_actions(&mut self) -> Vec<(u64, Action)> {
        std::mem::take(&mut self.actions)
    }

    /// The resolve and reject functions of the action `id`'s Promise, which its answer settles.
    pub(crate) fn take_waiting(&mut self, id: u64) -> Option<(H, H)> {
        let at = self.waiting.iter().position(|(other, ..)| *other == id)?;
        let (_, resolve, reject) = self.waiting.remove(at);
        Some((resolve, reject))
    }

    pub(crate) fn error_class(&self) -> Option<&H> {
        self.globals.as_ref().map(|(_, error)| error)
    }
}

/// Keeps what the actions' Promises use of the realm.
pub(crate) fn install<E: Engine>(engine: &mut E) -> Result<(), Error> {
    let global = engine.global()?;
    engine.with_call(|call| {
        let globals = (object(call, &global, "Promise")?, object(call, &global, "Error")?);
        state_mut(&mut call.host()?.borrow_mut())?.documents.globals = Some(globals);
        Ok(())
    })
}

pub(crate) fn natives<E: Engine>(engine: &mut E) -> Result<Vec<(&'static str, E::Handle)>, Error> {
    let natives: [(&str, HostFunction<E::Handle>); 10] = [
        ("getName", get_name),
        ("getPath", get_path),
        ("isModified", is_modified),
        ("getExportFormats", get_export_formats),
        ("open", open),
        ("create", create),
        ("save", save),
        ("export", export),
        ("show", show),
        ("close", close),
    ];
    natives.into_iter().map(|(name, f)| Ok((name, engine.function(name, f)?))).collect()
}

/// `getName(project)`: the document's name, `null` for a project of the script's own.
fn get_name<H: Clone + 'static>(call: &mut dyn Call<H>, _this: &Value<H>, args: &[Value<H>]) -> Result<Value<H>, Error> {
    Ok(document_file(call, args)?.map_or(Value::Null, |file| Value::String(file.name)))
}

/// `getPath(project)`: the document's file, `null` while it was never saved.
fn get_path<H: Clone + 'static>(call: &mut dyn Call<H>, _this: &Value<H>, args: &[Value<H>]) -> Result<Value<H>, Error> {
    Ok(document_file(call, args)?.and_then(|file| file.path).map_or(Value::Null, Value::String))
}

/// `isModified(project)`: whether the document has unsaved changes.
fn is_modified<H: Clone + 'static>(call: &mut dyn Call<H>, _this: &Value<H>, args: &[Value<H>]) -> Result<Value<H>, Error> {
    Ok(Value::Bool(document_file(call, args)?.is_some_and(|file| file.modified)))
}

/// `getExportFormats()`: the app's export formats, as JSON.
fn get_export_formats<H: Clone + 'static>(call: &mut dyn Call<H>, _this: &Value<H>, _args: &[Value<H>]) -> Result<Value<H>, Error> {
    Ok(Value::String(state(&call.host()?.borrow())?.documents.formats.to_string()))
}

/// `open(path, activate)`.
fn open<H: Clone + 'static>(call: &mut dyn Call<H>, _this: &Value<H>, args: &[Value<H>]) -> Result<Value<H>, Error> {
    let path = string(args.first(), "a file")?;
    let activate = !matches!(args.get(1), Some(Value::Bool(false)));
    queue(call, Action::Open { path, activate })
}

/// `create(width, height, activate)`: no size, the app's default.
fn create<H: Clone + 'static>(call: &mut dyn Call<H>, _this: &Value<H>, args: &[Value<H>]) -> Result<Value<H>, Error> {
    let size = match (args.first(), args.get(1)) {
        (Some(Value::Number(width)), Some(Value::Number(height))) if width.is_finite() && height.is_finite() => Some((*width, *height)),
        _ => None,
    };
    let activate = !matches!(args.get(2), Some(Value::Bool(false)));
    queue(call, Action::Create { size, activate })
}

/// `save(project, path)`: as a VectorCraft document only; other formats are `export()`'s.
fn save<H: Clone + 'static>(call: &mut dyn Call<H>, _this: &Value<H>, args: &[Value<H>]) -> Result<Value<H>, Error> {
    let uid = document(call, args)?;
    let path = string(args.get(1), "a file")?;
    if !path.to_lowercase().ends_with(&format!(".{}", vectorcraft_format::EXTENSION)) {
        return Err(Error::Script(format!("Unable to save '{path}' as a VectorCraft document: export() writes other formats.")));
    }
    queue(call, Action::Save { uid, path })
}

/// `export(project, path, format)`.
fn export<H: Clone + 'static>(call: &mut dyn Call<H>, _this: &Value<H>, args: &[Value<H>]) -> Result<Value<H>, Error> {
    let uid = document(call, args)?;
    let path = string(args.get(1), "a file")?;
    let format = string(args.get(2), "a format")?;
    queue(call, Action::Export { uid, path, format })
}

/// `show(project)`.
fn show<H: Clone + 'static>(call: &mut dyn Call<H>, _this: &Value<H>, args: &[Value<H>]) -> Result<Value<H>, Error> {
    let uid = document(call, args)?;
    queue(call, Action::Show { uid })
}

/// `close(project)`: core asks about unsaved changes first.
fn close<H: Clone + 'static>(call: &mut dyn Call<H>, _this: &Value<H>, args: &[Value<H>]) -> Result<Value<H>, Error> {
    let uid = document(call, args)?;
    queue(call, Action::Close { uid })
}

/// Queues `action` for the app: a Promise its answer settles. Only the desktop app does them yet.
fn queue<H: Clone + 'static>(call: &mut dyn Call<H>, action: Action) -> Result<Value<H>, Error> {
    if cfg!(target_arch = "wasm32") {
        return Err(Error::Script("Opening, making, saving, exporting, showing and closing documents need the desktop app for now.".into()));
    }
    let promise = {
        let host = call.host()?;
        let host = host.borrow();
        state(&host)?.documents.globals.as_ref().map(|(promise, _)| promise.clone())
    };
    let promise = promise.ok_or_else(|| Error::Script("documents are not set up".into()))?;
    let resolvers = handle(method(call, &promise, "withResolvers", &[])?, "Promise.withResolvers()")?;
    let resolve = handle(call.get(&resolvers, "resolve")?, "resolve")?;
    let reject = handle(call.get(&resolvers, "reject")?, "reject")?;
    let host = call.host()?;
    let mut host = host.borrow_mut();
    let queue = &mut state_mut(&mut host)?.documents;
    let id = queue.next;
    queue.next += 1;
    queue.actions.push((id, action));
    queue.waiting.push((id, resolve, reject));
    drop(host);
    call.get(&resolvers, "promise")
}

fn string<H>(value: Option<&Value<H>>, what: &str) -> Result<String, Error> {
    match value {
        Some(Value::String(s)) if !s.is_empty() => Ok(s.clone()),
        _ => Err(Error::Script(format!("Missing {what}."))),
    }
}

/// The `uid` of the document whose project is the first argument.
fn document<H: Clone + 'static>(call: &mut dyn Call<H>, args: &[Value<H>]) -> Result<u64, Error> {
    let host = project_host(call, args.first().unwrap_or(&Value::Undefined))?;
    bound_uid(call, &host)
}

/// The file of the document whose project is the first argument, as the app last gave it; `None`
/// for a project of the script's own, which has no host.
fn document_file<H: Clone + 'static>(call: &mut dyn Call<H>, args: &[Value<H>]) -> Result<Option<DocumentFile>, Error> {
    let host = project_host(call, args.first().unwrap_or(&Value::Undefined))?;
    if !matches!(host, Value::Js(_)) {
        return Ok(None);
    }
    let uid = bound_uid(call, &host)?;
    Ok(state(&call.host()?.borrow())?.binding.file(uid).cloned())
}
