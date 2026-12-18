//! Times the frames of a script in a document of many objects, on the script's own thread, as the
//! app runs them, each against its budget:
//! `cargo run -p vectorcraft-scriptographer --example frames`.

use std::time::{Duration, Instant};

use serde_json::json;
use vectorcraft_engine::Session;
use vectorcraft_scriptographer::host::current_style;
use vectorcraft_scriptographer::worker::{Reply, Request, Work, Worker};
use vectorcraft_scriptographer::{DocumentFile, OpenDocument, Setup};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// The time from one frame to the next.
const FRAME: Duration = Duration::from_millis(20);

/// Adds 40000 circles to the active layer.
const CIRCLES: &str = "for (let i = 0; i < 40000; i++) Path.circle([i % 200 * 5, Math.floor(i / 200) * 5], 2)\n";

/// A document and the script that runs in it.
struct App {
    session: Session,
    worker: Worker,
    /// When the script's next frame is due.
    due: Instant,
}

impl App {
    /// Opens a document with `count` ellipses and runs `script` in it.
    fn new(count: usize, script: &str) -> Result<Self> {
        let mut session = Session::new();
        session.execute("file.new", &json!({}))?;
        for i in 0..count {
            session.execute("shape.ellipse", &json!({"x": (i % 200) * 5, "y": (i / 200) * 5, "width": 4, "height": 3}))?;
        }
        let worker = Worker::spawn((400.0, 300.0), Setup::default())?;
        let mut app = Self { session, worker, due: Instant::now() };
        app.run(Work::Execute(script.into()))?;
        Ok(app)
    }

    /// Does `work` and applies what it changes.
    fn run(&mut self, work: Work) -> Result<()> {
        let s = &self.session;
        let st = s.active().ok_or("no document")?;
        let document = OpenDocument {
            uid: st.uid,
            doc: st.doc.clone(),
            selection: st.selection.clone(),
            file: DocumentFile { name: st.title(), path: st.path.clone(), modified: st.is_dirty() },
        };
        self.worker.send(Request::Run {
            uid: st.uid,
            documents: vec![document],
            formats: json!([]).into(),
            artboard: 0,
            style: current_style(&s.paint.fill, &s.paint.stroke, s.paint.stroke_width, &s.new_type_style().fill),
            transform_pattern_tiles: s.prefs.transform_pattern_tiles,
            view: None,
            layer: None,
            work,
        });
        loop {
            match self.worker.recv(Duration::from_secs(60)).ok_or("the script doesn't answer")? {
                Reply::Changes { patch, .. } => {
                    let result = self.session.execute("document.patch", &patch.ok_or("only the selection changed")?)?;
                    let st = self.session.active().ok_or("no document")?;
                    self.worker.send(Request::Applied { result, doc: st.doc.clone(), selection: st.selection.clone(), behind: false });
                }
                Reply::Done { error: Some(error), .. } => return Err(error.into()),
                Reply::Done { wake, .. } => {
                    self.due = Instant::now() + wake.map_or(FRAME, |wake| FRAME.max(Duration::from_secs_f64(wake / 1000.0)));
                    return Ok(());
                }
                _ => return Err("unexpected reply".into()),
            }
        }
    }

    /// Runs the script's next frame once it's due, and returns how long it took.
    fn frame(&mut self) -> Result<Duration> {
        std::thread::sleep(self.due.saturating_duration_since(Instant::now()));
        let start = Instant::now();
        self.run(Work::Frame)?;
        Ok(start.elapsed())
    }

    /// The quickest of a few frames, as the machine's load varies.
    fn quickest_frame(&mut self) -> Result<Duration> {
        let mut quickest = self.frame()?;
        for _ in 0..4 {
            quickest = quickest.min(self.frame()?);
        }
        Ok(quickest)
    }
}

fn report(name: &str, time: Duration, budget: Duration) {
    println!("{name:<42} {time:>10.2?}  budget {budget:>8.2?}  {}", if time <= budget { "ok" } else { "OVER" });
}

fn main() -> Result<()> {
    // The layer is written without its children, which it keeps: six times as long with them.
    let mut app = App::new(0, &format!("{CIRCLES}function onFrame() {{ Path.circle([0, 0], 1) }}"))?;
    // The first frame reads the layer's children into the project:
    app.frame()?;
    report("add to a layer of 40000", app.frame()?, Duration::from_millis(100));

    // New items on top of a layer go in by their places, without the layer's children. Items that
    // go in below each other need them, so their time is the measure:
    let script = "const layer = project.activeLayer\n\
        function onFrame() { for (let i = 0; i < 2; i++) globalThis.below ? layer.insertChild(0, new Path()) : new Path() }";
    let mut app = App::new(0, &format!("{CIRCLES}{script}"))?;
    let on_top = app.quickest_frame()?;
    app.run(Work::Execute("globalThis.below = true".into()))?;
    let below = app.quickest_frame()?;
    report("add on top of 40000, half of below", on_top, below / 2);

    // The script's selection is read in one call: about five times as long without.
    let mut app = App::new(20000, "function onFrame() {}")?;
    app.session.execute("select.all", &json!({}))?;
    app.frame()?;
    report("20000 objects selected", app.quickest_frame()?, Duration::from_millis(8));

    // After an edit, the script catches up without measuring the layer, which took 11 ms.
    let mut app = App::new(20000, "const count = project.activeLayer.children.length\nfunction onFrame() {}")?;
    app.frame()?;
    let layer = app.session.active().and_then(|st| st.doc.layers.first()).and_then(|layer| layer.children());
    let id = layer.and_then(|children| children.get(100)).ok_or("no object")?.id.0;
    app.session.execute("object.move", &json!({"ids": [id], "dx": 1, "dy": 0}))?;
    report("edit in a layer of 20000", app.frame()?, Duration::from_millis(5));
    Ok(())
}
