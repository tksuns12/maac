//! Native OS file drag-out for dragging generated `.mid` files straight from
//! the plugin UI onto host DAW tracks (REAPER, Ableton, FL Studio, Logic, Cubase).

use std::path::Path;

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
}
