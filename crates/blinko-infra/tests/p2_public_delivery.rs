use blinko_infra::{
    config::AppConfig,
    postgres::Database,
    public_delivery,
    storage::{self, S3Profile},
};
#[tokio::test]
#[ignore = "requires isolated PostgreSQL"]
async fn explicit_public_delivery_requires_current_unlimited_share() {
    let database = Database::connect(&AppConfig::for_test(
        std::env::var("TEST_DATABASE_URL").unwrap(),
    ))
    .await
    .unwrap();
    database.migrate().await.unwrap();
    let pool = database.pool();
    let owner: i32 =
        sqlx::query_scalar("INSERT INTO accounts(name,role) VALUES($1,'user') RETURNING id")
            .bind(format!("cdn-{}", uuid::Uuid::new_v4()))
            .fetch_one(pool)
            .await
            .unwrap();
    let note: i32 = sqlx::query_scalar(
        "INSERT INTO notes(content,type,\"accountId\") VALUES('public fixture',0,$1) RETURNING id",
    )
    .bind(owner)
    .fetch_one(pool)
    .await
    .unwrap();
    let id:i32=sqlx::query_scalar("INSERT INTO attachments(name,path,size,type,\"accountId\",\"noteId\",\"storageState\") VALUES('private','/api/storage/cdn/public-fixture','8','image/png',$1,$2,'ready') RETURNING id").bind(owner).bind(note).fetch_one(pool).await.unwrap();
    let mut p = S3Profile {
        id: "cdn".into(),
        endpoint: "http://127.0.0.1:9000".into(),
        bucket: "blinko-p10-contract".into(),
        region: "us-east-1".into(),
        access_key_id: "minioadmin".into(),
        secret_access_key: "minioadmin".into(),
        ..Default::default()
    };
    storage::save_profile(pool, &p).await.unwrap();
    assert!(
        public_delivery::public_owner(pool, id.into())
            .await
            .is_err()
    );
    assert!(
        public_delivery::set(pool, owner.into(), id.into(), true)
            .await
            .is_err()
    );
    p.public_cdn_origin = Some("https://cdn.example.test".into());
    storage::save_profile(pool, &p).await.unwrap();
    assert!(
        public_delivery::set(pool, owner.into(), id.into(), true)
            .await
            .is_err()
    );
    sqlx::query("UPDATE notes SET \"isShare\"=true WHERE id=$1")
        .bind(note)
        .execute(pool)
        .await
        .unwrap();
    assert!(
        public_delivery::public_owner(pool, id.into())
            .await
            .is_err(),
        "legacy note sharing must not enable file publication"
    );
    assert!(
        public_delivery::set(pool, owner as i64 + 1, id.into(), true)
            .await
            .is_err()
    );
    let delivery = public_delivery::set(pool, owner.into(), id.into(), true)
        .await
        .unwrap();
    assert_eq!(
        delivery.url.unwrap(),
        format!("https://cdn.example.test/api/v2/public-resources/{id}/content")
    );
    assert_eq!(
        public_delivery::public_owner(pool, id.into())
            .await
            .unwrap(),
        owner as i64
    );
    for mutation in [
        "\"sharePassword\"='secret'",
        "\"shareExpiryDate\"=now()-interval '1 second'",
        "\"shareMaxView\"=5",
        "\"isRecycle\"=true",
        "\"isShare\"=false",
    ] {
        sqlx::query(&format!("UPDATE notes SET {mutation} WHERE id=$1"))
            .bind(note)
            .execute(pool)
            .await
            .unwrap();
        assert!(
            public_delivery::public_owner(pool, id.into())
                .await
                .is_err(),
            "must reject {mutation}"
        );
        assert!(
            public_delivery::status(pool, owner.into(), id.into())
                .await
                .unwrap()
                .url
                .is_none()
        );
        sqlx::query("UPDATE notes SET \"sharePassword\"='',\"shareExpiryDate\"=NULL,\"shareMaxView\"=NULL,\"isRecycle\"=false,\"isShare\"=true WHERE id=$1").bind(note).execute(pool).await.unwrap();
    }
    public_delivery::set(pool, owner.into(), id.into(), false)
        .await
        .unwrap();
    assert!(
        public_delivery::public_owner(pool, id.into())
            .await
            .is_err()
    );
    public_delivery::set(pool, owner.into(), id.into(), true)
        .await
        .unwrap();
    p.public_cdn_origin = None;
    storage::save_profile(pool, &p).await.unwrap();
    assert!(
        public_delivery::public_owner(pool, id.into())
            .await
            .is_err()
    );
}
