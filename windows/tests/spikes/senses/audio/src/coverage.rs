const TICKS_PER_SECOND: u64 = 10_000_000;

#[derive(Default)]
pub struct Coverage {
    spans: Vec<(u64, u64)>,
    rate: u32,
    next_position: u64,
    last_packet: u64,
    pub frames: u64,
    pub discontinuities: u64,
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
        let end = qpc.checked_add(u64::from(frames) * TICKS_PER_SECOND / rate_units)?;
        // Exact device frame positions prove sample continuity. Permit up to
        // two frame periods for rounding and clock conversion in QPC timestamps.
        let tolerance = (2 * TICKS_PER_SECOND).div_ceil(rate_units);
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
        self.next_position = position.checked_add(u64::from(frames))?;
        self.last_packet = qpc;
        self.frames = self.frames.checked_add(u64::from(frames))?;
        self.discontinuities = self.discontinuities.checked_add(u64::from(discontinuity))?;
        Some(())
    }

    pub fn covers(&self, start_qpc: i64, end_qpc: i64, frequency: i64) -> bool {
        if start_qpc <= 0 || end_qpc <= start_qpc || frequency <= 0 {
            return false;
        }
        let frequency = frequency as u128;
        let start = start_qpc as u128 * u128::from(TICKS_PER_SECOND) / frequency;
        let end = (end_qpc as u128 * u128::from(TICKS_PER_SECOND)).div_ceil(frequency);
        self.spans
            .iter()
            .any(|&(first, last)| u128::from(first) <= start && u128::from(last) >= end)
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
}
