use serde::Serialize;

const PRE: [u8; 3] = [1, 2, 1];
const POST: [u8; 3] = [2, 1, 2];
const MIN_SYMBOL_WINDOWS: u8 = 3;
const TAIL_WINDOWS: u8 = 2;

#[derive(Clone, Copy)]
pub struct Window {
    pub first: u64,
    pub end: u64,
    pub marker: u8,
    pub tone: bool,
}

#[derive(Serialize)]
pub struct Witness {
    pub pre_end_frame: u64,
    pub post_first_frame: u64,
    pub pre_observed_qpc: i64,
    pub post_requested_qpc: i64,
    pub analysis_windows: u64,
    pub tone_windows: u64,
}

enum Phase {
    Pre,
    Between,
    Post,
    Complete,
}

pub struct CausalTrace {
    phase: Phase,
    pub fault: Option<&'static str>,
    pub pre_end: u64,
    pub pre_dequeue_before: i64,
    post_first: u64,
    post_dequeue_before: i64,
    sequence: usize,
    symbols: u8,
    quiet: u8,
    rate: u32,
    first_packet: u64,
    next_packet: u64,
    previous_dequeue_after: i64,
    next_window: u64,
    frames: u64,
    windows: u64,
    tones: u64,
    initial_discontinuity: u64,
    between_windows: u64,
    between_tones: u64,
}

impl Default for CausalTrace {
    fn default() -> Self {
        Self {
            phase: Phase::Pre,
            fault: None,
            pre_end: 0,
            pre_dequeue_before: 0,
            post_first: 0,
            post_dequeue_before: 0,
            sequence: 0,
            symbols: 0,
            quiet: 0,
            rate: 0,
            first_packet: 0,
            next_packet: 0,
            previous_dequeue_after: 0,
            next_window: 0,
            frames: 0,
            windows: 0,
            tones: 0,
            initial_discontinuity: 0,
            between_windows: 0,
            between_tones: 0,
        }
    }
}

impl CausalTrace {
    pub fn reject(&mut self, fault: &'static str) {
        self.fault.get_or_insert(fault);
    }

    pub fn packet(
        &mut self,
        position: u64,
        frames: u32,
        rate: u32,
        flags: u32,
        before: i64,
        after: i64,
    ) {
        // Only the startup discontinuity is outside the observed marker pair.
        // SILENT remains valid. A timestamp-error flag is rejected even here.
        if frames == 0
            || !(8000..=192000).contains(&rate)
            || !rate.is_multiple_of(50)
            || before <= 0
            || after < before
            || before < self.previous_dequeue_after
            || (self.rate != 0 && (position != self.next_packet || rate != self.rate))
            || flags & !(if self.rate == 0 { 3 } else { 2 }) != 0
        {
            self.reject("invalid_causal_packet");
            return;
        }
        let Some(end) = position.checked_add(u64::from(frames)) else {
            self.reject("invalid_causal_packet");
            return;
        };
        if self.rate == 0 {
            self.first_packet = position;
            self.next_window = position;
            self.initial_discontinuity = u64::from(flags & 1);
        }
        self.rate = rate;
        self.next_packet = end;
        self.previous_dequeue_after = after;
        self.frames += u64::from(frames);
    }

    pub fn window(&mut self, row: Window, dequeue_before: i64) {
        if self.rate == 0
            || row.first != self.next_window
            || row.first < self.first_packet
            || row.end.checked_sub(row.first) != Some(u64::from(self.rate / 50))
            || row.end > self.next_packet
            || row.marker > 2
        {
            self.reject("invalid_causal_window");
            return;
        }
        self.next_window = row.end;
        self.windows += 1;
        self.tones += u64::from(row.tone);
        if matches!(self.phase, Phase::Between) {
            if row.marker == 0 {
                self.between_windows += 1;
                self.between_tones += u64::from(row.tone);
                return;
            }
            self.phase = Phase::Post;
            self.post_first = row.first;
            self.post_dequeue_before = dequeue_before;
        }
        if matches!(self.phase, Phase::Complete) {
            if row.marker != 0 || row.tone {
                self.reject("signal_after_post_marker");
            }
            return;
        }
        let code = if matches!(self.phase, Phase::Pre) {
            PRE
        } else {
            POST
        };
        if row.tone {
            self.reject("tone_overlaps_marker");
        }
        if row.marker == 0 {
            if self.symbols > 0 {
                self.quiet = self.quiet.saturating_add(1);
                if self.quiet == TAIL_WINDOWS {
                    if self.sequence != code.len() - 1 || self.symbols < MIN_SYMBOL_WINDOWS {
                        self.reject("incomplete_marker_sequence");
                    } else if matches!(self.phase, Phase::Pre) {
                        self.pre_end = row.end;
                        self.phase = Phase::Between;
                        self.sequence = 0;
                        self.symbols = 0;
                        self.quiet = 0;
                    } else {
                        self.phase = Phase::Complete;
                    }
                }
            }
        } else if row.marker == code[self.sequence] && self.quiet == 0 {
            if matches!(self.phase, Phase::Pre) && self.sequence == 0 && self.symbols == 0 {
                self.pre_dequeue_before = dequeue_before;
            }
            self.symbols = self.symbols.saturating_add(1);
        } else if self.symbols >= MIN_SYMBOL_WINDOWS
            && code.get(self.sequence + 1) == Some(&row.marker)
        {
            self.sequence += 1;
            self.symbols = 1;
            self.quiet = 0;
        } else {
            self.reject("wrong_marker_sequence");
        }
    }

    pub fn summary(&mut self, frames: u64, windows: u64, tone_windows: u64, breaks: u64) {
        if frames != self.frames
            || windows != self.windows
            || tone_windows != self.tones
            || breaks != self.initial_discontinuity
            || self.next_packet.saturating_sub(self.next_window) >= u64::from(self.rate / 50)
        {
            self.reject("causal_summary_mismatch");
        }
    }

    pub fn witness(
        &self,
        pre_observed: i64,
        dispatch: i64,
        complete: i64,
        post_requested: i64,
        frequency: i64,
    ) -> Option<Witness> {
        let covered_frames = self.post_first.checked_sub(self.pre_end)?;
        if self.fault.is_some()
            || !matches!(self.phase, Phase::Complete)
            || pre_observed <= 0
            || pre_observed > dispatch
            || dispatch >= complete
            || complete >= post_requested
            || post_requested > self.post_dequeue_before
            || frequency <= 0
            || (i128::from(complete) - i128::from(dispatch)) * i128::from(self.rate)
                > i128::from(covered_frames) * i128::from(frequency)
        {
            return None;
        }
        Some(Witness {
            pre_end_frame: self.pre_end,
            post_first_frame: self.post_first,
            pre_observed_qpc: pre_observed,
            post_requested_qpc: post_requested,
            analysis_windows: self.between_windows,
            tone_windows: self.between_tones,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push(trace: &mut CausalTrace, marker: u8, tone: bool) {
        let first = trace.next_packet;
        let before = 1 + i64::from((first / 960) as u32) * 20;
        trace.packet(first, 960, 48_000, 0, before, before + 1);
        trace.window(
            Window {
                first,
                end: first + 960,
                marker,
                tone,
            },
            before,
        );
    }

    fn code(trace: &mut CausalTrace, symbols: [u8; 3]) {
        for marker in symbols {
            for _ in 0..3 {
                push(trace, marker, false);
            }
        }
        push(trace, 0, false);
        push(trace, 0, false);
    }

    fn through_stimulus() -> CausalTrace {
        let mut trace = CausalTrace::default();
        code(&mut trace, PRE);
        assert_eq!(trace.pre_end, 11 * 960);
        for window in 0..15 {
            push(&mut trace, 0, window == 1);
        }
        trace
    }

    fn verify(trace: &CausalTrace) -> Option<Witness> {
        trace.witness(225, 230, 430, 450, 1000)
    }

    #[test]
    fn counts_only_complete_windows_between_causally_ordered_markers() {
        let mut trace = through_stimulus();
        assert!(verify(&trace).is_none());
        code(&mut trace, POST);
        let witness = verify(&trace).unwrap();
        assert_eq!(witness.analysis_windows, 15);
        assert_eq!(witness.tone_windows, 1);
        assert_eq!(witness.post_first_frame - witness.pre_end_frame, 15 * 960);
        assert!(trace.witness(231, 230, 430, 450, 1000).is_none());
        assert!(trace.witness(225, 230, 430, 430, 1000).is_none());
        assert!(trace.witness(225, 230, 430, 522, 1000).is_none());
    }

    #[test]
    fn wrong_order_missing_window_and_marker_tone_overlap_fail_closed() {
        let mut trace = through_stimulus();
        code(&mut trace, PRE);
        assert_eq!(trace.fault, Some("wrong_marker_sequence"));
        assert!(verify(&trace).is_none());

        let mut trace = through_stimulus();
        push(&mut trace, 2, true);
        assert_eq!(trace.fault, Some("tone_overlaps_marker"));

        let mut trace = through_stimulus();
        trace.window(
            Window {
                first: trace.next_window + 960,
                end: trace.next_window + 1920,
                marker: 0,
                tone: false,
            },
            800,
        );
        assert_eq!(trace.fault, Some("invalid_causal_window"));
    }

    #[test]
    fn frame_gaps_and_native_error_flags_cannot_be_covered_by_markers() {
        let mut trace = through_stimulus();
        trace.packet(trace.next_packet + 1, 960, 48_000, 0, 800, 801);
        assert_eq!(trace.fault, Some("invalid_causal_packet"));
        assert!(verify(&trace).is_none());

        for flags in [1, 4] {
            let mut trace = through_stimulus();
            trace.packet(trace.next_packet, 960, 48_000, flags, 800, 801);
            assert_eq!(trace.fault, Some("invalid_causal_packet"));
        }
    }
}
