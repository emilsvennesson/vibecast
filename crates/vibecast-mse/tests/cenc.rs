//! WPT streams remain encrypted. No license service or content keys are needed.
use base64::{engine::general_purpose::STANDARD, Engine as _};
use mp4_atom::{Decode, Moof};
use std::path::PathBuf;
use uuid::Uuid;
use vibecast_mse::Presentation;

fn clip(kind: &str) -> Vec<u8> {
    let name = match kind {
        "audio" => "audio_aac-lc_128k_enc_dashinit.mp4",
        "video" => "video_512x288_h264-360k_enc_dashinit.mp4",
        "rotating" => "video_512x288_h264-360k_enc_2keys_2sess.mp4",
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
fn track_and_fragment_key_descriptions_use_separate_indices() {
    let input = clip("rotating");
    let mut init = input[..offset(&input, b"moof")].to_vec();
    let descriptions = box_bytes(&input, b"sgpd");
    let end = offset(&init, b"stbl") + box_bytes(&init, b"stbl").len();
    for tag in [b"moov", b"trak", b"mdia", b"minf", b"stbl"] {
        let start = offset(&init, tag);
        let size = box_bytes(&init, tag).len() + descriptions.len();
        init[start..start + 4].copy_from_slice(&(size as u32).to_be_bytes());
    }
    init.splice(end..end, descriptions.iter().copied());
    let mut fragments = input[offset(&input, b"moof")..].to_vec();
    let index = offset(&fragments, b"sbgp") + 24;
    let source = Presentation::default();
    source.append("video", &init).unwrap();
    fragments[index..index + 4].copy_from_slice(&3u32.to_be_bytes());
    assert!(source.append("video", &fragments).is_none());
    fragments[index..index + 4].copy_from_slice(&1u32.to_be_bytes());
    source.append("video", &fragments).unwrap();
    assert!(box_bytes(&first_segment(&source), b"sbgp") == box_bytes(&fragments, b"sbgp"));
}

#[test]
#[ignore = "requires WPT_ROOT"]
fn invalid_key_rotation_runs_do_not_publish_media() {
    let input = clip("rotating");
    let group = offset(&input, b"sbgp");
    // No track-level table, two fragment descriptions and 48 samples.
    for (field, value) in [
        (24, 1u32),
        (24, 0x10000),
        (24, 0x10003),
        (20, 11),
        (20, u32::MAX),
    ] {
        let mut damaged = input.clone();
        damaged[group + field..group + field + 4].copy_from_slice(&value.to_be_bytes());
        let source = Presentation::default();
        assert!(
            source.append("video", &damaged).is_none(),
            "{field} {value}"
        );
        assert!(source.ranges("video").is_empty());
        assert!(source.read(source.entry()).is_none());
        source.append("video", &input).unwrap();
    }
}

#[test]
#[ignore = "requires WPT_ROOT"]
fn trimming_rotating_video_retains_partial_runs_and_ungrouped_samples() {
    let mut input = clip("rotating");
    let group = offset(&input, b"sbgp");
    // Use the track default for the first run and the last seven samples.
    input[group + 24..group + 28].fill(0);
    input[group + 52..group + 56].copy_from_slice(&1u32.to_be_bytes());
    for (cut, expected) in [
        (0.5, vec![(10, 0), (2, 0x10002)]),
        (
            1.875,
            vec![
                (10, 0),
                (10, 0x10002),
                (10, 0x10001),
                (10, 0x10002),
                (1, 0x10001),
            ],
        ),
    ] {
        let source = Presentation::default();
        source.append("video", &input).unwrap();
        assert!(source.remove("video", cut, 2.0));
        let segment = first_segment(&source);
        let moof = Moof::decode(&mut segment.as_slice()).unwrap();
        let track = &moof.traf[0];
        let mapping: Vec<_> = track.sbgp[0]
            .entries
            .iter()
            .map(|r| (r.sample_count, r.group_description_index))
            .collect();
        assert_eq!(mapping, expected);
        assert_eq!(track.saiz[0].sample_count, (cut * 24.) as u32);
        assert!(box_bytes(&segment, b"sgpd") == box_bytes(&input, b"sgpd"));
        let replay = Presentation::default();
        replay
            .append("video", &input[..offset(&input, b"moof")])
            .unwrap();
        replay.append("video", &segment).unwrap();
    }
}

#[test]
#[ignore = "requires WPT_ROOT"]
fn cuts_follow_the_iv_size_of_each_rotation_run() {
    // Metadata-only fixture. Extend the IVs of the second description
    // in the first fragment, leaving the encrypted payload untouched.
    let mut input = clip("rotating");
    let group = offset(&input, b"sgpd");
    input[group + 47] = 16;
    // A valid IV size still has to match the actual auxiliary records.
    let rejected = Presentation::default();
    assert!(rejected.append("video", &input).is_none());
    assert!(rejected.ranges("video").is_empty());
    let sizes = offset(&input, b"saiz") + 25;
    let records = offset(&input, b"senc") + 16;
    let mut pos = records;
    for i in 0..48 {
        if matches!(i, 10..20 | 30..40) {
            input.splice(pos..pos, [0; 8]);
            input[sizes + i] += 8;
        }
        pos += usize::from(input[sizes + i]);
    }
    for (tag, field) in [(b"moof", 0), (b"traf", 0), (b"senc", 0), (b"trun", 16)] {
        let start = offset(&input, tag) + field;
        let field = &mut input[start..start + 4];
        let value = u32::from_be_bytes(field[..].try_into().unwrap());
        field.copy_from_slice(&(value + 160).to_be_bytes());
    }
    let keep: usize = input[sizes..sizes + 12]
        .iter()
        .map(|&n| usize::from(n))
        .sum();
    for inline in [true, false] {
        let source = Presentation::default();
        if !inline {
            input[records - 12..records - 8].copy_from_slice(b"free");
        }
        source.append("video", &input).unwrap();
        assert!(source.remove("video", 0.5, 2.0));
        let segment = first_segment(&source);
        assert!(box_bytes(&segment, b"senc")[16..] == input[records..records + keep]);
        let replay = Presentation::default();
        replay
            .append("video", &input[..offset(&input, b"moof")])
            .unwrap();
        replay.append("video", &segment).unwrap();
    }
}

#[test]
#[ignore = "requires WPT_ROOT"]
fn fragment_local_key_rotation_survives_dash_packaging() {
    let input = clip("rotating");
    let source = Presentation::default();
    source
        .append("video", &input)
        .expect("append rotating video");
    source.end().unwrap();
    let mpd = source.read(source.entry()).unwrap().0;
    let doc = roxmltree::Document::parse(std::str::from_utf8(&mpd).unwrap()).unwrap();
    let template = doc
        .descendants()
        .find(|n| n.has_tag_name("SegmentTemplate"))
        .unwrap();
    let mut output = source
        .read(template.attribute("initialization").unwrap())
        .unwrap()
        .0
        .to_vec();
    for s in template.descendants().filter(|n| n.has_tag_name("S")) {
        let path = template
            .attribute("media")
            .unwrap()
            .replace("$Time$", s.attribute("t").unwrap());
        output.extend_from_slice(&source.read(&path).unwrap().0);
    }
    assert!(input == output);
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
        assert!(source.has_encrypted_media());
        source.select_track(kind, false);
        assert!(!source.has_encrypted_media());
        source.select_track(kind, true);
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
fn independent_encryption_records_keep_their_layout_and_reject_corruption() {
    for kind in ["audio", "video"] {
        let input = clip(kind);
        for inline in [true, false] {
            let mut bytes = input.clone();
            for tag in [b"saio", b"saiz", b"senc"] {
                if inline == (tag != b"senc") {
                    let pos = offset(&input, tag);
                    bytes[pos + 4..pos + 8].copy_from_slice(b"free");
                }
            }
            let source = Presentation::default();
            source.append(kind, &bytes).unwrap();
            source.end().unwrap();
            let original = box_bytes(&bytes, b"moof");
            let output = first_segment(&source);
            assert!(box_bytes(&output, b"moof") == original);

            if inline {
                let pos = offset(&bytes, b"senc") + 15;
                bytes[pos] ^= 1;
            } else {
                let pos = offset(&bytes, b"saio") + 24;
                bytes[pos..pos + 8].fill(0xff);
            }
            let rejected = Presentation::default();
            assert!(rejected.append(kind, &bytes).is_none());
            assert!(rejected.ranges(kind).is_empty());
        }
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
fn encrypted_edits_keep_sample_mapping_and_offsets() {
    for kind in ["audio", "video"] {
        let input = clip(kind);
        let source = Presentation::default();
        source.append(kind, &input).unwrap();
        let original = &input[offset(&input, b"moof")..];
        let (start, end, keep) = if kind == "audio" {
            // 48 kHz AAC with two priming packets in the edit list.
            (0.512, 1.024, vec![0..26, 50..93])
        } else {
            // The next random access point is at two seconds.
            (0.5, 1.0, std::iter::once(0..12).collect())
        };
        assert!(source.remove(kind, start, end));
        let mpd = source.read(source.entry()).unwrap().0;
        let doc = roxmltree::Document::parse(std::str::from_utf8(&mpd).unwrap()).unwrap();
        let template = doc
            .descendants()
            .find(|n| n.has_tag_name("SegmentTemplate"))
            .unwrap();
        let mut segments = template.descendants().filter(|n| n.has_tag_name("S"));
        let (samples, group) = records(original);
        let replay = Presentation::default();
        replay
            .append(kind, &input[..offset(&input, b"sidx")])
            .unwrap();
        for range in keep {
            let time = segments.next().unwrap().attribute("t").unwrap();
            let url = template.attribute("media").unwrap().replace("$Time$", time);
            let output = source.read(&url).unwrap().0;
            replay.append(kind, &output).unwrap();
            assert!(box_bytes(&output, b"sgpd") == box_bytes(original, b"sgpd"));
            let (retained, mapping) = records(&output);
            assert_eq!(mapping, group);
            assert_eq!(retained.len(), range.len());
            assert!(retained == samples[range]);
        }
    }
}

fn box_bytes<'a>(input: &'a [u8], tag: &[u8; 4]) -> &'a [u8] {
    let pos = offset(input, tag);
    let len = u32::from_be_bytes(input[pos..pos + 4].try_into().unwrap()) as usize;
    &input[pos..pos + len]
}

#[test]
#[ignore = "requires WPT_ROOT"]
fn fragment_local_pssh_survives_unsupported_cut() {
    let input = clip("audio");
    let pssh = box_bytes(&input, b"pssh");
    let mut fragment = box_bytes(&input, b"moof").to_vec();
    let data_offset = offset(&fragment, b"trun") + 16;
    fragment.extend_from_slice(pssh);
    let size = fragment.len() as u32;
    fragment[..4].copy_from_slice(&size.to_be_bytes());
    fragment[data_offset..data_offset + 4].copy_from_slice(&(size + 8).to_be_bytes());
    fragment.extend_from_slice(box_bytes(&input, b"mdat"));
    let source = Presentation::default();
    source
        .append("audio", &input[..offset(&input, b"sidx")])
        .unwrap();
    source.append("audio", &fragment).unwrap();
    let ranges = source.ranges("audio");
    let bytes = source.retained_bytes();
    assert!(!source.remove("audio", 0.512, 1.024));
    assert_eq!(ranges, source.ranges("audio"));
    assert_eq!(bytes, source.retained_bytes());
    assert!(first_segment(&source)[..] == fragment);
}

fn first_segment(source: &Presentation) -> Vec<u8> {
    let mpd = source.read(source.entry()).unwrap().0;
    let doc = roxmltree::Document::parse(std::str::from_utf8(&mpd).unwrap()).unwrap();
    let template = doc
        .descendants()
        .find(|n| n.has_tag_name("SegmentTemplate"))
        .unwrap();
    let time = template
        .descendants()
        .find(|n| n.has_tag_name("S"))
        .unwrap()
        .attribute("t")
        .unwrap();
    source
        .read(&template.attribute("media").unwrap().replace("$Time$", time))
        .unwrap()
        .0
        .to_vec()
}

#[test]
#[ignore = "requires WPT_ROOT"]
fn shifted_append_window_keeps_only_matching_audio_records() {
    let input = clip("audio");
    let source = Presentation::default();
    assert!(source.set_timestamp_offset("audio", 1.0));
    let window = vibecast_mse::TimeRange {
        start: 1.512,
        end: 2.024,
    };
    source.append_window("audio", &input, window).unwrap();
    assert_eq!(source.ranges("audio"), vec![window.start, window.end]);
    let output = first_segment(&source);
    assert!(records(&output).0 == records(&input[offset(&input, b"moof")..]).0[26..50]);
}

#[test]
#[ignore = "requires WPT_ROOT"]
fn overlapping_audio_never_inserts_unprotected_silence() {
    let input = clip("audio");
    let source = Presentation::default();
    source.append("audio", &input).unwrap();
    let ranges = source.ranges("audio");
    let original = first_segment(&source);
    assert!(source.set_timestamp_offset("audio", 0.51));
    assert!(source
        .append("audio", &input[offset(&input, b"moof")..])
        .is_none());
    assert_eq!(source.ranges("audio"), ranges);
    assert!(first_segment(&source) == original);
}

type Record<'a> = (&'a [u8], &'a [u8]);

fn records(fragment: &[u8]) -> (Vec<Record<'_>>, u32) {
    let moof = Moof::decode(&mut &fragment[..]).unwrap();
    let traf = &moof.traf[0];
    let senc = traf.senc.as_ref().unwrap();
    let sizes = &traf.saiz[0];
    let mut pos = traf.saio[0].offsets[0] as usize;
    assert_eq!(pos, offset(fragment, b"senc") + 16);
    let mut media = traf.trun[0].data_offset.unwrap() as usize;
    assert_eq!(media, offset(fragment, b"mdat") + 8);
    let mut records = Vec::new();
    for sample in traf.trun.iter().flat_map(|run| run.samples.iter()) {
        let size = sample.size.or(traf.tfhd.default_sample_size).unwrap() as usize;
        let aux = match sizes.default_sample_info_size {
            0 => sizes.sample_info_size[records.len()],
            n => n,
        } as usize;
        records.push((&fragment[media..media + size], &fragment[pos..pos + aux]));
        media += size;
        pos += aux;
    }
    assert_eq!(pos, offset(fragment, b"senc") + 12 + senc.data.len());
    assert_eq!(
        records.len(),
        u32::from_be_bytes(senc.data[..4].try_into().unwrap()) as usize
    );
    assert_eq!(records.len(), sizes.sample_count as usize);
    assert_eq!(records.len(), traf.sbgp[0].entries[0].sample_count as usize);
    (records, traf.sbgp[0].entries[0].group_description_index)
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

// Combine one fragment from each pinned stream. Both use track 1, version
// zero tkhd and a single run. Preserve each track's original media bytes.
fn multiplexed() -> (Vec<u8>, Vec<u8>) {
    let video = clip("video");
    let mut audio = clip("audio");
    for (tag, field) in [(b"tkhd", 20), (b"trex", 12), (b"tfhd", 12)] {
        let start = offset(&audio, tag) + field;
        audio[start..start + 4].copy_from_slice(&2u32.to_be_bytes());
    }
    let mut init = video[..offset(&video, b"sidx")].to_vec();
    let trex = box_bytes(&audio, b"trex");
    let trak = box_bytes(&audio, b"trak");
    let mvex = offset(&init, b"mvex");
    let end = mvex + box_bytes(&init, b"mvex").len();
    init.splice(end..end, trex.iter().copied());
    init[mvex..mvex + 4].copy_from_slice(&((end - mvex + trex.len()) as u32).to_be_bytes());
    init.extend_from_slice(trak);
    let movie = offset(&init, b"moov");
    let size = (init.len() - movie) as u32;
    init[movie..movie + 4].copy_from_slice(&size.to_be_bytes());

    let mut fragment = box_bytes(&video, b"moof").to_vec();
    let audio_start = fragment.len();
    fragment.extend_from_slice(box_bytes(&audio, b"traf"));
    let size = fragment.len() as u32;
    fragment[..4].copy_from_slice(&size.to_be_bytes());
    // Version 1 saio with auxiliary type and one 64-bit offset.
    let aux = audio_start + offset(&fragment[audio_start..], b"saio") + 24;
    let iv = audio_start + offset(&fragment[audio_start..], b"senc") + 16;
    fragment[aux..aux + 8].copy_from_slice(&(iv as u64).to_be_bytes());
    for (start, clip) in [(0, &video), (audio_start, &audio)] {
        let run = start + offset(&fragment[start..], b"trun") + 16;
        let pos = fragment.len() as u32 + 8;
        fragment[run..run + 4].copy_from_slice(&pos.to_be_bytes());
        fragment.extend_from_slice(box_bytes(clip, b"mdat"));
    }
    (init, fragment)
}

#[test]
#[ignore = "requires WPT_ROOT"]
fn muxed_tracks_rebase_auxiliary_offsets_independently() {
    let (init, fragment) = multiplexed();
    check_mux(&init, &fragment);
    let mut auxiliary = fragment.clone();
    let first = offset(&fragment, b"traf");
    let second = first + box_bytes(&fragment, b"traf").len();
    for start in [first, second] {
        let pos = start + offset(&fragment[start..], b"senc") + 4;
        auxiliary[pos..pos + 4].copy_from_slice(b"free");
        check_mux(&init, &auxiliary);
    }
}

fn check_mux(init: &[u8], fragment: &[u8]) {
    let source = Presentation::default();
    source
        .append("mux", init)
        .expect("protected initialization");
    let mut invalid = fragment.to_vec();
    let second = offset(fragment, b"traf") + box_bytes(fragment, b"traf").len();
    let aux = second + offset(&fragment[second..], b"saio") + 31;
    invalid[aux] ^= 1;
    assert!(source.append("mux", &invalid).is_none());
    assert!(source.read(source.entry()).is_none());
    for chunk in fragment.chunks(701) {
        source.append("mux", chunk).expect("protected fragment");
    }
    let mpd = source.read(source.entry()).unwrap().0;
    let doc = roxmltree::Document::parse(std::str::from_utf8(&mpd).unwrap()).unwrap();
    for kind in ["audio", "video"] {
        let set = doc
            .descendants()
            .find(|n| n.attribute("contentType") == Some(kind))
            .unwrap();
        let template = set
            .descendants()
            .find(|n| n.has_tag_name("SegmentTemplate"))
            .unwrap();
        let single = source
            .read(template.attribute("initialization").unwrap())
            .unwrap()
            .0;
        assert!(box_bytes(&single, b"pssh") == box_bytes(init, b"pssh"));
        let time = template
            .descendants()
            .find(|n| n.has_tag_name("S"))
            .unwrap()
            .attribute("t")
            .unwrap();
        let output = source
            .read(&template.attribute("media").unwrap().replace("$Time$", time))
            .unwrap()
            .0;
        let original = clip(kind);
        assert!(box_bytes(&single, b"sinf") == box_bytes(&original, b"sinf"));
        assert!(records(&output) == records(&original[offset(&original, b"moof")..]));
        let replay = Presentation::default();
        replay.append(kind, &single).unwrap();
        replay.append(kind, &output).unwrap();
    }
}

#[test]
#[ignore = "requires WPT_ROOT"]
fn video_only_mux_keeps_encrypted_samples() {
    let source = Presentation::default();
    let input = clip("video");
    source.append("mux", &input).unwrap();
    let output = first_segment(&source);
    assert!(records(&output) == records(&input[offset(&input, b"moof")..]));
    source.remove_track("mux");
    assert_eq!(source.retained_bytes(), 0);
}

#[test]
#[ignore = "requires WPT_ROOT"]
fn init_data_follows_input_box_boundaries_before_splitting() {
    let (init, fragment) = multiplexed();
    let source = Presentation::default();
    let full = vibecast_mse::TimeRange {
        start: 0.,
        end: f64::INFINITY,
    };
    let append = |data: &[u8]| source.append_mp4("mux", data, full).unwrap();
    let start = offset(&init, b"pssh");
    let middle = start + box_bytes(&init, b"pssh").len();
    let end = middle + box_bytes(&init[middle..], b"pssh").len();
    assert!(append(&init[..middle + 3]).is_empty());
    let events = append(&init[middle + 3..]);
    assert!(events == [&init[start..end]]);
    assert!(append(&fragment).is_empty());
    let repeated = append(&[init.as_slice(), init.as_slice()].concat());
    assert!(repeated == [&init[start..end], &init[start..end]]);
    let mut separated = init.clone();
    separated.splice(middle..middle, *b"\0\0\0\x08free");
    let movie = offset(&separated, b"moov");
    let len = (separated.len() - movie) as u32;
    separated[movie..movie + 4].copy_from_slice(&len.to_be_bytes());
    assert!(append(&separated) == [&init[start..middle], &init[middle..end]]);
}

#[test]
#[ignore = "requires WPT_ROOT"]
fn clear_track_with_version_one_pssh_still_plays() {
    let dir = PathBuf::from(std::env::var_os("WPT_ROOT").unwrap()).join("media-source/mp4");
    let source = Presentation::default();
    let init = std::fs::read(dir.join("h264-starvation-init.mp4")).unwrap();
    let media = std::fs::read(dir.join("h264-starvation-media.mp4")).unwrap();
    let groups = source
        .append_mp4(
            "video",
            &init,
            vibecast_mse::TimeRange {
                start: 0.,
                end: f64::INFINITY,
            },
        )
        .unwrap();
    assert!(groups == [box_bytes(&init, b"pssh")]);
    source.append("video", &media).unwrap();
    assert!(!source.has_encrypted_media());
    assert!(source.read(source.entry()).is_some());
}

#[test]
#[ignore = "requires WPT_ROOT"]
fn inline_edits_preserve_optional_tables_and_sample_records() {
    for (kind, start, end, keep) in [("audio", 0.512, 1.024, 26..50), ("video", 0., 0.5, 0..12)] {
        let input = clip(kind);
        let samples = records(&input[offset(&input, b"moof")..]).0;
        let expected = &samples[keep];
        for (sizes, offsets) in [(false, false), (true, false), (false, true)] {
            let mut bytes = input.clone();
            for (present, tag) in [(sizes, b"saiz"), (offsets, b"saio")] {
                if !present {
                    let pos = offset(&input, tag);
                    bytes[pos + 4..pos + 8].copy_from_slice(b"free");
                }
            }
            let source = Presentation::default();
            source
                .append_window(kind, &bytes, vibecast_mse::TimeRange { start, end })
                .unwrap();
            let output = first_segment(&source);
            let moof = Moof::decode(&mut output.as_slice()).unwrap();
            let traf = &moof.traf[0];
            assert_eq!(traf.saiz.len(), usize::from(sizes));
            assert_eq!(traf.saio.len(), usize::from(offsets));
            let data = &traf.senc.as_ref().unwrap().data;
            assert_eq!(data[..4], (expected.len() as u32).to_be_bytes());
            assert!(data[4..].iter().eq(expected.iter().flat_map(|s| s.1)));
            assert!(box_bytes(&output, b"mdat")[8..]
                .iter()
                .eq(expected.iter().flat_map(|s| s.0)));
            let replay = Presentation::default();
            replay
                .append(kind, &input[..offset(&input, b"sidx")])
                .unwrap();
            replay.append(kind, &output).unwrap();
        }
    }
}

#[test]
#[ignore = "requires WPT_ROOT"]
fn auxiliary_only_edits_relocate_validated_records() {
    for (kind, start, end, keep) in [("audio", 0.512, 1.024, 26..50), ("video", 0., 0.5, 0..12)] {
        let input = clip(kind);
        let samples = records(&input[offset(&input, b"moof")..]).0;
        let mut bytes = input.clone();
        let pos = offset(&input, b"senc");
        bytes[pos + 4..pos + 8].copy_from_slice(b"free");
        let source = Presentation::default();
        source
            .append_window(kind, &bytes, vibecast_mse::TimeRange { start, end })
            .unwrap();
        let output = first_segment(&source);
        assert!(records(&output).0 == samples[keep]);
        let replay = Presentation::default();
        replay
            .append(kind, &input[..offset(&input, b"sidx")])
            .unwrap();
        replay.append(kind, &output).unwrap();
    }
}

#[test]
fn encrypted_chunks_keep_ciphertext_and_subsample_offsets_across_appends() {
    use vibecast_mse::{CencSample, ChunkConfig, EncodedChunk, TimeRange};
    let p = Presentation::default();
    let config = ChunkConfig::Vp9 {
        level: 10,
        coded_size: Some((320, 180)),
    };
    let window = TimeRange { start: 0., end: 5. };
    let chunk = |key, timestamp_us, id, encrypted| EncodedChunk {
        key,
        timestamp_us,
        duration_us: 100_000,
        data: vec![if key { 0x82 } else { 0x86 }; 33],
        protection: Some(CencSample {
            key_id: [id; 16],
            iv: vec![(timestamp_us / 100_000) as u8; 16],
            subsamples: vec![(2, encrypted)],
        }),
    };
    assert!(p
        .append_encoded(
            config,
            &[chunk(true, 0, 1, 31), chunk(false, 100_000, 1, 32)],
            window
        )
        .is_none());
    assert!(p.ranges("video").is_empty());
    p.append_encoded(config, &[chunk(true, 0, 1, 31)], window)
        .unwrap();
    assert!(p.has_encrypted_media());
    let mut wrong_iv = chunk(false, 100_000, 2, 31);
    wrong_iv.protection.as_mut().unwrap().iv.truncate(7);
    assert!(p.append_encoded(config, &[wrong_iv], window).is_none());
    let mut clear = chunk(false, 100_000, 1, 31);
    clear.protection = None;
    assert!(p.append_encoded(config, &[clear], window).is_none());
    let mut shorter = chunk(false, 100_000, 1, 31);
    shorter.protection.as_mut().unwrap().iv.truncate(8);
    p.append_encoded(config, &[shorter], window).unwrap();
    p.append_encoded(
        config,
        &[chunk(false, 200_000, 2, 31), chunk(false, 300_000, 1, 31)],
        window,
    )
    .unwrap();
    p.append_encoded(config, &[chunk(true, 400_000, 2, 31)], window)
        .unwrap();
    p.end().unwrap();
    let mpd = p.read(p.entry()).unwrap().0;
    let xml = std::str::from_utf8(&mpd).unwrap();
    for id in [1, 2] {
        assert!(xml.contains(&Uuid::from_bytes([id; 16]).to_string()));
    }
    let doc = roxmltree::Document::parse(xml).unwrap();
    assert_eq!(
        doc.descendants()
            .filter(|n| n.has_tag_name("Period"))
            .count(),
        2
    );
    let mut count = 0;
    for template in doc
        .descendants()
        .filter(|n| n.has_tag_name("SegmentTemplate"))
    {
        let init = p
            .read(template.attribute("initialization").unwrap())
            .unwrap()
            .0;
        assert!(init.windows(4).any(|s| s == b"encv"));
        let check = Presentation::default();
        check.append("video", &init).unwrap();
        for seg in template.descendants().filter(|n| n.has_tag_name("S")) {
            let path = template
                .attribute("media")
                .unwrap()
                .replace("$Time$", seg.attribute("t").unwrap());
            let bytes = p.read(&path).unwrap().0;
            check.append("video", &bytes).unwrap();
            let moof = Moof::decode(&mut bytes.as_ref()).unwrap();
            let traf = &moof.traf[0];
            assert_eq!(
                traf.saio[0].offsets[0] as usize,
                offset(&bytes, b"senc") + 16
            );
            let width = if count == 1 { 8 } else { 16 };
            assert_eq!(traf.saiz[0].default_sample_info_size, width + 8);
            if matches!(count, 1 | 2) {
                let run = &traf.sbgp[0].entries[0];
                assert_eq!(run.group_description_index, 0x10001);
                assert_eq!(run.sample_count, 1);
                let mut expected = vec![0, 0, 1, width];
                expected.extend([count as u8; 16]);
                assert_eq!(
                    traf.sgpd[0].entries[0].entry,
                    mp4_atom::AnySampleGroupEntry::UnknownGroupingType(
                        mp4_atom::FourCC::new(b"seig"),
                        expected
                    )
                );
            } else {
                assert!(traf.sgpd.is_empty() && traf.sbgp.is_empty());
            }
            let iv = count as u8;
            let record = &traf.senc.as_ref().unwrap().data;
            let end = 4 + usize::from(width);
            assert_eq!(record[4..end], vec![iv; usize::from(width)]);
            assert_eq!(record[end..], [0, 1, 0, 2, 0, 0, 0, 31]);
            assert_eq!(
                bytes[traf.trun[0].data_offset.unwrap() as usize..],
                [if matches!(count, 1..=3) { 0x86 } else { 0x82 }; 33]
            );
            count += 1;
        }
    }
    assert_eq!(count, 5);
}

#[test]
fn encrypted_opus_period_requires_keys_until_its_last_sample_is_removed() {
    use vibecast_mse::{CencSample, ChunkConfig, EncodedChunk, TimeRange};
    let p = Presentation::default();
    let config = ChunkConfig::Opus { channels: 2 };
    let window = TimeRange { start: 0., end: 1. };
    let mut packet = EncodedChunk {
        key: true,
        timestamp_us: 0,
        duration_us: 20_000,
        data: vec![0x1c, 2, 3],
        protection: Some(CencSample {
            key_id: [1; 16],
            iv: vec![2; 7],
            subsamples: vec![],
        }),
    };
    assert!(p
        .append_encoded(config, std::slice::from_ref(&packet), window)
        .is_none());
    assert!(p.ranges("audio").is_empty());
    packet.protection.as_mut().unwrap().iv.push(2);
    p.append_encoded(config, std::slice::from_ref(&packet), window)
        .unwrap();
    assert!(p.has_encrypted_media());
    p.change_type("audio");
    packet.timestamp_us = 20_000;
    packet.protection = None;
    packet.data = vec![0xfc, 0xff, 0xfe];
    p.append_encoded(config, &[packet], window).unwrap();
    assert!(p.has_encrypted_media());
    assert!(p.remove("audio", 0., 0.02));
    assert_eq!(p.ranges("audio"), [0.02, 0.04]);
    assert!(!p.has_encrypted_media());
}
