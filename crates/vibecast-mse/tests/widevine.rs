//! Optional real-world packaging check using the public Shaka demo fixture.
use vibecast_mse::Presentation;

#[test]
#[ignore = "requires SINTEL_VIDEO pointing to complete fMP4 fragments from the Shaka demo"]
fn clear_lead_then_encrypted_video() {
    let bytes = std::fs::read(std::env::var_os("SINTEL_VIDEO").unwrap()).unwrap();
    let source = Presentation::default();
    for (i, chunk) in bytes.chunks(8192).enumerate() {
        source
            .append("video", chunk)
            .unwrap_or_else(|| panic!("rejected block {i}"));
    }
    assert!(source.end().unwrap() >= 24.);
    assert!(source.has_encrypted_media());
    for seconds in [0, 4, 8, 12, 16, 20] {
        let path = format!("video-{}.m4s", seconds * 12288);
        let segment = source.read(&path).unwrap().0;
        assert_eq!(segment.windows(4).any(|s| s == b"senc"), seconds >= 12);
    }
}
