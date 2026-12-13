//! A Scriptographer script's dialogs on the window's dialog host, while the script waits for the
//! answer ([`crate::scripts`]): `Dialog.alert`, `confirm` and `prompt` ([`ScriptDialog`]), and the
//! components palettes share with it ([`components`]). Its title, message, labels and options are
//! the script's, shown as they are.
//!
//! Fields of a script's dialog: `script` (the script's id), `question` (as the script asked it:
//! `type`, `title`, `message`, `components`) and `values` (a prompt's values by name, as the user
//! edits them; `ui.dialog.set {field: "values", value: {…}}` sets some of them).
//!
//! On the web, a script's file dialog is first one of the app's ([`FileQuestion`]): browsers show
//! their file pickers only in a click, which its Choose… is. On desktop it is, once the user
//! cancelled the script's last one: its Stop stops a script that keeps asking.
//!
//! A script that hasn't finished its work for a while is asked about, as browsers ask about a page
//! that hangs ([`NotResponding`]): Wait asks again later, Stop stops it.

use craft::behavior::{EditEvent, Mixed};
use craft::color_ui::ui::{ColorPopover, PickedColor};
use craft::theme::Srgba;
use craft::ui::buttons::Button;
use craft::ui::choice::Checkbox;
use craft::ui::contract::{Bind, Entry, Props as _, Show as _, ShowContainer as _, clicked};
use craft::ui::dialog::{Dialog, DialogId, DialogResult, DialogStack, StackDialog, dialog_id};
use craft::ui::display::{Divider, Text};
use craft::ui::form::{Field, SliderField, SliderFieldLayout};
use craft::ui::layout_components::{Row, Stack};
use craft::ui::pickers::Select;
use craft::ui::runtime::env::{LengthUnits, UnitKind};
use craft::ui::sections::{DialogRole, FooterButton, Section};
use craft::ui::text::{NumberField, TextField};
use egui::Ui;
use serde_json::{Map, Value, json};
use vectorcraft_scriptographer::{Modifiers, MouseEvent};

use crate::VectorcraftApp;

/// The key of a script's dialog.
pub const KIND: &str = "scriptographerDialog";
/// The key of the app's dialog before a script's file picker.
pub const FILE_KIND: &str = "scriptographerFileDialog";
/// The key of the question whether to wait for a script that hangs.
pub const NOT_RESPONDING: &str = "scriptographerNotResponding";

/// The dialog a script waits on: `alert`, `confirm` or `prompt`.
pub(crate) struct ScriptDialog {
    script: u64,
    question: Value,
    values: Map<String, Value>,
}

impl StackDialog for ScriptDialog {
    type Result = (u64, Value);

    fn id(&self) -> DialogId {
        dialog_id(KIND)
    }

    fn key(&self) -> Option<&str> {
        Some(KIND)
    }

    fn show(&mut self, ui: &mut Ui, _: &DialogStack) -> Option<DialogResult<(u64, Value)>> {
        let ScriptDialog { question, values, .. } = self;
        let title = question["title"].as_str().unwrap_or_default().to_owned();
        let ok = FooterButton::new(tl!("OK"), DialogRole::Accept);
        let buttons = match question["type"].as_str() {
            Some("alert") => vec![ok],
            _ => vec![FooterButton::new(tl!("Cancel"), DialogRole::Cancel), ok],
        };
        let shown = Dialog::new(title).buttons(buttons).show(ui, |ui, _| {
            Stack::new().show(ui, |ui, _| {
                if let Some(message) = question["message"].as_str() {
                    Text::new(message.to_owned()).show(ui);
                }
                let components = question["components"].as_array().map(Vec::as_slice).unwrap_or_default();
                components_shown(ui, components, values, &[])
            })
        });
        // The body can run twice in a pass (measure, then paint): the last run's edits count.
        for edit in shown.inner.and_then(|s| s.inner).unwrap_or_default() {
            match edit {
                Edit::Value(name, value, _) => {
                    if let Some(components) = self.question["components"].as_array_mut() {
                        set_shown(components, &name, "mixed", json!(false));
                    }
                    self.values.insert(name, value);
                }
                Edit::Collapse(name, collapsed) => {
                    if let Some(components) = self.question["components"].as_array_mut() {
                        set_shown(components, &name, "collapsed", json!(collapsed));
                    }
                }
                _ => {}
            }
        }
        let answer = match self.question["type"].as_str() {
            Some("prompt") => Value::Object(self.values.clone()),
            _ => json!(true),
        };
        shown.output.result(|| (self.script, answer))
    }

    fn confirm(&mut self, _: &egui::Context) -> Option<(u64, Value)> {
        Some((self.script, if self.question["type"] == "prompt" { Value::Object(self.values.clone()) } else { json!(true) }))
    }

    fn json_fields(&self) -> Option<Value> {
        Some(json!({ "script": self.script, "question": self.question, "values": self.values }))
    }

    fn set_json_field(&mut self, _: &egui::Context, field: &str, value: Value) -> Result<(), String> {
        match (field, value) {
            ("values", Value::Object(values)) => {
                self.values.extend(values);
                Ok(())
            }
            ("values", _) => Err("values must be an object".into()),
            (field, _) => Err(format!("no field {field}")),
        }
    }
}

/// What the user chose in the app's dialog before a script's file picker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileAnswer {
    Choose,
    Stop,
}

/// The app's dialog before a script's file picker: Choose… shows the picker, Stop stops the script.
/// Automation chooses Stop by setting `stop` before OK.
pub(crate) struct FileQuestion {
    script: u64,
    name: String,
    question: Value,
    stop: bool,
}

impl StackDialog for FileQuestion {
    type Result = (u64, Value, FileAnswer);

    fn id(&self) -> DialogId {
        dialog_id(FILE_KIND)
    }

    fn key(&self) -> Option<&str> {
        Some(FILE_KIND)
    }

    fn show(&mut self, ui: &mut Ui, _: &DialogStack) -> Option<DialogResult<Self::Result>> {
        let message = match self.question["type"].as_str() {
            Some("saveFile") => tl!("The script asks where to save a file."),
            Some("chooseDirectory") => tl!("The script asks for a folder."),
            _ => tl!("The script asks for a file to open."),
        };
        let buttons = [
            FooterButton::new(tl!("Stop"), DialogRole::Destructive),
            FooterButton::new(tl!("Cancel"), DialogRole::Cancel),
            FooterButton::new(tl!("Choose…"), DialogRole::Accept),
        ];
        let shown = Dialog::new(self.name.clone()).buttons(buttons).show(ui, |ui, _| Text::new(message).show(ui));
        if shown.output.picked == Some(0) {
            return Some(DialogResult::Ok((self.script, self.question.clone(), FileAnswer::Stop)));
        }
        shown.output.result(|| (self.script, self.question.clone(), FileAnswer::Choose))
    }

    fn confirm(&mut self, _: &egui::Context) -> Option<Self::Result> {
        Some((self.script, self.question.clone(), if self.stop { FileAnswer::Stop } else { FileAnswer::Choose }))
    }

    fn json_fields(&self) -> Option<Value> {
        Some(json!({ "script": self.script, "name": self.name, "question": self.question, "stop": self.stop }))
    }

    fn set_json_field(&mut self, _: &egui::Context, field: &str, value: Value) -> Result<(), String> {
        match (field, value) {
            ("stop", Value::Bool(stop)) => {
                self.stop = stop;
                Ok(())
            }
            ("stop", _) => Err("stop must be true or false".into()),
            (field, _) => Err(format!("no field {field}")),
        }
    }
}

/// The question whether to wait for a script that hasn't finished its work, or stop it.
pub(crate) struct NotResponding {
    script: u64,
    name: String,
}

impl StackDialog for NotResponding {
    type Result = u64;

    fn id(&self) -> DialogId {
        dialog_id(NOT_RESPONDING)
    }

    fn key(&self) -> Option<&str> {
        Some(NOT_RESPONDING)
    }

    fn show(&mut self, ui: &mut Ui, _: &DialogStack) -> Option<DialogResult<u64>> {
        let title = crate::i18n::fmt(tl!("“{name}” isn't responding"), &[("name", &self.name)]);
        let buttons = [FooterButton::new(tl!("Wait"), DialogRole::Cancel), FooterButton::new(tl!("Stop"), DialogRole::Accept)];
        let shown = Dialog::new(title)
            .buttons(buttons)
            .show(ui, |ui, _| Text::new(tl!("The script hasn't finished its work. You can wait for it, or stop it.")).show(ui));
        shown.output.result(|| self.script)
    }

    fn confirm(&mut self, _: &egui::Context) -> Option<u64> {
        Some(self.script)
    }

    fn json_fields(&self) -> Option<Value> {
        Some(json!({ "script": self.script, "name": self.name }))
    }
}

/// Opens the dialog for `question`, which the script with id `script` waits on.
pub(crate) fn open(app: &mut VectorcraftApp, script: u64, question: &Value) {
    let values = values_of(question["components"].as_array().map(Vec::as_slice).unwrap_or_default());
    if let Some(host) = app.dialogs() {
        host.with(|h| h.open(ScriptDialog { script, question: question.clone(), values }));
    }
}

/// Opens the app's dialog before the file picker, for `question`, which the script with id
/// `script`, `name`, waits on.
pub(crate) fn open_file(app: &mut VectorcraftApp, script: u64, name: &str, question: &Value) {
    if let Some(host) = app.dialogs() {
        host.with(|h| h.open(FileQuestion { script, name: name.to_owned(), question: question.clone(), stop: false }));
    }
}

/// Asks whether to wait for the script with id `script`, `name`, or stop it.
pub(crate) fn open_not_responding(app: &mut VectorcraftApp, script: u64, name: &str) {
    if let Some(host) = app.dialogs() {
        host.with(|h| h.open(NotResponding { script, name: name.to_owned() }));
    }
}

/// The id of the script whose dialog or file question is open, if one is.
pub(crate) fn open_script(app: &VectorcraftApp) -> Option<u64> {
    app.dialogs()?.with(|h| h.get::<ScriptDialog>().map(|d| d.script).or_else(|| h.get::<FileQuestion>().map(|d| d.script)))
}

/// The id of the script the open not-responding question is about, if one is open.
pub(crate) fn open_not_responding_script(app: &VectorcraftApp) -> Option<u64> {
    app.dialogs()?.with(|h| h.get::<NotResponding>().map(|d| d.script))
}

/// Closes the dialogs scripts wait on: a stop closes what its scripts asked.
pub(crate) fn close_all(app: &mut VectorcraftApp) {
    let (Some(host), Some(ctx)) = (app.dialogs(), app.ui_ctx.clone()) else { return };
    host.with(|h| {
        h.cancel::<ScriptDialog>(&ctx);
        h.cancel::<FileQuestion>(&ctx);
        let _ = (h.take::<ScriptDialog>(), h.take::<FileQuestion>());
    });
}

/// Closes the not-responding question: its script finished, or stopped.
pub(crate) fn close_not_responding(app: &mut VectorcraftApp) {
    let (Some(host), Some(ctx)) = (app.dialogs(), app.ui_ctx.clone()) else { return };
    host.with(|h| {
        h.cancel::<NotResponding>(&ctx);
        let _ = h.take::<NotResponding>();
    });
}

/// What the user answered in the dialogs since the last frame: a script's dialog answered OK, the
/// file question answered with Choose… or Stop, and Stop in the not-responding question. A dialog
/// closed any other way is answered as cancelled by [`crate::scripts`], which sees it gone.
pub(crate) fn take_answers(app: &mut VectorcraftApp) -> Answers {
    let Some(host) = app.dialogs() else { return Answers::default() };
    host.with(|h| Answers {
        answered: h.take::<ScriptDialog>().and_then(DialogResult::ok),
        file: h.take::<FileQuestion>().and_then(DialogResult::ok),
        stop: h.take::<NotResponding>().and_then(DialogResult::ok),
    })
}

/// The answers [`take_answers`] took.
#[derive(Default)]
pub(crate) struct Answers {
    pub answered: Option<(u64, Value)>,
    pub file: Option<(u64, Value, FileAnswer)>,
    pub stop: Option<u64>,
}

/// What the script gets when the dialog closes without OK: `false` from `confirm`, `null` from
/// `prompt` (and `alert`, which returns nothing).
pub(crate) fn cancelled(question: &Value) -> Value {
    match question["type"].as_str() {
        Some("confirm") => json!(false),
        _ => Value::Null,
    }
}

/// What the user did with a component, by its name.
pub(crate) enum Edit {
    /// Set its value; `true` when the value goes on with a drag that set it before, a slider's.
    Value(String, Value, bool),
    /// Clicked a button.
    Click(String),
    /// Folded a titled group (`true`) or opened it.
    Collapse(String, bool),
    /// Laid out a canvas at a width and height in points, with its device pixels per point.
    Laid(String, f64, f64, f64),
    /// The pointer in a canvas, at a point in its points, with the clicks counted on a `Down`.
    Pointer(String, MouseEvent, (f64, f64), Modifiers, u32),
}

/// The `components` of a prompt or palette, showing `values`, in a form: each with its label, a
/// ruler or a line of text, groups as a column or a row under a title the user can fold, and
/// canvases with what they drew, in `drawn` by name. Hidden components take no room, disabled ones
/// are greyed, a mixed value shows as such, and `toolTip` shows over the row. Returns what the user
/// did.
pub(crate) fn components_shown(ui: &mut Ui, components: &[Value], values: &Map<String, Value>, drawn: &[(String, egui::TextureHandle)]) -> Vec<Edit> {
    let mut edits = Vec::new();
    for c in components.iter().filter(|c| c["visible"].as_bool() != Some(false) && !is_menu(c)) {
        let Some(name) = c["name"].as_str() else {
            continue;
        };
        let enabled = c["enabled"].as_bool().unwrap_or(true);
        ui.add_enabled_ui(enabled, |ui| component(ui, name, c, values, drawn, &mut edits));
    }
    edits
}

/// Component `c`, `name`, showing its value of `values`: adds what the user did with it to
/// `edits`.
fn component(ui: &mut Ui, name: &str, c: &Value, values: &Map<String, Value>, drawn: &[(String, egui::TextureHandle)], edits: &mut Vec<Edit>) {
    let value = values.get(name).unwrap_or(&Value::Null);
    let tip = c["toolTip"].as_str().filter(|t| !t.is_empty()).map(str::to_owned);
    let label = label(c).map(|l| format!("{l}:")).unwrap_or_default();
    match kind(c) {
        "ruler" => {
            Divider::horizontal().show(ui);
        }
        "text" => {
            let text = Text::new(value.as_str().or(c["label"].as_str()).unwrap_or_default().to_owned());
            match tip {
                Some(tip) => text.tooltip(tip).show(ui),
                None => text.show(ui),
            };
        }
        "button" => {
            let button = Button::new(text(value));
            let button = match tip {
                Some(tip) => button.tooltip(tip),
                None => button,
            };
            if clicked(&button.show(ui)) {
                edits.push(Edit::Click(name.to_owned()));
            }
        }
        "group" => group(ui, name, c, values, drawn, edits),
        "canvas" => canvas(ui, name, c, tip, drawn, edits),
        kind => {
            let changed = Field::new(label.clone()).show(ui, |ui, _| field(ui, &label, kind, c, value, tip.clone())).inner.flatten();
            edits.extend(changed.map(|(value, continues)| Edit::Value(name.to_owned(), value, continues)));
        }
    }
}

/// A group, `name`: its content in a column or a row, under its title when it has one, which the
/// user can fold.
fn group(ui: &mut Ui, name: &str, c: &Value, values: &Map<String, Value>, drawn: &[(String, egui::TextureHandle)], edits: &mut Vec<Edit>) {
    let content = c["content"].as_array().map(Vec::as_slice).unwrap_or_default();
    let mut content_shown = |ui: &mut Ui| {
        if c["direction"] == "row" {
            Row::new().show(ui, |ui, _| edits.extend(components_shown(ui, content, values, drawn)));
        } else {
            Stack::new().show(ui, |ui, _| edits.extend(components_shown(ui, content, values, drawn)));
        }
    };
    let Some(title) = c["title"].as_str().filter(|t| !t.is_empty()) else {
        content_shown(ui);
        return;
    };
    let collapsed = c["collapsed"].as_bool() == Some(true);
    let mut open = !collapsed;
    Section::new(title.to_owned()).id_salt(("scriptographer-group", name)).open(Bind::bound(&mut open)).show(ui, |ui, _| content_shown(ui));
    if open == collapsed {
        edits.push(Edit::Collapse(name.to_owned(), !open));
    }
}

/// A canvas, `name`: what it drew, in `drawn`, as wide as the form and its `height` high, and
/// what the pointer does in it.
fn canvas(ui: &mut Ui, name: &str, c: &Value, tip: Option<String>, drawn: &[(String, egui::TextureHandle)], edits: &mut Vec<Edit>) {
    let height = c["height"].as_f64().unwrap_or(100.0).clamp(1.0, 4096.0) as f32;
    let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), height), egui::Sense::click_and_drag());
    let (enabled, label) = (ui.is_enabled(), c["label"].as_str().unwrap_or(name).to_owned());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Canvas, enabled, &label));
    if let Some((_, texture)) = drawn.iter().find(|(drawn, _)| drawn == name) {
        let uv = egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0));
        ui.painter().image(texture.id(), rect, uv, egui::Color32::WHITE);
    }
    let pixel_ratio = ui.ctx().pixels_per_point();
    edits.push(Edit::Laid(name.to_owned(), f64::from(rect.width()), f64::from(rect.height()), f64::from(pixel_ratio)));
    if let Some((event, point, modifiers, count)) = pointer(ui, &response, rect) {
        edits.push(Edit::Pointer(name.to_owned(), event, point, modifiers, count));
    }
    if let Some(tip) = tip {
        response.on_hover_text(tip);
    }
}

/// Whether a canvas holds the pointer, when it was last pressed in it and how many clicks that
/// counted, and when it was last let go of.
#[derive(Clone, Copy, Default)]
struct Held {
    held: bool,
    pressed: f64,
    count: u32,
    released: f64,
}

/// What the pointer did in the canvas at `rect` in this pass: pressed in it, moved over it or while
/// it holds it, or let go of it, at a point in its points. The body runs twice in some passes:
/// both runs see the same.
fn pointer(ui: &Ui, response: &egui::Response, rect: egui::Rect) -> Option<(MouseEvent, (f64, f64), Modifiers, u32)> {
    let (pos, pressed, released, moved, mods, time) = ui.input(|i| {
        (
            i.pointer.latest_pos(),
            i.pointer.primary_pressed(),
            i.pointer.primary_released(),
            i.pointer.delta() != egui::Vec2::ZERO,
            i.modifiers,
            i.time,
        )
    });
    let pos = pos?;
    let id = response.id.with("held");
    let mut held: Held = ui.data(|d| d.get_temp(id)).unwrap_or_default();
    let event = if pressed && response.hovered() {
        if held.pressed != time {
            let delay = ui.ctx().options(|o| o.input_options.max_double_click_delay);
            held.count = if time - held.pressed < delay { held.count + 1 } else { 1 };
            (held.held, held.pressed) = (true, time);
        }
        MouseEvent::Down
    } else if released && (held.held || held.released == time) {
        (held.held, held.released) = (false, time);
        MouseEvent::Up
    } else if moved && (held.held || response.hovered()) {
        MouseEvent::Move
    } else {
        return None;
    };
    ui.data_mut(|d| d.insert_temp(id, held));
    let modifiers = Modifiers { shift: mods.shift, control: mods.ctrl, alt: mods.alt, meta: mods.mac_cmd };
    let point = (f64::from(pos.x - rect.min.x), f64::from(pos.y - rect.min.y));
    Some((event, point, modifiers, if event == MouseEvent::Down { held.count } else { 0 }))
}

/// `value` as a field shows it: none of it, when the values it stands for differ.
fn shown<T>(mixed: bool, value: T) -> Mixed<T> {
    if mixed { Mixed::Mixed } else { Mixed::Same(value) }
}

/// The field of a component of type `kind` showing `value`, or that the values it stands for differ
/// (`mixed`). Returns the new value when it changed, and whether it goes on with a drag.
fn field(ui: &mut Ui, label: &str, kind: &str, c: &Value, value: &Value, tip: Option<String>) -> Option<(Value, bool)> {
    let (min, max) = (c["min"].as_f64().or(c["range"][0].as_f64()), c["max"].as_f64().or(c["range"][1].as_f64()));
    let tip = tip.unwrap_or_default();
    let mixed = c["mixed"].as_bool() == Some(true);
    let changed = match kind {
        "number" => {
            let decimals = c["fractionDigits"].as_u64().unwrap_or(3).min(12);
            let (lo, hi) = (min.unwrap_or(f64::MIN), max.unwrap_or(f64::MAX));
            let v = value.as_f64().unwrap_or(0.0).clamp(lo, hi);
            // Lengths are points shown in their unit, as Scriptographer's `units` had them.
            let (unit, suffix) = units(c["units"].as_str().unwrap_or_default());
            let mut field = match unit {
                Some(unit) => {
                    NumberField::length(label.to_owned(), Bind::given(shown(mixed, Some(v))), LengthUnits::new(UnitKind::Points, unit, 72.0))
                }
                None if suffix.is_empty() => NumberField::new(label.to_owned(), Bind::given(shown(mixed, Some(v)))).max_decimals(decimals as usize),
                None => NumberField::new(label.to_owned(), Bind::given(shown(mixed, Some(v)))).unit(suffix).max_decimals(decimals as usize),
            }
            .range(lo..=hi)
            .step(c["increment"].as_f64().unwrap_or(1.0))
            .tooltip(tip);
            if c["steppers"].as_bool() == Some(true) {
                field = field.step_arrows(craft::ui::text::StepArrows::Leading);
            }
            field.show(ui).events.committed().copied().flatten().map(|v| json!(v.clamp(lo, hi)))
        }
        "slider" | "range" => {
            let (lo, hi) = (min.unwrap_or(0.0), max.unwrap_or(1.0).max(min.unwrap_or(0.0)));
            let v = value.as_f64().unwrap_or(0.0).clamp(lo, hi);
            let out =
                SliderField::new(label.to_owned(), Bind::given(shown(mixed, v)), lo..=hi).layout(SliderFieldLayout::Inline).tooltip(tip).show(ui);
            // A drag's values after its first go on with it, up to its release.
            let continues = !out.events.began() && out.events.iter().all(|e| !matches!(e, EditEvent::Set { .. }));
            return out.events.landed().map(|v| (json!(v), continues));
        }
        "boolean" | "checkbox" => {
            let on = value.as_bool().unwrap_or(false);
            Checkbox::new(Bind::given(shown(mixed, on)))
                .label(label.trim_end_matches(':').to_owned())
                .tooltip(tip)
                .show(ui)
                .events
                .committed()
                .map(|on| json!(on))
        }
        "list" => {
            let options: Vec<Value> = c["options"].as_array().cloned().unwrap_or_default();
            let entries: Vec<Entry<usize>> = options.iter().enumerate().map(|(i, o)| Entry::new(i, text(o))).collect();
            let current = options.iter().position(|o| o == value).unwrap_or(0);
            let out = Select::new(label.to_owned(), Bind::given(shown(mixed, current)), &entries).tooltip(tip).show(ui);
            out.events.committed().and_then(|i| options.get(*i).cloned())
        }
        "color" => {
            let [r, g, b] = parse_hex(value.as_str().unwrap_or("#000000")).map(|c| f32::from(c) / 255.0);
            let out = ColorPopover::new(label.to_owned(), Bind::given(shown(mixed, PickedColor::rgb(Srgba::rgb(r, g, b))))).show(ui);
            out.events.committed().map(|p| json!(hex(p.color)))
        }
        "string" => {
            let mut field = TextField::new(label.to_owned(), Bind::given(shown(mixed, text(value)))).tooltip(tip);
            if c["multiline"].as_bool() == Some(true) {
                field = field.lines(c["rows"].as_u64().unwrap_or(4).clamp(1, 40) as usize);
            }
            // Scriptographer's `length`: how many characters the field is wide.
            if let Some(chars) = c["length"].as_u64() {
                field = field.width_chars(chars.clamp(1, 200) as u16);
            }
            field.show(ui).events.committed().map(|s| json!(s))
        }
        // Fonts: not yet.
        _ => None,
    };
    changed.map(|value| (value, false))
}

/// The values of `components` and their groups' content, by name.
pub(crate) fn values_of(components: &[Value]) -> Map<String, Value> {
    let mut values = Map::new();
    for c in components {
        if kind(c) == "group" {
            values.extend(values_of(c["content"].as_array().map(Vec::as_slice).unwrap_or_default()));
        } else if let Some(name) = c["name"].as_str() {
            values.insert(name.to_owned(), c["value"].clone());
        }
    }
    values
}

/// The component `name` among `components` and their groups' content.
pub(crate) fn find<'a>(components: &'a [Value], name: &str) -> Option<&'a Value> {
    components
        .iter()
        .find_map(|c| if c["name"] == name { Some(c) } else { find(c["content"].as_array().map(Vec::as_slice).unwrap_or_default(), name) })
}

/// Sets `key` of the component `name` among `components` to `value`, as the form shows it: a fold,
/// or a value the user set, which is no longer mixed.
pub(crate) fn set_shown(components: &mut [Value], name: &str, key: &str, value: Value) {
    for c in components {
        if c["name"] == name {
            c[key] = value;
            return;
        }
        if let Some(content) = c["content"].as_array_mut() {
            set_shown(content, name, key, value.clone());
        }
    }
}

/// The title of the innermost titled group the component `name` is in, among `components`.
pub(crate) fn section_of<'a>(components: &'a [Value], name: &str) -> Option<&'a str> {
    components.iter().find_map(|c| {
        let content = c["content"].as_array().map(Vec::as_slice)?;
        let title = c["title"].as_str().filter(|t| !t.is_empty());
        find(content, name).map(|_| section_of(content, name).or(title))?
    })
}

/// Component `c`'s label, when it has one: rulers, texts and menu entries have none.
fn label(c: &Value) -> Option<&str> {
    c["label"].as_str().filter(|l| !l.is_empty() && !matches!(kind(c), "ruler" | "text") && !is_menu(c))
}

/// Whether `c` belongs in a palette's menu: a menu entry or separator.
pub(crate) fn is_menu(c: &Value) -> bool {
    matches!(kind(c), "menu-entry" | "menu-separator")
}

fn kind(c: &Value) -> &str {
    c["type"].as_str().unwrap_or("string")
}

/// Scriptographer's `units` of a number: a length unit its value shows in, or a suffix.
fn units(name: &str) -> (Option<UnitKind>, &'static str) {
    match name {
        "point" => (Some(UnitKind::Points), ""),
        "pica" => (Some(UnitKind::Picas), ""),
        "inch" => (Some(UnitKind::Inches), ""),
        "millimeter" => (Some(UnitKind::Millimetres), ""),
        "centimeter" => (Some(UnitKind::Centimetres), ""),
        "percent" => (None, "%"),
        "degree" => (None, "°"),
        _ => (None, ""),
    }
}

/// A value as text: strings as they are, everything else as JSON.
pub(crate) fn text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        v => v.to_string(),
    }
}

/// `#rrggbb` as bytes; black when it isn't one.
fn parse_hex(hex: &str) -> [u8; 3] {
    let channel = |i: usize| hex.get(i..i + 2).and_then(|h| u8::from_str_radix(h, 16).ok()).unwrap_or(0);
    if hex.len() == 7 && hex.starts_with('#') { [channel(1), channel(3), channel(5)] } else { [0, 0, 0] }
}

/// `color` as `#rrggbb`.
fn hex(color: Srgba) -> String {
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}", byte(color.r), byte(color.g), byte(color.b))
}
