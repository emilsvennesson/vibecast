//! Run after tools/wpt/mse.py with WPT_ROOT set to its pinned checkout.
mod common;
use std::{
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
};
use vibecast_mse::{Presentation, TimeRange, WebmCodecs};

fn codecs(tokens: &str) -> WebmCodecs {
    WebmCodecs::from_tokens(tokens).unwrap()
}

fn packets(data: &[u8]) -> String {
    stream_packets(data, "v")
}

fn stream_packets(data: &[u8], selector: &str) -> String {
    let mut child = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "pipe",
            "-select_streams",
            selector,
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
        ("test-v-128k-320x240-24fps-8kfr.webm", codecs("vp8")),
        ("test-vp9.webm", codecs("vp9")),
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
            codecs("vp9"),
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
        ("test-v-128k-320x240-24fps-8kfr.webm", codecs("vp9")),
        ("test-vp9.webm", codecs("vp8")),
    ] {
        let data = std::fs::read(dir.join(name)).unwrap();
        let restricted = Presentation::default();
        assert!(restricted.append_webm(unsupported, &data, window).is_none());
        assert_eq!(restricted.retained_bytes(), 0);
        source
            .append_webm(codecs("vp8,vp9"), &data, window)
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
            .append_webm(codecs("vp8,vp9"), data, window)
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
        source.append_webm(codecs("vp8"), &data, window).unwrap();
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
            .append_webm(codecs("opus"), chunk, window)
            .unwrap_or_else(|| panic!("chunk {index}"));
    }
    let duration = source.end().unwrap();
    let expected = common::pcm("webm", input);
    assert_eq!(
        (duration * 48000.).round() as usize,
        expected.len() / (4 * channels)
    );
    let mp4 = single_period(&source, "audio");
    let actual = common::pcm("mp4", &mp4);
    // A raw MP4 decode may include the final packet's padding beyond the DASH end.
    assert!(
        actual.starts_with(&expected),
        "decoded {} expected {}",
        actual.len(),
        expected.len()
    );
    // A receiver may also append the same track directly as fragmented MP4.
    let direct = Presentation::default();
    direct.append("audio", &mp4).unwrap();
    assert_eq!(direct.end(), Some(duration));
    assert!(common::pcm("mp4", &single_period(&direct, "audio")).starts_with(&expected));
    source.remove_track("audio");
    assert_eq!(source.retained_bytes(), 0);
}

#[test]
#[ignore = "requires ffmpeg with libopus"]
fn opus_surround_keeps_channel_mapping_and_rejects_bad_tables() {
    for (i, layout) in ["mono", "stereo", "3.0", "quad", "5.0", "5.1", "6.1", "7.1"]
        .into_iter()
        .enumerate()
    {
        let channels = i + 1;
        let signals = (0..channels)
            .map(|i| format!("0.1*sin(2*PI*{}*t)", 80 + i * 107))
            .collect::<Vec<_>>()
            .join("|");
        let result = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                &format!("aevalsrc={signals}:s=48000:c={layout}"),
                "-t",
                "1.231",
                "-c:a",
                "libopus",
                "-mapping_family",
                "1",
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
        let input = result.stdout;
        verify_opus(&input, channels);
        let head = input.windows(8).position(|w| w == b"OpusHead").unwrap();
        assert_eq!(input[head + 18], 1);
        if channels == 8 {
            verify_opus_chunks(&input, &input[head..head + 21 + channels]);
        }
        if channels == 6 {
            // A legal non-default table must survive both container paths.
            let mut swapped = input.clone();
            swapped.swap(head + 21, head + 23);
            verify_opus(&swapped, channels);
        }
        for (offset, value) in [(18, 255), (19, 0), (20, 9), (21, 254)] {
            let mut bad = input.clone();
            bad[head + offset] = value;
            let source = Presentation::default();
            let window = TimeRange {
                start: 0.,
                end: f64::INFINITY,
            };
            assert!(source.append_webm(codecs("opus"), &bad, window).is_none());
            assert!(source.ranges("audio").is_empty());
        }
    }
}

fn verify_opus_chunks(input: &[u8], description: &[u8]) {
    use symphonia_core::{formats::FormatReader, io::MediaSourceStream};
    use symphonia_format_mkv::MkvReader;
    use vibecast_mse::{ChunkConfig, EncodedChunk};
    let stream = MediaSourceStream::new(Box::new(std::io::Cursor::new(input)), Default::default());
    let mut reader = MkvReader::try_new(stream, Default::default()).unwrap();
    let source = Presentation::default();
    let config = ChunkConfig::OpusHead {
        channels: 8,
        description,
    };
    let skip = u16::from_le_bytes([description[10], description[11]]);
    let expected = common::pcm("webm", input);
    let packets = (expected.len() / (8 * 4) + usize::from(skip)).div_ceil(960);
    for i in 0..packets {
        let packet = reader.next_packet().unwrap().unwrap();
        let chunk = EncodedChunk {
            key: true,
            timestamp_us: i as u64 * 20000,
            duration_us: 20000,
            data: packet.data.to_vec(),
            protection: None,
        };
        source
            .append_encoded(
                config,
                &[chunk],
                TimeRange {
                    start: 0.,
                    end: f64::INFINITY,
                },
            )
            .unwrap();
    }
    // Individual chunks carry no WebM discard padding. Apply pre-skip once.
    let samples = packets * 960 - usize::from(skip);
    assert_eq!(source.end(), Some(samples as f64 / 48000.));
    let decoded = common::pcm("mp4", &single_period(&source, "audio"));
    assert_eq!(decoded.len(), samples * 8 * 4);
    assert!(decoded.starts_with(&expected));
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
        source.append_webm(codecs("opus"), &input, window).unwrap();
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
        ("libvpx", "0:v", "1:a", codecs("vp8,opus")),
        ("libvpx-vp9", "1:a", "0:v", codecs("vp9,opus")),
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
            codecs("opus"),
            codecs("vp8,vp9"),
            if encoder == "libvpx" {
                codecs("vp9,opus")
            } else {
                codecs("vp8,opus")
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

#[test]
#[ignore = "requires WPT_ROOT, ffmpeg and ffprobe"]
fn vorbis_webm_dash_preserves_original_samples() {
    let dir = PathBuf::from(std::env::var_os("WPT_ROOT").unwrap()).join("media-source/webm");
    for (name, tokens) in [
        ("test-a-128k-44100Hz-1ch.webm", "vorbis"),
        (
            "test-av-384k-44100Hz-1ch-320x240-30fps-10kfr.webm",
            "vp8,vorbis",
        ),
        ("test.webm", "vp8,vorbis"),
    ] {
        let input = std::fs::read(dir.join(name)).unwrap();
        let source = Presentation::default();
        for (i, chunk) in input.chunks(201).enumerate() {
            source
                .append_webm(
                    codecs(tokens),
                    chunk,
                    TimeRange {
                        start: 0.,
                        end: f64::INFINITY,
                    },
                )
                .unwrap_or_else(|| panic!("{name} at chunk {i}"));
        }
        source.end().unwrap();
        let mpd = source.read(source.entry()).unwrap().0;
        let xml = std::str::from_utf8(&mpd).unwrap();
        assert!(
            xml.contains("audio/webm") && xml.contains("vorbis"),
            "{xml}"
        );
        let doc = roxmltree::Document::parse(xml).unwrap();
        let template = doc
            .descendants()
            .find(|n| {
                n.has_tag_name("SegmentTemplate")
                    && n.parent().unwrap().attribute("id") == Some("audio")
            })
            .unwrap();
        let bytes = webm_audio(&source, template);
        assert_eq!(stream_packets(&input, "a"), stream_packets(&bytes, "a"));
        let decoded = common::pcm("webm", &bytes);
        let original = common::pcm("webm", &input);
        assert!(
            decoded == original,
            "{name} output {} vs {}",
            decoded.len(),
            original.len()
        );
        source.remove_track(codecs(tokens).kind());
        assert_eq!(source.retained_bytes(), 0);
    }
}

fn webm_audio(source: &Presentation, template: roxmltree::Node<'_, '_>) -> Vec<u8> {
    let (header, mime) = source
        .read(template.attribute("initialization").unwrap())
        .unwrap();
    assert_eq!(mime, "audio/webm");
    let mut bytes = header.to_vec();
    for segment in template.descendants().filter(|n| n.has_tag_name("S")) {
        let time = segment.attribute("t").unwrap();
        let url = template.attribute("media").unwrap().replace("$Time$", time);
        let (cluster, mime) = source.read(&url).unwrap();
        assert_eq!(mime, "audio/webm");
        bytes.extend_from_slice(&cluster);
    }
    bytes
}

#[test]
#[ignore = "requires ffmpeg and ffprobe"]
fn vorbis_codec_delay_and_discard_survive_remux() {
    let output = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=sample_rate=48000",
            "-t",
            "1.24",
            "-ac",
            "2",
            "-c:a",
            "vorbis",
            "-strict",
            "experimental",
            "-f",
            "webm",
            "pipe:1",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let source = Presentation::default();
    source
        .append_webm(
            codecs("vorbis"),
            &output.stdout,
            TimeRange {
                start: 0.,
                end: f64::INFINITY,
            },
        )
        .unwrap();
    source.end().unwrap();
    let mpd = source.read(source.entry()).unwrap().0;
    let doc = roxmltree::Document::parse(std::str::from_utf8(&mpd).unwrap()).unwrap();
    let template = doc
        .descendants()
        .find(|n| n.has_tag_name("SegmentTemplate"))
        .unwrap();
    let bytes = webm_audio(&source, template);
    let decoded = common::pcm("webm", &bytes);
    let original = common::pcm("webm", &output.stdout);
    assert_eq!(decoded.len(), original.len());
    assert!(decoded == original);
    assert_eq!(
        stream_packets(&bytes, "a"),
        stream_packets(&output.stdout, "a")
    );
}

#[test]
#[ignore = "requires WPT_ROOT"]
fn vorbis_and_video_resize_share_one_boundary_per_clip() {
    let dir = PathBuf::from(std::env::var_os("WPT_ROOT").unwrap()).join("media-source/webm");
    let source = Presentation::default();
    for (i, size) in ["320x240", "640x480", "320x240", "640x480"]
        .iter()
        .enumerate()
    {
        let data =
            std::fs::read(dir.join(format!("test-av-384k-44100Hz-1ch-{size}-30fps-10kfr.webm")))
                .unwrap();
        assert!(source.set_timestamp_offset("mux", i as f64 / 2.));
        source
            .append_webm(
                codecs("vp8,vorbis"),
                &data,
                TimeRange {
                    start: 0.,
                    end: f64::INFINITY,
                },
            )
            .unwrap();
    }
    assert!(source.remove("mux", 2., f64::INFINITY));
    source.end().unwrap();
    let mpd = source.read(source.entry()).unwrap().0;
    let doc = roxmltree::Document::parse(std::str::from_utf8(&mpd).unwrap()).unwrap();
    let periods: Vec<_> = doc
        .descendants()
        .filter(|n| n.has_tag_name("Period"))
        .map(|p| {
            let video = p
                .descendants()
                .find(|r| r.attribute("id") == Some("video"))
                .unwrap();
            (
                p.attribute("start").unwrap(),
                video.attribute("width").unwrap(),
            )
        })
        .collect();
    assert_eq!(
        periods,
        [
            ("PT0S", "320"),
            ("PT0.5S", "640"),
            ("PT1S", "320"),
            ("PT1.5S", "640")
        ]
    );
}

#[test]
#[ignore = "requires WPT_ROOT"]
fn switch_reordered_avc_and_webm() {
    let dir = PathBuf::from(std::env::var_os("WPT_ROOT").unwrap()).join("media-source");
    let mp4 = std::fs::read(dir.join("mp4/test-v-128k-320x240-24fps-8kfr.mp4")).unwrap();
    let webm = std::fs::read(dir.join("webm/test-v-128k-320x240-24fps-8kfr.webm")).unwrap();
    for avc_first in [true, false] {
        let source = Presentation::default();
        let offsets = if avc_first {
            [0., 0.749999, 1., 1.416667, 1.216667]
        } else {
            [0., 0.416667, 1.083333, 1.833332, 1.499999]
        };
        for (i, t) in offsets.into_iter().enumerate() {
            if i != 0 {
                source.change_type("video");
            }
            assert!(source.set_timestamp_offset("video", t));
            let result = if (i == 0 || i >= 3) == avc_first {
                source.append("video", &mp4)
            } else {
                source.append_webm(
                    codecs("vp8"),
                    &webm,
                    TimeRange {
                        start: 0.,
                        end: f64::INFINITY,
                    },
                )
            };
            assert!(result.is_some(), "{avc_first} {i}");
            assert_eq!(source.buffered().unwrap().len(), 1);
        }
    }
}

fn encrypted_track(
    kind: &str,
    codec: &str,
    args: &[&str],
    format: &str,
) -> (Vec<u8>, Vec<u8>, f64) {
    let dir = tempfile::tempdir().unwrap();
    let run = |program: &str, args: &[&str]| {
        let output = Command::new(program)
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(output.status.success(), "{program} failed");
        output.stdout
    };
    run("ffmpeg", args);
    // Public, synthetic test vector. Only the test player receives the key.
    let key = "00112233445566778899aabbccddeeff";
    run(
        "packager",
        &[
            &format!("in=clear.webm,stream={kind},output=enc.webm"),
            "--segment_duration",
            "0.6",
            "--enable_raw_key_encryption",
            "--keys",
            &format!("label=:key_id=000102030405060708090a0b0c0d0e0f:key={key}"),
            "--clear_lead",
            "0",
        ],
    );
    let input = std::fs::read(dir.path().join("enc.webm")).unwrap();
    let source = Presentation::default();
    let window = TimeRange {
        start: 0.,
        end: f64::INFINITY,
    };
    let mut ids = Vec::new();
    for part in input.chunks(37) {
        ids.extend(
            source
                .append_webm_to(kind, codecs(codec), part, window)
                .unwrap(),
        );
    }
    assert_eq!(ids, [Vec::from_iter(0..16u8)]);
    let duration = source.end().unwrap();
    if kind == "audio" {
        let manifest = source.read(source.entry()).unwrap().0;
        let doc = roxmltree::Document::parse(std::str::from_utf8(&manifest).unwrap()).unwrap();
        assert!(doc.descendants().filter(|n| n.has_tag_name("S")).count() >= 2);
    }
    assert!(source.has_encrypted_media());
    std::fs::write(dir.path().join("out.mp4"), single_period(&source, kind)).unwrap();
    let expected = run(
        "ffmpeg",
        &[
            "-v",
            "error",
            "-xerror",
            "-i",
            "clear.webm",
            "-f",
            format,
            "-",
        ],
    );
    let actual = run(
        "ffmpeg",
        &[
            "-v",
            "error",
            "-xerror",
            "-decryption_key",
            key,
            "-i",
            "out.mp4",
            "-f",
            format,
            "-",
        ],
    );
    (expected, actual, duration)
}

#[test]
#[ignore = "requires ffmpeg with libvpx and Shaka Packager"]
fn encrypted_vp9_preserves_frames_and_timestamps() {
    let (expected, actual, _) = encrypted_track(
        "video",
        "vp9",
        &[
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=160x90:rate=25:duration=1",
            "-c:v",
            "libvpx-vp9",
            "-threads",
            "2",
            "-speed",
            "6",
            "clear.webm",
        ],
        "framemd5",
    );
    let frames = |data: &[u8]| {
        String::from_utf8_lossy(data)
            .lines()
            .filter(|l| !l.starts_with('#') || l.starts_with("#tb"))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    assert_eq!(frames(&expected).len(), 26);
    assert_eq!(frames(&actual), frames(&expected));
}

#[test]
#[ignore = "requires ffmpeg with libopus and Shaka Packager"]
fn encrypted_opus_preserves_pcm_and_pre_skip() {
    // Include encoder lookahead in the 1.2 second packet span. Exercise
    // both low-delay and normal Opus without a partial final packet.
    for (ms, skip) in [
        ("2.5", 120),
        ("5", 120),
        ("10", 312),
        ("20", 312),
        ("40", 312),
        ("60", 312),
    ] {
        let samples = 57600 - skip;
        let (expected, actual, duration) = encrypted_track(
            "audio",
            "opus",
            &[
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                &format!("sine=sample_rate=48000,atrim=end_sample={samples}"),
                "-c:a",
                "libopus",
                "-frame_duration",
                ms,
                "clear.webm",
            ],
            "f32le",
        );
        assert_eq!(expected.len(), samples * 4, "{ms} ms");
        assert_eq!((duration * 48000.).round() as usize, samples, "{ms} ms");
        assert_eq!(actual.len(), expected.len(), "{ms} ms");
        assert!(actual == expected, "{ms} ms");
    }
}

#[test]
fn encrypted_mux_routes_key_ids_and_samples_by_track_number() {
    // Two independent AES-CTR tracks with one opaque sample per block.
    fn element(id: &[u8], fields: &[&[u8]]) -> Vec<u8> {
        let data = fields.concat();
        let size = u16::try_from(data.len()).unwrap() | 0x4000;
        [id, &size.to_be_bytes(), &data].concat()
    }
    let track = |id, kind, codec: &[u8], metadata: &[u8]| {
        let enc = element(
            &[0x6d, 0x80],
            &[
                &[
                    0x62, 0x40, 0xad, 0x50, 0x31, 0x81, 0, 0x50, 0x32, 0x81, 1, 0x50, 0x33, 0x81,
                    1, 0x50, 0x35, 0x9e, 0x47, 0xe1, 0x81, 5, 0x47, 0xe2, 0x90,
                ],
                &[id; 16],
                &[0x47, 0xe7, 0x84, 0x47, 0xe8, 0x81, 1],
            ],
        );
        element(
            &[0xae],
            &[
                &[0xd7, 0x81, id, 0x73, 0xc5, 0x81, id, 0x83, 0x81, kind],
                &element(&[0x86], &[codec]),
                metadata,
                &enc,
            ],
        )
    };
    let video = track(
        7,
        1,
        b"V_VP9",
        &[0xe0, 0x86, 0xb0, 0x81, 160, 0xba, 0x81, 90],
    );
    let audio = track(
        3,
        2,
        b"A_OPUS",
        &[
            0x63, 0xa2, 0x93, 0x4f, 0x70, 0x75, 0x73, 0x48, 0x65, 0x61, 0x64, 1, 1, 0, 0, 0x80,
            0xbb, 0, 0, 0, 0, 0, 0xe1, 0x89, 0xb5, 0x84, 0x47, 0x3b, 0x80, 0, 0x9f, 0x81, 1,
        ],
    );
    let block = |id, signal, data: &[u8]| {
        let b = element(&[0xa1], &[&[0x80 | id, 0, 0, 0, signal], &[id; 8], data]);
        element(&[0xa0], &[&b, &[0x9b, 0x81, 20]])
    };
    let cluster = element(
        &[0x1f, 0x43, 0xb6, 0x75],
        &[
            &[0xe7, 0x81, 0],
            &block(3, 1, &[3; 32]),
            &block(7, 3, &[1, 0, 0, 0, 1, 0x82, 7, 7, 7]),
        ],
    );
    for (first, second, ids) in [(&video, &audio, [7, 3]), (&audio, &video, [3, 7])] {
        let header = [
            element(&[0x1a, 0x45, 0xdf, 0xa3], &[b"\x42\x82\x84webm"]),
            vec![0x18, 0x53, 0x80, 0x67, 0xff],
            element(&[0x15, 0x49, 0xa9, 0x66], &[b"\x4d\x80\x81x\x57\x41\x81x"]),
            element(&[0x16, 0x54, 0xae, 0x6b], &[first, second]),
        ]
        .concat();
        let source = Presentation::default();
        let window = TimeRange {
            start: 0.,
            end: f64::INFINITY,
        };
        let codec = codecs("vp9,opus");
        assert_eq!(
            source.append_webm_to("mux", codec, &header, window),
            Some(ids.map(|i| vec![i; 16]).to_vec())
        );
        source.append_webm(codec, &cluster, window).unwrap();
        source.end().unwrap();
        for (kind, id, payload) in [
            ("audio", 3, &[3; 32][..]),
            ("video", 7, &[0x82, 7, 7, 7][..]),
        ] {
            let bytes = single_period(&source, kind);
            let tenc = bytes.windows(4).position(|b| b == b"tenc").unwrap();
            assert_eq!(bytes[tenc + 12..tenc + 28], [id; 16]);
            let senc = bytes.windows(4).position(|b| b == b"senc").unwrap();
            assert_eq!(bytes[senc + 12..senc + 20], [id; 8]);
            assert!(bytes.ends_with(payload));
        }
    }
}
