mod common;
use std::process::Command;
use vibecast_mse::{Presentation, TimeRange};
const WINDOW: TimeRange = TimeRange {
    start: 0.,
    end: f64::INFINITY,
};
fn source() -> Presentation {
    let source = Presentation::default();
    assert!(source.set_sequence("audio", true));
    source
}
fn published(source: &Presentation) -> Vec<u8> {
    let mpd = source.read(source.entry()).unwrap().0;
    let doc = roxmltree::Document::parse(std::str::from_utf8(&mpd).unwrap()).unwrap();
    let mut bytes = source.read("audio.mp4").unwrap().0.to_vec();
    let mut tick = 0u64;
    for segment in doc.descendants().filter(|n| n.has_tag_name("S")) {
        let time = segment.attribute("t").unwrap();
        assert_eq!(time, tick.to_string());
        tick += segment.attribute("d").unwrap().parse::<u64>().unwrap();
        bytes.extend_from_slice(&source.read(&format!("audio-{time}.m4s")).unwrap().0);
    }
    bytes
}

#[test]
#[ignore = "requires ffmpeg with libmp3lame"]
fn layer_three_keeps_compressed_frames_across_split_appends() {
    for (rate, channels) in [(44100, 2), (22050, 1), (11025, 1)] {
        let output = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                &format!("sine=sample_rate={rate}"),
                "-t",
                "1.24",
                "-ac",
                &channels.to_string(),
                "-c:a",
                "libmp3lame",
                "-q:a",
                "4",
                "-f",
                "mp3",
                "pipe:1",
            ])
            .output()
            .unwrap();
        assert!(output.status.success());
        let source = source();
        for part in output.stdout.chunks(193) {
            source.append_mp3(part, WINDOW).unwrap();
        }
        let duration = source.end().unwrap();
        let bytes = published(&source);
        let original = common::pcm("mp3", &output.stdout);
        let decoded = common::pcm("mov", &bytes);
        assert_eq!(decoded.len(), original.len());
        assert!(decoded == original);
        assert_eq!(
            (duration * rate as f64).round() as usize * 4 * channels,
            decoded.len()
        );
        source.remove_track("audio");
        assert_eq!(source.retained_bytes(), 0);
    }
}

#[test]
#[ignore = "requires WPT_ROOT"]
fn xing_and_metadata_do_not_advance_the_clock() {
    let input = std::fs::read(
        std::path::PathBuf::from(std::env::var_os("WPT_ROOT").unwrap())
            .join("media-source/mp3/sound_5.mp3"),
    )
    .unwrap();
    let source = source();
    for _ in 0..2 {
        source
            .append_mp3(b"ID3\x04\0\0\0\0\0\x02ab", WINDOW)
            .unwrap();
        for part in input.chunks(300) {
            source.append_mp3(part, WINDOW).unwrap();
        }
    }
    assert_eq!(source.end(), Some(2. * 194. * 576. / 22050.));
    assert!(published(&source).len() > input.len() * 2);
}

#[test]
#[ignore = "requires WPT_ROOT"]
fn overlap_replaces_mp3_across_frame_boundaries() {
    let input = std::fs::read(
        std::path::PathBuf::from(std::env::var_os("WPT_ROOT").unwrap())
            .join("media-source/mp3/sound_5.mp3"),
    )
    .unwrap();
    let source = source();
    for time in [0., 0.5, 1., 1.5, 1.3] {
        assert!(source.set_timestamp_offset("audio", time));
        assert!(source.append_mp3(&input, WINDOW).is_some(), "at {time}");
    }
    assert!(source.remove("audio", 2., f64::INFINITY));
    let end = source.end().unwrap();
    assert!((2.0..2.0 + 576. / 22050.).contains(&end));
    assert_eq!(source.ranges("audio"), [0., end]);
    assert!(!published(&source).is_empty());
}

#[test]
fn partial_metadata_does_not_lock_timing_but_partial_audio_does() {
    // MPEG-1 Layer III, 128 kbit/s, 44.1 kHz, no padding.
    let mut frame = [0u8; 417];
    frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0xc0]);
    let source = source();
    source.append_mp3(&frame, WINDOW).unwrap();
    source
        .append_mp3(b"ID3\x04\x00\x00\x00\x00\x00\x02a", WINDOW)
        .unwrap();
    assert!(source.set_timestamp_offset("audio", 1.));
    source.append_mp3(b"b", WINDOW).unwrap();
    source.append_mp3(&frame[..80], WINDOW).unwrap();
    assert!(!source.set_timestamp_offset("audio", 2.));
    source.append_mp3(&frame[80..], WINDOW).unwrap();
    assert_eq!(
        source.ranges("audio"),
        [0., 1152. / 44100., 1., (44100. + 1152.) / 44100.]
    );
    let retained = source.retained_bytes();
    source.append_mp3(&frame[..200], WINDOW).unwrap();
    source.abort("audio");
    assert_eq!(source.retained_bytes(), retained);
    for header in [
        [0xff, 0xfb, 0x00, 0],
        [0xff, 0xfb, 0x9c, 0],
        [0xff, 0xf9, 0x90, 0],
        [0, 0, 0, 0],
    ] {
        frame[..4].copy_from_slice(&header);
        assert!(source.append_mp3(&frame, WINDOW).is_none());
        assert_eq!(source.retained_bytes(), retained);
    }
}
