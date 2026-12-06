use blinko_core::{RequestContext, application::accounts::authorize_account};
#[test]
fn account_mutations_require_owner_or_admin_and_never_grant_role() {
    let user = RequestContext::authenticated(uuid::Uuid::nil(), 1, "user");
    assert!(authorize_account(&user, 1, false).is_ok());
    assert!(authorize_account(&user, 2, false).is_err());
    assert!(authorize_account(&user, 1, true).is_err());
    assert!(authorize_account(&RequestContext::anonymous(uuid::Uuid::nil()), 1, false).is_err());
    let admin = RequestContext::authenticated(uuid::Uuid::nil(), 3, "superadmin");
    assert!(authorize_account(&admin, 2, true).is_ok());
}
