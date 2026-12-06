use blinko_core::ports::storage::StorageLocation;
#[test]
fn stable_locations_preserve_legacy_prefixes_and_literal_percent_unicode() {
    let old = StorageLocation::parse("/api/s3file/archive/中文%25#x.txt").unwrap();
    assert_eq!(old.profile(), Some("legacy"));
    assert_eq!(old.key().as_str(), "archive/中文%25#x.txt");
    assert_eq!(
        old.with_key("archive/renamed.txt").unwrap(),
        "/api/s3file/archive/renamed.txt"
    );
    let new = StorageLocation::parse("/api/storage/r2-copy/archive/x.txt").unwrap();
    assert_eq!(new.profile(), Some("r2-copy"));
    assert_eq!(
        new.with_key("next/x.txt").unwrap(),
        "/api/storage/r2-copy/next/x.txt"
    );
    assert_eq!(
        StorageLocation::parse("/api/file/x.txt").unwrap().profile(),
        None
    );
}
#[test]
fn rejects_unknown_urls_profiles_and_traversal_without_double_decoding() {
    for value in [
        "https://bucket/x",
        "/api/storage/../x",
        "/api/storage/p/x/../y",
        "/api/s3file/../x",
        "/api/storage/p/",
    ] {
        assert!(StorageLocation::parse(value).is_err(), "{value}");
    }
}
