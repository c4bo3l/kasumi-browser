//! CEF Windows bootstrap client entry point.
//!
//! CEF 158 ships `bootstrap.exe` for sandboxed Windows applications. The
//! bootstrap loads the sibling DLL matching its own executable stem
//! (`kasumi-browser.exe` -> `kasumi-browser.dll`) and calls `RunWinMain` with the
//! sandbox information object it created for this process. Kasumi forwards that
//! pointer into both `cef::execute_process` and `cef::initialize`; it is never
//! safe to launch this DLL directly without the bootstrap's `sandbox_info`.

use core::ffi::c_void;

/// CEF bootstrap entry point. The parameter types mirror `cef_sandbox_win.h`:
/// `HINSTANCE`, `LPWSTR`, `int`, `void* sandbox_info`, and `cef_version_info_t*`.
#[allow(non_snake_case)]
#[no_mangle]
pub extern "system" fn RunWinMain(
    _instance: *mut c_void,
    _command_line: *mut u16,
    _show_command: i32,
    sandbox_info: *mut c_void,
    _version_info: *mut c_void,
) -> i32 {
    crate::run(sandbox_info.cast::<u8>())
}
