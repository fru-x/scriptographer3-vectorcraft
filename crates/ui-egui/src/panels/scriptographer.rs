//! The Scriptographer panel: the scripts folders as a tree, each under its name, as the original
//! Scriptographer's palette showed its repositories. Tool scripts (they define mouse or key
//! handlers) have a pencil. Each script's row ends with its Run button, which is its Stop button
//! while it runs: the one place that shows which scripts run. Double-click or Return opens a
//! script in its editor, and opens or closes a folder; the arrow keys move through the tree and open and close folders. The footer
//! has the original Scriptographer's buttons in its groups: execute the selected script and stop
//! the running ones, edit it or show it in its folder, create a script or a folder, and at the
//! right end, show or hide the console. The panel menu manages the folders, and opens the Paper.js
//! reference and About Scriptographer; the app lists the folders again by itself when it comes to
//! the front.

use std::borrow::Cow;
use std::path::{Path, PathBuf};

use craft::behavior::GesturePhase;
use craft::behavior::{DisplayOrder, IconId, ItemSource};
use craft::keymap::CommandRef;
use craft::ui::buttons::{Button, IconButton};
use craft::ui::contract::{CollectionEvent, Props as _, Show as _, ShowCollection as _, ShowContainer as _, Sizing, clicked, request_rename};
use craft::ui::display::Divider;
use craft::ui::display::{Shade, Text};
use craft::ui::layout::RowAlign;
use craft::ui::layout_components::{Row, Stack};
use craft::ui::list::{List, ListRow, RowEvent, TrailingFace, TrailingPart};
use craft::ui::menu::PanelRow;
use craft::ui::menu::{Menu, MenuItem};
use craft::ui::primitives::IconSpec;
use craft::ui::runtime::commands::CommandStates;
use egui::Ui;
use serde_json::{Value, json};

use crate::VectorcraftApp;
use crate::scripts::{Entry, EntryKind};

pub const ID: &str = "scriptographer";

/// A script row's Run or Stop button.
const RUN: TrailingPart = TrailingPart::new(0);

/// The panel menu's commands, with their labels: manage the folders, the Paper.js reference, About
/// Scriptographer.
const MENU: [(&str, &str); 3] = [
    ("ui.scriptographerFolders", "Manage Script Folders…"),
    ("ui.scriptographerPaperReference", "Paper.js Reference…"),
    ("ui.scriptographerAbout", "About Scriptographer…"),
];

/// The rows the tree shows: every entry, and the children of open folders, with their depth.
struct Rows<'a> {
    rows: Vec<(usize, &'a Entry)>,
    open: &'a craft::ui::list::OpenSet<PathBuf>,
}

impl<'a> Rows<'a> {
    fn new(entries: &'a [Entry], open: &'a craft::ui::list::OpenSet<PathBuf>) -> Self {
        let mut rows = Vec::new();
        flatten(entries, 0, open, &mut rows);
        Self { rows, open }
    }
}

fn flatten<'a>(entries: &'a [Entry], depth: usize, open: &craft::ui::list::OpenSet<PathBuf>, rows: &mut Vec<(usize, &'a Entry)>) {
    for entry in entries {
        rows.push((depth, entry));
        if let EntryKind::Folder(children) = &entry.kind
            && open.is_open(&entry.path)
        {
            flatten(children, depth + 1, open, rows);
        }
    }
}

impl DisplayOrder<PathBuf> for Rows<'_> {
    fn len(&self) -> usize {
        self.rows.len()
    }

    fn key(&self, at: usize) -> PathBuf {
        self.rows[at].1.path.clone()
    }

    fn index_of(&self, key: &PathBuf) -> Option<usize> {
        self.rows.iter().position(|(_, e)| &e.path == key)
    }

    fn depth(&self, at: usize) -> usize {
        self.rows[at].0
    }

    fn has_children(&self, at: usize) -> bool {
        matches!(self.rows[at].1.kind, EntryKind::Folder(_))
    }

    fn open(&self, at: usize) -> bool {
        self.open.is_open(&self.rows[at].1.path)
    }

    fn text(&self, at: usize) -> Option<Cow<'_, str>> {
        Some(Cow::Borrowed(&self.rows[at].1.name))
    }
}

impl ItemSource<PathBuf> for Rows<'_> {}

/// The panel menu's rows.
pub(crate) fn menu_rows(_app: &VectorcraftApp) -> Vec<PanelRow> {
    MENU.iter().map(|(id, _)| PanelRow::Command(CommandRef::new(*id))).collect()
}

/// The panel menu's rows, named as the other panels' are; and the tool scripts' command, which
/// their buttons in the tool rail show, named after their scripts.
pub(crate) fn menu_states(app: &VectorcraftApp, states: &mut CommandStates) {
    super::name_rows(states, MENU.iter().map(|(id, label)| (CommandRef::new(*id), *label)));
    crate::scripts::tool_states(app, states);
}

/// The panel menu's commands run as the app's UI commands.
pub(crate) fn run(_app: &mut VectorcraftApp, _id: &str, _params: &Value) -> Option<Result<Value, String>> {
    None
}

/// What a button or row of the panel asks for.
enum Action {
    Command(&'static str, Value),
    Toggle(PathBuf),
    /// Rename the row in place.
    Rename(PathBuf),
}

pub fn show(app: &mut VectorcraftApp, ui: &mut Ui) {
    if app.ui.scriptographer_folders.is_empty() {
        let mut add = false;
        Stack::new().show(ui, |ui, _| {
            Text::new(tl!("Choose the folder your scripts are in.")).shade(Shade::Muted).show(ui);
            add = clicked(&Button::new(tl!("Choose Scripts Folder…")).show(ui));
        });
        if add {
            add_folder(app);
        }
        return;
    }
    let folders = app.ui.scriptographer_folders.clone();
    // A script or folder just made is selected, its folders open.
    if let Some(created) = app.scripts.take_created() {
        for folder in created.ancestors().skip(1) {
            app.ui.scriptographer_open.set(&folder.to_path_buf(), true);
        }
        app.ui.scriptographer_selection = craft::behavior::Selection::single(created);
    }
    let running = app.scripts.running_paths();
    let selected = app.ui.scriptographer_selection.lead.clone();
    let script = selected.clone().filter(|p| p.is_file());
    // New scripts and folders go in the selected folder, or the selected script's.
    let into = selected.as_ref().and_then(|p| if p.is_dir() { Some(p.clone()) } else { p.parent().map(PathBuf::from) });
    let into = into.map_or(json!({}), |f| json!({ "folder": f.to_string_lossy() }));
    let path = |p: &Option<PathBuf>| json!({ "path": p.as_ref().map(|p| p.to_string_lossy()) });
    let shown = app.services.reveal.is_some() && selected.is_some();
    // Scriptographer's buttons, in its groups.
    let buttons = [
        ("play", tl!("Execute Script"), script.is_some(), Action::Command("ui.scriptographerRun", path(&script))),
        ("square", tl!("Stop Running Scripts"), true, Action::Command("ui.scriptographerStop", json!({}))),
        ("file-pen", tl!("Edit Script…"), script.is_some(), Action::Command("ui.scriptographerEdit", path(&script))),
        ("folder-open", tl!("Show in Folder"), shown, Action::Command("ui.scriptographerReveal", path(&selected))),
        ("file-plus", tl!("Create a New Script…"), true, Action::Command("ui.scriptographerNewScript", into.clone())),
        ("folder-plus", tl!("Create New Folder…"), true, Action::Command("ui.scriptographerNewFolder", into)),
        ("terminal", tl!("Show / Hide Console"), true, Action::Command("ui.scriptographerConsole", json!({}))),
    ];
    let mut action = None;
    let footer = |ui: &mut Ui, _: &mut craft::ui::contract::BodyCx<'_>| {
        let [others @ .., console] = &buttons;
        let mut button = |ui: &mut Ui, (icon, label, enabled, _): &(&'static str, &'static str, bool, Action)| {
            if IconButton::new(IconId::new(icon)).label(*label).tooltip(*label).enabled(*enabled).show(ui).clicked() {
                action = Some(*icon);
            }
        };
        // The console's button is at the right end, the others at the left.
        Row::new().fill_width().align(RowAlign::SpaceBetween).show(ui, |ui, _| {
            Row::new().show(ui, |ui, _| others.iter().for_each(|b| button(ui, b)));
            button(ui, console);
        });
    };
    let entries = app.scripts.tree(&folders, false).to_vec();
    let open = app.ui.scriptographer_open.clone();
    let rows = Rows::new(&entries, &open);
    let list_id = ui.scope_id().with("scriptographer-tree");
    let selection = &mut app.ui.scriptographer_selection;
    // The Examples, and all in them, are the app's own: nothing in them is renamed, made or removed.
    let sealed = |path: &Path| folders.iter().any(|f| f.sealed && path.starts_with(&f.path));
    let is_root = |path: &Path| folders.iter().any(|f| Path::new(&f.path) == path);
    let mut events = Vec::new();
    let mut menu = None;
    let mut tree_keys = false;
    Stack::new().fill().footer(footer).show(ui, |ui, _| {
        let out = List::<PathBuf>::new(tl!("Scripts"))
            .id(list_id)
            .tree(true)
            .row_menu()
            .rename(true)
            .slow_click_rename(true)
            // A script's name is selected without its extension, as a file browser renames a file.
            .rename_selects_name(true)
            .can_rename(|key: &PathBuf| !sealed(key))
            .sizing(Sizing::Fill)
            .selection(craft::ui::contract::Bind::bound(&mut *selection))
            .show_items(ui, &rows, &mut |key, icx| {
                let Some((depth, entry)) = rows.index_of(key).map(|at| rows.rows[at]) else {
                    return ListRow::new(String::new());
                };
                let mut row = ListRow::new(entry.name.clone()).depth(depth).state(icx.row.clone());
                let icon = match &entry.kind {
                    EntryKind::Folder(_) => {
                        row = row.group(open.is_open(key));
                        "folder-open"
                    }
                    EntryKind::Script { tool: true } => "dc-scriptographer-tool",
                    EntryKind::Script { tool: false } => "file-code",
                };
                row = row.icon(IconSpec::svg(IconId::new(icon)));
                if matches!(entry.kind, EntryKind::Script { .. }) {
                    let (icon, name) = if running.contains(key) { ("square", tl!("Stop")) } else { ("play", tl!("Run")) };
                    row = row.trailing_part(RUN, TrailingFace::Icon(IconSpec::svg(IconId::new(icon))), name);
                }
                row
            });
        // Whether the tree has the keyboard: the focus is on it, or on one of its rows.
        let tree = out.response.rect;
        let ctx = ui.ctx().clone();
        tree_keys = ctx.memory(|m| m.focused()).and_then(|id| ctx.read_response(id)).is_some_and(|r| tree.contains_rect(r.rect));
        // A right-click selects its row first, then shows the row's menu.
        if let Some(key) = out.menu.map(|request| request.key) {
            if !selection.items.contains(&key) {
                *selection = craft::behavior::Selection::single(key.clone());
            }
            Menu::context(tl!("Scripts"), &out.response)
                .show(ui, |ui, _| menu = row_menu(ui, &key, running.contains(&key), sealed(&key), is_root(&key)).or(menu.take()));
        }
        events = out.events;
    });
    app.ui.scriptographer_tree_keys = tree_keys;
    let mut run = menu;
    for event in events {
        match event {
            CollectionEvent::Open(change) => {
                let groups: Vec<PathBuf> =
                    rows.rows.iter().filter(|(_, e)| matches!(e.kind, EntryKind::Folder(_))).map(|(_, e)| e.path.clone()).collect();
                app.ui.scriptographer_open.apply(&change.key, change.open, change.all, &groups);
            }
            // Double-click or Return: a script opens in its editor, a folder opens or closes.
            CollectionEvent::Activate(key) if key.is_dir() => run = Some(Action::Toggle(key)),
            CollectionEvent::Activate(key) => run = Some(Action::Command("ui.scriptographerEdit", json!({ "path": key.to_string_lossy() }))),
            // A row's Run button runs its script, its Stop button stops it.
            CollectionEvent::Item(key, RowEvent::Trailing { part: RUN, .. }) => {
                let id = if running.contains(&key) { "ui.scriptographerStop" } else { "ui.scriptographerRun" };
                run = Some(Action::Command(id, json!({ "path": key.to_string_lossy() })));
            }
            // Return or a click away commits a rename; Escape drops it.
            CollectionEvent::Rename(edit) if matches!(edit.phase(), Some(GesturePhase::Commit) | None) => {
                if let Some(rename) = edit.value().filter(|r| !r.name.trim().is_empty()) {
                    run =
                        Some(Action::Command("ui.scriptographerRename", json!({ "path": rename.key.to_string_lossy(), "name": rename.name.trim() })));
                }
            }
            _ => {}
        }
    }
    if let Some(icon) = action {
        run = buttons.into_iter().find(|b| b.0 == icon).map(|b| b.3);
    }
    match run {
        Some(Action::Command(id, params)) => {
            if let Err(e) = app.run(id, params) {
                app.status(e);
            }
        }
        Some(Action::Toggle(folder)) => {
            let open = !app.ui.scriptographer_open.is_open(&folder);
            app.ui.scriptographer_open.set(&folder, open);
        }
        Some(Action::Rename(key)) => request_rename(ui.ctx(), list_id, &key),
        None => {}
    }
}

/// The menu of the row `key`, a script or a folder (`root`: a scripts folder of the list; `sealed`:
/// in the Examples, where what would change them is disabled). Returns what was picked.
fn row_menu(ui: &mut Ui, key: &Path, running: bool, sealed: bool, root: bool) -> Option<Action> {
    let path = json!({ "path": key.to_string_lossy() });
    let script = key.is_file();
    let into = if script { key.parent().unwrap_or(key) } else { key };
    let into = json!({ "folder": into.to_string_lossy() });
    let mut picked = None;
    let mut item = |ui: &mut Ui, label: &str, enabled: bool, action: Action| {
        if MenuItem::new(label.to_owned()).enabled(enabled).show(ui).ran {
            picked = Some(action);
        }
    };
    if script {
        item(ui, tl!("Run"), true, Action::Command("ui.scriptographerRun", path.clone()));
        if running {
            item(ui, tl!("Stop"), true, Action::Command("ui.scriptographerStop", path.clone()));
        }
        item(ui, tl!("Edit Script…"), true, Action::Command("ui.scriptographerEdit", path.clone()));
        item(ui, tl!("Show in Folder"), true, Action::Command("ui.scriptographerReveal", path.clone()));
        item(ui, tl!("Rename…"), !sealed, Action::Rename(key.to_path_buf()));
        item(ui, tl!("Duplicate"), !sealed, Action::Command("ui.scriptographerDuplicate", path.clone()));
        item(ui, tl!("Move to Trash"), !sealed, Action::Command("ui.scriptographerTrash", path));
        Divider::horizontal().show(ui);
        item(ui, tl!("New Script…"), !sealed, Action::Command("ui.scriptographerNewScript", into.clone()));
        item(ui, tl!("New Folder…"), !sealed, Action::Command("ui.scriptographerNewFolder", into));
    } else {
        item(ui, tl!("New Script…"), !sealed, Action::Command("ui.scriptographerNewScript", into.clone()));
        item(ui, tl!("New Folder…"), !sealed, Action::Command("ui.scriptographerNewFolder", into));
        item(ui, tl!("Show in Folder"), true, Action::Command("ui.scriptographerReveal", path.clone()));
        item(ui, tl!("Rename…"), !sealed, Action::Rename(key.to_path_buf()));
        if root {
            Divider::horizontal().show(ui);
            item(ui, tl!("Manage Script Folders…"), true, Action::Command("ui.scriptographerFolders", json!({})));
        } else {
            item(ui, tl!("Move to Trash"), !sealed, Action::Command("ui.scriptographerTrash", path));
        }
    }
    picked
}

/// Asks for a scripts folder and adds it, named after it.
fn add_folder(app: &mut VectorcraftApp) {
    let request = craft::host::PickRequest::folder("scriptographerFolder");
    crate::file_asks::ask(app, request, crate::file_asks::Owner::Free, |app, picked| {
        if let Some(path) = picked.first_path() {
            let name = Path::new(&path).file_name().map_or_else(|| path.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned());
            app.ui.scriptographer_folders.push(crate::state::ScriptFolder::new(name, path.to_string_lossy()));
            app.prefs_changed = true;
        }
        Ok(Value::Null)
    });
}
