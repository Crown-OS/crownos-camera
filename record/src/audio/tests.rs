use std::ops::Range;

use crownos_camera_frame::{FramePixels, MemoryFrame, PixelFormat, VideoFrame};
use crownos_config::schema::{RecordingQuality, VideoCodec, VideoContainer};

use super::*;
use crate::{Recorder, Recording, VideoSettings};

const MILLISECOND: i128 = 1_000_000;
const BLOCK_SAMPLES: usize = 480;
const BLOCK_NS: i128 = 10 * MILLISECOND;
const SAMPLES_PER_MILLISECOND: i64 = 48;
const TOLERANCE: i64 = 5 * SAMPLES_PER_MILLISECOND;

#[derive(Default)]
struct Packets(Vec<Packet>);

impl PacketSink for Packets {
    fn video(&mut self, _: Packet) -> Result<(), RecordError> {
        Ok(())
    }

    fn audio(&mut self, packet: Packet) -> Result<(), RecordError> {
        self.0.push(packet);
        Ok(())
    }
}

impl Packets {
    fn times(&self) -> Vec<i64> {
        self.0.iter().filter_map(Packet::pts).collect()
    }

    fn payloads(&self) -> Vec<&[u8]> {
        self.0.iter().filter_map(Packet::data).collect()
    }

    fn last_time(&self) -> i64 {
        self.times().last().copied().unwrap_or(i64::MIN)
    }
}

fn tone(samples: usize, channels: usize) -> Vec<f32> {
    (0..samples)
        .flat_map(|index| std::iter::repeat_n((index as f32 * 0.06).sin() * 0.5, channels))
        .collect()
}

/// Pushes one 10 ms block of tone at each offset, then finishes the track.
fn record(offsets: impl IntoIterator<Item = i128>) -> Result<(AudioTrack, Packets), RecordError> {
    let mut track = AudioTrack::open(Channels::Mono)?;
    let mut packets = Packets::default();
    let block = tone(BLOCK_SAMPLES, 1);
    for offset_ns in offsets {
        track.push(&block, offset_ns, &mut packets)?;
    }
    track.finish(&mut packets)?;
    Ok((track, packets))
}

fn blocks_from(start_ms: i128, count: i128) -> impl Iterator<Item = i128> {
    (0..count).map(move |index| start_ms * MILLISECOND + index * BLOCK_NS)
}

/// Where the decoded track is audible, in samples from the start of the recording.
fn audible(track: &AudioTrack, packets: &Packets) -> Result<Vec<Range<i64>>, RecordError> {
    let parameters = codec::Parameters::from(&track.encoder);
    let mut decoder = codec::Context::from_parameters(parameters)?
        .decoder()
        .audio()?;
    decoder.set_packet_time_base(Rational(1, SAMPLE_RATE as i32));
    let mut ranges: Vec<Range<i64>> = Vec::new();
    let mut decoded = frame::Audio::empty();
    for packet in &packets.0 {
        decoder.send_packet(packet)?;
        while decoder.receive_frame(&mut decoded).is_ok() {
            let start = decoded.pts().unwrap_or_default();
            let loud = (start..)
                .zip(decoded.plane::<f32>(0))
                .filter(|(_, sample)| sample.abs() > 0.1);
            for (position, _) in loud {
                match ranges.last_mut() {
                    Some(range) if position - range.end < TOLERANCE => range.end = position + 1,
                    _ => ranges.push(position..position + 1),
                }
            }
        }
    }
    Ok(ranges)
}

fn assert_audible_ms(ranges: &[Range<i64>], expected: &[(i64, i64)]) {
    let close = |actual: i64, expected_ms: i64| {
        (actual - expected_ms * SAMPLES_PER_MILLISECOND).abs() <= TOLERANCE
    };
    let matches = ranges.len() == expected.len()
        && ranges
            .iter()
            .zip(expected)
            .all(|(range, wanted)| close(range.start, wanted.0) && close(range.end, wanted.1));
    assert!(matches, "audible {ranges:?}, expected {expected:?} ms");
}

fn assert_contiguous(packets: &Packets) {
    assert!(
        packets
            .times()
            .windows(2)
            .all(|pair| pair[1] - pair[0] == 960)
    );
}

#[test]
fn sound_from_before_the_first_frame_is_dropped() -> Result<(), RecordError> {
    let (track, packets) = record(blocks_from(-1_005, 200))?;
    assert_eq!(packets.times().first(), Some(&-312));
    assert_contiguous(&packets);
    assert_audible_ms(&audible(&track, &packets)?, &[(0, 995)]);
    Ok(())
}

#[test]
fn sound_that_starts_late_keeps_its_offset() -> Result<(), RecordError> {
    let (track, packets) = record(blocks_from(250, 50))?;
    assert_eq!(packets.times().first(), Some(&(12_000 - 312)));
    assert_contiguous(&packets);
    assert_audible_ms(&audible(&track, &packets)?, &[(250, 750)]);
    Ok(())
}

#[test]
fn sound_after_a_gap_keeps_its_time() -> Result<(), RecordError> {
    let (track, packets) = record(blocks_from(0, 100).chain(blocks_from(4_000, 100)))?;
    let last_block = 4_980 * SAMPLES_PER_MILLISECOND;
    assert!((packets.last_time() - last_block).abs() <= 960);
    assert_contiguous(&packets);
    assert_audible_ms(&audible(&track, &packets)?, &[(0, 1_000), (4_000, 5_000)]);
    Ok(())
}

#[test]
fn a_gap_after_a_partial_frame_keeps_both_sides_in_time() -> Result<(), RecordError> {
    for gap_ms in [25, 333, 2_007] {
        let resumed = 110 + gap_ms;
        let offsets = blocks_from(0, 11).chain(blocks_from(resumed, 11));
        let (track, packets) = record(offsets)?;
        assert_contiguous(&packets);
        let resumed = resumed as i64;
        let expected = [(0, 110), (resumed, resumed + 110)];
        assert_audible_ms(&audible(&track, &packets)?, &expected);
    }
    Ok(())
}

#[test]
fn a_gap_finishes_an_incomplete_stereo_pair() -> Result<(), RecordError> {
    let mut track = AudioTrack::open(Channels::Stereo)?;
    let mut packets = Packets::default();
    track.push(&[0.5], 0, &mut packets)?;
    let resume = i64::from(SAMPLE_RATE) * 2 + 1;
    track.push(&[0.25, 0.75], duration_ns(resume), &mut packets)?;
    assert_eq!(track.position, Some(resume - 1));
    assert_eq!(track.pending, [0., 0., 0.25, 0.75]);
    track.finish(&mut packets)
}

#[test]
fn an_empty_block_does_not_advance_the_soundtrack() -> Result<(), RecordError> {
    let mut track = AudioTrack::open(Channels::Mono)?;
    let mut packets = Packets::default();
    track.push(&[0.25], 0, &mut packets)?;
    track.push(&[], NANOSECONDS, &mut packets)?;
    track.push(&[0.5], duration_ns(1), &mut packets)?;
    assert!(packets.0.is_empty());
    assert_eq!(track.pending, [0.25, 0.5]);
    track.finish(&mut packets)
}

#[test]
fn jitter_does_not_change_the_track() -> Result<(), RecordError> {
    let (_, steady) = record(blocks_from(0, 500))?;
    let jitter_ms = [0, 7, -6, 3, -9, 9, -2, 5, 0, -7];
    let jittered = blocks_from(0, 500)
        .zip(jitter_ms.into_iter().cycle())
        .map(|(offset_ns, jitter_ms)| offset_ns + jitter_ms * MILLISECOND);
    let (_, shaken) = record(jittered)?;
    assert_eq!(shaken.times(), steady.times());
    assert_eq!(shaken.payloads(), steady.payloads());
    Ok(())
}

#[test]
fn clock_drift_adds_no_silence() -> Result<(), RecordError> {
    const BLOCKS: i64 = 30_000;
    for drift_ns_per_block in [-1_000, 1_000] {
        let offsets = (0..i128::from(BLOCKS)).map(|index| index * (BLOCK_NS + drift_ns_per_block));
        let (track, packets) = record(offsets)?;
        assert_contiguous(&packets);
        assert_eq!(track.position, Some(BLOCKS * BLOCK_SAMPLES as i64));
    }
    Ok(())
}

#[test]
fn small_losses_do_not_add_up() -> Result<(), RecordError> {
    let captured = blocks_from(0, 6_000).enumerate();
    let kept = captured.filter_map(|(index, offset_ns)| (index % 200 != 7).then_some(offset_ns));
    let (track, _) = record(kept)?;
    let missing = 60_000 * SAMPLES_PER_MILLISECOND - track.position.unwrap_or_default();
    assert!(
        missing.abs() <= 30 * SAMPLES_PER_MILLISECOND,
        "{missing} samples early"
    );
    Ok(())
}

#[test]
fn late_timestamps_shift_the_track_at_most_once() -> Result<(), RecordError> {
    let late = blocks_from(0, 1_000).enumerate().map(|(index, offset_ns)| {
        let delayed = index % 100 == 50;
        offset_ns + if delayed { 30 * MILLISECOND } else { 0 }
    });
    let (track, _) = record(late)?;
    let added = track.position.unwrap_or_default() - 10_000 * SAMPLES_PER_MILLISECOND;
    assert!(
        (0..=40 * SAMPLES_PER_MILLISECOND).contains(&added),
        "{added} samples added"
    );
    Ok(())
}

#[test]
fn a_missing_timestamp_does_not_change_the_track() -> Result<(), RecordError> {
    let (_, steady) = record(blocks_from(0, 200))?;
    let offsets = blocks_from(0, 200).enumerate().map(|(index, offset_ns)| {
        if index == 100 {
            -3_600_000 * MILLISECOND
        } else {
            offset_ns
        }
    });
    let (_, packets) = record(offsets)?;
    assert_eq!(packets.times(), steady.times());
    assert_eq!(packets.payloads(), steady.payloads());
    Ok(())
}

#[test]
fn a_very_long_gap_costs_a_bounded_amount_of_silence() -> Result<(), RecordError> {
    const HOUR_MS: i64 = 3_600_000;
    let mut track = AudioTrack::open(Channels::Stereo)?;
    let mut packets = Packets::default();
    let block = tone(BLOCK_SAMPLES, 2);
    let capacity = track.pending.capacity();
    for offset_ns in blocks_from(0, 11).chain(blocks_from(HOUR_MS.into(), 11)) {
        track.push(&block, offset_ns, &mut packets)?;
    }
    assert_eq!(track.pending.capacity(), capacity);
    track.finish(&mut packets)?;
    assert!(packets.0.len() <= 520, "{} packets", packets.0.len());
    assert!(
        packets
            .times()
            .is_sorted_by(|earlier, later| earlier < later)
    );
    let expected = [(0, 110), (HOUR_MS, HOUR_MS + 110)];
    assert_audible_ms(&audible(&track, &packets)?, &expected);
    Ok(())
}

#[test]
fn a_recording_keeps_its_sound_in_time_after_a_pause() -> Result<(), RecordError> {
    for resumed_ms in [4_000, 20_000] {
        check_recording(resumed_ms)?;
    }
    Ok(())
}

fn check_recording(resumed_ms: u64) -> Result<(), RecordError> {
    const START_NS: u64 = 1_000_000_000;
    let directory = tempfile::tempdir()?;
    let recording = Recording {
        path: directory.path().join("gap.mp4"),
        container: VideoContainer::Mp4,
        video: VideoSettings {
            codec: VideoCodec::H264,
            quality: RecordingQuality::Low,
            frames_per_second: 30,
        },
        audio: Some(Channels::Mono),
    };
    let pixels = vec![200; 64 * 48 * 4];
    let frame_at = |milliseconds: u64| VideoFrame {
        pixels: FramePixels::Memory(MemoryFrame {
            bytes: &pixels,
            width: 64,
            height: 48,
            stride: 64 * 4,
            format: PixelFormat::Rgba,
        }),
        slot: 0,
        captured_at_ns: START_NS + milliseconds * 1_000_000,
    };
    let block = tone(BLOCK_SAMPLES, 1);
    let mut recorder = Recorder::start(&recording, &frame_at(0))?;
    for milliseconds in (0..1_000).chain(resumed_ms..resumed_ms + 1_000).step_by(10) {
        if milliseconds % 40 == 0 {
            recorder.video(&frame_at(milliseconds))?;
        }
        recorder.audio(&block, START_NS + milliseconds * 1_000_000)?;
    }
    let written = recorder.finish()?;

    let mut ends = [0.0_f64; 2];
    let mut input = ffmpeg_next::format::input(&written)?;
    for (stream, packet) in input.packets() {
        let end = packet.pts().unwrap_or_default() + packet.duration();
        let seconds = end as f64 * f64::from(stream.time_base());
        ends[stream.index()] = ends[stream.index()].max(seconds);
    }
    let [video, audio] = ends;
    let expected = resumed_ms as f64 / 1_000.0 + 1.0;
    assert!((audio - expected).abs() < 0.03, "sound ends at {audio} s");
    assert!((audio - video).abs() < 0.08, "picture ends at {video} s");
    Ok(())
}
