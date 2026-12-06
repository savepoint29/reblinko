#[derive(Clone, Debug)]
pub struct RagSource {
    pub note_id: i64,
    pub chunk_index: i32,
    pub content: String,
    pub distance: f64,
}
impl RagSource {
    pub fn citation(&self) -> String {
        format!("N{}:C{}", self.note_id, self.chunk_index)
    }
}
