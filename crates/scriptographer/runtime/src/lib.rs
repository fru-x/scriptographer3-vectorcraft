//! Scriptographer's runtime: PaperScript and the Paper.js API, with what every host gives scripts.
//!
//! A [`Runtime`] loads Paper.js into a JavaScript [`Engine`]: V8 on desktop, the browser's engine
//! on the web, Boa where V8 isn't available. The globals Paper.js needs from its host (`self`,
//! `navigator`, `console`, `setInterval`) are written here once, over the engine interface, or in
//! JavaScript, in the bundle Scriptographer's hosts share (scriptographer-core, copied into
//! `../core/`). Each [`Scope`] is a `PaperScope` with its own project and view, in which scripts
//! run as PaperScript. A host binds its documents to the projects itself, with natives of its own
//! ([`Runtime::add_natives`]) and its state in the runtime's [`Host`] ([`Host::set_bridge`]).

#![forbid(unsafe_code)]

pub mod bitmap;
#[cfg(not(target_arch = "wasm32"))]
mod blob;
#[cfg(not(target_arch = "wasm32"))]
mod broadcast_channel;
mod canvas;
mod clone;
#[cfg(not(target_arch = "wasm32"))]
mod compression;
mod css_color;
pub mod dialog;
#[cfg(not(target_arch = "wasm32"))]
mod dom;
mod drawing;
mod engine;
mod engines;
#[cfg(not(target_arch = "wasm32"))]
mod event_source;
mod exception;
#[cfg(not(target_arch = "wasm32"))]
mod fetch;
#[cfg(not(target_arch = "wasm32"))]
mod fs;
#[cfg(not(target_arch = "wasm32"))]
mod locks;
#[cfg(not(target_arch = "wasm32"))]
mod modules;
pub mod overlay;
mod palette;
mod path2d;
mod rejections;
mod storage;
#[cfg(not(target_arch = "wasm32"))]
mod urls;
#[cfg(not(target_arch = "wasm32"))]
mod web;
#[cfg(target_arch = "wasm32")]
pub use dialog::Picked;
#[cfg(not(target_arch = "wasm32"))]
mod message_port;
#[cfg(not(target_arch = "wasm32"))]
mod web_worker;
#[cfg(not(target_arch = "wasm32"))]
mod websocket;

use std::any::Any;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

pub use dialog::Ask;
#[cfg(not(target_arch = "wasm32"))]
pub use engine::Stop;
pub use engine::{Call, Engine, HostFunction, Interrupt, Prelude, Value};
#[cfg(feature = "boa")]
pub use engines::boa::Boa;
#[cfg(target_arch = "wasm32")]
pub use engines::browser::Browser;
#[cfg(all(feature = "v8", not(target_arch = "wasm32")))]
pub use engines::v8::V8;
pub use palette::PaletteEvent;

/// The handlers a script defines for the app to call, as Scriptographer had them: when the app
/// starts (after the `__init__` scripts ran) and quits, when the user stops the running scripts,
/// when the app comes to the front or goes behind another, and, for a tool script, when the user
/// double-clicks its tool's button, to edit the tool's options.
pub const HANDLERS: [&str; 6] = ["onStartup", "onShutdown", "onStop", "onAppActivate", "onAppDeactivate", "onEditOptions"];

/// The engine scripts run in on this platform: the browser's on the web, V8 on desktop, Boa where
/// V8 is left out.
#[cfg(target_arch = "wasm32")]
pub type PlatformEngine = Browser;
#[cfg(all(feature = "v8", not(target_arch = "wasm32")))]
pub type PlatformEngine = V8;
#[cfg(all(feature = "boa", not(feature = "v8"), not(target_arch = "wasm32")))]
pub type PlatformEngine = Boa;

/// Paper.js with the PaperScript compiler and items backed by a host document: the
/// `paper-hosted.js` build of Paper.js's `develop` that scriptographer-core vendors (MIT), or the
/// build `SCRIPTOGRAPHER_PAPER_JS` names (see `build.rs`).
const PAPER_JS: &str = include_str!(env!("SCRIPTOGRAPHER_PAPER_JS_PATH"));

/// Acorn 8.19.0 (MIT; `dist/acorn.js` of the npm package), which PaperScript prefers to the Acorn
/// 0.5 Paper.js bundles when it finds it as `self.acorn`: scripts can use today's JavaScript.
const ACORN: &str = include_str!(concat!(env!("SCRIPTOGRAPHER_CORE_PATH"), "/vendor/acorn.js"));

/// What scripts see that's written in JavaScript: scriptographer-core's bundle (see `build.rs`).
const SCRIPTOGRAPHER_JS: &str = include_str!(concat!(env!("SCRIPTOGRAPHER_CORE_PATH"), "/dist/scriptographer.js"));
/// What scripts see on the web that's written in JavaScript.
#[cfg(target_arch = "wasm32")]
const SCRIPTOGRAPHER_WEB_JS: &str = include_str!(concat!(env!("SCRIPTOGRAPHER_CORE_PATH"), "/dist/scriptographer-web.js"));

/// The version of the Paper.js build scripts run with, as its header names it (`0.13.0-develop`).
pub fn paper_version() -> &'static str {
    PAPER_JS.split_once("Paper.js v").and_then(|(_, rest)| rest.split_whitespace().next()).unwrap_or("")
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A script threw, or Paper.js failed to load; thrown to scripts as an `Error`.
    #[error("{0}")]
    Script(String),
    /// A host function's `TypeError`: an argument of the wrong kind.
    #[error("TypeError: {0}")]
    Type(String),
    /// A host function's `RangeError`: a number out of range.
    #[error("RangeError: {0}")]
    Range(String),
    /// A host function's `DOMException` of this name (`IndexSizeError`, `InvalidStateError`,
    /// `SyntaxError`, `AbortError` …), as browsers throw them.
    #[error("{0}: {1}")]
    Dom(&'static str, String),
}

/// The state behind the host functions of one runtime.
pub struct Host<H> {
    /// Lines printed with `console.log`, kept until [`Runtime::take_output`] ([`Host::print`]).
    output: std::collections::VecDeque<String>,
    next_interval_id: u32,
    /// The time of the last [`Runtime::run_timers`], in milliseconds.
    now: f64,
    /// The timers of `setInterval` and `setTimeout`.
    intervals: Vec<Interval<H>>,
    /// The callbacks `requestAnimationFrame()` asked to run on the next frame, by id.
    frames: Vec<(u32, H)>,
    /// The state of the host's bridge to its documents ([`Host::set_bridge`]).
    bridge: Option<Box<dyn Any>>,
    /// The methods of every `OffscreenCanvas`, by name.
    canvases: Option<canvas::Canvases<H>>,
    /// Answers the script's dialogs ([`Runtime::set_ask`]).
    ask: Option<dialog::Ask>,
    /// The questions of the script's dialogs the app answers later (the web).
    #[cfg(target_arch = "wasm32")]
    asked: std::collections::VecDeque<dialog::Asked<H>>,
    /// What `Dialog` uses of the script's realm.
    dialog_globals: Option<dialog::Globals<H>>,
    /// The script's file.
    file: Option<std::path::PathBuf>,
    /// The script's folder, which relative paths of `LocalFile`s are in.
    directory: Option<std::path::PathBuf>,
    /// The folder of the script's own files, `navigator.storage.getDirectory()`, when the app keeps
    /// them.
    #[cfg(not(target_arch = "wasm32"))]
    private_directory: Option<std::path::PathBuf>,
    /// When the runtime started, for `performance.now()` outside a browser.
    #[cfg(not(target_arch = "wasm32"))]
    started: Option<std::time::Instant>,
    /// The requests of `fetch()` outside a browser, out.
    #[cfg(not(target_arch = "wasm32"))]
    fetches: Vec<fetch::Pending<H>>,
    #[cfg(not(target_arch = "wasm32"))]
    next_fetch: u32,
    /// The open `WebSocket`s, and the number the next one gets.
    #[cfg(not(target_arch = "wasm32"))]
    sockets: Vec<websocket::Socket<H>>,
    #[cfg(not(target_arch = "wasm32"))]
    next_socket: u32,
    /// The workers the script started, and the number the next one gets; in a worker, its parent.
    #[cfg(not(target_arch = "wasm32"))]
    children: Vec<web_worker::Child<H>>,
    #[cfg(not(target_arch = "wasm32"))]
    next_child: u32,
    #[cfg(not(target_arch = "wasm32"))]
    parent: Option<web_worker::Parent<H>>,
    /// The runtime's `MessagePort`s, and the number the next one gets.
    #[cfg(not(target_arch = "wasm32"))]
    ports: Vec<message_port::Port<H>>,
    #[cfg(not(target_arch = "wasm32"))]
    next_port: u32,
    /// The runtime's open `BroadcastChannel`s, and the number the next one gets.
    #[cfg(not(target_arch = "wasm32"))]
    channels: Vec<broadcast_channel::Channel<H>>,
    #[cfg(not(target_arch = "wasm32"))]
    next_channel: u32,
    /// The codecs of the open compression streams, and the number the next one gets.
    #[cfg(not(target_arch = "wasm32"))]
    coders: Vec<compression::Coder>,
    #[cfg(not(target_arch = "wasm32"))]
    next_coder: u32,
    /// The runtime's Web Locks.
    #[cfg(not(target_arch = "wasm32"))]
    locks: locks::Locks<H>,
    /// The open `EventSource`s, and the number the next one gets.
    #[cfg(not(target_arch = "wasm32"))]
    event_sources: Vec<event_source::Connection<H>>,
    #[cfg(not(target_arch = "wasm32"))]
    next_event_source: u32,
    /// The realm's error classes, for the exceptions host functions throw.
    exceptions: Option<exception::Classes<H>>,
    /// The realm's global object, for its classes ([`global_class`]).
    global: Option<H>,
    /// What the runtime and the JavaScript bundle share (core's `src/natives.js`): the natives it
    /// passes, and the functions the bundle gives back.
    shared: Option<H>,
    /// What `structuredClone()` uses of the realm.
    clone_classes: Option<clone::Classes<H>>,
    /// The script's `localStorage` and `sessionStorage`, and what their proxies use.
    local_storage: storage::Local,
    session_storage: storage::Storage,
    /// The language the app gave the script ([`Setup`]), which its workers have too.
    language: Option<String>,
    /// The folder of the copies of what scripts import from the web ([`Setup`]), which its workers
    /// use too.
    cache: Option<std::path::PathBuf>,
    /// Why a script with top-level `await` failed, once it did, for the call it happened in.
    failure: Option<Error>,
    /// The Promises the engine's call rejected without a handler, and those handled since.
    rejections: Vec<rejections::Rejection<H>>,
}

struct Interval<H> {
    id: u32,
    callback: H,
    /// The arguments after the delay, which the callback gets.
    args: Vec<Value<H>>,
    delay: f64,
    due: f64,
    /// An interval's, which runs again; else a timeout's, which runs once.
    repeats: bool,
}

/// The most lines of output a runtime keeps until they're taken.
const MOST_OUTPUT: usize = 1000;

impl<H> Host<H> {
    /// Adds `line` to the output, in place of the oldest past [`MOST_OUTPUT`] lines: a script
    /// that prints without end would fill the memory.
    pub fn print(&mut self, line: String) {
        if self.output.len() >= MOST_OUTPUT {
            self.output.pop_front();
        }
        self.output.push_back(line);
    }

    /// Keeps `state`, the bridge's to the host's documents, which its host functions reach with
    /// [`Host::bridge`]: the runtime carries it without knowing what it is.
    pub fn set_bridge<T: Any>(&mut self, state: T) {
        self.bridge = Some(Box::new(state));
    }

    /// The bridge's state, when it is a `T`.
    pub fn bridge<T: Any>(&self) -> Option<&T> {
        self.bridge.as_deref().and_then(|state| state.downcast_ref())
    }

    pub fn bridge_mut<T: Any>(&mut self) -> Option<&mut T> {
        self.bridge.as_deref_mut().and_then(|state| state.downcast_mut())
    }

    /// Takes the font files the script added (`FontFace`) since the last call, which its canvases
    /// set text in, for the host to have them too ([`Runtime::take_added_fonts`]).
    pub fn take_added_fonts(&mut self) -> Vec<Vec<u8>> {
        self.canvases.as_mut().map(|canvases| std::mem::take(&mut canvases.fonts.added)).unwrap_or_default()
    }
}

impl<H> Default for Host<H> {
    fn default() -> Self {
        Self {
            output: std::collections::VecDeque::new(),
            next_interval_id: 0,
            now: 0.0,
            intervals: Vec::new(),
            frames: Vec::new(),
            bridge: None,
            canvases: None,
            ask: None,
            #[cfg(target_arch = "wasm32")]
            asked: Default::default(),
            dialog_globals: None,
            file: None,
            directory: None,
            #[cfg(not(target_arch = "wasm32"))]
            private_directory: None,
            #[cfg(not(target_arch = "wasm32"))]
            #[cfg(not(target_arch = "wasm32"))]
            started: None,
            #[cfg(not(target_arch = "wasm32"))]
            fetches: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            next_fetch: 0,
            #[cfg(not(target_arch = "wasm32"))]
            sockets: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            next_socket: 0,
            #[cfg(not(target_arch = "wasm32"))]
            children: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            next_child: 0,
            #[cfg(not(target_arch = "wasm32"))]
            parent: None,
            #[cfg(not(target_arch = "wasm32"))]
            ports: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            next_port: 0,
            #[cfg(not(target_arch = "wasm32"))]
            channels: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            next_channel: 0,
            #[cfg(not(target_arch = "wasm32"))]
            locks: locks::Locks::default(),
            #[cfg(not(target_arch = "wasm32"))]
            coders: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            next_coder: 0,
            #[cfg(not(target_arch = "wasm32"))]
            event_sources: Vec::new(),
            #[cfg(not(target_arch = "wasm32"))]
            next_event_source: 0,
            exceptions: None,
            global: None,
            shared: None,
            clone_classes: None,
            local_storage: storage::Local::default(),
            session_storage: storage::Storage::default(),
            language: None,
            cache: None,
            failure: None,
            rejections: Vec::new(),
        }
    }
}

/// Paper.js loaded into an engine.
pub struct Runtime<E: Engine> {
    engine: E,
    host: Rc<RefCell<Host<E::Handle>>>,
    paper: E::Handle,
}

/// What the app gives a script when it starts: its file (none for code typed in the console), the
/// folder the app keeps scripts' `localStorage` and `script.preferences` in, the one it keeps
/// what they import from the web in, and the language the app's UI is in, as `navigator.language`.
#[derive(Clone, Debug, Default)]
pub struct Setup {
    pub file: Option<String>,
    pub storage: Option<std::path::PathBuf>,
    pub cache: Option<std::path::PathBuf>,
    pub language: Option<String>,
}

/// A `PaperScope` with its own project and view.
pub struct Scope<H>(H);

impl<E: Engine> Drop for Runtime<E> {
    /// Writes what's left of the script's `localStorage`, and lets go of its locks; a failure
    /// can't reach the script now.
    fn drop(&mut self) {
        if let Ok(mut host) = self.host.try_borrow_mut() {
            let _ = host.local_storage.write(None);
            #[cfg(not(target_arch = "wasm32"))]
            locks::forget(&host.locks);
        }
    }
}

impl<E: Engine> Runtime<E> {
    pub fn new() -> Result<Self, Error> {
        let host = Rc::new(RefCell::new(Host::default()));
        let mut engine = E::new(host.clone(), prelude)?;
        let global = engine.global()?;
        host.borrow_mut().global = Some(global.clone());
        // What's written in JavaScript, before the classes that build on it (`LocalFile` on
        // `File`), with the natives it needs (core's `src/natives.js`): `print()` for the script's
        // output, `ask()` for its dialogs, the storages' items, and outside a browser what the
        // browser's APIs need of the runtime.
        let natives = [
            vec![("print", engine.function("print", print)?), ("ask", engine.function("ask", dialog::ask_native)?)],
            #[cfg(not(target_arch = "wasm32"))]
            vec![("dom", engine.function("dom", dom::load)?), ("readModule", engine.function("readModule", modules::read)?)],
            #[cfg(not(target_arch = "wasm32"))]
            web::natives(&mut engine)?,
        ]
        .concat();
        let groups = [
            ("storage", storage::natives(&mut engine)?),
            ("canvas", canvas::natives(&mut engine)?),
            #[cfg(not(target_arch = "wasm32"))]
            ("fetch", fetch::natives(&mut engine)?),
            #[cfg(not(target_arch = "wasm32"))]
            ("socket", websocket::natives(&mut engine)?),
            #[cfg(not(target_arch = "wasm32"))]
            ("worker", web_worker::natives(&mut engine)?),
            #[cfg(not(target_arch = "wasm32"))]
            ("port", message_port::natives(&mut engine)?),
            #[cfg(not(target_arch = "wasm32"))]
            ("broadcast", broadcast_channel::natives(&mut engine)?),
            #[cfg(not(target_arch = "wasm32"))]
            ("eventSource", event_source::natives(&mut engine)?),
            #[cfg(not(target_arch = "wasm32"))]
            ("compression", compression::natives(&mut engine)?),
            #[cfg(not(target_arch = "wasm32"))]
            ("locks", locks::natives(&mut engine)?),
            #[cfg(not(target_arch = "wasm32"))]
            ("url", urls::natives(&mut engine)?),
            #[cfg(not(target_arch = "wasm32"))]
            ("fs", fs::natives(&mut engine)?),
            #[cfg(not(target_arch = "wasm32"))]
            ("encoding", web::encoding(&mut engine)?),
        ];
        let shared = engine.with_call(|call| {
            let shared = call.new_object()?;
            for (name, function) in natives {
                call.set(&shared, name, &Value::Js(function))?;
            }
            for (name, natives) in groups {
                let group = call.new_object()?;
                for (name, function) in natives {
                    call.set(&group, name, &Value::Js(function))?;
                }
                call.set(&shared, name, &Value::Js(group))?;
            }
            call.set(&global, "__scriptographer", &Value::Js(shared.clone()))?;
            Ok(shared)
        })?;
        host.borrow_mut().shared = Some(shared);
        #[cfg(target_arch = "wasm32")]
        engine.eval(SCRIPTOGRAPHER_WEB_JS)?;
        engine.eval(SCRIPTOGRAPHER_JS)?;
        // After `DOMException`.
        exception::install(&mut engine, &global)?;
        dialog::install(&mut engine, &global)?;
        install_globals(&mut engine)?;
        let paper = engine.with_call(|call| object(call, &global, "paper"))?;
        let mut runtime = Self { engine, host, paper };
        clone::install(&mut runtime.engine, &global)?;
        Ok(runtime)
    }

    /// Creates a scope whose view has the given size.
    pub fn create_scope(&mut self, width: f64, height: f64) -> Result<Scope<E::Handle>, Error> {
        let global = self.engine.global()?;
        let paper = &self.paper;
        self.engine.with_call(|call| {
            let constructor = object(call, paper, "PaperScope")?;
            let scope = handle(call.construct(&constructor, &[])?, "PaperScope")?;
            let size = object(call, paper, "Size")?;
            let size = call.construct(&size, &[Value::Number(width), Value::Number(height)])?;
            method(call, &scope, "setup", &[size])?;
            // Scripts' `project` and `view` follow the active project:
            method(call, &scope, "install", &[Value::Js(global)])?;
            Ok(Scope(scope))
        })
    }

    /// Compiles and runs `source` as PaperScript in `scope`, with its `import`s, through the
    /// bundle's `executeScript()`, which keeps the [`HANDLERS`] it exports for
    /// [`Runtime::call_handler`]: with top-level `await`, once it has finished, and its failure is
    /// the error of this call, or of the frame it happens in ([`Runtime::run_timers`]).
    pub fn execute(&mut self, scope: &Scope<E::Handle>, source: &str) -> Result<(), Error> {
        let url = self.script_url();
        let failed = self.engine.function("failed", |call, _, args| {
            let failure = call_bundle(call, "formatError", args)?;
            call.host()?.borrow_mut().failure = Some(Error::Script(call.to_string(&failure)?));
            Ok(Value::Undefined)
        })?;
        self.engine.with_call(|call| {
            let args = [Value::Js(scope.0.clone()), Value::String(source.to_owned()), Value::String(url)];
            if let Value::Js(finished) = call_bundle(call, "executeScript", &args)? {
                method(call, &finished, "catch", &[Value::Js(failed)])?;
            }
            Ok(())
        })?;
        self.failure()
    }

    /// The URL of the script's file, which its imports resolve against; none for code typed in
    /// the console, or on the web.
    fn script_url(&self) -> String {
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(url) = self.host.borrow().file.as_ref().and_then(|file| url::Url::from_file_path(file).ok()) {
            return url.into();
        }
        String::new()
    }

    /// Runs `source` as a classic script in the realm's global scope, as a browser's `<script>`
    /// or a worker's `importScripts()` does: not PaperScript, and without imports.
    pub fn eval(&mut self, source: &str) -> Result<(), Error> {
        self.engine.eval(source).map(|_| ())
    }

    /// Calls the script's handler `name` (one of [`HANDLERS`]), when it defines one. Returns
    /// whether it did.
    pub fn call_handler(&mut self, name: &str) -> Result<bool, Error> {
        self.engine.with_call(|call| Ok(matches!(call_bundle(call, "callHandler", &[Value::String(name.into())])?, Value::Bool(true))))
    }

    /// Adds the items in `json`, Paper.js JSON, to the scope's project (`project.importJSON()`).
    pub fn import_json(&mut self, scope: &Scope<E::Handle>, json: &str) -> Result<(), Error> {
        self.engine.with_call(|call| {
            let project = object(call, &scope.0, "project")?;
            method(call, &project, "importJSON", &[Value::String(json.to_owned())])?;
            Ok(())
        })
    }

    /// The scope's project as Paper.js JSON (`project.exportJSON()`).
    pub fn export_json(&mut self, scope: &Scope<E::Handle>) -> Result<String, Error> {
        self.engine.with_call(|call| {
            let project = object(call, &scope.0, "project")?;
            match method(call, &project, "exportJSON", &[])? {
                Value::String(json) => Ok(json),
                _ => Err(Error::Script("`exportJSON()` didn't return a string".into())),
            }
        })
    }

    /// The outlines of the paths in `items`, Paper.js JSON, also those in compound paths and groups,
    /// in the items' coordinates; the items go into no project.
    pub fn outlines(&mut self, scope: &Scope<E::Handle>, items: &[serde_json::Value]) -> Result<Vec<overlay::BezPath>, Error> {
        let json = self.engine.with_call(|call| {
            let items = Value::String(serde_json::Value::from(items).to_string());
            match call_bundle(call, "getOutlines", &[Value::Js(scope.0.clone()), items])? {
                Value::String(json) => Ok(json),
                _ => Err(Error::Script("`getOutlines()` didn't return a string".into())),
            }
        })?;
        let outlines: Vec<(bool, Vec<f64>)> = serde_json::from_str(&json).map_err(|e| Error::Script(format!("the outlines: {e}")))?;
        Ok(outlines.into_iter().map(|(closed, coordinates)| outline(closed, &coordinates)).collect())
    }

    /// Sets the time, in milliseconds since the runtime was created, that the timers set from now on
    /// count from: a timer set in a click counts from the click, not from the last frame.
    pub fn set_now(&mut self, now: f64) {
        self.host.borrow_mut().now = now;
    }

    /// Runs the `setInterval` and `setTimeout` callbacks that are due at `now`, in milliseconds
    /// since the runtime was created, then those `requestAnimationFrame()` asked for, with `now`.
    /// The host calls this at most once per frame, once [`Runtime::next_turn`] is due, so no
    /// interval runs more often than that.
    pub fn run_timers(&mut self, now: f64) -> Result<(), Error> {
        let mut due = Vec::new();
        {
            let mut host = self.host.borrow_mut();
            host.now = now;
            if let Err(e) = host.local_storage.write(Some(now)) {
                host.print(e);
            }
            for interval in host.intervals.iter_mut().filter(|interval| interval.due <= now) {
                due.push((interval.callback.clone(), interval.args.clone()));
                // Keep the cadence, but don't catch up on intervals missed while the host was busy.
                interval.due += interval.delay;
                if interval.due <= now {
                    interval.due = now + interval.delay;
                }
                // A timeout runs once.
                if !interval.repeats {
                    interval.due = f64::NAN;
                }
            }
            host.intervals.retain(|interval| !interval.due.is_nan());
        }
        // The frame's callbacks: those they request run on the next one.
        let frames = std::mem::take(&mut self.host.borrow_mut().frames);
        // Callbacks may set or clear intervals, so they run after the borrow ends. The requests
        // that answered meanwhile settle first.
        self.engine.with_call(|call| {
            #[cfg(not(target_arch = "wasm32"))]
            fetch::poll(call)?;
            #[cfg(not(target_arch = "wasm32"))]
            websocket::poll(call)?;
            #[cfg(not(target_arch = "wasm32"))]
            web_worker::poll(call)?;
            #[cfg(not(target_arch = "wasm32"))]
            message_port::poll(call)?;
            #[cfg(not(target_arch = "wasm32"))]
            broadcast_channel::poll(call)?;
            #[cfg(not(target_arch = "wasm32"))]
            event_source::poll(call)?;
            #[cfg(not(target_arch = "wasm32"))]
            locks::poll(call)?;
            // A callback that throws fails the turn, but the others still run, as in browsers.
            let mut failed = None;
            for (callback, args) in due {
                failed = failed.or(call.call(&callback, &Value::Undefined, &args).err());
            }
            for (_, callback) in frames {
                failed = failed.or(call.call(&callback, &Value::Undefined, &[Value::Number(now)]).err());
            }
            failed.map_or(Ok(()), Err)
        })?;
        self.failure()
    }

    /// The failure of a script with top-level `await`, once it failed.
    fn failure(&mut self) -> Result<(), Error> {
        self.host.borrow_mut().failure.take().map_or(Ok(()), Err)
    }

    /// Whether the scripts have something left to run: a turn they wait for ([`Runtime::next_turn`]).
    /// A host's own work, like VectorCraft's effects, may keep them running too.
    pub fn is_running(&self) -> bool {
        self.next_turn().is_some()
    }

    /// When the scripts next need [`Runtime::run_timers`], on its clock: when their next timer is
    /// due, which `onFrame` uses too, or now, for a frame callback, or a request out or a
    /// connection or channel open, which it polls. `None` when nothing waits for it.
    pub fn next_turn(&self) -> Option<f64> {
        let host = self.host.borrow();
        let polls = !host.frames.is_empty();
        #[cfg(not(target_arch = "wasm32"))]
        let polls = polls
            || !host.fetches.is_empty()
            || !host.sockets.is_empty()
            || host.children.iter().any(|c| !c.shared)
            || host.ports.iter().any(|p| p.is_open())
            || !host.channels.is_empty()
            || !host.event_sources.is_empty()
            || host.locks.is_waiting();
        if polls { Some(host.now) } else { host.intervals.iter().map(|i| i.due).reduce(f64::min) }
    }

    /// Sets the current styles of `scope`'s project, `project.currentStyle` and
    /// `project.currentTextStyle`: `styles` as the host makes them, Paper.js JSON by name.
    pub fn set_current_style(&mut self, scope: &Scope<E::Handle>, styles: &serde_json::Value) -> Result<(), Error> {
        self.engine.with_call(|call| {
            let globals = dialog::globals(call)?;
            let project = object(call, &scope.0, "project")?;
            for (name, style) in styles.as_object().into_iter().flatten() {
                let style = dialog::from_json(call, &globals, style)?;
                call.set(&project, name, &style)?;
            }
            Ok(())
        })
    }

    /// Sets the global `script`, as Scriptographer's: `script.file` and `script.directory`, the
    /// script's file and its folder as `LocalFile`s (`null` for code typed in the console), `script.keepAlive`,
    /// which the script sets to keep running when another script runs, and
    /// `script.preferences`, the preferences the script last left ([`Runtime::keep_preferences`]).
    /// Its `localStorage` is kept in the app's folder for them, when it has one and the script a
    /// file; `navigator.language` is the app's.
    pub fn set_script(&mut self, setup: &Setup) -> Result<(), Error> {
        let Setup { file, storage, cache, language } = setup;
        let file = file.as_deref();
        let global = self.engine.global()?;
        let directory = file.and_then(|f| std::path::Path::new(f).parent()).map(std::path::Path::to_path_buf);
        {
            let mut host = self.host.borrow_mut();
            if let (Some(folder), Some(file)) = (storage, file) {
                host.local_storage = storage::Local::kept_in(storage::Storage::file_for(folder, std::path::Path::new(file)));
                #[cfg(not(target_arch = "wasm32"))]
                {
                    host.private_directory = Some(storage::Storage::directory_for(folder, std::path::Path::new(file)));
                }
            }
            host.language.clone_from(language);
            host.cache.clone_from(cache);
            host.file = file.map(std::path::PathBuf::from);
            host.directory = directory.clone();
        }
        let preferences = match self.host.borrow().local_storage.with(|s| s.preferences.clone()) {
            kept @ serde_json::Value::Object(_) => Value::String(kept.to_string()),
            _ => Value::Null,
        };
        // On the web, scripts have no files.
        #[cfg(not(target_arch = "wasm32"))]
        let path = |path: Option<&std::path::Path>| path.map_or(Value::Null, |path| Value::String(path.to_string_lossy().into_owned()));
        #[cfg(not(target_arch = "wasm32"))]
        let paths = [path(file.map(std::path::Path::new)), path(directory.as_deref())];
        #[cfg(target_arch = "wasm32")]
        let paths = [Value::Null, Value::Null];
        self.engine.with_call(|call| {
            let [file, directory] = paths;
            call_bundle(call, "setScript", &[file, directory, preferences])?;
            if let (Some(language), Value::Js(navigator)) = (language, call.get(&global, "navigator")?) {
                set_language(call, &navigator, language)?;
            }
            Ok(())
        })?;
        #[cfg(not(target_arch = "wasm32"))]
        if let Some(url) = file.and_then(|file| url::Url::from_file_path(file).ok()) {
            self.set_location(url.as_str())?;
        }
        Ok(())
    }

    /// Sets the global `location`, the script's URL, which relative URLs resolve against.
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn set_location(&mut self, href: &str) -> Result<(), Error> {
        self.engine.with_call(|call| call_bundle(call, "setLocation", &[Value::String(href.into())]).map(|_| ()))
    }

    /// Keeps `script.preferences` with the script's `localStorage`, when they changed.
    pub fn keep_preferences(&mut self) -> Result<(), Error> {
        let preferences = self.engine.with_call(|call| call_bundle(call, "getPreferences", &[]))?;
        if let Value::String(preferences) = preferences {
            let preferences = serde_json::from_str(&preferences).map_err(|e| Error::Script(format!("script.preferences: {e}")))?;
            self.host.borrow().local_storage.with(|s| s.keep_preferences(preferences));
        }
        Ok(())
    }

    /// Whether the script set `script.keepAlive`.
    pub fn keep_alive(&mut self) -> Result<bool, Error> {
        self.engine.with_call(|call| Ok(matches!(call_bundle(call, "keepsAlive", &[])?, Value::Bool(true))))
    }

    /// A way to stop the runtime's scripts from another thread, where the engine has one.
    pub fn interrupt(&mut self) -> Option<Interrupt> {
        self.engine.interrupt()
    }

    /// Returns the lines printed with `console.log` since the last call.
    pub fn take_output(&mut self) -> Vec<String> {
        self.host.borrow_mut().output.drain(..).collect()
    }

    /// Takes the font files the script added (`FontFace`) since the last call, which its canvases
    /// set text in, for the host to have them too, as it takes the output.
    pub fn take_added_fonts(&mut self) -> Vec<Vec<u8>> {
        self.host.borrow_mut().take_added_fonts()
    }

    /// Adds the host's font file or collection `data` to the fonts the runtime's canvases, and its
    /// workers', set text in, as VectorCraft adds the fonts it has that aren't installed; `false`
    /// when it isn't one.
    pub fn add_font(&mut self, data: Arc<dyn AsRef<[u8]> + Send + Sync>) -> bool {
        let mut host = self.host.borrow_mut();
        host.canvases.as_mut().is_some_and(|canvases| canvases.fonts.add_host(parley::fontique::Blob::new(data)))
    }

    /// Sets the family the runtime's canvases set text in when none of its font's families is
    /// found, before `sans-serif`, as VectorCraft's text falls back to its default family.
    pub fn set_fallback_family(&mut self, family: &str) {
        if let Some(canvases) = self.host.borrow_mut().canvases.as_mut() {
            canvases.fonts.host.fallback = Some(family.to_owned());
        }
    }

    /// Adds the host's own natives `group` to what the bundle reads them from (`__scriptographer`),
    /// as VectorCraft adds `effects`.
    pub fn add_natives(&mut self, group: &str, natives: Vec<(&str, E::Handle)>) -> Result<(), Error> {
        let shared = self.host.borrow().shared.clone().ok_or_else(|| Error::Script("the bundle is not set up".into()))?;
        self.engine.with_call(|call| {
            let object = call.new_object()?;
            for (name, function) in natives {
                call.set(&object, name, &Value::Js(function))?;
            }
            call.set(&shared, group, &Value::Js(object))
        })
    }

    /// The engine, for a host's bridge to its documents.
    pub fn engine(&mut self) -> &mut E {
        &mut self.engine
    }

    /// The state behind the runtime's host functions.
    pub fn host(&self) -> &Rc<RefCell<Host<E::Handle>>> {
        &self.host
    }

    /// Paper.js's `paper` object.
    pub fn paper(&self) -> &E::Handle {
        &self.paper
    }
}

impl<H> Scope<H> {
    /// The scope's `PaperScope`.
    pub fn handle(&self) -> &H {
        &self.0
    }
}

/// A pointer event for a script's tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseEvent {
    Down,
    /// A move, which is a drag while the button is down.
    Move,
    Up,
}

/// The keys held during a pointer or key event, as Paper.js's `Key.modifiers` has them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub shift: bool,
    pub control: bool,
    pub alt: bool,
    pub meta: bool,
}

/// A key going down or up as scripts' `document` gets it, a `KeyboardEvent`: its `key` and `code`
/// as the UI Events standard names them (`a`, `A`, `Enter`, `ArrowLeft`; `KeyA`, `Digit1`), and
/// whether it repeats.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    pub down: bool,
    pub key: String,
    pub code: String,
    pub repeat: bool,
    pub modifiers: Modifiers,
}

impl<E: Engine> Runtime<E> {
    /// Whether the script in `scope` made a tool: it defines mouse or key handlers, or uses `tool`.
    pub fn has_tool(&mut self, scope: &Scope<E::Handle>) -> Result<bool, Error> {
        self.engine.with_call(|call| Ok(matches!(call.get(&scope.0, "tool")?, Value::Js(_))))
    }

    /// Sends a pointer event at `point`, in document coordinates, to the view of `scope`
    /// (`view.dispatchMouseEvent()`): the tool's `onMouseDown`, `onMouseDrag`, `onMouseUp` and
    /// `onMouseMove` run, drags as often as `tool.minDistance`, `maxDistance` and `fixedDistance`
    /// say, and so do the handlers of the items and the view. `time` is the event's `time`, in
    /// seconds.
    pub fn mouse_event(
        &mut self,
        scope: &Scope<E::Handle>,
        event: MouseEvent,
        point: (f64, f64),
        modifiers: Modifiers,
        time: f64,
    ) -> Result<(), Error> {
        let paper = &self.paper;
        self.engine.with_call(|call| {
            let options = event_options(call, modifiers)?;
            call.set(&options, "time", &Value::Number(time))?;
            let kind = match event {
                MouseEvent::Down => "mousedown",
                MouseEvent::Move => "mousemove",
                MouseEvent::Up => "mouseup",
            };
            let constructor = object(call, paper, "Point")?;
            let point = call.construct(&constructor, &[Value::Number(point.0), Value::Number(point.1)])?;
            let view = object(call, &scope.0, "view")?;
            method(call, &view, "dispatchMouseEvent", &[Value::String(kind.into()), point, Value::Js(options)])?;
            Ok(())
        })
    }

    /// The user picked the script's tool (`true`) or another one: its `onActivate` runs (again,
    /// when it was already the active tool), or its `onDeactivate`.
    pub fn activate_tool(&mut self, scope: &Scope<E::Handle>, active: bool) -> Result<(), Error> {
        self.engine.with_call(|call| {
            let Value::Js(tool) = call.get(&scope.0, "tool")? else {
                return Ok(());
            };
            if active {
                method(call, &tool, "activate", &[])?;
            } else {
                method(call, &tool, "emit", &[Value::String("deactivate".into())])?;
            }
            Ok(())
        })
    }

    /// Whether the tool of the script in `scope` handles keys: it has `onKeyDown` or `onKeyUp`.
    pub fn has_key_handlers(&mut self, scope: &Scope<E::Handle>) -> Result<bool, Error> {
        self.engine.with_call(|call| {
            let Value::Js(tool) = call.get(&scope.0, "tool")? else {
                return Ok(false);
            };
            for kind in ["keydown", "keyup"] {
                if matches!(method(call, &tool, "responds", &[Value::String(kind.into())])?, Value::Bool(true)) {
                    return Ok(true);
                }
            }
            Ok(false)
        })
    }

    /// Sends a key going down (or up) to the view of `scope` (`view.dispatchKeyEvent()`): the
    /// tool's `onKeyDown` and `onKeyUp` run. `key` is the key's name as Paper.js has it (`a`,
    /// `enter`, `left`, `page-up`…), `character` what it types, if anything. Whether a handler
    /// prevented the key's default (returned `false` or called `event.preventDefault()`): the host
    /// then leaves it, and gives the others to its own shortcuts.
    pub fn key_event(
        &mut self,
        scope: &Scope<E::Handle>,
        down: bool,
        key: &str,
        character: Option<&str>,
        modifiers: Modifiers,
    ) -> Result<bool, Error> {
        self.engine.with_call(|call| {
            let options = event_options(call, modifiers)?;
            if let Some(character) = character {
                call.set(&options, "character", &Value::String(character.into()))?;
            }
            let view = object(call, &scope.0, "view")?;
            let kind = if down { "keydown" } else { "keyup" };
            let prevented = method(call, &view, "dispatchKeyEvent", &[Value::String(kind.into()), Value::String(key.into()), Value::Js(options)])?;
            Ok(matches!(prevented, Value::Bool(true)))
        })
    }

    /// Fires `key` at the script's `document`, from where it bubbles up to its `window`, as in a
    /// browser: `keydown` or `keyup`. Whether a listener prevented its default.
    pub fn document_key(&mut self, key: &Key) -> Result<bool, Error> {
        self.engine.with_call(|call| {
            let init = call.new_object()?;
            call.set(&init, "key", &Value::String(key.key.clone()))?;
            call.set(&init, "code", &Value::String(key.code.clone()))?;
            let Modifiers { shift, control, alt, meta } = key.modifiers;
            for (name, value) in [("repeat", key.repeat), ("shiftKey", shift), ("ctrlKey", control), ("altKey", alt), ("metaKey", meta)] {
                call.set(&init, name, &Value::Bool(value))?;
            }
            let kind = if key.down { "keydown" } else { "keyup" };
            Ok(matches!(call_bundle(call, "dispatchKey", &[Value::String(kind.into()), Value::Js(init)])?, Value::Bool(true)))
        })
    }

    /// Whether the script listens for keys on its `document` or `window`, which keeps it running.
    pub fn has_key_listeners(&mut self) -> Result<bool, Error> {
        self.engine.with_call(|call| Ok(matches!(call_bundle(call, "hasKeyListeners", &[])?, Value::Bool(true))))
    }
}

/// The options of an event Paper.js dispatches: the keys held.
fn event_options<H>(call: &mut dyn Call<H>, modifiers: Modifiers) -> Result<H, Error> {
    let held = call.new_object()?;
    for (name, down) in [("shift", modifiers.shift), ("control", modifiers.control), ("alt", modifiers.alt), ("meta", modifiers.meta)] {
        call.set(&held, name, &Value::Bool(down))?;
    }
    let options = call.new_object()?;
    call.set(&options, "modifiers", &Value::Js(held))?;
    Ok(options)
}

/// Defines the property `name` of `target`, which `getter` gives and `setter`, when there is one,
/// changes; read-only without it.
pub fn define_accessor<H: Clone>(call: &mut dyn Call<H>, global: &H, target: &H, name: &str, getter: H, setter: Option<H>) -> Result<(), Error> {
    let descriptor = call.new_object()?;
    call.set(&descriptor, "get", &Value::Js(getter))?;
    if let Some(setter) = setter {
        call.set(&descriptor, "set", &Value::Js(setter))?;
    }
    call.set(&descriptor, "enumerable", &Value::Bool(true))?;
    let object_class = object(call, global, "Object")?;
    method(call, &object_class, "defineProperty", &[Value::Js(target.clone()), Value::String(name.into()), Value::Js(descriptor)])?;
    Ok(())
}

/// JavaScript's `Boolean(value)`.
pub fn truthy<H>(value: &Value<H>) -> bool {
    match value {
        Value::Undefined | Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => *n != 0.0 && !n.is_nan(),
        Value::String(text) => !text.is_empty(),
        Value::Js(_) => true,
    }
}

/// The handle in `value`, or an error naming what was expected.
pub fn handle<H>(value: Value<H>, name: &str) -> Result<H, Error> {
    match value {
        Value::Js(handle) => Ok(handle),
        _ => Err(Error::Script(format!("`{name}` is not an object"))),
    }
}

/// `print(text)`: a line of the script's output ([`Runtime::take_output`]), as the console writes
/// it (core's `src/console.js`).
fn print<H>(call: &mut dyn Call<H>, _this: &Value<H>, args: &[Value<H>]) -> Result<Value<H>, Error> {
    let line = call.to_string(args.first().unwrap_or(&Value::Undefined))?;
    call.host()?.borrow_mut().print(line);
    Ok(Value::Undefined)
}

/// The path of a Paper.js path's segments, `[x, y, inX, inY, outX, outY]` each, absolute: a curve
/// between two, or a line where both handles are at the points.
fn outline(closed: bool, coordinates: &[f64]) -> overlay::BezPath {
    let mut path = overlay::BezPath::new();
    let segments: Vec<[overlay::Point; 3]> = coordinates
        .as_chunks()
        .0
        .iter()
        .map(|&[x, y, in_x, in_y, out_x, out_y]| [(x, y).into(), (in_x, in_y).into(), (out_x, out_y).into()])
        .collect();
    let Some(&[first, ..]) = segments.first() else {
        return path;
    };
    path.move_to(first);
    let back = segments.first().filter(|_| closed);
    for (&[from, _, out], &[to, handle_in, _]) in segments.iter().zip(segments.iter().skip(1).chain(back)) {
        if out == from && handle_in == to {
            path.line_to(to);
        } else {
            path.curve_to(out, handle_in, to);
        }
    }
    if closed {
        path.close_path();
    }
    path
}

/// Calls the function `name` the bundle gave the runtime (core's `src/index.js`) with `args`.
pub fn call_bundle<H: Clone>(call: &mut dyn Call<H>, name: &str, args: &[Value<H>]) -> Result<Value<H>, Error> {
    let shared = call.host()?.borrow().shared.clone().ok_or_else(|| Error::Script("the bundle is not set up".into()))?;
    method(call, &shared, name, args)
}

/// The realm's class `name`, as scripts see it: one of the engine's, the runtime's, or of what's
/// written in JavaScript.
pub fn global_class<H: Clone>(call: &mut dyn Call<H>, name: &str) -> Result<H, Error> {
    let global = call.host()?.borrow().global.clone().ok_or_else(|| Error::Script("no global object".into()))?;
    object(call, &global, name)
}

/// The object `owner[key]`.
pub fn object<H>(call: &mut dyn Call<H>, owner: &H, key: &str) -> Result<H, Error> {
    handle(call.get(owner, key)?, key)
}

/// Calls the method `owner[key]` with `args`.
pub fn method<H: Clone>(call: &mut dyn Call<H>, owner: &H, key: &str, args: &[Value<H>]) -> Result<Value<H>, Error> {
    let function = object(call, owner, key)?;
    call.call(&function, &Value::Js(owner.clone()), args)
}

/// What every runtime starts with: the plain globals Paper.js reads as it loads, Acorn and
/// Paper.js. It makes no host functions, so V8 can start runtimes from a snapshot of it.
fn prelude<E: Engine>(engine: &mut E) -> Result<(), Error> {
    let global = engine.global()?;
    engine.with_call(|call| {
        call.set(&global, "self", &Value::Js(global.clone()))?;
        // Paper.js reads the platform from the user agent, for its key modifiers.
        let navigator = call.new_object()?;
        let user_agent = format!("VectorCraft ({})", std::env::consts::OS);
        call.set(&navigator, "userAgent", &Value::String(user_agent))?;
        set_language(call, &navigator, "en-US")?;
        // For scripts that size their pools of workers by it:
        let processors = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
        call.set(&navigator, "hardwareConcurrency", &Value::Number(processors as f64))?;
        call.set(&global, "navigator", &Value::Js(navigator))
    })?;
    engine.eval(ACORN)?;
    engine.eval(PAPER_JS)?;
    Ok(())
}

/// Sets `navigator.language` to `language`, and `navigator.languages` to a list of it.
fn set_language<H: Clone>(call: &mut dyn Call<H>, navigator: &H, language: &str) -> Result<(), Error> {
    call.set(navigator, "language", &Value::String(language.to_owned()))?;
    let languages = call.new_array(&[Value::String(language.to_owned())])?;
    call.set(navigator, "languages", &Value::Js(languages))
}

/// The host's globals Paper.js expects in a web worker, after the prelude: the timers
/// (`setInterval` for its frame loop), and the browser's `requestAnimationFrame`.
fn install_globals<E: Engine>(engine: &mut E) -> Result<(), Error> {
    let global = engine.global()?;
    let set_interval = engine.function("setInterval", |call, _, args| set_timer(call, args, true))?;
    let set_timeout = engine.function("setTimeout", |call, _, args| set_timer(call, args, false))?;
    let clear_timer = engine.function("clearInterval", clear_timer)?;
    let request_frame = engine.function("requestAnimationFrame", request_frame)?;
    let cancel_frame = engine.function("cancelAnimationFrame", cancel_frame)?;
    engine.with_call(|call| {
        call.set(&global, "setInterval", &Value::Js(set_interval))?;
        call.set(&global, "setTimeout", &Value::Js(set_timeout))?;
        // As in browsers, both clear either kind of timer.
        call.set(&global, "clearInterval", &Value::Js(clear_timer.clone()))?;
        call.set(&global, "clearTimeout", &Value::Js(clear_timer))?;
        call.set(&global, "requestAnimationFrame", &Value::Js(request_frame))?;
        call.set(&global, "cancelAnimationFrame", &Value::Js(cancel_frame))
    })
}

/// `setInterval(callback, delay, ...args)` when it `repeats`, else `setTimeout(callback, delay,
/// ...args)`.
pub(crate) fn set_timer<H: Clone>(call: &mut dyn Call<H>, args: &[Value<H>], repeats: bool) -> Result<Value<H>, Error> {
    let Some(Value::Js(callback)) = args.first() else {
        let name = if repeats { "setInterval" } else { "setTimeout" };
        return Err(Error::Script(format!("{name}: the callback is not a function")));
    };
    let delay = match args.get(1) {
        Some(delay) => call.to_number(delay)?,
        None => 0.0,
    };
    let delay = if delay.is_finite() { delay.max(0.0) } else { 0.0 };
    let args = args.get(2..).unwrap_or_default().to_vec();
    let host = call.host()?;
    let mut host = host.borrow_mut();
    let id = host.next_interval_id.wrapping_add(1);
    host.next_interval_id = id;
    let due = host.now + delay;
    host.intervals.push(Interval { id, callback: callback.clone(), args, delay, due, repeats });
    Ok(Value::Number(f64::from(id)))
}

/// `requestAnimationFrame(callback)`: runs `callback` with the time on the next frame.
fn request_frame<H: Clone>(call: &mut dyn Call<H>, _this: &Value<H>, args: &[Value<H>]) -> Result<Value<H>, Error> {
    let Some(Value::Js(callback)) = args.first() else {
        return Err(Error::Type("requestAnimationFrame: the callback is not a function".into()));
    };
    let host = call.host()?;
    let mut host = host.borrow_mut();
    let id = host.next_interval_id.wrapping_add(1);
    host.next_interval_id = id;
    host.frames.push((id, callback.clone()));
    Ok(Value::Number(f64::from(id)))
}

fn cancel_frame<H>(call: &mut dyn Call<H>, _this: &Value<H>, args: &[Value<H>]) -> Result<Value<H>, Error> {
    if let Some(Value::Number(id)) = args.first() {
        call.host()?.borrow_mut().frames.retain(|(frame, _)| f64::from(*frame) != *id);
    }
    Ok(Value::Undefined)
}

fn clear_timer<H>(call: &mut dyn Call<H>, _this: &Value<H>, args: &[Value<H>]) -> Result<Value<H>, Error> {
    if let Some(Value::Number(id)) = args.first() {
        call.host()?.borrow_mut().intervals.retain(|interval| f64::from(interval.id) != *id);
    }
    Ok(Value::Undefined)
}
