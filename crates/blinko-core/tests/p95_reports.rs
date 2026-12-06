use blinko_core::application::product_reports::*;
pub use blinko_core::{AppError, AppResult};
#[test]
fn month_validation_is_strict_and_utf8_safe() {
    for bad in [
        "",
        "2024-00",
        "2024-13",
        "0000-01",
        "2024-2",
        "2024-02-01",
        "中文月份",
        "２０２４-01",
        "2024-01' OR 1=1",
    ] {
        assert!(validate_month(bad).is_err(), "{bad}");
    }
    for good in ["2024-02", "2026-12", "0001-01"] {
        assert!(validate_month(good).is_ok());
    }
}
#[test]
fn font_names_cannot_inject_css() {
    for bad in ["", "x\";url(https://evil)", "x\n", "a\\b", "<script>"] {
        assert!(validate_font_name(bad).is_err());
    }
    assert!(validate_font_name("中文字体").is_ok());
    assert!(validate_font_name("Roboto").is_ok());
}
struct NeverRepository;
#[async_trait::async_trait]
impl ProductReportsRepository for NeverRepository {
    async fn daily(&self, _: i64) -> AppResult<Vec<DailyCount>> {
        panic!("unauthorized query reached persistence")
    }
    async fn monthly(&self, _: i64, _: &str) -> AppResult<MonthlyStats> {
        panic!("invalid query reached persistence")
    }
    async fn fonts(&self, _: Option<&str>) -> AppResult<Vec<FontMetadata>> {
        Ok(vec![])
    }
    async fn font_data(&self, _: &str) -> AppResult<Option<Vec<u8>>> {
        Ok(Some(vec![0; MAX_FONT_BYTES + 1]))
    }
}
fn ready<F: std::future::Future>(future: F) -> F::Output {
    let mut pinned = Box::pin(future);
    let waker = futures_util::task::noop_waker();
    match pinned
        .as_mut()
        .poll(&mut std::task::Context::from_waker(&waker))
    {
        std::task::Poll::Ready(r) => r,
        std::task::Poll::Pending => panic!("test future should complete immediately"),
    }
}
#[test]
fn rejects_anonymous_owner_and_invalid_month_before_storage() {
    let s = ProductReportsService::new(std::sync::Arc::new(NeverRepository));
    assert!(ready(s.daily(0)).is_err());
    assert!(ready(s.monthly(-1, "2024-01")).is_err());
    assert!(ready(s.monthly(1, "2024-13")).is_err());
}
#[test]
fn service_bounds_blob_even_when_repository_does_not() {
    let s = ProductReportsService::new(std::sync::Arc::new(NeverRepository));
    assert!(ready(s.font_data("Roboto")).is_err());
}
