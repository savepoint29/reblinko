#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Tag {
    pub id: i64,
    pub name: String,
    pub icon: String,
    pub parent: i64,
    pub sort_order: i32,
    pub account_id: Option<i64>,
    pub created_at_millis: i64,
    pub updated_at_millis: i64,
}
