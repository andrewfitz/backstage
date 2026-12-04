use serde::Deserialize;
use serde_json::json;
use std::{fs, path::Path};

use crate::{Result, coverage::TICKS_PER_SECOND, emit};

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum RenderEvent {
    #[serde(rename = "render_submit")]
    Submit {
        trial: u32,
        first_frame: u32,
        frames: u32,
        sample_rate: u32,
        peak: f64,
        qpc_before: i64,
        qpc_after: i64,
    },
    #[serde(rename = "render_start")]
    Start {
        trial: u32,
        qpc_before: i64,
        qpc_after: i64,
    },
    #[serde(rename = "render_clock")]
    Clock {
        trial: u32,
        #[serde(flatten)]
        reading: ClockReading,
    },
    #[serde(rename = "render_done")]
    Done {
        trial: u32,
        completed: bool,
        first_nonzero_frame: u32,
    },
}

impl RenderEvent {
    fn trial(&self) -> u32 {
        match self {
            Self::Submit { trial, .. }
            | Self::Start { trial, .. }
            | Self::Clock { trial, .. }
            | Self::Done { trial, .. } => *trial,
        }
    }
}

#[derive(Deserialize)]
struct ClockReading {
    position: u64,
    clock_frequency: u64,
    audio_qpc_100ns: u64,
    qpc_before: i64,
    qpc_after: i64,
    hresult: i32,
}

#[derive(Default)]
struct ClockInterval {
    zero: Option<u64>,
    progressed: Option<u64>,
    previous: u64,
    position: u64,
    clock_frequency: u64,
    invalid: bool,
    unusable: u64,
}

impl ClockInterval {
    fn observe(&mut self, reading: ClockReading, qpc_frequency: i64) {
        let ClockReading {
            position,
            clock_frequency,
            audio_qpc_100ns: raw,
            qpc_before: before,
            qpc_after: after,
            hresult: result,
        } = reading;
        let clock = i128::from(raw) * i128::from(qpc_frequency);
        let ticks = i128::from(TICKS_PER_SECOND);
        if result != 0
            || raw == 0
            || clock_frequency == 0
            || qpc_frequency <= 0
            || before <= 0
            || after < before
            || clock < i128::from(before) * ticks - i128::from(qpc_frequency)
            || clock > i128::from(after) * ticks
        {
            self.unusable += 1;
            return;
        }
        if self.previous > raw
            || self.position > position
            || (self.clock_frequency != 0 && self.clock_frequency != clock_frequency)
        {
            self.invalid = true;
            return;
        }
        self.previous = raw;
        self.position = position;
        self.clock_frequency = clock_frequency;
        if position == 0 {
            self.zero = Some(raw);
        } else if self.progressed.is_none() {
            self.progressed = Some(raw);
        }
    }

    fn mute_delay_ms(&self, mute: [i64; 2], start: i64, frequency: i64) -> Option<[f64; 2]> {
        let [zero, progressed] = [self.zero?, self.progressed?];
        let [mute_before, mute_after] = mute;
        if self.invalid
            || zero >= progressed
            || start <= 0
            || frequency <= 0
            || mute_before <= 0
            || mute_after < mute_before
        {
            return None;
        }
        // A zero position can also refer to the first frame. Start provides
        // the conservative lower bound for when its playback could begin.
        let ticks = i128::from(TICKS_PER_SECOND);
        let frequency = i128::from(frequency);
        let lower = i128::from(start) * ticks;
        let upper = (i128::from(progressed) + 1) * frequency;
        let to_ms = |delta| 1000.0 * delta as f64 / (frequency * ticks) as f64;
        (upper >= lower).then(|| {
            [
                to_ms(i128::from(mute_before) * ticks - upper),
                to_ms(i128::from(mute_after) * ticks - lower),
            ]
        })
    }
}

struct Trial {
    clock: ClockInterval,
    start: i64,
    frames_submitted: u32,
    rate: u32,
    maximum: f64,
}

fn read_trial(
    path: &Path,
    trial: u32,
    duration_ms: u32,
    dispatch: i64,
    completed: i64,
    frequency: i64,
) -> Result<Trial> {
    if fs::metadata(path)?.len() > 256 * 1024 {
        return Err("fixture render tap evidence exceeded its size bound".into());
    }
    let raw = fs::read_to_string(path)?;
    parse_trial(&raw, trial, duration_ms, dispatch, completed, frequency)
}

fn parse_trial(
    raw: &str,
    trial: u32,
    duration_ms: u32,
    dispatch: i64,
    completed: i64,
    frequency: i64,
) -> Result<Trial> {
    let mut clock = ClockInterval::default();
    let mut start = 0;
    let mut frames_submitted = 0u32;
    let mut rate = 0;
    let mut maximum = 0.0_f64;
    let mut previous = dispatch;
    let mut done = false;
    for line in raw.lines() {
        let event = serde_json::from_str::<RenderEvent>(line)?;
        if trial == 2 && event.trial() == 1 && frames_submitted == 0 {
            continue;
        }
        if done || event.trial() != trial {
            return Err("unexpected fixture render tap suffix".into());
        }
        match event {
            RenderEvent::Submit {
                trial: _,
                first_frame,
                frames,
                sample_rate,
                peak,
                qpc_before,
                qpc_after,
            } if first_frame == frames_submitted
                && frames > 0
                && (8000..=192000).contains(&sample_rate)
                && (rate == 0 || rate == sample_rate)
                && (0.0..=1.0).contains(&peak)
                && previous <= qpc_before
                && qpc_before <= qpc_after
                && qpc_after <= completed =>
            {
                frames_submitted = frames_submitted
                    .checked_add(frames)
                    .ok_or("render frame count overflow")?;
                rate = sample_rate;
                maximum = maximum.max(peak);
                previous = qpc_after;
            }
            RenderEvent::Start {
                trial: _,
                qpc_before,
                qpc_after,
            } if start == 0
                && frames_submitted > 0
                && previous <= qpc_before
                && qpc_before <= qpc_after
                && qpc_after <= completed =>
            {
                start = qpc_before;
                previous = qpc_after;
            }
            RenderEvent::Clock { trial: _, reading }
                if previous <= reading.qpc_before
                    && reading.qpc_before <= reading.qpc_after
                    && reading.qpc_after <= completed =>
            {
                previous = reading.qpc_after;
                if start > 0 {
                    clock.observe(reading, frequency);
                }
            }
            RenderEvent::Done {
                trial: _,
                completed: true,
                first_nonzero_frame: 0,
            } if start > 0
                && u64::from(frames_submitted) * 1_000
                    == u64::from(rate) * u64::from(duration_ms)
                && maximum > 0.0 =>
            {
                done = true;
            }
            _ => return Err("invalid fixture render tap evidence".into()),
        }
    }
    if !done {
        return Err("incomplete fixture render tap evidence".into());
    }
    Ok(Trial {
        clock,
        start,
        frames_submitted,
        rate,
        maximum,
    })
}

pub fn report(
    path: &Path,
    dispatch: i64,
    completed: i64,
    mute: [i64; 2],
    frequency: i64,
    mute_source: &str,
) -> Result<()> {
    let Trial {
        clock,
        start,
        frames_submitted,
        rate,
        maximum,
    } = read_trial(path, 1, 200, dispatch, completed, frequency)?;
    let interval = clock.mute_delay_ms(mute, start, frequency);
    emit(
        json!({"event":"experimental_fixture_render_tap","frames_submitted":frames_submitted,
        "sample_rate":rate,"first_nonzero_frame":0,"render_buffer_peak":maximum,
        "mute_qpc":mute[1],"mute_qpc_bracket":mute,"mute_qpc_source":mute_source,
        "unusable_clock_observations":clock.unusable,
        "first_render_to_mute_ms_bounds":interval}),
    )
}

pub fn report_positive_control(
    path: &Path,
    dispatch: i64,
    completed: i64,
    frequency: i64,
) -> Result<()> {
    let duration_ms = 300;
    let Trial {
        frames_submitted,
        rate,
        maximum,
        ..
    } = read_trial(path, 2, duration_ms, dispatch, completed, frequency)?;
    emit(json!({"event": "product_guard_positive_control_render",
        "rendered_duration_ms": duration_ms, "frames_submitted": frames_submitted,
        "sample_rate": rate, "render_buffer_peak": maximum,
        "command_qpc": dispatch, "completed_qpc": completed}))
}

#[cfg(test)]
mod tests {
    use super::*;

    const FREQUENCY: i64 = 10_000_000;

    fn observation(position: u64, raw: u64, expected: i64) -> ClockReading {
        ClockReading {
            position,
            clock_frequency: 48_000,
            audio_qpc_100ns: raw,
            qpc_before: expected - 10,
            qpc_after: expected + 10,
            hresult: 0,
        }
    }

    #[test]
    fn positive_control_requires_the_full_longer_second_render() {
        let make_trial = |trial, frames, start| {
            let submitted = json!({"event":"render_submit","trial":trial,"first_frame":0,
                "frames":frames,"sample_rate":48000,"peak":0.1,
                "qpc_before":start,"qpc_after":start});
            let started = json!({"event":"render_start","trial":trial,
                "qpc_before":start,"qpc_after":start});
            let done = json!({"event":"render_done","trial":trial,
                "completed":true,"first_nonzero_frame":0});
            format!("{submitted}\n{started}\n{done}\n")
        };
        let first = make_trial(1, 9600, 100);
        assert!(parse_trial(&first, 1, 200, 90, 1000, FREQUENCY).is_ok());
        let full = first.clone() + &make_trial(2, 14400, 1100);
        assert!(parse_trial(&full, 2, 300, 1010, 2000, FREQUENCY).is_ok());
        let short = first + &make_trial(2, 9600, 1100);
        assert!(parse_trial(&short, 2, 300, 1010, 2000, FREQUENCY).is_err());
        assert!(parse_trial(&full, 2, 300, 1101, 2000, FREQUENCY).is_err());
    }

    #[test]
    fn valid_render_progress_bounds_mute_without_a_fake_first_sample_timestamp() {
        let mut clock = ClockInterval::default();
        clock.observe(observation(0, 1_050_000, 1_050_000), FREQUENCY);
        clock.observe(observation(480, 1_150_000, 1_150_000), FREQUENCY);
        let bounds = clock
            .mute_delay_ms([1_090_000, 1_100_000], 1_000_000, FREQUENCY)
            .unwrap();
        assert!((bounds[0] + 6.0001).abs() < 0.000001);
        assert!((bounds[1] - 10.0).abs() < 0.000001);
    }

    #[test]
    fn unbracketed_or_regressing_render_clocks_do_not_bound_onset() {
        let mut clock = ClockInterval::default();
        clock.observe(observation(0, 1_050_000, 1_000_000), FREQUENCY);
        clock.observe(observation(480, 1_150_000, 1_150_000), FREQUENCY);
        assert!(
            clock
                .mute_delay_ms([1_090_000, 1_100_000], 1_000_000, FREQUENCY)
                .is_none()
        );
        clock.observe(observation(0, 1_200_000, 1_200_000), FREQUENCY);
        assert!(clock.invalid);
    }
}
