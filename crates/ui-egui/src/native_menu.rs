//! The menus as the system's own menu bar (Windows; prototype). Options ›
//! Internal… "Use native Windows menus and dialogs", with the system's
//! title bar ("Enable unified title/menubar" off).
//!
//! The menus are drawn by immediate-mode functions (`menus.rs`), so there is
//! no list of items to hand to the system. Instead those functions run in
//! two other modes, in which their helpers (`menus::cmd`, `sub`, `item`…)
//! draw nothing:
//!
//! - **Record**: each helper adds its entry to a tree, which is given to
//!   the system when it changes. An entry's id is its order among the
//!   items.
//! - **Replay**: when the system says item *n* was chosen, the functions
//!   run again and the helper that is the *n*th item acts as if clicked.
//!
//! The separators are found by the scratch `Ui`'s cursor: `ui.separator()`
//! moves it, the helpers do not.

use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

use bv_platform::{MenuBar, MenuMark, MenuNode};

use crate::app::BananaApp;
use crate::egui::{self, Rect, Ui, UiBuilder, pos2, vec2};
use crate::i18n::tr;

/// How often the entries' state (enabled, checked, labels) is read again.
const REFRESH: Duration = Duration::from_millis(150);

enum Mode {
    Off,
    Record,
    Replay(u32),
}

struct Rec {
    mode: Mode,
    /// The id of the last item seen.
    last_id: u32,
    /// The scratch `Ui`'s cursor at the last entry (separators move it).
    last_y: f32,
    /// The lists being filled, the innermost last.
    stack: Vec<Vec<MenuNode>>,
    /// The names of the submenus open, to build their nodes.
    names: Vec<(String, bool)>,
}

thread_local! {
    static REC: RefCell<Rec> = const {
        RefCell::new(Rec {
            mode: Mode::Off,
            last_id: 0,
            last_y: 0.0,
            stack: Vec::new(),
            names: Vec::new(),
        })
    };
    static LAST_REFRESH: Cell<Option<Instant>> = const { Cell::new(None) };
    static INSTALLED: Cell<bool> = const { Cell::new(false) };
    static SHOWN_BAR: RefCell<Option<(MenuBar, u64)>> = const { RefCell::new(None) };
    static WAKE_SET: Cell<bool> = const { Cell::new(false) };
}

/// Whether the menus run to be recorded or replayed (not drawn).
pub(crate) fn in_native_modes() -> bool {
    REC.with(|r| !matches!(r.borrow().mode, Mode::Off))
}

/// Notes a separator when the scratch `Ui` has moved since the last entry.
fn note_separator(rec: &mut Rec, ui: &Ui) {
    let y = ui.cursor().top();
    if y > rec.last_y + 0.5
        && let Some(list) = rec.stack.last_mut()
        && list
            .last()
            .is_some_and(|n| !matches!(n, MenuNode::Separator))
    {
        list.push(MenuNode::Separator);
    }
    rec.last_y = y;
}

/// What a menu helper does for the item `label`: `None` draws it as usual;
/// `Some(clicked)` it is recorded or replayed.
pub(crate) fn leaf(
    ui: &Ui,
    label: &str,
    keys: &str,
    enabled: bool,
    mark: MenuMark,
) -> Option<bool> {
    REC.with(|r| {
        let mut r = r.borrow_mut();
        match r.mode {
            Mode::Off => None,
            Mode::Record => {
                note_separator(&mut r, ui);
                r.last_id += 1;
                let id = r.last_id;
                let node = MenuNode::Item {
                    id,
                    label: label.to_string(),
                    keys: keys.to_string(),
                    enabled: enabled && ui.is_enabled(),
                    mark,
                };
                if let Some(list) = r.stack.last_mut() {
                    list.push(node);
                }
                Some(false)
            }
            Mode::Replay(target) => {
                r.last_id += 1;
                Some(r.last_id == target)
            }
        }
    })
}

/// A submenu helper's start: whether it runs in the native modes (then the
/// caller runs its content and calls [`leave_sub`]).
pub(crate) fn enter_sub(ui: &Ui, label: &str, enabled: bool) -> bool {
    REC.with(|r| {
        let mut r = r.borrow_mut();
        match r.mode {
            Mode::Off => false,
            Mode::Record => {
                note_separator(&mut r, ui);
                r.stack.push(Vec::new());
                r.names
                    .push((label.to_string(), enabled && ui.is_enabled()));
                true
            }
            Mode::Replay(_) => true,
        }
    })
}

/// The end of a submenu entered with [`enter_sub`].
pub(crate) fn leave_sub(ui: &Ui) {
    REC.with(|r| {
        let mut r = r.borrow_mut();
        if !matches!(r.mode, Mode::Record) {
            return;
        }
        r.last_y = ui.cursor().top();
        let (Some(mut items), Some((label, enabled))) = (r.stack.pop(), r.names.pop()) else {
            return;
        };
        while matches!(items.last(), Some(MenuNode::Separator)) {
            items.pop();
        }
        if let Some(list) = r.stack.last_mut() {
            list.push(MenuNode::Sub {
                label,
                enabled,
                items,
            });
        }
    });
}

/// A scratch `Ui` for the recording: a tall column nothing is drawn in.
fn scratch(ui: &mut Ui) -> Ui {
    let mut s = ui.new_child(
        UiBuilder::new()
            .max_rect(Rect::from_min_size(pos2(0.0, 0.0), vec2(600.0, 100_000.0)))
            .layout(egui::Layout::top_down(egui::Align::Min)),
    );
    s.set_clip_rect(Rect::NOTHING);
    s
}

/// Whether the system draws the menu bar now (the program's own is not
/// shown): asked for, with the system's title bar, and it took it.
pub(crate) fn active(app: &BananaApp) -> bool {
    cfg!(windows)
        && app.settings.prefs.native_windows_ui
        && !crate::title_bar::unified(app)
        && INSTALLED.with(Cell::get)
}

/// Whether the system's message boxes are asked for.
pub(crate) fn dialogs(app: &BananaApp) -> bool {
    cfg!(windows) && app.settings.prefs.native_windows_ui
}

/// Per frame: runs what was chosen in the system's menus and keeps its
/// entries up to date; or takes the bar away when it is not wanted.
pub(crate) fn update(ui: &mut Ui, app: &mut BananaApp) {
    let wanted =
        cfg!(windows) && app.settings.prefs.native_windows_ui && !crate::title_bar::unified(app);
    let title = crate::floating::main_title();
    if !wanted {
        if INSTALLED.with(|i| i.replace(false)) {
            bv_platform::remove_menu_bar(&title);
        }
        SHOWN_BAR.with(|bar| *bar.borrow_mut() = None);
        LAST_REFRESH.with(|t| t.set(None));
        let _ = bv_platform::take_menu_commands();
        return;
    }
    if !WAKE_SET.with(|w| w.replace(true)) {
        let ctx = ui.ctx().clone();
        bv_platform::set_menu_wake(move || ctx.request_repaint());
    }
    let commands = bv_platform::take_menu_commands();
    let mut refresh = LAST_REFRESH
        .with(Cell::get)
        .is_none_or(|t| t.elapsed() >= REFRESH);
    for id in commands {
        let shown = SHOWN_BAR.with(|bar| bar.borrow().clone());
        if let Some((shown, revision)) = shown {
            replay_if_unchanged(ui, app, id, &shown, revision);
        }
        refresh = true;
    }
    if !refresh {
        return;
    }
    LAST_REFRESH.with(|t| t.set(Some(Instant::now())));
    let bar = record(ui, app);
    if bv_platform::set_menu_bar(&title, &bar) {
        SHOWN_BAR.with(|shown| *shown.borrow_mut() = Some((bar, app.history.revision())));
        INSTALLED.with(|i| i.set(true));
    }
}

/// The top-level menus, by their wording.
fn tops() -> [crate::menus::TopMenu; 7] {
    crate::menus::top_menus()
}

fn record(ui: &mut Ui, app: &mut BananaApp) -> MenuBar {
    let mut s = scratch(ui);
    let mut bar = MenuBar::new();
    let mut next_id = 0;
    for (name, build) in tops() {
        REC.with(|r| {
            let mut r = r.borrow_mut();
            r.mode = Mode::Record;
            r.last_id = next_id;
            r.last_y = s.cursor().top();
            r.stack = vec![Vec::new()];
            r.names.clear();
        });
        build(&mut s, app);
        if name == "Options" {
            // The way back to the program's own bar: a hidden item of the
            // program's, here always (no Shift to hold).
            internal_item(&mut s);
        }
        REC.with(|r| {
            let mut r = r.borrow_mut();
            next_id = r.last_id;
            let mut items = r.stack.pop().unwrap_or_default();
            while matches!(items.last(), Some(MenuNode::Separator)) {
                items.pop();
            }
            bar.push((tr(name).to_string(), items));
            r.mode = Mode::Off;
        });
    }
    bar
}

/// Options › Internal… (the program shows it only with Shift held).
fn internal_item(ui: &mut Ui) {
    leaf(ui, tr("Internal…"), "", true, MenuMark::None);
}

fn replay_if_unchanged(ui: &mut Ui, app: &mut BananaApp, id: u32, shown: &MenuBar, revision: u64) {
    if app.history.revision() != revision || record(ui, app) != *shown {
        app.notify(tr("Menu changed. Please select the command again."));
        return;
    }
    replay(ui, app, id);
}

fn replay(ui: &mut Ui, app: &mut BananaApp, id: u32) {
    let mut s = scratch(ui);
    REC.with(|r| {
        let mut r = r.borrow_mut();
        r.mode = Mode::Replay(id);
        r.last_id = 0;
    });
    // The ids run on from one menu to the next, as when recording.
    for (name, build) in tops() {
        build(&mut s, app);
        if name == "Options" {
            let hit = REC.with(|r| {
                let mut r = r.borrow_mut();
                r.last_id += 1;
                r.last_id == id
            });
            if hit {
                app.menu_dialogs.more.internal =
                    Some(crate::internal_prefs::InternalDialog::new(app));
            }
        }
        if REC.with(|r| r.borrow().last_id >= id) {
            break;
        }
    }
    REC.with(|r| r.borrow_mut().mode = Mode::Off);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find<'a>(nodes: &'a [MenuNode], name: &str) -> Option<&'a MenuNode> {
        nodes.iter().find_map(|node| match node {
            MenuNode::Item { label, .. } if label == name => Some(node),
            MenuNode::Sub { items, .. } => find(items, name),
            _ => None,
        })
    }

    #[test]
    fn loudness_radio_choices_are_recorded_in_the_native_menu() {
        let ctx = egui::Context::default();
        let mut app = BananaApp::new(ctx.clone());
        app.agent_headless();
        let settings = app.settings.loudness;
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let bar = record(ui, &mut app);
            let (_, options) = bar.iter().find(|(name, _)| name == tr("Options")).unwrap();
            for (name, selected) in [
                (tr("EBU R 128 Mode"), !settings.atsc),
                (tr("ATSC A 85 Mode"), settings.atsc),
                ("EBU +9", !settings.wide),
                ("EBU +18", settings.wide),
            ] {
                assert!(
                    matches!(
                        find(options, name),
                        Some(MenuNode::Item { mark: MenuMark::Radio(on), .. }) if *on == selected
                    ),
                    "missing or incorrect radio item: {name}"
                );
            }
        });
        output.textures_delta.clear();
        assert_eq!(app.settings.loudness, settings);
    }

    #[test]
    fn stale_menu_selection_does_not_run_a_different_command() {
        let ctx = egui::Context::default();
        let mut app = BananaApp::new(ctx.clone());
        app.agent_headless();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let shown = record(ui, &mut app);
            let (_, options) = shown
                .iter()
                .find(|(name, _)| name == tr("Options"))
                .unwrap();
            let Some(MenuNode::Item { id, .. }) = find(options, tr("Internal…")) else {
                panic!("Internal menu item missing");
            };
            let id = *id;
            let revision = app.history.revision();
            let mut stale = shown.clone();
            stale[0].1.insert(0, MenuNode::Separator);
            replay_if_unchanged(ui, &mut app, id, &stale, revision);
            assert!(app.menu_dialogs.more.internal.is_none());
            replay_if_unchanged(ui, &mut app, id, &shown, revision.wrapping_add(1));
            assert!(app.menu_dialogs.more.internal.is_none());
            replay_if_unchanged(ui, &mut app, id, &shown, revision);
            assert!(app.menu_dialogs.more.internal.is_some());
        });
        output.textures_delta.clear();
    }
}
