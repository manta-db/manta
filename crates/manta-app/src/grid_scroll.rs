//! Pure scroll math for the data grid: wheel-notch detection, row-snapped glide targets,
//! the ease-out glide curve and an axis lock. Offsets follow GPUI: `0` at top, more negative
//! going down; positive `lines` = wheel up.

pub const WHEEL_GLIDE_MS: f32 = 110.0;
pub const NOTCH_TOLERANCE: f32 = 0.1;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum WheelInput {
    Notch(i32),
    Direct(f32),
}

pub fn classify_lines(lines: f32, row_height: f32) -> WheelInput {
    let rounded = lines.round();
    if (lines - rounded).abs() <= NOTCH_TOLERANCE && rounded.abs() >= 1.0 {
        WheelInput::Notch(rounded as i32)
    } else {
        WheelInput::Direct(lines * row_height)
    }
}

/// `max_offset` is the positive scroll range; the result is clamped to `[-max_offset, 0]`.
pub fn notch_target(
    pending: Option<f32>,
    current: f32,
    lines: i32,
    row_height: f32,
    max_offset: f32,
) -> f32 {
    let base = pending.unwrap_or_else(|| (current / row_height).round() * row_height);
    (base + lines as f32 * row_height).clamp(-max_offset.max(0.0), 0.0)
}

pub fn glide_offset(from: f32, target: f32, elapsed_ms: f32) -> (f32, bool) {
    let t = (elapsed_ms / WHEEL_GLIDE_MS).max(0.0).min(1.0);
    if t >= 1.0 {
        return (target, true);
    }
    let e = 1.0 - (1.0 - t).powi(3);
    (from + (target - from) * e, false)
}

pub const AXIS_LOCK_MS: f32 = 150.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Axis {
    Vertical,
    Horizontal,
}

/// Vertical when |dy| >= |dx| and not both zero; None when both are zero.
pub fn event_axis(dx: f32, dy: f32) -> Option<Axis> {
    if dx == 0.0 && dy == 0.0 {
        None
    } else if dy.abs() >= dx.abs() {
        Some(Axis::Vertical)
    } else {
        Some(Axis::Horizontal)
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct AxisLock {
    axis: Option<Axis>,
    last_ms: f32,
}

impl AxisLock {
    /// Whether an event on `axis` at `now_ms` may move the grid. Every call (accepted or not)
    /// refreshes the gesture clock; a gap of >= AXIS_LOCK_MS starts a new gesture locked to `axis`.
    pub fn accept(&mut self, axis: Axis, now_ms: f32) -> bool {
        let accepted = match self.axis {
            Some(locked) if now_ms - self.last_ms < AXIS_LOCK_MS => axis == locked,
            _ => {
                self.axis = Some(axis);
                true
            }
        };
        self.last_ms = now_ms;
        accepted
    }
}
