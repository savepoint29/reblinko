use blinko_core::{
    domain::comment::NewComment,
    ports::{comments::CommentRepository, references::ReferenceRepository, tags::TagRepository},
};
use blinko_infra::sqlite::{
    auth,
    comments::{SCHEMA, SqliteCommentRepository},
    references::SqliteReferenceRepository,
    schema,
    tags::SqliteTagRepository,
};
use sqlx::{SqlitePool, sqlite::SqlitePoolOptions};
async fn setup() -> SqlitePool {
    let p = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    for ddl in schema::ALL
        .iter()
        .chain(schema::WEBHOOK_SLICE)
        .chain(auth::SCHEMA)
        .chain(SCHEMA)
        .chain(blinko_infra::sqlite::organization::SCHEMA)
    {
        sqlx::query(ddl).execute(&p).await.unwrap();
    }
    sqlx::query("INSERT INTO accounts(id,name,password) VALUES(1,'one','x'),(2,'two','x')")
        .execute(&p)
        .await
        .unwrap();
    sqlx::query(r#"INSERT INTO notes(id,"accountId",content,"isShare") VALUES(1,1,'one',0),(2,1,'two',1),(3,2,'foreign',0)"#).execute(&p).await.unwrap();
    p
}
#[tokio::test]
async fn references_owner_dedup_and_failed_replacement_are_atomic() {
    let p = setup().await;
    let r = SqliteReferenceRepository::new(p.clone());
    r.sync_owned(1, 1, &[2, 2, 1]).await.unwrap();
    assert_eq!(r.relations_owned(1, 1).await.unwrap().references.len(), 1);
    assert!(r.sync_owned(1, 1, &[3]).await.is_err());
    assert_eq!(
        r.relations_owned(1, 1).await.unwrap().references[0].note_id,
        2
    );
    assert!(r.relations_owned(2, 1).await.unwrap().references.is_empty());
}
fn new(note: i64, parent: Option<i64>) -> NewComment {
    NewComment {
        content: "hello".into(),
        note_id: note,
        parent_id: parent,
        guest_name: None,
        guest_ip: None,
        guest_ua: None,
    }
}
#[tokio::test]
async fn comments_access_parent_author_and_subtree() {
    let p = setup().await;
    let r = SqliteCommentRepository::new(p.clone());
    assert!(r.create(None, &new(1, None)).await.is_err());
    r.create(None, &new(2, None)).await.unwrap();
    r.create(Some(2), &new(2, Some(1))).await.unwrap();
    assert!(r.create(Some(1), &new(1, Some(1))).await.is_err());
    let l = r.list(None, 2, 1, 10, true).await.unwrap();
    assert_eq!(l.total, 1);
    assert_eq!(l.items[0].guest_name.as_deref(), Some("void-anon"));
    assert_eq!(l.items[0].replies.len(), 1);
    assert!(r.update(1, 2, "wrong author").await.is_err());
    r.update(2, 2, "edited").await.unwrap();
    assert!(r.delete(2, 1).await.is_err());
    r.delete(1, 1).await.unwrap();
    assert_eq!(r.count(1, 2).await.unwrap(), 0);
}
#[tokio::test]
async fn tags_filter_foreign_links_and_owner_updates() {
    let p = setup().await;
    sqlx::query(r#"INSERT INTO tag(id,name,"accountId") VALUES(1,'mine',1),(2,'other',2)"#)
        .execute(&p)
        .await
        .unwrap();
    sqlx::query(r#"INSERT INTO "tagsToNote" VALUES(1,1),(3,1)"#)
        .execute(&p)
        .await
        .unwrap();
    let r = SqliteTagRepository::new(p);
    assert_eq!(r.list(1).await.unwrap().len(), 1);
    assert_eq!(r.note_ids_for_tag(1, 1).await.unwrap(), vec![1]);
    assert!(r.update_icon(2, 1, "x").await.is_err());
    assert_eq!(r.update_order(1, 1, 9).await.unwrap().sort_order, 9);
    r.delete_only_tag(2, 1).await.unwrap();
    assert!(r.find_by_id(1).await.unwrap().is_some());
}

#[tokio::test]
async fn tag_delete_updates_history_revision_and_rolls_back_on_failure() {
    let p = setup().await;
    sqlx::query(r#"UPDATE notes SET content='hello #mine',revision=1 WHERE id=1"#)
        .execute(&p)
        .await
        .unwrap();
    sqlx::query(r#"INSERT INTO tag(id,name,"accountId") VALUES(1,'mine',1)"#)
        .execute(&p)
        .await
        .unwrap();
    sqlx::query(r#"INSERT INTO "tagsToNote" VALUES(1,1)"#)
        .execute(&p)
        .await
        .unwrap();
    let r = SqliteTagRepository::new(p.clone());
    sqlx::query("CREATE TRIGGER reject_history BEFORE INSERT ON noteHistory BEGIN SELECT RAISE(ABORT,'fail'); END").execute(&p).await.unwrap();
    assert!(r.delete_only_tag(1, 1).await.is_err());
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT content FROM notes WHERE id=1")
            .fetch_one(&p)
            .await
            .unwrap(),
        "hello #mine"
    );
    assert!(r.find_by_id(1).await.unwrap().is_some());
    sqlx::query("DROP TRIGGER reject_history")
        .execute(&p)
        .await
        .unwrap();
    r.delete_only_tag(1, 1).await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT content FROM notes WHERE id=1")
            .fetch_one(&p)
            .await
            .unwrap(),
        "hello"
    );
    assert!(r.find_by_id(1).await.unwrap().is_none());
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT revision FROM notes WHERE id=1")
            .fetch_one(&p)
            .await
            .unwrap(),
        2
    );
}
