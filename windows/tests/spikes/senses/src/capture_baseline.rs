use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sample {
    pub window: usize,
    pub bounds: [i32; 4],
    pub center_hit: usize,
}

pub fn same_fixture_after_gate(
    ready: Option<Sample>,
    current: Option<Sample>,
    ready_hit_in_fixture: bool,
    current_hit_in_fixture: bool,
) -> bool {
    ready_hit_in_fixture
        && current_hit_in_fixture
        && matches!((ready, current), (Some(ready), Some(current))
        if ready.window == current.window && ready.bounds == current.bounds)
}

#[derive(Default)]
pub struct Stability(Option<(Sample, Duration, usize)>);

impl Stability {
    pub fn observe(&mut self, now: Duration, positive: Option<Sample>) -> bool {
        let Some(sample) = positive else {
            self.0 = None;
            return false;
        };
        let (since, count) = match self.0 {
            Some((previous, since, count)) if previous == sample => (since, count + 1),
            _ => (now, 1),
        };
        self.0 = Some((sample, since, count));
        count >= 3 && now.saturating_sub(since) >= Duration::from_millis(150)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: Sample = Sample {
        window: 1,
        bounds: [0, 0, 100, 100],
        center_hit: 2,
    };

    #[test]
    fn requires_repeated_positive_samples_over_time() {
        let mut stable = Stability::default();
        assert!(!stable.observe(Duration::from_millis(0), Some(FIXTURE)));
        assert!(!stable.observe(Duration::from_millis(75), Some(FIXTURE)));
        assert!(!stable.observe(Duration::from_millis(149), Some(FIXTURE)));
        assert!(stable.observe(Duration::from_millis(150), Some(FIXTURE)));

        let mut stable = Stability::default();
        assert!(!stable.observe(Duration::from_millis(0), Some(FIXTURE)));
        assert!(!stable.observe(Duration::from_millis(200), Some(FIXTURE)));
        assert!(stable.observe(Duration::from_millis(215), Some(FIXTURE)));
    }

    #[test]
    fn loss_of_hit_geometry_or_handle_restarts_stability() {
        for changed in [
            None,
            Some(Sample {
                window: 3,
                ..FIXTURE
            }),
            Some(Sample {
                bounds: [0, 0, 101, 100],
                ..FIXTURE
            }),
            Some(Sample {
                center_hit: 3,
                ..FIXTURE
            }),
        ] {
            let mut stable = Stability::default();
            assert!(!stable.observe(Duration::from_millis(0), Some(FIXTURE)));
            assert!(!stable.observe(Duration::from_millis(120), Some(FIXTURE)));
            assert!(!stable.observe(Duration::from_millis(140), changed));
            assert!(!stable.observe(Duration::from_millis(160), Some(FIXTURE)));
            assert!(!stable.observe(Duration::from_millis(235), Some(FIXTURE)));
            assert!(stable.observe(Duration::from_millis(310), Some(FIXTURE)));
        }
    }

    #[test]
    fn a_proven_child_hit_can_change_at_the_framework_gate() {
        let paint_ready = Sample {
            center_hit: 3,
            ..FIXTURE
        };
        assert!(same_fixture_after_gate(
            Some(FIXTURE),
            Some(paint_ready),
            true,
            true
        ));
        assert!(!same_fixture_after_gate(
            Some(FIXTURE),
            Some(paint_ready),
            true,
            false
        ));
        assert!(!same_fixture_after_gate(
            Some(FIXTURE),
            Some(paint_ready),
            false,
            true
        ));
        assert!(!same_fixture_after_gate(Some(FIXTURE), None, true, false));
        assert!(!same_fixture_after_gate(
            None,
            Some(paint_ready),
            false,
            true
        ));
        assert!(!same_fixture_after_gate(
            Some(FIXTURE),
            Some(Sample {
                window: 3,
                ..paint_ready
            }),
            true,
            true,
        ));
        assert!(!same_fixture_after_gate(
            Some(FIXTURE),
            Some(Sample {
                bounds: [1, 0, 101, 100],
                ..paint_ready
            }),
            true,
            true,
        ));
    }
}
