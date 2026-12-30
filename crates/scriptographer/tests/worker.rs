//! Scripts on threads of their own: requests go to the script's thread, replies come back.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#![cfg(not(target_arch = "wasm32"))]

use std::time::Duration;

use serde_json::{Value, json};
use vectorcraft_engine::Session;
use vectorcraft_scriptographer::worker::{Reply, Request, Work, Worker};
use vectorcraft_scriptographer::{Action, DocumentFile, OpenDocument, Setup};

const WAIT: Duration = Duration::from_secs(10);

/// Sends `params` as `document.patch` of the active document as it is now, as the app does.
fn apply_patch(s: &mut Session, params: &Value) -> vectorcraft_engine::Result<Value> {
    let params = vectorcraft_engine::cmd::patch::based(s.active().unwrap(), params.clone());
    s.execute("document.patch", &params)
}

fn session() -> Session {
    let mut s = Session::new();
    s.execute("file.new", &json!({})).unwrap();
    s.execute("shape.rectangle", &json!({"x": 10, "y": 10, "width": 30, "height": 20})).unwrap();
    s
}

fn spawn() -> Worker {
    STARTED.set(Some(std::time::Instant::now()));
    Worker::spawn((400.0, 300.0), Setup::default()).unwrap()
}

thread_local! {
    /// When this test's worker started: the app's time 0 for its script.
    static STARTED: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
    /// When the script's next turn is due, as its last `Done` said.
    static WAKE: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
}

/// Sends `work` as the script starts.
fn send(s: &Session, worker: &Worker, work: Work) {
    send_at(s, worker, 0.0, work);
}

/// Sends `work` once `now` milliseconds have passed since the worker started, and a frame once the
/// script's next turn is due too, as the app sends it ([`wait_until`]).
fn send_at(s: &Session, worker: &Worker, now: f64, work: Work) {
    wait_until(now, matches!(work, Work::Frame));
    let st = s.active().unwrap();
    // The styles the app gives scripts.
    let paint = &s.paint;
    let style = vectorcraft_scriptographer::host::current_style(&paint.fill, &paint.stroke, paint.stroke_width, &s.new_type_style().fill);
    worker.send(Request::Run {
        uid: st.uid,
        documents: open_documents(s),
        formats: formats(),
        artboard: 0,
        style,
        transform_pattern_tiles: s.prefs.transform_pattern_tiles,
        view: None,
        layer: None,
        work,
    });
}

/// The session's open documents, as the app sends them with each run.
fn open_documents(s: &Session) -> Vec<OpenDocument> {
    s.documents()
        .iter()
        .map(|st| OpenDocument {
            uid: st.uid,
            doc: st.doc.clone(),
            selection: st.selection.clone(),
            file: DocumentFile { name: st.title(), path: st.path.clone(), modified: st.is_dirty() },
        })
        .collect()
}

/// The app's export formats, as it sends them with each run.
fn formats() -> std::sync::Arc<serde_json::Value> {
    static FORMATS: std::sync::OnceLock<std::sync::Arc<serde_json::Value>> = std::sync::OnceLock::new();
    let formats =
        || std::sync::Arc::new(vectorcraft_scriptographer::export_formats(&Session::new().execute("document.formats", &json!({})).unwrap()));
    FORMATS.get_or_init(formats).clone()
}

/// Waits until `now` milliseconds have passed since the worker started, and, for a `frame`, until
/// the script's next turn is due: the script's timers go by its runtime's clock.
fn wait_until(now: f64, frame: bool) {
    let started = STARTED.get().unwrap_or_else(std::time::Instant::now);
    let mut due = started + std::time::Duration::from_secs_f64(now / 1000.0);
    if frame {
        due = due.max(WAKE.get().unwrap_or(due));
    }
    std::thread::sleep(due.saturating_duration_since(std::time::Instant::now()));
}

/// Applies the replies until `Done`, as the app does, and returns `Done`'s error.
fn settle(s: &mut Session, worker: &Worker) -> Option<String> {
    settle_output(s, worker).1
}

/// Applies the replies until `Done`, and returns what the script logged and its error. What it
/// asked of its documents, the app does after its changes, and answers, until it asks no more.
fn settle_output(s: &mut Session, worker: &Worker) -> (Vec<String>, Option<String>) {
    let mut actions = Vec::new();
    let mut logged = Vec::new();
    loop {
        match worker.recv(WAIT).expect("a reply") {
            Reply::Documents(asked) => actions.extend(asked),
            Reply::Changes { patch, .. } => {
                let result = apply_patch(s, &patch.unwrap()).unwrap();
                let st = s.active().unwrap();
                worker.send(Request::Applied { result, doc: st.doc.clone(), selection: st.selection.clone(), behind: false });
            }
            Reply::Done { output, error, wake, .. } => {
                WAKE.set(wake.map(|wake| std::time::Instant::now() + std::time::Duration::from_secs_f64(wake / 1000.0)));
                logged.extend(output);
                if error.is_some() || actions.is_empty() {
                    return (logged, error);
                }
                for (id, action) in std::mem::take(&mut actions) {
                    let answer = perform(s, worker, &action);
                    send(s, worker, Work::Settle(id, answer));
                }
            }
            Reply::Key { .. } => {}
            Reply::Ask(question) => panic!("unexpected dialog: {question}"),
        }
    }
}

/// Does what a script asked of its documents, as the app does, without its dialogs.
fn perform(s: &mut Session, worker: &Worker, action: &Action) -> Result<Option<u64>, String> {
    let index = |s: &Session, uid: u64| s.documents().iter().position(|d| d.uid == uid).ok_or("the document closed".to_string());
    let active = s.active().unwrap().uid;
    // Runs `command` with the document `uid` active, and makes the one active before active again.
    let with = |s: &mut Session, uid: u64, command: &str, params: serde_json::Value| -> Result<Option<u64>, String> {
        s.execute("document.activate", &json!({ "index": index(s, uid)? })).map_err(|e| e.to_string())?;
        let result = s.execute(command, &params).map(|_| None).map_err(|e| e.to_string());
        s.execute("document.activate", &json!({ "index": index(s, active)? })).map_err(|e| e.to_string())?;
        result
    };
    let made = |s: &mut Session, activate: bool| -> Result<Option<u64>, String> {
        let uid = s.active().unwrap().uid;
        if !activate {
            s.execute("document.activate", &json!({ "index": index(s, active)? })).map_err(|e| e.to_string())?;
        }
        Ok(Some(uid))
    };
    match action {
        Action::Open { path, activate } => {
            s.execute("document.open", &json!({ "path": path })).map_err(|e| e.to_string())?;
            made(s, *activate)
        }
        Action::Create { size, activate } => {
            let params = size.map_or(json!({}), |(width, height)| json!({ "width": width, "height": height }));
            s.execute("file.new", &params).map_err(|e| e.to_string())?;
            made(s, *activate)
        }
        Action::Save { uid, path } => with(s, *uid, "file.saveAs", json!({ "path": path })),
        Action::Export { uid, path, format } => with(s, *uid, "document.export", json!({ "path": path, "format": format })),
        Action::Show { uid } => s.execute("document.activate", &json!({ "index": index(s, *uid)? })).map(|_| None).map_err(|e| e.to_string()),
        Action::Close { uid } => {
            s.execute("file.close", &json!({ "index": index(s, *uid)? })).map_err(|e| e.to_string())?;
            worker.send(Request::Closed(*uid));
            Ok(None)
        }
    }
}

fn left(s: &Session) -> f64 {
    s.active().unwrap().doc.layers[0].children().unwrap()[0].geometric_bounds().unwrap().x0
}

/// The ids of the first layer's children, from the bottom up.
fn child_ids(s: &Session) -> Vec<vectorcraft_doc::NodeId> {
    s.active().unwrap().doc.layers[0].children().unwrap().iter().map(|child| child.id).collect()
}

#[test]
fn a_script_runs_on_its_thread_and_its_changes_come_back() {
    let mut s = session();
    let worker = spawn();
    send(&s, &worker, Work::Execute("var item = project.activeLayer.firstChild\nfunction onFrame() { item.position += [10, 0] }".into()));
    assert_eq!(settle(&mut s, &worker), None);
    for (i, now) in [20.0, 40.0].into_iter().enumerate() {
        send_at(&s, &worker, now, Work::Frame);
        assert_eq!(settle(&mut s, &worker), None);
        assert_eq!(left(&s), 20.0 + 10.0 * i as f64, "each frame moves it");
    }
}

/// Scripts save, export, make, open, show and close documents: the app does it as the script's
/// work is done, and the script goes on as it answers, its documents as they now are.
#[test]
fn scripts_save_export_open_and_close_documents() {
    let dir = std::env::temp_dir().join(format!("scriptographer-worker-documents-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // A document of another session's, for the script to open.
    let mut other = session();
    other.execute("file.saveAs", &json!({ "path": dir.join("other.vectorcraft") })).unwrap();
    let mut s = session();
    let worker = spawn();
    let dir_js = serde_json::to_string(dir.to_str().unwrap()).unwrap();
    send(
        &s,
        &worker,
        Work::Execute(format!(
            "const dir = {dir_js};\n\
            (async () => {{\n\
              const saved = project\n\
              project.activeLayer.firstChild.fillColor = 'red'\n\
              await project.save(dir + '/saved.vectorcraft')\n\
              console.log(project.file.path.endsWith('saved.vectorcraft'), project.modified)\n\
              await project.export(dir + '/saved.svg')\n\
              await project.save(dir + '/saved.svg').catch(e => console.log(e.message))\n\
              const made = await Project.create([200, 100], {{ activate: false }})\n\
              console.log(paper.projects.length, made !== project, paper.project === project)\n\
              const opened = await Project.open(dir + '/other.vectorcraft')\n\
              console.log(opened.name, opened === project, opened.activeLayer.firstChild.bounds.width)\n\
              await saved.show()\n\
              await made.close()\n\
              await Project.open(dir + '/missing.vectorcraft').catch(() => console.log('missing'))\n\
              console.log(paper.projects.length, project === saved)\n\
            }})()"
        )),
    );
    let (output, error) = settle_output(&mut s, &worker);
    assert_eq!(error, None);
    assert_eq!(
        output,
        [
            "true false",
            "Unable to save '{}' as a VectorCraft document: export() writes other formats.",
            "2 true true",
            "other.vectorcraft true 30",
            "missing",
            "2 true",
        ]
        .map(|line| line.replace("{}", &format!("{}/saved.svg", dir.display()))),
        "it went on as each was done, its documents as they then were"
    );
    let svg = std::fs::read_to_string(dir.join("saved.svg")).unwrap();
    assert!(svg.contains("red") || svg.contains("#f00") || svg.contains("#ff0000"), "its export has the change it made first: {svg}");
    let titles: Vec<String> = s.documents().iter().map(|d| d.title()).collect();
    assert_eq!(titles, ["saved.vectorcraft", "other.vectorcraft"], "the one it made closed");
    assert_eq!(s.active().unwrap().title(), "saved.vectorcraft", "the one it showed is in front");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A document opened from a legacy `.drawcraft` file saves back to that same path with
/// `project.save()` and no argument, as a `.vectorcraft` one does.
#[test]
fn a_script_saves_a_document_it_opened_from_a_drawcraft_file() {
    let dir = std::env::temp_dir().join(format!("scriptographer-worker-legacy-save-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // A document of another session's, saved and renamed to the legacy extension, for the script to open.
    let mut other = session();
    other.execute("file.saveAs", &json!({ "path": dir.join("legacy.vectorcraft") })).unwrap();
    std::fs::rename(dir.join("legacy.vectorcraft"), dir.join("legacy.drawcraft")).unwrap();
    let before = std::fs::read(dir.join("legacy.drawcraft")).unwrap();
    let mut s = Session::new();
    s.execute("document.open", &json!({ "path": dir.join("legacy.drawcraft") })).unwrap();
    let worker = spawn();
    send(
        &s,
        &worker,
        Work::Execute(
            "project.activeLayer.firstChild.fillColor = 'red';\n\
             (async () => {\n\
               await project.save()\n\
               console.log(project.file.path.endsWith('legacy.drawcraft'), project.modified)\n\
             })()"
                .into(),
        ),
    );
    let (output, error) = settle_output(&mut s, &worker);
    assert_eq!(error, None);
    assert_eq!(output, ["true false"], "it saved to its own legacy path and is no longer modified");
    assert_ne!(std::fs::read(dir.join("legacy.drawcraft")).unwrap(), before, "saving wrote the change to its own file");
    assert!(!s.active().unwrap().is_dirty(), "saved, so not modified");
    let titles: Vec<String> = s.documents().iter().map(|d| d.title()).collect();
    assert_eq!(titles, ["legacy.drawcraft"]);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A script that loops forever stops when the app interrupts it, as Stop does.
#[test]
fn an_endless_loop_stops_when_interrupted() {
    let mut s = session();
    let worker = spawn();
    send(&s, &worker, Work::Execute("while (true) {}".into()));
    assert!(worker.recv(Duration::from_millis(200)).is_none(), "it loops, and the app goes on");
    worker.interrupt();
    assert!(settle(&mut s, &worker).is_some(), "it stopped with an error");
}

/// A script stopped while a host function calls back into it stops too, though it catches what
/// that function throws.
#[cfg(feature = "v8")]
#[test]
fn a_script_stopped_in_a_host_call_stops() {
    let mut s = session();
    let worker = spawn();
    send(&s, &worker, Work::Execute("for (;;) { try { structuredClone({ get a() { for (;;) {} } }) } catch {} }".into()));
    assert!(worker.recv(Duration::from_millis(200)).is_none(), "it loops");
    worker.interrupt();
    assert!(settle(&mut s, &worker).is_some(), "it stopped with an error");
}

/// A frame that adds an item to a layer of many leaves the layer's other children as they are: the
/// layer is written without them. `examples/frames.rs` times it, and the three below.
#[test]
fn adding_to_a_big_layer_keeps_its_children() {
    let mut s = session();
    let worker = spawn();
    let script = "for (var i = 0; i < 40000; i++) Path.circle([i % 200 * 5, Math.floor(i / 200) * 5], 2)\n\
                  function onFrame() { Path.circle([0, 0], 1) }";
    send(&s, &worker, Work::Execute(script.into()));
    assert_eq!(settle(&mut s, &worker), None);
    let before = child_ids(&s);
    for now in [20.0, 40.0] {
        send_at(&s, &worker, now, Work::Frame);
        assert_eq!(settle(&mut s, &worker), None);
    }
    let after = child_ids(&s);
    assert_eq!(after.len(), before.len() + 2, "each frame adds one");
    assert!(after.starts_with(&before), "on top of the others");
}

/// New items that a frame adds to a layer of many go in where the script puts them: on top by
/// their places, and below each other with the layer's children.
#[test]
fn new_items_go_on_top_of_a_big_layer_or_below_it() {
    let mut s = session();
    let worker = spawn();
    let script = "for (var i = 0; i < 40000; i++) Path.circle([i % 200 * 5, Math.floor(i / 200) * 5], 2)\n\
                  var layer = project.activeLayer\n\
                  function onFrame() { for (var i = 0; i < 2; i++) globalThis.below ? layer.insertChild(0, new Path()) : new Path() }";
    send(&s, &worker, Work::Execute(script.into()));
    assert_eq!(settle(&mut s, &worker), None);
    for (now, below) in [(20.0, false), (40.0, true)] {
        send(&s, &worker, Work::Execute(format!("globalThis.below = {below}")));
        assert_eq!(settle(&mut s, &worker), None);
        let before = child_ids(&s);
        send_at(&s, &worker, now, Work::Frame);
        assert_eq!(settle(&mut s, &worker), None);
        let after = child_ids(&s);
        assert_eq!(after.len(), before.len() + 2);
        assert!(if below { after.ends_with(&before) } else { after.starts_with(&before) }, "below: {below}");
    }
}

/// A script sees a selection of many objects, and its frames leave it as it is.
#[test]
fn frames_keep_a_big_selection() {
    let mut s = session();
    for i in 0..20000 {
        s.execute("shape.ellipse", &json!({"x": (i % 200) * 5, "y": (i / 200) * 5, "width": 4, "height": 3})).unwrap();
    }
    s.execute("select.all", &json!({})).unwrap();
    let selected = s.active().unwrap().selection.clone();
    let worker = spawn();
    send(&s, &worker, Work::Execute("function onFrame() { console.log(project.selectedItems.length) }".into()));
    assert_eq!(settle(&mut s, &worker), None);
    send_at(&s, &worker, 20.0, Work::Frame);
    assert_eq!(settle_output(&mut s, &worker), (vec!["20001".into()], None));
    assert_eq!(s.active().unwrap().selection, selected);
}

/// After an edit in a big layer, a script catches up: it measures the bounds it asks for as they
/// now are.
#[test]
fn a_script_sees_an_edit_in_a_big_layer() {
    let mut s = session();
    for i in 0..20000 {
        s.execute("shape.ellipse", &json!({"x": (i % 200) * 5, "y": (i / 200) * 5, "width": 4, "height": 3})).unwrap();
    }
    let worker = spawn();
    send(&s, &worker, Work::Execute("function onFrame() { console.log(project.activeLayer.children[100].bounds.x) }".into()));
    assert_eq!(settle(&mut s, &worker), None);
    send_at(&s, &worker, 20.0, Work::Frame);
    assert_eq!(settle_output(&mut s, &worker), (vec!["495".into()], None));
    let id = child_ids(&s)[100].0;
    s.execute("object.move", &json!({"ids": [id], "dx": 1, "dy": 0})).unwrap();
    send_at(&s, &worker, 40.0, Work::Frame);
    assert_eq!(settle_output(&mut s, &worker), (vec!["496".into()], None));
}

/// A script that fills V8's heap stops with an error, where V8 would end the app.
#[cfg(feature = "v8")]
#[test]
fn a_script_that_runs_out_of_memory_stops() {
    let mut s = session();
    let worker = spawn();
    send(&s, &worker, Work::Execute("const all = []\nfor (;;) all.push(new Array(1e6).fill(1.5))".into()));
    let error = settle(&mut s, &worker).expect("an error");
    assert!(error.contains("ran out of memory"), "{error}");
}

/// A change list whose length a script made up ends its work with an error, not the app.
#[test]
fn a_made_up_change_list_is_an_error() {
    let mut s = session();
    let worker = spawn();
    send(&s, &worker, Work::Execute("project.activeLayer.firstChild.position.x += 1\nproject.takeChanges = () => ({ length: 1e18 })".into()));
    assert!(settle(&mut s, &worker).is_some(), "an error");
}

/// Stopped before its runtime is made, a script stops as soon as it runs, where the stop was lost.
#[test]
fn a_script_stopped_as_it_starts_stops() {
    let mut s = session();
    let worker = spawn();
    worker.interrupt();
    send(&s, &worker, Work::Execute("while (true) {}".into()));
    assert!(settle(&mut s, &worker).is_some(), "it stopped with an error");
}

/// A dialog waits on the script's thread for the app's answer.
#[test]
fn a_dialog_waits_for_the_answer() {
    let s = session();
    let worker = spawn();
    send(&s, &worker, Work::Execute("console.log(Dialog.confirm('Sure?'))".into()));
    let Some(Reply::Ask(question)) = worker.recv(WAIT) else { panic!("a question") };
    assert_eq!(question["message"], "Sure?");
    assert!(worker.recv(Duration::from_millis(100)).is_none(), "the script waits");
    worker.send(Request::Answer(json!(true)));
    let Some(Reply::Done { output, error: None, .. }) = worker.recv(WAIT) else { panic!("done") };
    assert_eq!(output, ["true"]);
}

/// A document that closes while a script waits on a dialog takes its project once the dialog is
/// answered.
#[test]
fn a_document_that_closes_during_a_dialog_takes_its_project() {
    let mut s = session();
    s.execute("file.new", &json!({})).unwrap();
    let worker = spawn();
    s.set_active(0);
    send(&s, &worker, Work::Execute("1".into()));
    assert_eq!(settle(&mut s, &worker), None);
    let first = s.documents()[0].uid;
    s.set_active(1);
    send(&s, &worker, Work::Execute("Dialog.alert('Wait')".into()));
    let Some(Reply::Ask(_)) = worker.recv(WAIT) else { panic!("a question") };
    s.execute("file.close", &json!({"index": 0})).unwrap();
    worker.send(Request::Closed(first));
    worker.send(Request::Answer(json!(true)));
    assert_eq!(settle(&mut s, &worker), None);
    send(&s, &worker, Work::Execute("console.log(paper.projects.length)".into()));
    let Some(Reply::Done { output, error: None, .. }) = worker.recv(WAIT) else { panic!("done") };
    assert_eq!(output, ["1"], "the closed document's project is gone");
}

/// Text on a path that a script moves goes on moving with it after the app changes the text, as
/// when the user selects all and clears the fill.
#[test]
fn text_on_a_path_keeps_its_path_when_the_app_changes_it() {
    let mut s = session();
    let worker = spawn();
    let script = "var path = Path.circle([100, 100], 25)\n\
                  var text = new PathText(path)\n\
                  text.content = 'This text runs along the path.'\n\
                  function onFrame() { path.position += [10, 0] }";
    send(&s, &worker, Work::Execute(script.into()));
    assert_eq!(settle(&mut s, &worker), None);
    let path_left = |s: &Session| {
        let st = s.active().unwrap();
        st.doc.layers[0].children().unwrap().iter().find_map(|n| match &n.kind {
            vectorcraft_doc::NodeKind::Text(t) => t.kind.path_span().and(n.geometric_bounds()).map(|b| b.x0),
            _ => None,
        })
    };
    send_at(&s, &worker, 20.0, Work::Frame);
    assert_eq!(settle(&mut s, &worker), None);
    let before = path_left(&s).expect("the text on its path");
    s.execute("select.all", &json!({})).unwrap();
    s.execute("paint.setFill", &json!({"none": true})).unwrap();
    send_at(&s, &worker, 40.0, Work::Frame);
    assert_eq!(settle(&mut s, &worker), None);
    assert!(path_left(&s).unwrap() > before + 5.0, "the text moves on with its path");
}

/// New text takes the style the app's Type tool gives new type, a fill without a stroke, while new
/// paths take the app's current paint, a white fill and a black stroke by default.
#[test]
fn new_text_takes_the_text_style_and_new_paths_the_current_style() {
    let mut s = session();
    let worker = spawn();
    send(&s, &worker, Work::Execute("Path.rectangle([0, 0], [10, 10])\nnew PointText({ point: [20, 20], content: 'Hi' })".into()));
    assert_eq!(settle(&mut s, &worker), None);
    let st = s.active().unwrap();
    let nodes = st.doc.layers[0].children().unwrap();
    let text = nodes.iter().find_map(|n| match &n.kind {
        vectorcraft_doc::NodeKind::Text(t) => Some(t.runs[0].style.clone()),
        _ => None,
    });
    let text = text.expect("the text");
    assert_eq!(text.fill, vectorcraft_color::Paint::solid(vectorcraft_color::Color::BLACK), "black, as the fill is white");
    assert!(!text.has_stroke(), "no stroke");
    let path = nodes.iter().rev().find(|n| matches!(n.kind, vectorcraft_doc::NodeKind::Path { .. })).unwrap();
    assert!(!path.appearance.stroke().unwrap().paint.is_none(), "the path's stroke");
}

/// A pattern as the current fill is the document's pattern, which new paths take.
#[test]
fn new_paths_take_a_current_pattern_fill() {
    let mut s = session();
    let id = s.active().unwrap().doc.layers[0].children().unwrap()[0].id;
    s.execute("object.pattern.make", &json!({"ids": [id.0], "name": "Tiles", "width": 40, "height": 20, "edit": false})).unwrap();
    let fill = vectorcraft_color::Paint::Pattern { pattern: "Tiles".into(), xf: craft_geom::Affine::IDENTITY };
    s.paint.fill = fill.clone();
    let worker = spawn();
    send(&s, &worker, Work::Execute("Path.rectangle([0, 0], [10, 10])".into()));
    assert_eq!(settle(&mut s, &worker), None);
    let st = s.active().unwrap();
    let path = st.doc.layers[0].children().unwrap().last().unwrap().clone();
    assert_eq!(path.appearance.fill().map(|f| f.paint.clone()), Some(fill));
}

/// A font a script adds is in the app's font database once its turn is done, for the document's
/// text, as it is in the script's canvases.
#[test]
fn fonts_scripts_add_reach_the_apps_font_database() {
    use vectorcraft_text::test_fonts::{VERTICAL_FAMILY, vertical_font};
    let file = std::env::temp_dir().join(format!("scriptographer-added-font-{}.ttf", std::process::id()));
    std::fs::write(&file, vertical_font(false).unwrap()).unwrap();
    let known = || vectorcraft_text::FontDb::global().families().iter().any(|family| family == VERTICAL_FAMILY);
    assert!(!known(), "not before");
    let mut s = session();
    let worker = spawn();
    let script = format!("fonts.add(await new FontFace('Mine', await new LocalFile({:?}).arrayBuffer()).load())", file.to_string_lossy());
    send(&s, &worker, Work::Execute(script));
    assert_eq!(settle(&mut s, &worker), None);
    std::fs::remove_file(&file).unwrap();
    assert!(known(), "added");
}

/// A script's `view` is the document window's, and its project's `activeLayer` the document's
/// current layer; what the script changes of them goes back in its `Done`, for the app to take.
#[test]
fn scripts_see_and_change_the_window_and_the_current_layer() {
    let mut s = session();
    s.execute("layer.new", &json!({})).unwrap();
    let layers: Vec<u64> = s.active().unwrap().doc.layers.iter().map(|l| l.id.0).collect();
    let current = s.active().unwrap().current_layer().unwrap();
    // The window shows the document at 2x, its origin 100 pt left of the view's.
    let view = vectorcraft_scriptographer::overlay::View { width: 800.0, height: 600.0, pixel_ratio: 1.0, matrix: [2.0, 0.0, 0.0, 2.0, 100.0, 0.0] };
    let worker = spawn();
    let run = |s: &Session, source: &str| {
        let st = s.active().unwrap();
        let style = vectorcraft_scriptographer::host::current_style(&s.paint.fill, &s.paint.stroke, s.paint.stroke_width, &s.new_type_style().fill);
        worker.send(Request::Run {
            uid: st.uid,
            documents: open_documents(s),
            formats: formats(),
            artboard: 0,
            style,
            transform_pattern_tiles: s.prefs.transform_pattern_tiles,
            view: Some(view),
            layer: Some(current),
            work: Work::Execute(source.into()),
        });
        loop {
            match worker.recv(WAIT).expect("a reply") {
                Reply::Done { output, view, layer, .. } => return (output, view, layer),
                Reply::Changes { .. } | Reply::Documents(_) | Reply::Key { .. } | Reply::Ask(_) => {}
            }
        }
    };
    let (output, changed_view, changed_layer) = run(&s, "console.log(view.zoom, view.bounds, project.activeLayer.key, project.activeLayer.index)");
    assert_eq!(
        output,
        [format!("2 {{ x: -50, y: 0, width: 400, height: 300 }} {} {}", current.0, layers.iter().position(|l| *l == current.0).unwrap())]
    );
    assert_eq!((changed_view, changed_layer), (None, None), "nothing the script didn't change");
    let other = vectorcraft_doc::NodeId(*layers.iter().find(|l| **l != current.0).unwrap());
    let (_, changed_view, changed_layer) = run(&s, &format!("view.zoom = 4\nproject.layers.find(l => l.key == {}).activate()", other.0));
    assert_eq!(changed_view.map(|m| m[0]), Some(4.0), "the zoom goes back to the window");
    assert_eq!(changed_layer, Some(other), "and the layer becomes the current one");
}
