//! Live standalone macOS CLAP host preview for `MaaC Arranger`.
//!
//! Instantiates `MaaC Arranger` directly through its real CLAP 1.2 C ABI
//! (`clap_entry` -> `clap.gui` Cocoa `NSView` -> `clap.state` -> `process()`),
//! preloads an example `.maac` score, and opens the real 780x520 plugin window.
//!
//! Usage:
//!   cargo run --manifest-path plugin/Cargo.toml --example preview_gui -- examples/ferry/ferry.maac

#[cfg(target_os = "macos")]
#[allow(non_camel_case_types, dead_code, unexpected_cfgs)]
mod host {
    use std::ffi::{c_char, c_void, CStr};
    use std::path::PathBuf;
    use std::ptr;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use cocoa::appkit::{
        NSApp, NSApplication, NSApplicationActivationPolicyRegular, NSBackingStoreBuffered,
        NSWindow, NSWindowStyleMask,
    };
    use cocoa::base::{id, nil, BOOL, NO, YES};
    use cocoa::foundation::{NSPoint, NSRect, NSSize, NSString};
    use maac_plugin::state::PluginSessionState;
    use objc::declare::ClassDecl;
    use objc::runtime::{Class, Object, Sel};
    use objc::{msg_send, sel, sel_impl};

    // Keep the `maac_plugin` crate linked so `clap_entry` is present.
    extern crate maac_plugin;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct clap_version_t {
        major: u32,
        minor: u32,
        revision: u32,
    }

    #[repr(C)]
    struct clap_plugin_entry_t {
        clap_version: clap_version_t,
        init: Option<unsafe extern "C" fn(plugin_path: *const c_char) -> bool>,
        deinit: Option<unsafe extern "C" fn()>,
        get_factory: Option<unsafe extern "C" fn(factory_id: *const c_char) -> *const c_void>,
    }

    #[repr(C)]
    struct clap_plugin_factory_t {
        get_plugin_count:
            Option<unsafe extern "C" fn(factory: *const clap_plugin_factory_t) -> u32>,
        get_plugin_descriptor: Option<
            unsafe extern "C" fn(
                factory: *const clap_plugin_factory_t,
                index: u32,
            ) -> *const c_void,
        >,
        create_plugin: Option<
            unsafe extern "C" fn(
                factory: *const clap_plugin_factory_t,
                host: *const clap_host_t,
                plugin_id: *const c_char,
            ) -> *const clap_plugin_t,
        >,
    }

    #[repr(C)]
    struct clap_host_t {
        clap_version: clap_version_t,
        host_data: *mut c_void,
        name: *const c_char,
        vendor: *const c_char,
        url: *const c_char,
        version: *const c_char,
        get_extension: Option<
            unsafe extern "C" fn(host: *const clap_host_t, id: *const c_char) -> *const c_void,
        >,
        request_restart: Option<unsafe extern "C" fn(host: *const clap_host_t)>,
        request_process: Option<unsafe extern "C" fn(host: *const clap_host_t)>,
        request_callback: Option<unsafe extern "C" fn(host: *const clap_host_t)>,
    }

    #[repr(C)]
    struct clap_plugin_t {
        desc: *const c_void,
        plugin_data: *mut c_void,
        init: Option<unsafe extern "C" fn(plugin: *const clap_plugin_t) -> bool>,
        destroy: Option<unsafe extern "C" fn(plugin: *const clap_plugin_t)>,
        activate: Option<
            unsafe extern "C" fn(
                plugin: *const clap_plugin_t,
                sample_rate: f64,
                min_frames: u32,
                max_frames: u32,
            ) -> bool,
        >,
        deactivate: Option<unsafe extern "C" fn(plugin: *const clap_plugin_t)>,
        start_processing: Option<unsafe extern "C" fn(plugin: *const clap_plugin_t) -> bool>,
        stop_processing: Option<unsafe extern "C" fn(plugin: *const clap_plugin_t)>,
        reset: Option<unsafe extern "C" fn(plugin: *const clap_plugin_t)>,
        process: Option<
            unsafe extern "C" fn(
                plugin: *const clap_plugin_t,
                process: *const clap_process_t,
            ) -> i32,
        >,
        get_extension: Option<
            unsafe extern "C" fn(plugin: *const clap_plugin_t, id: *const c_char) -> *const c_void,
        >,
        on_main_thread: Option<unsafe extern "C" fn(plugin: *const clap_plugin_t)>,
    }

    #[repr(C)]
    struct clap_istream_t {
        ctx: *mut c_void,
        read: Option<
            unsafe extern "C" fn(
                stream: *const clap_istream_t,
                buffer: *mut c_void,
                size: u64,
            ) -> i64,
        >,
    }

    #[repr(C)]
    struct clap_plugin_state_t {
        save: Option<
            unsafe extern "C" fn(plugin: *const clap_plugin_t, stream: *const c_void) -> bool,
        >,
        load: Option<
            unsafe extern "C" fn(
                plugin: *const clap_plugin_t,
                stream: *const clap_istream_t,
            ) -> bool,
        >,
    }

    #[repr(C)]
    struct clap_window_t {
        api: *const c_char,
        ptr: *mut c_void,
    }

    #[repr(C)]
    struct clap_plugin_gui_t {
        is_api_supported: Option<
            unsafe extern "C" fn(
                plugin: *const clap_plugin_t,
                api: *const c_char,
                is_floating: bool,
            ) -> bool,
        >,
        get_preferred_api: Option<
            unsafe extern "C" fn(
                plugin: *const clap_plugin_t,
                api: *mut *const c_char,
                is_floating: *mut bool,
            ) -> bool,
        >,
        create: Option<
            unsafe extern "C" fn(
                plugin: *const clap_plugin_t,
                api: *const c_char,
                is_floating: bool,
            ) -> bool,
        >,
        destroy: Option<unsafe extern "C" fn(plugin: *const clap_plugin_t)>,
        set_scale: Option<unsafe extern "C" fn(plugin: *const clap_plugin_t, scale: f64) -> bool>,
        get_size: Option<
            unsafe extern "C" fn(
                plugin: *const clap_plugin_t,
                width: *mut u32,
                height: *mut u32,
            ) -> bool,
        >,
        can_resize: Option<unsafe extern "C" fn(plugin: *const clap_plugin_t) -> bool>,
        get_resize_hints:
            Option<unsafe extern "C" fn(plugin: *const clap_plugin_t, hints: *mut c_void) -> bool>,
        adjust_size: Option<
            unsafe extern "C" fn(
                plugin: *const clap_plugin_t,
                width: *mut u32,
                height: *mut u32,
            ) -> bool,
        >,
        set_size: Option<
            unsafe extern "C" fn(plugin: *const clap_plugin_t, width: u32, height: u32) -> bool,
        >,
        set_parent: Option<
            unsafe extern "C" fn(
                plugin: *const clap_plugin_t,
                window: *const clap_window_t,
            ) -> bool,
        >,
        set_transient: Option<
            unsafe extern "C" fn(
                plugin: *const clap_plugin_t,
                window: *const clap_window_t,
            ) -> bool,
        >,
        suggest_title:
            Option<unsafe extern "C" fn(plugin: *const clap_plugin_t, title: *const c_char)>,
        show: Option<unsafe extern "C" fn(plugin: *const clap_plugin_t) -> bool>,
        hide: Option<unsafe extern "C" fn(plugin: *const clap_plugin_t) -> bool>,
    }

    #[repr(C)]
    struct clap_event_header_t {
        size: u32,
        time: u32,
        space_id: u16,
        type_: u16,
        flags: u32,
    }

    #[repr(C)]
    struct clap_event_transport_t {
        header: clap_event_header_t,
        flags: u32,
        song_pos_beats: i64,
        song_pos_seconds: i64,
        tempo: f64,
        tempo_inc: f64,
        loop_start_beats: i64,
        loop_end_beats: i64,
        loop_start_seconds: i64,
        loop_end_seconds: i64,
        bar_start: i64,
        bar_number: i32,
        tsig_num: u16,
        tsig_denom: u16,
    }

    #[repr(C)]
    struct clap_input_events_t {
        ctx: *mut c_void,
        size: Option<unsafe extern "C" fn(list: *const clap_input_events_t) -> u32>,
        get: Option<
            unsafe extern "C" fn(
                list: *const clap_input_events_t,
                index: u32,
            ) -> *const clap_event_header_t,
        >,
    }

    #[repr(C)]
    struct clap_output_events_t {
        ctx: *mut c_void,
        try_push: Option<
            unsafe extern "C" fn(
                list: *const clap_output_events_t,
                event: *const clap_event_header_t,
            ) -> bool,
        >,
    }

    #[repr(C)]
    struct clap_audio_buffer_t {
        data32: *mut *mut f32,
        data64: *mut *mut f64,
        channel_count: u32,
        latency: u32,
        constant_mask: u64,
    }

    #[repr(C)]
    struct clap_process_t {
        steady_time: i64,
        frames_count: u32,
        transport: *const clap_event_transport_t,
        audio_inputs: *const clap_audio_buffer_t,
        audio_outputs: *mut clap_audio_buffer_t,
        audio_inputs_count: u32,
        audio_outputs_count: u32,
        in_events: *const clap_input_events_t,
        out_events: *const clap_output_events_t,
    }

    #[repr(C)]
    struct clap_host_params_t {
        rescan: Option<unsafe extern "C" fn(host: *const clap_host_t, flags: u32)>,
        clear: Option<unsafe extern "C" fn(host: *const clap_host_t, param_id: u32, flags: u32)>,
        request_flush: Option<unsafe extern "C" fn(host: *const clap_host_t)>,
    }

    extern "C" {
        static clap_entry: clap_plugin_entry_t;
    }

    unsafe extern "C" fn noop_rescan(_: *const clap_host_t, _: u32) {}
    unsafe extern "C" fn noop_clear(_: *const clap_host_t, _: u32, _: u32) {}
    unsafe extern "C" fn noop_flush(_: *const clap_host_t) {}

    static HOST_PARAMS: clap_host_params_t = clap_host_params_t {
        rescan: Some(noop_rescan),
        clear: Some(noop_clear),
        request_flush: Some(noop_flush),
    };

    unsafe extern "C" fn host_get_ext(
        _host: *const clap_host_t,
        id: *const c_char,
    ) -> *const c_void {
        if !id.is_null() && CStr::from_ptr(id) == c"clap.params" {
            &HOST_PARAMS as *const clap_host_params_t as *const c_void
        } else {
            ptr::null()
        }
    }
    unsafe extern "C" fn noop_host(_: *const clap_host_t) {}
    unsafe extern "C" fn empty_in_size(_: *const clap_input_events_t) -> u32 {
        0
    }
    unsafe extern "C" fn empty_in_get(
        _: *const clap_input_events_t,
        _: u32,
    ) -> *const clap_event_header_t {
        ptr::null()
    }
    unsafe extern "C" fn noop_out_push(
        _: *const clap_output_events_t,
        _: *const clap_event_header_t,
    ) -> bool {
        true
    }

    struct MemStream {
        data: Vec<u8>,
        pos: usize,
    }

    unsafe extern "C" fn mem_read(
        stream: *const clap_istream_t,
        buffer: *mut c_void,
        size: u64,
    ) -> i64 {
        let st = &mut *((*stream).ctx as *mut MemStream);
        let left = st.data.len().saturating_sub(st.pos);
        let n = (size as usize).min(left);
        if n > 0 {
            ptr::copy_nonoverlapping(st.data.as_ptr().add(st.pos), buffer as *mut u8, n);
            st.pos += n;
        }
        n as i64
    }

    pub fn run() {
        let initial_maac = std::env::args_os()
            .nth(1)
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../examples/ferry/ferry.maac")
            });

        let host = Box::leak(Box::new(clap_host_t {
            clap_version: clap_version_t {
                major: 1,
                minor: 2,
                revision: 0,
            },
            host_data: ptr::null_mut(),
            name: c"MaaC CLAP Preview Host".as_ptr(),
            vendor: c"MaaC".as_ptr(),
            url: c"https://github.com/tksuns12/maac".as_ptr(),
            version: c"0.7.7".as_ptr(),
            get_extension: Some(host_get_ext),
            request_restart: Some(noop_host),
            request_process: Some(noop_host),
            request_callback: Some(noop_host),
        }));

        unsafe {
            if let Some(init) = clap_entry.init {
                assert!(init(c".".as_ptr()), "clap_entry.init failed");
            }
            let factory = (clap_entry.get_factory.unwrap())(c"clap.plugin-factory".as_ptr())
                as *const clap_plugin_factory_t;
            assert!(!factory.is_null(), "missing clap.plugin-factory");

            let plugin = ((*factory).create_plugin.unwrap())(
                factory,
                host as *const clap_host_t,
                c"dev.maac.arranger".as_ptr(),
            );
            assert!(!plugin.is_null(), "failed to create dev.maac.arranger");
            assert!(((*plugin).init.unwrap())(plugin), "plugin.init failed");
            assert!(
                ((*plugin).activate.unwrap())(plugin, 48_000.0, 64, 512),
                "plugin.activate failed"
            );
            assert!(
                ((*plugin).start_processing.unwrap())(plugin),
                "plugin.start_processing failed"
            );

            // Preload the chosen `.maac` file through CLAP `clap.state`!
            if initial_maac.is_file() {
                let state_ext = ((*plugin).get_extension.unwrap())(plugin, c"clap.state".as_ptr())
                    as *const clap_plugin_state_t;
                if !state_ext.is_null() {
                    let sess = PluginSessionState {
                        entry_path: Some(
                            std::fs::canonicalize(&initial_maac).unwrap_or(initial_maac),
                        ),
                        ..Default::default()
                    };
                    let nih_state = serde_json::json!({
                        "version": env!("CARGO_PKG_VERSION"),
                        "params": {},
                        "fields": {
                            "session-state": serde_json::to_string(&sess.to_json()).unwrap()
                        }
                    });
                    let payload = serde_json::to_vec(&nih_state).unwrap();
                    let mut framed = Vec::with_capacity(8 + payload.len());
                    framed.extend_from_slice(&(payload.len() as u64).to_le_bytes());
                    framed.extend_from_slice(&payload);
                    let mut mem = MemStream {
                        data: framed,
                        pos: 0,
                    };
                    let istream = clap_istream_t {
                        ctx: &mut mem as *mut MemStream as *mut c_void,
                        read: Some(mem_read),
                    };
                    let _ = ((*state_ext).load.unwrap())(plugin, &istream);
                }
            }

            // Background process loop so DAW parameter edits + transport clock stay live.
            let stop_audio = Arc::new(AtomicBool::new(false));
            let stop_bg = Arc::clone(&stop_audio);
            let plugin_addr = plugin as usize;
            std::thread::Builder::new()
                .name("clap-preview-audio".into())
                .spawn(move || {
                    let plugin_ptr = plugin_addr as *const clap_plugin_t;
                    let mut out_l = vec![0.0f32; 512];
                    let mut out_r = vec![0.0f32; 512];
                    let in_events = clap_input_events_t {
                        ctx: ptr::null_mut(),
                        size: Some(empty_in_size),
                        get: Some(empty_in_get),
                    };
                    let out_events = clap_output_events_t {
                        ctx: ptr::null_mut(),
                        try_push: Some(noop_out_push),
                    };
                    let mut steady = 0i64;
                    while !stop_bg.load(Ordering::Relaxed) {
                        let mut ptrs = [out_l.as_mut_ptr(), out_r.as_mut_ptr()];
                        let mut out_buf = clap_audio_buffer_t {
                            data32: ptrs.as_mut_ptr(),
                            data64: ptr::null_mut(),
                            channel_count: 2,
                            latency: 0,
                            constant_mask: 0,
                        };
                        let transport = clap_event_transport_t {
                            header: clap_event_header_t {
                                size: std::mem::size_of::<clap_event_transport_t>() as u32,
                                time: 0,
                                space_id: 0,
                                type_: 9,
                                flags: 0,
                            },
                            flags: 1 << 0, // HAS_TEMPO (paused at 124 BPM)
                            song_pos_beats: 0,
                            song_pos_seconds: 0,
                            tempo: 124.0,
                            tempo_inc: 0.0,
                            loop_start_beats: 0,
                            loop_end_beats: 0,
                            loop_start_seconds: 0,
                            loop_end_seconds: 0,
                            bar_start: 0,
                            bar_number: 0,
                            tsig_num: 4,
                            tsig_denom: 4,
                        };
                        let proc = clap_process_t {
                            steady_time: steady,
                            frames_count: 512,
                            transport: &transport,
                            audio_inputs: ptr::null(),
                            audio_outputs: &mut out_buf,
                            audio_inputs_count: 0,
                            audio_outputs_count: 1,
                            in_events: &in_events,
                            out_events: &out_events,
                        };
                        let _ = ((*plugin_ptr).process.unwrap())(plugin_ptr, &proc);
                        steady += 512;
                        std::thread::sleep(Duration::from_millis(12));
                    }
                })
                .expect("spawn preview audio thread");

            // Open the real CLAP Cocoa GUI inside a centered macOS NSWindow.
            let gui_ext = ((*plugin).get_extension.unwrap())(plugin, c"clap.gui".as_ptr())
                as *const clap_plugin_gui_t;
            assert!(!gui_ext.is_null(), "plugin missing clap.gui");
            assert!(
                ((*gui_ext).create.unwrap())(plugin, c"cocoa".as_ptr(), false),
                "clap.gui.create failed"
            );
            let mut w = 780u32;
            let mut h = 520u32;
            let _ = ((*gui_ext).get_size.unwrap())(plugin, &mut w, &mut h);

            let app = NSApp();
            app.setActivationPolicy_(NSApplicationActivationPolicyRegular);
            if let Some(superclass) = Class::get("NSObject") {
                if let Some(mut decl) = ClassDecl::new("MaacPreviewAppDelegate", superclass) {
                    extern "C" fn terminate_after_close(_: &Object, _: Sel, _: id) -> BOOL {
                        YES
                    }
                    decl.add_method(
                        sel!(applicationShouldTerminateAfterLastWindowClosed:),
                        terminate_after_close as extern "C" fn(&Object, Sel, id) -> BOOL,
                    );
                    let cls = decl.register();
                    let delegate: id = msg_send![cls, new];
                    let _: () = msg_send![app, setDelegate: delegate];
                }
            }
            let style = NSWindowStyleMask::NSTitledWindowMask
                | NSWindowStyleMask::NSClosableWindowMask
                | NSWindowStyleMask::NSMiniaturizableWindowMask;
            let rect = NSRect::new(
                NSPoint::new(220.0, 220.0),
                NSSize::new(f64::from(w), f64::from(h)),
            );
            let window = NSWindow::alloc(nil).initWithContentRect_styleMask_backing_defer_(
                rect,
                style,
                NSBackingStoreBuffered,
                NO,
            );
            let title = NSString::alloc(nil).init_str("MaaC Arranger (CLAP Preview)");
            window.setTitle_(title);
            window.center();

            let content_view: id = window.contentView();
            let clap_win = clap_window_t {
                api: c"cocoa".as_ptr(),
                ptr: content_view as *mut c_void,
            };
            assert!(
                ((*gui_ext).set_parent.unwrap())(plugin, &clap_win),
                "clap.gui.set_parent failed"
            );
            let _ = ((*gui_ext).show.unwrap())(plugin);

            window.makeKeyAndOrderFront_(nil);
            let _: () = msg_send![app, activateIgnoringOtherApps: YES];
            app.run();

            stop_audio.store(true, Ordering::Relaxed);
        }
    }
}

fn main() {
    #[cfg(target_os = "macos")]
    host::run();
    #[cfg(not(target_os = "macos"))]
    eprintln!("preview_gui currently supports macOS only.");
}
