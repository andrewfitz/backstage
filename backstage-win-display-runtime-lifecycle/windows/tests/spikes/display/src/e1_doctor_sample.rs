use anyhow::{Context, Result, ensure};
use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Sample {
    pub generation: u64,
    pub completed: u64,
    pub interval_ms: u64,
}

pub(crate) fn advancing(frames: &Value, slot: u8, previous: Option<Sample>) -> Result<Sample> {
    let observations = frames["slots"]
        .as_array()
        .context("Doctor did not report available frame state")?;
    let interval_ms = frames["intervalMillis"]
        .as_u64()
        .context("Missing doctor sample interval")?;
    ensure!(
        frames["state"] == "available"
            && interval_ms >= 90
            && observations.len() == 8
            && observations
                .iter()
                .enumerate()
                .all(|(index, item)| item["slot"] == index + 1),
        "Malformed doctor frame sample"
    );
    let sample = observations
        .get(usize::from(slot.saturating_sub(1)))
        .filter(|_| slot != 0)
        .context("Doctor did not report the leased slot")?;
    let generation_id = sample["generation"]
        .as_str()
        .context("Missing doctor frame generation")?;
    let generation: u64 = generation_id
        .parse()
        .context("Invalid doctor frame generation")?;
    let completed = sample["completedFrames"]
        .as_u64()
        .context("Missing doctor frame count")?;
    ensure!(
        generation != 0 && generation.to_string() == generation_id,
        "Doctor reported a zero or noncanonical generation for slot {slot}: {generation_id:?}"
    );
    ensure!(
        completed != 0,
        "Doctor reported zero completed frames for slot {slot}"
    );
    ensure!(
        sample["state"] == "flowing",
        "Doctor reported {} instead of flowing for slot {slot}, generation {generation}, count {completed}",
        sample["state"],
    );
    if let Some(previous) = previous {
        ensure!(
            generation == previous.generation,
            "Doctor generation changed for slot {slot} from {} to {generation}",
            previous.generation
        );
        ensure!(
            completed > previous.completed,
            "Doctor frame count did not advance for slot {slot}: {} then {completed}",
            previous.completed
        );
    }
    Ok(Sample {
        generation,
        completed,
        interval_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn diagnostics(generation: &str, completed: u64, activity: &str) -> Value {
        let mut slots = vec![
            json!({"slot":1,"generation":generation,"completedFrames":completed,"state":activity}),
        ];
        slots.extend((2..=8).map(
            |slot| json!({"slot":slot,"generation":"0","completedFrames":0,"state":"unobserved"}),
        ));
        json!({"state":"available","intervalMillis":100,"slots":slots})
    }

    #[test]
    fn requires_flowing_exact_slot_and_same_advancing_opaque_generation() {
        let generation = "18446744073709551615";
        let first = advancing(&diagnostics(generation, 10, "flowing"), 1, None).unwrap();
        assert_eq!(first.generation, u64::MAX);
        assert!(advancing(&diagnostics(generation, 11, "flowing"), 1, Some(first)).is_ok());
        assert!(advancing(&diagnostics(generation, 10, "flowing"), 1, Some(first)).is_err());
        assert!(advancing(&diagnostics(generation, 9, "flowing"), 1, Some(first)).is_err());
        assert!(advancing(&diagnostics("2", 11, "flowing"), 1, Some(first)).is_err());
        assert!(advancing(&diagnostics("0", 11, "flowing"), 1, None).is_err());
        assert!(advancing(&diagnostics("01", 11, "flowing"), 1, None).is_err());
        assert!(advancing(&diagnostics(generation, 11, "stale"), 1, Some(first)).is_err());
        assert!(advancing(&diagnostics(generation, 11, "idle"), 1, Some(first)).is_err());
        assert!(advancing(&diagnostics(generation, 11, "flowing"), 2, Some(first)).is_err());
        let mut malformed = diagnostics(generation, 11, "flowing");
        malformed["slots"][7]["slot"] = json!(1);
        assert!(advancing(&malformed, 1, Some(first)).is_err());
    }
}
