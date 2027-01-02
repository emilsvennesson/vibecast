//! WPT streams remain encrypted. No license service or content keys are needed.
use base64::{engine::general_purpose::STANDARD, Engine as _};
use std::path::PathBuf;
use uuid::Uuid;
use vibecast_mse::Presentation;

fn clip(kind: &str) -> Vec<u8> {
    let name = match kind {
        "audio" => "audio_aac-lc_128k_enc_dashinit.mp4",
        "video" => "video_512x288_h264-360k_enc_dashinit.mp4",
        _ => unreachable!(),
    };
    let root = PathBuf::from(std::env::var_os("WPT_ROOT").unwrap());
    std::fs::read(root.join("encrypted-media/content").join(name)).unwrap()
}

fn offset(bytes: &[u8], tag: &[u8; 4]) -> usize {
    bytes.windows(4).position(|w| w == tag).unwrap() - 4
}

#[test]
#[ignore = "requires WPT_ROOT"]
fn encrypted_fragments_keep_initialization_and_sample_metadata() {
    for kind in ["audio", "video"] {
        let input = clip(kind);
        let source = Presentation::default();
        for chunk in input.chunks(997) {
            source
                .append(kind, chunk)
                .unwrap_or_else(|| panic!("{kind} append"));
        }
        source.end().unwrap();
        let mpd = source.read(source.entry()).unwrap().0;
        let doc = roxmltree::Document::parse(std::str::from_utf8(&mpd).unwrap()).unwrap();
        let rep = doc
            .descendants()
            .find(|n| n.has_tag_name("Representation"))
            .unwrap();
        let codec = rep.attribute("codecs").unwrap();
        assert!(codec.starts_with(if kind == "video" {
            "avc1."
        } else {
            "mp4a.40.2"
        }));
        let template = rep
            .children()
            .find(|n| n.has_tag_name("SegmentTemplate"))
            .unwrap();
        let init = source
            .read(template.attribute("initialization").unwrap())
            .unwrap()
            .0;
        assert!(init[..] == input[..offset(&input, b"sidx")]);
        let ns = "urn:mpeg:cenc:2013";
        let mut descriptors = rep
            .parent()
            .unwrap()
            .children()
            .filter(|n| n.has_tag_name("ContentProtection"));
        let scheme = descriptors.next().unwrap();
        assert_eq!(
            scheme.attribute("schemeIdUri"),
            Some("urn:mpeg:dash:mp4protection:2011")
        );
        assert_eq!(scheme.attribute("value"), Some("cenc"));
        let kid = offset(&init, b"tenc") + 16;
        let expected = Uuid::from_slice(&init[kid..kid + 16]).unwrap();
        assert_eq!(
            scheme.attribute((ns, "default_KID")),
            Some(expected.to_string().as_str())
        );
        let mut pos = offset(&init, b"pssh");
        for _ in 0..2 {
            let item = descriptors.next().unwrap();
            let system = Uuid::from_slice(&init[pos + 12..pos + 28]).unwrap();
            assert_eq!(
                item.attribute("schemeIdUri"),
                Some(system.urn().to_string().as_str())
            );
            let text = item
                .children()
                .find(|n| n.has_tag_name((ns, "pssh")))
                .unwrap()
                .text()
                .unwrap();
            let size = u32::from_be_bytes(init[pos..pos + 4].try_into().unwrap()) as usize;
            assert!(STANDARD.decode(text).unwrap() == init[pos..pos + size]);
            pos += size;
        }
        assert!(descriptors.next().is_none());
        let mut segments = Vec::new();
        for s in template.descendants().filter(|n| n.has_tag_name("S")) {
            let path = template
                .attribute("media")
                .unwrap()
                .replace("$Time$", s.attribute("t").unwrap());
            segments.extend_from_slice(&source.read(&path).unwrap().0);
        }
        assert!(segments[..] == input[init.len()..]);
        assert_eq!(source.retained_bytes(), input.len());
        source.remove_track(kind);
        assert_eq!(source.retained_bytes(), 0);
    }
}

#[test]
#[ignore = "requires WPT_ROOT"]
fn malformed_auxiliary_metadata_never_reaches_the_player() {
    let input = clip("video");
    let split = offset(&input, b"sidx");
    for (tag, byte) in [
        (b"tenc", 15), // IV length
        (b"pssh", 31), // payload size
        (b"sgpd", 27), // sample group IV length
        (b"saio", 31), // auxiliary offset
        (b"saiz", 25), // first record length
        (b"senc", 15), // sample count
        (b"senc", 31), // first protected subsample length
    ] {
        let mut damaged = input.clone();
        let pos = offset(&input, tag) + byte;
        damaged[pos] ^= 1;
        let source = Presentation::default();
        assert!(source.append("video", &damaged).is_none(), "{tag:?} {byte}");
        assert!(source.ranges("video").is_empty());
        assert!(source.read(source.entry()).is_none());
        assert_eq!(source.retained_bytes(), if pos < split { 0 } else { split });
        source.append("video", &input).unwrap();
        assert!(source.read(source.entry()).is_some());
    }
}

#[test]
#[ignore = "requires WPT_ROOT"]
fn unsupported_encrypted_edits_leave_existing_fragments_intact() {
    let input = clip("audio");
    let source = Presentation::default();
    source.append("audio", &input).unwrap();
    let before = source.ranges("audio");
    assert!(!source.remove("audio", 0.5, 1.0));
    assert_eq!(source.ranges("audio"), before);
    assert_eq!(source.retained_bytes(), input.len());
    assert!(source.read(source.entry()).is_some());
}

#[test]
#[ignore = "requires WPT_ROOT"]
fn separate_tracks_keep_distinct_key_ids_across_manifest_refreshes() {
    let source = Presentation::default();
    let mut ids = Vec::new();
    for kind in ["audio", "video"] {
        let input = clip(kind);
        let kid = offset(&input, b"tenc") + 16;
        ids.push((kind, Uuid::from_slice(&input[kid..kid + 16]).unwrap()));
        source.append(kind, &input).unwrap();
    }
    assert_ne!(ids[0].1, ids[1].1);
    for sealed in [false, true] {
        if sealed {
            source.end().unwrap();
        }
        let mpd = source.read(source.entry()).unwrap().0;
        let doc = roxmltree::Document::parse(std::str::from_utf8(&mpd).unwrap()).unwrap();
        for (kind, kid) in &ids {
            let set = doc
                .descendants()
                .find(|n| {
                    n.has_tag_name("AdaptationSet") && n.attribute("contentType") == Some(*kind)
                })
                .unwrap();
            let declared = set
                .children()
                .find_map(|n| n.attribute(("urn:mpeg:cenc:2013", "default_KID")));
            assert_eq!(declared, Some(kid.to_string().as_str()));
        }
    }
}
