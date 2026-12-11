use anyhow::{Result, ensure};
use serde_json::Value;
use std::path::Path;

pub fn approved_case_shape(go: &Path, refresh: bool) -> bool {
    let case = if refresh {
        "wgc-refresh"
    } else {
        "wgc-uncovered"
    };
    case_shape(go, case)
}

pub fn approved_covered_case(go: &Path, source: &str) -> bool {
    match source {
        "wgc" => case_shape(go, "wgc-covered"),
        "printwindow" => case_shape(go, "printwindow-covered"),
        _ => false,
    }
}

pub fn approved_framework_case(go: &Path, profile: &str, source: &str) -> bool {
    matches!(profile, "electron" | "wpf")
        && matches!(source, "wgc" | "printwindow")
        && case_shape(go, &format!("{profile}-{source}-witnessed"))
}

pub fn toolkit_wgc_executable(profile: &str) -> Option<&'static str> {
    match profile {
        "qt-widgets" => Some("backstage_qt_widgets.exe"),
        "qt-quick" => Some("backstage_qt_quick.exe"),
        "flutter" => Some("backstage_flutter.exe"),
        _ => None,
    }
}

pub fn approved_toolkit_wgc_case(go: &Path, profile: &str, source: &str) -> bool {
    toolkit_wgc_executable(profile).is_some()
        && source == "wgc"
        && case_shape(go, &format!("{profile}-wgc-witnessed"))
}

fn case_shape(go: &Path, case: &str) -> bool {
    go.file_name().is_some_and(|name| name == "go")
        && go
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == case)
        && go
            .parent()
            .and_then(Path::parent)
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .and_then(|name| name.strip_prefix("run-"))
            .is_some_and(|id| id.len() == 32 && id.bytes().all(|ch| ch.is_ascii_hexdigit()))
}

#[derive(Default)]
pub struct Transcript {
    pub stages: Vec<Value>,
    pub sample: Option<Value>,
}

impl Transcript {
    pub fn read(bytes: &[u8], interrupted: bool) -> Result<Self> {
        let mut transcript = Self::default();
        for line in bytes.split_inclusive(|byte| *byte == b'\n') {
            if interrupted && !line.ends_with(b"\n") {
                break;
            }
            let row: Value = serde_json::from_slice(line)?;
            ensure!(
                transcript.sample.is_none(),
                "trace continued after final sample"
            );
            match row["event"].as_str() {
                Some("capture-stage") if row["stage"].is_string() => transcript.stages.push(row),
                Some("sample") => transcript.sample = Some(row),
                _ => anyhow::bail!("unexpected capture worker record"),
            }
        }
        Ok(transcript)
    }

    pub fn last_stage(&self) -> Option<&str> {
        self.stages.last()?.get("stage")?.as_str()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_scope_uses_the_matching_owned_case_and_gate() {
        let run = Path::new("results").join("run-0123456789abcdef0123456789abcdef");
        let plain = run.join("wgc-uncovered").join("go");
        let refresh = run.join("wgc-refresh").join("go");
        assert!(approved_case_shape(&plain, false));
        assert!(approved_case_shape(&refresh, true));
        assert!(!approved_case_shape(&plain, true));
        assert!(!approved_case_shape(&refresh, false));
        assert!(!approved_case_shape(&plain.with_file_name("done"), false));
        assert!(!approved_case_shape(
            &run.join("uia-invoke").join("go"),
            false
        ));
        assert!(!approved_case_shape(
            Path::new("results/run-short/wgc-uncovered/go"),
            false
        ));
    }

    #[test]
    fn covered_trace_scope_requires_the_matching_static_mechanism() {
        let run = Path::new("results").join("run-0123456789abcdef0123456789abcdef");
        let wgc = run.join("wgc-covered").join("go");
        let print = run.join("printwindow-covered").join("go");
        assert!(approved_covered_case(&wgc, "wgc"));
        assert!(approved_covered_case(&print, "printwindow"));
        assert!(!approved_covered_case(&wgc, "printwindow"));
        assert!(!approved_covered_case(&print, "wgc"));
        assert!(!approved_covered_case(&wgc.with_file_name("done"), "wgc"));
        assert!(!approved_case_shape(&wgc, false));
    }

    #[test]
    fn framework_trace_scope_requires_the_exact_witnessed_case() {
        let run = Path::new("results").join("run-0123456789abcdef0123456789abcdef");
        let electron = run.join("electron-printwindow-witnessed").join("go");
        let wpf = run.join("wpf-wgc-witnessed").join("go");
        assert!(approved_framework_case(
            &electron,
            "electron",
            "printwindow"
        ));
        assert!(approved_framework_case(&wpf, "wpf", "wgc"));
        assert!(!approved_framework_case(&electron, "wpf", "printwindow"));
        assert!(!approved_framework_case(&electron, "electron", "wgc"));
        assert!(!approved_framework_case(&wpf, "qt-quick", "wgc"));
        assert!(!approved_framework_case(
            &wpf.with_file_name("done"),
            "wpf",
            "wgc"
        ));
    }

    #[test]
    fn toolkit_wgc_cases_are_exact_and_separate_from_other_framework_traces() {
        let run = Path::new("results").join("run-0123456789abcdef0123456789abcdef");
        for (profile, executable) in [
            ("qt-widgets", "backstage_qt_widgets.exe"),
            ("qt-quick", "backstage_qt_quick.exe"),
            ("flutter", "backstage_flutter.exe"),
        ] {
            let gate = run.join(format!("{profile}-wgc-witnessed")).join("go");
            assert_eq!(toolkit_wgc_executable(profile), Some(executable));
            assert!(approved_toolkit_wgc_case(&gate, profile, "wgc"));
            assert!(!approved_toolkit_wgc_case(&gate, profile, "printwindow"));
            assert!(!approved_toolkit_wgc_case(&gate, "electron", "wgc"));
            assert!(!approved_toolkit_wgc_case(&gate, "wpf", "wgc"));
            assert!(!approved_toolkit_wgc_case(
                &gate.with_file_name("done"),
                profile,
                "wgc"
            ));
            assert!(!approved_framework_case(&gate, profile, "wgc"));
        }
        let qt_quick_gate = run.join("qt-quick-wgc-witnessed").join("go");
        assert!(!approved_toolkit_wgc_case(
            &qt_quick_gate,
            "qt-widgets",
            "wgc"
        ));
        assert!(!approved_toolkit_wgc_case(&qt_quick_gate, "flutter", "wgc"));
    }

    #[test]
    fn preserves_the_last_complete_stage_on_worker_timeout() {
        let transcript = Transcript::read(
            b"{\"event\":\"capture-stage\",\"stage\":\"item-created\"}\n{\"event\":\"capture-stage\",\"stage\":\"capture-start\"}\n{\"even",
            true,
        )
        .unwrap();
        assert_eq!(transcript.last_stage(), Some("capture-start"));
        assert!(transcript.sample.is_none());
    }

    #[test]
    fn keeps_final_sample_and_rejects_records_after_it() {
        let bytes = b"{\"event\":\"sample\",\"outcome\":\"captured\"}\n";
        let transcript = Transcript::read(bytes, false).unwrap();
        assert_eq!(transcript.sample.unwrap()["outcome"], "captured");
        assert!(Transcript::read(&bytes.repeat(2), false).is_err());
        assert!(Transcript::read(b"{\"event\":", false).is_err());
    }
}
