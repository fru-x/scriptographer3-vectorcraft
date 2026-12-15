//! The document binding: each open document is a project of the scope, which reads it through
//! Paper.js's host interface, loading only what scripts touch, and whose changes go back as one
//! `document.patch` of that document. The active document's project is the scope's.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde_json::{Map, Value as Json, json};
use vectorcraft_doc::{AnchorRef, Artboard, Document, Node, NodeId, NodeKind, Selection};

use crate::documents::Action;
use crate::effects;
use crate::host::{Columns, TYPE_NAMES, definition_json, definition_keys, flags, item_json};
use crate::text;
use crate::writeback::{self, Change};
use crate::{Call, Engine, Error, HostFunction, Runtime, Scope, State, Value, handle, method, object, state, state_mut};

/// The documents a runtime's projects read from, the active one's `uid`, and, once the first
/// document is bound, the host functions every project's host shares and the size of the views.
pub(crate) struct Binding<H> {
    documents: Vec<Bound<H>>,
    active: Option<u64>,
    functions: Option<H>,
    size: Option<H>,
}

/// A document and the project that reads from it: its `uid` (`DocState::uid` in the app), and its
/// file, once the app gave it ([`Documents::set_documents`]).
pub(crate) struct Bound<H> {
    uid: u64,
    pub(crate) project: H,
    pub doc: Arc<Document>,
    selection: Selection,
    file: Option<DocumentFile>,
    /// The id of `project.activeArtboard`, and whether the script chose it.
    artboard: (Option<u32>, bool),
    /// The artboards as the script changed them, and as its last patch wrote them, until it's
    /// applied.
    artboards: Option<Vec<Artboard>>,
    written: Option<Vec<Artboard>>,
    /// The ids `document.patch` gave the artboards a script added, by the id the script's
    /// `Artboard` objects were made with: the user (or their undo history) already had that id
    /// when the patch went in, so the patch gave the artboard another, and a held object goes
    /// on naming it by its own ([`Bound::alias`]).
    remapped: BTreeMap<u32, u32>,
}

impl<H> Bound<H> {
    /// `project.artboards`, as the script changed them.
    fn artboards(&self) -> &[Artboard] {
        self.artboards.as_deref().unwrap_or(&self.doc.artboards)
    }

    fn artboards_mut(&mut self) -> &mut Vec<Artboard> {
        self.artboards.get_or_insert_with(|| self.doc.artboards.clone())
    }

    /// The patch's `artboards`, for what the script changed since the last patch.
    fn artboard_changes(&self) -> Vec<Json> {
        let written = self.written.as_deref().unwrap_or(&self.doc.artboards);
        self.artboards.as_deref().map(|changed| artboard_changes(written, changed)).unwrap_or_default()
    }

    /// The artboard `id`'s index.
    fn artboard_index(&self, id: u32) -> Result<usize, Error> {
        self.artboards().iter().position(|a| a.id == id).ok_or_else(|| Error::Script(format!("no artboard {id}")))
    }

    /// The id of `project.activeArtboard`: the first artboard once the active one is gone.
    fn active_artboard(&self) -> Option<u32> {
        let artboards = self.artboards();
        let id = self.artboard.0.filter(|id| artboards.iter().any(|a| a.id == *id));
        id.or(artboards.first().map(|a| a.id))
    }

    /// The other id of artboard `id`, where a patch renamed a script's artboard and another
    /// artboard has the id it was made with: the two trade names, so this goes both ways —
    /// from the document's id to the script's, as `get` and `getActive` give them, and back,
    /// as `set`, `remove` and `setActive` receive them from the script's objects. An id no
    /// patch renamed is its own. The pairs never share an id: a made id is above every id
    /// given out before it, and the assigned one above every id then in the document.
    fn alias(&self, id: u32) -> u32 {
        if let Some(&assigned) = self.remapped.get(&id) {
            return assigned;
        }
        self.remapped.iter().find(|&(_, &assigned)| assigned == id).map(|(&made, _)| made).unwrap_or(id)
    }
}

/// An open document of the app, as it sends them with each run ([`Documents::set_documents`]).
pub struct OpenDocument {
    pub uid: u64,
    pub doc: Arc<Document>,
    pub selection: Selection,
    pub file: DocumentFile,
}

/// What scripts read of a document's file: `project.name`, `project.file` (its path, once saved)
/// and `project.modified`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DocumentFile {
    pub name: String,
    pub path: Option<String>,
    pub modified: bool,
}

impl<H> Default for Binding<H> {
    fn default() -> Self {
        Self { documents: Vec::new(), active: None, functions: None, size: None }
    }
}

impl<H> Binding<H> {
    /// The active document's binding.
    pub(crate) fn active(&self) -> Option<&Bound<H>> {
        self.active.and_then(|uid| self.get(uid))
    }

    /// The file of the document `uid`, as the app last gave it.
    pub(crate) fn file(&self, uid: u64) -> Option<&DocumentFile> {
        self.get(uid).and_then(|bound| bound.file.as_ref())
    }

    fn get(&self, uid: u64) -> Option<&Bound<H>> {
        self.documents.iter().find(|b| b.uid == uid)
    }

    fn get_mut(&mut self, uid: u64) -> Option<&mut Bound<H>> {
        self.documents.iter_mut().find(|b| b.uid == uid)
    }
}

/// The changes a script made to the document `uid`, as `document.patch` params of `base`, the
/// document its project read, the new items waiting for the ids that patch gives them, and the
/// keys of the new definitions.
pub struct Patch<H> {
    pub uid: u64,
    pub base: Arc<Document>,
    pub params: Json,
    inserted: Vec<H>,
    created: Vec<String>,
}

/// What a project has selected, as the app keeps a selection: the objects, and of the paths with
/// selected segments, their anchors (a path selected whole has none).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Selected {
    pub objects: BTreeSet<NodeId>,
    pub anchors: BTreeMap<NodeId, BTreeSet<AnchorRef>>,
}

/// A runtime's projects over VectorCraft's documents.
pub trait Documents<E: Engine> {
    /// A runtime whose projects can read VectorCraft's documents, and whose scripts' effects are
    /// VectorCraft's ([`crate::Effects`]).
    fn with_documents() -> Result<Self, Error>
    where
        Self: Sized;

    /// Makes the document `uid`, as `doc` and `selection`, the active one: its project becomes
    /// the scope's, made the first time the document is bound, and catches up with it otherwise.
    fn bind(&mut self, scope: &Scope<E::Handle>, uid: u64, doc: Arc<Document>, selection: Selection) -> Result<(), Error>;

    /// Catches up with the app's open `documents`, in the order it opened them: each has its
    /// project in `paper.projects`, made the first time, and its file as `project.name`,
    /// `project.file` and `project.modified`. Which one is active, [`Documents::bind`] says.
    fn set_documents(&mut self, scope: &Scope<E::Handle>, documents: Vec<OpenDocument>) -> Result<(), Error>;

    /// Lets go of the document `uid`, which closed: its project is removed, and its items with it.
    fn unbind(&mut self, uid: u64) -> Result<(), Error>;

    /// Gives the scripts the app's export formats, `[{ format, extensions, name }]`, which
    /// `Project.exportFormats` lists.
    fn set_export_formats(&mut self, formats: Arc<Json>) -> Result<(), Error>;

    /// What the scripts asked the app to do with its documents since the last call, by the ids
    /// its answers name ([`Documents::settle`]).
    fn take_actions(&mut self) -> Result<Vec<(u64, Action)>, Error>;

    /// Settles the Promise of the action `id` with the app's answer: the project of the document
    /// it opened or made (`Some(uid)`, which [`Documents::set_documents`] gave first), nothing, or
    /// the app's error.
    fn settle(&mut self, id: u64, answer: Result<Option<u64>, String>) -> Result<(), Error>;

    /// What's selected in `scope`'s project, as the script left it.
    fn selected(&mut self, scope: &Scope<E::Handle>) -> Result<Selected, Error>;

    /// Takes the changes the projects logged since the last call, as a patch of each document
    /// that changed, the active one's first.
    fn take_patches(&mut self) -> Result<Vec<Patch<E::Handle>>, Error>;

    /// Whether a project changed since its changes were last taken ([`Documents::take_patches`]):
    /// on the web, a script's Promise continuations run after the call into it has returned.
    #[cfg(target_arch = "wasm32")]
    fn has_changes(&mut self) -> Result<bool, Error>;

    /// Gives the new items of an applied patch the ids `document.patch` returned, so later changes
    /// to them replace them instead of adding them again, and makes the patched document the one
    /// the project reads: what the script changed itself is never reloaded.
    ///
    /// The objects the patch left out (`skipped`: a drag in progress changed them, and wins) load
    /// again from the document, so the script goes on from what the drag made of them. When the
    /// document changed in other ways too since the project last caught up with it (`behind`: the
    /// patch was applied later), everything that changed loads again, and so do the new
    /// definitions, which a failed patch didn't make.
    fn apply_ids(&mut self, patch: Patch<E::Handle>, result: &Json, doc: Arc<Document>, selection: Selection, behind: bool) -> Result<(), Error>;

    /// Makes artboard `index` of the active document its project's `activeArtboard`.
    fn set_artboard(&mut self, index: usize);

    /// The artboard the script made the active document's `activeArtboard` since the app last set
    /// it ([`Documents::set_artboard`]), by its id: the app's to make active.
    fn chosen_artboard(&self) -> Option<u32>;

    /// Gives `scope`'s project the document window's view, `view` (its size, and its transform
    /// from the document, as `view.matrix`), and the document's current layer, `layer`, as its
    /// `activeLayer`, so a script sees what the window shows and adds to that layer.
    fn set_window(&mut self, scope: &Scope<E::Handle>, view: Option<&crate::overlay::View>, layer: Option<NodeId>) -> Result<(), Error>;

    /// What the script changed of what [`Documents::set_window`] gave `scope`'s project: the view's
    /// transform, when it differs from `view`'s, and its active layer, when it isn't `layer`.
    fn window_changes(
        &mut self,
        scope: &Scope<E::Handle>,
        view: Option<&crate::overlay::View>,
        layer: Option<NodeId>,
    ) -> Result<(Option<[f64; 6]>, Option<NodeId>), Error>;

    /// The active document, as it was when its project last caught up with it.
    fn document(&self) -> Option<Arc<Document>>;

    /// The active document's project, whose draw handlers draw the overlay
    /// ([`Runtime::draw_overlay`]).
    fn active_project(&self) -> Option<E::Handle>;
}

impl<E: Engine> Documents<E> for Runtime<E> {
    fn with_documents() -> Result<Self, Error> {
        let mut runtime = Self::new()?;
        let natives = crate::script_effects::natives(runtime.engine())?;
        runtime.add_natives("effects", natives)?;
        let natives = crate::documents::natives(runtime.engine())?;
        runtime.add_natives("documents", natives)?;
        let natives = artboard_natives(runtime.engine())?;
        runtime.add_natives("artboards", natives)?;
        let paper = runtime.paper().clone();
        runtime.engine().with_call(|call| {
            crate::call_bundle(call, "setupDocuments", &[Value::Js(paper.clone())])?;
            crate::call_bundle(call, "setupArtboards", &[Value::Js(paper)]).map(|_| ())
        })?;
        runtime.host().borrow_mut().set_bridge(State::<E::Handle>::default());
        crate::documents::install(runtime.engine())?;
        // Canvases find the installed fonts themselves; the others the app's text has loaded
        // (bundled, craft-fonts' and those added, which have no file) they get from it, sharing
        // their bytes.
        let mut files = Vec::new();
        for face in vectorcraft_text::FontDb::global().loaded_faces().into_iter().filter(|face| face.path().is_none()) {
            if !files.iter().any(|file: &FaceFile| std::ptr::eq(file.as_ref(), face.file_data())) {
                files.push(FaceFile(face));
            }
        }
        for file in files {
            runtime.add_font(Arc::new(file));
        }
        // Text in no family it finds is in the app's default one, as the document's is.
        runtime.set_fallback_family(&vectorcraft_doc::CharStyle::default().font_family);
        Ok(runtime)
    }

    fn bind(&mut self, scope: &Scope<E::Handle>, uid: u64, doc: Arc<Document>, selection: Selection) -> Result<(), Error> {
        let project = state(&self.host().borrow())?.binding.get(uid).map(|b| b.project.clone());
        let project = match project {
            Some(project) => {
                update(self, uid, doc, selection)?;
                project
            }
            None => add_project(self, scope, uid, doc, selection)?,
        };
        state_mut(&mut self.host().borrow_mut())?.binding.active = Some(uid);
        // Activating emits the projects' `deactivate` and `activate`, so only on a switch:
        self.engine().with_call(|call| {
            if !matches!(method(call, &project, "isActive", &[])?, Value::Bool(true)) {
                method(call, &project, "activate", &[])?;
            }
            Ok(())
        })
    }

    fn set_documents(&mut self, scope: &Scope<E::Handle>, documents: Vec<OpenDocument>) -> Result<(), Error> {
        for OpenDocument { uid, doc, selection, file } in documents {
            if state(&self.host().borrow())?.binding.get(uid).is_some() {
                update(self, uid, doc, selection)?;
            } else {
                add_project(self, scope, uid, doc, selection)?;
            }
            if let Some(bound) = state_mut(&mut self.host().borrow_mut())?.binding.get_mut(uid) {
                bound.file = Some(file);
            }
        }
        Ok(())
    }

    fn unbind(&mut self, uid: u64) -> Result<(), Error> {
        let bound = {
            let mut host = self.host().borrow_mut();
            let binding = &mut state_mut(&mut host)?.binding;
            if binding.active == Some(uid) {
                binding.active = None;
            }
            let at = binding.documents.iter().position(|b| b.uid == uid);
            at.map(|at| binding.documents.remove(at))
        };
        match bound {
            Some(bound) => self.engine().with_call(|call| method(call, &bound.project, "remove", &[]).map(|_| ())),
            None => Ok(()),
        }
    }

    fn set_export_formats(&mut self, formats: Arc<Json>) -> Result<(), Error> {
        state_mut(&mut self.host().borrow_mut())?.documents.set_formats(formats);
        Ok(())
    }

    fn take_actions(&mut self) -> Result<Vec<(u64, Action)>, Error> {
        Ok(state_mut(&mut self.host().borrow_mut())?.documents.take_actions())
    }

    fn settle(&mut self, id: u64, answer: Result<Option<u64>, String>) -> Result<(), Error> {
        let (waiting, error, answer) = {
            let mut host = self.host().borrow_mut();
            let state = state_mut(&mut host)?;
            let project = |uid| state.binding.get(uid).map(|bound| bound.project.clone()).ok_or_else(|| "The document closed.".to_string());
            let answer = answer.and_then(|uid| uid.map(project).transpose());
            (state.documents.take_waiting(id), state.documents.error_class().cloned(), answer)
        };
        // A script that reloaded since waits for none of its earlier actions.
        let Some((resolve, reject)) = waiting else {
            return Ok(());
        };
        self.engine().with_call(|call| {
            let (settle, value) = match answer {
                Ok(project) => (resolve, project.map_or(Value::Undefined, Value::Js)),
                Err(message) => {
                    let error = error.ok_or_else(crate::no_state)?;
                    (reject, Value::Js(handle(call.construct(&error, &[Value::String(message)])?, "Error")?))
                }
            };
            call.call(&settle, &Value::Undefined, &[value]).map(|_| ())
        })
    }

    fn selected(&mut self, scope: &Scope<E::Handle>) -> Result<Selected, Error> {
        self.engine().with_call(|call| {
            let project = object(call, scope.handle(), "project")?;
            let json = crate::call_bundle(call, "getSelection", &[Value::Js(project)])?;
            let parse = |e: serde_json::Error| Error::Script(format!("reading the selection: {e}"));
            let mut read: Json = serde_json::from_str(&call.to_string(&json)?).map_err(parse)?;
            let keys: Vec<f64> = serde_json::from_value(read["keys"].take()).map_err(parse)?;
            let segments: Vec<(f64, Vec<AnchorRef>)> = serde_json::from_value(read["segments"].take()).map_err(parse)?;
            let anchors: BTreeMap<NodeId, BTreeSet<AnchorRef>> =
                segments.into_iter().map(|(key, segments)| (NodeId(key as u64), segments.into_iter().collect())).collect();
            // A compound path whose own paths have selected segments is selected:
            let objects = keys.into_iter().map(|key| NodeId(key as u64)).chain(anchors.keys().copied()).collect();
            Ok(Selected { objects, anchors })
        })
    }

    fn take_patches(&mut self) -> Result<Vec<Patch<E::Handle>>, Error> {
        let mut documents = {
            let mut host = self.host().borrow_mut();
            let documents = state_mut(&mut host)?.binding.documents.iter_mut().map(|b| {
                let artboards = b.artboard_changes();
                if !artboards.is_empty() {
                    b.written = b.artboards.clone();
                } else if b.written.is_none() {
                    // Unchanged, the document's own are read again, as the app changes them:
                    b.artboards = None;
                }
                (b.uid, b.project.clone(), b.doc.clone(), artboards)
            });
            documents.collect::<Vec<_>>()
        };
        let active = state(&self.host().borrow())?.binding.active;
        documents.sort_by_key(|(uid, ..)| Some(*uid) != active);
        // Not borrowed while the write-back calls into the script, which may need the host.
        self.engine().with_call(|call| {
            let mut patches = Vec::new();
            for (uid, project, doc, artboards) in documents {
                let changes = handle(method(call, &project, "takeChanges", &[])?, "takeChanges()")?;
                let count = number(call.get(&changes, "length")?);
                // Not sized by `count`, which the script may have made up.
                let (mut list, mut definitions) = (Vec::new(), Vec::new());
                for i in 0..count as usize {
                    let entry = object(call, &changes, &i.to_string())?;
                    match call.get(&entry, "item")? {
                        Value::Js(item) => {
                            let flags = number(call.get(&entry, "flags")?) as u32;
                            let reordered = matches!(call.get(&entry, "reordered")?, Value::Bool(true));
                            list.push(Change::read(call, item, flags, reordered)?);
                        }
                        _ => definitions.push(object(call, &entry, "definition")?),
                    }
                }
                patches.extend(writeback::patch(call, uid, &doc, list, &definitions, artboards)?);
            }
            Ok(patches)
        })
    }

    #[cfg(target_arch = "wasm32")]
    fn has_changes(&mut self) -> Result<bool, Error> {
        let projects: Vec<E::Handle> = {
            let host = self.host().borrow();
            let documents = &state(&host)?.binding.documents;
            if documents.iter().any(|b| !b.artboard_changes().is_empty()) {
                return Ok(true);
            }
            documents.iter().map(|b| b.project.clone()).collect()
        };
        self.engine().with_call(|call| {
            for project in &projects {
                if crate::truthy(&method(call, project, "hasChanges", &[])?) {
                    return Ok(true);
                }
            }
            Ok(false)
        })
    }

    fn apply_ids(&mut self, patch: Patch<E::Handle>, result: &Json, doc: Arc<Document>, selection: Selection, behind: bool) -> Result<(), Error> {
        let mut reload = Columns::default();
        let mut host = self.host().borrow_mut();
        let state = state_mut(&mut host)?;
        // A document that closed meanwhile takes nothing:
        let Some(bound) = state.binding.get_mut(patch.uid) else {
            return Ok(());
        };
        if behind {
            reload = Columns::of_changes(&bound.doc, &bound.selection, &doc, &selection);
            for key in &patch.created {
                if !reload.definitions.contains(key) {
                    reload.definitions.push(key.clone());
                }
            }
        } else {
            let symbols = doc.symbol_boxes();
            for id in result["skipped"].as_array().into_iter().flatten().filter_map(Json::as_u64) {
                if let Some(node) = doc.node(NodeId(id)) {
                    reload.push(node, &selection, &symbols);
                    let changed = if node.children().is_some() { flags::CHILDREN_CHANGED } else { flags::CONTENT_CHANGED };
                    if let Some(last) = reload.flags.last_mut() {
                        *last |= changed;
                    }
                }
            }
        }
        (bound.doc, bound.selection) = (doc, selection);
        // The document has the artboards the patch wrote, and those changed since are still to go:
        let written = bound.written.take();
        if bound.artboards.as_deref() == written.as_deref() {
            bound.artboards = None;
        }
        // The artboards the patch added as new, by the ids the script made them with, in the
        // order it wrote them: where the document already had that id, the patch gave another
        // instead, and what still names the made one follows to the assigned id. `result`
        // names the assigned ids in that order ([`Bound::alias`], [`Bound::remapped`]).
        if let Some(written) = written.as_deref() {
            let based: BTreeSet<u32> = patch.base.artboards.iter().map(|a| a.id).collect();
            let made = written.iter().filter(|a| !based.contains(&a.id));
            for (artboard, assigned) in made.zip(result["artboards"].as_array().into_iter().flatten()) {
                let Some(assigned) = assigned.as_u64().and_then(|id| u32::try_from(id).ok()) else {
                    continue;
                };
                if assigned == artboard.id {
                    continue;
                }
                bound.remapped.insert(artboard.id, assigned);
                if let Some(artboards) = &mut bound.artboards {
                    for changed in artboards.iter_mut().filter(|a| a.id == artboard.id) {
                        changed.id = assigned;
                    }
                }
                if bound.artboard.0 == Some(artboard.id) {
                    bound.artboard.0 = Some(assigned);
                }
            }
        }
        let project = bound.project.clone();
        // What the effects drew of objects the patch left out isn't in the document: they draw again.
        if result["skipped"].as_array().is_some_and(|skipped| !skipped.is_empty()) {
            state.script_effects.drawn = None;
        }
        drop(host);
        let ids = result["ids"].as_array().cloned().unwrap_or_default();
        self.engine().with_call(|call| {
            for (item, id) in patch.inserted.iter().zip(ids) {
                if let Some(id) = id.as_f64() {
                    call.set(item, "key", &Value::Number(id))?;
                }
            }
            if !reload.is_empty() {
                let columns = columns_object(call, &reload)?;
                method(call, &project, "invalidate", &[Value::Js(columns)])?;
            }
            Ok(())
        })
    }

    fn set_artboard(&mut self, index: usize) {
        let mut host = self.host().borrow_mut();
        let Ok(state) = state_mut(&mut host) else {
            return;
        };
        let binding = &mut state.binding;
        if let Some(bound) = binding.active.and_then(|uid| binding.get_mut(uid)) {
            bound.artboard = (bound.doc.artboards.get(index).map(|a| a.id), false);
        }
    }

    fn chosen_artboard(&self) -> Option<u32> {
        let host = self.host().borrow();
        let bound = state(&host).ok()?.binding.active()?;
        bound.artboard.1.then(|| bound.active_artboard()).flatten()
    }

    fn set_window(&mut self, scope: &Scope<E::Handle>, view: Option<&crate::overlay::View>, layer: Option<NodeId>) -> Result<(), Error> {
        let paper = self.paper().clone();
        self.engine().with_call(|call| {
            let project = object(call, scope.handle(), "project")?;
            if let Some(view) = view {
                let target = object(call, &project, "view")?;
                let size = object(call, &paper, "Size")?;
                let size = call.construct(&size, &[Value::Number(view.width), Value::Number(view.height)])?;
                call.set(&target, "viewSize", &size)?;
                let matrix = object(call, &paper, "Matrix")?;
                let matrix = call.construct(&matrix, &view.matrix.map(Value::Number))?;
                call.set(&target, "matrix", &matrix)?;
            }
            if let Some(layer) = layer.and_then(|layer| layer_of(call, &project, layer).transpose()) {
                method(call, &layer?, "activate", &[])?;
            }
            Ok(())
        })
    }

    fn window_changes(
        &mut self,
        scope: &Scope<E::Handle>,
        view: Option<&crate::overlay::View>,
        layer: Option<NodeId>,
    ) -> Result<(Option<[f64; 6]>, Option<NodeId>), Error> {
        self.engine().with_call(|call| {
            let project = object(call, scope.handle(), "project")?;
            let mut matrix = None;
            if let Some(view) = view {
                let target = object(call, &project, "view")?;
                let now = object(call, &target, "matrix")?;
                let mut values = [0.0; 6];
                for (value, name) in values.iter_mut().zip(["a", "b", "c", "d", "tx", "ty"]) {
                    *value = number(call.get(&now, name)?);
                }
                matrix = values.iter().zip(view.matrix).any(|(now, was)| (now - was).abs() > 1e-9).then_some(values);
            }
            let active = match call.get(&project, "activeLayer")? {
                Value::Js(active) => match call.get(&active, "key")? {
                    Value::Number(key) => Some(NodeId(key as u64)),
                    _ => None,
                },
                _ => None,
            };
            Ok((matrix, active.filter(|active| Some(*active) != layer)))
        })
    }

    fn document(&self) -> Option<Arc<Document>> {
        state(&self.host().borrow()).ok()?.binding.active().map(|b| b.doc.clone())
    }

    fn active_project(&self) -> Option<E::Handle> {
        state(&self.host().borrow()).ok()?.binding.active().map(|b| b.project.clone())
    }
}

/// The layer of `project` whose key is `layer`, if it has it.
fn layer_of<H: Clone>(call: &mut dyn Call<H>, project: &H, layer: NodeId) -> Result<Option<H>, Error> {
    let layers = object(call, project, "layers")?;
    let count = number(call.get(&layers, "length")?) as usize;
    for i in 0..count {
        if let Value::Js(candidate) = call.get(&layers, &i.to_string())?
            && matches!(call.get(&candidate, "key")?, Value::Number(key) if key as u64 == layer.0)
        {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

/// A project for the document `uid`: the scope's own for the first document, a new one with a
/// view of its size for the others.
fn add_project<E: Engine>(
    runtime: &mut Runtime<E>,
    scope: &Scope<E::Handle>,
    uid: u64,
    doc: Arc<Document>,
    selection: Selection,
) -> Result<E::Handle, Error> {
    let selected = selection.objects.clone();
    let functions = state(&runtime.host().borrow())?.binding.functions.clone();
    let functions = match functions {
        Some(functions) => functions,
        None => host_functions(runtime)?,
    };
    let global = runtime.engine().global()?;
    let (paper, binding) = (runtime.paper().clone(), runtime.host().clone());
    runtime.engine().with_call(|call| {
        let size = state(&binding.borrow())?.binding.size.clone();
        let project = match size {
            Some(size) => {
                let size = method(call, &size, "clone", &[])?;
                let constructor = object(call, &paper, "Project")?;
                // Made in the background, so the active project stays active: only `bind` switches.
                let options = call.new_object()?;
                call.set(&options, "activate", &Value::Bool(false))?;
                handle(call.construct(&constructor, &[size, Value::Js(options)])?, "Project")?
            }
            None => {
                let project = object(call, scope.handle(), "project")?;
                let view = object(call, &project, "view")?;
                state_mut(&mut binding.borrow_mut())?.binding.size = Some(object(call, &view, "viewSize")?);
                project
            }
        };
        // Each project's host is the functions', with the document's uid, which they read from it:
        let object_class = object(call, &global, "Object")?;
        let host = handle(method(call, &object_class, "create", &[Value::Js(functions.clone())])?, "host")?;
        call.set(&host, "uid", &Value::Number(uid as f64))?;
        state_mut(&mut binding.borrow_mut())?.binding.documents.push(Bound {
            uid,
            project: project.clone(),
            doc,
            selection,
            file: None,
            artboard: (None, false),
            artboards: None,
            written: None,
            remapped: BTreeMap::new(),
        });
        call.set(&project, "host", &Value::Js(host))?;
        call.set(&project, "trackChanges", &Value::Bool(true))?;
        register(call, &project, &selected)?;
        Ok(project)
    })
}

/// The host functions the projects' hosts share, and the effects the app draws, which a
/// runtime sets up once.
fn host_functions<E: Engine>(runtime: &mut Runtime<E>) -> Result<E::Handle, Error> {
    let get_children = runtime.engine().function("getChildren", get_children)?;
    let get_content = runtime.engine().function("getContent", get_content)?;
    let get_bounds = runtime.engine().function("getBounds", get_bounds)?;
    let get_definition = runtime.engine().function("getDefinition", get_definition)?;
    let get_definition_keys = runtime.engine().function("getDefinitionKeys", get_definition_keys)?;
    let get_story = runtime.engine().function("getStory", get_story)?;
    let get_image = runtime.engine().function("getImage", get_image)?;
    let get_ancestor_keys = runtime.engine().function("getAncestorKeys", get_ancestor_keys)?;
    let lay_out = runtime.engine().function("layOut", lay_out)?;
    let apply_effect = runtime.engine().function("apply", apply_effect)?;
    let paper = runtime.paper().clone();
    let functions = runtime.engine().with_call(|call| {
        state_mut(&mut call.host()?.borrow_mut())?.paper = Some(paper.clone());
        // The app's geometry effects draw as the app draws them, also those Paper.js has its own for:
        let effect = object(call, &paper, "Effect")?;
        for (kind, label, defaults) in effects::types() {
            let parameters = defaults.into_iter().map(|(key, value)| (key, json!({ "value": value }))).collect();
            let parameters = js_value(call, &Json::Object(parameters))?;
            let props = call.new_object()?;
            call.set(&props, "type", &Value::String(kind.into()))?;
            call.set(&props, "label", &Value::String(label.into()))?;
            call.set(&props, "parameters", &parameters)?;
            call.set(&props, "onApply", &Value::Js(apply_effect.clone()))?;
            call.construct(&effect, &[Value::Js(props)])?;
        }
        // Those the scripts define from now on, the app lists while they run:
        crate::call_bundle(call, "watchEffects", &[Value::Js(effect)])?;
        let functions = call.new_object()?;
        call.set(&functions, "getChildren", &Value::Js(get_children))?;
        call.set(&functions, "getContent", &Value::Js(get_content))?;
        call.set(&functions, "getBounds", &Value::Js(get_bounds))?;
        call.set(&functions, "getDefinition", &Value::Js(get_definition))?;
        call.set(&functions, "getDefinitionKeys", &Value::Js(get_definition_keys))?;
        call.set(&functions, "getStory", &Value::Js(get_story))?;
        call.set(&functions, "getImage", &Value::Js(get_image))?;
        call.set(&functions, "getAncestorKeys", &Value::Js(get_ancestor_keys))?;
        call.set(&functions, "layOut", &Value::Js(lay_out))?;
        Ok(functions)
    })?;
    state_mut(&mut runtime.host().borrow_mut())?.binding.functions = Some(functions.clone());
    Ok(functions)
}

/// Brings the project of the document `uid` up to `doc` and `selection`, as they are after
/// edits made outside the script: the items of the objects that changed reload from the
/// document the next time the script touches them. Objects that didn't change keep their
/// items, and so does everything when the document is the one the project already reads.
fn update<E: Engine>(runtime: &mut Runtime<E>, uid: u64, doc: Arc<Document>, selection: Selection) -> Result<(), Error> {
    let selected = selection.objects.clone();
    let (changes, project) = {
        let mut host = runtime.host().borrow_mut();
        let Some(bound) = state_mut(&mut host)?.binding.get_mut(uid) else {
            return Err(Error::Script(format!("document {uid} is not bound")));
        };
        if Arc::ptr_eq(&bound.doc, &doc) && bound.selection == selection {
            return Ok(());
        }
        let changes = Columns::of_changes(&bound.doc, &bound.selection, &doc, &selection);
        (bound.doc, bound.selection) = (doc, selection);
        (changes, bound.project.clone())
    };
    if changes.is_empty() {
        return Ok(());
    }
    runtime.engine().with_call(|call| {
        let columns = columns_object(call, &changes)?;
        method(call, &project, "invalidate", &[Value::Js(columns)])?;
        register(call, &project, &selected)
    })
}

impl<H> Patch<H> {
    pub(crate) fn new(uid: u64, base: Arc<Document>, params: Json, inserted: Vec<H>, created: Vec<String>) -> Self {
        Self { uid, base, params, inserted, created }
    }
}

/// Loads the selected objects' items, so the project's selection is complete even inside
/// containers the script hasn't touched.
fn register<H: Clone>(call: &mut dyn Call<H>, project: &H, selected: &[NodeId]) -> Result<(), Error> {
    for id in selected {
        method(call, project, "getItemByKey", &[Value::Number(id.0 as f64)])?;
    }
    Ok(())
}

/// A number, or 0.
pub(crate) fn number<H>(value: Value<H>) -> f64 {
    match value {
        Value::Number(n) if n.is_finite() => n,
        _ => 0.0,
    }
}

/// The node id in a key argument; `None` for `null`, the project.
fn key<H>(args: &[Value<H>]) -> Option<NodeId> {
    match args.first() {
        Some(Value::Number(n)) if n.is_finite() && *n >= 0.0 => Some(NodeId(*n as u64)),
        _ => None,
    }
}

/// The natives core's `src/artboards.js` talks through, on the project's own list of the
/// artboards, which its patch writes back ([`artboard_changes`]). Core keeps the rules: a locked
/// artboard doesn't move and isn't removed, and the last one stays.
fn artboard_natives<E: Engine>(engine: &mut E) -> Result<Vec<(&'static str, E::Handle)>, Error> {
    let natives: [(&str, HostFunction<E::Handle>); 6] = [
        ("get", get_artboards),
        ("getActive", get_active_artboard),
        ("setActive", set_active_artboard),
        ("set", set_artboard),
        ("add", add_artboard),
        ("remove", remove_artboard),
    ];
    natives.into_iter().map(|(name, f)| Ok((name, engine.function(name, f)?))).collect()
}

/// `get(project)`: the artboards as JSON, `[{ id, name, bounds: { x, y, width, height }, locked }]`,
/// the ids as the script's objects name them ([`Bound::alias`]).
fn get_artboards<H: Clone + 'static>(call: &mut dyn Call<H>, _this: &Value<H>, args: &[Value<H>]) -> Result<Value<H>, Error> {
    let artboards = with_artboards(call, args, |bound| {
        let list = bound.artboards().iter().map(|a| {
            let r = a.rect;
            let bounds = json!({ "x": r.x0, "y": r.y0, "width": r.width(), "height": r.height() });
            json!({ "id": bound.alias(a.id), "name": a.name, "bounds": bounds, "locked": a.locked })
        });
        Ok(Json::Array(list.collect()))
    })?;
    Ok(Value::String(artboards.to_string()))
}

/// `getActive(project)`: the active artboard's id, as the script's objects name it.
fn get_active_artboard<H: Clone + 'static>(call: &mut dyn Call<H>, _this: &Value<H>, args: &[Value<H>]) -> Result<Value<H>, Error> {
    let id = with_artboards(call, args, |bound| Ok(bound.active_artboard().map(|id| bound.alias(id))))?;
    Ok(id.map_or(Value::Null, |id| Value::Number(id.into())))
}

/// `setActive(project, id)`: `id` as the script's objects name it ([`Bound::alias`]).
fn set_active_artboard<H: Clone + 'static>(call: &mut dyn Call<H>, _this: &Value<H>, args: &[Value<H>]) -> Result<Value<H>, Error> {
    let id = artboard_id(args)?;
    with_artboards(call, args, |bound| {
        let id = bound.alias(id);
        bound.artboard_index(id)?;
        bound.artboard = (Some(id), true);
        Ok(Value::Undefined)
    })
}

/// `set(project, id, json)`: the artboard's `{ name }` (`''`: its default name) or `{ bounds }`,
/// `id` as the script's objects name it ([`Bound::alias`]).
fn set_artboard<H: Clone + 'static>(call: &mut dyn Call<H>, _this: &Value<H>, args: &[Value<H>]) -> Result<Value<H>, Error> {
    let (id, props) = (artboard_id(args)?, artboard_props(args.get(2))?);
    with_artboards(call, args, |bound| {
        let index = bound.artboard_index(bound.alias(id))?;
        let artboard = &mut bound.artboards_mut()[index];
        if let Some(name) = props.name {
            artboard.name = artboard_name(name, index);
        }
        if let Some(rect) = props.rect {
            artboard.rect = rect;
        }
        Ok(Value::Undefined)
    })
}

/// `add(project, json)`: a new artboard last, `{ name, bounds }`; its id.
fn add_artboard<H: Clone + 'static>(call: &mut dyn Call<H>, _this: &Value<H>, args: &[Value<H>]) -> Result<Value<H>, Error> {
    let props = artboard_props(args.get(1))?;
    let rect = props.rect.ok_or_else(|| Error::Script("a new artboard needs its bounds".into()))?;
    with_artboards(call, args, |bound| {
        // Above every id the document has or had, which the patch keeps:
        let taken = bound.doc.artboards.iter().chain(bound.artboards()).map(|a| a.id);
        let id = taken.fold(bound.doc.retired_artboard_id.get(), u32::max).saturating_add(1);
        let artboards = bound.artboards_mut();
        let name = artboard_name(props.name.unwrap_or_default(), artboards.len());
        artboards.push(Artboard::new(id, name, rect));
        Ok(Value::Number(id.into()))
    })
}

/// `remove(project, id)`: `id` as the script's objects name it ([`Bound::alias`]).
fn remove_artboard<H: Clone + 'static>(call: &mut dyn Call<H>, _this: &Value<H>, args: &[Value<H>]) -> Result<Value<H>, Error> {
    let id = artboard_id(args)?;
    with_artboards(call, args, |bound| {
        let index = bound.artboard_index(bound.alias(id))?;
        bound.artboards_mut().remove(index);
        Ok(Value::Undefined)
    })
}

/// Runs `f` with the binding of the document whose project is the first argument.
fn with_artboards<H: Clone + 'static, R>(
    call: &mut dyn Call<H>,
    args: &[Value<H>],
    f: impl FnOnce(&mut Bound<H>) -> Result<R, Error>,
) -> Result<R, Error> {
    let host = project_host(call, args.first().unwrap_or(&Value::Undefined))?;
    let uid = bound_uid(call, &host)?;
    let host = call.host()?;
    let mut host = host.borrow_mut();
    let bound = state_mut(&mut host)?.binding.get_mut(uid).ok_or_else(|| Error::Script("the project's document closed".into()))?;
    f(bound)
}

/// The artboard id, the second argument.
fn artboard_id<H>(args: &[Value<H>]) -> Result<u32, Error> {
    match args.get(1) {
        Some(Value::Number(id)) if id.fract() == 0.0 && (0.0..=f64::from(u32::MAX)).contains(id) => Ok(*id as u32),
        _ => Err(Error::Script("an artboard's id is a whole number".into())),
    }
}

/// What a script sets of an artboard, as JSON: `name` and `bounds`.
#[derive(Default)]
struct ArtboardProps {
    name: Option<String>,
    rect: Option<craft_geom::Rect>,
}

fn artboard_props<H>(json: Option<&Value<H>>) -> Result<ArtboardProps, Error> {
    let Some(Value::String(json)) = json else {
        return Err(Error::Script("an artboard's properties come as JSON".into()));
    };
    let props: Json = serde_json::from_str(json).map_err(|e| Error::Script(format!("an artboard's properties: {e}")))?;
    let name = props.get("name").and_then(Json::as_str).map(|name| name.trim().to_owned());
    let rect = match props.get("bounds") {
        Some(bounds) => {
            let [x, y, width, height] = ["x", "y", "width", "height"].map(|key| bounds.get(key).and_then(Json::as_f64).unwrap_or(f64::NAN));
            // As the app's artboard commands take them:
            let side = |side: f64| side > 0.0 && side <= vectorcraft_doc::MAX_ARTBOARD_SIDE;
            if !(x.is_finite() && y.is_finite() && side(width) && side(height)) {
                let max = vectorcraft_doc::MAX_ARTBOARD_SIDE;
                return Err(Error::Script(format!("an artboard's width and height must be more than 0 and at most {max} pt")));
            }
            Some(craft_geom::Rect::new(x, y, x + width, y + height))
        }
        None => None,
    };
    Ok(ArtboardProps { name, rect })
}

/// `name`, or for `''` the default name of the artboard at `index`, Artboard N.
fn artboard_name(name: String, index: usize) -> String {
    if name.is_empty() { format!("Artboard {}", index + 1) } else { name }
}

/// The patch's `artboards` for what the script changed of `artboards`, the document's, to
/// `changed`, by id: the artboards it removed, added, and renamed or moved.
fn artboard_changes(artboards: &[Artboard], changed: &[Artboard]) -> Vec<Json> {
    let bounds = |a: &Artboard| json!([a.rect.x0, a.rect.y0, a.rect.width(), a.rect.height()]);
    let removed = artboards.iter().filter(|a| !changed.iter().any(|c| c.id == a.id)).map(|a| json!({ "id": a.id, "remove": true }));
    let set = changed.iter().filter_map(|c| match artboards.iter().find(|a| a.id == c.id) {
        None => Some(json!({ "id": c.id, "new": true, "name": c.name, "bounds": bounds(c) })),
        Some(a) => {
            let mut entry = json!({ "id": c.id });
            if a.name != c.name {
                entry["name"] = json!(c.name);
            }
            if a.rect != c.rect {
                entry["bounds"] = bounds(c);
            }
            (entry.as_object().is_some_and(|e| e.len() > 1)).then_some(entry)
        }
    });
    removed.chain(set).collect()
}

/// The host of the project `this`.
pub(crate) fn project_host<H: Clone>(call: &mut dyn Call<H>, this: &Value<H>) -> Result<Value<H>, Error> {
    match this {
        Value::Js(project) => call.get(project, "host"),
        _ => Err(Error::Script("not a project".into())),
    }
}

/// The `uid` of the document whose project has the host `this`.
pub(crate) fn bound_uid<H>(call: &mut dyn Call<H>, this: &Value<H>) -> Result<u64, Error> {
    match this {
        Value::Js(host) => match call.get(host, "uid")? {
            Value::Number(uid) if uid.is_finite() && uid >= 0.0 => Ok(uid as u64),
            _ => Err(Error::Script("not a project's host".into())),
        },
        _ => Err(Error::Script("not a project's host".into())),
    }
}

/// Runs `f` with the document and selection of the project whose host is `this`, as the host
/// functions are called.
fn with_bound<H: 'static, R>(call: &mut dyn Call<H>, this: &Value<H>, f: impl FnOnce(&Document, &Selection) -> R) -> Result<R, Error> {
    let uid = bound_uid(call, this)?;
    let host = call.host()?;
    let host = host.borrow();
    let bound = state(&host)?.binding.get(uid).ok_or_else(|| Error::Script("the project's document closed".into()))?;
    Ok(f(&bound.doc, &bound.selection))
}

/// `source.getChildren(key)`: the records of a container's children, as columns.
fn get_children<H: Clone + 'static>(call: &mut dyn Call<H>, this: &Value<H>, args: &[Value<H>]) -> Result<Value<H>, Error> {
    let parent = key(args);
    let columns = with_bound(call, this, |doc, selection| Columns::of_children(doc, parent, selection))?.unwrap_or_default();
    Ok(Value::Js(columns_object(call, &columns)?))
}

/// `columns` as the object Paper.js reads them from.
fn columns_object<H: Clone>(call: &mut dyn Call<H>, columns: &Columns) -> Result<H, Error> {
    let result = call.new_object()?;
    let keys = call.new_float64_array(&columns.keys)?;
    let types = call.new_uint8_array(&columns.types)?;
    let type_names: Vec<_> = TYPE_NAMES.iter().map(|n| Value::String((*n).to_owned())).collect();
    let type_names = call.new_array(&type_names)?;
    let flags = call.new_uint16_array(&columns.flags)?;
    let names = call.new_object()?;
    for (index, name) in &columns.names {
        call.set(&names, &index.to_string(), &Value::String(name.clone()))?;
    }
    let matrices = call.new_object()?;
    for (index, matrix) in &columns.matrices {
        let values: Vec<_> = matrix.iter().map(|v| Value::Number(*v)).collect();
        let values = call.new_array(&values)?;
        call.set(&matrices, &index.to_string(), &Value::Js(values))?;
    }
    let definitions: Vec<_> = columns.definitions.iter().map(|key| Value::String(key.clone())).collect();
    let definitions = call.new_array(&definitions)?;
    for (key, value) in [
        ("keys", keys),
        ("types", types),
        ("typeNames", type_names),
        ("flags", flags),
        ("names", names),
        ("matrices", matrices),
        ("definitions", definitions),
    ] {
        call.set(&result, key, &Value::Js(value))?;
    }
    call.set(&result, "layers", &Value::Bool(columns.layers))?;
    Ok(result)
}

/// `source.getContent(key)`: the item's own content as Paper.js JSON; for a frame of a thread, without
/// its story, which [`get_story`] gives, and with the frames it's `linked` with.
fn get_content<H: 'static>(call: &mut dyn Call<H>, this: &Value<H>, args: &[Value<H>]) -> Result<Value<H>, Error> {
    let id = key(args).ok_or_else(|| Error::Script("getContent: no key".into()))?;
    let json = with_bound(call, this, |doc, selection| {
        doc.node(id).map(|node| {
            let mut json = item_json(node, selection);
            if let Some(linked) = text::linked(doc, id)
                && let Some(props) = json.get_mut(1).and_then(Json::as_object_mut)
            {
                for key in ["content", "runs", "paragraphs"] {
                    props.remove(key);
                }
                props.insert("linked".into(), linked);
            }
            json
        })
    })?;
    let json = json.ok_or_else(|| Error::Script(format!("getContent: no object {id}")))?;
    Ok(Value::String(json.to_string()))
}

/// `host.getBounds(key)`: the boxes of the object `key` names, as [`crate::host::boxes`] measures
/// them, `null` when it has no geometry. Paper.js asks once it needs them.
fn get_bounds<H: 'static>(call: &mut dyn Call<H>, this: &Value<H>, args: &[Value<H>]) -> Result<Value<H>, Error> {
    let id = key(args).ok_or_else(|| Error::Script("getBounds: no key".into()))?;
    let boxes = with_bound(call, this, |doc, _| doc.node(id).map(|node| crate::host::boxes(node, &doc.symbol_boxes())))?;
    match boxes.ok_or_else(|| Error::Script(format!("getBounds: no object {id}")))? {
        Some(boxes) => Ok(Value::Js(call.new_float64_array(&boxes)?)),
        None => Ok(Value::Null),
    }
}

/// `source.getDefinition(key)`: the definition `key` names as Paper.js JSON, as
/// [`definition_json`] gives it.
fn get_definition<H: 'static>(call: &mut dyn Call<H>, this: &Value<H>, args: &[Value<H>]) -> Result<Value<H>, Error> {
    let key = match args.first() {
        Some(Value::String(key)) => key.clone(),
        _ => return Err(Error::Script("getDefinition: no key".into())),
    };
    let json = with_bound(call, this, |doc, _| definition_json(doc, &key))?;
    let json = json.ok_or_else(|| Error::Script(format!("getDefinition: no definition '{key}'")))?;
    Ok(Value::String(json.to_string()))
}

/// `source.getDefinitionKeys(class)`: the keys of the document's definitions of the class.
fn get_definition_keys<H: 'static>(call: &mut dyn Call<H>, this: &Value<H>, args: &[Value<H>]) -> Result<Value<H>, Error> {
    let class = match args.first() {
        Some(Value::String(class)) => class.clone(),
        _ => return Err(Error::Script("getDefinitionKeys: no class".into())),
    };
    let keys: Vec<_> = with_bound(call, this, |doc, _| definition_keys(doc, &class))?.into_iter().map(Value::String).collect();
    Ok(Value::Js(call.new_array(&keys)?))
}

/// `onApply({ art, item })` of the app's geometry effects, with the effect's instance as `this`:
/// the art drawn with the effect, as the app draws it. The art of an object Paper.js has no class for is the document's object the effect
/// is on, which scripts can't change. Art the effect leaves as it is comes back as it is.
fn apply_effect<H: Clone + 'static>(call: &mut dyn Call<H>, this: &Value<H>, args: &[Value<H>]) -> Result<Value<H>, Error> {
    let (Value::Js(effect), Some(Value::Js(event))) = (this, args.first()) else {
        return Err(Error::Script("onApply: no effect or event".into()));
    };
    let Value::Js(art) = &call.get(event, "art")? else {
        return Err(Error::Script("onApply: no art".into()));
    };
    let json = writeback::export(call, art)?;
    let id = match json.get(0).and_then(Json::as_str) {
        Some("HostItem") => match call.get(event, "item")? {
            Value::Js(item) => match call.get(&item, "key")? {
                Value::Number(key) => Some(NodeId(key as u64)),
                _ => None,
            },
            _ => None,
        },
        _ => None,
    };
    let effect = writeback::exported(call, effect)?;
    let output = with_active(call, |doc| {
        let art = match id {
            Some(id) => doc.node(id).cloned(),
            None => writeback::new_node(&json).ok(),
        };
        art.map(|art| effects::apply(doc, art, &effect)).transpose()
    })??;
    match output.flatten() {
        Some(output) => {
            let paper = crate::paper(call)?;
            method(call, &paper, "importJSON", &[Value::String(output.to_string())])
        }
        None => Ok(Value::Js(art.clone())),
    }
}

/// Runs `f` with the active document.
fn with_active<H: 'static, R>(call: &mut dyn Call<H>, f: impl FnOnce(&Document) -> R) -> Result<R, Error> {
    let host = call.host()?;
    let host = host.borrow();
    let bound = state(&host)?.binding.active().ok_or_else(|| Error::Script("no document is bound".into()))?;
    Ok(f(&bound.doc))
}

/// `source.getStory(key)`: the story of the thread the frame `key` is in, its runs and paragraphs as
/// Paper.js JSON, once for all its frames.
fn get_story<H: 'static>(call: &mut dyn Call<H>, this: &Value<H>, args: &[Value<H>]) -> Result<Value<H>, Error> {
    let id = key(args).ok_or_else(|| Error::Script("getStory: no key".into()))?;
    let json = with_bound(call, this, |doc, _| match doc.node(id) {
        Some(node @ Node { kind: NodeKind::Text(t), .. }) => {
            let mut props = Map::new();
            let (story, first) = text::unfolded(&text::story_view(doc, id, t), &node.appearance);
            text::story_properties(&story, &first, &mut props);
            Some(Json::Object(props))
        }
        _ => None,
    })?;
    let json = json.ok_or_else(|| Error::Script(format!("getStory: no text {id}")))?;
    Ok(Value::String(json.to_string()))
}

/// `source.getImage(key)`: the pixels of the image `key` names, in a new canvas of its size, which
/// Paper.js's `Raster` asks for once a script reads or draws on them.
fn get_image<H: Clone + 'static>(call: &mut dyn Call<H>, this: &Value<H>, args: &[Value<H>]) -> Result<Value<H>, Error> {
    let id = key(args).ok_or_else(|| Error::Script("getImage: no key".into()))?;
    let image = with_bound(call, this, |doc, _| match doc.node(id).map(|node| &node.kind) {
        Some(NodeKind::Image(image)) => doc.images.get(&image.key).map(|blob| (blob.bytes.clone(), image.width, image.height)),
        _ => None,
    })?;
    let (bytes, width, height) = image.ok_or_else(|| Error::Script(format!("getImage: no image {}", id.0)))?;
    let rgba = crate::bitmap::decode(&bytes).map_err(|e| Error::Script(format!("getImage: {e}")))?;
    // A linked image whose file can't be read holds only its smaller preview:
    if rgba.dimensions() != (width, height) {
        return Err(Error::Script("getImage: the image's file can't be read".into()));
    }
    let canvas_class = crate::global_class(call, "OffscreenCanvas")?;
    let size = [Value::Number(f64::from(width)), Value::Number(f64::from(height))];
    let canvas = handle(call.construct(&canvas_class, &size)?, "OffscreenCanvas")?;
    let context = handle(method(call, &canvas, "getContext", &[Value::String("2d".into())])?, "getContext()")?;
    let bytes = call.new_uint8_array(rgba.as_raw())?;
    let buffer = call.get(&bytes, "buffer")?;
    let clamped_class = crate::global_class(call, "Uint8ClampedArray")?;
    let clamped = handle(call.construct(&clamped_class, &[buffer])?, "Uint8ClampedArray")?;
    let data_class = crate::global_class(call, "ImageData")?;
    let data = call.construct(&data_class, &[Value::Js(clamped), size[0].clone(), size[1].clone()])?;
    method(call, &context, "putImageData", &[data, Value::Number(0.0), Value::Number(0.0)])?;
    Ok(Value::Js(canvas))
}

/// The file of a font face of VectorCraft's text, which a runtime's canvases read without a copy.
struct FaceFile(Arc<vectorcraft_text::FontFace>);

impl AsRef<[u8]> for FaceFile {
    fn as_ref(&self) -> &[u8] {
        self.0.file_data()
    }
}

/// Adds the fonts the script added since this was last called (`FontFace`) to VectorCraft's font
/// database, so the document's text has them as its canvases do.
pub(crate) fn keep_added_fonts<H>(host: &std::cell::RefCell<crate::Host<H>>) {
    let fonts = host.borrow_mut().take_added_fonts();
    for font in fonts {
        vectorcraft_text::FontDb::global().add_font(font);
    }
}

/// `source.layOut(json, start, key)`: the layout of a text item, by VectorCraft's text layout: of
/// the text object of `key` itself when the script didn't change it (`json` is null), else of its
/// JSON as the script holds it, starting from that text object where there is one, so what
/// Paper.js has no form for, as text wraps, stays, see Paper.js's `Project#host`. A frame of a
/// thread holds the whole story, laid out from `start`, where the frame before it ends.
fn lay_out<H: Clone + 'static>(call: &mut dyn Call<H>, this: &Value<H>, args: &[Value<H>]) -> Result<Value<H>, Error> {
    // A font the script added this turn is one the text may be in.
    let host = call.host()?;
    keep_added_fonts(&host);
    let start = match args.get(1) {
        Some(Value::Number(n)) if n.is_finite() && *n >= 0.0 => *n as usize,
        _ => 0,
    };
    let before = with_bound(call, this, |doc, _| match key(args.get(2..).unwrap_or_default()).and_then(|id| doc.node(id)) {
        Some(node @ Node { id, kind: NodeKind::Text(t), .. }) => Some(text::unfolded(&text::story_view(doc, *id, t), &node.appearance)),
        _ => None,
    })?;
    let t = match args.first() {
        Some(Value::String(json)) => {
            let json = serde_json::from_str(json).map_err(|e| Error::Script(format!("layOut: {e}")))?;
            text::text_object(&json, before.as_ref().map(|(t, first)| (t, first.as_slice())))?.0
        }
        _ => before.ok_or_else(|| Error::Script("layOut: no JSON, and no text object of that key".into()))?.0,
    };
    js_value(call, &text::layout(&t, start))
}

/// A JSON value as a JS value.
pub(crate) fn js_value<H: Clone>(call: &mut dyn Call<H>, json: &Json) -> Result<Value<H>, Error> {
    Ok(match json {
        Json::Null => Value::Null,
        Json::Bool(b) => Value::Bool(*b),
        Json::Number(n) => Value::Number(n.as_f64().unwrap_or(0.0)),
        Json::String(s) => Value::String(s.clone()),
        Json::Array(list) => {
            let values = list.iter().map(|v| js_value(call, v)).collect::<Result<Vec<_>, _>>()?;
            Value::Js(call.new_array(&values)?)
        }
        Json::Object(map) => {
            let object = call.new_object()?;
            for (key, value) in map {
                let value = js_value(call, value)?;
                call.set(&object, key, &value)?;
            }
            Value::Js(object)
        }
    })
}

/// `source.getAncestorKeys(key)`: the keys from the layer down to the item's parent.
fn get_ancestor_keys<H: 'static>(call: &mut dyn Call<H>, this: &Value<H>, args: &[Value<H>]) -> Result<Value<H>, Error> {
    let id = key(args).ok_or_else(|| Error::Script("getAncestorKeys: no key".into()))?;
    let mut ancestry = with_bound(call, this, |doc, _| doc.ancestry(id))?.unwrap_or_default();
    ancestry.pop();
    let keys: Vec<_> = ancestry.iter().map(|id| Value::Number(id.0 as f64)).collect();
    Ok(Value::Js(call.new_array(&keys)?))
}

/// The node `id` of `doc`, for write-back.
pub(crate) fn node(doc: &Document, id: NodeId) -> Result<&Node, Error> {
    doc.node(id).ok_or_else(|| Error::Script(format!("no object {id}")))
}
