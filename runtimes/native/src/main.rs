use std::{error::Error, io, sync::Arc, time::Duration};

use blinko_core::{
    PlatformCapabilities,
    application::{
        attachments::AttachmentService, auth::AuthService, comments::CommentService,
        notes::NoteService, references::ReferenceService, setup::SetupService, share::ShareService,
        tags::TagService,
    },
    ports::storage::ObjectStorage,
};
use blinko_infra::{
    attachment_jobs::register_attachment_job_handlers,
    auth::{LegacyJwtTokenService, LegacyPasswordHasher, LegacyPasswordVerifier},
    barrier::PostgresWriteBarrier,
    config::AppConfig,
    postgres::Database,
    queue::PostgresJobQueue,
    scheduler::{SchedulerConfig, run_scheduler},
    storage::{LocalStorage, configured_storage},
    worker::run_worker_with,
    worker::{DrainBudget, JobHandlerRegistry, WorkerConfig, drain_once, run_worker},
};
use blinko_native::{
    AppServices, AppState, RuntimeDatabase, background::BackgroundExecutor, build_router_with_web,
    runtime::RuntimeMode, web::WebAssets, webhook::register_webhook_job_handler,
};
use tokio::{net::TcpListener, sync::watch};
use tracing_subscriber::EnvFilter;

type DynError = Box<dyn Error + Send + Sync>;

#[tokio::main]
async fn main() -> Result<(), DynError> {
    let mode_arg = std::env::args().nth(1);
    if mode_arg.as_deref() == Some("recover-file-operations") {
        let args: Vec<_> = std::env::args().skip(2).collect();
        if !args.is_empty() && args != ["--dry-run"] {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "usage: blinko-native recover-file-operations [--dry-run]",
            )
            .into());
        }
        let config = AppConfig::from_env()?;
        let database = Database::connect(&config).await?;
        database.migrate().await?;
        let storage = configured_storage(
            database.pool(),
            &config.storage_root,
            config.storage_max_object_bytes,
        )
        .await?;
        let count = blinko_infra::attachments::relocation::recover(
            database.pool(),
            storage.as_ref(),
            !args.is_empty(),
        )
        .await?;
        println!(
            "File operations: {count} pending; {}",
            if args.is_empty() {
                "recovery complete"
            } else {
                "dry run; unchanged"
            }
        );
        return Ok(());
    }
    if mode_arg.as_deref() == Some("repair-folder-markers") {
        let args: Vec<_> = std::env::args().skip(2).collect();
        if !args.is_empty() && args != ["--dry-run"] {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "usage: blinko-native repair-folder-markers [--dry-run]",
            )
            .into());
        }
        let config = AppConfig::from_env()?;
        let database = Database::connect(&config).await?;
        database.migrate().await?;
        let storage = configured_storage(
            database.pool(),
            &config.storage_root,
            config.storage_max_object_bytes,
        )
        .await?;
        let report = blinko_infra::attachments::repair::repair_folder_markers(
            database.pool(),
            storage.as_ref(),
            !args.is_empty(),
        )
        .await?;
        println!(
            "Folder markers: checked {}, missing {}, pending {}; {}",
            report.checked,
            report.missing,
            report.pending,
            if args.is_empty() {
                "repair complete"
            } else {
                "dry run; unchanged"
            }
        );
        return Ok(());
    }
    if mode_arg.as_deref() == Some("background-once") {
        // One-shot executor for platforms that cannot keep a worker alive. The same
        // tick the long-running worker calls runs here until the queue is empty or
        // the budget is spent, so lease/fencing/backoff cannot diverge.
        let (max_jobs, max_seconds) = parse_drain_args(std::env::args().skip(2).collect())?;
        let config = AppConfig::from_env()?;
        init_tracing(&config.log_filter)?;
        // Engine-neutral: an embedded deployment uses exactly this command when it
        // cannot keep a worker alive, so it must not be PostgreSQL-only.
        let database = RuntimeDatabase::connect(&config).await?;
        database.prepare_schema(config.migrate_on_start).await?;
        let registry = build_registry(&config, &database).await?;
        let report = drain_once(
            database.job_queue().as_ref(),
            database.write_barrier().as_ref(),
            registry.as_ref(),
            worker_config(&config),
            DrainBudget {
                max_jobs,
                max_duration: Duration::from_secs(max_seconds),
            },
        )
        .await?;
        println!(
            "Background: {} processed ({} succeeded, {} retried, {} dead, {} fenced); {}",
            report.processed(),
            report.succeeded,
            report.retried,
            report.dead,
            report.fenced,
            if report.idle {
                "queue empty".to_owned()
            } else {
                "budget exhausted, work remains".to_owned()
            }
        );
        return Ok(());
    }
    if mode_arg.as_deref() == Some("migrate") {
        // Explicit, idempotent upgrade entry point. Needed where the server runs
        // with BLINKO_MIGRATE=skip (for example a platform that cold-starts many
        // instances), so the schema can be advanced exactly once, deliberately.
        let args: Vec<_> = std::env::args().skip(2).collect();
        if !args.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "usage: blinko-native migrate",
            )
            .into());
        }
        let config = AppConfig::from_env()?;
        // Dispatch by engine: this entry point exists precisely so a deployment can
        // upgrade deliberately, and answering a SQLite URL with a PostgreSQL connection
        // attempt would make that impossible.
        let runtime = RuntimeDatabase::connect(&config).await?;
        runtime.migrate().await?;
        println!(
            "Migrations applied; {} schema at version {}",
            runtime.engine(),
            runtime.schema_version().await?
        );
        return Ok(());
    }
    if mode_arg.as_deref() == Some("restore") {
        let archive = std::env::args().nth(2).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "usage: blinko-native restore <backup.zip>",
            )
        })?;
        if std::env::args().count() != 3 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "usage: blinko-native restore <backup.zip>",
            )
            .into());
        }
        let config = AppConfig::from_env()?;
        let database = Database::connect(&config).await?;
        let backup = blinko_infra::operations::backup::BackupConfig {
            database_url: config.database_url,
            storage_root: config.storage_root.into(),
        };
        let manifest = blinko_infra::operations::backup::restore(
            database.pool(),
            &backup,
            std::path::Path::new(&archive),
        )
        .await?;
        println!(
            "Restore verified: schema {}, {} files, {} tables",
            manifest.schema_version,
            manifest.files.len(),
            manifest.counts.len()
        );
        return Ok(());
    }
    let mode = RuntimeMode::parse(mode_arg.as_deref())
        .map_err(|message| io::Error::new(io::ErrorKind::InvalidInput, message))?;
    if mode == RuntimeMode::Help {
        println!("{}", RuntimeMode::usage());
        return Ok(());
    }

    let config = AppConfig::from_env()?;
    init_tracing(&config.log_filter)?;

    // The embedded engine takes a separate path on purpose: none of the reconciliation
    // or schema verification below is meaningful without PostgreSQL, and pretending
    // otherwise would leave a SQLite deployment failing in code that never applied.
    if config.database_url.starts_with("sqlite:") || config.database_url.starts_with("file:") {
        return run_embedded(config, mode).await;
    }

    let database = Database::connect(&config).await?;
    if config.migrate_on_start {
        database.migrate().await?;
    } else {
        // Platforms that cold-start many instances must not race an upgrade.
        // Verify instead, and fail loudly on a stale schema.
        database.verify_schema_current().await?;
        tracing::info!(
            schema_version = blinko_infra::postgres::current_schema_version(),
            "startup migration disabled; schema verified"
        );
    }
    // Reconcile interrupted moves before accepting requests or claiming background work.
    blinko_infra::attachments::relocation::recover(
        database.pool(),
        configured_storage(
            database.pool(),
            &config.storage_root,
            config.storage_max_object_bytes,
        )
        .await?
        .as_ref(),
        false,
    )
    .await?;

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    tokio::spawn(async move {
        shutdown_signal().await;
        let _ = shutdown_tx.send(true);
    });

    match mode {
        RuntimeMode::All => {
            let server = run_server(config.clone(), database.clone(), shutdown_rx.clone());
            let worker = run_worker_mode(config.clone(), database.clone(), shutdown_rx.clone());
            let scheduler = run_scheduler_mode(config.clone(), database.clone(), shutdown_rx);
            tokio::try_join!(server, worker, scheduler)?;
        }
        RuntimeMode::Server => run_server(config, database, shutdown_rx).await?,
        RuntimeMode::Worker => run_worker_mode(config, database, shutdown_rx).await?,
        RuntimeMode::Scheduler => run_scheduler_mode(config, database, shutdown_rx).await?,
        RuntimeMode::Help => unreachable!("help returned before runtime initialization"),
    }

    Ok(())
}

/// Serves a deployment backed by the embedded SQLite engine.
///
/// Each mode runs only what it names: `server` answers HTTP, `worker` drains the queue,
/// `scheduler` ticks, `all` runs the three together. Migrations follow the same policy as
/// PostgreSQL: applied on start, or verified only when `BLINKO_MIGRATE=skip`.
async fn run_embedded(config: AppConfig, mode: RuntimeMode) -> Result<(), DynError> {
    let database = RuntimeDatabase::connect(&config).await?;
    // Honours BLINKO_MIGRATE=skip: connect no longer migrates, so an empty file with
    // migrations disabled fails here instead of being silently initialised.
    database.prepare_schema(config.migrate_on_start).await?;
    tracing::info!(
        engine = database.engine(),
        path = %config.database_url,
        schema_migrated = config.migrate_on_start,
        "embedded database opened"
    );
    // The HTTP state is only built when this mode serves HTTP: `worker` and
    // `scheduler` must not stand up an application they will never answer with, and
    // building it also initialises storage and the catalog.
    let (shutdown_tx, shutdown) = watch::channel(false);
    tokio::spawn(async move {
        shutdown_signal().await;
        let _ = shutdown_tx.send(true);
    });

    // Mode isolation, per docs/architecture/PORTABLE_RUNTIME.md:
    // `server` answers HTTP, `worker` drains jobs, `scheduler` ticks, `all` does three.
    // PostgreSQL runs these as separate processes; an embedded deployment runs the
    // requested subset inside one process, and the subset must be exactly what was asked.
    let worker = {
        let config = config.clone();
        let database = database.clone();
        let mut shutdown = shutdown.clone();
        async move {
            match mode {
                RuntimeMode::Worker | RuntimeMode::All => {
                    let registry = build_registry(&config, &database).await?;
                    tracing::info!(
                        mode = "worker",
                        kinds = ?registry.supported_kinds(),
                        "embedded worker started"
                    );
                    run_worker_with(
                        database.job_queue(),
                        database.write_barrier(),
                        registry,
                        worker_config(&config),
                        shutdown,
                    )
                    .await?;
                }
                _ => wait_for_shutdown(&mut shutdown).await,
            }
            Ok::<(), DynError>(())
        }
    };

    let scheduler = {
        let config = config.clone();
        let database = database.clone();
        let mut shutdown = shutdown.clone();
        async move {
            match mode {
                RuntimeMode::Scheduler | RuntimeMode::All => {
                    let pool = database
                        .sqlite_pool()
                        .expect("an embedded schedule implies an embedded database")
                        .clone();
                    tracing::info!(mode = "scheduler", "embedded scheduler started");
                    blinko_infra::sqlite::scheduler::run_scheduler(
                        pool,
                        scheduler_config(&config),
                        shutdown,
                    )
                    .await?;
                }
                _ => wait_for_shutdown(&mut shutdown).await,
            }
            Ok::<(), DynError>(())
        }
    };

    let server = {
        let config = config.clone();
        let database = database.clone();
        let mut shutdown = shutdown.clone();
        async move {
            match mode {
                RuntimeMode::Server | RuntimeMode::All => {}
                _ => {
                    wait_for_shutdown(&mut shutdown).await;
                    return Ok::<(), DynError>(());
                }
            }
            let state = build_app_state(&config, database).await?;
            let listener = TcpListener::bind(config.bind_addr).await?;
            tracing::info!(
                address = %config.bind_addr,
                service = %config.service_name,
                mode = "server",
                engine = "sqlite",
                "blinko-rust native server started"
            );
            let web_assets = WebAssets::from_env();
            axum::serve(
                listener,
                build_router_with_web(state, web_assets)
                    .into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .with_graceful_shutdown(async move {
                wait_for_shutdown(&mut shutdown).await;
            })
            .await?;
            Ok::<(), DynError>(())
        }
    };

    tokio::try_join!(server, worker, scheduler)?;
    Ok(())
}

async fn run_server(
    config: AppConfig,
    database: Database,
    mut shutdown: watch::Receiver<bool>,
) -> Result<(), DynError> {
    let mut state = build_app_state(&config, RuntimeDatabase::Postgres(database.clone())).await?;
    // Only built when a token is configured: constructing a registry probes storage
    // and registers handlers, and a server that will not accept drain requests has
    // no reason to fail startup over it.
    if let Some(token) = config.background_token.clone() {
        let registry =
            build_registry(&config, &RuntimeDatabase::Postgres(database.clone())).await?;
        let executor = BackgroundExecutor::new(
            Arc::new(PostgresJobQueue::new(database.pool().clone())),
            Arc::new(PostgresWriteBarrier::new(database.pool().clone())),
            registry,
            worker_config(&config),
        );
        state = state.with_background(executor, token);
    }
    let listener = TcpListener::bind(config.bind_addr).await?;

    tracing::info!(
        address = %config.bind_addr,
        service = %config.service_name,
        mode = "server",
        "blinko-rust native server started"
    );

    let web_assets = WebAssets::from_env();
    tracing::info!(web = %web_assets.description(), "web asset runtime configured");

    axum::serve(
        listener,
        build_router_with_web(state, web_assets)
            .into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        wait_for_shutdown(&mut shutdown).await;
    })
    .await?;

    Ok(())
}

async fn run_worker_mode(
    config: AppConfig,
    database: Database,
    shutdown: watch::Receiver<bool>,
) -> Result<(), DynError> {
    let registry = build_registry(&config, &RuntimeDatabase::Postgres(database.clone())).await?;
    let worker_config = worker_config(&config);

    tracing::info!(
        mode = "worker",
        registered_handlers = registry.supported_kinds().len(),
        "blinko-rust worker started"
    );

    run_worker(database.pool().clone(), registry, worker_config, shutdown).await?;
    Ok(())
}

async fn run_scheduler_mode(
    config: AppConfig,
    database: Database,
    shutdown: watch::Receiver<bool>,
) -> Result<(), DynError> {
    tracing::info!(
        mode = "scheduler",
        poll_interval_ms = config.scheduler_poll_interval_ms,
        batch_size = config.scheduler_batch_size,
        "blinko-rust scheduler started"
    );

    run_scheduler(database.pool().clone(), scheduler_config(&config), shutdown).await?;
    Ok(())
}

/// Every job handler the process can run. Shared by the long-running worker, the
/// one-shot drain and the internal HTTP route so the three cannot drift.
/// Every job handler the process can run. Shared by the long-running worker, the
/// one-shot drain and the internal HTTP route so the three cannot drift.
///
/// Which handlers exist depends on the engine: the PostgreSQL set is written against
/// PostgreSQL tables, so a SQLite deployment registers only the handlers that have an
/// embedded implementation and logs which kinds it cannot serve.
async fn build_registry(
    config: &AppConfig,
    database: &RuntimeDatabase,
) -> Result<Arc<JobHandlerRegistry>, DynError> {
    use blinko_core::ports::storage::ObjectStorage;
    let storage: Arc<dyn ObjectStorage> = match database.postgres_pool() {
        Some(pool) => {
            configured_storage(pool, &config.storage_root, config.storage_max_object_bytes).await?
        }
        None => Arc::new(LocalStorage::new(
            &config.storage_root,
            config.storage_max_object_bytes,
        )),
    };
    storage.health().await?;

    let mut registry = JobHandlerRegistry::new();
    // Both engines write operation artifacts, and both must keep them out of the
    // attachment tree: a backup of the database next to the files it references is a
    // directory whose contents no longer describe what was backed up.
    let operations_root = blinko_native::operations::operations_root(&config.storage_root);
    if operations_root.starts_with(std::path::Path::new(&config.storage_root)) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "operations directory must be separate from attachment storage",
        )
        .into());
    }
    match database.postgres_pool() {
        Some(pool) => {
            blinko_infra::resource_transfers::register(
                &mut registry,
                pool.clone(),
                storage.clone(),
            )?;
            registry.register(
                blinko_infra::attachments::direct_upload::CLEANUP_JOB,
                Arc::new(blinko_infra::attachments::direct_upload::CleanupHandler {
                    pool: pool.clone(),
                }),
            )?;
            register_attachment_job_handlers(&mut registry, pool.clone(), storage)?;
            register_webhook_job_handler(
                &mut registry,
                database.handle(),
                Duration::from_secs(10),
            )?;
            blinko_infra::rag::jobs::register(&mut registry, pool.clone())?;
            blinko_infra::organization::register(&mut registry, pool.clone())?;
            blinko_infra::operations::register(
                &mut registry,
                pool.clone(),
                operations_root,
                blinko_infra::operations::backup::BackupConfig {
                    database_url: config.database_url.clone(),
                    storage_root: config.storage_root.clone().into(),
                },
            )?;
            blinko_infra::schedules_management::register(&mut registry, pool.clone())?;
        }
        None => {
            let pool = database
                .sqlite_pool()
                .expect("an embedded registry implies an embedded database")
                .clone();
            blinko_native::register_embedded_job_handlers(
                &mut registry,
                pool,
                operations_root,
                database.handle(),
                storage.clone(),
            )
            .await?;
            // These three are absent because the features they serve are absent, not
            // because a handler is missing: resource transfers move objects between
            // storage profiles, the direct-upload cleanup retires presigned sessions,
            // and ZIP transfer packs objects. The embedded engine has one local storage
            // and no presigned sessions, so nothing here can enqueue those kinds - and
            // saying "unavailable" without that reason invites someone to "fix" it.
            tracing::warn!(
                kinds = ?registry.supported_kinds(),
                not_applicable = "resource transfers, direct upload cleanup, zip import/export",
                reason = "require storage profiles, presigned sessions or object packing",
                "only embedded job handlers are registered on this backend"
            );
        }
    }
    Ok(Arc::new(registry))
}

fn scheduler_config(config: &AppConfig) -> SchedulerConfig {
    SchedulerConfig {
        poll_interval: Duration::from_millis(config.scheduler_poll_interval_ms),
        batch_size: config.scheduler_batch_size,
    }
}

fn worker_config(config: &AppConfig) -> WorkerConfig {
    WorkerConfig {
        poll_interval: Duration::from_millis(config.worker_poll_interval_ms),
        lease_duration: Duration::from_millis(config.worker_lease_duration_ms),
        heartbeat_interval: Duration::from_millis(config.worker_heartbeat_interval_ms),
        shutdown_grace: Duration::from_millis(config.worker_shutdown_grace_ms),
        ..WorkerConfig::default()
    }
}

/// `background-once [--max-jobs N] [--max-seconds N]`
fn parse_drain_args(args: Vec<String>) -> Result<(usize, u64), DynError> {
    let mut max_jobs = 100_usize;
    let mut max_seconds = 50_u64;
    let mut index = 0;
    while index < args.len() {
        let argument = args[index].as_str();
        let (key, inline) = match argument.split_once('=') {
            Some((key, value)) => (key, Some(value.to_owned())),
            None => (argument, None),
        };
        let value = match inline {
            Some(value) => value,
            None => {
                index += 1;
                args.get(index).cloned().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, format!("{key} needs a value"))
                })?
            }
        };
        match key {
            "--max-jobs" => {
                max_jobs = value.parse().map_err(|error| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("invalid --max-jobs: {error}"),
                    )
                })?;
            }
            "--max-seconds" => {
                max_seconds = value.parse().map_err(|error| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("invalid --max-seconds: {error}"),
                    )
                })?;
            }
            other => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unknown argument '{other}'; usage: background-once [--max-jobs N] [--max-seconds N]"),
                )
                .into());
            }
        }
        index += 1;
    }
    if max_jobs == 0 || max_seconds == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "background-once budgets must be greater than zero",
        )
        .into());
    }
    Ok((max_jobs, max_seconds))
}

/// Builds the application state for whichever engine this deployment runs.
///
/// Everything below the first two lines is engine-neutral: services come from the port
/// set, so the only place that knows about engines is the storage choice and the
/// catalog bootstrap.
async fn build_app_state(
    config: &AppConfig,
    database: RuntimeDatabase,
) -> Result<AppState, DynError> {
    let repositories = database.repositories().await?;
    let jwt_secret = database.jwt_secret().await?;
    // Storage profiles live in PostgreSQL for now. A SQLite deployment uses the
    // configured root with plain local storage - stated here rather than falling back
    // silently, because a profile configured in the database would otherwise appear to
    // be in effect when it is not.
    let storage: Arc<dyn ObjectStorage> = match database.postgres_pool() {
        Some(pool) => {
            configured_storage(pool, &config.storage_root, config.storage_max_object_bytes).await?
        }
        None => {
            tracing::warn!(
                "storage profiles are not implemented for this backend; using local storage"
            );
            Arc::new(LocalStorage::new(
                &config.storage_root,
                config.storage_max_object_bytes,
            ))
        }
    };

    let auth = Arc::new(AuthService::new(
        repositories.accounts,
        Arc::new(LegacyPasswordVerifier),
        Arc::new(LegacyJwtTokenService::new(jwt_secret)),
    ));
    let attachments = Arc::new(AttachmentService::new(repositories.attachments, storage));
    attachments.storage_health().await?;
    let setup = Arc::new(SetupService::new(
        repositories.setup,
        Arc::new(LegacyPasswordHasher),
    ));
    let comments = Arc::new(CommentService::new(repositories.comments));
    let notes = Arc::new(NoteService::new(repositories.notes));
    let references = Arc::new(ReferenceService::new(repositories.references));
    let shares = Arc::new(ShareService::new(repositories.shares));
    let tags = Arc::new(TagService::new(repositories.tags).with_notes(notes.clone()));

    database.initialize_catalog().await?;

    Ok(AppState::new(
        database,
        PlatformCapabilities::native(),
        config.service_name.clone(),
        AppServices::new(auth, attachments, comments, notes, references, shares, tags),
        setup,
    ))
}

async fn wait_for_shutdown(shutdown: &mut watch::Receiver<bool>) {
    if *shutdown.borrow() {
        return;
    }
    loop {
        if shutdown.changed().await.is_err() || *shutdown.borrow() {
            return;
        }
    }
}

fn init_tracing(filter: &str) -> Result<(), DynError> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::try_new(filter)?)
        .try_init()?;
    Ok(())
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};

        let mut terminate = match signal(SignalKind::terminate()) {
            Ok(signal) => signal,
            Err(error) => {
                tracing::error!(%error, "failed to install SIGTERM handler");
                let _ = tokio::signal::ctrl_c().await;
                return;
            }
        };
        tokio::select! {
            result = tokio::signal::ctrl_c() => {
                if let Err(error) = result {
                    tracing::error!(%error, "failed to install ctrl-c handler");
                }
            }
            _ = terminate.recv() => {}
        }
    }

    #[cfg(not(unix))]
    if let Err(error) = tokio::signal::ctrl_c().await {
        tracing::error!(%error, "failed to install ctrl-c handler");
    }
}
