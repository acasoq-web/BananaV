//! Native title-bar moves of dockable windows.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_ESCAPE};
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, WM_CANCELMODE, WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_MOVING, WM_NCDESTROY,
};

#[derive(Clone, Copy, Debug)]
pub struct WindowMove {
    pub id: usize,
    pub position: Option<(i32, i32)>,
    pub ctrl: bool,
    pub finished: bool,
}

#[derive(Default)]
struct Moves {
    moving: HashSet<isize>,
    pending: HashMap<usize, WindowMove>,
}

static MOVES: Mutex<Option<Moves>> = Mutex::new(None);
const SUBCLASS_ID: usize = 0x42_56_44_4B;

#[allow(unsafe_code)]
unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _subclass: usize,
    id: usize,
) -> LRESULT {
    let handle = hwnd.0 as isize;
    let mut wake = false;
    {
        let mut guard = MOVES.lock().unwrap_or_else(|e| e.into_inner());
        let moves = guard.get_or_insert_with(Moves::default);
        match msg {
            WM_ENTERSIZEMOVE => {
                moves.moving.remove(&handle);
            }
            WM_MOVING => {
                moves.moving.insert(handle);
                moves.pending.insert(id, event(id, false, false));
                wake = true;
            }
            WM_EXITSIZEMOVE if moves.moving.remove(&handle) => {
                // Escape or cancellation must not dock the window.
                let cancelled = unsafe { GetAsyncKeyState(i32::from(VK_ESCAPE.0)) < 0 }
                    || crate::main_button_down();
                moves.pending.insert(id, event(id, true, cancelled));
                wake = true;
            }
            WM_CANCELMODE if moves.moving.remove(&handle) => {
                moves.pending.insert(id, event(id, true, true));
                wake = true;
            }
            WM_NCDESTROY => {
                moves.moving.remove(&handle);
            }
            _ => {}
        }
    }
    if wake {
        crate::wake();
    }
    // SAFETY: the arguments are those supplied to this subclass procedure.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

#[allow(unsafe_code)]
fn event(id: usize, finished: bool, cancelled: bool) -> WindowMove {
    let mut point = POINT::default();
    // SAFETY: these are plain input-state queries and `point` is writable.
    let position =
        (!cancelled && unsafe { GetCursorPos(&mut point) }.is_ok()).then_some((point.x, point.y));
    let ctrl = unsafe { GetAsyncKeyState(i32::from(VK_CONTROL.0)) < 0 };
    WindowMove {
        id,
        position,
        ctrl,
        finished,
    }
}

/// Watch a window owned by this process. Call on the window's UI thread.
#[allow(unsafe_code)]
pub fn watch_window_moves(handle: isize, id: usize) -> bool {
    let hwnd = HWND(handle as *mut _);
    // SAFETY: callers supply a live window belonging to this UI thread.
    unsafe { SetWindowSubclass(hwnd, Some(window_proc), SUBCLASS_ID, id) }.as_bool()
}

/// Moves since the previous frame, with the most recent event per window.
pub fn window_moves() -> Vec<WindowMove> {
    let mut guard = MOVES.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .get_or_insert_with(Moves::default)
        .pending
        .drain()
        .map(|(_, event)| event)
        .collect()
}
