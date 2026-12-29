/// Microsecond timestamps from the first recorded frame, from graph-clock nanoseconds.
#[derive(Debug, Clone, Copy)]
pub struct RecordingClock {
    started_at_ns: u64,
}

impl RecordingClock {
    pub const MICROSECONDS: i32 = 1_000_000;

    pub fn starting_at(started_at_ns: u64) -> Self {
        Self { started_at_ns }
    }

    pub fn microseconds_at(&self, instant_ns: u64) -> i64 {
        (instant_ns.saturating_sub(self.started_at_ns) / 1_000) as i64
    }

    /// Nanoseconds from the start to `instant_ns`, negative when it came first.
    pub fn offset_ns(&self, instant_ns: u64) -> i128 {
        i128::from(instant_ns) - i128::from(self.started_at_ns)
    }
}

/// Drops frames that arrive faster than the target frame rate.
///
/// A fixed schedule keeps a late frame from shifting all later frames.
#[derive(Debug)]
pub struct FramePacer {
    frames_per_second: i128,
    schedule: Option<Schedule>,
}

/// One frame interval in schedule positions. A position is a time in microseconds
/// multiplied by the frame rate, so the interval is exact at each rate and does not drift.
const FRAME_INTERVAL: i128 = RecordingClock::MICROSECONDS as i128;

#[derive(Debug, Clone, Copy)]
struct Schedule {
    last_kept: i128,
    next_due: i128,
}

impl Schedule {
    /// A source at twice the target rate has a frame half an interval before each due
    /// frame. This limit has the same margin from both frames.
    const EARLY_LIMIT: i128 = FRAME_INTERVAL / 4;
    /// Such a source can move slowly against the schedule. An early frame must be more than
    /// half an interval after the last one, or jitter selects between two adjacent frames.
    const EARLY_GAP: i128 = FRAME_INTERVAL * 3 / 5;
    /// A short stall can leave two frames due at once. Keep them apart
    /// while still allowing a faster source to catch up.
    const CATCH_UP_GAP: i128 = FRAME_INTERVAL / 4;
    /// A later frame starts a new schedule, so a pause does not cause a burst of frames.
    const LATE_LIMIT: i128 = FRAME_INTERVAL * 3 / 2;

    fn allows(&self, position: i128) -> bool {
        let gap = position - self.last_kept;
        let early_by = self.next_due - position;
        if early_by > 0 {
            early_by <= Self::EARLY_LIMIT && gap >= Self::EARLY_GAP
        } else {
            gap >= Self::CATCH_UP_GAP
        }
    }
}

impl FramePacer {
    pub fn new(frames_per_second: u32) -> Self {
        Self {
            frames_per_second: i128::from(frames_per_second.max(1)),
            schedule: None,
        }
    }

    pub fn accept(&mut self, timestamp: i64) -> bool {
        let position = i128::from(timestamp) * self.frames_per_second;
        let due = match self.schedule {
            Some(schedule) if !schedule.allows(position) => return false,
            Some(schedule) if position < schedule.next_due + Schedule::LATE_LIMIT => {
                schedule.next_due
            }
            _ => position,
        };
        self.schedule = Some(Schedule {
            last_kept: position,
            next_due: due + FRAME_INTERVAL,
        });
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECONDS: f64 = 60.0;

    /// One minute of arrival times, each moved by at most `jitter` microseconds.
    fn arrivals(source_rate: f64, jitter: i64) -> Vec<i64> {
        (0..(source_rate * SECONDS) as i64)
            .map(|index| {
                let steady = index as f64 * f64::from(RecordingClock::MICROSECONDS) / source_rate;
                steady as i64 + (index * index * 7_919 + jitter) % (2 * jitter + 1) - jitter
            })
            .collect()
    }

    fn kept(target_rate: u32, timestamps: &[i64]) -> Vec<i64> {
        let mut pacer = FramePacer::new(target_rate);
        timestamps
            .iter()
            .copied()
            .filter(|&timestamp| pacer.accept(timestamp))
            .collect()
    }

    fn every_second(timestamps: &[i64]) -> Vec<i64> {
        timestamps.iter().copied().step_by(2).collect()
    }

    #[test]
    fn paces_to_frame_rate() {
        assert_eq!(
            kept(30, &[0, 16_667, 33_333, 50_000, 66_000]),
            [0, 33_333, 66_000]
        );
    }

    #[test]
    fn keeps_a_frame_that_follows_a_late_one() {
        let timestamps = [0, 36_000, 65_000, 100_000];
        assert_eq!(kept(30, &timestamps), timestamps);
    }

    #[test]
    fn keeps_every_jittered_frame_at_or_below_the_target_rate() {
        for (source_rate, target_rate) in [
            (30.0, 30),
            (60.0, 60),
            (24.0, 24),
            (29.97, 30),
            (24.0, 30),
            (15.0, 30),
        ] {
            let timestamps = arrivals(source_rate, 3_000);
            assert_eq!(
                kept(target_rate, &timestamps).len(),
                timestamps.len(),
                "{source_rate} to {target_rate}"
            );
        }
    }

    #[test]
    fn holds_the_target_rate_for_faster_jittered_sources() {
        for (source_rate, target_rate) in [
            (60.0, 30),
            (59.94, 30),
            (50.0, 30),
            (31.0, 30),
            (30.03, 30),
            (120.0, 50),
            (30.0, 24),
        ] {
            let frames = kept(target_rate, &arrivals(source_rate, 3_000)).len() as f64;
            let expected = f64::from(target_rate) * SECONDS;
            assert!(
                (frames - expected).abs() <= 1.0,
                "{source_rate} to {target_rate}: {frames} of {expected}"
            );
        }
    }

    #[test]
    fn keeps_every_second_jittered_frame_of_a_double_rate_source() {
        let timestamps = arrivals(60.0, 3_000);
        assert_eq!(kept(30, &timestamps), every_second(&timestamps));
    }

    #[test]
    fn a_refused_early_frame_does_not_cause_more_losses() {
        let mut timestamps = arrivals(30.0, 5_000);
        timestamps[100] = 100 * 33_333 - 10_000;
        let refused = timestamps[100];
        let frames = kept(30, &timestamps);
        timestamps.retain(|&timestamp| timestamp != refused);
        assert_eq!(frames, timestamps);
    }

    #[test]
    fn a_short_stall_does_not_move_the_schedule() {
        let steady = arrivals(60.0, 1_000);
        let resumed = 10_040_000;
        let stalled: Vec<_> = steady
            .iter()
            .map(|&timestamp| match timestamp {
                10_000_000..10_040_000 => resumed,
                _ => timestamp,
            })
            .collect();
        let after_stall = |frames: Vec<i64>| -> Vec<i64> {
            frames
                .into_iter()
                .filter(|&timestamp| timestamp > resumed + 100_000)
                .collect()
        };
        assert_eq!(
            after_stall(kept(30, &stalled)),
            after_stall(every_second(&steady))
        );
    }

    #[test]
    fn jitter_does_not_select_between_frames_of_a_drifting_double_rate_source() {
        let frames = kept(30, &arrivals(59.94, 1_000));
        let short_gaps = frames
            .windows(2)
            .filter(|pair| pair[1] - pair[0] < 25_000)
            .count();
        assert!(short_gaps <= 4, "{short_gaps} short gaps");
    }

    #[test]
    fn does_not_drift_when_the_interval_is_not_a_whole_microsecond() {
        let hours = 10;
        let mut pacer = FramePacer::new(30);
        for index in 0..hours * 3_600 * 60 {
            let timestamp = index * i64::from(RecordingClock::MICROSECONDS) / 60;
            assert_eq!(pacer.accept(timestamp), index % 2 == 0, "frame {index}");
        }
    }

    #[test]
    fn a_stall_does_not_admit_a_burst_of_nearly_simultaneous_frames() {
        assert_eq!(
            kept(30, &[0, 75_000, 75_001, 75_002, 100_000, 133_333]),
            [0, 75_000, 100_000, 133_333]
        );
    }

    #[test]
    fn refuses_repeated_and_earlier_timestamps() {
        assert_eq!(
            kept(30, &[0, 0, -1, 75_000, 75_000, 74_999, 100_000]),
            [0, 75_000, 100_000]
        );
    }

    #[test]
    fn starts_a_new_schedule_after_a_long_pause() {
        let resumed = 5_012_345;
        let timestamps = [0, 16_667, 33_333, 50_000].map(|elapsed| resumed + elapsed);
        assert_eq!(
            kept(30, &[&[0], timestamps.as_slice()].concat()),
            [0, resumed, resumed + 33_333]
        );
    }

    #[test]
    fn timestamps_start_at_the_first_frame() {
        let clock = RecordingClock::starting_at(5_000_000_000);
        assert_eq!(clock.microseconds_at(5_000_000_000), 0);
        assert_eq!(clock.microseconds_at(5_033_333_333), 33_333);
        assert_eq!(clock.microseconds_at(4_000_000_000), 0);
        assert_eq!(clock.offset_ns(4_999_000_000), -1_000_000);
    }
}
