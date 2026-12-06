use blinko_core::application::attachment_order::{AttachmentOrder, validate_order};
#[test]
fn attachment_order_validates_unique_bounded_paths_and_positions() {
    let item = AttachmentOrder {
        path: "/api/file/uploads/中文.txt".into(),
        sort_order: 0,
    };
    assert!(validate_order(std::slice::from_ref(&item)).is_ok());
    assert!(validate_order(&[]).is_err());
    assert!(validate_order(&[item.clone(), item.clone()]).is_err());
    assert!(
        validate_order(&[AttachmentOrder {
            path: item.path.clone(),
            sort_order: -1
        }])
        .is_err()
    );
    assert!(
        validate_order(&[AttachmentOrder {
            path: "\n".into(),
            sort_order: 0
        }])
        .is_err()
    );
    assert!(validate_order(&vec![item; 1001]).is_err());
}
