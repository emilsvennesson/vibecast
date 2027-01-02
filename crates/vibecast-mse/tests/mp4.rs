//! Timing checks for upstream WPT MP4 fixtures.
use std::path::PathBuf;
use vibecast_mse::Presentation;

#[test]
#[ignore = "requires WPT_ROOT"]
fn end_of_stream_with_sub_microsecond_frames() {
    // Match SourceBuffer-short-frame-endOfStream.html. Check the timeline
    // directly because FFprobe treats the 32-bit timescale as signed.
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
    assert_eq!(template.attribute("timescale"), Some("4096000000"));
    let segment = template
        .descendants()
        .find(|n| n.has_tag_name("S"))
        .unwrap();
    assert_eq!(segment.attribute("t"), Some("1024"));
    assert_eq!(segment.attribute("d"), Some("4096"));
    assert!(source.read("video-1024.m4s").is_some());
}
