#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NoteReferenceSummary {
    pub note_id: i64,
    pub content: String,
    pub created_at_millis: i64,
    pub updated_at_millis: i64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct NoteReferenceRelations {
    pub references: Vec<NoteReferenceSummary>,
    pub referenced_by: Vec<NoteReferenceSummary>,
}
