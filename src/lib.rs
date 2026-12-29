#![allow(unused_unsafe)]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

mod app;
mod browser;
mod config;
mod events;
#[cfg(any(target_os = "linux", test))]
mod linux_sandbox;
mod sha256;
mod storage;
mod ui;
#[cfg(target_os = "windows")]
pub mod windows_entry;
mod workspace;

use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use app::KasumiBrowserApp;
use browser::hibernation::TabManager;
use browser::workspace_context::BANK_EXIT_CLEANUP_TIMEOUT;
use cef::CefString;
use config::{
    clamp_devtools_height, create_private_dir_all, create_private_dir_all_owned,
    create_private_temp_dir, rail_width, BrowserPreferences, DEVTOOLS_HEADER_HEIGHT,
    SHUTDOWN_MAX_WAIT_TICKS, TOP_HUD_HEIGHT,
};
use events::{BrowserEventSender, BrowserShortcut, DownloadState, UiAction};
use storage::db::{StorageHandle, StorageManager};
use ui::chrome::{
    ChromeOverlayRenderer, ChromeRenderer, ChromeState, ChromeTheme, TooltipRenderer,
    WebNotificationRenderer, WEB_NOTIFICATION_HEIGHT, WEB_NOTIFICATION_WIDTH,
};
use ui::platform_view::ContentRect;
use winit::application::ApplicationHandler;
#[cfg(target_os = "macos")]
use winit::event::DeviceId;
use winit::event::{ElementState, KeyEvent, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{Key, ModifiersState, NamedKey};
use winit::window::{Window, WindowId, WindowLevel};

/// Custom winit events used to wake the event loop from other threads and by
/// the macOS run-loop bridge.
#[derive(Debug, Clone, Copy, PartialEq)]
enum KasumiEvent {
    /// Sent by `BrowserEventSender` after a CEF or worker callback posts a
    /// `BrowserEvent`, so the event-driven loop drains it immediately.
    Wake,
    /// Sent after macOS CEF shutdown has run outside winit's single-entry
    /// event handler so the loop can exit safely.
    #[cfg(target_os = "macos")]
    ShutdownComplete,
    /// A shell shortcut captured by a macOS local NSEvent monitor before the
    /// key reaches the CEF child view. Re-dispatched through the winit event
    /// loop so all UI mutations stay on the main thread.
    #[cfg(target_os = "macos")]
    NativeShortcut(BrowserShortcut),
    /// Pointer movement captured while the CEF child view owns first-responder
    /// focus. Coordinates are logical points in winit's flipped content view.
    #[cfg(target_os = "macos")]
    NativeMouseMoved { x: f64, y: f64 },
}

/// `Send + Sync` wrapper around winit's event-loop proxy.
///
/// winit 0.30's `EventLoopProxy` is `Send` on every platform but only
/// implements `Sync` on some targets (Windows' proxy is `Send`-only).
/// `send_event(&self)` only posts to winit's thread-safe event queue, so sharing
/// the proxy behind this wrapper from the `BrowserEventSender` wake closure is
/// sound.
#[derive(Clone)]
struct WakeProxy(winit::event_loop::EventLoopProxy<KasumiEvent>);

// SAFETY: `EventLoopProxy::send_event` takes `&self` and only enqueues an event
// for the event loop; it performs no non-thread-safe mutation.
unsafe impl Sync for WakeProxy {}

impl WakeProxy {
    fn wake(&self) {
        let _ = self.0.send_event(KasumiEvent::Wake);
    }
}

// ---------------------------------------------------------------------------
// macOS: CEF external message pump via a main-thread CoreFoundation timer.
//
// winit 0.30 on macOS has a single-entry guard around its event handler, and
// `ApplicationHandler::about_to_wait` is still dispatched through that guard.
// Calling `cef::do_message_loop_work()` there re-enters winit when CEF pumps
// NSApp events. A CFRunLoop timer runs outside winit's handler, so the pump
// stays on the main thread (no extra pump thread) without re-entering it.
// ---------------------------------------------------------------------------
#[cfg(target_os = "macos")]
mod cf {
    use std::ffi::c_void;

    pub type CFAllocatorRef = *mut c_void;
    pub type CFRunLoopRef = *mut c_void;
    pub type CFRunLoopTimerRef = *mut c_void;
    pub type CFRunLoopObserverRef = *mut c_void;
    pub type CFStringRef = *const c_void;
    pub type CFIndex = isize;
    pub type CFOptionFlags = usize;
    pub type CFRunLoopTimerCallBack = unsafe extern "C" fn(CFRunLoopTimerRef, *mut c_void);
    pub type CFRunLoopObserverCallBack =
        unsafe extern "C" fn(CFRunLoopObserverRef, u32, *mut c_void);

    #[repr(C)]
    pub struct CFRunLoopObserverContext {
        pub version: CFIndex,
        pub info: *mut c_void,
        pub retain: Option<unsafe extern "C" fn(*const c_void) -> *const c_void>,
        pub release: Option<unsafe extern "C" fn(*const c_void)>,
        pub copy_description: Option<unsafe extern "C" fn(*const c_void) -> *const c_void>,
    }

    #[repr(C)]
    pub struct CFRunLoopTimerContext {
        pub version: CFIndex,
        pub info: *mut c_void,
        pub retain: Option<unsafe extern "C" fn(*const c_void) -> *const c_void>,
        pub release: Option<unsafe extern "C" fn(*const c_void)>,
        pub copy_description: Option<unsafe extern "C" fn(*const c_void) -> *const c_void>,
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        pub fn CFRunLoopGetMain() -> CFRunLoopRef;
        pub fn CFRunLoopTimerCreate(
            allocator: CFAllocatorRef,
            fire_date: f64,
            interval: f64,
            flags: CFOptionFlags,
            order: CFIndex,
            callout: CFRunLoopTimerCallBack,
            context: *const CFRunLoopTimerContext,
        ) -> CFRunLoopTimerRef;
        pub fn CFRunLoopAddTimer(
            run_loop: CFRunLoopRef,
            timer: CFRunLoopTimerRef,
            mode: CFStringRef,
        );
        pub fn CFRunLoopTimerInvalidate(timer: CFRunLoopTimerRef);
        pub fn CFRunLoopObserverCreate(
            allocator: CFAllocatorRef,
            activities: CFOptionFlags,
            repeats: u8,
            order: CFIndex,
            callout: CFRunLoopObserverCallBack,
            context: *const CFRunLoopObserverContext,
        ) -> CFRunLoopObserverRef;
        pub fn CFRunLoopAddObserver(
            run_loop: CFRunLoopRef,
            observer: CFRunLoopObserverRef,
            mode: CFStringRef,
        );
        pub fn CFRelease(cf: *const c_void);
        pub static kCFRunLoopCommonModes: CFStringRef;
    }
}

#[cfg(target_os = "macos")]
static CEF_PUMP_ACTIVE: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "macos")]
static CEF_PUMP_ENABLED: AtomicBool = AtomicBool::new(true);

#[cfg(target_os = "macos")]
struct PumpGuard;

#[cfg(target_os = "macos")]
impl Drop for PumpGuard {
    fn drop(&mut self) {
        CEF_PUMP_ACTIVE.store(false, Ordering::Release);
    }
}

#[cfg(target_os = "macos")]
unsafe extern "C" fn cef_timer_callback(
    _timer: cf::CFRunLoopTimerRef,
    _info: *mut std::ffi::c_void,
) {
    // Once CEF shutdown starts, no further message-loop work is allowed.
    if !CEF_PUMP_ENABLED.load(Ordering::Acquire) {
        return;
    }
    // CEF's NSApp pump can fire this timer again through a nested run loop.
    if CEF_PUMP_ACTIVE.swap(true, Ordering::AcqRel) {
        return;
    }
    let _guard = PumpGuard;
    cef::do_message_loop_work();
}

#[cfg(target_os = "macos")]
struct CefPumpTimer {
    timer: cf::CFRunLoopTimerRef,
}

#[cfg(target_os = "macos")]
impl CefPumpTimer {
    fn start() -> Self {
        let context = cf::CFRunLoopTimerContext {
            version: 0,
            info: std::ptr::null_mut(),
            retain: None,
            release: None,
            copy_description: None,
        };

        unsafe {
            let timer = cf::CFRunLoopTimerCreate(
                std::ptr::null_mut(),
                0.0,         // fire immediately
                1.0 / 120.0, // ~120 Hz; matches the external-message-pump cadence
                0,
                0, // order
                cef_timer_callback,
                &context,
            );
            cf::CFRunLoopAddTimer(cf::CFRunLoopGetMain(), timer, cf::kCFRunLoopCommonModes);
            Self { timer }
        }
    }
}

#[cfg(target_os = "macos")]
impl Drop for CefPumpTimer {
    fn drop(&mut self) {
        unsafe {
            cf::CFRunLoopTimerInvalidate(self.timer);
            cf::CFRelease(self.timer.cast_const());
        }
    }
}

#[cfg(target_os = "macos")]
static CEF_SHUTDOWN_SCHEDULED: AtomicBool = AtomicBool::new(false);
#[cfg(target_os = "macos")]
static CEF_SHUTDOWN_DONE: AtomicBool = AtomicBool::new(false);
#[cfg(target_os = "macos")]
static SHUTDOWN_PROXY: OnceLock<winit::event_loop::EventLoopProxy<KasumiEvent>> = OnceLock::new();

#[cfg(target_os = "macos")]
static SHORTCUT_PROXY: OnceLock<winit::event_loop::EventLoopProxy<KasumiEvent>> = OnceLock::new();

#[cfg(target_os = "macos")]
unsafe extern "C" fn mac_occlusion_update_noop(
    _this: *mut std::ffi::c_void,
    _cmd: *const std::ffi::c_void,
) {
}

/// Chromium's `WebContentsOcclusionCheckerMac` schedules a zero-delay
/// `performOcclusionStateUpdates` on window/browser close. `cef::shutdown()`
/// destroys the content client singleton, so if that delayed perform fires
/// afterwards it dereferences freed memory and crashes the process. Cancel any
/// pending request around `cef::shutdown()` and neutralize the method so a
/// notification-driven reschedule during AppKit teardown is also a no-op; this
/// is safe before CEF loads or if the internal class changes.
#[cfg(target_os = "macos")]
fn neutralize_mac_occlusion_updates() {
    use std::ffi::c_void;
    use std::ptr;

    let class = unsafe { objc2::ffi::objc_getClass(c"WebContentsOcclusionCheckerMac".as_ptr()) };
    if class.is_null() {
        return;
    }
    let msg_send: unsafe extern "C" fn(*mut c_void, *const c_void) -> *mut c_void =
        unsafe { std::mem::transmute(objc2::ffi::objc_msgSend as *const ()) };
    let target = unsafe {
        msg_send(
            class as *mut c_void,
            sel_to_ptr(objc2::runtime::Sel::register(c"sharedInstance")),
        )
    };
    if target.is_null() {
        return;
    }
    let update_selector = objc2::runtime::Sel::register(c"performOcclusionStateUpdates");
    let nsobject = unsafe { objc2::ffi::objc_getClass(c"NSObject".as_ptr()) };
    if nsobject.is_null() {
        return;
    }
    let cancel: unsafe extern "C" fn(
        *mut c_void,
        *const c_void,
        *mut c_void,
        *const c_void,
        *mut c_void,
    ) = unsafe { std::mem::transmute(objc2::ffi::objc_msgSend as *const ()) };
    unsafe {
        cancel(
            nsobject as *mut c_void,
            sel_to_ptr(objc2::runtime::Sel::register(
                c"cancelPreviousPerformRequestsWithTarget:selector:object:",
            )),
            target,
            sel_to_ptr(update_selector),
            ptr::null_mut(),
        );
    }
    extern "C" {
        fn class_getInstanceMethod(cls: *mut c_void, name: *const c_void) -> *mut c_void;
        fn method_setImplementation(method: *mut c_void, imp: *mut c_void) -> *mut c_void;
    }
    let method =
        unsafe { class_getInstanceMethod(class as *mut c_void, sel_to_ptr(update_selector)) };
    if !method.is_null() {
        let noop: unsafe extern "C" fn(*mut c_void, *const c_void) = mac_occlusion_update_noop;
        unsafe {
            method_setImplementation(method, noop as *mut c_void);
        }
    }
}

#[cfg(target_os = "macos")]
unsafe extern "C" fn cef_shutdown_observer_callback(
    _observer: cf::CFRunLoopObserverRef,
    _activity: u32,
    _info: *mut std::ffi::c_void,
) {
    // `cef::shutdown()` dispatches NSApp events that can re-enter
    // `about_to_wait` and try to schedule another shutdown. The done flag is
    // set before the call, so those nested ticks become no-ops.
    CEF_SHUTDOWN_SCHEDULED.store(false, Ordering::Release);
    if CEF_SHUTDOWN_DONE.swap(true, Ordering::AcqRel) {
        return;
    }

    // Crucially, this runs from the run loop instead of from winit's
    // `about_to_wait` handler. `cef::shutdown()` dispatches NSApp events, and
    // doing that inside winit's single-entry handler panics with
    // "tried to handle event while another event is currently being handled".
    tracing::info!("Running deferred CEF shutdown outside the winit event handler");
    neutralize_mac_occlusion_updates();
    cef::shutdown();
    // CEF teardown can post window occlusion notifications that schedule the
    // same delayed perform while the content client is being destroyed.
    neutralize_mac_occlusion_updates();

    if let Some(proxy) = SHUTDOWN_PROXY.get() {
        let _ = proxy.send_event(KasumiEvent::ShutdownComplete);
    }
}

#[cfg(target_os = "macos")]
struct CefShutdownObserver;

#[cfg(target_os = "macos")]
impl CefShutdownObserver {
    /// Schedule a one-shot shutdown on the next run-loop pass, after the
    /// current winit event handler has returned.
    fn schedule() {
        if CEF_SHUTDOWN_DONE.load(Ordering::Acquire)
            || CEF_SHUTDOWN_SCHEDULED.swap(true, Ordering::AcqRel)
        {
            return;
        }

        let context = cf::CFRunLoopObserverContext {
            version: 0,
            info: std::ptr::null_mut(),
            retain: None,
            release: None,
            copy_description: None,
        };

        unsafe {
            // kCFRunLoopBeforeWaiting | kCFRunLoopAfterWaiting
            let activities: cf::CFOptionFlags = (1 << 5) | (1 << 6);
            let observer = cf::CFRunLoopObserverCreate(
                std::ptr::null_mut(),
                activities,
                0, // one-shot
                0, // order
                cef_shutdown_observer_callback,
                &context,
            );
            if observer.is_null() {
                CEF_SHUTDOWN_SCHEDULED.store(false, Ordering::Release);
                tracing::error!("Failed to create CEF shutdown observer");
                return;
            }
            cf::CFRunLoopAddObserver(cf::CFRunLoopGetMain(), observer, cf::kCFRunLoopCommonModes);
            // Intentionally leaked: the observer invalidates itself after its
            // single fire, and releasing it after CEF shutdown is unsafe.
        }
    }
}

// ---------------------------------------------------------------------------
// macOS native shortcut monitor.
//
// CEF's `on_pre_key_event` is not a reliable place for browser-chrome
// shortcuts on macOS: AppKit/CEF can consume `Cmd+,` before CEF sees it. An
// NSEvent local monitor runs earlier in the same main-thread event dispatch,
// so it can recognize shell shortcuts even while the CEF child view has focus
// and forward them to the winit event loop.
// ---------------------------------------------------------------------------
#[cfg(target_os = "macos")]
mod native_shortcuts {
    use crate::events::BrowserShortcut;
    use block2::RcBlock;
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2_app_kit::{NSEvent, NSEventMask, NSEventModifierFlags, NSView};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use std::ptr::NonNull;

    use super::{KasumiEvent, SHORTCUT_PROXY};

    const MAC_KEYCODE_F12: u16 = 0x58;

    /// Install the monitor and return it so the handler can keep it alive for
    /// the lifetime of the event loop.
    pub(crate) fn install() -> Option<Retained<AnyObject>> {
        let Some(proxy) = SHORTCUT_PROXY.get().cloned() else {
            tracing::warn!("Native shortcut monitor skipped: event loop proxy unavailable");
            return None;
        };

        let handler: RcBlock<dyn Fn(NonNull<NSEvent>) -> *mut NSEvent> =
            RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
                let event_ref = unsafe { event.as_ref() };
                let Some(shortcut) = shortcut_from_event(event_ref) else {
                    return event.as_ptr();
                };
                if proxy
                    .send_event(KasumiEvent::NativeShortcut(shortcut))
                    .is_ok()
                {
                    tracing::info!("Native shortcut captured: {:?}", shortcut);
                    // Returning nil stops AppKit from also delivering this
                    // key equivalent to winit or the web page.
                    std::ptr::null_mut()
                } else {
                    event.as_ptr()
                }
            });

        // SAFETY: the block's signature matches NSEvent's declared API, and the
        // returned monitor is retained by the caller for the app's lifetime.
        unsafe {
            NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &handler)
        }
    }

    /// Forward pointer movement from the main window while another view (the
    /// CEF child view) is first responder. AppKit sends `mouseMoved:` to the
    /// first responder, so winit's own view stops seeing moves after a page
    /// click. A local event monitor receives them regardless.
    pub(crate) fn install_mouse_monitor(
        window: &winit::window::Window,
    ) -> Option<Retained<AnyObject>> {
        let Some(proxy) = SHORTCUT_PROXY.get().cloned() else {
            tracing::warn!("Native mouse monitor skipped: event loop proxy unavailable");
            return None;
        };
        let handle = window.window_handle().ok()?;
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
            return None;
        };
        let view_ptr = appkit.ns_view.as_ptr().cast::<NSView>();
        if view_ptr.is_null() {
            return None;
        }
        let view: &NSView = unsafe { &*view_ptr };
        let mtm = objc2_foundation::MainThreadMarker::new()?;
        let main_window = view.window()?;
        let main_window_ptr = Retained::as_ptr(&main_window) as *const AnyObject;
        tracing::info!(
            "Native mouse monitor installed (window {:?})",
            main_window_ptr
        );

        let handler: RcBlock<dyn Fn(NonNull<NSEvent>) -> *mut NSEvent> =
            RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
                let event_ref = unsafe { event.as_ref() };
                let Some(event_window) = (unsafe { event_ref.window(mtm) }) else {
                    return event.as_ptr();
                };
                if Retained::as_ptr(&event_window) as *const AnyObject != main_window_ptr {
                    return event.as_ptr();
                }
                let window_point = unsafe { event_ref.locationInWindow() };
                let view_point = view.convertPoint_fromView(window_point, None);
                let _ = proxy.send_event(KasumiEvent::NativeMouseMoved {
                    x: view_point.x,
                    y: view_point.y,
                });
                event.as_ptr()
            });

        // SAFETY: the block's signature matches NSEvent's declared API, and the
        // returned monitor is retained by the caller for the app's lifetime.
        unsafe {
            NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::MouseMoved, &handler)
        }
    }

    fn shortcut_from_event(event: &NSEvent) -> Option<BrowserShortcut> {
        if unsafe { event.isARepeat() } {
            return None;
        }
        let flags = unsafe { event.modifierFlags() };
        let key_code = unsafe { event.keyCode() };
        let characters = unsafe { event.charactersIgnoringModifiers() }?.to_string();
        let key = characters.chars().next()?.to_ascii_lowercase();
        shortcut_from_parts(key, key_code, flags)
    }

    /// Pure classifier so the shortcut mapping is unit-testable without
    /// constructing native NSEvents.
    pub(crate) fn shortcut_from_parts(
        key: char,
        key_code: u16,
        flags: NSEventModifierFlags,
    ) -> Option<BrowserShortcut> {
        if key_code == MAC_KEYCODE_F12 {
            return Some(BrowserShortcut::OpenDevTools);
        }

        let primary = flags.contains(NSEventModifierFlags::Command)
            || flags.contains(NSEventModifierFlags::Control);
        let shift = flags.contains(NSEventModifierFlags::Shift);
        let option = flags.contains(NSEventModifierFlags::Option);
        if !primary || option {
            return None;
        }

        match key {
            'b' if shift => Some(BrowserShortcut::OpenBookmarkManager),
            'c' if shift => Some(BrowserShortcut::CopyUrl),
            'n' if shift => Some(BrowserShortcut::NewPrivateWindow),
            't' if shift => Some(BrowserShortcut::ReopenClosedTab),
            't' => Some(BrowserShortcut::NewTab),
            'w' if !shift => Some(BrowserShortcut::CloseTab),
            'f' if !shift => Some(BrowserShortcut::FindInPage),
            'p' if !shift => Some(BrowserShortcut::Print),
            'r' => Some(BrowserShortcut::ReloadPage {
                ignore_cache: shift,
            }),
            'l' | 'k' if !shift => Some(BrowserShortcut::OpenCommandPalette),
            'j' if !shift => Some(BrowserShortcut::OpenDownloads),
            'y' if !shift => Some(BrowserShortcut::OpenHistory),
            ',' | '.' if !shift => Some(BrowserShortcut::OpenSettings),
            'q' if !shift => Some(BrowserShortcut::Quit),
            'z' if !shift => Some(BrowserShortcut::ReopenClosedTab),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// macOS CrAppControlProtocol – required before CEF initialization
// ---------------------------------------------------------------------------
#[cfg(target_os = "macos")]
unsafe fn sel_to_ptr(sel: objc2::runtime::Sel) -> *const std::ffi::c_void {
    std::mem::transmute::<objc2::runtime::Sel, *const std::ffi::c_void>(sel)
}

#[cfg(target_os = "macos")]
fn setup_mac_application() {
    use std::ffi::{c_void, CString};

    static HANDLING_SEND_EVENT: AtomicBool = AtomicBool::new(false);

    extern "C" fn is_handling_send_event(
        _this: *mut c_void,
        _cmd: *mut c_void,
    ) -> objc2::runtime::Bool {
        objc2::runtime::Bool::new(HANDLING_SEND_EVENT.load(Ordering::Relaxed))
    }

    extern "C" fn set_handling_send_event(
        _this: *mut c_void,
        _cmd: *mut c_void,
        val: objc2::runtime::Bool,
    ) {
        HANDLING_SEND_EVENT.store(val.as_raw() != 0, Ordering::Relaxed);
    }

    fn send_menu_shortcut(shortcut: BrowserShortcut) {
        if let Some(proxy) = SHORTCUT_PROXY.get() {
            let _ = proxy.send_event(KasumiEvent::NativeShortcut(shortcut));
        }
    }

    extern "C" fn menu_new_tab(_this: *mut c_void, _cmd: *mut c_void, _sender: *mut c_void) {
        send_menu_shortcut(BrowserShortcut::NewTab);
    }

    extern "C" fn menu_new_incognito_window(
        _this: *mut c_void,
        _cmd: *mut c_void,
        _sender: *mut c_void,
    ) {
        send_menu_shortcut(BrowserShortcut::NewPrivateWindow);
    }

    extern "C" fn menu_close_tab(_this: *mut c_void, _cmd: *mut c_void, _sender: *mut c_void) {
        send_menu_shortcut(BrowserShortcut::CloseTab);
    }

    extern "C" fn menu_open_settings(_this: *mut c_void, _cmd: *mut c_void, _sender: *mut c_void) {
        send_menu_shortcut(BrowserShortcut::OpenSettings);
    }

    extern "C" fn menu_open_downloads(_this: *mut c_void, _cmd: *mut c_void, _sender: *mut c_void) {
        send_menu_shortcut(BrowserShortcut::OpenDownloads);
    }

    extern "C" fn menu_open_bookmarks(_this: *mut c_void, _cmd: *mut c_void, _sender: *mut c_void) {
        send_menu_shortcut(BrowserShortcut::OpenBookmarkManager);
    }

    extern "C" fn menu_open_history(_this: *mut c_void, _cmd: *mut c_void, _sender: *mut c_void) {
        send_menu_shortcut(BrowserShortcut::OpenHistory);
    }

    extern "C" fn menu_print(_this: *mut c_void, _cmd: *mut c_void, _sender: *mut c_void) {
        send_menu_shortcut(BrowserShortcut::Print);
    }

    extern "C" fn menu_quit(_this: *mut c_void, _cmd: *mut c_void, _sender: *mut c_void) {
        send_menu_shortcut(BrowserShortcut::Quit);
    }

    unsafe {
        let cls_name = CString::new("NSApplication").unwrap();
        let cls = objc2::ffi::objc_getClass(cls_name.as_ptr());
        if !cls.is_null() {
            let cls_mut = cls as *mut _;
            let is_sel = objc2::runtime::Sel::register(
                CString::new("isHandlingSendEvent").unwrap().as_c_str(),
            );
            let types_is = CString::new("c@:").unwrap();
            let imp_is: unsafe extern "C-unwind" fn() =
                std::mem::transmute(is_handling_send_event as *const ());
            objc2::ffi::class_addMethod(cls_mut, is_sel, imp_is, types_is.as_ptr());

            let set_sel = objc2::runtime::Sel::register(
                CString::new("setHandlingSendEvent:").unwrap().as_c_str(),
            );
            let types_set = CString::new("v@:c").unwrap();
            let imp_set: unsafe extern "C-unwind" fn() =
                std::mem::transmute(set_handling_send_event as *const ());
            objc2::ffi::class_addMethod(cls_mut, set_sel, imp_set, types_set.as_ptr());

            // Target/action selectors for the native macOS File menu. The menu
            // is installed later, once the winit event loop proxy is ready.
            let register_action =
                |name: &str, imp: extern "C" fn(*mut c_void, *mut c_void, *mut c_void)| {
                    let sel = objc2::runtime::Sel::register(
                        CString::new(name).unwrap_or_default().as_c_str(),
                    );
                    let types = CString::new("v@:@").unwrap_or_default();
                    let imp: unsafe extern "C-unwind" fn() = std::mem::transmute(imp as *const ());
                    objc2::ffi::class_addMethod(cls_mut, sel, imp, types.as_ptr());
                };
            register_action("kasumiNewTab:", menu_new_tab);
            register_action("kasumiNewIncognitoWindow:", menu_new_incognito_window);
            register_action("kasumiCloseTab:", menu_close_tab);
            register_action("kasumiOpenSettings:", menu_open_settings);
            register_action("kasumiOpenDownloads:", menu_open_downloads);
            register_action("kasumiOpenBookmarks:", menu_open_bookmarks);
            register_action("kasumiOpenHistory:", menu_open_history);
            register_action("kasumiPrint:", menu_print);
            register_action("kasumiQuitApp:", menu_quit);

            let proto_name = CString::new("CrAppControlProtocol").unwrap();
            let proto = objc2::ffi::objc_getProtocol(proto_name.as_ptr());
            if !proto.is_null() {
                objc2::ffi::class_addProtocol(cls_mut, proto);
            }

            // Trigger sharedApplication so the class is instantiated.
            let shared_sel = objc2::runtime::Sel::register(
                CString::new("sharedApplication").unwrap().as_c_str(),
            );
            let msg_send: unsafe extern "C" fn(*mut c_void, *const c_void) -> *mut c_void =
                std::mem::transmute(objc2::ffi::objc_msgSend as *const ());
            let _ = msg_send(cls as *mut c_void, sel_to_ptr(shared_sel));
        }
    }
}

/// Build the native macOS menu bar. Shell actions live directly in the app
/// menu so Settings and Downloads are discoverable without a separate File menu.
#[cfg(target_os = "macos")]
fn install_macos_main_menu() {
    use objc2::runtime::AnyObject;
    use objc2_app_kit::{NSApplication, NSMenu, NSMenuItem};
    use objc2_foundation::{MainThreadMarker, NSString};

    // This function is only called from the main thread in `resumed()`.
    let mtm = unsafe { MainThreadMarker::new_unchecked() };
    let app = NSApplication::sharedApplication(mtm);

    // An unbundled binary otherwise takes its app-menu title from the
    // executable name (`kasumi-browser`). Seed the bundle name as well as the
    // menu title so AppKit does not overwrite "Kasumi Browser" when installing
    // the main menu.
    unsafe { set_macos_bundle_name("Kasumi Browser") };

    let main_menu = NSMenu::new(mtm);
    unsafe { main_menu.setTitle(&NSString::from_str("Kasumi Browser")) };
    let target: &AnyObject = app.as_ref();

    let app_item = NSMenuItem::new(mtm);
    unsafe { app_item.setTitle(&NSString::from_str("Kasumi Browser")) };
    let app_menu = NSMenu::new(mtm);
    let app_version = NSMenuItem::new(mtm);
    unsafe {
        app_version.setTitle(&NSString::from_str(concat!(
            "Kasumi Browser ",
            env!("CARGO_PKG_VERSION")
        )));
        app_version.setEnabled(false);
    }
    app_menu.addItem(&app_version);
    app_menu.addItem(&NSMenuItem::separatorItem(mtm));

    let add_item = |title: &str, selector: objc2::runtime::Sel, key: &str| {
        let item = unsafe {
            app_menu.addItemWithTitle_action_keyEquivalent(
                &NSString::from_str(title),
                Some(selector),
                &NSString::from_str(key),
            )
        };
        unsafe { item.setTarget(Some(target)) };
    };

    add_item("New Tab", objc2::sel!(kasumiNewTab:), "t");
    // AppKit derives Command+Shift from the uppercase key equivalent.
    add_item(
        "New Incognito Window",
        objc2::sel!(kasumiNewIncognitoWindow:),
        "N",
    );
    add_item("Close Tab", objc2::sel!(kasumiCloseTab:), "w");
    app_menu.addItem(&NSMenuItem::separatorItem(mtm));
    add_item("Downloads…", objc2::sel!(kasumiOpenDownloads:), "j");
    // Uppercase B makes AppKit derive Command+Shift+B, matching the native
    // bookmark-manager shortcut and the command palette label.
    add_item("Bookmarks…", objc2::sel!(kasumiOpenBookmarks:), "B");
    add_item("History…", objc2::sel!(kasumiOpenHistory:), "y");
    add_item("Print…", objc2::sel!(kasumiPrint:), "p");
    add_item("Settings…", objc2::sel!(kasumiOpenSettings:), ",");
    app_menu.addItem(&NSMenuItem::separatorItem(mtm));

    let quit_item = unsafe {
        app_menu.addItemWithTitle_action_keyEquivalent(
            &NSString::from_str("Quit Kasumi Browser"),
            Some(objc2::sel!(kasumiQuitApp:)),
            &NSString::from_str("q"),
        )
    };
    unsafe { quit_item.setTarget(Some(target)) };
    app_item.setSubmenu(Some(&app_menu));
    main_menu.addItem(&app_item);

    app.setMainMenu(Some(&main_menu));
    // AppKit may rename the application item from the process bundle while the
    // menu is installed; reassert the visible label afterwards.
    unsafe {
        app_item.setTitle(&NSString::from_str("Kasumi Browser"));
        main_menu.setTitle(&NSString::from_str("Kasumi Browser"));
    }
}

/// Seed the macOS application identity for an unbundled development binary.
///
/// CEF's framework carries its own `CFBundleName` ("Chromium Embedded
/// Framework"). When the framework is loaded from an unbundled executable,
/// AppKit can inherit that name for the process and the app menu. Setting both
/// the user-defaults bundle keys and the process name keeps the menu showing
/// "Kasumi Browser" regardless of which source AppKit consults.
#[cfg(target_os = "macos")]
unsafe fn set_macos_bundle_name(name: &str) {
    use std::ffi::{c_void, CString};

    let value = objc2_foundation::NSString::from_str(name);

    // AppKit uses `NSProcessInfo.processName` for the visible app-menu title.
    // The private setter was renamed from `setName:` to `setProcessName:` in
    // recent macOS releases; probe both so an unbundled binary never crashes
    // on an unknown selector.
    if let (Ok(class_name), Ok(selector_name)) =
        (CString::new("NSProcessInfo"), CString::new("processInfo"))
    {
        let cls = objc2::ffi::objc_getClass(class_name.as_ptr());
        if !cls.is_null() {
            let process_info_sel = objc2::runtime::Sel::register(selector_name.as_c_str());
            let process_info_msg: unsafe extern "C" fn(*mut c_void, *const c_void) -> *mut c_void =
                std::mem::transmute(objc2::ffi::objc_msgSend as *const ());
            let process_info = process_info_msg(cls as *mut c_void, sel_to_ptr(process_info_sel));
            if !process_info.is_null() {
                // `respondsToSelector:` returns a BOOL (u8 on Apple platforms).
                let responds_msg: unsafe extern "C" fn(
                    *mut c_void,
                    *const c_void,
                    *const c_void,
                ) -> u8 = std::mem::transmute(objc2::ffi::objc_msgSend as *const ());
                let responds_sel = objc2::runtime::Sel::register(
                    CString::new("respondsToSelector:")
                        .unwrap_or_default()
                        .as_c_str(),
                );
                for setter in ["setProcessName:", "setName:"] {
                    if let Ok(setter_name) = CString::new(setter) {
                        let set_sel = objc2::runtime::Sel::register(setter_name.as_c_str());
                        if responds_msg(process_info, sel_to_ptr(responds_sel), sel_to_ptr(set_sel))
                            == 0
                        {
                            continue;
                        }
                        let set_name_msg: unsafe extern "C" fn(
                            *mut c_void,
                            *const c_void,
                            *mut c_void,
                        ) = std::mem::transmute(objc2::ffi::objc_msgSend as *const ());
                        set_name_msg(
                            process_info,
                            sel_to_ptr(set_sel),
                            &*value as *const objc2_foundation::NSString as *mut c_void,
                        );
                        break;
                    }
                }
            }
        }
    }

    let Ok(class_name) = CString::new("NSUserDefaults") else {
        return;
    };
    let cls = objc2::ffi::objc_getClass(class_name.as_ptr());
    if cls.is_null() {
        return;
    }

    let Ok(selector_name) = CString::new("standardUserDefaults") else {
        return;
    };
    let standard_sel = objc2::runtime::Sel::register(selector_name.as_c_str());
    let standard: unsafe extern "C" fn(*mut c_void, *const c_void) -> *mut c_void =
        std::mem::transmute(objc2::ffi::objc_msgSend as *const ());
    let defaults = standard(cls as *mut c_void, sel_to_ptr(standard_sel));
    if defaults.is_null() {
        return;
    }

    let Ok(setter_name) = CString::new("setObject:forKey:") else {
        return;
    };
    let setter_sel = objc2::runtime::Sel::register(setter_name.as_c_str());
    let setter: unsafe extern "C" fn(*mut c_void, *const c_void, *mut c_void, *mut c_void) =
        std::mem::transmute(objc2::ffi::objc_msgSend as *const ());
    // CEF reads these keys when deriving the process/app name. Seed every
    // common variant so none can reintroduce "Chromium Embedded Framework".
    for key_name in ["CFBundleName", "CFBundleDisplayName"] {
        let key = objc2_foundation::NSString::from_str(key_name);
        setter(
            defaults,
            sel_to_ptr(setter_sel),
            &*value as *const objc2_foundation::NSString as *mut c_void,
            &*key as *const objc2_foundation::NSString as *mut c_void,
        );
    }
}

// ---------------------------------------------------------------------------
// Kasumi Browser winit ApplicationHandler
// ---------------------------------------------------------------------------

struct KasumiBrowserHandler {
    // wgpu state initialized once the main window surface exists so adapter
    // selection is guaranteed surface-compatible across Windows/Linux/macOS.
    wgpu_instance: Option<wgpu::Instance>,
    adapter: Option<Arc<wgpu::Adapter>>,
    device: Option<Arc<wgpu::Device>>,
    queue: Option<Arc<wgpu::Queue>>,

    // Window + renderer – created in `resumed()`
    window: Option<Arc<Window>>,
    chrome: Option<ChromeRenderer>,
    tab_manager: Option<TabManager>,
    storage_handle: Option<StorageHandle>,
    needs_redraw: bool,

    // Transparent always-on-top overlay shared by the command palette and the
    // rail tab context menu. The CEF child view stays visible behind it.
    overlay_window: Option<Arc<Window>>,
    overlay_window_id: Option<WindowId>,
    overlay: Option<ChromeOverlayRenderer>,
    overlay_visible: bool,
    overlay_click_through: bool,
    overlay_focused: bool,
    /// On Windows layered overlays skip the continuous swapchain-style redraw
    /// loop; only repaint for state/input changes (and while readback pending).
    overlay_dirty: bool,

    // Transparent, click-through overlay for rail tooltips. A native window is
    // required so tooltips can appear above the CEF child view.
    tooltip_window: Option<Arc<Window>>,
    tooltip_window_id: Option<WindowId>,
    tooltip: Option<TooltipRenderer>,
    tooltip_visible: bool,
    tooltip_size: Option<(u32, u32)>,

    // Small always-on-top window for one clickable website notification. It is
    // separate from the shared modal overlay so clicks land on the card and the
    // rest of the page keeps receiving input.
    notification_window: Option<Arc<Window>>,
    notification_window_id: Option<WindowId>,
    notification: Option<WebNotificationRenderer>,
    notification_visible: bool,
    notification_size: Option<(u32, u32)>,

    // Current UI state (populated from CEF events in Phase 3+)
    chrome_state: ChromeState,

    // Keyboard modifier tracking
    modifiers: ModifiersState,

    // Shutdown state. CEF message-pump work is only ever performed from
    // `about_to_wait` so it can never re-enter winit's window event handler.
    shutdown_requested: bool,
    shutdown_browsers_closed: bool,
    shutdown_ticks: u32,
    /// Start of the bounded Banking cleanup wait during shutdown.
    shutdown_started_at: Option<std::time::Instant>,
    /// Set when Banking cleanup could not complete before the bounded exit
    /// wait elapsed; forces a nonzero exit and a persisted report.
    shutdown_bank_failure: bool,
    // Set once CEF shutdown is ready so reentrant `about_to_wait` ticks do not
    // re-log the same decision or reschedule the one-shot run-loop observer.
    shutdown_finalization_requested: bool,
    // Set once platform-appropriate `cef::shutdown()` has run so main() does
    // not tear CEF down twice. macOS shutdown is tracked by its run-loop
    // observer, so this field is only needed on non-macOS targets.
    #[cfg(not(target_os = "macos"))]
    cef_shutdown_completed: bool,
    // Set when wgpu/chrome/window startup failed; main() exits with status 1
    // after the regular CEF teardown path runs.
    startup_failed: bool,
    // Pre-CEF legacy profile-layout migration failure; blocks persistent and
    // Banking workspace spawns for this launch while private stays allowed.
    workspace_cache_hygiene_failure: Option<String>,
    // Startup quarantine-root preflight failure computed before the winit loop
    // starts so UI/CEF callbacks only check cached readiness.
    quarantine_preflight_failure: Option<String>,
    // Wakes the winit loop when a CEF/worker callback sends a BrowserEvent.
    wake_proxy: Option<WakeProxy>,

    // Kept alive so macOS continues intercepting shell shortcuts while the
    // CEF child view owns keyboard focus.
    #[cfg(target_os = "macos")]
    shortcut_monitor: Option<objc2::rc::Retained<objc2::runtime::AnyObject>>,
    /// Kept alive so pointer movement still reaches the chrome while CEF owns
    /// first-responder focus.
    #[cfg(target_os = "macos")]
    mouse_monitor: Option<objc2::rc::Retained<objc2::runtime::AnyObject>>,
    #[cfg(target_os = "macos")]
    last_native_mouse_poll: std::time::Instant,
    #[cfg(target_os = "macos")]
    last_native_pointer: Option<(f64, f64)>,
}

impl KasumiBrowserHandler {
    fn new() -> Self {
        Self {
            wgpu_instance: None,
            adapter: None,
            device: None,
            queue: None,
            window: None,
            chrome: None,
            tab_manager: None,
            storage_handle: None,
            needs_redraw: true,
            overlay_window: None,
            overlay_window_id: None,
            overlay: None,
            overlay_visible: false,
            overlay_click_through: false,
            overlay_focused: false,
            overlay_dirty: true,
            tooltip_window: None,
            tooltip_window_id: None,
            tooltip: None,
            tooltip_visible: false,
            tooltip_size: None,
            notification_window: None,
            notification_window_id: None,
            notification: None,
            notification_visible: false,
            notification_size: None,
            chrome_state: ChromeState::default(),
            modifiers: ModifiersState::default(),
            shutdown_requested: false,
            shutdown_browsers_closed: false,
            shutdown_ticks: 0,
            shutdown_started_at: None,
            shutdown_bank_failure: false,
            shutdown_finalization_requested: false,
            #[cfg(not(target_os = "macos"))]
            cef_shutdown_completed: false,
            startup_failed: false,
            workspace_cache_hygiene_failure: None,
            quarantine_preflight_failure: None,
            wake_proxy: None,
            #[cfg(target_os = "macos")]
            shortcut_monitor: None,
            #[cfg(target_os = "macos")]
            mouse_monitor: None,
            #[cfg(target_os = "macos")]
            last_native_mouse_poll: std::time::Instant::now(),
            #[cfg(target_os = "macos")]
            last_native_pointer: None,
        }
    }

    fn sync_chrome_overlay(&mut self, event_loop: &ActiveEventLoop) {
        self.chrome_state.promote_pending_toast();
        if self.shutdown_requested {
            self.hide_chrome_overlay();
            return;
        }
        if self.chrome_state.has_overlay() {
            self.ensure_chrome_overlay(event_loop);
            let Some(window) = self.overlay_window.as_ref() else {
                return;
            };
            let toast_only = self.chrome_state.is_toast_only();

            // Configure hit-testing before the window is shown so a toast can
            // never intercept a click meant for the CEF page.
            if toast_only != self.overlay_click_through {
                if let Err(e) = window.set_cursor_hittest(!toast_only) {
                    tracing::warn!("Overlay hit-test update unavailable: {e}");
                }
                self.overlay_click_through = toast_only;
            }
            // Only re-assert our own z-order while Kasumi is the active app. A
            // plain `WindowLevel::Normal` keeps the overlay above the browser
            // when focused, but lets another app cover it normally. Re-showing
            // or focusing while another app is active would make the find bar
            // float over that app and steal its keyboard focus.
            let overlay_front_allowed = overlay_front_allowed_for(
                app_is_active(),
                window.has_focus(),
                self.window.as_ref().is_some_and(|w| w.has_focus()),
                cfg!(any(target_os = "macos", target_os = "windows")),
            );
            if overlay_front_allowed && (!self.overlay_visible || window.is_visible() != Some(true))
            {
                window.set_visible(true);
                self.overlay_visible = true;
                self.overlay_dirty = true;
            }
            // Keep the overlay glued to the main window on every sync. winit can
            // delay Moved/ScaleFactorChanged while a window crosses displays,
            // and Cmd+F reuses the same native overlay instead of creating a
            // fresh one, so positioning only on the show transition can leave
            // the find bar stranded on the previous screen.
            self.position_chrome_overlay();

            // Modal overlays must own the keyboard while Kasumi is active.
            // Dragging the main window can reorder it in front while our cached
            // focus flag is still true, so re-assert ordering every active sync
            // instead of only on the transition. Toast-only overlays leave focus
            // on the page.
            let wants_overlay_focus = !toast_only;
            if overlay_front_allowed && wants_overlay_focus {
                window.focus_window();
                self.overlay_focused = true;
            } else if overlay_front_allowed && self.overlay_focused {
                if let Some(main) = self.window.as_ref() {
                    main.focus_window();
                }
                self.overlay_focused = false;
            }
            #[cfg(windows)]
            {
                if self.overlay_dirty || self.chrome_state.toast.is_some() {
                    window.request_redraw();
                }
            }
            #[cfg(not(windows))]
            window.request_redraw();
        } else {
            self.hide_chrome_overlay();
        }
    }

    fn ensure_chrome_overlay(&mut self, event_loop: &ActiveEventLoop) {
        if self.overlay_window.is_none() {
            let Some(main) = self.window.as_ref() else {
                return;
            };
            #[allow(unused_mut)]
            let mut attrs = Window::default_attributes()
                .with_title("Kasumi Command Palette")
                .with_inner_size(main.inner_size())
                .with_decorations(false)
                .with_resizable(false)
                .with_visible(false)
                .with_window_level(WindowLevel::Normal);
            #[cfg(not(windows))]
            {
                attrs = attrs.with_transparent(true);
            }
            #[cfg(windows)]
            {
                use winit::platform::windows::WindowAttributesExtWindows;
                attrs = attrs.with_skip_taskbar(true);
            }
            let overlay_window = match event_loop.create_window(attrs) {
                Ok(window) => Arc::new(window),
                Err(e) => {
                    tracing::error!("Failed to create command palette overlay: {}", e);
                    return;
                }
            };
            overlay_window.set_window_level(WindowLevel::Normal);
            self.overlay_window_id = Some(overlay_window.id());
            self.overlay_window = Some(overlay_window);
        }

        if self.overlay.is_none() {
            let (Some(window), Some(wgpu_instance), Some(adapter), Some(device), Some(queue)) = (
                self.overlay_window.as_ref(),
                self.wgpu_instance.as_ref(),
                self.adapter.as_ref(),
                self.device.as_ref(),
                self.queue.as_ref(),
            ) else {
                return;
            };
            let Some(overlay) = ChromeOverlayRenderer::new(
                Arc::clone(window),
                wgpu_instance,
                adapter,
                Arc::clone(device),
                Arc::clone(queue),
            ) else {
                tracing::error!("Failed to initialize the command palette overlay renderer");
                return;
            };
            self.overlay = Some(overlay);
        }
    }

    fn position_chrome_overlay(&self) {
        let (Some(main), Some(overlay)) = (self.window.as_ref(), self.overlay_window.as_ref())
        else {
            return;
        };
        let desired_size = main.inner_size();
        if overlay.inner_size() != desired_size {
            let _ = overlay.request_inner_size(desired_size);
        }
        // The overlay is undecorated, so its outer origin is its content origin.
        // Anchor it to the main window's current content origin to account for
        // macOS title bars and for windows moved to another display; egui
        // coordinates are relative to that content area.
        let target = match main.inner_position().or_else(|_| main.outer_position()) {
            Ok(origin) => overlay_screen_position(origin, (0.0, 0.0), main.scale_factor()),
            Err(_) => {
                // Last-resort fallback for platforms that cannot report a
                // window origin: center the overlay on the monitor containing
                // the main window so a multi-display move never leaves it on
                // the primary screen.
                let Some(monitor) = main.current_monitor() else {
                    return;
                };
                let monitor_origin = monitor.position();
                let monitor_size = monitor.size();
                let window_size = main.outer_size();
                winit::dpi::PhysicalPosition::new(
                    monitor_origin.x
                        + (monitor_size.width.saturating_sub(window_size.width) / 2) as i32,
                    monitor_origin.y
                        + (monitor_size.height.saturating_sub(window_size.height) / 2) as i32,
                )
            }
        };
        if overlay
            .outer_position()
            .map(|current| current != target)
            .unwrap_or(true)
        {
            overlay.set_outer_position(target);
        }
    }

    fn hide_chrome_overlay(&mut self) {
        if self.overlay_visible {
            if let Some(window) = self.overlay_window.as_ref() {
                if self.overlay_click_through {
                    if let Err(e) = window.set_cursor_hittest(true) {
                        tracing::warn!("Overlay hit-test reset unavailable: {e}");
                    }
                }
                let _ = window.set_visible(false);
            }
            self.overlay_visible = false;
            self.overlay_click_through = false;
            self.overlay_focused = false;
            self.overlay_dirty = true;
            if let Some(window) = self.window.as_ref() {
                window.focus_window();
                window.request_redraw();
            }
        }
    }

    /// Show, reposition, or hide the small clickable website-notification
    /// window. A modal prompt always hides it; the notification stays queued and
    /// reappears when the overlay closes.
    fn sync_web_notification_overlay(&mut self, event_loop: &ActiveEventLoop) {
        if self.shutdown_requested {
            self.hide_web_notification_overlay();
            return;
        }
        if let Some(expired) = self.chrome_state.expire_web_notification() {
            if let Some(tm) = self.tab_manager.as_mut() {
                tm.handle_ui_action(UiAction::DismissWebNotification {
                    tab_id: expired.tab_id,
                    notification_id: expired.id,
                });
            }
        }
        self.chrome_state.promote_pending_web_notification();

        if self.chrome_state.web_notification.is_none() || self.chrome_state.has_modal_overlay() {
            self.hide_web_notification_overlay();
            return;
        }

        let main_focused = self.window.as_ref().is_some_and(|w| w.has_focus());
        let notification_focused = self
            .notification_window
            .as_ref()
            .is_some_and(|w| w.has_focus());
        if !overlay_front_allowed_for(
            app_is_active(),
            notification_focused,
            main_focused,
            cfg!(any(target_os = "macos", target_os = "windows")),
        ) {
            self.hide_web_notification_overlay();
            return;
        }

        if self.notification_window.is_none() {
            #[allow(unused_mut)]
            let mut attrs = Window::default_attributes()
                .with_title("Kasumi Notification")
                .with_inner_size(winit::dpi::LogicalSize::new(
                    WEB_NOTIFICATION_WIDTH,
                    WEB_NOTIFICATION_HEIGHT,
                ))
                .with_decorations(false)
                .with_resizable(false)
                .with_active(false)
                .with_visible(false)
                .with_window_level(WindowLevel::AlwaysOnTop);
            #[cfg(not(windows))]
            {
                attrs = attrs.with_transparent(true);
            }
            #[cfg(windows)]
            {
                use winit::platform::windows::WindowAttributesExtWindows;
                attrs = attrs.with_skip_taskbar(true);
            }
            let window = match event_loop.create_window(attrs) {
                Ok(window) => Arc::new(window),
                Err(e) => {
                    tracing::error!("Failed to create web notification window: {e}");
                    return;
                }
            };
            window.set_window_level(WindowLevel::AlwaysOnTop);
            self.notification_window_id = Some(window.id());
            self.notification_window = Some(window);
        }

        if self.notification.is_none() {
            let (Some(window), Some(wgpu_instance), Some(adapter), Some(device), Some(queue)) = (
                self.notification_window.as_ref(),
                self.wgpu_instance.as_ref(),
                self.adapter.as_ref(),
                self.device.as_ref(),
                self.queue.as_ref(),
            ) else {
                return;
            };
            let Some(renderer) = WebNotificationRenderer::new(
                Arc::clone(window),
                wgpu_instance,
                adapter,
                Arc::clone(device),
                Arc::clone(queue),
            ) else {
                tracing::error!("Failed to initialize web notification renderer");
                return;
            };
            self.notification = Some(renderer);
        }

        let (Some(main), Some(window)) = (self.window.as_ref(), self.notification_window.as_ref())
        else {
            return;
        };
        let main_scale = effective_scale_factor(main.scale_factor());
        let main_size = main.inner_size();
        let logical_width = main_size.width as f64 / main_scale;
        let content_left = rail_width(self.chrome_state.rail_expanded) as f64;
        let x = (logical_width - WEB_NOTIFICATION_WIDTH as f64 - 16.0).max(content_left + 8.0);
        // Keep the notification inside the content area below the top HUD and
        // clear of a transient toast in the shared overlay.
        let content_top = TOP_HUD_HEIGHT as f64 + 16.0;
        let y = if self.chrome_state.toast.is_some() {
            content_top + 74.0
        } else {
            content_top
        };
        let content_origin = match main.inner_position().or_else(|_| main.outer_position()) {
            Ok(origin) => origin,
            Err(_) => return,
        };
        // Position before sizing: moving across displays can change the
        // window's backing scale factor, and the OS may resize its backing
        // pixels as it crosses. Sizing afterwards keeps the card at its
        // logical dimensions on the new display.
        window.set_outer_position(overlay_screen_position(
            content_origin,
            (x as f32, y as f32),
            main_scale,
        ));

        let size = web_notification_physical_size(window.scale_factor());
        if self.notification_size != Some((size.width, size.height)) {
            let _ = window.request_inner_size(size);
            self.notification_size = Some((size.width, size.height));
        }

        if !self.notification_visible {
            // winit's macOS `set_visible(true)` makes the new window key. A
            // notification must never steal keyboard focus, so use AppKit's
            // non-key ordering path there (and the normal path elsewhere).
            show_notification_window_without_focus(window);
            self.notification_visible = true;
        }
        window.request_redraw();
    }

    fn hide_web_notification_overlay(&mut self) {
        if self.notification_visible {
            if let Some(window) = self.notification_window.as_ref() {
                let _ = window.set_visible(false);
            }
            self.notification_visible = false;
        }
    }

    /// Poll the pointer at a modest rate as a fallback for macOS deliveries
    /// that stop after CEF takes first-responder focus.
    #[cfg(target_os = "macos")]
    fn poll_native_mouse(&mut self, event_loop: &ActiveEventLoop) {
        let now = std::time::Instant::now();
        if now.duration_since(self.last_native_mouse_poll) < std::time::Duration::from_millis(16) {
            return;
        }
        self.last_native_mouse_poll = now;
        let Some(window) = self.window.clone() else {
            return;
        };
        if self.shutdown_requested || !app_is_active() || window.is_visible() == Some(false) {
            return;
        }
        let position = native_pointer_position(&window);
        if position == self.last_native_pointer {
            return;
        }
        self.last_native_pointer = position;
        let scale = window.scale_factor();
        if !scale.is_finite() || scale <= 0.0 {
            return;
        }
        let event = match position {
            Some((x, y)) => WindowEvent::CursorMoved {
                device_id: DeviceId::dummy(),
                position: winit::dpi::PhysicalPosition::new(x * scale, y * scale),
            },
            None => WindowEvent::CursorLeft {
                device_id: DeviceId::dummy(),
            },
        };
        if let Some(chrome) = self.chrome.as_mut() {
            let _ = chrome.on_window_event(&window, &event);
        }
        window.request_redraw();
        self.sync_tooltip_overlay(event_loop);
    }

    /// Inject a CEF-focus pointer move into the chrome input state.
    #[cfg(target_os = "macos")]
    fn forward_native_mouse_move(&mut self, event_loop: &ActiveEventLoop, x: f64, y: f64) {
        let Some(window) = self.window.clone() else {
            return;
        };
        let scale = window.scale_factor();
        if !scale.is_finite() || scale <= 0.0 {
            return;
        }
        let position = winit::dpi::PhysicalPosition::new(x * scale, y * scale);
        let cursor_event = WindowEvent::CursorMoved {
            device_id: DeviceId::dummy(),
            position,
        };
        if let Some(chrome) = self.chrome.as_mut() {
            let _ = chrome.on_window_event(&window, &cursor_event);
        }
        window.request_redraw();
        self.sync_tooltip_overlay(event_loop);
    }

    fn sync_tooltip_overlay(&mut self, event_loop: &ActiveEventLoop) {
        if self.shutdown_requested || self.chrome_state.has_overlay() {
            self.hide_tooltip_overlay();
            return;
        }
        let Some(tooltip) = self.chrome_state.tooltip.clone() else {
            self.hide_tooltip_overlay();
            return;
        };

        let main_focused = self.window.as_ref().is_some_and(|w| w.has_focus());
        let tooltip_focused = self.tooltip_window.as_ref().is_some_and(|w| w.has_focus());
        if !overlay_front_allowed_for(
            app_is_active(),
            tooltip_focused,
            main_focused,
            cfg!(any(target_os = "macos", target_os = "windows")),
        ) {
            self.hide_tooltip_overlay();
            return;
        }

        if self.tooltip_window.is_none() {
            #[allow(unused_mut)]
            let mut attrs = Window::default_attributes()
                .with_title("Kasumi Tooltip")
                .with_inner_size(winit::dpi::LogicalSize::new(tooltip.width, tooltip.height))
                .with_decorations(false)
                .with_resizable(false)
                // Tooltips must sit above the CEF child view, which is a
                // native subview of the browser window. Creating the overlay
                // inactive avoids stealing key focus from the browser.
                .with_active(false)
                .with_visible(false)
                .with_window_level(WindowLevel::AlwaysOnTop);
            #[cfg(not(windows))]
            {
                attrs = attrs.with_transparent(true);
            }
            #[cfg(windows)]
            {
                use winit::platform::windows::WindowAttributesExtWindows;
                attrs = attrs.with_skip_taskbar(true);
            }
            let window = match event_loop.create_window(attrs) {
                Ok(window) => Arc::new(window),
                Err(e) => {
                    tracing::error!("Failed to create tooltip overlay: {e}");
                    return;
                }
            };
            window.set_window_level(WindowLevel::AlwaysOnTop);
            if let Err(e) = window.set_cursor_hittest(false) {
                tracing::warn!("Tooltip overlay click-through unavailable: {e}");
            }
            self.tooltip_window_id = Some(window.id());
            self.tooltip_window = Some(window);
        }

        if self.tooltip.is_none() {
            let (Some(window), Some(wgpu_instance), Some(adapter), Some(device), Some(queue)) = (
                self.tooltip_window.as_ref(),
                self.wgpu_instance.as_ref(),
                self.adapter.as_ref(),
                self.device.as_ref(),
                self.queue.as_ref(),
            ) else {
                return;
            };
            let Some(renderer) = TooltipRenderer::new(
                Arc::clone(window),
                wgpu_instance,
                adapter,
                Arc::clone(device),
                Arc::clone(queue),
            ) else {
                tracing::error!("Failed to initialize the tooltip overlay renderer");
                return;
            };
            self.tooltip = Some(renderer);
        }

        let scale = self.window.as_ref().map_or(1.0, |w| w.scale_factor());
        let size = (
            (tooltip.width * scale as f32).round().max(1.0) as u32,
            (tooltip.height * scale as f32).round().max(1.0) as u32,
        );
        let (Some(main), Some(overlay)) = (self.window.as_ref(), self.tooltip_window.as_ref())
        else {
            return;
        };
        if self.tooltip_size != Some(size) {
            let _ = overlay.request_inner_size(winit::dpi::PhysicalSize::new(size.0, size.1));
            self.tooltip_size = Some(size);
        }
        let origin = main.inner_position().or_else(|_| main.outer_position());
        if let Ok(origin) = origin {
            overlay.set_outer_position(overlay_screen_position(
                origin,
                (tooltip.anchor.x, tooltip.anchor.y),
                scale,
            ));
        }
        if !self.tooltip_visible {
            overlay.set_visible(true);
            if let Err(e) = overlay.set_cursor_hittest(false) {
                tracing::warn!("Tooltip overlay click-through unavailable: {e}");
            }
            // `winit::Window::set_visible(true)` maps to
            // `makeKeyAndOrderFront:` on macOS. Re-focus the browser so the
            // page keeps keyboard input while the tooltip floats above it.
            if app_is_active() {
                main.focus_window();
            }
            self.tooltip_visible = true;
            tracing::debug!(
                "Showing tooltip overlay at ({:.0}, {:.0}) size {:?}",
                tooltip.anchor.x,
                tooltip.anchor.y,
                (tooltip.width, tooltip.height)
            );
        }
        overlay.request_redraw();
    }

    fn hide_tooltip_overlay(&mut self) {
        if self.tooltip_visible {
            if let Some(window) = self.tooltip_window.as_ref() {
                let _ = window.set_visible(false);
            }
            self.tooltip_visible = false;
        }
        self.tooltip_size = None;
    }

    /// Record a fatal startup failure and let `about_to_wait` run the regular
    /// platform-appropriate CEF teardown before the process exits non-zero.
    fn fail_startup(&mut self, message: &str) {
        tracing::error!("{message}");
        self.startup_failed = true;
        self.shutdown_requested = true;
        self.needs_redraw = true;
    }

    fn exit_status(&self) -> i32 {
        if self.startup_failed || self.shutdown_bank_failure {
            1
        } else {
            0
        }
    }

    /// Begin the same graceful shutdown path used by the window close button.
    /// The actual CEF teardown runs from `about_to_wait`, never from a key event.
    fn request_shutdown(&mut self) {
        if self.shutdown_requested {
            return;
        }
        tracing::info!("Shutdown shortcut requested — deferring CEF shutdown to about_to_wait");
        self.shutdown_requested = true;
        self.needs_redraw = true;
        if let Some(window) = self.window.as_ref() {
            window.request_redraw();
        }
    }

    /// Dispatch a browser shortcut once, regardless of whether it came from
    /// winit, CEF, or the macOS native event monitor.
    fn handle_browser_shortcut(&mut self, shortcut: BrowserShortcut) {
        if self.shutdown_requested {
            return;
        }
        self.needs_redraw = true;
        match shortcut {
            BrowserShortcut::NewTab => {
                if let Some(tm) = self.tab_manager.as_mut() {
                    tm.handle_ui_action(UiAction::NewTab { url: None });
                }
            }
            BrowserShortcut::NewPrivateWindow => {
                if let Some(tm) = self.tab_manager.as_mut() {
                    tm.handle_ui_action(UiAction::NewPrivateWindow);
                }
            }
            BrowserShortcut::CloseTab => {
                if let Some(tm) = self.tab_manager.as_mut() {
                    if let Some(id) = tm.active_tab_id {
                        tm.handle_ui_action(UiAction::CloseTab { tab_id: id });
                    }
                }
            }
            BrowserShortcut::ReopenClosedTab => {
                if let Some(tm) = self.tab_manager.as_mut() {
                    tm.reopen_closed_tab();
                }
            }
            BrowserShortcut::OpenCommandPalette => {
                self.chrome_state.open_command_palette();
            }
            BrowserShortcut::OpenDevTools => {
                if let Some(tm) = self.tab_manager.as_mut() {
                    if let Some(id) = tm.active_tab_id {
                        tm.handle_ui_action(UiAction::OpenDevTools { tab_id: id });
                    }
                }
            }
            BrowserShortcut::FindInPage => {
                self.chrome_state.open_find_bar();
            }
            BrowserShortcut::ReloadPage { ignore_cache } => {
                if let Some(tm) = self.tab_manager.as_mut() {
                    if let Some(id) = tm.active_tab_id {
                        tm.handle_ui_action(UiAction::Reload {
                            tab_id: id,
                            ignore_cache,
                        });
                    }
                }
            }
            BrowserShortcut::Print => {
                if let Some(tm) = self.tab_manager.as_mut() {
                    if let Some(id) = tm.active_tab_id {
                        tm.handle_ui_action(UiAction::Print { tab_id: id });
                    }
                }
            }
            BrowserShortcut::OpenSettings => {
                self.chrome_state.open_settings();
            }
            BrowserShortcut::OpenDownloads => {
                self.chrome_state.toggle_downloads();
            }
            BrowserShortcut::OpenBookmarkManager => {
                self.chrome_state.open_bookmark_manager();
            }
            BrowserShortcut::OpenHistory => {
                self.handle_ui_actions(vec![UiAction::OpenHistory]);
            }
            BrowserShortcut::CopyUrl => {
                // The clipboard write itself happens in the next chrome frame,
                // where egui owns the platform clipboard.
                self.chrome_state.request_copy_url();
            }
            BrowserShortcut::Quit => self.request_shutdown(),
        }
        self.apply_layout();
    }

    /// Persist and apply a preference document emitted by the Settings UI.
    fn apply_preferences(&mut self, preferences: BrowserPreferences) {
        let mut preferences = preferences.normalized();
        if let Some(tm) = self.tab_manager.as_ref() {
            preferences = prune_workspace_storage_overrides(preferences, &tm.workspaces);
        }
        let rail_default_changed =
            self.chrome_state.preferences.rail_expanded != preferences.rail_expanded;
        self.chrome_state.set_preferences(preferences.clone());
        tracing::info!(
            "Applied preferences: search={}, home={}, adblock={}, idle={}m, workspace_storage={}, url_reputation_remote={}",
            preferences.search_engine.label(),
            preferences.home_url(),
            preferences.adblock_enabled,
            preferences.idle_timeout_minutes,
            preferences.workspace_storage_default.label(),
            if preferences.web_risk_api_key.is_empty()
                && preferences.web_risk_proxy.is_empty()
            {
                "local-only"
            } else {
                "configured"
            }
        );

        if let Some(storage) = self.storage_handle.as_ref() {
            storage.save_preferences(preferences.clone());
        }
        if let Some(tm) = self.tab_manager.as_mut() {
            tm.apply_preferences(&preferences);
        }

        if rail_default_changed {
            self.chrome_state.rail_expanded = preferences.rail_expanded;
        }
        self.apply_layout();
        self.needs_redraw = true;
        if let Some(window) = self.window.as_ref() {
            window.request_redraw();
        }
    }

    /// Recompute the single source of truth for native layout: page content
    /// below the top HUD right of the rail (and above docked DevTools), plus
    /// the docked DevTools view rect below its header. Settings coverage hides
    /// both native views without disturbing the rects.
    fn apply_layout(&mut self) {
        let Some(window) = self.window.as_ref() else {
            return;
        };
        let Some(tm) = self.tab_manager.as_mut() else {
            return;
        };
        let size = window.inner_size();
        let devtools_open = tm.active_devtools_docked();
        let (page, devtools) = compute_layout(
            size.width,
            size.height,
            window.scale_factor(),
            self.chrome_state.rail_expanded,
            self.chrome_state.devtools_height,
            devtools_open,
        );
        tm.resize(page);
        tm.set_devtools_rect(devtools);
    }

    /// Dispatch UI actions once, including preference persistence, so both the
    /// main window and the overlay window apply settings identically.
    fn handle_ui_actions(&mut self, actions: Vec<UiAction>) {
        if self.shutdown_requested {
            return;
        }
        if !actions.is_empty() {
            self.needs_redraw = true;
            self.overlay_dirty = true;
        }
        for action in actions {
            if let UiAction::ApplyPreferences(preferences) = &action {
                self.apply_preferences(preferences.clone());
            }
            if let UiAction::SetRailExpanded(expanded) = &action {
                tracing::debug!("Applying rail expansion action: expanded={expanded}");
                let mut preferences = self.chrome_state.preferences.clone();
                preferences.rail_expanded = *expanded;
                self.apply_preferences(preferences);
            }
            if let UiAction::OpenDownloads = &action {
                self.chrome_state.toggle_downloads();
            }
            if let UiAction::OpenHistory = &action {
                self.chrome_state.open_history();
            }
            if let UiAction::OpenDownloadFile { download_id } = &action {
                let path = self
                    .tab_manager
                    .as_ref()
                    .and_then(|tm| tm.download_snapshot(*download_id))
                    .filter(|download| download.state == DownloadState::Completed)
                    .map(|download| download.full_path);
                if let Some(path) = path {
                    open_download_path(&path, false);
                }
            }
            if let UiAction::RevealDownload { download_id } = &action {
                let path = self
                    .tab_manager
                    .as_ref()
                    .and_then(|tm| tm.download_snapshot(*download_id))
                    .filter(|download| download.state == DownloadState::Completed)
                    .map(|download| download.full_path);
                if let Some(path) = path {
                    open_download_path(&path, true);
                }
            }
            let cleanup_deleted_workspace = match &action {
                UiAction::DeleteWorkspace { workspace_id } => self
                    .tab_manager
                    .as_ref()
                    .is_some_and(|tm| tm.can_delete_workspace(*workspace_id)),
                _ => false,
            };
            if let Some(tm) = self.tab_manager.as_mut() {
                tm.handle_ui_action(action.clone());
            }
            if cleanup_deleted_workspace {
                if let UiAction::DeleteWorkspace { workspace_id } = action {
                    // Remove the deleted workspace's durable storage override
                    // only when TabManager actually accepted the deletion.
                    let mut preferences = self.chrome_state.preferences.clone();
                    if preferences
                        .workspace_storage_overrides
                        .remove(&workspace_id)
                        .is_some()
                    {
                        self.apply_preferences(preferences);
                    }
                }
            }
            self.apply_layout();
        }
    }
}

/// Derive the native page and docked DevTools view rects from the window,
/// rail, top HUD, and docked panel state. The DevTools rect is always computed
/// from the preferred panel height so a pending `show_dev_tools` request can
/// host its child view in the correct bottom band.
fn compute_layout(
    physical_width: u32,
    physical_height: u32,
    scale_factor: f64,
    rail_expanded: bool,
    devtools_height: f32,
    devtools_open: bool,
) -> (ContentRect, ContentRect) {
    let scale = effective_scale_factor(scale_factor);
    let logical_width = (physical_width as f64 / scale).round() as u32;
    let logical_height = (physical_height as f64 / scale).round() as u32;
    let panel = clamp_devtools_height(devtools_height, logical_height as f32);
    let bottom = if devtools_open { panel } else { 0.0 };
    let page = ContentRect::from_window(
        physical_width,
        physical_height,
        scale,
        rail_width(rail_expanded),
        TOP_HUD_HEIGHT,
        bottom,
    );
    let rail = rail_width(rail_expanded);
    let x = (rail.round().max(0.0) as u32).min(logical_width);
    let panel_rounded = panel.round().max(0.0) as u32;
    let header = (DEVTOOLS_HEADER_HEIGHT.min(panel)).round().max(0.0) as u32;
    let panel_top = logical_height.saturating_sub(panel_rounded);
    let view_y = panel_top.saturating_add(header).min(logical_height);
    let view_height = panel_rounded
        .saturating_sub(header)
        .min(logical_height.saturating_sub(view_y));
    let devtools = ContentRect {
        x,
        y: view_y,
        width: logical_width.saturating_sub(x),
        height: view_height,
        scale_factor: scale,
    };
    (page, devtools)
}

/// True when a main-window pointer position is over the CEF content area
/// instead of the native rail. Used to clear cached rail tooltips when the
/// cursor crosses into the child view, where egui receives no hover updates.
fn pointer_is_past_rail(physical_x: f64, scale_factor: f64, rail_expanded: bool) -> bool {
    scale_factor > 0.0 && physical_x / scale_factor >= rail_width(rail_expanded) as f64
}

/// True when the pointer sits over the page region (right of the rail and
/// below the top HUD). Top HUD hover can keep its tooltip while page entry
/// clears stale native tooltip state.
fn pointer_is_over_page(
    physical_x: f64,
    physical_y: f64,
    scale_factor: f64,
    rail_expanded: bool,
) -> bool {
    scale_factor.is_finite()
        && scale_factor > 0.0
        && pointer_is_past_rail(physical_x, scale_factor, rail_expanded)
        && physical_y / scale_factor >= TOP_HUD_HEIGHT as f64
}

/// Read the current pointer position in winit's flipped content-view points.
#[cfg(target_os = "macos")]
fn native_pointer_position(window: &Window) -> Option<(f64, f64)> {
    use objc2_app_kit::{NSEvent, NSView};
    use objc2_foundation::NSPoint;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let handle = window.window_handle().ok()?;
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        return None;
    };
    let view_ptr = appkit.ns_view.as_ptr().cast::<NSView>();
    if view_ptr.is_null() {
        return None;
    }
    // SAFETY: the view belongs to the live winit window and this runs on the
    // main thread.
    unsafe {
        let view: &NSView = &*view_ptr;
        let ns_window = view.window()?;
        let mouse = NSEvent::mouseLocation();
        let frame = ns_window.frame();
        let window_point = NSPoint::new(mouse.x - frame.origin.x, mouse.y - frame.origin.y);
        let view_point = view.convertPoint_fromView(window_point, None);
        let bounds = view.bounds();
        if view_point.x < 0.0
            || view_point.y < 0.0
            || view_point.x > bounds.size.width
            || view_point.y > bounds.size.height
        {
            return None;
        }
        Some((view_point.x, view_point.y))
    }
}

/// True while the macOS application itself is active. Winit also reports
/// window-level focus loss when a helper overlay is ordered front, so tooltip
/// clearing must look at AppKit rather than the window flag alone.
#[cfg(target_os = "macos")]
fn app_is_active() -> bool {
    use objc2::runtime::AnyObject;
    // SAFETY: `sharedApplication` and `isActive` are main-thread AppKit calls,
    // and this runs from winit's main-thread window-event handler.
    unsafe {
        let app: *mut AnyObject = objc2::msg_send![objc2::class!(NSApplication), sharedApplication];
        if app.is_null() {
            true
        } else {
            objc2::msg_send![app, isActive]
        }
    }
}

/// True while the Kasumi process owns the Windows foreground window. The CEF
/// child HWND owns focus while a page is active, so winit's window focus flag
/// for the parent main window is false; checking the foreground process keeps
/// shell shortcuts able to open the overlay from the page on Windows too.
#[cfg(target_os = "windows")]
fn app_is_active() -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId,
    };
    let foreground = unsafe { GetForegroundWindow() };
    if foreground.is_null() {
        return false;
    }
    let mut process_id = 0u32;
    unsafe {
        GetWindowThreadProcessId(foreground, &mut process_id);
    }
    process_id != 0 && process_id == std::process::id()
}

/// Linux has no equivalent app-level check here; treat a main window focus
/// loss as the app losing focus.
#[cfg(target_os = "linux")]
fn app_is_active() -> bool {
    false
}

/// Drop durable storage overrides whose workspace id no longer exists so a
/// stale preference entry cannot silently configure a future workspace.
fn prune_workspace_storage_overrides(
    mut preferences: BrowserPreferences,
    workspaces: &[crate::config::Workspace],
) -> BrowserPreferences {
    let valid: std::collections::HashSet<u64> = workspaces
        .iter()
        .filter(|workspace| !crate::config::Workspace::is_reserved_ephemeral_id(workspace.id))
        .map(|workspace| workspace.id)
        .collect();
    preferences
        .workspace_storage_overrides
        .retain(|workspace_id, _| valid.contains(workspace_id));
    preferences
}

/// Decide whether the bounded shutdown wait may proceed to CEF teardown.
fn shutdown_wait_ready(
    pending_browser_closes: u32,
    ticks: u32,
    bank_cleanup_pending: bool,
    bank_cleanup_elapsed: Option<std::time::Duration>,
    reputation_shutdown_pending: bool,
) -> bool {
    const REPUTATION_SHUTDOWN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
    let browser_done = pending_browser_closes == 0 || ticks >= SHUTDOWN_MAX_WAIT_TICKS;
    let bank_done = !bank_cleanup_pending
        || bank_cleanup_elapsed.is_some_and(|elapsed| elapsed >= BANK_EXIT_CLEANUP_TIMEOUT);
    let reputation_done = !reputation_shutdown_pending
        || bank_cleanup_elapsed.is_some_and(|elapsed| elapsed >= REPUTATION_SHUTDOWN_TIMEOUT);
    browser_done && bank_done && reputation_done
}

/// Decide whether the shared overlay may show and take focus. macOS and
/// Windows check process-level activation because the native CEF child view
/// (or a helper overlay) owns focus while the parent window reports unfocused;
/// Linux currently falls back to the window focus flags.
fn overlay_front_allowed_for(
    app_active: bool,
    overlay_focused: bool,
    main_focused: bool,
    use_process_activation: bool,
) -> bool {
    if use_process_activation {
        app_active
    } else {
        overlay_focused || main_focused
    }
}

/// Apply Kasumi's embedded icon (resource group 32512, patched into the staged
/// CEF bootstrap executable) to the main window and taskbar. Without this the
/// winit window keeps the default bootstrap icon even after resource patching.
#[cfg(windows)]
fn apply_windows_window_icons(window: &Window) {
    use winit::dpi::PhysicalSize;
    use winit::platform::windows::{IconExtWindows, WindowExtWindows};
    use winit::window::Icon;

    const APP_ICON_RESOURCE_ID: u16 = 32512;

    let load_icon = |size: PhysicalSize<u32>| -> Result<Icon, String> {
        match Icon::from_resource(APP_ICON_RESOURCE_ID, Some(size)) {
            Ok(icon) => return Ok(icon),
            Err(resource_error) => {
                // Dev builds without the resource-bearing DLL (or unusual
                // packaging layouts) still find the bundled ICO next to the
                // executable or in the source checkout.
                let icon_relative = Path::new("assets/icons/windows/kasumi-browser.ico");
                let mut candidates = Vec::new();
                if let Ok(exe) = std::env::current_exe() {
                    if let Some(dir) = exe.parent() {
                        candidates.push(dir.join(icon_relative));
                    }
                }
                candidates.push(Path::new(env!("CARGO_MANIFEST_DIR")).join(icon_relative));
                for path in candidates {
                    if path.is_file() {
                        match Icon::from_path(&path, Some(size)) {
                            Ok(icon) => return Ok(icon),
                            Err(path_error) => {
                                tracing::warn!(
                                    "Windows icon fallback {} failed: {path_error}",
                                    path.display()
                                );
                            }
                        }
                    }
                }
                Err(format!("DLL resource load failed: {resource_error}"))
            }
        }
    };

    match load_icon(PhysicalSize::new(16, 16)) {
        Ok(icon) => window.set_window_icon(Some(icon)),
        Err(error) => tracing::warn!("Windows window icon unavailable: {error}"),
    }
    match load_icon(PhysicalSize::new(48, 48)) {
        Ok(icon) => window.set_taskbar_icon(Some(icon)),
        Err(error) => tracing::warn!("Windows taskbar icon unavailable: {error}"),
    }
}

#[cfg(not(windows))]
fn apply_windows_window_icons(_window: &Window) {}

/// Convert an egui content-space point into physical screen coordinates.
///
/// egui coordinates start at the main window's *content* origin, while the
/// helper overlays are undecorated, so their outer origin equals their content
/// origin. Callers must pass `inner_position()` (not `outer_position()`),
/// otherwise macOS title-bar height shifts tooltips away from their tab rows.
fn overlay_screen_position(
    content_origin: winit::dpi::PhysicalPosition<i32>,
    point: (f32, f32),
    scale_factor: f64,
) -> winit::dpi::PhysicalPosition<i32> {
    winit::dpi::PhysicalPosition::new(
        content_origin.x + (point.0 as f64 * scale_factor).round() as i32,
        content_origin.y + (point.1 as f64 * scale_factor).round() as i32,
    )
}

/// Ignore invalid winit scale factors so a display transition can never turn
/// an overlay's physical size into zero or a saturated `u32`.
fn effective_scale_factor(scale_factor: f64) -> f64 {
    if scale_factor.is_finite() && scale_factor > 0.0 {
        scale_factor
    } else {
        1.0
    }
}

/// Physical size of the notification card for the display that currently owns
/// its window. Moving the browser between displays changes this value.
fn web_notification_physical_size(scale_factor: f64) -> winit::dpi::PhysicalSize<u32> {
    let scale = effective_scale_factor(scale_factor);
    winit::dpi::PhysicalSize::new(
        (WEB_NOTIFICATION_WIDTH as f64 * scale).round().max(1.0) as u32,
        (WEB_NOTIFICATION_HEIGHT as f64 * scale).round().max(1.0) as u32,
    )
}

/// Show the website-notification window without making it the key window.
/// AppKit's `orderFrontRegardless` keeps keyboard focus on the page while the
/// always-on-top card remains clickable.
#[cfg(target_os = "macos")]
fn show_notification_window_without_focus(window: &Window) {
    use objc2_app_kit::NSView;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let Ok(handle) = window.window_handle() else {
        let _ = window.set_visible(true);
        return;
    };
    let RawWindowHandle::AppKit(appkit) = handle.as_raw() else {
        let _ = window.set_visible(true);
        return;
    };
    let view_ptr = appkit.ns_view.as_ptr().cast::<NSView>();
    if view_ptr.is_null() {
        let _ = window.set_visible(true);
        return;
    }
    // SAFETY: the view belongs to the live winit window and this runs on the
    // main thread.
    unsafe {
        let view: &NSView = &*view_ptr;
        if let Some(ns_window) = view.window() {
            ns_window.orderFrontRegardless();
            return;
        }
    }
    let _ = window.set_visible(true);
}

/// Windows and Linux have no equivalent no-activate helper wired yet, so show
/// the notification window normally and let the platform decide focus.
#[cfg(not(target_os = "macos"))]
fn show_notification_window_without_focus(window: &Window) {
    window.set_visible(true);
}

/// Cmd on macOS, Ctrl elsewhere. Keeping this decision in one place makes the
/// shortcut behavior easy to test without constructing a winit event loop.
fn is_primary_shortcut_modifier(modifiers: ModifiersState) -> bool {
    modifiers.control_key() || modifiers.super_key()
}

/// `Cmd/Ctrl+Z` restores the most recently closed tab. Shift is excluded so
/// `Cmd/Ctrl+Shift+Z` remains available for a future redo action.
fn is_reopen_tab_shortcut(modifiers: ModifiersState, key: &Key) -> bool {
    is_primary_shortcut_modifier(modifiers)
        && !modifiers.alt_key()
        && !modifiers.shift_key()
        && matches!(key, Key::Character(c) if c.eq_ignore_ascii_case("z"))
}

/// `Cmd/Ctrl+Shift+B` opens the native bookmark manager dialog. Matching the
/// logical character keeps the shortcut identical on every keyboard layout.
fn is_bookmark_manager_shortcut(modifiers: ModifiersState, key: &Key) -> bool {
    is_primary_shortcut_modifier(modifiers)
        && !modifiers.alt_key()
        && modifiers.shift_key()
        && matches!(key, Key::Character(c) if c.eq_ignore_ascii_case("b"))
}

/// `Cmd/Ctrl+Y` opens the native history manager. Shift and Alt are excluded
/// so page-level redo and text shortcuts keep their normal behavior.
fn is_history_shortcut(modifiers: ModifiersState, key: &Key) -> bool {
    is_primary_shortcut_modifier(modifiers)
        && !modifiers.alt_key()
        && !modifiers.shift_key()
        && matches!(key, Key::Character(c) if c.eq_ignore_ascii_case("y"))
}

/// `Cmd/Ctrl+Shift+C` copies the active page URL. Shift keeps plain
/// `Cmd/Ctrl+C` available to the page so text selection still copies normally.
fn is_copy_url_shortcut(modifiers: ModifiersState, key: &Key) -> bool {
    is_primary_shortcut_modifier(modifiers)
        && !modifiers.alt_key()
        && modifiers.shift_key()
        && matches!(key, Key::Character(c) if c.eq_ignore_ascii_case("c"))
}

/// `Cmd/Ctrl+Shift+N` opens an isolated incognito space. Shift keeps plain
/// `Cmd/Ctrl+N` free for a future native new-window command.
fn is_new_private_window_shortcut(modifiers: ModifiersState, key: &Key) -> bool {
    is_primary_shortcut_modifier(modifiers)
        && !modifiers.alt_key()
        && modifiers.shift_key()
        && matches!(key, Key::Character(c) if c.eq_ignore_ascii_case("n"))
}

/// `Cmd/Ctrl+P` opens the platform print dialog for the active CEF view.
/// Shift and Alt are excluded so page-specific print scripts keep their keys.
fn is_print_shortcut(modifiers: ModifiersState, key: &Key) -> bool {
    is_primary_shortcut_modifier(modifiers)
        && !modifiers.alt_key()
        && !modifiers.shift_key()
        && matches!(key, Key::Character(c) if c.eq_ignore_ascii_case("p"))
}

/// Resolve a reload shortcut to its `ignore_cache` flag. `F5` is a Windows and
/// Linux convention; macOS keeps its brightness keys untouched and uses
/// `Cmd+R`. Shift or the primary modifier promotes either form to a hard
/// reload.
fn reload_shortcut(modifiers: ModifiersState, key: &Key) -> Option<bool> {
    if modifiers.alt_key() {
        return None;
    }
    let primary = is_primary_shortcut_modifier(modifiers);
    let shift = modifiers.shift_key();

    #[cfg(not(target_os = "macos"))]
    if matches!(key, Key::Named(NamedKey::F5)) {
        return Some(primary || shift);
    }

    match key {
        Key::Character(c) if primary && c.eq_ignore_ascii_case("r") => Some(shift),
        _ => None,
    }
}

/// Cmd/Ctrl+Q quits through the same deferred shutdown path as the window's
/// close button, so SQLite and CEF are flushed before the process exits.
fn is_quit_shortcut(modifiers: ModifiersState, key: &Key) -> bool {
    is_primary_shortcut_modifier(modifiers)
        && !modifiers.alt_key()
        && !modifiers.shift_key()
        && matches!(key, Key::Character(c) if c.eq_ignore_ascii_case("q"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DownloadOpenLaunch {
    program: String,
    args: Vec<String>,
}

fn valid_windows_system_root(root: &str) -> bool {
    let trimmed = root.trim();
    if trimmed.is_empty()
        || trimmed.len() > 1024
        || trimmed.contains('\0')
        || trimmed
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '"' | '<' | '>' | '|' | '?' | '*'))
    {
        return false;
    }
    if trimmed
        .split(['\\', '/'])
        .any(|component| component == "..")
    {
        return false;
    }
    let bytes = trimmed.as_bytes();
    let drive_absolute = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'\\' | b'/');
    if drive_absolute {
        return true;
    }
    if trimmed.starts_with("\\\\") {
        if trimmed.starts_with("\\\\?\\") || trimmed.starts_with("\\\\.\\") {
            return false;
        }
        let rest = trimmed.trim_start_matches(['\\', '/']);
        let mut components = rest
            .split(['\\', '/'])
            .filter(|component| !component.is_empty());
        return components.next().is_some() && components.next().is_some();
    }
    false
}

fn windows_explorer_program(system_root: Option<&str>) -> String {
    let root = system_root
        .map(str::trim)
        .filter(|root| valid_windows_system_root(root))
        .unwrap_or("C:\\Windows")
        .trim_end_matches(['\\', '/']);
    format!("{root}\\explorer.exe")
}

/// Build the exact argv used to open or reveal a finished download. The
/// Windows branch invokes the full explorer.exe path with a single path
/// argument, never `cmd /C start`, so server-controlled filename characters
/// cannot be reinterpreted by a shell or resolved through PATH.
fn download_open_launch(
    path: &str,
    reveal: bool,
    platform: RuntimePlatform,
    system_root: Option<&str>,
) -> DownloadOpenLaunch {
    match platform {
        RuntimePlatform::Windows => DownloadOpenLaunch {
            program: windows_explorer_program(system_root),
            args: if reveal {
                vec![format!("/select,{path}")]
            } else {
                vec![path.to_string()]
            },
        },
        RuntimePlatform::MacOs => DownloadOpenLaunch {
            program: "open".to_string(),
            args: if reveal {
                vec!["-R".to_string(), path.to_string()]
            } else {
                vec![path.to_string()]
            },
        },
        RuntimePlatform::Linux => {
            if reveal {
                let parent = std::path::Path::new(path)
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                    .unwrap_or_else(|| std::path::Path::new("."));
                DownloadOpenLaunch {
                    program: "xdg-open".to_string(),
                    args: vec![parent.to_string_lossy().into_owned()],
                }
            } else {
                DownloadOpenLaunch {
                    program: "xdg-open".to_string(),
                    args: vec![path.to_string()],
                }
            }
        }
    }
}

/// Launch the OS handler for a finished download. This runs on the winit
/// thread only; CEF callbacks merely send the path in a `BrowserEvent`.
fn open_download_path(path: &str, reveal: bool) {
    use std::process::Command;

    if path.is_empty() {
        return;
    }
    // Avoid a raw OS "file does not exist" dialog when a transfer failed to
    // finalize. The downloads row is demoted to Interrupted in that case.
    if !std::path::Path::new(path).exists() {
        tracing::warn!("Download file no longer exists: {path}");
        return;
    }

    let system_root = std::env::var("SystemRoot").ok();
    let launch = download_open_launch(
        path,
        reveal,
        current_runtime_platform(),
        system_root.as_deref(),
    );
    match Command::new(&launch.program).args(&launch.args).spawn() {
        Ok(mut child) => {
            // Reap the launcher off the UI thread so repeated Open/Reveal
            // actions do not accumulate zombie processes.
            if let Err(error) = std::thread::Builder::new()
                .name("kasumi-download-opener".to_string())
                .spawn(move || {
                    let _ = child.wait();
                })
            {
                tracing::warn!("Could not start download opener reaper: {error}");
            }
        }
        Err(error) => tracing::warn!(
            "Could not open download {path} with {}: {error}",
            launch.program
        ),
    }
}

/// Debug-only probe hook: when `KASUMI_PROBE_EXIT_FILE` names an absolute path
/// and that file exists, request the normal graceful shutdown path so the
/// profile probe can flush CEF storage/cookies before relaunching. Compiled out
/// of release builds.
#[cfg(debug_assertions)]
fn debug_probe_exit_requested() -> bool {
    static PROBE_EXIT_FILE: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    let Some(path) = PROBE_EXIT_FILE.get_or_init(|| {
        let value = std::env::var("KASUMI_PROBE_EXIT_FILE").ok()?;
        let trimmed = value.trim();
        if trimmed.is_empty()
            || trimmed.len() > 4096
            || trimmed.contains('\0')
            || !Path::new(trimmed).is_absolute()
        {
            return None;
        }
        Some(PathBuf::from(trimmed))
    }) else {
        return false;
    };
    path.is_file()
}

impl ApplicationHandler<KasumiEvent> for KasumiBrowserHandler {
    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: KasumiEvent) {
        match event {
            // The sender already queued a BrowserEvent. Waking the loop is
            // enough; `about_to_wait` drains the channel and requests a redraw
            // only when something visible changed.
            KasumiEvent::Wake => {}
            #[cfg(target_os = "macos")]
            KasumiEvent::ShutdownComplete => {
                tracing::info!("CEF shutdown complete — exiting event loop");
                event_loop.exit();
            }
            #[cfg(target_os = "macos")]
            KasumiEvent::NativeShortcut(shortcut) => {
                if !self.shutdown_requested {
                    self.handle_browser_shortcut(shortcut);
                    self.sync_chrome_overlay(event_loop);
                    self.sync_tooltip_overlay(event_loop);
                }
            }
            #[cfg(target_os = "macos")]
            KasumiEvent::NativeMouseMoved { x, y } => {
                self.forward_native_mouse_move(event_loop, x, y);
            }
        }

        #[cfg(not(target_os = "macos"))]
        let _ = event_loop;
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() || self.shutdown_requested {
            return; // already created or shutting down after startup failure
        }
        tracing::info!("winit resumed — creating main window");

        let data_dir = match runtime_data_dir() {
            Ok(directory) => directory,
            Err(error) => {
                self.fail_startup(&format!("Failed to prepare runtime directory: {error}"));
                return;
            }
        };
        let db_path = data_dir.join("kasumi_browser.db");
        let workspace_cache_root = workspace_profile_root(&data_dir);
        let quarantine_preflight = self.quarantine_preflight_failure.clone();
        let preferences = StorageManager::load_preferences(&db_path);

        #[allow(unused_mut)]
        let mut attrs = Window::default_attributes()
            .with_title("Kasumi Browser")
            .with_inner_size(winit::dpi::LogicalSize::new(1280u32, 800u32));
        #[cfg(windows)]
        {
            use winit::platform::windows::WindowAttributesExtWindows;
            // Clip the CEF child HWND region from parent window painting.
            attrs = attrs.with_clip_children(true);
        }

        let window = match event_loop.create_window(attrs) {
            Ok(w) => Arc::new(w),
            Err(e) => {
                self.fail_startup(&format!("Failed to create window: {e}"));
                return;
            }
        };
        apply_windows_window_icons(&window);
        tracing::info!("Main window created");

        let Some((wgpu_instance, adapter, device, queue, surface)) =
            init_wgpu_for_window(event_loop, Arc::clone(&window))
        else {
            self.fail_startup("Failed to initialize wgpu for main window");
            return;
        };
        let Some(mut chrome) = ChromeRenderer::from_surface(
            Arc::clone(&window),
            &wgpu_instance,
            surface,
            &adapter,
            Arc::clone(&device),
            Arc::clone(&queue),
        ) else {
            self.fail_startup("Failed to initialize chrome renderer");
            return;
        };
        tracing::debug!("Chrome renderer initialized");
        self.wgpu_instance = Some(wgpu_instance);
        self.adapter = Some(Arc::clone(&adapter));
        self.device = Some(Arc::clone(&device));
        self.queue = Some(Arc::clone(&queue));
        let adapter_info = adapter.get_info();
        let software_renderer = is_software_adapter(adapter_info.device_type, &adapter_info.name);
        chrome.set_software_rendering(software_renderer);
        if software_renderer {
            tracing::info!(
                "Software wgpu adapter detected ({}); throttling chrome animation repaints",
                adapter_info.name
            );
        }

        // Choose the default palette polarity once from the OS light/dark
        // appearance. Later OS theme changes are intentionally ignored: the
        // active workspace colour themes the entire app.
        self.chrome_state.set_initial_theme(ChromeTheme::from_winit(
            event_loop.system_theme().or_else(|| window.theme()),
        ));
        self.chrome_state.set_preferences(preferences.clone());
        self.chrome_state.rail_expanded = preferences.rail_expanded;
        tracing::info!(
            "Initial OS-based palette polarity: {:?}",
            self.chrome_state.theme
        );

        let parent_view: *mut std::ffi::c_void = {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            match window.window_handle() {
                Ok(handle) => match handle.as_raw() {
                    #[cfg(target_os = "macos")]
                    RawWindowHandle::AppKit(appkit) => appkit.ns_view.as_ptr(),
                    #[cfg(windows)]
                    RawWindowHandle::Win32(win32) => win32.hwnd.get() as *mut std::ffi::c_void,
                    #[cfg(target_os = "linux")]
                    RawWindowHandle::Xlib(xlib) => xlib.window as usize as *mut std::ffi::c_void,
                    #[cfg(target_os = "linux")]
                    RawWindowHandle::Xcb(xcb) => xcb.window.get() as usize as *mut std::ffi::c_void,
                    _ => std::ptr::null_mut(),
                },
                Err(_) => std::ptr::null_mut(),
            }
        };

        let size = window.inner_size();
        let scale = window.scale_factor();
        let (rect, _devtools_rect) = compute_layout(
            size.width,
            size.height,
            scale,
            self.chrome_state.rail_expanded,
            self.chrome_state.devtools_height,
            false,
        );
        tracing::info!("CEF content rect (logical): {:?}", rect);

        let storage_mgr = StorageManager::new(db_path.clone());
        let storage_handle = match storage_mgr.start_worker() {
            Ok(handle) => handle,
            Err(error) => {
                self.fail_startup(&format!("Failed to start SQLite worker: {error}"));
                return;
            }
        };
        let restored_tabs = StorageManager::load_session(&db_path).unwrap_or_default();
        let restored_workspaces = StorageManager::load_workspaces(&db_path).unwrap_or_default();
        let restored_bookmarks = StorageManager::load_bookmarks(&db_path).unwrap_or_default();
        let restored_downloads = StorageManager::load_downloads(&db_path).unwrap_or_default();
        let restored_permissions =
            StorageManager::load_site_permissions(&db_path).unwrap_or_default();
        let restored_threat_feed =
            StorageManager::load_threat_feed(&db_path).unwrap_or_else(|error| {
                tracing::warn!("Could not load cached threat feed entries: {error}");
                Vec::new()
            });

        let (tx, rx) = crossbeam_channel::unbounded();
        let wake_proxy = self.wake_proxy.clone();
        let event_sender = BrowserEventSender::new(tx, move || {
            if let Some(proxy) = wake_proxy.as_ref() {
                proxy.wake();
            }
        });
        let mut tab_manager = TabManager::new_with_initial_failures(
            event_sender,
            rx,
            parent_view,
            rect,
            Some(storage_handle.clone()),
            workspace_cache_root,
            self.workspace_cache_hygiene_failure.clone(),
            quarantine_preflight,
            &preferences,
            restored_workspaces,
            restored_bookmarks,
        );
        // History is the largest snapshot we mirror into chrome. Load it on the
        // SQLite worker so a large imported history cannot delay window resume.
        tab_manager.request_history_refresh();
        tab_manager.seed_downloads(restored_downloads);
        tab_manager.seed_site_permissions(restored_permissions);
        tab_manager.seed_threat_feed(restored_threat_feed);
        tab_manager.restore_session(restored_tabs);

        self.window = Some(Arc::clone(&window));
        self.chrome = Some(chrome);
        self.tab_manager = Some(tab_manager);
        self.storage_handle = Some(storage_handle);
        // Prune durable overrides for workspace ids that no longer exist so a
        // stale database row cannot silently configure a future workspace id.
        if let Some(tm) = self.tab_manager.as_ref() {
            let before = self
                .chrome_state
                .preferences
                .workspace_storage_overrides
                .len();
            let prefs = prune_workspace_storage_overrides(
                self.chrome_state.preferences.clone(),
                &tm.workspaces,
            );
            if prefs.workspace_storage_overrides.len() != before {
                self.chrome_state.set_preferences(prefs.clone());
                if let Some(storage) = self.storage_handle.as_ref() {
                    storage.save_preferences(prefs);
                }
            }
        }
        self.needs_redraw = true;
        self.apply_layout();
        window.request_redraw();

        // Capture shell shortcuts before AppKit can hand them to the CEF child
        // view. The monitor is owned by this handler and removed on shutdown.
        #[cfg(target_os = "macos")]
        {
            install_macos_main_menu();
            self.shortcut_monitor = native_shortcuts::install();
            self.mouse_monitor = native_shortcuts::install_mouse_monitor(&window);
        }

        tracing::info!("Window, chrome renderer, storage, and TabManager initialized successfully");
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        // Overlay events never reach the main chrome or global shortcuts.
        if Some(window_id) == self.overlay_window_id {
            let is_redraw = matches!(&event, WindowEvent::RedrawRequested);
            if !is_redraw {
                self.overlay_dirty = true;
                if let Some(window) = self.overlay_window.as_ref() {
                    window.request_redraw();
                }
            }
            let _consumed = if let (Some(window), Some(overlay)) =
                (self.overlay_window.as_ref(), self.overlay.as_mut())
            {
                overlay.on_window_event(window, &event)
            } else {
                false
            };

            match event {
                WindowEvent::CloseRequested => {
                    let mut actions = Vec::new();
                    self.chrome_state.dismiss_permission_prompt(&mut actions);
                    self.chrome_state.dismiss_print_dialog(&mut actions);
                    self.chrome_state.dismiss_display_media_picker(&mut actions);
                    if actions.is_empty() {
                        self.chrome_state.close_active_overlay();
                    } else {
                        self.handle_ui_actions(actions);
                    }
                    self.sync_chrome_overlay(event_loop);
                }
                WindowEvent::Resized(new_size) => {
                    if let Some(overlay) = self.overlay.as_mut() {
                        overlay.resize(new_size);
                    }
                }
                WindowEvent::ScaleFactorChanged { .. } => {
                    if let (Some(window), Some(overlay)) =
                        (self.overlay_window.as_ref(), self.overlay.as_mut())
                    {
                        overlay.resize(window.inner_size());
                    }
                }
                WindowEvent::RedrawRequested => {
                    let workspace_menu_before = (
                        self.chrome_state.workspace_menu_open,
                        self.chrome_state.workspace_menu_creating,
                        self.chrome_state.workspace_new_name_draft.clone(),
                        self.chrome_state.workspace_new_icon_draft,
                        self.chrome_state.workspace_new_color_draft,
                    );
                    let mut actions = Vec::new();
                    if let (Some(window), Some(overlay)) =
                        (self.overlay_window.as_ref(), self.overlay.as_mut())
                    {
                        actions = overlay.render(window, &mut self.chrome_state);
                    }
                    let workspace_menu_changed = workspace_menu_before
                        != (
                            self.chrome_state.workspace_menu_open,
                            self.chrome_state.workspace_menu_creating,
                            self.chrome_state.workspace_new_name_draft.clone(),
                            self.chrome_state.workspace_new_icon_draft,
                            self.chrome_state.workspace_new_color_draft,
                        );
                    let had_actions = !actions.is_empty();
                    self.handle_ui_actions(actions);
                    let overlay_repaint = had_actions || workspace_menu_changed;
                    #[cfg(windows)]
                    {
                        self.overlay_dirty = overlay_repaint;
                    }
                    #[cfg(not(windows))]
                    let _ = overlay_repaint;
                    self.sync_chrome_overlay(event_loop);
                }
                _ => {}
            }
            self.apply_layout();
            return;
        }

        // Website notification window events are handled on their own small
        // surface. A card click activates the source tab and dispatches the
        // page handler without ever blocking the rest of the page.
        if Some(window_id) == self.notification_window_id {
            let _consumed = if let (Some(window), Some(renderer)) = (
                self.notification_window.as_ref(),
                self.notification.as_mut(),
            ) {
                renderer.on_window_event(window, &event)
            } else {
                false
            };

            match event {
                WindowEvent::CloseRequested => {
                    let _ = self.chrome_state.take_web_notification();
                    self.hide_web_notification_overlay();
                }
                WindowEvent::Resized(new_size) => {
                    if let Some(renderer) = self.notification.as_mut() {
                        renderer.resize(new_size);
                    }
                }
                WindowEvent::ScaleFactorChanged {
                    scale_factor,
                    mut inner_size_writer,
                } => {
                    // Apply the card's logical size synchronously during the
                    // DPI change. Letting the OS keep its suggested backing
                    // size is what made the card grow or shrink after a move.
                    let desired = web_notification_physical_size(scale_factor);
                    if inner_size_writer.request_inner_size(desired).is_ok() {
                        self.notification_size = Some((desired.width, desired.height));
                    }
                    if let Some(renderer) = self.notification.as_mut() {
                        renderer.resize(desired);
                    }
                }
                WindowEvent::RedrawRequested => {
                    let actions = if let (Some(window), Some(renderer)) = (
                        self.notification_window.as_ref(),
                        self.notification.as_mut(),
                    ) {
                        renderer.render(window, &self.chrome_state)
                    } else {
                        Vec::new()
                    };
                    if !actions.is_empty() {
                        let activates_source = actions.iter().any(|action| {
                            matches!(action, UiAction::ActivateWebNotification { .. })
                        });
                        let _ = self.chrome_state.take_web_notification();
                        self.hide_web_notification_overlay();
                        self.handle_ui_actions(actions);
                        if activates_source && app_is_active() {
                            if let Some(main) = self.window.as_ref() {
                                main.focus_window();
                            }
                        }
                    }
                    self.sync_web_notification_overlay(event_loop);
                }
                _ => {}
            }
            return;
        }

        // Tooltip overlay events never reach the main chrome or shortcuts.
        if Some(window_id) == self.tooltip_window_id {
            let _consumed = if let (Some(window), Some(tooltip)) =
                (self.tooltip_window.as_ref(), self.tooltip.as_mut())
            {
                tooltip.on_window_event(window, &event)
            } else {
                false
            };

            match event {
                // The tooltip surface is click-through and never owns the
                // pointer. Winit emits CursorLeft when the new window is
                // ordered front with the cursor outside it; clearing on that
                // event made the tooltip hide and re-show every frame.
                WindowEvent::CloseRequested => {
                    self.chrome_state.tooltip = None;
                    self.hide_tooltip_overlay();
                }
                WindowEvent::Resized(new_size) => {
                    if let Some(tooltip) = self.tooltip.as_mut() {
                        tooltip.resize(new_size);
                    }
                }
                WindowEvent::ScaleFactorChanged { .. } => {
                    if let (Some(window), Some(tooltip)) =
                        (self.tooltip_window.as_ref(), self.tooltip.as_mut())
                    {
                        tooltip.resize(window.inner_size());
                    }
                }
                WindowEvent::RedrawRequested => {
                    if let (Some(window), Some(renderer)) =
                        (self.tooltip_window.as_ref(), self.tooltip.as_mut())
                    {
                        if let Some(tooltip) = self.chrome_state.tooltip.clone() {
                            renderer.render(window, &tooltip, &self.chrome_state);
                        }
                    }
                }
                _ => {}
            }
            return;
        }

        // Let egui consume keyboard/mouse input first
        if !matches!(event, WindowEvent::RedrawRequested) {
            self.needs_redraw = true;
        }
        let _consumed =
            if let (Some(window), Some(chrome)) = (self.window.as_ref(), self.chrome.as_mut()) {
                chrome.on_window_event(window, &event)
            } else {
                false
            };

        // Track modifier keys ourselves too (for Ctrl+L etc.)
        match &event {
            WindowEvent::ModifiersChanged(mods) => {
                self.modifiers = mods.state();
            }
            WindowEvent::Focused(focused) => {
                // Tooltips are only meaningful while Kasumi is the active app;
                // hide the always-on-top overlay as soon as focus leaves.
                // Creating the inactive tooltip window can also raise a
                // window-level blur, so consult AppKit before clearing.
                if !*focused && !app_is_active() {
                    self.chrome_state.tooltip = None;
                    self.hide_tooltip_overlay();
                }
            }
            WindowEvent::CursorLeft { .. } => {
                // The pointer may leave the rail without egui receiving a
                // hover update (for example when it enters the CEF child
                // view). Clear the cached tooltip immediately.
                self.chrome_state.tooltip = None;
            }
            WindowEvent::CursorMoved { position, .. } => {
                if let Some(window) = self.window.as_ref() {
                    let scale = window.scale_factor();
                    if pointer_is_over_page(
                        position.x,
                        position.y,
                        scale,
                        self.chrome_state.rail_expanded,
                    ) {
                        self.chrome_state.tooltip = None;
                    }
                }
            }
            WindowEvent::KeyboardInput {
                event:
                    KeyEvent {
                        logical_key,
                        state: ElementState::Pressed,
                        repeat: false,
                        ..
                    },
                ..
            } => {
                if self.shutdown_requested {
                    return;
                }
                let ctrl = is_primary_shortcut_modifier(self.modifiers);
                let alt = self.modifiers.alt_key();
                let shift = self.modifiers.shift_key();

                if is_quit_shortcut(self.modifiers, logical_key) {
                    self.request_shutdown();
                } else if is_bookmark_manager_shortcut(self.modifiers, logical_key) {
                    self.handle_browser_shortcut(BrowserShortcut::OpenBookmarkManager);
                } else if is_history_shortcut(self.modifiers, logical_key) {
                    self.handle_browser_shortcut(BrowserShortcut::OpenHistory);
                } else if is_copy_url_shortcut(self.modifiers, logical_key) {
                    self.handle_browser_shortcut(BrowserShortcut::CopyUrl);
                } else if is_new_private_window_shortcut(self.modifiers, logical_key) {
                    self.handle_browser_shortcut(BrowserShortcut::NewPrivateWindow);
                } else if is_print_shortcut(self.modifiers, logical_key) {
                    self.handle_browser_shortcut(BrowserShortcut::Print);
                } else if let Some(ignore_cache) = reload_shortcut(self.modifiers, logical_key) {
                    self.handle_browser_shortcut(BrowserShortcut::ReloadPage { ignore_cache });
                } else if alt {
                    if let Key::Character(c) = logical_key {
                        if c.eq_ignore_ascii_case("h") {
                            if let Some(tm) = self.tab_manager.as_mut() {
                                tm.handle_ui_action(UiAction::HibernateAllBackground);
                            }
                        }
                    }
                } else if ctrl && shift {
                    if let Key::Character(c) = logical_key {
                        if c.eq_ignore_ascii_case("t") {
                            if let Some(tm) = self.tab_manager.as_mut() {
                                tm.reopen_closed_tab();
                            }
                        }
                    }
                } else if is_reopen_tab_shortcut(self.modifiers, logical_key) {
                    if let Some(tm) = self.tab_manager.as_mut() {
                        tm.handle_ui_action(UiAction::ReopenClosedTab);
                    }
                } else {
                    match logical_key {
                        Key::Named(NamedKey::F12) => {
                            self.handle_browser_shortcut(BrowserShortcut::OpenDevTools);
                        }
                        Key::Character(c) if ctrl => match c.as_str() {
                            "l" | "L" | "k" | "K" => {
                                self.handle_browser_shortcut(BrowserShortcut::OpenCommandPalette);
                            }
                            "," | "<" | "." | ">" => {
                                self.handle_browser_shortcut(BrowserShortcut::OpenSettings);
                            }
                            "j" | "J" => {
                                self.handle_browser_shortcut(BrowserShortcut::OpenDownloads);
                            }
                            "t" | "T" => {
                                self.handle_browser_shortcut(BrowserShortcut::NewTab);
                            }
                            "w" | "W" => {
                                self.handle_browser_shortcut(BrowserShortcut::CloseTab);
                            }
                            _ => {}
                        },
                        _ => {}
                    }
                }
            }
            WindowEvent::CloseRequested => {
                // Never pump CEF (or call cef::shutdown()) from inside a window
                // event callback. On macOS, do_message_loop_work() dispatches
                // NSApp events that can re-enter winit's single-entry handler.
                self.request_shutdown();
            }
            WindowEvent::Moved(_) => {
                // Keep helper windows on the same display as the browser when
                // the user drags the main window between monitors.
                self.position_chrome_overlay();
                self.notification_size = None;
                self.chrome_state.tooltip = None;
                self.hide_tooltip_overlay();
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                // A display change alters the backing size of every native
                // surface. Recompute the CEF rect and force the notification
                // card to be sized again for the new DPI.
                self.position_chrome_overlay();
                self.notification_size = None;
                if let (Some(window), Some(chrome)) = (self.window.as_ref(), self.chrome.as_mut()) {
                    chrome.resize(window.inner_size());
                }
                self.apply_layout();
            }
            WindowEvent::Resized(new_size) => {
                if let Some(chrome) = self.chrome.as_mut() {
                    chrome.resize(*new_size);
                }
                self.position_chrome_overlay();
                self.apply_layout();
            }
            WindowEvent::RedrawRequested => {
                if let (Some(window), Some(chrome)) = (self.window.as_ref(), self.chrome.as_mut()) {
                    // CEF events and the watchdog are processed once per loop
                    // iteration in `about_to_wait`, never here. This keeps all
                    // CEF work in one non-window-event callback and prevents
                    // double-processing.
                    let actions = chrome.render(window, &mut self.chrome_state);
                    self.handle_ui_actions(actions);
                }
                // Settings open/close, rail toggles, and DevTools resizing can
                // change state directly during render; align native views now.
                self.apply_layout();
            }
            _ => {}
        }

        self.apply_layout();
        self.sync_chrome_overlay(event_loop);
        self.sync_tooltip_overlay(event_loop);
        self.sync_web_notification_overlay(event_loop);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(target_os = "macos")]
        self.poll_native_mouse(event_loop);
        // CEF's NSApp pump can invoke winit's run-loop observer, which calls
        // this method again while `cef::do_message_loop_work()` is still on the
        // stack. Never start teardown from that nested tick.
        #[cfg(target_os = "macos")]
        if CEF_PUMP_ACTIVE.load(Ordering::Acquire) {
            if let Some(window) = self.window.as_ref() {
                window.request_redraw();
            }
            return;
        }
        #[cfg(debug_assertions)]
        if !self.shutdown_requested && debug_probe_exit_requested() {
            tracing::info!("Debug probe exit file present — requesting graceful shutdown");
            self.request_shutdown();
        }

        // One-time shutdown setup. This is deliberately done here instead of
        // in `CloseRequested` so no CEF call is made from a window event.
        if self.shutdown_requested && !self.shutdown_browsers_closed {
            self.shutdown_browsers_closed = true;
            self.shutdown_started_at = Some(std::time::Instant::now());
            if let Some(tm) = self.tab_manager.as_mut() {
                tm.sync_session();
                tm.shutdown_downloads();
                tm.close_all_browsers();
            }
            // The reputation worker drains queued feed persistence off-thread;
            // WAL flush waits until that worker stops in the shutdown tick loop.
        }

        let mut redraw_needed = std::mem::take(&mut self.needs_redraw);
        if let Some(tm) = self.tab_manager.as_mut() {
            if tm.pump_events() {
                redraw_needed = true;
            }
            let new_download = tm.consume_download_bubble_request();
            let explicit_downloads_request = tm.consume_downloads_request();
            for notification in tm.consume_download_notifications() {
                self.chrome_state.show_download_notification(notification);
            }
            for notification in tm.consume_web_notifications() {
                self.chrome_state.show_web_notification(notification);
            }
            for (kind, title, message) in tm.consume_print_toasts() {
                self.chrome_state.show_toast(kind, title, message);
            }
            for (kind, title, message) in tm.consume_export_toasts() {
                self.chrome_state.show_toast(kind, title, message);
            }
            for (kind, title, message) in tm.consume_bank_toasts() {
                self.chrome_state.show_toast(kind, title, message);
            }
            for (kind, title, message) in tm.consume_reputation_toasts() {
                self.chrome_state.show_toast(kind, title, message);
            }
            if let Some(profiles) = tm.consume_browser_profiles() {
                self.chrome_state.set_browser_profiles(profiles);
            }
            if let Some(message) = tm.consume_browser_import_progress() {
                self.chrome_state.set_browser_import_progress(message);
            }
            if let Some(report) = tm.consume_browser_import_report() {
                self.chrome_state.set_browser_import_report(report);
            }
            for notification_id in tm.consume_closed_web_notifications() {
                self.chrome_state.remove_web_notification(&notification_id);
            }
            if new_download && !self.chrome_state.has_modal_overlay() {
                self.chrome_state.open_downloads();
            } else if explicit_downloads_request {
                self.chrome_state.toggle_downloads();
            }
            if tm.consume_find_request() {
                self.chrome_state.open_find_bar();
            }
            if tm.consume_command_palette_request() {
                self.chrome_state.open_command_palette();
            }
            if tm.consume_settings_request() {
                self.chrome_state.open_settings();
            }
            if tm.consume_bookmark_manager_request() {
                self.chrome_state.open_bookmark_manager();
            }
            if tm.consume_history_request() {
                tm.handle_ui_action(UiAction::OpenHistory);
                self.chrome_state.open_history();
            }
            if tm.consume_copy_url_request() {
                self.chrome_state.request_copy_url();
            }
            if !self.shutdown_requested && tm.tick() {
                redraw_needed = true;
            }
            tm.update_chrome_state(&mut self.chrome_state);
            if let Some(active_id) = self.chrome_state.active_tab_id {
                self.chrome_state.sync_find_result(active_id);
            }
            self.apply_layout();
        }

        // macOS pumps from a CFRunLoop timer and Windows uses CEF's own
        // multi-threaded message loop. Only Linux uses the external pump here.
        #[cfg(target_os = "linux")]
        cef::do_message_loop_work();

        if let Some(chrome) = self.chrome.as_mut() {
            // A skipped chrome surface frame schedules a bounded-backoff retry;
            // fold that deadline into the redraw request so Windows cannot leave
            // the idle HUD/rail blank until unrelated input arrives.
            apply_due_chrome_wake(&mut redraw_needed, chrome, std::time::Instant::now());
        }

        self.sync_chrome_overlay(event_loop);
        self.sync_tooltip_overlay(event_loop);
        self.sync_web_notification_overlay(event_loop);

        if self.shutdown_requested {
            // The one-shot observer may not fire until the run loop is allowed
            // to wait. Until then, this state is final; just wait quietly.
            if self.shutdown_finalization_requested {
                return;
            }

            self.shutdown_ticks += 1;
            let pending = self
                .tab_manager
                .as_ref()
                .map_or(0, |tm| tm.pending_browser_closes());
            let bank_pending = self
                .tab_manager
                .as_ref()
                .is_some_and(|tm| tm.bank_cleanup_pending());
            let bank_elapsed = self.shutdown_started_at.map(|started| started.elapsed());
            let reputation_pending = if let Some(tm) = self.tab_manager.as_mut() {
                if tm.reputation_shutdown_pending() {
                    true
                } else {
                    tm.poll_reputation_shutdown();
                    false
                }
            } else {
                false
            };
            if shutdown_wait_ready(
                pending,
                self.shutdown_ticks,
                bank_pending,
                bank_elapsed,
                reputation_pending,
            ) {
                if pending > 0 {
                    tracing::info!(
                        "Proceeding to CEF shutdown with {} close callback(s) pending",
                        pending
                    );
                }
                if reputation_pending {
                    tracing::warn!(
                        "Proceeding to CEF shutdown with reputation worker still draining"
                    );
                }
                if bank_pending {
                    if let Some(tm) = self.tab_manager.as_mut() {
                        if tm.fail_incomplete_bank_cleanup_on_exit().is_some() {
                            self.shutdown_bank_failure = true;
                        }
                    }
                }
                tracing::info!(
                    "CEF shutdown ready (waited {} ticks) — exiting event loop",
                    self.shutdown_ticks
                );
                self.shutdown_finalization_requested = true;
                // The reputation worker has stopped; wait for the SQLite
                // worker to apply queued writes (including feed persistence)
                // and checkpoint the WAL before tearing down / exiting.
                if let Some(storage) = self.storage_handle.as_ref() {
                    storage.flush_wal();
                    if let Err(error) =
                        storage.flush_wal_blocking(std::time::Duration::from_secs(5))
                    {
                        tracing::warn!("SQLite WAL flush failed during shutdown: {error}");
                    }
                }
                // On macOS winit installs CFRunLoop observers that are torn
                // down when run_app() returns, so CEF shutdown must happen
                // before returning from run_app(). It also dispatches NSApp
                // events, so run it from a one-shot run-loop observer rather
                // than inside this winit handler to avoid reentrant dispatch.
                #[cfg(target_os = "macos")]
                {
                    CEF_PUMP_ENABLED.store(false, Ordering::Release);
                    CefShutdownObserver::schedule();
                    // Do not exit yet; the observer sends ShutdownComplete
                    // after `cef::shutdown()` has finished.
                    return;
                }

                #[cfg(not(target_os = "macos"))]
                {
                    self.cef_shutdown_completed = true;
                    cef::shutdown();
                    event_loop.exit();
                    return;
                }
            }

            // Keep ticking until every on_before_close callback has been observed.
            #[cfg(target_os = "windows")]
            {
                // Bound shutdown wait ticks without busy-spinning the full
                // window redraw at display refresh rate.
                event_loop.set_control_flow(winit::event_loop::ControlFlow::WaitUntil(
                    shutdown_poll_deadline(std::time::Instant::now()),
                ));
            }
            #[cfg(not(target_os = "windows"))]
            if let Some(window) = self.window.as_ref() {
                window.request_redraw();
            }
            return;
        }

        // On Windows, wait until the next egui repaint deadline, the next
        // bounded surface-retry deadline, the next idle keepalive chrome
        // presentation, or the next watchdog tick instead of redrawing a full
        // DXGI swapchain frame at 60 Hz over the CEF child HWND while the
        // chrome is idle. Incoming BrowserEvents wake the loop immediately
        // through `KasumiEvent::Wake`.
        #[cfg(target_os = "windows")]
        {
            let now = std::time::Instant::now();
            let watchdog_deadline = self
                .tab_manager
                .as_ref()
                .map_or(now + crate::config::TAB_WATCHDOG_TICK_INTERVAL, |tm| {
                    tm.next_watchdog_deadline()
                });
            // Include the bounded surface-retry and keepalive deadlines so an
            // idle Windows WaitUntil wakes to repaint skipped or stale chrome
            // without unrelated input and without spinning at full speed.
            let chrome_keepalive_due = self
                .chrome
                .as_ref()
                .is_some_and(|chrome| chrome.chrome_keepalive_due(now));
            let deadline = chrome_wait_deadline(now, self.chrome.as_ref(), watchdog_deadline);
            event_loop.set_control_flow(winit::event_loop::ControlFlow::WaitUntil(deadline));
            if should_request_windows_redraw(redraw_needed, chrome_keepalive_due) {
                tracing::debug!(
                    "Windows redraw requested: redraw_needed={redraw_needed} keepalive_due={chrome_keepalive_due} wait={:?}",
                    deadline.saturating_duration_since(now)
                );
                if let Some(window) = self.window.as_ref() {
                    window.request_redraw();
                }
            }
        }

        #[cfg(not(target_os = "windows"))]
        {
            let _ = redraw_needed;
            // Request a redraw every frame so the chrome stays responsive.
            if let Some(window) = self.window.as_ref() {
                window.request_redraw();
            }
        }
    }
}

/// Chrome deadline hooks consumed by `about_to_wait`. A trait keeps the
/// Windows wake/redraw wiring unit-testable without constructing a wgpu
/// `ChromeRenderer`.
trait ChromeWakeSchedule {
    fn take_due_repaint_wake(&mut self, now: std::time::Instant) -> bool;
    fn take_due_surface_retry_wake(&mut self, now: std::time::Instant) -> bool;
    fn next_repaint_wake_deadline(&self) -> Option<std::time::Instant>;
    fn next_surface_retry_wake_deadline(&self) -> Option<std::time::Instant>;
    fn next_keepalive_wake_deadline(&self) -> Option<std::time::Instant>;
    #[allow(dead_code)]
    fn chrome_keepalive_due(&self, now: std::time::Instant) -> bool;
}

impl ChromeWakeSchedule for ChromeRenderer {
    fn take_due_repaint_wake(&mut self, now: std::time::Instant) -> bool {
        self.take_due_repaint(now)
    }

    fn take_due_surface_retry_wake(&mut self, now: std::time::Instant) -> bool {
        self.take_due_surface_retry(now)
    }

    fn next_repaint_wake_deadline(&self) -> Option<std::time::Instant> {
        self.next_repaint_deadline()
    }

    fn next_surface_retry_wake_deadline(&self) -> Option<std::time::Instant> {
        self.next_surface_retry_deadline()
    }

    fn next_keepalive_wake_deadline(&self) -> Option<std::time::Instant> {
        Some(self.next_keepalive_deadline())
    }

    fn chrome_keepalive_due(&self, now: std::time::Instant) -> bool {
        self.keepalive_due(now)
    }
}

/// Take due repaint and surface-retry deadlines from the chrome renderer and
/// fold them into `redraw_needed`.
#[allow(dead_code)]
fn apply_due_chrome_wake<S: ChromeWakeSchedule + ?Sized>(
    redraw_needed: &mut bool,
    chrome: &mut S,
    now: std::time::Instant,
) {
    let repaint_due = chrome.take_due_repaint_wake(now);
    let surface_retry_due = chrome.take_due_surface_retry_wake(now);
    note_due_chrome_redraw(redraw_needed, repaint_due, surface_retry_due);
}

/// Pick the next Windows wait deadline from the chrome renderer's repaint and
/// bounded surface-retry deadlines plus the watchdog deadline.
#[allow(dead_code)]
fn chrome_wait_deadline<S: ChromeWakeSchedule + ?Sized>(
    now: std::time::Instant,
    chrome: Option<&S>,
    watchdog_deadline: std::time::Instant,
) -> std::time::Instant {
    let repaint_deadline = chrome.and_then(|chrome| chrome.next_repaint_wake_deadline());
    let surface_retry_deadline =
        chrome.and_then(|chrome| chrome.next_surface_retry_wake_deadline());
    let keepalive_deadline = chrome.and_then(|chrome| chrome.next_keepalive_wake_deadline());
    next_loop_deadline(
        now,
        repaint_deadline,
        surface_retry_deadline,
        keepalive_deadline,
        watchdog_deadline,
    )
}

/// Fold due egui-repaint and chrome-surface-retry deadlines into the redraw
/// request flag. Kept pure so the Windows wake wiring is unit-testable without
/// a wgpu chrome renderer.
#[allow(dead_code)]
fn note_due_chrome_redraw(redraw_needed: &mut bool, repaint_due: bool, surface_retry_due: bool) {
    if repaint_due || surface_retry_due {
        *redraw_needed = true;
    }
}

/// Pick the next event-loop wake deadline on Windows: the earliest of a pending
/// egui repaint, a bounded chrome-surface retry, an idle chrome keepalive, and
/// the watchdog deadline, never in the past.
#[allow(dead_code)]
fn next_loop_deadline(
    now: std::time::Instant,
    repaint_deadline: Option<std::time::Instant>,
    surface_retry_deadline: Option<std::time::Instant>,
    keepalive_deadline: Option<std::time::Instant>,
    watchdog_deadline: std::time::Instant,
) -> std::time::Instant {
    let mut deadline = watchdog_deadline;
    for candidate in [repaint_deadline, surface_retry_deadline, keepalive_deadline]
        .into_iter()
        .flatten()
    {
        if candidate < deadline {
            deadline = candidate;
        }
    }
    deadline.max(now)
}

/// Whether Windows should request another chrome redraw because state changed
/// or the low-rate idle keepalive presentation is due.
#[allow(dead_code)]
fn should_request_windows_redraw(redraw_needed: bool, keepalive_due: bool) -> bool {
    redraw_needed || keepalive_due
}

/// Wait deadline for the Windows shutdown loop so pending close callbacks are
/// polled without spinning past a forgotten `WaitUntil` deadline.
#[allow(dead_code)]
fn shutdown_poll_deadline(now: std::time::Instant) -> std::time::Instant {
    now + std::time::Duration::from_millis(16)
}

/// Software adapters (WARP, SwiftShader, llvmpipe, Microsoft Basic Render
/// Driver) rasterize full-window frames on the CPU, so animation repaints need
/// to be throttled to keep a VM responsive.
fn is_software_adapter(device_type: wgpu::DeviceType, adapter_name: &str) -> bool {
    if matches!(device_type, wgpu::DeviceType::Cpu) {
        return true;
    }
    let name = adapter_name.to_ascii_lowercase();
    [
        "warp",
        "basic render",
        "swiftshader",
        "llvmpipe",
        "software",
    ]
    .iter()
    .any(|needle| name.contains(needle))
}

fn init_wgpu_for_window(
    event_loop: &ActiveEventLoop,
    window: Arc<Window>,
) -> Option<(
    wgpu::Instance,
    Arc<wgpu::Adapter>,
    Arc<wgpu::Device>,
    Arc<wgpu::Queue>,
    wgpu::Surface<'static>,
)> {
    let attempts: &[(wgpu::Backends, bool)] = if cfg!(target_os = "windows") {
        // Prefer native DX12 on Windows so wgpu never picks up CEF's bundled
        // vulkan-1.dll / vk_swiftshader.dll from the executable directory, and
        // fall back to ANGLE/GL (hardware then software) if DX12 is unavailable.
        &[
            (wgpu::Backends::DX12, false),
            (wgpu::Backends::DX12, true),
            (wgpu::Backends::GL, false),
            (wgpu::Backends::GL, true),
        ]
    } else {
        &[
            (wgpu::Backends::all(), false),
            (wgpu::Backends::all(), true),
        ]
    };

    for &(backends, force_fallback) in attempts {
        tracing::info!(
            "wgpu initialization attempt: backends={:?} fallback={force_fallback}",
            backends
        );
        let mut descriptor = wgpu::InstanceDescriptor {
            backends,
            ..wgpu::InstanceDescriptor::new_with_display_handle(Box::new(
                event_loop.owned_display_handle(),
            ))
        };
        if cfg!(target_os = "windows") {
            // The dev profile otherwise enables wgpu's DEBUG + VALIDATION flags
            // (D3D12 debug layer and DXC debug-info `-Zi`), which terminates the
            // process while compiling wgpu's internal validation shader on the
            // VM's Microsoft Basic Render Driver adapter. Match the release
            // defaults while keeping explicit WGPU_* env overrides available.
            descriptor.flags = wgpu::InstanceFlags::VALIDATION_INDIRECT_CALL.with_env();
        }
        let instance = wgpu::Instance::new(descriptor);
        tracing::info!("wgpu instance created");
        let surface = match instance.create_surface(Arc::clone(&window)) {
            Ok(surface) => surface,
            Err(error) => {
                tracing::warn!(
                    "wgpu create_surface failed for {:?} (fallback={force_fallback}): {error}",
                    backends
                );
                continue;
            }
        };
        tracing::info!("wgpu surface created");
        let adapter =
            match pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                compatible_surface: Some(&surface),
                force_fallback_adapter: force_fallback,
                ..Default::default()
            })) {
                Ok(adapter) => adapter,
                Err(error) => {
                    tracing::warn!(
                        "wgpu request_adapter failed for {:?} (fallback={force_fallback}): {error}",
                        backends
                    );
                    continue;
                }
            };
        tracing::info!(
            "wgpu adapter selected: {:?} ({:?})",
            adapter.get_info().name,
            adapter.get_info().backend
        );
        if surface.get_capabilities(&adapter).formats.is_empty() {
            tracing::warn!(
                "wgpu adapter {:?} has no surface formats (fallback={force_fallback})",
                adapter.get_info().name
            );
            continue;
        }
        let (device, queue) =
            match pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
                label: Some("kasumi_browser"),
                required_features: wgpu::Features::empty(),
                // Use the adapter's actual limits so the surface can match the
                // physical window size on Retina/HiDPI displays (downlevel_defaults
                // caps max_texture_dimension_2d at 2048, too small for 2560×1600).
                required_limits: adapter.limits(),
                experimental_features: wgpu::ExperimentalFeatures::disabled(),
                memory_hints: Default::default(),
                trace: wgpu::Trace::Off,
            })) {
                Ok(dq) => (Arc::new(dq.0), Arc::new(dq.1)),
                Err(e) => {
                    tracing::warn!(
                        "wgpu device request failed for {:?} (fallback={}): {}",
                        adapter.get_info().backend,
                        force_fallback,
                        e
                    );
                    continue;
                }
            };
        tracing::info!("wgpu device created");

        let info = adapter.get_info();
        tracing::info!(
            "wgpu adapter: {:?} ({:?}, fallback={})",
            info.name,
            info.backend,
            force_fallback
        );
        return Some((instance, Arc::new(adapter), device, queue, surface));
    }

    None
}

// ---------------------------------------------------------------------------
// Runtime paths
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RuntimePlatform {
    Windows,
    MacOs,
    Linux,
}

fn current_runtime_platform() -> RuntimePlatform {
    if cfg!(target_os = "windows") {
        RuntimePlatform::Windows
    } else if cfg!(target_os = "macos") {
        RuntimePlatform::MacOs
    } else {
        RuntimePlatform::Linux
    }
}

/// Pure runtime data-directory resolver.
///
/// A development checkout uses `target/` only while the running executable
/// actually lives inside that dev `target/` directory. An installed build
/// running on a dev machine (where the repo `target/` still exists) therefore
/// resolves to the per-user directory instead of writing into the repo.
fn resolve_runtime_data_dir(
    current_exe: &Path,
    dev_dir: &Path,
    platform: RuntimePlatform,
    env: impl Fn(&str) -> Option<String>,
) -> Option<PathBuf> {
    if !dev_dir.as_os_str().is_empty()
        && !current_exe.as_os_str().is_empty()
        && current_exe.starts_with(dev_dir)
    {
        return Some(dev_dir.to_path_buf());
    }

    let absolute_env = |name: &str| {
        env(name).and_then(|value| {
            let trimmed = value.trim();
            if trimmed.is_empty()
                || trimmed.len() > 4096
                || trimmed.contains('\0')
                || !Path::new(trimmed).is_absolute()
            {
                None
            } else {
                Some(PathBuf::from(trimmed))
            }
        })
    };
    let base = match platform {
        RuntimePlatform::Windows => {
            absolute_env("LOCALAPPDATA").or_else(|| absolute_env("APPDATA"))
        }
        RuntimePlatform::MacOs => {
            absolute_env("HOME").map(|home| home.join("Library").join("Application Support"))
        }
        RuntimePlatform::Linux => absolute_env("XDG_DATA_HOME")
            .or_else(|| absolute_env("HOME").map(|home| home.join(".local").join("share"))),
    };

    base.map(|path| path.join("KasumiBrowser"))
}

fn prepare_runtime_data_dir(
    resolved: Option<PathBuf>,
    fallback: impl FnOnce() -> Result<PathBuf, String>,
) -> Result<PathBuf, String> {
    match resolved {
        Some(directory) => {
            if let Err(error) = create_private_dir_all(&directory) {
                tracing::warn!(
                    "Cannot create application data directory {}: {error}; using private fallback",
                    directory.display()
                );
                return fallback();
            }
            Ok(directory)
        }
        None => fallback(),
    }
}

fn cached_runtime_data_dir(
    cell: &OnceLock<Result<PathBuf, String>>,
    init: impl FnOnce() -> Result<PathBuf, String>,
) -> Result<PathBuf, String> {
    cell.get_or_init(init).clone()
}

fn compute_runtime_data_dir() -> Result<PathBuf, String> {
    #[cfg(debug_assertions)]
    if let Some(directory) = debug_data_dir_override(|name| std::env::var(name).ok()) {
        tracing::info!(
            "Using debug-only KASUMI_DATA_DIR override: {}",
            directory.display()
        );
        return prepare_runtime_data_dir(Some(directory), || {
            create_private_temp_dir("KasumiBrowser").map_err(|error| {
                format!("cannot create private temporary application data directory: {error}")
            })
        });
    }
    let current_exe = std::env::current_exe().unwrap_or_default();
    let dev_dir = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/target"));
    let resolved =
        resolve_runtime_data_dir(&current_exe, &dev_dir, current_runtime_platform(), |name| {
            std::env::var(name).ok()
        });
    prepare_runtime_data_dir(resolved, || {
        create_private_temp_dir("KasumiBrowser").map_err(|error| {
            format!("cannot create private temporary application data directory: {error}")
        })
    })
}

/// Single helper deriving CEF's user-data/profile root from the runtime data
/// directory. Both `CefSettings.root_cache_path`/`cache_path` and the
/// workspace-context profile directories derive from this root so every
/// persistent profile is a direct child of the same `<data_dir>/cache` tree.
pub fn workspace_profile_root(data_dir: &Path) -> PathBuf {
    data_dir.join("cache")
}

/// Prepare `<data_dir>/cache` and migrate any pre-fix legacy workspace layout
/// before CEF initializes. Returns the profile root plus an optional fail-closed
/// hygiene error: migration/quarantine failures are reported but do not abort
/// the launch so private contexts remain available while persistent and
/// Banking spawns are refused. Cache-root creation failures are fatal errors.
fn prepare_workspace_profile_root(data_dir: &Path) -> Result<(PathBuf, Option<String>), String> {
    let cache_dir = workspace_profile_root(&data_dir);
    if let Err(error) = create_private_dir_all_owned(data_dir, &cache_dir) {
        return Err(format!(
            "could not create private CEF cache dir {}: {error}",
            cache_dir.display()
        ));
    }
    let hygiene_failure = match browser::workspace_context::migrate_legacy_workspace_layout(
        &cache_dir,
    ) {
        Ok(outcome) => {
            if outcome.migrated_floor || outcome.migrated_report || outcome.removed_legacy_tree {
                tracing::info!(
                    "Migrated legacy workspace profile layout (floor={}, report={}, tree_removed={})",
                    outcome.migrated_floor,
                    outcome.migrated_report,
                    outcome.removed_legacy_tree
                );
            }
            None
        }
        Err(error) => {
            let message = format!(
                "Legacy workspace profile migration failed; persistent and Banking workspaces are disabled for this launch: {error}"
            );
            tracing::error!("{message}");
            Some(message)
        }
    };
    Ok((cache_dir, hygiene_failure))
}

/// Debug-only `KASUMI_DATA_DIR` override used by the runtime profile probe.
/// Relative, empty, oversized, or NUL-containing values are ignored.
#[cfg(debug_assertions)]
fn debug_data_dir_override(env: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let value = env("KASUMI_DATA_DIR")?;
    let trimmed = value.trim();
    if trimmed.is_empty()
        || trimmed.len() > 4096
        || trimmed.contains('\0')
        || !Path::new(trimmed).is_absolute()
    {
        return None;
    }
    let path = PathBuf::from(trimmed);
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => return None,
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => return None,
    }
    Some(path)
}

static RUNTIME_DATA_DIRECTORY: OnceLock<Result<PathBuf, String>> = OnceLock::new();

/// Return a writable application data directory resolved at runtime. Missing,
/// relative, or unusable environment locations fall back to a unique private
/// temp directory; if even that cannot be created, startup fails closed. The
/// resolved/created result (including errors) is cached once per process so
/// the CEF cache and SQLite database always use the same directory.
fn runtime_data_dir() -> Result<PathBuf, String> {
    cached_runtime_data_dir(&RUNTIME_DATA_DIRECTORY, compute_runtime_data_dir)
}

const FATAL_STARTUP_LOG_FILE: &str = "startup-fatal.log";

/// Initialize tracing. GUI-subsystem release launches on Windows have no
/// attached console, so an explicit `KASUMI_LOG_FILE` path appends logs to that
/// file (child helpers re-initialized by CEF inherit the environment too).
fn init_tracing() {
    if let Some(path) = std::env::var_os("KASUMI_LOG_FILE") {
        let path = PathBuf::from(path);
        match std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
        {
            Ok(file) => {
                use std::str::FromStr;
                use tracing_subscriber::filter::{LevelFilter, Targets};
                use tracing_subscriber::layer::SubscriberExt;
                use tracing_subscriber::util::SubscriberInitExt;
                let targets = match std::env::var("RUST_LOG") {
                    Ok(var) => Targets::from_str(&var).unwrap_or_else(|error| {
                        eprintln!("Ignoring RUST_LOG={var:?}: {error}");
                        Targets::new().with_default(LevelFilter::INFO)
                    }),
                    Err(_) => Targets::new().with_default(LevelFilter::INFO),
                };
                let result = tracing_subscriber::registry()
                    .with(targets)
                    .with(
                        tracing_subscriber::fmt::layer()
                            .with_writer(file)
                            .with_ansi(false),
                    )
                    .try_init();
                if let Err(error) = result {
                    eprintln!("Could not initialize file tracing: {error}");
                } else {
                    tracing::info!("Logging tracing output to {}", path.display());
                    return;
                }
            }
            Err(error) => {
                eprintln!(
                    "Could not open KASUMI_LOG_FILE {}: {error}; logging to stderr",
                    path.display()
                );
            }
        }
    }
    tracing_subscriber::fmt::init();
}

/// Append a fatal startup message to `data_dir/startup-fatal.log` with private,
/// no-follow file handling and a bounded message size.
fn append_fatal_startup_log(data_dir: &Path, message: &str) -> std::io::Result<()> {
    use std::io::Write;

    let path = data_dir.join(FATAL_STARTUP_LOG_FILE);
    let mut file = crate::config::open_private_append_file(&path)?;
    let bounded: String = message.chars().take(2048).collect();
    writeln!(file, "{bounded}")?;
    Ok(())
}

/// Best-effort persistence of a fatal startup error under the runtime data
/// directory. `runtime_data_dir()` caches its result and never calls back into
/// this helper, so a data-directory failure cannot recurse or mask the original
/// error.
fn persist_fatal_startup_error(message: &str) {
    if let Ok(data_dir) = runtime_data_dir() {
        let _ = append_fatal_startup_log(&data_dir, message);
    }
}

/// Log a fatal startup error to stderr and persist it under the runtime data
/// directory so installed builds without a console still record the failure.
fn log_fatal_startup_error(message: &str) {
    eprintln!("[Kasumi Browser] FATAL: {message}");
    persist_fatal_startup_error(message);
}

#[cfg(target_os = "macos")]
fn resolve_dev_cef_framework_dir(
    manifest_dir: &Path,
    env_cef_dir: Option<PathBuf>,
) -> Option<PathBuf> {
    const FRAMEWORK: &str = "Chromium Embedded Framework.framework";
    const PLATFORM_DIR: &str = "cef_macos_x86_64";

    // `cef-dll-sys` is the source of truth for CEF_PATH/versioned layouts and
    // the auto-downloaded CEF directory. Prefer its resolved directory so the
    // framework loaded at startup always matches the bindings linked by the
    // current build.
    if let Some(cef_dir) = env_cef_dir {
        let framework = cef_dir.join(FRAMEWORK);
        if framework.is_dir() {
            return Some(framework);
        }
    }

    // Direct launches (without cargo's CEF_PATH environment) fall back to the
    // repository `.cef` directory. Prefer the highest versioned distribution
    // over a flat/stale copy, matching cef-rs's versioned download layout.
    let cef_root = manifest_dir.join(".cef").join(PLATFORM_DIR);
    let mut versioned = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&cef_root) {
        for entry in entries.flatten() {
            let Ok(version) = semver::Version::parse(&entry.file_name().to_string_lossy()) else {
                continue;
            };
            let framework = entry.path().join(PLATFORM_DIR).join(FRAMEWORK);
            if framework.is_dir() {
                versioned.push((version, framework));
            }
        }
    }
    if let Some((_, framework)) = versioned.into_iter().max_by(|a, b| a.0.cmp(&b.0)) {
        return Some(framework);
    }

    let flat = cef_root.join(FRAMEWORK);
    flat.is_dir().then_some(flat)
}

/// True when the executable path lives inside a macOS `.app` bundle.
#[cfg(target_os = "macos")]
fn is_inside_app_bundle(exe: &Path) -> bool {
    exe.ancestors()
        .any(|ancestor| ancestor.extension().and_then(|ext| ext.to_str()) == Some("app"))
}

/// Resolve the CEF framework directory for a bundled executable.
///
/// Main app: `<App>.app/Contents/MacOS/<exe>` -> `Contents/Frameworks/...`.
/// Helper app: `<App>.app/Contents/Frameworks/<Helper>.app/Contents/MacOS/<exe>`
/// -> `Contents/Frameworks/...`.
#[cfg(target_os = "macos")]
fn bundled_cef_framework_dir(exe: &Path, is_helper: bool) -> Option<PathBuf> {
    let macos_dir = exe.parent()?;
    let frameworks_dir = if is_helper {
        macos_dir.parent()?.parent()?.parent()?
    } else {
        let contents_dir = macos_dir.parent()?;
        return Some(contents_dir.join("Frameworks/Chromium Embedded Framework.framework"));
    };
    Some(frameworks_dir.join("Chromium Embedded Framework.framework"))
}

/// Resolve `libcef_sandbox.dylib` for the current executable. Bundled
/// executables must use the framework inside their own `.app` bundle and never
/// fall back to a development checkout; unbundled executables use the resolved
/// development framework directory. Missing artifacts are an error so startup
/// fails closed instead of running unsandboxed.
#[cfg(target_os = "macos")]
fn resolve_macos_sandbox_dylib(
    current_exe: &Path,
    is_helper: bool,
    dev_framework_dir: Option<&Path>,
) -> Result<PathBuf, String> {
    let framework_dir = if is_inside_app_bundle(current_exe) {
        bundled_cef_framework_dir(current_exe, is_helper).ok_or_else(|| {
            format!(
                "cannot resolve bundled CEF framework directory from {}",
                current_exe.display()
            )
        })?
    } else {
        dev_framework_dir
            .map(Path::to_path_buf)
            .ok_or_else(|| "development CEF framework directory is unavailable".to_string())?
    };
    let dylib = framework_dir.join("Libraries/libcef_sandbox.dylib");
    if dylib.is_file() {
        Ok(dylib)
    } else {
        Err(format!("CEF sandbox dylib is missing: {}", dylib.display()))
    }
}

#[cfg(target_os = "macos")]
fn resolve_dev_cef_framework_dir_canonical() -> PathBuf {
    resolve_dev_cef_framework_dir(
        Path::new(env!("CARGO_MANIFEST_DIR")),
        cef::sys::get_cef_dir(),
    )
    .map(|path| match std::fs::canonicalize(&path) {
        Ok(canonical) => canonical,
        Err(_) => path,
    })
    .unwrap_or_else(|| {
        PathBuf::from(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/.cef/cef_macos_x86_64/Chromium Embedded Framework.framework"
        ))
    })
}

#[cfg(target_os = "macos")]
fn load_dev_cef_framework(framework_dir: &Path) -> Result<(), String> {
    let framework_binary = framework_dir.join("Chromium Embedded Framework");
    use std::os::unix::ffi::OsStrExt;
    let cpath = std::ffi::CString::new(framework_binary.as_os_str().as_bytes())
        .map_err(|_| format!("invalid CEF framework path: {}", framework_binary.display()))?;
    let loaded = unsafe { cef::load_library(Some(&*cpath.as_ptr().cast())) == 1 };
    if loaded {
        Ok(())
    } else {
        Err(format!(
            "dev fallback CEF framework load failed: {}",
            framework_binary.display()
        ))
    }
}

#[cfg(target_os = "macos")]
const DEV_STAGED_CEF_DIRNAME: &str = "devcef";
#[cfg(target_os = "macos")]
const DEV_STAGED_SOURCE_MARKER: &str = ".kasumi-cef-source";

/// Staged framework location beside an unbundled development executable.
/// macOS sandboxed helpers may only read the framework from the executable's
/// own directory, not the repository `.cef` checkout.
#[cfg(target_os = "macos")]
fn dev_staged_framework_dir(current_exe: &Path) -> Option<PathBuf> {
    current_exe.parent().map(|dir| {
        dir.join(DEV_STAGED_CEF_DIRNAME)
            .join("Chromium Embedded Framework.framework")
    })
}

#[cfg(target_os = "macos")]
fn dev_staged_source_stamp(source_framework: &Path) -> Result<String, String> {
    let binary = source_framework.join("Chromium Embedded Framework");
    let metadata = std::fs::metadata(&binary).map_err(|error| {
        format!(
            "cannot inspect development CEF framework binary {}: {error}",
            binary.display()
        )
    })?;
    let modified_nanos = metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    Ok(format!(
        "{}\n{}\n{}\n",
        source_framework.display(),
        metadata.len(),
        modified_nanos
    ))
}

#[cfg(target_os = "macos")]
fn copy_dir_recursive(source: &Path, destination: &Path) -> Result<(), String> {
    std::fs::create_dir_all(destination).map_err(|error| {
        format!(
            "cannot create staged CEF framework directory {}: {error}",
            destination.display()
        )
    })?;
    let entries = std::fs::read_dir(source).map_err(|error| {
        format!(
            "cannot read CEF framework directory {}: {error}",
            source.display()
        )
    })?;
    for entry in entries {
        let entry = entry.map_err(|error| {
            format!(
                "cannot read entry in CEF framework directory {}: {error}",
                source.display()
            )
        })?;
        let source_path = entry.path();
        let destination_path = destination.join(entry.file_name());
        let file_type = entry.file_type().map_err(|error| {
            format!(
                "cannot inspect CEF framework entry {}: {error}",
                source_path.display()
            )
        })?;
        if file_type.is_dir() {
            copy_dir_recursive(&source_path, &destination_path)?;
        } else {
            std::fs::copy(&source_path, &destination_path).map_err(|error| {
                format!(
                    "cannot copy CEF framework file {} to {}: {error}",
                    source_path.display(),
                    destination_path.display()
                )
            })?;
        }
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn stage_framework_tree(source: &Path, staged: &Path) -> Result<(), String> {
    if staged.exists() {
        std::fs::remove_dir_all(staged).map_err(|error| {
            format!(
                "cannot remove previous staged CEF framework {}: {error}",
                staged.display()
            )
        })?;
    }
    let cloned = std::process::Command::new("/bin/cp")
        .arg("-cR")
        .arg(source)
        .arg(staged)
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    if cloned && staged.is_dir() {
        return Ok(());
    }
    if staged.exists() {
        let _ = std::fs::remove_dir_all(staged);
    }
    copy_dir_recursive(source, staged)
}

/// Copy the development CEF framework to a sandbox-readable location beside
/// the unbundled executable. APFS clones are near-instant; a full recursive
/// copy is the fallback on filesystems without clone support. The source
/// stamp makes a CEF upgrade restage automatically.
#[cfg(target_os = "macos")]
fn ensure_dev_staged_framework(
    current_exe: &Path,
    source_framework_dir: &Path,
) -> Result<PathBuf, String> {
    let source = std::fs::canonicalize(source_framework_dir).map_err(|error| {
        format!(
            "cannot resolve development CEF framework {}: {error}",
            source_framework_dir.display()
        )
    })?;
    let staged = dev_staged_framework_dir(current_exe).ok_or_else(|| {
        format!(
            "cannot resolve staged CEF framework directory from {}",
            current_exe.display()
        )
    })?;
    if source == staged {
        return Ok(staged);
    }
    if !source.join("Chromium Embedded Framework").is_file()
        || !source.join("Libraries/libcef_sandbox.dylib").is_file()
    {
        return Err(format!(
            "development CEF framework is incomplete: {}",
            source.display()
        ));
    }
    let marker = staged
        .parent()
        .map(|dir| dir.join(DEV_STAGED_SOURCE_MARKER))
        .ok_or_else(|| {
            format!(
                "cannot resolve staged CEF marker path for {}",
                staged.display()
            )
        })?;
    let stamp = dev_staged_source_stamp(&source)?;
    let ready = staged.join("Chromium Embedded Framework").is_file()
        && staged.join("Libraries/libcef_sandbox.dylib").is_file()
        && std::fs::read_to_string(&marker)
            .map(|existing| existing == stamp)
            .unwrap_or(false);
    if ready {
        return Ok(staged);
    }
    if let Some(parent) = staged.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            format!(
                "cannot create staged CEF directory {}: {error}",
                parent.display()
            )
        })?;
    }
    stage_framework_tree(&source, &staged)?;
    std::fs::write(&marker, stamp).map_err(|error| {
        format!(
            "cannot write staged CEF marker {}: {error}",
            marker.display()
        )
    })?;
    if !staged.join("Chromium Embedded Framework").is_file()
        || !staged.join("Libraries/libcef_sandbox.dylib").is_file()
    {
        return Err(format!(
            "staged development CEF framework is incomplete: {}",
            staged.display()
        ));
    }
    Ok(staged)
}

#[cfg(target_os = "macos")]
struct MacFramework {
    loader: Option<cef::library_loader::LibraryLoader>,
    framework_dir: PathBuf,
    running_from_bundle: bool,
}

/// Load the CEF framework on macOS. Main apps use the framework inside the
/// bundle or the development fallback; helper subprocesses resolve the shared
/// framework three directories up from their own executable.
#[cfg(target_os = "macos")]
fn load_macos_cef_framework(current_exe: &Path, is_helper: bool) -> Result<MacFramework, String> {
    if is_helper {
        if is_inside_app_bundle(current_exe) {
            let framework_dir = bundled_cef_framework_dir(current_exe, true).ok_or_else(|| {
                "cannot resolve bundled helper CEF framework directory".to_string()
            })?;
            let framework_binary = framework_dir.join("Chromium Embedded Framework");
            if !framework_binary.is_file() {
                return Err(format!(
                    "helper CEF framework is missing: {}",
                    framework_binary.display()
                ));
            }
            let loader = cef::library_loader::LibraryLoader::new(current_exe, true);
            if !loader.load() {
                return Err(format!(
                    "helper CEF framework library load failed: {}",
                    framework_binary.display()
                ));
            }
            return Ok(MacFramework {
                loader: Some(loader),
                framework_dir,
                running_from_bundle: true,
            });
        }
        let framework_dir = dev_staged_framework_dir(current_exe)
            .filter(|dir| dir.join("Chromium Embedded Framework").is_file())
            .ok_or_else(|| {
                format!(
                    "staged development CEF framework is missing for helper {}",
                    current_exe.display()
                )
            })?;
        load_dev_cef_framework(&framework_dir)?;
        return Ok(MacFramework {
            loader: None,
            framework_dir,
            running_from_bundle: false,
        });
    }

    // A real .app bundle has <App>.app/Contents/MacOS/<exe> plus an Info.plist.
    // Checking only for target/Frameworks is not enough: CEF's build script
    // leaves that directory behind for dev builds too.
    let bundle_contents = current_exe
        .parent()
        .and_then(|macos_dir| macos_dir.parent())
        .map(|p| p.to_path_buf())
        .unwrap_or_default();
    let bundle_info_plist = bundle_contents.join("Info.plist");
    let bundle_framework = bundle_contents.join("Frameworks/Chromium Embedded Framework.framework");
    let is_bundled = (bundle_info_plist.exists() && bundle_framework.exists())
        || is_inside_app_bundle(current_exe);

    if is_bundled {
        let framework_binary = bundle_framework.join("Chromium Embedded Framework");
        if !framework_binary.is_file() {
            return Err(format!(
                "CEF framework binary is missing: {}",
                framework_binary.display()
            ));
        }
        let loader = cef::library_loader::LibraryLoader::new(current_exe, false);
        if !loader.load() {
            return Err(format!(
                "CEF framework library load failed: {}",
                framework_binary.display()
            ));
        }
        Ok(MacFramework {
            loader: Some(loader),
            framework_dir: bundle_framework,
            running_from_bundle: true,
        })
    } else {
        let source_dir = resolve_dev_cef_framework_dir_canonical();
        let staged_dir = ensure_dev_staged_framework(current_exe, &source_dir)?;
        load_dev_cef_framework(&staged_dir)?;
        Ok(MacFramework {
            loader: None,
            framework_dir: staged_dir,
            running_from_bundle: false,
        })
    }
}

/// Fallible loader for `libcef_sandbox.dylib` on macOS.
///
/// `cef::sandbox::Sandbox` panics on a fixed relative path, so helper startup
/// uses this small dlopen/dlsym wrapper instead. The sandbox context must stay
/// alive for the lifetime of the helper process and is destroyed explicitly
/// before `execute_process` returns the exit code.
#[cfg(target_os = "macos")]
mod macos_sandbox {
    use std::ffi::{c_char, c_int, c_void, CStr, CString};
    use std::path::Path;

    const RTLD_NOW: c_int = 2;
    const RTLD_LOCAL: c_int = 4;

    extern "C" {
        fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlclose(handle: *mut c_void) -> c_int;
        fn dlerror() -> *const c_char;
    }

    type SandboxInitialize = unsafe extern "C" fn(c_int, *mut *mut c_char) -> *mut c_void;
    type SandboxDestroy = unsafe extern "C" fn(*mut c_void);

    pub struct MacSandbox {
        library: *mut c_void,
        context: *mut c_void,
        destroy: SandboxDestroy,
    }

    fn last_dl_error() -> String {
        let pointer = unsafe { dlerror() };
        if pointer.is_null() {
            "unknown dynamic loader error".to_string()
        } else {
            unsafe { CStr::from_ptr(pointer) }
                .to_string_lossy()
                .into_owned()
        }
    }

    unsafe fn load_initialize(library: *mut c_void) -> Option<SandboxInitialize> {
        let symbol = dlsym(library, b"cef_sandbox_initialize\0".as_ptr().cast());
        if symbol.is_null() {
            None
        } else {
            Some(std::mem::transmute::<*mut c_void, SandboxInitialize>(
                symbol,
            ))
        }
    }

    unsafe fn load_destroy(library: *mut c_void) -> Option<SandboxDestroy> {
        let symbol = dlsym(library, b"cef_sandbox_destroy\0".as_ptr().cast());
        if symbol.is_null() {
            None
        } else {
            Some(std::mem::transmute::<*mut c_void, SandboxDestroy>(symbol))
        }
    }

    unsafe fn open_library(path: &Path) -> Result<*mut c_void, String> {
        use std::os::unix::ffi::OsStrExt;
        let cpath = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
            format!(
                "CEF sandbox dylib path contains a NUL byte: {}",
                path.display()
            )
        })?;
        let library = dlopen(cpath.as_ptr(), RTLD_NOW | RTLD_LOCAL);
        if library.is_null() {
            Err(format!(
                "cannot load CEF sandbox dylib {}: {}",
                path.display(),
                last_dl_error()
            ))
        } else {
            Ok(library)
        }
    }

    fn open_with_symbols(
        path: &Path,
    ) -> Result<(*mut c_void, SandboxInitialize, SandboxDestroy), String> {
        let library = unsafe { open_library(path) }?;
        let init = match unsafe { load_initialize(library) } {
            Some(init) => init,
            None => {
                let reason = last_dl_error();
                unsafe {
                    dlclose(library);
                }
                return Err(format!(
                    "{} does not export cef_sandbox_initialize: {reason}",
                    path.display()
                ));
            }
        };
        let destroy = match unsafe { load_destroy(library) } {
            Some(destroy) => destroy,
            None => {
                let reason = last_dl_error();
                unsafe {
                    dlclose(library);
                }
                return Err(format!(
                    "{} does not export cef_sandbox_destroy: {reason}",
                    path.display()
                ));
            }
        };
        Ok((library, init, destroy))
    }

    /// Validate that the sandbox dylib is loadable and exports the sandbox
    /// entry points without initializing the sandbox in the calling process.
    pub fn validate(path: &Path) -> Result<(), String> {
        let (library, _init, _destroy) = open_with_symbols(path)?;
        unsafe {
            dlclose(library);
        }
        Ok(())
    }

    impl MacSandbox {
        pub fn initialize(path: &Path, args: &cef::MainArgs) -> Result<Self, String> {
            let (library, init, destroy) = open_with_symbols(path)?;
            let context = unsafe { init(args.argc, args.argv) };
            if context.is_null() {
                unsafe {
                    dlclose(library);
                }
                return Err(format!(
                    "cef_sandbox_initialize returned no context for {}",
                    path.display()
                ));
            }
            Ok(Self {
                library,
                context,
                destroy,
            })
        }
    }

    impl Drop for MacSandbox {
        fn drop(&mut self) {
            unsafe {
                (self.destroy)(self.context);
                dlclose(self.library);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// main
// ---------------------------------------------------------------------------

/// Validate the bootstrap-provided Windows `sandbox_info` pointer.
///
/// Windows requires a non-null pointer from CEF's `bootstrap.exe` before any
/// CEF entry point runs; a direct launch of the client binary (or a broken
/// staging layout) fails closed here instead of running unsandboxed. Non-Windows
/// targets ignore the pointer so their existing sandbox/startup paths are
/// unchanged.
pub fn validate_windows_sandbox_info(sandbox_info: *mut u8) -> Result<(), String> {
    validate_windows_sandbox_info_for(cfg!(target_os = "windows"), sandbox_info)
}

fn validate_windows_sandbox_info_for(
    require_sandbox_info: bool,
    sandbox_info: *mut u8,
) -> Result<(), String> {
    if require_sandbox_info && sandbox_info.is_null() {
        return Err(
            "missing CEF Windows sandbox_info; launch kasumi-browser.exe (the CEF bootstrap) with kasumi-browser.dll beside it"
                .to_string(),
        );
    }
    Ok(())
}

/// Shared runtime entry point.
///
/// The thin `main.rs` binary calls this with a null pointer; the Windows client
/// DLL's exported `RunWinMain` forwards the bootstrap `sandbox_info` pointer.
/// On Windows a null pointer is rejected before CEF process execution so
/// startup fails closed before the UI loop and still records the error.
pub fn run(windows_sandbox_info: *mut u8) -> i32 {
    if let Err(error) = validate_windows_sandbox_info(windows_sandbox_info) {
        log_fatal_startup_error(&error);
        return 1;
    }

    // ── 1. macOS: sandbox helpers before framework load; load CEF framework ──
    #[cfg(target_os = "macos")]
    let current_exe = std::env::current_exe().unwrap_or_default();
    #[cfg(target_os = "macos")]
    let is_helper_process = app::flags::is_helper_process_args(std::env::args().skip(1));

    // Helper subprocesses initialize libcef_sandbox.dylib before loading the
    // CEF framework. `Args::new()` only reads the process argv (no CEF calls),
    // so it is safe to build before the sandbox and framework are loaded.
    #[cfg(target_os = "macos")]
    let mac_helper_args = if is_helper_process {
        Some(cef::args::Args::new())
    } else {
        None
    };

    #[cfg(target_os = "macos")]
    let helper_sandbox = if let Some(ref helper_args) = mac_helper_args {
        let dev_framework_dir = dev_staged_framework_dir(&current_exe)
            .filter(|dir| dir.join("Libraries/libcef_sandbox.dylib").is_file())
            .or_else(|| {
                resolve_dev_cef_framework_dir(
                    Path::new(env!("CARGO_MANIFEST_DIR")),
                    cef::sys::get_cef_dir(),
                )
                .map(|path| match std::fs::canonicalize(&path) {
                    Ok(canonical) => canonical,
                    Err(_) => path,
                })
            });
        let sandbox_dylib =
            match resolve_macos_sandbox_dylib(&current_exe, true, dev_framework_dir.as_deref()) {
                Ok(path) => path,
                Err(error) => {
                    log_fatal_startup_error(&format!("CEF helper sandbox unavailable: {error}"));
                    std::process::exit(1);
                }
            };
        match macos_sandbox::MacSandbox::initialize(&sandbox_dylib, helper_args.as_main_args()) {
            Ok(sandbox) => Some(sandbox),
            Err(error) => {
                log_fatal_startup_error(&format!(
                    "CEF helper sandbox initialization failed: {error}"
                ));
                std::process::exit(1);
            }
        }
    } else {
        None
    };

    #[cfg(target_os = "macos")]
    let (_loader, framework_dir, running_from_bundle) = {
        match load_macos_cef_framework(&current_exe, is_helper_process) {
            Ok(framework) => (
                framework.loader,
                Some(framework.framework_dir),
                framework.running_from_bundle,
            ),
            Err(error) => {
                log_fatal_startup_error(&error);
                // Destroy any helper sandbox context before exiting; process::exit
                // does not run destructors.
                drop(helper_sandbox);
                std::process::exit(1);
            }
        }
    };

    // Set CEF API version hash immediately after framework load
    let _ = cef::api_hash(cef::sys::CEF_API_VERSION_LAST, 0);

    // ── 2. Subprocess fork trap ──────────────────────────────────────────────
    // Chromium re-executes the main binary for renderers/GPU/utility processes.
    // execute_process MUST run before winit / tokio / wgpu / rusqlite.
    #[cfg(target_os = "macos")]
    let args = mac_helper_args.unwrap_or_else(cef::args::Args::new);
    #[cfg(not(target_os = "macos"))]
    let args = cef::args::Args::new();
    let mut app = KasumiBrowserApp::new();

    let exit_code = cef::execute_process(
        Some(args.as_main_args()),
        Some(&mut app),
        windows_sandbox_info,
    );
    if exit_code >= 0 {
        // Destroy the helper sandbox context explicitly before exiting; CEF
        // helpers do not return from execute_process into the UI shell.
        #[cfg(target_os = "macos")]
        drop(helper_sandbox);
        std::process::exit(exit_code);
    }

    // ── 3. Logging (main browser process only) ───────────────────────────────
    init_tracing();
    // Capture panics in the log file/console too: GUI-subsystem Windows
    // launches have no visible stderr once CEF/bootstrap detaches.
    let default_panic_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let backtrace = std::backtrace::Backtrace::force_capture();
        tracing::error!(panic = %info, backtrace = %backtrace, "Rust panic");
        default_panic_hook(info);
    }));
    tracing::info!("Kasumi Browser starting (PID: {})", std::process::id());

    // Linux launch gate: Linux support is deferred until manual Linux
    // verification can be completed. Fail closed before CEF initializes or
    // any UI loop starts, stating that Linux support is not available yet.
    // The sandbox preflight, staging, and X11/XWayland groundwork below stays
    // compiled and tested for a future release; never bypass this gate.
    #[cfg(target_os = "linux")]
    if let Err(error) = linux_sandbox::linux_support_gate() {
        tracing::error!("FATAL: Linux support unavailable: {error}");
        persist_fatal_startup_error(&format!("Linux support unavailable: {error}"));
        std::process::exit(1);
    }

    // ── 4. macOS: configure NSApplication CrAppControlProtocol ──────────────
    #[cfg(target_os = "macos")]
    {
        setup_mac_application();
        // CEF's framework carries a "Chromium Embedded Framework" bundle name.
        // Claim the process identity before loading it so AppKit cannot adopt
        // that name for the app menu.
        unsafe { set_macos_bundle_name("Kasumi Browser") };
    }

    // ── 5. Initialize CEF ────────────────────────────────────────────────────
    let mut settings = cef::Settings::default();
    // Windows uses CEF's multi-threaded message loop. Winit's about_to_wait
    // runs inside its Win32 dispatch, and CefDoMessageLoopWork re-enters that
    // dispatch: the browser is queued but never created, leaving a blank child
    // view. macOS pumps from a CFRunLoop timer and Linux uses the external pump.
    #[cfg(target_os = "windows")]
    {
        app::flags::apply_windows_settings(&mut settings);
    }
    #[cfg(not(target_os = "windows"))]
    {
        settings.external_message_pump = 1;
        settings.multi_threaded_message_loop = 0;
    }
    settings.windowless_rendering_enabled = 0; // native child window, never OSR
                                               // INV-1: keep Chromium's sandbox enabled on every platform. No retry
                                               // path may disable the sandbox or add sandbox-disabling switches.
    app::flags::apply_sandbox_settings(&mut settings);

    // Resolve a writable, absolute cache directory at runtime. Development
    // builds running out of the repo `target/` keep caches there; installed
    // builds (even on a machine with a repo checkout) use a per-user cache
    // directory, which is essential on Windows where a Unix-style build path
    // is not absolute.
    let data_dir = match runtime_data_dir() {
        Ok(directory) => directory,
        Err(error) => {
            tracing::error!("FATAL: {error}");
            persist_fatal_startup_error(&error);
            std::process::exit(1);
        }
    };
    let (cache_dir, workspace_cache_hygiene_failure) =
        match prepare_workspace_profile_root(&data_dir) {
            Ok(result) => result,
            Err(error) => {
                let message = format!("FATAL: {error}");
                tracing::error!("{message}");
                persist_fatal_startup_error(&message);
                std::process::exit(1);
            }
        };
    if let Some(message) = workspace_cache_hygiene_failure.as_ref() {
        persist_fatal_startup_error(message);
    }
    let quarantine_preflight_failure =
        browser::download_scan::preflight_quarantine_root(&cache_dir).err();
    if let Some(error) = quarantine_preflight_failure.as_ref() {
        tracing::error!(
            "Download quarantine preflight failed; downloads will fail closed: {error}"
        );
    }
    if let Some(s) = cache_dir.to_str() {
        settings.root_cache_path = CefString::from(s);
        settings.cache_path = CefString::from(s);
    }

    // On Windows, point CEF at the installed resources/locale files (which
    // live next to the executable) so an installed build does not depend on the
    // process working directory.
    #[cfg(target_os = "windows")]
    {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(exe_dir) = exe.parent() {
                if let Some(dir_str) = exe_dir.to_str() {
                    settings.resources_dir_path = CefString::from(dir_str);
                    let locales_dir = exe_dir.join("locales");
                    if let Some(loc_str) = locales_dir.to_str() {
                        settings.locales_dir_path = CefString::from(loc_str);
                    }
                }
            }
        }
    }

    #[cfg(target_os = "macos")]
    if let Some(ref fw_path) = framework_dir {
        if let Some(fw_str) = fw_path.to_str() {
            settings.framework_dir_path = CefString::from(fw_str);
            let res_dir = fw_path.join("Resources");
            if let Some(res_str) = res_dir.to_str() {
                settings.resources_dir_path = CefString::from(res_str);
                settings.locales_dir_path = CefString::from(res_str);
            }
        }
    }

    // macOS CEF requires either a helper app inside a .app bundle or an
    // absolute subprocess executable path. When running unbundled (cargo run /
    // direct binary), re-exec this binary for renderer/GPU/utility processes.
    #[cfg(target_os = "macos")]
    if !running_from_bundle {
        if let Some(exe) = current_exe.to_str() {
            settings.browser_subprocess_path = CefString::from(exe);
            tracing::info!("Unbundled CEF subprocess path: {}", exe);
        }
    }

    // macOS main process preflight: the sandbox dylib in the framework the
    // process actually loaded must exist, load, and export its entry points
    // before CEF initializes. Missing or corrupt artifacts fail closed here,
    // before any UI loop.
    #[cfg(target_os = "macos")]
    {
        let preflight = resolve_macos_sandbox_dylib(&current_exe, false, framework_dir.as_deref())
            .and_then(|dylib| macos_sandbox::validate(&dylib));
        if let Err(error) = preflight {
            tracing::error!("FATAL: CEF sandbox preflight failed: {error}");
            persist_fatal_startup_error(&format!("CEF sandbox preflight failed: {error}"));
            std::process::exit(1);
        }
    }

    // Linux main process preflight: accept unprivileged user namespaces only
    // with positive sysctl evidence and no blocker; otherwise require a
    // regular, non-symlink `chrome-sandbox` beside the executable owned by
    // root with mode 4755. Missing or unusable readiness fails closed here,
    // before CEF initializes or any UI loop starts.
    #[cfg(target_os = "linux")]
    {
        match linux_sandbox::preflight_linux_sandbox() {
            Ok(mechanism) => {
                tracing::info!(
                    "Linux CEF sandbox preflight passed using {}",
                    mechanism.label()
                );
            }
            Err(error) => {
                tracing::error!("FATAL: Linux CEF sandbox preflight failed: {error}");
                persist_fatal_startup_error(&format!(
                    "Linux CEF sandbox preflight failed: {error}"
                ));
                std::process::exit(1);
            }
        }
    }

    let init_result = cef::initialize(
        Some(args.as_main_args()),
        Some(&settings),
        Some(&mut app),
        windows_sandbox_info,
    );
    if init_result != 1 {
        tracing::error!("CEF initialization failed (code: {})", init_result);
        persist_fatal_startup_error(&format!("CEF initialization failed (code: {init_result})"));
        std::process::exit(1);
    }
    tracing::info!("CEF initialized successfully");

    // ── 6. Run winit event loop (wgpu initializes once the window surface exists)
    #[cfg(target_os = "linux")]
    let event_loop_result = {
        use winit::platform::x11::EventLoopBuilderExtX11;
        // Force winit's X11 backend on Linux (using XWayland in Wayland
        // sessions) so raw window handles, native CEF child views, and
        // transparent overlays match CEF's X11 embedding rather than asking
        // winit for Wayland-native views. A missing DISPLAY makes `.build()`
        // fail, which logs, persists, shuts CEF down, and exits nonzero below.
        let mut builder = EventLoop::<KasumiEvent>::with_user_event();
        builder.with_x11();
        builder.build()
    };
    #[cfg(not(target_os = "linux"))]
    let event_loop_result = EventLoop::<KasumiEvent>::with_user_event().build();
    let event_loop = match event_loop_result {
        Ok(el) => el,
        Err(e) => {
            tracing::error!("Failed to create event loop: {}", e);
            persist_fatal_startup_error(&format!("Failed to create event loop: {e}"));
            #[cfg(target_os = "macos")]
            {
                CEF_PUMP_ENABLED.store(false, Ordering::Release);
                neutralize_mac_occlusion_updates();
            }
            cef::shutdown();
            std::process::exit(1);
        }
    };

    // macOS: pump CEF from a main-thread run-loop timer, outside winit's
    // single-entry event handler. Install it only after the event loop exists
    // so a failed build cannot leave a reentrant pump during shutdown.
    #[cfg(target_os = "macos")]
    let cef_pump_timer = CefPumpTimer::start();

    #[cfg(target_os = "macos")]
    if SHUTDOWN_PROXY.set(event_loop.create_proxy()).is_err() {
        tracing::warn!("Shutdown event proxy was already initialized");
    }

    #[cfg(target_os = "macos")]
    if SHORTCUT_PROXY.set(event_loop.create_proxy()).is_err() {
        tracing::warn!("Native shortcut event proxy was already initialized");
    }

    let mut handler = KasumiBrowserHandler::new();
    handler.workspace_cache_hygiene_failure = workspace_cache_hygiene_failure;
    handler.quarantine_preflight_failure = quarantine_preflight_failure;
    handler.wake_proxy = Some(WakeProxy(event_loop.create_proxy()));

    let run_error = match event_loop.run_app(&mut handler) {
        Ok(()) => None,
        Err(error) => {
            tracing::error!("Event loop error: {}", error);
            Some(error)
        }
    };

    // macOS CEF shutdown already ran in about_to_wait while winit's run-loop
    // observers were still alive. Leak the timer so its destructor cannot touch
    // CoreFoundation after shutdown; the callback itself is already disabled.
    #[cfg(target_os = "macos")]
    std::mem::forget(cef_pump_timer);

    #[cfg(not(target_os = "macos"))]
    if !handler.cef_shutdown_completed {
        handler.cef_shutdown_completed = true;
        cef::shutdown();
    }

    // If the event loop returned early (error before the deferred shutdown
    // path), flush persistence and finish CEF teardown rather than exiting with
    // a live CEF instance and a success status.
    #[cfg(target_os = "macos")]
    if !CEF_SHUTDOWN_DONE.load(Ordering::Acquire) {
        if let Some(storage) = handler.storage_handle.as_ref() {
            let _ = storage.flush_wal_blocking(std::time::Duration::from_secs(5));
        }
        CEF_PUMP_ENABLED.store(false, Ordering::Release);
        neutralize_mac_occlusion_updates();
        cef::shutdown();
        CEF_SHUTDOWN_DONE.store(true, Ordering::Release);
    }

    let mut exit_status = handler.exit_status();
    if run_error.is_some() {
        exit_status = 1;
    }
    if exit_status != 0 {
        tracing::error!("Kasumi Browser exiting with status {exit_status} after startup failure");
    } else {
        tracing::info!("Kasumi Browser exiting cleanly");
    }
    exit_status
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
