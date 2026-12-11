use manta_app::tab_wheel::TabWheel;

const T: u64 = 1000;

#[test]
fn line_wheel_is_one_tab_per_notch() {
    let mut w = TabWheel::default();
    assert_eq!(w.lines(1.0), -1);
    assert_eq!(w.lines(-1.0), 1);
    assert_eq!(w.lines(0.0), 0);
}

#[test]
fn first_pixel_step_after_20px() {
    let mut w = TabWheel::default();
    assert_eq!(w.pixels(-19., T), 0);
    assert_eq!(w.pixels(-2., T + 10), 1);
}

#[test]
fn later_steps_every_60px_and_100ms() {
    let mut w = TabWheel::default();
    assert_eq!(w.pixels(-25., T), 1);
    // 5 px left over; 59 more is 64, over 60 but only 90 ms since the last step.
    assert_eq!(w.pixels(-59., T + 90), 0);
    // Still 64 px, now 100 ms on: steps.
    assert_eq!(w.pixels(-1., T + 100), 1);
    // 4 px left; another 60 inside 100 ms of the last step waits.
    assert_eq!(w.pixels(-60., T + 150), 0);
    assert_eq!(w.pixels(-1., T + 200), 1);
}

#[test]
fn pause_or_reversal_starts_new_gesture() {
    let mut w = TabWheel::default();
    assert_eq!(w.pixels(-15., T), 0);
    // A pause over 250 ms drops the 15 px.
    assert_eq!(w.pixels(-15., T + 300), 0);
    assert_eq!(w.pixels(-6., T + 310), 1);
    // A turn drops the accumulator: 19 px the other way is not enough.
    assert_eq!(w.pixels(19., T + 420), 0);
    assert_eq!(w.pixels(2., T + 430), -1);
}

#[test]
fn overflowing_tabs_share_the_list_width_evenly() {
    // 700px list, 96px minimum, 4px gaps: 7 slots fit; 7 * w + 6 * 4 = 700.
    let w = manta_app::tab_wheel::overflow_slot_width(700., 12, 96., 4.).unwrap();
    assert!((w * 7. + 6. * 4. - 700.).abs() < 0.01, "{w}");
    // Everything fits at its natural width: no fixed slots.
    assert_eq!(manta_app::tab_wheel::overflow_slot_width(700., 7, 96., 4.), None);
    // Not measured yet, or no tabs.
    assert_eq!(manta_app::tab_wheel::overflow_slot_width(0., 12, 96., 4.), None);
    assert_eq!(manta_app::tab_wheel::overflow_slot_width(700., 0, 96., 4.), None);
    // Narrower than one minimum slot: one slot takes the whole list.
    assert_eq!(manta_app::tab_wheel::overflow_slot_width(50., 3, 96., 4.), Some(50.));
}
