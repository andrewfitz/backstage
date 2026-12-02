use std::time::Duration;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    pub fn overlaps(self, other: Self) -> bool {
        let (left, top, right, bottom) = self.edges();
        let (other_left, other_top, other_right, other_bottom) = other.edges();
        self.width != 0
            && self.height != 0
            && other.width != 0
            && other.height != 0
            && left < other_right
            && other_left < right
            && top < other_bottom
            && other_top < bottom
    }

    fn edges(self) -> (i64, i64, i64, i64) {
        let (x, y) = (i64::from(self.x), i64::from(self.y));
        (x, y, x + i64::from(self.width), y + i64::from(self.height))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayoutPath {
    /// Stable adapter and connector identity, supplied by the display backend.
    pub id: String,
    pub bounds: Rect,
    pub is_backstage: bool,
    pub active: bool,
    pub mirrored: bool,
    pub primary: bool,
}

/// A hidden display shares exactly `shared_edge` pixels with a real display.
/// The caller supplies the smallest overlap accepted by the Windows driver.
pub fn hidden_bounds(real: Rect, width: u32, height: u32, shared_edge: u32) -> Option<Rect> {
    candidates(real, width, height, shared_edge)
        .into_iter()
        .next()
}

/// Find a position without changing or covering any active monitor path.
pub fn place_hidden(
    paths: &[LayoutPath],
    hidden_id: &str,
    width: u32,
    height: u32,
    shared_edge: u32,
) -> Option<Rect> {
    let active = paths
        .iter()
        .filter(|path| path.active && path.id != hidden_id);
    let eligible = active
        .clone()
        .filter(|path| !path.is_backstage && !path.mirrored);
    eligible
        .clone()
        .filter(|path| path.primary)
        .chain(eligible.filter(|path| !path.primary))
        .flat_map(|path| candidates(path.bounds, width, height, shared_edge))
        .find(|candidate| !active.clone().any(|path| candidate.overlaps(path.bounds)))
}

fn candidates(real: Rect, width: u32, height: u32, shared_edge: u32) -> Vec<Rect> {
    if shared_edge == 0 || real.width == 0 || real.height == 0 || width == 0 || height == 0 {
        return Vec::new();
    }
    let (left, top, right, bottom) = real.edges();
    let (w, h, edge) = (i64::from(width), i64::from(height), i64::from(shared_edge));
    let mut positions = Vec::new();
    if shared_edge <= real.height.min(height) {
        for y in [bottom - edge, top - h + edge] {
            positions.push((right, y));
            positions.push((left - w, y));
        }
    }
    if shared_edge <= real.width.min(width) {
        for x in [right - edge, left - w + edge] {
            positions.push((x, bottom));
            positions.push((x, top - h));
        }
    }
    positions
        .into_iter()
        .filter_map(|(x, y)| {
            Some(Rect {
                x: x.try_into().ok()?,
                y: y.try_into().ok()?,
                width,
                height,
            })
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayHealth {
    pub on_console: bool,
    pub real_display_on: bool,
    pub adapter_ready: bool,
    /// Windows has made a Backstage path primary or cloned it to another output.
    pub conflicting_layout: bool,
}

impl DisplayHealth {
    pub fn allows_pixels(self) -> bool {
        self.on_console && self.real_display_on && self.adapter_ready && !self.conflicting_layout
    }

    pub fn from_layout(
        paths: &[LayoutPath],
        on_console: bool,
        real_display_on: bool,
        adapter_ready: bool,
    ) -> Self {
        let active_real = paths.iter().any(|path| path.active && !path.is_backstage);
        let backstage_conflict = paths.iter().any(|path| {
            path.active && path.is_backstage && (path.mirrored || path.primary || !active_real)
        });
        Self {
            on_console,
            real_display_on: real_display_on && active_real,
            adapter_ready,
            conflicting_layout: backstage_conflict,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayTransition {
    None,
    Suspend,
    Resume,
}

pub const DISPLAY_RESUME_DELAY: Duration = Duration::from_secs(3);

#[derive(Debug, Default)]
pub struct Suspension {
    suspended: bool,
    healthy_since: Option<Duration>,
}

impl Suspension {
    pub fn pixels_available(&self) -> bool {
        !self.suspended
    }

    /// The clock is monotonic. Hide windows before unplugging on Suspend.
    /// On Resume, re-plug and re-show without activating, while serializing pixel
    /// commands with the transition. Call `resume_failed` if re-plugging fails.
    pub fn observe(&mut self, now: Duration, health: DisplayHealth) -> DisplayTransition {
        if !health.allows_pixels() {
            self.healthy_since = None;
            if !self.suspended {
                self.suspended = true;
                return DisplayTransition::Suspend;
            }
        } else if self.suspended {
            let since = *self.healthy_since.get_or_insert(now);
            if now.saturating_sub(since) >= DISPLAY_RESUME_DELAY {
                self.suspended = false;
                self.healthy_since = None;
                return DisplayTransition::Resume;
            }
        }
        DisplayTransition::None
    }

    pub fn resume_failed(&mut self) {
        self.suspended = true;
        self.healthy_since = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_waits_for_three_continuous_healthy_seconds() {
        let mut suspension = Suspension::default();
        let healthy = DisplayHealth {
            on_console: true,
            real_display_on: true,
            adapter_ready: true,
            conflicting_layout: false,
        };
        let conflicting = DisplayHealth {
            conflicting_layout: true,
            ..healthy
        };
        let lost = DisplayHealth {
            on_console: false,
            ..healthy
        };
        let at = Duration::from_millis;
        assert_eq!(
            suspension.observe(at(0), conflicting),
            DisplayTransition::Suspend
        );
        assert!(!suspension.pixels_available());
        assert_eq!(
            suspension.observe(at(500), healthy),
            DisplayTransition::None
        );
        assert_eq!(suspension.observe(at(3400), lost), DisplayTransition::None);
        assert_eq!(
            suspension.observe(at(3500), healthy),
            DisplayTransition::None
        );
        assert_eq!(
            suspension.observe(at(6499), healthy),
            DisplayTransition::None
        );
        assert_eq!(
            suspension.observe(at(6500), healthy),
            DisplayTransition::Resume
        );
        assert!(suspension.pixels_available());
    }

    #[test]
    fn placement_uses_an_unoccupied_edge() {
        let main = LayoutPath {
            id: "main".into(),
            bounds: Rect {
                x: 0,
                y: 0,
                width: 100,
                height: 100,
            },
            is_backstage: false,
            active: true,
            mirrored: false,
            primary: true,
        };
        let side = LayoutPath {
            id: "side".into(),
            bounds: Rect {
                x: 100,
                y: -100,
                width: 100,
                height: 300,
            },
            primary: false,
            ..main.clone()
        };
        let bounds = place_hidden(&[main.clone(), side.clone()], "backstage", 40, 40, 2).unwrap();
        assert_eq!(
            bounds,
            Rect {
                x: -40,
                y: 98,
                width: 40,
                height: 40
            }
        );
        assert!(!bounds.overlaps(main.bounds));
        assert!(!bounds.overlaps(side.bounds));
    }
}
