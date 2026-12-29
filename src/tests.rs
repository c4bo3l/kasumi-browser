use super::{
    apply_due_chrome_wake, cached_runtime_data_dir, chrome_wait_deadline, compute_layout,
    download_open_launch, effective_scale_factor, is_copy_url_shortcut, is_history_shortcut,
    is_new_private_window_shortcut, is_primary_shortcut_modifier, is_print_shortcut,
    is_quit_shortcut, is_reopen_tab_shortcut, is_software_adapter, next_loop_deadline,
    note_due_chrome_redraw, overlay_screen_position, pointer_is_over_page, pointer_is_past_rail,
    prepare_runtime_data_dir, reload_shortcut, resolve_runtime_data_dir, runtime_data_dir,
    should_request_windows_redraw, shutdown_poll_deadline, valid_windows_system_root,
    web_notification_physical_size, windows_explorer_program, BrowserShortcut, ChromeWakeSchedule,
    RuntimePlatform,
};
use crate::config::{rail_width, BrowserPreferences, DEVTOOLS_DEFAULT_HEIGHT, TOP_HUD_HEIGHT};
use std::time::{Duration, Instant};
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::keyboard::{Key, ModifiersState};

#[cfg(not(target_os = "macos"))]
use winit::keyboard::NamedKey;

#[cfg(target_os = "macos")]
use {
    super::dev_staged_framework_dir, super::ensure_dev_staged_framework,
    super::macos_sandbox::validate as validate_macos_sandbox_dylib,
    super::native_shortcuts::shortcut_from_parts, super::neutralize_mac_occlusion_updates,
    super::resolve_dev_cef_framework_dir, super::resolve_macos_sandbox_dylib,
    objc2_app_kit::NSEventModifierFlags as Flags,
};

#[test]
fn shortcuts_accept_ctrl_or_cmd_without_conflicting_modifiers() {
    assert!(!is_primary_shortcut_modifier(ModifiersState::empty()));
    assert!(is_primary_shortcut_modifier(ModifiersState::CONTROL));
    assert!(is_primary_shortcut_modifier(ModifiersState::SUPER));
    assert!(is_primary_shortcut_modifier(
        ModifiersState::CONTROL | ModifiersState::SHIFT
    ));
    assert!(is_primary_shortcut_modifier(
        ModifiersState::SUPER | ModifiersState::ALT
    ));
    assert!(!is_primary_shortcut_modifier(ModifiersState::SHIFT));
    assert!(!is_primary_shortcut_modifier(ModifiersState::ALT));
}

#[test]
fn reopen_tab_shortcut_requires_primary_modifier_without_shift_or_alt() {
    let z: Key = Key::Character("z".into());
    let upper_z: Key = Key::Character("Z".into());

    assert!(is_reopen_tab_shortcut(ModifiersState::CONTROL, &z));
    assert!(is_reopen_tab_shortcut(ModifiersState::SUPER, &upper_z));
    assert!(!is_reopen_tab_shortcut(ModifiersState::empty(), &z));
    assert!(!is_reopen_tab_shortcut(ModifiersState::SHIFT, &z));
    assert!(!is_reopen_tab_shortcut(
        ModifiersState::CONTROL | ModifiersState::SHIFT,
        &z
    ));
    assert!(!is_reopen_tab_shortcut(
        ModifiersState::CONTROL | ModifiersState::ALT,
        &z
    ));
    assert!(!is_reopen_tab_shortcut(
        ModifiersState::CONTROL,
        &Key::Character("t".into())
    ));
}

#[test]
fn copy_url_shortcut_requires_shift_so_plain_copy_stays_with_the_page() {
    let c: Key = Key::Character("c".into());
    let upper_c: Key = Key::Character("C".into());

    assert!(is_copy_url_shortcut(
        ModifiersState::CONTROL | ModifiersState::SHIFT,
        &c
    ));
    assert!(is_copy_url_shortcut(
        ModifiersState::SUPER | ModifiersState::SHIFT,
        &upper_c
    ));
    assert!(!is_copy_url_shortcut(ModifiersState::CONTROL, &c));
    assert!(!is_copy_url_shortcut(ModifiersState::SUPER, &upper_c));
    assert!(!is_copy_url_shortcut(ModifiersState::SHIFT, &c));
    assert!(!is_copy_url_shortcut(
        ModifiersState::SUPER | ModifiersState::SHIFT | ModifiersState::ALT,
        &c
    ));
    assert!(!is_copy_url_shortcut(
        ModifiersState::SUPER | ModifiersState::SHIFT,
        &Key::Character("v".into())
    ));
}

#[test]
fn history_shortcut_requires_primary_modifier_without_shift_or_alt() {
    let y: Key = Key::Character("y".into());
    let upper_y: Key = Key::Character("Y".into());

    assert!(is_history_shortcut(ModifiersState::CONTROL, &y));
    assert!(is_history_shortcut(ModifiersState::SUPER, &upper_y));
    assert!(!is_history_shortcut(ModifiersState::empty(), &y));
    assert!(!is_history_shortcut(ModifiersState::SHIFT, &y));
    assert!(!is_history_shortcut(
        ModifiersState::CONTROL | ModifiersState::SHIFT,
        &y
    ));
    assert!(!is_history_shortcut(
        ModifiersState::SUPER | ModifiersState::ALT,
        &y
    ));
    assert!(!is_history_shortcut(
        ModifiersState::CONTROL,
        &Key::Character("h".into())
    ));
}

#[test]
fn incognito_shortcut_requires_primary_and_shift_without_alt() {
    let n: Key = Key::Character("n".into());
    let upper_n: Key = Key::Character("N".into());

    assert!(is_new_private_window_shortcut(
        ModifiersState::CONTROL | ModifiersState::SHIFT,
        &n
    ));
    assert!(is_new_private_window_shortcut(
        ModifiersState::SUPER | ModifiersState::SHIFT,
        &upper_n
    ));
    assert!(!is_new_private_window_shortcut(ModifiersState::CONTROL, &n));
    assert!(!is_new_private_window_shortcut(ModifiersState::SHIFT, &n));
    assert!(!is_new_private_window_shortcut(
        ModifiersState::SUPER | ModifiersState::SHIFT | ModifiersState::ALT,
        &n
    ));
    assert!(!is_new_private_window_shortcut(
        ModifiersState::SUPER | ModifiersState::SHIFT,
        &Key::Character("t".into())
    ));
}

#[test]
fn print_shortcut_requires_primary_modifier_without_shift_or_alt() {
    let p: Key = Key::Character("p".into());
    let upper_p: Key = Key::Character("P".into());

    assert!(is_print_shortcut(ModifiersState::CONTROL, &p));
    assert!(is_print_shortcut(ModifiersState::SUPER, &upper_p));
    assert!(!is_print_shortcut(ModifiersState::empty(), &p));
    assert!(!is_print_shortcut(ModifiersState::SHIFT, &p));
    assert!(!is_print_shortcut(
        ModifiersState::SUPER | ModifiersState::SHIFT,
        &p
    ));
    assert!(!is_print_shortcut(
        ModifiersState::SUPER | ModifiersState::ALT,
        &p
    ));
    assert!(!is_print_shortcut(
        ModifiersState::CONTROL,
        &Key::Character("f".into())
    ));
}

#[test]
fn reload_shortcut_maps_normal_and_hard_reloads() {
    let r: Key = Key::Character("r".into());
    let upper_r: Key = Key::Character("R".into());

    assert_eq!(reload_shortcut(ModifiersState::CONTROL, &r), Some(false));
    assert_eq!(
        reload_shortcut(ModifiersState::SUPER, &upper_r),
        Some(false)
    );
    assert_eq!(
        reload_shortcut(ModifiersState::CONTROL | ModifiersState::SHIFT, &r),
        Some(true)
    );
    assert_eq!(
        reload_shortcut(ModifiersState::SUPER | ModifiersState::SHIFT, &upper_r),
        Some(true)
    );
    assert_eq!(reload_shortcut(ModifiersState::empty(), &r), None);
    assert_eq!(reload_shortcut(ModifiersState::SHIFT, &r), None);
    assert_eq!(
        reload_shortcut(ModifiersState::SUPER | ModifiersState::ALT, &r),
        None
    );
    assert_eq!(
        reload_shortcut(ModifiersState::CONTROL, &Key::Character("f".into())),
        None
    );

    #[cfg(not(target_os = "macos"))]
    {
        let f5: Key = Key::Named(NamedKey::F5);
        assert_eq!(reload_shortcut(ModifiersState::empty(), &f5), Some(false));
        assert_eq!(reload_shortcut(ModifiersState::CONTROL, &f5), Some(true));
        assert_eq!(reload_shortcut(ModifiersState::SHIFT, &f5), Some(true));
        assert_eq!(
            reload_shortcut(ModifiersState::CONTROL | ModifiersState::ALT, &f5),
            None
        );
    }
}

#[test]
fn quit_shortcut_requires_primary_modifier_without_other_modifiers() {
    let q: Key = Key::Character("q".into());
    let upper_q: Key = Key::Character("Q".into());

    assert!(is_quit_shortcut(ModifiersState::CONTROL, &q));
    assert!(is_quit_shortcut(ModifiersState::SUPER, &upper_q));
    assert!(!is_quit_shortcut(ModifiersState::empty(), &q));
    assert!(!is_quit_shortcut(ModifiersState::SHIFT, &q));
    assert!(!is_quit_shortcut(
        ModifiersState::SUPER | ModifiersState::SHIFT,
        &q
    ));
    assert!(!is_quit_shortcut(
        ModifiersState::SUPER | ModifiersState::ALT,
        &q
    ));
    assert!(!is_quit_shortcut(
        ModifiersState::CONTROL,
        &Key::Character("w".into())
    ));
}

#[test]
fn pointer_over_page_requires_content_below_the_top_hud() {
    assert!(pointer_is_over_page(300.0, 50.0, 1.0, true));
    assert!(!pointer_is_over_page(
        300.0,
        TOP_HUD_HEIGHT as f64 - 1.0,
        1.0,
        true
    ));
    assert!(!pointer_is_over_page(100.0, 50.0, 1.0, true));
    assert!(pointer_is_over_page(100.0, 50.0, 1.0, false));
    assert!(pointer_is_over_page(600.0, 100.0, 2.0, true));
    assert!(!pointer_is_over_page(400.0, 100.0, 2.0, true));
    assert!(!pointer_is_over_page(300.0, 50.0, 0.0, true));
    assert!(!pointer_is_over_page(300.0, 50.0, f64::NAN, true));
}

#[test]
fn layout_derives_page_and_docked_devtools_rects() {
    let (page, devtools) = compute_layout(2560, 1600, 2.0, true, DEVTOOLS_DEFAULT_HEIGHT, false);
    assert_eq!(page.x, 208);
    assert_eq!(page.y, TOP_HUD_HEIGHT as u32);
    assert_eq!(page.width, 1280 - 208);
    assert_eq!(page.height, 800 - TOP_HUD_HEIGHT as u32);
    assert_eq!(devtools.x, 208);
    assert_eq!(devtools.y, 800 - DEVTOOLS_DEFAULT_HEIGHT as u32 + 32);
    assert_eq!(devtools.width, 1280 - 208);
    assert_eq!(devtools.height, DEVTOOLS_DEFAULT_HEIGHT as u32 - 32);
    assert_eq!(devtools.scale_factor, 2.0);

    let (open_page, open_devtools) =
        compute_layout(2560, 1600, 2.0, true, DEVTOOLS_DEFAULT_HEIGHT, true);
    assert_eq!(
        open_page.height,
        800 - TOP_HUD_HEIGHT as u32 - DEVTOOLS_DEFAULT_HEIGHT as u32
    );
    assert_eq!(open_devtools, devtools);

    let (collapsed, _) = compute_layout(1280, 800, 1.0, false, DEVTOOLS_DEFAULT_HEIGHT, false);
    assert_eq!(collapsed.x, 44);
    assert_eq!(collapsed.width, 1280 - 44);
    assert_eq!(collapsed.height, 800 - TOP_HUD_HEIGHT as u32);
}

#[test]
fn layout_saturates_in_small_windows() {
    let (page, devtools) = compute_layout(200, 100, 1.0, true, 500.0, true);
    assert_eq!(page.x, 200);
    assert_eq!(page.width, 0);
    assert_eq!(page.y, TOP_HUD_HEIGHT as u32);
    assert_eq!(page.height, 0);
    let (_, closed_devtools) = compute_layout(200, 100, 1.0, true, 500.0, false);
    assert_eq!(closed_devtools.width, 0);
    assert!(closed_devtools.y <= 100);
    assert!(closed_devtools.height <= 100);

    let (_, short) = compute_layout(1280, 40, 1.0, true, 500.0, false);
    assert_eq!(short.y, 40);
    assert_eq!(short.height, 0);
    assert_eq!(devtools.scale_factor, 1.0);
}

#[test]
fn pointer_past_rail_uses_logical_rail_width() {
    // The rail width is logical points, scaled to physical pixels.
    let expanded_physical = f64::from(rail_width(true)) * 2.0;
    assert!(!pointer_is_past_rail(expanded_physical - 1.0, 2.0, true));
    assert!(pointer_is_past_rail(expanded_physical, 2.0, true));

    let collapsed_physical = f64::from(rail_width(false));
    assert!(!pointer_is_past_rail(collapsed_physical - 1.0, 1.0, false));
    assert!(pointer_is_past_rail(collapsed_physical, 1.0, false));

    // Invalid scale factors must not clear tooltips spuriously.
    assert!(!pointer_is_past_rail(1_000.0, 0.0, true));
}

#[test]
fn overlay_position_uses_content_origin_and_pixel_scale() {
    let position = overlay_screen_position(PhysicalPosition::new(100, 40), (188.0, 174.0), 2.0);
    assert_eq!((position.x, position.y), (476, 388));

    let position = overlay_screen_position(PhysicalPosition::new(100, 40), (52.0, 120.5), 1.0);
    assert_eq!((position.x, position.y), (152, 161));
}

#[test]
fn overlay_position_follows_secondary_display_origins() {
    // Displays to the left/above the primary display use negative physical
    // coordinates; the overlay must preserve those, not clamp to zero.
    let position = overlay_screen_position(PhysicalPosition::new(-1920, -1080), (0.0, 0.0), 2.0);
    assert_eq!((position.x, position.y), (-1920, -1080));

    let position = overlay_screen_position(PhysicalPosition::new(-1920, -1080), (100.0, 50.0), 2.0);
    assert_eq!((position.x, position.y), (-1720, -980));
}

#[cfg(target_os = "macos")]
#[test]
fn native_monitor_captures_settings_shortcuts_while_page_has_focus() {
    let cmd = Flags::Command;
    assert_eq!(
        shortcut_from_parts(',', 0x2B, cmd),
        Some(BrowserShortcut::OpenSettings)
    );
    assert_eq!(
        shortcut_from_parts('.', 0x2F, cmd),
        Some(BrowserShortcut::OpenSettings)
    );
    assert_eq!(
        shortcut_from_parts('<', 0x2B, cmd | Flags::Shift),
        None,
        "Shift+Cmd+, is not a shell shortcut"
    );
    assert_eq!(
        shortcut_from_parts('a', 0x00, Flags::empty()),
        None,
        "plain typing must pass through to the page"
    );
}

#[cfg(target_os = "macos")]
#[test]
fn native_monitor_maps_all_shell_shortcuts() {
    let cmd = Flags::Command;
    let shift = Flags::Shift;
    assert_eq!(
        shortcut_from_parts('t', 0x11, cmd),
        Some(BrowserShortcut::NewTab)
    );
    assert_eq!(
        shortcut_from_parts('w', 0x13, cmd),
        Some(BrowserShortcut::CloseTab)
    );
    assert_eq!(
        shortcut_from_parts('l', 0x25, cmd),
        Some(BrowserShortcut::OpenCommandPalette)
    );
    assert_eq!(
        shortcut_from_parts('f', 0x03, cmd),
        Some(BrowserShortcut::FindInPage)
    );
    assert_eq!(shortcut_from_parts('f', 0x03, cmd | shift), None);
    assert_eq!(
        shortcut_from_parts('p', 0x13, cmd),
        Some(BrowserShortcut::Print)
    );
    assert_eq!(shortcut_from_parts('p', 0x13, cmd | shift), None);
    assert_eq!(
        shortcut_from_parts('r', 0x0F, cmd),
        Some(BrowserShortcut::ReloadPage {
            ignore_cache: false
        })
    );
    assert_eq!(
        shortcut_from_parts('r', 0x0F, cmd | shift),
        Some(BrowserShortcut::ReloadPage { ignore_cache: true })
    );
    assert_eq!(
        shortcut_from_parts('j', 0x26, cmd),
        Some(BrowserShortcut::OpenDownloads)
    );
    assert_eq!(
        shortcut_from_parts('y', 0x10, cmd),
        Some(BrowserShortcut::OpenHistory)
    );
    assert_eq!(shortcut_from_parts('y', 0x10, cmd | shift), None);
    assert_eq!(
        shortcut_from_parts('t', 0x11, cmd | shift),
        Some(BrowserShortcut::ReopenClosedTab)
    );
    assert_eq!(
        shortcut_from_parts('n', 0x12, cmd | shift),
        Some(BrowserShortcut::NewPrivateWindow)
    );
    // The monitor lowercases charactersIgnoringModifiers before classifying,
    // so Shift+N arrives here as 'n'.
    assert_eq!(
        shortcut_from_parts('n', 0x12, cmd | shift),
        Some(BrowserShortcut::NewPrivateWindow)
    );
    assert_eq!(shortcut_from_parts('n', 0x12, cmd), None);
    assert_eq!(
        shortcut_from_parts('\0', 0x58, cmd),
        Some(BrowserShortcut::OpenDevTools)
    );
    assert_eq!(
        shortcut_from_parts('q', 0x0C, cmd),
        Some(BrowserShortcut::Quit)
    );
    assert_eq!(
        shortcut_from_parts('q', 0x0C, cmd | shift),
        None,
        "Shift+Cmd+Q must not quit"
    );
    assert_eq!(
        shortcut_from_parts('c', 0x08, cmd | shift),
        Some(BrowserShortcut::CopyUrl)
    );
    assert_eq!(
        shortcut_from_parts('c', 0x08, cmd),
        None,
        "plain Cmd+C must keep copying the page selection"
    );
}

#[test]
fn notification_card_size_follows_the_display_scale_factor() {
    assert_eq!(effective_scale_factor(2.0), 2.0);
    assert_eq!(effective_scale_factor(0.0), 1.0);
    assert_eq!(effective_scale_factor(f64::NAN), 1.0);

    assert_eq!(
        web_notification_physical_size(1.0),
        PhysicalSize::new(368, 122)
    );
    assert_eq!(
        web_notification_physical_size(1.5),
        PhysicalSize::new(552, 183)
    );
    assert_eq!(
        web_notification_physical_size(2.0),
        PhysicalSize::new(736, 244)
    );
    assert_eq!(
        web_notification_physical_size(f64::NAN),
        PhysicalSize::new(368, 122)
    );
}

#[test]
fn runtime_data_dir_uses_dev_target_only_for_executables_inside_it() {
    let fixture = std::env::temp_dir().join("kasumi-runtime-fixture");
    let dev_dir = fixture.join("target");
    let dev_exe = dev_dir.join("debug").join("kasumi-browser");
    let home = fixture.join("home");
    let home_text = home.to_string_lossy().into_owned();
    assert_eq!(
        resolve_runtime_data_dir(&dev_exe, &dev_dir, RuntimePlatform::MacOs, |_| Some(
            home_text.clone()
        )),
        Some(dev_dir.clone())
    );

    // A copied/installed executable outside the repo target directory must
    // use per-user data even though the repo target/ exists on this machine.
    let installed_exe = fixture.join("Applications/kasumi-browser");
    assert_eq!(
        resolve_runtime_data_dir(&installed_exe, &dev_dir, RuntimePlatform::MacOs, |name| {
            (name == "HOME").then(|| home_text.clone())
        }),
        Some(
            home.join("Library")
                .join("Application Support")
                .join("KasumiBrowser")
        )
    );
}

#[test]
fn runtime_data_dir_resolves_per_os_locations_and_env_fallbacks() {
    let fixture = std::env::temp_dir().join("kasumi-runtime-fixture");
    let dev_dir = fixture.join("target");
    let installed_exe = fixture.join("installed/kasumi-browser");
    let local = fixture.join("AppData/Local");
    let roaming = fixture.join("AppData/Roaming");
    let home = fixture.join("home");
    let xdg = fixture.join("data");
    let local_text = local.to_string_lossy().into_owned();
    let roaming_text = roaming.to_string_lossy().into_owned();
    let home_text = home.to_string_lossy().into_owned();
    let xdg_text = xdg.to_string_lossy().into_owned();

    assert_eq!(
        resolve_runtime_data_dir(&installed_exe, &dev_dir, RuntimePlatform::Windows, |name| {
            match name {
                "LOCALAPPDATA" => Some(local_text.clone()),
                "APPDATA" => Some(roaming_text.clone()),
                _ => None,
            }
        }),
        Some(local.join("KasumiBrowser"))
    );
    assert_eq!(
        resolve_runtime_data_dir(&installed_exe, &dev_dir, RuntimePlatform::Windows, |name| {
            (name == "APPDATA").then(|| roaming_text.clone())
        }),
        Some(roaming.join("KasumiBrowser"))
    );
    assert_eq!(
        resolve_runtime_data_dir(&installed_exe, &dev_dir, RuntimePlatform::Linux, |name| {
            match name {
                "XDG_DATA_HOME" => Some(xdg_text.clone()),
                "HOME" => Some(home_text.clone()),
                _ => None,
            }
        }),
        Some(xdg.join("KasumiBrowser"))
    );
    assert_eq!(
        resolve_runtime_data_dir(&installed_exe, &dev_dir, RuntimePlatform::Linux, |name| {
            (name == "HOME").then(|| home_text.clone())
        }),
        Some(home.join(".local").join("share").join("KasumiBrowser"))
    );
}

#[test]
fn runtime_data_dir_falls_back_to_temp_dir_when_env_is_missing() {
    let fixture = std::env::temp_dir().join("kasumi-runtime-fixture");
    let dev_dir = fixture.join("target");
    let installed_exe = fixture.join("installed/kasumi-browser");
    for platform in [
        RuntimePlatform::Windows,
        RuntimePlatform::MacOs,
        RuntimePlatform::Linux,
    ] {
        assert_eq!(
            resolve_runtime_data_dir(&installed_exe, &dev_dir, platform, |_| None),
            None
        );
        assert_eq!(
            resolve_runtime_data_dir(&installed_exe, &dev_dir, platform, |_| Some(
                "   ".to_string()
            )),
            None
        );
        assert_eq!(
            resolve_runtime_data_dir(&installed_exe, &dev_dir, platform, |_| Some(
                "relative/home".to_string()
            )),
            None
        );
    }
}

#[test]
fn windows_download_open_uses_full_explorer_path_and_single_argv() {
    assert_eq!(
        windows_explorer_program(Some("D:\\Windows\\")),
        "D:\\Windows\\explorer.exe"
    );
    assert_eq!(windows_explorer_program(None), "C:\\Windows\\explorer.exe");
    let malicious = "C:\\Users\\me\\Downloads\\a&calc;b.txt";
    let open = download_open_launch(
        malicious,
        false,
        RuntimePlatform::Windows,
        Some("C:\\Windows"),
    );
    assert_eq!(open.program, "C:\\Windows\\explorer.exe");
    assert_eq!(open.args, vec![malicious.to_string()]);
    assert!(!open.program.eq_ignore_ascii_case("cmd"));
    let reveal = download_open_launch(
        malicious,
        true,
        RuntimePlatform::Windows,
        Some("C:\\Windows"),
    );
    assert_eq!(reveal.args, vec![format!("/select,{malicious}")]);
    let mac = download_open_launch("/tmp/a b.txt", true, RuntimePlatform::MacOs, None);
    assert_eq!(mac.program, "open");
    assert_eq!(mac.args, vec!["-R".to_string(), "/tmp/a b.txt".to_string()]);
    let linux = download_open_launch("/tmp/dir/a.txt", true, RuntimePlatform::Linux, None);
    assert_eq!(linux.program, "xdg-open");
    assert_eq!(linux.args, vec!["/tmp/dir".to_string()]);
}

#[test]
fn windows_system_root_rejects_relative_or_malformed_paths() {
    assert!(!valid_windows_system_root("Windows"));
    assert!(!valid_windows_system_root("relative\\Windows"));
    assert!(!valid_windows_system_root("C:Windows"));
    assert!(!valid_windows_system_root("\\Windows"));
    assert!(!valid_windows_system_root("C:\\Windows\\..\\evil"));
    assert!(!valid_windows_system_root("\\\\?\\C:\\Windows"));
    assert!(valid_windows_system_root("C:\\Windows"));
    assert!(valid_windows_system_root("D:/Windows"));
    assert!(valid_windows_system_root("\\\\server\\share\\Windows"));
    assert_eq!(
        windows_explorer_program(Some("relative\\Windows")),
        "C:\\Windows\\explorer.exe"
    );
    assert_eq!(
        windows_explorer_program(Some("C:Windows")),
        "C:\\Windows\\explorer.exe"
    );
    assert_eq!(
        windows_explorer_program(Some("\\\\server\\share\\Windows")),
        "\\\\server\\share\\Windows\\explorer.exe"
    );
}

#[test]
fn prepare_runtime_data_dir_falls_back_when_resolved_path_is_unusable() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let base = std::env::temp_dir().join(format!(
        "kasumi-runtime-fallback-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&base).expect("fixture dir");
    let blocker = base.join("not-a-directory");
    std::fs::write(&blocker, b"block").expect("seed blocker file");
    let fallback_path = base.join("fallback");
    let result =
        prepare_runtime_data_dir(Some(blocker.join("child")), || Ok(fallback_path.clone()));
    assert_eq!(result, Ok(fallback_path));
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn runtime_data_dir_fallback_is_cached_including_errors() {
    let fixture = std::env::temp_dir().join("kasumi-runtime-cache-fixture");
    let cell = std::sync::OnceLock::new();
    let mut calls = 0;
    let first = cached_runtime_data_dir(&cell, || {
        calls += 1;
        prepare_runtime_data_dir(None, || Ok(fixture.join("fallback")))
    });
    let second = cached_runtime_data_dir(&cell, || {
        calls += 1;
        Ok(fixture.join("different"))
    });
    assert_eq!(first, Ok(fixture.join("fallback")));
    assert_eq!(second, first);
    assert_eq!(calls, 1);

    let error_cell = std::sync::OnceLock::new();
    let mut error_calls = 0;
    for _ in 0..2 {
        let result = cached_runtime_data_dir(&error_cell, || {
            error_calls += 1;
            Err("fallback unavailable".to_string())
        });
        assert_eq!(result, Err("fallback unavailable".to_string()));
    }
    assert_eq!(error_calls, 1);

    // The process-wide resolver is cached too: repeated callers (CEF
    // cache setup and resumed DB path) observe the same result.
    assert_eq!(runtime_data_dir(), runtime_data_dir());
}

#[test]
fn shutdown_request_ignores_late_ui_actions() {
    let mut handler = super::KasumiBrowserHandler::new();
    handler.shutdown_requested = true;
    handler.needs_redraw = false;
    handler.handle_ui_actions(vec![crate::events::UiAction::SetRailExpanded(false)]);
    handler.handle_browser_shortcut(BrowserShortcut::OpenDownloads);
    assert!(!handler.needs_redraw);
}

#[test]
fn apply_preferences_normalizes_and_updates_chrome_state_without_storage() {
    let mut handler = super::KasumiBrowserHandler::new();
    let preferences = BrowserPreferences {
        rail_expanded: false,
        download_directory: "relative/downloads".to_string(),
        idle_timeout_minutes: 1,
        ..BrowserPreferences::default()
    };
    handler.apply_preferences(preferences);
    assert!(!handler.chrome_state.preferences.rail_expanded);
    assert!(handler
        .chrome_state
        .preferences
        .download_directory
        .is_empty());
    assert_eq!(handler.chrome_state.preferences.idle_timeout_minutes, 1);
}

#[test]
fn loop_deadline_takes_earlier_of_repaint_and_watchdog() {
    let now = Instant::now();
    let watchdog = now + Duration::from_secs(1);
    let repaint = now + Duration::from_millis(50);
    assert_eq!(
        next_loop_deadline(now, Some(repaint), None, None, watchdog),
        repaint
    );
    assert_eq!(
        next_loop_deadline(now, None, None, None, watchdog),
        watchdog
    );
    assert_eq!(
        next_loop_deadline(
            now,
            Some(now + Duration::from_secs(5)),
            None,
            None,
            watchdog
        ),
        watchdog
    );
    assert_eq!(
        next_loop_deadline(
            now,
            Some(now - Duration::from_secs(1)),
            None,
            None,
            watchdog
        ),
        now
    );
}

#[test]
fn loop_deadline_includes_bounded_surface_retry_deadline() {
    let now = Instant::now();
    let watchdog = now + Duration::from_secs(1);
    let repaint = now + Duration::from_millis(500);
    let retry = now + Duration::from_millis(50);
    // Earlier surface retry wakes the Windows WaitUntil loop.
    assert_eq!(
        next_loop_deadline(now, Some(repaint), Some(retry), None, watchdog),
        retry
    );
    assert_eq!(
        next_loop_deadline(now, None, Some(retry), None, watchdog),
        retry
    );
    // A later surface retry does not delay an earlier repaint/watchdog wake.
    assert_eq!(
        next_loop_deadline(
            now,
            Some(repaint),
            Some(now + Duration::from_secs(5)),
            None,
            watchdog
        ),
        repaint
    );
    assert_eq!(
        next_loop_deadline(
            now,
            None,
            Some(now + Duration::from_secs(5)),
            None,
            watchdog
        ),
        watchdog
    );
    // Overdue retry deadlines are clamped to now, never scheduled in the past.
    assert_eq!(
        next_loop_deadline(
            now,
            None,
            Some(now - Duration::from_secs(1)),
            None,
            watchdog
        ),
        now
    );
}

#[test]
fn loop_deadline_includes_chrome_keepalive_deadline() {
    let now = Instant::now();
    let watchdog = now + Duration::from_secs(5);
    let keepalive = now + Duration::from_secs(1);
    let repaint = now + Duration::from_millis(500);
    // A pending keepalive wakes the Windows WaitUntil loop when it is earliest.
    assert_eq!(
        next_loop_deadline(now, None, None, Some(keepalive), watchdog),
        keepalive
    );
    assert_eq!(
        next_loop_deadline(now, Some(repaint), Some(now), Some(keepalive), watchdog),
        now
    );
    assert!(
        should_request_windows_redraw(false, true),
        "a due chrome keepalive must request an idle Windows redraw"
    );
    assert!(!should_request_windows_redraw(false, false));
    assert!(should_request_windows_redraw(true, false));
    assert!(should_request_windows_redraw(true, true));
}

#[test]
fn due_surface_retry_sets_redraw_needed_for_windows_wait_until() {
    let mut redraw_needed = false;
    note_due_chrome_redraw(&mut redraw_needed, false, false);
    assert!(!redraw_needed);

    // A due surface retry requests another redraw even when no repaint is due.
    note_due_chrome_redraw(&mut redraw_needed, false, true);
    assert!(redraw_needed);

    let mut already_needed = true;
    note_due_chrome_redraw(&mut already_needed, false, false);
    assert!(already_needed);
}

struct FakeChromeWake {
    repaint_due: bool,
    surface_retry_due: bool,
    keepalive_due: bool,
    repaint_deadline: Option<Instant>,
    surface_retry_deadline: Option<Instant>,
    keepalive_deadline: Option<Instant>,
    calls: Vec<&'static str>,
    last_now: Option<Instant>,
}

impl FakeChromeWake {
    fn new() -> Self {
        Self {
            repaint_due: false,
            surface_retry_due: false,
            keepalive_due: false,
            repaint_deadline: None,
            surface_retry_deadline: None,
            keepalive_deadline: None,
            calls: Vec::new(),
            last_now: None,
        }
    }
}

impl ChromeWakeSchedule for FakeChromeWake {
    fn take_due_repaint_wake(&mut self, now: Instant) -> bool {
        self.calls.push("take_due_repaint");
        self.last_now = Some(now);
        self.repaint_due
    }

    fn take_due_surface_retry_wake(&mut self, now: Instant) -> bool {
        self.calls.push("take_due_surface_retry");
        self.last_now = Some(now);
        self.surface_retry_due
    }

    fn next_repaint_wake_deadline(&self) -> Option<Instant> {
        self.repaint_deadline
    }

    fn next_surface_retry_wake_deadline(&self) -> Option<Instant> {
        self.surface_retry_deadline
    }

    fn next_keepalive_wake_deadline(&self) -> Option<Instant> {
        self.keepalive_deadline
    }

    fn chrome_keepalive_due(&self, now: Instant) -> bool {
        self.keepalive_due || self.keepalive_deadline.is_some_and(|due| now >= due)
    }
}

#[test]
fn about_to_wait_due_surface_retry_folds_into_redraw_needed() {
    let now = Instant::now();
    let mut chrome = FakeChromeWake::new();
    let mut redraw_needed = false;
    apply_due_chrome_wake(&mut redraw_needed, &mut chrome, now);
    assert!(!redraw_needed);
    assert_eq!(
        chrome.calls,
        vec!["take_due_repaint", "take_due_surface_retry"]
    );
    assert_eq!(chrome.last_now, Some(now));

    let mut chrome = FakeChromeWake::new();
    chrome.surface_retry_due = true;
    let mut redraw_needed = false;
    apply_due_chrome_wake(&mut redraw_needed, &mut chrome, now);
    assert!(redraw_needed);
    assert_eq!(
        chrome.calls,
        vec!["take_due_repaint", "take_due_surface_retry"]
    );
}

#[test]
fn windows_wait_deadline_uses_chrome_next_surface_retry_deadline() {
    let now = Instant::now();
    let watchdog = now + Duration::from_secs(1);
    let repaint = now + Duration::from_millis(500);
    let retry = now + Duration::from_millis(50);
    let mut chrome = FakeChromeWake::new();

    chrome.surface_retry_deadline = Some(retry);
    assert_eq!(chrome_wait_deadline(now, Some(&chrome), watchdog), retry);

    chrome.repaint_deadline = Some(repaint);
    assert_eq!(chrome_wait_deadline(now, Some(&chrome), watchdog), retry);

    chrome.surface_retry_deadline = None;
    assert_eq!(chrome_wait_deadline(now, Some(&chrome), watchdog), repaint);

    let keepalive = now + Duration::from_millis(100);
    chrome.keepalive_deadline = Some(keepalive);
    assert_eq!(
        chrome_wait_deadline(now, Some(&chrome), watchdog),
        keepalive
    );
    assert!(!chrome.chrome_keepalive_due(now + Duration::from_millis(99)));
    assert!(chrome.chrome_keepalive_due(keepalive));

    assert_eq!(
        chrome_wait_deadline::<FakeChromeWake>(now, None, watchdog),
        watchdog
    );
}

#[test]
fn about_to_wait_wiring_uses_chrome_surface_retry_helpers() {
    // Windows checkouts may normalize line endings to CRLF; match the source
    // structure against a normalized copy so the wiring assertions are
    // platform-independent.
    let normalized = include_str!("lib.rs").replace("\r\n", "\n");
    let source = normalized.as_str();
    let about_start = source
        .find("fn about_to_wait")
        .expect("about_to_wait definition");
    let about = &source[about_start..];
    let about_end = about
        .find("\n}\n\n/// Chrome deadline hooks")
        .expect("about_to_wait end");
    let about = &about[..about_end];
    assert!(
        about.contains("bounded surface-retry deadline"),
        "Windows wait comment must mention the bounded surface-retry deadline"
    );
    assert!(
        about.contains("apply_due_chrome_wake(") && about.contains("&mut redraw_needed"),
        "about_to_wait must consume due surface retries into redraw_needed"
    );
    assert!(
        about.contains("chrome_wait_deadline(") && about.contains("self.chrome.as_ref()"),
        "Windows about_to_wait must derive its deadline from the chrome wake deadlines"
    );
    assert!(
        about.contains("ControlFlow::WaitUntil(deadline)"),
        "Windows about_to_wait must apply the computed WaitUntil deadline"
    );
    assert!(
        about.contains("chrome_keepalive_due(now)")
            && about.contains("should_request_windows_redraw(redraw_needed, chrome_keepalive_due)"),
        "Windows about_to_wait must request idle keepalive redraws"
    );

    let helpers_start = source
        .find("fn apply_due_chrome_wake")
        .expect("apply_due_chrome_wake helper");
    let helpers_end = source
        .find("fn note_due_chrome_redraw")
        .expect("note_due_chrome_redraw helper");
    let helpers = &source[helpers_start..helpers_end];
    for needle in [
        "chrome.take_due_repaint_wake(now)",
        "chrome.take_due_surface_retry_wake(now)",
        "note_due_chrome_redraw(redraw_needed, repaint_due, surface_retry_due)",
        "chrome.next_repaint_wake_deadline()",
        "chrome.next_surface_retry_wake_deadline()",
        "chrome.next_keepalive_wake_deadline()",
        "next_loop_deadline(",
    ] {
        assert!(
            helpers.contains(needle),
            "chrome wake helpers missing wiring {needle:?}"
        );
    }
}

#[test]
fn shutdown_poll_deadline_waits_sixteen_milliseconds() {
    let now = Instant::now();
    assert_eq!(shutdown_poll_deadline(now), now + Duration::from_millis(16));
}

#[test]
fn software_adapters_are_detected_for_animation_throttling() {
    assert!(is_software_adapter(
        wgpu::DeviceType::Cpu,
        "Microsoft Basic Render Driver"
    ));
    assert!(is_software_adapter(
        wgpu::DeviceType::Other,
        "ANGLE (Google, Vulkan 1.3 SwiftShader)"
    ));
    assert!(is_software_adapter(
        wgpu::DeviceType::VirtualGpu,
        "llvmpipe"
    ));
    assert!(!is_software_adapter(
        wgpu::DeviceType::DiscreteGpu,
        "NVIDIA GeForce RTX 4070"
    ));
    assert!(!is_software_adapter(
        wgpu::DeviceType::IntegratedGpu,
        "Apple M3"
    ));
}

#[test]
fn startup_failure_marks_handler_for_teardown_and_nonzero_exit() {
    let mut handler = super::KasumiBrowserHandler::new();
    assert_eq!(handler.exit_status(), 0);
    handler.fail_startup("simulated wgpu failure");
    assert!(handler.startup_failed);
    assert!(handler.shutdown_requested);
    assert!(handler.needs_redraw);
    assert_eq!(handler.exit_status(), 1);
}

#[test]
fn windows_sandbox_info_validation_fails_closed_on_null_for_windows() {
    let mut marker = 0u8;
    let non_null = &mut marker as *mut u8;

    assert!(super::validate_windows_sandbox_info_for(true, std::ptr::null_mut()).is_err());
    assert!(super::validate_windows_sandbox_info_for(true, non_null).is_ok());
    assert!(super::validate_windows_sandbox_info_for(false, std::ptr::null_mut()).is_ok());
    assert!(super::validate_windows_sandbox_info_for(false, non_null).is_ok());

    if cfg!(target_os = "windows") {
        assert!(super::validate_windows_sandbox_info(std::ptr::null_mut()).is_err());
    } else {
        assert!(super::validate_windows_sandbox_info(std::ptr::null_mut()).is_ok());
    }
    assert!(super::validate_windows_sandbox_info(non_null).is_ok());
}

#[test]
fn fatal_startup_log_appends_under_runtime_data_dir() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let fixture = std::env::temp_dir().join(format!(
        "kasumi-fatal-startup-log-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&fixture).expect("seed fatal log fixture");

    super::append_fatal_startup_log(&fixture, "missing sandbox_info")
        .expect("write fatal startup log");
    super::append_fatal_startup_log(&fixture, "CEF initialization failed")
        .expect("append fatal startup log");

    let log_path = fixture.join(super::FATAL_STARTUP_LOG_FILE);
    let contents = std::fs::read_to_string(&log_path).expect("read fatal startup log");
    assert_eq!(
        contents.lines().collect::<Vec<_>>(),
        vec!["missing sandbox_info", "CEF initialization failed"]
    );

    // Persistence is best effort: a missing runtime data directory is an error
    // and must not be created or recurse into logging.
    let missing = fixture.join("missing");
    assert!(super::append_fatal_startup_log(&missing, "x").is_err());
    assert!(!missing.exists());

    let _ = std::fs::remove_dir_all(&fixture);
}

#[test]
fn workspace_profile_root_is_the_single_cache_profile_parent() {
    let data_dir = std::path::PathBuf::from("/tmp/kasumi-profile-data");
    let profile_root = super::workspace_profile_root(&data_dir);
    assert_eq!(profile_root, data_dir.join("cache"));
    // Context profile paths are direct children of this root.
    assert_eq!(
        profile_root.join("shared").parent(),
        Some(profile_root.as_path())
    );
    let lib = include_str!("lib.rs");
    let prepare_pos = lib
        .find("prepare_workspace_profile_root(&data_dir)")
        .expect("run prepares profile root before CEF initialization");
    let def_pos = lib
        .find("fn prepare_workspace_profile_root(")
        .expect("profile root preparation helper is defined");
    assert!(lib.contains("migrate_legacy_workspace_layout("));
    let init_pos = lib.find("cef::initialize(").expect("initialize call");
    assert!(
        def_pos < prepare_pos && prepare_pos < init_pos,
        "legacy profile migration must run before cef::initialize"
    );
    assert!(
        !lib.contains("data_dir.join(\"cache\").join(\"workspaces\")"),
        "nested legacy workspace profile root must not remain"
    );
}

#[cfg(debug_assertions)]
#[test]
fn debug_data_dir_override_is_validated_and_absolute_only() {
    let fixture =
        std::env::temp_dir().join(format!("kasumi-debug-data-dir-{}", std::process::id()));
    let fixture_text = fixture.to_string_lossy().into_owned();
    assert_eq!(
        super::debug_data_dir_override(
            |name| (name == "KASUMI_DATA_DIR").then(|| fixture_text.clone())
        ),
        Some(fixture.clone())
    );
    for invalid in [
        "",
        "   ",
        "relative/data",
        "/tmp/bad\0path",
        &"x".repeat(5000),
    ] {
        assert_eq!(
            super::debug_data_dir_override(|name| {
                (name == "KASUMI_DATA_DIR").then(|| invalid.to_string())
            }),
            None,
            "override accepted invalid value {invalid:?}"
        );
    }
    assert_eq!(
        super::debug_data_dir_override(|_| None),
        None,
        "missing override must fall through to the normal resolver"
    );
    #[cfg(unix)]
    {
        let base =
            super::create_private_temp_dir("kasumi-debug-data-symlink").expect("fixture base");
        let link = base.join("link");
        std::os::unix::fs::symlink(&base, &link).expect("data symlink");
        let link_text = link.to_string_lossy().into_owned();
        assert_eq!(
            super::debug_data_dir_override(|name| {
                (name == "KASUMI_DATA_DIR").then(|| link_text.clone())
            }),
            None,
            "symlinked debug override must be rejected"
        );
        let _ = std::fs::remove_dir_all(&base);
    }
}

#[test]
fn fatal_startup_log_is_private_bounded_and_refuses_symlinks() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let fixture = std::env::temp_dir().join(format!(
        "kasumi-fatal-log-hardening-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&fixture).expect("fixture");
    let log_path = fixture.join(super::FATAL_STARTUP_LOG_FILE);

    let oversized = "é".repeat(4000);
    super::append_fatal_startup_log(&fixture, &oversized).expect("append bounded log");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&log_path)
            .expect("log metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "fatal startup log must be owner-only");
    }
    let contents = std::fs::read_to_string(&log_path).expect("log readable");
    let line = contents.lines().next().expect("bounded line");
    assert_eq!(
        line.chars().count(),
        2048,
        "message must be bounded to 2048 chars"
    );
    assert!(line.starts_with('é'));

    #[cfg(unix)]
    {
        let log = fixture.join("target.log");
        std::fs::write(&log, b"untouched").expect("symlink target");
        std::fs::remove_file(&log_path).expect("remove real log");
        std::os::unix::fs::symlink(&log, &log_path).expect("symlink log");
        assert!(
            super::append_fatal_startup_log(&fixture, "must not follow").is_err(),
            "symlinked fatal log must be refused"
        );
        assert_eq!(std::fs::read(&log).expect("target intact"), b"untouched");
        std::fs::remove_file(&log_path).expect("remove symlink");
    }
    let _ = std::fs::remove_dir_all(&fixture);
}

#[test]
fn cef_entry_points_receive_windows_sandbox_info_after_validation() {
    let lib = include_str!("lib.rs");
    let validate_pos = lib
        .find("validate_windows_sandbox_info(windows_sandbox_info)")
        .expect("run validates Windows sandbox info");
    let execute_pos = lib
        .find("cef::execute_process(")
        .expect("execute_process call");
    let init_pos = lib.find("cef::initialize(").expect("initialize call");
    assert!(
        validate_pos < execute_pos,
        "sandbox_info must be validated before execute_process"
    );
    assert!(
        execute_pos < init_pos,
        "execute_process must run before initialize"
    );

    for (name, pos) in [("execute_process", execute_pos), ("initialize", init_pos)] {
        let tail = &lib[pos..];
        let call_end = tail
            .find(");")
            .map(|offset| offset + 2)
            .unwrap_or(tail.len());
        let call = &tail[..call_end];
        assert!(
            call.contains("windows_sandbox_info"),
            "{name} must receive the bootstrap windows_sandbox_info"
        );
        assert!(
            !call.contains("null_mut"),
            "{name} must not receive a null sandbox pointer"
        );
    }

    // The subprocess fork trap stays intact: execute_process runs before winit.
    let winit_pos = lib
        .find("EventLoop::<KasumiEvent>::with_user_event()")
        .expect("winit event loop creation");
    assert!(execute_pos < winit_pos);
}

#[test]
fn windows_entry_exports_run_win_main_and_forwards_sandbox_info() {
    let entry = include_str!("windows_entry.rs");
    assert!(entry.contains("#[no_mangle]"));
    assert!(entry.contains("pub extern \"system\" fn RunWinMain("));
    assert!(entry.contains("sandbox_info: *mut c_void"));
    assert!(entry.contains("crate::run(sandbox_info.cast::<u8>())"));

    let lib = include_str!("lib.rs");
    assert!(lib.contains("#[global_allocator]"));
    assert!(lib.contains("static GLOBAL: mimalloc::MiMalloc"));
    assert!(lib.contains("#[cfg(target_os = \"windows\")]"));
    assert!(lib.contains("pub mod windows_entry;"));

    let main = include_str!("main.rs");
    assert!(main.contains("kasumi_browser_client::run(std::ptr::null_mut())"));

    let cargo = include_str!("../Cargo.toml");
    assert!(cargo.contains("[lib]"));
    assert!(cargo.contains("name = \"kasumi_browser_client\""));
    assert!(cargo.contains("crate-type = [\"cdylib\", \"rlib\"]"));
}

#[test]
fn windows_overlay_activation_and_embedded_icon_cover_windows_focus() {
    assert!(super::overlay_front_allowed_for(true, false, false, true));
    assert!(!super::overlay_front_allowed_for(false, true, true, true));
    assert!(!super::overlay_front_allowed_for(false, false, false, true));
    assert!(super::overlay_front_allowed_for(false, false, true, false));
    assert!(super::overlay_front_allowed_for(false, true, false, false));
    assert!(!super::overlay_front_allowed_for(
        false, false, false, false
    ));

    let lib = include_str!("lib.rs");
    assert!(lib.contains("GetForegroundWindow"));
    assert!(lib.contains("GetWindowThreadProcessId"));
    assert!(lib.contains("process_id != 0 && process_id == std::process::id()"));
    assert!(lib.contains("cfg!(any(target_os = \"macos\", target_os = \"windows\"))"));
    assert!(lib.contains("apply_windows_window_icons(&window);"));
    assert!(lib.contains("Icon::from_resource(APP_ICON_RESOURCE_ID"));
    assert!(lib.contains("with_skip_taskbar(true)"));

    let chrome = include_str!("ui/chrome.rs");
    assert!(chrome.contains("windows_layered::WindowsLayeredTarget"));
    assert!(chrome.contains("UpdateLayeredWindow"));
    assert!(chrome.contains("WS_EX_LAYERED"));
    assert!(chrome.contains("TransparentTarget"));
}

#[cfg(target_os = "macos")]
fn cef_resolver_fixture(name: &str) -> std::path::PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "kasumi-cef-resolver-{}-{name}-{id}",
        std::process::id()
    ))
}

#[cfg(target_os = "macos")]
#[test]
fn dev_cef_framework_prefers_resolved_cef_dir_then_versioned_repo_copy() {
    const FRAMEWORK: &str = "Chromium Embedded Framework.framework";
    let fixture = cef_resolver_fixture("env");
    let repo = fixture.join("repo");
    let nested = repo
        .join(".cef/cef_macos_x86_64/158.0.7/cef_macos_x86_64")
        .join(FRAMEWORK);
    let env_dir = fixture.join("cef-from-env");
    let env_framework = env_dir.join(FRAMEWORK);
    assert!(std::fs::create_dir_all(&nested).is_ok());
    assert!(std::fs::create_dir_all(&env_framework).is_ok());

    assert_eq!(
        resolve_dev_cef_framework_dir(&repo, Some(env_dir)),
        Some(env_framework)
    );
    assert_eq!(resolve_dev_cef_framework_dir(&repo, None), Some(nested));
    let _ = std::fs::remove_dir_all(&fixture);
}

#[cfg(target_os = "macos")]
#[test]
fn dev_cef_framework_picks_highest_versioned_distribution_and_flat_fallback() {
    const FRAMEWORK: &str = "Chromium Embedded Framework.framework";
    let fixture = cef_resolver_fixture("versions");
    let repo = fixture.join("repo");
    let platform = repo.join(".cef/cef_macos_x86_64");
    let older = platform.join("158.0.7/cef_macos_x86_64").join(FRAMEWORK);
    let newer = platform.join("158.0.10/cef_macos_x86_64").join(FRAMEWORK);
    assert!(std::fs::create_dir_all(&older).is_ok());
    assert!(std::fs::create_dir_all(&newer).is_ok());
    assert_eq!(
        resolve_dev_cef_framework_dir(&repo, None),
        Some(newer.clone())
    );

    assert!(std::fs::remove_dir_all(&newer).is_ok());
    assert_eq!(
        resolve_dev_cef_framework_dir(&repo, None),
        Some(older.clone())
    );

    assert!(std::fs::remove_dir_all(platform.join("158.0.7")).is_ok());
    let flat = platform.join(FRAMEWORK);
    assert!(std::fs::create_dir_all(&flat).is_ok());
    assert_eq!(
        resolve_dev_cef_framework_dir(&repo, Some(fixture.join("missing-cef"))),
        Some(flat)
    );
    let _ = std::fs::remove_dir_all(&fixture);
}

#[cfg(target_os = "macos")]
#[test]
fn macos_sandbox_dylib_resolves_bundled_main_and_helper_paths() {
    let fixture = cef_resolver_fixture("sandbox-bundle");
    let app = fixture.join("KasumiBrowser.app");
    let framework = app.join("Contents/Frameworks/Chromium Embedded Framework.framework");
    let dylib = framework.join("Libraries/libcef_sandbox.dylib");
    assert!(std::fs::create_dir_all(dylib.parent().expect("libraries dir")).is_ok());
    assert!(std::fs::write(&dylib, b"fixture").is_ok());

    let main_exe = app.join("Contents/MacOS/kasumi-browser");
    let helper_exe = app.join(
        "Contents/Frameworks/kasumi-browser Helper (Renderer).app/Contents/MacOS/kasumi-browser Helper (Renderer)",
    );
    assert_eq!(
        resolve_macos_sandbox_dylib(&main_exe, false, None),
        Ok(dylib.clone())
    );
    assert_eq!(
        resolve_macos_sandbox_dylib(&helper_exe, true, None),
        Ok(dylib)
    );
    let _ = std::fs::remove_dir_all(&fixture);
}

#[cfg(target_os = "macos")]
#[test]
fn macos_sandbox_dylib_resolves_dev_framework_and_fails_closed() {
    let fixture = cef_resolver_fixture("sandbox-dev");
    let dev_exe = fixture.join("target/debug/kasumi-browser");
    let framework = fixture
        .join(".cef/cef_macos_x86_64/158.0.7/cef_macos_x86_64")
        .join("Chromium Embedded Framework.framework");
    let dylib = framework.join("Libraries/libcef_sandbox.dylib");
    assert!(std::fs::create_dir_all(dylib.parent().expect("libraries dir")).is_ok());
    assert!(std::fs::write(&dylib, b"fixture").is_ok());

    assert_eq!(
        resolve_macos_sandbox_dylib(&dev_exe, true, Some(&framework)),
        Ok(dylib)
    );
    assert_eq!(
        resolve_macos_sandbox_dylib(&dev_exe, false, Some(&framework)),
        Ok(framework.join("Libraries/libcef_sandbox.dylib"))
    );
    assert!(resolve_macos_sandbox_dylib(&dev_exe, true, None).is_err());

    let empty_framework = fixture.join("empty.framework");
    assert!(std::fs::create_dir_all(&empty_framework).is_ok());
    assert!(resolve_macos_sandbox_dylib(&dev_exe, true, Some(&empty_framework)).is_err());

    // A bundled executable with a missing sandbox dylib must fail even when a
    // development framework is available; there is no fallback artifact.
    let bundled_main = fixture.join("Bundle.app/Contents/MacOS/kasumi-browser");
    let bundled_helper =
        fixture.join("Bundle.app/Contents/Frameworks/Helper.app/Contents/MacOS/kasumi-browser");
    assert!(resolve_macos_sandbox_dylib(&bundled_main, false, Some(&framework)).is_err());
    assert!(resolve_macos_sandbox_dylib(&bundled_helper, true, Some(&framework)).is_err());
    let _ = std::fs::remove_dir_all(&fixture);
}

#[cfg(target_os = "macos")]
#[test]
fn macos_occlusion_neutralization_is_safe_before_cef_loads() {
    neutralize_mac_occlusion_updates();
}

#[cfg(target_os = "macos")]
#[test]
fn macos_sandbox_dylib_validation_rejects_corrupt_artifacts() {
    let fixture = cef_resolver_fixture("sandbox-corrupt");
    assert!(std::fs::create_dir_all(&fixture).is_ok());
    let corrupt = fixture.join("libcef_sandbox.dylib");
    assert!(std::fs::write(&corrupt, b"not a mach-o").is_ok());

    assert!(validate_macos_sandbox_dylib(&corrupt).is_err());
    assert!(validate_macos_sandbox_dylib(&fixture.join("missing.dylib")).is_err());
    let _ = std::fs::remove_dir_all(&fixture);
}

#[cfg(target_os = "macos")]
#[test]
fn macos_dev_framework_stages_beside_unbundled_executable() {
    let fixture = cef_resolver_fixture("dev-stage");
    let exe = fixture.join("target/release/kasumi-browser");
    let source = fixture
        .join(".cef/cef_macos_x86_64/158.0.7/cef_macos_x86_64")
        .join("Chromium Embedded Framework.framework");
    let binary = source.join("Chromium Embedded Framework");
    let dylib = source.join("Libraries/libcef_sandbox.dylib");
    assert!(std::fs::create_dir_all(dylib.parent().expect("libraries dir")).is_ok());
    assert!(std::fs::write(&binary, b"framework-v1").is_ok());
    assert!(std::fs::write(&dylib, b"dylib-v1").is_ok());

    let staged = ensure_dev_staged_framework(&exe, &source).expect("stage dev framework");
    assert_eq!(
        staged,
        fixture.join("target/release/devcef/Chromium Embedded Framework.framework")
    );
    assert_eq!(dev_staged_framework_dir(&exe), Some(staged.clone()));
    assert_eq!(
        std::fs::read(staged.join("Chromium Embedded Framework")).expect("staged binary"),
        b"framework-v1"
    );
    assert_eq!(
        std::fs::read(staged.join("Libraries/libcef_sandbox.dylib")).expect("staged dylib"),
        b"dylib-v1"
    );

    let staged_again = ensure_dev_staged_framework(&exe, &source).expect("reuse staged framework");
    assert_eq!(staged_again, staged);

    assert!(std::fs::write(&binary, b"framework-v2-updated").is_ok());
    let restaged = ensure_dev_staged_framework(&exe, &source).expect("restage updated framework");
    assert_eq!(restaged, staged);
    assert_eq!(
        std::fs::read(staged.join("Chromium Embedded Framework")).expect("restaged binary"),
        b"framework-v2-updated"
    );

    let incomplete = fixture.join("incomplete.framework");
    assert!(std::fs::create_dir_all(&incomplete).is_ok());
    assert!(
        ensure_dev_staged_framework(&fixture.join("other/kasumi-browser"), &incomplete).is_err()
    );
    let _ = std::fs::remove_dir_all(&fixture);
}

#[test]
fn linux_launch_gate_fails_closed_before_cef_initialization() {
    let lib = include_str!("lib.rs").replace("\r\n", "\n");
    let execute_pos = lib
        .find("cef::execute_process(")
        .expect("execute_process call");
    let gate_pos = lib
        .find("linux_sandbox::linux_support_gate()")
        .expect("Linux launch gate call");
    let preflight_pos = lib
        .find("linux_sandbox::preflight_linux_sandbox()")
        .expect("Linux sandbox preflight call");
    let init_pos = lib.find("cef::initialize(").expect("initialize call");

    assert!(
        execute_pos < gate_pos,
        "Linux launch gate must run in the main process after execute_process"
    );
    assert!(
        gate_pos < preflight_pos,
        "Linux launch gate must block before the sandbox preflight"
    );
    assert!(
        preflight_pos < init_pos,
        "Linux sandbox groundwork must remain before cef::initialize"
    );

    let gate = &lib[gate_pos..preflight_pos];
    assert!(gate.contains("Linux support unavailable"));
    assert!(gate.contains("persist_fatal_startup_error"));
    assert!(gate.contains("std::process::exit(1)"));

    let module = include_str!("linux_sandbox.rs").replace("\r\n", "\n");
    assert!(module.contains("pub const LINUX_SUPPORT_UNAVAILABLE"));
    assert!(module.contains("Linux support is not available yet"));
    assert!(module.contains("pub fn linux_support_gate()"));
}

#[test]
fn linux_sandbox_preflight_runs_after_execute_process_and_before_initialize() {
    let lib = include_str!("lib.rs").replace("\r\n", "\n");
    assert!(lib.contains("#[cfg(any(target_os = \"linux\", test))]\nmod linux_sandbox;"));

    let execute_pos = lib
        .find("cef::execute_process(")
        .expect("execute_process call");
    let preflight_pos = lib
        .find("linux_sandbox::preflight_linux_sandbox()")
        .expect("Linux sandbox preflight call");
    let init_pos = lib.find("cef::initialize(").expect("initialize call");

    assert!(
        execute_pos < preflight_pos,
        "Linux sandbox preflight must run in the main process after execute_process"
    );
    assert!(
        preflight_pos < init_pos,
        "Linux sandbox preflight must fail closed before cef::initialize"
    );

    let preflight = &lib[preflight_pos..init_pos];
    assert!(preflight.contains("Linux CEF sandbox preflight failed"));
    assert!(preflight.contains("persist_fatal_startup_error"));
    assert!(preflight.contains("std::process::exit(1)"));
    assert!(preflight.contains("mechanism.label()"));

    // No unsandboxed retry path is present in the runtime entry point.
    assert!(!lib.contains("no_sandbox = 1"));
    assert!(!lib.contains("no-sandbox"));
    assert!(!lib.contains("disable-gpu-sandbox"));
    assert!(!lib.contains("in-process-gpu"));
}

#[test]
fn linux_event_loop_builder_forces_x11_before_build() {
    let lib = include_str!("lib.rs").replace("\r\n", "\n");
    assert!(lib.contains("use winit::platform::x11::EventLoopBuilderExtX11;"));

    let builder_pos = lib
        .find("EventLoop::<KasumiEvent>::with_user_event()")
        .expect("winit event loop builder");
    let tail = &lib[builder_pos..];
    let x11_pos = tail.find("with_x11()").expect("forced X11 backend call");
    let build_pos = tail.find("builder.build()").expect("event loop build");
    assert!(
        x11_pos < build_pos,
        "Linux must force the X11 backend before building the winit event loop"
    );

    // The builder path is Linux-gated so macOS and Windows keep their existing
    // event-loop construction.
    assert!(lib.contains(
        "    #[cfg(target_os = \"linux\")]\n    let event_loop_result = {\n        use winit::platform::x11::EventLoopBuilderExtX11;"
    ));

    // A missing DISPLAY fails event-loop creation with a logged, persisted
    // error and nonzero exit instead of continuing unsandboxed.
    assert!(tail.contains("Failed to create event loop"));
    assert!(tail.contains("persist_fatal_startup_error"));
    assert!(tail.contains("cef::shutdown();"));
    assert!(tail.contains("std::process::exit(1);"));
}

#[test]
fn xwayland_child_view_geometry_stays_below_hud_and_right_of_rail() {
    // Under XWayland winit uses the forced X11 backend; compute_layout keeps
    // the page viewport right of the rail and below the top HUD, and X11
    // physical-pixel conversion preserves those insets at HiDPI scales.
    let (page, _devtools) = compute_layout(2560, 1600, 2.0, true, DEVTOOLS_DEFAULT_HEIGHT, false);
    assert_eq!(page.x, 208);
    assert_eq!(page.y, TOP_HUD_HEIGHT as u32);
    assert_eq!(page.width, 1280 - 208);
    assert_eq!(page.height, 800 - TOP_HUD_HEIGHT as u32);
    assert_eq!(
        page.to_physical(),
        (
            416,
            TOP_HUD_HEIGHT as u32 * 2,
            2560 - 416,
            1600 - TOP_HUD_HEIGHT as u32 * 2
        )
    );

    let (collapsed, _) = compute_layout(1920, 1080, 1.5, false, DEVTOOLS_DEFAULT_HEIGHT, false);
    assert_eq!(collapsed.x, 44);
    assert_eq!(collapsed.y, TOP_HUD_HEIGHT as u32);
    assert_eq!(collapsed.width, 1280 - 44);
    assert_eq!(collapsed.height, 720 - TOP_HUD_HEIGHT as u32);
}

#[test]
fn linux_xwayland_embedding_and_native_overlays_match_cef_child_view() {
    let lib = include_str!("lib.rs");
    // The forced X11/XWayland winit window provides an Xlib or Xcb raw window
    // handle, both of which are mapped into CEF's child X11 view parent.
    assert!(lib
        .contains("RawWindowHandle::Xlib(xlib) => xlib.window as usize as *mut std::ffi::c_void"));
    assert!(lib.contains(
        "RawWindowHandle::Xcb(xcb) => xcb.window.get() as usize as *mut std::ffi::c_void"
    ));

    // Native overlays are separate transparent top-level windows shown and
    // focused above the main window's CEF child view, while tooltip and
    // notification windows are always-on-top and click-through/active as
    // required. Linux takes the transparent path because it is not Windows.
    assert!(lib.contains("attrs = attrs.with_transparent(true);"));
    assert!(lib.contains(".with_window_level(WindowLevel::AlwaysOnTop);"));
    assert!(lib.contains("window.set_window_level(WindowLevel::AlwaysOnTop);"));
    assert!(lib.contains("window.set_visible(true);"));
    assert!(lib.contains("window.focus_window();"));
    // Overlay positioning follows the main window origin and scale factor.
    assert!(lib.contains("overlay_screen_position(origin, (0.0, 0.0), main.scale_factor())"));
    assert!(lib.contains("compute_layout("));
}

#[test]
fn banking_cleanup_exit_failure_sets_nonzero_exit_status() {
    let mut handler = super::KasumiBrowserHandler::new();
    assert_eq!(handler.exit_status(), 0);
    handler.shutdown_bank_failure = true;
    assert_eq!(handler.exit_status(), 1);
    assert!(super::BANK_EXIT_CLEANUP_TIMEOUT > Duration::ZERO);
}

#[test]
fn stale_workspace_overrides_are_pruned_against_existing_workspaces() {
    let mut preferences = BrowserPreferences::default();
    preferences
        .workspace_storage_overrides
        .insert(1, crate::config::WorkspaceStorageMode::Isolated);
    preferences
        .workspace_storage_overrides
        .insert(7, crate::config::WorkspaceStorageMode::Isolated);
    preferences.workspace_storage_overrides.insert(
        crate::config::Workspace::PRIVATE_ID,
        crate::config::WorkspaceStorageMode::Shared,
    );
    let workspaces = vec![crate::config::Workspace::default_workspace()];
    let pruned = super::prune_workspace_storage_overrides(preferences, &workspaces);
    assert!(pruned.workspace_storage_overrides.contains_key(&1));
    assert!(!pruned.workspace_storage_overrides.contains_key(&7));
    assert!(!pruned
        .workspace_storage_overrides
        .contains_key(&crate::config::Workspace::PRIVATE_ID));
}

#[test]
fn bounded_shutdown_wait_requires_browser_and_bank_cleanup_completion() {
    assert!(!super::shutdown_wait_ready(1, 0, false, None, false));
    assert!(super::shutdown_wait_ready(
        1,
        super::SHUTDOWN_MAX_WAIT_TICKS,
        false,
        None,
        false
    ));
    assert!(!super::shutdown_wait_ready(
        0,
        super::SHUTDOWN_MAX_WAIT_TICKS,
        true,
        None,
        false
    ));
    assert!(!super::shutdown_wait_ready(
        0,
        1,
        true,
        Some(super::BANK_EXIT_CLEANUP_TIMEOUT - Duration::from_millis(1)),
        false
    ));
    assert!(super::shutdown_wait_ready(
        0,
        1,
        true,
        Some(super::BANK_EXIT_CLEANUP_TIMEOUT),
        false
    ));
    assert!(super::shutdown_wait_ready(0, 0, false, None, false));
    assert!(!super::shutdown_wait_ready(0, 0, false, None, true));
    assert!(super::shutdown_wait_ready(0, 0, false, None, false));
}

#[test]
fn overlay_activation_guard_blocks_inactive_process_overlays() {
    assert!(!super::overlay_front_allowed_for(false, true, true, true));
    assert!(super::overlay_front_allowed_for(true, false, false, true));
    assert!(super::overlay_front_allowed_for(false, false, true, false));
    assert!(!super::overlay_front_allowed_for(
        false, false, false, false
    ));
}

#[test]
fn workspace_profile_initialization_migrates_legacy_layout_and_reports_hygiene_failure() {
    let base = std::env::temp_dir().join(format!("kasumi-profile-init-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("create fixture base");
    let data_dir = base.join("data");
    std::fs::create_dir_all(&data_dir).expect("create data dir");
    let legacy = data_dir.join("cache/workspaces");
    std::fs::create_dir_all(&legacy).expect("seed legacy dir");
    std::fs::write(legacy.join(".workspace-id-high-water"), b"5\n").expect("seed floor");
    std::fs::write(
        legacy.join("bank-cleanup-failure.txt"),
        b"legacy cleanup failed",
    )
    .expect("seed legacy report");

    let (cache_dir, failure) =
        super::prepare_workspace_profile_root(&data_dir).expect("prepare profile root");
    assert_eq!(cache_dir, data_dir.join("cache"));
    assert!(failure.is_none(), "clean migration must not fail closed");
    assert!(!legacy.exists(), "legacy layout removed after migration");
    assert!(cache_dir.join(".workspace-id-high-water").is_file());
    assert!(cache_dir.join(".bank-cleanup-failure.txt").is_file());

    // A migration failure (symlinked/irregular legacy content) returns a
    // fail-closed hygiene reason; persistent/Bank spawns are blocked while
    // private contexts remain allowed.
    let failing_data = base.join("failing-data");
    let failing_legacy = failing_data.join("cache/workspaces");
    #[cfg(unix)]
    {
        std::fs::create_dir_all(&failing_legacy).expect("seed failing legacy dir");
        std::os::unix::fs::symlink(base.join("outside"), failing_legacy.join("linked"))
            .expect("seed legacy symlink");
    }
    #[cfg(not(unix))]
    {
        // A regular file where the legacy directory belongs is unsafe on every
        // platform (Windows symlinks may need privileges), so migration must
        // quarantine it and report a hygiene failure.
        std::fs::create_dir_all(failing_data.join("cache")).expect("seed failing cache dir");
        std::fs::write(&failing_legacy, b"not a directory").expect("seed legacy file");
    }
    let (failing_root, failure) =
        super::prepare_workspace_profile_root(&failing_data).expect("prepare failing root");
    assert_eq!(failing_root, failing_data.join("cache"));
    let message = failure.expect("migration failure must be reported");
    assert!(message.contains("Legacy workspace profile migration failed"));

    let (tx, rx) = crossbeam_channel::unbounded();
    let manager = super::browser::hibernation::TabManager::new_with_initial_hygiene_failure(
        super::events::BrowserEventSender::new(tx, || {}),
        rx,
        std::ptr::null_mut(),
        super::ui::platform_view::ContentRect {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
            scale_factor: 1.0,
        },
        None,
        failing_root,
        Some(message),
        &super::config::BrowserPreferences::default(),
        vec![super::config::Workspace::default_workspace()],
        vec![],
    );
    assert!(manager.workspace_cache_hygiene_blocks_bucket(super::workspace::ContextBucket::Shared));
    assert!(
        manager.workspace_cache_hygiene_blocks_bucket(super::workspace::ContextBucket::Isolated(2))
    );
    assert!(manager.workspace_cache_hygiene_blocks_bucket(super::workspace::ContextBucket::Bank));
    assert!(
        !manager.workspace_cache_hygiene_blocks_bucket(super::workspace::ContextBucket::Private),
        "private contexts remain allowed under hygiene failure"
    );

    // Cache-root creation failure (cache path is a regular file) is fatal.
    let blocked_data = base.join("blocked-data");
    std::fs::create_dir_all(&blocked_data).expect("blocked data dir");
    std::fs::write(blocked_data.join("cache"), b"file blocks cache dir").expect("seed cache file");
    let error = super::prepare_workspace_profile_root(&blocked_data)
        .expect_err("cache root creation failure must be fatal");
    assert!(error.contains("could not create private CEF cache dir"));

    let _ = std::fs::remove_dir_all(&base);
}
