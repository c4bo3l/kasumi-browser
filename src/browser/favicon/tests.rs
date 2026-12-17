use super::{bitmap_byte_len_matches, bitmap_dimensions_are_valid, image_status_is_ok};

#[test]
fn favicon_http_status_accepts_success_and_data_urls() {
    assert!(image_status_is_ok(0));
    assert!(image_status_is_ok(200));
    assert!(image_status_is_ok(204));
    assert!(image_status_is_ok(299));
    assert!(!image_status_is_ok(-1));
    assert!(!image_status_is_ok(199));
    assert!(!image_status_is_ok(300));
    assert!(!image_status_is_ok(404));
    assert!(!image_status_is_ok(500));
}

#[test]
fn favicon_bitmap_must_have_positive_dimensions() {
    assert!(bitmap_dimensions_are_valid(1, 1));
    assert!(bitmap_dimensions_are_valid(16, 32));
    assert!(!bitmap_dimensions_are_valid(0, 16));
    assert!(!bitmap_dimensions_are_valid(16, 0));
    assert!(!bitmap_dimensions_are_valid(-1, 16));
    assert!(!bitmap_dimensions_are_valid(16, -1));
}

#[test]
fn favicon_bitmap_dimensions_are_bounded() {
    assert!(bitmap_dimensions_are_valid(512, 512));
    assert!(!bitmap_dimensions_are_valid(513, 16));
    assert!(!bitmap_dimensions_are_valid(16, 513));
    assert!(!bitmap_dimensions_are_valid(i32::MAX, i32::MAX));
}

#[test]
fn favicon_bitmap_byte_length_must_match_dimensions() {
    assert!(bitmap_byte_len_matches(1, 1, 4));
    assert!(bitmap_byte_len_matches(16, 32, 16 * 32 * 4));
    assert!(bitmap_byte_len_matches(512, 512, 512 * 512 * 4));
    assert!(!bitmap_byte_len_matches(16, 32, 16 * 32 * 4 - 1));
    assert!(!bitmap_byte_len_matches(16, 32, 0));
    assert!(!bitmap_byte_len_matches(0, 16, 0));
    assert!(!bitmap_byte_len_matches(-1, 16, 64));
    assert!(!bitmap_byte_len_matches(i32::MAX, i32::MAX, usize::MAX));
}
