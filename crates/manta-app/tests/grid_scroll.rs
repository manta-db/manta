use manta_app::grid_scroll::*;

#[test]
fn whole_lines_are_notches() {
    assert_eq!(classify_lines(-3.0, 28.), WheelInput::Notch(-3));
    assert_eq!(classify_lines(2.95, 28.), WheelInput::Notch(3));
}
#[test]
fn fractional_lines_are_direct_pixels() {
    assert_eq!(classify_lines(0.4, 28.), WheelInput::Direct(0.4 * 28.));
    assert_eq!(classify_lines(-1.5, 28.), WheelInput::Direct(-1.5 * 28.));
}
#[test]
fn notch_from_rest_snaps_to_row_boundary() {
    assert_eq!(notch_target(None, -10., -3, 28., 10_000.), -84.);
    assert_eq!(notch_target(None, -50., -3, 28., 10_000.), -140.);
}
#[test]
fn rapid_notches_accumulate_from_pending_target() {
    assert_eq!(notch_target(Some(-84.), -30., -3, 28., 10_000.), -168.);
}
#[test]
fn notch_target_clamps_to_range() {
    assert_eq!(notch_target(None, -84., -3, 28., 100.), -100.);
    assert_eq!(notch_target(None, 0., 3, 28., 100.), 0.);
}
#[test]
fn notch_target_with_zero_max_stays_put() {
    assert_eq!(notch_target(None, 0., -3, 28., 0.), 0.);
}
#[test]
fn axis_lock_drops_off_axis_events_within_a_gesture() {
    let mut l = AxisLock::default();
    assert!(l.accept(Axis::Vertical, 0.));
    assert!(!l.accept(Axis::Horizontal, 10.));
    assert!(l.accept(Axis::Vertical, 20.));
    assert!(l.accept(Axis::Horizontal, 170.)); // 150 ms after the last event: new gesture
    assert!(!l.accept(Axis::Vertical, 200.));
}
#[test]
fn rejected_events_keep_the_gesture_alive() {
    let mut l = AxisLock::default();
    assert!(l.accept(Axis::Vertical, 0.));
    assert!(!l.accept(Axis::Horizontal, 100.));
    assert!(!l.accept(Axis::Horizontal, 200.));
}
#[test]
fn event_axis_prefers_vertical_on_ties() {
    assert_eq!(event_axis(0., -3.), Some(Axis::Vertical));
    assert_eq!(event_axis(-3., 0.), Some(Axis::Horizontal));
    assert_eq!(event_axis(2., 2.), Some(Axis::Vertical));
    assert_eq!(event_axis(0., 0.), None);
}
#[test]
fn glide_eases_out_and_finishes_at_110ms() {
    assert_eq!(glide_offset(0., -84., 0.), (0., false));
    let (mid, done) = glide_offset(0., -84., 55.);
    assert!((mid - (-84. * 0.875)).abs() < 1e-3 && !done);
    assert_eq!(glide_offset(0., -84., 110.), (-84., true));
    assert_eq!(glide_offset(0., -84., 500.), (-84., true));
}
#[test]
fn notch_target_with_negative_max_does_not_panic() {
    assert_eq!(notch_target(None, 0., -1, 28., -50.), 0.);
}
#[test]
fn glide_ignores_negative_elapsed() {
    assert_eq!(glide_offset(0., -84., -55.), (0., false));
}
