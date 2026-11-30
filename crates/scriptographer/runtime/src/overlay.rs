//! The overlay of the items' draw handlers (`onDraw`, `onDrawSelection`, on items or on their
//! classes), which the app shows over the document: once a script's work is done, Paper.js's
//! hosted `project.draw()` draws them into a canvas of the view's size (core's `src/overlay.js`).
//! The canvas renders only the area they drew ([`Runtime::draw_overlay`]), whose pixels the app
//! shows until the next work draws them again, moved with the view as it pans and zooms
//! meanwhile; or it gives what they drew as commands, for a host that draws vectors itself
//! ([`Runtime::record_overlay`]).

use std::sync::Arc;

use vello_cpu::Pixmap;
pub use vello_cpu::kurbo::{self, Affine, BezPath, Cap, Join, Point, Rect};

use crate::{Call, Engine, Error, Runtime, Value, call_bundle, object};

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

/// What the draw handlers drew for `view`, as commands to draw in order, in the view's points.
#[derive(Clone, Debug)]
pub struct Recording {
    pub view: View,
    pub commands: Vec<Command>,
}

/// A drawing command of a [`Recording`]. Paths have moves, lines, cubic curves and closes only.
#[derive(Clone, Debug)]
pub enum Command {
    Fill {
        path: BezPath,
        paint: Paint,
        even_odd: bool,
    },
    /// The dashes in points, as the width.
    Stroke {
        path: BezPath,
        paint: Paint,
        width: f64,
        cap: Cap,
        join: Join,
        miter_limit: f64,
        dash: Vec<f64>,
        dash_offset: f64,
    },
    /// Pixels for what vectors can't draw (patterns, images, shadows, filters, conic gradients and
    /// those that blend their colours in Oklab), at the view's pixel ratio, in `rect`. When a
    /// handler composites other than over what's there, all of the overlay is one.
    Image {
        rect: Rect,
        image: Image,
    },
    /// What's drawn until the matching [`Command::PopClip`] shows only inside `path` too.
    PushClip {
        path: BezPath,
        even_odd: bool,
    },
    PopClip,
}

/// What a fill or stroke paints with. Colours are straight RGBA, from 0 to 1, with the context's
/// `globalAlpha` in.
#[derive(Clone, Debug)]
pub enum Paint {
    Solid([f32; 4]),
    /// A gradient as the canvas defines it, in its own space, which `transform` takes to the view's
    /// points; padded with its end colours beyond its stops. With the drawing rendered, for a host
    /// that can't draw it.
    Gradient {
        kind: Gradient,
        stops: Vec<Stop>,
        transform: Affine,
        fallback: Box<Fallback>,
    },
}

/// A gradient's geometry: `createLinearGradient()`'s line, or `createRadialGradient()`'s circles.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Gradient {
    Linear { start: Point, end: Point },
    Radial { start_center: Point, start_radius: f64, end_center: Point, end_radius: f64 },
}

/// A gradient's colour stop: its offset, from 0 to 1, and its colour.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stop {
    pub offset: f32,
    pub color: [f32; 4],
}

/// The pixels a drawing covers, at the view's pixel ratio, in `rect`.
#[derive(Clone, Debug)]
pub struct Fallback {
    pub rect: Rect,
    pub image: Image,
}

/// The pixels of a [`Command::Image`].
#[derive(Clone, Debug)]
pub struct Image(Arc<Pixmap>);

impl Image {
    pub(crate) fn new(pixels: Arc<Pixmap>) -> Self {
        Self(pixels)
    }

    pub fn width(&self) -> u16 {
        self.0.width()
    }

    pub fn height(&self) -> u16 {
        self.0.height()
    }

    /// Premultiplied RGBA.
    pub fn rgba(&self) -> &[u8] {
        self.0.data_as_u8_slice()
    }

    /// Straight RGBA, as PNG has it.
    pub fn straight_rgba(&self) -> Vec<u8> {
        self.0.as_ref().clone().take_unpremultiplied().iter().flat_map(|p| [p.r, p.g, p.b, p.a]).collect()
    }
}

impl<E: Engine> Runtime<E> {
    /// What the draw handlers of `project` draw for `view`; none when nothing there draws, or
    /// they draw nothing.
    pub fn draw_overlay(&mut self, project: &E::Handle, view: View) -> Result<Option<Overlay>, Error> {
        self.with_drawn(project, view, |call, drawn| {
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

    /// What the draw handlers of `project` draw for `view`, as commands; none when nothing there
    /// draws, or they draw nothing.
    pub fn record_overlay(&mut self, project: &E::Handle, view: View) -> Result<Option<Recording>, Error> {
        self.with_drawn(project, view, |call, drawn| {
            let commands = match drawn {
                Value::Js(_) => {
                    let rect = Rect::new(0.0, 0.0, view.width, view.height);
                    vec![Command::Image { rect, image: Image::new(crate::bitmap::pixels(call, &drawn)?) }]
                }
                _ => match crate::canvas::take_recording(call, &drawn, 1.0 / view.pixel_ratio)? {
                    Some(commands) => commands,
                    None => return Ok(None),
                },
            };
            Ok(Some(Recording { view, commands }))
        })
    }

    /// `f` with what the draw handlers of `project` drew for `view` (core's `drawOverlay()`): the
    /// slot of its canvas, or `ImageData` in a browser's realm. None when nothing there draws.
    fn with_drawn<R>(
        &mut self,
        project: &E::Handle,
        view: View,
        f: impl FnOnce(&mut dyn Call<E::Handle>, Value<E::Handle>) -> Result<Option<R>, Error>,
    ) -> Result<Option<R>, Error> {
        let paper = &self.paper;
        self.engine.with_call(|call| {
            let constructor = object(call, paper, "Matrix")?;
            let matrix = call.construct(&constructor, &view.matrix.map(Value::Number))?;
            let size = [view.width, view.height, view.pixel_ratio].map(Value::Number);
            let drawn = call_bundle(call, "drawOverlay", &[&[Value::Js(project.clone()), matrix][..], &size].concat())?;
            if matches!(drawn, Value::Null | Value::Undefined) {
                return Ok(None);
            }
            f(call, drawn)
        })
    }
}
