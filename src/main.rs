#![cfg_attr(
    all(target_os = "windows", not(debug_assertions)),
    windows_subsystem = "windows"
)]

fn main() {
    let exit_code = kasumi_browser_client::run(std::ptr::null_mut());
    if exit_code != 0 {
        std::process::exit(exit_code);
    }
}
