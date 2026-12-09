//! Scriptographer scripts in the app: running ones keep running through what the user does.

use serde_json::json;
use vectorcraft_engine::Session;

use crate::VectorcraftApp;

/// An app with one rectangle.
fn app() -> (VectorcraftApp, u64) {
    let mut app = VectorcraftApp::new(Session::new(), Default::default());
    app.run("file.new", json!({})).unwrap();
    let id = app.run("shape.rectangle", json!({"x": 10, "y": 10, "width": 30, "height": 20})).unwrap()["id"].as_u64().unwrap();
    (app, id)
}

/// An app with one rectangle, running a script that moves it 10 pt right on every frame.
fn running() -> (VectorcraftApp, u64, tempfile_path::Path) {
    let (mut app, id) = app();
    let path = tempfile_path::Path::new("var item = project.activeLayer.firstChild\nfunction onFrame() { item.position += [10, 0] }");
    let result = app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    assert_eq!(result["running"], true);
    (app, id, path)
}

/// A pointer event on the canvas, sent as at the end of a frame.
fn pointer(app: &mut VectorcraftApp, kind: vectorcraft_tools::PointerKind, x: f64) -> bool {
    let ev = vectorcraft_tools::PointerEvent {
        kind,
        pos: vectorcraft_geom::Point::new(x, 100.0),
        mods: Default::default(),
        backquote: false,
        pressure: 1.0,
        pen: None,
    };
    let taken = crate::scripts::pointer(app, &ev);
    crate::scripts::flush_pointer(app, app.last_time, 0.0);
    taken
}

fn children(app: &VectorcraftApp) -> usize {
    app.session.doc().unwrap().doc.layers[0].children().unwrap().len()
}

fn left(app: &VectorcraftApp, id: u64) -> f64 {
    app.session.doc().unwrap().doc.node(vectorcraft_doc::NodeId(id)).unwrap().geometric_bounds().unwrap().x0
}

/// A script file that is removed when dropped.
mod tempfile_path {
    pub struct Path(pub std::path::PathBuf);

    impl Path {
        pub fn new(source: &str) -> Self {
            static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let n = &N;
            let path = std::env::temp_dir().join(format!(
                "scriptographer-{}-{}.js",
                std::process::id(),
                n.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            std::fs::write(&path, source).unwrap();
            Self(path)
        }
    }

    impl Drop for Path {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
}

/// While the user drags, a running script goes on: its changes go beneath the drag
/// (`document.patch` during an interaction), and the drag wins where both change the same object.
#[test]
fn a_running_script_goes_on_through_an_interaction() {
    let (mut app, id, _path) = running();
    let ctx = egui::Context::default();
    crate::scripts::frame(&mut app, &ctx, 1.0);
    assert_eq!(left(&app, id), 20.0, "a frame moves it");
    // The user drags something else: the script keeps moving the rectangle.
    app.session.begin_interaction("Move").unwrap();
    crate::scripts::frame(&mut app, &ctx, 2.0);
    assert!(app.scripts.is_running(), "the script still runs: {}", app.ui.status);
    assert_eq!(left(&app, id), 30.0, "and moves it during the drag");
    // The user drags the rectangle itself: their move wins over the script's.
    app.session.preview("object.move", &json!({"ids": [id], "dx": 100, "dy": 0})).unwrap();
    crate::scripts::frame(&mut app, &ctx, 3.0);
    assert_eq!(left(&app, id), 130.0, "the drag wins on the object it moves");
    app.session.commit_interaction().unwrap();
    crate::scripts::frame(&mut app, &ctx, 4.0);
    assert_eq!(left(&app, id), 140.0, "and the script goes on from there");
}

#[test]
fn a_tool_script_draws_with_the_mouse_one_undo_step_per_drag() {
    use vectorcraft_tools::PointerKind::{Down, Drag, Up};
    let (mut app, _) = app();
    let path = tempfile_path::Path::new("tool.minDistance = 10\nfunction onMouseDrag(event) { new Path.Circle({ center: event.point, radius: 3 }) }");
    let result = app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    assert_eq!(result["tool"], true);
    assert!(app.scripts.active_tool().is_some(), "a tool script becomes the active tool");
    let steps = app.session.doc().unwrap().history.undo.len();
    for (kind, x) in [(Down, 0.0), (Drag, 15.0), (Drag, 30.0), (Drag, 45.0), (Up, 45.0)] {
        assert!(pointer(&mut app, kind, x), "the tool script has the event");
    }
    assert_eq!(children(&app), 4, "three drag events drew three circles");
    assert_eq!(app.session.doc().unwrap().history.undo.len(), steps + 1, "the drag is one undo step");
    for (kind, x) in [(Down, 0.0), (Drag, 15.0), (Up, 15.0)] {
        pointer(&mut app, kind, x);
    }
    assert_eq!(app.session.doc().unwrap().history.undo.len(), steps + 2, "the next drag is a step of its own");
    // Choosing one of the app's tools gives the canvas back to it.
    app.select_tool("selection");
    assert!(!pointer(&mut app, Down, 0.0));
    assert!(app.scripts.tool().is_some(), "the tool script stays assigned to the Scriptographer Tool");
    // The Scriptographer Tool's button makes it the active tool again.
    app.scripts.select_tool();
    assert!(pointer(&mut app, Down, 0.0));
}

/// The user drags another object with the Selection tool while an animation runs, the way the
/// canvas sends the drag: the animation goes on.
#[test]
fn an_animation_goes_on_while_the_user_moves_another_object() {
    use vectorcraft_tools::PointerKind::{Down, Drag, Up};
    let (mut app, id, _path) = running();
    let other = app.run("shape.rectangle", json!({"x": 200, "y": 200, "width": 40, "height": 40})).unwrap()["id"].as_u64().unwrap();
    app.select_tool("selection");
    let ctx = egui::Context::default();
    let view = app.view_info();
    let mut now = 1.0;
    for (kind, x) in [(Down, 220.0), (Drag, 230.0), (Drag, 240.0), (Drag, 250.0), (Up, 250.0)] {
        let ev = vectorcraft_tools::PointerEvent {
            kind,
            pos: vectorcraft_geom::Point::new(x, 220.0),
            mods: Default::default(),
            backquote: false,
            pressure: 1.0,
            pen: None,
        };
        crate::canvas::dispatch(&mut app, &ev, view);
        crate::scripts::frame(&mut app, &ctx, now);
        now += 1.0;
        assert!(app.scripts.is_running(), "after {kind:?}: {}", app.ui.status);
    }
    assert_eq!(left(&app, other), 230.0, "the user's drag moved the other object");
    assert_eq!(left(&app, id), 60.0, "and five frames moved the animated one");
}

/// The user drags the animated object itself: their drag wins while it lasts, and the animation
/// goes on from where they left it.
#[test]
fn an_animation_goes_on_after_the_user_moves_its_object() {
    use vectorcraft_tools::PointerKind::{Down, Drag, Up};
    let (mut app, id, _path) = running();
    app.select_tool("selection");
    let ctx = egui::Context::default();
    let view = app.view_info();
    let mut now = 1.0;
    for (kind, x) in [(Down, 20.0), (Drag, 30.0), (Drag, 60.0), (Up, 60.0)] {
        let ev = vectorcraft_tools::PointerEvent {
            kind,
            pos: vectorcraft_geom::Point::new(x, 20.0),
            mods: Default::default(),
            backquote: false,
            pressure: 1.0,
            pen: None,
        };
        crate::canvas::dispatch(&mut app, &ev, view);
        crate::scripts::frame(&mut app, &ctx, now);
        now += 1.0;
        assert!(app.scripts.is_running(), "after {kind:?}: {}", app.ui.status);
    }
    let after_drag = left(&app, id);
    crate::scripts::frame(&mut app, &ctx, now);
    assert!(app.scripts.is_running(), "{}", app.ui.status);
    assert_eq!(left(&app, id), after_drag + 10.0, "the animation goes on from where the drag left it");
}

/// A tool script that draws a circle where the mouse goes down.
const TOOL: &str = "function onMouseDown(event) { new Path.Circle({ center: event.point, radius: 5 }) }";

/// There is one Scriptographer Tool button: running a tool script replaces the one it stood for.
#[test]
fn a_tool_script_replaces_the_previous_one() {
    let (mut app, _) = app();
    let (first, second) = (tempfile_path::Path::new(TOOL), tempfile_path::Path::new(TOOL));
    for path in [&first, &second] {
        app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    }
    assert_eq!(app.scripts.running_paths(), std::collections::BTreeSet::from([second.0.clone()]), "only the second one is loaded");
    assert_eq!(app.scripts.tool(), Some(second.0.as_path()));
}

/// A script works in every open document: its animation goes on in its own document while another
/// one is active, and when another one closes. Its `onFrame` is its view's, Paper.js's, which goes
/// with its document: then the script ends.
#[test]
fn scripts_go_on_in_every_document() {
    let (mut app, id, _path) = running();
    let ctx = egui::Context::default();
    let first = app.session.doc().unwrap().uid;
    let moved = |app: &VectorcraftApp| {
        let doc = &app.session.documents().iter().find(|d| d.uid == first).unwrap().doc;
        doc.node(vectorcraft_doc::NodeId(id)).unwrap().geometric_bounds().unwrap().x0
    };
    app.run("file.new", json!({})).unwrap();
    crate::scripts::frame(&mut app, &ctx, 1.0);
    assert_eq!(moved(&app), 20.0, "it moves its object while another document is active");
    assert_eq!(children(&app), 0, "which stays in its document");
    assert!(app.session.doc().unwrap().history.undo.is_empty(), "as does its undo step");
    app.run("file.close", json!({})).unwrap();
    crate::scripts::frame(&mut app, &ctx, 2.0);
    assert_eq!(left(&app, id), 30.0, "and goes on when the other one closes");
    // Closed with Don't Save.
    app.run("file.close", json!({})).unwrap();
    app.ui.dialog.as_mut().unwrap().fields.insert("discard".into(), json!(true));
    crate::dialogs::confirm(&mut app).unwrap();
    app.run("file.new", json!({})).unwrap();
    crate::scripts::frame(&mut app, &ctx, 3.0);
    assert!(app.scripts.running_paths().is_empty(), "it ended with its document's view");
    assert!(app.scripts.log().iter().all(|l| !l.error), "without errors");
}

/// A script's document can close while the script waits on its dialog: the dialog stays, and
/// what the script changes after it in the closed document goes with that document.
#[test]
fn a_document_closes_while_its_script_asks() {
    let (mut app, _) = app();
    let path = tempfile_path::Path::new(
        "var item = project.activeLayer.firstChild\n\
         Dialog.alert('Wait')\n\
         item.position.x += 100\n\
         print('moved')",
    );
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    let ctx = egui::Context::default();
    let mut now = 0.0;
    let mut frames = |app: &mut VectorcraftApp| {
        for _ in 0..5 {
            now += 0.1;
            crate::scripts::frame(app, &ctx, now);
        }
    };
    frames(&mut app);
    assert_eq!(app.ui.dialog.as_ref().map(|d| d.kind.as_str()), Some(crate::dialogs::script::KIND));
    app.session.active_mut().unwrap().mark_saved();
    app.run("file.close", json!({})).unwrap();
    app.run("file.new", json!({})).unwrap();
    frames(&mut app);
    assert_eq!(app.ui.dialog.as_ref().map(|d| d.kind.as_str()), Some(crate::dialogs::script::KIND), "the alert stays");
    crate::dialogs::confirm(&mut app).unwrap();
    frames(&mut app);
    assert_eq!(children(&app), 0, "nothing moved into the new document");
    assert!(!app.scripts.is_running());
    assert_eq!(app.scripts.log().first().map(|l| (l.text.as_str(), l.error)), Some(("moved", false)));
    assert!(app.scripts.log().iter().all(|l| !l.error));
}

/// A tool script that draws a circle when it runs, and one where the mouse goes down.
const DRAWING_TOOL: &str = "new Path.Circle({ center: [0, 0], radius: 5 })\n\
    function onMouseDown(event) { new Path.Circle({ center: event.point, radius: 5 }) }";

/// The Scriptographer Tool is global: its script runs once, and draws in whichever document is
/// active. It stays when a document closes.
#[test]
fn the_tool_works_in_every_document() {
    let (mut app, _) = app();
    let tool = tempfile_path::Path::new(DRAWING_TOOL);
    app.run("ui.scriptographerRun", json!({ "path": tool.0.to_string_lossy() })).unwrap();
    assert_eq!(children(&app), 2, "the rectangle, and the circle it drew when it ran");
    app.run("file.new", json!({})).unwrap();
    let ctx = egui::Context::default();
    for _ in 0..2 {
        assert!(pointer(&mut app, vectorcraft_tools::PointerKind::Down, 50.0));
        pointer(&mut app, vectorcraft_tools::PointerKind::Up, 50.0);
    }
    assert_eq!(children(&app), 2, "it draws in the other document, without running again there");
    app.run("file.close", json!({})).unwrap();
    app.ui.dialog.as_mut().unwrap().fields.insert("discard".into(), json!(true));
    crate::dialogs::confirm(&mut app).unwrap();
    crate::scripts::frame(&mut app, &ctx, 1.0);
    assert_eq!(app.scripts.tool(), Some(tool.0.as_path()), "it stays the Scriptographer Tool's");
    assert!(pointer(&mut app, vectorcraft_tools::PointerKind::Down, 50.0));
    assert_eq!(children(&app), 3, "and draws in the first document");
    assert!(app.scripts.log().iter().all(|l| !l.error));
}

/// A script that loops forever doesn't hold up the app: it goes on on its thread, and Stop
/// Running Scripts ends it.
#[test]
fn an_endless_script_goes_on_alone_until_stopped() {
    let (mut app, _) = app();
    let path = tempfile_path::Path::new("while (true) {}");
    let result = app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    assert_eq!(result["started"], true, "the app went on");
    crate::scripts::frame(&mut app, &egui::Context::default(), 1.0);
    assert!(app.scripts.is_running(), "the script still works");
    app.run("ui.scriptographerStop", json!({})).unwrap();
    assert!(!app.scripts.is_running());
}

/// Stop Running Scripts with nothing running changes nothing: the console's project keeps its
/// globals for the next thing typed.
#[test]
fn stop_with_nothing_running_keeps_the_console() {
    let (mut app, _) = app();
    let ctx = egui::Context::default();
    // The console's first line starts the script engine, which takes longer than its wait: frames
    // finish it.
    let settle = |app: &mut VectorcraftApp| {
        for i in 0..200 {
            crate::scripts::frame(app, &ctx, 1.0 + i as f64 * 0.05);
            if !app.scripts.is_running() {
                break;
            }
        }
    };
    app.run("ui.scriptographerEvaluate", json!({ "code": "globalThis.keepMe = 42" })).unwrap();
    settle(&mut app);

    let stopped = app.run("ui.scriptographerStop", json!({})).unwrap();
    assert_eq!(stopped["stopped"], 0, "nothing runs");
    app.run("ui.scriptographerEvaluate", json!({ "code": "console.log(typeof keepMe)" })).unwrap();
    settle(&mut app);
    assert_eq!(app.scripts.log().last().map(|l| l.text.as_str()), Some("number"));
}

/// Code typed in the console goes on from one line to the next: what a line declares stays for
/// the next.
#[test]
fn the_console_keeps_what_a_line_declares() {
    let (mut app, _) = app();
    let ctx = egui::Context::default();
    let settle = |app: &mut VectorcraftApp| {
        for i in 0..200 {
            crate::scripts::frame(app, &ctx, 1.0 + i as f64 * 0.05);
            if !app.scripts.is_running() {
                break;
            }
        }
    };
    app.run("ui.scriptographerEvaluate", json!({ "code": "var answer = 6 * 7" })).unwrap();
    settle(&mut app);
    app.run("ui.scriptographerEvaluate", json!({ "code": "console.log(answer)" })).unwrap();
    settle(&mut app);
    assert_eq!(app.scripts.log().last().map(|l| l.text.as_str()), Some("42"));
}

/// Scripts whose frames hang hold up a frame for at most one wait between them, and the frames
/// after it not at all: the app goes on while they work.
#[test]
fn hung_frames_hold_up_one_frame_once() {
    let (mut app, _) = app();
    let path = tempfile_path::Path::new("function onFrame() { while (true) {} }");
    for _ in 0..2 {
        app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    }
    let ctx = egui::Context::default();
    let time = |app: &mut VectorcraftApp, now| {
        let start = std::time::Instant::now();
        crate::scripts::frame(app, &ctx, now);
        start.elapsed()
    };
    assert!(time(&mut app, 1.0) < std::time::Duration::from_millis(150), "both waited for together");
    assert!(time(&mut app, 2.0) < std::time::Duration::from_millis(50), "and not again");
    app.run("ui.scriptographerStop", json!({})).unwrap();
}

/// Scripts have the app redraw only when they need a frame: an interval when it is due, and
/// effects never, which draw once the document changed.
#[test]
fn scripts_wake_the_app_when_their_timers_are_due() {
    let (mut app, _) = app();
    let ctx = egui::Context::default();
    // How long until the app redraws, in seconds, less the frame egui allows for.
    let wait = |app: &mut VectorcraftApp, now| {
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| crate::scripts::frame(app, ui.ctx(), now));
        out.textures_delta.clear();
        out.viewport_output[&egui::ViewportId::ROOT].repaint_delay.as_secs_f64()
    };
    let path = tempfile_path::Path::new("setInterval(function() { console.log('tick') }, 60000)");
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    // egui's first passes, and Paper.js's own frame after the script ran, redraw at once:
    for now in [0.1, 0.2, 0.3] {
        wait(&mut app, now);
    }
    assert!((58.9..=59.0).contains(&wait(&mut app, 1.0)), "not before it's due");
    assert!((59.9..=60.0).contains(&wait(&mut app, 60.0)), "then a minute on");
    assert_eq!(app.scripts.log().iter().filter(|l| l.text == "tick").count(), 1);
    let temp = TempFolder::new("wobble-idle");
    crate::scripts::set_up_script_folders(&mut app, &temp.0, None);
    app.run("ui.scriptographerRun", json!({ "path": temp.0.join("Scripts").join("Wobble.js").to_string_lossy() })).unwrap();
    for now in [61.0, 61.1] {
        wait(&mut app, now);
    }
    assert!(app.scripts.is_running(), "the effects run");
    assert!(wait(&mut app, 61.2) > 1e6, "but need no frames");
}

/// Whether an overlay has a pixel drawn where the document's point (x, y) is.
fn is_drawn_at(overlay: &vectorcraft_scriptographer::overlay::Overlay, x: f64, y: f64) -> bool {
    let [a, b, c, d, tx, ty] = overlay.view.matrix;
    let ratio = overlay.view.pixel_ratio;
    let (px, py) = (((a * x + c * y + tx) * ratio) as usize, ((b * x + d * y + ty) * ratio) as usize);
    overlay.rgba()[(py * usize::from(overlay.width()) + px) * 4 + 3] > 0
}

/// A script whose items draw keeps running, and its items draw for the canvas's view, again once
/// the view zoomed, once the user moved them, and once the user changed the selection.
#[test]
fn draw_handlers_draw_again_when_the_view_or_the_document_changes() {
    let (mut app, id) = app();
    let ctx = egui::Context::default();
    app.canvas_rect = Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(800.0, 600.0)));
    // The canvas shows the rectangle, at (10, 10):
    let view = app.view_mut().unwrap();
    (view.center, view.zoom) = (vectorcraft_geom::Point::new(100.0, 100.0), 1.0);
    crate::scripts::frame(&mut app, &ctx, 0.0);
    let path = tempfile_path::Path::new(
        "const item = project.activeLayer.firstChild
        item.onDraw = event => event.context.fillRect(item.bounds.x, item.bounds.y, 1, 1)
        item.onDrawSelection = event => {
            const { x, y } = event.matrix.transform(item.bounds.center)
            event.context.fillRect(x, y, 1, 1)
        }",
    );
    let result = app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    assert_eq!(result["running"], true);
    // Paper.js's own frame after the script ran, which draws too:
    for now in [0.1, 0.2] {
        crate::scripts::frame(&mut app, &ctx, now);
    }
    let drawn = app.scripts.drawn();
    assert_eq!((drawn.len(), drawn[0].view.width, drawn[0].view.height), (1, 800.0, 600.0));
    assert!(is_drawn_at(&drawn[0], 10.5, 10.5));
    app.view_mut().unwrap().zoom = 2.0;
    crate::scripts::frame(&mut app, &ctx, 1.0);
    let zoomed = app.scripts.drawn();
    assert_eq!(zoomed[0].view.matrix[0], drawn[0].view.matrix[0] * 2.0, "drawn again for the zoomed view");
    app.run("object.move", json!({"ids": [id], "dx": 50, "dy": 0})).unwrap();
    crate::scripts::frame(&mut app, &ctx, 2.0);
    let moved = &app.scripts.drawn()[0];
    assert!(is_drawn_at(moved, 60.5, 10.5) && !is_drawn_at(moved, 10.5, 10.5), "drawn again where the user moved it");
    // The rectangle is selected, as it was made:
    assert!(is_drawn_at(moved, 75.2, 20.2));
    app.run("select.none", json!({})).unwrap();
    crate::scripts::frame(&mut app, &ctx, 3.0);
    assert!(!is_drawn_at(&app.scripts.drawn()[0], 75.2, 20.2), "drawn again without the selection");
    app.run("ui.scriptographerStop", json!({})).unwrap();
}

/// While the Scriptographer Tool is the active tool, the canvas shows its pencil.
#[test]
fn the_tool_has_its_own_cursor() {
    let (mut app, _) = app();
    assert_eq!(crate::scripts::cursor(&app), None);
    let tool = tempfile_path::Path::new(TOOL);
    app.run("ui.scriptographerRun", json!({ "path": tool.0.to_string_lossy() })).unwrap();
    assert_eq!(crate::scripts::cursor(&app), Some(vectorcraft_tools::Cursor::Script));
    app.session.prefs.use_precise_cursors = true;
    assert_eq!(crate::scripts::cursor(&app), Some(vectorcraft_tools::Cursor::Crosshair), "Use Precise Cursors");
    app.scripts.deselect_tool();
    assert_eq!(crate::scripts::cursor(&app), None, "the app's tool has its own");
}

/// A tool script with key handlers gets the plain keys typed on the canvas; keys with Cmd stay the
/// app's shortcuts.
#[test]
fn a_tool_script_gets_the_plain_keys() {
    let (mut app, _) = app();
    let tool = tempfile_path::Path::new("function onKeyDown(event) { console.log(event.key, event.character) }");
    app.run("ui.scriptographerRun", json!({ "path": tool.0.to_string_lossy() })).unwrap();
    let key = |key, modifiers| egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers };
    let events = vec![
        key(egui::Key::A, egui::Modifiers::SHIFT),
        key(egui::Key::V, egui::Modifiers::COMMAND),
        key(egui::Key::ArrowLeft, egui::Modifiers::NONE),
    ];
    let ctx = egui::Context::default();
    let mut left = Vec::new();
    let mut out = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| {
        crate::scripts::keys(&mut app, ui.ctx());
        left = ui.input(|i| i.events.clone());
    });
    out.textures_delta.clear();
    let log: Vec<&str> = app.scripts.log().iter().map(|l| l.text.as_str()).collect();
    assert_eq!(log, ["a A", "left "]);
    assert_eq!(left, [key(egui::Key::V, egui::Modifiers::COMMAND)], "Cmd+V stays the app's");
}

/// A tool script run again after an edit handles the keys its new code does: its tool keeps its
/// place.
#[test]
fn a_tool_script_run_again_gets_its_new_keys() {
    let (mut app, _) = app();
    let tool = tempfile_path::Path::new("function onMouseDown(event) {}");
    app.run("ui.scriptographerRun", json!({ "path": tool.0.to_string_lossy() })).unwrap();
    std::fs::write(&tool.0, "function onKeyDown(event) { console.log(event.key) }").unwrap();
    app.run("ui.scriptographerRun", json!({ "path": tool.0.to_string_lossy() })).unwrap();
    let key = egui::Event::Key { key: egui::Key::A, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
    let ctx = egui::Context::default();
    let mut out = ctx.run_ui(egui::RawInput { events: vec![key], ..Default::default() }, |ui| crate::scripts::keys(&mut app, ui.ctx()));
    out.textures_delta.clear();
    assert_eq!(app.scripts.log().last().map(|l| l.text.as_str()), Some("a"));
}

/// Quit runs the scripts' `onShutdown` once the unsaved documents are answered for, even with no
/// document left open.
#[test]
fn quit_shuts_the_scripts_down() {
    let (mut app, _) = app();
    let path = tempfile_path::Path::new("script.keepAlive = true\nfunction onFrame() {}\nfunction onShutdown() { console.log('shut down') }");
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    app.run("file.new", json!({})).unwrap();
    app.session.active_mut().unwrap().mark_saved();
    let shut = |app: &VectorcraftApp| app.scripts.log().iter().any(|l| l.text == "shut down");
    app.run("app.quit", json!({})).unwrap();
    assert!(!shut(&app), "not while the unsaved document is asked about");
    app.ui.dialog.as_mut().unwrap().fields.insert("discard".into(), json!(true));
    crate::dialogs::confirm(&mut app).unwrap();
    assert!(shut(&app));
}

#[test]
fn quit_shuts_the_scripts_down_with_no_document_open() {
    let (mut app, _) = app();
    let path = tempfile_path::Path::new("script.keepAlive = true\nfunction onFrame() {}\nfunction onShutdown() { console.log('shut down') }");
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    app.session.active_mut().unwrap().mark_saved();
    app.run("file.close", json!({})).unwrap();
    assert!(app.session.documents().is_empty());
    app.run("app.quit", json!({})).unwrap();
    assert!(app.scripts.log().iter().any(|l| l.text == "shut down"));
}

/// Stop runs a script's `onStop` even when no document is open, as Quit does with `onShutdown`.
#[test]
fn stop_runs_the_handler_with_no_document_open() {
    let (mut app, _) = app();
    let path = tempfile_path::Path::new("script.keepAlive = true\nfunction onFrame() {}\nfunction onStop() { console.log('stop') }");
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    app.session.active_mut().unwrap().mark_saved();
    app.run("file.close", json!({})).unwrap();
    assert!(app.session.documents().is_empty());
    app.run("ui.scriptographerStop", json!({})).unwrap();
    let log: Vec<&str> = app.scripts.log().iter().map(|l| l.text.as_str()).collect();
    assert!(log.contains(&"stop"), "{log:?}");
}

/// The window's close button runs the scripts' `onShutdown`, as Quit does.
#[test]
fn the_close_button_shuts_the_scripts_down() {
    let (mut app, _) = app();
    let path = tempfile_path::Path::new("script.keepAlive = true\nfunction onFrame() {}\nfunction onShutdown() { console.log('shut down') }");
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    app.session.active_mut().unwrap().mark_saved();
    let ctx = egui::Context::default();
    let close = egui::ViewportInfo { events: vec![egui::ViewportEvent::Close], ..Default::default() };
    let raw = egui::RawInput { viewports: std::iter::once((egui::ViewportId::ROOT, close)).collect(), ..Default::default() };
    let mut out = ctx.run_ui(raw, |ui| app.logic(ui.ctx()));
    out.textures_delta.clear();
    assert!(app.scripts.log().iter().any(|l| l.text == "shut down"));
}

/// A tool script that throws as its tool is picked is no longer the Scriptographer Tool's.
#[test]
fn a_tool_script_that_fails_is_no_longer_the_tools() {
    let (mut app, _) = app();
    let path = tempfile_path::Path::new("function onMouseDown() {}\ntool.onActivate = function() { throw new Error('no') }");
    assert!(app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).is_err());
    assert_eq!(app.scripts.tool(), None);
}

/// A script whose handler throws stops, as one whose frame throws does.
#[test]
fn a_script_whose_handler_throws_stops() {
    let (mut app, _) = app();
    let path = tempfile_path::Path::new("function onFrame() {}\nfunction onAppActivate() { throw new Error('no') }");
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    assert!(app.scripts.is_running());
    crate::scripts::notify(&mut app, "onAppActivate");
    assert!(!app.scripts.is_running(), "it stopped");
    assert!(app.scripts.log().iter().any(|l| l.error && l.text.contains("no")), "with its error");
}

/// A script that can't run, as no document is open, leaves the running ones running.
#[test]
fn a_script_without_a_document_stops_no_others() {
    let (mut app, _, _path) = running();
    app.session.execute("file.close", &json!({ "index": 0 })).unwrap();
    let other = tempfile_path::Path::new("console.log('never')");
    assert!(app.run("ui.scriptographerRun", json!({ "path": other.0.to_string_lossy() })).is_err());
    assert!(app.scripts.is_running(), "the animation still runs");
}

/// `ui.inspect` has the Scriptographer console's lines, for tests that drive the app.
#[test]
fn inspect_has_the_script_console() {
    let (mut app, _) = app();
    let path = tempfile_path::Path::new("console.log('hello')\nthrow new Error('oops')");
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).ok();
    let log = crate::control::inspect(&app, &egui::Context::default())["scriptLog"].clone();
    assert_eq!(log[0], json!({ "text": "hello", "error": false }));
    assert!(log[1]["error"] == json!(true) && log[1]["text"].as_str().unwrap().contains("oops"), "{log}");
}

/// A switch to another document reaches the scripts as it happens: the project of the document
/// left has caught up with it, what the user selected there too, when its `onDeactivate` fires,
/// and switching back fires its `onActivate`.
#[test]
fn a_document_switch_reaches_the_scripts_as_it_happens() {
    let (mut app, id) = app();
    let path = tempfile_path::Path::new(
        "var first = project\n\
         first.onDeactivate = function() { console.log('left with', first.selectedItems.length, 'selected') }\n\
         first.onActivate = function() { console.log('back') }\n\
         document.addEventListener('keydown', function() {})",
    );
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    let ctx = egui::Context::default();
    crate::scripts::frame(&mut app, &ctx, 1.0);
    app.run("select.set", json!({ "ids": [id] })).unwrap();
    app.run("file.new", json!({})).unwrap();
    crate::scripts::frame(&mut app, &ctx, 1.1);
    let log = |app: &VectorcraftApp| app.scripts.log().iter().map(|l| l.text.clone()).collect::<Vec<_>>();
    assert_eq!(log(&app), ["left with 1 selected"]);
    app.session.set_active(0);
    crate::scripts::frame(&mut app, &ctx, 1.2);
    assert_eq!(log(&app), ["left with 1 selected", "back"]);
}

/// A script that listens for keys on its `document` keeps running and gets the keys typed on the
/// canvas, whose shortcuts still work; while a panel has the keyboard, it gets none.
#[test]
fn a_script_gets_the_keys_on_its_document() {
    use egui::{Key, Modifiers};
    let (mut app, id) = app();
    app.run("select.set", json!({ "ids": [id] })).unwrap();
    let path = tempfile_path::Path::new("document.addEventListener('keydown', e => console.log(e.key, e.code, e.metaKey))");
    let result = app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    assert_eq!(result["running"], true, "its listener keeps it running");
    let ctx = egui::Context::default();
    let mut time = 1.0;
    let mut press = |app: &mut VectorcraftApp, key, modifiers| {
        let events = vec![egui::Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers }];
        let mut out = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| crate::shortcuts::handle(app, ui.ctx()));
        out.textures_delta.clear();
        time += 0.1;
        crate::scripts::frame(app, &ctx, time);
    };
    let log = |app: &VectorcraftApp| app.scripts.log().iter().map(|l| l.text.clone()).collect::<Vec<_>>();
    let before = left(&app, id);
    press(&mut app, Key::ArrowRight, Modifiers::NONE);
    press(&mut app, Key::Num1, Modifiers::NONE);
    assert_eq!(log(&app), ["ArrowRight ArrowRight false", "1 Digit1 false"]);
    assert_eq!(left(&app, id), before + 1.0, "the arrow still nudged the selection");
    app.key_panel = Some((crate::panels::scriptographer::ID, app.frame_iteration()));
    press(&mut app, Key::ArrowDown, Modifiers::NONE);
    assert_eq!(log(&app).len(), 2, "the panel's keys aren't the document's");
}

/// A key a script's listener prevents the default of doesn't reach the app's shortcuts; the
/// others do, once the script answered: keys typed while it works wait for it, in order.
#[test]
fn a_script_prevents_the_keys_it_handles() {
    use egui::{Key, Modifiers};
    let (mut app, id) = app();
    app.run("select.set", json!({ "ids": [id] })).unwrap();
    let path = tempfile_path::Path::new(
        "document.addEventListener('keydown', e => {\n\
         if (e.key == 'ArrowRight') e.preventDefault()\n\
         if (e.key == 'ArrowDown') { var end = Date.now() + 500; while (Date.now() < end) {} }\n\
         })",
    );
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    let ctx = egui::Context::default();
    let mut time = 1.0;
    let mut frame = |app: &mut VectorcraftApp, keys: &[Key]| {
        let events = keys
            .iter()
            .map(|&key| egui::Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers: Modifiers::NONE })
            .collect();
        let mut out = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| crate::shortcuts::handle(app, ui.ctx()));
        out.textures_delta.clear();
        time += 0.1;
        crate::scripts::frame(app, &ctx, time);
    };
    let x = left(&app, id);
    frame(&mut app, &[Key::ArrowRight]);
    assert_eq!(left(&app, id), x, "the script prevented the nudge");
    frame(&mut app, &[Key::ArrowLeft]);
    assert_eq!(left(&app, id), x - 1.0, "not this one");
    // The script takes half a second over ArrowDown, so it and the keys after it wait:
    frame(&mut app, &[Key::ArrowDown, Key::ArrowLeft]);
    assert_eq!(left(&app, id), x - 1.0, "the keys wait for the script");
    let start = std::time::Instant::now();
    while left(&app, id) == x - 1.0 && start.elapsed() < std::time::Duration::from_secs(5) {
        frame(&mut app, &[]);
    }
    assert_eq!(left(&app, id), x - 2.0, "and go on once it answered");
}

/// A script that works for a while is asked about, as browsers ask about a page that hangs: Wait
/// asks again later, the question goes once the script is done, and Stop stops a stuck one.
#[test]
fn the_app_asks_about_a_script_that_isnt_responding() {
    use crate::dialogs::script::NOT_RESPONDING;
    let (mut app, _) = app();
    let ctx = egui::Context::default();
    let asks = |app: &VectorcraftApp| app.ui.dialog.as_ref().is_some_and(|d| d.kind == NOT_RESPONDING);
    // A frame that works for a second, once:
    let slow = tempfile_path::Path::new(
        "script.keepAlive = true\nvar done = false\nfunction onFrame() { if (!done) { done = true; var end = Date.now() + 1000; while (Date.now() < end) {} } }",
    );
    app.run("ui.scriptographerRun", json!({ "path": slow.0.to_string_lossy() })).unwrap();
    crate::scripts::frame(&mut app, &ctx, 1.0);
    crate::scripts::frame(&mut app, &ctx, 5.5);
    assert!(!asks(&app), "not yet");
    crate::scripts::frame(&mut app, &ctx, 6.5);
    assert!(asks(&app), "after five seconds");
    crate::dialogs::cancel(&mut app);
    crate::scripts::frame(&mut app, &ctx, 7.0);
    crate::scripts::frame(&mut app, &ctx, 11.0);
    assert!(!asks(&app), "Wait waits five seconds more");
    crate::scripts::frame(&mut app, &ctx, 12.5);
    assert!(asks(&app), "and asks again");
    let start = std::time::Instant::now();
    while asks(&app) && start.elapsed() < std::time::Duration::from_secs(5) {
        crate::scripts::frame(&mut app, &ctx, 13.0 + start.elapsed().as_secs_f64());
    }
    assert!(!asks(&app), "once the script is done, the question goes");
    assert!(app.scripts.is_running(), "and the script goes on");
    // A stuck one:
    let stuck = tempfile_path::Path::new("function onFrame() { for (;;) {} }");
    app.run("ui.scriptographerRun", json!({ "path": stuck.0.to_string_lossy() })).unwrap();
    crate::scripts::frame(&mut app, &ctx, 20.0);
    crate::scripts::frame(&mut app, &ctx, 26.0);
    assert!(asks(&app));
    crate::dialogs::confirm(&mut app).unwrap();
    assert!(!asks(&app));
    assert_eq!(app.scripts.running_paths().len(), 1, "Stop stopped the stuck script only");
}

/// A script that asks with `Dialog.prompt` waits for the answer while the app goes on, then works
/// with the values given.
#[test]
fn a_script_waits_for_its_prompt() {
    let (mut app, id) = app();
    let path = tempfile_path::Path::new(
        "var values = Dialog.prompt('Move', { dx: { type: 'number', label: 'Distance', value: 10 } })\n\
         if (values) project.activeLayer.firstChild.position.x += values.dx",
    );
    let result = app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    assert_eq!(result["started"], true, "the app goes on while the script waits");
    let ctx = egui::Context::default();
    crate::scripts::frame(&mut app, &ctx, 1.0);
    let dialog = app.ui.dialog.as_mut().expect("the prompt shows");
    assert_eq!(dialog.kind, crate::dialogs::script::KIND);
    assert_eq!(dialog.fields["values"], json!({"dx": 10}));
    dialog.fields.insert("values".into(), json!({"dx": 50}));
    crate::dialogs::confirm(&mut app).unwrap();
    crate::scripts::frame(&mut app, &ctx, 2.0);
    assert_eq!(left(&app, id), 60.0, "the script moved it by the distance given");
    assert!(!app.scripts.is_running());
}

/// A prompt closed with Cancel returns null; a dialog waits while another dialog is open.
#[test]
fn a_cancelled_prompt_and_one_that_waits_its_turn() {
    let (mut app, id) = app();
    crate::dialogs::confirm::tell(&mut app, "Hello", "");
    let path = tempfile_path::Path::new("if (Dialog.prompt('Move', { dx: { value: 10 } })) project.activeLayer.firstChild.position.x += 100");
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    let ctx = egui::Context::default();
    crate::scripts::frame(&mut app, &ctx, 1.0);
    assert_eq!(app.ui.dialog.as_ref().unwrap().kind, crate::dialogs::confirm::MESSAGE, "the open dialog stays");
    crate::dialogs::cancel(&mut app);
    crate::scripts::frame(&mut app, &ctx, 2.0);
    assert_eq!(app.ui.dialog.as_ref().unwrap().kind, crate::dialogs::script::KIND, "then the prompt shows");
    crate::dialogs::cancel(&mut app);
    crate::scripts::frame(&mut app, &ctx, 3.0);
    assert_eq!(left(&app, id), 10.0, "cancelled: nothing moved");
    assert!(!app.scripts.is_running());
    assert!(app.scripts.log().iter().all(|l| !l.error));
}

/// A frame of the scripts' palettes: the texts they show, where.
fn palettes_frame(app: &mut VectorcraftApp, ctx: &egui::Context, events: Vec<egui::Event>) -> Vec<(String, egui::Rect)> {
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 800.0));
    let mut out =
        ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| crate::scripts::palettes(app, ui.ctx()));
    out.textures_delta.clear();
    crate::tests_removeanchors::shapes_text(&out.shapes.iter().map(|c| c.shape.clone()).collect::<Vec<_>>())
}

/// A palette stays open while the script runs: its button runs the script's handler, and what the
/// handler sets in `values` shows in the palette.
#[test]
fn a_palette_runs_its_buttons_and_shows_the_values() {
    let (mut app, id) = app();
    let path = tempfile_path::Path::new(
        "var values = { size: 10 }\n\
         new Palette('Circles', {\n\
             size: { type: 'number', label: 'Size' },\n\
             move: { type: 'button', value: 'Move', onClick: function() { project.activeLayer.firstChild.position.x += values.size; values.size = 25 } }\n\
         }, values)",
    );
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx);
    crate::scripts::frame(&mut app, &ctx, 0.5);
    assert!(!app.scripts.is_running(), "no timers");
    assert!(app.scripts.running_paths().contains(&path.0), "but it stays, with its palette");
    // An area shows from its second frame, once it knows its size.
    palettes_frame(&mut app, &ctx, vec![]);
    let texts = palettes_frame(&mut app, &ctx, vec![]);
    let at = crate::tests_removeanchors::at(&texts, "Move");
    for s in ["Circles", "Size:", "10"] {
        assert!(texts.iter().any(|(t, _)| t == s), "{s} in {texts:?}");
    }
    let press = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    palettes_frame(&mut app, &ctx, vec![egui::Event::PointerMoved(at), press(true)]);
    palettes_frame(&mut app, &ctx, vec![press(false)]);
    crate::scripts::frame(&mut app, &ctx, 1.0);
    assert_eq!(left(&app, id), 20.0, "the button moved it by the size");
    let texts = palettes_frame(&mut app, &ctx, vec![]);
    assert!(texts.iter().any(|(t, _)| t == "25"), "the new size shows: {texts:?}");
}

/// A palette dragged by its title bar opens there again the next time the script runs.
#[test]
fn a_palette_opens_where_the_user_put_it() {
    let (mut app, _) = app();
    let path = tempfile_path::Path::new("new Palette('Circles', { size: { value: 1 } })");
    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx);
    let title = |app: &mut VectorcraftApp| {
        palettes_frame(app, &ctx, vec![]);
        crate::tests_removeanchors::at(&palettes_frame(app, &ctx, vec![]), "Circles")
    };
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    let from = title(&mut app);
    let to = from + egui::vec2(100.0, 50.0);
    let press = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    palettes_frame(&mut app, &ctx, vec![egui::Event::PointerMoved(from), press(from, true)]);
    palettes_frame(&mut app, &ctx, vec![egui::Event::PointerMoved(from + egui::vec2(50.0, 25.0))]);
    palettes_frame(&mut app, &ctx, vec![egui::Event::PointerMoved(to)]);
    palettes_frame(&mut app, &ctx, vec![press(to, false)]);
    assert!(app.prefs_changed, "the place is kept");
    app.run("ui.scriptographerStop", json!({})).unwrap();
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    let again = title(&mut app);
    assert!((again - to).length() < 1.0, "{again:?} where it was put, {to:?}");
}

/// The scripts folder is listed again when the app comes to the front: a script added elsewhere
/// meanwhile shows.
#[test]
fn the_scripts_folder_is_listed_again_when_the_app_comes_to_the_front() {
    let (mut app, _) = app();
    let folder = TempFolder::new("listed");
    std::fs::write(folder.0.join("a.js"), "").unwrap();
    let folders = [folder.script_folder("Mine")];
    let ctx = egui::Context::default();
    let focus = |app: &mut VectorcraftApp, focused| {
        let mut out = ctx.run_ui(egui::RawInput { focused, ..Default::default() }, |ui| crate::scripts::frame(app, ui.ctx(), 0.0));
        out.textures_delta.clear();
    };
    let scripts = |app: &mut VectorcraftApp| match &app.scripts.tree(&folders, false, None)[0].kind {
        crate::scripts::EntryKind::Folder(children) => children.len(),
        _ => 0,
    };
    focus(&mut app, true);
    assert_eq!(scripts(&mut app), 1);
    std::fs::write(folder.0.join("b.js"), "").unwrap();
    assert_eq!(scripts(&mut app), 1, "listed once");
    focus(&mut app, false);
    focus(&mut app, true);
    assert_eq!(scripts(&mut app), 2, "back in front, listed again");
}

/// Listing the folders again, as the app does when it comes to the front, reads and parses only
/// the scripts whose file changed: an edited one shows its new mark, the rest are not read again.
#[test]
fn listing_the_scripts_again_reads_only_the_ones_that_changed() {
    let (mut app, _) = app();
    let folder = TempFolder::new("tool-cache");
    std::fs::write(folder.0.join("plain.js"), "console.log('hi')").unwrap();
    std::fs::write(folder.0.join("tool.js"), "function onMouseDown() {}").unwrap();
    let folders = [folder.script_folder("Mine")];
    let listed = |app: &mut VectorcraftApp| {
        app.scripts.tree(&folders, true, None);
        app.scripts.wait_tool_scan();
        match &app.scripts.tree(&folders, false, None)[0].kind {
            crate::scripts::EntryKind::Folder(children) => {
                children.iter().map(|c| (c.name.clone(), matches!(c.kind, crate::scripts::EntryKind::Script { tool: true }))).collect::<Vec<_>>()
            }
            _ => panic!(),
        }
    };
    let marks = [("plain.js".to_owned(), false), ("tool.js".to_owned(), true)];
    assert_eq!(listed(&mut app), marks);
    assert_eq!(app.scripts.tool_reads(), 2, "both read the first time");
    assert_eq!(listed(&mut app), marks, "listed again");
    assert_eq!(app.scripts.tool_reads(), 2, "unchanged: not read again");
    std::fs::write(folder.0.join("plain.js"), "function onKeyDown() {}").unwrap();
    assert_eq!(listed(&mut app), [("plain.js".to_owned(), true), ("tool.js".to_owned(), true)], "the edit shows");
    assert_eq!(app.scripts.tool_reads(), 3, "only the changed one is read");
}

/// The first listing must read no script to tell tools apart: reading and parsing every
/// script is what blocked the panel on a large folder, so it happens afterwards, off the
/// UI thread.
#[test]
fn the_first_listing_reads_no_scripts_to_tell_tools_apart() {
    let (mut app, _) = app();
    let folder = TempFolder::new("tool-scan-first");
    std::fs::write(folder.0.join("plain.js"), "console.log('hi')").unwrap();
    std::fs::write(folder.0.join("tool.js"), "function onMouseDown() {}").unwrap();
    let folders = [folder.script_folder("Mine")];
    let expected = [("plain.js".to_owned(), false), ("tool.js".to_owned(), true)];
    let marks = |app: &mut VectorcraftApp| match &app.scripts.tree(&folders, false, None)[0].kind {
        crate::scripts::EntryKind::Folder(children) => {
            children.iter().map(|c| (c.name.clone(), matches!(c.kind, crate::scripts::EntryKind::Script { tool: true }))).collect::<Vec<_>>()
        }
        _ => panic!(),
    };
    let _ = marks(&mut app);
    assert_eq!(app.scripts.tool_reads(), 0, "the first listing reads no script");
    app.scripts.wait_tool_scan();
    assert_eq!(marks(&mut app), expected, "once read off the UI thread, the tool shows");
    assert_eq!(app.scripts.tool_reads(), 2, "both read, once");
    assert_eq!(marks(&mut app), expected, "listed again");
    assert_eq!(app.scripts.tool_reads(), 2, "and not again");
}

/// A folder for a test, removed when dropped.
struct TempFolder(std::path::PathBuf);

impl TempFolder {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("scriptographer-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn script_folder(&self, name: &str) -> crate::state::ScriptFolder {
        crate::state::ScriptFolder::new(name, self.0.to_string_lossy())
    }
}

impl Drop for TempFolder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The panel lists the shown script folders, each a root under its name, in their order.
#[test]
fn script_folders_are_the_roots_of_the_tree() {
    let (mut app, _) = app();
    let (a, b, hidden) = (TempFolder::new("roots-a"), TempFolder::new("roots-b"), TempFolder::new("roots-hidden"));
    let mut folders = vec![b.script_folder("Second"), a.script_folder("First"), hidden.script_folder("Hidden")];
    folders[2].visible = false;
    let names: Vec<String> = app.scripts.tree(&folders, false, None).iter().map(|e| e.name.clone()).collect();
    assert_eq!(names, ["Second", "First"]);
}

/// New Script asks for the name in a save dialog, in the selected folder, suggesting the first free
/// Untitled N.js; New Folder asks in a dialog. Both select what they made.
#[test]
fn new_scripts_and_folders_are_named_by_the_user() {
    let (mut app, _) = app();
    let folder = TempFolder::new("new");
    app.ui.scriptographer_folders = vec![folder.script_folder("Mine")];
    let asked = std::rc::Rc::new(std::cell::RefCell::new(None));
    let (seen, into) = (asked.clone(), folder.0.clone());
    app.services.pick_save = Some(Box::new(move |pick: &crate::FilePick| {
        *seen.borrow_mut() = Some((pick.name.clone(), pick.folder.clone()));
        Some(into.join("Spiral.js").to_string_lossy().into_owned())
    }));
    let r = app.run("ui.scriptographerNewScript", json!({})).unwrap();
    assert_eq!(*asked.borrow(), Some(("Untitled 1.js".into(), Some(folder.0.to_string_lossy().into_owned()))));
    assert_eq!(r["path"], folder.0.join("Spiral.js").to_string_lossy().as_ref());
    assert!(folder.0.join("Spiral.js").is_file());
    assert_eq!(app.scripts.take_created(), Some(folder.0.join("Spiral.js")), "the panel selects it");
    let r = app.run("ui.scriptographerNewFolder", json!({})).unwrap();
    assert_eq!(r["pending"], crate::dialogs::script_folders::NEW_FOLDER);
    let dialog = app.ui.dialog.as_mut().unwrap();
    assert_eq!(dialog.fields["name"], "Untitled 1");
    dialog.fields.insert("name".into(), json!("Tools"));
    crate::dialogs::confirm(&mut app).unwrap();
    assert!(folder.0.join("Tools").is_dir());
    assert!(app.ui.dialog.is_none());
    assert!(app.run("ui.scriptographerNewFolder", json!({ "name": "Tools" })).is_err(), "it exists");
}

/// Script Folders edits the list: OK keeps it, and the panel lists it.
#[test]
fn script_folders_dialog_keeps_the_list() {
    let (mut app, _) = app();
    let (a, b) = (TempFolder::new("dialog-a"), TempFolder::new("dialog-b"));
    app.ui.scriptographer_folders = vec![a.script_folder("A"), b.script_folder("B")];
    app.run("ui.scriptographerFolders", json!({})).unwrap();
    let dialog = app.ui.dialog.as_mut().unwrap();
    assert_eq!(dialog.kind, crate::dialogs::script_folders::KIND);
    let mut renamed = b.script_folder("Bee");
    renamed.visible = false;
    dialog.fields.insert("folders".into(), json!([renamed, a.script_folder("A")]));
    crate::dialogs::confirm(&mut app).unwrap();
    assert_eq!(app.ui.scriptographer_folders, [renamed, a.script_folder("A")]);
    assert!(app.prefs_changed);
}

/// A scripts folder saved twice, even written two ways, is one folder: its `__init__` scripts run
/// once.
#[test]
fn a_scripts_folder_listed_twice_runs_its_init_scripts_once() {
    let (mut app, _) = app();
    let folder = TempFolder::new("once");
    std::fs::write(folder.0.join("__init__.js"), "script.keepAlive = true\nconsole.log('ready')").unwrap();
    let mut second = folder.script_folder("B");
    second.path.push('/');
    app.ui.scriptographer_folders = vec![folder.script_folder("A"), second];
    app.ui = std::mem::take(&mut app.ui).sanitized();
    assert_eq!(app.ui.scriptographer_folders.len(), 1, "one folder, its first name");
    crate::scripts::frame(&mut app, &egui::Context::default(), 0.0);
    assert_eq!(app.scripts.log().iter().filter(|l| l.text == "ready").count(), 1, "one __init__");
}

/// New items a script makes take the style new art takes in the app, as in Scriptographer.
#[test]
fn new_items_take_the_apps_paint() {
    let (mut app, _) = app();
    app.session.paint.fill = vectorcraft_color::Paint::solid(vectorcraft_color::Color::rgb(1.0, 0.0, 0.0));
    app.session.paint.stroke_width = 3.0;
    let path = tempfile_path::Path::new("new Path.Circle({ center: [50, 50], radius: 10 })");
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    let layer = &app.session.doc().unwrap().doc.layers[0];
    let circle = layer.children().unwrap().last().unwrap();
    assert_eq!(circle.appearance.fill_paint(), vectorcraft_color::Paint::solid(vectorcraft_color::Color::rgb(1.0, 0.0, 0.0)));
    assert_eq!(circle.appearance.stroke().map(|s| s.width), Some(3.0));
}

/// As in Scriptographer, running a script stops the ones that run, unless they set
/// `script.keepAlive`, and `script.file` is the script's file.
#[test]
fn a_script_stops_the_others_unless_they_keep_alive() {
    let (mut app, _) = app();
    let kept = tempfile_path::Path::new("script.keepAlive = true\nfunction onFrame() {}");
    let other = tempfile_path::Path::new("function onFrame() {}");
    let next = tempfile_path::Path::new("console.log(script.file == null, script.directory != null)");
    for path in [&kept, &other, &next] {
        app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    }
    // The last one has run once its view updated.
    crate::scripts::frame(&mut app, &egui::Context::default(), 0.5);
    assert_eq!(app.scripts.running_paths(), std::collections::BTreeSet::from([kept.0.clone()]));
    assert!(app.scripts.log().iter().any(|l| l.text == "false true"), "script.file and script.directory");
}

/// The `__init__` scripts of the scripts folders run by themselves once a document is open, and
/// don't show in the panel.
#[test]
fn init_scripts_run_by_themselves() {
    let (mut app, _) = app();
    let folder = TempFolder::new("init");
    std::fs::create_dir_all(folder.0.join("Tools")).unwrap();
    std::fs::write(folder.0.join("Tools").join("__init__.js"), "script.keepAlive = true\nconsole.log('ready')").unwrap();
    std::fs::write(folder.0.join("a.js"), "").unwrap();
    app.ui.scriptographer_folders = vec![folder.script_folder("Mine")];
    crate::scripts::frame(&mut app, &egui::Context::default(), 0.0);
    assert!(app.scripts.log().iter().any(|l| l.text == "ready"));
    crate::scripts::frame(&mut app, &egui::Context::default(), 0.1);
    assert_eq!(app.scripts.log().iter().filter(|l| l.text == "ready").count(), 1, "once");
    let crate::scripts::EntryKind::Folder(children) = &app.scripts.tree(&app.ui.scriptographer_folders.clone(), false, None)[0].kind else {
        panic!()
    };
    let names: Vec<&str> = children.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, ["Tools", "a.js"], "and the Tools folder shows no __init__");
}

/// An `__init__` script runs once: its timers and frame handlers don't keep it running after its
/// work.
#[test]
fn an_init_script_runs_once_and_does_not_stay_alive() {
    let (mut app, _) = app();
    let folder = TempFolder::new("init-once");
    let init = folder.0.join("__init__.js");
    std::fs::write(&init, "script.keepAlive = true\nconsole.log('ready')\nfunction onFrame() { console.log('frame') }").unwrap();
    app.ui.scriptographer_folders = vec![folder.script_folder("Mine")];
    crate::scripts::frame(&mut app, &egui::Context::default(), 0.0);
    assert!(app.scripts.log().iter().any(|l| l.text == "ready"), "it ran");
    assert!(!app.scripts.running_paths().contains(&init), "and stopped when its work was done");
    crate::scripts::frame(&mut app, &egui::Context::default(), 0.5);
    assert_eq!(app.scripts.log().iter().filter(|l| l.text == "frame").count(), 0, "its onFrame doesn't run");
}

/// A script runs by itself only when it is named `__init__`: `__init__helpers.js`, which the panel
/// hides, is no init script.
#[test]
fn only_a_script_named_init_runs_by_itself() {
    let (mut app, _) = app();
    let folder = TempFolder::new("init-exact");
    std::fs::write(folder.0.join("__init__helpers.js"), "console.log('helper')").unwrap();
    std::fs::write(folder.0.join("__init__.js"), "script.keepAlive = true\nconsole.log('ready')").unwrap();
    app.ui.scriptographer_folders = vec![folder.script_folder("Mine")];
    crate::scripts::frame(&mut app, &egui::Context::default(), 0.0);
    let log: Vec<&str> = app.scripts.log().iter().map(|l| l.text.as_str()).collect();
    assert!(log.contains(&"ready") && !log.contains(&"helper"), "{log:?}");
}

/// An `__init__` script that fails says which one it was: its folder's name in the panel and its
/// path in that folder, not just its file name.
#[test]
fn a_failing_init_script_says_which_folder_it_is_in() {
    let (mut app, _) = app();
    let folder = TempFolder::new("init-error");
    std::fs::create_dir_all(folder.0.join("Sub")).unwrap();
    std::fs::write(folder.0.join("Sub").join("__init__.js"), "throw new Error('boom')").unwrap();
    app.ui.scriptographer_folders = vec![folder.script_folder("Mine")];
    crate::scripts::frame(&mut app, &egui::Context::default(), 0.0);
    let errors: Vec<&str> = app.scripts.log().iter().filter(|l| l.error).map(|l| l.text.as_str()).collect();
    assert!(errors.iter().any(|e| e.starts_with("Mine/Sub/__init__.js:")), "{errors:?}");
}

/// A folder whose `__init__` script failed is marked, and a successful rerun clears it.
#[test]
fn a_failing_init_script_marks_its_folder_and_a_successful_one_clears_it() {
    let (mut app, _) = app();
    let folder = TempFolder::new("init-error-mark");
    std::fs::create_dir(folder.0.join("Bad")).unwrap();
    std::fs::create_dir(folder.0.join("Good")).unwrap();
    let bad = folder.0.join("Bad").join("__init__.js");
    std::fs::write(&bad, "throw new Error('boom')").unwrap();
    std::fs::write(folder.0.join("Good").join("__init__.js"), "console.log('ok')").unwrap();
    app.ui.scriptographer_folders = vec![folder.script_folder("Mine")];
    let ctx = egui::Context::default();
    crate::scripts::frame(&mut app, &ctx, 0.0);

    let failed = app.scripts.failed_inits();
    assert!(failed.contains_key(&bad), "the failing init is marked: {failed:?}");
    assert!(!failed.contains_key(&folder.0.join("Good").join("__init__.js")), "a successful init is not marked: {failed:?}");
    let error = failed.get(&bad).map(String::as_str).unwrap_or_default();
    assert!(error.contains("boom"), "the tooltip shows the error: {error}");
    assert!(!error.contains("file://"), "the tooltip leaves out the stack trace: {error}");

    // Fix the script, then change the folder list so the __init__ scripts run again.
    std::fs::write(&bad, "console.log('fixed')").unwrap();
    let other = TempFolder::new("init-error-mark-other");
    app.ui.scriptographer_folders = vec![folder.script_folder("Mine"), other.script_folder("Other")];
    crate::scripts::frame(&mut app, &ctx, 1.0);

    let failed = app.scripts.failed_inits();
    assert!(!failed.contains_key(&bad), "a successful rerun clears the mark: {failed:?}");
}

/// Two `__init__` scripts failing in one folder: its tooltip says which failed and why, each one,
/// not just the first the panel meets.
#[test]
fn a_folder_with_two_failing_init_scripts_lists_both() {
    let (mut app, _) = app();
    let folder = TempFolder::new("init-error-many");
    std::fs::create_dir(folder.0.join("Bad")).unwrap();
    let js = folder.0.join("Bad").join("__init__.js");
    let pjs = folder.0.join("Bad").join("__init__.pjs");
    std::fs::write(&js, "throw new Error('boom')").unwrap();
    std::fs::write(&pjs, "throw new Error('bang')").unwrap();
    app.ui.scriptographer_folders = vec![folder.script_folder("Mine")];
    crate::scripts::frame(&mut app, &egui::Context::default(), 0.0);

    let bad = folder.0.join("Bad");
    let failed: Vec<(std::path::PathBuf, String)> = app
        .scripts
        .failed_inits()
        .iter()
        .filter(|(path, _)| path.parent() == Some(bad.as_path()))
        .map(|(path, error)| (path.clone(), error.clone()))
        .collect();
    assert_eq!(failed.len(), 2, "both failures are kept, one per file: {failed:?}");

    let tooltip = crate::panels::scriptographer::init_failures_tooltip(&failed);
    assert!(tooltip.contains("__init__.js:") && tooltip.contains("boom"), "{tooltip}");
    assert!(tooltip.contains("__init__.pjs:") && tooltip.contains("bang"), "{tooltip}");
}

#[test]
fn an_init_that_fails_after_the_wait_still_marks_its_folder() {
    let (mut app, _) = app();
    let folder = TempFolder::new("init-late");
    let init = folder.0.join("__init__.js");
    // Trabaja más de RUN_WAIT (2 s) y falla después: el fallo llega en un frame posterior.
    std::fs::write(&init, "var end = Date.now() + 2100\nwhile (Date.now() < end) {}\nthrow new Error('late boom')").unwrap();
    app.ui.scriptographer_folders = vec![folder.script_folder("Mine")];
    let ctx = egui::Context::default();
    crate::scripts::frame(&mut app, &ctx, 0.0); // espera RUN_WAIT y lo deja corriendo
    let start = std::time::Instant::now();
    while app.scripts.failed_inits().is_empty() && start.elapsed() < std::time::Duration::from_secs(5) {
        crate::scripts::frame(&mut app, &ctx, start.elapsed().as_secs_f64());
    }
    let failed = app.scripts.failed_inits();
    assert!(failed.contains_key(&init), "la carpeta se marca: {failed:?}");
    assert!(failed.get(&init).is_some_and(|e| e.contains("late boom")), "el tooltip lleva el error: {failed:?}");
}

/// A failing `__init__` that is gone no longer marks its folder once the folders are listed again,
/// as they are when the app comes to the front.
#[test]
fn deleting_a_failing_init_script_clears_its_folders_mark() {
    let (mut app, _) = app();
    let folder = TempFolder::new("init-error-deleted");
    std::fs::create_dir(folder.0.join("Bad")).unwrap();
    let bad = folder.0.join("Bad").join("__init__.js");
    std::fs::write(&bad, "throw new Error('boom')").unwrap();
    app.ui.scriptographer_folders = vec![folder.script_folder("Mine")];
    let ctx = egui::Context::default();
    let focus = |app: &mut VectorcraftApp, focused| {
        let mut out = ctx.run_ui(egui::RawInput { focused, ..Default::default() }, |ui| crate::scripts::frame(app, ui.ctx(), 0.0));
        out.textures_delta.clear();
    };
    focus(&mut app, true);
    assert!(app.scripts.failed_inits().contains_key(&bad), "the failing init is marked");

    std::fs::remove_file(&bad).unwrap();
    focus(&mut app, false);
    focus(&mut app, true);
    assert!(app.scripts.failed_inits().is_empty(), "a deleted init leaves no mark");
}

/// A folder the panel hides, with a `.` or a `__`, holds no init scripts: nothing runs from what
/// the panel can't show.
#[test]
fn hidden_folders_hold_no_init_scripts() {
    let (mut app, _) = app();
    let folder = TempFolder::new("init-hidden");
    std::fs::create_dir_all(folder.0.join("__lib")).unwrap();
    std::fs::write(folder.0.join("__lib").join("__init__.js"), "console.log('hidden')").unwrap();
    std::fs::create_dir_all(folder.0.join("Tools")).unwrap();
    std::fs::write(folder.0.join("Tools").join("__init__.js"), "console.log('shown')").unwrap();
    app.ui.scriptographer_folders = vec![folder.script_folder("Mine")];
    crate::scripts::frame(&mut app, &egui::Context::default(), 0.0);
    let log: Vec<&str> = app.scripts.log().iter().map(|l| l.text.as_str()).collect();
    assert!(log.contains(&"shown") && !log.contains(&"hidden"), "{log:?}");
}

/// Renaming a scripts folder in Script Folders is no reason to run its `__init__` scripts again;
/// a folder added is.
#[test]
fn renaming_a_script_folder_runs_no_init_script_again() {
    let (mut app, _) = app();
    let folder = TempFolder::new("init-rename");
    std::fs::write(folder.0.join("__init__.js"), "script.keepAlive = true\nconsole.log('ready')").unwrap();
    app.ui.scriptographer_folders = vec![folder.script_folder("Mine")];
    crate::scripts::frame(&mut app, &egui::Context::default(), 0.0);
    assert_eq!(app.scripts.log().iter().filter(|l| l.text == "ready").count(), 1);
    app.ui.scriptographer_folders[0].name = "Renamed".into();
    crate::scripts::frame(&mut app, &egui::Context::default(), 0.1);
    assert_eq!(app.scripts.log().iter().filter(|l| l.text == "ready").count(), 1, "renaming is no change");
    let other = TempFolder::new("init-rename-other");
    std::fs::write(other.0.join("__init__.js"), "script.keepAlive = true\nconsole.log('other')").unwrap();
    app.ui.scriptographer_folders.push(other.script_folder("Other"));
    crate::scripts::frame(&mut app, &egui::Context::default(), 0.2);
    assert!(app.scripts.log().iter().any(|l| l.text == "other"), "a folder added is a change");
}

/// The `__init__` scripts are found among as many entries as the panel lists, so a scripts folder
/// that holds a large tree doesn't hold up the app.
#[test]
fn init_scripts_are_found_among_the_entries_the_panel_lists() {
    let (mut app, _) = app();
    let folder = TempFolder::new("init-many");
    std::fs::write(folder.0.join("__init__.js"), "script.keepAlive = true\nconsole.log('first')").unwrap();
    for i in 0..crate::scripts::MAX_ENTRIES {
        std::fs::write(folder.0.join(format!("a{i:05}.txt")), "").unwrap();
    }
    std::fs::create_dir_all(folder.0.join("z")).unwrap();
    std::fs::write(folder.0.join("z").join("__init__.js"), "console.log('past them')").unwrap();
    app.ui.scriptographer_folders = vec![folder.script_folder("Many")];
    crate::scripts::frame(&mut app, &egui::Context::default(), 0.0);
    let log: Vec<&str> = app.scripts.log().iter().map(|l| l.text.as_str()).collect();
    assert!(log.contains(&"first") && !log.contains(&"past them"), "{log:?}");
}

/// Hidden files use none of the entries the panel lists, so a folder full of them doesn't keep the
/// `__init__` scripts after them from running.
#[test]
fn hidden_files_use_none_of_the_panels_entries() {
    let (mut app, _) = app();
    let folder = TempFolder::new("init-hidden-many");
    for i in 0..crate::scripts::MAX_ENTRIES {
        std::fs::write(folder.0.join(format!(".hidden{i:05}")), "").unwrap();
    }
    std::fs::write(folder.0.join("__init__.js"), "script.keepAlive = true\nconsole.log('ready')").unwrap();
    app.ui.scriptographer_folders = vec![folder.script_folder("Many")];
    crate::scripts::frame(&mut app, &egui::Context::default(), 0.0);
    let log: Vec<&str> = app.scripts.log().iter().map(|l| l.text.as_str()).collect();
    assert!(log.contains(&"ready"), "{log:?}");
}

/// `script.preferences` keeps what a script puts there for its next run, as in Scriptographer:
/// Paper.js's objects too, in the app's storage folder.
#[test]
fn script_preferences_last_from_one_run_to_the_next() {
    let (mut app, _) = app();
    let storage = std::env::temp_dir().join(format!("vectorcraft-preferences-{}", std::process::id()));
    app.ui.scriptographer_storage = Some(storage.clone());
    let path = tempfile_path::Path::new(
        "const kept = script.preferences\n\
         console.log(kept.count || 0, kept.color instanceof Color && kept.color.red, kept.points && kept.points[1] instanceof Point)\n\
         kept.count = (kept.count || 0) + 1\n\
         kept.color = new Color(1, 0, 0)\n\
         kept.points = [new Point(1, 2), new Point(3, 4)]",
    );
    let ctx = egui::Context::default();
    for _ in 0..2 {
        app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
        // Until it's done: running another script would stop it.
        let start = std::time::Instant::now();
        while app.scripts.is_running() && start.elapsed() < std::time::Duration::from_secs(5) {
            crate::scripts::frame(&mut app, &ctx, start.elapsed().as_secs_f64());
        }
    }
    let counts: Vec<&str> = app.scripts.log().iter().map(|l| l.text.as_str()).filter(|l| !l.ends_with("stopped")).collect();
    assert_eq!(counts, ["0 false undefined", "1 1 true"]);
    let _ = std::fs::remove_dir_all(&storage);
}

/// A script that stays open, with a palette, keeps its `script.preferences` for its next run:
/// running it again stops it, and the new run reads them at once.
#[test]
fn an_open_scripts_preferences_reach_its_next_run() {
    let (mut app, _) = app();
    let storage = std::env::temp_dir().join(format!("vectorcraft-open-preferences-{}", std::process::id()));
    app.ui.scriptographer_storage = Some(storage.clone());
    let path = tempfile_path::Path::new(
        "console.log(script.preferences.runs || 0)\n\
         script.preferences.runs = (script.preferences.runs || 0) + 1\n\
         new Palette('Open', { size: { type: 'number', value: 1 } })",
    );
    for _ in 0..3 {
        app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    }
    let runs: Vec<&str> = app.scripts.log().iter().map(|l| l.text.as_str()).filter(|l| !l.ends_with("stopped")).collect();
    assert_eq!(runs, ["0", "1", "2"]);
    let _ = std::fs::remove_dir_all(&storage);
}

/// A tool script hears when the user picks its tool and another one, as Paper.js's onActivate and
/// onDeactivate; `ui.scriptographerTool` picks it.
#[test]
fn a_tool_script_hears_when_its_tool_is_picked() {
    let (mut app, _) = app();
    let path = tempfile_path::Path::new(
        "function onActivate() { console.log('activate') }\nfunction onDeactivate() { console.log('deactivate') }\nfunction onMouseDown() {}",
    );
    let ctx = egui::Context::default();
    let log = |app: &VectorcraftApp| app.scripts.log().iter().map(|l| l.text.clone()).collect::<Vec<_>>();
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    crate::scripts::frame(&mut app, &ctx, 0.1);
    assert_eq!(log(&app), ["activate"], "assigned, it is the active tool");
    app.select_tool("rectangle");
    crate::scripts::frame(&mut app, &ctx, 0.2);
    assert_eq!(log(&app), ["activate", "deactivate"]);
    assert_eq!(app.run("ui.scriptographerTool", json!({})).unwrap()["active"], true);
    crate::scripts::frame(&mut app, &ctx, 0.3);
    assert_eq!(log(&app), ["activate", "deactivate", "activate"]);
}

/// A script's app handlers run when the app comes to the front or goes behind another, and when
/// the user stops the running scripts.
#[test]
fn app_handlers_run_on_app_events() {
    let (mut app, _) = app();
    let path = tempfile_path::Path::new(
        "script.keepAlive = true\n\
         function onAppActivate() { console.log('front') }\n\
         function onAppDeactivate() { console.log('behind') }\n\
         function onStop() { console.log('stop') }\n\
         function onFrame() {}",
    );
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    let ctx = egui::Context::default();
    let frame = |app: &mut VectorcraftApp, focused| {
        let mut out = ctx.run_ui(egui::RawInput { focused, ..Default::default() }, |ui| crate::scripts::frame(app, ui.ctx(), 0.0));
        out.textures_delta.clear();
    };
    frame(&mut app, true);
    frame(&mut app, false);
    app.run("ui.scriptographerStop", json!({})).unwrap();
    let log: Vec<&str> = app.scripts.log().iter().map(|l| l.text.as_str()).collect();
    assert_eq!(log, ["front", "behind", "stop"]);
}

/// Show in Folder shows a script or a folder in the system's file manager.
#[test]
fn scripts_and_folders_show_in_their_folder() {
    let (mut app, _) = app();
    let shown = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let seen = shown.clone();
    app.services.reveal = Some(Box::new(move |path: &str| {
        seen.borrow_mut().push(path.to_owned());
        Ok(())
    }));
    for path in ["/scripts/Tools", "/scripts/Tools/Clouds.js"] {
        app.run("ui.scriptographerReveal", json!({ "path": path })).unwrap();
    }
    assert_eq!(*shown.borrow(), ["/scripts/Tools", "/scripts/Tools/Clouds.js"]);
}

/// A palette closed with its × opens again when its script runs again, and a new palette asks for
/// the frame it shows in (an area shows from its second one).
#[test]
fn a_closed_palette_opens_again() {
    let (mut app, _) = app();
    let path = tempfile_path::Path::new("new Palette('Clouds', { size: { value: 1 } })\nfunction onMouseDown() {}");
    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx);
    let shown = |app: &mut VectorcraftApp| {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 800.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| crate::scripts::palettes(app, ui.ctx()));
        out.textures_delta.clear();
        out.viewport_output.values().any(|v| v.repaint_delay.is_zero())
    };
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    assert!(shown(&mut app), "the next frame is asked for");
    let texts = palettes_frame(&mut app, &ctx, vec![]);
    let title = crate::tests_removeanchors::at(&texts, "Clouds");
    let layer = ctx.layer_id_at(title).unwrap();
    let area = ctx.memory(|m| m.area_rect(layer.id)).unwrap();
    let close = egui::pos2(area.right() - 13.0, title.y);
    let press = |pressed| egui::Event::PointerButton { pos: close, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    palettes_frame(&mut app, &ctx, vec![egui::Event::PointerMoved(close), press(true)]);
    palettes_frame(&mut app, &ctx, vec![press(false)]);
    crate::scripts::frame(&mut app, &ctx, 0.5);
    assert!(!palettes_frame(&mut app, &ctx, vec![]).iter().any(|(t, _)| t == "Clouds"), "closed");
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    assert!(shown(&mut app), "the next frame is asked for again");
    assert!(palettes_frame(&mut app, &ctx, vec![]).iter().any(|(t, _)| t == "Clouds"), "open again");
}

/// The console's input is a multi-line field: Return goes to a new line and runs the line it ends,
/// and the text stays.
#[test]
fn the_console_runs_the_line_return_ends() {
    let (mut app, _) = app();
    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx);
    let frame = |app: &mut VectorcraftApp, events: Vec<egui::Event>| {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(400.0, 300.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
            crate::panels::scriptographer_console::show(app, ui);
        });
        out.textures_delta.clear();
    };
    let field = egui::pos2(40.0, 15.0);
    let press = |pressed| egui::Event::PointerButton { pos: field, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    frame(&mut app, vec![]);
    frame(&mut app, vec![egui::Event::PointerMoved(field), press(true)]);
    frame(&mut app, vec![press(false)]);
    let enter = egui::Event::Key { key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
    frame(&mut app, vec![egui::Event::Text("console.log(6 * 7)".into()), enter]);
    let log: Vec<&str> = app.scripts.log().iter().map(|l| l.text.as_str()).collect();
    assert_eq!(log, ["> console.log(6 * 7)", "42"]);
}

/// A tool script gets every mouse move the system reports, as in a browser, not one per frame: its
/// drags follow the mouse in even steps. They get times spread over the frame, by the script's
/// clock.
#[test]
fn a_tool_script_gets_every_mouse_move() {
    let (mut app, _) = app();
    let path = tempfile_path::Path::new("function onMouseDrag(event) { console.log('drag', Math.round(event.time * 1000)) }");
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    let ctx = egui::Context::default();
    let mut time = 0.97;
    let mut frame = |app: &mut VectorcraftApp, events: Vec<egui::Event>| {
        time += 0.03;
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(800.0, 600.0));
        let input = egui::RawInput { screen_rect: Some(screen), time: Some(time), events, ..Default::default() };
        let mut out = ctx.run_ui(input, |ui| crate::canvas::show(app, ui));
        out.textures_delta.clear();
    };
    let at = |x: f32| egui::pos2(x, 300.0);
    let press = |x, pressed| egui::Event::PointerButton { pos: at(x), button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    frame(&mut app, vec![]);
    frame(&mut app, vec![egui::Event::PointerMoved(at(300.0)), press(300.0, true)]);
    frame(&mut app, vec![egui::Event::PointerMoved(at(310.0)), egui::Event::PointerMoved(at(320.0)), egui::Event::PointerMoved(at(330.0))]);
    let drags: Vec<&str> = app.scripts.log().iter().map(|l| l.text.as_str()).filter(|l| l.starts_with("drag")).collect();
    assert_eq!(drags, ["drag 1040", "drag 1050", "drag 1060"], "one drag per move, 10 ms apart");
}

/// Where the platform knows the system's times of the pointer events, a tool script gets them:
/// the newest ones for its events, as the system may have seen more; else the frame's time.
#[test]
fn a_tool_script_gets_the_systems_times() {
    use crate::canvas::PointerTimes;
    use vectorcraft_tools::PointerKind::{Down, Drag};
    let (mut app, _) = app();
    let path = tempfile_path::Path::new(
        "function onMouseDown(event) { console.log('down', Math.round(event.time * 1000)) }\n\
         function onMouseDrag(event) { console.log('drag', Math.round(event.time * 1000)) }",
    );
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    app.pointer_times = PointerTimes { downs: vec![1.0], ..Default::default() };
    pointer(&mut app, Down, 0.0);
    app.pointer_times = PointerTimes { moves: vec![0.9, 1.012], ..Default::default() };
    pointer(&mut app, Drag, 10.0);
    app.pointer_times = PointerTimes::default();
    pointer(&mut app, Drag, 20.0);
    let log: Vec<&str> = app.scripts.log().iter().map(|l| l.text.as_str()).collect();
    assert_eq!(log, ["down 1000", "drag 1012", "drag 0"]);
}

/// A script's `project.activeArtboard` is the artboard active in its document's view.
#[test]
fn a_script_knows_the_active_artboard() {
    let (mut app, _) = app();
    app.run("artboard.new", json!({"x": 500, "y": 0, "width": 200, "height": 100})).unwrap();
    app.view_mut().unwrap().artboard = 1;
    let path = tempfile_path::Path::new("console.log(project.activeArtboard.name, project.artboards.length)");
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    let log: Vec<&str> = app.scripts.log().iter().map(|l| l.text.as_str()).collect();
    assert_eq!(log, ["Artboard 2 2"]);
}

/// The console shows when a script prints, as Scriptographer's did.
#[test]
fn the_console_shows_when_a_script_prints() {
    let (mut app, _) = app();
    let shown = |app: &VectorcraftApp| crate::menus::checked(app, "window.panel", &json!({ "panel": crate::panels::scriptographer_console::ID }));
    assert_ne!(shown(&app), Some(true));
    let quiet = tempfile_path::Path::new("var a = 1");
    app.run("ui.scriptographerRun", json!({ "path": quiet.0.to_string_lossy() })).unwrap();
    assert_ne!(shown(&app), Some(true), "a script that prints nothing leaves it");
    let loud = tempfile_path::Path::new("print('hello')");
    app.run("ui.scriptographerRun", json!({ "path": loud.0.to_string_lossy() })).unwrap();
    assert_eq!(shown(&app), Some(true));
}

/// `Dialog.openFile` shows the app's file picker, starting in the directory the script says, with
/// its file types; the path picked answers it, and a picker closed without one answers null.
#[test]
fn a_script_picks_a_file() {
    let (mut app, _) = app();
    let started = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let (seen, mut answers) = (started.clone(), vec![None, Some("/tmp/picked.svg".to_owned())]);
    app.services.pick_open = Some(Box::new(move |pick: &crate::FilePick| {
        seen.borrow_mut().push((pick.folder.clone(), pick.name.clone(), pick.filters.clone()));
        answers.pop().flatten()
    }));
    let path = tempfile_path::Path::new(
        "print((await Dialog.openFile({ types: { SVG: 'svg', 'All Files': '*' }, path: '/tmp/start.svg' })).path)\nprint(await Dialog.openFile())",
    );
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    let ctx = egui::Context::default();
    for frame in 1..6 {
        crate::scripts::frame(&mut app, &ctx, f64::from(frame));
    }
    let types = crate::FilePick::filters([("SVG", &["svg"][..]), ("All Files", &[])]);
    assert_eq!(*started.borrow(), [(Some("/tmp".to_owned()), String::new(), types), (None, String::new(), Vec::new())]);
    let log: Vec<&str> = app.scripts.log().iter().map(|l| l.text.as_str()).filter(|l| !l.ends_with("stopped")).collect();
    assert_eq!(log, ["/tmp/picked.svg", "null"]);
}

/// A script that asks for a file again whenever the picker is cancelled can be stopped: once the
/// user cancelled its picker, its next one asks first, in the app's dialog, where Stop stops it.
#[test]
fn a_script_that_keeps_asking_for_files_can_be_stopped() {
    use crate::dialogs::script::FILE_KIND;
    let (mut app, _) = app();
    let shown = std::rc::Rc::new(std::cell::Cell::new(0));
    let count = shown.clone();
    app.services.pick_open = Some(Box::new(move |_: &crate::FilePick| {
        count.set(count.get() + 1);
        None
    }));
    let path = tempfile_path::Path::new("for (;;) await Dialog.openFile()");
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    let ctx = egui::Context::default();
    let asks = |app: &mut VectorcraftApp| {
        for frame in 1..10 {
            crate::scripts::frame(app, &ctx, f64::from(frame));
            if app.ui.dialog.as_ref().is_some_and(|d| d.kind == FILE_KIND) {
                return true;
            }
        }
        false
    };
    assert!(asks(&mut app), "the app asks before the next picker");
    assert_eq!(shown.get(), 1, "the first picker showed at once");
    crate::dialogs::confirm(&mut app).unwrap();
    assert_eq!(shown.get(), 2, "Choose… shows the picker");
    assert!(asks(&mut app), "and the app asks again");
    app.ui.dialog.as_mut().unwrap().fields.insert("discard".into(), json!(true));
    crate::dialogs::confirm(&mut app).unwrap();
    assert!(app.scripts.running_paths().is_empty(), "Stop stops the script");
    assert_eq!(shown.get(), 2);
}

/// A script that alerts again as soon as its alert closes can still be stopped: Stop Running
/// Scripts stays in the menu while the alert is open, and closes it.
#[test]
fn a_script_that_keeps_alerting_can_be_stopped() {
    let (mut app, _) = app();
    let path = tempfile_path::Path::new("for (;;) Dialog.alert('Again')");
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    let ctx = egui::Context::default();
    // The script asks from its own thread, so the alert can take a few frames:
    let alerts = |app: &mut VectorcraftApp| {
        (1..10).any(|frame| {
            crate::scripts::frame(app, &ctx, f64::from(frame));
            app.ui.dialog.as_ref().is_some_and(|d| d.kind == crate::dialogs::script::KIND)
        })
    };
    assert!(alerts(&mut app));
    crate::dialogs::confirm(&mut app).unwrap();
    assert!(alerts(&mut app), "the next alert follows");
    assert!(crate::menus::enabled(&app, "ui.scriptographerStop"));
    app.run("ui.scriptographerStop", json!({})).unwrap();
    assert!(app.ui.dialog.is_none() && !app.scripts.is_running());
    assert!(!alerts(&mut app));
}

/// A script that alerts again as soon as its alert closes can be stopped from the alert
/// itself: its dialog has Stop, as its file dialogs do, because Windows/Linux show no
/// Stop Running Scripts menu over it (macOS does; see the menu test above).
#[test]
fn a_script_that_keeps_alerting_can_be_stopped_from_its_alert() {
    let (mut app, _) = app();
    let path = tempfile_path::Path::new("for (;;) Dialog.alert('Again')");
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    let ctx = egui::Context::default();
    let alerts = |app: &mut VectorcraftApp| {
        (1..10).any(|frame| {
            crate::scripts::frame(app, &ctx, f64::from(frame));
            app.ui.dialog.as_ref().is_some_and(|d| d.kind == crate::dialogs::script::KIND)
        })
    };
    assert!(alerts(&mut app));
    assert!(crate::dialogs::accepts_field(app.ui.dialog.as_ref().unwrap(), "discard"), "its alert has no Stop button");
    app.ui.dialog.as_mut().unwrap().fields.insert("discard".into(), json!(true));
    crate::dialogs::confirm(&mut app).unwrap();
    assert!(app.ui.dialog.is_none(), "Stop closes the alert");
    assert!(!alerts(&mut app), "no next alert follows");
    assert!(!app.scripts.is_running(), "Stop stops the script");
}

/// A script that prints more than the console keeps leaves its last lines.
#[test]
fn a_script_that_floods_the_console_leaves_its_last_lines() {
    let (mut app, _) = app();
    let path = tempfile_path::Path::new("for (var i = 0; i < 100000; i++) console.log(i)");
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    let log = app.scripts.log();
    assert_eq!(log.len(), crate::scripts::LOG_LINES);
    assert_eq!(log.last().map(|l| l.text.as_str()), Some("99999"));
}

/// `showOpenFilePicker({ multiple: true })` shows the app's dialog for several files, with the
/// script's file types; the paths picked answer it.
#[test]
fn a_script_picks_several_files() {
    let (mut app, _) = app();
    let shown = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let seen = shown.clone();
    app.services.pick_open_files = Some(Box::new(move |pick: &crate::FilePick| {
        seen.borrow_mut().push(pick.filters.clone());
        vec!["/tmp/a.svg".to_owned(), "/tmp/b.svg".to_owned()]
    }));
    let path = tempfile_path::Path::new(
        "print((await showOpenFilePicker({ multiple: true, types: [{ description: 'SVG', accept: { 'image/svg+xml': ['.svg'] } }] })).map(h => h.name).join())",
    );
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    let ctx = egui::Context::default();
    for frame in 1..4 {
        crate::scripts::frame(&mut app, &ctx, f64::from(frame));
    }
    let log: Vec<&str> = app.scripts.log().iter().map(|l| l.text.as_str()).filter(|l| !l.ends_with("stopped")).collect();
    assert_eq!(log, ["a.svg,b.svg"]);
    assert_eq!(*shown.borrow(), [crate::FilePick::filters([("SVG", &["svg"][..]), ("All Files", &[])])], "the script's file types");
}

/// A number with `units` shows its points in that unit, or with the unit's sign; with `steppers`
/// it has arrows.
#[test]
fn palette_numbers_show_their_units() {
    let (mut app, _) = app();
    let path = tempfile_path::Path::new(
        "new Palette('Units', {\n\
             width: { type: 'number', label: 'Width', units: 'millimeter', value: 72 },\n\
             angle: { type: 'number', label: 'Angle', units: 'degree', value: 45, steppers: true },\n\
             share: { type: 'number', label: 'Share', units: 'percent', value: 50 }\n\
         })",
    );
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx);
    crate::scripts::frame(&mut app, &ctx, 0.5);
    palettes_frame(&mut app, &ctx, vec![]);
    let texts = palettes_frame(&mut app, &ctx, vec![]);
    for s in ["25.4 mm", "45°", "50%"] {
        assert!(texts.iter().any(|(t, _)| t == s), "{s} in {texts:?}");
    }
}

/// A palette's menu entries are in its menu, not in its body: picking one runs its `onSelect`.
#[test]
fn a_palettes_menu_runs_its_entries() {
    let (mut app, _) = app();
    let path = tempfile_path::Path::new(
        "new Palette('Tools', {\n\
             size: { type: 'number', label: 'Size', value: 1 },\n\
             about: { label: 'About Tools', onSelect: function() { print('about') } }\n\
         })",
    );
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx);
    crate::scripts::frame(&mut app, &ctx, 0.5);
    palettes_frame(&mut app, &ctx, vec![]);
    let texts = palettes_frame(&mut app, &ctx, vec![]);
    assert!(!texts.iter().any(|(t, _)| t.contains("About Tools")), "not in the body: {texts:?}");
    // The menu button sits left of the × at the title bar's right end.
    let area = ctx.memory(|m| m.layer_ids().filter(|l| l.order == egui::Order::Middle).find_map(|l| m.area_rect(l.id))).unwrap();
    let menu = egui::pos2(area.right() - 33.0, area.top() + crate::scripts::PALETTE_BAR / 2.0);
    let press = |at, pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    palettes_frame(&mut app, &ctx, vec![egui::Event::PointerMoved(menu), press(menu, true)]);
    palettes_frame(&mut app, &ctx, vec![press(menu, false)]);
    let texts = palettes_frame(&mut app, &ctx, vec![]);
    let entry = texts.iter().find(|(t, _)| t.contains("About Tools")).map(|(_, r)| r.center()).expect("the menu shows the entry");
    palettes_frame(&mut app, &ctx, vec![egui::Event::PointerMoved(entry), press(entry, true)]);
    palettes_frame(&mut app, &ctx, vec![press(entry, false)]);
    crate::scripts::frame(&mut app, &ctx, 1.0);
    assert!(app.scripts.log().iter().any(|l| l.text == "about"), "{:?}", app.scripts.log().iter().map(|l| &l.text).collect::<Vec<_>>());
}

/// The Live Effects example adds an effect to the selected object that the app draws, and shows
/// the object's bounds with it.
#[test]
fn the_live_effects_example_adds_effects() {
    let (mut app, id) = app();
    app.run("select.set", json!({ "ids": [id] })).unwrap();
    let temp = TempFolder::new("live-effects");
    crate::scripts::set_up_script_folders(&mut app, &temp.0, None);
    let path = temp.0.join("Scripts").join("Live Effects.js");
    app.run("ui.scriptographerRun", json!({ "path": path.to_string_lossy() })).unwrap();
    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx);
    crate::scripts::frame(&mut app, &ctx, 0.5);
    palettes_frame(&mut app, &ctx, vec![]);
    let texts = palettes_frame(&mut app, &ctx, vec![]);
    let at = crate::tests_removeanchors::at(&texts, "Add");
    let press = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    palettes_frame(&mut app, &ctx, vec![egui::Event::PointerMoved(at), press(true)]);
    palettes_frame(&mut app, &ctx, vec![press(false)]);
    crate::scripts::frame(&mut app, &ctx, 1.0);
    let errors: Vec<&str> = app.scripts.log().iter().filter(|l| l.error).map(|l| l.text.as_str()).collect();
    assert!(errors.is_empty(), "{errors:?}");
    let node = app.session.doc().unwrap().doc.node(vectorcraft_doc::NodeId(id)).unwrap().clone();
    assert_eq!(node.appearance.effects.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), ["path.offsetPath"]);
    // The rectangle, 30 × 20 with a 1 pt stroke, offset by the app's 10 pt:
    let texts = palettes_frame(&mut app, &ctx, vec![]);
    assert!(texts.iter().any(|(t, _)| t.contains("Preview bounds: -0.5, -0.5, 51, 41")), "{texts:?}");
}

/// An effect draws, and changes nothing else: what its `onApply` makes goes nowhere, and what it
/// does to `event.item` doesn't reach the object.
#[test]
fn an_effect_changes_nothing_but_what_it_draws() {
    let (mut app, id) = app();
    let path = tempfile_path::Path::new(
        "new Effect({ type: 'meddle', label: 'Meddle', parameters: {}, onApply: function(event) {\n\
             new Path.Circle({ center: [300, 300], radius: 5 })\n\
             event.item.name = 'meddled'\n\
             return event.art\n\
         } })\n\
         script.keepAlive = true",
    );
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    let ctx = egui::Context::default();
    for i in 0..3 {
        crate::scripts::frame(&mut app, &ctx, 0.5 + f64::from(i) * 0.1);
    }
    app.run("effect.apply", json!({ "effect": "script.meddle", "params": {}, "ids": [id] })).unwrap();
    for i in 0..3 {
        crate::scripts::frame(&mut app, &ctx, 1.0 + f64::from(i) * 0.1);
    }
    let doc = app.session.doc().unwrap().doc.clone();
    let node = doc.node(vectorcraft_doc::NodeId(id)).unwrap();
    assert!(node.appearance.effects[0].params.get("_output").is_some(), "the effect is drawn");
    assert_eq!(doc.layers[0].children().unwrap().len(), 1, "with no circle beside it");
    assert_ne!(node.name.as_deref(), Some("meddled"), "and the object's name as it was");
}

/// An effect follows what its script changes: drawn again in the frame of each change, also while
/// the script changes something in every frame, as a drag in its tool does.
#[test]
fn an_effect_follows_its_scripts_changes() {
    let (mut app, id) = app();
    let path = tempfile_path::Path::new(&format!(
        "new Effect({{ type: 'square', label: 'Square', parameters: {{ size: {{ value: 1 }} }}, onApply: function(event) {{\n\
             return new Path.Rectangle({{ point: [0, 0], size: [this.size, this.size], insert: false }})\n\
         }} }})\n\
         var item = project.getItemByKey({id})\n\
         item.addEffect({{ type: 'square' }})\n\
         function onFrame() {{ item.effects[0].size += 1 }}"
    ));
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    let ctx = egui::Context::default();
    for i in 0..4 {
        crate::scripts::frame(&mut app, &ctx, 0.5 + f64::from(i) * 0.1);
    }
    let errors: Vec<&str> = app.scripts.log().iter().filter(|l| l.error).map(|l| l.text.as_str()).collect();
    assert!(errors.is_empty(), "{errors:?}");
    let doc = app.session.doc().unwrap().doc.clone();
    let effect = &doc.node(vectorcraft_doc::NodeId(id)).unwrap().appearance.effects[0];
    let size = effect.params["size"].as_f64().unwrap();
    assert!(size > 2.0, "the script changed it in each frame: {size}");
    let output = effect.params.get("_output").expect("the effect is drawn").to_string();
    assert!(output.contains(&format!("[{size:.1},{size:.1}]")), "for the size it has now, {size}: {output}");
}

/// An object with a script's effect that the user drags with the Selection tool is drawn again
/// where they leave it.
#[test]
fn an_effect_follows_a_drag_with_the_selection_tool() {
    use vectorcraft_tools::PointerKind::{Down, Drag, Up};
    let (mut app, id) = app();
    let path = tempfile_path::Path::new(&format!(
        "new Effect({{ type: 'same', label: 'Same', parameters: {{}}, onApply: function(event) {{ return event.art }} }})\n\
         project.getItemByKey({id}).addEffect({{ type: 'same' }})\n\
         script.keepAlive = true"
    ));
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    let ctx = egui::Context::default();
    let mut now = 0.5;
    for _ in 0..3 {
        now += 0.1;
        crate::scripts::frame(&mut app, &ctx, now);
    }
    app.select_tool("selection");
    let view = app.view_info();
    for (kind, x) in [(Down, 20.0), (Drag, 30.0), (Drag, 60.0), (Up, 60.0)] {
        let ev = vectorcraft_tools::PointerEvent {
            kind,
            pos: vectorcraft_geom::Point::new(x, 20.0),
            mods: Default::default(),
            backquote: false,
            pressure: 1.0,
            pen: None,
        };
        crate::canvas::dispatch(&mut app, &ev, view);
        now += 0.1;
        crate::scripts::frame(&mut app, &ctx, now);
    }
    for _ in 0..3 {
        now += 0.1;
        crate::scripts::frame(&mut app, &ctx, now);
    }
    let node = app.session.doc().unwrap().doc.node(vectorcraft_doc::NodeId(id)).unwrap().clone();
    let left = node.geometric_bounds().unwrap().x0;
    assert!(left > 10.0, "the drag moved it: {left}");
    let output: vectorcraft_geom::PathData = serde_json::from_value(node.appearance.effects[0].params["_output"].clone()).unwrap();
    assert_eq!(output.bounds().unwrap().x0, left, "and the effect drew it where it is");
}

/// Where an effect drew the object, and where the object is, in the middle of a drag with the
/// Selection tool, for an effect that is `interactive` or not: the x of each's left edge.
fn drawn_while_dragged(interactive: bool) -> (f64, f64) {
    use vectorcraft_tools::PointerKind::{Down, Drag};
    let (mut app, id) = app();
    let path = tempfile_path::Path::new(&format!(
        "new Effect({{ type: 'same', label: 'Same', interactive: {interactive}, parameters: {{}}, onApply: function(event) {{ return event.art }} }})\n\
         project.getItemByKey({id}).addEffect({{ type: 'same' }})\n\
         script.keepAlive = true"
    ));
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    let ctx = egui::Context::default();
    let mut now = 0.5;
    let mut frames = |app: &mut VectorcraftApp, count| {
        for _ in 0..count {
            now += 0.1;
            crate::scripts::frame(app, &ctx, now);
        }
    };
    frames(&mut app, 3);
    app.select_tool("selection");
    let view = app.view_info();
    for (kind, x) in [(Down, 20.0), (Drag, 30.0), (Drag, 60.0)] {
        let ev = vectorcraft_tools::PointerEvent {
            kind,
            pos: vectorcraft_geom::Point::new(x, 20.0),
            mods: Default::default(),
            backquote: false,
            pressure: 1.0,
            pen: None,
        };
        crate::canvas::dispatch(&mut app, &ev, view);
        frames(&mut app, 3);
    }
    let node = app.session.doc().unwrap().doc.node(vectorcraft_doc::NodeId(id)).unwrap().clone();
    let output: vectorcraft_geom::PathData = serde_json::from_value(node.appearance.effects[0].params["_output"].clone()).unwrap();
    (output.bounds().unwrap().x0, node.geometric_bounds().unwrap().x0)
}

/// An interactive effect draws the object the user drags as they drag it; another one waits for
/// the drag to end.
#[test]
fn an_interactive_effect_draws_during_a_drag() {
    let (drawn, at) = drawn_while_dragged(true);
    assert!(at > 10.0, "the drag moved it: {at}");
    assert_eq!(drawn, at, "drawn where it is");
    let (drawn, at) = drawn_while_dragged(false);
    assert_eq!(drawn, 10.0, "drawn where it was before the drag, while it's at {at}");
}

/// An interactive effect keeps what it drew of the object the user drags from one step of the drag
/// to the next, until its script draws it again, so it doesn't flicker back to the bare path.
#[test]
fn an_interactive_effect_keeps_its_drawing_between_the_steps_of_a_drag() {
    use vectorcraft_tools::PointerKind::{Down, Drag};
    let (mut app, id) = app();
    let path = tempfile_path::Path::new(&format!(
        "new Effect({{ type: 'aside', label: 'Aside', interactive: true, parameters: {{}}, onApply: function(event) {{\n\
             event.art.position += [100, 0]\n\
             return event.art\n\
         }} }})\n\
         project.getItemByKey({id}).addEffect({{ type: 'aside' }})\n\
         script.keepAlive = true"
    ));
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    let ctx = egui::Context::default();
    let mut now = 0.5;
    let mut frames = |app: &mut VectorcraftApp| {
        for _ in 0..3 {
            now += 0.1;
            crate::scripts::frame(app, &ctx, now);
        }
    };
    frames(&mut app);
    app.select_tool("selection");
    let view = app.view_info();
    let drag = |app: &mut VectorcraftApp, kind, x| {
        let ev = vectorcraft_tools::PointerEvent {
            kind,
            pos: vectorcraft_geom::Point::new(x, 20.0),
            mods: Default::default(),
            backquote: false,
            pressure: 1.0,
            pen: None,
        };
        crate::canvas::dispatch(app, &ev, view);
        // The step's edit, which the tool computes on another thread, as the app draws it:
        let r = app.session.finish_tool_edit();
        crate::canvas::apply_requests(app, r);
    };
    // On what the effect draws, 100 pt to the right:
    drag(&mut app, Down, 120.0);
    frames(&mut app);
    drag(&mut app, Drag, 130.0);
    frames(&mut app);
    // The next step, before the script's next turn:
    drag(&mut app, Drag, 160.0);
    let node = app.session.doc().unwrap().doc.node(vectorcraft_doc::NodeId(id)).unwrap().clone();
    let (path, bounds) = (node.path_data().unwrap(), node.geometric_bounds().unwrap());
    let shown = vectorcraft_effects::apply_geometry(&node.appearance.effects, path, bounds).bounds().unwrap();
    assert!(shown.x0 > bounds.x0 + 50.0, "what the effect drew, not the bare path: {shown:?} for {bounds:?}");
}

/// An effect stored without parameters (a file may leave them out) is drawn like any other,
/// where the script used to draw it again and again.
#[test]
fn an_effect_without_parameters_is_drawn_once() {
    let (mut app, id) = app();
    let temp = TempFolder::new("wobble-null");
    crate::scripts::set_up_script_folders(&mut app, &temp.0, None);
    let path = temp.0.join("Scripts").join("Wobble.js");
    app.run("ui.scriptographerRun", json!({ "path": path.to_string_lossy() })).unwrap();
    let ctx = egui::Context::default();
    let mut now = 0.5;
    let mut frame = |app: &mut VectorcraftApp| {
        for _ in 0..3 {
            now += 0.1;
            crate::scripts::frame(app, &ctx, now);
        }
    };
    frame(&mut app);
    // As a file that leaves them out opens.
    app.run("effect.apply", json!({ "effect": "script.wobble", "params": {}, "ids": [id] })).unwrap();
    app.session
        .edit("no parameters", |d, _| {
            let node = d.node_mut(vectorcraft_doc::NodeId(id)).unwrap();
            let mut appearance = (*node.appearance).clone();
            appearance.effects[0].params = serde_json::Value::Null;
            node.appearance = appearance.into();
            Ok(())
        })
        .unwrap();
    let params =
        |app: &VectorcraftApp| app.session.doc().unwrap().doc.node(vectorcraft_doc::NodeId(id)).unwrap().appearance.effects[0].params.clone();
    assert_eq!(params(&app), serde_json::Value::Null, "stored without parameters");
    frame(&mut app);
    assert!(params(&app).get("_output").is_some(), "the script drew it");
}

/// The Wobble example's effect is in Effect › Scriptographer while it runs. Applied, the script
/// draws it, and what it drew is part of the edit that changed its input: one undo step each.
#[test]
fn the_wobble_example_draws_its_effect_into_the_edits_undo_step() {
    let (mut app, id) = app();
    let temp = TempFolder::new("wobble");
    crate::scripts::set_up_script_folders(&mut app, &temp.0, None);
    let path = temp.0.join("Scripts").join("Wobble.js");
    app.run("ui.scriptographerRun", json!({ "path": path.to_string_lossy() })).unwrap();
    let ctx = egui::Context::default();
    let mut now = 0.5;
    let mut frame = |app: &mut VectorcraftApp| {
        for _ in 0..3 {
            now += 0.1;
            crate::scripts::frame(app, &ctx, now);
        }
    };
    frame(&mut app);
    let listed = crate::menus::menu_entries(&app).into_iter().any(|e| e.path == ["Effect", "Scriptographer"] && e.label == "Wobble…");
    assert!(listed, "the effect is listed while its script runs");
    let effect = |app: &VectorcraftApp| {
        let node = app.session.doc().unwrap().doc.node(vectorcraft_doc::NodeId(id)).unwrap().clone();
        node.appearance.effects.first().map(|e| (e.id.clone(), e.params.get("_output").is_some(), node.geometric_bounds().unwrap().x0))
    };
    app.run("effect.apply", json!({ "effect": "script.wobble", "params": {}, "ids": [id] })).unwrap();
    assert_eq!(effect(&app), Some(("script.wobble".into(), false, 10.0)), "applied, not drawn yet");
    frame(&mut app);
    let errors: Vec<&str> = app.scripts.log().iter().filter(|l| l.error).map(|l| l.text.as_str()).collect();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(effect(&app), Some(("script.wobble".into(), true, 10.0)), "the script drew it");
    let drawn = app.session.doc().unwrap().doc.node(vectorcraft_doc::NodeId(id)).unwrap().appearance.effects[0].params["_output"].clone();
    let wobbled: vectorcraft_geom::PathData = serde_json::from_value(drawn.clone()).unwrap();
    assert!(wobbled.subpaths[0].anchors.len() > 4, "the rectangle, in waves");
    app.run("object.move", json!({ "ids": [id], "dx": 10, "dy": 0 })).unwrap();
    frame(&mut app);
    let moved = app.session.doc().unwrap().doc.node(vectorcraft_doc::NodeId(id)).unwrap().appearance.effects[0].params["_output"].clone();
    assert_ne!(moved, drawn, "drawn again where it moved");
    app.run("edit.undo", json!({})).unwrap();
    frame(&mut app);
    let undone = app.session.doc().unwrap().doc.node(vectorcraft_doc::NodeId(id)).unwrap().appearance.effects[0].params["_output"].clone();
    assert_eq!((effect(&app), undone), (Some(("script.wobble".into(), true, 10.0)), drawn), "one undo step: the move and what was drawn of it");
    app.run("edit.undo", json!({})).unwrap();
    assert_eq!(effect(&app), None, "one undo step: the effect and what was drawn of it");
}

/// A document saved with a script's effect opens without the script: the effect draws what the
/// script drew while its input stays the same, and the geometry once it changed, and the document
/// stays as it was until then.
#[test]
fn a_script_effect_opens_without_its_script() {
    let (mut app, id) = app();
    let temp = TempFolder::new("wobble-saved");
    crate::scripts::set_up_script_folders(&mut app, &temp.0, None);
    app.run("ui.scriptographerRun", json!({ "path": temp.0.join("Scripts").join("Wobble.js").to_string_lossy() })).unwrap();
    let ctx = egui::Context::default();
    let frames = |app: &mut VectorcraftApp, from: f64| {
        for frame in 0..3 {
            crate::scripts::frame(app, &ctx, from + f64::from(frame) / 10.0);
        }
    };
    frames(&mut app, 1.0);
    app.run("effect.apply", json!({ "effect": "script.wobble", "params": {}, "ids": [id] })).unwrap();
    frames(&mut app, 2.0);
    let file = temp.0.join("wobbled.vectorcraft");
    app.services.write = Some(Box::new(|p: &str, b: &[u8]| std::fs::write(p, b).map_err(|e| e.to_string())));
    app.run("file.saveAs", json!({ "path": file.to_string_lossy() })).unwrap();
    app.run("ui.scriptographerStop", json!({})).unwrap();

    let services = crate::Services { read: Some(Box::new(|p: &str| std::fs::read(p).map_err(|e| e.to_string()))), ..Default::default() };
    let mut opened = VectorcraftApp::new(Session::new(), services);
    opened.run("file.open", json!({ "path": file.to_string_lossy() })).unwrap();
    frames(&mut opened, 1.0);
    let node = |app: &VectorcraftApp| app.session.doc().unwrap().doc.layers[0].children().unwrap()[0].clone();
    // Whether the effect draws what the script drew, as its input is the one it drew it from:
    let draws = |app: &VectorcraftApp| {
        let node = node(app);
        let input = vectorcraft_effects::script::inputs(&node);
        input.first().is_some_and(|i| node.appearance.effects[0].params["_input"] == json!(i.fingerprint))
    };
    assert!(draws(&opened), "what the script drew");
    assert!(!opened.session.active().unwrap().is_dirty());
    let moved = node(&opened).id.0;
    opened.run("object.move", json!({ "ids": [moved], "dx": 10, "dy": 0 })).unwrap();
    frames(&mut opened, 2.0);
    assert!(!draws(&opened), "the geometry, once it moved");
    assert!(opened.scripts.log().iter().all(|l| !l.error));
}

/// Double-clicking the Scriptographer Tool's button calls its script's `onEditOptions()`, as
/// Scriptographer's tool buttons did.
#[test]
fn double_clicking_the_tool_button_edits_its_options() {
    let (mut app, _) = app();
    let path = tempfile_path::Path::new("function onMouseDown(event) {}\nfunction onEditOptions() { print('options') }");
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    let ctx = egui::Context::default();
    crate::scripts::frame(&mut app, &ctx, 0.5);
    let mut time = 1.0;
    let mut frame = |app: &mut VectorcraftApp, events: Vec<egui::Event>| {
        time += 0.05;
        let input = egui::RawInput { time: Some(time), events, ..Default::default() };
        let mut out = ctx.run_ui(input, |ui| crate::scripts::tool_button(app, ui, 20.0));
        out.textures_delta.clear();
    };
    let at = egui::pos2(20.0, 15.0);
    let press = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
    frame(&mut app, vec![egui::Event::PointerMoved(at)]);
    for _ in 0..2 {
        frame(&mut app, vec![press(true)]);
        frame(&mut app, vec![press(false)]);
    }
    let log: Vec<&str> = app.scripts.log().iter().map(|l| l.text.as_str()).collect();
    assert_eq!(log.iter().filter(|l| **l == "options").count(), 1, "{log:?}");
}

/// What a tool script marks `removeOnDrag()` goes again at its next drag, from the document too,
/// as Scriptographer's tools used it for a preview that follows the mouse.
#[test]
fn a_tool_scripts_preview_goes_at_the_next_drag() {
    use vectorcraft_tools::PointerKind::{Down, Drag, Up};
    let (mut app, _) = app();
    let path = tempfile_path::Path::new("function onMouseDrag(event) { new Path.Line(event.downPoint, event.point).removeOnDrag() }");
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    for (kind, x) in [(Down, 0.0), (Drag, 15.0), (Drag, 30.0), (Drag, 45.0), (Up, 45.0)] {
        pointer(&mut app, kind, x);
    }
    assert_eq!(children(&app), 2, "the rectangle and the last line");
}

/// A click into the Scriptographer panel's tree gives it the arrow keys, Return and ⌘E, as
/// Scriptographer's: they walk the tree, open folders and run scripts instead of nudging the
/// selection; Escape gives them back.
#[test]
fn the_panel_walks_its_tree_with_the_keys() {
    use crate::panels::scriptographer::ID;
    use egui::{Key, Modifiers};
    let (mut app, id) = app();
    app.run("select.set", json!({ "ids": [id] })).unwrap();
    let folder = TempFolder::new("keys");
    for name in ["a.js", "b.js"] {
        std::fs::write(folder.0.join(name), format!("print('{name}')")).unwrap();
    }
    app.ui.scriptographer_folders = vec![folder.script_folder("Scripts")];
    app.run("window.panel", json!({ "panel": ID })).unwrap();
    let ctx = egui::Context::default();
    let state = |key: &str| egui::Id::unique(("panel-state", key));
    ctx.data_mut(|d| {
        d.insert_temp(state("scriptographer-open"), std::collections::BTreeSet::from([folder.0.clone()]));
        d.insert_temp(state("scriptographer-selected"), Some(folder.0.join("a.js")));
    });
    app.key_panel = Some((ID, app.frame_iteration()));
    let key = |app: &mut VectorcraftApp, key: Key, modifiers: Modifiers| {
        let events = vec![egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }];
        let mut out = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| crate::shortcuts::handle(app, ui.ctx()));
        out.textures_delta.clear();
        ctx.data(|d| d.get_temp::<Option<std::path::PathBuf>>(state("scriptographer-selected"))).flatten()
    };
    let before = left(&app, id);
    assert_eq!(key(&mut app, Key::ArrowDown, Modifiers::NONE), Some(folder.0.join("b.js")));
    assert_eq!(left(&app, id), before, "the arrows don't nudge the selection meanwhile");
    assert_eq!(key(&mut app, Key::ArrowLeft, Modifiers::NONE), Some(folder.0.clone()), "a script's folder");
    key(&mut app, Key::ArrowLeft, Modifiers::NONE);
    assert!(ctx.data(|d| d.get_temp::<std::collections::BTreeSet<std::path::PathBuf>>(state("scriptographer-open"))).unwrap().is_empty(), "closed");
    key(&mut app, Key::Enter, Modifiers::NONE);
    key(&mut app, Key::ArrowDown, Modifiers::NONE);
    assert_eq!(key(&mut app, Key::E, Modifiers::COMMAND), Some(folder.0.join("a.js")), "Return opened it again");
    assert!(app.scripts.log().iter().any(|l| l.text == "a.js"), "⌘E ran it");
    key(&mut app, Key::Escape, Modifiers::NONE);
    assert_eq!(app.key_panel, None);
    key(&mut app, Key::ArrowRight, Modifiers::NONE);
    assert_eq!(left(&app, id), before + 1.0, "the arrows nudge again");
}

/// A click on a row of the Scriptographer panel gives it the keys; a click elsewhere gives them back.
#[test]
fn a_click_into_the_panel_gives_it_the_keys() {
    let (mut app, _) = app();
    let folder = TempFolder::new("focus");
    app.ui.scriptographer_folders = vec![folder.script_folder("Scripts")];
    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx);
    let frame = |app: &mut VectorcraftApp, events: Vec<egui::Event>| {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(300.0, 400.0));
        let mut out =
            ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| crate::panels::scriptographer::show(app, ui));
        out.textures_delta.clear();
        crate::tests_removeanchors::shapes_text(&out.shapes.iter().map(|c| c.shape.clone()).collect::<Vec<_>>())
    };
    let texts = frame(&mut app, vec![]);
    let row = crate::tests_removeanchors::at(&texts, "Scripts");
    let click = |at| {
        let press = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        [vec![egui::Event::PointerMoved(at), press(true)], vec![press(false)]]
    };
    for events in click(row) {
        frame(&mut app, events);
    }
    assert_eq!(crate::panels::key_panel(&app), Some(crate::panels::scriptographer::ID));
    // The bottom bar, outside the tree.
    for events in click(egui::pos2(150.0, 395.0)) {
        frame(&mut app, events);
    }
    assert_eq!(app.key_panel, None);
}

/// A script just made below the panel's height comes into view: the tree scrolls to it.
#[test]
fn a_script_just_made_comes_into_view() {
    use crate::panels::scriptographer::ID;
    let (mut app, _) = app();
    let folder = TempFolder::new("made");
    for i in 0..30 {
        std::fs::write(folder.0.join(format!("s{i:02}.js")), "print('x')").unwrap();
    }
    let inside = folder.0.clone();
    app.ui.scriptographer_folders = vec![folder.script_folder("Scripts")];
    app.run("window.panel", json!({ "panel": ID })).unwrap();
    let ctx = egui::Context::default();
    crate::theme::install_fonts(&ctx);
    let state = |key: &str| egui::Id::unique(("panel-state", key));
    ctx.data_mut(|d| d.insert_temp(state("scriptographer-open"), std::collections::BTreeSet::from([inside.clone()])));
    // The time advances, so the scroll's animation runs as it does in the app's frames.
    let frame = |app: &mut VectorcraftApp, time: f64| {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(300.0, 400.0));
        let input = egui::RawInput { screen_rect: Some(screen), time: Some(time), ..Default::default() };
        let mut out = ctx.run_ui(input, |ui| crate::panels::scriptographer::show(app, ui));
        out.textures_delta.clear();
        crate::tests_removeanchors::shapes_text(&out.shapes.iter().map(|c| c.shape.clone()).collect::<Vec<_>>())
    };
    frame(&mut app, 0.0);
    app.run("ui.scriptographerNewScript", json!({ "folder": inside, "name": "zz-new.js" })).unwrap();
    let before = crate::tests_removeanchors::at(&frame(&mut app, 0.02), "zz-new.js");
    let mut texts = Vec::new();
    for step in 0..30 {
        texts = frame(&mut app, 0.04 + f64::from(step) / 60.0);
    }
    let at = crate::tests_removeanchors::at(&texts, "zz-new.js");
    assert!(at.y < before.y - 200.0, "the tree scrolled up to the new script: {} → {}", before.y, at.y);
}

/// A script reads and writes the system clipboard through the app, with no dialog: its text goes
/// out as a text field copies it.
#[test]
fn scripts_read_and_write_the_clipboard() {
    let (mut app, _) = app();
    app.services.clipboard_read = Some(Box::new(|| Some("from the clipboard".into())));
    let path = tempfile_path::Path::new(
        "navigator.clipboard.readText().then(text => {\n\
             new Path.Circle({ center: [0, 0], radius: 5, name: text })\n\
             return navigator.clipboard.writeText('from the script')\n\
         })",
    );
    let ctx = egui::Context::default();
    app.run("ui.scriptographerRun", json!({ "path": path.0.to_string_lossy() })).unwrap();
    for frame in 1..20 {
        crate::scripts::frame(&mut app, &ctx, f64::from(frame));
        if children(&app) == 2 && !app.scripts.is_running() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let named = app.session.doc().unwrap().doc.layers[0].children().unwrap().iter().any(|n| n.name.as_deref() == Some("from the clipboard"));
    assert!(named, "the script named a path for the clipboard's text: {}", app.ui.status);
    let copied = ctx.output(|o| o.commands.iter().find_map(|c| if let egui::OutputCommand::CopyText(t) = c { Some(t.clone()) } else { None }));
    assert_eq!(copied.as_deref(), Some("from the script"));
}

/// At launch the Examples are written to the app's folder for them and listed first, sealed; the
/// first run also makes "My Scripts". Later launches add neither again, and write the Examples only
/// when the app's have changed.
#[test]
fn launch_sets_up_the_examples_and_my_scripts() {
    let (mut app, _) = app();
    let temp = TempFolder::new("set-up");
    let (examples, mine) = (temp.0.join("Examples"), temp.0.join("Documents").join("Scriptographer"));
    crate::scripts::set_up_script_folders(&mut app, &examples, Some(&mine));
    let folders = app.ui.scriptographer_folders.clone();
    assert_eq!(folders.len(), 2);
    assert!(folders[0].sealed && folders[0].path == examples.to_string_lossy(), "the Examples, first and sealed: {folders:?}");
    assert!(!folders[1].sealed && folders[1].path == mine.to_string_lossy() && mine.is_dir(), "My Scripts, made");
    assert!(examples.join("Tools").join("Tree.js").is_file() && examples.join("Scripts").join("Spiro.js").is_file());
    // An example changed in the folder stays until the app's examples change.
    let tree = examples.join("Tools").join("Tree.js");
    std::fs::write(&tree, "// changed").unwrap();
    app.ui.scriptographer_folders.truncate(1);
    crate::scripts::set_up_script_folders(&mut app, &examples, Some(&mine));
    assert_eq!(app.ui.scriptographer_folders.len(), 1, "My Scripts only on the first run, the Examples once");
    assert_eq!(std::fs::read_to_string(&tree).unwrap(), "// changed");
    std::fs::write(examples.join(".examples"), "older").unwrap();
    crate::scripts::set_up_script_folders(&mut app, &examples, Some(&mine));
    assert_ne!(std::fs::read_to_string(&tree).unwrap(), "// changed", "written again for other examples");
}

/// New scripts and folders asked for in the Examples say the folder is sealed, rather than going
/// in another folder without a word; without a folder they go in the first one shown that isn't.
#[test]
fn new_scripts_in_the_examples_say_the_folder_is_sealed() {
    let (mut app, _) = app();
    let temp = TempFolder::new("sealed");
    let (examples, mine) = (temp.0.join("Examples"), temp.0.join("Mine"));
    crate::scripts::set_up_script_folders(&mut app, &examples, Some(&mine));
    let inside = examples.join("Tools").to_string_lossy().into_owned();
    let refused = app.run("ui.scriptographerNewScript", json!({ "folder": inside, "name": "New.js" }));
    assert!(refused.is_err(), "it says why: {refused:?}");
    assert!(!examples.join("Tools").join("New.js").exists(), "nothing in the Examples");
    assert!(!mine.join("New.js").exists(), "and nothing elsewhere without a word");
    let refused = app.run("ui.scriptographerNewFolder", json!({ "folder": examples.to_string_lossy(), "name": "Sub" }));
    assert!(refused.is_err(), "the folder too: {refused:?}");
    assert!(!examples.join("Sub").exists());
    let made = app.run("ui.scriptographerNewScript", json!({ "name": "New.js" })).unwrap();
    assert_eq!(made["path"], json!(mine.join("New.js").to_string_lossy()), "no folder: the first one shown that isn't sealed");
}

/// A folder already listed at the Examples' path is the Examples: the app seals it instead of
/// listing them twice.
#[test]
fn the_examples_are_listed_once() {
    let (mut app, _) = app();
    let examples = crate::tests::scripts::TempFolder::new("examples-once");
    let mut listed = examples.script_folder("Mine");
    listed.path.push('/');
    app.ui.scriptographer_folders = vec![listed];
    crate::scripts::set_up_script_folders(&mut app, &examples.0, None);
    assert_eq!(app.ui.scriptographer_folders.len(), 1, "one folder, not two");
    assert!(app.ui.scriptographer_folders[0].sealed, "and it is the Examples");
}

/// A new script named without an extension is a `.js` script, which the panel lists; a name for
/// another kind of file is refused.
#[test]
fn a_new_script_named_without_an_extension_is_a_script() {
    let (mut app, _) = app();
    let folder = TempFolder::new("new-name");
    let made = app.run("ui.scriptographerNewScript", json!({ "folder": folder.0.to_string_lossy(), "name": "shapes" })).unwrap();
    let path = made.get("path").and_then(|p| p.as_str()).unwrap();
    assert!(path.ends_with("shapes.js"), "{path}");
    assert!(folder.0.join("shapes.js").is_file());
    let refused = app.run("ui.scriptographerNewScript", json!({ "folder": folder.0.to_string_lossy(), "name": "notes.txt" }));
    assert!(refused.is_err(), "a .txt is no script");
}

/// A name the panel hides is no name for a new script or folder: what it made would never show,
/// and an `__init__` script would run by itself without one.
#[test]
fn a_new_script_the_panel_hides_is_refused() {
    let (mut app, _) = app();
    let folder = TempFolder::new("hidden-name");
    for name in [".hidden.js", "__init__.js"] {
        let refused = app.run("ui.scriptographerNewScript", json!({ "folder": folder.0.to_string_lossy(), "name": name }));
        assert!(refused.is_err(), "{name} is hidden");
        assert!(!folder.0.join(name).exists(), "{name} was not made");
    }
    let refused = app.run("ui.scriptographerNewFolder", json!({ "folder": folder.0.to_string_lossy(), "name": "__tools" }));
    assert!(refused.is_err(), "a hidden folder is no name either");
    assert!(!folder.0.join("__tools").exists());
}

/// Every example runs without an error.
#[test]
fn the_examples_run() {
    let (mut app, _) = app();
    let temp = TempFolder::new("examples-run");
    crate::scripts::set_up_script_folders(&mut app, &temp.0, None);
    for kind in ["Scripts", "Tools"] {
        for file in std::fs::read_dir(temp.0.join(kind)).unwrap() {
            let path = file.unwrap().path();
            app.run("ui.scriptographerRun", json!({ "path": path.to_string_lossy() })).unwrap();
            app.run("ui.scriptographerStop", json!({})).unwrap();
            let errors: Vec<&str> = app.scripts.log().iter().filter(|l| l.error).map(|l| l.text.as_str()).collect();
            assert!(errors.is_empty(), "{}: {errors:?}", path.display());
        }
    }
}

/// The Vektor example labels the vector it draws with its angle and lengths, and replaces the
/// labels as the vector changes.
#[test]
fn the_vektor_example_labels_its_vector() {
    use vectorcraft_tools::PointerKind::{Down, Drag, Up};
    let (mut app, _) = app();
    let temp = TempFolder::new("vektor");
    crate::scripts::set_up_script_folders(&mut app, &temp.0, None);
    let path = temp.0.join("Tools").join("Vektor.js");
    // With the palette's Vector and Coordinates on:
    let source = std::fs::read_to_string(&path)
        .unwrap()
        .replace("showAngleLength: false", "showAngleLength: true")
        .replace("showCoordinates: false", "showCoordinates: true");
    let script = tempfile_path::Path::new(&source);
    app.run("ui.scriptographerRun", json!({ "path": script.0.to_string_lossy() })).unwrap();
    let labels = |app: &VectorcraftApp| {
        let mut labels = Vec::new();
        app.session.doc().unwrap().doc.walk(|n| {
            if let vectorcraft_doc::NodeKind::Text(text) = &n.kind {
                labels.push(text.plain_text());
            }
        });
        labels
    };
    for (kind, x) in [(Down, 0.0), (Drag, 120.0), (Up, 120.0)] {
        pointer(&mut app, kind, x);
    }
    assert_eq!(labels(&app), ["0°", "120", "x: 120"]);
    for (kind, x) in [(Drag, 150.0), (Up, 150.0)] {
        pointer(&mut app, kind, x);
    }
    assert_eq!(labels(&app), ["0°", "150", "x: 150"]);
}

/// A comment or a string that names a handler doesn't make the script a tool.
#[test]
fn a_mention_in_a_comment_does_not_make_a_script_a_tool() {
    assert!(!crate::scripts::is_tool("// onMouseDown\nconsole.log('x')"));
    assert!(!crate::scripts::is_tool("/* onKeyDown */"));
    assert!(!crate::scripts::is_tool("var s = 'tool.';"));
    assert!(crate::scripts::is_tool("function onMouseDown(event) {}"));
    assert!(crate::scripts::is_tool("tool.minDistance = 5;"));
}

/// A name that only ends in `tool` is another name, not the script's Tool.
#[test]
fn another_name_ending_in_tool_does_not_make_a_script_a_tool() {
    assert!(!crate::scripts::is_tool("var mytool = {}; mytool.minDistance = 5;"));
    assert!(!crate::scripts::is_tool("var $tool = {}; $tool.activate();"));
    assert!(crate::scripts::is_tool("tool.minDistance = 5;"));
}

/// A regular expression that holds a quote ends at the line's end, not at the next quote in the
/// file: the handler after it still makes the script a tool.
#[test]
fn a_regex_with_a_quote_does_not_hide_the_handler_after_it() {
    assert!(crate::scripts::is_tool(
        r#"var quotes = /["']/g;
function onMouseDown(event) {
    console.log(event.point);
}"#
    ));
}

/// A regex holding a quote doesn't hide a handler on its own line, nor turn a later comment
/// into a tool.
#[test]
fn a_regex_with_a_quote_does_not_hide_a_handler_on_its_line() {
    assert!(crate::scripts::is_tool(r#"var re = /"/; tool.onMouseDown = function(event) {}"#));
    assert!(!crate::scripts::is_tool("var re = /'/;\n// tool.onMouseDown\nconsole.log('x')"));
}

/// A tool is a script with one of the handlers PaperScript gives a Tool, and an item's or a
/// project's own handler doesn't make one.
#[test]
fn a_tool_has_every_handler_paper_script_gives_it() {
    for name in ["onMouseEnter", "onMouseLeave", "onActivate", "onDeactivate", "onEditOptions"] {
        assert!(crate::scripts::is_tool(&format!("function {name}(event) {{}}")), "{name} is a Tool handler");
    }
    assert!(!crate::scripts::is_tool("function onFrame() {}"), "onFrame is no Tool handler");
    assert!(!crate::scripts::is_tool("item.onMouseDown = function(event) {}"), "an item's handler is no tool");
    assert!(!crate::scripts::is_tool("project.onActivate = function(previous) {}"), "a project's handler is no tool");
    assert!(crate::scripts::is_tool("tool.onMouseDown = function(event) {}"));
}

/// An object literal's property named after a handler does not make the script a tool.
#[test]
fn an_object_property_named_after_a_handler_does_not_make_a_script_a_tool() {
    assert!(!crate::scripts::is_tool("var options = { onMouseDown: 1 };"));
    assert!(!crate::scripts::is_tool("var handlers = { onKeyDown: function(event) {} };"));
    assert!(crate::scripts::is_tool("function onMouseDown(event) {}"));
}

/// An object or class method, a call, or a comparison named after a handler defines no
/// global handler: the script is no tool.
#[test]
fn an_object_method_named_after_a_handler_does_not_make_a_script_a_tool() {
    assert!(!crate::scripts::is_tool("var handlers = { onMouseDown(event) {} };"));
    assert!(!crate::scripts::is_tool("class Pad { onKeyDown(event) {} }"));
    assert!(!crate::scripts::is_tool("onMouseDown(event);"));
    assert!(!crate::scripts::is_tool("console.log(onMouseDown == null);"));
    assert!(crate::scripts::is_tool("onMouseDown = function(event) {};"));
    assert!(crate::scripts::is_tool("function onMouseDown(event) {}"));
}

/// The console's lines and the field's text come back in the next session, and Clear Console empties
/// the saved lines too.
#[test]
fn the_console_keeps_its_lines_and_field_between_sessions() {
    let (mut app, _) = app();
    let ctx = egui::Context::default();
    let settle = |app: &mut VectorcraftApp| {
        for i in 0..200 {
            crate::scripts::frame(app, &ctx, 1.0 + i as f64 * 0.05);
            if !app.scripts.is_running() {
                break;
            }
        }
    };
    app.run("ui.scriptographerEvaluate", json!({ "code": "console.log(6 * 7)" })).unwrap();
    settle(&mut app);
    let printed: Vec<(String, bool)> = app.scripts.log().iter().map(|l| (l.text.clone(), l.error)).collect();
    assert!(printed.iter().any(|(text, _)| text == "42"), "the console printed");
    app.ui.scriptographer_console.input = "8 * 8".into();

    // Save as the host does, then load it into a new session.
    let mut saved = app.ui.clone();
    app.store_console_history(&mut saved);
    let bytes = serde_json::to_vec(&saved).unwrap();
    let mut next = VectorcraftApp::new(Session::new(), Default::default());
    next.ui = serde_json::from_slice::<crate::UiState>(&bytes).unwrap().sanitized();
    crate::prefs_dialog::restore(&mut next);

    assert_eq!(next.ui.scriptographer_console.input, "8 * 8", "the field's text");
    let restored: Vec<(String, bool)> = next.scripts.log().iter().map(|l| (l.text.clone(), l.error)).collect();
    assert_eq!(restored.len(), printed.len() + 1, "the lines and one separator");
    assert_eq!(&restored[..printed.len()], printed.as_slice(), "the lines it printed");

    next.run("file.new", json!({})).unwrap();
    next.run("ui.scriptographerEvaluate", json!({ "code": "console.log('again')" })).unwrap();
    settle(&mut next);
    let log: Vec<&str> = next.scripts.log().iter().map(|l| l.text.as_str()).collect();
    let again = log.iter().position(|text| *text == "again").expect("the new line");
    assert!(again > printed.len(), "this session's output comes after the restored lines");

    // Clear Console clears the log and the copy the preferences save.
    next.scripts.clear_log();
    next.ui.scriptographer_console.output.clear();
    let mut cleared = next.ui.clone();
    next.store_console_history(&mut cleared);
    assert!(cleared.scriptographer_console.output.is_empty(), "Clear Console empties the saved lines");
}
