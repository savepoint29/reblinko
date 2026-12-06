use std::{env, net::SocketAddr};

use blinko_core::{AppError, AppResult};

#[derive(Clone, Debug)]
pub struct AppConfig {
    pub bind_addr: SocketAddr,
    pub database_url: String,
    pub database_max_connections: u32,
    /// Run migrations during startup. Set `BLINKO_MIGRATE=skip` on platforms
    /// where every instance cold-starts independently and concurrent upgrades
    /// would race; the schema is then verified instead of upgraded.
    pub migrate_on_start: bool,
    pub log_filter: String,
    pub service_name: String,
    pub storage_root: String,
    pub storage_max_object_bytes: u64,
    pub worker_poll_interval_ms: u64,
    pub worker_lease_duration_ms: u64,
    pub worker_heartbeat_interval_ms: u64,
    pub worker_shutdown_grace_ms: u64,
    pub scheduler_poll_interval_ms: u64,
    pub scheduler_batch_size: i64,
    /// Enables `POST /api/v2/internal/background-once`. Unset means the route does
    /// not exist, which is the correct default: most deployments run a real worker.
    pub background_token: Option<String>,
}

/// Resolve the listen address.
///
/// Precedence: explicit `BLINKO_BIND`, then the platform-provided `PORT`
/// (container platforms allocate it per instance), then the historical default.
fn resolve_bind_addr_from(get: impl Fn(&str) -> Option<String>) -> AppResult<SocketAddr> {
    if let Some(raw) = get("BLINKO_BIND") {
        return raw
            .parse()
            .map_err(|error| AppError::Configuration(format!("invalid BLINKO_BIND: {error}")));
    }

    if let Some(raw) = get("PORT") {
        let port: u16 = raw
            .parse()
            .map_err(|error| AppError::Configuration(format!("invalid PORT: {error}")))?;
        return Ok(SocketAddr::from(([0, 0, 0, 0], port)));
    }

    Ok(SocketAddr::from(([0, 0, 0, 0], 3000)))
}

fn resolve_migrate_on_start_from(get: impl Fn(&str) -> Option<String>) -> AppResult<bool> {
    match get("BLINKO_MIGRATE") {
        None => Ok(true),
        Some(raw) => match raw.trim().to_ascii_lowercase().as_str() {
            "" | "auto" | "on" | "true" | "1" => Ok(true),
            "skip" | "off" | "false" | "0" | "verify" => Ok(false),
            other => Err(AppError::Configuration(format!(
                "invalid BLINKO_MIGRATE: {other}; expected auto or skip"
            ))),
        },
    }
}

fn resolve_bind_addr() -> AppResult<SocketAddr> {
    resolve_bind_addr_from(|key| env::var(key).ok())
}

fn resolve_migrate_on_start() -> AppResult<bool> {
    resolve_migrate_on_start_from(|key| env::var(key).ok())
}

/// Reads the one-shot executor token.
///
/// `CRON_SECRET` is accepted as a fallback because that is the name Vercel injects
/// into a Cron invocation's `Authorization` header; requiring a second name would
/// mean storing the same secret twice.
fn resolve_background_token_from(
    get: impl Fn(&str) -> Option<String>,
) -> AppResult<Option<String>> {
    let raw = get("BLINKO_BACKGROUND_TOKEN").or_else(|| get("CRON_SECRET"));
    let Some(raw) = raw else {
        return Ok(None);
    };
    if raw.len() < 16 {
        return Err(AppError::Configuration(
            "BLINKO_BACKGROUND_TOKEN must be at least 16 characters".to_owned(),
        ));
    }
    if raw.chars().any(char::is_whitespace) {
        return Err(AppError::Configuration(
            "BLINKO_BACKGROUND_TOKEN must not contain whitespace".to_owned(),
        ));
    }
    Ok(Some(raw))
}

impl AppConfig {
    pub fn from_env() -> AppResult<Self> {
        let database_url = env::var("BLINKO_DATABASE_URL")
            .or_else(|_| env::var("DATABASE_URL"))
            .map_err(|_| {
                AppError::Configuration(
                    "BLINKO_DATABASE_URL or DATABASE_URL must be set".to_owned(),
                )
            })?;

        let bind_addr = resolve_bind_addr()?;

        let database_max_connections = env::var("BLINKO_DATABASE_MAX_CONNECTIONS")
            .unwrap_or_else(|_| "10".to_owned())
            .parse()
            .map_err(|error| {
                AppError::Configuration(format!("invalid BLINKO_DATABASE_MAX_CONNECTIONS: {error}"))
            })?;

        let storage_max_object_bytes = env::var("BLINKO_STORAGE_MAX_BYTES")
            .unwrap_or_else(|_| "104857600".to_owned())
            .parse()
            .map_err(|error| {
                AppError::Configuration(format!("invalid BLINKO_STORAGE_MAX_BYTES: {error}"))
            })?;

        let worker_poll_interval_ms = parse_u64_env("BLINKO_WORKER_POLL_INTERVAL_MS", 1_000)?;
        let worker_lease_duration_ms = parse_u64_env("BLINKO_WORKER_LEASE_DURATION_MS", 30_000)?;
        let worker_heartbeat_interval_ms =
            parse_u64_env("BLINKO_WORKER_HEARTBEAT_INTERVAL_MS", 10_000)?;
        let worker_shutdown_grace_ms = parse_u64_env("BLINKO_WORKER_SHUTDOWN_GRACE_MS", 10_000)?;
        let scheduler_poll_interval_ms = parse_u64_env("BLINKO_SCHEDULER_POLL_INTERVAL_MS", 1_000)?;
        let scheduler_batch_size = parse_i64_env("BLINKO_SCHEDULER_BATCH_SIZE", 100)?;
        if scheduler_batch_size <= 0 {
            return Err(AppError::Configuration(
                "BLINKO_SCHEDULER_BATCH_SIZE must be greater than zero".to_owned(),
            ));
        }

        Ok(Self {
            bind_addr,
            database_url,
            database_max_connections,
            migrate_on_start: resolve_migrate_on_start()?,
            log_filter: env::var("BLINKO_LOG")
                .or_else(|_| env::var("RUST_LOG"))
                .unwrap_or_else(|_| "blinko=info,tower_http=info".to_owned()),
            service_name: env::var("BLINKO_SERVICE_NAME")
                .unwrap_or_else(|_| "blinko-rust".to_owned()),
            storage_root: env::var("BLINKO_STORAGE_ROOT")
                .unwrap_or_else(|_| crate::storage::DEFAULT_LOCAL_STORAGE_ROOT.to_owned()),
            storage_max_object_bytes,
            worker_poll_interval_ms,
            worker_lease_duration_ms,
            worker_heartbeat_interval_ms,
            worker_shutdown_grace_ms,
            scheduler_poll_interval_ms,
            scheduler_batch_size,
            background_token: resolve_background_token_from(|key| env::var(key).ok())?,
        })
    }

    #[must_use]
    pub fn for_test(database_url: impl Into<String>) -> Self {
        Self {
            bind_addr: "127.0.0.1:0".parse().expect("static test address is valid"),
            database_url: database_url.into(),
            database_max_connections: 2,
            migrate_on_start: true,
            log_filter: "warn".to_owned(),
            service_name: "blinko-rust-test".to_owned(),
            storage_root: std::env::temp_dir()
                .join("blinko-rust-test-files")
                .to_string_lossy()
                .into_owned(),
            storage_max_object_bytes: 100 * 1024 * 1024,
            worker_poll_interval_ms: 10,
            worker_lease_duration_ms: 200,
            worker_heartbeat_interval_ms: 50,
            worker_shutdown_grace_ms: 200,
            scheduler_poll_interval_ms: 10,
            scheduler_batch_size: 100,
            background_token: None,
        }
    }
}

fn parse_u64_env(name: &str, default: u64) -> AppResult<u64> {
    env::var(name)
        .unwrap_or_else(|_| default.to_string())
        .parse::<u64>()
        .map_err(|error| AppError::Configuration(format!("invalid {name}: {error}")))
}

fn parse_i64_env(name: &str, default: i64) -> AppResult<i64> {
    env::var(name)
        .unwrap_or_else(|_| default.to_string())
        .parse::<i64>()
        .map_err(|error| AppError::Configuration(format!("invalid {name}: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let owned: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |key| owned.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    #[test]
    fn bind_prefers_explicit_setting_over_platform_port() {
        let addr =
            resolve_bind_addr_from(from(&[("BLINKO_BIND", "127.0.0.1:8080"), ("PORT", "3000")]))
                .expect("valid");
        assert_eq!(addr, "127.0.0.1:8080".parse().expect("valid"));
    }

    #[test]
    fn bind_uses_platform_port_when_configured() {
        // Container platforms allocate the port per instance and expect the
        // process to listen on all interfaces at exactly that port.
        let addr = resolve_bind_addr_from(from(&[("PORT", "4123")])).expect("valid");
        assert_eq!(addr, "0.0.0.0:4123".parse().expect("valid"));
    }

    #[test]
    fn a_short_background_token_is_refused() {
        let error = resolve_background_token_from(from(&[("BLINKO_BACKGROUND_TOKEN", "short")]))
            .expect_err("must refuse");
        assert!(error.to_string().contains("at least 16"));
    }

    #[test]
    fn the_background_token_falls_back_to_the_cron_secret() {
        let token = resolve_background_token_from(from(&[("CRON_SECRET", "0123456789abcdef")]))
            .expect("valid")
            .expect("present");
        assert_eq!(token, "0123456789abcdef");

        assert!(
            resolve_background_token_from(from(&[]))
                .expect("valid")
                .is_none()
        );
    }

    #[test]
    fn bind_falls_back_to_historical_default() {
        let addr = resolve_bind_addr_from(from(&[])).expect("valid");
        assert_eq!(addr, "0.0.0.0:3000".parse().expect("valid"));
    }

    #[test]
    fn bind_rejects_malformed_port() {
        assert!(resolve_bind_addr_from(from(&[("PORT", "not-a-port")])).is_err());
        assert!(resolve_bind_addr_from(from(&[("PORT", "70000")])).is_err());
    }

    #[test]
    fn migrate_defaults_to_auto() {
        assert!(resolve_migrate_on_start_from(from(&[])).expect("valid"));
    }

    #[test]
    fn migrate_skip_disables_startup_migration() {
        for value in ["skip", "off", "false", "0", "verify", " SKIP "] {
            assert!(
                !resolve_migrate_on_start_from(from(&[("BLINKO_MIGRATE", value)])).expect("valid"),
                "{value} must disable startup migration"
            );
        }
    }

    #[test]
    fn migrate_auto_values_keep_migrating() {
        for value in ["auto", "on", "true", "1", ""] {
            assert!(
                resolve_migrate_on_start_from(from(&[("BLINKO_MIGRATE", value)])).expect("valid"),
                "{value} must keep startup migration enabled"
            );
        }
    }

    #[test]
    fn migrate_rejects_unknown_value() {
        let error = resolve_migrate_on_start_from(from(&[("BLINKO_MIGRATE", "maybe")]))
            .expect_err("unknown value must be rejected");
        assert!(error.to_string().contains("BLINKO_MIGRATE"));
    }
}
