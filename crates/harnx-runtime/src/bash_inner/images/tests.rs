use super::*;

fn candidate(cid: &str) -> ImageCandidate {
    ImageCandidate {
        source_cid: cid.into(),
        mime: "image/png".into(),
        size: None,
        source: ImageSource::PassThrough,
    }
}

#[test]
fn first_registration_of_a_marker_wins() {
    let mut images = ImageCandidates::default();
    images.register("marker".into(), candidate("cid:media:a/b/first"));
    images.register("marker".into(), candidate("cid:media:a/b/second"));
    assert_eq!(images.len(), 1);
    assert_eq!(
        images.get("marker").unwrap().source_cid,
        "cid:media:a/b/first"
    );
    assert!(images.get("marker\n").is_none(), "lookups are exact");
}

#[test]
fn registry_stops_at_its_bound() {
    let mut images = ImageCandidates::default();
    for i in 0..MAX_IMAGE_CANDIDATES + 10 {
        images.register(format!("m{i}"), candidate(&format!("cid:media:a/b/{i}")));
    }
    assert_eq!(images.len(), MAX_IMAGE_CANDIDATES);
    assert!(images.get("m0").is_some());
    assert!(images
        .get(&format!("m{}", MAX_IMAGE_CANDIDATES - 1))
        .is_some());
    assert!(images.get(&format!("m{MAX_IMAGE_CANDIDATES}")).is_none());
    // A repeat of a registered marker is still a no-op when full.
    images.register("m0".into(), candidate("cid:media:a/b/other"));
    assert_eq!(images.get("m0").unwrap().source_cid, "cid:media:a/b/0");
}

#[test]
fn image_mime_matches_the_engine_rule() {
    for mime in ["image/png", "IMAGE/JPEG", "image/webp; q=1"] {
        assert!(is_image_mime(mime), "{mime}");
    }
    for mime in [
        "audio/wav",
        "application/pdf",
        "text/plain",
        "imagex/png",
        "",
    ] {
        assert!(!is_image_mime(mime), "{mime}");
    }
}
