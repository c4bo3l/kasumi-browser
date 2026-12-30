use egui::{pos2, vec2, Color32};
use egui_material_icons::icons::{ICON_SHIELD, ICON_VISIBILITY_OFF};
use std::path::PathBuf;

use super::{
    active_bookmark_key, advance_command_selection, apply_command_item,
    apply_workspace_storage_override, bookmark_star_points, clamp_command_selection,
    command_palette_click_outside, command_palette_items, download_engine_label,
    download_eta_label, download_rail_badge, download_row_allows_open, download_row_allows_retry,
    download_row_uses_progress_bar, download_state_label, downloads_bubble_anchor,
    downloads_bubble_size, filter_bookmarks, filter_history, filter_history_indices,
    find_bar_geometry, focus_request_after_render, format_download_bytes, format_history_time,
    loading_spinner_angle, loading_spinner_point, normalize_bookmark_url, page_tooltip_anchor,
    palette_row_fill, permission_prompt_action, preferred_surface_format, rail_menu_anchor,
    rail_menu_click_outside, rail_menu_items, rail_menu_metrics, rail_menu_ui_action,
    rail_status_icon_size, rail_tooltip_enabled, rail_tooltip_metrics, recover_surface_frame,
    register_material_icon_font, repaint_deadline, resolve_omnibox, resolve_omnibox_with_search,
    sanitize_chrome_text, sanitize_interstitial_field, surface_skip_policy, tab_close_center,
    tab_status_center, take_due_repaint, threat_feeds_reload_action, tooltip_size_for_text,
    top_hud_tooltip_anchor, truncate_title, workspace_form_actions, workspace_rail_entries,
    BookmarkInfo, ChromePalette, ChromeRenderer, ChromeState, ChromeTheme, CommandAction,
    DevToolsHudAction, DownloadBadge, DownloadSummary, InterstitialKind, InterstitialState,
    OverlayPaintOutcome, PermissionPrompt, PermissionPromptKind, PrintDialogState, RailEntry,
    RailIcon, RailMenuAction, SettingsTab, SurfaceRecovery, SurfaceRecoveryTarget,
    SurfaceSkipPolicy, SurfaceSkipStatus, TabDisplayState, TabInfo, ToastKind, TopHudNav,
    WorkspaceInfo, RAIL_STATUS_HEIGHT, RAIL_STATUS_ICON_COLLAPSED, RAIL_STATUS_ICON_EXPANDED,
    SURFACE_RETRY_INITIAL_DELAY, SURFACE_RETRY_MAX_DELAY, TOOLTIP_HEIGHT_COLLAPSED,
    TOOLTIP_HEIGHT_EXPANDED, TOOLTIP_MAX_WIDTH, TOP_HUD_BUTTON_SIZE,
};
use crate::config::{
    BrowserPreferences, SearchEngine, Workspace, WorkspaceColor, WorkspaceIcon,
    WorkspaceStorageMode, DEFAULT_HOME_URL, DEFAULT_SEARCH_URL_PREFIX, DEVTOOLS_HEADER_HEIGHT,
    HISTORY_VISIBLE_PAGE_SIZE, RAIL_WIDTH_COLLAPSED, RAIL_WIDTH_EXPANDED, TOP_HUD_HEIGHT,
};
use crate::events::{
    ConnectionSecurity, DownloadEngine, DownloadInfo, DownloadNotification,
    DownloadNotificationKind, DownloadState, MixedContent, PrintOptions, PrintPaperSize,
    TlsVersion, UiAction, WebNotification,
};
use crate::storage::db::HistoryItem;
use crate::storage::import::{BrowserProfile, BrowserSource, ImportReport};
use std::time::{Duration, Instant};

fn tab(id: u64, title: &str, url: &str) -> TabInfo {
    TabInfo {
        id,
        workspace_id: 1,
        workspace_name: "Personal".to_string(),
        url: url.to_string(),
        title: title.to_string(),
        is_loading: false,
        display_state: TabDisplayState::Background,
        blocked_requests: 0,
        adblock_enabled: true,
        connection_security: ConnectionSecurity::Unknown,
        can_go_back: false,
        can_go_forward: false,
        is_pinned: false,
        favicon: None,
        find_count: -1,
        find_active_ordinal: -1,
        find_pending: false,
        find_snippets: Vec::new(),
        find_error: String::new(),
    }
}

fn bookmark(id: i64, title: &str, url: &str, folder: &str) -> BookmarkInfo {
    BookmarkInfo {
        id,
        workspace_id: 1,
        url: url.to_string(),
        title: title.to_string(),
        folder: folder.to_string(),
    }
}

#[test]
fn permission_prompt_is_modal_and_dismissal_does_not_persist() {
    let mut state = ChromeState::default();
    assert!(!state.has_modal_overlay());

    state.permission_prompt = Some(PermissionPrompt {
        kind: PermissionPromptKind::Media,
        request_id: 42,
        tab_id: 7,
        origin: "https://meet.example".to_string(),
        permissions: 3,
        label: "microphone and camera".to_string(),
        private: false,
        bank: false,
    });
    assert!(state.has_modal_overlay());
    assert!(!state.is_toast_only());

    let mut actions = Vec::new();
    state.dismiss_permission_prompt(&mut actions);
    assert_eq!(
        actions,
        vec![UiAction::ResolveMediaAccessPermission {
            request_id: 42,
            granted: false,
            persist: false,
        }]
    );
}

#[test]
fn permission_prompt_actions_preserve_kind_id_decision_and_persistence() {
    assert_eq!(
        permission_prompt_action(PermissionPromptKind::Media, 42, true, true),
        UiAction::ResolveMediaAccessPermission {
            request_id: 42,
            granted: true,
            persist: true,
        }
    );
    assert_eq!(
        permission_prompt_action(PermissionPromptKind::Media, 42, false, true),
        UiAction::ResolveMediaAccessPermission {
            request_id: 42,
            granted: false,
            persist: true,
        }
    );
    assert_eq!(
        permission_prompt_action(PermissionPromptKind::Notifications, 9, true, true),
        UiAction::ResolveNotificationPermission {
            request_id: 9,
            granted: true,
            persist: true,
        }
    );
    assert_eq!(
        permission_prompt_action(PermissionPromptKind::Notifications, 9, false, true),
        UiAction::ResolveNotificationPermission {
            request_id: 9,
            granted: false,
            persist: true,
        }
    );
    assert_eq!(
        permission_prompt_action(PermissionPromptKind::Media, 42, false, false),
        UiAction::ResolveMediaAccessPermission {
            request_id: 42,
            granted: false,
            persist: false,
        }
    );
    assert_eq!(
        permission_prompt_action(PermissionPromptKind::Notifications, 9, false, false),
        UiAction::ResolveNotificationPermission {
            request_id: 9,
            granted: false,
            persist: false,
        }
    );
}

#[test]
fn permission_prompt_escape_emits_transient_dismissal_for_both_kinds() {
    for kind in [
        PermissionPromptKind::Media,
        PermissionPromptKind::Notifications,
    ] {
        let ctx = egui::Context::default();
        let mut state = ChromeState::default();
        state.permission_prompt = Some(PermissionPrompt {
            kind,
            request_id: 17,
            tab_id: 3,
            origin: "https://example.test".to_string(),
            permissions: 3,
            label: "microphone and camera".to_string(),
            private: false,
            bank: false,
        });
        let mut actions = Vec::new();
        let mut raw = egui::RawInput::default();
        raw.events.push(egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: Some(egui::Key::Escape),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::default(),
        });
        let mut output = ctx.run_ui(raw, |ui| {
            ChromeRenderer::build_permission_prompt(ui.ctx(), &state, &mut actions);
        });
        output.textures_delta.clear();
        let expected = permission_prompt_action(kind, 17, false, false);
        assert_eq!(actions, vec![expected]);
    }
}

#[test]
fn print_dialog_is_modal_and_dismissal_cancels_the_job() {
    let mut state = ChromeState::default();
    let options = PrintOptions {
        printer: "Office".to_string(),
        paper: PrintPaperSize::A4,
        copies: 2,
        landscape: true,
        color: false,
        selection_only: false,
    };
    state.print_dialog = Some(PrintDialogState {
        tab_id: 7,
        has_selection: true,
        options: options.clone(),
        printers: vec!["Office".to_string()],
        default_printer: "Office".to_string(),
    });

    assert!(state.has_modal_overlay());
    assert!(!state.is_toast_only());

    let mut actions = Vec::new();
    state.dismiss_print_dialog(&mut actions);
    assert_eq!(
        actions,
        vec![UiAction::RespondPrintDialog {
            tab_id: 7,
            accept: false,
            options,
        }]
    );
}

#[test]
fn surface_format_prefers_egui_compatible_unorm_formats() {
    use wgpu::TextureFormat as F;

    assert_eq!(
        preferred_surface_format(&[F::Bgra8UnormSrgb, F::Rgba8Unorm]),
        Some(F::Rgba8Unorm)
    );
    assert_eq!(
        preferred_surface_format(&[F::Rgba8UnormSrgb, F::Bgra8Unorm]),
        Some(F::Bgra8Unorm)
    );
}

#[test]
fn surface_format_falls_back_without_panicking() {
    use wgpu::TextureFormat as F;

    assert_eq!(preferred_surface_format(&[]), None);
    assert_eq!(
        preferred_surface_format(&[F::Rgba16Float, F::Bgra8UnormSrgb]),
        Some(F::Rgba16Float)
    );
    assert_eq!(
        preferred_surface_format(&[F::Bgra8UnormSrgb]),
        Some(F::Bgra8UnormSrgb)
    );
}

#[test]
fn resolve_omnibox_passes_through_absolute_urls() {
    assert_eq!(resolve_omnibox("https://github.com"), "https://github.com");
    assert_eq!(resolve_omnibox("http://example.com"), "http://example.com");
    assert_eq!(resolve_omnibox("ftp://example.com"), "ftp://example.com");
    assert_eq!(resolve_omnibox("file:///tmp/a"), "file:///tmp/a");
    assert_eq!(
        resolve_omnibox("data:text/plain,hello"),
        "data:text/plain,hello"
    );
}

#[test]
fn resolve_omnibox_treats_script_schemes_as_search_queries() {
    for input in [
        "javascript:alert(1)",
        "JavaScript:alert(1)",
        "vbscript:msgbox(1)",
        "view-source:javascript:alert(1)",
    ] {
        let resolved = resolve_omnibox(input);
        assert!(
            resolved.starts_with(DEFAULT_SEARCH_URL_PREFIX),
            "{input:?} must resolve to a search, got {resolved:?}"
        );
    }
}

#[test]
fn resolve_omnibox_prepends_https_to_bare_domains() {
    assert_eq!(
        resolve_omnibox("github.com/rust-lang"),
        "https://github.com/rust-lang"
    );
    assert_eq!(resolve_omnibox("example.com"), "https://example.com");
    assert_eq!(
        resolve_omnibox("1.2.3.4:8080/path"),
        "https://1.2.3.4:8080/path"
    );
}

#[test]
fn resolve_omnibox_searches_non_url_text() {
    assert_eq!(
        resolve_omnibox("hello world"),
        format!("{DEFAULT_SEARCH_URL_PREFIX}hello+world")
    );
    assert_eq!(
        resolve_omnibox("rust async"),
        format!("{DEFAULT_SEARCH_URL_PREFIX}rust+async")
    );
    // `Url::parse` accepts `localhost:3000` as a custom scheme, so the
    // documented parse-first rule passes it through unchanged.
    assert_eq!(resolve_omnibox("localhost:3000"), "localhost:3000");
    assert!(resolve_omnibox("example.com path").contains("google.com"));
}

#[test]
fn resolve_omnibox_encodes_search_query_characters() {
    let resolved = resolve_omnibox("rust & webgpu");
    assert_eq!(
        resolved,
        format!("{DEFAULT_SEARCH_URL_PREFIX}rust+%26+webgpu")
    );

    let unicode = resolve_omnibox("café");
    assert!(unicode.starts_with(DEFAULT_SEARCH_URL_PREFIX));
    assert!(unicode.contains("%C3%A9"));
}

#[test]
fn bookmark_search_matches_title_url_and_folder() {
    let items = vec![
        bookmark(1, "Rust docs", "https://doc.rust-lang.org", "Work"),
        bookmark(
            2,
            "Release notes",
            "https://example.com/releases",
            "Personal",
        ),
    ];
    assert_eq!(filter_bookmarks(&items, "").len(), 2);
    assert_eq!(filter_bookmarks(&items, "RUST")[0].id, 1);
    assert_eq!(filter_bookmarks(&items, "example.com")[0].id, 2);
    assert_eq!(filter_bookmarks(&items, "personal")[0].id, 2);
    assert!(filter_bookmarks(&items, "missing").is_empty());
}

#[test]
fn bookmark_url_normalization_never_creates_a_search_url() {
    assert_eq!(
        normalize_bookmark_url("example.com/docs"),
        Some("https://example.com/docs".to_string())
    );
    assert_eq!(
        normalize_bookmark_url("  https://example.com  "),
        Some("https://example.com".to_string())
    );
    assert_eq!(normalize_bookmark_url("hello world"), None);
    assert_eq!(normalize_bookmark_url("   "), None);
    for blocked in [
        "javascript:alert(1)",
        "data:text/html,hi",
        "vbscript:msgbox(1)",
        "about:blank",
        "chrome://settings",
        "chrome://extensions/",
        "view-source:chrome://settings",
    ] {
        assert_eq!(normalize_bookmark_url(blocked), None, "{blocked:?}");
    }
    assert_eq!(
        normalize_bookmark_url("file:///tmp/page.html"),
        Some("file:///tmp/page.html".to_string())
    );
    assert_eq!(
        normalize_bookmark_url("chrome://gpu/"),
        Some("chrome://gpu/".to_string())
    );
    assert_eq!(
        normalize_bookmark_url("  chrome://version/  "),
        Some("chrome://version/".to_string())
    );
}

#[test]
fn command_palette_truncates_long_tab_titles() {
    let long_title = "A".repeat(120);
    let tabs = vec![tab(1, &long_title, "https://example.com")];
    let items = command_palette_items("", &tabs, Some(1), &BrowserPreferences::default());
    let tab_row = items
        .into_iter()
        .find(|item| item.action == CommandAction::SelectTab(1))
        .expect("tab row");
    assert!(tab_row.label.chars().count() <= 41, "{:?}", tab_row.label);
    assert!(tab_row.label.ends_with('…'));
}

#[test]
fn download_notifications_map_to_success_and_error_toasts() {
    let mut state = ChromeState::default();
    state.show_download_notification(DownloadNotification {
        download_id: 1,
        file_name: "archive.zip".to_string(),
        kind: DownloadNotificationKind::Completed,
    });
    let toast = state.toast.clone().expect("completion toast");
    assert_eq!(toast.kind, ToastKind::Success);
    assert_eq!(toast.title, "Download complete");
    assert!(toast.message.contains("archive.zip"));

    state.show_download_notification(DownloadNotification {
        download_id: 2,
        file_name: "broken.iso".to_string(),
        kind: DownloadNotificationKind::Failed,
    });
    // A second outcome waits its turn instead of replacing the first.
    let toast = state.toast.clone().expect("visible completion toast");
    assert_eq!(toast.title, "Download complete");
    assert_eq!(state.pending_toasts.len(), 1);

    if let Some(visible) = state.toast.as_mut() {
        visible.created_at -= std::time::Duration::from_secs(5);
    }
    state.expire_toast();
    let toast = state.toast.expect("failure toast");
    assert_eq!(toast.kind, ToastKind::Error);
    assert_eq!(toast.title, "Download failed");
    assert!(toast.message.contains("broken.iso"));
    assert!(state.pending_toasts.is_empty());
}

#[test]
fn copy_url_targets_the_active_tab_then_the_omnibox() {
    let mut state = ChromeState::default();
    assert_eq!(state.active_url(), None);

    state.tabs = vec![
        tab(1, "One", "https://one.example/"),
        tab(2, "Two", "https://two.example/"),
    ];
    state.omnibox_text = "https://one.example/".to_string();
    assert_eq!(state.active_url().as_deref(), Some("https://one.example/"));

    state.active_tab_id = Some(2);
    assert_eq!(state.active_url().as_deref(), Some("https://two.example/"));

    // Before the first tab exists, the mirrored address text still copies.
    state.tabs.clear();
    state.omnibox_text = "https://fallback.example/".to_string();
    assert_eq!(
        state.active_url().as_deref(),
        Some("https://fallback.example/")
    );

    state.omnibox_text.clear();
    assert_eq!(state.active_url(), None);
}

#[test]
fn copy_url_shortcut_writes_the_active_url_and_confirms_once() {
    let mut state = ChromeState::default();
    state.tabs = vec![tab(3, "Docs", "https://example.com/docs")];
    state.active_tab_id = Some(3);
    state.request_copy_url();
    assert!(state.copy_url_requested);

    let ctx = egui::Context::default();
    let input = egui::RawInput::default();
    let mut output = ctx.run_ui(input, |ui| {
        ChromeRenderer::serve_copy_url_request(ui.ctx(), &mut state);
    });
    output.textures_delta.clear();

    // The request is served exactly once, even though the shell redraws
    // every loop iteration.
    assert!(!state.copy_url_requested);
    assert!(output.platform_output.commands.iter().any(|command| {
        matches!(
            command,
            egui::OutputCommand::CopyText(text) if text == "https://example.com/docs"
        )
    }));
    let toast = state.toast.expect("copy confirmation");
    assert_eq!(toast.kind, ToastKind::Success);
    assert_eq!(toast.title, "Copied");
}

#[test]
fn copy_url_shortcut_without_a_page_does_nothing() {
    let mut state = ChromeState::default();
    state.request_copy_url();

    let ctx = egui::Context::default();
    let input = egui::RawInput::default();
    let mut output = ctx.run_ui(input, |ui| {
        ChromeRenderer::serve_copy_url_request(ui.ctx(), &mut state);
    });
    output.textures_delta.clear();

    assert!(!state.copy_url_requested);
    assert!(output.platform_output.commands.is_empty());
    assert!(state.toast.is_none());
}

#[test]
fn toast_geometry_places_copy_notice_below_hud_and_right_of_rail() {
    let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
    let (anchor, width) = ChromeRenderer::toast_geometry(screen, true);
    assert_eq!(width, 330.0);
    assert_eq!(anchor.x, 1280.0 - 16.0 - 330.0);
    assert_eq!(anchor.y, TOP_HUD_HEIGHT + 16.0);
    assert!(anchor.x >= 208.0 + 8.0);
    assert!(anchor.y >= TOP_HUD_HEIGHT);

    let (collapsed_anchor, _) = ChromeRenderer::toast_geometry(screen, false);
    assert_eq!(collapsed_anchor.x, anchor.x);
    assert_eq!(collapsed_anchor.y, anchor.y);

    let narrow = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(500.0, 800.0));
    let (narrow_anchor, narrow_width) = ChromeRenderer::toast_geometry(narrow, true);
    assert_eq!(narrow_width, 260.0);
    assert_eq!(narrow_anchor.x, 224.0);
    assert_eq!(narrow_anchor.y, TOP_HUD_HEIGHT + 16.0);
    assert!(narrow_anchor.x >= 208.0 + 8.0);
}

#[test]
fn toasts_queue_while_a_modal_owns_the_overlay() {
    let mut state = ChromeState::default();
    state.open_command_palette();
    state.show_toast(ToastKind::Success, "Copied", "Link copied to clipboard");
    assert!(state.toast.is_none());
    assert_eq!(state.pending_toasts.len(), 1);

    state.close_command_palette();
    state.promote_pending_toast();
    let toast = state.toast.expect("promoted toast");
    assert_eq!(toast.title, "Copied");
    assert!(toast.created_at.elapsed() < std::time::Duration::from_secs(1));
}

fn web_notification(id: &str, tab_id: u64, require_interaction: bool) -> WebNotification {
    WebNotification {
        id: id.to_string(),
        tab_id,
        origin: "https://example.com".to_string(),
        title: "Build finished".to_string(),
        body: "The nightly artifact is ready".to_string(),
        tag: String::new(),
        require_interaction,
    }
}

#[test]
fn web_notifications_queue_behind_modals_and_promote_after_dismissal() {
    let mut state = ChromeState::default();
    state.open_command_palette();
    state.show_web_notification(web_notification("kn-1", 7, false));
    assert!(state.web_notification.is_none());
    assert_eq!(state.pending_web_notifications.len(), 1);

    state.close_command_palette();
    state.promote_pending_web_notification();
    let toast = state.web_notification.expect("promoted notification");
    assert_eq!(toast.notification.id, "kn-1");
    assert!(toast.created_at.elapsed() < std::time::Duration::from_secs(1));
}

#[test]
fn web_notifications_replace_by_id_and_require_interaction_stays_visible() {
    let mut state = ChromeState::default();
    state.show_web_notification(web_notification("kn-2", 3, true));
    assert!(state.web_notification.is_some());
    state.show_web_notification(web_notification("kn-3", 3, false));
    assert_eq!(state.pending_web_notifications.len(), 1);

    state.remove_web_notification("kn-2");
    assert_eq!(
        state
            .web_notification
            .as_ref()
            .map(|toast| toast.notification.id.as_str()),
        Some("kn-3")
    );
    let taken = state.take_web_notification().expect("taken notification");
    assert_eq!(taken.id, "kn-3");
    assert!(state.web_notification.is_none());
}

#[test]
fn notification_permission_dismissal_does_not_persist() {
    let mut state = ChromeState::default();
    state.permission_prompt = Some(PermissionPrompt {
        kind: PermissionPromptKind::Notifications,
        request_id: 9,
        tab_id: 4,
        origin: "https://chat.example".to_string(),
        permissions: 0,
        label: "notifications".to_string(),
        private: false,
        bank: false,
    });
    assert!(state.has_modal_overlay());

    let mut actions = Vec::new();
    state.dismiss_permission_prompt(&mut actions);
    assert_eq!(
        actions,
        vec![UiAction::ResolveNotificationPermission {
            request_id: 9,
            granted: false,
            persist: false,
        }]
    );
}

#[test]
fn resolve_omnibox_handles_empty_and_whitespace_input() {
    assert_eq!(resolve_omnibox(""), DEFAULT_HOME_URL);
    assert_eq!(resolve_omnibox("   \t\n"), DEFAULT_HOME_URL);
}

#[test]
fn resolve_omnibox_preserves_view_source_scheme_case_insensitively() {
    assert_eq!(
        resolve_omnibox("view-source:https://example.com"),
        "view-source:https://example.com"
    );
    assert_eq!(
        resolve_omnibox("  VIEW-SOURCE:https://example.com  "),
        "VIEW-SOURCE:https://example.com"
    );
    assert_eq!(resolve_omnibox("view-source:"), "view-source:");
}

#[test]
fn tooltips_are_available_in_both_rail_modes() {
    assert!(rail_tooltip_enabled(false));
    assert!(rail_tooltip_enabled(true));
}

#[test]
fn collapsed_tooltips_are_compact_translucent_and_render_over_the_page() {
    let (width, height) = rail_tooltip_metrics(false);
    assert_eq!(width, TOOLTIP_MAX_WIDTH);
    assert_eq!(height, TOOLTIP_HEIGHT_COLLAPSED);
    assert!((240.0..=320.0).contains(&width));
    assert!((30.0..=48.0).contains(&height));

    for palette in [ChromePalette::DARK, ChromePalette::LIGHT] {
        let [_, _, _, alpha] = palette.tooltip_bg.to_array();
        assert!(alpha < 255, "tooltip background must be translucent");
    }

    let rail = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(44.0, 800.0));
    let row = egui::Rect::from_min_size(pos2(3.0, 120.0), vec2(38.0, 44.0));
    let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
    let anchor = page_tooltip_anchor(rail, row, screen, width, height);
    assert_eq!(anchor.x, 52.0);
    assert!(anchor.x >= rail.right());
    assert!(anchor.x + width <= screen.right());
    assert!(anchor.y + height <= screen.bottom());
}

#[test]
fn long_tooltips_wrap_and_grow_instead_of_overflowing() {
    // Font metrics are only available after the first egui pass.
    let ctx = egui::Context::default();
    let mut initial_frame = ctx.run_ui(egui::RawInput::default(), |_| {});
    initial_frame.textures_delta.clear();

    let short = tooltip_size_for_text(&ctx, "RAM 512 MB", false);
    let long = tooltip_size_for_text(
            &ctx,
            "Switch to a workspace with an extremely long custom name that definitely needs more than two rows in the collapsed rail tooltip overlay",
            false,
        );
    let multiline = tooltip_size_for_text(
            &ctx,
            "Secret title with a long descriptive prefix\nhttps://a-really-long.example.com/some/deep/path/that/keeps/going",
            false,
        );

    assert!(short.1 <= TOOLTIP_HEIGHT_COLLAPSED);
    assert!(long.1 > short.1, "wrapped label must make the card taller");
    assert!(
        multiline.1 > short.1,
        "explicit lines must make the card taller"
    );
    assert!(long.0 <= TOOLTIP_MAX_WIDTH);
    assert!(multiline.0 <= TOOLTIP_MAX_WIDTH);
}

#[test]
fn tab_close_button_positions_match_rail_mode() {
    let row = egui::Rect::from_min_size(pos2(10.0, 100.0), vec2(160.0, 36.0));
    assert_eq!(tab_close_center(row, true), pos2(157.0, 118.0));
    assert_eq!(tab_close_center(row, false), pos2(161.0, 109.0));
}

#[test]
fn tab_status_shifts_left_when_close_is_visible() {
    let row = egui::Rect::from_min_size(pos2(10.0, 100.0), vec2(160.0, 36.0));
    let normal = tab_status_center(row, false);
    let shifted = tab_status_center(row, true);
    assert_eq!(normal, pos2(159.0, 118.0));
    assert_eq!(shifted, pos2(140.0, 118.0));
    assert!(shifted.x < normal.x);
}

#[test]
fn top_hud_and_devtools_geometry_stays_inside_content_area() {
    let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
    let hud = ChromeRenderer::top_hud_rect(screen, true);
    assert_eq!(hud.min.x, RAIL_WIDTH_EXPANDED);
    assert_eq!(hud.min.y, 0.0);
    assert_eq!(hud.height(), TOP_HUD_HEIGHT);
    assert_eq!(hud.max.x, 1280.0);

    let collapsed = ChromeRenderer::top_hud_rect(screen, false);
    assert_eq!(collapsed.min.x, RAIL_WIDTH_COLLAPSED);
    assert!(collapsed.width() > hud.width());

    let devtools = ChromeRenderer::devtools_header_rect(screen, true, 320.0);
    assert_eq!(devtools.min.x, RAIL_WIDTH_EXPANDED);
    assert_eq!(devtools.min.y, 800.0 - 320.0);
    assert_eq!(devtools.height(), DEVTOOLS_HEADER_HEIGHT);
    assert_eq!(devtools.max.y, 800.0 - 320.0 + DEVTOOLS_HEADER_HEIGHT);
}

#[test]
fn collapsed_status_icons_scale_up_for_the_narrow_rail() {
    assert_eq!(rail_status_icon_size(true), RAIL_STATUS_ICON_EXPANDED);
    assert_eq!(rail_status_icon_size(false), RAIL_STATUS_ICON_COLLAPSED);
    assert!(RAIL_STATUS_ICON_COLLAPSED > RAIL_STATUS_ICON_EXPANDED);
    assert!(RAIL_STATUS_ICON_COLLAPSED < RAIL_WIDTH_COLLAPSED);
}

#[test]
fn collapsed_status_actions_fit_inside_the_reserved_block() {
    // The sidebar toggle moved to the top header; the bottom status block
    // holds Hibernate, Settings, and Downloads.
    let used_height = 5.0 + 30.0 + 4.0 + 30.0 + 4.0 + 30.0;
    assert!(used_height <= RAIL_STATUS_HEIGHT);
}

#[test]
fn focus_request_raised_during_render_survives_to_next_frame() {
    assert!(!focus_request_after_render(false, false));
    assert!(focus_request_after_render(false, true));
    assert!(!focus_request_after_render(true, true));
    assert!(!focus_request_after_render(true, false));
}

#[test]
fn palette_click_outside_only_dismisses_on_a_real_click_outside() {
    let rect = egui::Rect::from_min_size(pos2(100.0, 72.0), vec2(560.0, 300.0));
    assert!(command_palette_click_outside(
        rect,
        Some(pos2(50.0, 200.0)),
        true
    ));
    assert!(!command_palette_click_outside(
        rect,
        Some(pos2(200.0, 120.0)),
        true
    ));
    assert!(!command_palette_click_outside(rect, None, true));
    assert!(!command_palette_click_outside(
        rect,
        Some(pos2(50.0, 200.0)),
        false
    ));
}

fn clear_textures(ctx: &egui::Context, raw: egui::RawInput, run: impl FnMut(&mut egui::Ui)) {
    let mut output = ctx.run_ui(raw, run);
    output.textures_delta.clear();
}

#[test]
fn top_hud_tooltip_anchor_sits_below_the_button_and_inside_the_window() {
    let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
    let button = egui::Rect::from_min_size(pos2(230.0, 8.0), vec2(28.0, 28.0));
    let anchor = top_hud_tooltip_anchor(button, screen, TOOLTIP_MAX_WIDTH, TOOLTIP_HEIGHT_EXPANDED);
    assert_eq!(anchor.x, button.center().x - TOOLTIP_MAX_WIDTH * 0.5);
    assert_eq!(anchor.y, button.bottom() + 6.0);
    assert!(anchor.y >= button.bottom());
}

#[test]
fn top_hud_tooltip_anchor_clamps_to_the_left_window_edge() {
    let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
    let button = egui::Rect::from_min_size(pos2(2.0, 8.0), vec2(28.0, 28.0));
    let anchor = top_hud_tooltip_anchor(button, screen, TOOLTIP_MAX_WIDTH, TOOLTIP_HEIGHT_EXPANDED);
    assert_eq!(anchor.x, 6.0);
}

#[test]
fn blocked_shield_tooltips_the_count_without_a_numeric_badge() {
    assert_eq!(ChromeRenderer::blocked_tooltip(0), "0 ads blocked");
    assert_eq!(ChromeRenderer::blocked_tooltip(7), "7 ads blocked");
}

#[test]
fn blocked_shield_helpers_style_disabled_state_and_keep_enabled_counts() {
    assert_eq!(ChromeRenderer::shield_tooltip(0, true), "0 ads blocked");
    assert_eq!(ChromeRenderer::shield_tooltip(7, true), "7 ads blocked");
    assert_eq!(
        ChromeRenderer::shield_tooltip(0, false),
        "Ad blocking off for this tab"
    );
    assert_eq!(
        ChromeRenderer::shield_tooltip(7, false),
        "Ad blocking off for this tab"
    );

    for palette in [ChromePalette::DARK, ChromePalette::LIGHT] {
        assert_eq!(
            ChromeRenderer::shield_color(7, true, &palette),
            palette.shield_ok
        );
        assert_eq!(
            ChromeRenderer::shield_color(0, true, &palette),
            palette.text_dim
        );
        // Disabled styling takes precedence over the blocked > 0 green style
        // and differs from the enabled grey style.
        assert_eq!(
            ChromeRenderer::shield_color(7, false, &palette),
            palette.shield_disabled
        );
        assert_eq!(
            ChromeRenderer::shield_color(0, false, &palette),
            palette.shield_disabled
        );
        assert_ne!(palette.shield_disabled, palette.shield_ok);
        assert_ne!(palette.shield_disabled, palette.text_dim);
        assert_ne!(palette.shield_disabled, palette.menu_disabled);
    }
    assert_ne!(
        ChromePalette::DARK.shield_disabled,
        ChromePalette::LIGHT.shield_disabled
    );

    assert_eq!(
        ChromeRenderer::shield_toggle_action(Some(7), true),
        Some(UiAction::ToggleTabAdblock { tab_id: 7 })
    );
    assert_eq!(ChromeRenderer::shield_toggle_action(Some(7), false), None);
    assert_eq!(ChromeRenderer::shield_toggle_action(None, true), None);
}

fn top_hud_screen() -> egui::Rect {
    egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0))
}

fn top_hud_shield_center(screen: egui::Rect) -> egui::Pos2 {
    // Right-to-left HUD order: Settings, RAM, shield; 28px buttons, 4px spacing,
    // and an 8px right inner margin on the HUD frame.
    pos2(
        screen.right()
            - 8.0
            - TOP_HUD_BUTTON_SIZE
            - 4.0
            - TOP_HUD_BUTTON_SIZE
            - 4.0
            - TOP_HUD_BUTTON_SIZE * 0.5,
        TOP_HUD_HEIGHT * 0.5,
    )
}

fn run_top_hud_frame(
    ctx: &egui::Context,
    screen: egui::Rect,
    events: Vec<egui::Event>,
    state: &mut ChromeState,
    actions: &mut Vec<UiAction>,
) -> egui::FullOutput {
    let raw = egui::RawInput {
        screen_rect: Some(screen),
        events,
        ..Default::default()
    };
    let mut output = ctx.run_ui(raw, |ui| {
        ChromeRenderer::build_top_hud(ui.ctx(), state, actions);
    });
    output.textures_delta.clear();
    output
}

fn collect_glyph_colors(shape: &egui::Shape, glyph: &str, out: &mut Vec<Color32>) {
    match shape {
        egui::Shape::Text(text) => {
            if text.galley.text() == glyph {
                let section_color = text
                    .galley
                    .job
                    .sections
                    .first()
                    .map(|section| section.format.color);
                let color = text.override_text_color.unwrap_or_else(|| {
                    section_color
                        .filter(|color| *color != Color32::PLACEHOLDER)
                        .unwrap_or(text.fallback_color)
                });
                out.push(color);
            }
        }
        egui::Shape::Vec(shapes) => {
            for child in shapes {
                collect_glyph_colors(child, glyph, out);
            }
        }
        _ => {}
    }
}

#[test]
fn top_hud_shield_tooltip_and_colour_reflect_global_and_tab_state() {
    let screen = top_hud_screen();
    let pointer = top_hud_shield_center(screen);
    for (global_enabled, tab_enabled) in
        [(true, true), (true, false), (false, true), (false, false)]
    {
        let effective = global_enabled && tab_enabled;
        let ctx = egui::Context::default();
        let mut state = ChromeState::default();
        let mut active = tab(7, "Example", "https://example.com");
        active.blocked_requests = 7;
        active.adblock_enabled = tab_enabled;
        state.tabs = vec![active];
        state.active_tab_id = Some(7);
        state.preferences.adblock_enabled = global_enabled;
        let palette = state.palette();
        let mut actions = Vec::new();
        let mut output = None;
        // egui needs a hover frame before the tooltip settles.
        for _ in 0..3 {
            output = Some(run_top_hud_frame(
                &ctx,
                screen,
                vec![egui::Event::PointerMoved(pointer)],
                &mut state,
                &mut actions,
            ));
        }
        let label = format!("global={global_enabled} tab={tab_enabled}");
        assert_eq!(
            state.tooltip.as_ref().map(|tooltip| tooltip.text.as_str()),
            Some(if effective {
                "7 ads blocked"
            } else {
                "Ad blocking off for this tab"
            }),
            "tooltip for {label}"
        );
        let expected_color = if effective {
            palette.shield_ok
        } else {
            palette.shield_disabled
        };
        assert_eq!(
            ChromeRenderer::shield_color(7, effective, &palette),
            expected_color,
            "helper colour for {label}"
        );
        let shield_glyph: &str = ICON_SHIELD.into();
        let mut painted = Vec::new();
        for clipped in &output.expect("rendered frame").shapes {
            collect_glyph_colors(&clipped.shape, shield_glyph, &mut painted);
        }
        assert_eq!(
            painted,
            vec![expected_color],
            "painted shield colour for {label}"
        );
        assert!(
            actions.is_empty(),
            "hover must not emit actions for {label}"
        );
    }
}

#[test]
fn top_hud_shield_click_emits_toggle_and_is_suppressed_while_global_adblock_is_off() {
    let screen = top_hud_screen();
    let pointer = top_hud_shield_center(screen);
    for (global_enabled, tab_enabled, expect_action) in [
        (true, true, true),
        (true, false, true),
        (false, true, false),
        (false, false, false),
    ] {
        let ctx = egui::Context::default();
        let mut state = ChromeState::default();
        let mut active = tab(7, "Example", "https://example.com");
        active.adblock_enabled = tab_enabled;
        state.tabs = vec![active];
        state.active_tab_id = Some(7);
        state.preferences.adblock_enabled = global_enabled;
        let mut actions = Vec::new();
        // Warm up the HUD layout so egui's interaction state knows the
        // shield's rect, then press and release the primary pointer button
        // over the shield center.
        for _ in 0..3 {
            let _ = run_top_hud_frame(
                &ctx,
                screen,
                vec![egui::Event::PointerMoved(pointer)],
                &mut state,
                &mut actions,
            );
        }
        for pressed in [true, false] {
            let _ = run_top_hud_frame(
                &ctx,
                screen,
                vec![
                    egui::Event::PointerMoved(pointer),
                    egui::Event::PointerButton {
                        pos: pointer,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                &mut state,
                &mut actions,
            );
        }
        let label = format!("global={global_enabled} tab={tab_enabled}");
        if expect_action {
            assert_eq!(
                actions,
                vec![UiAction::ToggleTabAdblock { tab_id: 7 }],
                "shield click should toggle for {label}"
            );
        } else {
            assert!(
                actions.is_empty(),
                "shield click must be suppressed for {label}: {actions:?}"
            );
        }
    }
}

#[test]
fn connection_security_tooltip_names_https_and_tls_status() {
    assert_eq!(
        ChromeRenderer::connection_security_tooltip(ConnectionSecurity::Https {
            tls_version: TlsVersion::Tls13,
            certificate_valid: true,
            mixed_content: MixedContent::None,
        }),
        "HTTPS · TLS 1.3 · certificate valid"
    );
    assert_eq!(
        ChromeRenderer::connection_security_tooltip(ConnectionSecurity::Https {
            tls_version: TlsVersion::Tls12,
            certificate_valid: true,
            mixed_content: MixedContent::None,
        }),
        "HTTPS · TLS 1.2 · certificate valid"
    );
    assert_eq!(
        ChromeRenderer::connection_security_tooltip(ConnectionSecurity::Https {
            tls_version: TlsVersion::Tls13,
            certificate_valid: false,
            mixed_content: MixedContent::None,
        }),
        "HTTPS · TLS 1.3 · certificate error"
    );
    assert_eq!(
        ChromeRenderer::connection_security_tooltip(ConnectionSecurity::Http),
        "Not secure · HTTP"
    );
    assert_eq!(
        ChromeRenderer::connection_security_tooltip(ConnectionSecurity::Unknown),
        "Connection security unknown"
    );
}

#[test]
fn connection_security_tooltip_names_mixed_insecure_content_only_when_reported() {
    assert_eq!(
        ChromeRenderer::connection_security_tooltip(ConnectionSecurity::Https {
            tls_version: TlsVersion::Tls13,
            certificate_valid: true,
            mixed_content: MixedContent::Displayed,
        }),
        "HTTPS · TLS 1.3 · certificate valid · displayed insecure content"
    );
    assert_eq!(
        ChromeRenderer::connection_security_tooltip(ConnectionSecurity::Https {
            tls_version: TlsVersion::Tls12,
            certificate_valid: true,
            mixed_content: MixedContent::Ran,
        }),
        "HTTPS · TLS 1.2 · certificate valid · ran insecure content"
    );
    assert_eq!(
        ChromeRenderer::connection_security_tooltip(ConnectionSecurity::Https {
            tls_version: TlsVersion::Tls13,
            certificate_valid: true,
            mixed_content: MixedContent::None,
        }),
        "HTTPS · TLS 1.3 · certificate valid"
    );
}

#[test]
fn connection_security_icons_match_https_http_and_unknown_states() {
    assert_eq!(
        ChromeRenderer::connection_security_icon(ConnectionSecurity::Https {
            tls_version: TlsVersion::Tls13,
            certificate_valid: true,
            mixed_content: MixedContent::None,
        }),
        RailIcon::Lock
    );
    assert_eq!(
        ChromeRenderer::connection_security_icon(ConnectionSecurity::Https {
            tls_version: TlsVersion::Tls13,
            certificate_valid: false,
            mixed_content: MixedContent::None,
        }),
        RailIcon::LockOpen
    );
    assert_eq!(
        ChromeRenderer::connection_security_icon(ConnectionSecurity::Http),
        RailIcon::LockOpen
    );
    assert_eq!(
        ChromeRenderer::connection_security_icon(ConnectionSecurity::Unknown),
        RailIcon::Globe
    );
}

#[test]
fn workspace_menu_anchor_follows_rail_and_stays_inside_the_window() {
    let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
    let anchor = ChromeRenderer::workspace_menu_anchor(screen, true, 280.0, 240.0);
    assert_eq!(anchor.x, RAIL_WIDTH_EXPANDED + 8.0);
    assert_eq!(anchor.y, TOP_HUD_HEIGHT + 4.0);

    let collapsed = ChromeRenderer::workspace_menu_anchor(screen, false, 280.0, 240.0);
    assert_eq!(collapsed.x, RAIL_WIDTH_COLLAPSED + 8.0);

    let narrow = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(220.0, 180.0));
    let clamped = ChromeRenderer::workspace_menu_anchor(narrow, true, 280.0, 240.0);
    assert!(clamped.x >= narrow.left() + 6.0);
    assert!(clamped.y >= narrow.top() + 6.0);
}

#[test]
fn top_hud_hover_sets_the_native_tooltip() {
    let mut state = ChromeState::default();
    let ctx = egui::Context::default();
    let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
    // Center of the Back button in the top HUD (workspace + spacing + button).
    let pointer = pos2(RAIL_WIDTH_EXPANDED + 8.0 + 148.0 + 4.0 + 14.0, 22.0);
    let mut actions = Vec::new();
    let mut raw = egui::RawInput::default();
    raw.screen_rect = Some(screen);
    raw.events.push(egui::Event::PointerMoved(pointer));
    clear_textures(&ctx, raw, |ui| {
        ChromeRenderer::build_top_hud(ui.ctx(), &mut state, &mut actions);
    });
    let mut raw = egui::RawInput::default();
    raw.screen_rect = Some(screen);
    raw.events.push(egui::Event::PointerMoved(pointer));
    clear_textures(&ctx, raw, |ui| {
        ChromeRenderer::build_top_hud(ui.ctx(), &mut state, &mut actions);
    });
    let mut raw = egui::RawInput::default();
    raw.screen_rect = Some(screen);
    raw.events.push(egui::Event::PointerMoved(pointer));
    clear_textures(&ctx, raw, |ui| {
        ChromeRenderer::build_top_hud(ui.ctx(), &mut state, &mut actions);
    });
    assert!(state.tooltip.is_some(), "tooltip was {:?}", state.tooltip);
    assert_eq!(
        state.tooltip.as_ref().map(|tooltip| tooltip.text.as_str()),
        Some("Back")
    );
}

fn assert_top_hud_connection_tooltip(status: ConnectionSecurity, expected: &str) {
    let mut state = ChromeState::default();
    let ctx = egui::Context::default();
    let screen = top_hud_screen();
    let mut active = tab(7, "Example", "https://example.com");
    active.connection_security = status;
    state.tabs = vec![active];
    state.active_tab_id = Some(7);
    // Center of the URL bar security icon (workspace + nav buttons + URL
    // field inner margin + half of the 14px icon) in the 1280x800 HUD.
    let pointer = pos2(
        RAIL_WIDTH_EXPANDED + 8.0 + 148.0 + 4.0 + 3.0 * (TOP_HUD_BUTTON_SIZE + 4.0) + 15.0,
        22.0,
    );
    let mut actions = Vec::new();
    // egui needs a hover frame before the tooltip settles.
    for _ in 0..3 {
        let _ = run_top_hud_frame(
            &ctx,
            screen,
            vec![egui::Event::PointerMoved(pointer)],
            &mut state,
            &mut actions,
        );
    }
    assert_eq!(
        state.tooltip.as_ref().map(|tooltip| tooltip.text.as_str()),
        Some(expected)
    );
    assert!(
        actions.is_empty(),
        "hovering the connection security icon must not emit actions: {actions:?}"
    );
}

#[test]
fn top_hud_hover_shows_https_tls_status_tooltip() {
    assert_top_hud_connection_tooltip(
        ConnectionSecurity::Https {
            tls_version: TlsVersion::Tls13,
            certificate_valid: true,
            mixed_content: MixedContent::None,
        },
        "HTTPS · TLS 1.3 · certificate valid",
    );
}

#[test]
fn top_hud_hover_shows_mixed_content_tooltip() {
    assert_top_hud_connection_tooltip(
        ConnectionSecurity::Https {
            tls_version: TlsVersion::Tls13,
            certificate_valid: true,
            mixed_content: MixedContent::Displayed,
        },
        "HTTPS · TLS 1.3 · certificate valid · displayed insecure content",
    );
}

#[test]
fn top_hud_hover_shows_http_not_secure_tooltip() {
    assert_top_hud_connection_tooltip(ConnectionSecurity::Http, "Not secure · HTTP");
}

#[test]
fn top_hud_hover_shows_unknown_security_tooltip() {
    assert_top_hud_connection_tooltip(ConnectionSecurity::Unknown, "Connection security unknown");
}

#[test]
fn page_tooltip_anchor_follows_row_and_stays_over_the_page() {
    let rail = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(RAIL_WIDTH_EXPANDED, 800.0));
    let row = egui::Rect::from_min_size(pos2(6.0, 200.0), vec2(168.0, 36.0));
    let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
    let anchor = page_tooltip_anchor(
        rail,
        row,
        screen,
        TOOLTIP_MAX_WIDTH,
        TOOLTIP_HEIGHT_EXPANDED,
    );
    assert_eq!(
        anchor,
        pos2(
            RAIL_WIDTH_EXPANDED + 8.0,
            row.center().y - TOOLTIP_HEIGHT_EXPANDED * 0.5,
        )
    );
    assert_eq!(anchor.y + TOOLTIP_HEIGHT_EXPANDED * 0.5, row.center().y);
    assert!(anchor.x >= rail.right());
    assert!(anchor.x + TOOLTIP_MAX_WIDTH <= screen.right());
    assert!(anchor.y + TOOLTIP_HEIGHT_EXPANDED <= screen.bottom());
}

#[test]
fn page_tooltip_anchor_clamps_near_screen_bottom() {
    let rail = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(RAIL_WIDTH_EXPANDED, 800.0));
    let row = egui::Rect::from_min_size(pos2(6.0, 790.0), vec2(168.0, 36.0));
    let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
    let anchor = page_tooltip_anchor(
        rail,
        row,
        screen,
        TOOLTIP_MAX_WIDTH,
        TOOLTIP_HEIGHT_EXPANDED,
    );
    assert_eq!(anchor.y, 800.0 - TOOLTIP_HEIGHT_EXPANDED - 6.0);
    assert!(anchor.y + TOOLTIP_HEIGHT_EXPANDED <= screen.bottom());
}

#[test]
fn advance_command_selection_handles_keys_and_edges() {
    assert_eq!(advance_command_selection(0, 0, false, false), 0);
    assert_eq!(advance_command_selection(7, 0, true, true), 0);
    assert_eq!(advance_command_selection(0, 5, false, false), 0);
    assert_eq!(advance_command_selection(2, 5, false, true), 3);
    assert_eq!(advance_command_selection(4, 5, false, true), 4);
    assert_eq!(advance_command_selection(0, 5, true, false), 4);
    assert_eq!(advance_command_selection(2, 5, true, false), 1);
    assert_eq!(advance_command_selection(2, 5, true, true), 2);
    assert_eq!(advance_command_selection(99, 5, false, true), 4);
}

#[test]
fn palette_row_fill_prefers_keyboard_selection_over_hover() {
    let palette = &ChromePalette::DARK;
    assert_eq!(
        palette_row_fill(palette, true, true),
        palette.palette_row_selected
    );
    assert_eq!(
        palette_row_fill(palette, true, false),
        palette.palette_row_selected
    );
    assert_eq!(
        palette_row_fill(palette, false, true),
        palette.palette_row_hover
    );
    assert_eq!(
        palette_row_fill(palette, false, false),
        Color32::TRANSPARENT
    );
}

#[test]
fn theme_maps_system_appearance_and_defaults_to_dark() {
    use winit::window::Theme;

    assert_eq!(ChromeTheme::default(), ChromeTheme::Dark);
    assert_eq!(ChromeTheme::from_winit(None), ChromeTheme::Dark);
    assert_eq!(
        ChromeTheme::from_winit(Some(Theme::Dark)),
        ChromeTheme::Dark
    );
    assert_eq!(
        ChromeTheme::from_winit(Some(Theme::Light)),
        ChromeTheme::Light
    );
}

#[test]
fn light_palette_keeps_contrast_and_differs_from_dark() {
    let dark = &ChromePalette::DARK;
    let light = &ChromePalette::LIGHT;

    assert_ne!(dark.rail_bg, light.rail_bg);
    assert_ne!(dark.text, light.text);
    assert_ne!(dark.palette_bg, light.palette_bg);
    assert_ne!(dark.tooltip_bg, light.tooltip_bg);

    // The light rail must be brighter than its text, while the dark rail
    // is darker than its text. This catches inverted palette entries.
    let lum = |color: Color32| {
        0.2126 * color.r() as f32 + 0.7152 * color.g() as f32 + 0.0722 * color.b() as f32
    };
    assert!(lum(light.rail_bg) > lum(light.text));
    assert!(lum(dark.rail_bg) < lum(dark.text));

    // Selected rows need a visible fill in both themes.
    assert_ne!(light.palette_row_selected, Color32::TRANSPARENT);
    assert_ne!(light.palette_row_hover, Color32::TRANSPARENT);
}

#[test]
fn truncate_title_counts_unicode_scalar_values() {
    assert_eq!(truncate_title("short", 24), "short");
    assert_eq!(
        truncate_title("123456789012345678901234", 24),
        "123456789012345678901234"
    );
    assert_eq!(
        truncate_title("1234567890123456789012345", 24),
        "123456789012345678901234…"
    );
    assert_eq!(truncate_title("日本語タイトル", 4), "日本語タ…");
    assert_eq!(truncate_title("abc", 0), "…");
}

#[test]
fn truncate_title_sanitizes_controls_and_bidi_format_characters() {
    let raw = "Bank\u{202E}fdp.exe\u{202C}\nTab\u{2066}spoof\u{2069}\u{0007}";
    let sanitized = truncate_title(raw, 100);
    assert!(!sanitized.contains('\n'));
    assert!(!sanitized.contains('\u{0007}'));
    assert!(!sanitized.contains('\u{202E}'));
    assert!(!sanitized.contains('\u{2066}'));
    assert_eq!(sanitized, "Bank fdp.exe  Tab spoof  ");
    assert_eq!(truncate_title("abcdef\u{202E}ghij", 5), "abcde…");
    assert_eq!(sanitize_chrome_text("ok\u{200B}"), "ok ");
}

#[test]
fn clamp_command_selection_handles_empty_and_out_of_range_values() {
    assert_eq!(clamp_command_selection(10, 0), 0);
    assert_eq!(clamp_command_selection(0, 0), 0);
    assert_eq!(clamp_command_selection(3, 5), 3);
    assert_eq!(clamp_command_selection(9, 5), 4);
}

#[test]
fn empty_palette_offers_actions_then_open_tabs() {
    let prefs = BrowserPreferences::default();
    let items = command_palette_items(
        "",
        &[tab(1, "Rust", "https://rust-lang.org")],
        Some(1),
        &prefs,
    );
    assert_eq!(items[0].action, CommandAction::NewTab(None));
    assert_eq!(items[1].action, CommandAction::TogglePinTab(1));
    assert_eq!(items[2].action, CommandAction::HibernateAll);
    assert_eq!(items[3].action, CommandAction::ToggleRail);
    assert_eq!(items[4].action, CommandAction::OpenSettings);
    assert_eq!(items[5].action, CommandAction::OpenBrowserImport);
    assert_eq!(items[6].action, CommandAction::OpenDownloads);
    assert_eq!(items[7].action, CommandAction::OpenHistory);
    assert_eq!(items[8].action, CommandAction::Print);
    assert_eq!(items[9].action, CommandAction::SelectTab(1));
    assert_eq!(items[10].action, CommandAction::BookmarkActiveTab);
    assert_eq!(items[11].action, CommandAction::OpenBookmarkManager);
    assert_eq!(items[12].action, CommandAction::NewPrivateWindow);
}

#[test]
fn palette_finds_incognito_action_and_marks_private_tabs() {
    let prefs = BrowserPreferences::default();
    let items = command_palette_items("private", &[], None, &prefs);
    assert!(items
        .iter()
        .any(|item| item.action == CommandAction::NewPrivateWindow));

    let mut private = tab(4, "Secret", "https://secret.example");
    private.workspace_id = Workspace::PRIVATE_ID;
    private.workspace_name = Workspace::PRIVATE_NAME.to_string();
    let items = command_palette_items("secret", &[private], None, &prefs);
    assert!(items.iter().any(|item| {
        item.icon == String::from(ICON_VISIBILITY_OFF) && item.action == CommandAction::SelectTab(4)
    }));
}

#[test]
fn palette_finds_the_downloads_bubble() {
    let items = command_palette_items("download", &[], None, &BrowserPreferences::default());
    assert!(items
        .iter()
        .any(|item| item.action == CommandAction::OpenDownloads));
}

#[test]
fn palette_icons_are_registered_material_glyphs() {
    let prefs = BrowserPreferences::default();
    let mut private = tab(9, "Secret", "https://secret.example");
    private.workspace_id = Workspace::PRIVATE_ID;
    let tabs = vec![tab(1, "Docs", "https://docs.example"), private];

    for query in [
        "", "private", "bookmark", "download", "export", "history", "settings",
    ] {
        let items = command_palette_items(query, &tabs, Some(1), &prefs);
        assert!(!items.is_empty(), "no palette rows for {query:?}");
        for item in items {
            let is_material_glyph = item.icon.chars().count() == 1
                && item.icon.chars().all(|glyph| {
                    matches!(
                        glyph,
                        '\u{E000}'..='\u{F8FF}'
                            | '\u{F0000}'..='\u{FFFFD}'
                            | '\u{100000}'..='\u{10FFFD}'
                    )
                });
            assert!(
                is_material_glyph,
                "palette icon {:?} for {:?} is not a Material Symbols glyph",
                item.icon, item.label
            );
        }
    }
}

#[test]
fn palette_finds_the_history_manager() {
    let items = command_palette_items("history", &[], None, &BrowserPreferences::default());
    assert!(items
        .iter()
        .any(|item| item.action == CommandAction::OpenHistory));

    let mut state = ChromeState::default();
    let mut actions = Vec::new();
    apply_command_item(&CommandAction::OpenHistory, &mut state, &mut actions);
    assert_eq!(actions, vec![UiAction::OpenHistory]);
}

#[test]
fn palette_finds_portable_export_actions() {
    let items = command_palette_items("export", &[], None, &BrowserPreferences::default());
    assert!(items
        .iter()
        .any(|item| item.action == CommandAction::ExportBookmarks));
    assert!(items
        .iter()
        .any(|item| item.action == CommandAction::ExportHistory));

    let mut state = ChromeState::default();
    let mut actions = Vec::new();
    apply_command_item(&CommandAction::ExportBookmarks, &mut state, &mut actions);
    assert_eq!(
        actions,
        vec![UiAction::ExportBrowserData {
            bookmarks: true,
            history: false,
        }]
    );

    actions.clear();
    apply_command_item(&CommandAction::ExportHistory, &mut state, &mut actions);
    assert_eq!(
        actions,
        vec![UiAction::ExportBrowserData {
            bookmarks: false,
            history: true,
        }]
    );
}

#[test]
fn history_manager_filters_and_formats_entries() {
    let items = vec![
        HistoryItem {
            url: "https://docs.example/rust".to_string(),
            title: "Rust docs".to_string(),
            visit_count: 2,
            last_visited: 3_600,
        },
        HistoryItem {
            url: "https://news.example".to_string(),
            title: "News".to_string(),
            visit_count: 1,
            last_visited: 100_000,
        },
    ];

    assert_eq!(filter_history(&items, "").len(), 2);
    assert_eq!(filter_history(&items, "RUST").len(), 1);
    assert_eq!(filter_history(&items, "news.example").len(), 1);
    assert!(filter_history(&items, "missing").is_empty());
    assert_eq!(filter_history_indices(&items, "RUST"), vec![0]);
    assert_eq!(filter_history_indices(&items, ""), vec![0, 1]);

    let mut state = ChromeState::default();
    assert_eq!(state.history_visible_count, HISTORY_VISIBLE_PAGE_SIZE);
    state.open_history();
    state.show_more_history();
    assert_eq!(state.history_visible_count, HISTORY_VISIBLE_PAGE_SIZE * 2);
    state.close_history();
    assert_eq!(state.history_visible_count, HISTORY_VISIBLE_PAGE_SIZE);

    assert_eq!(format_history_time(100_000, 100_000), "just now");
    assert_eq!(format_history_time(100_000, 100_050), "just now");
    assert_eq!(format_history_time(100_000, 100_100), "1m ago");
    assert_eq!(format_history_time(90, 3_600), "58m ago");
    assert_eq!(format_history_time(0, 7_200), "2h ago");
    assert_eq!(format_history_time(0, 100_000), "yesterday");
    assert_eq!(format_history_time(0, 500_000), "5d ago");
}

#[test]
fn history_overlay_is_modal_and_exclusive() {
    let mut state = ChromeState::default();
    assert!(!state.has_modal_overlay());

    state.open_history();
    assert!(state.history_open);
    assert!(state.has_modal_overlay());

    state.open_bookmark_manager();
    assert!(!state.history_open);
    assert!(state.bookmark_manager_open);

    state.open_history();
    state.set_history(Vec::new());
    state.close_history();
    assert!(!state.history_open);
    assert!(!state.has_modal_overlay());
}

#[test]
fn command_palette_bookmarks_the_active_tab_and_confirms() {
    let items = command_palette_items(
        "bookmark",
        &[tab(9, "Docs", "https://docs.example")],
        Some(9),
        &BrowserPreferences::default(),
    );
    assert!(items
        .iter()
        .any(|item| item.action == CommandAction::BookmarkActiveTab));

    let mut state = ChromeState::default();
    state.active_tab_id = Some(9);
    state.command_palette_open = true;
    let mut actions = Vec::new();
    apply_command_item(&CommandAction::BookmarkActiveTab, &mut state, &mut actions);
    assert_eq!(actions, vec![UiAction::AddBookmark { tab_id: 9 }]);
    assert!(!state.command_palette_open);
    assert_eq!(state.pending_toasts.len(), 1);
    state.promote_pending_toast();
    let toast = state.toast.expect("bookmark confirmation toast");
    assert_eq!(toast.kind, ToastKind::Success);
    assert_eq!(toast.title, "Bookmark saved");
}

#[test]
fn active_bookmark_key_matches_only_the_active_workspace_url() {
    let mut state = ChromeState::default();
    state.tabs = vec![tab(9, "Docs", "https://docs.example")];
    state.active_tab_id = Some(9);
    assert_eq!(active_bookmark_key(&state), None);

    state.bookmarks = vec![bookmark(-1, "Docs", "https://docs.example", "Personal")];
    assert_eq!(
        active_bookmark_key(&state),
        Some((1, "https://docs.example".to_string()))
    );

    state.bookmarks[0].workspace_id = 2;
    assert_eq!(active_bookmark_key(&state), None);
}

#[test]
fn bookmark_star_outline_is_a_closed_ten_point_path() {
    let rect = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(12.0, 12.0));
    let points = bookmark_star_points(rect);
    assert_eq!(points.len(), 11);
    assert_eq!(points.first(), points.last());
    assert!(points.iter().any(|point| point.y < 1.0));
    assert!(points.iter().any(|point| (1.0..5.0).contains(&point.y)));
}

#[test]
fn command_palette_removes_bookmark_and_confirms() {
    let mut state = ChromeState::default();
    state.tabs = vec![tab(9, "Docs", "https://docs.example")];
    state.active_tab_id = Some(9);
    state.bookmarks = vec![bookmark(-1, "Docs", "https://docs.example", "Personal")];
    state.command_palette_open = true;
    let mut actions = Vec::new();

    apply_command_item(&CommandAction::BookmarkActiveTab, &mut state, &mut actions);

    assert_eq!(
        actions,
        vec![UiAction::DeleteBookmark {
            workspace_id: 1,
            url: "https://docs.example".to_string(),
        }]
    );
    assert!(!state.command_palette_open);
    assert_eq!(state.pending_toasts.len(), 1);
    state.promote_pending_toast();
    let toast = state.toast.expect("bookmark removal toast");
    assert_eq!(toast.kind, ToastKind::Success);
    assert_eq!(toast.title, "Bookmark removed");
}

#[test]
fn palette_finds_the_bookmark_manager() {
    let items = command_palette_items("bookmark", &[], None, &BrowserPreferences::default());
    assert!(items
        .iter()
        .any(|item| item.action == CommandAction::OpenBookmarkManager));
}

#[test]
fn download_labels_and_sizes_are_native_readable() {
    assert_eq!(
        download_state_label(DownloadState::InProgress),
        "Downloading"
    );
    assert_eq!(download_state_label(DownloadState::Completed), "Completed");
    assert_eq!(download_state_label(DownloadState::Scanning), "Scanning");
    assert_eq!(download_state_label(DownloadState::Blocked), "Blocked");
    assert_eq!(format_download_bytes(0), "0 B");
    assert_eq!(format_download_bytes(-5), "0 B");
    assert_eq!(format_download_bytes(512), "512 B");
    assert_eq!(format_download_bytes(2048), "2.0 KB");
    assert_eq!(format_download_bytes(3 * 1024 * 1024), "3.0 MB");
    assert_eq!(
        download_engine_label(DownloadEngine::Parallel, 8),
        "Parallel · 8 connections"
    );
    assert_eq!(download_engine_label(DownloadEngine::Parallel, 1), "Native");
    assert_eq!(download_engine_label(DownloadEngine::Cef, 1), "CEF");
}

#[test]
fn download_eta_formats_remaining_time() {
    assert_eq!(download_eta_label(0, 1_000, 100), "ETA 10s");
    assert_eq!(download_eta_label(0, 120_000, 1_000), "ETA 2m 0s");
    assert_eq!(download_eta_label(0, 7_200_000, 1_000), "ETA 2h 0m");
}

#[test]
fn download_eta_is_hidden_without_usable_speed_or_remaining_bytes() {
    assert_eq!(download_eta_label(0, 1_000, 0), "");
    assert_eq!(download_eta_label(0, 0, 100), "");
    assert_eq!(download_eta_label(1_000, 1_000, 100), "");
}

#[test]
fn palette_filters_tabs_case_insensitively() {
    let tabs = [
        tab(1, "Rust Language", "https://rust-lang.org"),
        tab(2, "Docs", "https://docs.rs"),
    ];
    let items = command_palette_items("RUST", &tabs, Some(1), &BrowserPreferences::default());
    assert!(items
        .iter()
        .any(|item| item.action == CommandAction::SelectTab(1)));
    assert!(!items
        .iter()
        .any(|item| item.action == CommandAction::SelectTab(2)));
}

#[test]
fn palette_offers_navigation_and_new_tab_for_queries() {
    let items = command_palette_items("hello world", &[], Some(7), &BrowserPreferences::default());
    assert_eq!(items[0].label, "Search in this tab");
    assert_eq!(
        items[0].action,
        CommandAction::Navigate {
            tab_id: 7,
            url: format!("{DEFAULT_SEARCH_URL_PREFIX}hello+world"),
        }
    );
    assert_eq!(items[1].label, "Search in a new tab");
    assert_eq!(
        items[1].action,
        CommandAction::NewTab(Some(format!("{DEFAULT_SEARCH_URL_PREFIX}hello+world")))
    );
}

#[test]
fn palette_labels_address_navigation_for_this_and_new_tabs() {
    let items = command_palette_items("example.com", &[], Some(7), &BrowserPreferences::default());
    assert_eq!(items[0].label, "Open in this tab");
    assert_eq!(
        items[0].action,
        CommandAction::Navigate {
            tab_id: 7,
            url: "https://example.com".to_string(),
        }
    );
    assert_eq!(items[1].label, "Open in a new tab");
    assert_eq!(
        items[1].action,
        CommandAction::NewTab(Some("https://example.com".to_string()))
    );
}

#[test]
fn palette_offers_devtools_action() {
    let items = command_palette_items("devtools", &[], Some(7), &BrowserPreferences::default());
    assert!(items
        .iter()
        .any(|item| item.action == CommandAction::OpenDevTools));

    let mut state = ChromeState::default();
    state.active_tab_id = Some(7);
    state.command_palette_open = true;
    let mut actions = Vec::new();
    apply_command_item(&CommandAction::OpenDevTools, &mut state, &mut actions);
    assert_eq!(actions, vec![UiAction::OpenDevTools { tab_id: 7 }]);
    assert!(!state.command_palette_open);
}

#[test]
fn palette_offers_print_action() {
    let items = command_palette_items("print", &[], Some(7), &BrowserPreferences::default());
    assert!(items.iter().any(|item| item.action == CommandAction::Print));

    let mut state = ChromeState::default();
    state.active_tab_id = Some(7);
    state.command_palette_open = true;
    let mut actions = Vec::new();
    apply_command_item(&CommandAction::Print, &mut state, &mut actions);
    assert_eq!(actions, vec![UiAction::Print { tab_id: 7 }]);
    assert!(!state.command_palette_open);
}

#[test]
fn default_state_shows_the_workspace_rail() {
    let state = ChromeState::default();
    assert!(state.rail_expanded);
    assert!(!state.command_palette_open);
    assert_eq!(state.command_selection, 0);
}

#[test]
fn find_bar_geometry_stays_centered_and_inside_the_viewport() {
    let normal = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1440.0, 900.0));
    let (width, x, y) = find_bar_geometry(normal);
    assert_eq!(width, 640.0);
    assert_eq!(x, 400.0);
    assert_eq!(y, 14.0);

    let secondary_display = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(2880.0, 1800.0));
    let (width, x, y) = find_bar_geometry(secondary_display);
    assert_eq!(width, 640.0);
    assert_eq!(x, 1120.0);
    assert_eq!(y, 14.0);

    let tiny = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 60.0));
    let (width, x, y) = find_bar_geometry(tiny);
    assert_eq!(width, 184.0);
    assert_eq!(x, 8.0);
    assert_eq!(y, 4.0);
}

#[test]
fn loading_spinner_rotates_and_spaces_its_segments() {
    let start = loading_spinner_angle(0.0, 0, 12);
    assert_eq!(start, 0.0);

    let next_segment = loading_spinner_angle(0.0, 1, 12);
    assert!((next_segment - start - std::f32::consts::TAU / 12.0).abs() < 0.0001);

    let later = loading_spinner_angle(0.5, 0, 12);
    assert!(later > start);
    assert!((later - std::f32::consts::TAU * 0.55).abs() < 0.0001);
}

#[test]
fn loading_spinner_points_stay_on_its_circle() {
    let center = pos2(10.0, 20.0);
    let radius = 8.0;
    let point = loading_spinner_point(center, radius, 0.0);
    assert!((point.x - 18.0).abs() < 0.0001);
    assert!((point.y - 20.0).abs() < 0.0001);

    let point = loading_spinner_point(center, radius, std::f32::consts::FRAC_PI_2);
    assert!((point.x - 10.0).abs() < 0.0001);
    assert!((point.y - 28.0).abs() < 0.0001);
}

#[test]
fn state_open_palette_seeds_query_and_close_resets_it() {
    let mut state = ChromeState::default();
    state.omnibox_text = "https://example.com".to_string();
    state.open_command_palette();
    assert!(state.command_palette_open);
    assert_eq!(state.command_palette_query, "https://example.com");
    assert!(state.command_palette_focus_requested);
    assert!(!state.command_palette_select_all_requested);

    state.close_command_palette();
    assert!(!state.command_palette_open);
    assert!(state.command_palette_query.is_empty());
    assert!(!state.command_palette_focus_requested);
    assert!(!state.command_palette_select_all_requested);
}

#[test]
fn palette_text_selection_is_deferred_until_input_has_focus() {
    let mut state = ChromeState::default();
    state.omnibox_text = "https://duckduckgo.com".to_string();
    state.open_command_palette();

    // First overlay frame requests focus; the selection must wait.
    let focus_before = state.command_palette_focus_requested;
    let select_all_before = state.command_palette_select_all_requested;
    assert!(focus_before);
    assert!(!select_all_before);

    state.command_palette_focus_requested =
        focus_request_after_render(focus_before, state.command_palette_focus_requested);
    state.command_palette_select_all_requested = focus_before;
    assert!(!state.command_palette_focus_requested);
    assert!(state.command_palette_select_all_requested);

    // Second overlay frame consumes the selection request.
    state.command_palette_select_all_requested = false;
    assert!(!state.command_palette_select_all_requested);
}

#[test]
fn initial_theme_is_selected_once_and_preferences_do_not_track_os_theme() {
    let mut state = ChromeState::default();
    state.set_initial_theme(ChromeTheme::Light);
    assert_eq!(state.theme, ChromeTheme::Light);

    // Preferences no longer carry a theme override and cannot switch the
    // palette polarity; active workspace colour themes the app instead.
    state.set_preferences(BrowserPreferences::default());
    assert_eq!(state.theme, ChromeTheme::Light);
    state.set_initial_theme(ChromeTheme::Dark);
    assert_eq!(state.theme, ChromeTheme::Dark);

    let mut make_workspace = |color: WorkspaceColor| {
        state.workspaces = vec![WorkspaceInfo {
            id: 7,
            name: "Studio".to_string(),
            icon: WorkspaceIcon::Palette,
            color,
            storage_mode: None,
            is_default: true,
            is_active: true,
        }];
        state.active_workspace_id = 7;
        state.palette()
    };
    let green_palette = make_workspace(WorkspaceColor::Green);
    let red_palette = make_workspace(WorkspaceColor::Red);
    assert_ne!(green_palette.rail_bg, ChromePalette::DARK.rail_bg);
    assert_ne!(green_palette.menu_bg, ChromePalette::DARK.menu_bg);
    assert_ne!(green_palette.palette_bg, ChromePalette::DARK.palette_bg);
    assert_ne!(green_palette.rail_bg, red_palette.rail_bg);
    assert_ne!(green_palette.menu_bg, red_palette.menu_bg);
}

#[test]
fn workspace_color_tints_whole_native_chrome_palette() {
    let mut state = ChromeState::default();
    let before = state.palette();
    state.workspaces = vec![WorkspaceInfo {
        id: 7,
        name: "Studio".to_string(),
        icon: WorkspaceIcon::Palette,
        color: WorkspaceColor::Green,
        storage_mode: None,
        is_default: true,
        is_active: true,
    }];
    state.active_workspace_id = 7;

    let tinted = state.palette();
    assert_ne!(tinted.rail_accent, before.rail_accent);
    assert_ne!(tinted.rail_bg, ChromePalette::DARK.rail_bg);
    assert_ne!(tinted.menu_bg, ChromePalette::DARK.menu_bg);
    assert_ne!(tinted.palette_bg, ChromePalette::DARK.palette_bg);
    assert_ne!(tinted.rail_row_active, ChromePalette::DARK.rail_row_active);
}

#[test]
fn preferences_do_not_override_a_manual_rail_toggle() {
    let mut state = ChromeState::default();
    state.rail_expanded = false;
    state.set_preferences(BrowserPreferences {
        rail_expanded: true,
        search_engine: SearchEngine::Google,
        ..BrowserPreferences::default()
    });

    assert!(!state.rail_expanded);
    assert_eq!(state.preferences.search_engine, SearchEngine::Google);
}

#[test]
fn rail_toggle_emits_a_persistable_action() {
    let mut state = ChromeState::default();
    let initial = state.rail_expanded;
    let mut actions = Vec::new();
    state.toggle_rail(&mut actions);

    assert_eq!(state.rail_expanded, !initial);
    assert!(
        matches!(actions.as_slice(), [UiAction::SetRailExpanded(expanded)] if *expanded == state.rail_expanded)
    );
}

#[test]
fn settings_overlay_is_exclusive_and_dismissable() {
    let mut state = ChromeState::default();
    state.omnibox_text = "https://example.com".to_string();
    state.open_command_palette();
    state.open_tab_menu(1, pos2(190.0, 200.0));
    state.open_settings();

    assert!(state.settings_open);
    assert!(state.has_modal_overlay());
    assert!(state.has_overlay());
    assert!(!state.command_palette_open);
    assert!(state.menu.is_none());
    assert!(!state.command_palette_focus_requested);
    assert_eq!(state.settings_draft, state.preferences);

    state.close_settings();
    assert!(!state.has_overlay());
}

#[test]
fn settings_overlay_opens_on_the_requested_page() {
    let mut state = ChromeState::default();
    assert_eq!(state.settings_tab, SettingsTab::General);

    state.open_settings_tab(SettingsTab::Workspaces);
    assert!(state.settings_open);
    assert_eq!(state.settings_tab, SettingsTab::Workspaces);

    state.close_settings();
    state.open_settings();
    assert_eq!(state.settings_tab, SettingsTab::General);
}

fn bubble_download(id: u32, state: DownloadState) -> DownloadInfo {
    DownloadInfo {
        id,
        tab_id: 1,
        url: format!("https://example.com/file-{id}.zip"),
        suggested_name: format!("file-{id}.zip"),
        full_path: format!("/Users/test/Downloads/file-{id}.zip"),
        received_bytes: 25 * i64::from(id),
        total_bytes: 100,
        percent_complete: (25 * id) as i32,
        current_speed: 4096,
        state,
        engine: DownloadEngine::Parallel,
        segments: 8,
        temp_path: format!("/Users/test/Downloads/file-{id}.zip.kasumi.part"),
        started_at: 100,
        updated_at: 100,
    }
}

#[test]
fn downloads_bubble_renders_multiple_downloads_without_invalid_layout() {
    let ctx = egui::Context::default();
    let mut state = ChromeState::default();
    state.open_downloads();
    state
        .downloads
        .push(bubble_download(1, DownloadState::InProgress));
    state
        .downloads
        .push(bubble_download(2, DownloadState::Paused));
    state
        .downloads
        .push(bubble_download(3, DownloadState::Completed));
    state
        .downloads
        .push(bubble_download(4, DownloadState::Scanning));
    state
        .downloads
        .push(bubble_download(5, DownloadState::Blocked));
    let mut actions = Vec::new();

    // egui caches an Area's measured size. Render several frames so a widget
    // that reports an infinite width cannot poison the next frame's centering
    // math with a NaN max rect.
    for _ in 0..3 {
        clear_textures(
            &ctx,
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    pos2(0.0, 0.0),
                    vec2(1280.0, 800.0),
                )),
                ..Default::default()
            },
            |ui| ChromeRenderer::build_downloads_bubble(ui.ctx(), &mut state, &mut actions),
        );
        if let Some(area) = egui::AreaState::load(&ctx, egui::Id::new("kasumi_downloads_bubble")) {
            let size = area.size.unwrap_or_default();
            assert!(
                size.x.is_finite() && size.y.is_finite(),
                "Downloads bubble area size must stay finite: {size:?}"
            );
        }
    }

    assert!(actions.is_empty());
    assert!(state.downloads_open);
}

#[test]
fn bookmark_manager_renders_search_and_editor_without_invalid_layout() {
    let ctx = egui::Context::default();
    let mut state = ChromeState::default();
    state.bookmark_manager_open = true;
    state.workspaces = vec![WorkspaceInfo {
        id: 1,
        name: "Personal".to_string(),
        icon: WorkspaceIcon::Work,
        color: WorkspaceColor::Blue,
        storage_mode: None,
        is_default: true,
        is_active: true,
    }];
    state.bookmarks = vec![bookmark(
        1,
        "Rust docs",
        "https://doc.rust-lang.org",
        "Personal",
    )];
    state.bookmark_search_query = "rust".to_string();
    state.selected_bookmark_key = Some((1, "https://doc.rust-lang.org".to_string()));
    state.bookmark_title_draft = "Rust docs".to_string();
    state.bookmark_url_draft = "https://doc.rust-lang.org".to_string();
    state.bookmark_workspace_id_draft = 1;
    state.bookmark_folder_draft = "Personal".to_string();
    let mut actions = Vec::new();

    for _ in 0..3 {
        clear_textures(
            &ctx,
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    pos2(0.0, 0.0),
                    vec2(1280.0, 800.0),
                )),
                ..Default::default()
            },
            |ui| ChromeRenderer::build_bookmark_manager(ui.ctx(), &mut state, &mut actions),
        );
        if let Some(area) = egui::AreaState::load(&ctx, egui::Id::new("kasumi_bookmark_manager")) {
            let size = area.size.unwrap_or_default();
            assert!(
                size.x.is_finite() && size.y.is_finite(),
                "Bookmark manager area size must stay finite: {size:?}"
            );
        }
    }

    assert!(actions.is_empty());
    assert!(state.bookmark_manager_open);
}

#[test]
fn download_summary_aggregates_multiple_downloads() {
    let downloads = vec![
        bubble_download(1, DownloadState::InProgress),
        bubble_download(2, DownloadState::Paused),
        bubble_download(3, DownloadState::Completed),
        bubble_download(4, DownloadState::Canceled),
    ];
    let summary = DownloadSummary::from_downloads(&downloads);

    assert_eq!(summary.active, 2);
    assert_eq!(summary.completed, 1);
    assert_eq!(summary.failed, 1);
    // Canceled rows are excluded from the aggregate byte totals.
    assert_eq!(summary.received, 25 + 50 + 75);
    assert_eq!(summary.total, 300);
    // Only the in-progress row contributes speed.
    assert_eq!(summary.speed, 4096);
    assert_eq!(summary.status_text(), "2 active · 1 done · 1 failed");

    let mut unknown = bubble_download(1, DownloadState::InProgress);
    unknown.total_bytes = 0;
    assert_eq!(DownloadSummary::from_downloads(&[unknown]).percent(), 0);
}

#[test]
fn finished_download_rows_drop_the_progress_bar() {
    assert!(download_row_uses_progress_bar(DownloadState::InProgress));
    assert!(download_row_uses_progress_bar(DownloadState::Paused));
    assert!(!download_row_uses_progress_bar(DownloadState::Completed));
    assert!(!download_row_uses_progress_bar(DownloadState::Canceled));
    assert!(!download_row_uses_progress_bar(DownloadState::Interrupted));
    assert!(!download_row_uses_progress_bar(DownloadState::Scanning));
    assert!(!download_row_uses_progress_bar(DownloadState::Blocked));
}

#[test]
fn scanning_and_blocked_downloads_treat_scanning_in_flight_and_blocked_as_failed() {
    let downloads = vec![
        bubble_download(4, DownloadState::Scanning),
        bubble_download(5, DownloadState::Blocked),
    ];
    let summary = DownloadSummary::from_downloads(&downloads);
    assert_eq!(summary.active, 1);
    assert_eq!(summary.completed, 0);
    assert_eq!(summary.failed, 1);
    assert_eq!(summary.received, 100);
    assert_eq!(summary.total, 100);
    assert_eq!(summary.status_text(), "1 active · 1 failed");
    assert_eq!(
        download_rail_badge(&downloads),
        DownloadBadge::Active(1),
        "scanning must count as an in-flight transfer on the rail badge"
    );
    let history_only = vec![
        bubble_download(5, DownloadState::Blocked),
        bubble_download(6, DownloadState::Completed),
    ];
    assert_eq!(download_rail_badge(&history_only), DownloadBadge::History);

    assert!(!download_row_allows_open(DownloadState::Scanning));
    assert!(!download_row_allows_open(DownloadState::Blocked));
    assert!(download_row_allows_open(DownloadState::Completed));
    assert!(download_row_allows_retry(DownloadState::Blocked));
    assert!(download_row_allows_retry(DownloadState::Interrupted));
    assert!(!download_row_allows_retry(DownloadState::Scanning));
}

#[test]
fn blocked_download_notification_maps_to_error_toast_with_quarantine_text() {
    let mut state = ChromeState::default();
    state.show_download_notification(DownloadNotification {
        download_id: 9,
        file_name: "infected.exe".to_string(),
        kind: DownloadNotificationKind::Blocked,
    });
    let toast = state.toast.expect("blocked toast");
    assert_eq!(toast.kind, ToastKind::Error);
    assert_eq!(toast.title, "Download blocked");
    assert!(toast.message.contains("infected.exe"));
    assert!(toast.message.contains("quarantine"));
}

#[test]
fn download_rail_badge_tracks_active_transfers_and_history() {
    assert_eq!(download_rail_badge(&[]), DownloadBadge::Hidden);

    let history = vec![bubble_download(1, DownloadState::Completed)];
    assert_eq!(download_rail_badge(&history), DownloadBadge::History);

    let active = vec![
        bubble_download(1, DownloadState::InProgress),
        bubble_download(2, DownloadState::Paused),
        bubble_download(3, DownloadState::Completed),
    ];
    assert_eq!(download_rail_badge(&active), DownloadBadge::Active(2));
}

#[test]
fn downloads_bubble_state_is_exclusive_and_dismissable() {
    let mut state = ChromeState::default();

    state.open_downloads();
    assert!(state.downloads_open);
    assert!(state.has_overlay());
    assert!(!state.settings_open);
    assert!(!state.command_palette_open);

    state.open_command_palette();
    assert!(!state.downloads_open);
    assert!(state.command_palette_open);

    state.open_downloads();
    state.open_settings();
    assert!(!state.downloads_open);
    assert!(state.settings_open);

    state.open_downloads();
    state.open_tab_menu(1, pos2(80.0, 120.0));
    assert!(!state.downloads_open);
    assert!(state.menu.is_some());

    state.open_downloads();
    state.close_active_overlay();
    assert!(!state.downloads_open);
    assert!(!state.has_overlay());

    state.toggle_downloads();
    assert!(state.downloads_open);
    state.toggle_downloads();
    assert!(!state.downloads_open);
}

#[test]
fn downloads_bubble_anchor_opens_under_top_hud_button_and_inside_window() {
    let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
    let size = downloads_bubble_size(screen);
    assert!(size.x.is_finite() && size.y.is_finite());

    let button = egui::Rect::from_min_size(pos2(1164.0, 8.0), vec2(28.0, 28.0));
    let anchor = downloads_bubble_anchor(screen, Some(button));
    assert_eq!(anchor.x, button.right() - size.x);
    assert_eq!(anchor.y, button.bottom() + 6.0);
    assert!(anchor.x >= screen.left() + 4.0);
    assert!(anchor.x + size.x <= screen.right() - 4.0 + 0.01);
    assert!(anchor.y >= screen.top());
    assert!(anchor.y + size.y <= screen.bottom());

    // Near the right edge the bubble stays clamped inside the window.
    let edge_button = egui::Rect::from_min_size(pos2(1250.0, 8.0), vec2(28.0, 28.0));
    let clamped = downloads_bubble_anchor(screen, Some(edge_button));
    assert!(clamped.x + size.x <= screen.right() - 4.0 + 0.01);

    // Before the first HUD frame, the fallback is in the top-right corner.
    let fallback = downloads_bubble_anchor(screen, None);
    assert!(fallback.x > screen.center().x);
    assert!(fallback.y < screen.center().y);

    let small = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(220.0, 180.0));
    let small_size = downloads_bubble_size(small);
    let small_anchor = downloads_bubble_anchor(small, Some(button));
    assert!(small_anchor.x >= small.left());
    assert!(small_anchor.y >= small.top());
    assert!(small_anchor.x + small_size.x <= small.right() + 0.01);
    assert!(small_anchor.y + small_size.y <= small.bottom() + 0.01);
}

#[test]
fn workspace_forms_are_separate_when_creating() {
    let workspace = WorkspaceInfo {
        id: 1,
        name: "Personal".to_string(),
        icon: WorkspaceIcon::Work,
        color: WorkspaceColor::Blue,
        storage_mode: None,
        is_default: true,
        is_active: true,
    };
    let actions = workspace_form_actions(
        Some(&workspace),
        "Personal",
        WorkspaceIcon::Work,
        WorkspaceColor::Blue,
        false,
        false,
        "Studio",
        WorkspaceIcon::School,
        WorkspaceColor::Purple,
        true,
        false,
    );

    assert_eq!(
        actions,
        vec![UiAction::CreateWorkspace {
            name: "Studio".to_string(),
            icon: WorkspaceIcon::School,
            color: WorkspaceColor::Purple,
        }]
    );
}

#[test]
fn workspace_edit_autosaves_committed_name_and_appearance_only_when_changed() {
    let workspace = WorkspaceInfo {
        id: 1,
        name: "Personal".to_string(),
        icon: WorkspaceIcon::Work,
        color: WorkspaceColor::Blue,
        storage_mode: None,
        is_default: true,
        is_active: true,
    };
    // While typing, nothing is emitted before blur/Enter.
    assert!(workspace_form_actions(
        Some(&workspace),
        "asd",
        WorkspaceIcon::Work,
        WorkspaceColor::Blue,
        false,
        false,
        "New workspace",
        WorkspaceIcon::Work,
        WorkspaceColor::Blue,
        false,
        false,
    )
    .is_empty());

    // Enter/blur commits the normalized name.
    let actions = workspace_form_actions(
        Some(&workspace),
        "  asd  ",
        WorkspaceIcon::Work,
        WorkspaceColor::Blue,
        true,
        false,
        "New workspace",
        WorkspaceIcon::Work,
        WorkspaceColor::Blue,
        false,
        false,
    );
    assert_eq!(
        actions,
        vec![UiAction::UpdateWorkspace {
            workspace_id: 1,
            name: "asd".to_string(),
            icon: WorkspaceIcon::Work,
            color: WorkspaceColor::Blue,
        }]
    );

    // Unchanged commit or blank name normalizing to the same value emits nothing.
    assert!(workspace_form_actions(
        Some(&workspace),
        "Personal",
        WorkspaceIcon::Work,
        WorkspaceColor::Blue,
        true,
        false,
        "New workspace",
        WorkspaceIcon::Work,
        WorkspaceColor::Blue,
        false,
        false,
    )
    .is_empty());

    // Icon/accent clicks save immediately but keep the uncommitted name draft out.
    let actions = workspace_form_actions(
        Some(&workspace),
        "typing",
        WorkspaceIcon::Palette,
        WorkspaceColor::Green,
        false,
        true,
        "New workspace",
        WorkspaceIcon::Work,
        WorkspaceColor::Blue,
        false,
        false,
    );
    assert_eq!(
        actions,
        vec![UiAction::UpdateWorkspace {
            workspace_id: 1,
            name: "Personal".to_string(),
            icon: WorkspaceIcon::Palette,
            color: WorkspaceColor::Green,
        }]
    );
}

#[test]
fn workspace_storage_override_controls_follow_default_shared_and_isolated() {
    let mut prefs = BrowserPreferences::default();
    assert!(prefs.workspace_storage_overrides.is_empty());
    assert_eq!(
        prefs.workspace_storage_default,
        WorkspaceStorageMode::Shared
    );

    apply_workspace_storage_override(&mut prefs, 2, Some(WorkspaceStorageMode::Isolated));
    assert_eq!(
        prefs.workspace_storage_overrides.get(&2),
        Some(&WorkspaceStorageMode::Isolated)
    );
    apply_workspace_storage_override(&mut prefs, 2, Some(WorkspaceStorageMode::Shared));
    assert_eq!(
        prefs.workspace_storage_overrides.get(&2),
        Some(&WorkspaceStorageMode::Shared)
    );
    apply_workspace_storage_override(&mut prefs, 2, None);
    assert!(!prefs.workspace_storage_overrides.contains_key(&2));

    // Private ids and id zero are never override targets.
    apply_workspace_storage_override(
        &mut prefs,
        Workspace::PRIVATE_ID,
        Some(WorkspaceStorageMode::Isolated),
    );
    apply_workspace_storage_override(&mut prefs, 0, Some(WorkspaceStorageMode::Isolated));
    assert!(prefs.workspace_storage_overrides.is_empty());

    // The Settings dialog passes preference edits through this action so only
    // future spawns pick up the changed storage mode.
    prefs.workspace_storage_default = WorkspaceStorageMode::Isolated;
    let normalized = prefs.normalized();
    assert_eq!(
        normalized.workspace_storage_default,
        WorkspaceStorageMode::Isolated
    );
}

#[test]
fn settings_seeds_separate_workspace_forms() {
    let mut state = ChromeState::default();
    state.workspaces = vec![
        WorkspaceInfo {
            id: 1,
            name: "Personal".to_string(),
            icon: WorkspaceIcon::Work,
            color: WorkspaceColor::Blue,
            storage_mode: None,
            is_default: true,
            is_active: false,
        },
        WorkspaceInfo {
            id: 2,
            name: "Studio".to_string(),
            icon: WorkspaceIcon::Palette,
            color: WorkspaceColor::Purple,
            storage_mode: None,
            is_default: false,
            is_active: true,
        },
    ];
    state.active_workspace_id = 2;

    state.open_settings_tab(SettingsTab::Workspaces);
    assert_eq!(state.selected_workspace_id, Some(2));
    assert_eq!(state.workspace_edit_name_draft, "Studio");
    assert_eq!(state.workspace_new_name_draft, "New workspace");

    state.select_workspace_for_editing(1);
    assert_eq!(state.selected_workspace_id, Some(1));
    assert_eq!(state.workspace_edit_name_draft, "Personal");
    assert_eq!(state.workspace_edit_color_draft, WorkspaceColor::Blue);
    assert_eq!(state.workspace_new_name_draft, "New workspace");
}

#[test]
fn workspace_creator_is_a_separate_settings_mode() {
    let mut state = ChromeState::default();
    state.open_settings();
    assert!(!state.workspace_create_mode);

    state.open_workspace_creator();
    assert!(state.settings_open);
    assert_eq!(state.settings_tab, SettingsTab::Workspaces);
    assert!(state.workspace_create_mode);

    state.workspace_new_name_draft = "Half-finished".to_string();
    state.close_workspace_creator();
    assert!(!state.workspace_create_mode);
    assert_eq!(state.workspace_new_name_draft, "New workspace");
}

#[test]
fn closing_settings_resets_the_workspace_creator() {
    let mut state = ChromeState::default();
    state.open_workspace_creator();
    state.workspace_new_name_draft = "Half-finished".to_string();

    state.close_settings();
    assert!(!state.settings_open);
    assert!(!state.workspace_create_mode);
    assert_eq!(state.workspace_new_name_draft, "New workspace");
}

#[test]
fn following_active_workspace_clears_the_stale_editor_selection() {
    let mut state = ChromeState::default();
    state.selected_workspace_id = Some(7);
    state.workspace_edit_name_draft = "Stale".to_string();
    state.workspace_edit_icon_draft = WorkspaceIcon::Palette;
    state.workspace_edit_color_draft = WorkspaceColor::Purple;

    state.follow_active_workspace();
    assert_eq!(state.selected_workspace_id, None);
    assert!(state.workspace_edit_name_draft.is_empty());
    assert_eq!(state.workspace_edit_icon_draft, WorkspaceIcon::default());
    assert_eq!(state.workspace_edit_color_draft, WorkspaceColor::default());
}

#[test]
fn command_palette_uses_selected_search_provider() {
    let prefs = BrowserPreferences {
        search_engine: SearchEngine::Bing,
        ..BrowserPreferences::default()
    };
    let items = command_palette_items("hello world", &[], Some(7), &prefs);
    assert_eq!(
        items[0].action,
        CommandAction::Navigate {
            tab_id: 7,
            url: "https://www.bing.com/search?q=hello+world".to_string(),
        }
    );
    assert_eq!(
        resolve_omnibox_with_search("rust async", prefs.search_url_prefix()),
        "https://www.bing.com/search?q=rust+async"
    );
}

#[test]
fn command_palette_open_settings_action_opens_native_overlay() {
    let mut state = ChromeState::default();
    let mut actions = Vec::new();
    apply_command_item(&CommandAction::OpenSettings, &mut state, &mut actions);

    assert!(state.settings_open);
    assert!(actions.is_empty());
}

#[test]
fn command_palette_open_import_action_opens_import_settings() {
    let mut state = ChromeState::default();
    let mut actions = Vec::new();
    apply_command_item(&CommandAction::OpenBrowserImport, &mut state, &mut actions);

    assert!(state.settings_open);
    assert_eq!(state.settings_tab, SettingsTab::Import);
    assert!(actions.is_empty());
}

#[test]
fn browser_import_state_tracks_profiles_progress_and_report() {
    let mut state = ChromeState::default();
    let profile = BrowserProfile {
        source: BrowserSource::Chrome,
        bookmarks_path: Some(PathBuf::from("/profiles/chrome/Bookmarks")),
        history_path: Some(PathBuf::from("/profiles/chrome/History")),
    };
    state.browser_import_detecting = true;
    state.set_browser_profiles(vec![profile.clone()]);
    assert!(!state.browser_import_detecting);
    assert_eq!(state.browser_import_profiles, vec![profile]);

    state.set_browser_import_progress("Reading bookmarks".to_string());
    assert_eq!(state.browser_import_progress, "Reading bookmarks");

    state.browser_import_running = true;
    state.set_browser_import_report(ImportReport {
        bookmarks_added: 3,
        history_added: 7,
        ..ImportReport::default()
    });
    assert!(!state.browser_import_running);
    assert!(state.browser_import_progress.is_empty());
    assert_eq!(
        state
            .browser_import_report
            .as_ref()
            .map(|r| r.bookmarks_added),
        Some(3)
    );
}

#[test]
fn tab_menu_metrics_and_anchor_stay_beside_rail() {
    let mut state = ChromeState::default();
    state.tabs = vec![tab(7, "Seven", "https://seven.example")];
    let (width, height) = rail_menu_metrics(&state, 7);
    assert_eq!(width, 224.0);
    assert_eq!(
        height,
        rail_menu_items(&state, 7).len() as f32 * 28.0 + 14.0
    );

    let rail = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(RAIL_WIDTH_EXPANDED, 800.0));
    let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
    let anchor = rail_menu_anchor(rail, pos2(400.0, 300.0), screen, width, height);
    assert_eq!(anchor, pos2(400.0, 292.0));
    assert!(anchor.x >= rail.right());
    assert!(anchor.y + height <= screen.bottom());

    let near_bottom = rail_menu_anchor(rail, pos2(400.0, 795.0), screen, width, height);
    assert_eq!(near_bottom.y, 800.0 - height - 6.0);
    assert!(near_bottom.y + height <= screen.bottom());
}

#[test]
fn tab_menu_click_outside_ignores_missing_pointer_and_inside_clicks() {
    let card = egui::Rect::from_min_size(pos2(188.0, 92.0), vec2(224.0, 294.0));
    assert!(rail_menu_click_outside(
        card,
        Some(pos2(100.0, 200.0)),
        true
    ));
    assert!(!rail_menu_click_outside(
        card,
        Some(pos2(200.0, 120.0)),
        true
    ));
    assert!(!rail_menu_click_outside(
        card,
        Some(pos2(188.0, 92.0)),
        true
    ));
    assert!(!rail_menu_click_outside(card, None, true));
    assert!(!rail_menu_click_outside(
        card,
        Some(pos2(100.0, 200.0)),
        false
    ));
}

#[test]
fn tab_menu_rows_enable_only_available_commands() {
    let mut state = ChromeState::default();
    state.tabs = vec![tab(1, "First", "https://first.example")];

    let items = rail_menu_items(&state, 1);
    // Ten base commands, the move heading, and the empty-target hint.
    assert_eq!(items.len(), 12);
    assert!(items
        .iter()
        .any(|item| item.action == RailMenuAction::NewTab && item.enabled));
    assert!(items
        .iter()
        .any(|item| item.action == RailMenuAction::TogglePinTab && item.enabled));
    assert_eq!(
        items
            .iter()
            .find(|item| item.action == RailMenuAction::TogglePinTab)
            .map(|item| item.label.as_str()),
        Some("Pin tab")
    );
    assert!(items
        .iter()
        .any(|item| item.action == RailMenuAction::CopyUrl && item.enabled));
    assert!(!items
        .iter()
        .any(|item| item.action == RailMenuAction::CloseOtherTabs && item.enabled));
    assert!(!items
        .iter()
        .any(|item| item.action == RailMenuAction::CloseTabsToRight && item.enabled));
    assert_eq!(
        items
            .iter()
            .find(|item| item.action == RailMenuAction::CloseTabsToRight)
            .map(|item| item.label.as_str()),
        Some("Close tabs below this tab")
    );
    assert!(!items
        .iter()
        .any(|item| item.action == RailMenuAction::ReopenClosedTab && item.enabled));

    assert!(items
        .iter()
        .any(|item| item.action == RailMenuAction::OpenDevTools && item.enabled));

    state.tabs.push(tab(2, "Second", "https://second.example"));
    state.can_reopen_tab = true;
    let items = rail_menu_items(&state, 1);
    assert!(items
        .iter()
        .any(|item| item.action == RailMenuAction::CloseOtherTabs && item.enabled));
    assert!(items
        .iter()
        .any(|item| item.action == RailMenuAction::CloseTabsToRight && item.enabled));
    assert!(items
        .iter()
        .any(|item| item.action == RailMenuAction::ReopenClosedTab && item.enabled));

    let last_items = rail_menu_items(&state, 2);
    assert!(!last_items
        .iter()
        .any(|item| item.action == RailMenuAction::CloseTabsToRight && item.enabled));
}

#[test]
fn close_other_tabs_is_disabled_when_only_other_tabs_are_pinned() {
    let mut state = ChromeState::default();
    let mut pinned = tab(2, "Pinned", "https://pinned.example");
    pinned.is_pinned = true;
    state.tabs = vec![tab(1, "Current", "https://current.example"), pinned];

    let items = rail_menu_items(&state, 1);
    assert!(!items
        .iter()
        .any(|item| item.action == RailMenuAction::CloseOtherTabs && item.enabled));

    // Pinned tabs are never in the close set, but a pinned source tab can
    // still close other unpinned tabs.
    let items = rail_menu_items(&state, 2);
    assert!(items
        .iter()
        .any(|item| item.action == RailMenuAction::CloseOtherTabs && item.enabled));
}

#[test]
fn tab_menu_offers_unpin_for_pinned_tabs() {
    let mut state = ChromeState::default();
    let mut pinned = tab(1, "Pinned", "https://pinned.example");
    pinned.is_pinned = true;
    state.tabs = vec![pinned];

    let items = rail_menu_items(&state, 1);
    assert_eq!(
        items
            .iter()
            .find(|item| item.action == RailMenuAction::TogglePinTab)
            .map(|item| item.label.as_str()),
        Some("Unpin tab")
    );
}

#[test]
fn tab_menu_moves_unpinned_tabs_between_workspaces() {
    let mut state = ChromeState::default();
    state.workspaces = vec![
        WorkspaceInfo {
            id: 1,
            name: "Personal".to_string(),
            icon: WorkspaceIcon::Work,
            color: WorkspaceColor::Blue,
            storage_mode: None,
            is_default: true,
            is_active: true,
        },
        WorkspaceInfo {
            id: 2,
            name: "Work".to_string(),
            icon: WorkspaceIcon::Code,
            color: WorkspaceColor::Green,
            storage_mode: None,
            is_default: false,
            is_active: false,
        },
    ];
    state.tabs = vec![tab(7, "Seven", "https://seven.example")];

    let items = rail_menu_items(&state, 7);
    assert!(items.iter().any(|item| {
        item.action == RailMenuAction::MoveTabToWorkspace { workspace_id: 2 } && item.enabled
    }));
    assert_eq!(
        rail_menu_ui_action(RailMenuAction::MoveTabToWorkspace { workspace_id: 2 }, 7),
        Some(UiAction::MoveTabToWorkspace {
            tab_id: 7,
            workspace_id: 2,
        })
    );
}

#[test]
fn tab_menu_does_not_offer_move_for_pinned_tabs() {
    let mut state = ChromeState::default();
    state.workspaces = vec![
        WorkspaceInfo {
            id: 1,
            name: "Personal".to_string(),
            icon: WorkspaceIcon::Work,
            color: WorkspaceColor::Blue,
            storage_mode: None,
            is_default: true,
            is_active: true,
        },
        WorkspaceInfo {
            id: 2,
            name: "Work".to_string(),
            icon: WorkspaceIcon::Code,
            color: WorkspaceColor::Green,
            storage_mode: None,
            is_default: false,
            is_active: false,
        },
    ];
    let mut pinned = tab(7, "Pinned", "https://pinned.example");
    pinned.is_pinned = true;
    state.tabs = vec![pinned];

    assert!(!rail_menu_items(&state, 7)
        .iter()
        .any(|item| { matches!(item.action, RailMenuAction::MoveTabToWorkspace { .. }) }));
}

#[test]
fn palette_pin_action_toggles_the_active_tab() {
    let mut state = ChromeState::default();
    let mut actions = Vec::new();
    apply_command_item(&CommandAction::TogglePinTab(7), &mut state, &mut actions);

    assert_eq!(actions, vec![UiAction::TogglePinTab { tab_id: 7 }]);
    assert!(!state.command_palette_open);
}

#[test]
fn palette_offer_pin_action_for_pin_query() {
    let items = command_palette_items(
        "pin",
        &[tab(1, "Rust", "https://rust-lang.org")],
        Some(1),
        &BrowserPreferences::default(),
    );
    assert!(items.iter().any(|item| {
        item.action == CommandAction::TogglePinTab(1) && item.label == "Pin active tab"
    }));
}

#[test]
fn tab_menu_actions_map_to_tab_manager_commands() {
    assert_eq!(
        rail_menu_ui_action(RailMenuAction::NewTab, 3),
        Some(UiAction::NewTab { url: None })
    );
    assert_eq!(
        rail_menu_ui_action(RailMenuAction::DuplicateTab, 3),
        Some(UiAction::DuplicateTab { tab_id: 3 })
    );
    assert_eq!(
        rail_menu_ui_action(RailMenuAction::TogglePinTab, 3),
        Some(UiAction::TogglePinTab { tab_id: 3 })
    );
    assert_eq!(rail_menu_ui_action(RailMenuAction::CopyUrl, 3), None);
    assert_eq!(
        rail_menu_ui_action(RailMenuAction::Reload, 3),
        Some(UiAction::Reload {
            tab_id: 3,
            ignore_cache: false
        })
    );
    assert_eq!(
        rail_menu_ui_action(RailMenuAction::CloseTab, 3),
        Some(UiAction::CloseTab { tab_id: 3 })
    );
    assert_eq!(
        rail_menu_ui_action(RailMenuAction::CloseOtherTabs, 3),
        Some(UiAction::CloseOtherTabs { tab_id: 3 })
    );
    assert_eq!(
        rail_menu_ui_action(RailMenuAction::CloseTabsToRight, 3),
        Some(UiAction::CloseTabsToRight { tab_id: 3 })
    );
    assert_eq!(
        rail_menu_ui_action(RailMenuAction::ReopenClosedTab, 3),
        Some(UiAction::ReopenClosedTab)
    );
    assert_eq!(
        rail_menu_ui_action(RailMenuAction::OpenDevTools, 3),
        Some(UiAction::OpenDevTools { tab_id: 3 })
    );
}

#[test]
fn opening_tab_menu_replaces_palette_and_reset_selection() {
    let mut state = ChromeState::default();
    state.omnibox_text = "https://example.com".to_string();
    state.command_selection = 4;
    state.menu_selection = 5;
    state.open_command_palette();
    state.open_tab_menu(9, pos2(200.0, 100.0));

    assert!(!state.command_palette_open);
    assert!(state.command_palette_query.is_empty());
    assert!(!state.command_palette_focus_requested);
    let menu = state.menu.as_ref().expect("tab menu should be open");
    assert_eq!(menu.tab_id, 9);
    assert_eq!(menu.anchor, pos2(200.0, 100.0));
    assert_eq!(state.menu_selection, 0);

    state.close_tab_menu();
    assert!(state.menu.is_none());
    assert_eq!(state.menu_selection, 0);
}

#[test]
fn repaint_deadline_handles_zero_finite_and_long_delays() {
    let now = Instant::now();
    assert_eq!(repaint_deadline(now, Duration::ZERO), Some(now));
    assert_eq!(
        repaint_deadline(now, Duration::from_millis(50)),
        now.checked_add(Duration::from_millis(50))
    );
    assert_eq!(repaint_deadline(now, Duration::from_secs(3600)), None);
    assert_eq!(repaint_deadline(now, Duration::MAX), None);
}

#[test]
fn software_rendering_clamps_animation_repaints() {
    let now = Instant::now();
    let min = Duration::from_millis(100);
    assert_eq!(
        super::repaint_deadline_with_interval(now, Duration::ZERO, min),
        now.checked_add(min)
    );
    assert_eq!(
        super::repaint_deadline_with_interval(now, Duration::from_millis(10), min),
        now.checked_add(min)
    );
    assert_eq!(
        super::repaint_deadline_with_interval(now, Duration::from_millis(100), min),
        now.checked_add(Duration::from_millis(100))
    );
    assert_eq!(
        super::repaint_deadline_with_interval(now, Duration::MAX, min),
        None
    );
}

#[test]
fn take_due_repaint_fires_once_at_the_deadline() {
    let now = Instant::now();
    let mut deadline = repaint_deadline(now, Duration::from_millis(10));
    assert!(!take_due_repaint(
        &mut deadline,
        now + Duration::from_millis(9)
    ));
    assert!(take_due_repaint(
        &mut deadline,
        now + Duration::from_millis(10)
    ));
    assert!(!take_due_repaint(
        &mut deadline,
        now + Duration::from_millis(20)
    ));

    let mut none = None;
    assert!(!take_due_repaint(&mut none, now));
}

#[test]
fn surface_skip_policy_maps_each_status_to_expected_action() {
    let cases = [
        (
            SurfaceSkipStatus::Lost,
            SurfaceSkipPolicy::RecreateAndRetry,
            true,
            true,
            false,
        ),
        (
            SurfaceSkipStatus::Outdated,
            SurfaceSkipPolicy::ReconfigureAndRetry,
            true,
            false,
            true,
        ),
        (
            SurfaceSkipStatus::Timeout,
            SurfaceSkipPolicy::Retry,
            true,
            false,
            false,
        ),
        (
            SurfaceSkipStatus::Occluded,
            SurfaceSkipPolicy::WaitForExposure,
            false,
            false,
            false,
        ),
        (
            SurfaceSkipStatus::Validation,
            SurfaceSkipPolicy::WarnAndSkip,
            false,
            false,
            false,
        ),
    ];
    for (status, expected, retries, recreates, reconfigures) in cases {
        let policy = surface_skip_policy(status);
        assert_eq!(policy, expected, "unexpected policy for {status:?}");
        assert_eq!(policy.retries_frame(), retries, "retry flag for {status:?}");
        assert_eq!(
            policy.recreates_surface(),
            recreates,
            "recreate flag for {status:?}"
        );
        assert_eq!(
            policy.reconfigures_surface(),
            reconfigures,
            "reconfigure flag for {status:?}"
        );
    }
}

#[test]
fn overlay_outcome_maps_retryable_surface_skips_to_retry() {
    for policy in [
        SurfaceSkipPolicy::RecreateAndRetry,
        SurfaceSkipPolicy::ReconfigureAndRetry,
        SurfaceSkipPolicy::Retry,
    ] {
        assert_eq!(
            OverlayPaintOutcome::from_surface_policy(policy),
            OverlayPaintOutcome::Retry,
            "policy {policy:?} must request an overlay retry"
        );
    }
    for policy in [
        SurfaceSkipPolicy::WaitForExposure,
        SurfaceSkipPolicy::WarnAndSkip,
    ] {
        assert_eq!(
            OverlayPaintOutcome::from_surface_policy(policy),
            OverlayPaintOutcome::Skipped,
            "policy {policy:?} must skip the overlay without retrying"
        );
    }
}

#[test]
fn surface_recovery_recreates_then_configures_for_lost_and_reconfigures_for_outdated() {
    struct FakeSurfaceRecovery {
        calls: Vec<&'static str>,
        recreate_result: Result<(), String>,
    }

    impl SurfaceRecoveryTarget for FakeSurfaceRecovery {
        fn recreate_surface(&mut self) -> Result<(), String> {
            self.calls.push("recreate");
            self.recreate_result.clone()
        }

        fn configure_surface(&mut self) {
            self.calls.push("configure");
        }
    }

    let mut lost = FakeSurfaceRecovery {
        calls: Vec::new(),
        recreate_result: Ok(()),
    };
    recover_surface_frame(
        surface_skip_policy(SurfaceSkipStatus::Lost),
        &mut lost,
        "chrome",
    );
    assert_eq!(lost.calls, vec!["recreate", "configure"]);

    let mut failed_recreate = FakeSurfaceRecovery {
        calls: Vec::new(),
        recreate_result: Err("missing window".to_string()),
    };
    recover_surface_frame(
        surface_skip_policy(SurfaceSkipStatus::Lost),
        &mut failed_recreate,
        "chrome",
    );
    assert_eq!(failed_recreate.calls, vec!["recreate"]);

    let mut outdated = FakeSurfaceRecovery {
        calls: Vec::new(),
        recreate_result: Ok(()),
    };
    recover_surface_frame(
        surface_skip_policy(SurfaceSkipStatus::Outdated),
        &mut outdated,
        "chrome",
    );
    assert_eq!(outdated.calls, vec!["configure"]);

    for status in [
        SurfaceSkipStatus::Timeout,
        SurfaceSkipStatus::Occluded,
        SurfaceSkipStatus::Validation,
    ] {
        let mut skipped = FakeSurfaceRecovery {
            calls: Vec::new(),
            recreate_result: Ok(()),
        };
        recover_surface_frame(surface_skip_policy(status), &mut skipped, "chrome");
        assert!(
            skipped.calls.is_empty(),
            "{status:?} must not recreate or reconfigure the surface"
        );
    }
}

#[test]
fn acquire_surface_frame_wires_lost_and_outdated_recovery_branches() {
    let source = include_str!("../chrome.rs");
    let acquire_start = source
        .find("fn acquire_surface_frame(")
        .expect("acquire_surface_frame definition");
    let acquire = &source[acquire_start..];
    assert!(
        acquire.contains("recover_surface_frame(policy, &mut target, label);"),
        "acquire_surface_frame must dispatch skip recovery through recover_surface_frame"
    );
    let recovery_start = source
        .find("fn recover_surface_frame(")
        .expect("recover_surface_frame definition");
    let recovery = &source[recovery_start..];
    assert!(
        recovery.contains("if policy.recreates_surface()"),
        "Lost policy branch must recreate the surface"
    );
    assert!(
        recovery.contains("Ok(()) => target.configure_surface()"),
        "Lost branch must configure the recreated surface"
    );
    assert!(
        recovery.contains("else if policy.reconfigures_surface()"),
        "Outdated policy branch must reconfigure the existing surface"
    );
    assert!(
        recovery.contains("target.configure_surface();"),
        "Outdated branch must call surface.configure"
    );
}

#[test]
fn surface_retry_backoff_is_bounded_and_resets_after_recovery() {
    let start = Instant::now();
    let mut recovery = SurfaceRecovery::new();
    assert_eq!(recovery.next_retry_deadline(), None);
    assert!(!recovery.take_due_retry(start));

    let mut now = start;
    let mut expected_delay = SURFACE_RETRY_INITIAL_DELAY;
    for attempt in 0..8 {
        recovery.record_skip("chrome", SurfaceSkipStatus::Lost, now);
        assert_eq!(
            recovery.next_retry_deadline(),
            now.checked_add(expected_delay),
            "unexpected retry deadline on attempt {attempt}"
        );
        assert!(!recovery.take_due_retry(now + expected_delay - Duration::from_millis(1)));
        assert_eq!(
            recovery.next_retry_deadline(),
            now.checked_add(expected_delay),
            "an early check must not consume the retry"
        );
        assert!(recovery.take_due_retry(now + expected_delay));
        assert_eq!(recovery.next_retry_deadline(), None);
        now += expected_delay;
        expected_delay = (expected_delay * 2).min(SURFACE_RETRY_MAX_DELAY);
    }
    assert_eq!(expected_delay, SURFACE_RETRY_MAX_DELAY);

    // Further skips stay pinned to the capped delay instead of growing forever.
    recovery.record_skip("chrome", SurfaceSkipStatus::Timeout, now);
    assert_eq!(
        recovery.next_retry_deadline(),
        now.checked_add(SURFACE_RETRY_MAX_DELAY)
    );

    // A successful frame clears the pending retry and resets the backoff.
    recovery.record_acquired("chrome");
    assert_eq!(recovery.next_retry_deadline(), None);
    recovery.record_skip("chrome", SurfaceSkipStatus::Timeout, now);
    assert_eq!(
        recovery.next_retry_deadline(),
        now.checked_add(SURFACE_RETRY_INITIAL_DELAY)
    );
}

#[test]
fn non_retrying_surface_skip_clears_pending_retry_state() {
    let now = Instant::now();
    let mut recovery = SurfaceRecovery::new();

    recovery.record_skip("chrome", SurfaceSkipStatus::Lost, now);
    assert!(recovery.next_retry_deadline().is_some());
    recovery.record_skip("chrome", SurfaceSkipStatus::Occluded, now);
    assert_eq!(recovery.next_retry_deadline(), None);

    recovery.record_skip("chrome", SurfaceSkipStatus::Timeout, now);
    assert_eq!(
        recovery.next_retry_deadline(),
        now.checked_add(SURFACE_RETRY_INITIAL_DELAY)
    );
    recovery.record_skip("chrome", SurfaceSkipStatus::Validation, now);
    assert_eq!(recovery.next_retry_deadline(), None);

    // Backoff also restarts at the initial delay after a non-retrying skip.
    recovery.record_skip("chrome", SurfaceSkipStatus::Timeout, now);
    assert_eq!(
        recovery.next_retry_deadline(),
        now.checked_add(SURFACE_RETRY_INITIAL_DELAY)
    );

    recovery.record_acquired("chrome");
    assert_eq!(recovery.next_retry_deadline(), None);
}

#[test]
fn surface_skip_diagnostics_log_every_state_at_debug_or_higher_without_flooding() {
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    struct CaptureWriter(Arc<Mutex<Vec<u8>>>);

    impl Write for CaptureWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if let Ok(mut captured) = self.0.lock() {
                captured.extend_from_slice(buf);
            }
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for CaptureWriter {
        type Writer = CaptureWriter;

        fn make_writer(&'a self) -> Self::Writer {
            CaptureWriter(Arc::clone(&self.0))
        }
    }

    let captured = Arc::new(Mutex::new(Vec::<u8>::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_writer(CaptureWriter(Arc::clone(&captured)))
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .finish();
    let now = Instant::now();
    let mut recovery = SurfaceRecovery::new();
    tracing::subscriber::with_default(subscriber, || {
        for status in [
            SurfaceSkipStatus::Lost,
            SurfaceSkipStatus::Outdated,
            SurfaceSkipStatus::Timeout,
            SurfaceSkipStatus::Occluded,
            SurfaceSkipStatus::Validation,
        ] {
            recovery.record_skip("chrome", status, now);
            // Repeat identical skips quietly so per-frame skips cannot flood logs.
            recovery.record_skip("chrome", status, now + Duration::from_millis(1));
        }
        recovery.record_acquired("chrome");
    });

    let output = {
        let guard = captured.lock().expect("capture lock");
        String::from_utf8_lossy(&guard).into_owned()
    };
    for (level, state, outcome) in [
        ("DEBUG", "surface lost", "recreate surface"),
        ("DEBUG", "surface outdated", "reconfigure surface"),
        ("DEBUG", "surface timeout", "retry"),
        ("DEBUG", "surface occluded", "wait for platform exposure"),
        ("WARN", "surface validation", "warn + skip"),
    ] {
        let line = output
            .lines()
            .find(|line| line.contains(state))
            .unwrap_or_else(|| panic!("missing {state:?} diagnostic in:\n{output}"));
        assert!(
            line.contains(level),
            "{state:?} must log at {level} or higher: {line}"
        );
        assert!(
            line.contains(outcome),
            "{state:?} must record the recovery outcome {outcome:?}: {line}"
        );
        assert_eq!(
            output.matches(state).count(),
            1,
            "{state:?} must log once per state transition, not per frame:\n{output}"
        );
    }
    let recovery_line = output
        .lines()
        .find(|line| line.contains("surface recovered after validation"))
        .unwrap_or_else(|| panic!("missing recovery diagnostic in:\n{output}"));
    assert!(
        recovery_line.contains("DEBUG"),
        "recovery must log at debug-or-higher: {recovery_line}"
    );
}

#[test]
fn notification_icon_context_registers_material_symbol_font() {
    let ctx = egui::Context::default();
    register_material_icon_font(&ctx);
    // egui builds its font atlas on the first frame.
    let mut output = ctx.run_ui(egui::RawInput::default(), |_| {});
    output.textures_delta.clear();

    let families = ctx.fonts(|fonts| fonts.families());
    assert!(families.iter().any(|family| matches!(
        family,
        egui::FontFamily::Name(name) if name.as_ref() == egui_material_icons::FONT_FAMILY
    )));
    assert!(ctx.fonts_mut(|fonts| {
        fonts.has_glyph(
            &egui::FontId::new(16.0, egui::FontFamily::Proportional),
            '\u{e5cd}',
        )
    }));
}

#[test]
fn top_hud_devtools_hud_and_settings_render_at_small_sizes() {
    let ctx = egui::Context::default();
    let tiny = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(260.0, 200.0));
    let mut state = ChromeState::default();
    state.omnibox_text =
        "https://example.com/a/very/long/path/that/must/not/overflow/the/top/hud".to_string();
    state.tabs = vec![tab(1, "Example", "https://example.com")];
    state.active_tab_id = Some(1);
    state.devtools_open = true;
    state.devtools_height = 180.0;
    state.workspace_menu_open = true;
    state.settings_open = true;
    let mut actions = Vec::new();
    for _ in 0..3 {
        clear_textures(
            &ctx,
            egui::RawInput {
                screen_rect: Some(tiny),
                ..Default::default()
            },
            |ui| {
                ChromeRenderer::build_top_hud(ui.ctx(), &mut state, &mut actions);
                ChromeRenderer::build_devtools_hud(ui.ctx(), &mut state, &mut actions);
                ChromeRenderer::build_workspace_menu(ui.ctx(), &mut state, &mut actions);
                ChromeRenderer::build_settings(ui.ctx(), &mut state, &mut actions);
            },
        );
    }
    assert!(actions.is_empty());
    assert!(state.settings_open);
}

#[test]
fn workspace_menu_enter_create_normalizes_blank_names() {
    let mut state = ChromeState::default();
    state.workspaces = vec![WorkspaceInfo {
        id: 1,
        name: "Personal".to_string(),
        icon: WorkspaceIcon::Work,
        color: WorkspaceColor::Blue,
        storage_mode: None,
        is_default: true,
        is_active: true,
    }];
    state.open_workspace_menu();
    assert!(state.workspace_menu_open);
    assert!(!state.workspace_menu_creating);
    state.begin_workspace_menu_create();
    assert!(state.workspace_menu_creating);
    state.workspace_new_name_draft = "   ".to_string();
    let action = UiAction::CreateWorkspace {
        name: Workspace::normalize_name(&state.workspace_new_name_draft),
        icon: state.workspace_new_icon_draft,
        color: state.workspace_new_color_draft,
    };
    assert_eq!(
        action,
        UiAction::CreateWorkspace {
            name: Workspace::normalize_name("   "),
            icon: WorkspaceIcon::default(),
            color: WorkspaceColor::default(),
        }
    );
    assert_eq!(Workspace::normalize_name("   "), "Personal");
    state.close_workspace_menu();
    assert!(!state.workspace_menu_open);
    assert!(!state.workspace_menu_creating);
}

#[test]
fn top_hud_nav_actions_respect_history_and_active_tab_availability() {
    assert_eq!(
        ChromeRenderer::top_hud_nav_action(TopHudNav::Back, true, Some(7)),
        Some(UiAction::GoBack { tab_id: 7 })
    );
    assert_eq!(
        ChromeRenderer::top_hud_nav_action(TopHudNav::Forward, true, Some(7)),
        Some(UiAction::GoForward { tab_id: 7 })
    );
    assert_eq!(
        ChromeRenderer::top_hud_nav_action(TopHudNav::Reload, true, Some(7)),
        Some(UiAction::Reload {
            tab_id: 7,
            ignore_cache: false,
        })
    );
    assert_eq!(
        ChromeRenderer::top_hud_nav_action(TopHudNav::Back, false, Some(7)),
        None
    );
    assert_eq!(
        ChromeRenderer::top_hud_nav_action(TopHudNav::Forward, false, Some(7)),
        None
    );
    assert_eq!(
        ChromeRenderer::top_hud_nav_action(TopHudNav::Reload, true, None),
        None
    );
    assert_eq!(
        ChromeRenderer::top_hud_nav_action(TopHudNav::Back, true, None),
        None
    );
}

#[test]
fn devtools_hud_actions_target_the_active_tab_or_do_nothing() {
    assert_eq!(
        ChromeRenderer::devtools_hud_action(DevToolsHudAction::Close, Some(4)),
        Some(UiAction::CloseDevTools { tab_id: 4 })
    );
    assert_eq!(
        ChromeRenderer::devtools_hud_action(DevToolsHudAction::Detach, Some(4)),
        Some(UiAction::DetachDevTools { tab_id: 4 })
    );
    assert_eq!(
        ChromeRenderer::devtools_hud_action(DevToolsHudAction::Close, None),
        None
    );
    assert_eq!(
        ChromeRenderer::devtools_hud_action(DevToolsHudAction::Detach, None),
        None
    );
}

#[test]
fn workspace_menu_actions_normalize_creation_and_switch_by_id() {
    assert_eq!(
        ChromeRenderer::workspace_switch_ui_action(9),
        UiAction::SwitchWorkspace { workspace_id: 9 }
    );
    assert_eq!(
        ChromeRenderer::workspace_create_ui_action(
            "   ",
            WorkspaceIcon::Work,
            WorkspaceColor::Blue,
        ),
        UiAction::CreateWorkspace {
            name: Workspace::normalize_name("   "),
            icon: WorkspaceIcon::Work,
            color: WorkspaceColor::Blue,
        }
    );
    assert_eq!(
        ChromeRenderer::workspace_create_ui_action(
            "  Studio  ",
            WorkspaceIcon::Palette,
            WorkspaceColor::Purple,
        ),
        UiAction::CreateWorkspace {
            name: "Studio".to_string(),
            icon: WorkspaceIcon::Palette,
            color: WorkspaceColor::Purple,
        }
    );
}

#[test]
fn workspace_menu_escape_and_outside_click_close_it() {
    let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
    let mut state = ChromeState::default();
    state.workspace_menu_open = true;
    let ctx = egui::Context::default();
    let mut actions = Vec::new();
    let raw = egui::RawInput {
        screen_rect: Some(screen),
        events: vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: Some(egui::Key::Escape),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
        ..Default::default()
    };
    clear_textures(&ctx, raw, |ui| {
        ChromeRenderer::build_workspace_menu(ui.ctx(), &mut state, &mut actions);
    });
    assert!(!state.workspace_menu_open);
    assert!(actions.is_empty());

    // A click far outside the dropdown card dismisses it without an action.
    let ctx = egui::Context::default();
    state.workspace_menu_open = true;
    for pressed in [true, false] {
        let raw = egui::RawInput {
            screen_rect: Some(screen),
            events: vec![
                egui::Event::PointerMoved(pos2(10.0, 790.0)),
                egui::Event::PointerButton {
                    pos: pos2(10.0, 790.0),
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
            ..Default::default()
        };
        clear_textures(&ctx, raw, |ui| {
            ChromeRenderer::build_workspace_menu(ui.ctx(), &mut state, &mut actions);
        });
    }
    assert!(!state.workspace_menu_open);
    assert!(actions.is_empty());
}

#[test]
fn rail_entries_place_new_tab_and_incognito_after_the_last_tab() {
    let mut state = ChromeState::default();
    state.active_workspace_id = 1;
    assert_eq!(workspace_rail_entries(&state), vec![RailEntry::NewTab]);

    let mut regular = tab(2, "Regular", "https://example.com");
    regular.is_pinned = false;
    let mut pinned = tab(1, "Pinned", "https://example.org");
    pinned.is_pinned = true;
    let mut other_workspace = tab(3, "Other", "https://other.example");
    other_workspace.workspace_id = 2;
    state.tabs = vec![regular, pinned, other_workspace];

    assert_eq!(
        workspace_rail_entries(&state),
        vec![
            RailEntry::Tab(1),
            RailEntry::PinnedDivider,
            RailEntry::Tab(2),
            RailEntry::NewTab,
        ]
    );

    // Only unpinned tabs: no divider, and New tab still follows the last tab.
    state.tabs.retain(|tab| tab.id != 1);
    assert_eq!(
        workspace_rail_entries(&state),
        vec![RailEntry::Tab(2), RailEntry::NewTab]
    );
}

#[test]
fn workspace_icon_and_color_pickers_render_in_menu_and_settings() {
    let ctx = egui::Context::default();
    let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 760.0));
    let mut state = ChromeState::default();
    state.workspaces = vec![WorkspaceInfo {
        id: 1,
        name: "Personal".to_string(),
        icon: WorkspaceIcon::Work,
        color: WorkspaceColor::Blue,
        storage_mode: None,
        is_default: true,
        is_active: true,
    }];
    state.active_workspace_id = 1;
    state.workspace_menu_open = true;
    state.workspace_menu_creating = true;
    state.settings_open = true;
    state.settings_tab = SettingsTab::Workspaces;
    state.workspace_create_mode = true;
    let mut actions = Vec::new();
    for _ in 0..3 {
        clear_textures(
            &ctx,
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                ChromeRenderer::build_workspace_menu(ui.ctx(), &mut state, &mut actions);
                ChromeRenderer::build_settings(ui.ctx(), &mut state, &mut actions);
            },
        );
    }
    // Manage mode renders the existing workspace icon/accent editor.
    state.workspace_create_mode = false;
    state.selected_workspace_id = Some(1);
    for _ in 0..3 {
        clear_textures(
            &ctx,
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                ChromeRenderer::build_settings(ui.ctx(), &mut state, &mut actions);
            },
        );
    }
    assert!(actions.is_empty());
}

#[test]
fn palette_and_command_action_open_banking_workspace() {
    let prefs = BrowserPreferences::default();
    let items = command_palette_items("banking", &[], None, &prefs);
    let item = items
        .iter()
        .find(|item| item.action == CommandAction::NewBankingWorkspace)
        .expect("banking palette action");
    assert_eq!(
        item.icon,
        String::from(egui_material_icons::icons::ICON_ACCOUNT_BALANCE)
    );
    let empty = command_palette_items("", &[], None, &prefs);
    assert!(empty
        .iter()
        .any(|item| item.action == CommandAction::NewBankingWorkspace));

    let mut state = ChromeState::default();
    let mut actions = Vec::new();
    apply_command_item(
        &CommandAction::NewBankingWorkspace,
        &mut state,
        &mut actions,
    );
    assert_eq!(actions, vec![UiAction::NewBankingWorkspace]);
    assert!(!state.command_palette_open);
}

#[test]
fn palette_and_helpers_treat_banking_tabs_as_ephemeral() {
    let mut bank = tab(4, "Bank", "https://bank.example");
    bank.workspace_id = Workspace::BANK_ID;
    bank.workspace_name = Workspace::BANK_NAME.to_string();
    let items = command_palette_items(
        "bank",
        &[bank.clone()],
        Some(4),
        &BrowserPreferences::default(),
    );
    let tab_item = items
        .iter()
        .find(|item| item.action == CommandAction::SelectTab(4))
        .expect("bank tab row");
    assert_eq!(
        tab_item.icon,
        String::from(egui_material_icons::icons::ICON_ACCOUNT_BALANCE)
    );

    let mut state = ChromeState::default();
    state.tabs = vec![bank];
    state.active_tab_id = Some(4);
    state.bookmarks = vec![BookmarkInfo {
        id: 1,
        workspace_id: Workspace::BANK_ID,
        url: "https://bank.example".to_string(),
        title: "Bank".to_string(),
        folder: "Banking".to_string(),
    }];
    assert!(super::active_tab_is_bank(&state));
    assert!(super::active_tab_is_ephemeral(&state));
    assert!(!super::active_tab_is_private(&state));
    assert_eq!(active_bookmark_key(&state), None);
}

#[test]
fn banking_workspace_is_excluded_from_settings_and_storage_overrides() {
    let bank = Workspace::bank_workspace();
    let mut bank_info = WorkspaceInfo {
        id: bank.id,
        name: bank.name,
        icon: bank.icon,
        color: bank.color,
        storage_mode: None,
        is_default: false,
        is_active: true,
    };
    bank_info.is_active = true;
    let normal = WorkspaceInfo {
        id: 1,
        name: "Personal".to_string(),
        icon: WorkspaceIcon::Work,
        color: WorkspaceColor::Blue,
        storage_mode: None,
        is_default: true,
        is_active: false,
    };
    let mut state = ChromeState::default();
    state.workspaces = vec![normal, bank_info];
    state.active_workspace_id = Workspace::BANK_ID;
    state.sync_workspace_draft();
    assert_eq!(
        state.selected_workspace_id,
        Some(1),
        "Settings must never select the Banking workspace for editing"
    );

    let mut prefs = BrowserPreferences::default();
    apply_workspace_storage_override(
        &mut prefs,
        Workspace::BANK_ID,
        Some(WorkspaceStorageMode::Shared),
    );
    assert!(prefs.workspace_storage_overrides.is_empty());

    let mut bank_tab = tab(5, "Bank", "https://bank.example");
    bank_tab.workspace_id = Workspace::BANK_ID;
    bank_tab.workspace_name = Workspace::BANK_NAME.to_string();
    let normal_tab = tab(6, "Docs", "https://docs.example");
    state.tabs = vec![bank_tab, normal_tab];
    state.active_workspace_id = Workspace::BANK_ID;
    let bank_items = rail_menu_items(&state, 5);
    assert!(bank_items
        .iter()
        .any(|item| item.label == "Banking tabs stay in Banking"));
    assert!(!bank_items
        .iter()
        .any(|item| matches!(item.action, RailMenuAction::MoveTabToWorkspace { .. })));

    let normal_items = rail_menu_items(&state, 6);
    assert!(!normal_items
        .iter()
        .any(|item| matches!(item.action, RailMenuAction::MoveTabToWorkspace { .. })));
}

#[test]
fn banking_permission_prompt_uses_memory_only_copy_and_badge() {
    for kind in [
        PermissionPromptKind::Media,
        PermissionPromptKind::Notifications,
    ] {
        let bank_prompt = PermissionPrompt {
            kind,
            request_id: 5,
            tab_id: 2,
            origin: "https://bank.example".to_string(),
            permissions: 3,
            label: "microphone and camera".to_string(),
            private: false,
            bank: true,
        };
        let copy = super::permission_prompt_remember_text(&bank_prompt);
        assert!(
            copy.contains("Banking") && copy.contains("only while Banking is open"),
            "Banking prompt copy must explain memory-only behavior, got {copy:?}"
        );
        assert_eq!(
            super::permission_prompt_badge(&bank_prompt),
            Some("Banking · not saved")
        );
        let mut state = ChromeState::default();
        state.permission_prompt = Some(bank_prompt);
        let ctx = egui::Context::default();
        let mut actions = Vec::new();
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                pos2(0.0, 0.0),
                vec2(1000.0, 760.0),
            )),
            ..Default::default()
        };
        let mut output = ctx.run_ui(raw, |ui| {
            ChromeRenderer::build_permission_prompt(ui.ctx(), &state, &mut actions);
        });
        output.textures_delta.clear();
        assert!(actions.is_empty());
    }

    let normal_prompt = PermissionPrompt {
        kind: PermissionPromptKind::Media,
        request_id: 6,
        tab_id: 2,
        origin: "https://meet.example".to_string(),
        permissions: 1,
        label: "microphone".to_string(),
        private: false,
        bank: false,
    };
    assert_eq!(
        super::permission_prompt_remember_text(&normal_prompt),
        "Kasumi remembers your choice for this site."
    );
    assert_eq!(super::permission_prompt_badge(&normal_prompt), None);

    let private_prompt = PermissionPrompt {
        private: true,
        ..normal_prompt
    };
    assert_eq!(
        super::permission_prompt_remember_text(&private_prompt),
        "This choice is forgotten when Incognito closes."
    );
    assert_eq!(
        super::permission_prompt_badge(&private_prompt),
        Some("Incognito")
    );
}

#[test]
fn toast_geometry_stays_inside_narrow_windows() {
    let screen = egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(180.0, 320.0));
    let (pos, width) = ChromeRenderer::toast_geometry(screen, true);
    assert!(width >= 1.0);
    assert!(pos.x >= screen.left());
    assert!(pos.x + width <= screen.right() + 0.01);
}

fn collect_rendered_texts(shapes: &[egui::epaint::ClippedShape]) -> Vec<(egui::Rect, String)> {
    fn visit(shape: &egui::Shape, out: &mut Vec<(egui::Rect, String)>) {
        match shape {
            egui::Shape::Text(text) => {
                let rect = egui::Rect::from_min_size(text.pos, text.galley.size());
                out.push((rect, text.galley.text().to_string()));
            }
            egui::Shape::Vec(children) => {
                for child in children {
                    visit(child, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    for clipped in shapes {
        visit(&clipped.shape, &mut out);
    }
    out
}

#[test]
fn interstitial_state_is_modal_and_sanitizes_fields() {
    let mut state = ChromeState::default();
    state.interstitial = Some(InterstitialState {
        tab_id: 4,
        url: "https://malware.fixture.test/\u{202e}spoof\npath".to_string(),
        source: "Cached threat feed (fixture.txt)".to_string(),
        reason: "Matched local threat entry host:malware.fixture.test".to_string(),
        kind: InterstitialKind::MaliciousSite,
    });
    assert!(state.has_modal_overlay());
    assert!(state.has_overlay());
    assert!(!state.is_toast_only());
    state.show_toast(
        ToastKind::Success,
        "Threat feeds",
        "Loaded 1 threat feed entries",
    );
    assert!(
        state.toast.is_none(),
        "toasts must queue behind the interstitial modal"
    );
    assert_eq!(state.pending_toasts.len(), 1);
    state.interstitial = None;
    assert!(!state.has_modal_overlay());
    state.promote_pending_toast();
    assert!(state.toast.is_some());

    assert_eq!(
        sanitize_interstitial_field("  https://a.test/\u{202e}x\n  ", 80),
        "https://a.test/ x"
    );
    assert!(
        sanitize_interstitial_field(&"a".repeat(500), 120)
            .chars()
            .count()
            <= 120
    );
}

#[test]
fn interstitial_renders_opaque_card_and_escape_dismisses() {
    let ctx = egui::Context::default();
    let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 760.0));
    let mut state = ChromeState::default();
    state.interstitial = Some(InterstitialState {
        tab_id: 12,
        url: "https://malware.fixture.test/path".to_string(),
        source: "Cached threat feed (fixture.txt)".to_string(),
        reason: "Matched local threat entry host:malware.fixture.test".to_string(),
        kind: InterstitialKind::MaliciousSite,
    });
    let mut actions = Vec::new();
    let mut output = None;
    for _ in 0..2 {
        clear_textures(
            &ctx,
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                ChromeRenderer::build_interstitial(ui.ctx(), &state, &mut actions);
            },
        );
        let raw = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        let frame = ctx.run_ui(raw, |ui| {
            ChromeRenderer::build_interstitial(ui.ctx(), &state, &mut actions);
        });
        output = Some(frame);
    }
    let frame = output.expect("interstitial frame");
    let texts = collect_rendered_texts(&frame.shapes);
    let joined: String = texts
        .iter()
        .map(|(_, text)| text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined.contains("Dangerous site blocked"));
    assert!(joined.contains("https://malware.fixture.test/path"));
    assert!(joined.contains("Cached threat feed (fixture.txt)"));
    assert!(joined.contains("host:malware.fixture.test"));
    assert!(joined.contains("Back to safety"));

    let ctx = egui::Context::default();
    let mut actions = Vec::new();
    let raw = egui::RawInput {
        screen_rect: Some(screen),
        events: vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: Some(egui::Key::Escape),
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
        ..Default::default()
    };
    let mut out = ctx.run_ui(raw, |ui| {
        ChromeRenderer::build_interstitial(ui.ctx(), &state, &mut actions);
    });
    out.textures_delta.clear();
    assert_eq!(actions, vec![UiAction::DismissInterstitial { tab_id: 12 }]);
}

#[test]
fn settings_privacy_section_masks_api_key_and_renders_reload_control() {
    let ctx = egui::Context::default();
    let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 760.0));
    let mut state = ChromeState::default();
    state.workspaces = vec![WorkspaceInfo {
        id: 1,
        name: "Personal".to_string(),
        icon: WorkspaceIcon::Work,
        color: WorkspaceColor::Blue,
        storage_mode: None,
        is_default: true,
        is_active: true,
    }];
    state.active_workspace_id = 1;
    state.preferences.web_risk_api_key = "user-secret-key".to_string();
    state.preferences.web_risk_proxy = "https://proxy.example.test/hashes:search".to_string();
    state.open_settings();
    let mut actions = Vec::new();
    let mut output = None;
    for _ in 0..3 {
        let raw = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        let mut frame = ctx.run_ui(raw, |ui| {
            ChromeRenderer::build_settings(ui.ctx(), &mut state, &mut actions);
        });
        frame.textures_delta.clear();
        output = Some(frame);
    }
    let frame = output.expect("settings frame");
    let texts = collect_rendered_texts(&frame.shapes);
    let joined: String = texts
        .iter()
        .map(|(_, text)| text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(joined.contains("PRIVACY"));
    assert!(joined.contains("URL REPUTATION"));
    assert!(joined.contains("Reload local threat feeds"));
    assert!(joined.contains("Web Risk API key"));
    assert!(joined.contains("Proxy endpoint"));
    assert!(
        !joined.contains("user-secret-key"),
        "password-masked API key must not render as plain text"
    );
    assert!(actions.is_empty());
}

#[test]
fn settings_reload_threat_feeds_button_action_maps_only_on_click() {
    assert_eq!(
        threat_feeds_reload_action(true),
        Some(UiAction::ReloadThreatFeeds)
    );
    assert_eq!(threat_feeds_reload_action(false), None);
}

#[test]
fn chrome_state_debug_redacts_web_risk_api_key_drafts() {
    let mut state = ChromeState::default();
    state.preferences.web_risk_api_key = "user-secret-key".to_string();
    state.settings_draft.web_risk_api_key = "user-secret-key".to_string();
    state.settings_web_risk_api_key_draft = "user-secret-key".to_string();
    let debug = format!("{state:?}");
    assert!(!debug.contains("user-secret-key"));
    assert!(debug.contains("<redacted>"));
}

#[test]
fn settings_preserves_partial_proxy_draft_and_applies_valid_values() {
    let ctx = egui::Context::default();
    let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 760.0));
    let mut state = ChromeState::default();
    state.workspaces = vec![WorkspaceInfo {
        id: 1,
        name: "Personal".to_string(),
        icon: WorkspaceIcon::Work,
        color: WorkspaceColor::Blue,
        storage_mode: None,
        is_default: true,
        is_active: true,
    }];
    state.active_workspace_id = 1;
    state.open_settings();

    // Simulate intermediate typing in the proxy and key fields.
    state.settings_web_risk_proxy_draft = "https://".to_string();
    state.settings_web_risk_api_key_draft = "  ".to_string();
    let mut actions = Vec::new();
    for _ in 0..2 {
        let raw = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        let mut frame = ctx.run_ui(raw, |ui| {
            ChromeRenderer::build_settings(ui.ctx(), &mut state, &mut actions);
        });
        frame.textures_delta.clear();
    }
    assert_eq!(state.settings_web_risk_proxy_draft, "https://");
    assert_eq!(state.settings_web_risk_api_key_draft, "  ");
    assert_eq!(state.preferences.web_risk_proxy, "");
    assert_eq!(state.preferences.web_risk_api_key, "");
    assert!(
        !actions
            .iter()
            .any(|action| matches!(action, UiAction::ApplyPreferences(_))),
        "partial/invalid drafts must not apply or wipe the draft: {actions:?}"
    );

    // A complete valid proxy and trimmed key apply through autosave.
    state.settings_web_risk_proxy_draft = "https://proxy.example.test/hashes:search".to_string();
    state.settings_web_risk_api_key_draft = " user-key ".to_string();
    let raw = egui::RawInput {
        screen_rect: Some(screen),
        ..Default::default()
    };
    let mut frame = ctx.run_ui(raw, |ui| {
        ChromeRenderer::build_settings(ui.ctx(), &mut state, &mut actions);
    });
    frame.textures_delta.clear();
    assert_eq!(
        state.preferences.web_risk_proxy,
        "https://proxy.example.test/hashes:search"
    );
    assert_eq!(state.preferences.web_risk_api_key, "user-key");
    assert!(
        actions.iter().any(|action| matches!(
            action,
            UiAction::ApplyPreferences(prefs)
                if prefs.web_risk_api_key == "user-key"
                    && prefs.web_risk_proxy == "https://proxy.example.test/hashes:search"
        )),
        "valid values must emit ApplyPreferences: {actions:?}"
    );
    // Raw draft text is preserved while editing.
    assert_eq!(
        state.settings_web_risk_proxy_draft,
        "https://proxy.example.test/hashes:search"
    );
    assert_eq!(state.settings_web_risk_api_key_draft, " user-key ");
}

#[test]
fn settings_access_palette_lists_every_supported_chrome_page() {
    let prefs = BrowserPreferences::default();
    for active in [None, Some(7)] {
        let items = command_palette_items("", &[], active, &prefs);
        let mut icons = std::collections::HashSet::new();
        for page in crate::browser::chrome_pages::SUPPORTED_CHROME_PAGES {
            let item = items
                .iter()
                .find(|item| {
                    item.action
                        == CommandAction::OpenChromePage {
                            url: page.url.to_string(),
                        }
                })
                .unwrap_or_else(|| panic!("palette missing chrome page {}", page.url));
            assert_eq!(item.label, page.label);
            assert!(!item.label.is_empty());
            assert!(
                item.subtitle
                    .starts_with(&format!("{} · {}", page.url, page.description)),
                "chrome palette subtitle must lead with URL before description: {:?}",
                item.subtitle
            );
            assert_eq!(item.icon.chars().count(), 1);
            icons.insert(item.icon);
        }
        assert!(
            icons.len() >= 10,
            "chrome page rows should use varied Material icons: {icons:?}"
        );
    }
}

#[test]
fn settings_access_banking_palette_omits_chrome_page_rows() {
    let prefs = BrowserPreferences::default();
    let mut bank = tab(9, "Bank", "https://bank.example/account");
    bank.workspace_id = Workspace::BANK_ID;
    bank.workspace_name = "Banking".to_string();
    for query in ["", "gpu", "chrome", "version"] {
        let items = command_palette_items(query, &[bank.clone()], Some(9), &prefs);
        assert!(
            items
                .iter()
                .all(|item| !matches!(item.action, CommandAction::OpenChromePage { .. })),
            "Banking palette must omit chrome pages for query {query:?}"
        );
    }
    for query in [
        "chrome://settings",
        "chrome://gpu/",
        "view-source:chrome://gpu/",
    ] {
        let items = command_palette_items(query, &[bank.clone()], Some(9), &prefs);
        assert!(
            items.iter().all(|item| match &item.action {
                CommandAction::Navigate { url, .. } | CommandAction::NewTab(Some(url)) => {
                    !crate::browser::chrome_pages::is_chrome_url(url)
                }
                CommandAction::NewTab(None) => true,
                CommandAction::OpenChromePage { .. } => false,
                _ => true,
            }),
            "Banking palette must omit generic chrome:// navigation rows for {query:?}: {items:?}"
        );
    }
    let normal = tab(10, "Docs", "https://docs.example/");
    let items = command_palette_items("", &[normal], Some(10), &prefs);
    assert!(items
        .iter()
        .any(|item| matches!(item.action, CommandAction::OpenChromePage { .. })));
}

#[test]
fn settings_access_palette_filters_chrome_pages_by_label_url_and_description() {
    let prefs = BrowserPreferences::default();
    let items = command_palette_items("gpu", &[], Some(7), &prefs);
    assert!(items.iter().any(|item| {
        item.action
            == CommandAction::OpenChromePage {
                url: "chrome://gpu/".to_string(),
            }
    }));
    assert!(!items.iter().any(|item| {
        item.action
            == CommandAction::OpenChromePage {
                url: "chrome://version/".to_string(),
            }
    }));

    let items = command_palette_items("net-internals", &[], Some(7), &prefs);
    assert!(items.iter().any(|item| {
        item.action
            == CommandAction::OpenChromePage {
                url: "chrome://net-internals/".to_string(),
            }
    }));

    let items = command_palette_items("codecs", &[], Some(7), &prefs);
    assert!(items.iter().any(|item| {
        item.action
            == CommandAction::OpenChromePage {
                url: "chrome://media-internals/".to_string(),
            }
    }));

    let items = command_palette_items("chrome://gpu/", &[], Some(7), &prefs);
    assert!(items.iter().any(|item| {
        item.action
            == CommandAction::OpenChromePage {
                url: "chrome://gpu/".to_string(),
            }
    }));

    let items = command_palette_items("zzzz-no-match", &[], Some(7), &prefs);
    assert!(
        items
            .iter()
            .all(|item| !matches!(item.action, CommandAction::OpenChromePage { .. })),
        "no chrome page matches should leave the normal palette unchanged"
    );
    assert!(
        items
            .iter()
            .any(|item| matches!(item.action, CommandAction::Navigate { .. })),
        "normal navigation choice stays available"
    );

    let items = command_palette_items("gpu status", &[], Some(7), &prefs);
    let chrome_rows: Vec<_> = items
        .iter()
        .filter(|item| matches!(item.action, CommandAction::OpenChromePage { .. }))
        .collect();
    assert_eq!(chrome_rows.len(), 1);
    assert_eq!(
        chrome_rows[0].action,
        CommandAction::OpenChromePage {
            url: "chrome://gpu/".to_string(),
        }
    );
    assert_eq!(chrome_rows[0].label, "GPU status");

    let items = command_palette_items("gpu stat", &[], Some(7), &prefs);
    let chrome_rows: Vec<_> = items
        .iter()
        .filter(|item| matches!(item.action, CommandAction::OpenChromePage { .. }))
        .collect();
    assert_eq!(chrome_rows.len(), 1);
    assert_eq!(
        chrome_rows[0].action,
        CommandAction::OpenChromePage {
            url: "chrome://gpu/".to_string(),
        }
    );
}

#[test]
fn settings_access_palette_open_chrome_page_navigates_or_opens_new_tab() {
    let mut state = ChromeState::default();
    let mut actions = Vec::new();
    apply_command_item(
        &CommandAction::OpenChromePage {
            url: "chrome://gpu/".to_string(),
        },
        &mut state,
        &mut actions,
    );
    assert_eq!(
        actions,
        vec![UiAction::NewTab {
            url: Some("chrome://gpu/".to_string()),
        }]
    );

    actions.clear();
    state.active_tab_id = Some(7);
    apply_command_item(
        &CommandAction::OpenChromePage {
            url: "chrome://version/".to_string(),
        },
        &mut state,
        &mut actions,
    );
    assert_eq!(
        actions,
        vec![UiAction::Navigate {
            tab_id: 7,
            url: "chrome://version/".to_string(),
        }]
    );
    assert!(!state.command_palette_open);
}

#[test]
fn settings_access_omnibox_keeps_chrome_urls_unchanged() {
    for url in [
        "chrome://gpu/",
        "chrome://version/",
        "chrome://settings",
        "chrome://extensions/",
        "chrome://net-internals/#events",
    ] {
        assert_eq!(resolve_omnibox(url), url);
        assert_eq!(
            resolve_omnibox_with_search(url, "https://search.test/?q="),
            url
        );
    }
    assert_eq!(resolve_omnibox("  chrome://gpu/  "), "chrome://gpu/");
    // Unsupported chrome URL typing stays a direct navigation target; the
    // TabManager intercepts it into the native explanation instead of search.
    let items = command_palette_items(
        "chrome://settings",
        &[],
        Some(7),
        &BrowserPreferences::default(),
    );
    assert!(items.iter().any(|item| {
        item.action
            == CommandAction::Navigate {
                tab_id: 7,
                url: "chrome://settings".to_string(),
            }
    }));

    // Malformed chrome-scheme inputs must also reach the explanation path,
    // never the search fallback.
    for malformed in ["chrome://settings:abc", "chrome://[", "chrome:settings"] {
        assert_eq!(resolve_omnibox(malformed), malformed);
        assert_eq!(
            resolve_omnibox_with_search(malformed, "https://search.test/?q="),
            malformed
        );
        let items = command_palette_items(malformed, &[], Some(7), &BrowserPreferences::default());
        assert!(items.iter().any(|item| {
            item.action
                == CommandAction::Navigate {
                    tab_id: 7,
                    url: malformed.to_string(),
                }
        }));
        assert!(items.iter().all(|item| !matches!(
            &item.action,
            CommandAction::Navigate { url, .. } if url.contains("search.test")
        )));
    }
    assert_eq!(
        resolve_omnibox_with_search("  chrome://settings:abc  ", "https://search.test/?q="),
        "chrome://settings:abc"
    );
}

#[test]
fn settings_access_interstitial_renders_copy_per_kind() {
    let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 760.0));

    let render_text =
        |kind: InterstitialKind, url: &str, reason: &str| -> (String, Vec<UiAction>) {
            let ctx = egui::Context::default();
            let mut state = ChromeState::default();
            state.interstitial = Some(InterstitialState {
                tab_id: 15,
                url: url.to_string(),
                source: "test source".to_string(),
                reason: reason.to_string(),
                kind,
            });
            let mut actions = Vec::new();
            let mut output = None;
            for _ in 0..2 {
                let raw = egui::RawInput {
                    screen_rect: Some(screen),
                    ..Default::default()
                };
                let mut frame = ctx.run_ui(raw, |ui| {
                    ChromeRenderer::build_interstitial(ui.ctx(), &state, &mut actions);
                });
                frame.textures_delta.clear();
                output = Some(frame);
            }
            let frame = output.expect("interstitial frame");
            let texts = collect_rendered_texts(&frame.shapes);
            let joined = texts
                .iter()
                .map(|(_, text)| text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            (joined, actions)
        };

    let (unsupported, actions) = render_text(
        InterstitialKind::UnsupportedChromePage,
        "chrome://settings",
        "Kasumi cannot open chrome://settings because CEF does not implement Chromium's WebUI settings page.",
    );
    assert!(unsupported.contains("Internal page not available"));
    assert!(unsupported.contains("REQUESTED URL"));
    assert!(unsupported.contains("chrome://settings"));
    assert!(unsupported.contains("Back to previous page"));
    assert!(!unsupported.contains("Dangerous site blocked"));
    assert!(actions.is_empty());

    let (failed, actions) = render_text(
        InterstitialKind::ChromePageLoadFailed,
        "chrome://gpu/",
        "Kasumi could not load chrome://gpu/ in Chromium: ERR_FAILED",
    );
    assert!(failed.contains("Internal page failed to load"));
    assert!(failed.contains("FAILED URL"));
    assert!(failed.contains("chrome://gpu/"));
    assert!(failed.contains("ERR_FAILED"));
    assert!(failed.contains("Back to previous page"));
    assert!(!failed.contains("Dangerous site blocked"));
    assert!(actions.is_empty());

    let (malicious_long, _) = render_text(
        InterstitialKind::MaliciousSite,
        "https://malware.fixture.test/",
        &format!("{}SENTINEL", "x".repeat(230)),
    );
    assert!(
        !malicious_long.contains("SENTINEL"),
        "malicious reasons must stay truncated at 220 characters"
    );
}

#[test]
fn settings_access_chrome_interstitial_outside_click_dismisses_and_reason_fits() {
    let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1000.0, 760.0));
    let long_reason = crate::browser::chrome_pages::unsupported_reason(&format!(
        "chrome://settings/{}",
        "a".repeat(400)
    ));
    assert!(long_reason.ends_with("no Chrome profile was read."));

    let run_kind = |kind: InterstitialKind, reason: &str| -> (String, Vec<UiAction>) {
        let ctx = egui::Context::default();
        let mut state = ChromeState::default();
        state.interstitial = Some(InterstitialState {
            tab_id: 21,
            url: "chrome://settings".to_string(),
            source: "test source".to_string(),
            reason: reason.to_string(),
            kind,
        });
        let mut actions = Vec::new();
        let point = pos2(8.0, 8.0);
        let mut rendered = String::new();
        for frame_index in 0..4 {
            let events = match frame_index {
                2 => vec![
                    egui::Event::PointerMoved(point),
                    egui::Event::PointerButton {
                        pos: point,
                        button: egui::PointerButton::Primary,
                        pressed: true,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                3 => vec![
                    egui::Event::PointerMoved(point),
                    egui::Event::PointerButton {
                        pos: point,
                        button: egui::PointerButton::Primary,
                        pressed: false,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                _ => Vec::new(),
            };
            let raw = egui::RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            };
            let mut frame = ctx.run_ui(raw, |ui| {
                ChromeRenderer::build_interstitial(ui.ctx(), &state, &mut actions);
            });
            let texts = collect_rendered_texts(&frame.shapes);
            if frame_index == 1 {
                rendered = texts
                    .iter()
                    .map(|(_, text)| text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n");
            }
            frame.textures_delta.clear();
        }
        (rendered, actions)
    };

    let (rendered, actions) = run_kind(InterstitialKind::UnsupportedChromePage, &long_reason);
    assert!(
        rendered.contains("Use Kasumi's native Settings (Cmd/Ctrl+,) instead"),
        "long chrome reason must render its actionable guidance: {rendered}"
    );
    assert!(rendered.contains("no Chrome profile was read."));
    assert!(actions.contains(&UiAction::DismissInterstitial { tab_id: 21 }));

    let (_, actions) = run_kind(
        InterstitialKind::ChromePageLoadFailed,
        "Kasumi could not load chrome://gpu/ in Chromium: ERR_FAILED",
    );
    assert!(actions.contains(&UiAction::DismissInterstitial { tab_id: 21 }));

    let (_, actions) = run_kind(
        InterstitialKind::MaliciousSite,
        "Matched local threat entry host:malware.fixture.test",
    );
    assert!(
        !actions.contains(&UiAction::DismissInterstitial { tab_id: 21 }),
        "malicious-site interstitial keeps its existing dismissal behavior"
    );
}

#[test]
fn settings_access_chrome_bookmark_editor_enables_only_supported_chrome_urls() {
    let screen = egui::Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
    let run_editor = |draft_url: &str| -> Vec<UiAction> {
        let ctx = egui::Context::default();
        let mut state = ChromeState::default();
        state.bookmark_manager_open = true;
        state.workspaces = vec![WorkspaceInfo {
            id: 1,
            name: "Personal".to_string(),
            icon: WorkspaceIcon::Work,
            color: WorkspaceColor::Blue,
            storage_mode: None,
            is_default: true,
            is_active: true,
        }];
        state.bookmarks = vec![bookmark(
            1,
            "Rust docs",
            "https://doc.rust-lang.org",
            "Personal",
        )];
        state.selected_bookmark_key = Some((1, "https://doc.rust-lang.org".to_string()));
        state.bookmark_title_draft = "Rust docs".to_string();
        state.bookmark_url_draft = draft_url.to_string();
        state.bookmark_workspace_id_draft = 1;
        state.bookmark_folder_draft = "Personal".to_string();
        let mut actions = Vec::new();
        let mut save_point = None;
        let mut last_texts = Vec::new();
        let scroll_point = screen.center();
        for frame_index in 0..8 {
            let events = if frame_index == 0 {
                Vec::new()
            } else {
                vec![
                    egui::Event::PointerMoved(scroll_point),
                    egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: vec2(0.0, -400.0),
                        phase: egui::TouchPhase::Move,
                        source: egui::MouseWheelSource::Unknown,
                        modifiers: egui::Modifiers::NONE,
                    },
                ]
            };
            let raw = egui::RawInput {
                screen_rect: Some(screen),
                events,
                ..Default::default()
            };
            let mut frame = ctx.run_ui(raw, |ui| {
                ChromeRenderer::build_bookmark_manager(ui.ctx(), &mut state, &mut actions);
            });
            last_texts = collect_rendered_texts(&frame.shapes);
            save_point = last_texts
                .iter()
                .find(|(_, text)| text.contains("Save bookmark"))
                .map(|(rect, _)| rect.center());
            frame.textures_delta.clear();
            if save_point.is_some() {
                break;
            }
        }
        let point = save_point.unwrap_or_else(|| {
            panic!(
                "Save bookmark button rendered; texts: {:?}",
                last_texts.iter().map(|(_, text)| text).collect::<Vec<_>>()
            )
        });
        for pressed in [true, false] {
            let raw = egui::RawInput {
                screen_rect: Some(screen),
                events: vec![
                    egui::Event::PointerMoved(point),
                    egui::Event::PointerButton {
                        pos: point,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            };
            let mut frame = ctx.run_ui(raw, |ui| {
                ChromeRenderer::build_bookmark_manager(ui.ctx(), &mut state, &mut actions);
            });
            frame.textures_delta.clear();
        }
        actions
    };

    let actions = run_editor("chrome://gpu/");
    assert!(
        actions.iter().any(|action| matches!(
            action,
            UiAction::SaveBookmark { url, .. } if url == "chrome://gpu/"
        )),
        "supported chrome URL must enable the bookmark editor Save action: {actions:?}"
    );

    let actions = run_editor("chrome://settings");
    assert!(
        actions.is_empty(),
        "unsupported chrome URL must leave Save disabled: {actions:?}"
    );
}

#[test]
fn settings_access_bookmark_command_rejects_unsupported_chrome_url() {
    let mut state = ChromeState::default();
    state.tabs = vec![tab(7, "Settings", "chrome://settings")];
    state.active_tab_id = Some(7);
    let mut actions = Vec::new();
    apply_command_item(&CommandAction::BookmarkActiveTab, &mut state, &mut actions);
    assert!(
        actions.is_empty(),
        "unsupported chrome page must not emit AddBookmark: {actions:?}"
    );
    let toast = state
        .toast
        .as_ref()
        .expect("error toast for unsupported page");
    assert_eq!(toast.kind, ToastKind::Error);
    assert!(toast.message.contains("Unsupported chrome://"));

    state.toast = None;
    actions.clear();
    state.tabs = vec![tab(8, "GPU", "chrome://gpu/")];
    state.active_tab_id = Some(8);
    apply_command_item(&CommandAction::BookmarkActiveTab, &mut state, &mut actions);
    assert_eq!(actions, vec![UiAction::AddBookmark { tab_id: 8 }]);
    assert_eq!(
        state.toast.as_ref().map(|toast| toast.kind),
        Some(ToastKind::Success)
    );
}
