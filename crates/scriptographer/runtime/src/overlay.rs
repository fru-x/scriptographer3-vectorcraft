//! The overlay of the items' draw handlers (`onDraw`, `onDrawSelection`, on items or on their
//! classes), which the app shows over the document: once a script's work is done, Paper.js's
//! hosted `project.draw()` draws them into a canvas of the view's size (core's `src/overlay.js`).
//! The canvas renders only the area they drew, whose pixels the app shows until the next work
//! draws them again, moved with the view as it pans and zooms meanwhile.

use std::sync::Arc;

use vello_cpu::Pixmap;

use crate::{Engine, Error, Runtime, Value, call_bundle, object};

/// The view an overlay is drawn for: its size in points, its device pixels per point, and the
/// transform from the document to it, in points (`[a, b, c, d, tx, ty]`, as Paper.js's `Matrix`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    pub width: f64,
    pub height: f64,
    pub pixel_ratio: f64,
    pub matrix: [f64; 6],
}

/// What the draw handlers drew for `view`: the pixels of the area they drew, premultiplied RGBA,
/// at `origin` in the view, in device pixels.
#[derive(Clone, Debug)]
pub struct Overlay {
    pub view: View,
    pub origin: (u16, u16),
    pixels: Arc<Pixmap>,
}

impl Overlay {
    /// The pixel at `(x, y)` in the view, in device pixels: transparent outside the area drawn.
    pub fn pixel(&self, x: u16, y: u16) -> [u8; 4] {
        let (Some(x), Some(y)) = (x.checked_sub(self.origin.0), y.checked_sub(self.origin.1)) else {
            return [0; 4];
        };
        if x >= self.width() || y >= self.height() {
            return [0; 4];
        }
        let at = (usize::from(y) * usize::from(self.width()) + usize::from(x)) * 4;
        self.rgba()[at..at + 4].try_into().unwrap_or([0; 4])
    }

    pub fn width(&self) -> u16 {
        self.pixels.width()
    }

    pub fn height(&self) -> u16 {
        self.pixels.height()
    }

    pub fn rgba(&self) -> &[u8] {
        self.pixels.data_as_u8_slice()
    }
}

impl<E: Engine> Runtime<E> {
    /// What the draw handlers of `project` draw for `view`; none when nothing there draws, or
    /// they draw nothing.
    pub fn draw_overlay(&mut self, project: &E::Handle, view: View) -> Result<Option<Overlay>, Error> {
        let paper = &self.paper;
        self.engine.with_call(|call| {
            let constructor = object(call, paper, "Matrix")?;
            let matrix = call.construct(&constructor, &view.matrix.map(Value::Number))?;
            let size = [view.width, view.height, view.pixel_ratio].map(Value::Number);
            let drawn = call_bundle(call, "drawOverlay", &[&[Value::Js(project.clone()), matrix][..], &size].concat())?;
            if matches!(drawn, Value::Null | Value::Undefined) {
                return Ok(None);
            }
            // A browser's realm gives `ImageData` of the whole view.
            let (pixels, origin) = match drawn {
                Value::Js(_) => (crate::bitmap::pixels(call, &drawn)?, (0, 0)),
                _ => match crate::canvas::take_drawn(call, &drawn)? {
                    Some(drawn) => (Arc::new(drawn.pixels), drawn.origin),
                    None => return Ok(None),
                },
            };
            Ok(Some(Overlay { view, origin, pixels }))
        })
    }
}
