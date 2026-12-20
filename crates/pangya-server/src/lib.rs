#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

//! Testable configuration and M2/M3 modular-monolith composition.

pub mod client_web;
pub mod configuration;
pub mod publish_report;

use std::{
    env, fs,
    io::{Read as _, Write as _},
    net::SocketAddr,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use clap::{ArgGroup, Args, Parser, Subcommand};
use configuration::{AppConfig, CliOverrides, ConfigLoadError};
use pangya_data::{Catalog, CatalogKind, CatalogPricing};
use pangya_domain::{
    AccountId, AccountRepository, AccountRole, AdminRepository, BalanceGrant, CourseId,
    EconomyRepository, HandoverRepository, ItemTypeId, LoginBonusReward, MatchPlan,
    MatchRepository, NewAccount, Nickname, PlayerRepository, RepositoryError, StorageObserver,
    Username,
};
use pangya_game::{
    BoxTables, EconomyRuntimeConfig, GameObserver, GameRuntimeConfig, GameRuntimeLimits,
    GameService, LobbyLimits, LoginBonusRuntimeConfig, RoomActorLimits, ScratchyTable,
    SoloRuntimeConfig, StrokeRuntimeConfig,
};
use pangya_login::{
    AdvertisedGameServer, BoundedCredentialExecutor, CanonicalTransportSecret, CredentialPolicy,
    LoginRuntimeConfig, LoginRuntimeLimits, LoginService,
};
use pangya_message::{MessageService, PostgresStore};
use pangya_observability::{
    HealthState, LogFormat, M2Metrics, TracingError, install_tracing, serve_admin,
};
use pangya_protocol::CodecLimits;
use pangya_storage::{PgRepository, PgStorageConfig, StorageBootstrapError, migrate};
use thiserror::Error;
use tokio::{
    io::AsyncReadExt as _,
    net::TcpListener,
    task::JoinSet,
    time::{sleep, timeout},
};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

/// PangYa-RS command line. Secret content is deliberately absent.
#[derive(Debug, Parser)]
#[command(name = "pangya-server", version, about)]
pub struct Cli {
    /// Optional TOML configuration path.
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,
    /// Explicitly acknowledges any configured non-loopback bind.
    #[arg(long, global = true)]
    pub acknowledge_public_bind: bool,
    /// Explicit profile override.
    #[arg(long, global = true)]
    pub profile: Option<String>,
    /// Explicit LoginService bind override.
    #[arg(long, global = true)]
    pub login_bind: Option<String>,
    /// Explicit admin HTTP bind override.
    #[arg(long, global = true)]
    pub http_bind: Option<String>,
    /// Action to execute.
    #[command(subcommand)]
    pub command: Command,
}

/// Top-level server commands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Runs LoginService, optional synthetic M3 GameService, and read-only admin HTTP.
    Serve,
    /// Operator account management.
    Account {
        /// Account action.
        #[command(subcommand)]
        command: AccountCommand,
    },
    /// Client catalog checks. Needs no configuration or database.
    Catalog {
        /// Catalog action.
        #[command(subcommand)]
        command: CatalogCommand,
    },
}

/// Catalog operator commands.
#[derive(Debug, Subcommand)]
pub enum CatalogCommand {
    /// Loads a catalog directory exactly as `serve` would and reports each file. Exits non-zero
    /// when any file or the catalog as a whole fails, so a deploy can run it before restarting.
    Check(CatalogCheckArgs),
}

/// Catalog check arguments.
#[derive(Debug, Args)]
pub struct CatalogCheckArgs {
    /// Directory holding the manifest and its tables.
    #[arg(long)]
    pub dir: PathBuf,
    /// Manifest path relative to the directory.
    #[arg(long, default_value = "manifest.toml")]
    pub manifest: PathBuf,
}

/// Account operator commands.
#[derive(Debug, Subcommand)]
pub enum AccountCommand {
    /// Atomically creates an account aggregate.
    Create(AccountCreateArgs),
    /// Credits an account's pang and point balances.
    Grant(AccountGrantArgs),
    /// Issues one short-lived GameService handover bearer for an account.
    Handover(AccountHandoverArgs),
    /// Sets an account's operator authorisation level.
    Role(AccountRoleArgs),
}

/// Operator role arguments.
///
/// This is how the first admin comes into existence: the admin API can grant the role, but
/// only to an operator who already holds it, so the bootstrap has to happen out of band.
#[derive(Debug, Args)]
pub struct AccountRoleArgs {
    /// Numeric account identifier.
    #[arg(long)]
    pub account_id: i64,
    /// Authorisation level to set.
    #[arg(long, value_parser = ["player", "admin"])]
    pub role: String,
}

/// Operator handover-issue arguments.
///
/// This exists so a headless client can take a seat in a room beside a real one: driving two
/// real clients on one desktop is not possible today (see `scripts/windows/pangya-client.ps1`),
/// and a versus hole needs two players. The bearer it prints is the same short-lived, single-use
/// credential LoginService hands out, and it is printed to stdout only — never logged.
#[derive(Debug, Args)]
pub struct AccountHandoverArgs {
    /// Numeric account identifier.
    #[arg(long)]
    pub account_id: i64,
}

/// Operator balance-grant arguments.
///
/// This is the supported way to fund an account for shop testing. Editing `profiles` by hand
/// bypasses the balance ceiling check and the audit line this emits.
#[derive(Debug, Args)]
pub struct AccountGrantArgs {
    /// Numeric account identifier.
    #[arg(long)]
    pub account_id: i64,
    /// Pang to add.
    #[arg(long, default_value_t = 0)]
    pub pang: u64,
    /// Points ("cookies") to add.
    #[arg(long, default_value_t = 0)]
    pub points: u64,
}

/// Nonsecret account-create arguments and one secret source selector.
#[derive(Debug, Args)]
#[command(group(
    ArgGroup::new("secret_source")
        .required(true)
        .multiple(false)
        .args(["secret_stdin", "secret_env", "secret_file"])
))]
pub struct AccountCreateArgs {
    /// Display username.
    #[arg(long)]
    pub username: String,
    /// Display nickname.
    #[arg(long)]
    pub nickname: String,
    /// Reads the canonical 32-hex client secret from standard input.
    #[arg(long)]
    pub secret_stdin: bool,
    /// Reads the secret from this environment variable name (not its value).
    #[arg(long, value_name = "ENV_NAME")]
    pub secret_env: Option<String>,
    /// Reads the secret from this mounted file.
    #[arg(long, value_name = "PATH")]
    pub secret_file: Option<PathBuf>,
}

/// Redacted typed process failure.
#[derive(Debug, Error)]
pub enum ServerError {
    /// Configuration failed.
    #[error(transparent)]
    Config(#[from] ConfigLoadError),
    /// Tracing failed.
    #[error(transparent)]
    Tracing(#[from] TracingError),
    /// Database bootstrap exhausted bounded retry.
    #[error("database connection or migration failed after bounded retries")]
    Database,
    /// `catalog check` found a file or the catalog invalid; details are on stdout.
    #[error("catalog check failed")]
    CatalogCheck,
    /// Listener bind failed.
    #[error("required listener could not bind")]
    Bind,
    /// Credential executor policy failed.
    #[error("credential executor configuration is invalid")]
    Credential,
    /// Signal handler failed.
    #[error("shutdown signal handler failed")]
    Signal,
    /// Retry schedule exceeded checked hard bounds.
    #[error("database retry schedule is invalid")]
    InvalidRetry,
    /// A required runtime task exited unexpectedly.
    #[error("required runtime task exited")]
    Runtime,
    /// Secret source was unreadable/invalid; content is never echoed.
    #[error("account secret source is invalid")]
    Secret,
    /// Account input violated policy.
    #[error("account input is invalid")]
    AccountInput,
    /// Account repository operation failed.
    #[error("account creation failed")]
    AccountCreate,
    /// Audit persistence failed.
    #[error("operator audit persistence failed")]
    Audit,
    /// Bounded catalog load or starter cross-check failed.
    #[error("catalog loading or validation failed")]
    Data,
    /// The client patch/theme web content could not be prepared.
    #[error("the client web service content could not be prepared")]
    ClientWeb,
    /// The served client archive and the loaded catalog are not from one authoring run.
    #[error("the client archive and the server catalog are out of step: {0}")]
    PublishSkew(#[from] publish_report::PublishReportError),
    /// The loaded catalog carries no par and configuration declared none either.
    #[error(
        "the configured catalog carries no course par, so course_par must be declared for \
         every enabled game mode"
    )]
    MissingCoursePar,
}

/// Executes a parsed command.
///
/// # Errors
/// Returns typed redacted startup, runtime, or operator failures.
pub async fn run(cli: Cli) -> Result<(), ServerError> {
    if let Command::Catalog {
        command: CatalogCommand::Check(args),
    } = &cli.command
    {
        return catalog_check(args);
    }
    let overrides = CliOverrides {
        acknowledge_public_bind: cli.acknowledge_public_bind,
        profile: cli.profile,
        login_bind: cli.login_bind,
        http_bind: cli.http_bind,
    };
    let config = configuration::load(cli.config.as_deref(), &overrides)?;
    let format = match config.logging_format.as_str() {
        "json" => LogFormat::Json,
        _ => LogFormat::Pretty,
    };
    install_tracing(&config.logging_filter, format)?;
    match cli.command {
        Command::Serve => serve(config).await,
        Command::Account {
            command: AccountCommand::Create(args),
        } => account_create(config, args).await,
        Command::Account {
            command: AccountCommand::Grant(args),
        } => account_grant(config, args).await,
        Command::Account {
            command: AccountCommand::Handover(args),
        } => account_handover(config, args).await,
        Command::Account {
            command: AccountCommand::Role(args),
        } => account_role(config, args).await,
        Command::Catalog { .. } => Ok(()),
    }
}

/// Reports each manifest file, then the whole catalog, on stdout: `ok <file> <kind> <records>`
/// or `FAIL <file> <kind> <error variant>`, then `catalog ok ...` or `catalog FAIL <variant>`.
fn catalog_check(args: &CatalogCheckArgs) -> Result<(), ServerError> {
    let files = Catalog::check_files(&args.dir, &args.manifest).map_err(|error| {
        println!("manifest FAIL {error:?}");
        ServerError::CatalogCheck
    })?;
    let mut failed = false;
    for (file, kind, result) in files {
        match result {
            Ok(records) => println!("ok {} {kind:?} {records}", file.display()),
            Err(error) => {
                failed = true;
                println!("FAIL {} {kind:?} {error:?}", file.display());
            }
        }
    }
    match Catalog::load(&args.dir, &args.manifest) {
        Ok(catalog) => println!(
            "catalog ok fingerprint {}",
            catalog
                .fingerprint()
                .as_bytes()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        ),
        Err(error) => {
            failed = true;
            println!("catalog FAIL {error:?}");
        }
    }
    if failed {
        Err(ServerError::CatalogCheck)
    } else {
        Ok(())
    }
}

async fn bind_after_startup_recovery<R: MatchRepository>(
    repository: &R,
    solo: Option<configuration::ValidatedSoloPractice>,
    stroke: Option<configuration::ValidatedStrokeTwo>,
    login_bind: SocketAddr,
    http_bind: SocketAddr,
    message_bind: SocketAddr,
    game_bind: Option<SocketAddr>,
) -> Result<(TcpListener, TcpListener, TcpListener, Option<TcpListener>), ServerError> {
    let recovery = match (solo, stroke) {
        (None, None) => None,
        (Some(solo), None) => Some((solo.commit_timeout, solo.startup_recovery_limit)),
        (None, Some(stroke)) => Some((stroke.commit_timeout, stroke.startup_recovery_limit)),
        (Some(solo), Some(stroke)) => Some((
            solo.commit_timeout.max(stroke.commit_timeout),
            pangya_domain::IncompleteMatchAbortLimit::new(
                solo.startup_recovery_limit
                    .get()
                    .max(stroke.startup_recovery_limit.get()),
            )
            .map_err(|_| ServerError::Runtime)?,
        )),
    };
    if let Some((commit_timeout, recovery_limit)) = recovery {
        timeout(
            commit_timeout,
            repository.abort_incomplete_matches(recovery_limit),
        )
        .await
        .map_err(|_| ServerError::Runtime)?
        .map_err(|_| ServerError::Runtime)?;
    }
    let login = TcpListener::bind(login_bind)
        .await
        .map_err(|_| ServerError::Bind)?;
    let http = TcpListener::bind(http_bind)
        .await
        .map_err(|_| ServerError::Bind)?;
    let message = TcpListener::bind(message_bind)
        .await
        .map_err(|_| ServerError::Bind)?;
    let game = match game_bind {
        Some(address) => Some(
            TcpListener::bind(address)
                .await
                .map_err(|_| ServerError::Bind)?,
        ),
        None => None,
    };
    Ok((login, http, message, game))
}

/// Resolves the configured course plan a mode will play, preferring an operator-declared par.
/// Synthetic mode shape is explicit in the returned plan rather than supplied by a legacy
/// one-hole constructor.
///
/// A declared par wins over a catalog-derived one so that an operator can always override a
/// generated catalog's value; a catalog with no par of its own then requires the declaration.
fn resolve_course_plan(
    catalog: &Catalog,
    course_id: CourseId,
    declared_par: Option<u8>,
) -> Result<MatchPlan, ServerError> {
    match declared_par {
        Some(par) => catalog
            .declared_course_plan(course_id, 1, 0, par)
            .map_err(|_| ServerError::Data),
        None => catalog.course_plan(course_id, 1, 0).map_err(|error| {
            // Distinguish "this catalog has no par to give" from "this course is not in the
            // catalog", because only the first one is fixed by editing configuration.
            if catalog.contains(CatalogKind::Course, ItemTypeId::new(course_id.get())) {
                ServerError::MissingCoursePar
            } else {
                let _ = error;
                ServerError::Data
            }
        }),
    }
}

fn resolve_solo_runtime_config(
    catalog: &Catalog,
    solo: Option<configuration::ValidatedSoloPractice>,
) -> Result<Option<SoloRuntimeConfig>, ServerError> {
    solo.map(|solo| {
        let course = resolve_course_plan(catalog, solo.course_id, solo.course_par)?;
        Ok(SoloRuntimeConfig {
            course,
            catalog_fingerprint: catalog.fingerprint(),
            loading_timeout: solo.loading_timeout,
            commit_timeout: solo.commit_timeout,
            max_strokes: solo.max_strokes,
            startup_recovery_limit: solo.startup_recovery_limit,
            shot_packets_per_window: solo.shot_packets_per_window,
        })
    })
    .transpose()
}

fn resolve_stroke_runtime_config(
    catalog: &Catalog,
    stroke: Option<configuration::ValidatedStrokeTwo>,
) -> Result<Option<StrokeRuntimeConfig>, ServerError> {
    stroke
        .map(|stroke| {
            let course = resolve_course_plan(catalog, stroke.course_id, stroke.course_par)?;
            Ok(StrokeRuntimeConfig {
                course,
                catalog_fingerprint: catalog.fingerprint(),
                loading_timeout: stroke.loading_timeout,
                turn_timeout: stroke.turn_timeout,
                game_timeout: stroke.game_timeout,
                commit_timeout: stroke.commit_timeout,
                max_strokes: stroke.max_strokes,
                startup_recovery_limit: stroke.startup_recovery_limit,
                shot_packets_per_window: stroke.shot_packets_per_window,
            })
        })
        .transpose()
}

/// Reads `data.box_table`, relative to the IFF directory, when the operator set one.
async fn load_box_tables(config: &AppConfig) -> Result<BoxTables, ServerError> {
    let (Some(directory), Some(file)) = (&config.iff_directory, &config.data_box_table) else {
        return Ok(BoxTables::default());
    };
    let path = directory.join(file);
    let text = tokio::fs::read_to_string(&path).await.map_err(|error| {
        tracing::error!(path = %path.display(), %error, "the box table could not be read");
        ServerError::Data
    })?;
    let tables = BoxTables::parse(&text).map_err(|error| {
        tracing::error!(path = %path.display(), %error, "the box table is malformed");
        ServerError::Data
    })?;
    tracing::info!(boxes = tables.len(), "box table loaded");
    Ok(tables)
}

/// Reads `data.scratchy_table`, relative to the IFF directory, when the operator set one.
async fn load_scratchy_table(config: &AppConfig) -> Result<ScratchyTable, ServerError> {
    let (Some(directory), Some(file)) = (&config.iff_directory, &config.data_scratchy_table) else {
        return Ok(ScratchyTable::default());
    };
    let path = directory.join(file);
    let text = tokio::fs::read_to_string(&path).await.map_err(|error| {
        tracing::error!(path = %path.display(), %error, "the scratchy table could not be read");
        ServerError::Data
    })?;
    let table = ScratchyTable::parse(&text).map_err(|error| {
        tracing::error!(path = %path.display(), %error, "the scratchy table is malformed");
        ServerError::Data
    })?;
    tracing::info!("scratchy table loaded");
    Ok(table)
}

/// Operator-supplied draw tables the repository may not ship (see `docs/CONFIGURATION.md`).
#[derive(Default)]
struct OperatorTables {
    boxes: BoxTables,
    scratchy: ScratchyTable,
    /// Each player's current hole, shared with the admin API's read-only live view.
    live_board: pangya_domain::LiveBoard,
}

fn compose_game_service<R>(
    repository: Arc<R>,
    catalog: Catalog,
    config: GameRuntimeConfig,
    message_server: pangya_protocol::MessageServerEntry,
    observer: Arc<dyn GameObserver>,
    shop_overlay: Option<tokio::sync::watch::Receiver<pangya_domain::ShopOverlay>>,
    tables: OperatorTables,
) -> Result<Arc<GameService<R>>, ServerError>
where
    R: HandoverRepository + PlayerRepository + MatchRepository + EconomyRepository + 'static,
{
    GameService::new(repository, catalog, config, observer)
        .map(|service| {
            service
                .with_message_server(message_server)
                .with_box_tables(tables.boxes)
                .with_scratchy_table(tables.scratchy)
                .with_live_board(tables.live_board)
        })
        .map(|service| match shop_overlay {
            Some(overlay) => service.with_shop_overlay(overlay),
            None => service,
        })
        .map(Arc::new)
        .map_err(|error| {
            tracing::error!(service = "game", %error, "service composition rejected the configuration");
            ServerError::Runtime
        })
}

async fn serve(config: AppConfig) -> Result<(), ServerError> {
    let pool = connect_and_migrate(&config).await?;
    // Written by game connections as they play, read by the admin API's live view.
    let live_board = pangya_domain::LiveBoard::default();
    // Built before the repository so that every classified storage fault, including any
    // raised during startup recovery and public-bind recording, reaches the exporter.
    let metrics = Arc::new(M2Metrics::default());
    let repository = Arc::new(PgRepository::with_observer(
        pool.clone(),
        Arc::clone(&metrics) as Arc<dyn StorageObserver>,
    ));
    prepare_public_bind(&repository, config.public_bind_enabled).await?;
    let catalog = if config.game_enabled {
        let directory = config.iff_directory.clone().ok_or(ServerError::Data)?;
        let manifest = config.data_manifest.clone().ok_or(ServerError::Data)?;
        let pricing = config
            .data_price_override_pang
            .map_or(CatalogPricing::Client, CatalogPricing::FlatPang);
        if let CatalogPricing::FlatPang(price) = pricing {
            // Operators should never be surprised by this; it changes every price in the shop.
            tracing::warn!(
                price_pang = price,
                "data.price_override_pang is set; every item the client sells is repriced"
            );
        }
        let loaded = run_detached_with_timeout(config.data_load_timeout, move || {
            Catalog::load_with_pricing(&directory, &manifest, pricing)
        })
        .await?
        .map_err(|_| ServerError::Data)?;
        loaded
            .validate_starter(&config.starter)
            .map_err(|_| ServerError::Data)?;
        Some(loaded)
    } else {
        None
    };
    let box_tables = load_box_tables(&config).await?;
    let scratchy_table = load_scratchy_table(&config).await?;
    let solo_practice = catalog
        .as_ref()
        .map(|catalog| resolve_solo_runtime_config(catalog, config.solo_practice))
        .transpose()?
        .flatten();
    let stroke_two = catalog
        .as_ref()
        .map(|catalog| resolve_stroke_runtime_config(catalog, config.stroke_two))
        .transpose()?
        .flatten();
    let economy = config.economy.map(|value| EconomyRuntimeConfig {
        command_timeout: value.command_timeout,
        commands_per_window: value.commands_per_window,
        page_size: value.page_size,
        max_purchase_quantity: value.max_purchase_quantity,
    });
    // Cloned before the game service takes it: `Catalog` is an `Arc` wrapper, so the admin
    // surface shares the same immutable tables rather than parsing them a second time.
    let admin_catalog = catalog.clone();
    // The overlay is read once at startup and republished by the admin surface on every
    // write, so a purchase resolves it from memory rather than querying per transaction.
    let shop_overlay = if config.admin_api.is_some() && catalog.is_some() {
        let loaded = repository.load_shop_overlay().await.map_err(|error| {
            tracing::error!(%error, "the shop overlay could not be loaded");
            ServerError::Database
        })?;
        if !loaded.is_empty() {
            tracing::warn!(
                overrides = loaded.len(),
                revision = loaded.revision(),
                "operator shop overrides are active; the server's prices differ from the client's"
            );
        }
        Some(Arc::new(tokio::sync::watch::channel(loaded).0))
    } else {
        None
    };
    let game = match catalog {
        Some(catalog) => {
            let login_bonus = if config.retail_bootstrap {
                catalog
                    .shop_offers()
                    .iter()
                    .find(|offer| offer.kind == pangya_domain::ItemKind::Consumable)
                    .copied()
                    .map(|definition| LoginBonusRuntimeConfig {
                        reward: LoginBonusReward {
                            definition,
                            quantity: 1,
                        },
                        calendar_days: 30,
                    })
            } else {
                None
            };
            Some(compose_game_service(
                Arc::clone(&repository),
                catalog,
                GameRuntimeConfig {
                    channel_id: config.game_channel_id,
                    advertised_channel_ids: config.game_channel_ids.clone(),
                    unknown_opcode_policy: config.unknown_opcode_policy,
                    limits: game_runtime_limits(&config)?,
                    solo_practice,
                    stroke_two,
                    economy,
                    login_bonus,
                    retail_bootstrap: config.retail_bootstrap,
                    retail_rewards: config.retail_rewards,
                    allow_solo_tourney: config.allow_solo_tourney,
                    client_utc_offset_minutes: config.client_utc_offset_minutes,
                },
                pangya_protocol::MessageServerEntry {
                    name: b"PangYa-RS Message".to_vec(),
                    id: u32::from(config.message_id),
                    max_users: config.message_capacity,
                    num_users: 0,
                    ip_address: config.message_advertise.ip().to_string().into_bytes(),
                    port: config.message_advertise.port(),
                    unknown2: pangya_protocol::UnknownBytes([0; 2]),
                    flags: pangya_protocol::UnknownBytes([0; 2]),
                    unknown3: pangya_protocol::UnknownBytes([0; 14]),
                    char_icon: 0,
                },
                metrics.clone(),
                shop_overlay.as_ref().map(|sender| sender.subscribe()),
                OperatorTables {
                    boxes: box_tables,
                    scratchy: scratchy_table,
                    live_board: live_board.clone(),
                },
            )?)
        }
        None => None,
    };
    // The admin character builder refuses to edit a player this service has connected.
    let presence = game.as_ref().map(|game| {
        let game = Arc::clone(game);
        Arc::new(move |account| game.is_online(account)) as pangya_admin::Presence
    });
    let game_bind = if config.game_enabled {
        Some(config.game_bind.ok_or(ServerError::Bind)?)
    } else {
        None
    };
    let (login_listener, http_listener, message_listener, game_listener) =
        bind_after_startup_recovery(
            repository.as_ref(),
            config.solo_practice,
            config.stroke_two,
            config.login_bind,
            config.http_bind,
            config.message_bind,
            game_bind,
        )
        .await?;

    // Prepared before readiness is claimed and before any client can ask for it. Building the
    // update list checksums the whole client directory, so it runs on a blocking worker rather
    // than stalling the runtime, and a directory that cannot be read fails startup here with an
    // actionable message instead of becoming the client's "please re-install the game" dialog.
    let client_web = match config.client_web.clone() {
        Some(settings) => {
            // The cross-check runs BEFORE the update list is built, so a skewed deployment is
            // refused by name rather than after the server has spent a full directory checksum
            // on it. It needs the catalog side too, which is why it lives here and not inside
            // `ClientWebState::prepare`: `data.iff_directory` is a `[data]` concern.
            if let Some(report) = settings.publish_report.clone() {
                let client_directory = settings.client_directory.clone();
                let manifest = config
                    .iff_directory
                    .clone()
                    .ok_or(ServerError::Data)?
                    .join(config.data_manifest.clone().ok_or(ServerError::Data)?);
                let checked = tokio::task::spawn_blocking(move || {
                    publish_report::verify(&report, &client_directory, &manifest)
                })
                .await
                .map_err(|_| ServerError::Runtime)?;
                if let Err(error) = checked {
                    tracing::error!(%error, "publish cross-check failed");
                    return Err(ServerError::PublishSkew(error));
                }
                tracing::info!("client archive and server catalog agree with the publish report");
            }
            let prepared = tokio::task::spawn_blocking(move || {
                let state = client_web::ClientWebState::prepare(&client_web::ClientWebSettings {
                    advertise: settings.advertise,
                    region: settings.region,
                    client_directory: settings.client_directory.clone(),
                    entries: settings.entries,
                    patch_version: settings.patch_version.clone(),
                    patch_number: settings.patch_number,
                    translation_catalog: settings.translation_catalog.clone(),
                    theme_directory: settings.theme_directory.clone(),
                    incremental_release: settings.incremental_release.clone(),
                })?;
                Ok::<_, client_web::ClientWebError>((settings.bind, state))
            })
            .await
            .map_err(|_| ServerError::Runtime)?
            .map_err(|error| {
                tracing::error!(%error, "client web service preparation failed");
                ServerError::ClientWeb
            })?;
            let (bind, state) = prepared;
            let listener = TcpListener::bind(bind)
                .await
                .map_err(|_| ServerError::Bind)?;
            tracing::info!(
                update_list_bytes = state.update_list_bytes().len(),
                "client patch web service ready"
            );
            Some((listener, state))
        }
        None => None,
    };

    let health = Arc::new(HealthState::new(
        Arc::clone(&metrics),
        config.heartbeat_stale_after,
        config.metrics_enabled,
    ));
    health.set_game_required(config.game_enabled);
    health.set_config_valid(true);
    health.set_database_migrated(true);
    health.set_login_bound(true);
    health.set_catalog_loaded(game.is_some());
    health.set_game_bound(game_listener.is_some());

    let policy = Arc::new(CredentialPolicy::new().map_err(|_| ServerError::Credential)?);
    let credentials = BoundedCredentialExecutor::new(
        policy,
        config.credential_concurrency,
        config.credential_queue_timeout,
        config.credential_operation_timeout,
    )
    .map_err(|_| ServerError::Credential)?;
    let source = config.game_advertise;
    let game_ipv4 = match source.ip() {
        std::net::IpAddr::V4(address) => address.to_string(),
        std::net::IpAddr::V6(_) => {
            return Err(ServerError::Config(
                configuration::ValidationError {
                    issues: vec![configuration::ConfigIssue {
                        field: "game.advertise",
                        message: "must use IPv4",
                    }],
                }
                .into(),
            ));
        }
    };
    let login = Arc::new(
        LoginService::new(
            Arc::clone(&repository),
            credentials,
            LoginRuntimeConfig {
                auto_create_accounts: config.auto_create_accounts,
                starter: config.starter.clone(),
                allowed_character_types: config.allowed_character_type_ids.clone(),
                game_server: AdvertisedGameServer {
                    message_server: Some(pangya_protocol::MessageServerEntry {
                        name: b"PangYa-RS Message".to_vec(), id: u32::from(config.message_id), max_users: config.message_capacity,
                        num_users: 0, ip_address: config.message_advertise.ip().to_string().into_bytes(), port: config.message_advertise.port(),
                        unknown2: pangya_protocol::UnknownBytes([0; 2]), flags: pangya_protocol::UnknownBytes([0; 2]),
                        unknown3: pangya_protocol::UnknownBytes([0; 14]), char_icon: 0,
                    }),
                    id: config.game_id,
                    name: config.game_name.clone(),
                    ipv4: game_ipv4,
                    port: source.port(),
                    capacity: config.game_capacity,
                },
                limits: runtime_limits(&config),
            },
            metrics.clone(),
        )
        .map_err(|error| {
            tracing::error!(service = "login", %error, "service composition rejected the configuration");
            ServerError::Runtime
        })?,
    );
    let shutdown = CancellationToken::new();
    let mut tasks = JoinSet::new();
    let login_shutdown = shutdown.child_token();
    let message = MessageService::with_store(
        std::sync::Arc::new(PostgresStore::new(pool.clone())),
        0,
        CodecLimits {
            max_client_frame_bytes: config.max_client_frame_bytes,
            max_server_plaintext_bytes: config.max_plaintext_bytes,
            max_expansion_ratio: config.max_expansion_ratio,
        },
    );
    let message_shutdown = shutdown.child_token();
    tasks.spawn(async move {
        message
            .serve(message_listener, message_shutdown)
            .await
            .map_err(|error| {
                tracing::error!(service = "message", %error, "listener stopped with an error");
                ServerError::Runtime
            })
    });
    tasks.spawn(async move {
        // The typed listener error is recorded before it collapses into the supervisor's
        // single Runtime outcome. Without this a listener that dies during startup takes the
        // whole process down while saying only "required runtime task exited".
        login
            .serve(login_listener, login_shutdown)
            .await
            .map_err(|error| {
                tracing::error!(service = "login", %error, "listener stopped with an error");
                ServerError::Runtime
            })
    });
    if let (Some(game), Some(listener)) = (game, game_listener) {
        let game_shutdown = shutdown.child_token();
        tasks.spawn(async move {
            game.serve(listener, game_shutdown).await.map_err(|error| {
                tracing::error!(service = "game", %error, "listener stopped with an error");
                ServerError::Runtime
            })
        });
    }
    // The read-only health/metrics router and the optional mutating admin API share one
    // listener because they share one audience: the operator. ADR-0016.
    //
    // It gets its own bounded credential executor rather than borrowing LoginService's: an
    // operator signing in must not be able to exhaust the permits a player's login needs, and
    // a slow Argon2id verification on one surface must not stall the other.
    let admin_api = match config.admin_api.clone() {
        Some(settings) => {
            tracing::warn!(
                session_lifetime_secs = settings.session_lifetime.as_secs(),
                "the operator admin API is enabled; this listener can now mutate player state"
            );
            let policy = Arc::new(CredentialPolicy::new().map_err(|_| ServerError::Credential)?);
            let executor = BoundedCredentialExecutor::new(
                policy,
                config.credential_concurrency,
                config.credential_queue_timeout,
                config.credential_operation_timeout,
            )
            .map_err(|_| ServerError::Credential)?;
            let state = pangya_admin::AdminState::new(
                Arc::clone(&repository) as Arc<dyn pangya_admin::AdminSurface>,
                Arc::new(executor),
                admin_catalog,
                shop_overlay.clone(),
                Some(Arc::clone(&health)),
                Some(Arc::clone(&metrics)),
                pangya_admin::AdminApiConfig {
                    session_lifetime: settings.session_lifetime,
                    logins_per_window: settings.logins_per_window,
                    rate_window: settings.rate_window,
                    reader_token: settings.reader_token,
                },
            )
            .with_live_board(live_board.clone())
            .with_players(Arc::clone(&repository) as Arc<dyn pangya_admin::LoadoutRepository>);
            Some(pangya_admin::router(match presence {
                Some(presence) => state.with_presence(presence),
                None => state,
            }))
        }
        None => None,
    };
    let http_shutdown = shutdown.child_token();
    let http_health = Arc::clone(&health);
    tasks.spawn(async move {
        serve_admin(http_listener, http_health, http_shutdown, admin_api)
            .await
            .map_err(|error| {
                tracing::error!(service = "admin_http", %error, "listener stopped with an error");
                ServerError::Runtime
            })
    });
    if let Some((listener, state)) = client_web {
        let client_web_shutdown = shutdown.child_token();
        tasks.spawn(async move {
            client_web::serve_client_web(listener, state, client_web_shutdown)
                .await
                .map_err(|error| {
                    tracing::error!(
                        service = "client_web",
                        %error,
                        "listener stopped with an error"
                    );
                    ServerError::Runtime
                })
        });
    }
    let heartbeat_shutdown = shutdown.child_token();
    let heartbeat_health = Arc::clone(&health);
    tasks.spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        loop {
            tokio::select! {
                () = heartbeat_shutdown.cancelled() => return Ok(()),
                _ = interval.tick() => heartbeat_health.heartbeat(),
            }
        }
    });
    let probe_shutdown = shutdown.child_token();
    let probe_health = Arc::clone(&health);
    let probe_pool = pool.clone();
    let probe_interval = config.database_readiness_probe_interval;
    let probe_timeout = config.database_readiness_probe_timeout;
    tasks.spawn(async move {
        run_database_probe(
            probe_pool,
            probe_health,
            probe_shutdown,
            probe_interval,
            probe_timeout,
        )
        .await
    });

    let status = supervise_tasks(
        tasks,
        shutdown_signal(),
        Arc::clone(&health),
        shutdown,
        config.shutdown_grace,
    )
    .await;
    pool.close().await;
    status
}

async fn run_detached_with_timeout<T, F>(duration: Duration, operation: F) -> Result<T, ServerError>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let (result_tx, result_rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("pangya-catalog-load".to_owned())
        .spawn(move || {
            let _ = result_tx.send(operation());
        })
        .map_err(|_| ServerError::Data)?;
    timeout(duration, result_rx)
        .await
        .map_err(|_| ServerError::Data)?
        .map_err(|_| ServerError::Data)
}

/// Persists acknowledged public-bind audit before any public listener binds.
///
/// # Errors
/// Returns [`ServerError::Audit`] and prevents binding if durable audit fails.
pub async fn prepare_public_bind(
    repository: &PgRepository,
    enabled: bool,
) -> Result<(), ServerError> {
    if enabled {
        repository
            .record_operator_audit("public_bind_enabled", None, "success")
            .await
            .map_err(|_| ServerError::Audit)?;
        tracing::warn!(
            action = "public_bind_enabled",
            "acknowledged public listener mode enabled"
        );
    }
    Ok(())
}

const SUPERVISOR_CLEANUP_ALLOWANCE: Duration = Duration::from_millis(250);

/// Supervises required tasks and guarantees one readiness-first cleanup path.
///
/// # Errors
/// Returns the original signal error or required-task failure after bounded cleanup.
pub async fn supervise_tasks<F>(
    mut tasks: JoinSet<Result<(), ServerError>>,
    signal: F,
    health: Arc<HealthState>,
    shutdown: CancellationToken,
    grace: Duration,
) -> Result<(), ServerError>
where
    F: std::future::Future<Output = Result<(), ServerError>>,
{
    let cleanup_grace = grace
        .checked_add(SUPERVISOR_CLEANUP_ALLOWANCE)
        .unwrap_or(grace);
    tokio::pin!(signal);
    let mut status = tokio::select! {
        signal_status = &mut signal => signal_status,
        joined = tasks.join_next() => match joined {
            Some(Ok(Err(error))) => Err(error),
            Some(Ok(Ok(()))) | Some(Err(_)) | None => Err(ServerError::Runtime),
        },
    };
    health.begin_shutdown();
    health.set_login_bound(false);
    health.set_game_bound(false);
    health.set_catalog_loaded(false);
    health.set_database_migrated(false);
    shutdown.cancel();
    let drain = async {
        let mut first_failure = None;
        while let Some(joined) = tasks.join_next().await {
            let failure = required_task_failure(joined);
            if first_failure.is_none() {
                first_failure = failure;
            }
        }
        first_failure
    };
    match timeout(cleanup_grace, drain).await {
        Ok(cleanup_failure) => {
            if status.is_ok()
                && let Some(error) = cleanup_failure
            {
                status = Err(error);
            }
        }
        Err(_) => {
            tasks.abort_all();
            while let Some(joined) = tasks.join_next().await {
                let _ = required_task_failure(joined);
            }
            if status.is_ok() {
                status = Err(ServerError::Runtime);
            }
        }
    }
    status
}

fn required_task_failure(
    joined: Result<Result<(), ServerError>, tokio::task::JoinError>,
) -> Option<ServerError> {
    match joined {
        Ok(Ok(())) => None,
        Ok(Err(error)) => Some(error),
        Err(_) => Some(ServerError::Runtime),
    }
}

/// Continuously probes the migrated primary database until cancellation.
///
/// # Errors
/// This supervised task returns only if its timer machinery is cancelled normally.
pub async fn run_database_probe(
    pool: sqlx::PgPool,
    health: Arc<HealthState>,
    shutdown: CancellationToken,
    interval: Duration,
    probe_timeout: Duration,
) -> Result<(), ServerError> {
    run_readiness_probe(health, shutdown, interval, probe_timeout, move || {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar!(r#"SELECT 1::int4 AS "one!""#)
                .fetch_one(&pool)
                .await
                .is_ok()
        }
    })
    .await
}

/// Runs a cancellable readiness probe and reflects both failure and recovery.
///
/// # Errors
/// Returns only if the supervised timer task is cancelled normally.
pub async fn run_readiness_probe<F, Fut>(
    health: Arc<HealthState>,
    shutdown: CancellationToken,
    interval: Duration,
    probe_timeout: Duration,
    mut probe: F,
) -> Result<(), ServerError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let mut ticker = tokio::time::interval(interval);
    loop {
        tokio::select! {
            () = shutdown.cancelled() => return Ok(()),
            _ = ticker.tick() => {
                let ready = matches!(timeout(probe_timeout, probe()).await, Ok(true));
                health.set_database_migrated(ready);
            }
        }
    }
}

fn runtime_limits(config: &AppConfig) -> LoginRuntimeLimits {
    let (global_connections, _) =
        partition_usize(config.security.global_connections, config.game_enabled);
    let (global_accepts_per_window, _) = partition_u32(
        config.security.global_accepts_per_window,
        config.game_enabled,
    );
    let (global_logins_per_window, _) = partition_u32(
        config.security.global_logins_per_window,
        config.game_enabled,
    );
    let (global_packets_per_window, _) = partition_u32(
        config.security.global_packets_per_window,
        config.game_enabled,
    );
    let (global_bytes_per_window, _) =
        partition_u64(config.security.global_bytes_per_window, config.game_enabled);
    LoginRuntimeLimits {
        global_connections,
        connections_per_source: config
            .security
            .connections_per_source
            .min(global_connections),
        source_capacity: config.security.source_capacity,
        global_accepts_per_window,
        accepts_per_window: config.security.accepts_per_window,
        global_logins_per_window,
        logins_per_window: config.security.logins_per_window,
        username_logins_per_window: config.security.username_logins_per_window,
        rate_window: config.security.rate_window,
        global_packets_per_window,
        global_bytes_per_window,
        source_packets_per_window: config.security.source_packets_per_window,
        source_bytes_per_window: config.security.source_bytes_per_window,
        packets_per_window: config.security.packets_per_window,
        bytes_per_window: config.security.bytes_per_window,
        malformed_strike_cap: config.security.malformed_strike_cap,
        max_retries: config.security.max_retries,
        login_timeout: config.security.login_timeout,
        idle_timeout: config.security.idle_timeout,
        shutdown_grace: config.shutdown_grace,
        codec: CodecLimits {
            max_client_frame_bytes: config.max_client_frame_bytes,
            max_server_plaintext_bytes: config.max_plaintext_bytes,
            max_expansion_ratio: config.max_expansion_ratio,
        },
    }
}

fn game_runtime_limits(config: &AppConfig) -> Result<GameRuntimeLimits, ServerError> {
    let (_, global_connections) =
        partition_usize(config.security.global_connections, config.game_enabled);
    let (_, global_accepts_per_window) = partition_u32(
        config.security.global_accepts_per_window,
        config.game_enabled,
    );
    let (_, global_auth_per_window) = partition_u32(
        config.security.global_logins_per_window,
        config.game_enabled,
    );
    let (_, global_packets_per_window) = partition_u32(
        config.security.global_packets_per_window,
        config.game_enabled,
    );
    let (_, global_bytes_per_window) =
        partition_u64(config.security.global_bytes_per_window, config.game_enabled);
    let nonzero = |value| NonZeroUsize::new(value).ok_or(ServerError::Runtime);
    let room = RoomActorLimits::new(
        nonzero(config.game_room_normal_capacity)?,
        nonzero(config.game_room_control_capacity)?,
        config.game_command_timeout,
    );
    let lobby = LobbyLimits::new(
        nonzero(config.game_max_rooms)?,
        nonzero(config.game_lobby_command_capacity)?,
        nonzero(global_connections.saturating_add(1))?,
        nonzero(config.game_lobby_event_capacity)?,
        config.game_command_timeout,
        config.shutdown_grace,
        room,
    );
    Ok(GameRuntimeLimits {
        global_connections,
        connections_per_source: config
            .security
            .connections_per_source
            .min(global_connections),
        source_capacity: config.security.source_capacity,
        global_accepts_per_window,
        accepts_per_window: config.security.accepts_per_window,
        global_auth_per_window,
        auth_per_window: config.security.logins_per_window,
        global_packets_per_window,
        global_bytes_per_window,
        source_packets_per_window: config.security.source_packets_per_window,
        source_bytes_per_window: config.security.source_bytes_per_window,
        packets_per_window: config.security.packets_per_window,
        bytes_per_window: config.security.bytes_per_window,
        room_commands_per_window: config.game_room_commands_per_window,
        chat_messages_per_window: config.game_chat_messages_per_window,
        unknown_opcode_strikes: config.game_unknown_opcode_strikes,
        unknown_capture_capacity: config.game_unknown_capture_capacity,
        outbound_room_event_capacity: config.game_outbound_room_event_capacity,
        lobby,
        rate_window: config.security.rate_window,
        authentication_timeout: config.security.login_timeout,
        idle_timeout: config.security.idle_timeout,
        command_timeout: config.game_command_timeout,
        shutdown_grace: config.shutdown_grace,
        rental_sweep_interval: GameRuntimeLimits::default().rental_sweep_interval,
        codec: CodecLimits {
            max_client_frame_bytes: config.max_client_frame_bytes,
            max_server_plaintext_bytes: config.max_plaintext_bytes,
            max_expansion_ratio: config.max_expansion_ratio,
        },
    })
}

fn partition_usize(total: usize, game_enabled: bool) -> (usize, usize) {
    if game_enabled {
        let game = total / 2;
        (total - game, game)
    } else {
        (total, 0)
    }
}

fn partition_u32(total: u32, game_enabled: bool) -> (u32, u32) {
    if game_enabled {
        let game = total / 2;
        (total - game, game)
    } else {
        (total, 0)
    }
}

fn partition_u64(total: u64, game_enabled: bool) -> (u64, u64) {
    if game_enabled {
        let game = total / 2;
        (total - game, game)
    } else {
        (total, 0)
    }
}

/// Returns checked bounded exponential delays between connection attempts.
///
/// # Errors
/// Rejects zero or more than 32 attempts, zero durations, or an inverted cap.
pub fn retry_schedule(
    attempts: u32,
    initial: Duration,
    maximum: Duration,
) -> Result<Vec<Duration>, ServerError> {
    if attempts == 0 || attempts > 32 || initial.is_zero() || initial > maximum {
        return Err(ServerError::InvalidRetry);
    }
    let capacity = usize::try_from(attempts - 1).map_err(|_| ServerError::InvalidRetry)?;
    let mut delays = Vec::with_capacity(capacity);
    let mut delay = initial;
    for _ in 1..attempts {
        delays.push(delay);
        delay = match delay.checked_mul(2) {
            Some(next) => next.min(maximum),
            None => maximum,
        };
    }
    Ok(delays)
}

async fn connect_and_migrate(config: &AppConfig) -> Result<sqlx::PgPool, ServerError> {
    let schedule = retry_schedule(
        config.database_connect_attempts,
        config.database_retry_initial,
        config.database_retry_max,
    )?;
    for attempt in 0..config.database_connect_attempts {
        let mut storage = PgStorageConfig::new(config.database_url.expose());
        storage.max_connections = config.database_max_connections;
        storage.min_connections = config.database_min_connections;
        storage.acquire_timeout = config.database_acquire_timeout;
        match storage.connect().await {
            Ok(pool) => match migrate(&pool).await {
                Ok(()) => return Ok(pool),
                Err(_) => pool.close().await,
            },
            Err(StorageBootstrapError::InvalidConfig) => return Err(ServerError::Database),
            Err(_) => {}
        }
        if let Some(delay) = schedule.get(attempt as usize) {
            sleep(*delay).await;
        }
    }
    Err(ServerError::Database)
}

async fn account_grant(config: AppConfig, args: AccountGrantArgs) -> Result<(), ServerError> {
    let grant = BalanceGrant {
        pang: args.pang,
        points: args.points,
    };
    if grant.is_empty() {
        return Err(ServerError::AccountInput);
    }
    let account_id = AccountId::new(args.account_id).map_err(|_| ServerError::AccountInput)?;
    let pool = connect_and_migrate(&config).await?;
    let repository = PgRepository::new(pool.clone());
    let balances = repository
        .grant_balance(account_id, grant)
        .await
        .map_err(|_| ServerError::AccountInput)?;
    tracing::info!(
        action = "account_grant",
        account_id = account_id.get(),
        pang_granted = grant.pang,
        points_granted = grant.points,
        outcome = "success",
        "operator audit"
    );
    let mut stdout = std::io::stdout().lock();
    writeln!(
        stdout,
        "balance granted: id={} pang={} points={}",
        account_id.get(),
        balances.pang,
        balances.points
    )
    .map_err(|_| ServerError::Runtime)?;
    pool.close().await;
    Ok(())
}

async fn account_role(config: AppConfig, args: AccountRoleArgs) -> Result<(), ServerError> {
    let account_id = AccountId::new(args.account_id).map_err(|_| ServerError::AccountInput)?;
    let role = AccountRole::parse(&args.role).map_err(|_| ServerError::AccountInput)?;
    let pool = connect_and_migrate(&config).await?;
    let repository = PgRepository::new(pool.clone());
    let outcome = repository
        .set_account_role(account_id, role, std::time::SystemTime::now())
        .await;
    let result = match outcome {
        Ok(()) => {
            tracing::info!(
                action = "account_role",
                account_id = account_id.get(),
                role = role.as_str(),
                outcome = "success",
                "operator audit"
            );
            let mut stdout = std::io::stdout().lock();
            writeln!(
                stdout,
                "role set: id={} role={}",
                account_id.get(),
                role.as_str()
            )
            .map_err(|_| ServerError::Runtime)
        }
        Err(_) => Err(ServerError::AccountInput),
    };
    pool.close().await;
    result
}

async fn account_handover(config: AppConfig, args: AccountHandoverArgs) -> Result<(), ServerError> {
    let account_id = AccountId::new(args.account_id).map_err(|_| ServerError::AccountInput)?;
    let generated = pangya_login::generate_handover(
        account_id,
        pangya_domain::ServiceKind::Game,
        pangya_domain::SourceAddressPrefix::from_ip(std::net::IpAddr::V4(
            std::net::Ipv4Addr::LOCALHOST,
        )),
        std::time::SystemTime::now(),
    )
    .map_err(|_| ServerError::AccountInput)?;
    let pool = connect_and_migrate(&config).await?;
    let repository = PgRepository::new(pool.clone());
    repository
        .issue(generated.record)
        .await
        .map_err(|_| ServerError::AccountInput)?;
    // The bearer itself is deliberately absent from this line, as it is from every other.
    tracing::info!(
        action = "account_handover",
        account_id = account_id.get(),
        outcome = "success",
        "operator audit"
    );
    let mut stdout = std::io::stdout().lock();
    writeln!(stdout, "{}", generated.token.expose_secret()).map_err(|_| ServerError::Runtime)?;
    pool.close().await;
    Ok(())
}

async fn account_create(config: AppConfig, args: AccountCreateArgs) -> Result<(), ServerError> {
    let secret_text = read_secret(&args).await?;
    let secret =
        CanonicalTransportSecret::parse(secret_text.trim()).map_err(|_| ServerError::Secret)?;
    let username = Username::parse(&args.username).map_err(|_| ServerError::AccountInput)?;
    let nickname = Nickname::parse(&args.nickname).map_err(|_| ServerError::AccountInput)?;
    let policy = Arc::new(CredentialPolicy::new().map_err(|_| ServerError::Credential)?);
    let executor = BoundedCredentialExecutor::new(
        policy,
        config.credential_concurrency,
        config.credential_queue_timeout,
        config.credential_operation_timeout,
    )
    .map_err(|_| ServerError::Credential)?;
    let hash = executor
        .hash(secret)
        .await
        .map_err(|_| ServerError::Credential)?;
    let pool = connect_and_migrate(&config).await?;
    let repository = PgRepository::new(pool.clone());
    let created = repository
        .create_operator_account(NewAccount {
            username,
            credential_hash: hash,
            nickname: Some(nickname),
            starter: config.starter,
        })
        .await;
    match created {
        Ok(aggregate) => {
            tracing::info!(
                action = "account_create",
                account_id = aggregate.account.id.get(),
                outcome = "success",
                "operator audit"
            );
            let mut stdout = std::io::stdout().lock();
            writeln!(
                stdout,
                "account created: id={} status=active",
                aggregate.account.id.get()
            )
            .map_err(|_| ServerError::AccountCreate)?;
        }
        Err(error) => {
            let outcome = if error == RepositoryError::DuplicateUsername {
                "duplicate"
            } else {
                "failed"
            };
            repository
                .record_operator_audit("account_create", None, outcome)
                .await
                .map_err(|_| ServerError::Audit)?;
            pool.close().await;
            return Err(ServerError::AccountCreate);
        }
    }
    pool.close().await;
    Ok(())
}

async fn read_secret(args: &AccountCreateArgs) -> Result<Zeroizing<String>, ServerError> {
    if args.secret_stdin {
        let mut bytes = Zeroizing::new(Vec::with_capacity(129));
        tokio::io::stdin()
            .take(129)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| ServerError::Secret)?;
        return validated_secret_text(&bytes);
    }
    if let Some(name) = &args.secret_env {
        return env::var(name)
            .map(Zeroizing::new)
            .map_err(|_| ServerError::Secret);
    }
    if let Some(path) = &args.secret_file {
        return read_bounded_secret_file(path);
    }
    Err(ServerError::Secret)
}

fn read_bounded_secret_file(path: &Path) -> Result<Zeroizing<String>, ServerError> {
    let file = fs::File::open(path).map_err(|_| ServerError::Secret)?;
    let mut bytes = Zeroizing::new(Vec::with_capacity(129));
    file.take(129)
        .read_to_end(&mut bytes)
        .map_err(|_| ServerError::Secret)?;
    validated_secret_text(&bytes)
}

fn validated_secret_text(bytes: &[u8]) -> Result<Zeroizing<String>, ServerError> {
    if bytes.len() > 128 {
        return Err(ServerError::Secret);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| ServerError::Secret)?;
    Ok(Zeroizing::new(text.to_owned()))
}

#[cfg(unix)]
async fn shutdown_signal() -> Result<(), ServerError> {
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|_| ServerError::Signal)?;
    tokio::select! {
        result = tokio::signal::ctrl_c() => result.map_err(|_| ServerError::Signal),
        _ = terminate.recv() => Ok(()),
    }
}

#[cfg(not(unix))]
async fn shutdown_signal() -> Result<(), ServerError> {
    tokio::signal::ctrl_c()
        .await
        .map_err(|_| ServerError::Signal)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use pangya_domain::{
        AbortMatch, AbortMatchOutcome, AccountId, AuthenticatedSession, BeginSoloMatch,
        BeginSoloMatchOutcome, CatalogFingerprint, CommitSoloHole, ConsumeHandover, CourseId,
        HandoverError, HandoverRepository, IncompleteMatchAbortLimit, MarkSoloInGame,
        MarkSoloInGameOutcome, MatchRepositoryError, NewHandover, PlayerRepository, PlayerSnapshot,
        RepositoryError, RepositoryFuture, SoloMatchResult,
    };
    use tokio::{net::TcpStream, sync::Notify};

    use super::*;

    struct RecoveryGate {
        calls: AtomicUsize,
        started: Notify,
        release: Notify,
    }

    impl RecoveryGate {
        fn new() -> Self {
            Self {
                calls: AtomicUsize::new(0),
                started: Notify::new(),
                release: Notify::new(),
            }
        }
    }

    impl HandoverRepository for RecoveryGate {
        fn issue(&self, _handover: NewHandover) -> RepositoryFuture<'_, Result<(), HandoverError>> {
            Box::pin(async { Err(HandoverError::Storage(pangya_domain::StorageFault::Other)) })
        }

        fn consume(
            &self,
            _request: ConsumeHandover,
        ) -> RepositoryFuture<'_, Result<AuthenticatedSession, HandoverError>> {
            Box::pin(async { Err(HandoverError::Storage(pangya_domain::StorageFault::Other)) })
        }
    }

    impl PlayerRepository for RecoveryGate {
        fn load_player_snapshot(
            &self,
            _account_id: AccountId,
        ) -> RepositoryFuture<'_, Result<PlayerSnapshot, RepositoryError>> {
            Box::pin(async { Err(RepositoryError::Storage(pangya_domain::StorageFault::Other)) })
        }
    }

    impl MatchRepository for RecoveryGate {
        fn begin_solo(
            &self,
            _request: BeginSoloMatch,
        ) -> RepositoryFuture<'_, Result<BeginSoloMatchOutcome, MatchRepositoryError>> {
            Box::pin(async {
                Err(MatchRepositoryError::Storage(
                    pangya_domain::StorageFault::Other,
                ))
            })
        }

        fn mark_solo_in_game(
            &self,
            _request: MarkSoloInGame,
        ) -> RepositoryFuture<'_, Result<MarkSoloInGameOutcome, MatchRepositoryError>> {
            Box::pin(async {
                Err(MatchRepositoryError::Storage(
                    pangya_domain::StorageFault::Other,
                ))
            })
        }

        fn abort(
            &self,
            _request: AbortMatch,
        ) -> RepositoryFuture<'_, Result<AbortMatchOutcome, MatchRepositoryError>> {
            Box::pin(async {
                Err(MatchRepositoryError::Storage(
                    pangya_domain::StorageFault::Other,
                ))
            })
        }

        fn commit_solo_hole(
            &self,
            _request: CommitSoloHole,
        ) -> RepositoryFuture<'_, Result<SoloMatchResult, MatchRepositoryError>> {
            Box::pin(async {
                Err(MatchRepositoryError::Storage(
                    pangya_domain::StorageFault::Other,
                ))
            })
        }

        fn abort_incomplete_matches(
            &self,
            _limit: IncompleteMatchAbortLimit,
        ) -> RepositoryFuture<'_, Result<u32, MatchRepositoryError>> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            self.started.notify_one();
            Box::pin(async {
                self.release.notified().await;
                Ok(0)
            })
        }
    }

    impl EconomyRepository for RecoveryGate {
        fn purchase(
            &self,
            _request: pangya_domain::PurchaseRequest,
        ) -> RepositoryFuture<
            '_,
            Result<
                pangya_domain::EconomyCommit<pangya_domain::PurchaseResult>,
                pangya_domain::EconomyError,
            >,
        > {
            Box::pin(async {
                Err(pangya_domain::EconomyError::Storage(
                    pangya_domain::StorageFault::Other,
                ))
            })
        }
        fn equip(
            &self,
            _request: pangya_domain::EquipmentChange,
        ) -> RepositoryFuture<
            '_,
            Result<
                pangya_domain::EconomyCommit<pangya_domain::EquipmentChangeResult>,
                pangya_domain::EconomyError,
            >,
        > {
            Box::pin(async {
                Err(pangya_domain::EconomyError::Storage(
                    pangya_domain::StorageFault::Other,
                ))
            })
        }
        fn consume_one(
            &self,
            _request: pangya_domain::ConsumeItem,
        ) -> RepositoryFuture<
            '_,
            Result<
                pangya_domain::EconomyCommit<pangya_domain::ConsumeItemResult>,
                pangya_domain::EconomyError,
            >,
        > {
            Box::pin(async {
                Err(pangya_domain::EconomyError::Storage(
                    pangya_domain::StorageFault::Other,
                ))
            })
        }
        fn repair(
            &self,
            _request: pangya_domain::RepairItem,
        ) -> RepositoryFuture<
            '_,
            Result<
                pangya_domain::EconomyCommit<pangya_domain::RepairItemResult>,
                pangya_domain::EconomyError,
            >,
        > {
            Box::pin(async {
                Err(pangya_domain::EconomyError::Storage(
                    pangya_domain::StorageFault::Other,
                ))
            })
        }
    }

    #[test]
    fn invalid_solo_course_and_fingerprint_fail_before_listener_bind() {
        let login_reservation = std::net::TcpListener::bind("127.0.0.1:0").expect("reserve login");
        let http_reservation = std::net::TcpListener::bind("127.0.0.1:0").expect("reserve http");
        let game_reservation = std::net::TcpListener::bind("127.0.0.1:0").expect("reserve game");
        let addresses = [
            login_reservation.local_addr().expect("login address"),
            http_reservation.local_addr().expect("http address"),
            game_reservation.local_addr().expect("game address"),
        ];
        drop((login_reservation, http_reservation, game_reservation));

        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../pangya-data/tests/fixtures/synthetic-catalog");
        let catalog = Catalog::load(&root, Path::new("manifest.toml")).expect("catalog");
        let invalid_course = configuration::ValidatedSoloPractice {
            course_par: None,
            course_id: CourseId::new(u32::MAX).expect("course"),
            loading_timeout: Duration::from_secs(5),
            commit_timeout: Duration::from_secs(1),
            max_strokes: 9,
            startup_recovery_limit: IncompleteMatchAbortLimit::new(10).expect("limit"),
            shot_packets_per_window: 80,
        };
        assert!(matches!(
            resolve_solo_runtime_config(&catalog, Some(invalid_course)),
            Err(ServerError::Data)
        ));

        let valid = resolve_solo_runtime_config(
            &catalog,
            Some(configuration::ValidatedSoloPractice {
                course_id: CourseId::new(7).expect("course"),
                ..invalid_course
            }),
        )
        .expect("resolve")
        .expect("solo");
        let drifted = SoloRuntimeConfig {
            catalog_fingerprint: CatalogFingerprint::new([0; 32]),
            ..valid
        };
        assert!(matches!(
            compose_game_service(
                Arc::new(RecoveryGate::new()),
                catalog,
                GameRuntimeConfig {
                    solo_practice: Some(drifted),
                    ..GameRuntimeConfig::default()
                },
                pangya_protocol::MessageServerEntry {
                    name: b"Message".to_vec(),
                    id: 1,
                    max_users: 200,
                    num_users: 0,
                    ip_address: b"127.0.0.1".to_vec(),
                    port: 30303,
                    unknown2: pangya_protocol::UnknownBytes([0; 2]),
                    flags: pangya_protocol::UnknownBytes([0; 2]),
                    unknown3: pangya_protocol::UnknownBytes([0; 14]),
                    char_icon: 0,
                },
                Arc::new(M2Metrics::default()),
                None,
                OperatorTables::default(),
            ),
            Err(ServerError::Runtime)
        ));
        let rebound = addresses.map(|address| {
            std::net::TcpListener::bind(address).expect("startup failure left port bindable")
        });
        drop(rebound);
    }

    #[tokio::test]
    async fn startup_recovery_completes_before_any_listener_binds() {
        let login_reservation = std::net::TcpListener::bind("127.0.0.1:0").expect("reserve login");
        let http_reservation = std::net::TcpListener::bind("127.0.0.1:0").expect("reserve http");
        let game_reservation = std::net::TcpListener::bind("127.0.0.1:0").expect("reserve game");
        let message_reservation =
            std::net::TcpListener::bind("127.0.0.1:0").expect("reserve message");
        let login = login_reservation.local_addr().expect("login address");
        let http = http_reservation.local_addr().expect("http address");
        let game = game_reservation.local_addr().expect("game address");
        let message = message_reservation.local_addr().expect("message address");
        drop((
            login_reservation,
            http_reservation,
            game_reservation,
            message_reservation,
        ));

        let repository = Arc::new(RecoveryGate::new());
        let task_repository = Arc::clone(&repository);
        let startup = tokio::spawn(async move {
            bind_after_startup_recovery(
                task_repository.as_ref(),
                Some(configuration::ValidatedSoloPractice {
                    course_par: None,
                    course_id: CourseId::new(7).expect("course"),
                    loading_timeout: Duration::from_secs(5),
                    commit_timeout: Duration::from_secs(1),
                    max_strokes: 9,
                    startup_recovery_limit: IncompleteMatchAbortLimit::new(10).expect("limit"),
                    shot_packets_per_window: 80,
                }),
                Some(configuration::ValidatedStrokeTwo {
                    course_par: None,
                    course_id: CourseId::new(7).expect("course"),
                    loading_timeout: Duration::from_secs(4),
                    turn_timeout: Duration::from_secs(5),
                    game_timeout: Duration::from_secs(30),
                    commit_timeout: Duration::from_secs(2),
                    max_strokes: 9,
                    startup_recovery_limit: IncompleteMatchAbortLimit::new(20).expect("limit"),
                    shot_packets_per_window: 80,
                }),
                login,
                http,
                message,
                Some(game),
            )
            .await
        });
        tokio::time::timeout(Duration::from_secs(1), repository.started.notified())
            .await
            .expect("recovery started");
        assert_eq!(repository.calls.load(Ordering::Relaxed), 1);
        for address in [login, http, message, game] {
            assert!(TcpStream::connect(address).await.is_err());
        }

        repository.release.notify_one();
        let (login_listener, http_listener, message_listener, game_listener) = startup
            .await
            .expect("startup join")
            .expect("startup listeners");
        assert!(TcpStream::connect(login).await.is_ok());
        assert!(TcpStream::connect(http).await.is_ok());
        assert!(TcpStream::connect(message).await.is_ok());
        assert!(TcpStream::connect(game).await.is_ok());
        drop((
            login_listener,
            http_listener,
            message_listener,
            game_listener,
        ));
    }

    #[test]
    fn enabled_game_partitions_every_process_total_without_inflation() {
        let connections = partition_usize(5, true);
        let accepts = partition_u32(7, true);
        let auth = partition_u32(9, true);
        let packets = partition_u32(11, true);
        let bytes = partition_u64(13, true);
        assert_eq!(connections, (3, 2));
        assert_eq!(accepts.0 + accepts.1, 7);
        assert_eq!(auth.0 + auth.1, 9);
        assert_eq!(packets.0 + packets.1, 11);
        assert_eq!(bytes.0 + bytes.1, 13);
    }

    #[test]
    fn disabled_game_leaves_every_process_total_with_login() {
        assert_eq!(partition_usize(5, false), (5, 0));
        assert_eq!(partition_u32(7, false), (7, 0));
        assert_eq!(partition_u64(9, false), (9, 0));
    }

    #[test]
    fn timed_out_detached_catalog_work_does_not_delay_runtime_drop() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let started = std::time::Instant::now();
        let result = runtime.block_on(run_detached_with_timeout(Duration::from_millis(10), || {
            std::thread::sleep(Duration::from_millis(250));
            true
        }));
        assert!(matches!(result, Err(ServerError::Data)));
        drop(runtime);
        assert!(started.elapsed() < Duration::from_millis(150));
    }

    #[test]
    fn the_admin_api_is_nested_where_the_crate_itself_says_it_lives() {
        // `pangya-observability` deliberately holds no dependency on `pangya-admin`, so the
        // mount path is duplicated. This is the assertion that keeps the two in step; without
        // it, changing one silently 404s every admin route.
        assert_eq!(
            pangya_observability::ADMIN_API_PREFIX,
            pangya_admin::ADMIN_PREFIX
        );
    }

    #[test]
    fn the_session_cookie_path_covers_the_api() {
        // The cookie is issued with `Path=/admin`. If the API mount moved outside that prefix
        // the browser would stop sending the session with it.
        assert!(pangya_observability::ADMIN_API_PREFIX.starts_with("/admin"));
    }
}
