//! Times drawing the overlay of the items' draw handlers over a document of many items, for a full
//! document window, as a tool does on every mouse move:
//! `cargo run --release -p vectorcraft-scriptographer --example overlay`.

use std::time::{Duration, Instant};

use serde_json::json;
use vectorcraft_engine::Session;
use vectorcraft_scriptographer::overlay::View;
use vectorcraft_scriptographer::{Documents, Engine, Error, Runtime};

/// The handler of one item draws a few handles and an ellipse around it, as Stroke Profile does.
const HANDLES: &str = "const item = project.activeLayer.children[1020]\n\
    item.onDraw = event => {\n\
        const ctx = event.context\n\
        const { x, y } = item.bounds.center\n\
        ctx.strokeStyle = '#09f'\n\
        ctx.lineWidth = 1\n\
        ctx.beginPath()\n\
        ctx.ellipse(x, y, 60, 30, 0.3, 0, 2 * Math.PI)\n\
        ctx.stroke()\n\
        ctx.fillStyle = 'white'\n\
        for (const [dx, dy] of [[-60, 0], [60, 0], [0, -30], [0, 30]]) {\n\
            ctx.fillRect(x + dx - 3, y + dy - 3, 6, 6)\n\
            ctx.strokeRect(x + dx - 3, y + dy - 3, 6, 6)\n\
        }\n\
    }";

/// A mouse move: the item moves a little, and its handles with it.
const MOVE: &str = "project.activeLayer.children[1020].position.x += 1";

fn measure<E: Engine>(name: &str, s: &Session) -> Result<(), Error> {
    let st = s.active().ok_or_else(|| Error::Script("no document".into()))?;
    let mut runtime = Runtime::<E>::with_documents()?;
    let scope = runtime.create_scope(1500.0, 1000.0)?;
    runtime.bind(&scope, st.uid, st.doc.clone(), st.selection.clone())?;
    runtime.execute(&scope, HANDLES)?;
    let project = runtime.active_project().ok_or_else(|| Error::Script("no project".into()))?;
    // A document window of 1500 × 1000 points on a screen of two device pixels per point:
    let view = View { width: 1500.0, height: 1000.0, pixel_ratio: 2.0, matrix: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0] };
    runtime.draw_overlay(&project, view)?;
    let (mut moving, mut drawing) = (Duration::ZERO, Duration::ZERO);
    let mut pixels = 0;
    const COUNT: u32 = 100;
    for _ in 0..COUNT {
        let start = Instant::now();
        runtime.execute(&scope, MOVE)?;
        moving += start.elapsed();
        let start = Instant::now();
        let overlay = runtime.draw_overlay(&project, view)?;
        drawing += start.elapsed();
        pixels = overlay.map_or(0, |o| usize::from(o.width()) * usize::from(o.height()));
    }
    println!("{name}:");
    println!("  move the item, avg:                 {:?}", moving / COUNT);
    println!("  draw the overlay, avg:              {:?}", drawing / COUNT);
    println!("  overlay pixels:                     {pixels}");
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut s = Session::new();
    s.execute("file.new", &json!({"width": 1500, "height": 1000}))?;
    for i in 0..2000 {
        let (x, y) = ((i % 50) * 30, (i / 50) * 30);
        s.execute("shape.rectangle", &json!({"x": x, "y": y, "width": 20, "height": 20}))?;
    }
    #[cfg(all(feature = "v8", not(target_arch = "wasm32")))]
    measure::<vectorcraft_scriptographer::V8>("V8", &s)?;
    #[cfg(feature = "boa")]
    measure::<vectorcraft_scriptographer::Boa>("Boa", &s)?;
    Ok(())
}
