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
