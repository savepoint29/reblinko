use blinko_core::application::product_reports::ProductReportsRepository;
use blinko_infra::{
    config::AppConfig, postgres::Database, product_reports::PostgresProductReports,
};
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn reports_real_counts_privacy_fonts_and_boundaries() {
    let db = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    db.migrate().await.unwrap();
    let p = db.pool();
    let a: i32 =
        sqlx::query_scalar("INSERT INTO accounts(name) VALUES ('reports-owner') RETURNING id")
            .fetch_one(p)
            .await
            .unwrap();
    let b: i32 =
        sqlx::query_scalar("INSERT INTO accounts(name) VALUES ('reports-other') RETURNING id")
            .fetch_one(p)
            .await
            .unwrap();
    let n:i32=sqlx::query_scalar(r#"INSERT INTO notes(content,"accountId","createdAt","isRecycle") VALUES ('中文🙂a',$1,'2024-02-01T00:00:00Z',true) RETURNING id"#).bind(a).fetch_one(p).await.unwrap();
    sqlx::query(r#"INSERT INTO notes(content,"accountId","createdAt") VALUES ('abc',$1,'2024-02-29T23:59:59.999999Z'),('outside',$1,'2024-03-01T00:00:00Z'),('secret',$2,'2024-02-10T00:00:00Z')"#).bind(a).bind(b).execute(p).await.unwrap();
    for i in 0..12 {
        let t: i32 =
            sqlx::query_scalar(r#"INSERT INTO tag(name,"accountId") VALUES ($1,$2) RETURNING id"#)
                .bind(format!("标签{i}"))
                .bind(a)
                .fetch_one(p)
                .await
                .unwrap();
        sqlx::query(r#"INSERT INTO "tagsToNote"("noteId","tagId") VALUES ($1,$2)"#)
            .bind(n)
            .bind(t)
            .execute(p)
            .await
            .unwrap();
    }
    let repo = PostgresProductReports::new(p.clone());
    let r = repo.monthly(i64::from(a), "2024-02").await.unwrap();
    assert_eq!(
        (
            r.note_count,
            r.total_words,
            r.max_daily_words,
            r.active_days
        ),
        (2, 7, 4, 2)
    );
    assert_eq!(r.tag_stats.len(), 11);
    assert_eq!(r.tag_stats[10].tag_name, "Others");
    assert_eq!(r.tag_stats[10].count, 2);
    let r = repo.monthly(i64::from(b), "2024-02").await.unwrap();
    assert_eq!(r.note_count, 1);
    assert!(r.tag_stats.is_empty());
    let r = repo.monthly(i64::from(a), "2023-01").await.unwrap();
    assert_eq!(r.note_count, 0);
    assert_eq!(r.tag_stats.len(), 11); // upstream tags are all time
    sqlx::query(r#"INSERT INTO notes(content,"accountId","createdAt") VALUES ('today',$1,now()),('private',$2,now()),('expired',$1,now()-interval '2 years')"#).bind(a).bind(b).execute(p).await.unwrap();
    let daily = repo.daily(i64::from(a)).await.unwrap();
    assert_eq!(daily.iter().map(|d| d.count).sum::<i64>(), 1);
    let fonts = repo.fonts(None).await.unwrap();
    assert!(
        fonts
            .iter()
            .any(|f| f.name == "Roboto" && f.url.as_deref() == Some("/fonts/Roboto/font.css"))
    );
    assert!(fonts.iter().any(|f| f.name == "default" && f.is_system));
    sqlx::query(r#"INSERT INTO fonts(name,"displayName",weights,"fileData","isLocal") VALUES ('中文字体','中文字体','[400]',decode('774f4632616263','hex'),true)"#).execute(p).await.unwrap();
    assert_eq!(
        repo.font_data("中文字体").await.unwrap().unwrap(),
        b"wOF2abc"
    );
    assert!(repo.font_data("missing").await.unwrap().is_none());
    sqlx::query(
        r#"UPDATE fonts SET "fileData"=decode(repeat('00',10485761),'hex') WHERE name='中文字体'"#,
    )
    .execute(p)
    .await
    .unwrap();
    assert!(repo.font_data("中文字体").await.is_err());
    // Rerunning additive migration preserves the existing stored blob.
    sqlx::raw_sql(include_str!("../migrations/0021_p95_fonts.sql"))
        .execute(p)
        .await
        .unwrap();
    let size: i32 =
        sqlx::query_scalar(r#"SELECT octet_length("fileData") FROM fonts WHERE name='中文字体'"#)
            .fetch_one(p)
            .await
            .unwrap();
    assert_eq!(size, 10485761);
}
