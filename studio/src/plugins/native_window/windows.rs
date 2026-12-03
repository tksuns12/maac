//! Windows native floating Win32 (`HWND`) host window for VST3 (`IPlugView`)
//! and CLAP (`clap.gui` Win32) plugin UIs.
//!
//! Uses direct `user32.dll` / `kernel32.dll` FFI so `studio/` needs no extra
//! Windows crates and never collides with `wgpu-hal`'s `windows` crate version.

use std::ffi::c_void;
use std::ptr;
use std::sync::Once;

type Hwnd = *mut c_void;
type Hinstance = *mut c_void;
type Hmenu = *mut c_void;
type Hicon = *mut c_void;
type Hcursor = *mut c_void;
type Hbrush = *mut c_void;
type Wparam = usize;
type Lparam = isize;
type Lresult = isize;
type Bool = i32;
type Dword = u32;
type Uint = u32;
type Atom = u16;

const CS_VREDRAW: Uint = 0x0001;
const CS_HREDRAW: Uint = 0x0002;
const WM_CLOSE: Uint = 0x0010;
const SW_HIDE: i32 = 0;
const SW_SHOW: i32 = 5;
const PM_REMOVE: Uint = 0x0001;

const WS_OVERLAPPED: Dword = 0x0000_0000;
const WS_CAPTION: Dword = 0x00C0_0000;
const WS_SYSMENU: Dword = 0x0008_0000;
const WS_THICKFRAME: Dword = 0x0004_0000;
const WS_MINIMIZEBOX: Dword = 0x0002_0000;
const WS_MAXIMIZEBOX: Dword = 0x0001_0000;
const WS_CLIPCHILDREN: Dword = 0x0200_0000;

const CW_USEDEFAULT: i32 = i32::MIN;
const SWP_NOMOVE: Uint = 0x0002;
const SWP_NOZORDER: Uint = 0x0004;
const SWP_NOACTIVATE: Uint = 0x0010;
const IDC_ARROW: *const u16 = 32512usize as *const u16;
const COLOR_WINDOW_BRUSH: Hbrush = 6usize as Hbrush;

#[repr(C)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
#[allow(dead_code)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
#[allow(dead_code)]
struct Msg {
    hwnd: Hwnd,
    message: Uint,
    wparam: Wparam,
    lparam: Lparam,
    time: Dword,
    pt: Point,
}

type WndProc = unsafe extern "system" fn(Hwnd, Uint, Wparam, Lparam) -> Lresult;

#[repr(C)]
#[allow(dead_code)]
struct WndClassW {
    style: Uint,
    lpfn_wnd_proc: WndProc,
    cb_cls_extra: i32,
    cb_wnd_extra: i32,
    h_instance: Hinstance,
    h_icon: Hicon,
    h_cursor: Hcursor,
    hbr_background: Hbrush,
    lpsz_menu_name: *const u16,
    lpsz_class_name: *const u16,
}

#[link(name = "kernel32")]
extern "system" {
    fn GetModuleHandleW(lp_module_name: *const u16) -> Hinstance;
}

#[link(name = "user32")]
extern "system" {
    fn RegisterClassW(lp_wnd_class: *const WndClassW) -> Atom;
    fn LoadCursorW(h_instance: Hinstance, lp_cursor_name: *const u16) -> Hcursor;
    fn AdjustWindowRectEx(
        lp_rect: *mut Rect,
        dw_style: Dword,
        b_menu: Bool,
        dw_ex_style: Dword,
    ) -> Bool;
    fn CreateWindowExW(
        dw_ex_style: Dword,
        lp_class_name: *const u16,
        lp_window_name: *const u16,
        dw_style: Dword,
        x: i32,
        y: i32,
        n_width: i32,
        n_height: i32,
        hwnd_parent: Hwnd,
        h_menu: Hmenu,
        h_instance: Hinstance,
        lp_param: *mut c_void,
    ) -> Hwnd;
    fn SetWindowPos(
        hwnd: Hwnd,
        hwnd_insert_after: Hwnd,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        u_flags: Uint,
    ) -> Bool;
    fn ShowWindow(hwnd: Hwnd, n_cmd_show: i32) -> Bool;
    fn SetForegroundWindow(hwnd: Hwnd) -> Bool;
    fn IsWindow(hwnd: Hwnd) -> Bool;
    fn IsWindowVisible(hwnd: Hwnd) -> Bool;
    fn DestroyWindow(hwnd: Hwnd) -> Bool;
    fn DefWindowProcW(hwnd: Hwnd, msg: Uint, wparam: Wparam, lparam: Lparam) -> Lresult;
    fn PeekMessageW(
        lp_msg: *mut Msg,
        hwnd: Hwnd,
        w_msg_filter_min: Uint,
        w_msg_filter_max: Uint,
        w_remove_msg: Uint,
    ) -> Bool;
    fn TranslateMessage(lp_msg: *const Msg) -> Bool;
    fn DispatchMessageW(lp_msg: *const Msg) -> Lresult;
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

const HOST_CLASS_NAME: &str = "MaacStudioPluginHostWindow";
static REGISTER_CLASS: Once = Once::new();

unsafe extern "system" fn plugin_wnd_proc(
    hwnd: Hwnd,
    msg: Uint,
    wparam: Wparam,
    lparam: Lparam,
) -> Lresult {
    if msg == WM_CLOSE {
        // Hide rather than destroy immediately so `poll_main_thread` detaches the
        // plugin view cleanly before `DestroyWindow` tears down the HWND.
        ShowWindow(hwnd, SW_HIDE);
        return 0;
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn ensure_class_registered(hinst: Hinstance) {
    REGISTER_CLASS.call_once(|| {
        let class_wide = to_wide(HOST_CLASS_NAME);
        let wc = WndClassW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfn_wnd_proc: plugin_wnd_proc,
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance: hinst,
            h_icon: ptr::null_mut(),
            h_cursor: unsafe { LoadCursorW(ptr::null_mut(), IDC_ARROW) },
            hbr_background: COLOR_WINDOW_BRUSH,
            lpsz_menu_name: ptr::null(),
            lpsz_class_name: class_wide.as_ptr(),
        };
        unsafe {
            let _ = RegisterClassW(&wc);
        }
    });
}

pub struct NativePluginWindow {
    hwnd: Hwnd,
    style: Dword,
}

// SAFETY: Owned exclusively inside `HostRack` and always accessed on the UI main thread.
unsafe impl Send for NativePluginWindow {}

impl NativePluginWindow {
    pub fn new(title: &str, width: f64, height: f64, resizable: bool) -> Result<Self, String> {
        let hinst = unsafe { GetModuleHandleW(ptr::null()) };
        ensure_class_registered(hinst);

        let mut style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        if resizable {
            style |= WS_THICKFRAME | WS_MAXIMIZEBOX;
        }

        let mut rect = Rect {
            left: 0,
            top: 0,
            right: width.round().max(160.0) as i32,
            bottom: height.round().max(100.0) as i32,
        };
        unsafe {
            AdjustWindowRectEx(&mut rect, style, 0, 0);
        }

        let class_wide = to_wide(HOST_CLASS_NAME);
        let title_wide = to_wide(title);
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class_wide.as_ptr(),
                title_wide.as_ptr(),
                style,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                (rect.right - rect.left).max(160),
                (rect.bottom - rect.top).max(100),
                ptr::null_mut(),
                ptr::null_mut(),
                hinst,
                ptr::null_mut(),
            )
        };
        if hwnd.is_null() {
            return Err("Win32 CreateWindowExW failed for plugin UI host".into());
        }
        Ok(Self { hwnd, style })
    }

    pub fn content_view(&self) -> *mut c_void {
        self.hwnd
    }

    pub fn set_content_size(&self, width: f64, height: f64) {
        if self.hwnd.is_null() {
            return;
        }
        let mut rect = Rect {
            left: 0,
            top: 0,
            right: width.round().max(160.0) as i32,
            bottom: height.round().max(100.0) as i32,
        };
        unsafe {
            AdjustWindowRectEx(&mut rect, self.style, 0, 0);
            SetWindowPos(
                self.hwnd,
                ptr::null_mut(),
                0,
                0,
                (rect.right - rect.left).max(160),
                (rect.bottom - rect.top).max(100),
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    pub fn show(&self) {
        if self.hwnd.is_null() {
            return;
        }
        unsafe {
            ShowWindow(self.hwnd, SW_SHOW);
            SetForegroundWindow(self.hwnd);
        }
    }

    pub fn is_visible(&self) -> bool {
        if self.hwnd.is_null() {
            return false;
        }
        unsafe { IsWindow(self.hwnd) != 0 && IsWindowVisible(self.hwnd) != 0 }
    }

    pub fn pump_events(&mut self) {
        if self.hwnd.is_null() {
            return;
        }
        let mut msg = Msg {
            hwnd: ptr::null_mut(),
            message: 0,
            wparam: 0,
            lparam: 0,
            time: 0,
            pt: Point { x: 0, y: 0 },
        };
        for _ in 0..64 {
            if unsafe { PeekMessageW(&mut msg, self.hwnd, 0, 0, PM_REMOVE) } == 0 {
                break;
            }
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    pub fn close(&mut self) {
        if !self.hwnd.is_null() {
            unsafe {
                if IsWindow(self.hwnd) != 0 {
                    DestroyWindow(self.hwnd);
                }
            }
            self.hwnd = ptr::null_mut();
        }
    }
}

impl Drop for NativePluginWindow {
    fn drop(&mut self) {
        self.close();
    }
}
