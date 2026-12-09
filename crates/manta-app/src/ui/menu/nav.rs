//! GPUI-free menu logic: which entry the keyboard highlight moves to, and where a menu or
//! submenu opens so it stays inside the window.

/// The container padding around a menu's items (px at 100%).
pub const MENU_PADDING: f32 = 5.0;

/// What the highlight sees of a menu entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entry {
    Item { disabled: bool },
    Label,
    Separator,
}

impl Entry {
    fn selectable(self) -> bool {
        self == Entry::Item { disabled: false }
    }
}

/// x, y, width, height.
pub type Bounds4 = (f32, f32, f32, f32);

/// The next selectable entry from `from` in direction `dir` (`1` down, `-1` up), wrapping
/// around. With nothing highlighted, down starts at the first entry and up at the last.
pub fn step(entries: &[Entry], from: Option<usize>, dir: i32) -> Option<usize> {
    let Some(from) = from else {
        return edge(entries, dir < 0);
    };
    let n = entries.len() as i64;
    (1..=n)
        .map(|k| (from as i64 + k * i64::from(dir.signum())).rem_euclid(n) as usize)
        .find(|&ix| entries[ix].selectable())
}

/// The first selectable entry, or the last with `last`.
pub fn edge(entries: &[Entry], last: bool) -> Option<usize> {
    let mut selectable = (0..entries.len()).filter(|&ix| entries[ix].selectable());
    if last {
        selectable.next_back()
    } else {
        selectable.next()
    }
}

/// Where a menu of size `menu` opens at `anchor`: at the anchor when it fits, flipped to the
/// other side of the anchor when it does not, and clamped `margin` inside the window when
/// neither side fits.
pub fn place(anchor: (f32, f32), menu: (f32, f32), window: (f32, f32), margin: f32) -> (f32, f32) {
    (
        axis(anchor.0, anchor.0 - menu.0, menu.0, window.0, margin),
        axis(anchor.1, anchor.1 - menu.1, menu.1, window.1, margin),
    )
}

/// Where a submenu of size `sub` opens beside the `parent` bounds: to the right, its first
/// item level with the parent item; to the left when the right has no room; bottom-aligned
/// with the parent item when it would run past the window's bottom.
pub fn place_submenu(
    parent: Bounds4,
    sub: (f32, f32),
    window: (f32, f32),
    margin: f32,
) -> (f32, f32) {
    let (x, y, w, h) = parent;
    (
        axis(x + w, x - sub.0, sub.0, window.0, margin),
        axis(
            y - MENU_PADDING,
            y + h + MENU_PADDING - sub.1,
            sub.1,
            window.1,
            margin,
        ),
    )
}

/// One axis of the placement: `start` if `size` fits before `limit - margin`, else `flipped`
/// if it stays past `margin`, else as far in as the window allows.
fn axis(start: f32, flipped: f32, size: f32, limit: f32, margin: f32) -> f32 {
    if start + size <= limit - margin {
        start
    } else if flipped >= margin {
        flipped
    } else {
        (limit - margin - size).max(margin)
    }
}
