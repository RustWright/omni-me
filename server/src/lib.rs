//! Public `omni-me-server` library, the composition seam for the open-core split.
//! [`run`] does the engine's generic startup; which auto-import sources exist comes from the
//! caller's [`SourceBuilder`]: none in the public binary, the bank adapters in the overlay.

pub mod enrichment_scheduler;
pub mod routes;

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::{Request, StatusCode, header},
    middleware::{self, Next},
    response::Response,
    routing::get,
};
use tokio::signal;
use tower_http::services::ServeDir;
use tower_http::trace::TraceLayer;

use omni_me_core::auto_import::setup::{DEFAULT_INTERVAL, spawn_sources};
use omni_me_core::auto_import_scheduler::{AutoImportSource, SourceRegistry};
use omni_me_core::credentials::{self, LlmRole};
use omni_me_core::db::Database;
use omni_me_core::events::{EventStore, ProjectionRunner, SurrealEventStore, registry};
use omni_me_core::extraction::DocumentExtractor;
use omni_me_core::jobs::alerts::AlertEngine;
use omni_me_core::jobs::large_charge::LargeChargeDetector;
use omni_me_core::jobs::runs::{RunStore, SurrealRunStore};
use omni_me_core::jobs::summary::SummaryJob;
use omni_me_core::llm::{
    ClientOptions, LlmClient, build_extractor, build_llm_client, build_reader, build_transcriber,
};
use omni_me_core::notify::NtfyNotifier;
use omni_me_core::runtime::Instance;

const DB_PATH: &str = "surreal_data/server.db";
const DEFAULT_LISTEN_ADDR: &str = "0.0.0.0:3000";
const DEFAULT_BLOB_DIR: &str = "blobs";

/// Where to listen, from `OMNI_LISTEN_ADDR` or the default.
///
/// The port is what lets a dev server run beside the live one; `DB_PATH` and `BLOB_DIR` are
/// already relative to the working directory.
/// A bad value is never replaced with the default: on 3000 it could answer in the live
/// server's place with an empty database.
fn listen_addr() -> String {
    match std::env::var("OMNI_LISTEN_ADDR") {
        Ok(addr) if addr.trim().is_empty() => DEFAULT_LISTEN_ADDR.to_string(),
        Ok(addr) => addr,
        Err(_) => DEFAULT_LISTEN_ADDR.to_string(),
    }
}

/// The directory `DB_PATH` hangs off, which is the process working directory.
///
/// The deployment marker goes here rather than beside the database file: the
/// container mounts its whole stateful volume at this path, so the marker
/// travels with a clone of the data instead of with the config that read it.
pub(crate) fn data_root() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// Where blobs live, from `BLOB_DIR` or the default.
///
/// Public because the overlay needs the same answer. It builds the IMAP
/// sources (handler composition is per-app policy) and those archive every
/// message they fetch — resolving the path independently there would let the
/// two disagree, and a document written to the wrong directory is one the
/// `/blobs/{hash}` route cannot serve.
pub fn blob_dir_from_env() -> PathBuf {
    std::env::var("BLOB_DIR")
        .unwrap_or_else(|_| DEFAULT_BLOB_DIR.into())
        .into()
}

/// The job run store. A schema failure is logged, not fatal: every run write
/// then fails and logs too, and the imports themselves are unaffected.
async fn run_store(db: &Arc<Database>) -> Arc<dyn RunStore> {
    let store = SurrealRunStore::new((**db).clone());
    if let Err(e) = store.init_schema().await {
        tracing::error!(error = %e, "job run store unavailable; runs will not be recorded");
    }
    Arc::new(store)
}

/// Critical alerts and the daily review summary, when ntfy is configured. Also
/// starts the flush that sends alerts held through quiet hours and retries failed sends.
async fn alert_engine(
    db: &Arc<Database>,
    runs: Arc<dyn RunStore>,
    secrets: &HashMap<String, String>,
) -> Option<Arc<AlertEngine>> {
    let Some(ntfy) = NtfyNotifier::from_env(secrets) else {
        tracing::info!("OMNI_NTFY_URL or OMNI_NTFY_TOPIC unset; alerts are off");
        return None;
    };
    tracing::info!(
        topic = ntfy.topic(),
        "alerts and the daily summary on, through ntfy"
    );
    let ntfy: Arc<dyn omni_me_core::notify::Notifier> = Arc::new(ntfy);
    let summary = Arc::new(SummaryJob::new((**db).clone(), runs.clone(), ntfy.clone()));
    match summary.init_schema().await {
        Ok(()) => summary.spawn(),
        Err(e) => tracing::error!(error = %e, "summary store unavailable; no daily summary"),
    }
    let engine = Arc::new(AlertEngine::new((**db).clone(), runs, ntfy));
    if let Err(e) = engine.init_schema().await {
        tracing::error!(error = %e, "alert store unavailable; alerts are off");
        return None;
    }
    engine.clone().spawn();
    Some(engine)
}

/// The off-box backup, when the `backup_*` secrets are set. Design: `docs/src/backup.md`.
fn spawn_backup(
    db: &Arc<Database>,
    secrets: &HashMap<String, String>,
    runs: Arc<dyn RunStore>,
    alerts: Option<Arc<AlertEngine>>,
) {
    use omni_me_core::backup::{BackupConfig, BackupJob, BackupPaths};
    let cfg = match BackupConfig::from_secrets(secrets) {
        Ok(Some(cfg)) => cfg,
        Ok(None) => {
            tracing::warn!("backup_* secrets unset; the off-box backup is off");
            return;
        }
        Err(e) => {
            tracing::error!(error = %e, "the off-box backup is off");
            return;
        }
    };
    let config = [
        omni_me_core::paths::config_dir(),
        omni_me_core::paths::state_dir(),
    ]
    .into_iter()
    .flatten()
    .collect();
    let observers: Vec<Arc<dyn omni_me_core::jobs::runs::RunObserver>> = alerts
        .into_iter()
        .map(|e| e as Arc<dyn omni_me_core::jobs::runs::RunObserver>)
        .collect();
    BackupJob {
        cfg,
        db: (**db).clone(),
        paths: BackupPaths {
            blob_dir: blob_dir_from_env(),
            staging: data_root().join("backup-staging"),
            config,
        },
        runs,
        observers,
    }
    .spawn();
}

#[derive(Clone)]
pub struct AppState {
    pub db: Arc<Database>,
    /// Text LLM client — `Arc<dyn LlmClient>` so the endpoint is swappable:
    /// any OpenAI-compatible endpoint `[llm]` selects, or a `NullLlmClient` that
    /// reports the gap when none is configured. Selected once at boot by
    /// [`build_llm_client`].
    pub llm_client: Arc<dyn LlmClient>,
    pub blob_dir: Arc<PathBuf>,
    pub extractor: Arc<dyn DocumentExtractor>,
    /// Status registry for auto-import sources. Empty when the source builder
    /// returns no sources; populated by [`run`] via [`spawn_sources`].
    pub auto_import_registry: SourceRegistry,
    /// The handles needed to *build* an auto-import source live — the in-app
    /// add-source endpoint (3.7 fast-follow) constructs a source from these and
    /// spawns it straight into `auto_import_registry`, no restart required.
    /// `default_interval` is what a freshly-added source inherits unless it
    /// declares its own `schedule_secs`.
    pub store: Arc<dyn EventStore>,
    pub projections: ProjectionRunner,
    pub device_id: String,
    pub default_interval: Duration,
    /// The credentials file's name-keyed `secrets` map, for routes that take a secret's name
    /// rather than the secret (statement passwords). The engine never learns the institution's
    /// rule for deriving one, the same indirection `[llm].api_key` uses.
    pub secrets: Arc<HashMap<String, String>>,
    /// Which deployment this server's data belongs to, reported on `/health` so
    /// a destructive tool can ask before it acts. `None` means nothing declared
    /// one, which every such tool must treat as a refusal.
    pub instance: Option<Instance>,
    /// The one feature-wipe preview a confirm may act on. See
    /// [`routes::WipeTicket`]. Separate slot from the document purge's: the two
    /// destroy different things, and one ticket covering both would let a
    /// document-purge confirm redeem a token issued for a ledger wipe.
    pub wipe_ticket: Arc<tokio::sync::Mutex<Option<routes::WipeTicket>>>,
    /// The one purge preview a confirm may act on. See
    /// [`routes::PurgeTicket`].
    ///
    /// In memory, not persisted, and that is correct: a restart should void an
    /// unconfirmed preview rather than let one be redeemed against an archive that
    /// has moved on.
    pub purge_ticket: Arc<tokio::sync::Mutex<Option<routes::PurgeTicket>>>,
    /// `None` when [`RunConfig::calendar`] is.
    pub calendar: Option<Arc<omni_me_core::calendar::sync::Reader>>,
}

/// The shared runtime handles [`run`] hands a [`SourceBuilder`] so it can
/// construct concrete sources without `run` knowing their types. The builder
/// reads whatever else it needs (e.g. bank credentials) itself.
pub struct SourceCtx {
    pub db: Arc<Database>,
    pub store: Arc<dyn EventStore>,
    pub projections: ProjectionRunner,
    pub device_id: String,
    pub extractor: Arc<dyn DocumentExtractor>,
}

/// The future a [`SourceBuilder`] returns: boxed + pinned + `Send`, resolving to
/// the constructed sources. Named so the boxed-async type isn't spelled out at
/// every call site (and to keep clippy's `type_complexity` quiet).
pub type SourceFuture = Pin<Box<dyn Future<Output = Vec<Arc<dyn AutoImportSource>>> + Send>>;

/// A caller-supplied factory that builds the auto-import sources from the
/// engine's runtime handles. Boxed so it can live in [`RunConfig`]; `FnOnce`
/// because `run` calls it exactly once and consumes the [`SourceCtx`]; returns a
/// [`SourceFuture`] because building a source is async (an `ImapSource` connects
/// on construction). `Send` so it crosses `run`'s `.await` points.
pub type SourceBuilder = Box<dyn FnOnce(SourceCtx) -> SourceFuture + Send>;

/// Configuration handed to [`run`]. Carries only the source-construction seam;
/// everything else the engine derives itself. The account roster is a *client*
/// concern (it drives the Accounts screen, not the server), so it is
/// intentionally absent here.
pub struct RunConfig {
    pub source_builder: SourceBuilder,
    /// The calendar this server reads every 15 minutes and on `POST /calendar/refresh`
    /// (ruling 113). The public binary has none; a deployment supplies its own (133).
    pub calendar: Option<Arc<dyn omni_me_core::calendar::CalendarSource>>,
}

/// Boot the public server: run all generic startup, delegate source
/// construction to `cfg.source_builder`, spawn the resulting sources, then
/// serve until SIGTERM / Ctrl-C.
pub async fn run(cfg: RunConfig) {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                // `omni_me_core=info` ensures auto-import scheduler ticks +
                // warnings surface in default logs.
                "omni_me_server=debug,omni_me_core=info,tower_http=debug".into()
            }),
        )
        .init();

    // Before the database, not after: a mismatch means one of the two is
    // pointed at the wrong data, and opening SurrealKV takes a lock and can
    // migrate. See `docs/src/isolation.md`.
    let instance = match omni_me_core::runtime::resolve_instance(&data_root()) {
        Ok(instance) => instance,
        Err(e) => {
            tracing::error!("{e}");
            std::process::exit(1);
        }
    };
    tracing::info!(
        instance = instance.map_or("unknown", |i| i.as_str()),
        "deployment identity"
    );

    let db = omni_me_core::db::connect(DB_PATH)
        .await
        .expect("failed to connect to SurrealDB");

    // A missing credentials file is default-empty, so a zero-config engine still boots.
    // A present but unparseable one is an error, not a warning: the failure is whole-file, so
    // one bad key in `[server]` silently takes `[llm]` and every `[imap.*]` account with it.
    let creds = match credentials::default_path() {
        Ok(path) => match credentials::load(&path) {
            Ok(creds) => creds,
            Err(e) => {
                tracing::error!(
                    path = %path.display(),
                    error = %e,
                    "credentials file could not be parsed — CONTINUING WITH NONE OF IT: no LLM \
                     provider, no auto-import sources, no server token. Fix the file and restart.",
                );
                credentials::Credentials::default()
            }
        },
        Err(e) => {
            tracing::warn!(error = %e, "no credentials path — continuing with defaults");
            credentials::Credentials::default()
        }
    };

    // HTTP bearer token. Deliberately FAILS OPEN when `[server]` is absent:
    // upgrading the box must not start rejecting devices that haven't been
    // given the token yet, or a routine deploy silently kills sync everywhere
    // and looks like a network fault. The warning below carries a ready-made
    // token so closing the gap is copy-paste, and it keeps shouting on every
    // boot until it is closed.
    let auth_token = creds
        .server
        .as_ref()
        .map(|s| s.auth_token.clone())
        .filter(|t| !t.trim().is_empty());
    if auth_token.is_none() {
        tracing::warn!(
            suggested_token = %credentials::generate_auth_token(),
            "SECURITY: no [server].auth_token configured — every endpoint is \
             unauthenticated to anything that can reach this port. Add \
             `[server]\\nauth_token = \"<token>\"` to credentials.toml and set the \
             same value on each device (Settings → Server token), then restart.",
        );
    }

    // Role D, not `[llm]` directly. The only thing this client serves is
    // `POST /notes/{id}/process`, which extracts tags, tasks, dates and expenses
    // from raw note text — the structurer's job, chosen on cost and abstention.
    //
    // `ClientOptions::default()` is deliberate — routing preferences are gateway
    // vocabulary, and production goes direct to the provider. See
    // `core::llm::ClientOptions`.
    let llm_client = build_llm_client(&creds, ClientOptions::default(), LlmRole::Structurer);

    let blob_dir: PathBuf = blob_dir_from_env();
    tokio::fs::create_dir_all(&blob_dir)
        .await
        .expect("failed to create blob dir");
    tracing::info!("blob dir: {}", blob_dir.display());

    let db_arc = Arc::new(db);

    // Built outside any auto-import conditional: `/documents/extract` needs it either way, and
    // a missing key degrades to `NullExtractor` rather than failing the zero-config boot.
    // `ClientOptions::default()` on purpose: production calls the provider directly.
    let extractor: Arc<dyn DocumentExtractor> = build_extractor(&creds, ClientOptions::default());

    // Shared registry — populated below by spawn_sources, read by the
    // /auto_import/status + /auto_import/tick route handlers via AppState.
    let runs = run_store(&db_arc).await;
    let auto_import_registry = SourceRegistry::new().with_run_store(runs.clone());
    let alerts = alert_engine(&db_arc, runs.clone(), &creds.secrets).await;
    spawn_backup(&db_arc, &creds.secrets, runs, alerts.clone());
    let auto_import_registry = match alerts {
        Some(engine) => {
            let charges = LargeChargeDetector::new((*db_arc).clone(), engine.clone());
            auto_import_registry
                .with_observer(engine)
                .with_observer(Arc::new(charges))
        }
        None => auto_import_registry,
    };

    // Auto-import build handles. Built before AppState so the state can carry
    // *clones* (the in-app add-source endpoint constructs + spawns a source live
    // from them) while the boot-time `SourceCtx` builder consumes the originals.
    // Devices run their own projections; the server keeps only the tables its own
    // background work queries. First boot on an existing log replays it.
    let device_id =
        std::env::var("OMNI_SERVER_DEVICE_ID").unwrap_or_else(|_| "server-auto-import".to_string());
    // Receipt hints search transaction descriptions; nothing here queries the others.
    let server_projections =
        ProjectionRunner::new((*db_arc).clone(), registry::build_projections_server())
            .with_search_indexes(omni_me_core::events::SearchIndexes::Ledger);
    if let Err(e) = server_projections.init_all().await {
        tracing::warn!(error = %e, "server projection_versions init failed");
    }
    let event_store_arc: Arc<dyn EventStore> = Arc::new(SurrealEventStore::new((*db_arc).clone()));

    // OMNI_AUTO_IMPORT_INTERVAL_SECS override: lets a dev-test shrink the
    // 30-min default so a batch lands during a manual test window. Clamped to
    // [60, 3600] — below 60s hammers upstream APIs, above 3600s is no
    // different from the default for testing.
    let interval = std::env::var("OMNI_AUTO_IMPORT_INTERVAL_SECS")
        .ok()
        .and_then(|s| s.parse::<u64>().ok())
        .map(|s| s.clamp(60, 3600))
        .map(Duration::from_secs)
        .unwrap_or(DEFAULT_INTERVAL);

    let state = AppState {
        db: db_arc.clone(),
        llm_client,
        blob_dir: Arc::new(blob_dir),
        extractor: extractor.clone(),
        auto_import_registry: auto_import_registry.clone(),
        store: event_store_arc.clone(),
        projections: server_projections.clone(),
        device_id: device_id.clone(),
        default_interval: interval,
        secrets: Arc::new(creds.secrets.clone()),
        instance,
        purge_ticket: Arc::new(tokio::sync::Mutex::new(None)),
        wipe_ticket: Arc::new(tokio::sync::Mutex::new(None)),
        // A refresh within five minutes of a good read skips it (review P-I2).
        calendar: cfg.calendar.map(|s| {
            Arc::new(
                omni_me_core::calendar::sync::Reader::new(s)
                    .fresh_for(std::time::Duration::from_secs(5 * 60)),
            )
        }),
    };

    // Auto-import: the engine owns the store/projections/device_id but not the
    // sources — those come from the caller's builder.
    let ctx = SourceCtx {
        db: db_arc.clone(),
        store: event_store_arc,
        projections: server_projections,
        device_id,
        extractor,
    };
    // Paused sources stay paused across restarts: re-arming a runaway bank source on reboot
    // would resume the hammering the pause stopped. A paused source is registered, never spawned.
    // An unwritable state dir is said at boot, not discovered later from a failing pause.
    if let Some(why) = omni_me_core::paths::state_dir_write_error() {
        tracing::error!(
            reason = %why,
            "auto-import config cannot be saved — pause/resume and source changes will not \
             survive a restart. The app's state dir must not contain a bind mount."
        );
    }

    let paused_names = match omni_me_core::auto_import::paused::default_path() {
        Ok(p) => omni_me_core::auto_import::paused::load(&p).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "failed to load persisted paused sources — treating none as paused");
            Default::default()
        }),
        Err(e) => {
            tracing::warn!(error = %e, "paused-sources path lookup failed — treating none as paused");
            Default::default()
        }
    };

    let sources = (cfg.source_builder)(ctx).await;
    let source_count = sources.len();
    let paused_count = paused_names.len();
    spawn_sources(sources, interval, &auto_import_registry, &paused_names).await;

    tracing::info!(
        sources = source_count,
        paused = paused_count,
        interval_secs = interval.as_secs(),
        "auto-import scheduler initialized"
    );

    // Document enrichment: the scheduled pass ingest defers the model half to.
    // Every feature is passed because the server resolves no `ResolvedConfig`,
    // which is what it already does on the archive route — the same policy made
    // explicit rather than a new one.
    let enrich_writer = Arc::new(omni_me_core::events::EventWriter::new(
        state.store.clone(),
        state.projections.clone(),
        omni_me_core::config::ALL_FEATURES.iter().copied().collect(),
        state.device_id.clone(),
    ));
    // Free and model-less, so it runs whether or not enrichment is enabled.
    let passwords = omni_me_core::credentials::PdfPasswords::from_secrets(&state.secrets);
    if !passwords.is_empty() {
        let (db, writer, blob_dir) = (
            (*state.db).clone(),
            enrich_writer.clone(),
            (*state.blob_dir).clone(),
        );
        tokio::spawn(async move {
            match omni_me_core::document_enrichment::reread_textless_pdfs(
                &db, &writer, &blob_dir, &passwords,
            )
            .await
            {
                Ok(s) => tracing::info!(
                    candidates = s.candidates,
                    read = s.read,
                    still_locked = s.still_locked,
                    no_text = s.no_text,
                    no_bytes = s.no_bytes,
                    "textless pdfs re-read against the configured passwords"
                ),
                Err(e) => tracing::warn!(error = %e, "re-reading textless pdfs failed"),
            }
        });
    }
    // Repeating obligations: the next occurrence once the latest is closed or due. Ruling 131.
    {
        let (db, writer) = ((*state.db).clone(), enrich_writer.clone());
        tokio::spawn(async move {
            use omni_me_core::tasks::repeats;
            let mut tick = tokio::time::interval(repeats::TICK);
            loop {
                tick.tick().await;
                let today = match repeats::today(&db).await {
                    Ok(d) => d,
                    Err(e) => {
                        tracing::warn!(error = %e, "repeating tasks: no zone; skipped");
                        continue;
                    }
                };
                match repeats::run(&db, &writer, today).await {
                    Ok(0) => {}
                    Ok(n) => tracing::info!(created = n, "repeating tasks: next occurrences made"),
                    Err(e) => tracing::warn!(error = %e, "repeating tasks: run failed"),
                }
            }
        });
    }
    // The morning plan's one silent push, and closing plans that lapsed or were replaced. The
    // agent drafts the plan. Ruling 98.
    {
        let notifier = NtfyNotifier::from_env(&state.secrets)
            .map(|n| Arc::new(n) as Arc<dyn omni_me_core::notify::Notifier>);
        Arc::new(omni_me_core::planning::ritual::RitualJob::new(
            (*state.db).clone(),
            enrich_writer.clone(),
            notifier,
        ))
        .spawn();
    }
    // Routine items ticked from journal lines, on the structurer seat. Ruling 127.
    if state.llm_client.model_name() != "none" {
        let (db, writer, llm) = (
            (*state.db).clone(),
            enrich_writer.clone(),
            state.llm_client.clone(),
        );
        tokio::spawn(async move {
            use omni_me_core::routine_ticks;
            if let Err(e) = routine_ticks::init_schema(&db).await {
                tracing::error!(error = %e, "journal ticks: no state table; job off");
                return;
            }
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(15 * 60));
            loop {
                tick.tick().await;
                let tz = match omni_me_core::events::load_shared(&db).await {
                    Ok(c) => omni_me_core::assistant::scheduled::user_timezone(&c),
                    Err(e) => {
                        tracing::warn!(error = %e, "journal ticks: no config; skipped");
                        continue;
                    }
                };
                let today = chrono::Utc::now().with_timezone(&tz).date_naive();
                let dates = [today - chrono::Duration::days(1), today];
                match routine_ticks::run(&db, &writer, llm.as_ref(), &dates, tz).await {
                    Ok(r) if r.lines_read == 0 => {}
                    Ok(r) => tracing::info!(
                        lines = r.lines_read,
                        ticked = r.ticked,
                        "journal ticks: lines read"
                    ),
                    Err(e) => tracing::warn!(error = %e, "journal ticks: run failed"),
                }
            }
        });
    }
    // People mentions in journal lines, task text and email senders. Known names match with no
    // model; new names are role D's, so without a model only known names are found. Rulings
    // 124, 136, 137.
    {
        let (db, writer, blob_dir) = (
            (*state.db).clone(),
            enrich_writer.clone(),
            (*state.blob_dir).clone(),
        );
        let llm = (state.llm_client.model_name() != "none").then(|| state.llm_client.clone());
        let own: Vec<String> = creds
            .imap
            .values()
            .map(|a| a.account.trim().to_lowercase())
            .collect();
        tokio::spawn(async move {
            use omni_me_core::people::finding;
            if let Err(e) = finding::init_schema(&db).await {
                tracing::error!(error = %e, "people mentions: no state table; job off");
                return;
            }
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(15 * 60));
            loop {
                tick.tick().await;
                let config = match omni_me_core::events::load_shared(&db).await {
                    Ok(c) => c,
                    Err(e) => {
                        tracing::warn!(error = %e, "people mentions: no config; skipped");
                        continue;
                    }
                };
                if !config.enabled(omni_me_core::config::Feature::People) {
                    continue;
                }
                let tz = omni_me_core::assistant::scheduled::user_timezone(&config);
                let today = chrono::Utc::now().with_timezone(&tz).date_naive();
                let mail = finding::Mailbox {
                    blob_dir: &blob_dir,
                    own_addresses: &own,
                };
                match finding::run(&db, &writer, llm.as_deref(), Some(mail), today, tz).await {
                    Ok(r) if r.lines_read == 0 => {}
                    Ok(r) => tracing::info!(
                        lines = r.lines_read,
                        mentions = r.mentions,
                        guessed = r.guessed,
                        "people mentions: sources read"
                    ),
                    Err(e) => tracing::warn!(error = %e, "people mentions: run failed"),
                }
            }
        });
    }
    // The calendar, read every 15 minutes. Ruling 113.
    match state.calendar.clone() {
        Some(reader) => {
            let (db, writer) = ((*state.db).clone(), enrich_writer.clone());
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(std::time::Duration::from_secs(15 * 60));
                loop {
                    tick.tick().await;
                    match reader.read(&db, &writer, chrono::Utc::now()).await {
                        Ok(omni_me_core::calendar::sync::SyncOutcome::Unchanged) => {}
                        Ok(outcome) => tracing::info!(?outcome, "calendar read"),
                        Err(e) => tracing::warn!(error = %e, "calendar: read failed"),
                    }
                }
            });
        }
        None => tracing::info!("no calendar source; the calendar read is off"),
    }
    // Coursework deadlines from the LEARN feed, when its address is configured. Ruling 122.
    if let Some(url) = state.secrets.get("learn_feed_url").cloned() {
        let (db, writer) = ((*state.db).clone(), enrich_writer.clone());
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(std::time::Duration::from_secs(6 * 3600));
            loop {
                tick.tick().await;
                match omni_me_core::tasks::queries::poll_learn(&db, &writer, &url).await {
                    Ok((feed, recorded, moved)) => tracing::info!(
                        deadlines = feed.deadlines.len(),
                        unclassified = feed.problems.len(),
                        recorded,
                        tasks_moved = moved,
                        "learn feed read"
                    ),
                    Err(e) => tracing::warn!(error = %e, "learn feed: read failed"),
                }
            }
        });
    } else {
        tracing::info!("learn_feed_url not in secrets; the LEARN deadline feed is off");
    }
    enrichment_scheduler::spawn(
        (*state.db).clone(),
        enrich_writer,
        (*state.blob_dir).clone(),
        build_reader(&creds, ClientOptions::default()),
        build_transcriber(&creds, ClientOptions::default()),
        enrichment_scheduler::config_from_env(),
    );

    // App-update hosting (optional, generic): when UPDATES_DIR is set the server
    // serves that directory read-only under /updates so a self-hosted box can
    // hand out signed app artifacts + per-platform manifests to its own devices
    // over the tailnet. Unset → the route is absent (404). Bank-free: any
    // self-hoster can point UPDATES_DIR at their own release dir.
    let updates_dir = std::env::var("UPDATES_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .map(PathBuf::from);
    match &updates_dir {
        Some(d) => tracing::info!("updates dir: {} (serving /updates)", d.display()),
        None => tracing::info!("UPDATES_DIR unset — /updates route disabled"),
    }

    let app = build_app(state, updates_dir, auth_token);

    let addr = listen_addr();
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .expect("failed to bind");

    tracing::info!("listening on {addr}");

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .expect("server error");
}

/// Assemble the HTTP router. Split out of [`run`] so tests can build the exact
/// production route set against a test [`AppState`]. `updates_dir`, when `Some`,
/// mounts a read-only static file service at `/updates` (app-update hosting);
/// `None` leaves the route absent.
pub fn build_app(
    state: AppState,
    updates_dir: Option<PathBuf>,
    auth_token: Option<String>,
) -> Router {
    // Everything that reads or writes state sits behind the bearer gate. The
    // exceptions are deliberate: `/health` has to answer the deploy's readiness
    // probe before any device is provisioned, and `/updates` has to stay
    // reachable so a device that has lost its token can still pull an APK and
    // recover — it serves only already-published artifacts.
    let mut protected = Router::new()
        .merge(routes::sync_routes())
        .merge(routes::notes_routes())
        .layer(DefaultBodyLimit::max(256 * 1024))
        .merge(routes::blob_routes())
        .merge(routes::documents_routes())
        .merge(routes::statement_routes())
        .merge(routes::auto_import_routes())
        .merge(routes::jobs_routes())
        .merge(routes::feedback_routes())
        .merge(routes::llm_routes())
        .merge(routes::task_routes())
        .merge(routes::planning_routes())
        .merge(routes::people_routes())
        // Behind the bearer gate like the rest, and with two gates of its own on
        // top: a preview ticket and a named instance. See `routes::wipe`.
        .merge(routes::wipe_routes());

    if let Some(token) = auth_token {
        // `route_layer`, NOT `layer`: a plain `layer` also wraps the fallback,
        // so every unmatched path would answer 401 instead of 404 — which turns
        // a typo'd URL into an auth failure and makes the box maddening to
        // debug. `route_layer` only runs for paths this router actually has.
        protected = protected.route_layer(middleware::from_fn_with_state(
            Arc::new(token),
            require_token,
        ));
    }

    let mut app = Router::new().route("/health", get(health)).merge(protected);

    if let Some(dir) = updates_dir {
        // ServeDir maps /updates/<rel> -> <dir>/<rel>; missing files → 404. GETs
        // carry no request body, so the 256 KiB DefaultBodyLimit above is
        // irrelevant to serving large artifacts (APK / AppImage).
        app = app.nest_service("/updates", ServeDir::new(dir));
    }

    // No CORS layer on purpose: the frontend never calls HTTP directly, and a permissive one let
    // any open page drive these endpoints. Text/plain and multipart routes are still "simple
    // requests", so the bearer token guards them; dev, without one, is tailnet-only.
    app.layer(TraceLayer::new_for_http()).with_state(state)
}

/// Reject any request that does not carry `Authorization: Bearer <token>`.
///
/// The comparison is constant-time in the length-equal case; an attacker who
/// can measure it is already on the tailnet, but the cost of getting this right
/// is one loop.
async fn require_token(
    State(expected): State<Arc<String>>,
    req: Request<axum::body::Body>,
    next: Next,
) -> Result<Response, StatusCode> {
    let presented = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or("");

    if constant_time_eq(presented.as_bytes(), expected.as_bytes()) {
        Ok(next.run(req).await)
    } else {
        // No body: nothing to learn from the response beyond "not authorized".
        Err(StatusCode::UNAUTHORIZED)
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Readiness probe, and the one channel by which a remote tool learns which
/// deployment it is talking to.
///
/// Stays outside the bearer gate so the answer is available before a device is
/// provisioned — which is also what lets a destructive script check it without
/// holding a token.
async fn health(State(state): State<AppState>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "status": "ok",
        "instance": state.instance.map_or("unknown", |i| i.as_str()),
    }))
}

// Both selectors live in `omni_me_core::llm`, so no host can disagree with
// another about which provider a `[llm]` section selects. The extractor joined
// them when `--bench-extraction` became a second caller; the server remains the
// only place extraction calls originate, which is what
// `feedback_llm_server_side.md` asks for.

async fn shutdown_signal() {
    let ctrl_c = async {
        signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    let terminate = async {
        signal::unix::signal(signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler")
            .recv()
            .await;
    };

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }

    tracing::info!("shutdown signal received, starting graceful shutdown");
}

#[cfg(test)]
mod tests {
    use super::*;
    use omni_me_core::credentials::{Credentials, LlmProviderConfig};

    /// The port is the last thing standing between one server and two.
    ///
    /// Serialised by hand rather than run as three tests: `set_var` is process
    /// global and Rust runs tests in threads, so a parallel neighbour reading this
    /// variable would see whatever the other test happened to set. Splitting it up
    /// would make the failure intermittent, which is worse than the coupling.
    #[test]
    fn the_listen_address_is_overridable_but_never_silently_defaulted() {
        // SAFETY: single-threaded within this test, and the variable is read by
        // nothing else in the test binary.
        unsafe {
            std::env::remove_var("OMNI_LISTEN_ADDR");
            assert_eq!(
                listen_addr(),
                DEFAULT_LISTEN_ADDR,
                "unset means the default"
            );

            std::env::set_var("OMNI_LISTEN_ADDR", "0.0.0.0:3100");
            assert_eq!(
                listen_addr(),
                "0.0.0.0:3100",
                "a second instance needs this"
            );

            // Passed through, not repaired. A typo must fail to bind loudly
            // rather than start a second server on the live port with an empty
            // database.
            std::env::set_var("OMNI_LISTEN_ADDR", "not-an-address");
            assert_eq!(listen_addr(), "not-an-address");

            // Blank is the one case that is genuinely "unset" — an unfilled
            // template line, not an intention.
            std::env::set_var("OMNI_LISTEN_ADDR", "   ");
            assert_eq!(listen_addr(), DEFAULT_LISTEN_ADDR);

            std::env::remove_var("OMNI_LISTEN_ADDR");
        }
    }

    fn openai_llm(vision: bool) -> LlmProviderConfig {
        LlmProviderConfig {
            provider: "openai_compatible".into(),
            base_url: Some("http://localhost:11434/v1".into()),
            model: Some("llava".into()),
            api_key: Some("k".into()),
            vision,
            allow_closed_weights: false,
            zero_retention: true,
            ..Default::default()
        }
    }

    /// Role C overriding `[llm]`: the case the role split exists for — the
    /// assistant on a text-only model while the extractor reads images.
    fn llm_with_extractor_role(model: &str) -> LlmProviderConfig {
        LlmProviderConfig {
            model: Some("openai/gpt-oss-120b".into()),
            vision: false,
            extractor: Some(omni_me_core::credentials::LlmRoleOverride {
                model: Some(model.into()),
                vision: Some(true),
                ..Default::default()
            }),
            ..openai_llm(false)
        }
    }

    #[test]
    fn a_role_inherits_base_url_and_key_it_does_not_restate() {
        let cfg = llm_with_extractor_role("z-ai/glm-5.3-flash")
            .for_role(omni_me_core::credentials::LlmRole::Extractor);
        assert_eq!(cfg.base_url.as_deref(), Some("http://localhost:11434/v1"));
        assert_eq!(cfg.api_key.as_deref(), Some("k"));
        assert_eq!(cfg.provider, "openai_compatible");
    }

    /// Selection itself is tested in `core::llm::provider`. What is worth
    /// asserting here is the pairing the server owns: one `[llm]` section feeds
    /// both the text client and the extractor, and `vision` gates only the
    /// second — a text client must not require a vision-capable endpoint.
    #[test]
    fn the_vision_flag_gates_the_extractor_without_touching_the_text_client() {
        let creds = Credentials {
            llm: Some(openai_llm(false)),
            ..Default::default()
        };
        assert_eq!(
            build_llm_client(&creds, ClientOptions::default(), LlmRole::Structurer).model_name(),
            "llava"
        );
        assert_eq!(
            build_extractor(&creds, ClientOptions::default()).name(),
            "null"
        );
    }
}
