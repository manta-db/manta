//! Wheel to tab steps, ported from herdr's tab row (`mods/tabs/main.js` `wheel()`): one tab per
//! notch, and smooth touchpad deltas add up so a short swipe is one tab and a long one keeps going.

#[derive(Default)]
pub struct TabWheel {
    acc: f32,
    steps: u32,
    at_ms: u64,
    last_ms: u64,
}

impl TabWheel {
    /// A line-based wheel: one tab per notch. Scrolling up (positive) is the previous tab.
    pub fn lines(&mut self, dy: f32) -> isize {
        if dy > 0. {
            -1
        } else if dy < 0. {
            1
        } else {
            0
        }
    }

    /// A pixel-based wheel: the first tab after 20 px, then one per 60 px, at most one per 100 ms.
    /// A pause over 250 ms or a turn starts a new gesture.
    pub fn pixels(&mut self, dy: f32, now_ms: u64) -> isize {
        if now_ms.saturating_sub(self.at_ms) > 250 || dy * self.acc < 0. {
            self.acc = 0.;
            self.steps = 0;
        }
        self.at_ms = now_ms;
        self.acc += dy;
        let need = if self.steps > 0 { 60. } else { 20. };
        if self.acc.abs() < need || now_ms.saturating_sub(self.last_ms) < 100 {
            return 0;
        }
        self.acc -= self.acc.signum() * need;
        self.steps += 1;
        self.last_ms = now_ms;
        if dy > 0. { -1 } else { 1 }
    }
}

/// Width of each tab slot while the tab row overflows: as many `min`-wide slots as fit in
/// `list`, widened evenly to fill it exactly, so the row never shows a cut tab or a gap.
/// `None` when every tab fits (or nothing is measured yet): tabs keep their natural width.
pub fn overflow_slot_width(list: f32, count: usize, min: f32, gap: f32) -> Option<f32> {
    if list <= 0. || count == 0 {
        return None;
    }
    let fit = (((list + gap) / (min + gap)).floor() as usize).max(1);
    (count > fit).then(|| (list - gap * (fit - 1) as f32) / fit as f32)
}
