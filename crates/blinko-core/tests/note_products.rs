use blinko_core::application::note_products::validate_share_targets;
#[test]
fn internal_shares_reject_self_invalid_and_duplicate_targets() {
    assert!(validate_share_targets(1, &[(2, true), (3, false)]).is_ok());
    assert!(validate_share_targets(1, &[(1, true)]).is_err());
    assert!(validate_share_targets(1, &[(2, true), (2, false)]).is_err());
    assert!(validate_share_targets(1, &[(0, true)]).is_err());
}
