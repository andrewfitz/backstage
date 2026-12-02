use anyhow::{Result, ensure};
use serde_json::Value;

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
