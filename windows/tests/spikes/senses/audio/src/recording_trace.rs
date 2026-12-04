use crate::causal::{CausalTrace, Window};
use crate::coverage::{Coverage, TICKS_PER_SECOND};
use serde::Deserialize;
use serde_json::{Value, json};

// AUDCLNT_BUFFERFLAGS values from audioclient.h.
const DATA_DISCONTINUITY: u32 = 0x1;
const SILENT: u32 = 0x2;
const TIMESTAMP_ERROR: u32 = 0x4;

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum RecorderEvent {
    Ready {
        endpoints: usize,
        tone_hz: u32,
        mmcss_task: Option<String>,
        mmcss_index: Option<u32>,
        thread_id: Option<u32>,
    },
    ClockSetup {
        endpoint_index: usize,
    },
    ClockAnchor {
        endpoint_index: usize,
    },
    Packet {
        position: u64,
        qpc_100ns: u64,
        frames: u32,
        sample_rate: u32,
        flags: u32,
        dequeue_qpc_before: i64,
        dequeue_qpc_after: i64,
        timestamp_valid: bool,
        discontinuity: bool,
    },
    SampleWindow {
        first_frame: u64,
        end_frame: u64,
        marker: u8,
        tone: bool,
    },
    Endpoint {
        index: usize,
        sample_frames: u64,
        windows: u64,
        tone_windows: u64,
        discontinuities: u64,
        peak_tone: f64,
    },
    Done,
}

#[derive(Default)]
pub struct RecordingTrace {
    pub coverage: Coverage,
    pub causal: Option<CausalTrace>,
    pub first_fault: Option<Value>,
    pub packets: usize,
    pub nonmonotonic_packets: usize,
    pub summary: Option<Value>,
    pub done: bool,
    pub clock_setup_records: usize,
    pub clock_anchor_records: usize,
    lines: usize,
    previous: Option<(u64, u64)>,
    previous_dequeue_after: i64,
    dequeue_before: i64,
}

impl RecordingTrace {
    fn reject_structure(&mut self, kind: &'static str) {
        if let Some(causal) = &mut self.causal {
            causal.reject(kind);
        }
        self.note(json!({"kind":kind, "line":self.lines}));
    }

    fn note(&mut self, fault: Value) {
        if self.first_fault.is_none() {
            self.first_fault = Some(fault);
        }
    }

    pub fn observe(&mut self, line: &str, frequency: i64) {
        self.lines += 1;
        if self.done {
            self.reject_structure("trailing_data");
            return;
        }
        let Ok(event) = serde_json::from_str::<RecorderEvent>(line) else {
            self.reject_structure("invalid_record");
            return;
        };
        match event {
            RecorderEvent::ClockSetup { endpoint_index: 0 } if self.summary.is_none() => {
                self.clock_setup_records += 1;
            }
            RecorderEvent::ClockAnchor { endpoint_index: 0 } if self.summary.is_none() => {
                self.clock_anchor_records += 1;
            }
            RecorderEvent::Packet {
                position,
                qpc_100ns,
                frames,
                sample_rate,
                flags,
                dequeue_qpc_before,
                dequeue_qpc_after,
                timestamp_valid,
                discontinuity,
            } if self.summary.is_none() => {
                self.packets += 1;
                self.dequeue_before = dequeue_qpc_before;
                if let Some(causal) = &mut self.causal {
                    causal.packet(
                        position,
                        frames,
                        sample_rate,
                        flags,
                        dequeue_qpc_before,
                        dequeue_qpc_after,
                    );
                }
                let previous = self.previous.replace((position, qpc_100ns));
                if let Some((previous_position, previous_qpc_100ns)) = previous
                    && qpc_100ns <= previous_qpc_100ns
                {
                    self.nonmonotonic_packets += 1;
                    self.note(json!({
                        "kind":"nonmonotonic_qpc", "packet":self.packets,
                        "position":position, "qpc_100ns":qpc_100ns,
                        "previous_position":previous_position, "previous_qpc_100ns":previous_qpc_100ns,
                        "timestamp_valid":timestamp_valid,
                    }));
                }
                let previous_dequeue_after =
                    std::mem::replace(&mut self.previous_dequeue_after, dequeue_qpc_after);
                // The local QPC witnesses when the packet was read. It can
                // reject a future sample timestamp, but cannot replace one.
                if frequency <= 0
                    || dequeue_qpc_before <= 0
                    || dequeue_qpc_before < previous_dequeue_after
                    || dequeue_qpc_after < dequeue_qpc_before
                    || i128::from(qpc_100ns) * i128::from(frequency)
                        > i128::from(dequeue_qpc_after) * i128::from(TICKS_PER_SECOND)
                {
                    self.note(json!({"kind":"invalid_dequeue_qpc", "packet":self.packets,
                        "qpc_100ns":qpc_100ns, "dequeue_qpc_before":dequeue_qpc_before,
                        "dequeue_qpc_after":dequeue_qpc_after, "previous_dequeue_qpc_after":previous_dequeue_after}));
                }
                if flags & !(DATA_DISCONTINUITY | SILENT | TIMESTAMP_ERROR) != 0
                    || timestamp_valid != (flags & TIMESTAMP_ERROR == 0)
                    || discontinuity != (flags & DATA_DISCONTINUITY != 0)
                {
                    if let Some(causal) = &mut self.causal {
                        causal.reject("invalid_packet_flags");
                    }
                    self.note(json!({"kind":"invalid_packet_flags", "packet":self.packets,
                        "flags":flags, "timestamp_valid":timestamp_valid, "discontinuity":discontinuity}));
                }
                if self.first_fault.is_none()
                    && (!timestamp_valid
                        || self
                            .coverage
                            .packet(position, qpc_100ns, frames, sample_rate, discontinuity)
                            .is_none())
                {
                    self.note(json!({"kind":"invalid_packet", "packet":self.packets,
                        "position":position, "qpc_100ns":qpc_100ns, "timestamp_valid":timestamp_valid}));
                }
            }
            RecorderEvent::SampleWindow {
                first_frame,
                end_frame,
                marker,
                tone,
            } if self.summary.is_none() && self.causal.is_some() => {
                if let Some(causal) = &mut self.causal {
                    causal.window(
                        Window {
                            first: first_frame,
                            end: end_frame,
                            marker,
                            tone,
                        },
                        self.dequeue_before,
                    );
                }
            }
            RecorderEvent::Endpoint {
                index,
                sample_frames,
                windows,
                tone_windows,
                discontinuities,
                peak_tone,
            } if self.summary.is_none() => {
                if index != 0
                    || windows == 0
                    || tone_windows > windows
                    || windows > sample_frames
                    || !peak_tone.is_finite()
                    || peak_tone < 0.0
                    || (self.first_fault.is_none()
                        && (discontinuities != self.coverage.discontinuities
                            || sample_frames != self.coverage.frames))
                {
                    self.reject_structure("invalid_endpoint_summary");
                }
                if let Some(causal) = &mut self.causal {
                    causal.summary(sample_frames, windows, tone_windows, discontinuities);
                }
                self.summary = Some(json!({"index":index, "sample_frames":sample_frames,
                    "windows":windows, "tone_windows":tone_windows,
                    "discontinuities":discontinuities, "peak_tone":peak_tone}));
            }
            RecorderEvent::Done => self.done = true,
            _ => self.reject_structure("unexpected_record"),
        }
    }

    pub fn validated_tone_windows(&self) -> Option<u64> {
        if self.first_fault.is_some() || !self.done {
            return None;
        }
        self.summary.as_ref()?.get("tone_windows")?.as_u64()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FREQUENCY: i64 = 10_000_000;

    fn packet(position: u64, qpc: u64) -> String {
        json!({"event":"packet","position":position,"qpc_100ns":qpc,
            "frames":480,"sample_rate":48000,"timestamp_valid":true,"discontinuity":false,
            "flags":0,"dequeue_qpc_before":40_000_000_000u64 + position,
            "dequeue_qpc_after":40_000_000_000u64 + position + 1})
        .to_string()
    }

    #[test]
    fn backwards_native_packet_keeps_following_packets_summary_and_done() {
        let mut trace = RecordingTrace::default();
        for (position, qpc) in [
            (0, 30_286_943_693),
            (480, 30_286_924_060),
            (960, 30_287_000_000),
        ] {
            trace.observe(&packet(position, qpc), FREQUENCY);
        }
        trace.observe(r#"{"event":"endpoint","index":0,"sample_frames":1440,"windows":1,"tone_windows":0,"discontinuities":0,"peak_tone":0}"#, FREQUENCY);
        trace.observe(r#"{"event":"done"}"#, FREQUENCY);
        assert_eq!(trace.packets, 3);
        assert!(trace.done);
        assert_eq!(trace.summary.as_ref().unwrap()["sample_frames"], 1440);
        assert_eq!(trace.nonmonotonic_packets, 1);
        assert_eq!(
            trace.first_fault.as_ref().unwrap()["qpc_100ns"],
            30_286_924_060u64
        );
        assert_eq!(
            trace.first_fault.as_ref().unwrap()["previous_qpc_100ns"],
            30_286_943_693u64
        );
        assert_eq!(trace.validated_tone_windows(), None);
    }

    #[test]
    fn clean_trace_preserves_the_native_summary_and_bad_suffix_invalidates_it() {
        let mut trace = RecordingTrace::default();
        trace.observe(&packet(0, 1_000_000), FREQUENCY);
        trace.observe(&packet(480, 1_100_000), FREQUENCY);
        trace.observe(r#"{"event":"endpoint","index":0,"sample_frames":960,"windows":1,"tone_windows":0,"discontinuities":0,"peak_tone":0}"#, FREQUENCY);
        trace.observe(r#"{"event":"done"}"#, FREQUENCY);
        assert_eq!(trace.validated_tone_windows(), Some(0));
        trace.observe(r#"{"event":"done"}"#, FREQUENCY);
        assert_eq!(trace.first_fault.unwrap()["kind"], "trailing_data");
    }

    #[test]
    fn a_caller_qpc_bracket_rejects_a_sample_timestamp_in_the_future() {
        let mut trace = RecordingTrace::default();
        let mut row: Value = serde_json::from_str(&packet(0, 1_000_001)).unwrap();
        row["dequeue_qpc_before"] = json!(1_999_999);
        row["dequeue_qpc_after"] = json!(2_000_000);
        trace.observe(&row.to_string(), 2 * FREQUENCY);
        assert_eq!(trace.first_fault.unwrap()["kind"], "invalid_dequeue_qpc");
    }

    #[test]
    fn raw_timestamp_error_cannot_be_hidden_by_a_valid_dequeue_bracket() {
        let mut trace = RecordingTrace::default();
        let mut row: Value = serde_json::from_str(&packet(0, 1_000_000)).unwrap();
        row["flags"] = json!(TIMESTAMP_ERROR);
        trace.observe(&row.to_string(), FREQUENCY);
        assert_eq!(trace.first_fault.unwrap()["kind"], "invalid_packet_flags");

        let mut trace = RecordingTrace::default();
        row["timestamp_valid"] = json!(false);
        trace.observe(&row.to_string(), FREQUENCY);
        assert_eq!(trace.first_fault.unwrap()["kind"], "invalid_packet");
    }

    #[test]
    fn causal_sample_evidence_keeps_native_clock_diagnostics_separate() {
        let mut trace = RecordingTrace {
            causal: Some(CausalTrace::default()),
            ..RecordingTrace::default()
        };
        trace.observe(&packet(0, 40_000_000_002), FREQUENCY);
        trace.observe(&packet(480, 40_000_000_001), FREQUENCY);
        trace.observe(
            r#"{"event":"sample_window","first_frame":0,"end_frame":960,"marker":0,"tone":false}"#,
            FREQUENCY,
        );
        assert_eq!(
            trace.first_fault.as_ref().unwrap()["kind"],
            "invalid_dequeue_qpc"
        );
        assert_eq!(trace.nonmonotonic_packets, 1);
        assert!(trace.causal.as_ref().unwrap().fault.is_none());
        trace.observe(
            r#"{"event":"sample_window","first_frame":960,"end_frame":1920,"marker":0,"tone":false}"#,
            FREQUENCY,
        );
        assert_eq!(trace.causal.unwrap().fault, Some("invalid_causal_window"));
    }

    #[test]
    fn independent_clock_annotations_cannot_qualify_a_packet_gap() {
        let mut trace = RecordingTrace::default();
        trace.observe(
            r#"{"event":"clock_setup","endpoint_index":0,"stream":"loopback_capture"}"#,
            FREQUENCY,
        );
        trace.observe(&packet(0, 1_000_000), FREQUENCY);
        trace.observe(
            r#"{"event":"clock_anchor","endpoint_index":0,"hresult":0,"position":480}"#,
            FREQUENCY,
        );
        trace.observe(&packet(960, 1_200_000), FREQUENCY);
        trace.observe(r#"{"event":"endpoint","index":0,"sample_frames":960,"windows":1,"tone_windows":0,"discontinuities":0,"peak_tone":0}"#, FREQUENCY);
        trace.observe(r#"{"event":"done"}"#, FREQUENCY);
        assert_eq!(trace.validated_tone_windows(), Some(0));
        assert_eq!(trace.clock_setup_records, 1);
        assert_eq!(trace.clock_anchor_records, 1);
        assert!(!trace.coverage.covers(1_050_000, 1_250_000, 10_000_000));
    }
}
