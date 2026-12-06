mod indexer;
mod repository;

pub use repository::PostgresTagRepository;

pub use indexer::PostgresNoteTagIndexer;

pub(crate) use indexer::sync_note_tags_in_transaction;

pub(crate) use indexer::extract_tag_paths;

pub(crate) use indexer::serialize_save;
