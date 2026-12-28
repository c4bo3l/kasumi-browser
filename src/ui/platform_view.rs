//! Cross-platform native child window embedding for CEF browser views.
//!
//! Each CEF browser renders into its own OS-native view (NSView on macOS,
//! HWND child window on Windows, X11 window on Linux). We embed that view
//! underneath our egui chrome by reparenting / repositioning it every time
//! the outer winit window resizes or the active tab changes.

#![allow(dead_code)]

/// A rectangle describing where the CEF content should sit inside the outer
/// winit window, in logical points / device-independent pixels.
///
/// The vertical workspace rail and top HUD occupy the left/top edges, and the
/// docked DevTools panel reserves the bottom edge, so content starts below and
/// right of them. macOS `NSView` frames use this unit. Windows
/// `CreateWindowEx`/`SetWindowPos` and X11 take physical pixels, so both CEF's
/// initial `WindowInfo.bounds` and the platform view APIs use `scale_factor`
/// to convert at the call site.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContentRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub scale_factor: f64,
}

impl ContentRect {
    /// Compute the logical content rect from the full window physical size and
    /// the logical left/top/bottom insets. Every inset uses saturating math so
    /// tiny or invalid windows never underflow or panic.
    pub fn from_window(
        physical_width: u32,
        physical_height: u32,
        scale_factor: f64,
        left_inset: f32,
        top_inset: f32,
        bottom_inset: f32,
    ) -> Self {
        let scale = if scale_factor.is_finite() && scale_factor > 0.0 {
            scale_factor
        } else {
            1.0
        };
        let logical_width = (physical_width as f64 / scale).round() as u32;
        let logical_height = (physical_height as f64 / scale).round() as u32;
        let inset = |value: f32| -> u32 {
            if value.is_finite() && value > 0.0 {
                value.round() as u32
            } else {
                0
            }
        };
        let x = inset(left_inset).min(logical_width);
        let y = inset(top_inset).min(logical_height);
        let bottom = inset(bottom_inset).min(logical_height.saturating_sub(y));
        Self {
            x,
            y,
            width: logical_width.saturating_sub(x),
            height: logical_height.saturating_sub(y).saturating_sub(bottom),
            scale_factor: scale,
        }
    }

    /// Convert a logical rect to physical pixels for APIs that need them.
    pub fn to_physical(self) -> (u32, u32, u32, u32) {
        let s = self.scale_factor;
        (
            (self.x as f64 * s).round() as u32,
            (self.y as f64 * s).round() as u32,
            (self.width as f64 * s).round() as u32,
            (self.height as f64 * s).round() as u32,
        )
    }
}

use cef::sys::cef_window_handle_t;

/// CEF's native window handle is a raw pointer on macOS, an `HWND` newtype on
/// Windows, and an XID integer on Linux. Every function in this module takes
/// `*mut c_void`, so these helpers keep that conversion in one audited place.
#[cfg(target_os = "macos")]
pub(crate) fn cef_handle_as_ptr(handle: cef_window_handle_t) -> *mut std::ffi::c_void {
    handle
}

#[cfg(target_os = "windows")]
pub(crate) fn cef_handle_as_ptr(handle: cef_window_handle_t) -> *mut std::ffi::c_void {
    // Windows CEF uses its own `HWND` newtype rather than a raw pointer.
    handle.0.cast::<std::ffi::c_void>()
}

#[cfg(target_os = "linux")]
pub(crate) fn cef_handle_as_ptr(handle: cef_window_handle_t) -> *mut std::ffi::c_void {
    handle as usize as *mut std::ffi::c_void
}

#[cfg(target_os = "macos")]
pub(crate) fn ptr_as_cef_handle(ptr: *mut std::ffi::c_void) -> cef_window_handle_t {
    ptr
}

#[cfg(target_os = "windows")]
pub(crate) fn ptr_as_cef_handle(ptr: *mut std::ffi::c_void) -> cef_window_handle_t {
    cef::sys::HWND(ptr.cast())
}

#[cfg(target_os = "linux")]
pub(crate) fn ptr_as_cef_handle(ptr: *mut std::ffi::c_void) -> cef_window_handle_t {
    ptr as usize as cef_window_handle_t
}

pub(crate) fn cef_handle_is_null(handle: cef_window_handle_t) -> bool {
    cef_handle_as_ptr(handle).is_null()
}

/// Whether the current platform can host Chromium DevTools as a docked child
/// window inside the main browser window. CEF 158 only creates Chrome-style
/// DevTools windows; macOS cannot reparent them as CEF child views, so the
/// macOS backend docks the DevTools NSWindow as a borderless child window.
pub fn supports_docked_devtools() -> bool {
    cfg!(target_os = "macos")
}

// ---------------------------------------------------------------------------
// macOS (NSView)
// ---------------------------------------------------------------------------
#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::c_void;

    use super::ContentRect;
    use objc2_app_kit::{NSView, NSWindow};
    use objc2_foundation::NSRect;

    /// Attach the CEF `NSView` as a child of the winit window's content view,
    /// position it in `rect`, and make it visible.
    ///
    /// # Safety
    /// Both `parent` and `child` must be valid, live Objective-C object
    /// pointers obtained from raw-window-handle / CEF respectively.
    pub unsafe fn show_view(
        parent: *mut std::ffi::c_void,
        child_ptr: *mut std::ffi::c_void,
        rect: ContentRect,
    ) -> Result<(), String> {
        if parent.is_null() || child_ptr.is_null() {
            return Err("show_view received a null NSView pointer".to_string());
        }
        let parent_view = unsafe { &*parent.cast::<NSView>() };
        let child = unsafe { &*child_ptr.cast::<NSView>() };
        // Add first so set_frame() can query the parent's coordinate system.
        unsafe { parent_view.addSubview(child) };
        set_frame(child, &rect);
        child.setHidden(false);
        Ok(())
    }

    /// Reposition the CEF `NSView` without changing its parent.
    ///
    /// # Safety
    /// `child` must be a valid live `NSView *`.
    pub unsafe fn resize_view(
        child_ptr: *mut std::ffi::c_void,
        rect: ContentRect,
    ) -> Result<(), String> {
        if child_ptr.is_null() {
            return Ok(());
        }
        let child = unsafe { &*child_ptr.cast::<NSView>() };
        set_frame(child, &rect);
        Ok(())
    }

    /// Hide the CEF `NSView` (without destroying it or its browser process).
    ///
    /// # Safety
    /// `child` must be a valid live `NSView *`.
    pub unsafe fn hide_view(child_ptr: *mut std::ffi::c_void) -> Result<(), String> {
        if child_ptr.is_null() {
            return Ok(());
        }
        let child = unsafe { &*child_ptr.cast::<NSView>() };
        child.setHidden(true);
        Ok(())
    }

    /// Detach the CEF `NSView` from the winit content view. This completes the
    /// native view teardown that CEF requires after `DoClose` returns true.
    ///
    /// # Safety
    /// `cef_ns_view` must be a valid live `NSView *`.
    pub unsafe fn detach_view(cef_ns_view: *mut c_void) {
        if cef_ns_view.is_null() {
            return;
        }
        let child = unsafe { &*cef_ns_view.cast::<NSView>() };
        unsafe { child.removeFromSuperview() };
        child.setHidden(true);
    }

    fn set_frame(view: &NSView, rect: &ContentRect) {
        // winit's content view is flipped (upper-left origin), while a plain
        // NSView is not. Query the actual parent instead of assuming one.
        let (parent_height, parent_is_flipped) = if let Some(sv) = unsafe { view.superview() } {
            (sv.frame().size.height, sv.isFlipped())
        } else {
            ((rect.y + rect.height) as f64, true)
        };
        let y = if parent_is_flipped {
            rect.y as f64
        } else {
            parent_height - (rect.y as f64) - (rect.height as f64)
        };
        let ns_rect = NSRect::new(
            objc2_foundation::NSPoint::new(rect.x as f64, y),
            objc2_foundation::NSSize::new(rect.width as f64, rect.height as f64),
        );
        tracing::debug!(
            "CEF view frame: origin=({:.1}, {:.1}) size=({:.1} x {:.1}), parent_flipped={}",
            ns_rect.origin.x,
            ns_rect.origin.y,
            ns_rect.size.width,
            ns_rect.size.height,
            parent_is_flipped
        );
        unsafe { view.setFrame(ns_rect) };
    }

    fn window_for_view(view: &NSView) -> Result<objc2::rc::Retained<NSWindow>, String> {
        view.window()
            .ok_or_else(|| "NSView has no NSWindow".to_string())
    }

    /// Convert a logical content rect (top-left origin in the main content
    /// view) into Cocoa screen coordinates for the DevTools child window.
    fn devtools_screen_frame(parent: &NSView, rect: ContentRect) -> Result<NSRect, String> {
        let parent_window = window_for_view(parent)?;
        let local = NSRect::new(
            objc2_foundation::NSPoint::new(rect.x as f64, rect.y as f64),
            objc2_foundation::NSSize::new(rect.width.max(1) as f64, rect.height.max(1) as f64),
        );
        let window_rect = parent.convertRect_toView(local, None);
        Ok(parent_window.convertRectToScreen(window_rect))
    }

    fn configure_docked_window(
        parent: *mut c_void,
        child_ptr: *mut c_void,
    ) -> Result<(objc2::rc::Retained<NSWindow>, objc2::rc::Retained<NSWindow>), String> {
        if parent.is_null() || child_ptr.is_null() {
            return Err("docked DevTools received a null NSView pointer".to_string());
        }
        let parent_view = unsafe { &*parent.cast::<NSView>() };
        let child_view = unsafe { &*child_ptr.cast::<NSView>() };
        let parent_window = window_for_view(parent_view)?;
        let child_window = window_for_view(child_view)?;
        if std::ptr::eq(&*parent_window, &*child_window) {
            return Err("DevTools view is already inside the main window".to_string());
        }
        // Keep the titled style so AppKit still lets the child window become
        // key and receive keyboard input, then hide all window chrome and let
        // the CEF view fill the full frame.
        child_window.setStyleMask(
            objc2_app_kit::NSWindowStyleMask::Titled
                | objc2_app_kit::NSWindowStyleMask::FullSizeContentView,
        );
        child_window.setTitleVisibility(objc2_app_kit::NSWindowTitleVisibility::Hidden);
        child_window.setTitlebarAppearsTransparent(true);
        child_window.setMovable(false);
        child_window.setHasShadow(false);
        for button in [0_isize, 1, 2] {
            let button_ptr: *mut objc2::runtime::AnyObject =
                unsafe { objc2::msg_send![&*child_window, standardWindowButton: button] };
            if !button_ptr.is_null() {
                let _: () = unsafe { objc2::msg_send![button_ptr, setHidden: true] };
            }
        }
        let already_child = child_window
            .parentWindow()
            .is_some_and(|current| std::ptr::eq(&*current, &*parent_window));
        if !already_child {
            let _: () = unsafe {
                objc2::msg_send![&*parent_window, addChildWindow: &*child_window, ordered: 1_isize]
            };
        }
        Ok((parent_window, child_window))
    }

    /// Dock a Chrome-style DevTools window as a borderless child window under
    /// the main window's bottom HUD.
    ///
    /// # Safety
    /// `parent` and `child` must be valid live `NSView *` pointers.
    pub unsafe fn dock_devtools_window(
        parent: *mut c_void,
        child_ptr: *mut c_void,
        rect: ContentRect,
    ) -> Result<(), String> {
        let (_, child_window) = configure_docked_window(parent, child_ptr)?;
        let parent_view = unsafe { &*parent.cast::<NSView>() };
        let frame = devtools_screen_frame(parent_view, rect)?;
        child_window.setFrame_display(frame, true);
        Ok(())
    }

    /// Show the docked DevTools child window and align it to the HUD rect.
    ///
    /// # Safety
    /// `parent` and `child` must be valid live `NSView *` pointers.
    pub unsafe fn show_docked_devtools(
        parent: *mut c_void,
        child_ptr: *mut c_void,
        rect: ContentRect,
    ) -> Result<(), String> {
        let (_, child_window) = configure_docked_window(parent, child_ptr)?;
        let parent_view = unsafe { &*parent.cast::<NSView>() };
        let frame = devtools_screen_frame(parent_view, rect)?;
        child_window.setFrame_display(frame, true);
        child_window.orderFront(None);
        Ok(())
    }

    /// Reposition the docked DevTools child window after a layout change.
    ///
    /// # Safety
    /// `parent` and `child` must be valid live `NSView *` pointers.
    pub unsafe fn resize_docked_devtools(
        parent: *mut c_void,
        child_ptr: *mut c_void,
        rect: ContentRect,
    ) -> Result<(), String> {
        if parent.is_null() || child_ptr.is_null() {
            return Ok(());
        }
        let parent_view = unsafe { &*parent.cast::<NSView>() };
        let child_view = unsafe { &*child_ptr.cast::<NSView>() };
        let child_window = window_for_view(child_view)?;
        let frame = devtools_screen_frame(parent_view, rect)?;
        child_window.setFrame_display(frame, true);
        Ok(())
    }

    /// Hide the docked DevTools window without destroying its browser.
    ///
    /// # Safety
    /// `child` must be a valid live `NSView *`.
    pub unsafe fn hide_docked_devtools(child_ptr: *mut c_void) -> Result<(), String> {
        if child_ptr.is_null() {
            return Ok(());
        }
        let child_view = unsafe { &*child_ptr.cast::<NSView>() };
        let Some(child_window) = child_view.window() else {
            return Ok(());
        };
        child_window.orderOut(None);
        Ok(())
    }

    /// Detach the DevTools window from its parent before CEF closes it.
    ///
    /// # Safety
    /// `child` must be a valid live `NSView *`.
    pub unsafe fn undock_devtools_window(child_ptr: *mut c_void) {
        if child_ptr.is_null() {
            return;
        }
        let child_view = unsafe { &*child_ptr.cast::<NSView>() };
        let Some(child_window) = child_view.window() else {
            return;
        };
        if let Some(parent_window) = child_window.parentWindow() {
            let _: () =
                unsafe { objc2::msg_send![&*parent_window, removeChildWindow: &*child_window] };
        }
    }
}

// ---------------------------------------------------------------------------
// Windows (HWND)
// ---------------------------------------------------------------------------
#[cfg(windows)]
mod win {
    use std::ffi::c_void;

    use super::ContentRect;
    use windows_sys::Win32::Foundation::HWND;

    /// Position the CEF child `HWND`.
    ///
    /// Windows uses `multi_threaded_message_loop = 1`, so CEF owns the child
    /// window on its own UI thread while winit owns the parent. The child is
    /// already created as a child of the parent by CEF; never call `SetParent`
    /// across threads. Async positioning and show calls avoid blocking on
    /// cross-thread `SendMessage`.
    ///
    /// # Safety
    /// `parent` and `child` must be valid, live Win32 window handles.
    pub unsafe fn show_view(
        parent: *mut c_void,
        child: *mut c_void,
        rect: ContentRect,
    ) -> Result<(), String> {
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        if parent.is_null() || child.is_null() {
            return Err("show_view received a null HWND".to_string());
        }
        let (parent_hwnd, cef_hwnd): (HWND, HWND) = (parent, child);
        if GetParent(cef_hwnd) != parent_hwnd {
            tracing::warn!(
                "CEF child HWND parent differs from the winit HWND; not reparenting across threads"
            );
        }
        let (x, y, width, height) = rect.to_physical();
        unsafe {
            SetWindowPos(
                cef_hwnd,
                HWND_TOP,
                x as i32,
                y as i32,
                width.max(1) as i32,
                height.max(1) as i32,
                SWP_ASYNCWINDOWPOS | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            ShowWindowAsync(cef_hwnd, SW_SHOW);
        }
        Ok(())
    }

    /// # Safety
    /// `child` must be a valid, live Win32 window handle.
    pub unsafe fn resize_view(child: *mut c_void, rect: ContentRect) -> Result<(), String> {
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        if child.is_null() {
            return Ok(());
        }
        let (x, y, width, height) = rect.to_physical();
        let ok = unsafe {
            SetWindowPos(
                child,
                std::ptr::null_mut(),
                x as i32,
                y as i32,
                width.max(1) as i32,
                height.max(1) as i32,
                SWP_ASYNCWINDOWPOS | SWP_NOACTIVATE | SWP_NOZORDER,
            )
        };
        if ok == 0 {
            let error = std::io::Error::last_os_error();
            let message = format!(
                "resize_view SetWindowPos failed for physical ({x}, {y}, {}x{}): {error}",
                width.max(1),
                height.max(1)
            );
            tracing::warn!("{message}");
            return Err(message);
        }
        tracing::debug!(
            "Windows CEF child resized to physical ({x}, {y}, {}x{})",
            width.max(1),
            height.max(1)
        );
        Ok(())
    }

    /// # Safety
    /// `child` must be a valid, live Win32 window handle.
    pub unsafe fn hide_view(child: *mut c_void) -> Result<(), String> {
        use windows_sys::Win32::UI::WindowsAndMessaging::*;
        if child.is_null() {
            return Ok(());
        }
        unsafe {
            ShowWindowAsync(child, SW_HIDE);
        }
        Ok(())
    }

    /// Destroy the child `HWND` to complete CEF's native browser teardown.
    ///
    /// # Safety
    /// `child` must be a valid live CEF child window handle.
    pub unsafe fn detach_view(child: *mut c_void) {
        use windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow;
        if !child.is_null() {
            unsafe {
                DestroyWindow(child);
            }
        }
    }
}
// ---------------------------------------------------------------------------
// Linux (X11)
// ---------------------------------------------------------------------------
#[cfg(target_os = "linux")]
mod linux {
    use std::ffi::c_void;
    use std::sync::OnceLock;

    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ConfigureWindowAux, ConnectionExt, Window};
    use x11rb::rust_connection::RustConnection;

    use super::ContentRect;

    /// X11 window IDs are carried as pointer values by the platform-agnostic
    /// interface. A single connection is reused for every low-frequency
    /// show/hide/resize operation. Cache the connection *and* any connect
    /// error so we never retry a failed connection from a CEF callback.
    fn connection() -> Result<&'static RustConnection, String> {
        static CONNECTION: OnceLock<Result<RustConnection, String>> = OnceLock::new();
        CONNECTION
            .get_or_init(|| {
                x11rb::connect(None)
                    .map(|(conn, _screen_number)| conn)
                    .map_err(|e| format!("X11 connect failed: {e}"))
            })
            .as_ref()
            .map_err(Clone::clone)
    }

    fn xid(handle: *mut c_void) -> Window {
        handle as usize as Window
    }

    /// # Safety
    /// `parent` and `child` must encode valid, live X11 window IDs.
    pub unsafe fn show_view(
        parent: *mut c_void,
        child: *mut c_void,
        rect: ContentRect,
    ) -> Result<(), String> {
        if parent.is_null() || child.is_null() {
            return Err("show_view received a null X11 window ID".to_string());
        }
        let conn = connection()?;
        let (x, y, width, height) = rect.to_physical();
        let parent_xid = xid(parent);
        let cef_xid = xid(child);
        conn.reparent_window(cef_xid, parent_xid, x as i16, y as i16)
            .map_err(|e| format!("X11 reparent_window failed: {e}"))?;
        conn.configure_window(
            cef_xid,
            &ConfigureWindowAux::new()
                .x(x as i32)
                .y(y as i32)
                .width(width)
                .height(height),
        )
        .map_err(|e| format!("X11 configure_window failed: {e}"))?;
        conn.map_window(cef_xid)
            .map_err(|e| format!("X11 map_window failed: {e}"))?;
        conn.flush().map_err(|e| format!("X11 flush failed: {e}"))?;
        Ok(())
    }

    /// # Safety
    /// `child` must encode a valid, live X11 window ID.
    pub unsafe fn resize_view(child: *mut c_void, rect: ContentRect) -> Result<(), String> {
        if child.is_null() {
            return Ok(());
        }
        let conn = connection()?;
        let (x, y, width, height) = rect.to_physical();
        conn.configure_window(
            xid(child),
            &ConfigureWindowAux::new()
                .x(x as i32)
                .y(y as i32)
                .width(width)
                .height(height),
        )
        .map_err(|e| format!("X11 configure_window failed: {e}"))?;
        conn.flush().map_err(|e| format!("X11 flush failed: {e}"))?;
        Ok(())
    }

    /// # Safety
    /// `child` must encode a valid, live X11 window ID.
    pub unsafe fn hide_view(child: *mut c_void) -> Result<(), String> {
        if child.is_null() {
            return Ok(());
        }
        let conn = connection()?;
        conn.unmap_window(xid(child))
            .map_err(|e| format!("X11 unmap_window failed: {e}"))?;
        conn.flush().map_err(|e| format!("X11 flush failed: {e}"))?;
        Ok(())
    }

    /// X11 teardown needs the connection handle, which is owned by the main
    /// loop. Hide/resize are sufficient here; closing the browser still works.
    ///
    /// # Safety
    /// `cef_xid` must encode a valid X11 window ID.
    pub unsafe fn detach_view(_cef_xid: *mut c_void) {
        tracing::debug!("detach_view is a no-op on X11");
    }
}

// ---------------------------------------------------------------------------
// Non-macOS docked DevTools fallbacks
// ---------------------------------------------------------------------------
#[cfg(not(target_os = "macos"))]
mod no_docked_devtools {
    use super::ContentRect;

    fn unsupported() -> Result<(), String> {
        Err("docked DevTools is only supported on macOS; opening in a window".to_string())
    }

    /// # Safety
    /// Pointers are unused by this fallback.
    pub unsafe fn dock_devtools_window(
        _parent: *mut std::ffi::c_void,
        _child: *mut std::ffi::c_void,
        _rect: ContentRect,
    ) -> Result<(), String> {
        unsupported()
    }

    /// # Safety
    /// Pointers are unused by this fallback.
    pub unsafe fn show_docked_devtools(
        _parent: *mut std::ffi::c_void,
        _child: *mut std::ffi::c_void,
        _rect: ContentRect,
    ) -> Result<(), String> {
        unsupported()
    }

    /// # Safety
    /// Pointers are unused by this fallback.
    pub unsafe fn resize_docked_devtools(
        _parent: *mut std::ffi::c_void,
        _child: *mut std::ffi::c_void,
        _rect: ContentRect,
    ) -> Result<(), String> {
        unsupported()
    }

    /// # Safety
    /// Pointers are unused by this fallback.
    pub unsafe fn hide_docked_devtools(_child: *mut std::ffi::c_void) -> Result<(), String> {
        Ok(())
    }

    /// # Safety
    /// Pointers are unused by this fallback.
    pub unsafe fn undock_devtools_window(_child: *mut std::ffi::c_void) {}
}

// ---------------------------------------------------------------------------
// Public re-exports — platform-agnostic surface for the rest of the codebase
// ---------------------------------------------------------------------------
#[cfg(target_os = "macos")]
pub use mac::{
    detach_view, dock_devtools_window, hide_docked_devtools, hide_view, resize_docked_devtools,
    resize_view, show_docked_devtools, show_view, undock_devtools_window,
};

#[cfg(not(target_os = "macos"))]
pub use no_docked_devtools::{
    dock_devtools_window, hide_docked_devtools, resize_docked_devtools, show_docked_devtools,
    undock_devtools_window,
};

#[cfg(windows)]
pub use win::{detach_view, hide_view, resize_view, show_view};

#[cfg(target_os = "linux")]
pub use linux::{detach_view, hide_view, resize_view, show_view};

#[cfg(test)]
#[path = "platform_view/tests.rs"]
mod tests;
