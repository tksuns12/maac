//! Native OS file drag-out for dragging generated `.mid` files straight from
//! the plugin UI onto host DAW tracks (REAPER, Ableton, FL Studio, Logic, Cubase).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

pub const DRAG_TEMP_DIR_NAME: &str = "maac-arranger-drag";

static ACTIVE_DRAG_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);
static DRAG_FILE_COUNTER: AtomicU64 = AtomicU64::new(1);

/// Directory holding temporary `.mid` files generated for native OS drag-out.
pub fn drag_temp_dir() -> PathBuf {
    std::env::temp_dir().join(DRAG_TEMP_DIR_NAME)
}

/// Monotonic per-process sequence counter used to avoid temp `.mid` filename collisions.
pub fn next_drag_file_seq() -> u64 {
    DRAG_FILE_COUNTER.fetch_add(1, Ordering::Relaxed)
}

fn normalize_path(path: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(path) {
        return canon;
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        if let Ok(canon_parent) = std::fs::canonicalize(parent) {
            return canon_parent.join(name);
        }
    }
    path.to_path_buf()
}

/// Remember the latest file exported or dragged out by this plugin instance so
/// accidental drops back onto our own window are ignored.
pub fn record_drag_out_path(path: &Path) {
    let norm = normalize_path(path);
    if let Ok(mut slot) = ACTIVE_DRAG_PATH.lock() {
        *slot = Some(norm);
    }
}

/// True if `path` lives inside our own drag-out temp directory
/// (`<temp>/maac-arranger-drag/`) or matches the currently active drag-out path.
pub fn is_own_drag_out_path(path: &Path) -> bool {
    let drag_dir = drag_temp_dir();
    if path.starts_with(&drag_dir) {
        return true;
    }
    let norm_path = normalize_path(path);
    let norm_dir = normalize_path(&drag_dir);
    if norm_path.starts_with(&norm_dir) {
        return true;
    }
    if let Ok(slot) = ACTIVE_DRAG_PATH.lock() {
        if let Some(active) = slot.as_ref() {
            if active == path || active == &norm_path {
                return true;
            }
        }
    }
    false
}

/// Best-effort cleanup of stale `.mid` drag-out files older than `max_age`
/// inside `<temp>/maac-arranger-drag/`.
pub fn cleanup_stale_drag_files(max_age: Duration) {
    cleanup_stale_drag_files_in(&drag_temp_dir(), max_age);
}

fn cleanup_stale_drag_files_in(dir: &Path, max_age: Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten() {
        let path = entry.path();
        let is_mid = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("mid"));
        if !is_mid {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let Ok(modified) = meta.modified() else {
            continue;
        };
        if now.duration_since(modified).is_ok_and(|age| age >= max_age) {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// Initiate a native OS file drag session for `file_path` (must exist on disk).
///
/// On macOS, initiates a Cocoa `NSDraggingSession` (`NSDragOperationCopy`) on
/// the current plugin `NSView` with the native `.mid` file URL and system icon.
/// On platforms or host contexts where an active drag event cannot be acquired,
/// returns `Err(...)` so the caller can fall back to `Save .mid...`.
pub fn start_native_file_drag(file_path: &Path) -> Result<(), String> {
    if !file_path.is_file() {
        return Err(format!("drag file does not exist: {}", file_path.display()));
    }
    record_drag_out_path(file_path);

    #[cfg(target_os = "macos")]
    {
        macos::start_cocoa_file_drag(file_path)
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = file_path;
        Err("native OS drag-out is implemented on macOS; use Save .mid instead".into())
    }
}

#[cfg(target_os = "macos")]
#[allow(unexpected_cfgs)]
mod macos {
    use std::path::Path;
    use std::sync::{Once, OnceLock};

    use cocoa::appkit::NSApp;
    use cocoa::base::{id, nil, BOOL, YES};
    use cocoa::foundation::{NSArray, NSPoint, NSRect, NSSize, NSString};
    use objc::declare::ClassDecl;
    use objc::runtime::{Class, Object, Sel};
    use objc::{class, msg_send, sel, sel_impl};

    const NS_DRAG_OPERATION_COPY: usize = 1;
    const NS_EVENT_TYPE_LEFT_MOUSE_DOWN: usize = 1;
    const NS_EVENT_TYPE_LEFT_MOUSE_DRAGGED: usize = 6;

    static REGISTER_DRAG_SOURCE: Once = Once::new();
    /// Process-lifetime singleton `NSDraggingSource` instance.
    ///
    /// AppKit's `beginDraggingSessionWithItems:event:source:` is asynchronous and
    /// does not retain `source` on all macOS versions, so keeping an immortal
    /// singleton avoids any use-after-free while dragging across host DAW windows.
    static DRAG_SOURCE_SINGLETON: OnceLock<usize> = OnceLock::new();

    fn drag_source_class() -> &'static Class {
        REGISTER_DRAG_SOURCE.call_once(|| {
            if Class::get("MaacMidiDragSource").is_some() {
                return;
            }
            if let Some(superclass) = Class::get("NSObject") {
                if let Some(mut decl) = ClassDecl::new("MaacMidiDragSource", superclass) {
                    extern "C" fn source_op_mask(
                        _this: &Object,
                        _cmd: Sel,
                        _session: id,
                        _context: isize,
                    ) -> usize {
                        NS_DRAG_OPERATION_COPY
                    }
                    extern "C" fn ignore_modifiers(
                        _this: &Object,
                        _cmd: Sel,
                        _session: id,
                    ) -> BOOL {
                        YES
                    }
                    unsafe {
                        decl.add_method(
                            sel!(draggingSession:sourceOperationMaskForDraggingContext:),
                            source_op_mask as extern "C" fn(&Object, Sel, id, isize) -> usize,
                        );
                        decl.add_method(
                            sel!(ignoreModifierKeysForDraggingSession:),
                            ignore_modifiers as extern "C" fn(&Object, Sel, id) -> BOOL,
                        );
                    }
                    decl.register();
                }
            }
        });
        Class::get("MaacMidiDragSource").expect("MaacMidiDragSource class registered")
    }

    unsafe fn drag_source_singleton() -> id {
        let ptr = *DRAG_SOURCE_SINGLETON.get_or_init(|| {
            let cls = drag_source_class();
            let obj: id = msg_send![cls, new];
            obj as usize
        });
        ptr as id
    }

    unsafe fn find_window_under_point(app: id, screen_pt: NSPoint) -> id {
        let windows: id = msg_send![app, orderedWindows];
        if windows != nil {
            let count = NSArray::count(windows);
            for i in 0..count {
                let w: id = NSArray::objectAtIndex(windows, i);
                if w == nil {
                    continue;
                }
                let visible: BOOL = msg_send![w, isVisible];
                if visible != YES {
                    continue;
                }
                let frame: NSRect = msg_send![w, frame];
                let inside = screen_pt.x >= frame.origin.x
                    && screen_pt.x <= frame.origin.x + frame.size.width
                    && screen_pt.y >= frame.origin.y
                    && screen_pt.y <= frame.origin.y + frame.size.height;
                if inside {
                    return w;
                }
            }
        }
        let key_win: id = msg_send![app, keyWindow];
        if key_win != nil {
            return key_win;
        }
        msg_send![app, mainWindow]
    }

    /// Return a valid mouse-down/mouse-dragged `NSEvent` and its `NSWindow`.
    ///
    /// Because `egui`/`baseview` ticks on an `NSTimer`, `[NSApp currentEvent]` is
    /// often `nil` or a non-mouse-drag event by the time `drag_started()` fires.
    /// AppKit requires a mouse-down or mouse-dragged event for
    /// `beginDraggingSessionWithItems:event:source:`, so we synthesize one on the
    /// window under the pointer whenever `currentEvent` is not suitable.
    unsafe fn resolve_drag_event_and_window(app: id) -> Result<(id, id), String> {
        let current: id = msg_send![app, currentEvent];
        if current != nil {
            let ev_type: usize = msg_send![current, type];
            let win: id = msg_send![current, window];
            if win != nil
                && matches!(
                    ev_type,
                    NS_EVENT_TYPE_LEFT_MOUSE_DOWN | NS_EVENT_TYPE_LEFT_MOUSE_DRAGGED
                )
            {
                return Ok((current, win));
            }
        }

        let screen_pt: NSPoint = msg_send![class!(NSEvent), mouseLocation];
        let win = find_window_under_point(app, screen_pt);
        if win == nil {
            return Err("no host NSWindow available for MIDI drag".into());
        }
        let win_pt: NSPoint = msg_send![win, convertPointFromScreen: screen_pt];
        let win_num: isize = msg_send![win, windowNumber];
        let proc_info: id = msg_send![class!(NSProcessInfo), processInfo];
        let uptime: f64 = msg_send![proc_info, systemUptime];
        let synthetic: id = msg_send![
            class!(NSEvent),
            mouseEventWithType: NS_EVENT_TYPE_LEFT_MOUSE_DRAGGED
            location: win_pt
            modifierFlags: 0usize
            timestamp: uptime
            windowNumber: win_num
            context: nil
            eventNumber: 0isize
            clickCount: 1isize
            pressure: 1.0f32
        ];
        if synthetic == nil {
            return Err("failed to synthesize NSEvent for MIDI drag".into());
        }
        Ok((synthetic, win))
    }

    pub fn start_cocoa_file_drag(file_path: &Path) -> Result<(), String> {
        let path_str = file_path
            .to_str()
            .ok_or_else(|| "non-UTF8 MIDI path".to_string())?;

        unsafe {
            let app: id = NSApp();
            if app == nil {
                return Err("NSApp unavailable".into());
            }
            let (event, window) = resolve_drag_event_and_window(app)?;
            let content_view: id = msg_send![window, contentView];
            if content_view == nil {
                return Err("host window has no contentView".into());
            }

            let win_pt: NSPoint = msg_send![event, locationInWindow];
            let hit_view: id = msg_send![content_view, hitTest: win_pt];
            let view: id = if hit_view != nil {
                hit_view
            } else {
                content_view
            };
            let local_pt: NSPoint = msg_send![view, convertPoint: win_pt fromView: nil];

            let ns_path: id = NSString::alloc(nil).init_str(path_str);
            if ns_path == nil {
                return Err("failed to allocate NSString".into());
            }
            let file_url: id = msg_send![class!(NSURL), fileURLWithPath: ns_path];
            if file_url == nil {
                let _: () = msg_send![ns_path, release];
                return Err("failed to construct NSURL".into());
            }

            let drag_item: id = msg_send![class!(NSDraggingItem), alloc];
            let drag_item: id = msg_send![drag_item, initWithPasteboardWriter: file_url];
            if drag_item == nil {
                let _: () = msg_send![ns_path, release];
                return Err("failed to construct NSDraggingItem".into());
            }

            // Use the system MIDI document icon for clean visual feedback while dragging.
            let workspace: id = msg_send![class!(NSWorkspace), sharedWorkspace];
            let icon: id = msg_send![workspace, iconForFile: ns_path];
            let _: () = msg_send![ns_path, release];

            let frame = NSRect::new(
                NSPoint::new(local_pt.x - 16.0, local_pt.y - 16.0),
                NSSize::new(32.0, 32.0),
            );
            let _: () = msg_send![drag_item, setDraggingFrame: frame contents: icon];

            let items: id = NSArray::arrayWithObject(nil, drag_item);
            let drag_source = drag_source_singleton();
            let session: id = msg_send![
                view,
                beginDraggingSessionWithItems: items
                event: event
                source: drag_source
            ];
            let _: () = msg_send![drag_item, release];

            if session == nil {
                return Err("NSView declined dragging session".into());
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_missing_drag_file() {
        let err = start_native_file_drag(Path::new("/nonexistent/maac-drag-test.mid")).unwrap_err();
        assert!(err.contains("does not exist"));
    }

    #[test]
    fn recognizes_own_drag_temp_paths_and_rejects_external_mid_files() {
        let dir = drag_temp_dir();
        let _ = std::fs::create_dir_all(&dir);
        let own_raw = dir.join("song-piano-p1-1.mid");
        std::fs::write(&own_raw, b"MThd").unwrap();
        assert!(is_own_drag_out_path(&own_raw));

        // Canonicalized path (e.g. /private/var/... on macOS) must also match!
        if let Ok(canon) = std::fs::canonicalize(&own_raw) {
            assert!(is_own_drag_out_path(&canon));
        }

        // Unrelated .mid outside drag temp dir must NOT be rejected.
        let external_dir = std::env::temp_dir().join("maac_arranger_external_drop_test");
        let _ = std::fs::create_dir_all(&external_dir);
        let external_mid = external_dir.join("user_idea.mid");
        std::fs::write(&external_mid, b"MThd").unwrap();
        assert!(!is_own_drag_out_path(&external_mid));

        // Recording an explicit active drag path also guards it.
        let active_mid = external_dir.join("active_drag_only.mid");
        std::fs::write(&active_mid, b"MThd").unwrap();
        record_drag_out_path(&active_mid);
        assert!(is_own_drag_out_path(&active_mid));
        // Clear active path so subsequent checks stay clean.
        if let Ok(mut slot) = ACTIVE_DRAG_PATH.lock() {
            *slot = None;
        }
        assert!(!is_own_drag_out_path(&active_mid));

        let _ = std::fs::remove_file(&own_raw);
        let _ = std::fs::remove_dir_all(&external_dir);
    }

    #[test]
    fn cleanup_stale_drag_files_only_removes_old_mid_files() {
        let dir = std::env::temp_dir().join("maac_arranger_stale_cleanup_test");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let fresh_mid = dir.join("fresh.mid");
        let other_txt = dir.join("keep.txt");
        std::fs::write(&fresh_mid, b"MThd").unwrap();
        std::fs::write(&other_txt, b"keep").unwrap();

        // With a 1-hour threshold, fresh .mid is preserved.
        cleanup_stale_drag_files_in(&dir, Duration::from_secs(3600));
        assert!(fresh_mid.is_file());
        assert!(other_txt.is_file());

        // With a zero threshold, .mid is cleaned up while non-.mid stays untouched.
        cleanup_stale_drag_files_in(&dir, Duration::ZERO);
        assert!(!fresh_mid.exists());
        assert!(other_txt.is_file());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
