//! Parts of the interface the operating system draws itself (prototype):
//! the window's menu bar and the "Save changes?" question. They have the
//! system's text rendering (ClearType), look and keyboard handling, and
//! the screen reader's names. Windows only; elsewhere they are not there
//! (`set_menu_bar` and `ask_yes_no_cancel` say so) and the caller's own
//! interface does the job.

/// What an item's check column shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuMark {
    None,
    /// A check mark while the value is true.
    Check(bool),
    /// A radio bullet while the value is true.
    Radio(bool),
}

/// An entry of a native menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuNode {
    Item {
        /// What `take_menu_commands` returns when it is chosen (not 0).
        id: u32,
        label: String,
        /// The keys the program handles itself, shown at the right.
        keys: String,
        enabled: bool,
        mark: MenuMark,
    },
    Sub {
        label: String,
        enabled: bool,
        items: Vec<MenuNode>,
    },
    Separator,
}

/// The menus of a bar: their names and entries.
pub type MenuBar = Vec<(String, Vec<MenuNode>)>;

/// The answer to [`ask_yes_no_cancel`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Yes,
    No,
    Cancel,
}

/// How deep the menus nest (a bound for the recursion over a caller's tree).
const MAX_DEPTH: usize = 8;

/// Gives the window titled `window_title` a menu bar of the system's, or
/// changes it when `bar` differs from what it has. Returns whether the
/// window has it (false: no such window yet, or no native menus here).
/// The chosen items' ids come from [`take_menu_commands`].
pub fn set_menu_bar(window_title: &str, bar: &MenuBar) -> bool {
    imp::set_menu_bar(window_title, bar)
}

/// Takes the menu bar away (the window keeps its other parts).
pub fn remove_menu_bar(window_title: &str) {
    imp::remove_menu_bar(window_title);
}

/// What `wake` is called with, from the window's thread, when an item is
/// chosen: the caller asks for a new frame there. Set once.
pub fn set_menu_wake(wake: impl Fn() + Send + Sync + 'static) {
    imp::set_wake(Box::new(wake));
}

/// The ids of the items chosen since the last call, in order.
pub fn take_menu_commands() -> Vec<u32> {
    imp::take_commands()
}

/// Asks `text` in the system's message box over the window titled `owner`
/// (Yes, No or Cancel; the close button and Esc are Cancel). Returns when
/// it is answered. `None`: there are no native boxes here.
pub fn ask_yes_no_cancel(owner: &str, caption: &str, text: &str) -> Option<Answer> {
    imp::ask(owner, caption, text)
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod imp {
    use super::{Answer, MAX_DEPTH, MenuBar, MenuMark, MenuNode};
    use std::sync::{Mutex, OnceLock};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateMenu, CreatePopupMenu, DestroyMenu, DrawMenuBar, GetMenu, HMENU, IDCANCEL, IDNO,
        IDYES, InsertMenuItemW, IsWindow, MB_ICONWARNING, MB_SETFOREGROUND, MB_YESNOCANCEL,
        MENUITEMINFOW, MFS_CHECKED, MFS_DISABLED, MFT_RADIOCHECK, MFT_SEPARATOR, MFT_STRING,
        MIIM_FTYPE, MIIM_ID, MIIM_STATE, MIIM_STRING, MIIM_SUBMENU, MessageBoxW, SetMenu,
        WM_COMMAND,
    };
    use windows::core::{PCWSTR, PWSTR};

    /// The window, the bar it has and the id of our subclass on it.
    struct State {
        hwnd: isize,
        bar: Option<MenuBar>,
        subclassed: bool,
    }

    static STATE: Mutex<State> = Mutex::new(State {
        hwnd: 0,
        bar: None,
        subclassed: false,
    });
    static COMMANDS: Mutex<Vec<u32>> = Mutex::new(Vec::new());
    static WAKE: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();
    const SUBCLASS_ID: usize = 0x42_56_4D_55;

    pub fn set_wake(f: Box<dyn Fn() + Send + Sync>) {
        let _ = WAKE.set(f);
    }

    pub fn take_commands() -> Vec<u32> {
        COMMANDS
            .lock()
            .map(|mut c| std::mem::take(&mut *c))
            .unwrap_or_default()
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// The window of this process titled `title`, remembered while it lives.
    fn window(state: &mut State, title: &str) -> Option<HWND> {
        if state.hwnd != 0 {
            let h = HWND(state.hwnd as *mut _);
            // SAFETY: IsWindow accepts any handle value.
            if unsafe { IsWindow(Some(h)) }.as_bool() {
                return Some(h);
            }
            state.hwnd = 0;
            state.subclassed = false;
            state.bar = None;
        }
        let found = crate::find_window(title)?;
        state.hwnd = found;
        Some(HWND(found as *mut _))
    }

    unsafe extern "system" fn menu_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        _data: usize,
    ) -> LRESULT {
        // From a menu: the high word (notification code) is 0 and there is
        // no control handle.
        if msg == WM_COMMAND && lparam.0 == 0 && (wparam.0 >> 16) & 0xFFFF == 0 {
            let id = (wparam.0 & 0xFFFF) as u32;
            if id != 0 {
                if let Ok(mut c) = COMMANDS.lock() {
                    c.push(id);
                }
                if let Some(wake) = WAKE.get() {
                    wake();
                }
                return LRESULT(0);
            }
        }
        // SAFETY: the arguments are the ones the system gave this procedure.
        unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
    }

    /// `label` for a menu: its `&` are not mnemonics, its keys at the right.
    fn text(label: &str, keys: &str) -> Vec<u16> {
        let mut s = label.replace('&', "&&");
        if !keys.is_empty() {
            s.push('\t');
            s.push_str(keys);
        }
        wide(&s)
    }

    /// Appends `nodes` to `menu`.
    fn fill(menu: HMENU, nodes: &[MenuNode], depth: usize) -> windows::core::Result<()> {
        let mut at = 0u32;
        for node in nodes {
            let mut info = MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                ..Default::default()
            };
            // Kept alive until the call below.
            let mut label;
            match node {
                MenuNode::Separator => {
                    info.fMask = MIIM_FTYPE;
                    info.fType = MFT_SEPARATOR;
                }
                MenuNode::Item {
                    id,
                    label: l,
                    keys,
                    enabled,
                    mark,
                } => {
                    label = text(l, keys);
                    info.fMask = MIIM_FTYPE | MIIM_STATE | MIIM_ID | MIIM_STRING;
                    info.fType = MFT_STRING;
                    if matches!(mark, MenuMark::Radio(_)) {
                        info.fType |= MFT_RADIOCHECK;
                    }
                    if !enabled {
                        info.fState |= MFS_DISABLED;
                    }
                    if matches!(mark, MenuMark::Check(true) | MenuMark::Radio(true)) {
                        info.fState |= MFS_CHECKED;
                    }
                    info.wID = *id;
                    info.dwTypeData = PWSTR(label.as_mut_ptr());
                }
                MenuNode::Sub {
                    label: l,
                    enabled,
                    items,
                } => {
                    if depth >= MAX_DEPTH {
                        continue;
                    }
                    // SAFETY: no arguments; the new menu is owned by its
                    // parent from the insertion below on.
                    let sub = unsafe { CreatePopupMenu() }?;
                    if let Err(e) = fill(sub, items, depth + 1) {
                        // SAFETY: `sub` is ours and not attached.
                        let _ = unsafe { DestroyMenu(sub) };
                        return Err(e);
                    }
                    label = text(l, "");
                    info.fMask = MIIM_FTYPE | MIIM_STATE | MIIM_SUBMENU | MIIM_STRING;
                    info.fType = MFT_STRING;
                    if !enabled {
                        info.fState |= MFS_DISABLED;
                    }
                    info.hSubMenu = sub;
                    info.dwTypeData = PWSTR(label.as_mut_ptr());
                }
            }
            // SAFETY: `info` is filled as its mask says and its string
            // (`label`) lives through the call, which copies it.
            unsafe { InsertMenuItemW(menu, at, true, &info) }?;
            at += 1;
        }
        Ok(())
    }

    fn build(bar: &MenuBar) -> windows::core::Result<HMENU> {
        // SAFETY: no arguments.
        let top = unsafe { CreateMenu() }?;
        let tops: Vec<MenuNode> = bar
            .iter()
            .map(|(label, items)| MenuNode::Sub {
                label: label.clone(),
                enabled: true,
                items: items.clone(),
            })
            .collect();
        if let Err(e) = fill(top, &tops, 0) {
            // SAFETY: `top` is ours and not attached.
            let _ = unsafe { DestroyMenu(top) };
            return Err(e);
        }
        Ok(top)
    }

    pub fn set_menu_bar(title: &str, bar: &MenuBar) -> bool {
        let Ok(mut state) = STATE.lock() else {
            return false;
        };
        let Some(hwnd) = window(&mut state, title) else {
            return false;
        };
        if state.bar.as_ref() == Some(bar) {
            return true;
        }
        let Ok(menu) = build(bar) else {
            return false;
        };
        // SAFETY: `hwnd` is a live window of this process, called on its
        // thread (the interface's); the menu replaces the old, which is
        // destroyed after; the subclass only reads messages.
        unsafe {
            let old = GetMenu(hwnd);
            if SetMenu(hwnd, Some(menu)).is_err() {
                let _ = DestroyMenu(menu);
                return false;
            }
            if !old.is_invalid() {
                let _ = DestroyMenu(old);
            }
            if !state.subclassed {
                state.subclassed =
                    SetWindowSubclass(hwnd, Some(menu_proc), SUBCLASS_ID, 0).as_bool();
            }
            let _ = DrawMenuBar(hwnd);
        }
        state.bar = Some(bar.clone());
        true
    }

    pub fn remove_menu_bar(title: &str) {
        let Ok(mut state) = STATE.lock() else {
            return;
        };
        if state.bar.is_none() {
            return;
        }
        let Some(hwnd) = window(&mut state, title) else {
            return;
        };
        // SAFETY: as in `set_menu_bar`.
        unsafe {
            let old = GetMenu(hwnd);
            let _ = SetMenu(hwnd, None);
            if !old.is_invalid() {
                let _ = DestroyMenu(old);
            }
        }
        state.bar = None;
    }

    pub fn ask(owner: &str, caption: &str, text: &str) -> Option<Answer> {
        let hwnd = STATE
            .lock()
            .ok()
            .and_then(|mut s| window(&mut s, owner))
            .unwrap_or_default();
        let (caption, text) = (wide(caption), wide(text));
        // SAFETY: both strings are null-terminated and outlive the call;
        // the owner is a live window or none.
        let r = unsafe {
            MessageBoxW(
                Some(hwnd),
                PCWSTR(text.as_ptr()),
                PCWSTR(caption.as_ptr()),
                MB_YESNOCANCEL | MB_ICONWARNING | MB_SETFOREGROUND,
            )
        };
        Some(match r {
            IDYES => Answer::Yes,
            IDNO => Answer::No,
            x if x == IDCANCEL => Answer::Cancel,
            _ => Answer::Cancel,
        })
    }
}

#[cfg(not(windows))]
mod imp {
    use super::{Answer, MenuBar};

    pub fn set_wake(_: Box<dyn Fn() + Send + Sync>) {}
    pub fn take_commands() -> Vec<u32> {
        Vec::new()
    }
    pub fn set_menu_bar(_: &str, _: &MenuBar) -> bool {
        false
    }
    pub fn remove_menu_bar(_: &str) {}
    pub fn ask(_: &str, _: &str, _: &str) -> Option<Answer> {
        None
    }
}
