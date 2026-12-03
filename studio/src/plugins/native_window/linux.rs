//! Linux native floating X11 (`Window`) host for VST3 (`X11EmbedWindowID`) and
//! CLAP (`clap.gui` X11) plugin UIs.
//!
//! Dynamically loads `libX11.so.6` via `libloading` so Studio compiles with zero
//! extra crate dependencies and degrades gracefully in headless environments.

use std::ffi::{c_char, c_int, c_long, c_uint, c_ulong, c_void, CString};
use std::ptr;

use libloading::Library;

type Display = c_void;
type Window = c_ulong;
type Atom = c_ulong;

const DESTROY_NOTIFY: c_int = 17;
const CLIENT_MESSAGE: c_int = 33;
const STRUCTURE_NOTIFY_MASK: c_long = 1 << 17;

#[repr(C)]
#[derive(Clone, Copy)]
#[allow(dead_code)]
struct XClientMessageEvent {
    event_type: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut Display,
    window: Window,
    message_type: Atom,
    format: c_int,
    data: [c_long; 5],
}

#[repr(C)]
#[allow(dead_code)]
union XEvent {
    event_type: c_int,
    xclient: XClientMessageEvent,
    _pad: [c_long; 24],
}

type FnXOpenDisplay = unsafe extern "C" fn(*const c_char) -> *mut Display;
type FnXDefaultScreen = unsafe extern "C" fn(*mut Display) -> c_int;
type FnXRootWindow = unsafe extern "C" fn(*mut Display, c_int) -> Window;
type FnXCreateSimpleWindow = unsafe extern "C" fn(
    *mut Display,
    Window,
    c_int,
    c_int,
    c_uint,
    c_uint,
    c_uint,
    c_ulong,
    c_ulong,
) -> Window;
type FnXStoreName = unsafe extern "C" fn(*mut Display, Window, *const c_char) -> c_int;
type FnXInternAtom = unsafe extern "C" fn(*mut Display, *const c_char, c_int) -> Atom;
type FnXSetWMProtocols = unsafe extern "C" fn(*mut Display, Window, *mut Atom, c_int) -> c_int;
type FnXSelectInput = unsafe extern "C" fn(*mut Display, Window, c_long) -> c_int;
type FnXMapRaised = unsafe extern "C" fn(*mut Display, Window) -> c_int;
type FnXResizeWindow = unsafe extern "C" fn(*mut Display, Window, c_uint, c_uint) -> c_int;
type FnXFlush = unsafe extern "C" fn(*mut Display) -> c_int;
type FnXPending = unsafe extern "C" fn(*mut Display) -> c_int;
type FnXNextEvent = unsafe extern "C" fn(*mut Display, *mut XEvent) -> c_int;
type FnXDestroyWindow = unsafe extern "C" fn(*mut Display, Window) -> c_int;
type FnXCloseDisplay = unsafe extern "C" fn(*mut Display) -> c_int;

struct X11Fns {
    open_display: FnXOpenDisplay,
    default_screen: FnXDefaultScreen,
    root_window: FnXRootWindow,
    create_simple_window: FnXCreateSimpleWindow,
    store_name: FnXStoreName,
    intern_atom: FnXInternAtom,
    set_wm_protocols: FnXSetWMProtocols,
    select_input: FnXSelectInput,
    map_raised: FnXMapRaised,
    resize_window: FnXResizeWindow,
    flush: FnXFlush,
    pending: FnXPending,
    next_event: FnXNextEvent,
    destroy_window: FnXDestroyWindow,
    close_display: FnXCloseDisplay,
}

impl X11Fns {
    fn load() -> Result<(Library, Self), String> {
        let lib = unsafe {
            Library::new("libX11.so.6")
                .or_else(|_| Library::new("libX11.so"))
                .map_err(|e| format!("libX11 unavailable for Linux plugin UI: {e}"))?
        };
        macro_rules! sym {
            ($name:literal, $ty:ty) => {{
                let s: libloading::Symbol<'_, $ty> = unsafe {
                    lib.get($name)
                        .map_err(|e| format!("missing X11 symbol {:?}: {e}", $name))?
                };
                *s
            }};
        }
        let fns = Self {
            open_display: sym!(b"XOpenDisplay\0", FnXOpenDisplay),
            default_screen: sym!(b"XDefaultScreen\0", FnXDefaultScreen),
            root_window: sym!(b"XRootWindow\0", FnXRootWindow),
            create_simple_window: sym!(b"XCreateSimpleWindow\0", FnXCreateSimpleWindow),
            store_name: sym!(b"XStoreName\0", FnXStoreName),
            intern_atom: sym!(b"XInternAtom\0", FnXInternAtom),
            set_wm_protocols: sym!(b"XSetWMProtocols\0", FnXSetWMProtocols),
            select_input: sym!(b"XSelectInput\0", FnXSelectInput),
            map_raised: sym!(b"XMapRaised\0", FnXMapRaised),
            resize_window: sym!(b"XResizeWindow\0", FnXResizeWindow),
            flush: sym!(b"XFlush\0", FnXFlush),
            pending: sym!(b"XPending\0", FnXPending),
            next_event: sym!(b"XNextEvent\0", FnXNextEvent),
            destroy_window: sym!(b"XDestroyWindow\0", FnXDestroyWindow),
            close_display: sym!(b"XCloseDisplay\0", FnXCloseDisplay),
        };
        Ok((lib, fns))
    }
}

pub struct NativePluginWindow {
    _lib: Library,
    fns: X11Fns,
    display: *mut Display,
    window: Window,
    wm_delete_window: Atom,
    visible: bool,
}

// SAFETY: Owned exclusively inside `HostRack` and accessed on the UI main thread.
unsafe impl Send for NativePluginWindow {}

impl NativePluginWindow {
    pub fn new(title: &str, width: f64, height: f64, _resizable: bool) -> Result<Self, String> {
        let (lib, fns) = X11Fns::load()?;
        let display = unsafe { (fns.open_display)(ptr::null()) };
        if display.is_null() {
            return Err("X11 display unavailable (set DISPLAY or run under X11/XWayland)".into());
        }
        let screen = unsafe { (fns.default_screen)(display) };
        let root = unsafe { (fns.root_window)(display, screen) };
        let w = width.round().max(160.0) as c_uint;
        let h = height.round().max(100.0) as c_uint;
        let window =
            unsafe { (fns.create_simple_window)(display, root, 0, 0, w, h, 0, 0, 0x18_1c_24) };
        if window == 0 {
            unsafe { (fns.close_display)(display) };
            return Err("XCreateSimpleWindow failed for Linux plugin UI host".into());
        }

        if let Ok(c_title) = CString::new(title) {
            unsafe {
                (fns.store_name)(display, window, c_title.as_ptr());
            }
        }
        unsafe {
            (fns.select_input)(display, window, STRUCTURE_NOTIFY_MASK);
        }
        let mut wm_delete_window =
            unsafe { (fns.intern_atom)(display, c"WM_DELETE_WINDOW".as_ptr(), 0) };
        if wm_delete_window != 0 {
            unsafe {
                (fns.set_wm_protocols)(display, window, &mut wm_delete_window, 1);
            }
        }
        unsafe {
            (fns.flush)(display);
        }

        Ok(Self {
            _lib: lib,
            fns,
            display,
            window,
            wm_delete_window,
            visible: true,
        })
    }

    pub fn content_view(&self) -> *mut c_void {
        self.window as usize as *mut c_void
    }

    pub fn x11_window_id(&self) -> u32 {
        self.window as u32
    }

    pub fn set_content_size(&self, width: f64, height: f64) {
        if self.display.is_null() || self.window == 0 {
            return;
        }
        let w = width.round().max(160.0) as c_uint;
        let h = height.round().max(100.0) as c_uint;
        unsafe {
            (self.fns.resize_window)(self.display, self.window, w, h);
            (self.fns.flush)(self.display);
        }
    }

    pub fn show(&self) {
        if self.display.is_null() || self.window == 0 {
            return;
        }
        unsafe {
            (self.fns.map_raised)(self.display, self.window);
            (self.fns.flush)(self.display);
        }
    }

    pub fn is_visible(&self) -> bool {
        self.visible && !self.display.is_null() && self.window != 0
    }

    pub fn pump_events(&mut self) {
        if self.display.is_null() || self.window == 0 {
            return;
        }
        for _ in 0..64 {
            if unsafe { (self.fns.pending)(self.display) } <= 0 {
                break;
            }
            let mut ev = XEvent { _pad: [0; 24] };
            unsafe {
                (self.fns.next_event)(self.display, &mut ev);
                let kind = ev.event_type;
                if kind == DESTROY_NOTIFY {
                    self.visible = false;
                } else if kind == CLIENT_MESSAGE
                    && (ev.xclient.data[0] as Atom) == self.wm_delete_window
                {
                    self.visible = false;
                }
            }
        }
    }

    pub fn close(&mut self) {
        if !self.display.is_null() {
            if self.window != 0 {
                unsafe {
                    (self.fns.destroy_window)(self.display, self.window);
                    (self.fns.flush)(self.display);
                }
                self.window = 0;
            }
            unsafe {
                (self.fns.close_display)(self.display);
            }
            self.display = ptr::null_mut();
        }
        self.visible = false;
    }
}

impl Drop for NativePluginWindow {
    fn drop(&mut self) {
        self.close();
    }
}
