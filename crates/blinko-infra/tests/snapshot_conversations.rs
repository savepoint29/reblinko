//! Chat history has to cross a snapshot, and a run in flight has to stay behind.
//!
//! The PostgreSQL leg of the round trip lives in `scripts/test-snapshot-roundtrip.py`
//! because it needs a real container. This covers what that script cannot isolate: the
//! export filter and the insert order on a single engine.
use blinko_infra::{
    platform_snapshot::{export_sqlite, import_sqlite},
    sqlite::database::SqliteDatabase,
};
use uuid::Uuid;

async fn seed(path: &std::path::Path) -> SqliteDatabase {
    let database = SqliteDatabase::open(path.to_string_lossy().as_ref())
        .await
        .expect("opens");
    let pool = database.pool();
    let now = 1_700_000_000_000_i64;
    sqlx::query::<sqlx::Sqlite>(
        "INSERT INTO accounts(id,name,nickname,password,role) VALUES(1,'owner','owner','x','user')",
    )
    .execute(pool)
    .await
    .expect("account");
    sqlx::query::<sqlx::Sqlite>(
        "INSERT INTO ai_conversations(id,account_id,title,mode,created_at,updated_at) \
         VALUES('conv-1',1,'history','chat',?1,?1)",
    )
    .bind(now)
    .execute(pool)
    .await
    .expect("conversation");

    for (run, status, user, assistant) in [
        ("run-done", "completed", "msg-u1", "msg-a1"),
        ("run-live", "running", "msg-u2", "msg-a2"),
    ] {
        sqlx::query::<sqlx::Sqlite>(
            "INSERT INTO ai_runs(id,conversation_id,account_id,input,status,user_message_id,assistant_message_id,created_at) \
             VALUES(?1,'conv-1',1,'{}',?2,?3,?4,?5)",
        )
        .bind(run)
        .bind(status)
        .bind(user)
        .bind(assistant)
        .bind(now)
        .execute(pool)
        .await
        .expect("run");
        for (id, role, sequence, content) in [
            (
                user,
                "user",
                if run == "run-done" { 1 } else { 3 },
                "question",
            ),
            (
                assistant,
                "assistant",
                if run == "run-done" { 2 } else { 4 },
                "answer",
            ),
        ] {
            sqlx::query::<sqlx::Sqlite>(
                "INSERT INTO ai_messages(id,conversation_id,sequence,role,content,run_id,status) \
                 VALUES(?1,'conv-1',?2,?3,?4,?5,?6)",
            )
            .bind(id)
            .bind(sequence)
            .bind(role)
            .bind(content)
            .bind(run)
            .bind(status)
            .execute(pool)
            .await
            .expect("message");
        }
    }
    database
}

#[tokio::test]
async fn conversation_history_crosses_and_the_running_run_stays_behind() {
    let work = std::env::temp_dir().join(format!("blinko-snap-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&work).expect("work dir");
    let source = work.join("source.db");
    let target = work.join("target.db");
    let source_database = seed(&source).await;

    let snapshot = export_sqlite(source_database.pool())
        .await
        .expect("exports");
    let conversation = snapshot
        .tables
        .get("ai_conversations")
        .expect("conversations travel");
    assert_eq!(conversation.rows.len(), 1);

    let runs = snapshot
        .tables
        .get("ai_runs")
        .expect("runs travel with them");
    assert_eq!(
        runs.rows.len(),
        1,
        "the running run carries a lease and must stay behind"
    );
    let messages = snapshot.tables.get("ai_messages").expect("messages travel");
    assert_eq!(
        messages.rows.len(),
        2,
        "only the settled run's messages travel: {messages:?}"
    );

    let target_database = SqliteDatabase::open(target.to_string_lossy().as_ref())
        .await
        .expect("opens target");
    import_sqlite(target_database.pool(), &snapshot)
        .await
        .expect("imports");

    let conversations: i64 = sqlx::query_scalar("SELECT count(*) FROM ai_conversations")
        .fetch_one(target_database.pool())
        .await
        .expect("counts");
    assert_eq!(conversations, 1);

    let runs: Vec<String> = sqlx::query_scalar("SELECT id FROM ai_runs ORDER BY id")
        .fetch_all(target_database.pool())
        .await
        .expect("runs");
    assert_eq!(
        runs,
        vec!["run-done".to_owned()],
        "the live run must be absent"
    );

    let messages: Vec<(String, i64)> =
        sqlx::query_as("SELECT role, sequence FROM ai_messages ORDER BY sequence")
            .fetch_all(target_database.pool())
            .await
            .expect("messages");
    assert_eq!(
        messages,
        vec![("user".to_owned(), 1), ("assistant".to_owned(), 2)],
        "the surviving transcript must keep its order"
    );

    drop(source_database);
    drop(target_database);
    let _ = std::fs::remove_dir_all(&work);
}
