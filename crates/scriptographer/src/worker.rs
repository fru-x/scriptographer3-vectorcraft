//! Scripts on threads of their own: a [`Worker`] runs one script in its own runtime, so the app
//! goes on while the script works, waits for a dialog or loops, and can stop it. The app sends
//! [`Request`]s with the document as it is, and the worker answers each one with the [`Reply`]s
//! that say what the script changed, then [`Reply::Done`].
//!
//! The worker reads the document from the snapshot it got; its changes go back as
//! `document.patch` params, which the app applies and answers with [`Request::Applied`] before
//! anything else. On the web there are no threads: the worker runs each request as it is sent.

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value as Json;
use vectorcraft_doc::{Document, NodeId, Selection};

use crate::overlay::{Image, Overlay, View};
use crate::{
    Action, Documents, Effects, Engine, Error, Key, Modifiers, MouseEvent, OpenDocument, PaletteEvent, Patch, PlatformEngine, Runtime, Scope,
    Selected, Setup,
};

/// What the app asks a worker to do.
pub enum Request {
    /// Catch up with the app's open `documents` and make the document `uid`, one of them, the
    /// active one, with its active artboard and the style new art takes in the app (as
    /// [`crate::host::current_style`] makes it), then do `work`, and draw the overlay of its draw
    /// handlers for the document's `view`, when the app shows one.
    /// The script's `view` is that window's, and its project's `activeLayer` the document's current
    /// `layer`. `formats` are the app's export formats, `[{ format, extensions, name }]`.
    /// `transform_pattern_tiles` is the app's Transform Pattern Tiles preference: whether a
    /// pattern's tiles move with the art a script moves, or stay in the document.
    Run {
        uid: u64,
        documents: Vec<OpenDocument>,
        formats: Arc<Json>,
        artboard: usize,
        style: Json,
        transform_pattern_tiles: bool,
        view: Option<View>,
        layer: Option<NodeId>,
        work: Work,
    },
    /// The answer to [`Reply::Changes`]: `document.patch`'s result, and the document after it.
    /// `behind` when the document had changed in other ways since the patch's base.
    Applied { result: Json, doc: Arc<Document>, selection: Selection, behind: bool },
    /// The document `uid` closed: its project goes.
    Closed(u64),
    /// The answer to [`Reply::Ask`].
    Answer(Json),
}

/// A pointer event for a tool, at a point in document coordinates, and its time in seconds.
pub type Pointer = (MouseEvent, (f64, f64), Modifiers, f64);

/// A script's work.
pub enum Work {
    /// Runs PaperScript.
    Execute(String),
    /// Runs the timers due: its `onFrame` and intervals.
    Frame,
    /// Pointer events for the script's tool: a frame's, in one go.
    Mouse(Vec<Pointer>),
    /// A key going down (`true`) or up for the script's tool: its name as Paper.js has it, and the
    /// character it types.
    Key(bool, String, Option<String>, Modifiers),
    /// A key typed on the canvas, for the script's `document`.
    DocumentKey(Key),
    /// What the user did in one of the script's palettes.
    Palette(u64, PaletteEvent),
    /// The user picked the script's tool (`true`), or another one.
    Activate(bool),
    /// Calls the script's handler of that name, one of [`crate::HANDLERS`], when it has one.
    Handler(&'static str),
    /// Stops the script: its `onStop` runs, then its tool, palettes and timers go
    /// ([`crate::Runtime::stop_script`]). The app then drops the worker, and the realm with it.
    Stop,
    /// Nothing but the document the work comes with, the document `uid`: the script catches up
    /// with it, and its project becomes the active one, as the user switches documents.
    Switch(u64),
    /// Nothing but the overlay of the draw handlers, for the view the work comes with, which
    /// panned or zoomed since they last drew.
    Draw,
    /// The app's answer to the script's action `id` ([`Reply::Documents`]): the document it opened
    /// or made, by its `uid`, one of the documents the work comes with; nothing; or its error.
    Settle(u64, Result<Option<u64>, String>),
    /// The user's answer to the oldest of the script's dialogs, on the web, where the script didn't
    /// wait for it ([`crate::Runtime::answer`]).
    #[cfg(target_arch = "wasm32")]
    Answer(Json),
    /// What the user picked in the oldest of the script's file dialogs, on the web
    /// ([`crate::Runtime::picked`]).
    #[cfg(target_arch = "wasm32")]
    Picked(Option<crate::Picked>),
}

/// What a worker tells the app.
pub enum Reply {
    /// The script shows a dialog (`Dialog.alert`, `confirm`, `prompt`) and waits for the user's
    /// answer ([`Request::Answer`]); the question as [`crate::Runtime::set_ask`] has it. On the
    /// web, the script goes on, and the answer comes as [`Work::Answer`] or [`Work::Picked`].
    Ask(Json),
    /// What the script changed in the document `uid`: a patch of `base`, the document it read (the
    /// app answers with [`Request::Applied`]), and the objects selected in its project before and
    /// after. `effects` when it's what the script's effects drew of objects whose input changed,
    /// which belongs to the newest undo step, the edit that changed it
    /// ([`crate::Effects::effect_outputs`]).
    Changes { uid: u64, patch: Option<Json>, base: Arc<Document>, before: Selected, selected: Selected, effects: bool },
    /// What the script asked the app to do with its documents, after its changes, which they
    /// include: each action's id, for the answer ([`Work::Settle`]).
    Documents(Vec<(u64, Action)>),
    /// The script's answer to a [`Work::Key`] or [`Work::DocumentKey`], before its `Done`: whether
    /// a handler or listener prevented the key's default (`false` when one threw).
    Key { prevented: bool },
    /// The work is done: what the script printed, its error if it threw, in how many milliseconds it
    /// next needs a [`Work::Frame`] ([`crate::Runtime::next_turn`]), whether it defines effects, which draw in
    /// a frame once the document changed, whether it made a tool, whether that tool handles keys,
    /// the palettes that are new or changed (as [`crate::Runtime::take_palettes`] has them),
    /// whether it listens for keys on its `document` or `window`, whether it keeps running
    /// ([`crate::Runtime::keeps_running`]; the app stops it once it doesn't), and what its draw
    /// handlers drew, if anything.
    Done {
        /// The cursor its tool asks for (`tool.cursor`), when it has a tool and asks for one.
        cursor: Option<String>,
        /// What the canvas components of its palettes drew, by palette and name: those laid out
        /// anew and those whose `revision` changed.
        canvases: Vec<(u64, String, Image)>,
        output: Vec<String>,
        error: Option<String>,
        wake: Option<f64>,
        effects: bool,
        tool: bool,
        keys: bool,
        palettes: Vec<Json>,
        listening: bool,
        running: bool,
        overlay: Option<Overlay>,
        /// The view's transform from the document, `[a, b, c, d, tx, ty]`, when the script changed
        /// it (zoom, center, rotation): the window's to take.
        view: Option<[f64; 6]>,
        /// The layer the script made the project's active one, when it isn't the document's current
        /// layer: the document's to make current.
        layer: Option<NodeId>,
        /// The artboard the script made the project's active one, by its id: the document's to
        /// make active.
        artboard: Option<u32>,
    },
}

/// One script's runtime, and the patches waiting for their ids, in the order they went.
struct Script<E: Engine> {
    runtime: Runtime<E>,
    scope: Scope<E::Handle>,
    pending: std::collections::VecDeque<Patch<E::Handle>>,
    /// The app's style, as last set as each document's project's current style: set again only
    /// when the app's changes, so a style the script sets itself stays until then.
    styles: Vec<(u64, Json)>,
    /// The app's Transform Pattern Tiles preference, as last set in Paper.js's settings: set
    /// again only when it changes, so a setting the script sets itself stays until then.
    transform_pattern_tiles: Option<bool>,
    /// What its draw handlers drew after its last work, for its `Done`.
    overlay: Option<Overlay>,
    /// The window's view and the document's current layer its last work started from, which its
    /// `Done` compares with what the script left.
    window: (Option<View>, Option<NodeId>),
    /// The `revision` of each canvas component of its palettes, by palette and name, as last
    /// taken, and those laid out anew since: their drawing is taken again.
    canvases: Vec<((u64, String), Json)>,
    resized: Vec<(u64, String)>,
}

impl<E: Engine> Script<E> {
    /// A runtime whose view has the given size, for the script `setup` describes.
    fn new(size: (f64, f64), setup: &Setup) -> Result<Self, Error> {
        let mut runtime = Runtime::<E>::with_documents()?;
        let scope = runtime.create_scope(size.0, size.1)?;
        runtime.set_script(&scope, setup)?;
        Ok(Self {
            runtime,
            scope,
            pending: Default::default(),
            styles: Vec::new(),
            transform_pattern_tiles: None,
            overlay: None,
            window: (None, None),
            canvases: Vec::new(),
            resized: Vec::new(),
        })
    }

    fn handle(&mut self, request: Request) -> Vec<Reply> {
        match request {
            Request::Run { uid, documents, formats, artboard, style, transform_pattern_tiles, view, layer, work } => {
                self.run(uid, documents, formats, artboard, style, transform_pattern_tiles, view, layer, work)
            }
            // An answer no dialog waits for.
            Request::Answer(_) => Vec::new(),
            Request::Applied { result, doc, selection, behind } => match self.pending.pop_front() {
                Some(patch) => match self.runtime.apply_ids(patch, &result, doc, selection, behind) {
                    Ok(()) => Vec::new(),
                    Err(e) => vec![self.done(Some(e.to_string()))],
                },
                None => Vec::new(),
            },
            Request::Closed(uid) => {
                self.styles.retain(|(other, _)| *other != uid);
                match self.runtime.unbind(uid) {
                    Ok(()) => Vec::new(),
                    Err(e) => vec![self.done(Some(e.to_string()))],
                }
            }
        }
    }

    /// Does `work` with the document `uid` active, and replies what it changed, even when it
    /// threw, as a browser keeps what a script did before an error.
    #[allow(clippy::too_many_arguments)]
    fn run(
        &mut self,
        uid: u64,
        documents: Vec<OpenDocument>,
        formats: Arc<Json>,
        artboard: usize,
        style: Json,
        transform_pattern_tiles: bool,
        view: Option<View>,
        layer: Option<NodeId>,
        work: Work,
    ) -> Vec<Reply> {
        self.window = (None, None);
        let Some((doc, selection)) = documents.iter().find(|d| d.uid == uid).map(|d| (d.doc.clone(), d.selection.clone())) else {
            return vec![self.done(Some(format!("document {uid} is not open")))];
        };
        let bound = self
            .runtime
            .set_export_formats(formats)
            .and_then(|()| self.runtime.set_documents(&self.scope, documents))
            .and_then(|()| self.runtime.bind(&self.scope, uid, doc, selection));
        if let Err(e) = bound {
            return vec![self.done(Some(e.to_string()))];
        }
        self.runtime.set_artboard(artboard);
        if self.transform_pattern_tiles != Some(transform_pattern_tiles) {
            if let Err(e) = self.runtime.set_transform_pattern_tiles(&self.scope, transform_pattern_tiles) {
                return vec![self.done(Some(e.to_string()))];
            }
            self.transform_pattern_tiles = Some(transform_pattern_tiles);
        }
        if let Err(e) = self.runtime.set_window(&self.scope, view.as_ref(), layer) {
            return vec![self.done(Some(e.to_string()))];
        }
        self.window = (view, layer);
        if !self.styles.iter().any(|(other, last)| *other == uid && *last == style) {
            if let Err(e) = self.runtime.set_current_style(&self.scope, &style) {
                return vec![self.done(Some(e.to_string()))];
            }
            self.styles.retain(|(other, _)| *other != uid);
            self.styles.push((uid, style));
        }
        let before = match self.runtime.selected(&self.scope) {
            Ok(before) => before,
            Err(e) => return vec![self.done(Some(e.to_string()))],
        };
        let mut prevented = None;
        let result = match work {
            Work::Execute(source) => self.runtime.execute(&self.scope, &source),
            Work::Frame => self.runtime.run_timers(),
            Work::Mouse(events) => events
                .into_iter()
                .try_for_each(|(event, point, modifiers, time)| self.runtime.mouse_event(&self.scope, event, point, modifiers, time)),
            Work::Key(down, key, character, modifiers) => {
                let result = self.runtime.key_event(&self.scope, down, &key, character.as_deref(), modifiers);
                prevented = Some(result.as_ref().is_ok_and(|prevented| *prevented));
                result.map(|_| ())
            }
            Work::DocumentKey(key) => {
                let result = self.runtime.document_key(&key);
                prevented = Some(result.as_ref().is_ok_and(|prevented| *prevented));
                result.map(|_| ())
            }
            Work::Palette(id, event) => {
                if let PaletteEvent::Resize { name, .. } = &event {
                    self.resized.push((id, name.clone()));
                }
                self.runtime.palette_event(&self.scope, id, event)
            }
            Work::Activate(active) => self.runtime.activate_tool(&self.scope, active),
            Work::Handler(name) => self.runtime.call_handler(&self.scope, name).map(|_| ()),
            Work::Stop => self.runtime.stop_script(&self.scope),
            Work::Switch(_) | Work::Draw => Ok(()),
            Work::Settle(id, answer) => self.runtime.settle(id, answer),
            #[cfg(target_arch = "wasm32")]
            Work::Answer(answer) => self.runtime.answer(&answer),
            #[cfg(target_arch = "wasm32")]
            Work::Picked(picked) => self.runtime.picked(picked),
        };
        // Its projects' `change` handlers hear what the work changed; what they change themselves,
        // after the next unit of work.
        let emitted = self.runtime.emit_changes(&self.scope).map(|_| ());
        let mut replies = Vec::new();
        #[cfg(target_arch = "wasm32")]
        replies.extend(self.runtime.take_question().map(Reply::Ask));
        // The script's effects draw on a turn it changed nothing itself, from the document as it is:
        let changes = match self.changes(uid, before.clone()) {
            Ok(changes) if changes.is_empty() => self.effect_changes(uid, before).map(Vec::from_iter),
            changes => changes,
        };
        let changes = changes.map(|changes| replies.extend(changes));
        // What it asked of its documents goes after its changes, so a save writes them:
        let actions = self.runtime.take_actions().map(|actions| {
            if !actions.is_empty() {
                replies.push(Reply::Documents(actions));
            }
        });
        // The handlers draw the project as the script left it, its changes included:
        let project = self.runtime.active_project();
        let drawn = match (view, project) {
            (Some(view), Some(project)) => self.runtime.draw_overlay(&project, view),
            _ => Ok(None),
        };
        let drawn = drawn.map(|overlay| self.overlay = overlay);
        replies.extend(prevented.map(|prevented| Reply::Key { prevented }));
        replies.push(self.done(result.and(emitted).and(changes).and(actions).and(drawn).err().map(|e| e.to_string())));
        replies
    }

    /// What the script changed in each document, the active one's (`uid`) first, with what it
    /// selected there since `before`.
    fn changes(&mut self, uid: u64, before: Selected) -> Result<Vec<Reply>, Error> {
        let patches = self.runtime.take_patches()?;
        let selected = self.runtime.selected(&self.scope)?;
        let mut replies = Vec::with_capacity(patches.len() + 1);
        // A selection the script changed in a document it changed nothing else in:
        if selected != before && patches.first().is_none_or(|p| p.uid != uid) {
            let base = self.runtime.document().ok_or_else(|| Error::Script("no document is bound".into()))?;
            replies.push(Reply::Changes { uid, patch: None, base, before: before.clone(), selected: selected.clone(), effects: false });
        }
        for patch in patches {
            // Only the active document's selection is the script's to change:
            let (before, selected) = if patch.uid == uid { (before.clone(), selected.clone()) } else { Default::default() };
            let (params, base) = (Some(patch.params.clone()), patch.base.clone());
            replies.push(Reply::Changes { uid: patch.uid, patch: params, base, before, selected, effects: false });
            self.pending.push_back(patch);
        }
        Ok(replies)
    }

    /// What the script's effects drew of the objects whose input changed in the document `uid`, if
    /// anything.
    fn effect_changes(&mut self, uid: u64, selected: Selected) -> Result<Option<Reply>, Error> {
        let Some(patch) = self.runtime.effect_outputs(&self.scope)? else {
            return Ok(None);
        };
        let base = self.runtime.document().ok_or_else(|| Error::Script("no document is bound".into()))?;
        Ok(Some(Reply::Changes { uid, patch: Some(patch), base, before: selected.clone(), selected, effects: true }))
    }

    fn done(&mut self, error: Option<String>) -> Reply {
        crate::binding::keep_added_fonts(self.runtime.host());
        let tool = self.runtime.has_tool(&self.scope).unwrap_or(false);
        let keys = tool && self.runtime.has_key_handlers(&self.scope).unwrap_or(false);
        let cursor = if tool { self.runtime.tool_cursor(&self.scope).ok().flatten() } else { None };
        let (palettes, error) = match self.runtime.take_palettes(&self.scope) {
            Ok(palettes) => (palettes, error),
            Err(e) => (Vec::new(), error.or(Some(e.to_string()))),
        };
        let (canvases, error) = match self.take_canvases(&palettes) {
            Ok(canvases) => (canvases, error),
            Err(e) => (Vec::new(), error.or(Some(e.to_string()))),
        };
        // How long until the next turn, which the app counts from when the reply arrives: the
        // runtime keeps its own clock.
        let wake = self.runtime.next_turn().map(|due| (due - self.runtime.time()).max(0.0));
        let effects = self.runtime.has_effects();
        let listening = self.runtime.has_key_listeners().unwrap_or(false);
        let running = self.runtime.keeps_running(&self.scope).unwrap_or(false);
        let error = match self.runtime.keep_preferences(&self.scope) {
            Ok(()) => error,
            Err(e) => error.or(Some(e.to_string())),
        };
        let overlay = self.overlay.take();
        let (view, layer) = self.runtime.window_changes(&self.scope, self.window.0.as_ref(), self.window.1).unwrap_or_default();
        Reply::Done {
            cursor,
            canvases,
            output: self.runtime.take_output(),
            error,
            wake,
            effects,
            tool,
            keys,
            palettes,
            listening,
            running,
            overlay,
            view,
            layer,
            artboard: self.runtime.chosen_artboard(),
        }
    }

    /// What the canvas components drew that were laid out anew, or whose `revision` changed in
    /// the `palettes` that changed.
    fn take_canvases(&mut self, palettes: &[Json]) -> Result<Vec<(u64, String, Image)>, Error> {
        let mut due = std::mem::take(&mut self.resized);
        for palette in palettes {
            let Some(id) = palette["id"].as_u64() else {
                continue;
            };
            let mut found = Vec::new();
            canvas_revisions(palette["components"].as_array().map(Vec::as_slice).unwrap_or_default(), &mut found);
            for (name, revision) in found {
                let key = (id, name);
                match self.canvases.iter_mut().find(|(k, _)| *k == key) {
                    Some((_, last)) if *last == revision => continue,
                    Some((_, last)) => *last = revision,
                    None => self.canvases.push((key.clone(), revision)),
                }
                due.push(key);
            }
        }
        due.sort();
        due.dedup();
        let mut drawn = Vec::new();
        for (id, name) in due {
            if let Some(image) = self.runtime.take_canvas(&self.scope, id, &name)? {
                drawn.push((id, name, image));
            }
        }
        Ok(drawn)
    }
}

/// The canvas components among `components` and their groups' content, by name with their
/// `revision`.
fn canvas_revisions(components: &[Json], found: &mut Vec<(String, Json)>) {
    for c in components {
        match c["type"].as_str() {
            Some("canvas") => found.extend(c["name"].as_str().map(|name| (name.to_owned(), c["revision"].clone()))),
            Some("group") => canvas_revisions(c["content"].as_array().map(Vec::as_slice).unwrap_or_default(), found),
            _ => {}
        }
    }
}

/// A script running on a thread of its own.
#[cfg(not(target_arch = "wasm32"))]
pub struct Worker {
    requests: std::sync::mpsc::Sender<Request>,
    replies: std::sync::mpsc::Receiver<Reply>,
    /// Stops the script mid-run, or as its runtime starts, where the engine can.
    interrupt: Arc<std::sync::Mutex<crate::Stop>>,
    /// Set when the worker is dropped: the requests still queued are left.
    stopped: Arc<std::sync::atomic::AtomicBool>,
}

#[cfg(not(target_arch = "wasm32"))]
impl Worker {
    /// Starts a script's thread, with a runtime whose view has the given size, for the script
    /// `setup` describes.
    pub fn spawn(size: (f64, f64), setup: Setup) -> Result<Self, Error> {
        let (requests, inbox) = std::sync::mpsc::channel::<Request>();
        let (outbox, replies) = std::sync::mpsc::channel();
        let interrupt = crate::Stop::new();
        let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (shared, is_stopped) = (interrupt.clone(), stopped.clone());
        let is_stopped = move || is_stopped.load(std::sync::atomic::Ordering::SeqCst);
        std::thread::Builder::new()
            .name("scriptographer script".into())
            .spawn(move || {
                let inbox = std::rc::Rc::new(inbox);
                let mut script = match Script::<PlatformEngine>::new(size, &setup) {
                    Ok(script) => script,
                    Err(e) => {
                        // The app may have stopped the script already; then nobody listens.
                        let _ = outbox.send(Reply::Done {
                            cursor: None,
                            canvases: Vec::new(),
                            output: Vec::new(),
                            error: Some(e.to_string()),
                            wake: None,
                            effects: false,
                            tool: false,
                            keys: false,
                            palettes: Vec::new(),
                            listening: false,
                            running: false,
                            overlay: None,
                            view: None,
                            layer: None,
                            artboard: None,
                        });
                        return;
                    }
                };
                crate::Stop::started(&shared, script.runtime.interrupt());
                // A dialog asks the app, and waits for its answer; what else the app sends
                // meanwhile (a document that closed) waits for the script's work to end. Stopped,
                // the script throws.
                let deferred = std::rc::Rc::new(std::cell::RefCell::new(std::collections::VecDeque::new()));
                let (asking, answers, waiting) = (outbox.clone(), inbox.clone(), deferred.clone());
                script.runtime.set_ask(Box::new(move |question| {
                    asking.send(Reply::Ask(question)).map_err(|_| Error::Script("stopped".into()))?;
                    loop {
                        match answers.recv() {
                            Ok(Request::Answer(answer)) => return Ok(answer),
                            Ok(request) => waiting.borrow_mut().push_back(request),
                            Err(_) => return Err(Error::Script("stopped".into())),
                        }
                    }
                }));
                // Until the app drops the worker.
                loop {
                    let next = deferred.borrow_mut().pop_front();
                    let Some(request) = next.or_else(|| inbox.recv().ok()) else {
                        return;
                    };
                    if is_stopped() {
                        return;
                    }
                    for reply in script.handle(request) {
                        if outbox.send(reply).is_err() {
                            return;
                        }
                    }
                }
            })
            .map_err(|e| Error::Script(format!("can't start the script's thread: {e}")))?;
        Ok(Self { requests, replies, interrupt, stopped })
    }

    pub fn send(&self, request: Request) {
        // Fails only when the thread ended, which its last reply said.
        let _ = self.requests.send(request);
    }

    /// The next reply, waiting for it at most `wait`.
    pub fn recv(&self, wait: Duration) -> Option<Reply> {
        self.replies.recv_timeout(wait).ok()
    }

    /// Stops what the script runs now, where the engine can (V8): it throws, and its `Done` says
    /// so. Boa scripts run on until they return.
    pub fn interrupt(&self) {
        crate::Stop::stop(&self.interrupt);
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Worker {
    /// Whether the script changed a project outside its work: never here, where its Promise
    /// continuations run within its work (the web's run after it).
    pub fn has_changes(&self) -> bool {
        false
    }
}

/// Stops the script: its thread ends once the script returns.
#[cfg(not(target_arch = "wasm32"))]
impl Drop for Worker {
    fn drop(&mut self) {
        self.stopped.store(true, std::sync::atomic::Ordering::SeqCst);
        self.interrupt();
    }
}

/// A script, run on the app's thread: each request runs as it is sent.
#[cfg(target_arch = "wasm32")]
pub struct Worker {
    script: std::cell::RefCell<Script<PlatformEngine>>,
    replies: std::cell::RefCell<std::collections::VecDeque<Reply>>,
}

#[cfg(target_arch = "wasm32")]
impl Worker {
    pub fn spawn(size: (f64, f64), setup: Setup) -> Result<Self, Error> {
        let script = Script::<PlatformEngine>::new(size, &setup)?;
        Ok(Self { script: std::cell::RefCell::new(script), replies: Default::default() })
    }

    pub fn send(&self, request: Request) {
        // Requests come from the app, one at a time: the borrows are free.
        if let (Ok(mut script), Ok(mut replies)) = (self.script.try_borrow_mut(), self.replies.try_borrow_mut()) {
            replies.extend(script.handle(request));
        }
    }

    pub fn recv(&self, _wait: Duration) -> Option<Reply> {
        self.replies.try_borrow_mut().ok()?.pop_front()
    }

    /// Whether the script changed a project outside its work, in a Promise continuation, which
    /// the browser runs once the call into the script has returned: work then collects it.
    pub fn has_changes(&self) -> bool {
        self.script.try_borrow_mut().is_ok_and(|mut script| script.runtime.has_changes().unwrap_or(false))
    }
}
