//! Timing checks for upstream WPT MP4 fixtures.
use std::path::PathBuf;
use vibecast_mse::Presentation;

#[test]
#[ignore = "requires WPT_ROOT"]
fn end_of_stream_with_sub_microsecond_frames() {
    // Match SourceBuffer-short-frame-endOfStream.html. The presentation
    // retains the original timestamps even when the DASH clock is reduced.
    let path = PathBuf::from(std::env::var_os("WPT_ROOT").unwrap())
        .join("media-source/mp4/test-v-128k-320x240-24fps-8kfr.mp4");
    let mut clip = std::fs::read(path).unwrap();
    clip.truncate(0x1b1a);
    let scale = 512u32 * 8_000_000;
    for offset in [0x182, 0x353] {
        clip[offset..offset + 4].copy_from_slice(&scale.to_be_bytes());
    }
    let source = Presentation::default();
    source.append("video", &clip).unwrap();
    assert_eq!(source.ranges("video"), [0.00000025, 0.00000125]);
    assert_eq!(source.end(), Some(0.00000125));
    assert_eq!(source.duration_bounds(), Some([0.000001125, 0.00000125]));
    let mpd = source.read(source.entry()).unwrap().0;
    let doc = roxmltree::Document::parse(std::str::from_utf8(&mpd).unwrap()).unwrap();
    let template = doc
        .descendants()
        .find(|n| n.has_tag_name("SegmentTemplate"))
        .unwrap();
    let hz = template
        .attribute("timescale")
        .unwrap()
        .parse::<u32>()
        .unwrap();
    assert!(i32::try_from(hz).is_ok());
    let segment = template
        .descendants()
        .find(|n| n.has_tag_name("S"))
        .unwrap();
    let t = segment.attribute("t").unwrap();
    let d = segment.attribute("d").unwrap();
    assert_eq!(t.parse::<f64>().unwrap() / f64::from(hz), 0.00000025);
    assert_eq!(d.parse::<f64>().unwrap() / f64::from(hz), 0.000001);
    let init = source
        .read(template.attribute("initialization").unwrap())
        .unwrap()
        .0;
    let mut input = init.as_ref();
    Ftyp::decode(&mut input).unwrap();
    let moov = Moov::decode(&mut input).unwrap();
    assert_eq!(moov.trak[0].mdia.mdhd.timescale, hz);
    let name = template.attribute("media").unwrap().replace("$Time$", t);
    let bytes = source.read(&name).unwrap().0;
    let mut input = bytes.as_ref();
    let moof = mp4_atom::Moof::decode(&mut input).unwrap();
    assert_eq!(moof.traf[0].trun[0].samples.len(), 8);
    assert!(input.len() > 8 && clip.ends_with(input));

    // A second group starts half a frame later than the previous end.
    // The finer clock must not reinterpret a URL from the first manifest.
    let live = Presentation::default();
    live.append("video", &clip).unwrap();
    assert_eq!(live.read(&name).unwrap().0, bytes);
    assert!(live.set_timestamp_offset("video", 4352.0 / f64::from(scale)));
    live.append("video", &clip).unwrap();
    let refresh = live.read(live.entry()).unwrap().0;
    let doc = roxmltree::Document::parse(std::str::from_utf8(&refresh).unwrap()).unwrap();
    let updated = doc
        .descendants()
        .find(|n| n.has_tag_name("SegmentTemplate"))
        .unwrap();
    assert_ne!(updated.attribute("media"), template.attribute("media"));
    assert_eq!(live.read(&name).unwrap().0, bytes);
    let next_hz = updated
        .attribute("timescale")
        .unwrap()
        .parse::<f64>()
        .unwrap();
    let mut starts = Vec::new();
    for segment in updated.descendants().filter(|n| n.has_tag_name("S")) {
        let t = segment.attribute("t").unwrap();
        starts.push(t.parse::<f64>().unwrap() / next_hz);
        let path = updated.attribute("media").unwrap().replace("$Time$", t);
        assert!(live.read(&path).is_some());
    }
    assert_eq!(starts, [0.00000025, 5376.0 / f64::from(scale)]);

    // When no exact reduction is possible, preserve the original ticks.
    let odd = scale + 1;
    for offset in [0x182, 0x353] {
        clip[offset..offset + 4].copy_from_slice(&odd.to_be_bytes());
    }
    let source = Presentation::default();
    source.append("video", &clip).unwrap();
    let mpd = source.read(source.entry()).unwrap().0;
    let doc = roxmltree::Document::parse(std::str::from_utf8(&mpd).unwrap()).unwrap();
    let template = doc
        .descendants()
        .find(|n| n.has_tag_name("SegmentTemplate"))
        .unwrap();
    assert_eq!(template.attribute("timescale"), Some("4096000001"));
    assert!(source.read("video-1024.m4s").is_some());
}

mod common;
use mp4_atom::{Codec, Decode, Encode, Ftyp, Moov};

fn frames(input: &[u8]) -> Vec<u8> {
    let report = common::decode(
        "mov",
        input,
        &[
            "-copyts",
            "-fps_mode:v",
            "passthrough",
            "-enc_time_base:v",
            "demux",
            "-f",
            "framecrc",
        ],
    );
    assert!(report
        .split(|&b| b == b'\n')
        .any(|line| line.starts_with(b"0,")));
    report
}

fn representation_bytes(source: &Presentation, rep: roxmltree::Node<'_, '_>) -> Vec<u8> {
    let template = rep
        .children()
        .find(|n| n.has_tag_name("SegmentTemplate"))
        .unwrap();
    let mut data = source
        .read(template.attribute("initialization").unwrap())
        .unwrap()
        .0
        .to_vec();
    for s in template.descendants().filter(|n| n.has_tag_name("S")) {
        let name = template
            .attribute("media")
            .unwrap()
            .replace("$Time$", s.attribute("t").unwrap());
        data.extend_from_slice(&source.read(&name).unwrap().0);
    }
    data
}

#[test]
#[ignore = "requires ffmpeg with libx264 and libx265"]
fn avc_and_hevc_sample_entries_survive_dash_packaging() {
    for (tag, pixel_format, codec) in [
        ("hvc1", "yuv420p", "hvc1.1.6.L30.90"),
        ("hev1", "yuv420p10le", "hev1.2.4.L30.90"),
        ("avc1", "yuv420p", "avc1.64000a"),
        ("avc3", "yuv420p", "avc3.64000a"),
    ] {
        let encoder = if tag.starts_with("avc") {
            &["-c:v", "libx264"][..]
        } else {
            &["-c:v", "libx265", "-x265-params", "log-level=error:pools=1"]
        };
        video(tag, pixel_format, codec, encoder);
    }
}

#[test]
#[ignore = "requires ffmpeg with libsvtav1"]
fn av1_sample_entries_survive_dash_packaging() {
    let encoder = [
        "-c:v",
        "libsvtav1",
        "-preset",
        "12",
        "-svtav1-params",
        "lp=2",
    ];
    video("av01", "yuv420p", "av01.0.00M.08", &encoder);
    let mut color = encoder.to_vec();
    color.extend([
        "-vf",
        "setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc",
    ]);
    video(
        "av01",
        "yuv420p10le",
        "av01.0.00M.10.0.110.09.16.09.0",
        &color,
    );
}

#[test]
#[ignore = "requires ffmpeg with libvpx-vp9"]
fn vp9_sample_entries_survive_dash_packaging() {
    video("vp09", "yuv420p", "vp09.00.10.08", &["-c:v", "libvpx-vp9"]);
}

fn video(tag: &str, pixel_format: &str, codec: &str, encoder: &[&str]) {
    let mut cmd = std::process::Command::new("ffmpeg");
    cmd.args([
        "-v",
        "error",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=128x96:rate=24",
        "-t",
        "1",
    ]);
    cmd.args(encoder);
    let output = cmd
        .args([
            "-pix_fmt",
            pixel_format,
            "-tag:v",
            tag,
            "-g",
            "12",
            "-movflags",
            "+empty_moov+frag_keyframe+default_base_moof",
            "-f",
            "mp4",
            "pipe:1",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let expected = frames(&output.stdout);
    assert_eq!(
        expected
            .split(|&b| b == b'\n')
            .filter(|l| l.starts_with(b"0,"))
            .count(),
        24
    );
    for kind in ["video", "mux"] {
        let player = |entry: &str, max_width, hevc_profiles, level| {
            Presentation::with_mp4_limits(vibecast_mse::Mp4Limits {
                sample_entries: vec![entry.into()],
                iamf_codecs: vec![],
                hevc_profiles,
                max_avc_level_idc: level,
                max_hevc_level_idc: level,
                max_vp9_level: level,
                max_av1_level_idx: level,
                max_width,
                max_height: 96,
            })
        };
        for unsupported in [player("vp08", 128, 0, None), player(tag, 127, 0, None)] {
            assert!(unsupported.append(kind, &output.stdout).is_none());
            assert!(unsupported.track_info("video").is_none());
            unsupported.remove_track(kind);
            assert!(
                unsupported.append("video", &output.stdout).is_none(),
                "removing {kind} discarded the decoder limits for {tag}"
            );
        }
        if tag == "hev1" {
            let main_only = player(tag, 128, 1 << 1, None);
            assert!(main_only.append(kind, &output.stdout).is_none());
            assert!(main_only.track_info("video").is_none());
        }
        let level = match tag {
            "hev1" | "hvc1" => Some(30),
            "avc1" | "avc3" | "vp09" => Some(10),
            "av01" => Some(0),
            _ => None,
        };
        if tag == "av01" {
            // The test encoder writes index zero. Raise only the declared level.
            let mut higher = output.stdout.clone();
            let pos = higher.windows(4).position(|w| w == b"av1C").unwrap();
            higher[pos + 5] |= 1;
            assert!(player(tag, 128, 0, Some(1)).append(kind, &higher).is_some());
            assert!(player(tag, 128, 0, level).append(kind, &higher).is_none());
        } else if let Some(max) = level {
            let below = player(tag, 128, 0, Some(max - 1));
            assert!(below.append(kind, &output.stdout).is_none());
            assert!(below.track_info("video").is_none());
        }
        let source = player(tag, 128, if tag == "hev1" { 1 << 2 } else { 1 << 1 }, level);
        for chunk in output.stdout.chunks(997) {
            source
                .append(kind, chunk)
                .unwrap_or_else(|| panic!("{tag} {kind}"));
        }
        source.end().unwrap();
        assert_eq!(source.video_dimensions(0.5), Some((128, 96)));
        let mpd = source.read(source.entry()).unwrap().0;
        let doc = roxmltree::Document::parse(std::str::from_utf8(&mpd).unwrap()).unwrap();
        let rep = doc
            .descendants()
            .find(|n| n.has_tag_name("Representation"))
            .unwrap();
        assert_eq!(rep.attribute("codecs"), Some(codec));
        assert!(
            frames(&representation_bytes(&source, rep)) == expected,
            "{tag} {kind}"
        );
    }
}

#[test]
#[ignore = "requires WPT_ROOT and ffmpeg"]
fn decoded_audio_and_video_survive_reappend_with_original_timestamps() {
    let root = PathBuf::from(std::env::var_os("WPT_ROOT").unwrap()).join("media-source/mp4");
    let source = Presentation::default();
    let video = std::fs::read(root.join("test-boxes-video.mp4")).unwrap();
    let audio = std::fs::read(root.join("test-boxes-audio.mp4")).unwrap();
    let original = [("video", frames(&video)), ("audio", frames(&audio))];
    // A bare video/mp4 SourceBuffer takes the multiplexed parser path.
    let bare = Presentation::default();
    for chunk in video.chunks(8192) {
        bare.append("mux", chunk).unwrap();
    }
    source.append("video", &video).unwrap();
    source.append("audio", &audio).unwrap();
    assert_eq!(bare.ranges("video"), source.ranges("video"));
    assert!(bare.set_timestamp_offset("mux", 1.0));
    for reappend in [false, true] {
        if reappend {
            source.append("audio", &audio).unwrap();
            source.end().unwrap();
        }
        let mpd = source.read(source.entry()).unwrap().0;
        let doc = roxmltree::Document::parse(std::str::from_utf8(&mpd).unwrap()).unwrap();
        for (kind, expected) in &original {
            let rep = doc
                .descendants()
                .find(|n| n.has_tag_name("Representation") && n.attribute("id") == Some(*kind))
                .unwrap();
            let template = rep
                .children()
                .find(|n| n.has_tag_name("SegmentTemplate"))
                .unwrap();
            assert_eq!(template.attribute("presentationTimeOffset"), Some("0"));
            let data = representation_bytes(&source, rep);
            // framecrc reports the time base, DTS, PTS, duration, size and
            // checksum of each decoded frame, including PCM audio packets.
            assert!(
                frames(&data) == *expected,
                "{kind} changed with reappend={reappend}"
            );
        }
    }
}

fn audio_player(sample_entries: Vec<String>, iamf_codecs: Vec<String>) -> Presentation {
    Presentation::with_mp4_limits(vibecast_mse::Mp4Limits {
        sample_entries,
        iamf_codecs,
        hevc_profiles: 0,
        max_avc_level_idc: None,
        max_hevc_level_idc: None,
        max_vp9_level: None,
        max_av1_level_idx: None,
        max_width: 0,
        max_height: 0,
    })
}

fn audio(encoder: &str, options: &[&str], expected: &str) {
    // The AC-3 configuration is only known after the first packet.
    let moov = if matches!(encoder, "ac3" | "eac3") {
        "delay_moov"
    } else {
        "empty_moov"
    };
    let output = std::process::Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=sample_rate=44100",
            "-t",
            "1.25",
            "-ac",
            "2",
            "-c:a",
            encoder,
        ])
        .args(options)
        .args([
            "-movflags",
            &format!("+{moov}+default_base_moof+frag_keyframe+skip_trailer"),
            "-frag_duration",
            "320000",
            "-f",
            "mp4",
            "pipe:1",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let mut input = output.stdout.as_slice();
    let ftyp = Ftyp::decode(&mut input).unwrap();
    let mut movie = Moov::decode(&mut input).unwrap();
    let mut init = Vec::new();
    if let Codec::Mp4a(aac) = &mut movie.trak[0].mdia.minf.stbl.stsd.codecs[0] {
        let config = &mut aac.esds.es_desc.dec_config;
        if expected == "mp4a.67" {
            config.object_type_indication = 0x67;
        } else {
            // AudioToolbox writes a backwards-compatible SBR extension.
            // Signal the same stereo AAC-LC core and doubled rate explicitly.
            let descriptor = config.dec_specific.as_mut().unwrap();
            assert!(descriptor.raw.starts_with(&[0x13, 0x90]));
            descriptor.raw = vec![0x2b, 0x92, 0x08, 0x00];
        }
        ftyp.encode(&mut init).unwrap();
        movie.encode(&mut init).unwrap();
    } else {
        init.extend_from_slice(&output.stdout[..output.stdout.len() - input.len()]);
    }
    if matches!(expected, "ac-3" | "ec-3") {
        for entry in ["ac-3", "ec-3"] {
            let player = audio_player(vec![entry.into()], vec![]);
            assert_eq!(player.append("audio", &init).is_some(), entry == expected);
        }
    }
    let source = Presentation::default();
    source.append("audio", &init).unwrap();
    for chunk in input.chunks(217) {
        source.append("audio", chunk).unwrap();
    }
    source.end().unwrap();
    let mpd = source.read(source.entry()).unwrap().0;
    let doc = roxmltree::Document::parse(std::str::from_utf8(&mpd).unwrap()).unwrap();
    let rep = doc
        .descendants()
        .find(|n| n.has_tag_name("Representation"))
        .unwrap();
    assert_eq!(rep.attribute("codecs"), Some(expected));
    let mut bytes = source.read("audio.mp4").unwrap().0.to_vec();
    assert_eq!(bytes, init);
    for segment in rep.descendants().filter(|n| n.has_tag_name("S")) {
        let t = segment.attribute("t").unwrap();
        bytes.extend_from_slice(&source.read(&format!("audio-{t}.m4s")).unwrap().0);
    }
    let original = common::pcm("mov", &output.stdout);
    let decoded = common::pcm("mov", &bytes);
    assert!(!decoded.is_empty());
    assert_eq!(original.len(), decoded.len());
    assert!(original == decoded);
}

#[test]
#[ignore = "requires ffmpeg"]
fn ac3_and_eac3() {
    for (encoder, codec) in [("ac3", "ac-3"), ("eac3", "ec-3")] {
        audio(encoder, &["-use_editlist", "0"], codec);
    }
}

#[test]
#[ignore = "requires ffmpeg"]
fn flac() {
    audio("flac", &["-strict", "experimental"], "fLaC");
}

#[test]
#[ignore = "requires ffmpeg"]
fn mpeg2_aac_lc() {
    audio("aac", &[], "mp4a.67");
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires ffmpeg with AudioToolbox"]
fn he_aac() {
    audio("aac_at", &["-profile:a", "4", "-b:a", "48k"], "mp4a.40.5");
}

#[test]
#[ignore = "requires WPT_ROOT"]
fn repeated_initialization_keeps_audio_slots_by_track_id() {
    let path = PathBuf::from(std::env::var_os("WPT_ROOT").unwrap())
        .join("media-source/mp4/test-two-audiotracks-opus.mp4");
    let bytes = std::fs::read(path).unwrap();
    let mut input = bytes.as_slice();
    let ftyp = Ftyp::decode(&mut input).unwrap();
    let mut movie = Moov::decode(&mut input).unwrap();
    let defaults = &mut movie.mvex.as_mut().unwrap().trex;
    while movie.trak.len() <= vibecast_mse::AUDIO_SLOTS.len() {
        let mut track = movie.trak[0].clone();
        let mut trex = defaults[0].clone();
        track.tkhd.track_id = movie.mvhd.next_track_id;
        trex.track_id = movie.mvhd.next_track_id;
        movie.mvhd.next_track_id += 1;
        defaults.push(trex);
        movie.trak.push(track);
    }
    let encode = |movie: &Moov| {
        let mut bytes = vec![];
        ftyp.encode(&mut bytes).unwrap();
        movie.encode(&mut bytes).unwrap();
        bytes
    };
    let source = Presentation::default();
    assert!(source.append("mux", &encode(&movie)).is_none());
    assert_eq!(source.retained_bytes(), 0);
    movie.trak.pop();
    movie.mvex.as_mut().unwrap().trex.pop();
    source.append("mux", &encode(&movie)).unwrap();
    let ids = vibecast_mse::AUDIO_SLOTS.map(|key| source.track_info(key).unwrap().0);
    assert!(movie.trak.iter().map(|t| t.tkhd.track_id).eq(ids));
    let size = source.retained_bytes();
    movie.trak.reverse();
    source.append("mux", &encode(&movie)).unwrap();
    assert_eq!(
        vibecast_mse::AUDIO_SLOTS.map(|key| source.track_info(key).unwrap().0),
        ids
    );
    assert_eq!(source.retained_bytes(), size);
}

#[test]
#[ignore = "requires ffmpeg"]
fn alternate_audio_tracks() {
    let output = std::process::Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=880",
            "-t",
            "1",
            "-map",
            "0:a",
            "-map",
            "1:a",
            "-c:a",
            "aac",
            "-metadata:s:a:0",
            "language=eng",
            "-metadata:s:a:1",
            "language=swe",
            "-movflags",
            "+empty_moov+default_base_moof+frag_keyframe+skip_trailer",
            "-frag_duration",
            "320000",
            "-f",
            "mp4",
            "pipe:1",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    // Put the two runs of the first fragment in separate mdats. The
    // generated DASH segments must be byte-identical to the ordinary path.
    let mut input = output.stdout.as_slice();
    Ftyp::decode(&mut input).unwrap();
    Moov::decode(&mut input).unwrap();
    let mut split = output.stdout[..output.stdout.len() - input.len()].to_vec();
    let mut moof = mp4_atom::Moof::decode(&mut input).unwrap();
    let mut body = mp4_atom::Mdat::decode(&mut input).unwrap();
    let first = moof.traf[0].trun[0].data_offset.unwrap();
    let second = moof.traf[1].trun[0].data_offset.unwrap();
    let tail = body
        .data
        .split_off(usize::try_from(second - first).unwrap());
    let mut header = Vec::new();
    moof.encode(&mut header).unwrap();
    let offset = header.len() as i32 + 8;
    moof.traf[0].trun[0].data_offset = Some(offset);
    moof.traf[1].trun[0].data_offset = Some(offset + body.data.len() as i32 + 8);
    moof.encode(&mut split).unwrap();
    body.encode(&mut split).unwrap();
    let separated = Presentation::default();
    separated.append("mux", &split).unwrap();
    assert!(separated.ranges("audio").is_empty());
    assert!(separated.ranges("audio2").is_empty());
    split.clear();
    mp4_atom::Mdat { data: tail }.encode(&mut split).unwrap();
    split.extend_from_slice(input);
    for chunk in split.chunks(257) {
        separated.append("mux", chunk).unwrap();
    }
    separated.end().unwrap();
    let source = Presentation::default();
    for chunk in output.stdout.chunks(513) {
        source.append("mux", chunk).unwrap();
    }
    assert_eq!(source.track_info("audio"), Some((1, "eng".into())));
    assert_eq!(source.track_info("audio2"), Some((2, "swe".into())));
    assert!(source.initial_duration("mux").is_some());
    source.end().unwrap();
    let mut samples = Vec::new();
    for (number, key) in ["audio", "audio2"].into_iter().enumerate() {
        if number == 1 {
            source.select_track("audio", false);
            source.select_track("audio2", true);
            separated.select_track("audio", false);
            separated.select_track("audio2", true);
        }
        let mpd = source.read(source.entry()).unwrap().0;
        let doc = roxmltree::Document::parse(std::str::from_utf8(&mpd).unwrap()).unwrap();
        let mut sets = doc
            .descendants()
            .filter(|n| n.has_tag_name("AdaptationSet"));
        let set = sets.next().unwrap();
        assert!(sets.next().is_none());
        assert_eq!(set.attribute("contentType"), Some("audio"));
        let template = set
            .descendants()
            .find(|n| n.has_tag_name("SegmentTemplate"))
            .unwrap();
        let init = template.attribute("initialization").unwrap();
        assert_eq!(init, format!("{key}.mp4"));
        let mut bytes = source.read(init).unwrap().0.to_vec();
        for segment in template.descendants().filter(|n| n.has_tag_name("S")) {
            let path = template
                .attribute("media")
                .unwrap()
                .replace("$Time$", segment.attribute("t").unwrap());
            let (data, mime) = source.read(&path).unwrap();
            assert_eq!(mime, "audio/mp4");
            let repacked = separated.read(&path).unwrap().0;
            assert_eq!(repacked, data);
            bytes.extend_from_slice(&repacked);
        }
        let pcm = common::pcm("mov", &bytes);
        assert!(pcm.len() >= 44100 * 4);
        samples.push(pcm);
    }
    assert!(samples[0] != samples[1]);
}

#[test]
#[ignore = "requires WPT_ROOT and ffmpeg with IAMF support"]
fn iamf_preserves_descriptors_and_decoded_samples() {
    let path = PathBuf::from(std::env::var_os("WPT_ROOT").unwrap())
        .join("media/iamf_alternating_sine_waves_stereo.mp4");
    let clip = std::fs::read(path).unwrap();
    let source = Presentation::default();
    for data in clip.chunks(137) {
        source.append("audio", data).unwrap();
    }
    source.end().unwrap();
    let mpd = source.read(source.entry()).unwrap().0;
    let doc = roxmltree::Document::parse(std::str::from_utf8(&mpd).unwrap()).unwrap();
    let rep = doc
        .descendants()
        .find(|n| n.has_tag_name("Representation"))
        .unwrap();
    assert_eq!(rep.attribute("codecs"), Some("iamf.000.000.Opus"));
    let output = representation_bytes(&source, rep);
    for (codec, accepted) in [
        ("opus", false),
        ("iamf.001.001.opus", false),
        ("iamf.000.000.opus", true),
    ] {
        let player = audio_player(vec![], vec![codec.into()]);
        assert_eq!(player.append("audio", &clip).is_some(), accepted);
    }
    let pcm = common::pcm("mov", &clip);
    assert!(!pcm.is_empty());
    assert!(common::pcm("mov", &output) == pcm);
    let pos = clip.windows(4).position(|w| w == b"iacb").unwrap();
    let end = pos + u32::from_be_bytes(clip[pos - 4..pos].try_into().unwrap()) as usize - 4;
    assert_eq!(output[pos..end], clip[pos..end]);
    for index in [pos + 4, pos + 5, pos + 6, pos + 8, pos + 17] {
        let mut bad = clip.clone();
        bad[index] ^= 1;
        let rejected = Presentation::default();
        assert!(rejected.append("audio", &bad).is_none(), "index {index}");
        assert!(rejected.ranges("audio").is_empty());
    }
}

#[test]
#[ignore = "requires ffmpeg"]
fn encoded_opus_appends_keep_fragment_order_and_sample_count() {
    use vibecast_mse::{ChunkConfig, EncodedChunk, TimeRange};
    let source = Presentation::default();
    for timestamp_us in [0, 20_000] {
        let chunk = EncodedChunk {
            key: true,
            timestamp_us,
            duration_us: 20_000,
            data: vec![0xfc, 0xff, 0xfe],
            protection: None,
        };
        source
            .append_encoded(
                ChunkConfig::Opus { channels: 2 },
                &[chunk],
                TimeRange { start: 0., end: 1. },
            )
            .unwrap();
    }
    source.end().unwrap();
    let mpd = source.read(source.entry()).unwrap().0;
    let doc = roxmltree::Document::parse(std::str::from_utf8(&mpd).unwrap()).unwrap();
    let rep = doc
        .descendants()
        .find(|n| n.has_tag_name("Representation"))
        .unwrap();
    let output = representation_bytes(&source, rep);
    assert_eq!(common::pcm("mov", &output).len(), 2 * 960 * 2 * 4);
    let mut input = output.as_slice();
    Ftyp::decode(&mut input).unwrap();
    Moov::decode(&mut input).unwrap();
    for expected in [1, 2] {
        let moof = mp4_atom::Moof::decode(&mut input).unwrap();
        assert_eq!(moof.mfhd.sequence_number, expected);
        let header = mp4_atom::Header::decode(&mut input).unwrap();
        input = &input[header.size.unwrap()..];
    }
    assert!(input.is_empty());
}
