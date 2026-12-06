//! Integration boundaries: real calendar SQL, ownership and exact aggregation.
use blinko_core::domain::insights::NoteRangeFilter;
use blinko_infra::{agent::PostgresAgentNoteTools, config::AppConfig, postgres::Database};
use serde_json::{Value, json};
use uuid::Uuid;
async fn fixture() -> (Database, i64, i64) {
    let mut config = AppConfig::from_env().unwrap();
    config.database_url = std::env::var("TEST_DATABASE_URL").unwrap();
    let db = Database::connect(&config).await.unwrap();
    db.migrate().await.unwrap();
    let mut owners = vec![];
    for _ in 0..2 {
        let owner: i32 = sqlx::query_scalar("INSERT INTO accounts(name) VALUES($1) RETURNING id")
            .bind(Uuid::new_v4().to_string())
            .fetch_one(db.pool())
            .await
            .unwrap();
        owners.push(i64::from(owner));
    }
    (db, owners[0], owners[1])
}
async fn note(db: &Database, owner: i64, body: &str, date: &str) -> i32 {
    sqlx::query_scalar("INSERT INTO notes(\"accountId\",content,\"createdAt\",\"updatedAt\") VALUES($1,$2,$3::text::timestamptz,clock_timestamp()) RETURNING id").bind(owner as i32).bind(body).bind(date).fetch_one(db.pool()).await.unwrap()
}
fn filter(from: &str, to: &str, timezone: &str) -> NoteRangeFilter {
    serde_json::from_value(json!({"date_from":from,"date_to":to,"timezone":timezone})).unwrap()
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn summaries_cover_whole_local_days_with_ownership_and_no_silent_truncation() {
    let (db, owner, foreign) = fixture().await;
    let tools = PostgresAgentNoteTools::new(db.pool().clone());
    let first = note(&db, owner, "前一天", "2024-03-09T23:59:59-05:00").await;
    let a = note(&db, owner, "首日", "2024-03-10T00:00:00-05:00").await;
    let b = note(&db, owner, "末秒", "2024-03-10T23:59:59-04:00").await;
    note(&db, owner, "后一天", "2024-03-11T00:00:00-04:00").await;
    note(&db, foreign, "他人的秘密", "2024-03-10T12:00:00-04:00").await;
    let archived = note(&db, owner, "归档", "2024-03-10T11:00:00-04:00").await;
    sqlx::query("UPDATE notes SET \"isArchived\"=true WHERE id=$1")
        .bind(archived)
        .execute(db.pool())
        .await
        .unwrap();
    let recycled = note(&db, owner, "已回收", "2024-03-10T11:00:00-04:00").await;
    sqlx::query("UPDATE notes SET \"isRecycle\"=true WHERE id=$1")
        .bind(recycled)
        .execute(db.pool())
        .await
        .unwrap();
    let mut f = filter("2024-03-10", "2024-03-10", "America/New_York");
    let result = tools.summarize_range(owner, &f).await.unwrap();
    let value: Value = serde_json::from_str(&result.content).unwrap();
    assert_eq!(value["matched_count"], 2);
    assert_eq!(value["included_count"], 2);
    assert_eq!(value["complete"], true);
    assert_eq!(result.source_note_ids, vec![i64::from(a), i64::from(b)]);
    assert!(!result.source_note_ids.contains(&i64::from(first)));
    assert!(!result.content.contains("他人的秘密"));
    assert!(!result.content.contains("归档"));
    f.include_archived = true;
    assert_eq!(
        tools
            .summarize_range(owner, &f)
            .await
            .unwrap()
            .source_note_ids
            .len(),
        3
    );
    let invalid = filter("2024-03-10", "2024-03-10", "Not/AZone");
    assert!(tools.summarize_range(owner, &invalid).await.is_err());
    note(&db, owner, &"a".repeat(49153), "2024-03-10T13:00:00-04:00").await;
    let overflow: Value =
        serde_json::from_str(&tools.summarize_range(owner, &f).await.unwrap().content).unwrap();
    assert_eq!(overflow["code"], "range_too_large");
    assert_eq!(overflow["included_count"], 0);
    assert!(overflow.get("notes").is_none());
}
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn statistics_zero_fill_months_and_do_not_confuse_modification_with_creation() {
    let (db, owner, foreign) = fixture().await;
    let tools = PostgresAgentNoteTools::new(db.pool().clone());
    note(&db, owner, "一月", "2024-01-31T23:00:00Z").await;
    note(&db, owner, "三月", "2024-03-01T08:00:00Z").await;
    note(&db, owner, "三月同日", "2024-03-01T12:00:00Z").await;
    note(&db, foreign, "外部", "2024-02-01T08:00:00Z").await;
    let stats: Value = serde_json::from_str(
        &tools
            .stats(owner, &filter("2024-01-01", "2024-03-31", "UTC"))
            .await
            .unwrap()
            .content,
    )
    .unwrap();
    assert_eq!(stats["total_notes"], 3);
    assert_eq!(stats["active_days"], 2);
    assert_eq!(
        stats["months"],
        json!([{"month":"2024-01","count":1},{"month":"2024-02","count":0},{"month":"2024-03","count":2}])
    );
    assert_eq!(stats["peak_months"], json!(["2024-03"]));
    assert_eq!(stats["attachment_references"], 0);
    let empty: Value = serde_json::from_str(
        &tools
            .stats(owner, &filter("2020-01-01", "2020-01-31", "UTC"))
            .await
            .unwrap()
            .content,
    )
    .unwrap();
    assert_eq!(empty["total_notes"], 0);
    assert_eq!(empty["peak_months"], json!([]));
    assert!(
        tools
            .stats(owner, &filter("2000-01-01", "2010-01-01", "UTC"))
            .await
            .is_err()
    );
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn tag_or_filters_and_attachment_joins_keep_exact_counts_and_ties() {
    let (db, owner, foreign) = fixture().await;
    let tools = PostgresAgentNoteTools::new(db.pool().clone());
    let a = note(&db, owner, "甲", "2024-01-01T12:00:00Z").await;
    let b = note(&db, owner, "乙", "2024-03-01T12:00:00Z").await;
    let hidden = note(&db, foreign, "外部", "2024-01-01T12:00:00Z").await;
    let mut tags = vec![];
    for name in ["工作", "读书"] {
        let id: i32 =
            sqlx::query_scalar("INSERT INTO tag(name,\"accountId\") VALUES($1,$2) RETURNING id")
                .bind(name)
                .bind(owner as i32)
                .fetch_one(db.pool())
                .await
                .unwrap();
        tags.push(id);
    }
    for (note, tag) in [(a, tags[0]), (a, tags[1]), (b, tags[0])] {
        sqlx::query("INSERT INTO \"tagsToNote\"(\"noteId\",\"tagId\") VALUES($1,$2)")
            .bind(note)
            .bind(tag)
            .execute(db.pool())
            .await
            .unwrap();
    }
    for (n, mime, state) in [
        (a, "image/png", "ready"),
        (a, "audio/mpeg", "ready"),
        (a, "image/png", "pending"),
        (b, "image/jpeg", "ready"),
        (hidden, "image/png", "ready"),
    ] {
        sqlx::query("INSERT INTO attachments(name,path,\"accountId\",\"noteId\",type,\"storageState\") VALUES('fixture',$1,$2,$3,$4,$5)").bind(format!("/{}",Uuid::new_v4())).bind(if n==hidden {foreign as i32}else{owner as i32}).bind(n).bind(mime).bind(state).execute(db.pool()).await.unwrap();
    }
    let mut f = filter("2024-01-01", "2024-03-31", "UTC");
    f.tag_ids = tags.iter().map(|n| i64::from(*n)).collect();
    let value: Value =
        serde_json::from_str(&tools.stats(owner, &f).await.unwrap().content).unwrap();
    assert_eq!(value["total_notes"], 2);
    assert_eq!(value["attachment_references"], 3);
    assert_eq!(value["image_references"], 2);
    assert_eq!(value["peak_months"], json!(["2024-01", "2024-03"]));
    assert_eq!(value["top_tags"][0]["count"], 2);
    assert_eq!(value["top_tags"][1]["count"], 1);
    let summary = tools.summarize_range(owner, &f).await.unwrap();
    assert_eq!(summary.source_note_ids.len(), 2);
    f.types = vec![2];
    assert!(
        tools
            .summarize_range(owner, &f)
            .await
            .unwrap()
            .source_note_ids
            .is_empty()
    );
    f.tag_ids = vec![i64::MAX];
    assert!(tools.stats(owner, &f).await.is_err());
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn complete_material_never_returns_only_first_thousand_and_fall_day_is_25_hours() {
    let (db, owner, _) = fixture().await;
    let tools = PostgresAgentNoteTools::new(db.pool().clone());
    for date in [
        "2024-11-03T01:30:00-04:00",
        "2024-11-03T01:30:00-05:00",
        "2024-11-03T23:59:59-05:00",
    ] {
        note(&db, owner, "秋日", date).await;
    }
    note(&db, owner, "次日", "2024-11-04T00:00:00-05:00").await;
    assert_eq!(
        tools
            .summarize_range(
                owner,
                &filter("2024-11-03", "2024-11-03", "America/New_York")
            )
            .await
            .unwrap()
            .source_note_ids
            .len(),
        3
    );
    sqlx::query("INSERT INTO notes(\"accountId\",content,\"createdAt\") SELECT $1,'tiny','2023-01-01T12:00:00Z'::timestamptz FROM generate_series(1,1001)").bind(owner as i32).execute(db.pool()).await.unwrap();
    let result = tools
        .summarize_range(owner, &filter("2023-01-01", "2023-01-01", "UTC"))
        .await
        .unwrap();
    let value: Value = serde_json::from_str(&result.content).unwrap();
    assert_eq!(value["code"], "range_too_large");
    assert_eq!(value["matched_count"], 1001);
    assert!(result.source_note_ids.is_empty());
    assert!(value.get("notes").is_none());
    let stats: Value = serde_json::from_str(
        &tools
            .stats(owner, &filter("2023-01-01", "2023-01-01", "UTC"))
            .await
            .unwrap()
            .content,
    )
    .unwrap();
    assert_eq!(stats["total_notes"], 1001);
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn note_search_exposes_only_bounded_owned_tag_id_matches() {
    let (db, owner, foreign) = fixture().await;
    let tools = PostgresAgentNoteTools::new(db.pool().clone());
    for (who, name) in [(owner, "工作"), (foreign, "工作私密")] {
        sqlx::query("INSERT INTO tag(name,\"accountId\") VALUES($1,$2)")
            .bind(name)
            .bind(who as i32)
            .execute(db.pool())
            .await
            .unwrap();
    }
    let value: Value = serde_json::from_str(
        &tools
            .read(owner, "notes.search", &json!({"query":"工作"}))
            .await
            .unwrap()
            .content,
    )
    .unwrap();
    assert_eq!(value["tag_matches"].as_array().unwrap().len(), 1);
    assert_eq!(value["tag_matches"][0]["name"], "工作");
    assert!(!value.to_string().contains("工作私密"));
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn repeated_midnight_belongs_only_to_its_local_calendar_date() {
    let (db, owner, _) = fixture().await;
    let tools = PostgresAgentNoteTools::new(db.pool().clone());
    let a = note(&db, owner, "first midnight", "2024-11-03T00:30:00-04:00").await;
    let b = note(&db, owner, "second midnight", "2024-11-03T00:30:00-05:00").await;
    let current = tools
        .summarize_range(owner, &filter("2024-11-03", "2024-11-03", "America/Havana"))
        .await
        .unwrap();
    assert_eq!(current.source_note_ids, vec![i64::from(a), i64::from(b)]);
    let previous = tools
        .summarize_range(owner, &filter("2024-11-02", "2024-11-02", "America/Havana"))
        .await
        .unwrap();
    assert!(previous.source_note_ids.is_empty());
    note(&db, owner, "after skipped day", "2011-12-31T00:30:00+14:00").await;
    assert!(
        tools
            .summarize_range(owner, &filter("2011-12-30", "2011-12-30", "Pacific/Apia"))
            .await
            .unwrap()
            .source_note_ids
            .is_empty()
    );
}
