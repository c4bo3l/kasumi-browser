use super::{cef_handle_as_ptr, cef_handle_is_null, ptr_as_cef_handle, ContentRect};
use crate::config::{rail_width, RAIL_WIDTH_COLLAPSED, RAIL_WIDTH_EXPANDED, TOP_HUD_HEIGHT};

#[test]
fn null_native_handles_are_detected_across_platforms() {
    assert!(cef_handle_is_null(ptr_as_cef_handle(std::ptr::null_mut())));
}

#[test]
fn native_handle_round_trip_preserves_xid_and_pointer_values() {
    let ptr = 0x1234_usize as *mut std::ffi::c_void;
    assert_eq!(cef_handle_as_ptr(ptr_as_cef_handle(ptr)), ptr);
}

#[test]
fn content_rect_is_logical_and_starts_right_of_rail_and_below_top_hud() {
    let rect = ContentRect::from_window(2560, 1600, 2.0, rail_width(true), TOP_HUD_HEIGHT, 0.0);
    assert_eq!(rect.x, RAIL_WIDTH_EXPANDED as u32);
    assert_eq!(rect.y, TOP_HUD_HEIGHT as u32);
    assert_eq!(rect.width, 1280 - RAIL_WIDTH_EXPANDED as u32);
    assert_eq!(rect.height, 800 - TOP_HUD_HEIGHT as u32);
    assert_eq!(rect.scale_factor, 2.0);
    let physical_rail = (RAIL_WIDTH_EXPANDED * 2.0) as u32;
    let physical_top = (TOP_HUD_HEIGHT * 2.0) as u32;
    assert_eq!(
        rect.to_physical(),
        (
            physical_rail,
            physical_top,
            2560 - physical_rail,
            1600 - physical_top
        )
    );
}

#[test]
fn collapsed_rail_leaves_a_favicon_width_strip() {
    let rect = ContentRect::from_window(2560, 1600, 2.0, rail_width(false), 0.0, 0.0);
    assert_eq!(rect.x, RAIL_WIDTH_COLLAPSED as u32);
    assert_eq!(rect.width, 1280 - RAIL_WIDTH_COLLAPSED as u32);
    assert_eq!(rect.height, 800);
}

#[test]
fn content_rect_reserves_the_bottom_devtools_inset() {
    let rect = ContentRect::from_window(2560, 1600, 2.0, rail_width(true), 44.0, 320.0);
    assert_eq!(rect.x, RAIL_WIDTH_EXPANDED as u32);
    assert_eq!(rect.y, 44);
    assert_eq!(rect.width, 1280 - RAIL_WIDTH_EXPANDED as u32);
    assert_eq!(rect.height, 800 - 44 - 320);
}

#[test]
fn content_rect_saturates_when_insets_exceed_the_window() {
    let rect = ContentRect::from_window(800, 600, 1.0, 5000.0, 44.0, 320.0);
    assert_eq!(rect.x, 800);
    assert_eq!(rect.width, 0);
    assert_eq!(rect.y, 44);
    assert_eq!(rect.height, 600 - 44 - 320);

    let tall = ContentRect::from_window(800, 600, 1.0, 0.0, 5000.0, 5000.0);
    assert_eq!(tall.y, 600);
    assert_eq!(tall.height, 0);

    let deep_bottom = ContentRect::from_window(800, 600, 1.0, 0.0, 44.0, 5000.0);
    assert_eq!(deep_bottom.height, 0);
}

#[test]
fn content_rect_handles_zero_and_invalid_scale_factors() {
    let zero = ContentRect::from_window(800, 600, 0.0, 0.0, 0.0, 0.0);
    assert_eq!(zero.width, 800);
    assert_eq!(zero.scale_factor, 1.0);

    let invalid = ContentRect::from_window(800, 600, f64::NAN, 0.0, 0.0, 0.0);
    assert_eq!(invalid.width, 800);
    assert_eq!(invalid.scale_factor, 1.0);

    let negative_inset = ContentRect::from_window(800, 600, 1.0, -10.0, f32::NAN, -4.0);
    assert_eq!(negative_inset.x, 0);
    assert_eq!(negative_inset.y, 0);
    assert_eq!(negative_inset.width, 800);
    assert_eq!(negative_inset.height, 600);

    let empty = ContentRect::from_window(0, 0, 1.0, 0.0, 0.0, 0.0);
    assert_eq!(empty.width, 0);
    assert_eq!(empty.height, 0);
}

#[test]
fn content_rect_rounds_fractional_logical_sizes() {
    let rect = ContentRect::from_window(1500, 900, 1.5, 10.0, 0.0, 0.0);
    assert_eq!(rect.width, 990);
    assert_eq!(rect.height, 600);
}
