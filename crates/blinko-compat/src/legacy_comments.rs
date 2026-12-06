use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LegacyCommentCreateInput {
    pub content: String,
    pub note_id: i64,
    pub parent_id: Option<i64>,
    pub guest_name: Option<String>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LegacyCommentListInput {
    pub note_id: i64,
    pub page: u32,
    pub size: u32,
    pub order_by: String,
}

impl Default for LegacyCommentListInput {
    fn default() -> Self {
        Self {
            note_id: 0,
            page: 1,
            size: 20,
            order_by: "desc".to_owned(),
        }
    }
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct LegacyCommentDeleteInput {
    pub id: i64,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct LegacyCommentUpdateInput {
    pub id: i64,
    pub content: String,
}
