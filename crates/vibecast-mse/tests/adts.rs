use std::{
    io::Write,
    process::{Command, Stdio},
};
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

fn pcm(format: &str, data: &[u8]) -> Vec<u8> {
    let mut child = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-xerror",
            "-protocol_whitelist",
            "pipe",
            "-f",
            format,
            "-i",
            "pipe:0",
            "-f",
            "s16le",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut pipe = child.stdin.take().unwrap();
    let result = std::thread::scope(|scope| {
        scope.spawn(move || pipe.write_all(data).unwrap());
        child.wait_with_output().unwrap()
    });
    assert!(result.status.success());
    result.stdout
}

#[test]
#[ignore = "requires ffmpeg"]
fn decoded_audio_matches_across_fragment_boundaries() {
    for (rate, channels) in [(44100, 1), (48000, 2)] {
        let result = Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                &format!("sine=frequency=523:sample_rate={rate}"),
                "-t",
                "1.25",
                "-ac",
                &channels.to_string(),
                "-c:a",
                "aac",
                "-b:a",
                "64k",
                "-f",
                "adts",
                "pipe:1",
            ])
            .output()
            .unwrap();
        assert!(result.status.success());
        let source = Presentation::default();
        assert!(source.set_sequence("audio", true));
        for part in result.stdout.chunks(3011) {
            source.append_adts(part, WINDOW).unwrap();
        }
        let duration = source.end().unwrap();
        let mpd = source.read(source.entry()).unwrap().0;
        let xml = std::str::from_utf8(&mpd).unwrap();
        let mut bytes = source.read("audio.mp4").unwrap().0.to_vec();
        for segment in xml.split("<S t=\"").skip(1) {
            let time = segment.split('"').next().unwrap();
            bytes.extend_from_slice(&source.read(&format!("audio-{time}.m4s")).unwrap().0);
        }
        let original = pcm("aac", &result.stdout);
        let converted = pcm("mov", &bytes);
        assert!(duration > 1.25);
        assert_eq!(
            (duration * f64::from(rate)).round() as usize * 2 * channels,
            original.len()
        );
        assert_eq!(converted.len(), original.len());
        assert!(converted == original);
    }
}
