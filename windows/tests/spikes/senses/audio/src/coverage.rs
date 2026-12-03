pub const TICKS_PER_SECOND: u64 = 10_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreRoll {
    pub first_position: u64,
    pub next_position: u64,
    pub pair_end_100ns: u64,
    pub break_end_100ns: u64,
}

#[derive(Default)]
pub struct Coverage {
    spans: Vec<(u64, u64)>,
    device_breaks: Vec<(u64, u64)>,
    rate: u32,
    next_position: u64,
    last_packet: u64,
    last_position: u64,
    last_packet_end: u64,
    pre_roll_break_end_100ns: u64,
    pre_roll: Option<PreRoll>,
    pub frames: u64,
    pub discontinuities: u64,
    pub device_position_gaps: u64,
    pub max_contiguous_packet_timestamp_deviation_100ns: u64,
}

impl Coverage {
    pub fn packet(
        &mut self,
        position: u64,
        qpc: u64,
        frames: u32,
        rate: u32,
        discontinuity: bool,
    ) -> Option<()> {
        if qpc == 0
            || frames == 0
            || rate == 0
            || (self.rate != 0 && (rate != self.rate || qpc <= self.last_packet))
        {
            return None;
        }
        let rate_units = u64::from(rate);
        let frame_ticks = u64::from(frames) * TICKS_PER_SECOND;
        let end = qpc.checked_add(frame_ticks / rate_units)?;
        let pre_roll_end = qpc.checked_add(frame_ticks.div_ceil(rate_units))?;
        // Exact device frame positions prove sample continuity. Permit up to
        // two frame periods for rounding and clock conversion in QPC timestamps.
        let tolerance = (2 * TICKS_PER_SECOND).div_ceil(rate_units);
        let previous_end = self.spans.last().map(|&(_, end)| end);
        let position_gap = previous_end.is_some() && position != self.next_position;
        let next_position = position.checked_add(u64::from(frames))?;
        if discontinuity || position_gap {
            let before = previous_end.unwrap_or(qpc);
            self.device_breaks.push((before.min(qpc), before.max(qpc)));
            self.pre_roll_break_end_100ns = self
                .pre_roll_break_end_100ns
                .max(before)
                .max(qpc)
                .max(self.last_packet_end);
            self.pre_roll = None;
        } else if let Some(before) = previous_end {
            self.max_contiguous_packet_timestamp_deviation_100ns = self
                .max_contiguous_packet_timestamp_deviation_100ns
                .max(qpc.abs_diff(before));
            self.pre_roll.get_or_insert(PreRoll {
                first_position: self.last_position,
                next_position,
                pair_end_100ns: self.last_packet_end.max(pre_roll_end),
                break_end_100ns: self.pre_roll_break_end_100ns,
            });
        }
        match self.spans.last_mut() {
            Some((_, previous_end))
                if !discontinuity
                    && position == self.next_position
                    && qpc.abs_diff(*previous_end) <= tolerance =>
            {
                *previous_end = (*previous_end).max(end);
            }
            _ => self.spans.push((qpc, end)),
        }
        self.rate = rate;
        self.next_position = next_position;
        self.last_packet = qpc;
        self.last_position = position;
        self.last_packet_end = pre_roll_end;
        self.frames = self.frames.checked_add(u64::from(frames))?;
        self.discontinuities = self.discontinuities.checked_add(u64::from(discontinuity))?;
        self.device_position_gaps = self
            .device_position_gaps
            .checked_add(u64::from(position_gap))?;
        Some(())
    }

    pub fn pre_roll_at(&self, now_qpc: i64, frequency: i64) -> Option<PreRoll> {
        let proof = self.pre_roll?;
        if now_qpc <= 0 || frequency <= 0 {
            return None;
        }
        // Physical sample coverage is still evaluated separately. This only
        // establishes that the recorded pair and all known break envelopes
        // lie strictly before the controller's guest-local observation.
        let now = now_qpc as u128 * u128::from(TICKS_PER_SECOND) / frequency as u128;
        let latest = proof.pair_end_100ns.max(proof.break_end_100ns);
        (u128::from(latest) < now).then_some(proof)
    }

    pub fn covers(&self, start_qpc: i64, end_qpc: i64, frequency: i64) -> bool {
        if start_qpc <= 0 || end_qpc <= start_qpc || frequency <= 0 {
            return false;
        }
        let frequency = frequency as u128;
        let start = start_qpc as u128 * u128::from(TICKS_PER_SECOND) / frequency;
        let end = (end_qpc as u128 * u128::from(TICKS_PER_SECOND)).div_ceil(frequency);
        self.device_breaks
            .iter()
            .all(|&(first, last)| u128::from(last) < start || u128::from(first) > end)
            && self
                .spans
                .iter()
                .any(|&(first, last)| u128::from(first) <= start && u128::from(last) >= end)
    }

    pub fn span_count(&self) -> usize {
        self.spans.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FREQUENCY: i64 = 10_000_000;

    fn two_packets(next_position: u64, next_qpc: u64) -> Coverage {
        let mut evidence = Coverage::default();
        evidence.packet(0, 1_000_000, 480, 48_000, false).unwrap();
        evidence
            .packet(next_position, next_qpc, 480, 48_000, false)
            .unwrap();
        evidence
    }

    #[test]
    fn requires_capture_through_measured_playback_completion() {
        let coverage = two_packets(480, 1_100_000);
        assert!(coverage.covers(1_050_000, 1_150_000, FREQUENCY));
        assert!(!coverage.covers(1_210_000, 1_220_000, FREQUENCY));
        assert!(!coverage.covers(1_050_000, 1_200_001, FREQUENCY));
    }

    #[test]
    fn a_frame_or_time_gap_breaks_stimulus_coverage() {
        assert!(!two_packets(481, 1_100_000).covers(1_050_000, 1_150_000, FREQUENCY));
        assert!(!two_packets(480, 1_101_000).covers(1_050_000, 1_150_000, FREQUENCY));
        assert!(two_packets(480, 1_100_001).covers(1_050_000, 1_150_000, FREQUENCY));
    }

    #[test]
    fn rejects_timestamp_and_rate_anomalies() {
        let mut coverage = two_packets(480, 1_100_000);
        assert!(
            coverage
                .packet(960, 1_100_000, 480, 48_000, false)
                .is_none()
        );
        assert!(
            coverage
                .packet(960, 1_200_000, 480, 44_100, false)
                .is_none()
        );
        assert!(coverage.packet(960, 1_200_000, 0, 48_000, false).is_none());
    }

    #[test]
    fn explicit_discontinuity_splits_even_adjacent_positions() {
        let mut coverage = two_packets(480, 1_100_000);
        coverage.packet(960, 1_200_000, 480, 48_000, true).unwrap();
        assert!(!coverage.covers(1_150_000, 1_250_000, FREQUENCY));
        assert!(coverage.covers(1_210_000, 1_290_000, FREQUENCY));
    }

    #[test]
    fn retains_a_startup_marker_only_outside_the_stimulus() {
        let mut coverage = Coverage::default();
        coverage.packet(0, 1_000_000, 480, 48_000, true).unwrap();
        coverage.packet(480, 1_100_000, 480, 48_000, false).unwrap();
        assert!(!coverage.covers(1_000_000, 1_150_000, FREQUENCY));
        assert!(coverage.covers(1_010_000, 1_150_000, FREQUENCY));
    }

    #[test]
    fn a_marked_break_inside_a_packet_time_overlap_does_not_pass() {
        let mut coverage = Coverage::default();
        coverage.packet(0, 1_000_000, 480, 48_000, false).unwrap();
        coverage.packet(480, 1_080_000, 480, 48_000, true).unwrap();
        assert!(!coverage.covers(1_025_000, 1_090_000, FREQUENCY));
        assert!(!coverage.covers(1_090_000, 1_175_000, FREQUENCY));
        assert!(coverage.covers(1_110_000, 1_175_000, FREQUENCY));
    }

    #[test]
    fn preroll_waits_for_real_packets_and_a_past_break_envelope() {
        let mut coverage = Coverage::default();
        coverage.packet(480, 1_000_000, 480, 48_000, true).unwrap();
        assert!(coverage.pre_roll_at(2_000_000, FREQUENCY).is_none());
        coverage.packet(960, 1_100_000, 480, 48_000, false).unwrap();
        assert!(coverage.pre_roll_at(1_199_999, FREQUENCY).is_none());
        assert!(coverage.pre_roll_at(1_200_000, FREQUENCY).is_none());
        let ready = coverage.pre_roll_at(1_200_001, FREQUENCY).unwrap();
        assert_eq!(ready.first_position, 480);
        assert_eq!(ready.next_position, 1440);
        assert_eq!(ready.break_end_100ns, 1_000_000);
    }

    #[test]
    fn later_known_gap_revokes_a_preceding_preroll_pair() {
        let mut coverage = two_packets(480, 1_100_000);
        assert!(coverage.pre_roll_at(1_300_001, FREQUENCY).is_some());
        coverage
            .packet(1440, 1_300_000, 480, 48_000, false)
            .unwrap();
        assert!(coverage.pre_roll_at(1_550_000, FREQUENCY).is_none());
        coverage
            .packet(1920, 1_400_000, 480, 48_000, false)
            .unwrap();
        assert!(coverage.pre_roll_at(1_500_001, FREQUENCY).is_some());
    }
}
