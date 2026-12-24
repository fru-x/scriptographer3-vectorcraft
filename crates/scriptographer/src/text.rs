//! Text objects as Paper.js text items, and back: point type is a `PointText`, area type an
//! `AreaText` and type on a path a `PathText`, with its runs and paragraphs in the form of
//! `exportJson()`, and its layout by VectorCraft's text crate in the form of the host's
//! `layOut()`. Paper.js knows only part of VectorCraft's type controls, so reading text back starts
//! from the object it was read from, and only what the script changed is written.
//!
//! The frames of a thread are linked text items, which share one story: each one's JSON names the
//! thread's frames (`linked`), the story comes once for all of them ([`story_view`], the host's
//! `getStory()`), and each one is laid out from where the one before it ends. A story a script
//! changed goes back whole into its first item ([`written`]), and the items it links make the
//! thread, for the document to flow the story across them again.
//!
//! Gradients and patterns are in a text's own space here, and in the document in Paper.js, where
//! they go along with the first item of their story ([`placed`]).

use std::collections::{BTreeMap, HashMap};

use craft_geom::{Affine, PathData, Point, Rect};
use serde_json::{Map, Value as Json, json};
use vectorcraft_color::Paint;
use vectorcraft_doc::{
    Appearance, AppearanceItem, CharPosition, CharStyle, Composer, Document, JustificationOptions, Justify, NodeId, NodeKind, ParaDirection,
    ParaStyle, PathAlign, ScriptMetrics, TabAlign, TabStop, TextKind, TextObject, TextRun, VerticalAlign, text::INLINE_CHAR,
};

use crate::Error;
use crate::host::{color, path_json};
use crate::writeback::{changed_paint, changed_path, is_same_affine, kept_paint, path_data};

/// The frames of the thread `id` is a frame of, in order.
pub fn thread(doc: &Document, id: NodeId) -> Option<&[NodeId]> {
    doc.text_threads.iter().find(|thread| thread.contains(&id)).map(Vec::as_slice)
}

fn text_of(doc: &Document, id: NodeId) -> Option<&TextObject> {
    match doc.node(id).map(|node| &node.kind) {
        Some(NodeKind::Text(t)) => Some(t),
        _ => None,
    }
}

/// `t`, the text object `id`, as scripts see it: a frame of a thread with the thread's whole story,
/// which its frames share.
pub fn story_view(doc: &Document, id: NodeId, t: &TextObject) -> TextObject {
    let mut view = t.clone();
    if let Some(thread) = thread(doc, id) {
        let frames: Vec<&TextObject> = thread.iter().filter_map(|frame| text_of(doc, *frame)).collect();
        view.runs = vectorcraft_text::thread::story(&frames);
        view.set_paragraph_styles(vectorcraft_text::thread::story_paras(&frames, &[]));
    }
    view
}

/// Where the colors of the story of `t`, the text object `id`, are in the document: they go along
/// with the first frame.
pub fn story_placement(doc: &Document, id: NodeId, t: &TextObject) -> Affine {
    thread(doc, id).and_then(|thread| text_of(doc, *thread.first()?)).unwrap_or(t).xf
}

/// The keys of the frames of the thread `id` is a frame of, for its JSON's `linked`.
pub fn linked(doc: &Document, id: NodeId) -> Option<Json> {
    thread(doc, id).map(|thread| json!(thread.iter().map(|frame| frame.0).collect::<Vec<_>>()))
}

/// The index of the stroke a text's `appearance` paints under its characters: the top one below
/// the Characters row.
fn stroke_under(appearance: &Appearance) -> Option<usize> {
    appearance.split_contents().0.iter().rposition(|item| !item.is_fill())
}

/// `t` as Paper.js has it, and which of its runs paint their stroke first (`paintOrder:
/// 'stroke'`): all of them, with the stroke `appearance` paints under the characters, when the
/// characters have none of their own. Paper.js has no form for a stroke under characters that
/// have one, so then it isn't shown.
pub fn unfolded(t: &TextObject, appearance: &Appearance) -> (TextObject, Vec<bool>) {
    let mut t = t.clone();
    let under = stroke_under(appearance).and_then(|i| match appearance.items.get(i) {
        Some(AppearanceItem::Stroke(stroke)) => Some(stroke),
        _ => None,
    });
    let shown = under.filter(|_| !t.runs.iter().any(|run| run.style.has_stroke()));
    if let Some(stroke) = shown {
        for run in &mut t.runs {
            run.style.set_stroke_layer(stroke);
        }
    }
    let first = vec![shown.is_some(); t.runs.len()];
    (t, first)
}

/// The reverse of [`unfolded`]: when all characters paint their stroke `first` and share it, it
/// moves under them, into `appearance`, as one stroke can only go under all of them. Otherwise the
/// stroke a script was shown there goes, and the characters keep theirs, painted last.
pub fn fold(t: &mut TextObject, first: &[bool], shown: bool, appearance: &mut Appearance) {
    // Spaces paint nothing.
    let mut ink = t.runs.iter().zip(first).filter(|(run, _)| !run.text.trim().is_empty());
    let stroke = ink.next().filter(|(run, first)| **first && run.style.has_stroke()).map(|(run, _)| run.style.stroke_layer());
    let under = stroke_under(appearance);
    let Some(stroke) = stroke.filter(|stroke| ink.all(|(run, first)| *first && run.style.stroke_layer() == *stroke)) else {
        if let Some(i) = under.filter(|_| shown) {
            appearance.remove_item(i);
        }
        return;
    };
    let none = CharStyle::default().stroke_layer();
    for run in &mut t.runs {
        run.style.set_stroke_layer(&none);
    }
    match under.and_then(|i| appearance.items.get_mut(i)) {
        // What characters have of a stroke comes from them, the rest stays.
        Some(AppearanceItem::Stroke(s)) => {
            s.paint = stroke.paint;
            s.width = stroke.width;
            s.cap = stroke.cap;
            s.join = stroke.join;
            s.miter_limit = stroke.miter_limit;
            s.dash = stroke.dash;
            s.align = stroke.align;
        }
        _ => {
            let below = appearance.contents_at();
            appearance.items.insert(0, AppearanceItem::Stroke(stroke));
            appearance.set_contents_at(below + 1);
        }
    }
}

/// Where a text item is in its story, as the script left it: on its own, or one of linked items.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Link {
    Alone,
    First,
    Later,
}

/// The text object a script left as `edited` is written back as. `t` is the one in the document
/// (`None` for a new item) and `view` what the script read ([`story_view`]). An item on its own
/// keeps its story. Linked items share theirs: when the script changed it, the first one gets all of
/// it and the others none, for the document to flow it across them again, as after any edit; else
/// each one keeps its share.
pub fn written(t: Option<&TextObject>, view: Option<&TextObject>, mut edited: TextObject, link: Link) -> TextObject {
    if link == Link::Alone {
        return edited;
    }
    if let (Some(t), Some(view)) = (t, view)
        && edited.runs == view.runs
        && edited.paragraph_styles() == view.paragraph_styles()
    {
        edited.runs = t.runs.clone();
        edited.set_paragraph_styles(t.paragraph_styles());
        return edited;
    }
    if link == Link::Later {
        let paragraphs = edited.paragraph_styles();
        let end = vectorcraft_text::edit::runs_len(&edited.runs);
        let style = vectorcraft_text::edit::style_at(&edited.runs, end);
        edited.runs = vec![TextRun { text: String::new(), style, inline: None }];
        // The story's last paragraph style, which the frames before it end with.
        edited.set_paragraph_styles(paragraphs.last().cloned().into_iter().collect());
    }
    edited
}

/// The Paper.js class of `t`.
pub fn class(t: &TextObject) -> &'static str {
    match t.kind {
        TextKind::Point => "PointText",
        TextKind::Area { .. } => "AreaText",
        TextKind::OnPath { .. } => "PathText",
    }
}

/// The properties of `t` as Paper.js's `exportJson()` writes them, for `props`: the matrix, the
/// text path and options of its kind, its runs and its paragraphs.
pub fn properties(t: &TextObject, first: &[bool], props: &mut Map<String, Json>) {
    props.insert("matrix".into(), json!(t.xf.as_coeffs()));
    if t.vertical {
        props.insert("orientation".into(), json!("vertical"));
    }
    match &t.kind {
        TextKind::Point => {}
        TextKind::Area { frame } => {
            props.insert("textPath".into(), path_json(frame));
            let area = &t.area;
            props.insert("columns".into(), json!(area.columns));
            props.insert("rows".into(), json!(area.rows));
            props.insert("gutter".into(), json!(area.gutter));
            props.insert("inset".into(), json!(area.inset));
            props.insert(
                "verticalAlign".into(),
                json!(match area.vertical_align {
                    VerticalAlign::Center => "center",
                    VerticalAlign::Bottom => "bottom",
                    // Paper.js has no vertical justification: its lines sit at the top.
                    _ => "top",
                }),
            );
        }
        TextKind::OnPath { path, .. } => {
            props.insert("textPath".into(), path_json(path));
            let length = path.length();
            if let Some((start, end)) = t.kind.path_span() {
                props.insert("startOffset".into(), json!(start * length));
                props.insert("endOffset".into(), json!(end * length));
            }
            props.insert(
                "alignment".into(),
                json!(match t.path_align {
                    PathAlign::Ascender => "ascender",
                    PathAlign::Descender => "descender",
                    PathAlign::Center => "center",
                    PathAlign::Baseline => "baseline",
                }),
            );
            props.insert("spacing".into(), json!(t.path_spacing));
        }
    }
    story_properties(t, first, t.xf, props);
}

/// The story of `t` as Paper.js's `exportJson()` writes it, for `props`: its runs, whose
/// colors are at `placement` in the document, and its paragraphs.
pub fn story_properties(t: &TextObject, first: &[bool], placement: Affine, props: &mut Map<String, Json>) {
    let runs: Vec<Json> = t
        .runs
        .iter()
        .zip(run_properties(t, first, placement))
        .map(|(run, mut run_props)| {
            run_props.insert("content".into(), json!(run.text));
            Json::Object(run_props)
        })
        .collect();
    props.insert("runs".into(), Json::Array(runs));
    let text = t.plain_text();
    let paragraphs: Vec<Json> = t.paragraph_styles().iter().zip(text.split('\n')).map(|(p, text)| Json::Object(para_properties(p, text))).collect();
    props.insert("paragraphs".into(), Json::Array(paragraphs));
}

/// The character properties of the runs of `t`, each with the auto leading of the paragraph it
/// starts in, and whether it paints its stroke `first`. Their gradients fit the whole text, whose
/// space is at `placement` in the document.
fn run_properties(t: &TextObject, first: &[bool], placement: Affine) -> Vec<Map<String, Json>> {
    let bounds = t.local_bounds();
    t.runs
        .iter()
        .zip(first.iter().chain(std::iter::repeat(&false)))
        .scan(0, |paragraph, (run, first)| {
            let properties = char_properties(&run.style, t.para_at(*paragraph), *first, bounds, placement);
            *paragraph += run.text.matches('\n').count();
            Some(properties)
        })
        .collect()
}

/// A text object from a Paper.js text item's JSON, and which of its runs paint their stroke first,
/// starting from `before`, the object the item was read from, as [`unfolded`] has it: what Paper.js
/// has no form for stays, and only what differs from what `before` reads as is written. The colors
/// are at `placement` in the document, the matrix of the story's first item, or else the item's own.
pub fn text_object(json: &Json, before: Option<(&TextObject, &[bool])>, placement: Option<Affine>) -> Result<(TextObject, Vec<bool>), Error> {
    let props = json.get(1).and_then(Json::as_object).ok_or_else(|| Error::Script("not an item's JSON".into()))?;
    let mut t = before.map_or_else(|| TextObject::point(Point::ZERO, "", CharStyle::default()), |(before, _)| before.clone());
    let mut old = Map::new();
    if let Some((before, first)) = before {
        properties(before, first, &mut old);
    }
    // The settings of area type and type on a path, which Paper.js leaves out where they are its
    // defaults:
    let settings = completed(props, settings_defaults());
    let changed = |key: &str| settings.get(key).filter(|v| Some(*v) != old.get(key));
    // A transform unchanged but for the precision of JSON stays as it was:
    let xf = matrix(props.get("matrix"));
    if before.is_none() || !is_same_affine(&xf, &t.xf) {
        t.xf = xf;
    }
    t.vertical = props.get("orientation").and_then(Json::as_str) == Some("vertical");
    let text_path = |before: Option<&PathData>| props.get("textPath").map(|p| Ok(changed_path(before, path_data(p, before)?))).transpose();
    match json.get(0).and_then(Json::as_str) {
        Some("AreaText") => {
            let before = match &t.kind {
                TextKind::Area { frame } => Some(frame),
                _ => None,
            };
            let frame = text_path(before)?.unwrap_or_default();
            t.kind = TextKind::Area { frame };
            let area = &mut t.area;
            if let Some(n) = changed("columns").and_then(Json::as_u64) {
                area.columns = usize::try_from(n).unwrap_or(1).clamp(1, 100);
            }
            if let Some(n) = changed("rows").and_then(Json::as_u64) {
                area.rows = usize::try_from(n).unwrap_or(1).clamp(1, 100);
            }
            if let Some(gutter) = changed("gutter").and_then(finite) {
                area.gutter = gutter;
            }
            if let Some(inset) = changed("inset").and_then(finite) {
                area.inset = inset;
            }
            if let Some(align) = changed("verticalAlign").and_then(Json::as_str) {
                area.vertical_align = match align {
                    "center" => VerticalAlign::Center,
                    "bottom" => VerticalAlign::Bottom,
                    _ => VerticalAlign::Top,
                };
            }
        }
        Some("PathText") => {
            let before = match &t.kind {
                TextKind::OnPath { path, .. } => Some(path),
                _ => None,
            };
            let path = text_path(before)?.unwrap_or_default();
            // Paper.js measures the offsets along the path, VectorCraft in its fractions:
            let length = path.length();
            let fraction = |offset: f64| if length > 0.0 { offset / length } else { 0.0 };
            let (start, end) = match &t.kind {
                TextKind::OnPath { start, end, .. } => (*start, *end),
                _ => (0.0, None),
            };
            let start = changed("startOffset").and_then(finite).map_or(start, fraction);
            let end = match changed("endOffset") {
                Some(Json::Null) => None,
                Some(offset) => finite(offset).map(fraction).or(end),
                None => end,
            };
            t.kind = TextKind::OnPath { path, start, end };
            if let Some(align) = changed("alignment").and_then(Json::as_str) {
                t.path_align = match align {
                    "ascender" => PathAlign::Ascender,
                    "descender" => PathAlign::Descender,
                    "center" => PathAlign::Center,
                    _ => PathAlign::Baseline,
                };
            }
            if let Some(spacing) = changed("spacing").and_then(finite) {
                t.path_spacing = spacing;
            }
        }
        _ => t.kind = TextKind::Point,
    }
    let first;
    let placement = placement.unwrap_or(xf);
    (t.runs, first) = match before {
        Some((before, first)) => runs(props, &before.runs, &run_properties(before, first, placement), placement),
        None => runs(props, &[], &[], placement),
    };
    let old_paras = before.map(|(before, _)| before.paragraph_styles()).unwrap_or_default();
    let old_text = before.map(|(before, _)| before.plain_text()).unwrap_or_default();
    let paras = paragraphs(props, &old_paras, &old_text.split('\n').collect::<Vec<_>>(), t.paragraph_count());
    t.set_paragraph_styles(paras);
    t.normalize_paras();
    Ok((t, first))
}

/// The runs of a text item's JSON, and which paint their stroke first: those of `runs`, or one of
/// `content` with the item's own character properties. Each starts from the old run that read as
/// it does, or else from the one at its place, and inline objects keep their art in order. The
/// colors are at `placement` in the document.
fn runs(props: &Map<String, Json>, old: &[TextRun], old_props: &[Map<String, Json>], placement: Affine) -> (Vec<TextRun>, Vec<bool>) {
    let items: Vec<&Map<String, Json>> = match props.get("runs").and_then(Json::as_array) {
        Some(runs) => runs.iter().filter_map(Json::as_object).collect(),
        None => vec![props],
    };
    let mut arts = old.iter().filter_map(|run| run.inline.clone());
    let mut runs = Vec::new();
    let mut first = Vec::new();
    // Each found at once, as a text may have a run per character: the first old run that reads as
    // the item does, and the one at the item's place, as the places only grow.
    let mut reading = HashMap::new();
    for (i, props) in old_props.iter().enumerate() {
        reading.entry(Json::Object(props.clone()).to_string()).or_insert(i);
    }
    let (mut place, mut end) = (0, old.first().map_or(0, |run| run.text.len()));
    let mut offset = 0;
    for item in items {
        let content = item.get("content").and_then(Json::as_str).unwrap_or_default();
        let now = completed(item, char_defaults());
        let stroke_first = now.get("paintOrder").and_then(Json::as_str) == Some("stroke");
        while offset >= end && place + 1 < old.len() {
            place += 1;
            end += old[place].text.len();
        }
        let at_place = (offset < end).then_some(place);
        let index = reading.get(&Json::Object(now.clone()).to_string()).copied().or(at_place).unwrap_or(0);
        let mut style = old.get(index).map(|run| run.style.clone()).unwrap_or_default();
        if let Some(was) = old_props.get(index) {
            apply_char(&mut style, &now, was, placement);
        } else {
            apply_char(&mut style, &now, &Map::new(), placement);
        }
        offset += content.len();
        // Each inline object is a run of its own:
        for (i, part) in content.split(INLINE_CHAR).enumerate() {
            if i > 0 {
                match arts.next() {
                    Some(art) => runs.push(TextRun::inline(art, style.clone())),
                    None => runs.push(TextRun::new(INLINE_CHAR.to_string(), style.clone())),
                }
            }
            if !part.is_empty() {
                runs.push(TextRun::new(part, style.clone()));
            }
        }
        first.resize(runs.len(), stroke_first);
    }
    if runs.is_empty() {
        runs.push(TextRun::new("", old.first().map(|run| run.style.clone()).unwrap_or_default()));
        first.push(false);
    }
    (runs, first)
}

/// The paragraph styles of a text item's JSON, `count` of them: those of `paragraphs`, or the
/// item's own paragraph properties for all, each from the old one at its place, which read as its
/// old text gave its direction.
fn paragraphs(props: &Map<String, Json>, old: &[ParaStyle], old_texts: &[&str], count: usize) -> Vec<ParaStyle> {
    let items: Vec<&Map<String, Json>> =
        props.get("paragraphs").and_then(Json::as_array).map_or_else(Vec::new, |list| list.iter().filter_map(Json::as_object).collect());
    (0..count.max(1))
        .map(|i| {
            let item = items.get(i).copied().unwrap_or(props);
            let mut style = old.get(i).or(old.last()).cloned().unwrap_or_default();
            let was = para_properties(&style, old_texts.get(i).or(old_texts.last()).copied().unwrap_or_default());
            apply_para(&mut style, &completed(item, para_defaults()), &was);
            style
        })
        .collect()
}

/// The character properties of `style` as Paper.js has them, its gradients fitted to `bounds`,
/// and its colors at `placement` in the document. Auto leading is the paragraph's.
fn char_properties(style: &CharStyle, paragraph: &ParaStyle, first: bool, bounds: Rect, placement: Affine) -> Map<String, Json> {
    let mut props = Map::new();
    let (weight, slant) = font_face(&style.font_style);
    props.insert("fontFamily".into(), json!(style.font_family));
    props.insert("fontWeight".into(), if weight == 400 { json!("normal") } else { json!(weight) });
    props.insert("fontStyle".into(), json!(slant));
    props.insert("fontSize".into(), json!(style.size));
    props.insert(
        "lineHeight".into(),
        match style.leading {
            Some(leading) => json!(format!("{leading}px")),
            None => {
                let factor = paragraph.justification.auto_leading / 100.0;
                if (factor - 1.2).abs() < 1e-9 { json!("auto") } else { json!(factor) }
            }
        },
    );
    props.insert("letterTracking".into(), json!(style.tracking));
    props.insert("letterKerning".into(), json!(style.kerning));
    let (h, v) = (style.h_scale / 100.0, style.v_scale / 100.0);
    props.insert("letterScaling".into(), if h == v { json!(h) } else { json!([h, v]) });
    props.insert("letterRotation".into(), json!(style.rotation));
    props.insert("baselineShift".into(), json!(style.baseline_shift));
    props.insert(
        "baselinePosition".into(),
        json!(match style.position {
            CharPosition::Normal => "normal",
            CharPosition::Superscript(_) => "superscript",
            CharPosition::Subscript(_) => "subscript",
        }),
    );
    props.insert(
        "letterCase".into(),
        json!(if style.all_caps {
            "uppercase"
        } else if style.small_caps.is_some() {
            "small-caps"
        } else {
            "normal"
        }),
    );
    props.insert("underline".into(), json!(style.underline));
    props.insert("strikethrough".into(), json!(style.strikethrough));
    props.insert("fontFeatures".into(), font_features(&style.features));
    props.insert("fontVariations".into(), if style.font_axes.is_empty() { Json::Null } else { json!(style.font_axes) });
    props.insert("fillColor".into(), color(&placed(&style.fill, bounds, placement)).unwrap_or(Json::Null));
    let stroke_bounds = vectorcraft_doc::appearance::stroke_paint_bounds(bounds, style.stroke_width);
    props.insert("strokeColor".into(), color(&placed(&style.stroke, stroke_bounds, placement)).unwrap_or(Json::Null));
    props.insert("strokeWidth".into(), json!(style.stroke_width));
    props.insert("paintOrder".into(), json!(if first { "stroke" } else { "fill" }));
    props
}

/// `paint`, in a text's own space, as Paper.js has it: in the document, where `placement` puts that
/// space. A gradient that fits the text is placed where it does, as Paper.js would fit it to the
/// text's box in the document, which differs once the text is turned.
fn placed(paint: &Paint, bounds: Rect, placement: Affine) -> Paint {
    let mut paint = paint.clone();
    if let Paint::Gradient(g) = &mut paint {
        g.pin(bounds);
    }
    transformed(paint, placement)
}

fn transformed(mut paint: Paint, by: Affine) -> Paint {
    match &mut paint {
        Paint::Gradient(g) => g.transform(by),
        Paint::Pattern { xf, .. } => *xf = by * *xf,
        _ => {}
    }
    paint
}

/// The character properties of `now` that differ from `was` (what `style` read as) on `style`, the
/// colors of both at `placement` in the document.
fn apply_char(style: &mut CharStyle, now: &Map<String, Json>, was: &Map<String, Json>, placement: Affine) {
    // Without an inverse, the text shows nothing:
    let back = if placement.determinant() == 0.0 { Affine::IDENTITY } else { placement.inverse() };
    let changed = |key: &str| now.get(key).filter(|v| Some(*v) != was.get(key));
    if let Some(family) = changed("fontFamily").and_then(Json::as_str) {
        style.font_family = family.to_owned();
    }
    if changed("fontWeight").is_some() || changed("fontStyle").is_some() {
        let weight = now.get("fontWeight").map_or(400, css_weight);
        let slant = now.get("fontStyle").and_then(Json::as_str).unwrap_or("normal");
        style.font_style = style_name(weight, slant);
    }
    if let Some(size) = changed("fontSize").and_then(finite).filter(|s| *s > 0.0) {
        style.size = size;
    }
    if let Some(line_height) = changed("lineHeight") {
        style.leading = fixed_leading(line_height, style.size);
    }
    if let Some(tracking) = changed("letterTracking").and_then(finite) {
        style.tracking = tracking;
    }
    if let Some(kerning) = changed("letterKerning") {
        style.kerning = finite(kerning);
    }
    if let Some(scaling) = changed("letterScaling") {
        let (h, v) = match scaling {
            Json::Array(list) => (list.first().and_then(finite).unwrap_or(1.0), list.get(1).and_then(finite).unwrap_or(1.0)),
            other => {
                let s = finite(other).unwrap_or(1.0);
                (s, s)
            }
        };
        style.h_scale = h * 100.0;
        style.v_scale = v * 100.0;
    }
    if let Some(rotation) = changed("letterRotation").and_then(finite) {
        style.rotation = rotation;
    }
    if let Some(shift) = changed("baselineShift").and_then(finite) {
        style.baseline_shift = shift;
    }
    if let Some(position) = changed("baselinePosition").and_then(Json::as_str) {
        style.position = match position {
            "superscript" => CharPosition::Superscript(ScriptMetrics::default()),
            "subscript" => CharPosition::Subscript(ScriptMetrics::default()),
            _ => CharPosition::Normal,
        };
    }
    if let Some(case) = changed("letterCase").and_then(Json::as_str) {
        style.all_caps = case == "uppercase";
        style.small_caps = (case == "small-caps").then(|| style.small_caps.unwrap_or(70.0));
    }
    if let Some(underline) = changed("underline").and_then(Json::as_bool) {
        style.underline = underline;
    }
    if let Some(strikethrough) = changed("strikethrough").and_then(Json::as_bool) {
        style.strikethrough = strikethrough;
    }
    if let Some(features) = changed("fontFeatures") {
        style.features = feature_tags(features);
    }
    if let Some(variations) = changed("fontVariations") {
        style.font_axes =
            variations.as_object().map_or_else(BTreeMap::new, |axes| axes.iter().filter_map(|(tag, v)| Some((tag.clone(), finite(v)?))).collect());
    }
    if let Some(fill) = changed_paint(now.get("fillColor"), was.get("fillColor")) {
        style.fill = transformed(kept_paint(fill, Some(&style.fill), was.get("fillColor"), None), back);
    }
    if let Some(stroke) = changed_paint(now.get("strokeColor"), was.get("strokeColor")) {
        style.stroke = transformed(kept_paint(stroke, Some(&style.stroke), was.get("strokeColor"), None), back);
    }
    if let Some(width) = changed("strokeWidth").and_then(finite) {
        style.stroke_width = width.max(0.0);
    }
}

/// The paragraph properties of `style` as Paper.js has them, for the paragraph's `text`, which
/// gives its direction when the style leaves it to the text.
fn para_properties(style: &ParaStyle, text: &str) -> Map<String, Json> {
    let mut props = Map::new();
    let (justification, last) = match style.justify {
        Justify::Auto => ("start", "start"),
        Justify::Left => ("left", "start"),
        Justify::Center => ("center", "start"),
        Justify::Right => ("right", "start"),
        Justify::JustifyLeft => ("justify", "left"),
        Justify::JustifyCenter => ("justify", "center"),
        Justify::JustifyRight => ("justify", "right"),
        Justify::JustifyAll => ("justify", "justify"),
    };
    props.insert("justification".into(), json!(justification));
    props.insert("justificationLast".into(), json!(last));
    let j = &style.justification;
    let range = |[min, desired, max]: [f64; 3]| json!({ "min": min, "desired": desired, "max": max });
    props.insert(
        "justificationRanges".into(),
        json!({ "wordSpacing": range(j.word_spacing), "letterSpacing": range(j.letter_spacing), "glyphScaling": range(j.glyph_scaling) }),
    );
    // VectorCraft's indents are left and right, Paper.js's at the start and end of the lines:
    let rtl = vectorcraft_text::paragraph_is_rtl(text, style.direction);
    let (start, end) = if rtl { (style.right_indent, style.left_indent) } else { (style.left_indent, style.right_indent) };
    props.insert("indentStart".into(), json!(start));
    props.insert("indentEnd".into(), json!(end));
    props.insert("indentFirstLine".into(), json!(style.first_line_indent));
    props.insert("spaceBefore".into(), json!(style.space_before));
    props.insert("spaceAfter".into(), json!(style.space_after));
    let h = &style.hyphenation;
    props.insert(
        "hyphenation".into(),
        if style.hyphenate {
            // Paper.js names the shortest word to hyphenate, VectorCraft the length words exceed:
            json!({ "minWordLength": h.words_longer_than.saturating_add(1), "minBefore": h.after_first, "minAfter": h.before_last,
                "maxLines": h.hyphen_limit, "zone": h.zone, "mixedCase": h.capitalized })
        } else {
            json!("manual")
        },
    );
    props.insert("lineWrap".into(), json!(if style.composer.is_single_line() { "normal" } else { "paragraph" }));
    let tabs: Vec<Json> = style
        .tabs
        .iter()
        .map(|tab| {
            let align = match tab.align {
                TabAlign::Left => "left",
                TabAlign::Center => "center",
                TabAlign::Right => "right",
                TabAlign::Decimal => "decimal",
            };
            json!({ "position": tab.position, "alignment": align, "leader": tab.leader })
        })
        .collect();
    props.insert("tabStops".into(), if tabs.is_empty() { Json::Null } else { Json::Array(tabs) });
    // Paper.js has no direction from the text: a script reads the one it resolves to.
    props.insert("direction".into(), json!(if rtl { "rtl" } else { "ltr" }));
    props
}

/// The paragraph properties of `now` that differ from `was` (what `style` read as) on `style`.
fn apply_para(style: &mut ParaStyle, now: &Map<String, Json>, was: &Map<String, Json>) {
    let changed = |key: &str| now.get(key).filter(|v| Some(*v) != was.get(key));
    // A direction the script leaves as it read it stays the text's:
    if let Some(direction) = changed("direction") {
        style.direction = match direction.as_str() {
            Some("rtl") => Some(ParaDirection::RightToLeft),
            Some("ltr") => Some(ParaDirection::LeftToRight),
            _ => None,
        };
    }
    // The script's starts and ends are those of the direction it sees:
    let rtl = now.get("direction").and_then(Json::as_str) == Some("rtl");
    if changed("justification").is_some() || changed("justificationLast").is_some() {
        let last = now.get("justificationLast").and_then(Json::as_str).unwrap_or("start");
        style.justify = match now.get("justification").and_then(Json::as_str).unwrap_or("start") {
            "start" => Justify::Auto,
            "center" => Justify::Center,
            "right" => Justify::Right,
            // VectorCraft knows 'end' only through the paragraph's direction:
            "end" if rtl => Justify::Left,
            "end" => Justify::Right,
            "justify" => match last {
                "center" => Justify::JustifyCenter,
                "right" | "end" => Justify::JustifyRight,
                "justify" => Justify::JustifyAll,
                _ => Justify::JustifyLeft,
            },
            _ => Justify::Left,
        };
    }
    if let Some(ranges) = changed("justificationRanges") {
        let defaults = JustificationOptions::default();
        let j = &mut style.justification;
        for (key, value, default) in [
            ("wordSpacing", &mut j.word_spacing, defaults.word_spacing),
            ("letterSpacing", &mut j.letter_spacing, defaults.letter_spacing),
            ("glyphScaling", &mut j.glyph_scaling, defaults.glyph_scaling),
        ] {
            // Null is VectorCraft's defaults, and a range a script leaves out keeps its values:
            match ranges.get(key) {
                Some(range) => {
                    for (at, bound) in ["min", "desired", "max"].into_iter().enumerate() {
                        if let (Some(n), Some(v)) = (range.get(bound).and_then(finite), value.get_mut(at)) {
                            *v = n;
                        }
                    }
                }
                None if ranges.is_null() => *value = default,
                None => {}
            }
        }
        j.keep_in_range();
    }
    if let Some(start) = changed("indentStart").and_then(finite) {
        *if rtl { &mut style.right_indent } else { &mut style.left_indent } = start;
    }
    if let Some(end) = changed("indentEnd").and_then(finite) {
        *if rtl { &mut style.left_indent } else { &mut style.right_indent } = end;
    }
    if let Some(indent) = changed("indentFirstLine").and_then(finite) {
        style.first_line_indent = indent;
    }
    if let Some(space) = changed("spaceBefore").and_then(finite) {
        style.space_before = space;
    }
    if let Some(space) = changed("spaceAfter").and_then(finite) {
        style.space_after = space;
    }
    if let Some(hyphenation) = changed("hyphenation") {
        // VectorCraft always breaks at soft hyphens, so 'none' is 'manual':
        style.hyphenate = hyphenation.is_object() || hyphenation == "auto";
        if let Some(options) = hyphenation.as_object() {
            let h = &mut style.hyphenation;
            let count = |key: &str, value: &mut u32| {
                if let Some(n) = options.get(key).and_then(Json::as_u64) {
                    *value = u32::try_from(n).unwrap_or(u32::MAX);
                }
            };
            if let Some(length) = options.get("minWordLength").and_then(Json::as_u64) {
                h.words_longer_than = u32::try_from(length.saturating_sub(1)).unwrap_or(u32::MAX);
            }
            count("minBefore", &mut h.after_first);
            count("minAfter", &mut h.before_last);
            count("maxLines", &mut h.hyphen_limit);
            if let Some(zone) = options.get("zone").and_then(finite) {
                h.zone = zone;
            }
            if let Some(mixed) = options.get("mixedCase").and_then(Json::as_bool) {
                h.capitalized = mixed;
            }
        }
    }
    // 'balance' has no composer of its own, and leaves it as it is:
    if let Some(wrap @ ("normal" | "paragraph")) = changed("lineWrap").and_then(Json::as_str) {
        // The composer keeps its family: the Standard ones don't shape complex scripts.
        let standard = !style.composer.shapes_complex_scripts();
        style.composer = match (wrap == "normal", standard) {
            (true, false) => Composer::SingleLine,
            (false, false) => Composer::EveryLine,
            (true, true) => Composer::StandardSingleLine,
            (false, true) => Composer::StandardEveryLine,
        };
    }
    if let Some(tabs) = changed("tabStops") {
        style.tabs = tabs.as_array().map_or_else(Vec::new, |list| {
            list.iter()
                .filter_map(|tab| {
                    let position = tab.get("position").and_then(finite)?;
                    let align = match tab.get("alignment").and_then(Json::as_str) {
                        Some("center") => TabAlign::Center,
                        Some("right") => TabAlign::Right,
                        Some("decimal") => TabAlign::Decimal,
                        _ => TabAlign::Left,
                    };
                    let leader = tab.get("leader").and_then(Json::as_str).unwrap_or_default().to_owned();
                    Some(TabStop { position, align, leader, align_on: '.' })
                })
                .collect()
        });
    }
}

/// The host's `layOut()` result for `t`, from `start` (a UTF-16 index) in its story: where its
/// visible text ends, and its lines with their pieces, in text space, which is the item's own, as
/// Paper.js's `Project#host` describes them. Positions and indices are those of VectorCraft's
/// layout, so scripts see the lines the document shows.
pub fn layout(t: &TextObject, start: usize) -> Json {
    let story = t.plain_text();
    // A frame of a thread: the story from where the frame before it ends.
    let (t, offset) = if start > 0 {
        let byte = byte_at(&story, start);
        let mut from = t.clone();
        from.runs = vectorcraft_text::edit::slice_runs(&t.runs, byte, story.len());
        let first = story.get(..byte).map_or(0, |before| before.matches('\n').count());
        let count = story.get(byte..).map_or(0, |after| after.matches('\n').count()) + 1;
        from.set_paragraph_styles(t.paragraph_styles().get(first..first + count).map(<[ParaStyle]>::to_vec).unwrap_or_default());
        (std::borrow::Cow::Owned(from), utf16(&story, byte))
    } else {
        (std::borrow::Cow::Borrowed(t), 0)
    };
    let t = t.as_ref();
    let layout = vectorcraft_text::layout(vectorcraft_text::FontDb::global(), t);
    let text = t.plain_text();
    let index = |byte: usize| offset + utf16(&text, byte);
    let styles: Vec<&CharStyle> = t.runs.iter().map(|run| &run.style).collect();
    let leading = |run: usize| styles.get(run).map_or(0.0, |s| s.leading.unwrap_or(s.size * t.para.justification.auto_leading / 100.0));
    let lines: Vec<Json> = layout
        .lines
        .iter()
        .map(|line| {
            let glyphs = layout.glyphs.get(line.glyph_start..line.glyph_end).unwrap_or_default();
            // Type on a path is one line with its glyphs turned along it, placed where they are:
            let baseline = if layout.on_path { 0.0 } else { line.baseline };
            let mut pieces: Vec<Json> = Vec::new();
            let mut group: Vec<&vectorcraft_text::PositionedGlyph> = Vec::new();
            let flush = |group: &mut Vec<&vectorcraft_text::PositionedGlyph>, pieces: &mut Vec<Json>| {
                let (Some(first), Some(last)) = (group.first(), group.last()) else {
                    return;
                };
                let size = styles.get(first.run).map_or(0.0, |s| s.size);
                let mut piece = json!({
                    "start": index(first.byte), "end": index(last.byte + last.len),
                    "x": first.origin.x, "y": first.origin.y - baseline, "dx": 0,
                    "width": group.iter().map(|g| g.advance).sum::<f64>(),
                    "rotation": first.angle.to_degrees(), "size": size,
                    "ascent": line.ascent, "descent": line.descent, "lineHeight": leading(first.run),
                });
                // A hyphen added where a line breaks has no text of its own:
                if first.len == 0 {
                    piece["content"] = json!("-");
                }
                pieces.push(piece);
                group.clear();
            };
            for glyph in glyphs {
                let joins = group.last().is_some_and(|last| {
                    !layout.on_path && last.run == glyph.run && last.len > 0 && glyph.len > 0 && last.byte + last.len == glyph.byte
                });
                if !joins {
                    flush(&mut group, &mut pieces);
                }
                group.push(glyph);
            }
            flush(&mut group, &mut pieces);
            let line_height = glyphs.iter().map(|g| leading(g.run)).fold(0.0, f64::max);
            json!({
                "start": index(line.start), "end": index(line.end),
                "x": line.x0, "y": baseline, "width": line.x1 - line.x0,
                "lineHeight": line_height, "ascent": line.ascent, "descent": line.descent,
                "pieces": pieces,
            })
        })
        .collect();
    // Where the next frame of a thread starts, as the document splits stories.
    let end = index(vectorcraft_text::thread::fitted(&layout, &text));
    json!({ "end": end, "lines": lines })
}

/// The byte of `text` at UTF-16 index `index`, as Paper.js counts, or its end for an index past it.
fn byte_at(text: &str, index: usize) -> usize {
    let mut units = 0;
    for (byte, c) in text.char_indices() {
        if units >= index {
            return byte;
        }
        units += c.len_utf16();
    }
    text.len()
}

/// The UTF-16 index of byte `byte` of `text`, as Paper.js counts.
fn utf16(text: &str, byte: usize) -> usize {
    let mut byte = byte.min(text.len());
    while !text.is_char_boundary(byte) {
        byte -= 1;
    }
    text.get(..byte).map_or(0, |s| s.encode_utf16().count())
}

/// A Paper.js matrix, `[a, b, c, d, tx, ty]`, or the identity.
fn matrix(json: Option<&Json>) -> Affine {
    let values: Vec<f64> = json.and_then(Json::as_array).map_or_else(Vec::new, |list| list.iter().filter_map(finite).collect());
    match values.as_slice() {
        [a, b, c, d, e, f] => Affine::new([*a, *b, *c, *d, *e, *f]),
        _ => Affine::IDENTITY,
    }
}

/// VectorCraft's OpenType feature tags (`"dlig"`, `"-liga"`, `"salt=2"`) as Paper.js's
/// `fontFeatures`: `{ dlig: true, liga: false, salt: 2 }`, or null for none.
fn font_features(tags: &[String]) -> Json {
    if tags.is_empty() {
        return Json::Null;
    }
    let features = tags.iter().map(|tag| match tag.strip_prefix('-') {
        Some(off) => (off.to_owned(), json!(false)),
        None => match tag.split_once('=') {
            Some((tag, value)) => (tag.to_owned(), value.parse::<u64>().map_or(json!(true), |n| json!(n))),
            None => (tag.clone(), json!(true)),
        },
    });
    Json::Object(features.collect())
}

/// Paper.js's `fontFeatures` as VectorCraft's tags: `true` turns a feature on, `false` or 0 off,
/// and another number chooses that alternate.
fn feature_tags(features: &Json) -> Vec<String> {
    let Some(features) = features.as_object() else {
        return Vec::new();
    };
    features
        .iter()
        .filter_map(|(tag, value)| match value {
            Json::Bool(true) => Some(tag.clone()),
            Json::Bool(false) => Some(format!("-{tag}")),
            Json::Number(n) => match n.as_u64()? {
                0 => Some(format!("-{tag}")),
                1 => Some(tag.clone()),
                n => Some(format!("{tag}={n}")),
            },
            _ => None,
        })
        .collect()
}

fn finite(json: &Json) -> Option<f64> {
    json.as_f64().filter(|n| n.is_finite())
}

/// `props` with Paper.js's defaults for the keys of `defaults` it leaves out, as its JSON omits
/// them.
fn completed(props: &Map<String, Json>, defaults: Json) -> Map<String, Json> {
    let Json::Object(defaults) = defaults else {
        return Map::new();
    };
    defaults.into_iter().map(|(key, default)| (key.clone(), props.get(&key).cloned().unwrap_or(default))).collect()
}

/// Paper.js's defaults for the settings of area and path text.
fn settings_defaults() -> Json {
    json!({
        "columns": 1, "rows": 1, "gutter": 18, "inset": 0, "verticalAlign": "top",
        "startOffset": 0, "endOffset": null, "alignment": "baseline", "spacing": 0,
    })
}

/// Paper.js's defaults for the character properties of text.
fn char_defaults() -> Json {
    json!({
        "fontFamily": "sans-serif", "fontWeight": "normal", "fontStyle": "normal", "fontSize": 12, "lineHeight": "auto",
        "letterTracking": 0, "letterKerning": null, "letterScaling": 1, "letterRotation": 0, "baselineShift": 0,
        "baselinePosition": "normal", "letterCase": "normal", "underline": false, "strikethrough": false, "fontFeatures": null,
        "fontVariations": null, "fillColor": [0, 0, 0], "strokeColor": null, "strokeWidth": 1, "paintOrder": "fill",
    })
}

/// Paper.js's defaults for the paragraph properties of text.
fn para_defaults() -> Json {
    json!({
        "justification": "start", "justificationLast": "start", "justificationRanges": null, "indentStart": 0, "indentEnd": 0,
        "indentFirstLine": 0, "spaceBefore": 0, "spaceAfter": 0, "hyphenation": "manual", "lineWrap": "normal", "tabStops": null,
        "direction": "ltr",
    })
}

/// The CSS weight and style of a font's style name, e.g. "Bold Italic" is 700 and italic.
fn font_face(name: &str) -> (u16, &'static str) {
    let name = name.to_ascii_lowercase().replace(['-', '_', ' '], "");
    let weight = WEIGHTS.iter().find(|(word, _)| name.contains(word)).map_or(400, |(_, weight)| *weight);
    let slant = if name.contains("italic") {
        "italic"
    } else if name.contains("oblique") {
        "oblique"
    } else {
        "normal"
    };
    (weight, slant)
}

/// Style-name words and their CSS weights, those that contain others first.
const WEIGHTS: [(&str, u16); 12] = [
    ("extralight", 200),
    ("ultralight", 200),
    ("semibold", 600),
    ("demibold", 600),
    ("extrabold", 800),
    ("ultrabold", 800),
    ("thin", 100),
    ("light", 300),
    ("medium", 500),
    ("bold", 700),
    ("black", 900),
    ("heavy", 900),
];

/// A CSS font weight: a number, or 'normal', 'bold' and the like.
fn css_weight(json: &Json) -> u16 {
    match json {
        Json::Number(n) => n.as_f64().map_or(400, |w| w.clamp(1.0, 1000.0) as u16),
        Json::String(s) => match s.as_str() {
            "bold" | "bolder" => 700,
            "lighter" => 300,
            other => other.parse().unwrap_or(400),
        },
        _ => 400,
    }
}

/// A style name for a CSS weight and style, as fonts name their faces: "Bold Italic", "Italic",
/// "Regular".
fn style_name(weight: u16, slant: &str) -> String {
    let weight = match weight {
        0..=150 => "Thin",
        151..=250 => "ExtraLight",
        251..=350 => "Light",
        351..=450 => "",
        451..=550 => "Medium",
        551..=650 => "SemiBold",
        651..=750 => "Bold",
        751..=850 => "ExtraBold",
        _ => "Black",
    };
    let slant = match slant {
        "italic" => "Italic",
        "oblique" => "Oblique",
        _ => "",
    };
    match (weight, slant) {
        ("", "") => "Regular".to_owned(),
        (w, "") => w.to_owned(),
        ("", s) => s.to_owned(),
        (w, s) => format!("{w} {s}"),
    }
}

/// A Paper.js line height as a fixed leading in points, or `None` for automatic leading: a length
/// with units, as Paper.js reads them ('px' is a point here), is fixed, a factor of the size
/// automatic.
fn fixed_leading(json: &Json, size: f64) -> Option<f64> {
    let text = json.as_str()?.trim();
    let number = |suffix: &str| text.strip_suffix(suffix)?.trim().parse::<f64>().ok().filter(|n| n.is_finite() && *n >= 0.0);
    number("px").or_else(|| number("pt").map(|pt| pt * 4.0 / 3.0)).or_else(|| number("em").map(|em| em * size))
}
