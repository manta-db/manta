use manta_app::ui::menu::nav::{Entry::*, edge, place, place_submenu, step};

#[test]
fn highlight_skips_separators_labels_disabled() {
    let e = [
        Label,
        Item { disabled: false },
        Separator,
        Item { disabled: true },
        Item { disabled: false },
    ];
    assert_eq!(step(&e, None, 1), Some(1));
    assert_eq!(step(&e, Some(1), 1), Some(4));
    assert_eq!(step(&e, Some(4), 1), Some(1)); // wraps
    assert_eq!(step(&e, Some(1), -1), Some(4)); // wraps back
    assert_eq!(edge(&e, false), Some(1));
    assert_eq!(edge(&e, true), Some(4));
    assert_eq!(step(&[Separator, Label], None, 1), None);
}

#[test]
fn placement_flips_and_clamps() {
    // Fits: opens at the anchor.
    assert_eq!(
        place((100.0, 100.0), (200.0, 150.0), (1000.0, 800.0), 8.0),
        (100.0, 100.0)
    );
    // Near the bottom-right corner: flips up and left of the anchor.
    assert_eq!(
        place((950.0, 780.0), (200.0, 150.0), (1000.0, 800.0), 8.0),
        (750.0, 630.0)
    );
    // Taller than the space above and below: clamps to the margin.
    assert_eq!(
        place((10.0, 400.0), (200.0, 900.0), (1000.0, 800.0), 8.0).1,
        8.0
    );
    // Submenu: right of the parent; flips to the left at the right edge.
    assert_eq!(
        place_submenu(
            (100.0, 50.0, 200.0, 31.0),
            (180.0, 120.0),
            (1000.0, 800.0),
            8.0
        ),
        (300.0, 45.0)
    );
    assert_eq!(
        place_submenu(
            (700.0, 50.0, 200.0, 31.0),
            (180.0, 120.0),
            (1000.0, 800.0),
            8.0
        ),
        (520.0, 45.0)
    );
}
