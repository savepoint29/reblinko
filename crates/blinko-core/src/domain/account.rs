#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Account {
    pub id: i64,
    pub auth_version: i64,
    pub name: String,
    pub nickname: String,
    pub password_hash: String,
    pub image: String,
    pub api_token: String,
    pub role: String,
    pub login_type: String,
}
