#[derive(Clone, Debug, PartialEq)]
pub struct CommentAccount {
    pub id: i64,
    pub name: String,
    pub nickname: String,
    pub image: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Comment {
    pub id: i64,
    pub content: String,
    pub account_id: Option<i64>,
    pub guest_name: Option<String>,
    pub guest_ip: Option<String>,
    pub guest_ua: Option<String>,
    pub note_id: i64,
    pub parent_id: Option<i64>,
    pub created_at_millis: i64,
    pub updated_at_millis: i64,
    pub account: Option<CommentAccount>,
    pub replies: Vec<Comment>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct NewComment {
    pub content: String,
    pub note_id: i64,
    pub parent_id: Option<i64>,
    pub guest_name: Option<String>,
    pub guest_ip: Option<String>,
    pub guest_ua: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CommentList {
    pub total: i64,
    pub items: Vec<Comment>,
}
