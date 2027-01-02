//! Run after tools/wpt/mse.py with WPT_ROOT set to its pinned checkout.
mod common;
use std::{
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
};
use vibecast_mse::{Presentation, TimeRange, WebmCodec};

fn packets(data: &[u8]) -> String {
    let mut child = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "pipe",
            "-select_streams",
            "v",
            "-show_frames",
            "-show_packets",
            "-show_data_hash",
            "sha256",
            "-show_entries",
            "packet=pts_time,data_hash:frame=pts_time,width,height,key_frame",
            "-of",
            "compact",
            "pipe:0",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut pipe = child.stdin.take().unwrap();
    let result = std::thread::scope(|scope| {
        scope.spawn(move || pipe.write_all(data).unwrap());
        child.wait_with_output().unwrap()
    });
    assert!(
        result.status.success() && result.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap()
}

fn single_period(source: &Presentation, kind: &str) -> Vec<u8> {
    let mut bytes = source.read(&format!("{kind}.mp4")).unwrap().0.to_vec();
    let mpd = source.read(source.entry()).unwrap().0;
    let doc = roxmltree::Document::parse(std::str::from_utf8(&mpd).unwrap()).unwrap();
    let rep = doc
        .descendants()
        .find(|n| n.has_tag_name("Representation") && n.attribute("id") == Some(kind))
        .unwrap();
    for segment in rep.descendants().filter(|n| n.has_tag_name("S")) {
        let time = segment.attribute("t").unwrap();
        bytes.extend_from_slice(&source.read(&format!("{kind}-{time}.m4s")).unwrap().0);
    }
    bytes
}

#[test]
#[ignore = "requires WPT_ROOT and ffprobe"]
fn preserves_webm_video_samples() {
    let dir = PathBuf::from(std::env::var_os("WPT_ROOT").unwrap()).join("media-source/webm");
    for (name, codec) in [
        ("test-v-128k-320x240-24fps-8kfr.webm", WebmCodec::Vp8),
        ("test-vp9.webm", WebmCodec::Vp9),
    ] {
        let data = std::fs::read(dir.join(name)).unwrap();
        let source = Presentation::default();
        for (index, chunk) in data.chunks(37).enumerate() {
            source
                .append_webm(
                    codec,
                    chunk,
                    TimeRange {
                        start: 0.,
                        end: f64::INFINITY,
                    },
                )
                .unwrap_or_else(|| panic!("{name} at {}", index * 37));
        }
        let duration = source.end().unwrap();
        assert!((duration - 2.).abs() < 0.01, "{name}: {duration}");
        let bytes = single_period(&source, "video");
        let original = packets(&data);
        let converted = packets(&bytes);
        assert_eq!(original.matches("frame|").count(), 48);
        for (expected, actual) in original.lines().zip(converted.lines()) {
            assert_eq!(expected, actual, "{name}")
        }
        assert_eq!(converted.lines().count(), original.lines().count());
        source.remove_track("video");
        assert_eq!(source.retained_bytes(), 0);
    }
}

#[test]
fn webm_aborts_and_invalid_lengths_release_partial_input() {
    let source = Presentation::default();
    let append = |data: &[u8]| {
        source.append_webm(
            WebmCodec::Vp9,
            data,
            TimeRange {
                start: 0.,
                end: f64::INFINITY,
            },
        )
    };
    append(&[0x1a, 0x45]).unwrap();
    assert_eq!(source.retained_bytes(), 2);
    source.abort("video");
    assert_eq!(source.retained_bytes(), 0);
    for invalid in [
        &[0][..],
        &[0x1a, 0x45, 0xdf, 0xa3, 0],
        &[0x1f, 0x43, 0xb6, 0x75, 0xff],
        &[0x1f, 0x43, 0xb6, 0x75, 0x14, 0, 0, 0],
    ] {
        assert!(append(invalid).is_none());
        assert_eq!(source.retained_bytes(), 0);
    }
}

#[test]
#[ignore = "requires WPT_ROOT"]
fn webm_sniffs_each_initialization_within_player_capabilities() {
    let dir = PathBuf::from(std::env::var_os("WPT_ROOT").unwrap()).join("media-source/webm");
    let source = Presentation::default();
    let window = TimeRange {
        start: 0.,
        end: f64::INFINITY,
    };
    assert!(source.set_sequence("video", true));
    for (name, unsupported) in [
        ("test-v-128k-320x240-24fps-8kfr.webm", WebmCodec::Vp9),
        ("test-vp9.webm", WebmCodec::Vp8),
    ] {
        let data = std::fs::read(dir.join(name)).unwrap();
        let restricted = Presentation::default();
        assert!(restricted.append_webm(unsupported, &data, window).is_none());
        assert_eq!(restricted.retained_bytes(), 0);
        source
            .append_webm(WebmCodec::Vp8OrVp9, &data, window)
            .unwrap();
    }
    let duration = source.end().unwrap();
    assert!((duration - 4.).abs() < 0.01, "{duration}");
    let mpd = source.read(source.entry()).unwrap().0;
    let xml = std::str::from_utf8(&mpd).unwrap();
    assert_eq!(xml.matches("<Period ").count(), 2, "{xml}");
    assert!(xml.contains("vp08.") && xml.contains("vp09."), "{xml}");
}

#[test]
#[ignore = "requires WPT_ROOT"]
fn overlap_across_webm_codecs_keeps_the_preceding_frame_until_the_cut() {
    let dir = PathBuf::from(std::env::var_os("WPT_ROOT").unwrap()).join("media-source/webm");
    let vp8 = std::fs::read(dir.join("test-v-128k-320x240-24fps-8kfr.webm")).unwrap();
    let vp9 = std::fs::read(dir.join("test-vp9.webm")).unwrap();
    let source = Presentation::default();
    let window = TimeRange {
        start: 0.,
        end: f64::INFINITY,
    };
    for (offset, data) in [
        (0., &vp8),
        (0.5, &vp9),
        (1., &vp9),
        (1.5, &vp8),
        (1.3, &vp8),
    ] {
        assert!(source.set_timestamp_offset("video", offset));
        source
            .append_webm(WebmCodec::Vp8OrVp9, data, window)
            .unwrap_or_else(|| panic!("append at {offset}"));
    }
    let ranges = source.buffered().unwrap();
    assert_eq!(ranges.len(), 1);
    assert!((ranges[0].end - 3.3).abs() < 0.01);
}

#[test]
#[ignore = "requires WPT_ROOT and ffprobe"]
fn video_replacement_shortens_display_without_changing_coded_samples() {
    let path = PathBuf::from(std::env::var_os("WPT_ROOT").unwrap())
        .join("media-source/webm/test-v-128k-320x240-24fps-8kfr.webm");
    let data = std::fs::read(path).unwrap();
    let source = Presentation::default();
    let window = TimeRange {
        start: 0.,
        end: f64::INFINITY,
    };
    for offset in [0., 1.3] {
        assert!(source.set_timestamp_offset("video", offset));
        source.append_webm(WebmCodec::Vp8, &data, window).unwrap();
    }
    source.end().unwrap();
    let output = packets(&single_period(&source, "video"));
    let input = packets(&data);
    let hashes = |text: &str| {
        text.lines()
            .filter_map(|line| {
                line.split_once("data_hash=")
                    .map(|(_, hash)| hash.to_owned())
            })
            .collect::<Vec<_>>()
    };
    let original = hashes(&input);
    // 24 fps leaves 32 frames starting before 1.3s, then a complete replay.
    assert_eq!(output.matches("frame|").count(), 32 + 48);
    assert_eq!(hashes(&output), [&original[..32], &original[..]].concat());
    assert!(output.contains("frame|key_frame=1|pts_time=1.300000"));
}

fn verify_opus(input: &[u8], channels: usize) {
    let source = Presentation::default();
    let window = TimeRange {
        start: 0.,
        end: f64::INFINITY,
    };
    for (index, chunk) in input.chunks(137).enumerate() {
        source
            .append_webm(WebmCodec::Opus, chunk, window)
            .unwrap_or_else(|| panic!("chunk {index}"));
    }
    let duration = source.end().unwrap();
    let expected = common::pcm("webm", input);
    assert_eq!(
        (duration * 48000.).round() as usize,
        expected.len() / (4 * channels)
    );
    let actual = common::pcm("mp4", &single_period(&source, "audio"));
    // A raw MP4 decode may include the final packet's padding beyond the DASH end.
    assert!(
        actual.starts_with(&expected),
        "decoded {} expected {}",
        actual.len(),
        expected.len()
    );
    source.remove_track("audio");
    assert_eq!(source.retained_bytes(), 0);
}

#[test]
#[ignore = "requires WPT_ROOT and ffmpeg"]
fn opus_preserves_wpt_samples_and_end_padding() {
    let path = PathBuf::from(std::env::var_os("WPT_ROOT").unwrap())
        .join("media-source/webm/test-a-1s.webm");
    verify_opus(&std::fs::read(path).unwrap(), 1);
}

#[test]
#[ignore = "requires ffmpeg with libopus"]
fn opus_keeps_sample_clock_across_clusters() {
    for ms in ["10", "20", "40"] {
        let result = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=523:sample_rate=48000",
                "-t",
                "1.231",
                "-ac",
                "2",
                "-c:a",
                "libopus",
                "-frame_duration",
                ms,
                "-cluster_time_limit",
                "143",
                "-f",
                "webm",
                "pipe:1",
            ])
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        verify_opus(&result.stdout, 2);
    }
}

#[test]
#[ignore = "requires WPT_ROOT and ffmpeg"]
fn adjacent_opus_clips_each_apply_their_own_pre_skip() {
    let path = PathBuf::from(std::env::var_os("WPT_ROOT").unwrap())
        .join("media-source/webm/test-a-1s.webm");
    let input = std::fs::read(path).unwrap();
    let expected = common::pcm("webm", &input);
    let samples = expected.len() / 4;
    let source = Presentation::default();
    let window = TimeRange {
        start: 0.,
        end: f64::INFINITY,
    };
    for i in 0..2 {
        assert!(source.set_timestamp_offset("audio", (i * samples) as f64 / 48000.));
        source.append_webm(WebmCodec::Opus, &input, window).unwrap();
    }
    assert_eq!(source.end().unwrap(), (2 * samples) as f64 / 48000.);
    let mpd = source.read(source.entry()).unwrap().0;
    let doc = roxmltree::Document::parse(std::str::from_utf8(&mpd).unwrap()).unwrap();
    let mut total = 0;
    for template in doc
        .descendants()
        .filter(|n| n.has_tag_name("SegmentTemplate"))
    {
        let mut bytes = source
            .read(template.attribute("initialization").unwrap())
            .unwrap()
            .0
            .to_vec();
        let offset: usize = template
            .attribute("presentationTimeOffset")
            .unwrap()
            .parse()
            .unwrap();
        let mut tick = offset;
        for segment in template.descendants().filter(|n| n.has_tag_name("S")) {
            let time = segment.attribute("t").unwrap();
            assert_eq!(time, tick.to_string());
            tick += segment.attribute("d").unwrap().parse::<usize>().unwrap();
            let url = template.attribute("media").unwrap().replace("$Time$", time);
            bytes.extend_from_slice(&source.read(&url).unwrap().0);
        }
        let decoded = common::pcm("mp4", &bytes);
        assert!(
            decoded.starts_with(&expected),
            "offset {offset} decoded {} bytes",
            decoded.len()
        );
        assert_eq!(tick - offset, samples);
        total += tick - offset;
    }
    assert_eq!(total, 2 * samples);
}

#[test]
#[ignore = "requires ffmpeg with libopus and libvpx, and ffprobe"]
fn multiplexed_webm_keeps_track_packets_and_shared_timing() {
    for (encoder, first, second, codec) in [
        ("libvpx", "0:v", "1:a", WebmCodec::Vp8Opus),
        ("libvpx-vp9", "1:a", "0:v", WebmCodec::Vp9Opus),
    ] {
        let input = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc2=size=128x72:rate=25",
                "-f",
                "lavfi",
                "-i",
                "sine=sample_rate=48000",
                "-map",
                first,
                "-map",
                second,
                "-t",
                "1.24",
                "-c:v",
                encoder,
                "-lag-in-frames",
                "0",
                "-g",
                "10",
                "-c:a",
                "libopus",
                "-f",
                "webm",
                "pipe:1",
            ])
            .output()
            .unwrap();
        assert!(
            input.status.success(),
            "{}",
            String::from_utf8_lossy(&input.stderr)
        );
        let input = input.stdout;
        let window = TimeRange {
            start: 0.,
            end: f64::INFINITY,
        };
        let source = Presentation::default();
        for rejected in [
            WebmCodec::Opus,
            WebmCodec::Vp8OrVp9,
            if encoder == "libvpx" {
                WebmCodec::Vp9Opus
            } else {
                WebmCodec::Vp8Opus
            },
        ] {
            let other = Presentation::default();
            assert!(other.append_webm(rejected, &input, window).is_none());
            assert_eq!(other.retained_bytes(), 0);
        }
        // A Cluster carrying just one track must not publish half a segment.
        let cluster = input
            .windows(4)
            .position(|w| w == [0x1f, 0x43, 0xb6, 0x75])
            .unwrap();
        let broken = Presentation::default();
        broken
            .append_webm(codec, &input[..cluster], window)
            .unwrap();
        let header_bytes = broken.retained_bytes();
        let video = if first == "0:v" { 0x81 } else { 0x82 };
        let incomplete = [
            0x1f, 0x43, 0xb6, 0x75, 0x8a, 0xe7, 0x81, 0, 0xa3, 0x85, video, 0, 0, 0x80, 0x80,
        ];
        assert!(broken.append_webm(codec, &incomplete, window).is_none());
        assert_eq!(broken.retained_bytes(), header_bytes);
        assert!(broken.ranges("video").is_empty() && broken.ranges("audio").is_empty());
        broken
            .append_webm(codec, &input[cluster..], window)
            .unwrap();
        assert_eq!(broken.ranges("audio"), [0., 1.24]);
        assert!(broken.reset());
        assert_eq!(broken.retained_bytes(), header_bytes);
        broken
            .append_webm(codec, &input[cluster..cluster + 9], window)
            .unwrap();
        assert!(!broken.set_timestamp_offset("mux", 1.));
        broken.abort("mux");
        assert!(broken.set_timestamp_offset("mux", 1.));
        broken
            .append_webm(codec, &input[cluster..], window)
            .unwrap();
        assert_eq!(broken.ranges("audio"), [1., 2.24]);
        broken.change_type("mux");
        assert!(broken
            .append_webm(codec, &input[cluster..], window)
            .is_none());
        broken.remove_track("mux");
        assert_eq!(broken.retained_bytes(), 0);
        source.append_webm(codec, &input[..8], window).unwrap();
        source.abort("mux");
        assert_eq!(source.retained_bytes(), 0);
        for (i, chunk) in input.chunks(109).enumerate() {
            source
                .append_webm(codec, chunk, window)
                .unwrap_or_else(|| panic!("{encoder} chunk {i}"));
        }
        assert_eq!(source.ranges("audio"), [0., 1.24]);
        assert_eq!(source.ranges("video").len(), 2);
        source.end().unwrap();
        let video = packets(&single_period(&source, "video"));
        let original = packets(&input);
        assert_eq!(video.matches("frame|").count(), 31);
        for (a, b) in original.lines().zip(video.lines()) {
            assert_eq!(a, b);
        }
        assert_eq!(video.lines().count(), original.lines().count());
        let audio = common::pcm("mp4", &single_period(&source, "audio"));
        let original = common::pcm("webm", &input);
        assert!(audio.starts_with(&original));
        source.remove_track("mux");
        assert_eq!(source.retained_bytes(), 0);
    }
}
