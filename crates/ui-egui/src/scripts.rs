//! Scriptographer: PaperScript files (`.js`) run on the active document. A script sees the document
//! as a Paper.js project, and what it changes comes back as one undo step. A script with `onFrame`
//! or an interval keeps running, driven by the app's frames, until it stops or Stop Running
//! Scripts stops it; the whole run is one undo step while nothing else edits the document in
//! between. Each script runs on a thread of its own (`vectorcraft_scriptographer::worker`): the app
//! sends it its work with the document as it is, waits a moment for what it changed, and goes on
//! when it takes longer. Edits made in the meantime win over the script's. A script works in every
//! open document, each one a project of its own and the active one its `project`: it goes on when
//! another document is active, and when one of its documents closes. Running a script leaves the
//! others running; running one that runs starts it anew. A script ends once nothing keeps it
//! running, and stopping one calls its `onStop` first. Each running tool script has its button at
//! the end of the Tools panel's rail, until it stops. A script's dialogs (`Dialog.prompt`…) show
//! as app dialogs while it waits, its palettes (`new Palette`) as floating panels while it runs.
//!
//! `ui.scriptographerRun {path?}` runs a script (without a path it asks for the file),
//! `ui.scriptographerStop` stops the running ones and `ui.scriptographerEvaluate {code}` runs a line in the
//! console's own project, which lives as long as the app. Everything scripts print and every error
//! goes to the log the Scriptographer Console panel shows; the last line also shows in the status bar.
//! The scripts folders (`UiState::scriptographer_folders`) are what the Scriptographer panel lists:
//! the Examples, sealed, and on the first run "My Scripts" ([`set_up_script_folders`]). A script's
//! view is the first artboard, so `view.bounds` is its size.

#[cfg(target_arch = "wasm32")]
use std::cell::RefCell;
use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
#[cfg(target_arch = "wasm32")]
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use craft::ui::dialog::{Dialog, DialogId, DialogResult, DialogStack, StackDialog, dialog_id};
use craft::ui::runtime::focus::Initial;
use craft_geom::{Affine, Point};
use serde_json::{Value, json};
use vectorcraft_doc::{Document, NodeId, Selection};
use vectorcraft_scriptographer::overlay::{Image, Overlay, View};
use vectorcraft_scriptographer::worker::{Pointer, Reply, Request, Work, Worker};
use vectorcraft_scriptographer::{Action, DocumentFile, Key, Modifiers, MouseEvent, OpenDocument, PaletteEvent, Selected, Setup};
use vectorcraft_tools::Cursor;
use web_time::Instant;

use craft::host::PickRequest;

use crate::VectorcraftApp;
use crate::dialogs::scriptographer_script as dialog;
use crate::file_asks::{self, Owner};
use crate::i18n::LangExt as _;
use crate::state::ScriptFolder;

/// Script files.
const EXTS: &[&str] = &["js", "pjs"];

/// How long the app waits for a script it runs before it goes on, and the script with it.
const RUN_WAIT: Duration = Duration::from_secs(2);

/// How long a frame waits for the scripts' replies to the work it sends them: an animation's
/// changes show in the frame that asked for them, unless the script takes longer, when they show
/// in a later one, which doesn't wait for them.
const FRAME_WAIT: Duration = Duration::from_millis(100);
/// How long a script works on before the app asks whether to wait for it, in seconds.
const NOT_RESPONDING: f64 = 5.0;

/// How many log lines are kept.
pub(crate) const LOG_LINES: usize = 1000;

/// How far into the scripts folder the panel looks, and how many entries it lists at most.
const MAX_DEPTH: usize = 8;
pub(crate) const MAX_ENTRIES: usize = 5000;

/// The scripts that keep running, the console, and what they printed.
#[derive(Default)]
pub struct Scripts {
    running: Vec<Running>,
    /// The console's runtime, made on its first line.
    console: Option<Running>,
    log: Vec<LogLine>,
    /// The scripts folder as last listed, with the folder it lists. Dropped when the app comes to
    /// the front, as scripts may have been added, renamed or edited elsewhere meanwhile.
    tree: Option<(Vec<ScriptFolder>, Vec<Entry>)>,
    /// A script or folder just created, for the panel to select.
    created: Option<PathBuf>,
    /// Whether the app had the focus at the last frame.
    focused: bool,
    /// The pointer events for the tool script this frame, and the document they're on.
    pointer: Option<(u64, Vec<Pointer>)>,
    /// The open documents as of the last frame (`DocState::uid`), to tell the scripts which closed.
    documents: Vec<u64>,
    /// The active document as of the last frame, to tell the scripts when the user switches.
    active: Option<u64>,
    /// Its view on the canvas as of the last frame, which the scripts' draw handlers draw for.
    view: Option<View>,
    /// The scripts folders whose `__init__` scripts ran.
    initialized: Option<Vec<ScriptFolder>>,
    /// The running tool script whose tool is the active tool, by its id: the canvas then sends it
    /// its pointer events.
    tool: Option<u64>,
    /// Whether the user is dragging with the tool script: from the button going down to it going up.
    dragging: bool,
    /// The keys typed on the canvas that wait for the scripts listening for them, in order.
    held: VecDeque<Held>,
    /// The formats the app exports, as the scripts list them (`Project.exportFormats`), read once.
    formats: Option<Arc<Value>>,
    /// What the user picked in the browser for a script's file dialog, by script, as the picker
    /// answers, later (the web: [`pick`]).
    #[cfg(target_arch = "wasm32")]
    picked: Rc<RefCell<Vec<(u64, Picked)>>>,
}

/// What the browser's picker gave a script's file dialog: nothing when the user cancelled.
#[cfg(target_arch = "wasm32")]
type Picked = Option<vectorcraft_scriptographer::Picked>;

/// A key typed on the canvas, with the text it types, while the scripts it went to answer whether
/// one prevented its default: the app then leaves it.
struct Held {
    events: Vec<egui::Event>,
    /// The ids of the scripts yet to answer.
    owing: Vec<u64>,
    prevented: bool,
}

/// A line of script output.
pub struct LogLine {
    pub text: String,
    pub error: bool,
}

/// A folder or script in the scripts folder.
#[derive(Clone)]
pub struct Entry {
    pub name: String,
    pub path: PathBuf,
    pub kind: EntryKind,
}

#[derive(Clone)]
pub enum EntryKind {
    Folder(Vec<Entry>),
    /// A script; `tool` when it defines mouse or key handlers, which makes it a tool.
    Script {
        tool: bool,
    },
}

/// A script that runs, on its thread.
struct Running {
    /// Names it for the dialog it waits on.
    id: u64,
    /// The file name, for messages.
    name: String,
    /// The file it runs, if any (not for the console).
    path: Option<PathBuf>,
    worker: Worker,
    /// The app's clock when it started, in seconds: its pointer events' times count from it.
    started: f64,
    /// Each document after the script's last change in it (`DocState::uid`): while it is still the
    /// document, the next change there adds to the same undo step.
    last: Vec<(u64, Arc<Document>)>,
    /// What started its current undo step, and the step's name ([`step_label`]).
    step: Option<Kind>,
    label: String,
    /// Whether the user holds the pointer pressed in its tool or a palette's canvas: what it does
    /// up to the release is one undo step.
    dragging: bool,
    /// The cursor its tool asks for (`tool.cursor`), a name of Scriptographer's.
    cursor: Option<String>,
    /// Whether the script made a tool: it then has its button in the Tools panel's rail.
    tool: bool,
    /// Whether its tool handles keys: it then gets the keys typed on the canvas before the app.
    keys: bool,
    /// Whether it was told last that its tool is the active tool ([`Scripts::tool`]).
    activated: bool,
    /// When it next needs a frame, as its last work said: when its next timer is due (`onFrame`,
    /// intervals). The runtime keeps its own clock and says how long until then.
    wake: Option<Instant>,
    /// Whether it defines effects, as its last work said: they draw in a frame once the document
    /// changed.
    effects: bool,
    /// The document as the script last had it.
    seen: Option<Arc<Document>>,
    /// Its selection as the script's last work had it.
    selection: Option<Selection>,
    /// The document its last work went to (`DocState::uid`).
    uid: Option<u64>,
    /// The work it was sent and hasn't finished.
    busy: Option<Kind>,
    /// Since when, on the app's clock, it has been working without a break, or since the user
    /// last chose to wait for it.
    busy_since: Option<f64>,
    /// Whether the app asks whether to wait for it, or stop it.
    unresponsive: bool,
    /// The work waiting to be sent: pointer events while it works.
    queued: VecDeque<Queued>,
    /// The dialog it waits on (`Dialog.alert`, `confirm`, `prompt`).
    asking: Option<Asking>,
    /// Whether the user cancelled its last file dialog: its next one asks first, in the app's
    /// dialog, which can stop it, as a script that asks again at once would otherwise keep the
    /// user in the system's file picker, where the app's menus are out of reach.
    cancelled_pick: bool,
    /// Its palettes (`new Palette`), as they show.
    palettes: Vec<PaletteView>,
    /// Whether it listens for keys on its `document` or `window`.
    listening: bool,
    /// Its answers to the keys sent to its `document` ([`Held`]), in order, until matched.
    answers: VecDeque<bool>,
    /// What its draw handlers last drew, if anything.
    overlay: Option<Drawn>,
    /// What it asked of the documents in its work, by the ids its answers name: the app does it
    /// once the work is done ([`perform`]).
    actions: Vec<(u64, Action)>,
}

/// What a script's draw handlers drew in the document `uid`, as it was then with its selection, and
/// its texture once shown.
struct Drawn {
    uid: u64,
    doc: Arc<Document>,
    selection: Selection,
    overlay: Overlay,
    texture: Option<egui::TextureHandle>,
}

/// Work waiting to be sent to a script, and whether it goes on with the undo step before: a drag
/// of a palette's value after its first.
struct Queued {
    work: Work,
    continues: bool,
}

impl From<Work> for Queued {
    fn from(work: Work) -> Self {
        Queued { work, continues: false }
    }
}

/// A script's palette, as it shows.
#[derive(Clone)]
struct PaletteView {
    id: u64,
    title: String,
    /// As the script describes them, values included, and folds and set values as the user left
    /// them.
    components: Vec<Value>,
    /// The values by name, as the palette shows them.
    values: serde_json::Map<String, Value>,
    /// What its canvases drew, by name: waiting to be shown, and as shown.
    drawn: Vec<(String, Image)>,
    textures: Vec<(String, egui::TextureHandle)>,
}

/// A script's dialog: its question, and whether it shows (it waits while another dialog is open).
struct Asking {
    question: Value,
    shown: bool,
    /// Whether the file picker it asked for is open: it answers when it closes.
    picking: bool,
}

/// What a script's work is, while it does it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Execute,
    Frame,
    Mouse,
    Key,
    Palette,
    Activate,
    Handler,
    Stop,
    Switch,
    Draw,
    Settle,
    /// An answer to a dialog, on the web.
    #[cfg(target_arch = "wasm32")]
    Answer,
}

impl Scripts {
    /// Whether a script has timers or effects, or is working (not waiting on a dialog).
    #[cfg(test)]
    pub fn is_running(&self) -> bool {
        self.running.iter().chain(&self.console).any(|s| s.wake.is_some() || s.effects || (s.busy.is_some() && s.asking.is_none()))
    }

    /// Whether a script is still working on what it was sent (not waiting on a dialog).
    #[cfg(test)]
    pub fn is_working(&self) -> bool {
        self.running.iter().chain(&self.console).any(|s| s.busy.is_some() && s.asking.is_none())
    }

    /// What the running scripts' draw handlers last drew.
    #[cfg(test)]
    pub fn drawn(&self) -> Vec<Overlay> {
        self.running.iter().filter_map(|s| s.overlay.as_ref().map(|d| d.overlay.clone())).collect()
    }

    /// How long until a script needs a frame, in seconds: none while one works (not waiting on a
    /// dialog), whose replies each frame takes, else until its next timer is due.
    pub(crate) fn next_frame(&self) -> Option<f64> {
        let now = Instant::now();
        let wait = |s: &Running| {
            if s.busy.is_some() && s.asking.is_none() { Some(0.0) } else { s.wake.map(|wake| wake.saturating_duration_since(now).as_secs_f64()) }
        };
        self.running.iter().chain(&self.console).filter_map(wait).reduce(f64::min)
    }

    /// The files of the running tool scripts, in the order they ran: each has its button.
    pub fn tools(&self) -> impl Iterator<Item = &Path> {
        self.running.iter().filter(|s| s.tool).filter_map(|s| s.path.as_deref())
    }

    /// The tool script whose tool is the active tool.
    pub fn active_tool(&self) -> Option<&Path> {
        self.running.iter().find(|s| Some(s.id) == self.tool).and_then(|s| s.path.as_deref())
    }

    /// Whether the user is dragging with the active tool script, which changes the document on
    /// every step, as the app's tools do in an interaction.
    pub(crate) fn is_dragging(&self) -> bool {
        self.dragging && self.active_tool().is_some()
    }

    /// Makes the tool of the running tool script `path` the active tool, or without one, the
    /// newest tool script's. Returns whether there is one. The scripts learn whose tool the user
    /// picked or left with their next work ([`pump`]).
    pub fn select_tool(&mut self, path: Option<&Path>) -> bool {
        let tool = self.running.iter().rev().find(|s| s.tool && path.is_none_or(|path| s.path.as_deref() == Some(path)));
        self.tool = tool.map(|s| s.id).or(self.tool);
        tool.is_some()
    }

    /// Lets the active tool go when its script stopped: the app's own tool is the active one again.
    fn tidy(&mut self) {
        if !self.running.iter().any(|s| Some(s.id) == self.tool) {
            self.tool = None;
        }
    }

    /// Makes the app's own tools active again: the canvas no longer sends pointer events to the
    /// tool script, whose button stays.
    pub fn deselect_tool(&mut self) {
        self.tool = None;
    }

    /// The files of the running scripts.
    pub fn running_paths(&self) -> BTreeSet<PathBuf> {
        self.running.iter().filter_map(|s| s.path.clone()).collect()
    }

    pub fn log(&self) -> &[LogLine] {
        &self.log
    }

    pub fn clear_log(&mut self) {
        self.log.clear();
    }

    fn push_log(&mut self, text: String, error: bool) {
        self.log.push(LogLine { text, error });
        if self.log.len() > LOG_LINES {
            self.log.drain(..self.log.len() - LOG_LINES);
        }
    }

    /// The scripts in the shown `folders`, each one a root under its name, listed again when
    /// `reload` or when the folders changed.
    pub fn tree(&mut self, folders: &[ScriptFolder], reload: bool) -> &[Entry] {
        if reload || self.tree.as_ref().is_none_or(|(listed, _)| listed != folders) {
            let mut count = 0;
            let roots = folders
                .iter()
                .filter(|f| f.visible && Path::new(&f.path).is_dir())
                .map(|f| {
                    let path = PathBuf::from(&f.path);
                    Entry { name: f.name.clone(), kind: EntryKind::Folder(list(&path, 1, &mut count)), path }
                })
                .collect();
            self.tree = Some((folders.to_vec(), roots));
        }
        self.tree.as_ref().map_or(&[], |(_, entries)| entries)
    }

    /// Lists the scripts folders again when they show next.
    pub(crate) fn forget_tree(&mut self) {
        self.tree = None;
    }

    /// The script or folder just created, once.
    pub(crate) fn take_created(&mut self) -> Option<PathBuf> {
        self.created.take()
    }
}

/// The folders and scripts in `folder`, folders first, each sorted by name.
fn list(folder: &Path, depth: usize, count: &mut usize) -> Vec<Entry> {
    let Ok(read) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut entries: Vec<Entry> = read
        .filter_map(Result::ok)
        .filter_map(|e| {
            let path = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            // Hidden files, and the `__init__` scripts that run by themselves, don't show.
            if name.starts_with('.') || name.starts_with("__") || *count >= MAX_ENTRIES {
                return None;
            }
            *count += 1;
            if path.is_dir() {
                let children = if depth < MAX_DEPTH { list(&path, depth + 1, count) } else { Vec::new() };
                Some(Entry { name, path, kind: EntryKind::Folder(children) })
            } else if path.extension().is_some_and(|e| EXTS.iter().any(|x| e.eq_ignore_ascii_case(x))) {
                let tool = std::fs::read_to_string(&path).is_ok_and(|source| is_tool(&source));
                Some(Entry { name, path, kind: EntryKind::Script { tool } })
            } else {
                None
            }
        })
        .collect();
    entries.sort_by(|a, b| {
        let folder = |e: &Entry| !matches!(e.kind, EntryKind::Folder(_));
        (folder(a), a.name.to_lowercase()).cmp(&(folder(b), b.name.to_lowercase()))
    });
    entries
}

/// The `__init__` scripts in `folder` and the folders in it, sorted by name, among the first
/// [`MAX_ENTRIES`] entries, as the panel lists them.
fn init_scripts(folder: &Path, depth: usize, count: &mut usize) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = read.filter_map(Result::ok).map(|e| e.path()).collect();
    paths.sort();
    let mut found = Vec::new();
    for path in paths {
        if *count >= MAX_ENTRIES {
            break;
        }
        *count += 1;
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if path.is_dir() && !name.starts_with('.') && depth < MAX_DEPTH {
            found.extend(init_scripts(&path, depth + 1, count));
        } else if name.starts_with("__init__") && path.extension().is_some_and(|e| EXTS.iter().any(|x| e.eq_ignore_ascii_case(x))) {
            found.push(path);
        }
    }
    found
}

/// Whether a script is a tool: it defines mouse or key handlers, or uses `tool`, the test
/// PaperScript makes before giving a script its tool.
pub fn is_tool(source: &str) -> bool {
    const HANDLERS: [&str; 6] = ["onMouseDown", "onMouseUp", "onMouseDrag", "onMouseMove", "onKeyDown", "onKeyUp"];
    source.contains("tool.") || HANDLERS.iter().any(|h| source.contains(h))
}

/// `ui.scriptographerRun`: run the script at `path`, or the file the user picks. A script that is still
/// working after a moment goes on on its own: `started` instead of its result.
pub(crate) fn run(app: &mut VectorcraftApp, p: &Value) -> Result<Value, String> {
    if crate::io::is_web(app) {
        return Err("Running scripts needs the desktop app".into());
    }
    let Some(path) = p.get("path").and_then(Value::as_str).map(str::to_owned) else {
        let request = PickRequest::open("scriptographerRun").filter(tl!("Scripts"), EXTS);
        return Ok(file_asks::ask(app, request, Owner::Free, |app, picked| match picked.first_path() {
            Some(path) => run(app, &json!({ "path": path })),
            None => Ok(json!({ "cancelled": true })),
        }));
    };
    let source = std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;
    let path = PathBuf::from(&path);
    let before = app.session.doc().map_err(|e| e.to_string())?.doc.clone();
    // The others go on; the one that runs from the same file stops first, so it starts anew.
    if let Some(at) = app.scripts.running.iter().position(|s| s.path.as_deref() == Some(&path)) {
        let running = app.scripts.running.remove(at);
        end(app, running, Instant::now() + RUN_WAIT);
    }
    let mut script = start(app, file_name(&path), Some(path), source)?;
    let result = execute(app, &mut script, RUN_WAIT);
    let changed = !Arc::ptr_eq(&before, &app.session.doc().map_err(|e| e.to_string())?.doc);
    let (working, running, tool) = (script.busy.is_some(), result == Ok(true), script.tool);
    if running {
        app.scripts.running.push(script);
    }
    app.scripts.tidy();
    result?;
    if working {
        return Ok(json!({ "started": true }));
    }
    Ok(json!({ "changed": changed, "running": running, "tool": tool }))
}

/// `ui.scriptographerEvaluate {code}`: run `code` in the console's project, made on the first line.
pub(crate) fn evaluate(app: &mut VectorcraftApp, p: &Value) -> Result<Value, String> {
    let code = p.get("code").and_then(Value::as_str).ok_or("missing code")?.to_owned();
    let mut console = match app.scripts.console.take() {
        Some(console) => console,
        None => start(app, "Console".into(), None, String::new())?,
    };
    app.scripts.push_log(format!("> {code}"), false);
    let before = app.session.doc().map_err(|e| e.to_string())?.doc.clone();
    console.queued.push_back(Work::Execute(code).into());
    let result = execute(app, &mut console, RUN_WAIT);
    let changed = !Arc::ptr_eq(&before, &app.session.doc().map_err(|e| e.to_string())?.doc);
    app.scripts.console = Some(console);
    result?;
    Ok(json!({ "changed": changed }))
}

/// `ui.scriptographerStop {path?}`: stop the script at `path`, or every running script, and the
/// console's `onFrame` and intervals.
pub(crate) fn stop(app: &mut VectorcraftApp, p: &Value) -> Result<Value, String> {
    let path = p.get("path").and_then(Value::as_str).map(PathBuf::from);
    let (stopping, running): (Vec<Running>, Vec<Running>) =
        std::mem::take(&mut app.scripts.running).into_iter().partition(|s| path.is_none() || s.path == path);
    app.scripts.running = running;
    let stopped = stopping.len();
    let until = Instant::now() + RUN_WAIT;
    for script in stopping {
        end(app, script, until);
    }
    if path.is_none() {
        app.scripts.console = None;
        dialog::close_all(app);
    }
    app.scripts.tidy();
    Ok(json!({ "stopped": stopped }))
}

/// Stops `script`, its `onStop` first, waiting for it until `until`; one that waits on a dialog,
/// or still works then, stops without. Its worker goes, and its realm with it.
fn end(app: &mut VectorcraftApp, mut script: Running, until: Instant) {
    if script.asking.is_none() {
        script.queued.push_back(Work::Stop.into());
        if let Err(e) = pump(app, &mut script, false, until) {
            report(app, &script.name, &e);
        }
    }
}

/// Stops the script with id `id`, which may be stuck: unlike [`stop`], its `onStop` isn't called.
pub(crate) fn stop_script(app: &mut VectorcraftApp, id: u64) {
    app.scripts.running.retain(|s| s.id != id);
    if app.scripts.console.as_ref().is_some_and(|s| s.id == id) {
        app.scripts.console = None;
    }
    app.scripts.tidy();
}

/// Asks whether to wait for a script that has been working for [`NOT_RESPONDING`] seconds, or to
/// stop it, as browsers ask about a page that hangs, one at a time while no other dialog is open.
/// The question goes once the script is done; Wait asks again after as long.
fn not_responding(app: &mut VectorcraftApp, now: f64) {
    let open = dialog::open_not_responding_script(app);
    let any_open = app.any_dialog_open();
    let mut ask = None;
    for script in app.scripts.running.iter_mut().chain(&mut app.scripts.console) {
        if script.busy.is_none() || script.asking.is_some() {
            script.busy_since = None;
            script.unresponsive = false;
        } else if script.unresponsive {
            // Once the question closed, the user chose to wait:
            if open != Some(script.id) {
                script.busy_since = Some(now);
                script.unresponsive = false;
            }
        } else if now - *script.busy_since.get_or_insert(now) >= NOT_RESPONDING && ask.is_none() && !any_open {
            script.unresponsive = true;
            ask = Some((script.id, script.name.clone()));
        }
    }
    // The script finished, or stopped:
    if open.is_some_and(|id| !app.scripts.running.iter().chain(&app.scripts.console).any(|s| s.id == id && s.unresponsive)) {
        dialog::close_not_responding(app);
    }
    if let Some((id, name)) = ask {
        dialog::open_not_responding(app, id, &name);
    }
}

/// Calls the scripts' `handler` ([`vectorcraft_scriptographer::HANDLERS`]), where they define it.
/// A script whose handler throws stops, as one does whose frame throws.
pub(crate) fn notify(app: &mut VectorcraftApp, handler: &'static str) {
    let mut scripts = std::mem::take(&mut app.scripts.running);
    scripts.extend(app.scripts.console.take());
    let until = Instant::now() + FRAME_WAIT;
    scripts.retain_mut(|script| {
        script.queued.push_back(Work::Handler(handler).into());
        let result = pump(app, script, false, until);
        if let Err(e) = &result {
            report(app, &script.name, e);
        }
        result.is_ok()
    });
    // The console is the one without a file.
    if let Some(i) = scripts.iter().position(|s| s.path.is_none()) {
        app.scripts.console = Some(scripts.remove(i));
    }
    scripts.append(&mut app.scripts.running);
    app.scripts.running = scripts;
}

/// A script's thread, to run `source` (queued, as the first work).
fn start(app: &VectorcraftApp, name: String, path: Option<PathBuf>, source: String) -> Result<Running, String> {
    let state = app.session.doc().map_err(|e| e.to_string())?;
    let size = state.doc.artboards.first().map_or((800.0, 600.0), |a| (a.rect.width(), a.rect.height()));
    let file = path.as_ref().map(|p| p.to_string_lossy().into_owned());
    let setup = Setup {
        file,
        storage: app.ui.scriptographer_storage.clone(),
        cache: app.ui.scriptographer_cache.clone(),
        language: Some(app.ui_language().code().to_owned()),
    };
    let worker = Worker::spawn(size, setup).map_err(|e| e.to_string())?;
    let queued = if source.is_empty() { VecDeque::new() } else { VecDeque::from([Work::Execute(source).into()]) };
    static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    Ok(Running {
        id,
        name,
        path,
        worker,
        started: app.last_time,
        last: Vec::new(),
        step: None,
        label: String::new(),
        dragging: false,
        cursor: None,
        tool: false,
        keys: false,
        activated: false,
        wake: None,
        effects: false,
        seen: None,
        selection: None,
        uid: None,
        busy: None,
        queued,
        asking: None,
        cancelled_pick: false,
        busy_since: None,
        unresponsive: false,
        palettes: Vec::new(),
        listening: false,
        answers: VecDeque::new(),
        overlay: None,
        actions: Vec::new(),
    })
}

/// Runs the script's queued work, waiting at most `wait` for it. Returns whether it keeps
/// running, or reports its error.
fn execute(app: &mut VectorcraftApp, script: &mut Running, wait: Duration) -> Result<bool, String> {
    pump(app, script, false, Instant::now() + wait).inspect_err(|e| report(app, &script.name, e))
}

/// Drives the running scripts, once per frame: their queued work, timers and `onFrame` handlers
/// run, and what they changed goes back to the document.
pub(crate) fn frame(app: &mut VectorcraftApp, ctx: &egui::Context, now: f64) {
    // The Scriptographer panel says again in this frame whether its tree has the keys, if it shows.
    app.ui.scriptographer_tree_keys = false;
    #[cfg(target_arch = "wasm32")]
    for (id, picked) in std::mem::take(&mut *app.scripts.picked.borrow_mut()) {
        if let Some(script) = app.scripts.running.iter_mut().chain(&mut app.scripts.console).find(|s| s.id == id) {
            script.queued.push_back(Work::Picked(picked).into());
        }
    }
    let focused = ctx.input(|i| i.focused);
    if focused != app.scripts.focused {
        app.scripts.focused = focused;
        if focused {
            app.scripts.tree = None;
        }
        notify(app, if focused { "onAppActivate" } else { "onAppDeactivate" });
    }
    // The folders' `__init__` scripts run once a document is open, and again when the folders
    // change, as in Scriptographer.
    if app.session.active().is_some() && app.scripts.initialized.as_ref() != Some(&app.ui.scriptographer_folders) {
        let folders = app.ui.scriptographer_folders.clone();
        app.scripts.initialized = Some(folders.clone());
        let mut count = 0;
        for path in folders.iter().filter(|f| f.visible).flat_map(|f| init_scripts(Path::new(&f.path), 0, &mut count)) {
            // A failing script says so in the log.
            let _ = run(app, &json!({ "path": path.to_string_lossy() }));
        }
        notify(app, "onStartup");
    }
    // The scripts let go of the documents that closed:
    let documents: Vec<u64> = app.session.documents().iter().map(|d| d.uid).collect();
    for uid in app.scripts.documents.iter().filter(|uid| !documents.contains(uid)) {
        for script in app.scripts.running.iter().chain(&app.scripts.console) {
            script.worker.send(Request::Closed(*uid));
        }
    }
    // A switch to another document reaches the scripts as it happens: those that last worked in
    // the one left catch up with it, then all switch, so its project's `onDeactivate` and the
    // other's `onActivate` fire.
    let active = app.session.active().map(|d| d.uid);
    if let (Some(left), Some(now)) = (app.scripts.active, active)
        && left != now
    {
        let is_open = documents.contains(&left);
        for script in app.scripts.running.iter_mut().chain(&mut app.scripts.console) {
            if is_open && script.uid == Some(left) {
                script.queued.push_back(Work::Switch(left).into());
            }
            script.queued.push_back(Work::Switch(now).into());
        }
    }
    app.scripts.active = active;
    app.scripts.view = view(app, ctx);
    app.scripts.documents = documents;
    if app.scripts.running.is_empty() && app.scripts.console.is_none() {
        return;
    }
    clipboard(app, ctx);
    dialogs(app);
    let until = Instant::now() + FRAME_WAIT;
    let mut scripts = std::mem::take(&mut app.scripts.running);
    scripts.retain_mut(|script| {
        let keeps = pump(app, script, true, until).unwrap_or_else(|e| {
            report(app, &script.name, &e);
            false
        });
        if !keeps {
            app.scripts.push_log(format!("{} stopped", script.name), false);
        }
        keeps
    });
    // Scripts started by a script's frame join the list.
    scripts.append(&mut app.scripts.running);
    app.scripts.running = scripts;
    app.scripts.tidy();
    if let Some(mut console) = app.scripts.console.take() {
        if let Err(e) = pump(app, &mut console, true, until) {
            report(app, &console.name, &e);
        }
        app.scripts.console = Some(console);
    }
    not_responding(app, now);
    // Held keys wait for the scripts' answers, which each frame takes.
    let wait = if app.scripts.held.is_empty() { app.scripts.next_frame() } else { Some(0.0) };
    if let Some(wait) = wait {
        ctx.request_repaint_after(Duration::from_secs_f64(wait));
    }
}

/// Sends the script its queued work, then, in a `frame`, its frame when its next timer is due, or its effects have a document to catch up with, one at a time,
/// each with the document as it is, and applies what each one changed. Waits for its work until
/// `until`, but not for work that already outlasted an earlier frame: a script still working then
/// goes on in a later frame. Returns whether the script keeps running, or the error of the work
/// that failed. A script that nothing keeps running any more is sent [`Work::Stop`], which calls
/// its `onStop`; once that is done, it doesn't keep running.
fn pump(app: &mut VectorcraftApp, script: &mut Running, mut frame: bool, until: Instant) -> Result<bool, String> {
    let mut sent = false;
    // The document as the work sent in this frame found it:
    let mut found = None;
    loop {
        // Waiting on a dialog, or for a document to work in: nothing else until then.
        if script.asking.is_some() || app.session.active().is_none() {
            return Ok(true);
        }
        if script.busy.is_none() {
            // Its tool's turn as the active tool starts, or ends, before what it's sent next:
            let activated = app.scripts.tool == Some(script.id);
            if script.tool && script.activated != activated {
                script.activated = activated;
                script.queued.push_front(Work::Activate(activated).into());
            }
            let Queued { work, continues } = match script.queued.pop_front() {
                Some(queued) => queued,
                None => match std::mem::take(&mut frame) {
                    // On the web, its Promise continuations change its project after its work.
                    true if script.wake.is_some_and(|wake| wake <= Instant::now()) || is_behind(app, script) || script.worker.has_changes() => {
                        Work::Frame.into()
                    }
                    _ if is_drawn_stale(app, script) => Work::Draw.into(),
                    _ => return Ok(true),
                },
            };
            found = app.session.active().map(|d| d.doc.clone());
            send(app, script, work, continues)?;
            sent = true;
        }
        let Some(kind) = script.busy else {
            return Ok(true);
        };
        // Work that outlasted an earlier frame's wait isn't waited for again.
        let wait = if sent || script.busy_since.is_none() { until } else { Instant::now() };
        let Some(Done { error, tool, keys, running }) = settle(app, script, wait) else {
            return Ok(true);
        };
        if let Some(error) = error {
            return Err(error);
        }
        if kind == Kind::Stop {
            return Ok(false);
        }
        // Nothing keeps it running: it ends, its `onStop` first. The console lives as long as the app.
        if !running && script.path.is_some() && script.queued.is_empty() {
            script.queued.push_back(Work::Stop.into());
        }
        // Its effects draw in work that changes nothing; after work that changed the document they
        // draw at once, so they follow what it changes, as a drag in its tool:
        if script.effects
            && kind != Kind::Draw
            && found.take().is_some_and(|found| app.session.active().is_some_and(|d| !Arc::ptr_eq(&found, &d.doc)))
        {
            script.queued.push_back(Work::Draw.into());
        }
        if kind == Kind::Execute && tool && script.path.is_some() {
            // As Scriptographer's tool buttons: the tool script gets its button, and its tool is
            // the active tool.
            (script.tool, script.keys) = (true, keys);
            app.scripts.tool = Some(script.id);
        }
    }
}

/// Starts the undo step of `work` unless it goes on with the one before: each unit of work is a
/// step of its own, but a drag is one step from its press to its release (in the script's tool, a
/// palette's canvas, or of a palette's value: `continues`), a run of frames is one, and what the
/// script's effects draw belongs to the newest step anyway.
fn start_step(script: &mut Running, work: &Work, continues: bool) {
    let (pressed, released) = match work {
        Work::Mouse(events) => (events.iter().any(|e| e.0 == MouseEvent::Down), events.iter().any(|e| e.0 == MouseEvent::Up)),
        Work::Palette(_, PaletteEvent::Pointer { event, .. }) => (*event == MouseEvent::Down, *event == MouseEvent::Up),
        _ => (false, false),
    };
    let goes_on = match work {
        Work::Draw => true,
        Work::Frame => script.dragging || script.step == Some(Kind::Frame),
        _ => continues || script.dragging && !pressed,
    };
    if !goes_on {
        script.last.clear();
        script.step = script.busy;
        script.label = step_label(script, work);
    }
    script.dragging = (script.dragging || pressed) && !released;
}

/// The name of the undo step `work` starts: a palette's after the titled group of the component,
/// or else the palette's title, as a component's label alone says little; anything else's after
/// the script.
fn step_label(script: &Running, work: &Work) -> String {
    if let Work::Palette(id, event) = work
        && let Some(view) = script.palettes.iter().find(|p| p.id == *id)
    {
        let name = match event {
            PaletteEvent::Change(name, _)
            | PaletteEvent::Collapse(name, _)
            | PaletteEvent::Click(name)
            | PaletteEvent::Resize { name, .. }
            | PaletteEvent::Pointer { name, .. } => Some(name.as_str()),
            PaletteEvent::Close => None,
        };
        return name.and_then(|name| dialog::section_of(&view.components, name)).unwrap_or(&view.title).to_owned();
    }
    Path::new(&script.name).file_stem().map_or_else(|| script.name.clone(), |stem| stem.to_string_lossy().into_owned())
}

/// Whether the script has effects that haven't seen the active document yet.
fn is_behind(app: &VectorcraftApp, script: &Running) -> bool {
    script.effects && app.session.active().is_some_and(|d| !script.seen.as_ref().is_some_and(|seen| Arc::ptr_eq(seen, &d.doc)))
}

/// Whether the script's draw handlers drew the active document for something else than the canvas
/// shows: the view panned or zoomed since, or the user changed the document or its selection.
fn is_drawn_stale(app: &VectorcraftApp, script: &Running) -> bool {
    let (Some(drawn), Some(state)) = (&script.overlay, app.session.active()) else {
        return false;
    };
    drawn.uid == state.uid
        && (Some(drawn.overlay.view) != app.scripts.view || !Arc::ptr_eq(&drawn.doc, &state.doc) || drawn.selection != state.selection)
}

/// Sends `work` to the script, with the open documents, the active one `uid`; `continues` when it
/// goes on with the undo step before ([`Queued`]).
fn send(app: &mut VectorcraftApp, script: &mut Running, work: Work, continues: bool) -> Result<(), String> {
    let index = match &work {
        Work::Switch(uid) => app.session.documents().iter().position(|d| d.uid == *uid),
        _ => app.session.active_index(),
    };
    let index = index.ok_or("no document is open")?;
    let state = app.session.documents().get(index).ok_or("no document is open")?;
    let (uid, doc, selection) = (state.uid, state.doc.clone(), state.selection.clone());
    // The document's current layer is the project's `activeLayer`.
    let layer = state.current_layer();
    // The document's view has its active artboard, the script's `project.activeArtboard`.
    let artboard = app.views.get(index).map_or(0, |v| v.artboard);
    script.busy = Some(match &work {
        Work::Execute(_) => Kind::Execute,
        Work::Frame => Kind::Frame,
        Work::Key(..) | Work::DocumentKey(_) => Kind::Key,
        Work::Palette(..) => Kind::Palette,
        Work::Activate(_) => Kind::Activate,
        Work::Handler(_) => Kind::Handler,
        Work::Stop => Kind::Stop,
        Work::Switch(_) => Kind::Switch,
        Work::Draw => Kind::Draw,
        Work::Settle(..) => Kind::Settle,
        #[cfg(target_arch = "wasm32")]
        Work::Answer(_) | Work::Picked(_) => Kind::Answer,
        Work::Mouse(_) => Kind::Mouse,
    });
    start_step(script, &work, continues);
    let paint = &app.session.paint;
    let text = app.session.new_type_style();
    let style = vectorcraft_scriptographer::host::current_style(&paint.fill, &paint.stroke, paint.stroke_width, &text.fill);
    script.seen = Some(doc);
    script.selection = Some(selection);
    script.uid = Some(uid);
    // Its draw handlers draw for the view of the active document, the one the canvas shows:
    let view = app.scripts.view.filter(|_| app.session.active_index() == Some(index));
    let documents = app
        .session
        .documents()
        .iter()
        .map(|st| OpenDocument {
            uid: st.uid,
            doc: st.doc.clone(),
            selection: st.selection.clone(),
            file: DocumentFile { name: st.title(), path: st.path.clone(), modified: st.is_dirty() },
        })
        .collect();
    let formats = app.scripts.formats.get_or_insert_with(|| {
        let formats = app.session.execute("document.formats", &json!({})).unwrap_or_default();
        Arc::new(vectorcraft_scriptographer::export_formats(&formats))
    });
    let transform_pattern_tiles = app.session.prefs.transform_pattern_tiles;
    script.worker.send(Request::Run { uid, documents, formats: formats.clone(), artboard, style, transform_pattern_tiles, view, layer, work });
    Ok(())
}

/// How a script's work ended: its error, whether it made a tool, whether that handles keys, and
/// whether the script keeps running.
struct Done {
    error: Option<String>,
    tool: bool,
    keys: bool,
    running: bool,
}

/// Applies what the script's work changed as its replies come, until the work is done, the script
/// asks a dialog, or `until`.
fn settle(app: &mut VectorcraftApp, script: &mut Running, until: Instant) -> Option<Done> {
    let mut failed = None;
    while let Some(reply) = script.worker.recv(until.saturating_duration_since(Instant::now())) {
        match reply {
            Reply::Changes { uid, patch, base, before, selected, effects } => {
                if let Err(e) = write_back(app, script, uid, patch, base, &before, &selected, effects) {
                    failed.get_or_insert(e);
                }
            }
            Reply::Key { prevented } => script.answers.push_back(prevented),
            Reply::Documents(asked) => script.actions.extend(asked),
            Reply::Ask(question) => {
                script.asking = Some(Asking { question, shown: false, picking: false });
                // The script waits for the answer; on the web it went on, and its work ends.
                #[cfg(not(target_arch = "wasm32"))]
                return None;
            }
            Reply::Done {
                cursor,
                canvases,
                output,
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
                artboard,
            } => {
                show_output(app, output);
                // What the script changed of its window's view and its project's active layer and
                // artboard goes back to the document's window and current layer.
                if let Some(matrix) = view.filter(|_| script.uid.is_some() && script.uid == app.session.active().map(|d| d.uid)) {
                    set_view(app, matrix);
                }
                if let (Some(layer), Some(uid)) = (layer, script.uid)
                    && let Err(e) = run_in(app, uid, "layer.setCurrent", json!({ "id": layer.0 }))
                {
                    failed.get_or_insert(e);
                }
                if let (Some(id), Some(uid)) = (artboard, script.uid) {
                    show_artboard(app, uid, id);
                }
                script.busy = None;
                // Counted from now: the runtime says how many milliseconds until its next turn.
                script.wake = wake.and_then(|ms| Duration::try_from_secs_f64(ms.max(0.0) / 1000.0).ok()).map(|wait| Instant::now() + wait);
                script.effects = effects;
                script.listening = listening;
                // As the script left the document, its changes applied:
                script.overlay = match (overlay, script.uid, &script.seen, &script.selection) {
                    (Some(overlay), Some(uid), Some(doc), Some(selection)) => {
                        Some(Drawn { uid, doc: doc.clone(), selection: selection.clone(), overlay, texture: None })
                    }
                    _ => None,
                };
                show_palettes(script, palettes);
                for (id, name, image) in canvases {
                    if let Some(view) = script.palettes.iter_mut().find(|p| p.id == id) {
                        view.drawn.retain(|(other, _)| *other != name);
                        view.drawn.push((name, image));
                    }
                }
                script.cursor = cursor;
                // What it asked of the documents is done now that its changes are, and it goes on
                // as the answers reach it.
                for (id, action) in std::mem::take(&mut script.actions) {
                    let answer = perform(app, script, &action);
                    script.queued.push_back(Work::Settle(id, answer).into());
                }
                return Some(Done { error: error.or(failed), tool, keys, running });
            }
        }
    }
    None
}

/// Puts the palettes the script reports as new or changed in the ones it shows.
fn show_palettes(script: &mut Running, palettes: Vec<Value>) {
    for palette in palettes {
        let Some(id) = palette["id"].as_u64() else {
            continue;
        };
        let components = palette["components"].as_array().cloned().unwrap_or_default();
        let values = dialog::values_of(&components);
        let title = palette["title"].as_str().unwrap_or_default().to_owned();
        match script.palettes.iter_mut().find(|p| p.id == id) {
            Some(view) => (view.title, view.components, view.values) = (title, components, values),
            None => script.palettes.push(PaletteView { id, title, components, values, drawn: Vec::new(), textures: Vec::new() }),
        }
    }
}

/// The scripts' palettes, as floating dialogs that leave the keyboard where it is: what the user
/// changes goes into the palette at once, and to the script as work. The close box gives the script
/// the close, which closes the palette. A palette closes with its script.
pub(crate) fn palettes(app: &mut VectorcraftApp, ctx: &egui::Context) {
    let Some(host) = app.dialogs() else {
        return;
    };
    let shown: Vec<DialogId> =
        app.scripts.running.iter().chain(&app.scripts.console).flat_map(|s| s.palettes.iter().map(move |p| palette_id(s.id, p.id))).collect();
    let mut events = Vec::new();
    host.with(|h| {
        for d in h.open_dialogs() {
            if d.key.as_deref() == Some(PALETTE_KIND) && !shown.contains(&d.id) {
                h.cancel_by_id(ctx, d.id);
                let _ = h.take_by_id::<PaletteWindow>(d.id);
            }
        }
        for script in app.scripts.running.iter_mut().chain(&mut app.scripts.console) {
            for view in &mut script.palettes {
                for (name, image) in std::mem::take(&mut view.drawn) {
                    let pixels = egui::ColorImage::from_rgba_premultiplied([usize::from(image.width()), usize::from(image.height())], image.rgba());
                    let texture = ctx.load_texture(format!("scriptographer-canvas-{name}"), pixels, egui::TextureOptions::LINEAR);
                    view.textures.retain(|(other, _)| *other != name);
                    view.textures.push((name, texture));
                }
                let id = palette_id(script.id, view.id);
                let Some(window) = h.get_mut_by_id::<PaletteWindow>(id) else {
                    let place = palette_place(script.path.as_deref().unwrap_or(Path::new(&script.name)), &view.title);
                    h.open(PaletteWindow { id, view: view.clone(), events: Vec::new(), laid: Vec::new(), open: true, place });
                    continue;
                };
                for (event, continues) in std::mem::take(&mut window.events) {
                    as_shown(view, &event);
                    events.push((script.id, view.id, event, continues));
                }
                window.view = view.clone();
            }
        }
    });
    for (script, palette, event, continues) in events {
        if let Some(script) = app.scripts.running.iter_mut().chain(&mut app.scripts.console).find(|s| s.id == script) {
            if event == PaletteEvent::Close {
                script.palettes.retain(|p| p.id != palette);
            }
            script.queued.push_back(Queued { work: Work::Palette(palette, event), continues });
        }
        ctx.request_repaint();
    }
}

/// What the palette `view` shows of what the user did, `event`, which the script doesn't report
/// back: the value they set, no longer mixed, or a fold.
fn as_shown(view: &mut PaletteView, event: &PaletteEvent) {
    match event {
        PaletteEvent::Change(name, value) => {
            view.values.insert(name.clone(), value.clone());
            dialog::set_shown(&mut view.components, name, "mixed", json!(false));
        }
        PaletteEvent::Collapse(name, collapsed) => dialog::set_shown(&mut view.components, name, "collapsed", json!(collapsed)),
        _ => {}
    }
}

/// The key of a script's palette.
pub const PALETTE_KIND: &str = "scriptographerPalette";

/// Where the palette `title` of the script `file` is kept: it opens where the user last left it.
fn palette_place(file: &Path, title: &str) -> craft::ui::runtime::memory::SaveKey {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    (file, title).hash(&mut hasher);
    craft::ui::runtime::memory::SaveKey::named(format!("vectorcraft_scriptographer.palette_{:016x}", hasher.finish()))
}

/// The dialog id of the palette `palette` of the script `script`.
fn palette_id(script: u64, palette: u64) -> DialogId {
    dialog_id((PALETTE_KIND, script, palette))
}

/// A script's palette on the dialog host. Its body has no app, so it keeps what the user did for
/// [`palettes`] to take. Fields: `title`, and `values` by name; automation sets a value by its
/// component's name, clicks a button or menu entry with `click` (its name), and closes the palette
/// with `close`.
struct PaletteWindow {
    id: DialogId,
    view: PaletteView,
    /// What the user did, and whether each goes on with the undo step before ([`Queued`]).
    events: Vec<(PaletteEvent, bool)>,
    /// The size each canvas was laid out at, by name, as the script was told.
    laid: Vec<(String, (f64, f64, f64))>,
    open: bool,
    /// Where its place is kept, by its script's file and its title.
    place: craft::ui::runtime::memory::SaveKey,
}

impl StackDialog for PaletteWindow {
    type Result = ();

    fn id(&self) -> DialogId {
        self.id
    }

    fn instance(&self) -> Option<DialogId> {
        Some(self.id)
    }

    fn key(&self) -> Option<&str> {
        Some(PALETTE_KIND)
    }

    fn modeless(&self) -> bool {
        true
    }

    fn show(&mut self, ui: &mut egui::Ui, _: &DialogStack) -> Option<DialogResult<()>> {
        use craft::ui::contract::{Bind, Props as _, Show as _, ShowContainer as _, Trigger};
        use craft::ui::menu::{Menu, MenuItem};
        let place = self.place.clone();
        let PaletteWindow { view, open, .. } = self;
        let view = &*view;
        let shown =
            Dialog::new(view.title.clone()).modeless().initial_focus(Initial::Keep).remember(place).opened(Bind::bound(open)).show(ui, |ui, _| {
                let mut edits = Vec::new();
                // Its menu entries, in a menu at its top.
                let entries: Vec<&Value> = view.components.iter().filter(|c| dialog::is_menu(c) && c["visible"].as_bool() != Some(false)).collect();
                if !entries.is_empty() {
                    let label = tl!("Palette menu");
                    let button = craft::ui::buttons::IconButton::new(craft::behavior::IconId::new("menu")).label(label).tooltip(label).show(ui);
                    Menu::new(label).opened_by(&button.response, Trigger::Click).show(ui, |ui, _| {
                        for c in &entries {
                            if c["type"] == "menu-separator" {
                                craft::ui::display::Divider::horizontal().show(ui);
                                continue;
                            }
                            let label = c["label"].as_str().map_or_else(|| dialog::text(&c["value"]), str::to_owned);
                            let enabled = c["enabled"].as_bool().unwrap_or(true);
                            if MenuItem::new(label).enabled(enabled).show(ui).ran
                                && let Some(name) = c["name"].as_str()
                            {
                                edits.push(dialog::Edit::Click(name.to_owned()));
                            }
                        }
                    });
                }
                edits.extend(dialog::components_shown(ui, &view.components, &view.values, &view.textures));
                edits
            });
        // The body can run twice in a pass (measure, then paint): the last run's edits count.
        for edit in shown.inner.unwrap_or_default() {
            let (event, continues) = match edit {
                dialog::Edit::Value(name, value, continues) => (PaletteEvent::Change(name, value), continues),
                dialog::Edit::Click(name) => (PaletteEvent::Click(name), false),
                dialog::Edit::Collapse(name, collapsed) => (PaletteEvent::Collapse(name, collapsed), false),
                // A canvas laid out anew tells the script its size, once.
                dialog::Edit::Laid(name, width, height, pixel_ratio) => {
                    if self.laid.iter().any(|(other, size)| *other == name && *size == (width, height, pixel_ratio)) {
                        continue;
                    }
                    self.laid.retain(|(other, _)| *other != name);
                    self.laid.push((name.clone(), (width, height, pixel_ratio)));
                    (PaletteEvent::Resize { name, width, height, pixel_ratio }, false)
                }
                dialog::Edit::Pointer(name, event, point, modifiers, count) => {
                    (PaletteEvent::Pointer { name, event, point, modifiers, count }, false)
                }
            };
            as_shown(&mut self.view, &event);
            self.events.push((event, continues));
        }
        // The close box gives the script the close; the palette closes when the script lets it go.
        if shown.output.closed.is_some() {
            self.open = true;
            self.events.push((PaletteEvent::Close, false));
        }
        None
    }

    fn json_fields(&self) -> Option<Value> {
        Some(json!({ "title": self.view.title, "values": self.view.values }))
    }

    fn set_json_field(&mut self, _: &egui::Context, field: &str, value: Value) -> Result<(), String> {
        let component = |name: &str| dialog::find(&self.view.components, name);
        let event = match (field, value) {
            ("close", Value::Bool(true)) => PaletteEvent::Close,
            ("click", Value::String(name)) => match component(&name).and_then(|c| c["type"].as_str()) {
                Some("button" | "menu-entry") => PaletteEvent::Click(name),
                _ => return Err(format!("no button or menu entry {name}")),
            },
            (name, value) if component(name).is_some() => PaletteEvent::Change(name.to_owned(), value),
            (field, _) => return Err(format!("no field {field}")),
        };
        as_shown(&mut self.view, &event);
        self.events.push((event, false));
        Ok(())
    }
}

/// Answers the scripts that read or write the system clipboard (`navigator.clipboard`) at once,
/// with no dialog. Text goes there as a text field copies it, so Paste takes it as another app's.
fn clipboard(app: &mut VectorcraftApp, ctx: &egui::Context) {
    let asked: Vec<(u64, Value)> = app
        .scripts
        .running
        .iter()
        .chain(&app.scripts.console)
        .filter_map(|script| {
            script
                .asking
                .as_ref()
                .filter(|a| a.question["type"].as_str().is_some_and(|t| t.starts_with("clipboard")))
                .map(|a| (script.id, a.question.clone()))
        })
        .collect();
    for (id, question) in asked {
        let answer = match question["type"].as_str() {
            Some("clipboardRead") => json!({ "text": app.system_clipboard_text() }),
            _ => {
                ctx.copy_text(question["text"].as_str().unwrap_or_default().to_owned());
                json!({})
            }
        };
        if let Some(script) = app.scripts.running.iter_mut().chain(&mut app.scripts.console).find(|s| s.id == id) {
            reply(script, answer);
        }
    }
}

/// Shows the dialogs scripts wait on, one at a time while no other dialog is open, gives the
/// scripts what the user answered in them, and answers a dialog that closed without OK as Cancel
/// would. The file dialogs are the app's file pickers.
fn dialogs(app: &mut VectorcraftApp) {
    let answers = dialog::take_answers(app);
    if let Some((id, value)) = answers.answered {
        answer(app, id, value);
    }
    if let Some(id) = answers.stop {
        stop_script(app, id);
    }
    match answers.file {
        Some((id, _, dialog::FileAnswer::Stop)) => stop_script(app, id),
        Some((id, question, dialog::FileAnswer::Choose)) => choose(app, id, &question),
        None => {}
    }
    let open = dialog::open_script(app);
    let busy = app.any_dialog_open();
    // A picker answers as it closes ([`choose`]), but one cancelled closes without an answer.
    let picks_waiting = app.file_asks.asking();
    let mut show = None;
    for script in app.scripts.running.iter_mut().chain(&mut app.scripts.console) {
        let Some(asking) = &mut script.asking else {
            continue;
        };
        if asking.picking && picks_waiting {
            continue;
        }
        if asking.shown && open != Some(script.id) {
            script.cancelled_pick = is_pick(&asking.question);
            let cancelled = dialog::cancelled(&asking.question);
            reply(script, cancelled);
        } else if !asking.shown && show.is_none() && !busy {
            asking.shown = true;
            show = Some((script.id, asking.question.clone(), script.cancelled_pick));
        }
    }
    match show {
        // On the web, browsers show their pickers only in a click, which Choose… is.
        Some((id, question, asks_first)) if is_pick(&question) && (asks_first || cfg!(target_arch = "wasm32")) => ask_to_pick(app, id, &question),
        Some((id, question, _)) if is_pick(&question) => choose(app, id, &question),
        Some((id, question, _)) => dialog::open(app, id, &question),
        None => {}
    }
}

/// Whether `question` is for a file dialog: a script's file pickers and `Dialog`'s.
fn is_pick(question: &Value) -> bool {
    matches!(question["type"].as_str(), Some("openFile" | "openFiles" | "saveFile" | "chooseDirectory"))
}

/// The app's dialog whose Choose… shows the picker the script `id` asks for in `question`
/// ([`dialog::FileQuestion`]), and whose Stop stops the script. Cancel answers it as cancelled
/// ([`dialogs`]).
fn ask_to_pick(app: &mut VectorcraftApp, id: u64, question: &Value) {
    let name = app.scripts.running.iter().chain(&app.scripts.console).find(|s| s.id == id).map(|s| s.name.clone()).unwrap_or_default();
    dialog::open_file(app, id, &name, question);
}

/// The script `id`, while it waits on a dialog.
fn asking(app: &mut VectorcraftApp, id: u64) -> Option<&mut Running> {
    app.scripts.running.iter_mut().chain(&mut app.scripts.console).find(|s| s.id == id && s.asking.is_some())
}

/// Shows the browser's picker the script `id` asks for in `question`, in the click on Choose…: what
/// the user picks reaches the script as its next work ([`frame`]).
#[cfg(target_arch = "wasm32")]
fn choose(app: &mut VectorcraftApp, id: u64, question: &Value) {
    if let Some(script) = asking(app, id) {
        script.asking = None;
    }
    let picked = app.scripts.picked.clone();
    let done: Box<dyn FnOnce(Picked)> = Box::new(move |file| picked.borrow_mut().push((id, file)));
    match app.services.script_pick.as_mut() {
        Some(pick) => pick(question, done),
        None => done(None),
    }
}

/// Shows the file picker the script `id` asks for in `question`, starting from its `path`, with
/// its file types. The path picked answers it (the paths, for several files); a picker closed
/// without one answers it as cancelled, and the script's next file dialog asks first.
#[cfg(not(target_arch = "wasm32"))]
fn choose(app: &mut VectorcraftApp, id: u64, question: &Value) {
    let Some(script) = asking(app, id) else {
        return;
    };
    if let Some(asking) = &mut script.asking {
        (asking.shown, asking.picking) = (true, true);
    }
    let several = question["type"] == "openFiles";
    let asked = file_asks::ask(app, pick_request(question), Owner::Free, move |app, picked| {
        let paths = picked.paths();
        let value = if several { (!paths.is_empty()).then(|| json!(paths)) } else { paths.first().map(|p| json!(p)) };
        match value {
            Some(value) => answer(app, id, value),
            None => cancel_pick(app, id),
        }
        Ok(Value::Null)
    });
    // No file service to ask:
    if asked.is_null() {
        cancel_pick(app, id);
    }
}

/// The picker the script asks for in `question`: its kind, the folder and name to start from (its
/// `path`: a folder, or a file in one) and its file types; one without extensions shows every file.
#[cfg(not(target_arch = "wasm32"))]
fn pick_request(question: &Value) -> PickRequest {
    const PURPOSE: &str = "scriptographerScript";
    let mut request = match question["type"].as_str() {
        Some("openFiles") => PickRequest::open_many(PURPOSE),
        Some("saveFile") => PickRequest::save(PURPOSE),
        Some("chooseDirectory") => PickRequest::folder(PURPOSE),
        _ => PickRequest::open(PURPOSE),
    };
    match question["path"].as_str().map(PathBuf::from) {
        Some(path) if path.is_dir() => request = request.directory(path),
        Some(path) => {
            if let Some(folder) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                request = request.directory(folder);
            }
            // A name to suggest, for a file to save.
            if let Some(name) = path.file_name().filter(|_| question["type"] == "saveFile") {
                request = request.file_name(name.to_string_lossy());
            }
        }
        None => {}
    }
    for filter in question["filters"].as_array().into_iter().flatten() {
        let (Some(name), Some(exts)) = (filter[0].as_str(), filter[1].as_array()) else {
            continue;
        };
        let exts: Vec<&str> = exts.iter().filter_map(Value::as_str).collect();
        request = request.filter(name, &exts);
    }
    request
}

/// Answers the file dialog the script `id` waits on as cancelled: its next one asks first.
#[cfg(not(target_arch = "wasm32"))]
fn cancel_pick(app: &mut VectorcraftApp, id: u64) {
    if let Some(script) = asking(app, id) {
        script.cancelled_pick = true;
        let cancelled = script.asking.as_ref().map_or(Value::Null, |a| dialog::cancelled(&a.question));
        reply(script, cancelled);
    }
}

/// The user's answer to the dialog the script `id` waits on.
pub(crate) fn answer(app: &mut VectorcraftApp, id: u64, answer: Value) {
    if let Some(script) = asking(app, id) {
        script.cancelled_pick = false;
        reply(script, answer);
    }
}

/// Gives `script` the answer to the dialog it asked: on desktop, where it waits for it; on the
/// web, where it went on, as its next work, with the document as it is then.
fn reply(script: &mut Running, answer: Value) {
    #[cfg(not(target_arch = "wasm32"))]
    script.worker.send(Request::Answer(answer));
    #[cfg(target_arch = "wasm32")]
    script.queued.push_back(Work::Answer(answer).into());
    script.asking = None;
}

/// A script's file name, for messages.
fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or(path.as_os_str()).to_string_lossy().into_owned()
}

/// Sends a pointer event on the canvas to the active tool script. Returns whether there is one,
/// which then has the event instead of the app's tool. Each drag is one undo step.
pub(crate) fn pointer(app: &mut VectorcraftApp, ev: &vectorcraft_tools::PointerEvent) -> bool {
    use vectorcraft_tools::PointerKind;
    let Some(active) = app.session.active().map(|d| d.uid).filter(|_| app.scripts.active_tool().is_some()) else {
        return false;
    };
    let event = match ev.kind {
        PointerKind::Down => MouseEvent::Down,
        PointerKind::Drag | PointerKind::Move => MouseEvent::Move,
        PointerKind::Up => MouseEvent::Up,
        PointerKind::DoubleClick | PointerKind::TripleClick => return true,
    };
    match event {
        MouseEvent::Down => app.scripts.dragging = true,
        MouseEvent::Up => app.scripts.dragging = false,
        MouseEvent::Move => {}
    }
    // `cmd` is Command on macOS, Ctrl elsewhere, as Paper.js's `modifiers.command` is.
    let mac = cfg!(target_os = "macos");
    let modifiers = Modifiers { shift: ev.mods.shift, control: ev.mods.ctrl || (ev.mods.cmd && !mac), alt: ev.mods.alt, meta: ev.mods.cmd && mac };
    // The frame's events go to the script together ([`flush_pointer`]), which gives them their times.
    if app.scripts.pointer.as_ref().is_none_or(|(doc, _)| *doc != active) {
        flush_pointer(app, app.last_time, 0.0);
    }
    app.scripts.pointer.get_or_insert_with(|| (active, Vec::new())).1.push((event, (ev.pos.x, ev.pos.y), modifiers, 0.0));
    true
}

/// Sends the active tool script the pointer events of this frame, in one go: it works through them,
/// and what they changed comes back as one change of the document, as a browser draws once a
/// frame. The events get the system's times where the platform has one for each of a kind
/// ([`crate::canvas::PointerTimes`]); else they came in over the `dt` seconds before the frame's
/// time `now`, and get times spread evenly over them, the last one `now`.
pub(crate) fn flush_pointer(app: &mut VectorcraftApp, now: f64, dt: f64) {
    if let Some((_, mut events)) = app.scripts.pointer.take() {
        // A stalled frame counts a tenth of a second at most.
        let (dt, count) = (dt.clamp(0.0, 0.1), events.len() as f64);
        for (i, event) in events.iter_mut().enumerate() {
            event.3 = now - dt * (count - 1.0 - i as f64) / count;
        }
        let times = &app.pointer_times;
        for (kind, times) in [(MouseEvent::Move, &times.moves), (MouseEvent::Down, &times.downs), (MouseEvent::Up, &times.ups)] {
            let mut of_kind: Vec<&mut Pointer> = events.iter_mut().filter(|event| event.0 == kind).collect();
            // The newest events go with the newest times: the system may have seen more, outside
            // the canvas.
            if of_kind.len() <= times.len() {
                for (event, time) in of_kind.iter_mut().rev().zip(times.iter().rev()) {
                    event.3 = *time;
                }
            }
        }
        to_tool(app, [Work::Mouse(events)]);
    }
}

/// The active document's view on the canvas, which the scripts' draw handlers draw for: from the
/// document to the canvas, in points.
fn view(app: &VectorcraftApp, ctx: &egui::Context) -> Option<View> {
    let canvas = app.canvas_view()?;
    let rect = canvas.rect;
    let to_canvas = Affine::translate((-f64::from(rect.min.x), -f64::from(rect.min.y))) * canvas.affine();
    let (width, height) = (f64::from(rect.width()), f64::from(rect.height()));
    Some(View { width, height, pixel_ratio: f64::from(ctx.pixels_per_point()), matrix: to_canvas.as_coeffs() })
}

/// Shows what the scripts' draw handlers drew over the active document, where its view `canvas`
/// puts it: moved and scaled with the view as it pans and zooms, until they draw again.
pub(crate) fn paint_overlays(app: &mut VectorcraftApp, painter: &egui::Painter, canvas: &craft::behavior::CanvasView) {
    let active = app.session.active().map(|d| d.uid);
    for script in app.scripts.running.iter_mut().chain(&mut app.scripts.console) {
        let Some(drawn) = script.overlay.as_mut().filter(|d| Some(d.uid) == active) else {
            continue;
        };
        let overlay = &drawn.overlay;
        let texture = drawn.texture.get_or_insert_with(|| {
            let size = [usize::from(overlay.width()), usize::from(overlay.height())];
            let image = egui::ColorImage::from_rgba_premultiplied(size, overlay.rgba());
            painter.ctx().load_texture("script-overlay", image, egui::TextureOptions::LINEAR)
        });
        // The area drawn, in the view's points.
        let to_screen = canvas.affine() * Affine::new(overlay.view.matrix).inverse() * Affine::scale(1.0 / overlay.view.pixel_ratio);
        let (x0, y0) = (f64::from(overlay.origin.0), f64::from(overlay.origin.1));
        let (w, h) = (f64::from(overlay.width()), f64::from(overlay.height()));
        let mut mesh = egui::Mesh::with_texture(texture.id());
        for (x, y) in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)] {
            let p = to_screen * Point::new(x0 + x * w, y0 + y * h);
            let uv = egui::pos2(x as f32, y as f32);
            mesh.vertices.push(egui::epaint::Vertex { pos: egui::pos2(p.x as f32, p.y as f32), uv, color: egui::Color32::WHITE });
        }
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(0, 2, 3);
        painter.add(mesh);
    }
}

/// Sends the keys typed on the canvas to the scripts, and holds them back from the app until those
/// answered: a key one prevented the default of goes no further, the others go on to the app's
/// shortcuts. The scripts listening on their `document` get each key as a `KeyboardEvent`, unless
/// a text field or the Scriptographer panel's tree has the keyboard; the active tool script, when it handles keys, gets the plain ones, with
/// Shift or not: keys with Cmd, Ctrl or Alt stay the app's shortcuts, and so do Space (the Hand
/// tool) and Escape. The app waits for the answers for as long as a frame waits for a script
/// ([`FRAME_WAIT`]); keys a busy script hasn't answered then wait for later frames, as do the keys
/// typed after them.
pub(crate) fn keys(app: &mut VectorcraftApp, ctx: &egui::Context, input: &mut Vec<egui::Event>) {
    // ⌘E runs the script selected in the Scriptographer panel while its tree has the keys, ahead of
    // the app's shortcuts.
    if app.ui.scriptographer_tree_keys {
        let run_key = |e: &egui::Event| matches!(e, egui::Event::Key { key: egui::Key::E, pressed: true, modifiers, .. } if modifiers.command_only());
        if input.iter().any(run_key) {
            input.retain(|e| !run_key(e) && !matches!(e, egui::Event::Key { key: egui::Key::E, pressed: false, .. }));
            if let Some(path) = app.ui.scriptographer_selection.lead.clone().filter(|p| p.is_file())
                && let Err(e) = run(app, &json!({ "path": path.to_string_lossy() }))
            {
                app.status(e);
            }
        }
    }
    // A text field, or the panel's tree since a click into it, keeps its keys from the scripts.
    let typing = craft::ui::runtime::windows::WindowHost::of(ctx).typing() || app.ui.scriptographer_tree_keys;
    let listening: Vec<u64> =
        if !typing { app.scripts.running.iter().chain(&app.scripts.console).filter(|s| s.listening).map(|s| s.id).collect() } else { Vec::new() };
    let tool = app.scripts.running.iter().find(|s| Some(s.id) == app.scripts.tool && s.keys).map(|s| s.id).filter(|_| app.session.active().is_some());
    if listening.is_empty() && tool.is_none() && app.scripts.held.is_empty() {
        return;
    }
    let events = std::mem::take(input);
    let mut kept = Vec::with_capacity(events.len());
    let mut typed = false;
    for event in events {
        match event {
            egui::Event::Key { key, physical_key, pressed, repeat, modifiers }
                if !listening.is_empty() || tool.is_some() && is_plain(key, modifiers) =>
            {
                let mut owing = listening.clone();
                if !listening.is_empty() {
                    let (name, code) = dom_key(key, physical_key.unwrap_or(key), modifiers.shift);
                    let dom = Modifiers { shift: modifiers.shift, control: modifiers.ctrl, alt: modifiers.alt, meta: modifiers.mac_cmd };
                    let work = Key { down: pressed, key: name, code, repeat, modifiers: dom };
                    for script in app.scripts.running.iter_mut().chain(&mut app.scripts.console).filter(|s| listening.contains(&s.id)) {
                        script.queued.push_back(Work::DocumentKey(work.clone()).into());
                    }
                }
                if is_plain(key, modifiers)
                    && let Some(script) = app.scripts.running.iter_mut().find(|s| Some(s.id) == tool)
                {
                    let (name, character) = paper_key(key, modifiers.shift);
                    script.queued.push_back(Work::Key(pressed, name, character, Modifiers { shift: modifiers.shift, ..Default::default() }).into());
                    owing.push(script.id);
                }
                app.scripts.held.push_back(Held { events: vec![event], owing, prevented: false });
                typed = pressed;
            }
            // The text a key types goes with it:
            egui::Event::Text(_) if typed => {
                if let Some(held) = app.scripts.held.back_mut() {
                    held.events.push(event);
                }
            }
            _ => {
                typed = false;
                kept.push(event);
            }
        }
    }
    answer_keys(app);
    // The keys answered go on, ahead of the frame's other input:
    let mut events = Vec::new();
    while app.scripts.held.front().is_some_and(|h| h.owing.is_empty()) {
        if let Some(held) = app.scripts.held.pop_front()
            && !(held.prevented && held.events.iter().any(|e| matches!(e, egui::Event::Key { pressed: true, .. })))
        {
            events.extend(held.events);
        }
    }
    events.append(&mut kept);
    *input = events;
}

/// Whether the tool script gets `key`: a plain key, with Shift or not, other than Space and Escape.
fn is_plain(key: egui::Key, modifiers: egui::Modifiers) -> bool {
    !(modifiers.command || modifiers.ctrl || modifiers.alt) && !matches!(key, egui::Key::Space | egui::Key::Escape)
}

/// Lets the scripts that owe answers to held keys work on them for up to [`FRAME_WAIT`] together,
/// and matches their answers with the keys; a script that failed or stopped owes none.
fn answer_keys(app: &mut VectorcraftApp) {
    let until = Instant::now() + FRAME_WAIT;
    let mut scripts = std::mem::take(&mut app.scripts.running);
    scripts.extend(app.scripts.console.take());
    scripts.retain_mut(|script| {
        if app.scripts.held.iter().any(|h| h.owing.contains(&script.id))
            && let Err(e) = pump(app, script, false, until)
        {
            report(app, &script.name, &e);
            return false;
        }
        // A tool script listening on its `document` too owes two answers for a key.
        for held in &mut app.scripts.held {
            while let Some(i) = held.owing.iter().position(|id| *id == script.id)
                && let Some(prevented) = script.answers.pop_front()
            {
                held.owing.remove(i);
                held.prevented |= prevented;
            }
        }
        true
    });
    for held in &mut app.scripts.held {
        held.owing.retain(|id| scripts.iter().any(|s| s.id == *id));
    }
    // The console is the one without a file.
    if let Some(i) = scripts.iter().position(|s| s.path.is_none()) {
        app.scripts.console = Some(scripts.remove(i));
    }
    scripts.append(&mut app.scripts.running);
    app.scripts.running = scripts;
}

/// A key's `key` and the `code` of the `physical` key, as the UI Events standard names them: `a`
/// or `A` and `KeyA`, `1` and `Digit1`, `ArrowLeft`, `Enter`, ` ` and `Space`.
fn dom_key(key: egui::Key, physical: egui::Key, shift: bool) -> (String, String) {
    use egui::Key as K;
    let arrow = |key: K| matches!(key, K::ArrowDown | K::ArrowLeft | K::ArrowRight | K::ArrowUp).then(|| format!("Arrow{}", key.name()));
    let name = match key {
        K::Space => " ".to_owned(),
        K::Minus => "-".to_owned(),
        key => arrow(key).unwrap_or_else(|| match key.symbol_or_name() {
            symbol if symbol.chars().count() == 1 => {
                if shift {
                    symbol.to_uppercase()
                } else {
                    symbol.to_lowercase()
                }
            }
            name => name.to_owned(),
        }),
    };
    let code = match physical {
        K::Equals => "Equal".to_owned(),
        K::OpenBracket => "BracketLeft".to_owned(),
        K::CloseBracket => "BracketRight".to_owned(),
        K::Backtick => "Backquote".to_owned(),
        K::SuperLeft => "MetaLeft".to_owned(),
        K::SuperRight => "MetaRight".to_owned(),
        physical => arrow(physical).unwrap_or_else(|| match physical.name() {
            letter if letter.len() == 1 && letter.chars().all(|c| c.is_ascii_alphabetic()) => format!("Key{letter}"),
            digit if digit.len() == 1 && digit.chars().all(|c| c.is_ascii_digit()) => format!("Digit{digit}"),
            name => name.to_owned(),
        }),
    };
    (name, code)
}

/// A key's name as Paper.js has it, as browsers name keys (`a`, `5`, `-`, `enter`, `left`,
/// `page-up`…), and the character it types.
fn paper_key(key: egui::Key, shift: bool) -> (String, Option<String>) {
    let symbol = match key {
        egui::Key::Minus => "-",
        key => key.symbol_or_name(),
    };
    if symbol.len() == 1 {
        let name = symbol.to_lowercase();
        let character = if shift { symbol.to_uppercase() } else { name.clone() };
        return (name, Some(character));
    }
    let mut name = String::new();
    for (i, c) in key.name().chars().enumerate() {
        if c.is_uppercase() && i > 0 {
            name.push('-');
        }
        name.extend(c.to_lowercase());
    }
    let character = match key {
        egui::Key::Enter => Some("\r".to_owned()),
        egui::Key::Tab => Some("\t".to_owned()),
        _ => None,
    };
    (name, character)
}

/// Sends `work` to the tool script whose tool is the active tool.
fn to_tool(app: &mut VectorcraftApp, work: impl IntoIterator<Item = Work>) {
    let Some(index) = app.scripts.running.iter().position(|s| Some(s.id) == app.scripts.tool) else {
        return;
    };
    let mut script = app.scripts.running.remove(index);
    // Pointer events go by the script's clock, in seconds since it started, as its frames do.
    script.queued.extend(work.into_iter().map(|work| match work {
        Work::Mouse(mut events) => {
            for event in &mut events {
                event.3 -= script.started;
            }
            Work::Mouse(events).into()
        }
        work => work.into(),
    }));
    match pump(app, &mut script, false, Instant::now() + FRAME_WAIT) {
        Ok(true) => app.scripts.running.insert(index, script),
        Ok(false) => app.scripts.push_log(format!("{} stopped", script.name), false),
        Err(e) => report(app, &script.name, &e),
    }
    app.scripts.tidy();
}

/// The canvas cursor while a tool script's tool is the active tool: the one it asks for
/// (`tool.cursor`), or else Scriptographer's pencil, the crosshair with Use Precise Cursors.
pub(crate) fn cursor(app: &VectorcraftApp) -> Option<Cursor> {
    let script = app.scripts.running.iter().find(|s| Some(s.id) == app.scripts.tool)?;
    Some(script.cursor.as_deref().and_then(named_cursor).unwrap_or(Cursor::Script))
}

/// The app's cursor for a name of Scriptographer's: CSS's, and its own for the tools it has. The
/// app has no pointing hand for `pointer`.
fn named_cursor(name: &str) -> Option<Cursor> {
    Some(match name {
        "default" => Cursor::Arrow,
        "crosshair" => Cursor::Crosshair,
        "move" => Cursor::Move,
        "copy" => Cursor::SelectionCopy,
        "text" => Cursor::Text,
        "grab" => Cursor::Hand,
        "grabbing" => Cursor::HandGrab,
        "zoom-in" => Cursor::ZoomIn,
        "zoom-out" => Cursor::ZoomOut,
        "not-allowed" => Cursor::NotAllowed,
        "n-resize" | "s-resize" => Cursor::ResizeV,
        "e-resize" | "w-resize" => Cursor::ResizeH,
        "ne-resize" | "sw-resize" => Cursor::ResizeNeSw,
        "nw-resize" | "se-resize" => Cursor::ResizeNwSe,
        "pen" => Cursor::Pen,
        "pen-add" => Cursor::PenAdd,
        "pen-remove" => Cursor::PenDelete,
        "pen-close" => Cursor::PenClose,
        "pen-continue" => Cursor::PenContinue,
        "direct-select" => Cursor::ArrowHollow,
        "rotate" => Cursor::Rotate,
        "eyedropper" => Cursor::Eyedropper,
        _ => return None,
    })
}

/// The tool rail's ids of the tool scripts' buttons: this, then the script's file.
const TOOL_SLOT: &str = "scriptographer:";

/// The tool script of the tool rail's id `slot`, when it is one of theirs.
pub(crate) fn slot_tool(slot: &str) -> Option<&Path> {
    slot.strip_prefix(TOOL_SLOT).map(Path::new)
}

/// The tool rail's id of the button of the tool script `path`.
pub(crate) fn tool_slot_id(path: &Path) -> String {
    format!("{TOOL_SLOT}{}", path.to_string_lossy())
}

/// The buttons of the running tool scripts `paths` at the end of the Tools panel's rail, as
/// Scriptographer's tool buttons: each its coloured pencil and its command
/// (`ui.scriptographerTool {path}`), named after its script ([`tool_states`]). Picking one makes its
/// script's tool the active tool; double-clicking it calls the script's `onEditOptions()` too
/// ([`edit_tool_options`]).
pub(crate) fn tool_slots(paths: &[PathBuf]) -> Vec<craft::ui::rails::ToolSlot<String>> {
    use craft::ui::primitives::IconSpec;
    use craft::ui::rails::{RailTool, SlotId, ToolSlot};
    let count = paths.len();
    paths
        .iter()
        .enumerate()
        .map(|(at, path)| {
            let tool = RailTool::new(tool_slot_id(path), tool_command(path))
                .icon(IconSpec::svg(craft::behavior::IconId::new("dc-scriptographer-tool-active")));
            // Their own places in the rail's last-used memory, past every tool's.
            let id = SlotId::MAX - 1 - at as SlotId;
            if at + 1 == count { ToolSlot::ending_group(id, vec![tool]) } else { ToolSlot::new(id, vec![tool]) }
        })
        .collect()
}

/// The command of the tool script `path`'s button.
fn tool_command(path: &Path) -> craft::ui::runtime::commands::CommandRef {
    craft::ui::runtime::commands::CommandRef::with_params("ui.scriptographerTool", json!({ "path": path.to_string_lossy() }))
}

/// The states of `ui.scriptographerTool`: for each running tool script's button, named after it,
/// and without a script, enabled while one runs.
pub(crate) fn tool_states(app: &VectorcraftApp, states: &mut craft::ui::runtime::commands::CommandStates) {
    use craft::ui::runtime::commands::{CommandRef, CommandState};
    for path in app.scripts.tools() {
        states.set(tool_command(path), CommandState::new().title(file_name(path)));
    }
    let any = app.scripts.tools().next().is_some();
    states.set(CommandRef::new("ui.scriptographerTool"), CommandState::new().enabled(any).title(tl!("Scriptographer Tool")));
}

/// Calls the `onEditOptions()` of the tool script whose tool is the active tool, as a double-click
/// on its button does.
pub(crate) fn edit_tool_options(app: &mut VectorcraftApp) {
    to_tool(app, [Work::Handler("onEditOptions")]);
}

/// An error from a script: in the log, which shows, and the status bar.
fn report(app: &mut VectorcraftApp, name: &str, error: &str) {
    let message = format!("{name}: {error}");
    app.scripts.push_log(message.clone(), true);
    show_console(app);
    app.status(message);
}

/// Shows the Scriptographer Console when it isn't showing, as Scriptographer's did when a script
/// printed.
fn show_console(app: &mut VectorcraftApp) {
    let params = json!({ "panel": crate::panels::scriptographer_console::ID });
    if crate::menus::checked(app, "window.panel", &params) != Some(true) {
        // Showing a panel doesn't fail.
        let _ = app.run("window.panel", params);
    }
}

/// Applies a script's `patch` of `base` to the document `uid`, adding to its undo step while
/// nothing else changed the document since its last change there, and leaving out what changed
/// since `base` when it is behind; then what it selected or deselected since `before`, objects and
/// the anchors of the paths it selected segments of. The worker gets the patch's result.
#[allow(clippy::too_many_arguments)]
fn write_back(
    app: &mut VectorcraftApp,
    script: &mut Running,
    uid: u64,
    patch: Option<Value>,
    base: Arc<Document>,
    before: &Selected,
    selected: &Selected,
    effects: bool,
) -> Result<(), String> {
    let document = |app: &VectorcraftApp| app.session.documents().iter().find(|d| d.uid == uid).map(|d| (d.doc.clone(), d.selection.clone()));
    let Some((current, _)) = document(app) else {
        // Its document closed meanwhile, and the script let go of it.
        if patch.is_some() {
            script.worker.send(Request::Applied { result: json!({}), doc: base, selection: Default::default(), behind: true });
        }
        return Ok(());
    };
    if let Some(mut params) = patch {
        let behind = !Arc::ptr_eq(&base, &current);
        let state = app.session.documents().iter().find(|d| d.uid == uid).ok_or("the script's document closed")?;
        let newest = state.history.step().0;
        params = vectorcraft_engine::cmd::patch::based(state, params);
        let is_last = script.last.iter().any(|(other, last)| *other == uid && Arc::ptr_eq(last, &current));
        if let Some(params) = params.as_object_mut() {
            if behind {
                params.insert("keep".into(), vectorcraft_engine::cmd::patch::changes_between(&base, &current));
            }
            // What the script's effects drew belongs to the edit that changed their input, the
            // newest one; the script's own edits extend its own last one.
            if effects || !behind && is_last {
                params.insert("extend".into(), json!(newest));
            }
            params.insert("label".into(), json!(script.label));
        }
        let applied = run_in(app, uid, "document.patch", params);
        let (doc, selection) = document(app).ok_or("the script's document closed")?;
        // Drawing its effects into another's edit doesn't make that edit the script's.
        script.last.retain(|(other, _)| *other != uid);
        if !effects || is_last {
            script.last.push((uid, doc.clone()));
        }
        // A patch that failed changed nothing: the script reloads all that changed since `base`.
        let (result, behind) = match &applied {
            Ok(result) => (result.clone(), behind),
            Err(_) => (json!({}), true),
        };
        // Objects an interaction kept the patch from changing are yet to be seen as the script left them:
        let skipped = result["skipped"].as_array().is_some_and(|skipped| !skipped.is_empty());
        script.seen = (!skipped).then(|| doc.clone());
        script.worker.send(Request::Applied { result, doc, selection, behind });
        applied?;
    }
    if selected != before {
        let (_, selection) = document(app).ok_or("the script's document closed")?;
        let (before, picked) = (&before.objects, &selected.objects);
        let mut ids: Vec<NodeId> = selection.objects.iter().copied().filter(|id| !before.contains(id) || picked.contains(id)).collect();
        ids.extend(picked.iter().filter(|id| !before.contains(id)));
        // The anchors the script selected of its objects, and the user's of the others; the
        // objects without go first, selected whole.
        let anchors = |id: &NodeId| if picked.contains(id) { selected.anchors.get(id) } else { selection.partial(*id) };
        let (partial, whole): (Vec<NodeId>, Vec<NodeId>) = ids.into_iter().partition(|id| anchors(id).is_some());
        run_in(app, uid, "select.set", json!({ "ids": whole.iter().map(|id| id.0).collect::<Vec<_>>() }))?;
        for id in partial {
            let refs: Vec<[usize; 2]> = anchors(&id).into_iter().flatten().map(|&(subpath, anchor)| [subpath, anchor]).collect();
            run_in(app, uid, "select.anchors", json!({ "id": id.0, "anchors": refs, "mode": "add" }))?;
        }
    }
    Ok(())
}

/// Sets the active document's window to show the view a script set: its doc-to-view `matrix`
/// (`[a, b, c, d, tx, ty]`, in the canvas's points) as a zoom, the point at the canvas's centre and
/// a rotation, through the view commands.
fn set_view(app: &mut VectorcraftApp, matrix: [f64; 6]) {
    let Some(canvas) = app.scripts.view else {
        return;
    };
    let scale = matrix[0].hypot(matrix[1]);
    let to_view = Affine::new(matrix);
    if !(scale.is_finite() && scale > 0.0 && to_view.determinant().abs() > f64::EPSILON) {
        return;
    }
    let center = to_view.inverse() * Point::new(canvas.width / 2.0, canvas.height / 2.0);
    // The window's zoom counts before the interface's scaling, the canvas's after it.
    let percent = crate::state::zoom_display_percent(scale * f64::from(app.ui_scaling()), app.print_ppi());
    let angle = matrix[1].atan2(matrix[0]).to_degrees();
    for (id, params) in [("view.setZoom", json!({ "zoom": percent, "center": [center.x, center.y] })), ("view.rotate", json!({ "angle": angle }))] {
        if let Err(e) = app.run(id, params) {
            app.status(e);
        }
    }
}

/// Makes the artboard `id` the active one of the document `uid`'s window, as the script made it its
/// project's: the window's artboard is the one the document's commands take as active.
fn show_artboard(app: &mut VectorcraftApp, uid: u64, id: u32) {
    let documents = app.session.documents();
    let Some((at, st)) = documents.iter().enumerate().find(|(_, st)| st.uid == uid) else { return };
    if let Some(index) = st.doc.artboards.iter().position(|a| a.id == id)
        && let Some(view) = app.views.get_mut(at)
    {
        view.artboard = index;
    }
}

/// Runs the command `id` in the document `uid`: as the app runs it in the active document, and in
/// another one behind it.
fn run_in(app: &mut VectorcraftApp, uid: u64, id: &str, params: Value) -> Result<Value, String> {
    if app.session.active().is_some_and(|d| d.uid == uid) {
        app.run(id, params)
    } else {
        app.session.execute_in(uid, id, &params).map_err(|e| e.to_string())
    }
}

/// Does what the script asked of the documents, as the app does it without its dialogs: the
/// document it opened or made, nothing, or the app's error. Saves and exports are written before
/// the script hears of them.
fn perform(app: &mut VectorcraftApp, script: &Running, action: &Action) -> Result<Option<u64>, String> {
    let active = app.session.active().map(|d| d.uid);
    // The document `uid`, in front unless `activate` is false.
    let made = |app: &mut VectorcraftApp, uid: u64, activate: bool| {
        if !activate && let Some(active) = active {
            show(app, active)?;
        }
        Ok(Some(uid))
    };
    // Runs `f` with the document `uid` in front, and the one in front before back.
    let in_document = |app: &mut VectorcraftApp, uid: u64, f: &dyn Fn(&mut VectorcraftApp) -> Result<Value, String>| {
        show(app, uid)?;
        let result = crate::background::in_foreground(app, f);
        if let Some(active) = active {
            show(app, active)?;
        }
        // A save that asks first, as one that writes over a file whose reading left things out
        // does, waits for the user's answer; the script doesn't.
        if result?.get("pending").is_some() { Err("The app asked the user first.".into()) } else { Ok(None) }
    };
    match action {
        Action::Open { path, activate } => {
            app.run("file.open", json!({ "path": path }))?;
            // A file that isn't a document, or that asks first, opens none.
            let canonical = std::fs::canonicalize(path).ok();
            let index = crate::io::document_index_for_path(app, path, canonical.as_deref());
            let uid = index.and_then(|i| app.session.documents().get(i)).map(|d| d.uid).ok_or_else(|| format!("'{path}' opened no document."))?;
            made(app, uid, *activate)
        }
        Action::Create { size, activate } => {
            let params = size.map_or(json!({}), |(width, height)| json!({ "width": width, "height": height }));
            app.run("file.new", params)?;
            let uid = app.session.active().map(|d| d.uid).ok_or("The document wasn't made.")?;
            made(app, uid, *activate)
        }
        Action::Save { uid, path } => in_document(app, *uid, &|app| app.run("file.saveAs", json!({ "path": path }))),
        Action::Export { uid, path, format } => in_document(app, *uid, &|app| crate::io::export(app, Some(format), Some(path.clone()), &json!({}))),
        Action::Show { uid } => show(app, *uid).map(|()| None),
        Action::Close { uid } => {
            crate::unsaved::close_discarding(app, document_index(app, *uid)?)?;
            // The script goes on without it at once; the others let go of it at the next frame.
            script.worker.send(Request::Closed(*uid));
            Ok(None)
        }
    }
}

/// Brings the document `uid` to the front.
fn show(app: &mut VectorcraftApp, uid: u64) -> Result<(), String> {
    let index = document_index(app, uid)?;
    app.run("document.activate", json!({ "index": index })).map(|_| ())
}

/// The index of the open document `uid`.
fn document_index(app: &VectorcraftApp, uid: u64) -> Result<usize, String> {
    app.session.documents().iter().position(|d| d.uid == uid).ok_or_else(|| "The document closed.".into())
}

/// Puts what a script printed in the log, which shows, and its last line in the status bar.
fn show_output(app: &mut VectorcraftApp, output: Vec<String>) {
    let Some(last) = output.last() else {
        return;
    };
    app.status(last.clone());
    for line in output {
        app.scripts.push_log(line, false);
    }
    show_console(app);
}

/// `ui.scriptographerEdit {path}`: opens the script in the system's editor for it.
pub(crate) fn edit_script(app: &mut VectorcraftApp, p: &Value) -> Result<Value, String> {
    let path = p.get("path").and_then(Value::as_str).ok_or("missing path")?;
    let open = app.services.open_file.as_mut().ok_or("no app to open files here")?;
    open(path)?;
    Ok(Value::Null)
}

/// `ui.scriptographerReveal {path}`: shows a script or folder in the system's file manager.
pub(crate) fn reveal(app: &mut VectorcraftApp, p: &Value) -> Result<Value, String> {
    let path = p.get("path").and_then(Value::as_str).ok_or("missing path")?;
    crate::io::reveal_path(app, path)?;
    Ok(Value::Null)
}

/// `ui.scriptographerNewFolder {folder?, name?}`: a new folder in `folder` (else the first shown scripts
/// folder) named `name`; without one, a dialog asks for it, suggesting the first free Untitled N,
/// as in Scriptographer. Returns its path, or `pending`.
pub(crate) fn new_folder(app: &mut VectorcraftApp, p: &Value) -> Result<Value, String> {
    let folder = target_folder(app, p)?;
    let Some(name) = p.get("name").and_then(Value::as_str) else {
        let name = free_name(&folder, tl!("Untitled"), "");
        crate::dialogs::script_folders::new_folder(app, &folder, &name);
        return Ok(json!({ "pending": crate::dialogs::script_folders::NEW_FOLDER }));
    };
    let path = child(&folder, name)?;
    std::fs::create_dir(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    created(app, path)
}

/// `ui.scriptographerNewScript {folder?, name?}`: a new, empty script in `folder` (else the first shown scripts
/// folder) named `name`; without one, a save dialog asks for it, suggesting the first free
/// Untitled N.js, as in Scriptographer. Returns its path.
pub(crate) fn new_script(app: &mut VectorcraftApp, p: &Value) -> Result<Value, String> {
    let folder = target_folder(app, p)?;
    if let Some(name) = p.get("name").and_then(Value::as_str) {
        return create_script(app, child(&folder, name)?);
    }
    let name = free_name(&folder, tl!("Untitled"), ".js");
    let request = PickRequest::save("scriptographerNewScript").directory(folder).file_name(name).filter(tl!("Scripts"), EXTS);
    Ok(file_asks::ask(app, request, Owner::Free, |app, picked| match picked.first_path() {
        // The save dialog may have asked whether to replace a file: a new script never does.
        Some(path) if path.exists() => Err(format!("{} already exists", path.display())),
        Some(path) => create_script(app, path),
        None => Ok(json!({ "cancelled": true })),
    }))
}

/// Makes the empty script `path`.
fn create_script(app: &mut VectorcraftApp, path: PathBuf) -> Result<Value, String> {
    std::fs::write(&path, "").map_err(|e| format!("{}: {e}", path.display()))?;
    created(app, path)
}

/// `p`'s `folder`, else the first scripts folder the panel shows; not one in a sealed folder (the
/// Examples), whose scripts and folders go in the first shown folder that isn't.
fn target_folder(app: &VectorcraftApp, p: &Value) -> Result<PathBuf, String> {
    let folders = &app.ui.scriptographer_folders;
    let is_sealed = |path: &Path| folders.iter().any(|f| f.sealed && path.starts_with(&f.path));
    match p.get("folder").and_then(Value::as_str).map(PathBuf::from) {
        Some(folder) if !is_sealed(&folder) => Ok(folder),
        _ => folders.iter().find(|f| f.visible && !f.sealed).map(|f| PathBuf::from(&f.path)).ok_or_else(|| "choose a scripts folder first".into()),
    }
}

/// Sets up the scripts folders at launch: writes the Examples to `examples`, the app's folder for
/// them, and lists it first and sealed when it isn't listed; on the first run, when no folders are
/// listed yet, also "My Scripts" at `my_scripts`, made when missing. A folder that can't be made
/// says so in the log.
#[cfg(not(target_arch = "wasm32"))]
pub fn set_up_script_folders(app: &mut VectorcraftApp, examples: &Path, my_scripts: Option<&Path>) {
    let first_run = app.ui.scriptographer_folders.is_empty();
    match crate::script_examples::install(examples) {
        Ok(()) => {
            let path = examples.to_string_lossy().into_owned();
            if !app.ui.scriptographer_folders.iter().any(|f| f.sealed && f.path == path) {
                let folder = ScriptFolder { sealed: true, ..ScriptFolder::new(tl!("Examples"), path) };
                app.ui.scriptographer_folders.insert(0, folder);
                app.prefs_changed = true;
            }
        }
        Err(e) => app.scripts.push_log(format!("{}: {e}", examples.display()), true),
    }
    if let Some(path) = my_scripts.filter(|_| first_run) {
        match std::fs::create_dir_all(path) {
            Ok(()) => {
                app.ui.scriptographer_folders.push(ScriptFolder::new(tl!("My Scripts"), path.to_string_lossy()));
                app.prefs_changed = true;
            }
            Err(e) => app.scripts.push_log(format!("{}: {e}", path.display()), true),
        }
    }
}

/// `name` in `folder`, when it is a plain file name not taken yet.
fn child(folder: &Path, name: &str) -> Result<PathBuf, String> {
    if name.is_empty() || Path::new(name).file_name().is_none_or(|n| n != name) {
        return Err(format!("{name}: not a file name"));
    }
    let path = folder.join(name);
    if path.exists() {
        return Err(format!("{} already exists", path.display()));
    }
    Ok(path)
}

/// `{base} N{ext}` with the first N from 1 that is free in `folder`.
fn free_name(folder: &Path, base: &str, ext: &str) -> String {
    free_name_from(folder, base, ext, 1)
}

/// `{base} N{ext}` with the first N from `first` that is free in `folder`.
fn free_name_from(folder: &Path, base: &str, ext: &str, first: u64) -> String {
    (first..).map(|n| format!("{base} {n}{ext}")).find(|name| !folder.join(name).exists()).unwrap_or_default()
}

/// `ui.scriptographerRename {path, name}`: renames a script or folder; a script named without an
/// extension keeps its own. A scripts folder of the list is renamed in the list only, as Script
/// Folders' name field does. Nothing in the Examples is renamed.
pub(crate) fn rename(app: &mut VectorcraftApp, p: &Value) -> Result<Value, String> {
    let path = PathBuf::from(p.get("path").and_then(Value::as_str).ok_or("missing path")?);
    let name = p.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty()).ok_or("missing name")?;
    let folders = &mut app.ui.scriptographer_folders;
    if folders.iter().any(|f| f.sealed && path.starts_with(&f.path)) {
        return Err("the Examples can't be changed".into());
    }
    if let Some(folder) = folders.iter_mut().find(|f| Path::new(&f.path) == path) {
        folder.name = name.to_owned();
        app.prefs_changed = true;
        app.scripts.tree = None;
        return Ok(json!({ "path": path.to_string_lossy() }));
    }
    let name = match path.extension().filter(|_| path.is_file() && Path::new(name).extension().is_none()) {
        Some(ext) => format!("{name}.{}", ext.to_string_lossy()),
        None => name.to_owned(),
    };
    let to = child(path.parent().ok_or("no folder")?, &name)?;
    std::fs::rename(&path, &to).map_err(|e| format!("{}: {e}", path.display()))?;
    created(app, to)
}

/// `ui.scriptographerDuplicate {path}`: copies a script beside it as "Name copy.js", or the next
/// free "Name copy N.js", and selects the copy.
pub(crate) fn duplicate(app: &mut VectorcraftApp, p: &Value) -> Result<Value, String> {
    let path = PathBuf::from(p.get("path").and_then(Value::as_str).ok_or("missing path")?);
    if app.ui.scriptographer_folders.iter().any(|f| f.sealed && path.starts_with(&f.path)) {
        return Err("the Examples can't be changed".into());
    }
    let (folder, stem) = (path.parent().ok_or("no folder")?, path.file_stem().ok_or("not a script")?.to_string_lossy());
    let ext = path.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
    let copy = tl!("copy");
    let first = format!("{stem} {copy}{ext}");
    let name = if folder.join(&first).exists() { free_name_from(folder, &format!("{stem} {copy}"), &ext, 2) } else { first };
    let to = child(folder, &name)?;
    std::fs::copy(&path, &to).map_err(|e| format!("{}: {e}", path.display()))?;
    created(app, to)
}

/// `ui.scriptographerTrash {path}`: moves a script or folder to the system's Trash, where it can be
/// put back. Not a scripts folder of the list, nor anything in the Examples.
pub(crate) fn trash(app: &mut VectorcraftApp, p: &Value) -> Result<Value, String> {
    let path = p.get("path").and_then(Value::as_str).ok_or("missing path")?;
    let folders = &app.ui.scriptographer_folders;
    if folders.iter().any(|f| f.sealed && Path::new(path).starts_with(&f.path)) || folders.iter().any(|f| Path::new(&f.path) == Path::new(path)) {
        return Err("this folder can't be moved to the Trash".into());
    }
    let trash = app.services.trash.as_mut().ok_or("no Trash here")?;
    trash(path)?;
    app.scripts.tree = None;
    Ok(Value::Null)
}

/// A script or folder made in a scripts folder: the panel lists it and selects it.
fn created(app: &mut VectorcraftApp, path: PathBuf) -> Result<Value, String> {
    app.scripts.tree = None;
    app.scripts.created = Some(path.clone());
    Ok(json!({ "path": path.to_string_lossy() }))
}
