mod common;
use common::pcm;
use mp4_atom::{Codec, Decode, Ftyp, Moov};
use std::process::Command;
use vibecast_mse::{Presentation, TimeRange};

const WINDOW: TimeRange = TimeRange {
    start: 0.,
    end: f64::INFINITY,
};
// AAC-LC mono silence, 48 kHz, one access unit.
const FRAME: &[u8] = &[
    0xff, 0xf1, 0x4c, 0x40, 0x01, 0x7f, 0xfc, 0x01, 0x18, 0x20, 0x07,
];

#[test]
fn metadata_partial_abort_and_generated_time() {
    let source = Presentation::default();
    assert!(source.set_sequence("audio", true));
    source.append_adts(&FRAME[..4], WINDOW).unwrap();
    assert_eq!(source.retained_bytes(), 4);
    source.abort("audio");
    assert_eq!(source.retained_bytes(), 0);
    assert!(source.set_timestamp_offset("audio", 1.));
    let tag = [b"TAG".as_slice(), &[0; 125]].concat();
    for data in [
        b"ICY 200 OK\r\n\r\n".as_slice(),
        FRAME,
        &tag,
        b"ID3\x04\0\0\0\0\0\x02ab",
        FRAME,
    ] {
        for byte in data {
            source.append_adts(&[*byte], WINDOW).unwrap();
        }
    }
    let end = 1. + 2048. / 48000.;
    assert_eq!(source.ranges("audio"), [1., end]);
    assert_eq!(source.timestamp_offset("audio"), end);
    source.remove_track("audio");
    assert_eq!(source.retained_bytes(), 0);
}

#[test]
fn rejects_bad_headers_without_retaining_bytes() {
    for (index, value) in [
        (0, 0),
        (1, 0xff),
        (2, 0x7c),
        (2, 0x8c),
        (3, 0),
        (4, 0),
        (6, 0xff),
    ] {
        let source = Presentation::default();
        let mut frame = FRAME.to_vec();
        frame[index] = value;
        assert!(source.append_adts(&frame, WINDOW).is_none());
        assert_eq!(source.retained_bytes(), 0);
    }
}

#[test]
fn adts_channel_index_is_distinct_from_sample_entry_channel_count() {
    // Exercise only the transport header. The decoder test below uses real multichannel samples.
    for index in 1u8..=7 {
        let source = Presentation::default();
        let mut frame = FRAME.to_vec();
        frame[2] |= index >> 2;
        frame[3] = index << 6;
        source.append_adts(&frame, WINDOW).unwrap();
        let init = source.read("audio.mp4").unwrap().0;
        let mut input = init.as_ref();
        Ftyp::decode(&mut input).unwrap();
        let movie = Moov::decode(&mut input).unwrap();
        let Codec::Mp4a(entry) = &movie.trak[0].mdia.minf.stbl.stsd.codecs[0] else {
            panic!("expected AAC");
        };
        let count = if index == 7 { 8 } else { u16::from(index) };
        assert_eq!(entry.audio.channel_count, count);
        let config = entry.esds.es_desc.dec_config.dec_specific.as_ref().unwrap();
        assert_eq!(config.chan_conf, index);
        let manifest = source.read(source.entry()).unwrap().0;
        let doc = roxmltree::Document::parse(std::str::from_utf8(&manifest).unwrap()).unwrap();
        let layout = doc
            .descendants()
            .find(|n| n.has_tag_name("AudioChannelConfiguration"))
            .unwrap();
        assert_eq!(
            layout.attribute("schemeIdUri"),
            Some("urn:mpeg:dash:23003:3:audio_channel_configuration:2011")
        );
        assert_eq!(layout.attribute("value").unwrap(), index.to_string());
    }
}

#[test]
#[ignore = "requires ffmpeg"]
fn decoded_audio_matches_across_fragment_boundaries() {
    let source = Presentation::default();
    assert!(source.set_sequence("audio", true));
    let mut expected = Vec::new();
    for (rate, channels, layout) in [
        (44100, 1, "mono"),
        (48000, 2, "stereo"),
        (48000, 3, "3.0"),
        (48000, 4, "4.0"),
        (48000, 5, "5.0"),
        (48000, 6, "5.1"),
        (48000, 8, "7.1"),
        (48000, 1, "mono"),
    ] {
        let signals = (0..channels)
            .map(|i| format!("0.1*sin(2*PI*{}*t)", 90 + i * 101))
            .collect::<Vec<_>>()
            .join("|");
        let result = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                &format!("aevalsrc={signals}:s={rate}:c={layout}"),
                "-t",
                "1.25",
                "-c:a",
                "aac",
                "-b:a",
                &format!("{}k", channels * 48),
                "-f",
                "adts",
                "pipe:1",
            ])
            .output()
            .unwrap();
        assert!(result.status.success());
        // Replace the second frame halfway through. The filler must decode
        // independently with the original layout and end at the replacement.
        let splice = Presentation::default();
        assert!(splice.set_sequence("audio", true));
        splice.append_adts(&result.stdout, WINDOW).unwrap();
        assert!(splice.set_timestamp_offset("audio", 1536. / rate as f64));
        splice.append_adts(&result.stdout, WINDOW).unwrap();
        let mut silent = splice.read("audio.mp4").unwrap().0.to_vec();
        silent.extend_from_slice(&splice.read("audio-1024.m4s").unwrap().0);
        let decoded = pcm("mov", &silent);
        assert_eq!(decoded.len(), 1024 * channels * 4);
        assert!(decoded
            .chunks_exact(4)
            .all(|s| f32::from_le_bytes(s.try_into().unwrap()) == 0.));
        assert!(splice.read("audio-1536.m4s").is_some());

        expected.push((rate, channels, pcm("aac", &result.stdout)));
        for part in result.stdout.chunks(3011) {
            source.append_adts(part, WINDOW).unwrap();
        }
        let dynamic = source.read(source.entry()).unwrap().0;
        assert_eq!(
            std::str::from_utf8(&dynamic)
                .unwrap()
                .matches("<Period ")
                .count(),
            expected.len()
        );
    }
    let duration = source.end().unwrap();
    let mpd = source.read(source.entry()).unwrap().0;
    let doc = roxmltree::Document::parse(std::str::from_utf8(&mpd).unwrap()).unwrap();
    let templates = doc
        .descendants()
        .filter(|n| n.has_tag_name("SegmentTemplate"))
        .collect::<Vec<_>>();
    assert_eq!(templates.len(), expected.len());
    let mut previous_end = 0.;
    for (template, (rate, channels, original)) in templates.into_iter().zip(expected) {
        assert_eq!(template.attribute("timescale").unwrap(), rate.to_string());
        let mut tick = template
            .attribute("presentationTimeOffset")
            .unwrap()
            .parse::<usize>()
            .unwrap();
        let start = tick as f64 / rate as f64;
        assert!(start >= previous_end && start - previous_end < 1. / rate as f64);
        let mut bytes = source
            .read(template.attribute("initialization").unwrap())
            .unwrap()
            .0
            .to_vec();
        for segment in template.descendants().filter(|n| n.has_tag_name("S")) {
            let time = segment.attribute("t").unwrap();
            assert_eq!(time, tick.to_string());
            tick += segment.attribute("d").unwrap().parse::<usize>().unwrap();
            let url = template.attribute("media").unwrap().replace("$Time$", time);
            bytes.extend_from_slice(&source.read(&url).unwrap().0);
        }
        previous_end = tick as f64 / rate as f64;
        let converted = pcm("mov", &bytes);
        assert!(previous_end - start > 1.25);
        assert_eq!(
            ((previous_end - start) * rate as f64).round() as usize * 4 * channels,
            original.len()
        );
        assert_eq!(converted.len(), original.len());
        assert!(converted == original);
    }
    assert_eq!(duration, previous_end);
}

#[test]
fn one_append_can_cross_audio_clocks_and_release_retired_configs() {
    let source = Presentation::default();
    assert!(source.set_sequence("audio", true));
    let mut lower = FRAME.to_vec();
    lower[2] = 0x50; // 44.1 kHz
    let bytes = [FRAME, &lower, FRAME].concat();
    source.append_adts(&bytes, WINDOW).unwrap();
    let end = source.end().unwrap();
    assert!((end - (2048. / 48000. + 1024. / 44100.)).abs() < 2. / 44100.);
    assert_eq!(source.ranges("audio"), [0., end]);
    let mpd = source.read(source.entry()).unwrap().0;
    let xml = std::str::from_utf8(&mpd).unwrap();
    assert_eq!(xml.matches("<Period ").count(), 3, "{xml}");
    assert!(source.read("audio-init1.mp4").is_some());
    assert!(source.read("audio-init2.mp4").is_some());
    assert!(source.remove("audio", 0., 0.04));
    assert!(source.read("audio.mp4").is_none());
    assert!(source.read("audio-init1.mp4").is_none());
    assert!(source.read("audio-init2.mp4").is_some());
    source.remove_track("audio");
    assert_eq!(source.retained_bytes(), 0);
}

#[test]
fn rounding_at_a_clock_change_does_not_replace_the_last_sample() {
    let source = Presentation::default();
    assert!(source.set_sequence("audio", true));
    let mut lower = FRAME.to_vec();
    lower[2] = 0x50;
    source.append_adts(&lower.repeat(2), WINDOW).unwrap();
    // 2048 samples at 44.1 kHz end just after tick 2229 at 48 kHz.
    source.append_adts(FRAME, WINDOW).unwrap();
    assert_eq!(source.ranges("audio"), [0., (2230. + 1024.) / 48000.]);
    assert!(source
        .read("audio-0.m4s")
        .unwrap()
        .0
        .ends_with(&lower[7..].repeat(2)));
}

#[test]
fn the_same_audio_tick_addresses_distinct_samples_on_different_clocks() {
    let source = Presentation::default();
    assert!(source.set_sequence("audio", true));
    assert!(source.set_timestamp_offset("audio", 1024. / 48000.));
    let mut lower = FRAME.to_vec();
    lower[2] = 0x58; // 24 kHz
    source.append_adts(FRAME, WINDOW).unwrap();
    let first = source.read("audio-1024.m4s").unwrap().0;
    source.append_adts(&lower, WINDOW).unwrap();
    assert_eq!(source.read("audio-1024.m4s").unwrap().0, first);
    let second = source.read("audio-init1-1024.m4s").unwrap().0;
    assert_ne!(first, second);
    assert_eq!(source.read("audio-1024-0-2048.m4s").unwrap().0, first);
    assert_eq!(
        source.read("audio-init1-1024-1024-2048.m4s").unwrap().0,
        second
    );
    assert!(source.remove("audio", 0., 2048. / 48000.));
    assert!(source.read("audio-1024.m4s").is_none());
    assert_eq!(source.read("audio-init1-1024.m4s").unwrap().0, second);
}
