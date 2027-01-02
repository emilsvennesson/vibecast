//! Run after tools/wpt/mse.py with WPT_ROOT set to its pinned checkout.
use std::{
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
};
use vibecast_mse::{Presentation, TimeRange, WebmVideo};

fn packets(data: &[u8]) -> String {
    let mut child = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "pipe",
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
    child.stdin.take().unwrap().write_all(data).unwrap();
    let result = child.wait_with_output().unwrap();
    assert!(
        result.status.success() && result.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap()
}

fn single_period_video(source: &Presentation) -> Vec<u8> {
    let mut bytes = source.read("video.mp4").unwrap().0.to_vec();
    let mpd = source.read(source.entry()).unwrap().0;
    let xml = std::str::from_utf8(&mpd).unwrap();
    for segment in xml.split("<S t=\"").skip(1) {
        let time = segment.split('"').next().unwrap();
        bytes.extend_from_slice(&source.read(&format!("video-{time}.m4s")).unwrap().0);
    }
    bytes
}

#[test]
#[ignore = "requires WPT_ROOT and ffprobe"]
fn preserves_webm_video_samples() {
    let dir = PathBuf::from(std::env::var_os("WPT_ROOT").unwrap()).join("media-source/webm");
    for (name, codec) in [
        ("test-v-128k-320x240-24fps-8kfr.webm", WebmVideo::Vp8),
        ("test-vp9.webm", WebmVideo::Vp9),
    ] {
        let data = std::fs::read(dir.join(name)).unwrap();
        let source = Presentation::default();
        for (index, chunk) in data.chunks(37).enumerate() {
            source
                .append_webm_video(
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
        let bytes = single_period_video(&source);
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
        source.append_webm_video(
            WebmVideo::Vp9,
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
        ("test-v-128k-320x240-24fps-8kfr.webm", WebmVideo::Vp9),
        ("test-vp9.webm", WebmVideo::Vp8),
    ] {
        let data = std::fs::read(dir.join(name)).unwrap();
        let restricted = Presentation::default();
        assert!(restricted
            .append_webm_video(unsupported, &data, window)
            .is_none());
        assert_eq!(restricted.retained_bytes(), 0);
        source
            .append_webm_video(WebmVideo::Vp8OrVp9, &data, window)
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
            .append_webm_video(WebmVideo::Vp8OrVp9, data, window)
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
        source
            .append_webm_video(WebmVideo::Vp8, &data, window)
            .unwrap();
    }
    source.end().unwrap();
    let output = packets(&single_period_video(&source));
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
