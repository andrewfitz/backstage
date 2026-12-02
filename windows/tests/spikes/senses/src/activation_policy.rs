pub fn scoped_case(run: &str, case: &str, operation: &str) -> bool {
    let Some(id) = run.strip_prefix("run-") else {
        return false;
    };
    id.len() == 32
        && id.bytes().all(|ch| ch.is_ascii_hexdigit())
        && matches!(operation, "uia-invoke" | "posted-click")
        && case == operation
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Receipt {
    #[default]
    Waiting,
    Down,
    Complete,
    Invalid,
}

impl Receipt {
    pub fn observe(&mut self, down: bool, at_point: bool) {
        *self = match (*self, down, at_point) {
            (Self::Waiting, true, true) => Self::Down,
            (Self::Down, false, true) => Self::Complete,
            _ => Self::Invalid,
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUN: &str = "run-0123456789abcdef0123456789abcdef";

    #[test]
    fn permits_only_a_new_run_shape_with_the_matching_input_case() {
        assert!(scoped_case(RUN, "uia-invoke", "uia-invoke"));
        assert!(scoped_case(RUN, "posted-click", "posted-click"));
        assert!(!scoped_case(RUN, "posted-click", "uia-invoke"));
        assert!(!scoped_case(RUN, "wgc", "wgc"));
        assert!(!scoped_case("run-not-a-run", "uia-invoke", "uia-invoke"));
    }

    #[test]
    fn requires_one_ordered_pair_on_the_validated_point() {
        let mut pair = Receipt::default();
        pair.observe(true, true);
        assert_eq!(pair, Receipt::Down);
        pair.observe(false, true);
        assert_eq!(pair, Receipt::Complete);
        pair.observe(true, true);
        assert_eq!(pair, Receipt::Invalid);

        for (down, at_point) in [(false, true), (true, false)] {
            let mut bad = Receipt::default();
            bad.observe(down, at_point);
            bad.observe(true, true);
            bad.observe(false, true);
            assert_eq!(bad, Receipt::Invalid);
        }
    }
}
