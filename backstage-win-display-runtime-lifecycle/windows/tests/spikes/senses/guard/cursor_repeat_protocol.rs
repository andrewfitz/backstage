pub(crate) const ORIGIN: (i32, i32) = (0, 32);
pub(crate) const MAX_BASELINE_DELTA: i32 = 16;

pub(crate) fn bounded_crossing((x, y): (i32, i32)) -> bool {
    y == ORIGIN.1 && (ORIGIN.0 - MAX_BASELINE_DELTA..ORIGIN.0).contains(&x)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Baseline(u32),
    Smoke(u32),
    Guarded,
}

impl Mode {
    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "cursor-repeat-baseline-1" => Some(Self::Baseline(1)),
            "cursor-repeat-baseline-2" => Some(Self::Baseline(2)),
            "cursor-repeat-baseline-3" => Some(Self::Baseline(3)),
            "cursor-repeat-guarded-smoke-2" => Some(Self::Smoke(2)),
            "cursor-repeat-guarded-smoke-3" => Some(Self::Smoke(3)),
            "cursor-repeat-guarded" => Some(Self::Guarded),
            _ => None,
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Baseline(_) => "baseline",
            Self::Smoke(_) => "guarded-smoke",
            Self::Guarded => "guarded",
        }
    }

    pub(crate) fn count(self) -> u32 {
        match self {
            Self::Baseline(count) | Self::Smoke(count) => count,
            Self::Guarded => 10_000,
        }
    }

    pub(crate) fn guarded(self) -> bool {
        !matches!(self, Self::Baseline(_))
    }

    pub(crate) fn budget_secs(self) -> u64 {
        if self == Self::Guarded { 1650 } else { 90 }
    }

    pub(crate) fn position_matches(self, point: (i32, i32)) -> bool {
        if self.guarded() {
            point == ORIGIN
        } else {
            bounded_crossing(point)
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn budgets_and_coordinates_are_closed_sets() {
        for name in [
            "cursor-repeat-baseline",
            "cursor-repeat-baseline-0",
            "cursor-repeat-baseline-10000",
            "cursor-repeat-guarded-2",
            "cursor-repeat-guarded-smoke-02",
        ] {
            assert_eq!(Mode::parse(name), None);
        }
        let baseline = Mode::parse("cursor-repeat-baseline-1").unwrap();
        assert_eq!(baseline.label(), "baseline");
        assert_eq!(baseline.count(), 1);
        assert_eq!(baseline.budget_secs(), 90);
        assert!(baseline.position_matches((-16, 32)));
        assert!(baseline.position_matches((-1, 32)));
        for point in [(-17, 32), (0, 32), (-1, 31), (-1, 33)] {
            assert!(!baseline.position_matches(point));
        }
        let smoke = Mode::parse("cursor-repeat-guarded-smoke-3").unwrap();
        assert_eq!(smoke.label(), "guarded-smoke");
        assert_eq!(smoke.count(), 3);
        assert_eq!(
            Mode::parse("cursor-repeat-guarded").unwrap().count(),
            10_000
        );
        assert_eq!(Mode::Guarded.budget_secs(), 1650);
        assert!(smoke.position_matches(ORIGIN));
        assert!(!smoke.position_matches((-1, 32)));
    }
}
