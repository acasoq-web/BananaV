//! X11, through libX11 and libXrandr loaded at run time (as the window
//! library loads them): the mouse and the keypad outside BananaV's windows,
//! the screen's pixels, the displays, the active window, the owners of
//! dialog windows and the windows plug-ins' editors live in. BananaV's windows are X11 ones under Wayland too
//! (XWayland), unless `BANANAV_WAYLAND` asks for Wayland's own; without an
//! X server these give nothing.
//!
//! One connection of BananaV's own, used under a lock: X calls made from
//! one thread at a time.

use std::collections::HashMap;
use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_ulong, c_void};
use std::ptr;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use x11_dl::xlib::{self, Display, Window, Xlib};
use x11_dl::xrandr::Xrandr;

struct X {
    lib: Xlib,
    randr: Option<Xrandr>,
    display: *mut Display,
    root: Window,
    atoms: HashMap<&'static str, c_ulong>,
    /// The mouse is held for the eyedropper (see [`capture_mouse`]).
    grabbed: bool,
    /// The eyedropper's cursor (0 until made).
    cross: c_ulong,
    /// The plug-ins' windows: what happened to them.
    plugin_windows: HashMap<Window, PluginNote>,
    /// The plug-in editors' child windows made by [`open_embedded_window`]:
    /// their place and size, the rectangles menus cut out of their shape
    /// (relative to the child), and whether they are parked out of the
    /// parent's clip area (only when there is no Shape extension).
    embedded_windows: HashMap<Window, EmbeddedPlace>,
    /// The X server has the Shape extension.
    shape: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct EmbeddedPlace {
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    cover: Vec<[i32; 4]>,
    parked: bool,
}

impl EmbeddedPlace {
    fn at(&self) -> (i32, i32) {
        if self.parked {
            (-self.w - 1, self.y)
        } else {
            (self.x, self.y)
        }
    }
}

/// One rectangle of the X Shape extension (`XRectangle`, shape.h).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct XRectangle {
    x: i16,
    y: i16,
    width: u16,
    height: u16,
}

/// The X Shape calls used to cut menus out of an editor's child window, from
/// `libXext` loaded at run time.
struct XShape {
    _library: libloading::Library,
    query_extension: unsafe extern "C" fn(*mut Display, *mut c_int, *mut c_int) -> c_int,
    combine_rectangles: unsafe extern "C" fn(
        *mut Display,
        Window,
        c_int,
        c_int,
        c_int,
        *mut XRectangle,
        c_int,
        c_int,
        c_int,
    ),
    /// Read by the tests to check the shape cut out.
    #[cfg_attr(not(test), allow(dead_code))]
    get_rectangles: unsafe extern "C" fn(
        *mut Display,
        Window,
        c_int,
        *mut c_int,
        *mut c_int,
    ) -> *mut XRectangle,
}

fn xshape() -> Option<&'static XShape> {
    static SHAPE: OnceLock<Option<XShape>> = OnceLock::new();
    SHAPE
        .get_or_init(|| {
            // SAFETY: dlopen of a system library; its symbols are copied out as
            // plain function pointers while the library stays alive here.
            let lib = unsafe { libloading::Library::new("libXext.so.6") }
                .or_else(|_| unsafe { libloading::Library::new("libXext.so") })
                .ok()?;
            // SAFETY: each symbol's type is the Shape extension's declaration
            // (shape.h).
            unsafe {
                Some(XShape {
                    query_extension: *lib
                        .get::<unsafe extern "C" fn(*mut Display, *mut c_int, *mut c_int) -> c_int>(
                            b"XShapeQueryExtension\0",
                        )
                        .ok()?,
                    combine_rectangles: *lib
                        .get::<unsafe extern "C" fn(
                            *mut Display,
                            Window,
                            c_int,
                            c_int,
                            c_int,
                            *mut XRectangle,
                            c_int,
                            c_int,
                            c_int,
                        )>(b"XShapeCombineRectangles\0")
                        .ok()?,
                    get_rectangles: *lib
                        .get::<unsafe extern "C" fn(
                            *mut Display,
                            Window,
                            c_int,
                            *mut c_int,
                            *mut c_int,
                        ) -> *mut XRectangle>(b"XShapeGetRectangles\0")
                        .ok()?,
                    _library: lib,
                })
            }
        })
        .as_ref()
}

/// Shape rectangle kinds and combine operations (shape.h).
const SHAPE_BOUNDING: c_int = 0;
const SHAPE_INPUT: c_int = 2;
const SHAPE_SET: c_int = 0;
const SHAPE_SUBTRACT: c_int = 3;
const SHAPE_UNSORTED: c_int = 0;

/// What happened to a plug-in's window since its owner last looked.
#[derive(Debug, Default)]
pub(crate) struct PluginNote {
    pub(crate) closed: bool,
    pub(crate) resized: Option<(i32, i32)>,
    /// Its size as last set or seen (a move is no resize).
    size: (i32, i32),
    resizable: bool,
}

// SAFETY: the connection is only used under the lock, by one thread at a
// time.
unsafe impl Send for X {}

/// The connection, when there is an X server.
fn x() -> Option<MutexGuard<'static, X>> {
    static X11: OnceLock<Option<Mutex<X>>> = OnceLock::new();
    X11.get_or_init(connect).as_ref()?.lock().ok()
}

/// This connection's display, for [`x_error_handler`].
static OUR_DISPLAY: AtomicPtr<Display> = AtomicPtr::new(ptr::null_mut());

/// The handler installed before ours (the window library's, when it runs on
/// X11).
#[allow(clippy::type_complexity)]
static PREVIOUS_HANDLER: Mutex<
    Option<unsafe extern "C" fn(*mut Display, *mut xlib::XErrorEvent) -> c_int>,
> = Mutex::new(None);

/// `XSetErrorHandler` is process-wide, not per display. Errors on BananaV's
/// own connection (a window gone between two calls: BadWindow, as when an
/// editor window closes) are left out. Other connections' errors (the
/// window library's) go to the handler that was there before.
unsafe extern "C" fn x_error_handler(
    display: *mut Display,
    event: *mut xlib::XErrorEvent,
) -> c_int {
    if display == OUR_DISPLAY.load(Ordering::Relaxed) {
        return 0;
    }
    let previous = PREVIOUS_HANDLER.lock().ok().and_then(|p| *p);
    match previous {
        // SAFETY: the earlier handler's own signature.
        Some(f) => unsafe { f(display, event) },
        None => 0,
    }
}

fn connect() -> Option<Mutex<X>> {
    std::env::var_os("DISPLAY")?;
    let lib = Xlib::open().ok()?;
    // SAFETY: plain Xlib calls on a connection opened here.
    unsafe {
        let display = (lib.XOpenDisplay)(ptr::null());
        if display.is_null() {
            return None;
        }
        // Xlib's own handler ends the process on an error: ours stays
        // installed for our connection and passes the window library's
        // errors (other displays) to the handler already there.
        OUR_DISPLAY.store(display, Ordering::Relaxed);
        let ours: unsafe extern "C" fn(*mut Display, *mut xlib::XErrorEvent) -> c_int =
            x_error_handler;
        let before = (lib.XSetErrorHandler)(Some(ours));
        if let Some(before) = before
            && !std::ptr::fn_addr_eq(before, ours)
            && let Ok(mut previous) = PREVIOUS_HANDLER.lock()
        {
            *previous = Some(before);
        }
        let root = (lib.XDefaultRootWindow)(display);
        let (mut event_base, mut error_base) = (0, 0);
        let shape = xshape().is_some_and(|shape| {
            (shape.query_extension)(display, &mut event_base, &mut error_base) != 0
        });
        Some(Mutex::new(X {
            randr: Xrandr::open().ok(),
            lib,
            display,
            root,
            atoms: HashMap::new(),
            grabbed: false,
            cross: 0,
            plugin_windows: HashMap::new(),
            embedded_windows: HashMap::new(),
            shape,
        }))
    }
}

impl X {
    fn atom(&mut self, name: &'static str) -> c_ulong {
        if let Some(&a) = self.atoms.get(name) {
            return a;
        }
        let Ok(c) = CString::new(name) else {
            return 0;
        };
        // SAFETY: an open connection and a NUL-terminated name.
        let a = unsafe { (self.lib.XInternAtom)(self.display, c.as_ptr(), xlib::False) };
        self.atoms.insert(name, a);
        a
    }

    /// A window property: its item size in bits, item count and bytes (as
    /// Xlib gives them: a `long` for each 32-bit item).
    fn property(
        &mut self,
        w: Window,
        atom: c_ulong,
        kind: c_ulong,
    ) -> Option<(c_int, usize, Vec<u8>)> {
        let (mut actual, mut format, mut items, mut after) = (0, 0, 0, 0);
        let mut data: *mut u8 = ptr::null_mut();
        // SAFETY: Xlib fills the out arguments; its data is copied, then
        // freed.
        unsafe {
            let r = (self.lib.XGetWindowProperty)(
                self.display,
                w,
                atom,
                0,
                4096,
                xlib::False,
                kind,
                &mut actual,
                &mut format,
                &mut items,
                &mut after,
                &mut data,
            );
            if r != xlib::Success as c_int || data.is_null() {
                return None;
            }
            let size = match format {
                32 => std::mem::size_of::<c_ulong>(),
                16 => 2,
                _ => 1,
            };
            let bytes = std::slice::from_raw_parts(data, items as usize * size).to_vec();
            (self.lib.XFree)(data.cast());
            (actual != 0).then_some((format, items as usize, bytes))
        }
    }

    /// A window property of 32-bit items (windows, cardinals).
    fn cardinals(&mut self, w: Window, name: &'static str) -> Vec<c_ulong> {
        let atom = self.atom(name);
        match self.property(w, atom, xlib::AnyPropertyType as c_ulong) {
            Some((32, _, bytes)) => bytes
                .as_chunks::<{ std::mem::size_of::<c_ulong>() }>()
                .0
                .iter()
                .map(|b| c_ulong::from_ne_bytes(*b))
                .collect(),
            _ => Vec::new(),
        }
    }

    /// A window's title (`_NET_WM_NAME`, else `WM_NAME`).
    fn title(&mut self, w: Window) -> Option<String> {
        let (name, utf8) = (self.atom("_NET_WM_NAME"), self.atom("UTF8_STRING"));
        if let Some((8, _, bytes)) = self.property(w, name, utf8) {
            return Some(String::from_utf8_lossy(&bytes).into_owned());
        }
        let mut raw: *mut c_char = ptr::null_mut();
        // SAFETY: Xlib fills `raw` (freed below) or leaves it null.
        unsafe {
            if (self.lib.XFetchName)(self.display, w, &mut raw) == 0 || raw.is_null() {
                return None;
            }
            let t = CStr::from_ptr(raw).to_string_lossy().into_owned();
            (self.lib.XFree)(raw.cast());
            Some(t)
        }
    }

    /// This process's top-level windows: (window, title).
    fn own_windows(&mut self) -> Vec<(Window, String)> {
        let pid = std::process::id() as c_ulong;
        let root = self.root;
        let mut out = Vec::new();
        for w in self.cardinals(root, "_NET_CLIENT_LIST") {
            if self.cardinals(w, "_NET_WM_PID").first() == Some(&pid)
                && let Some(t) = self.title(w)
            {
                out.push((w, t));
            }
        }
        out
    }

    /// The pointer: where it is on the screen and the buttons' state.
    fn pointer(&self) -> Option<(i32, i32, c_uint)> {
        let (mut root, mut child) = (0, 0);
        let (mut rx, mut ry, mut wx, mut wy, mut mask) = (0, 0, 0, 0, 0);
        // SAFETY: an open connection; Xlib fills the out arguments.
        let ok = unsafe {
            (self.lib.XQueryPointer)(
                self.display,
                self.root,
                &mut root,
                &mut child,
                &mut rx,
                &mut ry,
                &mut wx,
                &mut wy,
                &mut mask,
            )
        };
        (ok != 0).then_some((rx, ry, mask))
    }
}

/// The GLX calls needed to release a context that another library (a
/// plug-in's editor) left current on this thread: wgpu's OpenGL backend is
/// pure EGL, and libglvnd tags a thread's current context with the API that
/// made it current (GLX or EGL), refusing `eglMakeCurrent` over a GLX one.
/// Loaded from `libGL.so.1` at run time, once.
struct Glx {
    _library: libloading::Library,
    get_current_context: unsafe extern "C" fn() -> *mut c_void,
    get_current_display: unsafe extern "C" fn() -> *mut c_void,
    make_current: unsafe extern "C" fn(*mut c_void, c_ulong, *mut c_void) -> c_int,
}

fn glx() -> Option<&'static Glx> {
    static GLX: OnceLock<Option<Glx>> = OnceLock::new();
    GLX.get_or_init(|| {
        // SAFETY: dlopen of a system library; its symbols are copied out as
        // plain function pointers while the library stays alive here.
        let lib = unsafe { libloading::Library::new("libGL.so.1") }.ok()?;
        // SAFETY: each symbol's type is GLX's own declaration (glx.h).
        unsafe {
            let get_current_context = *lib
                .get::<unsafe extern "C" fn() -> *mut c_void>(b"glXGetCurrentContext\0")
                .ok()?;
            let get_current_display = *lib
                .get::<unsafe extern "C" fn() -> *mut c_void>(b"glXGetCurrentDisplay\0")
                .ok()?;
            let make_current = *lib
                .get::<unsafe extern "C" fn(*mut c_void, c_ulong, *mut c_void) -> c_int>(
                    b"glXMakeCurrent\0",
                )
                .ok()?;
            Some(Glx {
                _library: lib,
                get_current_context,
                get_current_display,
                make_current,
            })
        }
    })
    .as_ref()
}

/// Releases a GLX context that is current on this thread, if any: a
/// plug-in's editor may leave its own GLX context current after it attaches
/// or draws, and wgpu's EGL backend then cannot bind its own on this
/// thread. Returns whether one was released.
pub fn release_glx_context() -> bool {
    let Some(glx) = glx() else {
        return false;
    };
    // SAFETY: plain GLX "unbind" calls: the display is the current
    // context's own, and no context/drawable is bound afterwards.
    unsafe {
        if (glx.get_current_context)().is_null() {
            return false;
        }
        let display = (glx.get_current_display)();
        if display.is_null() {
            return false;
        }
        (glx.make_current)(display, 0, ptr::null_mut()) != 0
    }
}

pub fn cursor() -> Option<(i32, i32)> {
    x()?.pointer().map(|(x, y, _)| (x, y))
}

pub fn main_button_down() -> bool {
    let Some(mut x) = x() else {
        return false;
    };
    // X maps the buttons itself: the first is the main one, swapped or not.
    let down = x
        .pointer()
        .is_some_and(|(_, _, mask)| mask & xlib::Button1Mask != 0);
    if down && x.grabbed {
        // The eyedropper's click ends the hold, as on Windows.
        // SAFETY: an open connection that holds the pointer.
        unsafe {
            (x.lib.XUngrabPointer)(x.display, xlib::CurrentTime);
            (x.lib.XFlush)(x.display);
        }
        x.grabbed = false;
    }
    down
}

pub fn numpad_down(c: char) -> bool {
    use x11_dl::keysym::*;
    let sym = match c {
        '0'..='9' => XK_KP_0 + (c as u32 - '0' as u32),
        '*' => XK_KP_Multiply,
        '+' => XK_KP_Add,
        '-' => XK_KP_Subtract,
        '.' => XK_KP_Decimal,
        '/' => XK_KP_Divide,
        _ => return false,
    };
    let Some(x) = x() else {
        return false;
    };
    let mut keys = [0u8; 32];
    // SAFETY: an open connection; the keymap is 32 bytes.
    let code = unsafe {
        let code = (x.lib.XKeysymToKeycode)(x.display, sym as c_ulong);
        (x.lib.XQueryKeymap)(x.display, keys.as_mut_ptr().cast::<c_char>());
        code as usize
    };
    code != 0 && keys[code / 8] & (1 << (code % 8)) != 0
}

/// A channel of a pixel as 8 bits, from its mask.
fn channel(pixel: c_ulong, mask: c_ulong) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let bits = (mask >> shift).count_ones();
    let v = (pixel & mask) >> shift;
    if bits >= 8 {
        (v >> (bits - 8)) as u8
    } else {
        // Fewer bits (16-bit screens): spread over the 8.
        ((v << (8 - bits)) | (v >> (2 * bits).saturating_sub(8))) as u8
    }
}

pub fn screen_color(px: i32, py: i32) -> Option<[u8; 3]> {
    let x = x()?;
    // SAFETY: an open connection; the image (one pixel inside the screen)
    // is freed with its own function.
    unsafe {
        let screen = (x.lib.XDefaultScreen)(x.display);
        let (w, h) = (
            (x.lib.XDisplayWidth)(x.display, screen),
            (x.lib.XDisplayHeight)(x.display, screen),
        );
        if px < 0 || py < 0 || px >= w || py >= h {
            return None;
        }
        let img = (x.lib.XGetImage)(x.display, x.root, px, py, 1, 1, !0, xlib::ZPixmap);
        if img.is_null() {
            return None;
        }
        let pixel = (*img).funcs.get_pixel.map(|get| get(img, 0, 0));
        let rgb = pixel.map(|p| {
            [
                channel(p, (*img).red_mask),
                channel(p, (*img).green_mask),
                channel(p, (*img).blue_mask),
            ]
        });
        if let Some(destroy) = (*img).funcs.destroy_image {
            destroy(img);
        }
        rgb
    }
}

/// Holds the pointer until the next click (or [`release_mouse`]): the click
/// acts on no window, while [`main_button_down`] still sees it. The cursor
/// is a cross meanwhile.
pub fn capture_mouse(_title: &str) -> bool {
    let Some(mut x) = x() else {
        return false;
    };
    // XC_crosshair.
    const CROSSHAIR: c_uint = 34;
    let events =
        (xlib::ButtonPressMask | xlib::ButtonReleaseMask | xlib::PointerMotionMask) as c_uint;
    // SAFETY: an open connection; the pointer is held by this connection.
    let r = unsafe {
        if x.cross == 0 {
            x.cross = (x.lib.XCreateFontCursor)(x.display, CROSSHAIR);
        }
        let r = (x.lib.XGrabPointer)(
            x.display,
            x.root,
            xlib::False,
            events,
            xlib::GrabModeAsync,
            xlib::GrabModeAsync,
            0,
            x.cross,
            xlib::CurrentTime,
        );
        (x.lib.XFlush)(x.display);
        r
    };
    x.grabbed = r == xlib::GrabSuccess;
    x.grabbed
}

pub fn release_mouse() {
    let Some(mut x) = x() else {
        return;
    };
    if x.grabbed {
        // SAFETY: an open connection that holds the pointer.
        unsafe {
            (x.lib.XUngrabPointer)(x.display, xlib::CurrentTime);
            (x.lib.XFlush)(x.display);
        }
        x.grabbed = false;
    }
}

pub fn app_is_active() -> Option<bool> {
    let mut x = x()?;
    let root = x.root;
    let active = *x.cardinals(root, "_NET_ACTIVE_WINDOW").first()?;
    if active == 0 {
        return Some(false);
    }
    let pid = x.cardinals(active, "_NET_WM_PID");
    Some(pid.first() == Some(&(std::process::id() as c_ulong)))
}

/// Makes the windows titled `child` transient for the one titled `owner`:
/// window managers keep them in front of it, minimize them with it and
/// leave them out of the taskbar.
pub fn set_owner(child: &str, owner: &str) -> bool {
    let Some(mut x) = x() else {
        // No X server: the window manager places them as it likes.
        return true;
    };
    let windows = x.own_windows();
    let Some(&(main, _)) = windows.iter().find(|(_, t)| t == owner) else {
        return false;
    };
    let mut exists = false;
    for &(w, ref title) in &windows {
        if title != child || w == main {
            continue;
        }
        exists = true;
        let mut now: Window = 0;
        // SAFETY: an open connection and live windows of this process.
        unsafe {
            (x.lib.XGetTransientForHint)(x.display, w, &mut now);
            if now != main {
                (x.lib.XSetTransientForHint)(x.display, w, main);
                (x.lib.XFlush)(x.display);
            }
        }
    }
    exists
}

impl X {
    /// A fixed-size window keeps `w` × `h` (the window manager offers no
    /// resizing).
    fn fix_size(&self, window: Window, w: i32, h: i32) {
        // SAFETY: an open connection; the hints are freed after use.
        unsafe {
            let hints = (self.lib.XAllocSizeHints)();
            if hints.is_null() {
                return;
            }
            // PMinSize | PMaxSize.
            (*hints).flags = (1 << 4) | (1 << 5);
            (*hints).min_width = w;
            (*hints).max_width = w;
            (*hints).min_height = h;
            (*hints).max_height = h;
            (self.lib.XSetWMNormalHints)(self.display, window, hints);
            (self.lib.XFree)(hints.cast());
        }
    }

    /// Reads the events waiting on the connection: the plug-ins' windows
    /// closed by their button or resized by the user (others are left
    /// out: nothing else here asks for events).
    fn plugin_events(&mut self) {
        let delete = self.atom("WM_DELETE_WINDOW") as std::ffi::c_long;
        // SAFETY: an open connection; each event is read whole.
        unsafe {
            while (self.lib.XPending)(self.display) > 0 {
                let mut e: xlib::XEvent = std::mem::zeroed();
                (self.lib.XNextEvent)(self.display, &mut e);
                match e.get_type() {
                    xlib::ClientMessage => {
                        let m = e.client_message;
                        if m.data.get_long(0) == delete
                            && let Some(n) = self.plugin_windows.get_mut(&m.window)
                        {
                            n.closed = true;
                        }
                    }
                    xlib::ConfigureNotify => {
                        let c = e.configure;
                        if let Some(n) = self.plugin_windows.get_mut(&c.window)
                            && n.size != (c.width, c.height)
                        {
                            n.size = (c.width, c.height);
                            n.resized = Some(n.size);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
}

/// A child window of `parent` (BananaV's FX window) for a plug-in's editor,
/// at `at_x`, `at_y` in its client area, `w` × `h` pixels big.
pub(crate) fn open_embedded_window(
    parent: Window,
    at_x: i32,
    at_y: i32,
    w: i32,
    h: i32,
) -> Option<Window> {
    if parent == 0 {
        return None;
    }
    let mut x = x()?;
    let (w, h) = (w.max(1), h.max(1));
    // SAFETY: an open connection; the parent is the FX window (a window
    // library's, checked live by the window library's own window).
    let window = unsafe {
        let screen = (x.lib.XDefaultScreen)(x.display);
        let black = (x.lib.XBlackPixel)(x.display, screen);
        let w = (x.lib.XCreateSimpleWindow)(
            x.display,
            parent,
            at_x,
            at_y,
            w as c_uint,
            h as c_uint,
            0,
            black,
            black,
        );
        if w != 0 {
            (x.lib.XFlush)(x.display);
        }
        w
    };
    if window == 0 {
        return None;
    }
    x.embedded_windows.insert(
        window,
        EmbeddedPlace {
            x: at_x,
            y: at_y,
            w,
            h,
            cover: Vec::new(),
            parked: false,
        },
    );
    Some(window)
}

fn shape_rect([x, y, w, h]: [i32; 4]) -> XRectangle {
    XRectangle {
        x: x.clamp(0, i32::from(i16::MAX)) as i16,
        y: y.clamp(0, i32::from(i16::MAX)) as i16,
        width: w.clamp(0, i32::from(u16::MAX)) as u16,
        height: h.clamp(0, i32::from(u16::MAX)) as u16,
    }
}

/// Puts the child at its saved place and size (or parked, without the Shape
/// extension), and cuts its covered rectangles out of its shape.
fn apply_embedded(x: &mut X, window: Window, place: &EmbeddedPlace) {
    let (at_x, at_y) = place.at();
    let (w, h) = (place.w.max(1), place.h.max(1));
    let shape = if x.shape { xshape() } else { None };
    // SAFETY: an open connection and a window made here; the rectangles
    // outlive each call.
    unsafe {
        (x.lib.XMoveResizeWindow)(x.display, window, at_x, at_y, w as c_uint, h as c_uint);
        if let Some(shape) = shape {
            for kind in [SHAPE_BOUNDING, SHAPE_INPUT] {
                let mut full = shape_rect([0, 0, w, h]);
                (shape.combine_rectangles)(
                    x.display,
                    window,
                    kind,
                    0,
                    0,
                    &mut full,
                    1,
                    SHAPE_SET,
                    SHAPE_UNSORTED,
                );
                for &rect in &place.cover {
                    let mut cut = shape_rect(rect);
                    if cut.width > 0 && cut.height > 0 {
                        (shape.combine_rectangles)(
                            x.display,
                            window,
                            kind,
                            0,
                            0,
                            &mut cut,
                            1,
                            SHAPE_SUBTRACT,
                            SHAPE_UNSORTED,
                        );
                    }
                }
            }
        }
        (x.lib.XFlush)(x.display);
    }
}

pub(crate) fn place_embedded_window(window: Window, at_x: i32, at_y: i32, w: i32, h: i32) {
    let Some(mut x) = x() else {
        return;
    };
    let Some(place) = x.embedded_windows.get_mut(&window) else {
        return;
    };
    place.x = at_x;
    place.y = at_y;
    place.w = w.max(1);
    place.h = h.max(1);
    let place = place.clone();
    apply_embedded(&mut x, window, &place);
}

pub(crate) fn resize_embedded_window(window: Window, w: i32, h: i32) {
    let Some(mut x) = x() else {
        return;
    };
    let Some(place) = x.embedded_windows.get_mut(&window) else {
        return;
    };
    place.w = w.max(1);
    place.h = h.max(1);
    let place = place.clone();
    apply_embedded(&mut x, window, &place);
}

/// Keeps `rects` (relative to the child window, in its own pixels) clear of
/// the editor: the Shape extension cuts them out of the mapped child (both
/// its drawing and its input, so the egui menu shows and takes clicks), and
/// the rest of the editor stays visible. Without the Shape extension the
/// whole child is parked offscreen while any rectangle is covered.
pub(crate) fn cover_embedded_window(window: Window, rects: &[[i32; 4]]) {
    let Some(mut x) = x() else {
        return;
    };
    let shape = x.shape;
    let Some(place) = x.embedded_windows.get_mut(&window) else {
        return;
    };
    let (w, h) = (place.w.max(1), place.h.max(1));
    let mut cover = Vec::new();
    for &[rx, ry, rw, rh] in rects {
        if rw <= 0 || rh <= 0 {
            continue;
        }
        let x0 = rx.clamp(0, w);
        let y0 = ry.clamp(0, h);
        let x1 = rx.saturating_add(rw).clamp(0, w);
        let y1 = ry.saturating_add(rh).clamp(0, h);
        if x1 > x0 && y1 > y0 {
            cover.push([x0, y0, x1 - x0, y1 - y0]);
        }
    }
    cover.sort_unstable();
    cover.dedup();
    if place.cover == cover {
        return;
    }
    place.cover = cover;
    place.parked = !shape && !place.cover.is_empty();
    let place = place.clone();
    apply_embedded(&mut x, window, &place);
}

pub(crate) fn show_embedded_window(window: Window, on: bool) {
    let Some(x) = x() else {
        return;
    };
    if !x.embedded_windows.contains_key(&window) {
        return;
    }
    // SAFETY: an open connection and a window made here.
    unsafe {
        if on {
            (x.lib.XMapWindow)(x.display, window);
        } else {
            (x.lib.XUnmapWindow)(x.display, window);
        }
        (x.lib.XFlush)(x.display);
    }
}

pub(crate) fn embedded_window_alive(window: Window) -> bool {
    let Some(x) = x() else {
        return false;
    };
    if !x.embedded_windows.contains_key(&window) {
        return false;
    }
    let mut attrs: xlib::XWindowAttributes = unsafe { std::mem::zeroed() };
    // SAFETY: an open connection; the attributes are filled by Xlib.
    unsafe { (x.lib.XGetWindowAttributes)(x.display, window, &mut attrs) != 0 }
}

pub(crate) fn close_embedded_window(window: Window) {
    let Some(mut x) = x() else {
        return;
    };
    if x.embedded_windows.remove(&window).is_none() {
        return;
    }
    // SAFETY: an open connection and a window made here (already gone when
    // its parent went: the error is left out by our handler).
    unsafe {
        (x.lib.XDestroyWindow)(x.display, window);
        (x.lib.XFlush)(x.display);
    }
}

/// This process's top-level window titled `title`: from the window manager's
/// client list, or (without one) from the root window's children.
pub fn find_window(title: &str) -> Option<Window> {
    let mut x = x()?;
    if let Some(&(w, _)) = x.own_windows().iter().find(|(_, t)| t == title) {
        return Some(w);
    }
    let mut root_out: Window = 0;
    let mut parent_out: Window = 0;
    let mut children: *mut Window = ptr::null_mut();
    let mut count: c_uint = 0;
    // SAFETY: an open connection; the children list is freed below.
    let ok = unsafe {
        (x.lib.XQueryTree)(
            x.display,
            x.root,
            &mut root_out,
            &mut parent_out,
            &mut children,
            &mut count,
        )
    };
    if ok == 0 || children.is_null() {
        return None;
    }
    let list = unsafe { std::slice::from_raw_parts(children, count as usize) }.to_vec();
    // SAFETY: the list Xlib allocated.
    unsafe { (x.lib.XFree)(children.cast()) };
    list.into_iter()
        .find(|&w| x.title(w).as_deref() == Some(title))
}

/// A top-level window for a plug-in's editor, `w` × `h`, titled `title`:
/// transient for BananaV's active window, its close button noted (not
/// obeyed: its owner closes it), resizable or not. Not shown yet.
pub(crate) fn open_plugin_window(title: &str, w: i32, h: i32, resizable: bool) -> Option<Window> {
    let mut x = x()?;
    let (w, h) = (w.max(1), h.max(1));
    let root = x.root;
    let owner = x
        .cardinals(root, "_NET_ACTIVE_WINDOW")
        .first()
        .copied()
        .filter(|&a| {
            a != 0
                && x.cardinals(a, "_NET_WM_PID").first() == Some(&(std::process::id() as c_ulong))
        });
    let (net_name, utf8, pid_atom) = (
        x.atom("_NET_WM_NAME"),
        x.atom("UTF8_STRING"),
        x.atom("_NET_WM_PID"),
    );
    let mut delete = x.atom("WM_DELETE_WINDOW");
    // SAFETY: an open connection; the strings and values outlive the
    // calls.
    let window = unsafe {
        let screen = (x.lib.XDefaultScreen)(x.display);
        let black = (x.lib.XBlackPixel)(x.display, screen);
        let window = (x.lib.XCreateSimpleWindow)(
            x.display,
            root,
            0,
            0,
            w as c_uint,
            h as c_uint,
            0,
            black,
            black,
        );
        if window == 0 {
            return None;
        }
        if let Ok(c) = CString::new(title.replace('\0', "")) {
            (x.lib.XStoreName)(x.display, window, c.as_ptr());
        }
        (x.lib.XChangeProperty)(
            x.display,
            window,
            net_name,
            utf8,
            8,
            xlib::PropModeReplace,
            title.as_ptr(),
            title.len() as c_int,
        );
        let pid = std::process::id() as c_ulong;
        (x.lib.XChangeProperty)(
            x.display,
            window,
            pid_atom,
            xlib::XA_CARDINAL,
            32,
            xlib::PropModeReplace,
            (&pid as *const c_ulong).cast(),
            1,
        );
        (x.lib.XSetWMProtocols)(x.display, window, &mut delete, 1);
        (x.lib.XSelectInput)(x.display, window, xlib::StructureNotifyMask);
        if let Some(o) = owner {
            (x.lib.XSetTransientForHint)(x.display, window, o);
        }
        window
    };
    if !resizable {
        x.fix_size(window, w, h);
    }
    x.plugin_windows.insert(
        window,
        PluginNote {
            size: (w, h),
            resizable,
            ..PluginNote::default()
        },
    );
    // SAFETY: an open connection.
    unsafe { (x.lib.XFlush)(x.display) };
    Some(window)
}

pub(crate) fn show_plugin_window(window: Window) {
    if let Some(x) = x() {
        // SAFETY: an open connection and a window made here.
        unsafe {
            (x.lib.XMapRaised)(x.display, window);
            (x.lib.XFlush)(x.display);
        }
    }
}

/// The plug-in asks for another size: the window takes it.
pub(crate) fn resize_plugin_window(window: Window, w: i32, h: i32) {
    let Some(mut x) = x() else {
        return;
    };
    let (w, h) = (w.max(1), h.max(1));
    let fixed = match x.plugin_windows.get_mut(&window) {
        Some(n) => {
            n.size = (w, h);
            !n.resizable
        }
        None => return,
    };
    if fixed {
        x.fix_size(window, w, h);
    }
    // SAFETY: an open connection and a window made here.
    unsafe {
        (x.lib.XResizeWindow)(x.display, window, w as c_uint, h as c_uint);
        (x.lib.XFlush)(x.display);
    }
}

/// What happened to plug-in window `window` (the events read first).
pub(crate) fn plugin_window_note<T: Default>(
    window: Window,
    look: impl FnOnce(&mut PluginNote) -> T,
) -> T {
    let Some(mut x) = x() else {
        return T::default();
    };
    x.plugin_events();
    x.plugin_windows
        .get_mut(&window)
        .map(look)
        .unwrap_or_default()
}

pub(crate) fn close_plugin_window(window: Window) {
    let Some(mut x) = x() else {
        return;
    };
    if x.plugin_windows.remove(&window).is_some() {
        // SAFETY: an open connection and a window made here.
        unsafe {
            (x.lib.XDestroyWindow)(x.display, window);
            (x.lib.XFlush)(x.display);
        }
    }
}

/// The character a keysym types (Latin-1, Unicode keysyms and the dead
/// accents).
fn keysym_char(sym: c_ulong) -> Option<char> {
    let c = match sym {
        0x20..=0x7e | 0xa0..=0xff => sym as u32,
        0x0100_0000..=0x0110_ffff => (sym - 0x0100_0000) as u32,
        0xfe50 => '`' as u32,
        0xfe51 => '´' as u32,
        0xfe52 => '^' as u32,
        0xfe53 => '~' as u32,
        0xfe54 => '¯' as u32,
        0xfe57 => '¨' as u32,
        0xfe58 => '°' as u32,
        0xfe5b => '¸' as u32,
        _ => return None,
    };
    char::from_u32(c).filter(|c| !c.is_control())
}

/// The character the key of this scan code (PC set 1, as Windows numbers
/// them) types in the user's layout: X numbers the keys 8 above Linux's
/// codes, which are those scan codes.
pub fn key_char(scancode: u32) -> Option<char> {
    if !(1..0x80).contains(&scancode) {
        return None;
    }
    let x = x()?;
    // SAFETY: an open connection; a plain lookup.
    let sym = unsafe { (x.lib.XkbKeycodeToKeysym)(x.display, (scancode + 8) as u8, 0, 0) };
    keysym_char(sym)
}

/// The scale X's resources set (`Xft.dpi`, 96 per 1).
fn resource_scale(x: &X) -> f32 {
    // SAFETY: an open connection; the string is Xlib's.
    let text = unsafe {
        let s = (x.lib.XResourceManagerString)(x.display);
        if s.is_null() {
            return 1.0;
        }
        CStr::from_ptr(s).to_string_lossy().into_owned()
    };
    text.lines()
        .find_map(|l| l.strip_prefix("Xft.dpi:"))
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|&dpi| dpi > 0.0)
        .map_or(1.0, |dpi| dpi / 96.0)
}

/// The displays, in RandR's order of outputs (the window library's order
/// too).
pub fn displays() -> Vec<super::Display> {
    let Some(x) = x() else {
        return Vec::new();
    };
    let Some(randr) = &x.randr else {
        return Vec::new();
    };
    let scale = resource_scale(&x);
    let mut out = Vec::new();
    // SAFETY: an open connection; every RandR structure got is freed with
    // its own function, and read within its counts.
    unsafe {
        let res = (randr.XRRGetScreenResourcesCurrent)(x.display, x.root);
        if res.is_null() {
            return out;
        }
        let primary = (randr.XRRGetOutputPrimary)(x.display, x.root);
        let outputs = std::slice::from_raw_parts((*res).outputs, (*res).noutput.max(0) as usize);
        let modes = std::slice::from_raw_parts((*res).modes, (*res).nmode.max(0) as usize);
        for &o in outputs {
            let info = (randr.XRRGetOutputInfo)(x.display, res, o);
            if info.is_null() {
                continue;
            }
            if (*info).connection as c_int == x11_dl::xrandr::RR_Connected && (*info).crtc != 0 {
                let crtc = (randr.XRRGetCrtcInfo)(x.display, res, (*info).crtc);
                if !crtc.is_null() {
                    let name = std::slice::from_raw_parts(
                        (*info).name.cast::<u8>(),
                        (*info).nameLen.max(0) as usize,
                    );
                    let hz = modes.iter().find(|m| m.id == (*crtc).mode).map_or(0, |m| {
                        let mut lines = m.vTotal as f64;
                        if m.modeFlags & x11_dl::xrandr::RR_DoubleScan as c_ulong != 0 {
                            lines *= 2.0;
                        }
                        if m.modeFlags & x11_dl::xrandr::RR_Interlace as c_ulong != 0 {
                            lines /= 2.0;
                        }
                        let total = m.hTotal as f64 * lines;
                        if total > 0.0 {
                            (m.dotClock as f64 / total).round() as u32
                        } else {
                            0
                        }
                    });
                    out.push(super::Display {
                        name: String::from_utf8_lossy(name).into_owned(),
                        x: (*crtc).x,
                        y: (*crtc).y,
                        width: (*crtc).width,
                        height: (*crtc).height,
                        hz,
                        primary: o == primary,
                        scale,
                    });
                    (randr.XRRFreeCrtcInfo)(crtc);
                }
            }
            (randr.XRRFreeOutputInfo)(info);
        }
        (randr.XRRFreeScreenResources)(res);
    }
    // Without a primary output set, the first display is.
    if !out.iter().any(|d| d.primary)
        && let Some(first) = out.first_mut()
    {
        first.primary = true;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixels_of_any_depth_give_8_bits() {
        assert_eq!(channel(0x00ff_8000, 0x00ff_0000), 0xff);
        assert_eq!(channel(0x00ff_8000, 0x0000_ff00), 0x80);
        // 5-6-5: full and half.
        assert_eq!(channel(0xf800, 0xf800), 0xff);
        assert_eq!(channel(0x0400, 0x07e0), 0x82);
    }

    #[test]
    fn keysyms_type_their_characters() {
        assert_eq!(keysym_char(0x5b), Some('['));
        assert_eq!(keysym_char(0xe7), Some('ç'));
        assert_eq!(keysym_char(0xfe51), Some('´'));
        assert_eq!(keysym_char(0x0100_20ac), Some('€'));
        assert_eq!(keysym_char(0xff0d), None);
    }

    /// With an X server (`xvfb-run` in the CI), every service answers.
    #[test]
    fn the_x_server_answers() {
        if std::env::var_os("DISPLAY").is_none() {
            return;
        }
        assert!(cursor().is_some());
        let d = displays();
        assert!(!d.is_empty(), "no display");
        assert!(d.iter().filter(|d| d.primary).count() == 1);
        let (cx, cy) = (d[0].x + 1, d[0].y + 1);
        assert!(screen_color(cx, cy).is_some());
        assert_eq!(screen_color(-5, -5), None);
        assert!(!numpad_down('5'));
        assert!(!main_button_down());
        assert!(key_char(0x1e).is_some_and(|c| c.eq_ignore_ascii_case(&'a')));
        assert!(capture_mouse("anything"));
        release_mouse();
    }

    #[test]
    fn releasing_glx_context_is_safe_without_one() {
        assert!(!release_glx_context());
    }

    /// GLX's calls to make a context current for the test (glx.h).
    struct GlxTest {
        _lib: libloading::Library,
        get_current_context: unsafe extern "C" fn() -> *mut c_void,
        choose_fb_config:
            unsafe extern "C" fn(*mut Display, c_int, *const c_int, *mut c_int) -> *mut *mut c_void,
        create_pbuffer: unsafe extern "C" fn(*mut Display, *mut c_void, *const c_int) -> c_ulong,
        create_new_context: unsafe extern "C" fn(
            *mut Display,
            *mut c_void,
            c_int,
            *mut c_void,
            c_int,
        ) -> *mut c_void,
        make_current: unsafe extern "C" fn(*mut Display, c_ulong, *mut c_void) -> c_int,
        destroy_context: unsafe extern "C" fn(*mut Display, *mut c_void),
        destroy_pbuffer: unsafe extern "C" fn(*mut Display, c_ulong),
    }

    impl GlxTest {
        fn open() -> Option<GlxTest> {
            // SAFETY: dlopen of a system library; its symbols are copied out
            // as plain function pointers while the library stays alive here.
            let lib = unsafe { libloading::Library::new("libGL.so.1") }.ok()?;
            // SAFETY: each symbol's type is GLX's own declaration (glx.h).
            unsafe {
                Some(GlxTest {
                    get_current_context: *lib
                        .get::<unsafe extern "C" fn() -> *mut c_void>(
                            b"glXGetCurrentContext\0",
                        )
                        .ok()?,
                    choose_fb_config: *lib
                        .get::<unsafe extern "C" fn(
                            *mut Display,
                            c_int,
                            *const c_int,
                            *mut c_int,
                        ) -> *mut *mut c_void>(b"glXChooseFBConfig\0")
                        .ok()?,
                    create_pbuffer: *lib
                        .get::<unsafe extern "C" fn(*mut Display, *mut c_void, *const c_int) -> c_ulong>(
                            b"glXCreatePbuffer\0",
                        )
                        .ok()?,
                    create_new_context: *lib
                        .get::<unsafe extern "C" fn(
                            *mut Display,
                            *mut c_void,
                            c_int,
                            *mut c_void,
                            c_int,
                        ) -> *mut c_void>(b"glXCreateNewContext\0")
                        .ok()?,
                    make_current: *lib
                        .get::<unsafe extern "C" fn(*mut Display, c_ulong, *mut c_void) -> c_int>(
                            b"glXMakeCurrent\0",
                        )
                        .ok()?,
                    destroy_context: *lib
                        .get::<unsafe extern "C" fn(*mut Display, *mut c_void)>(
                            b"glXDestroyContext\0",
                        )
                        .ok()?,
                    destroy_pbuffer: *lib
                        .get::<unsafe extern "C" fn(*mut Display, c_ulong)>(
                            b"glXDestroyPbuffer\0",
                        )
                        .ok()?,
                    _lib: lib,
                })
            }
        }
    }

    /// With an X server (`xvfb-run` in the CI): a BadWindow on BananaV's own
    /// connection is left out (before the fix it went to the window
    /// library's handler, or Xlib's default that ends the process).
    #[test]
    fn a_bad_window_on_our_connection_is_ignored() {
        let Some(mut x) = x() else {
            return;
        };
        let atom = x.atom("_NET_WM_PID");
        // A window id that does not exist: XGetWindowProperty gives BadWindow.
        let gone = x.root.wrapping_add(0x00ff_fffe);
        let (lib, display) = (&x.lib, x.display);
        // SAFETY: an open connection; Xlib generates the error and XSync
        // waits for it without ending the process.
        unsafe {
            let mut actual = 0;
            let mut format = 0;
            let mut items = 0;
            let mut after = 0;
            let mut data: *mut u8 = ptr::null_mut();
            (lib.XGetWindowProperty)(
                display,
                gone,
                atom,
                0,
                1,
                xlib::False,
                xlib::AnyPropertyType as c_ulong,
                &mut actual,
                &mut format,
                &mut items,
                &mut after,
                &mut data,
            );
            (lib.XSync)(display, xlib::False);
        }
    }

    /// Our handler passes another display's errors (the window library's) to
    /// the handler that was there before, and swallows only its own.
    #[test]
    fn the_error_handler_forwards_other_displays_only() {
        use std::sync::atomic::AtomicUsize;
        static SEEN: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn record(_: *mut Display, _: *mut xlib::XErrorEvent) -> c_int {
            SEEN.fetch_add(1, Ordering::Relaxed);
            0
        }
        let Some(x) = x() else {
            return;
        };
        let saved = PREVIOUS_HANDLER
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .replace(record);
        let mut event: xlib::XErrorEvent = unsafe { std::mem::zeroed() };
        let before = SEEN.load(Ordering::Relaxed);
        // SAFETY: the handler's signature; a zeroed event it only passes on.
        unsafe {
            assert_eq!(x_error_handler(x.display, &mut event), 0);
            assert_eq!(SEEN.load(Ordering::Relaxed), before);
            let other = std::ptr::dangling_mut::<Display>();
            assert_eq!(x_error_handler(other, &mut event), 0);
            assert_eq!(SEEN.load(Ordering::Relaxed), before + 1);
        }
        *PREVIOUS_HANDLER.lock().unwrap_or_else(|e| e.into_inner()) = saved;
    }

    /// The bounding shape's rectangles of `window`, when the X server has
    /// the Shape extension.
    fn embedded_shape_rects(window: Window) -> Option<Vec<(i32, i32, i32, i32)>> {
        let shape = xshape()?;
        let x = x()?;
        let (mut count, mut ordering) = (0, 0);
        // SAFETY: an open connection and a window made here; Xlib allocates
        // the rectangles, freed below.
        let ptr = unsafe {
            (shape.get_rectangles)(x.display, window, SHAPE_BOUNDING, &mut count, &mut ordering)
        };
        if ptr.is_null() {
            return Some(Vec::new());
        }
        // SAFETY: `count` rectangles filled by Xlib.
        let rects = unsafe { std::slice::from_raw_parts(ptr, count.max(0) as usize) }
            .iter()
            .map(|r| {
                (
                    i32::from(r.x),
                    i32::from(r.y),
                    i32::from(r.width),
                    i32::from(r.height),
                )
            })
            .collect();
        // SAFETY: Xlib's allocation.
        unsafe { (x.lib.XFree)(ptr.cast()) };
        Some(rects)
    }

    /// With an X server (`xvfb-run` in the CI): an editor's child window is
    /// made inside a parent window, placed, resized, hidden, shown and
    /// closed; a top-level window is found by its title.
    #[test]
    fn embedded_windows_live_in_a_parent_and_windows_are_found_by_title() {
        let title = "bananav-test-parent";
        let parent = {
            let Some(x) = x() else {
                return;
            };
            let screen = unsafe { (x.lib.XDefaultScreen)(x.display) };
            let root = x.root;
            // SAFETY: an open connection; the parent window is destroyed below.
            unsafe {
                let black = (x.lib.XBlackPixel)(x.display, screen);
                let parent =
                    (x.lib.XCreateSimpleWindow)(x.display, root, 10, 20, 300, 200, 0, black, black);
                assert_ne!(parent, 0);
                let name = c"bananav-test-parent";
                (x.lib.XStoreName)(x.display, parent, name.as_ptr());
                (x.lib.XMapWindow)(x.display, parent);
                (x.lib.XSync)(x.display, xlib::False);
                parent
            }
        };
        assert_eq!(find_window(title), Some(parent));
        let child = open_embedded_window(parent, 5, 6, 100, 80).expect("child window");
        assert!(embedded_window_alive(child));
        // A new child window is unmapped until it is shown.
        let map_state = |w| {
            x().map(|x| {
                let mut attrs: xlib::XWindowAttributes = unsafe { std::mem::zeroed() };
                // SAFETY: an open connection; Xlib fills the attributes.
                if unsafe { (x.lib.XGetWindowAttributes)(x.display, w, &mut attrs) } == 0 {
                    return 0;
                }
                attrs.map_state
            })
        };
        assert_eq!(map_state(child), Some(xlib::IsUnmapped));
        assert_eq!(
            x().and_then(|x| x.embedded_windows.get(&child).cloned()),
            Some(EmbeddedPlace {
                x: 5,
                y: 6,
                w: 100,
                h: 80,
                cover: Vec::new(),
                parked: false,
            })
        );
        place_embedded_window(child, 12, 14, 120, 90);
        resize_embedded_window(child, 130, 100);
        assert_eq!(
            x().and_then(|x| x.embedded_windows.get(&child).cloned()),
            Some(EmbeddedPlace {
                x: 12,
                y: 14,
                w: 130,
                h: 100,
                cover: Vec::new(),
                parked: false,
            })
        );
        show_embedded_window(child, true);
        assert_ne!(map_state(child), Some(xlib::IsUnmapped));
        // A menu over the editor cuts its rectangle out of the child
        // window's shape while the child stays mapped at its place. Without
        // the Shape extension the whole child is parked offscreen instead.
        let geometry = |w| {
            x().map(|x| {
                let mut root: Window = 0;
                let (mut x0, mut y0) = (0, 0);
                let (mut width, mut height) = (0, 0);
                let (mut border, mut depth) = (0, 0);
                // SAFETY: an open connection; Xlib fills the geometry.
                let ok = unsafe {
                    (x.lib.XGetGeometry)(
                        x.display,
                        w,
                        &mut root,
                        &mut x0,
                        &mut y0,
                        &mut width,
                        &mut height,
                        &mut border,
                        &mut depth,
                    )
                } != 0;
                ok.then_some((x0, y0, width as i32, height as i32))
            })
        };
        assert_eq!(geometry(child).flatten(), Some((12, 14, 130, 100)));
        cover_embedded_window(child, &[[10, 8, 30, 20]]);
        assert_ne!(map_state(child), Some(xlib::IsUnmapped));
        if x().is_some_and(|x| x.shape) {
            assert_eq!(geometry(child).flatten(), Some((12, 14, 130, 100)));
            let area = |rects: &[(i32, i32, i32, i32)]| -> i32 {
                rects.iter().map(|&(_, _, w, h)| w.max(0) * h.max(0)).sum()
            };
            let rects = embedded_shape_rects(child).expect("shape rectangles");
            assert!(area(&rects) < 130 * 100, "a hole is cut out: {rects:?}");
            // Placed and resized while covered: the hole stays in the child's
            // own coordinates, and the window keeps its new place.
            place_embedded_window(child, 20, 22, 140, 110);
            assert_eq!(geometry(child).flatten(), Some((20, 22, 140, 110)));
            let rects = embedded_shape_rects(child).expect("shape rectangles");
            assert!(area(&rects) < 140 * 110, "still covered: {rects:?}");
            // The menu closes: the whole child is back.
            cover_embedded_window(child, &[]);
            let rects = embedded_shape_rects(child).expect("shape rectangles");
            assert!(
                rects.is_empty() || area(&rects) == 140 * 110,
                "full shape restored: {rects:?}"
            );
        } else {
            let (px, _, pw, ph) = geometry(child).flatten().expect("parked geometry");
            assert!(
                px < 0 && pw == 130 && ph == 100,
                "parked at {px}, {pw}x{ph}"
            );
            // Placed while parked: the new place is kept for the restore.
            place_embedded_window(child, 20, 22, 140, 110);
            cover_embedded_window(child, &[]);
            assert_ne!(map_state(child), Some(xlib::IsUnmapped));
            assert_eq!(geometry(child).flatten(), Some((20, 22, 140, 110)));
        }
        show_embedded_window(child, false);
        assert_eq!(map_state(child), Some(xlib::IsUnmapped));
        close_embedded_window(child);
        assert!(!embedded_window_alive(child));
        if let Some(x) = x() {
            // SAFETY: the parent made above; a destroyed parent's child gives
            // BadWindow, which our handler leaves out.
            unsafe {
                (x.lib.XDestroyWindow)(x.display, parent);
                (x.lib.XSync)(x.display, xlib::False);
            }
        }
    }

    /// With an X server that has GLX (`xvfb-run` in the CI): a GLX context
    /// left current on the thread (as a plug-in's editor leaves its own) is
    /// let go, so wgpu's EGL backend can bind its context next.
    #[test]
    fn releases_a_glx_context_left_current() {
        let Some(glx) = GlxTest::open() else {
            return;
        };
        let Some(x) = x() else {
            return;
        };
        const GLX_DRAWABLE_TYPE: c_int = 0x8010;
        const GLX_PBUFFER_BIT: c_int = 0x0004;
        const GLX_RENDER_TYPE: c_int = 0x8011;
        const GLX_RGBA_BIT: c_int = 0x0001;
        const GLX_RGBA_TYPE: c_int = 0x8014;
        const GLX_PBUFFER_HEIGHT: c_int = 0x8040;
        const GLX_PBUFFER_WIDTH: c_int = 0x8041;
        let fb_attribs = [
            GLX_DRAWABLE_TYPE,
            GLX_PBUFFER_BIT,
            GLX_RENDER_TYPE,
            GLX_RGBA_BIT,
            0,
        ];
        let pb_attribs = [GLX_PBUFFER_WIDTH, 1, GLX_PBUFFER_HEIGHT, 1, 0];
        let (display, free) = (x.display, x.lib.XFree);
        // SAFETY: an open display connection; each object made here is freed
        // below with GLX's and Xlib's own calls.
        unsafe {
            let screen = (x.lib.XDefaultScreen)(display);
            let mut count = 0;
            let configs = (glx.choose_fb_config)(display, screen, fb_attribs.as_ptr(), &mut count);
            if configs.is_null() || count <= 0 {
                return;
            }
            let config = *configs;
            let pbuffer = (glx.create_pbuffer)(display, config, pb_attribs.as_ptr());
            let context =
                (glx.create_new_context)(display, config, GLX_RGBA_TYPE, ptr::null_mut(), 1);
            if pbuffer == 0 || context.is_null() {
                if !context.is_null() {
                    (glx.destroy_context)(display, context);
                }
                if pbuffer != 0 {
                    (glx.destroy_pbuffer)(display, pbuffer);
                }
                free(configs.cast());
                return;
            }
            let bound = (glx.make_current)(display, pbuffer, context) != 0;
            if bound {
                assert_eq!((glx.get_current_context)(), context);
                assert!(release_glx_context());
                assert!((glx.get_current_context)().is_null());
                // Already released: nothing left to let go.
                assert!(!release_glx_context());
            }
            (glx.make_current)(display, 0, ptr::null_mut());
            (glx.destroy_pbuffer)(display, pbuffer);
            (glx.destroy_context)(display, context);
            free(configs.cast());
        }
    }
}
