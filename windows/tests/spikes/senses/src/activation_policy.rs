pub use crate::mac_address::parse_mac;

pub fn scoped_case(run: &str, case: &str, operation: &str) -> bool {
    let Some(id) = run.strip_prefix("run-") else {
        return false;
    };
    id.len() == 32
        && id.bytes().all(|ch| ch.is_ascii_hexdigit())
        && matches!(operation, "uia-invoke" | "posted-click")
        && case == operation
}

pub fn warm_fixture_entry(profile: &str, operation: &str) -> Option<&'static str> {
    match (profile, operation) {
        ("flutter", "uia-invoke" | "posted-click") => Some("backstage_flutter.exe"),
        ("electron", "uia-invoke") => Some("electron.exe"),
        _ => None,
    }
}

pub fn window_discovery_seconds(profile: &str, operation: &str, startup_control: bool) -> u64 {
    if startup_control && profile == "electron" && operation == "uia-invoke" {
        45
    } else {
        12
    }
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
    fn extends_only_the_protected_electron_startup_control() {
        assert_eq!(window_discovery_seconds("electron", "uia-invoke", true), 45);
        assert_eq!(
            window_discovery_seconds("electron", "uia-invoke", false),
            12
        );
        assert_eq!(
            window_discovery_seconds("electron", "posted-click", true),
            12
        );
        assert_eq!(window_discovery_seconds("flutter", "uia-invoke", true), 12);
    }

    #[test]
    fn warm_profiles_only_cover_the_three_observed_cold_startup_failures() {
        assert_eq!(
            warm_fixture_entry("flutter", "uia-invoke"),
            Some("backstage_flutter.exe")
        );
        assert_eq!(
            warm_fixture_entry("flutter", "posted-click"),
            Some("backstage_flutter.exe")
        );
        assert_eq!(
            warm_fixture_entry("electron", "uia-invoke"),
            Some("electron.exe")
        );
        assert_eq!(warm_fixture_entry("electron", "posted-click"), None);
        assert_eq!(warm_fixture_entry("flutter", "uia-select"), None);
        assert_eq!(warm_fixture_entry("win32", "uia-invoke"), None);
    }

    #[test]
    fn permits_only_a_new_run_shape_with_the_matching_input_case() {
        assert!(scoped_case(RUN, "uia-invoke", "uia-invoke"));
        assert!(scoped_case(RUN, "posted-click", "posted-click"));
        assert!(!scoped_case(RUN, "posted-click", "uia-invoke"));
        assert!(!scoped_case(RUN, "wgc", "wgc"));
        assert!(!scoped_case("run-not-a-run", "uia-invoke", "uia-invoke"));
    }

    #[test]
    fn adapter_mac_comparison_matches_the_runner_normalization() {
        let pin = parse_mac("021abC234567");
        assert_eq!(pin, Some([2, 26, 188, 35, 69, 103]));
        assert_eq!(parse_mac("02:1A:BC:23:45:67"), pin);
        assert_eq!(parse_mac("02-1a-bc-23-45-67"), pin);
        assert_ne!(parse_mac("02-1a-bc-23-45-68"), pin);
        for invalid in [
            "",
            "０21abc234567",
            "02-1a-bc-23-45",
            "02 1a bc 23 45 67",
            "GG1abc234567",
        ] {
            assert_eq!(parse_mac(invalid), None);
        }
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
