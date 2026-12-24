//! The document as Paper.js sees it through its host: one record per child of a container
//! (as columns), and each item's own content as Paper.js JSON (`importJson` form).
//!
//! Layers, groups, paths, compound paths, text, symbol instances and images have Paper.js classes.
//! Every other kind of object is a `HostItem`: Paper.js knows its bounds and attributes, never its
//! content. VectorCraft has no per-object matrix, so records leave their matrix out (identity), and
//! boxes are in document coordinates, but for text, symbol instances and images: their transform is
//! their matrix, and their boxes are in their own space.
//! Records come without boxes: Paper.js asks for an item's ([`boxes`]) once it needs them.

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use craft_geom::{Affine, FillRule, PathData, Rect};
use serde_json::{Map, Value, json};
use vectorcraft_color::{BlendMode, Color, Freeform, GradientKind, Paint};
use vectorcraft_doc::pattern::TileType;
use vectorcraft_doc::{
    AnchorRef, Document, ImageObject, LineCap, LineJoin, Node, NodeId, NodeKind, Scaling, Selection, StrokeAlign, SymbolBoxes, TextKind, TextObject,
};

use crate::effects::effect_json;
use crate::text;

/// The Paper.js classes of the records' `types`.
pub const TYPE_NAMES: &[&str] = &["Layer", "Group", "Path", "CompoundPath", "HostItem", "PointText", "AreaText", "PathText", "SymbolItem", "Raster"];

const LAYER: u8 = 0;
const GROUP: u8 = 1;
const PATH: u8 = 2;
const COMPOUND_PATH: u8 = 3;
const HOST_ITEM: u8 = 4;
const POINT_TEXT: u8 = 5;
const AREA_TEXT: u8 = 6;
const PATH_TEXT: u8 = 7;
const SYMBOL_ITEM: u8 = 8;
const RASTER: u8 = 9;

/// Record flags, as Paper.js reads them.
pub mod flags {
    pub const SELECTED: u16 = 1;
    pub const VISIBLE: u16 = 2;
    pub const LOCKED: u16 = 4;
    pub const STROKE_SCALING: u16 = 8;
    /// For `project.invalidate()`: the item's own content changed.
    pub const CONTENT_CHANGED: u16 = 16;
    /// For `project.invalidate()`: the container's child list changed.
    pub const CHILDREN_CHANGED: u16 = 32;
    pub const CLIP_MASK: u16 = 64;
    pub const GUIDE: u16 = 128;
    pub const EMPTY: u16 = 256;
}

/// Records of a container's children, bottom first, as the columns Paper.js reads.
#[derive(Debug, Default, PartialEq)]
pub struct Columns {
    pub keys: Vec<f64>,
    pub types: Vec<u8>,
    pub flags: Vec<u16>,
    /// Names by record index.
    pub names: Vec<(usize, String)>,
    /// Matrices by record index, `[a, b, c, d, tx, ty]`: text's, whose boxes are in its own space.
    pub matrices: Vec<(usize, [f64; 6])>,
    /// For `project.invalidate()`: the keys of the definitions that changed.
    pub definitions: Vec<String>,
    /// For `project.invalidate()`: the layer list changed.
    pub layers: bool,
}

impl Columns {
    /// Is there nothing to invalidate?
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty() && self.definitions.is_empty() && !self.layers
    }

    /// Adds the record of `node`, its symbol instances measured by `symbols`.
    pub fn push(&mut self, node: &Node, selection: &Selection, symbols: &SymbolBoxes) {
        let (kind, mut flags) = match &node.kind {
            NodeKind::Layer { .. } => (LAYER, 0),
            NodeKind::Group { .. } => (GROUP, 0),
            NodeKind::Path { path, clipping, guide, .. } => (
                // A path of several subpaths is a compound path to Paper.js, as its JSON says:
                if path.subpaths.len() > 1 { COMPOUND_PATH } else { PATH },
                if *clipping { flags::CLIP_MASK } else { 0 } | if *guide { flags::GUIDE } else { 0 },
            ),
            NodeKind::Compound { .. } => (COMPOUND_PATH, 0),
            NodeKind::Text(t) => (
                match t.kind {
                    TextKind::Point => POINT_TEXT,
                    TextKind::Area { .. } => AREA_TEXT,
                    TextKind::OnPath { .. } => PATH_TEXT,
                },
                0,
            ),
            NodeKind::SymbolInstance { .. } => (SYMBOL_ITEM, 0),
            NodeKind::Image(_) => (RASTER, 0),
            _ => (HOST_ITEM, 0),
        };
        flags |= flags::STROKE_SCALING;
        if node.visible {
            flags |= flags::VISIBLE;
        }
        if node.locked {
            flags |= flags::LOCKED;
        }
        if selection.objects.contains(&node.id) {
            flags |= flags::SELECTED;
        }
        // Text, symbol instances and images have a matrix in Paper.js, their transform, so their boxes
        // are in their own space:
        let matrix = match &node.kind {
            NodeKind::Text(t) => t.xf,
            NodeKind::SymbolInstance { xf, .. } => *xf,
            NodeKind::Image(image) => raster_matrix(image),
            _ => Affine::IDENTITY,
        };
        if matrix != Affine::IDENTITY {
            self.matrices.push((self.keys.len(), matrix.as_coeffs()));
        }
        // A container is empty without children, as Paper.js's are, which measures nothing:
        let is_empty = match &node.kind {
            NodeKind::Layer { children, .. } | NodeKind::Group { children, .. } | NodeKind::Compound { children, .. } => children.is_empty(),
            _ => boxes(node, symbols).is_none(),
        };
        if is_empty {
            flags |= flags::EMPTY;
        }
        if let Some(name) = &node.name {
            self.names.push((self.keys.len(), name.clone()));
        }
        // Keys are node ids: below 2^53 in every document VectorCraft makes (`MAX_NEXT_ID`).
        self.keys.push(node.id.0 as f64);
        self.types.push(kind);
        self.flags.push(flags);
    }

    /// The records of the children of `parent` (`None`: the layers), or `None` when it holds none.
    pub fn of_children(doc: &Document, parent: Option<NodeId>, selection: &Selection) -> Option<Self> {
        let children = doc.children(parent)?;
        let symbols = doc.symbol_boxes();
        let mut columns = Self::default();
        for child in children {
            columns.push(child, selection, &symbols);
        }
        Some(columns)
    }
}

impl Columns {
    /// The records `project.invalidate()` needs to bring a project that reads `old` (with
    /// `old_selection`) up to `new`: every changed object's fresh record, flagged when its own
    /// content changed or, for layers and groups, its child list. Subtrees whose nodes are shared
    /// between the two documents are skipped, so the cost follows what changed, not the document.
    pub fn of_changes(old: &Document, old_selection: &Selection, new: &Document, new_selection: &Selection) -> Self {
        let mut columns = Self::default();
        // Objects whose selection changed get a fresh record even where their node didn't change.
        let mut reselected: BTreeSet<NodeId> = old_selection.objects.iter().chain(&new_selection.objects).copied().collect();
        reselected.retain(|id| old_selection.objects.contains(id) != new_selection.objects.contains(id));
        let reanchored: BTreeSet<NodeId> = old_selection
            .anchors
            .keys()
            .chain(new_selection.anchors.keys())
            .filter(|id| old_selection.anchors.get(id) != new_selection.anchors.get(id))
            .copied()
            .collect();
        let changed_threads = changed_threads(old, new);
        let symbols = new.symbol_boxes();
        let mut walk = Walk { columns: &mut columns, selection: new_selection, symbols: &symbols };
        walk.children(&old.layers, &new.layers);
        columns.layers = !old.layers.iter().map(|l| l.id).eq(new.layers.iter().map(|l| l.id));
        let mut pushed: HashSet<NodeId> = columns.keys.iter().map(|key| NodeId(*key as u64)).collect();
        // Definitions that changed, and the instances of changed symbols with what holds them,
        // whose boxes change with their art:
        let changed_symbols = new.changed_symbols(old);
        columns.definitions = new
            .changed_patterns(old)
            .iter()
            .map(|name| format!("pattern/{name}"))
            .chain(changed_symbols.iter().map(|name| format!("symbol/{name}")))
            .collect();
        let mut remeasured = BTreeSet::new();
        if !changed_symbols.is_empty() {
            new.walk(|node| {
                if let NodeKind::SymbolInstance { symbol, .. } = &node.kind
                    && changed_symbols.contains(symbol.as_str())
                {
                    remeasured.extend(new.ancestry(node.id).unwrap_or_default());
                }
            });
        }
        for id in remeasured {
            if pushed.insert(id)
                && let Some(node) = new.node(id)
            {
                columns.push(node, new_selection, &symbols);
            }
        }
        // Objects whose selection, selected points or thread changed where their nodes didn't,
        // which the walk skips: the frames of those threads, and objects with new points selected,
        // change content.
        for id in reselected.iter().chain(&reanchored).chain(&changed_threads) {
            if pushed.insert(*id)
                && let Some(node) = new.node(*id)
            {
                columns.push(node, new_selection, &symbols);
                if (reanchored.contains(id) || changed_threads.contains(id))
                    && let Some(last) = columns.flags.last_mut()
                {
                    *last |= flags::CONTENT_CHANGED;
                }
            }
        }
        columns
    }
}

/// The frames of the threads of which a frame changed between `old` and `new`, or that changed
/// themselves: each frame's record holds the whole story, so they all change with it.
fn changed_threads(old: &Document, new: &Document) -> BTreeSet<NodeId> {
    let changed = |id: &NodeId| match (old.node(*id), new.node(*id)) {
        (Some(a), Some(b)) => !std::ptr::eq(a, b),
        (a, b) => a.is_some() != b.is_some(),
    };
    let mut frames = BTreeSet::new();
    for thread in old.text_threads.iter().chain(&new.text_threads) {
        let same = old.text_threads.contains(thread) && new.text_threads.contains(thread);
        if !same || thread.iter().any(changed) {
            frames.extend(thread.iter().copied());
        }
    }
    frames
}

/// [`Columns::of_changes`] in progress.
struct Walk<'a> {
    columns: &'a mut Columns,
    selection: &'a Selection,
    symbols: &'a SymbolBoxes<'a>,
}

impl Walk<'_> {
    fn children(&mut self, old: &[Arc<Node>], new: &[Arc<Node>]) {
        // Children are usually in the same places: look them up by id only where they aren't.
        let by_id: std::collections::HashMap<NodeId, &Arc<Node>> = old.iter().map(|n| (n.id, n)).collect();
        for (i, node) in new.iter().enumerate() {
            let before = old.get(i).filter(|o| o.id == node.id).or_else(|| by_id.get(&node.id).copied());
            if let Some(before) = before {
                self.node(before, node);
            }
        }
    }

    fn node(&mut self, old: &Arc<Node>, new: &Arc<Node>) {
        if Arc::ptr_eq(old, new) {
            return;
        }
        let mut changed = 0;
        match (&old.kind, &new.kind) {
            (NodeKind::Layer { children: a, .. }, NodeKind::Layer { children: b, .. })
            | (NodeKind::Group { children: a, .. }, NodeKind::Group { children: b, .. }) => {
                if !a.iter().map(|c| c.id).eq(b.iter().map(|c| c.id)) {
                    changed |= flags::CHILDREN_CHANGED;
                }
                if item_json(old, self.selection) != item_json(new, self.selection) {
                    changed |= flags::CONTENT_CHANGED;
                }
                self.children(a, b);
            }
            _ => changed |= flags::CONTENT_CHANGED,
        }
        self.columns.push(new, self.selection, self.symbols);
        if let Some(last) = self.columns.flags.last_mut() {
            *last |= changed;
        }
    }
}

/// The bounds of text in its own space, as its matrix places them.
/// The twelve numbers Paper.js measures `node` by: its bounds, stroke bounds and rough bounds,
/// each `x, y, width, height`; `None` when it has no geometry. Text's and symbol instances' are in
/// their own space.
pub fn boxes(node: &Node, symbols: &SymbolBoxes) -> Option<[f64; 12]> {
    let (bounds, stroke, rough) = match &node.kind {
        NodeKind::Text(t) => {
            let bounds = text_bounds(t);
            (bounds, bounds, bounds)
        }
        // Instances are measured with their strokes, as Paper.js's are:
        NodeKind::SymbolInstance { symbol, .. } => {
            let art = symbols.document().symbols.iter().find(|s| s.name == *symbol);
            let bounds = art.and_then(|s| s.art.visual_bounds_with(symbols));
            (bounds, bounds, bounds)
        }
        NodeKind::Image(image) => {
            let (width, height) = (f64::from(image.width), f64::from(image.height));
            let bounds = Some(Rect::new(-width / 2.0, -height / 2.0, width / 2.0, height / 2.0));
            (bounds, bounds, bounds)
        }
        _ => {
            let bounds = node.geometric_bounds_with(symbols);
            let stroke = node.visual_bounds_with(symbols).or(bounds);
            (bounds, stroke, rough_bounds(node, symbols).or(stroke))
        }
    };
    let (bounds, stroke, rough) = (bounds?, stroke.unwrap_or_default(), rough.unwrap_or_default());
    let rect = |r: Rect| [r.x0, r.y0, r.width(), r.height()];
    let [a, b, c] = [rect(bounds), rect(stroke), rect(rough)];
    Some([a[0], a[1], a[2], a[3], b[0], b[1], b[2], b[3], c[0], c[1], c[2], c[3]])
}

/// An image's transform as a Paper.js matrix, which centres a raster on its origin.
fn raster_matrix(image: &ImageObject) -> Affine {
    image.xf * raster_centre(image)
}

/// The `file://` URL of the file at the absolute `path`, as `raster.linked` gives it.
pub(crate) fn file_url(path: &str) -> String {
    let path = path.replace('\\', "/");
    // A Windows path starts with its drive, after a third slash:
    let mut url = String::from(if path.starts_with('/') { "file://" } else { "file:///" });
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~:".contains(&byte) {
            url.push(char::from(byte));
        } else {
            url.push_str(&format!("%{byte:02X}"));
        }
    }
    url
}

/// The absolute path of the file at `url`, a `file://` URL, or `None` for any other URL.
pub(crate) fn file_path(url: &str) -> Option<String> {
    let rest = url.strip_prefix("file://")?;
    // A Windows drive follows a third slash, which isn't part of its path:
    let rest = match rest.as_bytes() {
        [b'/', drive, b':', ..] if drive.is_ascii_alphabetic() => &rest[1..],
        _ => rest,
    };
    let mut bytes = Vec::new();
    let mut iter = rest.bytes();
    while let Some(byte) = iter.next() {
        if byte == b'%' {
            let hex = [iter.next()?, iter.next()?];
            bytes.push(u8::from_str_radix(std::str::from_utf8(&hex).ok()?, 16).ok()?);
        } else {
            bytes.push(byte);
        }
    }
    String::from_utf8(bytes).ok()
}

/// The image's pixel space from its centre, where a raster's matrix starts.
pub(crate) fn raster_centre(image: &ImageObject) -> Affine {
    Affine::translate((f64::from(image.width) / 2.0, f64::from(image.height) / 2.0))
}

fn text_bounds(t: &TextObject) -> Option<Rect> {
    match &t.kind {
        TextKind::Area { frame } => frame.bounds(),
        TextKind::OnPath { path, .. } => path.bounds(),
        TextKind::Point => t.cached_bounds,
    }
}

/// The box Paper.js rejects hit tests with: the control points, grown by as far as strokes reach.
fn rough_bounds(node: &Node, symbols: &SymbolBoxes) -> Option<Rect> {
    let outset = node.appearance.outset();
    let control = match &node.kind {
        NodeKind::Path { path, .. } => path.control_bounds(),
        NodeKind::Compound { children, .. } => children.iter().filter_map(|c| c.path_data()?.control_bounds()).reduce(|a, b| a.union(b)),
        _ => return node.reach_bounds_with(symbols),
    };
    control.map(|r| r.inflate(outset, outset))
}

/// The item's own content as Paper.js JSON: a container's children come from its records instead,
/// and the record owns name, visibility, locking and selection.
pub fn item_json(node: &Node, selection: &Selection) -> Value {
    match &node.kind {
        NodeKind::Layer { .. } => json!(["Layer", attributes(node)]),
        NodeKind::Group { .. } => json!(["Group", attributes(node)]),
        NodeKind::Path { path, .. } => {
            let mut props = attributes(node);
            style(node, &mut props);
            let anchors = selection.anchors.get(&node.id);
            match path.subpaths.as_slice() {
                [subpath] => {
                    props.insert("segments".into(), segments(path, 0, anchors));
                    props.insert("closed".into(), json!(subpath.closed));
                    json!(["Path", props])
                }
                // A path of several subpaths is a compound path to Paper.js.
                _ => {
                    props.insert("children".into(), subpaths(path, anchors));
                    json!(["CompoundPath", props])
                }
            }
        }
        NodeKind::Compound { children, .. } => {
            let mut props = attributes(node);
            style(node, &mut props);
            let paths: Vec<Value> = children
                .iter()
                .filter_map(|c| {
                    let path = c.path_data()?;
                    Some(subpaths(path, selection.anchors.get(&c.id)))
                })
                .flat_map(|v| v.as_array().cloned().unwrap_or_default())
                .collect();
            props.insert("children".into(), Value::Array(paths));
            json!(["CompoundPath", props])
        }
        NodeKind::Text(t) => {
            let mut props = attributes(node);
            // Text keeps its matrix, as Paper.js's does:
            props.insert("applyMatrix".into(), json!(false));
            let (t, first) = text::unfolded(t, &node.appearance);
            text::properties(&t, &first, &mut props);
            json!([text::class(&t), props])
        }
        NodeKind::SymbolInstance { symbol, xf } => {
            let mut props = attributes(node);
            // An instance keeps its matrix, as Paper.js's do:
            props.insert("applyMatrix".into(), json!(false));
            props.insert("matrix".into(), json!(xf.as_coeffs()));
            props.insert("definition".into(), json!([format!("@symbol/{symbol}")]));
            json!(["SymbolItem", props])
        }
        // The pixels come once a script needs them, from `getImage()`:
        NodeKind::Image(image) => {
            let mut props = attributes(node);
            props.insert("applyMatrix".into(), json!(false));
            props.insert("matrix".into(), json!(raster_matrix(image).as_coeffs()));
            props.insert("size".into(), json!(["Size", image.width, image.height]));
            if let Some(link) = &image.link {
                props.insert("linked".into(), json!(file_url(&link.path)));
            }
            json!(["Raster", props])
        }
        _ => json!(["HostItem", attributes(node)]),
    }
}

/// A definition as Paper.js JSON, by its key: `pattern/<name>` is a pattern with its tiling, its
/// art as one group in pattern space, where its tile starts at the origin, as the pattern's paints
/// place it, and `symbol/<name>` a symbol, its art where its instances' matrices place it. A
/// pattern or symbol the document doesn't have is empty, so what uses it keeps it. None for any
/// other key.
pub fn definition_json(doc: &Document, key: &str) -> Option<Value> {
    if let Some(name) = key.strip_prefix("symbol/") {
        let art = doc.symbols.iter().find(|s| s.name == name).and_then(|s| tree_json(&s.art));
        return Some(json!(["SymbolDefinition", art.unwrap_or_else(|| json!(["Group", {}])), { "name": name, "dontCenter": true }]));
    }
    let name = key.strip_prefix("pattern/")?;
    Some(match doc.pattern(name) {
        Some(pattern) => {
            let tile = pattern.tile;
            let to_pattern = Affine::translate(-tile.origin().to_vec2());
            let children: Vec<Value> = pattern
                .art
                .iter()
                .filter_map(|node| {
                    let mut node = (**node).clone();
                    node.transform(to_pattern, Scaling { patterns: true, ..Scaling::default() });
                    tree_json(&node)
                })
                .collect();
            let (pitch, shift) = tiling(pattern.tile_type);
            let mut props = json!({
                "pitch": pitch,
                "shift": shift,
                "rightInFront": pattern.overlap.right_in_front,
                "bottomInFront": pattern.overlap.bottom_in_front,
                "name": name,
            });
            // A tile sized to the art is the size Paper.js gives one without a size:
            if pattern.size_tile_to_art {
                props["spacing"] = json!([pattern.h_spacing, pattern.v_spacing]);
            } else {
                props["size"] = json!([tile.width(), tile.height()]);
            }
            json!(["PatternDefinition", ["Group", { "applyMatrix": true, "children": children }], props])
        }
        None => json!(["PatternDefinition", ["Group", {}]]),
    })
}

/// A tile type as Paper.js arranges tiles: the distance between their columns and rows, and the
/// shift of each row or column, in tiles.
pub(crate) fn tiling(tile_type: TileType) -> ([f64; 2], [f64; 2]) {
    match tile_type {
        TileType::Grid => ([1.0, 1.0], [0.0, 0.0]),
        TileType::BrickByRow { offset } => ([1.0, 1.0], [offset, 0.0]),
        TileType::BrickByColumn { offset } => ([1.0, 1.0], [0.0, offset]),
        TileType::HexByColumn => ([0.75, 1.0], [0.0, 0.5]),
        TileType::HexByRow => ([1.0, 0.75], [0.5, 0.0]),
    }
}

/// The keys of the document's definitions of the Paper.js class `class`, `SymbolDefinition` or
/// `PatternDefinition`, which [`definition_json`] serves.
pub fn definition_keys(doc: &Document, class: &str) -> Vec<String> {
    match class {
        "SymbolDefinition" => doc.symbols.iter().map(|s| format!("symbol/{}", s.name)).collect(),
        "PatternDefinition" => doc.patterns.iter().map(|p| format!("pattern/{}", p.name)).collect(),
        _ => Vec::new(),
    }
}

/// An object and all it holds as Paper.js JSON, for the art of definitions, which has no records.
/// Kinds Paper.js has no class for are left out.
pub(crate) fn tree_json(node: &Node) -> Option<Value> {
    if !matches!(
        node.kind,
        NodeKind::Group { .. } | NodeKind::Path { .. } | NodeKind::Compound { .. } | NodeKind::Text(_) | NodeKind::SymbolInstance { .. }
    ) {
        return None;
    }
    let mut json = item_json(node, &Selection::default());
    if let Some(props) = json.get_mut(1).and_then(Value::as_object_mut) {
        if let NodeKind::Group { children, .. } = &node.kind {
            props.insert("children".into(), children.iter().filter_map(|child| tree_json(child)).collect());
        }
        if let Some(name) = &node.name {
            props.insert("name".into(), json!(name));
        }
        if !node.visible {
            props.insert("visible".into(), json!(false));
        }
        if node.locked {
            props.insert("locked".into(), json!(true));
        }
        // What records flag elsewhere, a group clipping by its first path among them:
        if let NodeKind::Path { clipping, guide, .. } = node.kind {
            if clipping {
                props.insert("clipMask".into(), json!(true));
            }
            if guide {
                props.insert("guide".into(), json!(true));
            }
        }
    }
    Some(json)
}

/// A path as Paper.js `Path` JSON, or `CompoundPath` JSON with several subpaths: a text's path.
pub(crate) fn path_json(path: &PathData) -> Value {
    match path.subpaths.as_slice() {
        [subpath] => json!(["Path", { "applyMatrix": true, "segments": segments(path, 0, None), "closed": subpath.closed }]),
        _ => json!(["CompoundPath", { "applyMatrix": true, "children": subpaths(path, None) }]),
    }
}

/// The attributes every item has in its JSON.
fn attributes(node: &Node) -> Map<String, Value> {
    let mut props = Map::new();
    props.insert("applyMatrix".into(), json!(true));
    if node.opacity < 1.0 {
        props.insert("opacity".into(), json!(node.opacity));
    }
    if node.blend != BlendMode::Normal {
        props.insert("blendMode".into(), json!(blend_mode(node.blend)));
    }
    if let Some(wrap) = &node.extras().wrap {
        props.insert("textWrap".into(), json!({ "offset": wrap.offset, "invert": wrap.invert }));
    }
    if !node.appearance.effects.is_empty() {
        props.insert("effects".into(), node.appearance.effects.iter().map(effect_json).collect());
    }
    // The values scripts keep as JSON; others, as from an SVG's data-* attributes, as strings:
    if let Some(attrs) = &node.extras().attrs
        && !attrs.data.is_empty()
    {
        let data = attrs.data.iter().map(|(key, value)| (key.clone(), serde_json::from_str(value).unwrap_or_else(|_| json!(value))));
        props.insert("data".into(), Value::Object(data.collect()));
    }
    props
}

/// The topmost fill and stroke, as Paper.js's single fill and stroke, and their order.
fn style(node: &Node, props: &mut Map<String, Value>) {
    if let NodeKind::Path { rule: FillRule::EvenOdd, .. } | NodeKind::Compound { rule: FillRule::EvenOdd, .. } = node.kind {
        props.insert("fillRule".into(), json!("evenodd"));
    }
    let appearance = &node.appearance;
    let bounds = || node.geometric_bounds().unwrap_or(Rect::ZERO);
    if let Some(color) = appearance.fill().and_then(|f| layer_color(&f.paint, f.opacity, bounds)) {
        props.insert("fillColor".into(), color);
    }
    if let Some(stroke) = appearance.stroke()
        && let Some(color) = layer_color(&stroke.paint, stroke.opacity, || stroke.paint_bounds(bounds()))
    {
        props.insert("strokeColor".into(), color);
        props.insert("strokeWidth".into(), json!(stroke.width));
        props.insert(
            "strokeCap".into(),
            json!(match stroke.cap {
                LineCap::Butt => "butt",
                LineCap::Round => "round",
                LineCap::Square => "square",
            }),
        );
        props.insert(
            "strokeJoin".into(),
            json!(match stroke.join {
                LineJoin::Miter => "miter",
                LineJoin::Round => "round",
                LineJoin::Bevel => "bevel",
            }),
        );
        props.insert("miterLimit".into(), json!(stroke.miter_limit));
        props.insert(
            "strokeAlignment".into(),
            json!(match stroke.align {
                StrokeAlign::Center => "center",
                StrokeAlign::Inside => "inside",
                StrokeAlign::Outside => "outside",
            }),
        );
        if let Some(dash) = &stroke.dash {
            props.insert("dashArray".into(), json!(dash.pattern));
            props.insert("dashOffset".into(), json!(dash.offset));
            props.insert("dashAlignment".into(), json!(if dash.align_corners { "corners" } else { "exact" }));
        }
        if appearance.is_stroke_first() {
            props.insert("paintOrder".into(), json!("stroke"));
        }
    }
}

/// The styles new art takes in the app, as a Paper.js project has them: `currentStyle`, what new
/// items a script makes get, as in Scriptographer, where they took the document's current style,
/// and `currentTextStyle`, what new text gets instead: a fill of `text_fill` without a stroke, as
/// the Type tool's new type has.
pub fn current_style(fill: &Paint, stroke: &Paint, stroke_width: f64, text_fill: &Paint) -> Value {
    json!({
        "currentStyle": { "fillColor": color(fill), "strokeColor": color(stroke), "strokeWidth": stroke_width },
        "currentTextStyle": { "fillColor": color(text_fill), "strokeColor": null },
    })
}

/// The paint of a fill or stroke layer as a Paper.js colour, its alpha the layer's opacity, as the
/// other hosts have it. A freeform gradient without points has those it gets on `bounds`.
fn layer_color(paint: &Paint, opacity: f32, bounds: impl Fn() -> Rect) -> Option<Value> {
    match paint {
        Paint::Solid { color, .. } => Some(solid(*color, opacity)),
        _ => {
            let mut value = match paint {
                Paint::Gradient(g) if g.gradient.kind == GradientKind::Freeform => freeform(&g.freeform_on(bounds())),
                _ => color(paint)?,
            };
            if opacity < 1.0
                && let Some(list) = value.as_array_mut()
            {
                list.push(json!(opacity));
            }
            Some(value)
        }
    }
}

/// A paint as a Paper.js colour: a solid colour, a linear or radial gradient, or a pattern, its
/// definition by key and its matrix the paint's. A gradient that fits its object does so in
/// Paper.js too. A freeform gradient without points has no Paper.js form.
pub(crate) fn color(paint: &Paint) -> Option<Value> {
    match paint {
        Paint::Solid { color, .. } => Some(solid(*color, 1.0)),
        Paint::Gradient(g) if g.gradient.kind != GradientKind::Freeform => {
            let stops: Vec<Value> = g.gradient.stops.iter().map(|s| json!([solid(s.color, s.opacity), s.offset])).collect();
            let point = |p: craft_geom::Point| json!([p.x, p.y]);
            let gradient = json!(["Gradient", stops, g.gradient.kind == GradientKind::Radial]);
            Some(match g.geom {
                Some(geom) => json!(["gradient", gradient, point(geom.start), point(geom.end), geom.focal.map(point), geom.aspect]),
                // Paper.js's angles are clockwise, and VectorCraft's counterclockwise:
                None => json!(["gradient", gradient, 0.0 - g.angle, null, null, 1]),
            })
        }
        Paint::Gradient(g) => g.freeform.as_ref().filter(|freeform| !freeform.points.is_empty()).map(freeform),
        Paint::Pattern { pattern, xf } => Some(json!(["pattern", [format!("@pattern/{pattern}")], xf.as_coeffs()])),
        _ => None,
    }
}

/// A freeform gradient as a Paper.js colour: `['freeform', [{ point, color, spread }, …], lines]`.
fn freeform(freeform: &Freeform) -> Value {
    let points: Vec<Value> =
        freeform.points.iter().map(|p| json!({ "point": [p.at.x, p.at.y], "color": solid(p.color, p.opacity), "spread": p.spread })).collect();
    json!(["freeform", points, freeform.lines])
}

/// A colour as a Paper.js colour, with `alpha` when it isn't opaque.
pub(crate) fn solid(color: Color, alpha: f32) -> Value {
    let mut value = match color {
        Color::Rgb { r, g, b } => json!([r, g, b]),
        // VectorCraft's grey is ink (0 = white), Paper.js's is lightness (0 = black).
        Color::Gray { k } => json!(["gray", 1.0 - k]),
        // Paper.js has no CMYK or Lab: they show as their display colour.
        _ => {
            let [r, g, b] = color.to_rgb();
            json!([r, g, b])
        }
    };
    if alpha < 1.0
        && let Some(list) = value.as_array_mut()
    {
        list.push(json!(alpha));
    }
    value
}

fn blend_mode(mode: BlendMode) -> &'static str {
    match mode {
        BlendMode::Normal => "normal",
        BlendMode::Darken => "darken",
        BlendMode::Multiply => "multiply",
        BlendMode::ColorBurn => "color-burn",
        BlendMode::Lighten => "lighten",
        BlendMode::Screen => "screen",
        BlendMode::ColorDodge => "color-dodge",
        BlendMode::Overlay => "overlay",
        BlendMode::SoftLight => "soft-light",
        BlendMode::HardLight => "hard-light",
        BlendMode::Difference => "difference",
        BlendMode::Exclusion => "exclusion",
        BlendMode::Hue => "hue",
        BlendMode::Saturation => "saturation",
        BlendMode::Color => "color",
        BlendMode::Luminosity => "luminosity",
    }
}

/// The subpaths of `path` as Paper.js `Path` JSON, for a compound path's children.
fn subpaths(path: &PathData, anchors: Option<&BTreeSet<AnchorRef>>) -> Value {
    let paths: Vec<Value> = (0..path.subpaths.len())
        .map(|i| {
            let closed = path.subpaths.get(i).is_some_and(|s| s.closed);
            json!(["Path", { "applyMatrix": true, "segments": segments(path, i, anchors), "closed": closed }])
        })
        .collect();
    Value::Array(paths)
}

/// Subpath `index` as Paper.js segments, `[point, handleIn, handleOut, selection?]` with handles
/// relative to their point.
fn segments(path: &PathData, index: usize, anchors: Option<&BTreeSet<AnchorRef>>) -> Value {
    let Some(subpath) = path.subpaths.get(index) else {
        return json!([]);
    };
    let segments: Vec<Value> = subpath
        .anchors
        .iter()
        .enumerate()
        .map(|(i, a)| {
            let point = json!([a.p.x, a.p.y]);
            let handle_in = json!([a.h_in.x - a.p.x, a.h_in.y - a.p.y]);
            let handle_out = json!([a.h_out.x - a.p.x, a.h_out.y - a.p.y]);
            // Segment selection: bit 1 is the point.
            if anchors.is_some_and(|set| set.contains(&(index, i))) {
                json!([point, handle_in, handle_out, 1])
            } else {
                json!([point, handle_in, handle_out])
            }
        })
        .collect();
    Value::Array(segments)
}
