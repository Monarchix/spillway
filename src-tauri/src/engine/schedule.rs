//! Scheduled transfer windows: "only run between these hours".
//!
//! The decision is pure so it can be tested without waiting for 3 a.m. Reading
//! the clock happens in exactly one place, at the bottom.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Window {
    pub enabled: bool,
    /// Local hour, 0–23, when transfers may begin.
    pub start_hour: u32,
    /// Local hour, 0–23, at which running transfers pause. Exclusive: 1→7 runs
    /// through 06:59 and stops at 07:00.
    pub end_hour: u32,
}

impl Default for Window {
    fn default() -> Self {
        Self {
            enabled: false,
            start_hour: 1,
            end_hour: 7,
        }
    }
}

impl Window {
    /// Whether transfers are allowed at `hour`.
    ///
    /// A window that wraps midnight (22→6) is the normal case for "overnight",
    /// so it is handled directly rather than being rejected as invalid input.
    pub fn allows(&self, hour: u32) -> bool {
        if !self.enabled {
            return true;
        }
        let (start, end) = (self.start_hour % 24, self.end_hour % 24);
        // Equal bounds would otherwise mean "never", which is never what someone
        // meant to configure — read it as the whole day.
        if start == end {
            return true;
        }
        if start < end {
            (start..end).contains(&hour)
        } else {
            hour >= start || hour < end
        }
    }

    /// Clamp user input to real hours rather than rejecting it. A slider should
    /// not be able to produce a window the engine cannot evaluate.
    pub fn sanitized(self) -> Self {
        Self {
            enabled: self.enabled,
            start_hour: self.start_hour.min(23),
            end_hour: self.end_hour.min(23),
        }
    }

    pub fn allows_now(&self) -> bool {
        self.allows(local_hour())
    }
}

/// The current local hour. The one place a wall clock is read.
pub fn local_hour() -> u32 {
    use chrono::Timelike;
    chrono::Local::now().hour()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn window(start: u32, end: u32) -> Window {
        Window {
            enabled: true,
            start_hour: start,
            end_hour: end,
        }
    }

    #[test]
    fn a_disabled_window_allows_every_hour() {
        let w = Window::default();
        assert!(!w.enabled);
        assert!((0..24).all(|h| w.allows(h)));
    }

    #[test]
    fn a_daytime_window_is_a_plain_range() {
        let w = window(9, 17);
        assert!(!w.allows(8));
        assert!(w.allows(9));
        assert!(w.allows(16));
        assert!(!w.allows(17), "the end hour is exclusive");
    }

    #[test]
    fn an_overnight_window_wraps_past_midnight() {
        // The case this feature exists for: start after the household is asleep,
        // stop before anyone needs the line back.
        let w = window(22, 6);
        assert!(w.allows(22));
        assert!(w.allows(23));
        assert!(w.allows(0));
        assert!(w.allows(5));
        assert!(!w.allows(6));
        assert!(!w.allows(12));
    }

    #[test]
    fn equal_bounds_read_as_all_day_rather_than_never() {
        assert!((0..24).all(|h| window(3, 3).allows(h)));
    }

    #[test]
    fn out_of_range_hours_are_clamped_not_rejected() {
        let w = Window {
            enabled: true,
            start_hour: 99,
            end_hour: 40,
        }
        .sanitized();
        assert_eq!((w.start_hour, w.end_hour), (23, 23));
    }

    #[test]
    fn local_hour_is_a_real_hour() {
        assert!(local_hour() < 24);
    }
}
