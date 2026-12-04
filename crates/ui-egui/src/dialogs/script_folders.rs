//! The Scriptographer panel's script folders, as the original Scriptographer's repositories were:
//! Script Folders lists them in the panel's order, each with whether the panel shows it, its name,
//! its folder (Choose… picks another), and buttons to move it up or down or remove it; Add Folder…
//! adds one. The Examples, the app's own, can only be hidden and moved. New Folder asks for the
//! name of a folder to make in one.
//!
//! Fields of Script Folders: `folders` (`ScriptFolder`s). Of New Folder: `name`.

use craft::behavior::IconId;
use craft::host::PickRequest;
use craft::ui::buttons::{Button, IconButton};
use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _, Sizing, clicked};
use craft::ui::dialog::{Dialog, DialogId, DialogResult, DialogStack, StackDialog, dialog_id};
use craft::ui::display::{Elide, Shade, Text};
use craft::ui::layout_components::{Row, Stack};
use craft::ui::patterns::form_dialogs::{HostedParamDialog, Param, ParamDialog, ParamKind, ParamResult};
use craft::ui::sections::{DialogRole, FooterButton};
use craft::ui::text::TextField;
use egui::Ui;
use serde_json::{Map, Value, json};

use super::{form, host};
use crate::VectorcraftApp;
use crate::file_asks::{self, Owner};
use crate::state::ScriptFolder;

pub const KIND: &str = "scriptographerFolders";
pub const NEW_FOLDER: &str = "scriptographerNewFolder";

/// How many characters wide a folder's name field is.
const NAME_CHARS: u16 = 14;

/// Script Folders. Its body has no app, so it keeps the folder it asks the app to pick for [`pump`].
pub(crate) struct ScriptFolders {
    folders: Vec<ScriptFolder>,
    /// A folder to pick: for the row at this index, or a new one.
    pick: Option<Option<usize>>,
}

/// What a row's buttons do.
enum Action {
    Show(usize),
    Name(usize, String),
    Choose(usize),
    /// Swap the rows at this index and the next.
    Swap(usize),
    Remove(usize),
    Add,
}

impl ScriptFolders {
    /// The folders OK keeps: those with a folder.
    fn kept(&self) -> Vec<ScriptFolder> {
        self.folders.iter().filter(|f| !f.path.is_empty()).cloned().collect()
    }
}

impl StackDialog for ScriptFolders {
    type Result = Vec<ScriptFolder>;

    fn id(&self) -> DialogId {
        dialog_id(KIND)
    }

    fn key(&self) -> Option<&str> {
        Some(KIND)
    }

    fn show(&mut self, ui: &mut Ui, _: &DialogStack) -> Option<DialogResult<Vec<ScriptFolder>>> {
        let buttons = [FooterButton::new(tl!("Cancel"), DialogRole::Cancel), FooterButton::new(tl!("OK"), DialogRole::Accept)];
        let folders = &self.folders;
        let shown = Dialog::new(tl!("Script Folders")).buttons(buttons).show(ui, |ui, _| {
            let mut action = None;
            Stack::new().show(ui, |ui, _| {
                for (i, folder) in folders.iter().enumerate() {
                    Row::new().fill_width().id_salt(("script-folder", i)).show(ui, |ui, _| {
                        let (icon, label) = if folder.visible { ("eye", tl!("Hide")) } else { ("eye-off", tl!("Show")) };
                        if IconButton::new(IconId::new(icon)).label(label).tooltip(label).show(ui).clicked() {
                            action = Some(Action::Show(i));
                        }
                        // The Examples' name can't change; shown as a field, so the rows line up.
                        let name =
                            TextField::new(tl!("Name"), Bind::given(folder.name.clone())).width_chars(NAME_CHARS).enabled(!folder.sealed).show(ui);
                        if let Some(name) = name.events.committed() {
                            action = Some(Action::Name(i, name.clone()));
                        }
                        // The path takes the room the row leaves, so the buttons line up at its end; a long one
                        // is cut in the middle, whole in its tooltip.
                        let path = Text::new(folder.path.clone()).shade(Shade::Muted).elide(Elide::Middle).tooltip(folder.path.clone());
                        path.sizing(Sizing::Fill).show(ui);
                        if clicked(&Button::new(tl!("Choose…")).enabled(!folder.sealed).show(ui)) {
                            action = Some(Action::Choose(i));
                        }
                        let up = IconButton::new(IconId::new("chevron-up")).label(tl!("Move Up")).tooltip(tl!("Move Up")).enabled(i > 0);
                        if up.show(ui).clicked() {
                            action = Some(Action::Swap(i - 1));
                        }
                        let down = IconButton::new(IconId::new("chevron-down"))
                            .label(tl!("Move Down"))
                            .tooltip(tl!("Move Down"))
                            .enabled(i + 1 < folders.len());
                        if down.show(ui).clicked() {
                            action = Some(Action::Swap(i));
                        }
                        if IconButton::new(IconId::new("trash-2"))
                            .label(tl!("Remove"))
                            .tooltip(tl!("Remove"))
                            .enabled(!folder.sealed)
                            .show(ui)
                            .clicked()
                        {
                            action = Some(Action::Remove(i));
                        }
                    });
                }
                if clicked(&Button::new(tl!("Add Folder…")).show(ui)) {
                    action = Some(Action::Add);
                }
            });
            action
        });
        match shown.inner.flatten() {
            Some(Action::Show(i)) => self.folders[i].visible = !self.folders[i].visible,
            Some(Action::Name(i, name)) => self.folders[i].name = name,
            Some(Action::Choose(i)) => self.pick = Some(Some(i)),
            Some(Action::Swap(i)) => self.folders.swap(i, i + 1),
            Some(Action::Remove(i)) => {
                self.folders.remove(i);
            }
            Some(Action::Add) => self.pick = Some(None),
            None => {}
        }
        shown.output.result(|| self.kept())
    }

    fn confirm(&mut self, _: &egui::Context) -> Option<Vec<ScriptFolder>> {
        Some(self.kept())
    }

    fn json_fields(&self) -> Option<Value> {
        Some(json!({ "folders": self.folders }))
    }

    fn set_json_field(&mut self, _: &egui::Context, field: &str, value: Value) -> Result<(), String> {
        match field {
            "folders" => {
                self.folders = serde_json::from_value(value).map_err(|e| e.to_string())?;
                Ok(())
            }
            field => Err(format!("no field {field}")),
        }
    }
}

/// `ui.scriptographerFolders`: opens Script Folders with the folders as they are.
pub(crate) fn open(app: &mut VectorcraftApp) -> Result<Value, String> {
    let host = app.dialogs().ok_or("no window to show the dialog in")?;
    let folders = app.ui.scriptographer_folders.clone();
    host.with(|h| h.open(ScriptFolders { folders, pick: None }));
    Ok(json!({ "dialog": KIND }))
}

/// Each frame: shows the folder picker Script Folders asks for, puts the folder picked in it, and
/// keeps the folders it answered OK with.
pub(crate) fn pump(app: &mut VectorcraftApp, _ctx: &egui::Context) {
    let Some(host) = app.dialogs() else {
        return;
    };
    if let Some(DialogResult::Ok(folders)) = host.with(|h| h.take::<ScriptFolders>()) {
        app.ui.scriptographer_folders = folders;
        app.prefs_changed = true;
        app.scripts.forget_tree();
    }
    let Some(row) = host.with(|h| h.get_mut::<ScriptFolders>().and_then(|d| d.pick.take())) else {
        return;
    };
    file_asks::ask(app, PickRequest::folder("scriptographerFolder"), Owner::Free, move |app, picked| {
        let Some(path) = picked.first_path() else {
            return Ok(Value::Null);
        };
        let Some(host) = app.dialogs() else {
            return Ok(Value::Null);
        };
        host.with(|h| {
            let Some(dialog) = h.get_mut::<ScriptFolders>() else { return };
            let path_text = path.to_string_lossy().into_owned();
            match row.and_then(|i| dialog.folders.get_mut(i)) {
                Some(folder) => folder.path = path_text,
                None => {
                    let name = path.file_name().map_or_else(|| path_text.clone(), |n| n.to_string_lossy().into_owned());
                    dialog.folders.push(ScriptFolder::new(name, path_text));
                }
            }
        });
        Ok(Value::Null)
    });
}

/// Opens New Folder for a folder in `folder`, suggesting `name`: OK makes it, and a name it can't
/// make keeps the dialog open with the reason.
pub(crate) fn new_folder(app: &mut VectorcraftApp, folder: &std::path::Path, name: &str) {
    let params = vec![Param::new("name", tl!("Name:"), ParamKind::text(name))];
    let fields = form::fields_of(&params, &Map::from_iter([("name".to_owned(), json!(name))]));
    let folder = folder.to_string_lossy().into_owned();
    let ok = move |app: &mut VectorcraftApp, result: &ParamResult| {
        let name = form::json_of(&params, &result.fields)["name"].as_str().unwrap_or_default().trim().to_owned();
        crate::scripts::new_folder(app, &json!({ "folder": folder, "name": name })).map(|_| ())
    };
    let shown = vec![Param::new("name", tl!("Name:"), ParamKind::text(name))];
    let opened = app.ui_ctx.clone().and_then(|ctx| {
        let dialog = HostedParamDialog::new(&ctx, NEW_FOLDER, fields, move |f| {
            ParamDialog::new(NEW_FOLDER, tl!("New Folder"), shown.clone()).values(Bind::bound(f))
        });
        host::open_held(app, dialog, ok)
    });
    if opened.is_none() {
        app.status(tl!("No window to show the dialog in.").to_string());
    }
}
