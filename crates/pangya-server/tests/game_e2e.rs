//! Local synthetic M3 LoginService-to-GameService real-PostgreSQL acceptance.

use std::{
    io,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, SystemTime},
};

use pangya_data::Catalog;
use pangya_domain::{
    AccountAggregate, AccountId, AccountRepository as _, AccountStatus, ChatText, CourseId,
    CredentialHash, HandoverRepository as _, IncompleteMatchAbortLimit, ItemTypeId,
    LoginBonusReward, MatchPlan, MatchSeed, MemberSnapshot, NewAccount, Nickname,
    OfflineNoteRequest, PlayerConnectionId, PlayerRepository as _, RoomId, RoomName, RoomPassword,
    RoomSettings, RoomSnapshot, RoomSummary, ServiceKind, SourceAddressPrefix, StarterCharacter,
    StarterGrant, StarterItem, StarterKey, Username, Weather,
};
use pangya_game::{
    BoxTables, EconomyRuntimeConfig, GameClock, GameObserver, GameRuntimeConfig, GameRuntimeLimits,
    GameService, GameTermination, LoginBonusRuntimeConfig, ScratchyTable, SoloRuntimeConfig,
    StrokeRuntimeConfig, UnknownOpcodePolicy, deterministic_conditions,
};
use pangya_login::{
    AdvertisedGameServer, BoundedCredentialExecutor, CredentialPolicy, LoginRuntimeConfig,
    LoginRuntimeLimits, LoginService, generate_handover,
};
use pangya_observability::M2Metrics;
use pangya_protocol::{
    BalanceUpdate, CompatibilityProfile, ConsumeOneRequest, DecodePacket, EconomyCommand,
    EconomyCommandResult, EconomyOutcome, EncodePacket, EquipRequest, EquipmentChanged, FinishHole,
    GameChat, GameChatResponse, HoleResult, InventoryChanged, Lie, LoadingComplete, LoungeAction,
    LoungeActionResponse, LoungeEnterRequest, LoungeEnterResponse, MacroUpdate, MatchAbortReason,
    MatchAborted, MatchPhase, MatchStarted, NoteSend, PacketWriter, PurchaseCommitted,
    PurchaseRequestPacket, RepairCommitted, RepairRequest, RetailEquipment, RetailPangBalance,
    RoomChatEvent, RoomChatRequest, RoomCommand, RoomCommandResult, RoomCommandResultResponse,
    RoomCreateRequest, RoomJoinRequest, RoomKickRequest, RoomLeaveRequest, RoomListRequest,
    RoomListResponse, RoomMembershipEvent, RoomMembershipKind, RoomReadyRequest,
    RoomSettingsRequest, RoomStateRequest, RoomStateResponse, ServiceKind as ProtocolServiceKind,
    ShopPage, ShopPageRequest, ShotAction, ShotActionRelay, ShotResult, ShotResultRelay,
    SoloCommand, SoloCommandOutcome, SoloCommandResult, SoloPhase, StartSolo, StartStrokeTwo,
    StrokeAbortReason, StrokeActionRelay, StrokeBalanceUpdate, StrokeCommand, StrokeCommandOutcome,
    StrokeCommandResult, StrokeCompletion, StrokeGiveUp, StrokeLoadingComplete, StrokeMatchAborted,
    StrokeMatchStarted, StrokePhase, StrokePhaseKind, StrokeResultRelay, StrokeShotAction,
    StrokeShotResult, StrokeStandings, StrokeTurnStarted, UserInfoRequest,
    Weather as ProtocolWeather, Whisper, WhisperRefusalResponse, WhisperResponse,
    decode_packet_payload, encode_packet_payload,
};

use pangya_storage::{MIGRATOR, PgRepository};
use sqlx::PgPool;
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{TcpListener, TcpStream},
    sync::Notify,
};
use tokio_util::sync::CancellationToken;
use tracing_subscriber::fmt::MakeWriter;
use uuid::Uuid;

#[path = "game_e2e/locker.rs"]
mod locker;
#[path = "game_e2e/mail_items.rs"]
mod mail_items;
#[path = "game_e2e/sale_shop.rs"]
mod sale_shop;
#[path = "game_e2e/tourney.rs"]
mod tourney;

const SECRET: &str = "0123456789abcdef0123456789abcdef";
/// Generous packet deadline for ordinary E2E assertions. Timeout-path tests use their own short
/// product deadlines, so a missing expected packet fails deterministically instead of hanging.
/// Frames the retail bootstrap emits before the client is in the lobby.
const RETAIL_BOOTSTRAP_FRAMES: usize = 18;

const E2E_RECEIVE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy)]
struct FixedGameClock(SystemTime);

impl GameClock for FixedGameClock {
    fn now(&self) -> SystemTime {
        self.0
    }
}

struct BlockingStrokeCommitRepository {
    inner: PgRepository,
    commit_started: Notify,
    commit_calls: AtomicUsize,
    abort_calls: AtomicUsize,
    offline_claim_started: Notify,
    offline_claim_release: Notify,
    offline_ack_completed: Notify,
    /// When set, economy purchases stall past any sane command deadline.
    stall_economy: bool,
    /// Number of claims to pause so an E2E client can disconnect before the outbound write.
    stall_offline_claims: AtomicUsize,
}

impl BlockingStrokeCommitRepository {
    fn new(pool: PgPool) -> Self {
        Self {
            inner: PgRepository::new(pool),
            commit_started: Notify::new(),
            commit_calls: AtomicUsize::new(0),
            abort_calls: AtomicUsize::new(0),
            offline_claim_started: Notify::new(),
            offline_claim_release: Notify::new(),
            offline_ack_completed: Notify::new(),
            stall_economy: false,
            stall_offline_claims: AtomicUsize::new(0),
        }
    }

    fn stalling_economy(pool: PgPool) -> Self {
        Self {
            stall_economy: true,
            ..Self::new(pool)
        }
    }

    fn stalling_offline_claim(pool: PgPool) -> Self {
        Self {
            stall_offline_claims: AtomicUsize::new(1),
            ..Self::new(pool)
        }
    }
}

impl pangya_domain::HandoverRepository for BlockingStrokeCommitRepository {
    fn issue(
        &self,
        handover: pangya_domain::NewHandover,
    ) -> pangya_domain::RepositoryFuture<'_, Result<(), pangya_domain::HandoverError>> {
        pangya_domain::HandoverRepository::issue(&self.inner, handover)
    }

    fn consume(
        &self,
        request: pangya_domain::ConsumeHandover,
    ) -> pangya_domain::RepositoryFuture<
        '_,
        Result<pangya_domain::AuthenticatedSession, pangya_domain::HandoverError>,
    > {
        pangya_domain::HandoverRepository::consume(&self.inner, request)
    }
}

impl pangya_domain::PlayerRepository for BlockingStrokeCommitRepository {
    fn load_player_snapshot(
        &self,
        account_id: AccountId,
    ) -> pangya_domain::RepositoryFuture<
        '_,
        Result<pangya_domain::PlayerSnapshot, pangya_domain::RepositoryError>,
    > {
        pangya_domain::PlayerRepository::load_player_snapshot(&self.inner, account_id)
    }

    fn claim_offline_notes(
        &self,
        recipient_id: AccountId,
    ) -> pangya_domain::RepositoryFuture<
        '_,
        Result<Vec<pangya_domain::OfflineNote>, pangya_domain::RepositoryError>,
    > {
        Box::pin(async move {
            let notes =
                pangya_domain::PlayerRepository::claim_offline_notes(&self.inner, recipient_id)
                    .await?;
            // A compare-exchange loop rather than `fetch_update`, which newer toolchains
            // deprecate in favour of `try_update` — not available at the 1.93 MSRV.
            let mut claims = self.stall_offline_claims.load(Ordering::Relaxed);
            let stalled = loop {
                let Some(next) = claims.checked_sub(1) else {
                    break false;
                };
                match self.stall_offline_claims.compare_exchange_weak(
                    claims,
                    next,
                    Ordering::Relaxed,
                    Ordering::Relaxed,
                ) {
                    Ok(_) => break true,
                    Err(current) => claims = current,
                }
            };
            if stalled {
                self.offline_claim_started.notify_one();
                self.offline_claim_release.notified().await;
            }
            Ok(notes)
        })
    }

    fn ack_offline_note(
        &self,
        claim: pangya_domain::OfflineNoteClaim,
    ) -> pangya_domain::RepositoryFuture<'_, Result<bool, pangya_domain::RepositoryError>> {
        Box::pin(async move {
            let acknowledged =
                pangya_domain::PlayerRepository::ack_offline_note(&self.inner, claim).await?;
            if acknowledged {
                self.offline_ack_completed.notify_one();
            }
            Ok(acknowledged)
        })
    }

    fn accept_offline_note(
        &self,
        request: pangya_domain::OfflineNoteRequest,
    ) -> pangya_domain::RepositoryFuture<
        '_,
        Result<pangya_domain::OfflineNoteCommit, pangya_domain::RepositoryError>,
    > {
        pangya_domain::PlayerRepository::accept_offline_note(&self.inner, request)
    }
}

#[derive(Default)]
struct OfflineNoteDeliveryObservation {
    closed: Notify,
}

impl GameObserver for OfflineNoteDeliveryObservation {
    fn closed(&self, _outcome: GameTermination) {
        self.closed.notify_one();
    }
}

impl pangya_domain::MatchRepository for BlockingStrokeCommitRepository {
    fn begin_stroke(
        &self,
        request: pangya_domain::BeginStrokeMatch,
    ) -> pangya_domain::RepositoryFuture<
        '_,
        Result<pangya_domain::BeginStrokeMatchOutcome, pangya_domain::MatchRepositoryError>,
    > {
        pangya_domain::MatchRepository::begin_stroke(&self.inner, request)
    }

    fn mark_stroke_in_game(
        &self,
        request: pangya_domain::MarkStrokeInGame,
    ) -> pangya_domain::RepositoryFuture<
        '_,
        Result<pangya_domain::MarkStrokeInGameOutcome, pangya_domain::MatchRepositoryError>,
    > {
        pangya_domain::MatchRepository::mark_stroke_in_game(&self.inner, request)
    }

    fn abort_stroke(
        &self,
        request: pangya_domain::AbortStrokeMatch,
    ) -> pangya_domain::RepositoryFuture<
        '_,
        Result<pangya_domain::AbortStrokeMatchOutcome, pangya_domain::MatchRepositoryError>,
    > {
        self.abort_calls.fetch_add(1, Ordering::Relaxed);
        pangya_domain::MatchRepository::abort_stroke(&self.inner, request)
    }

    fn commit_stroke_match(
        &self,
        _request: pangya_domain::CommitStrokeMatch,
    ) -> pangya_domain::RepositoryFuture<
        '_,
        Result<pangya_domain::StrokeMatchResult, pangya_domain::MatchRepositoryError>,
    > {
        self.commit_calls.fetch_add(1, Ordering::Relaxed);
        Box::pin(async {
            self.commit_started.notify_one();
            std::future::pending().await
        })
    }

    fn begin_solo(
        &self,
        request: pangya_domain::BeginSoloMatch,
    ) -> pangya_domain::RepositoryFuture<
        '_,
        Result<pangya_domain::BeginSoloMatchOutcome, pangya_domain::MatchRepositoryError>,
    > {
        pangya_domain::MatchRepository::begin_solo(&self.inner, request)
    }

    fn mark_solo_in_game(
        &self,
        request: pangya_domain::MarkSoloInGame,
    ) -> pangya_domain::RepositoryFuture<
        '_,
        Result<pangya_domain::MarkSoloInGameOutcome, pangya_domain::MatchRepositoryError>,
    > {
        pangya_domain::MatchRepository::mark_solo_in_game(&self.inner, request)
    }

    fn abort(
        &self,
        request: pangya_domain::AbortMatch,
    ) -> pangya_domain::RepositoryFuture<
        '_,
        Result<pangya_domain::AbortMatchOutcome, pangya_domain::MatchRepositoryError>,
    > {
        pangya_domain::MatchRepository::abort(&self.inner, request)
    }

    fn commit_solo_hole(
        &self,
        request: pangya_domain::CommitSoloHole,
    ) -> pangya_domain::RepositoryFuture<
        '_,
        Result<pangya_domain::SoloMatchResult, pangya_domain::MatchRepositoryError>,
    > {
        pangya_domain::MatchRepository::commit_solo_hole(&self.inner, request)
    }

    fn abort_incomplete_matches(
        &self,
        limit: IncompleteMatchAbortLimit,
    ) -> pangya_domain::RepositoryFuture<'_, Result<u32, pangya_domain::MatchRepositoryError>> {
        pangya_domain::MatchRepository::abort_incomplete_matches(&self.inner, limit)
    }
}

impl pangya_domain::EconomyRepository for BlockingStrokeCommitRepository {
    fn purchase(
        &self,
        request: pangya_domain::PurchaseRequest,
    ) -> pangya_domain::RepositoryFuture<
        '_,
        Result<
            pangya_domain::EconomyCommit<pangya_domain::PurchaseResult>,
            pangya_domain::EconomyError,
        >,
    > {
        if self.stall_economy {
            return Box::pin(async {
                tokio::time::sleep(Duration::from_secs(30)).await;
                Err(pangya_domain::EconomyError::Storage(
                    pangya_domain::StorageFault::Other,
                ))
            });
        }
        pangya_domain::EconomyRepository::purchase(&self.inner, request)
    }
    fn equip(
        &self,
        request: pangya_domain::EquipmentChange,
    ) -> pangya_domain::RepositoryFuture<
        '_,
        Result<
            pangya_domain::EconomyCommit<pangya_domain::EquipmentChangeResult>,
            pangya_domain::EconomyError,
        >,
    > {
        pangya_domain::EconomyRepository::equip(&self.inner, request)
    }
    fn consume_one(
        &self,
        request: pangya_domain::ConsumeItem,
    ) -> pangya_domain::RepositoryFuture<
        '_,
        Result<
            pangya_domain::EconomyCommit<pangya_domain::ConsumeItemResult>,
            pangya_domain::EconomyError,
        >,
    > {
        pangya_domain::EconomyRepository::consume_one(&self.inner, request)
    }
    fn repair(
        &self,
        request: pangya_domain::RepairItem,
    ) -> pangya_domain::RepositoryFuture<
        '_,
        Result<
            pangya_domain::EconomyCommit<pangya_domain::RepairItemResult>,
            pangya_domain::EconomyError,
        >,
    > {
        pangya_domain::EconomyRepository::repair(&self.inner, request)
    }
}

#[derive(Clone)]
struct CaptureWriter(Arc<Mutex<Vec<u8>>>);
struct CaptureGuard(Arc<Mutex<Vec<u8>>>);
impl io::Write for CaptureGuard {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .map_err(|_| io::Error::other("capture"))?
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl<'a> MakeWriter<'a> for CaptureWriter {
    type Writer = CaptureGuard;
    fn make_writer(&'a self) -> Self::Writer {
        CaptureGuard(Arc::clone(&self.0))
    }
}

/// Installs the process-wide capture once; callers must filter structured records by their own
/// match/account correlation key and must never clear the shared buffer while tests run in
/// parallel.
fn tracing_capture() -> Arc<Mutex<Vec<u8>>> {
    static CAPTURE: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
    Arc::clone(CAPTURE.get_or_init(|| {
        let output = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .with_writer(CaptureWriter(Arc::clone(&output)))
            .finish();
        tracing::subscriber::set_global_default(subscriber).expect("capture subscriber");
        output
    }))
}

fn key(value: &str) -> StarterKey {
    StarterKey::parse(value).expect("key")
}

fn starter(item_count: usize, item_type: u32) -> StarterGrant {
    StarterGrant {
        character: StarterCharacter {
            key: key("starter.character"),
            item_type_id: ItemTypeId::new(0x0400_0000),
        },
        items: (0..item_count)
            .map(|index| StarterItem {
                key: key(&format!("starter.item.{index}")),
                item_type_id: ItemTypeId::new(item_type),
                quantity: u32::try_from(index + 1).expect("quantity"),
            })
            .collect(),
        equipped_club_key: (item_count > 0).then(|| key("starter.item.0")),
        equipped_ball_key: None,
    }
}

async fn create_account(
    pool: &PgPool,
    username: &str,
    item_count: usize,
    item_type: u32,
) -> AccountAggregate {
    PgRepository::new(pool.clone())
        .create_account(NewAccount {
            username: Username::parse(username).expect("username"),
            credential_hash: CredentialHash::new("synthetic-game-only".to_owned()),
            nickname: Some(Nickname::parse(&format!("N{username}")).expect("nickname")),
            starter: starter(item_count, item_type),
        })
        .await
        .expect("account")
}

fn catalog() -> Catalog {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../pangya-data/tests/fixtures/synthetic-catalog");
    Catalog::load(&root, std::path::Path::new("manifest.toml")).expect("catalog")
}

fn economy_catalog() -> Catalog {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../pangya-data/tests/fixtures/synthetic-catalog-v2");
    Catalog::load(&root, std::path::Path::new("manifest.toml")).expect("M7 catalog")
}

fn economy_service(pool: PgPool, metrics: Arc<M2Metrics>) -> Arc<GameService<PgRepository>> {
    economy_service_with(pool, metrics, Some(default_economy()))
}

fn retail_economy_service(pool: PgPool, metrics: Arc<M2Metrics>) -> Arc<GameService<PgRepository>> {
    retail_economy_service_with_catalog(pool, metrics, economy_catalog())
}

fn retail_economy_service_with_catalog(
    pool: PgPool,
    metrics: Arc<M2Metrics>,
    catalog: Catalog,
) -> Arc<GameService<PgRepository>> {
    Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool)),
            catalog,
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            metrics,
        )
        .expect("retail economy service"),
    )
}

fn default_economy() -> EconomyRuntimeConfig {
    EconomyRuntimeConfig {
        command_timeout: Duration::from_secs(2),
        commands_per_window: 50,
        page_size: 50,
        max_purchase_quantity: 99,
    }
}

fn economy_service_with(
    pool: PgPool,
    metrics: Arc<M2Metrics>,
    economy: Option<EconomyRuntimeConfig>,
) -> Arc<GameService<PgRepository>> {
    Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool)),
            economy_catalog(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy,
                login_bonus: None,
                retail_bootstrap: false,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            metrics,
        )
        .expect("economy service"),
    )
}

/// Authenticates a funded account and enters the channel, ready for economy commands.
async fn connect_economy_client(
    pool: &PgPool,
    address: std::net::SocketAddr,
    account_id: pangya_domain::AccountId,
) -> (TcpStream, u8) {
    let token = issue_token(pool, account_id, SystemTime::now(), ServiceKind::Game).await;
    let (mut stream, key) = connect_game(address).await;
    send_packet(
        &mut stream,
        key,
        1,
        2,
        &auth_payload(account_id.get(), &token),
    )
    .await;
    read_bootstrap(&mut stream, key, 1).await;
    send_packet(&mut stream, key, 2, 4, &1_u32.to_le_bytes()).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x004e);
    (stream, key)
}

/// Builds a test-only generated catalog whose local Course record is course 1, hole 1, par 3.
fn m5_catalog() -> Catalog {
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../pangya-data/tests/fixtures/synthetic-catalog");
    let root = std::env::temp_dir().join(format!("pangya-m5-e2e-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&root).expect("unique M5 catalog directory");
    for filename in ["character.bin", "club_set.bin", "ball.bin"] {
        std::fs::copy(fixture.join(filename), root.join(filename)).expect("copy catalog family");
    }
    std::fs::write(
        root.join("Course.bin"),
        [1, 0, 4, 0, 1, 0, 0, 0, 1, 0, 0, 0, 3],
    )
    .expect("generated Course");
    std::fs::write(
        root.join("manifest.toml"),
        r#"manifest_version = 1

[[files]]
filename = "character.bin"
sha256 = "8e634d84dbf7ba1d9c8b8515d6ca1a4e0e87e270df97e28427d58dd53fd5b5c4"
kind = "character"
count = 1
binding = 1
version = 1
record_size = 8

[[files]]
filename = "club_set.bin"
sha256 = "2bc63711f5c8e4abbda812fe5a413b49250830c6b1861fc7c2be39ac2ffb574e"
kind = "club_set"
count = 1
binding = 2
version = 1
record_size = 8

[[files]]
filename = "ball.bin"
sha256 = "7f270c607407c9fecedefa12ae5c69408a41badfd82c989d4cbc67ab4765045e"
kind = "ball"
count = 1
binding = 3
version = 1
record_size = 8

[[files]]
filename = "Course.bin"
sha256 = "e1c73f87e1206253eef0097f67a259eb0721a7351564bd627df5c07c30e12611"
kind = "course"
count = 1
binding = 4
version = 1
record_size = 5
"#,
    )
    .expect("generated catalog manifest");
    let catalog = Catalog::load(&root, std::path::Path::new("manifest.toml")).expect("M5 catalog");
    std::fs::remove_dir_all(&root).expect("remove M5 catalog directory");
    catalog
}

fn solo_service(
    pool: PgPool,
    limits: GameRuntimeLimits,
    metrics: Arc<M2Metrics>,
    loading_timeout: Duration,
    shot_packets_per_window: u32,
) -> Arc<GameService<PgRepository>> {
    let catalog = m5_catalog();
    let course = catalog
        .course_plan(CourseId::new(1).expect("course ID"), 1, 0)
        .expect("one-hole course");
    Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool)),
            catalog.clone(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits,
                solo_practice: Some(SoloRuntimeConfig {
                    course,
                    catalog_fingerprint: catalog.fingerprint(),
                    loading_timeout,
                    commit_timeout: Duration::from_secs(1),
                    max_strokes: 10,
                    startup_recovery_limit: IncompleteMatchAbortLimit::new(100)
                        .expect("recovery limit"),
                    shot_packets_per_window,
                }),
                stroke_two: None,
                economy: None,
                login_bonus: None,
                retail_bootstrap: false,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            metrics,
        )
        .expect("solo game"),
    )
}

fn stroke_service(
    pool: PgPool,
    limits: GameRuntimeLimits,
    metrics: Arc<M2Metrics>,
) -> Arc<GameService<PgRepository>> {
    stroke_service_with_deadlines(
        pool,
        limits,
        metrics,
        Duration::from_secs(30),
        Duration::from_secs(30),
        Duration::from_secs(120),
    )
}

fn stroke_service_with_deadlines(
    pool: PgPool,
    limits: GameRuntimeLimits,
    metrics: Arc<M2Metrics>,
    loading_timeout: Duration,
    turn_timeout: Duration,
    game_timeout: Duration,
) -> Arc<GameService<PgRepository>> {
    let catalog = m5_catalog();
    let course = catalog
        .course_plan(CourseId::new(1).expect("course ID"), 1, 0)
        .expect("one-hole course");
    Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool)),
            catalog.clone(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits,
                solo_practice: None,
                stroke_two: Some(StrokeRuntimeConfig {
                    course,
                    catalog_fingerprint: catalog.fingerprint(),
                    loading_timeout,
                    turn_timeout,
                    game_timeout,
                    commit_timeout: Duration::from_secs(2),
                    max_strokes: 10,
                    startup_recovery_limit: IncompleteMatchAbortLimit::new(100)
                        .expect("recovery limit"),
                    shot_packets_per_window: 120,
                }),
                economy: None,
                login_bonus: None,
                retail_bootstrap: false,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            metrics,
        )
        .expect("stroke game"),
    )
}

fn game_service_with_policy(
    pool: PgPool,
    limits: GameRuntimeLimits,
    metrics: Arc<M2Metrics>,
    unknown_opcode_policy: UnknownOpcodePolicy,
) -> Arc<GameService<PgRepository>> {
    Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool)),
            catalog(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy,
                limits,
                solo_practice: None,
                stroke_two: None,
                economy: None,
                login_bonus: None,
                retail_bootstrap: false,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            metrics,
        )
        .expect("game"),
    )
}

fn game_service(
    pool: PgPool,
    limits: GameRuntimeLimits,
    metrics: Arc<M2Metrics>,
) -> Arc<GameService<PgRepository>> {
    game_service_with_policy(pool, limits, metrics, UnknownOpcodePolicy::Disconnect)
}

async fn start_service<R>(
    service: Arc<GameService<R>>,
) -> (
    std::net::SocketAddr,
    CancellationToken,
    tokio::task::JoinHandle<Result<(), pangya_game::GameRuntimeError>>,
)
where
    R: pangya_domain::HandoverRepository
        + pangya_domain::PlayerRepository
        + pangya_domain::MatchRepository
        + pangya_domain::EconomyRepository
        + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    let shutdown = CancellationToken::new();
    let child = shutdown.clone();
    let task = tokio::spawn(async move { service.serve(listener, child).await });
    (address, shutdown, task)
}

async fn start_game(
    pool: PgPool,
    limits: GameRuntimeLimits,
) -> (
    std::net::SocketAddr,
    CancellationToken,
    tokio::task::JoinHandle<Result<(), pangya_game::GameRuntimeError>>,
    Arc<M2Metrics>,
) {
    let metrics = Arc::new(M2Metrics::default());
    let service = game_service(pool, limits, metrics.clone());
    let (address, shutdown, task) = start_service(service).await;
    (address, shutdown, task, metrics)
}

async fn connect_game(address: std::net::SocketAddr) -> (TcpStream, u8) {
    let mut stream = TcpStream::connect(address).await.expect("connect");
    let mut hello = [0_u8; 4];
    tokio::time::timeout(E2E_RECEIVE_TIMEOUT, stream.read_exact(&mut hello))
        .await
        .expect("bounded game hello")
        .expect("hello");
    assert!(hello[3] <= 0x0f);
    (stream, hello[3])
}

async fn connect_synthetic_channel(
    pool: &PgPool,
    address: std::net::SocketAddr,
    account_id: AccountId,
    salt: u8,
) -> (TcpStream, u8) {
    let token = issue_token(pool, account_id, SystemTime::now(), ServiceKind::Game).await;
    let (mut stream, key) = connect_game(address).await;
    send_packet(
        &mut stream,
        key,
        salt,
        2,
        &auth_payload(account_id.get(), &token),
    )
    .await;
    read_bootstrap(&mut stream, key, 1).await;
    send_packet(
        &mut stream,
        key,
        salt.wrapping_add(1),
        4,
        &1_u32.to_le_bytes(),
    )
    .await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x004e);
    (stream, key)
}

/// Reads the nine-byte retail GameService hello, pinning its constants over real TCP.
///
/// A real client that receives the shorter synthetic hello reads the following frame at the
/// wrong offset and disconnects, so the length difference is a compatibility surface and is
/// asserted here rather than only in a unit test.
async fn connect_game_retail(address: std::net::SocketAddr) -> (TcpStream, u8) {
    let mut stream = TcpStream::connect(address).await.expect("connect");
    let mut hello = [0_u8; 9];
    tokio::time::timeout(E2E_RECEIVE_TIMEOUT, stream.read_exact(&mut hello))
        .await
        .expect("bounded retail game hello")
        .expect("hello");
    assert_eq!(
        &hello[..8],
        &[0x00, 0x06, 0x00, 0x00, 0x3f, 0x00, 0x01, 0x01]
    );
    assert!(hello[8] <= 0x0f);
    (stream, hello[8])
}

async fn connect_retail_social_client(
    pool: &PgPool,
    address: std::net::SocketAddr,
    account_id: AccountId,
    username: &str,
) -> (TcpStream, u8, u32) {
    let token = issue_token(pool, account_id, SystemTime::now(), ServiceKind::Game).await;
    let (mut stream, key) = connect_game_retail(address).await;
    send_typed(
        &mut stream,
        key,
        1,
        &pangya_protocol::RetailGameAuth {
            username: username.as_bytes().to_vec(),
            user_id: u32::try_from(account_id.get()).expect("user id"),
            login_key: zeroize::Zeroizing::new(token.into_bytes()),
            client_version: pangya_protocol::US852_SERVER_VERSION.to_vec(),
            session_key: zeroize::Zeroizing::new(Vec::new()),
        },
    )
    .await;
    let mut connection_id = 0_u32;
    for index in 0..RETAIL_BOOTSTRAP_FRAMES {
        let (_, body) = receive_packet(&mut stream, key).await;
        if index == 3 {
            let at = 1 + 2 + 6 + 2 + 9 + 2 + 22 + 22 + 17 + 24;
            connection_id = u32::from_le_bytes(body[at..at + 4].try_into().expect("connection id"));
        }
    }
    assert_ne!(
        connection_id, 0,
        "social connection id is advertised by bootstrap"
    );
    send_packet(&mut stream, key, 2, 4, &[1]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x004e);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x01f6);
    (stream, key, connection_id)
}

async fn connect_login(address: std::net::SocketAddr) -> (TcpStream, u8) {
    let mut stream = TcpStream::connect(address).await.expect("connect");
    let mut hello = [0_u8; 14];
    tokio::time::timeout(E2E_RECEIVE_TIMEOUT, stream.read_exact(&mut hello))
        .await
        .expect("bounded login hello")
        .expect("hello");
    (stream, hello[6])
}

async fn send_packet(stream: &mut TcpStream, key: u8, salt: u8, opcode: u16, payload: &[u8]) {
    let mut plain = Vec::with_capacity(payload.len() + 2);
    plain.extend_from_slice(&opcode.to_le_bytes());
    plain.extend_from_slice(payload);
    let encrypted = pangya_crypto::client_encrypt(&plain, key, salt).expect("encrypt");
    stream.write_all(&encrypted).await.expect("send");
}

async fn receive_packet(stream: &mut TcpStream, key: u8) -> (u16, Vec<u8>) {
    tokio::time::timeout(E2E_RECEIVE_TIMEOUT, async {
        let mut header = [0_u8; 3];
        stream.read_exact(&mut header).await.expect("header");
        let total = usize::from(u16::from_le_bytes([header[1], header[2]])) + 3;
        let mut frame = vec![0_u8; total];
        frame[..3].copy_from_slice(&header);
        stream.read_exact(&mut frame[3..]).await.expect("frame");
        let plain =
            pangya_crypto::server_decrypt(&frame, key, 8 * 1024 * 1024, 128).expect("decrypt");
        (
            u16::from_le_bytes([plain[0], plain[1]]),
            plain[2..].to_vec(),
        )
    })
    .await
    .expect("bounded packet receive")
}

/// Drains whatever a stream has to say within a short window, without asserting an order.
/// Membership changes fan out to everyone in a room, so exact frame sequences are brittle in a
/// multi-client test; the assertions that matter here are about persisted state.
/// Reads whatever the server has already sent, as (opcode, body) pairs.
async fn drain_frames(stream: &mut TcpStream, key: u8, budget: Duration) -> Vec<(u16, Vec<u8>)> {
    drain_frames_with_grace(stream, key, budget.min(Duration::from_millis(400))).await
}

/// Uses a caller-selected grace period for terminal frames whose persistence commit may lag the
/// final client packet. Ordinary drains stay short so the full-card test remains bounded.
async fn drain_frames_with_grace(
    stream: &mut TcpStream,
    key: u8,
    budget: Duration,
) -> Vec<(u16, Vec<u8>)> {
    let mut seen = Vec::new();
    let deadline = tokio::time::Instant::now() + budget;
    while tokio::time::Instant::now() < deadline {
        let remaining = deadline - tokio::time::Instant::now();
        match tokio::time::timeout(remaining.min(Duration::from_millis(400)), async {
            let mut header = [0_u8; 3];
            stream.read_exact(&mut header).await.ok()?;
            let total = usize::from(u16::from_le_bytes([header[1], header[2]])) + 3;
            let mut frame = vec![0_u8; total];
            frame[..3].copy_from_slice(&header);
            stream.read_exact(&mut frame[3..]).await.ok()?;
            let plain = pangya_crypto::server_decrypt(&frame, key, 8 * 1024 * 1024, 128).ok()?;
            Some((
                u16::from_le_bytes([plain[0], plain[1]]),
                plain.get(2..).unwrap_or_default().to_vec(),
            ))
        })
        .await
        {
            Ok(Some(frame)) => seen.push(frame),
            Ok(None) => break,
            // A 400 ms polling slice is not the grace deadline. Keep polling after a quiet
            // slice so a delayed terminal settlement can still deliver 0x0065/0x0066.
            Err(_) => continue,
        }
    }
    seen
}

/// Collects frames until `terminal` arrives (inclusive) or `budget` elapses, then keeps a short
/// tail so frames the server emits right after the terminal one are still captured.
async fn drain_frames_until(
    stream: &mut TcpStream,
    key: u8,
    terminal: u16,
    budget: Duration,
) -> Vec<(u16, Vec<u8>)> {
    let mut seen = Vec::new();
    let deadline = tokio::time::Instant::now() + budget;
    while tokio::time::Instant::now() < deadline {
        let slice = drain_frames_with_grace(stream, key, Duration::from_millis(400)).await;
        let done = slice.iter().any(|(opcode, _)| *opcode == terminal);
        seen.extend(slice);
        if done {
            seen.extend(drain_frames_with_grace(stream, key, Duration::from_millis(400)).await);
            break;
        }
    }
    seen
}

/// Reads one frame, or `None` once the stream closes or a frame does not decrypt.
async fn receive_frame(stream: &mut TcpStream, key: u8) -> Option<(u16, Vec<u8>)> {
    let mut header = [0_u8; 3];
    stream.read_exact(&mut header).await.ok()?;
    let total = usize::from(u16::from_le_bytes([header[1], header[2]])) + 3;
    let mut frame = vec![0_u8; total];
    frame[..3].copy_from_slice(&header);
    stream.read_exact(&mut frame[3..]).await.ok()?;
    let plain = pangya_crypto::server_decrypt(&frame, key, 8 * 1024 * 1024, 128).ok()?;
    Some((
        u16::from_le_bytes([plain[0], plain[1]]),
        plain.get(2..).unwrap_or_default().to_vec(),
    ))
}

/// Collects frames until `done` holds for everything seen so far, or `budget` elapses. Unlike
/// [`drain_frames_until`] it keeps no tail, so the next frame stays for the caller.
async fn drain_frames_until_seen(
    stream: &mut TcpStream,
    key: u8,
    budget: Duration,
    done: impl Fn(&[(u16, Vec<u8>)]) -> bool,
) -> Vec<(u16, Vec<u8>)> {
    let mut seen = Vec::new();
    let deadline = tokio::time::Instant::now() + budget;
    while !done(&seen) && tokio::time::Instant::now() < deadline {
        let remaining = deadline - tokio::time::Instant::now();
        match tokio::time::timeout(remaining, receive_frame(stream, key)).await {
            Ok(Some(frame)) => seen.push(frame),
            Ok(None) | Err(_) => break,
        }
    }
    seen
}

async fn drain_available(stream: &mut TcpStream, key: u8, budget: Duration) -> Vec<u16> {
    drain_frames(stream, key, budget)
        .await
        .into_iter()
        .map(|(opcode, _)| opcode)
        .collect()
}

/// Waits, up to the e2e receive timeout, until `done` holds for the frames seen so far, then
/// drains a short tail so a frame that follows (a duplicate, an unexpected extra) still reaches
/// the assertion. Use it instead of a fixed `drain_frames` window whenever the assertion needs a
/// frame to be present: `drain_frames` caps every window at 400 ms, which a loaded machine can
/// outlast (#150, #175).
async fn receive_frames_until(
    stream: &mut TcpStream,
    key: u8,
    done: impl Fn(&[(u16, Vec<u8>)]) -> bool,
) -> Vec<(u16, Vec<u8>)> {
    let mut frames = drain_frames_until_seen(stream, key, E2E_RECEIVE_TIMEOUT, done).await;
    frames.extend(drain_frames(stream, key, Duration::from_millis(400)).await);
    frames
}

/// [`receive_frames_until`] the first `count` frames have arrived.
async fn receive_frames(stream: &mut TcpStream, key: u8, count: usize) -> Vec<(u16, Vec<u8>)> {
    receive_frames_until(stream, key, |seen| seen.len() >= count).await
}

/// [`receive_frames_until`] a frame with each of `wanted` has arrived.
async fn receive_frames_with(
    stream: &mut TcpStream,
    key: u8,
    wanted: &[u16],
) -> Vec<(u16, Vec<u8>)> {
    receive_frames_until(stream, key, |seen| {
        wanted
            .iter()
            .all(|want| seen.iter().any(|(opcode, _)| opcode == want))
    })
    .await
}

/// The opcodes of [`receive_frames`].
async fn receive_opcodes(stream: &mut TcpStream, key: u8, count: usize) -> Vec<u16> {
    opcodes_of(&receive_frames(stream, key, count).await)
}

/// The opcodes of [`receive_frames_with`].
async fn receive_opcodes_with(stream: &mut TcpStream, key: u8, wanted: &[u16]) -> Vec<u16> {
    opcodes_of(&receive_frames_with(stream, key, wanted).await)
}

fn opcodes_of(frames: &[(u16, Vec<u8>)]) -> Vec<u16> {
    frames.iter().map(|(opcode, _)| *opcode).collect()
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn encrypted_tcp_gm_kick_and_disconnect_use_persisted_capability_and_room_side_effects(
    pool: PgPool,
) {
    let gm = create_account(&pool, "GmWire", 1, 0x1000_0000).await;
    let host = create_account(&pool, "GmHost", 1, 0x1000_0000).await;
    let target = create_account(&pool, "GmTarget", 1, 0x1000_0000).await;
    let non_gm = create_account(&pool, "GmReject", 1, 0x1000_0000).await;
    sqlx::query("UPDATE accounts SET game_master = TRUE WHERE id = $1")
        .bind(gm.account.id.get())
        .execute(&pool)
        .await
        .expect("persist GM capability");

    let (address, shutdown, task, _) = start_game(pool.clone(), GameRuntimeLimits::default()).await;
    // The persisted flag is read during authentication; a client-claimed identity packet is not
    // involved. Authenticate the GM first so the target's live OID is the authoritative 3.
    let (mut gm_stream, gm_key) = connect_synthetic_channel(&pool, address, gm.account.id, 1).await;
    let (mut host_stream, host_key) =
        connect_synthetic_channel(&pool, address, host.account.id, 3).await;
    let (mut target_stream, target_key) =
        connect_synthetic_channel(&pool, address, target.account.id, 5).await;
    let (mut rejected_stream, rejected_key) =
        connect_synthetic_channel(&pool, address, non_gm.account.id, 7).await;

    // A non-GM cannot turn a client packet into capability and is terminated without mutation.
    send_packet(
        &mut rejected_stream,
        rejected_key,
        8,
        0x008f,
        &[10, 0, 3, 0, 0, 0, 1],
    )
    .await;
    assert_closed(&mut rejected_stream).await;

    send_typed(
        &mut host_stream,
        host_key,
        9,
        &RoomCreateRequest {
            name: RoomName::parse("GM kick room").expect("room name"),
            password: None,
            settings: RoomSettings::new(3).expect("room settings"),
        },
    )
    .await;
    receive_result(
        &mut host_stream,
        host_key,
        RoomCommand::Create,
        RoomCommandResult::Success,
    )
    .await;
    let created = receive_typed::<RoomStateResponse>(&mut host_stream, host_key).await;
    let room_id = created.room.summary().id();
    assert_eq!(created.room.members().len(), 1);

    send_typed(
        &mut target_stream,
        target_key,
        10,
        &RoomJoinRequest {
            room_id,
            password: None,
        },
    )
    .await;
    receive_result(
        &mut target_stream,
        target_key,
        RoomCommand::Join,
        RoomCommandResult::Success,
    )
    .await;
    let joined = receive_typed::<RoomStateResponse>(&mut target_stream, target_key).await;
    assert_eq!(joined.room.members().len(), 2);
    let target_oid = 3_u32;

    // GM subcommand 10 must use the room actor's kick event rather than silently disconnecting.
    send_packet(
        &mut gm_stream,
        gm_key,
        11,
        0x008f,
        &[10, 0, target_oid as u8, 0, 0, 0, 1],
    )
    .await;
    let kicked_frames =
        drain_frames_with_grace(&mut target_stream, target_key, Duration::from_secs(2)).await;
    let kicked = kicked_frames
        .iter()
        .find_map(|(opcode, body)| {
            (*opcode == <RoomMembershipEvent as DecodePacket>::OPCODE).then(|| {
                decode_packet_payload::<RoomMembershipEvent>(
                    body,
                    &CompatibilityProfile::US_852,
                    ProtocolServiceKind::Game,
                )
                .expect("Kicked event")
            })
        })
        .expect("target receives a Kicked membership frame");
    assert_eq!(kicked.room_id, room_id);
    assert_eq!(kicked.kind, RoomMembershipKind::Kicked);
    assert_eq!(
        kicked.member.connection_id(),
        PlayerConnectionId::new(2).expect("host OID")
    );

    // The target is in channel state, not a stale room state, after the Kicked event.
    send_typed(&mut target_stream, target_key, 12, &RoomListRequest).await;
    let listed = receive_typed::<RoomListResponse>(&mut target_stream, target_key).await;
    assert_eq!(listed.rooms.len(), 1);
    assert_eq!(listed.rooms[0].id(), room_id);

    // GM subcommand 11 is deliberately different: it cancels the owning socket task.
    send_packet(
        &mut gm_stream,
        gm_key,
        13,
        0x008f,
        &[11, 0, target_oid as u8, 0, 0, 0],
    )
    .await;
    assert_closed(&mut target_stream).await;

    drop(host_stream);
    drop(gm_stream);
    shutdown.cancel();
    task.await.expect("GM game task").expect("GM game serve");
}

#[tokio::test]
async fn terminal_grace_keeps_polling_for_delayed_finish_frames() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    let key = 3;
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        // Deliberately exceed the helper's 400 ms polling slice while remaining inside its
        // two-second overall grace period.
        tokio::time::sleep(Duration::from_millis(500)).await;
        for opcode in [0x0065_u16, 0x0066] {
            let plain = opcode.to_le_bytes();
            let frame =
                pangya_crypto::server_encrypt(&plain, key, 1, 8 * 1024 * 1024).expect("encrypt");
            stream.write_all(&frame).await.expect("write");
        }
    });
    let mut client = TcpStream::connect(address).await.expect("connect");

    let frames = drain_frames_with_grace(&mut client, key, Duration::from_secs(2)).await;
    server.await.expect("server task");
    assert_eq!(
        frames.iter().map(|(opcode, _)| *opcode).collect::<Vec<_>>(),
        vec![0x0065, 0x0066],
        "terminal frames arriving after the first polling slice are retained"
    );
}

fn wire<T: EncodePacket>(packet: &T, profile: &CompatibilityProfile) -> Result<Vec<u8>, String> {
    encode_packet_payload(packet, profile)
        .map(|bytes| bytes.to_vec())
        .map_err(|error| error.to_string())
}

/// A hole transition is a new introduction, not a continuation of the previous turn. Keep this
/// assertion on the ordered wire trace so a stale 0x0063 cannot be hidden by a set-membership
/// check.
fn assert_retail_hole_intro_order(frames: &[(u16, Vec<u8>)], label: &str) {
    let intro_positions: Vec<_> = frames
        .iter()
        .enumerate()
        .filter_map(|(index, (opcode, _))| (*opcode == 0x0053).then_some(index))
        .collect();
    assert_eq!(
        intro_positions.len(),
        1,
        "{label} has one hole introduction"
    );
    if let Some(finish) = frames.iter().position(|(opcode, _)| *opcode == 0x0065) {
        assert!(
            finish < intro_positions[0],
            "{label} finishes before introduction: {frames:04x?}"
        );
        assert!(
            !frames[finish + 1..intro_positions[0]]
                .iter()
                .any(|(opcode, _)| *opcode == 0x0063),
            "{label} has no stale handover after finish: {frames:04x?}"
        );
    } else if let Some(turn) = frames.iter().position(|(opcode, _)| *opcode == 0x0063) {
        assert!(
            intro_positions[0] < turn,
            "{label} introduces before handover: {frames:04x?}"
        );
    }
}

async fn send_typed<T: EncodePacket>(stream: &mut TcpStream, key: u8, salt: u8, packet: &T) {
    let payload = encode_packet_payload(packet, &CompatibilityProfile::US_852).expect("encode");
    send_packet(stream, key, salt, T::OPCODE, &payload).await;
}

/// Sends the reference-derived 0x0033 body over the real encrypted TCP codec.
async fn send_exception_report(stream: &mut TcpStream, key: u8, salt: u8, body: &[u8]) {
    send_packet(stream, key, salt, 0x0033, body).await;
}

/// A client exception report never has a server response. A timeout proves no encrypted frame
/// leaked while still distinguishing an EOF (which would mean the report disconnected us).
async fn assert_no_response(stream: &mut TcpStream) {
    let mut byte = [0_u8; 1];
    match tokio::time::timeout(Duration::from_millis(150), stream.read(&mut byte)).await {
        Err(_) => {}
        Ok(Ok(0)) => panic!("exception report disconnected the client"),
        Ok(Ok(bytes)) => panic!("exception report leaked {bytes} response bytes"),
        Ok(Err(error)) => panic!("exception report read failed: {error}"),
    }
}

/// Exercises every report shape that the retail references permit us to classify: a valid report,
/// truncation, a bounded-message overflow, and a valid PString with an undefined trailing byte.
/// All are fire-and-forget regardless of whether decoding succeeds.
async fn exercise_exception_reports(stream: &mut TcpStream, key: u8, salt: u8) -> u8 {
    let valid = [0, 4, 0, b's', b'a', b'f', b'e'];
    send_exception_report(stream, key, salt, &valid).await;
    assert_no_response(stream).await;
    send_exception_report(stream, key, salt.wrapping_add(1), &[0, 1, 0]).await;
    assert_no_response(stream).await;
    let mut oversize = vec![0, 1, 2];
    oversize.extend(std::iter::repeat_n(b'x', 513));
    send_exception_report(stream, key, salt.wrapping_add(2), &oversize).await;
    assert_no_response(stream).await;
    send_exception_report(
        stream,
        key,
        salt.wrapping_add(3),
        &[0, 4, 0, b's', b'a', b'f', b'e', 0xff],
    )
    .await;
    assert_no_response(stream).await;
    salt.wrapping_add(4)
}

async fn flood_ready(mut stream: TcpStream, key: u8, count: usize) {
    let mut plain = Vec::with_capacity(3);
    plain.extend_from_slice(&pangya_protocol::SYNTHETIC_M4_C2S_READY.to_le_bytes());
    plain.push(1);
    let encrypted = pangya_crypto::client_encrypt(&plain, key, 77).expect("encrypt flood");
    let (mut reader, mut writer) = stream.split();
    let writes = async {
        for _ in 0..count {
            if writer.write_all(&encrypted).await.is_err() {
                break;
            }
        }
    };
    tokio::pin!(writes);
    let mut discarded = [0_u8; 16 * 1024];
    loop {
        tokio::select! {
            () = &mut writes => break,
            read = reader.read(&mut discarded) => {
                if !matches!(read, Ok(bytes) if bytes > 0) {
                    break;
                }
            }
        }
    }
}

async fn receive_typed<T: DecodePacket>(stream: &mut TcpStream, key: u8) -> T {
    let (opcode, body) = receive_packet(stream, key).await;
    assert_eq!(opcode, T::OPCODE);
    decode_packet_payload::<T>(
        &body,
        &CompatibilityProfile::US_852,
        ProtocolServiceKind::Game,
    )
    .expect("typed response")
}

async fn receive_result(
    stream: &mut TcpStream,
    key: u8,
    command: RoomCommand,
    result: RoomCommandResult,
) {
    assert_eq!(
        receive_typed::<RoomCommandResultResponse>(stream, key).await,
        RoomCommandResultResponse { command, result }
    );
}

async fn maybe_receive_opcode(stream: &mut TcpStream, key: u8) -> Option<u16> {
    tokio::time::timeout(Duration::from_secs(1), async {
        let mut header = [0_u8; 3];
        stream.read_exact(&mut header).await.ok()?;
        let total = usize::from(u16::from_le_bytes([header[1], header[2]])) + 3;
        let mut frame = vec![0_u8; total];
        frame[..3].copy_from_slice(&header);
        stream.read_exact(&mut frame[3..]).await.ok()?;
        let plain = pangya_crypto::server_decrypt(&frame, key, 8 * 1024 * 1024, 128).ok()?;
        Some(u16::from_le_bytes([plain[0], plain[1]]))
    })
    .await
    .ok()
    .flatten()
}

async fn assert_no_synthetic_projection_refresh(stream: &mut TcpStream, key: u8) {
    assert_eq!(
        maybe_receive_opcode(stream, key).await,
        None,
        "synthetic M5/M6 settlement must not emit a retail projection refresh frame",
    );
}

async fn assert_closed(stream: &mut TcpStream) {
    assert_closed_within(stream, Duration::from_secs(1)).await;
}

async fn assert_closed_within(stream: &mut TcpStream, bound: Duration) {
    let mut eof = [0_u8; 1];
    let read = tokio::time::timeout(bound, stream.read(&mut eof))
        .await
        .expect("bounded close");
    assert!(
        matches!(read, Ok(0))
            || matches!(
                read,
                Err(ref error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::ConnectionReset | io::ErrorKind::BrokenPipe
                    )
            ),
        "connection remained readable: {read:?}"
    );
}

async fn assert_closed_after_draining(stream: &mut TcpStream) {
    tokio::time::timeout(Duration::from_secs(1), async {
        let mut buffered = [0_u8; 1024];
        loop {
            match stream.read(&mut buffered).await {
                Ok(0) => break,
                Ok(_) => {}
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::ConnectionReset | io::ErrorKind::BrokenPipe
                    ) =>
                {
                    break;
                }
                Err(error) => panic!("unexpected close error: {error}"),
            }
        }
    })
    .await
    .expect("bounded close after buffered events");
}

fn metric_sample(rendered: &str, key: &str) -> Option<f64> {
    rendered.lines().find_map(|line| {
        let (candidate, value) = line.rsplit_once(' ')?;
        (candidate == key)
            .then(|| value.parse::<f64>().ok())
            .flatten()
    })
}

fn parse_expected_metric(expected: &str) -> (String, f64) {
    let (key, value) = expected
        .rsplit_once(' ')
        .unwrap_or_else(|| panic!("metric sample lacks a value: {expected}"));
    let key = if key.starts_with("class=\"") {
        format!("pangya_game_rate_limit_total{{{key}")
    } else if key.starts_with("service=\"game\",reason=") {
        format!("pangya_connections_closed_total{{{key}")
    } else {
        key.to_owned()
    };
    let value = value
        .parse::<f64>()
        .unwrap_or_else(|_| panic!("metric sample has a nonnumeric value: {expected}"));
    (key, value)
}

async fn assert_metric(metrics: &M2Metrics, expected: &str) {
    let (key, value) = parse_expected_metric(expected);
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if metric_sample(&metrics.render(), &key) == Some(value) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("missing exact metric {expected}: {}", metrics.render()));
}

async fn assert_counter_at_least(metrics: &M2Metrics, key: &str, minimum: u64) {
    let key = key.trim_end();
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if metric_sample(&metrics.render(), key).is_some_and(|value| value >= minimum as f64) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("counter below {minimum} for {key}: {}", metrics.render()));
}

fn auth_payload(account_id: i64, token: &str) -> Vec<u8> {
    let mut writer = PacketWriter::new();
    writer.u64_le(u64::try_from(account_id).expect("account"));
    writer.pstring(token.as_bytes(), 128).expect("token");
    writer.into_inner()
}

fn login_payload(username: &str) -> Vec<u8> {
    let mut writer = PacketWriter::new();
    writer.pstring(username.as_bytes(), 64).expect("username");
    writer.pstring(SECRET.as_bytes(), 128).expect("secret");
    writer.bytes(&[0; 17]);
    writer.into_inner()
}

async fn issue_token(
    pool: &PgPool,
    account_id: pangya_domain::AccountId,
    now: SystemTime,
    target: ServiceKind,
) -> String {
    let generated = generate_handover(
        account_id,
        target,
        SourceAddressPrefix::from_ip("127.0.0.1".parse().expect("ip")),
        now,
    )
    .expect("handover");
    PgRepository::new(pool.clone())
        .issue(generated.record)
        .await
        .expect("issue");
    generated.token.expose_secret().to_owned()
}

async fn read_player_info(stream: &mut TcpStream, key: u8) -> (u64, Vec<u8>, u64, u64, u64) {
    let (opcode, body) = receive_packet(stream, key).await;
    assert_eq!(opcode, 0x0070);
    let account_id = u64::from_le_bytes(body[0..8].try_into().expect("account bytes"));
    let nickname_len = usize::from(u16::from_le_bytes(
        body[8..10].try_into().expect("nickname length"),
    ));
    let balances = 10 + nickname_len;
    assert_eq!(body.len(), balances + 24);
    (
        account_id,
        body[10..balances].to_vec(),
        u64::from_le_bytes(body[balances..balances + 8].try_into().expect("pang bytes")),
        u64::from_le_bytes(
            body[balances + 8..balances + 16]
                .try_into()
                .expect("points bytes"),
        ),
        u64::from_le_bytes(
            body[balances + 16..balances + 24]
                .try_into()
                .expect("experience bytes"),
        ),
    )
}

async fn read_bootstrap_after_player(stream: &mut TcpStream, key: u8, inventory_segments: usize) {
    assert_eq!(receive_packet(stream, key).await.0, 0x0072);
    for index in 0..inventory_segments {
        let (opcode, body) = receive_packet(stream, key).await;
        assert_eq!(opcode, 0x0073);
        assert_eq!(usize::from(u16::from_le_bytes([body[0], body[1]])), index);
        assert!(usize::from(u16::from_le_bytes([body[4], body[5]])) <= 50);
    }
    assert_eq!(receive_packet(stream, key).await.0, 0x004d);
}

async fn read_bootstrap(stream: &mut TcpStream, key: u8, inventory_segments: usize) {
    let _ = read_player_info(stream, key).await;
    assert_eq!(receive_packet(stream, key).await.0, 0x0072);
    for index in 0..inventory_segments {
        let (opcode, body) = receive_packet(stream, key).await;
        assert_eq!(opcode, 0x0073);
        assert_eq!(usize::from(u16::from_le_bytes([body[0], body[1]])), index);
        assert!(usize::from(u16::from_le_bytes([body[4], body[5]])) <= 50);
    }
    assert_eq!(receive_packet(stream, key).await.0, 0x004d);
}

struct M4Client {
    stream: TcpStream,
    key: u8,
    account_id: AccountId,
    nickname: String,
    token: String,
}

async fn connect_m4(pool: &PgPool, address: std::net::SocketAddr, username: &str) -> M4Client {
    let account = create_account(pool, username, 1, 0x1000_0000).await;
    let token = issue_token(
        pool,
        account.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut stream, key) = connect_game(address).await;
    send_packet(
        &mut stream,
        key,
        1,
        2,
        &auth_payload(account.account.id.get(), &token),
    )
    .await;
    read_bootstrap(&mut stream, key, 1).await;
    send_packet(&mut stream, key, 2, 4, &1_u32.to_le_bytes()).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x004e);
    M4Client {
        stream,
        key,
        account_id: account.account.id,
        nickname: format!("N{username}"),
        token,
    }
}

type PersistedBeginRow = (
    i64,
    i16,
    i16,
    Vec<u8>,
    Vec<u8>,
    String,
    i16,
    i16,
    String,
    String,
);

struct M5Client {
    stream: TcpStream,
    key: u8,
    account_id: AccountId,
    nickname: String,
    token: String,
    connection_id: u64,
}

async fn connect_m5_owner(
    pool: &PgPool,
    address: std::net::SocketAddr,
    username: &str,
    room_name: &str,
) -> M5Client {
    let mut client = connect_m4(pool, address, username).await;
    send_typed(
        &mut client.stream,
        client.key,
        3,
        &RoomCreateRequest {
            name: RoomName::parse(room_name).expect("room name"),
            password: None,
            settings: RoomSettings::new(2).expect("solo room settings"),
        },
    )
    .await;
    receive_result(
        &mut client.stream,
        client.key,
        RoomCommand::Create,
        RoomCommandResult::Success,
    )
    .await;
    let state = receive_typed::<RoomStateResponse>(&mut client.stream, client.key).await;
    assert_eq!(state.room.summary().name().as_str(), room_name);
    assert_eq!(state.room.members().len(), 1);
    let connection_id = state.room.members()[0].connection_id().get();
    assert!(state.room.members()[0].is_owner());
    M5Client {
        stream: client.stream,
        key: client.key,
        account_id: client.account_id,
        nickname: client.nickname,
        token: client.token,
        connection_id,
    }
}

async fn receive_solo_result(
    client: &mut M5Client,
    command: SoloCommand,
    result: SoloCommandOutcome,
) {
    assert_eq!(
        receive_typed::<SoloCommandResult>(&mut client.stream, client.key).await,
        SoloCommandResult::new(command, result)
    );
}

async fn start_solo(client: &mut M5Client) -> MatchStarted {
    send_typed(&mut client.stream, client.key, 4, &StartSolo::new()).await;
    receive_solo_result(client, SoloCommand::StartSolo, SoloCommandOutcome::Success).await;
    let started = receive_typed::<MatchStarted>(&mut client.stream, client.key).await;
    assert_eq!(
        receive_typed::<MatchPhase>(&mut client.stream, client.key).await,
        MatchPhase::new(started.match_id(), SoloPhase::Loading)
    );
    started
}

async fn enter_playing(client: &mut M5Client, started: &MatchStarted) {
    send_typed(
        &mut client.stream,
        client.key,
        5,
        &LoadingComplete::new(100).expect("loading complete"),
    )
    .await;
    // Documented loading sequence: durable transition success, then playing phase.
    receive_solo_result(
        client,
        SoloCommand::LoadingComplete,
        SoloCommandOutcome::Success,
    )
    .await;
    assert_eq!(
        receive_typed::<MatchPhase>(&mut client.stream, client.key).await,
        MatchPhase::new(started.match_id(), SoloPhase::Playing)
    );
}

async fn receive_action_success(client: &mut M5Client, action: ShotAction) {
    // Documented action sequence: command success, authoritative relay, playing phase.
    receive_solo_result(client, SoloCommand::ShotAction, SoloCommandOutcome::Success).await;
    assert_eq!(
        receive_typed::<ShotActionRelay>(&mut client.stream, client.key).await,
        ShotActionRelay::new(client.connection_id, action).expect("action relay")
    );
    assert_eq!(
        receive_typed::<MatchPhase>(&mut client.stream, client.key)
            .await
            .phase(),
        SoloPhase::Playing
    );
}

async fn receive_shot_result_success(client: &mut M5Client, result: ShotResult) {
    // Documented result sequence: command success, authoritative relay, resulting phase.
    receive_solo_result(client, SoloCommand::ShotResult, SoloCommandOutcome::Success).await;
    assert_eq!(
        receive_typed::<ShotResultRelay>(&mut client.stream, client.key).await,
        ShotResultRelay::new(client.connection_id, result).expect("result relay")
    );
    assert_eq!(
        receive_typed::<MatchPhase>(&mut client.stream, client.key)
            .await
            .phase(),
        if result.holed() {
            SoloPhase::HoleComplete
        } else {
            SoloPhase::Playing
        }
    );
}

async fn relay_shot(client: &mut M5Client, salt: u8, action: ShotAction, result: ShotResult) {
    send_typed(&mut client.stream, client.key, salt, &action).await;
    receive_action_success(client, action).await;
    send_typed(
        &mut client.stream,
        client.key,
        salt.wrapping_add(1),
        &result,
    )
    .await;
    receive_shot_result_success(client, result).await;
}

async fn finish_solo(client: &mut M5Client, started: &MatchStarted) -> (HoleResult, BalanceUpdate) {
    send_typed(&mut client.stream, client.key, 10, &FinishHole::new()).await;
    // Documented finish sequence: precommit phase, then committed result/balance/success/finished.
    assert_eq!(
        receive_typed::<MatchPhase>(&mut client.stream, client.key).await,
        MatchPhase::new(started.match_id(), SoloPhase::HoleComplete)
    );
    let hole = receive_typed::<HoleResult>(&mut client.stream, client.key).await;
    let balance = receive_typed::<BalanceUpdate>(&mut client.stream, client.key).await;
    receive_solo_result(client, SoloCommand::FinishHole, SoloCommandOutcome::Success).await;
    assert_eq!(
        receive_typed::<MatchPhase>(&mut client.stream, client.key).await,
        MatchPhase::new(started.match_id(), SoloPhase::Finished)
    );
    (hole, balance)
}

async fn wait_for_abort(pool: &PgPool, match_id: &str, reason: &str) {
    let completed = tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let state: Option<(String, Option<String>, bool)> = sqlx::query_as(
                "SELECT m.status, m.abort_reason, mp.quit FROM matches m \
                 JOIN match_players mp ON mp.match_id = m.id WHERE m.id::text = $1",
            )
            .bind(match_id)
            .fetch_optional(pool)
            .await
            .expect("abort state");
            if state
                .as_ref()
                .is_some_and(|row| row.0 == "aborted" && row.1.as_deref() == Some(reason) && row.2)
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    if completed.is_err() {
        let state: Option<(String, Option<String>, bool)> = sqlx::query_as(
            "SELECT m.status, m.abort_reason, mp.quit FROM matches m \
             JOIN match_players mp ON mp.match_id = m.id WHERE m.id::text = $1",
        )
        .bind(match_id)
        .fetch_optional(pool)
        .await
        .expect("timed-out abort state");
        panic!("abort {match_id} did not reach {reason}: {state:?}");
    }
}

async fn assert_no_match_reward(pool: &PgPool, match_id: &str, account_id: AccountId) {
    let state: (i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM currency_ledger WHERE match_id::text = $1), \
                (SELECT count(*) FROM progression_ledger WHERE match_id::text = $1), \
                (SELECT count(*) FROM match_audit_events WHERE match_id::text = $1), \
                (SELECT pang FROM profiles WHERE account_id = $2), \
                (SELECT experience FROM profiles WHERE account_id = $2)",
    )
    .bind(match_id)
    .bind(account_id.get())
    .fetch_one(pool)
    .await
    .expect("no-reward snapshot");
    assert_eq!(state, (0, 0, 2, 0, 0));
}

fn member(client: &M4Client, connection_id: u64, owner: bool, ready: bool) -> MemberSnapshot {
    MemberSnapshot::new(
        PlayerConnectionId::new(connection_id).expect("connection ID"),
        client.account_id,
        client.nickname.clone(),
        owner,
        ready,
        None,
        None,
    )
}

fn snapshot(
    room_id: RoomId,
    name: &str,
    owner_nickname: &str,
    capacity: u8,
    protected: bool,
    members: Vec<MemberSnapshot>,
) -> RoomSnapshot {
    RoomSnapshot::new(
        RoomSummary::new(
            room_id,
            RoomName::parse(name).expect("room name"),
            owner_nickname.to_owned(),
            u8::try_from(members.len()).expect("member count"),
            capacity,
            protected,
            RoomSettings::new(capacity).expect("capacity").profile(),
        ),
        members,
    )
}

async fn receive_state(stream: &mut TcpStream, key: u8, expected: &RoomSnapshot) {
    assert_eq!(
        receive_typed::<RoomStateResponse>(stream, key).await,
        RoomStateResponse {
            room: expected.clone()
        }
    );
}

async fn request_state(client: &mut M4Client, salt: u8, expected: &RoomSnapshot) {
    send_typed(&mut client.stream, client.key, salt, &RoomStateRequest).await;
    receive_state(&mut client.stream, client.key, expected).await;
}

async fn request_list(client: &mut M4Client, salt: u8, rooms: Vec<RoomSummary>) {
    send_typed(&mut client.stream, client.key, salt, &RoomListRequest).await;
    assert_eq!(
        receive_typed::<RoomListResponse>(&mut client.stream, client.key).await,
        RoomListResponse { rooms }
    );
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn login_bearer_to_game_snapshot_catalog_segments_and_channel_is_real_db(pool: PgPool) {
    let traces = tracing_capture();
    let policy = CredentialPolicy::new().expect("policy");
    let secret = pangya_login::CanonicalTransportSecret::parse(SECRET).expect("secret");
    let hash = policy.hash(&secret).expect("hash");
    let aggregate = PgRepository::new(pool.clone())
        .create_account(NewAccount {
            username: Username::parse("VerticalGame").expect("username"),
            credential_hash: hash,
            nickname: Some(Nickname::parse("VerticalNick").expect("nickname")),
            starter: starter(101, 0x1000_0000),
        })
        .await
        .expect("account");
    let metrics = Arc::new(M2Metrics::default());
    let repository = Arc::new(PgRepository::new(pool.clone()));
    let login_listener = TcpListener::bind("127.0.0.1:0").await.expect("login bind");
    let login_address = login_listener.local_addr().expect("login address");
    let game_listener = TcpListener::bind("127.0.0.1:0").await.expect("game bind");
    let game_address = game_listener.local_addr().expect("game address");
    let credentials = BoundedCredentialExecutor::new(
        Arc::new(policy),
        2,
        Duration::from_secs(1),
        Duration::from_secs(5),
    )
    .expect("executor");
    let login = Arc::new(
        LoginService::new(
            Arc::clone(&repository),
            credentials,
            LoginRuntimeConfig {
                auto_create_accounts: false,
                starter: starter(1, 0x1000_0000),
                allowed_character_types: vec![0x0400_0000],
                game_server: AdvertisedGameServer {
                    message_server: None,
                    id: 7,
                    name: "Synthetic M3".to_owned(),
                    ipv4: "127.0.0.1".to_owned(),
                    port: game_address.port(),
                    capacity: 200,
                },
                limits: LoginRuntimeLimits::default(),
            },
            metrics.clone(),
        )
        .expect("login"),
    );
    let game = Arc::new(
        GameService::new(
            repository,
            catalog(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits::default(),
                solo_practice: None,
                stroke_two: None,
                economy: None,
                login_bonus: None,
                retail_bootstrap: false,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            metrics.clone(),
        )
        .expect("game"),
    );
    let login_shutdown = CancellationToken::new();
    let game_shutdown = CancellationToken::new();
    let login_child = login_shutdown.clone();
    let game_child = game_shutdown.clone();
    let login_task = tokio::spawn(async move { login.serve(login_listener, login_child).await });
    let game_task = tokio::spawn(async move { game.serve(game_listener, game_child).await });

    let (mut login_stream, login_key) = connect_login(login_address).await;
    send_packet(
        &mut login_stream,
        login_key,
        1,
        1,
        &login_payload("VerticalGame"),
    )
    .await;
    // Take the bearer from `0x0010` the way a real client does, rather than from `0x0003`: the
    // client stores the login key on this packet and echoes that stored value to GameService.
    let mut login_key_body = None;
    for opcode in [1, 0x10, 6, 9, 2] {
        let (received, body) = receive_packet(&mut login_stream, login_key).await;
        assert_eq!(received, opcode);
        if received == 0x10 {
            login_key_body = Some(body);
        }
    }
    let login_key_body = login_key_body.expect("login key packet");
    let length = usize::from(u16::from_le_bytes([login_key_body[0], login_key_body[1]]));
    let token = std::str::from_utf8(&login_key_body[2..2 + length])
        .expect("token")
        .to_owned();
    send_packet(&mut login_stream, login_key, 2, 3, &[7, 0, 0, 0]).await;
    let (opcode, body) = receive_packet(&mut login_stream, login_key).await;
    assert_eq!(opcode, 3);
    assert_eq!(
        &body[4..],
        &login_key_body[..],
        "server selection repeats the same bearer"
    );

    let (mut game_stream, game_key) = connect_game(game_address).await;
    send_packet(
        &mut game_stream,
        game_key,
        3,
        2,
        &auth_payload(aggregate.account.id.get(), &token),
    )
    .await;
    read_bootstrap(&mut game_stream, game_key, 3).await;
    send_packet(&mut game_stream, game_key, 4, 4, &1_u32.to_le_bytes()).await;
    assert_eq!(receive_packet(&mut game_stream, game_key).await.0, 0x004e);
    let rendered = metrics.render();
    assert_eq!(
        metric_sample(&rendered, "pangya_game_auth_total{outcome=\"success\"}"),
        Some(1.0)
    );
    assert!(!rendered.contains(&token));
    assert!(!rendered.contains(SECRET));
    let trace_bytes = traces.lock().expect("traces").clone();
    let trace_text = String::from_utf8_lossy(&trace_bytes);
    assert!(!trace_text.contains(&token));
    assert!(!trace_text.contains(SECRET));

    login_shutdown.cancel();
    game_shutdown.cancel();
    login_task.await.expect("login join").expect("login serve");
    game_task.await.expect("game join").expect("game serve");
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_rejects_expired_wrong_replayed_mismatched_banned_invalid_catalog_and_malformed(
    pool: PgPool,
) {
    let aggregate = create_account(&pool, "GameFailures", 1, 0x1000_0000).await;
    let (address, shutdown, task, _) = start_game(pool.clone(), GameRuntimeLimits::default()).await;

    let expired = issue_token(
        &pool,
        aggregate.account.id,
        SystemTime::now() - Duration::from_secs(120),
        ServiceKind::Game,
    )
    .await;
    let wrong = issue_token(
        &pool,
        aggregate.account.id,
        SystemTime::now(),
        ServiceKind::Message,
    )
    .await;
    for (salt, token) in [(1, expired), (2, wrong)] {
        let (mut stream, key) = connect_game(address).await;
        send_packet(
            &mut stream,
            key,
            salt,
            2,
            &auth_payload(aggregate.account.id.get(), &token),
        )
        .await;
        assert_eq!(maybe_receive_opcode(&mut stream, key).await, None);
    }

    let mismatch = issue_token(
        &pool,
        aggregate.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut stream, key) = connect_game(address).await;
    send_packet(
        &mut stream,
        key,
        3,
        2,
        &auth_payload(aggregate.account.id.get() + 1, &mismatch),
    )
    .await;
    assert_eq!(maybe_receive_opcode(&mut stream, key).await, None);

    let replay = issue_token(
        &pool,
        aggregate.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut first, first_key) = connect_game(address).await;
    send_packet(
        &mut first,
        first_key,
        4,
        2,
        &auth_payload(aggregate.account.id.get(), &replay),
    )
    .await;
    read_bootstrap(&mut first, first_key, 1).await;
    drop(first);
    let (mut second, second_key) = connect_game(address).await;
    send_packet(
        &mut second,
        second_key,
        5,
        2,
        &auth_payload(aggregate.account.id.get(), &replay),
    )
    .await;
    assert_eq!(maybe_receive_opcode(&mut second, second_key).await, None);

    let banned = issue_token(
        &pool,
        aggregate.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    PgRepository::new(pool.clone())
        .set_status(
            aggregate.account.id,
            AccountStatus::Banned,
            SystemTime::now(),
        )
        .await
        .expect("ban");
    let (mut banned_stream, banned_key) = connect_game(address).await;
    send_packet(
        &mut banned_stream,
        banned_key,
        6,
        2,
        &auth_payload(aggregate.account.id.get(), &banned),
    )
    .await;
    assert_eq!(
        maybe_receive_opcode(&mut banned_stream, banned_key).await,
        None
    );

    let (mut invalid, invalid_key) = connect_game(address).await;
    send_packet(
        &mut invalid,
        invalid_key,
        7,
        2,
        &auth_payload(aggregate.account.id.get(), "not-a-token"),
    )
    .await;
    assert_eq!(maybe_receive_opcode(&mut invalid, invalid_key).await, None);
    let (mut malformed, _) = connect_game(address).await;
    malformed.write_all(&[0, 0, 0, 0]).await.expect("malformed");
    let mut eof = [0_u8; 1];
    assert_eq!(malformed.read(&mut eof).await.expect("close"), 0);

    let invalid_catalog = create_account(&pool, "InvalidCatalog", 1, 0x1000_9999).await;
    let token = issue_token(
        &pool,
        invalid_catalog.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut stream, key) = connect_game(address).await;
    send_packet(
        &mut stream,
        key,
        8,
        2,
        &auth_payload(invalid_catalog.account.id.get(), &token),
    )
    .await;
    assert_eq!(maybe_receive_opcode(&mut stream, key).await, None);

    shutdown.cancel();
    task.await.expect("join").expect("serve");
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_duplicate_presence_raii_replay_concurrency_rates_and_timeouts_are_bounded(
    pool: PgPool,
) {
    let aggregate = create_account(&pool, "GameBounds", 1, 0x1000_0000).await;
    // Both deadlines must clear a loaded runner's snapshot load and bootstrap write, or the
    // first connection loses its presence guard before the duplicate ever contends for it.
    // Every assertion below still bounds the close, so widening these only costs wall clock.
    let limits = GameRuntimeLimits {
        authentication_timeout: Duration::from_secs(5),
        idle_timeout: Duration::from_secs(5),
        ..GameRuntimeLimits::default()
    };
    let (address, shutdown, task, metrics) = start_game(pool.clone(), limits.clone()).await;
    let first_token = issue_token(
        &pool,
        aggregate.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let second_token = issue_token(
        &pool,
        aggregate.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut first, first_key) = connect_game(address).await;
    send_packet(
        &mut first,
        first_key,
        1,
        2,
        &auth_payload(aggregate.account.id.get(), &first_token),
    )
    .await;
    read_bootstrap(&mut first, first_key, 1).await;
    let (mut duplicate, duplicate_key) = connect_game(address).await;
    send_packet(
        &mut duplicate,
        duplicate_key,
        2,
        2,
        &auth_payload(aggregate.account.id.get(), &second_token),
    )
    .await;
    read_bootstrap(&mut duplicate, duplicate_key, 1).await;
    assert_closed(&mut duplicate).await;
    assert_eq!(
        metric_sample(
            &metrics.render(),
            "pangya_game_auth_total{outcome=\"duplicate\"}",
        ),
        Some(1.0)
    );
    drop(first);
    shutdown.cancel();
    task.await
        .expect("presence service join")
        .expect("presence service serve");
    let (address, shutdown, task, _metrics) = start_game(pool.clone(), limits).await;
    let third_token = issue_token(
        &pool,
        aggregate.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut third, third_key) = connect_game(address).await;
    send_packet(
        &mut third,
        third_key,
        3,
        2,
        &auth_payload(aggregate.account.id.get(), &third_token),
    )
    .await;
    read_bootstrap(&mut third, third_key, 1).await;
    drop(third);

    let concurrent_account = create_account(&pool, "GameConcurrent", 1, 0x1000_0000).await;
    let concurrent = issue_token(
        &pool,
        concurrent_account.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut left, left_key) = connect_game(address).await;
    let (mut right, right_key) = connect_game(address).await;
    send_packet(
        &mut left,
        left_key,
        4,
        2,
        &auth_payload(concurrent_account.account.id.get(), &concurrent),
    )
    .await;
    send_packet(
        &mut right,
        right_key,
        5,
        2,
        &auth_payload(concurrent_account.account.id.get(), &concurrent),
    )
    .await;
    let (left_result, right_result) = tokio::join!(
        maybe_receive_opcode(&mut left, left_key),
        maybe_receive_opcode(&mut right, right_key)
    );
    assert_eq!(
        usize::from(left_result == Some(0x0070)) + usize::from(right_result == Some(0x0070)),
        1
    );
    drop(left);
    drop(right);

    let (mut idle, _) = connect_game(address).await;
    let mut eof = [0_u8; 1];
    assert_eq!(idle.read(&mut eof).await.expect("auth timeout"), 0);
    shutdown.cancel();
    task.await.expect("join").expect("serve");

    let rate_limits = GameRuntimeLimits {
        global_accepts_per_window: 1,
        accepts_per_window: 10,
        ..GameRuntimeLimits::default()
    };
    let (address, shutdown, task, metrics) = start_game(pool, rate_limits).await;
    let (_first, _) = connect_game(address).await;
    let mut second = TcpStream::connect(address).await.expect("second");
    assert_eq!(second.read(&mut eof).await.expect("rate close"), 0);
    assert_eq!(
        metric_sample(
            &metrics.render(),
            "pangya_game_rate_limit_total{class=\"accept_global\"}",
        ),
        Some(1.0)
    );
    shutdown.cancel();
    task.await.expect("join").expect("serve");
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_source_admission_and_auth_rate_layers_are_independent(pool: PgPool) {
    let aggregate = create_account(&pool, "GameSourceRates", 1, 0x1000_0000).await;
    let source_accept_limits = GameRuntimeLimits {
        global_accepts_per_window: 10,
        accepts_per_window: 1,
        ..GameRuntimeLimits::default()
    };
    let (address, shutdown, task, metrics) = start_game(pool.clone(), source_accept_limits).await;
    let (_held, _) = connect_game(address).await;
    let mut rejected = TcpStream::connect(address)
        .await
        .expect("source accept connect");
    assert_closed(&mut rejected).await;
    assert_metric(&metrics, "class=\"accept_source\"} 1").await;
    shutdown.cancel();
    task.await.expect("join").expect("serve");

    let source_connection_limits = GameRuntimeLimits {
        global_connections: 2,
        connections_per_source: 1,
        global_accepts_per_window: 10,
        accepts_per_window: 10,
        ..GameRuntimeLimits::default()
    };
    let (address, shutdown, task, metrics) =
        start_game(pool.clone(), source_connection_limits).await;
    let (_held, _) = connect_game(address).await;
    let mut rejected = TcpStream::connect(address)
        .await
        .expect("source capacity connect");
    assert_closed(&mut rejected).await;
    assert_metric(&metrics, "class=\"connection_source\"} 1").await;
    shutdown.cancel();
    task.await.expect("join").expect("serve");

    for (limits, metric) in [
        (
            GameRuntimeLimits {
                global_auth_per_window: 1,
                auth_per_window: 10,
                ..GameRuntimeLimits::default()
            },
            "class=\"auth_global\"} 1",
        ),
        (
            GameRuntimeLimits {
                global_auth_per_window: 10,
                auth_per_window: 1,
                ..GameRuntimeLimits::default()
            },
            "class=\"auth_source\"} 1",
        ),
    ] {
        let (address, shutdown, task, metrics) = start_game(pool.clone(), limits).await;
        for salt in [1, 2] {
            let (mut stream, key) = connect_game(address).await;
            send_packet(
                &mut stream,
                key,
                salt,
                2,
                &auth_payload(aggregate.account.id.get(), "not-a-token"),
            )
            .await;
            assert_closed(&mut stream).await;
        }
        assert_metric(&metrics, metric).await;
        shutdown.cancel();
        task.await.expect("join").expect("serve");
    }
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_packet_and_byte_rate_layers_are_independent(pool: PgPool) {
    for (limits, metric, attempts) in [
        (
            GameRuntimeLimits {
                global_packets_per_window: 1,
                source_packets_per_window: 10,
                ..GameRuntimeLimits::default()
            },
            "class=\"packet_global\"} 1",
            2_u8,
        ),
        (
            GameRuntimeLimits {
                global_packets_per_window: 10,
                source_packets_per_window: 1,
                ..GameRuntimeLimits::default()
            },
            "class=\"packet_source\"} 1",
            2,
        ),
        (
            GameRuntimeLimits {
                global_bytes_per_window: 1,
                source_bytes_per_window: 1_024,
                ..GameRuntimeLimits::default()
            },
            "class=\"bytes_global\"} 1",
            1,
        ),
        (
            GameRuntimeLimits {
                global_bytes_per_window: 1_024,
                source_bytes_per_window: 1,
                ..GameRuntimeLimits::default()
            },
            "class=\"bytes_source\"} 1",
            1,
        ),
    ] {
        let (address, shutdown, task, metrics) = start_game(pool.clone(), limits).await;
        for salt in 0..attempts {
            let (mut stream, key) = connect_game(address).await;
            send_packet(&mut stream, key, salt, 0x7777, &[]).await;
            assert_closed(&mut stream).await;
        }
        assert_metric(&metrics, metric).await;
        shutdown.cancel();
        task.await.expect("join").expect("serve");
    }

    let aggregate = create_account(&pool, "GameConnRate", 1, 0x1000_0000).await;
    for byte_limited in [false, true] {
        let token = issue_token(
            &pool,
            aggregate.account.id,
            SystemTime::now(),
            ServiceKind::Game,
        )
        .await;
        let payload = auth_payload(aggregate.account.id.get(), &token);
        let limits = if byte_limited {
            GameRuntimeLimits {
                bytes_per_window: u64::try_from(payload.len() + 2).expect("auth bytes"),
                ..GameRuntimeLimits::default()
            }
        } else {
            GameRuntimeLimits {
                packets_per_window: 1,
                ..GameRuntimeLimits::default()
            }
        };
        let (address, shutdown, task, metrics) = start_game(pool.clone(), limits).await;
        let (mut stream, key) = connect_game(address).await;
        send_packet(&mut stream, key, 11, 2, &payload).await;
        read_bootstrap(&mut stream, key, 1).await;
        send_packet(&mut stream, key, 12, 4, &1_u32.to_le_bytes()).await;
        assert_closed(&mut stream).await;
        assert_metric(&metrics, "class=\"packet_or_bytes_connection\"} 1").await;
        shutdown.cancel();
        task.await.expect("join").expect("serve");
    }
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_protocol_idle_and_cancellation_cleanup_are_deterministic(pool: PgPool) {
    let aggregate = create_account(&pool, "GameProto", 1, 0x1000_0000).await;
    // The protocol, wrong-channel, and cancellation cases must never race the idle clock:
    // they assert why a connection closed, so an idle close would be a false pass. The idle
    // close gets its own service below, with the only deadline that test case observes.
    let limits = GameRuntimeLimits {
        authentication_timeout: Duration::from_secs(5),
        idle_timeout: Duration::from_secs(5),
        command_timeout: Duration::from_millis(100),
        shutdown_grace: Duration::from_millis(200),
        ..GameRuntimeLimits::default()
    };
    let metrics = Arc::new(M2Metrics::default());
    let service = game_service(pool.clone(), limits.clone(), metrics.clone());
    let (address, shutdown, task) = start_service(Arc::clone(&service)).await;

    let (mut invalid_state, invalid_key) = connect_game(address).await;
    send_packet(&mut invalid_state, invalid_key, 1, 4, &1_u32.to_le_bytes()).await;
    assert_closed(&mut invalid_state).await;
    let (mut unknown, unknown_key) = connect_game(address).await;
    send_packet(&mut unknown, unknown_key, 2, 0x7777, &[]).await;
    assert_closed(&mut unknown).await;

    let wrong_token = issue_token(
        &pool,
        aggregate.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut wrong_channel, wrong_key) = connect_game(address).await;
    send_packet(
        &mut wrong_channel,
        wrong_key,
        3,
        2,
        &auth_payload(aggregate.account.id.get(), &wrong_token),
    )
    .await;
    read_bootstrap(&mut wrong_channel, wrong_key, 1).await;
    send_packet(&mut wrong_channel, wrong_key, 4, 4, &2_u32.to_le_bytes()).await;
    assert_closed(&mut wrong_channel).await;

    let idle_token = issue_token(
        &pool,
        aggregate.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    // A dedicated service so the idle deadline is short enough to observe without bounding
    // any exchange that precedes it. It shares the metrics, so the close is counted once.
    let idle_limits = GameRuntimeLimits {
        idle_timeout: Duration::from_secs(1),
        ..limits.clone()
    };
    let idle_service = game_service(pool.clone(), idle_limits, metrics.clone());
    let (idle_address, idle_shutdown, idle_task) = start_service(idle_service).await;
    let (mut idle, idle_key) = connect_game(idle_address).await;
    send_packet(
        &mut idle,
        idle_key,
        5,
        2,
        &auth_payload(aggregate.account.id.get(), &idle_token),
    )
    .await;
    read_bootstrap(&mut idle, idle_key, 1).await;
    send_packet(&mut idle, idle_key, 6, 4, &1_u32.to_le_bytes()).await;
    assert_eq!(receive_packet(&mut idle, idle_key).await.0, 0x004e);
    assert_closed_within(&mut idle, Duration::from_secs(5)).await;
    assert_counter_at_least(
        &metrics,
        "pangya_connections_closed_total{service=\"game\",reason=\"timeout\"} ",
        1,
    )
    .await;
    idle_shutdown.cancel();
    idle_task.await.expect("idle join").expect("idle serve");

    let cancellation_token = issue_token(
        &pool,
        aggregate.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut cancelled, cancelled_key) = connect_game(address).await;
    send_packet(
        &mut cancelled,
        cancelled_key,
        7,
        2,
        &auth_payload(aggregate.account.id.get(), &cancellation_token),
    )
    .await;
    read_bootstrap(&mut cancelled, cancelled_key, 1).await;
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .expect("shutdown bound")
        .expect("join")
        .expect("serve");
    assert_metric(&metrics, "service=\"game\",reason=\"cancelled\"} 1").await;
    assert_eq!(
        metric_sample(
            &metrics.render(),
            "pangya_connections_active{service=\"game\"}",
        ),
        Some(0.0)
    );

    let reconnect_token = issue_token(
        &pool,
        aggregate.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let service = game_service(pool, limits, metrics);
    let (address, shutdown, task) = start_service(service).await;
    let (mut reconnect, reconnect_key) = connect_game(address).await;
    send_packet(
        &mut reconnect,
        reconnect_key,
        8,
        2,
        &auth_payload(aggregate.account.id.get(), &reconnect_token),
    )
    .await;
    read_bootstrap(&mut reconnect, reconnect_key, 1).await;
    shutdown.cancel();
    task.await.expect("join").expect("serve");
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_m4_tcp_room_lifecycle_authority_password_capacity_and_cleanup(pool: PgPool) {
    let limits = GameRuntimeLimits {
        global_connections: 8,
        connections_per_source: 8,
        global_auth_per_window: 20,
        auth_per_window: 20,
        ..GameRuntimeLimits::default()
    };
    let (address, shutdown, task, metrics) = start_game(pool.clone(), limits).await;
    let mut owner = connect_m4(&pool, address, "M4Owner").await;
    let mut second = connect_m4(&pool, address, "M4Second").await;
    let mut third = connect_m4(&pool, address, "M4Third").await;
    let mut fourth = connect_m4(&pool, address, "M4Fourth").await;
    let sensitive_tokens = [
        owner.token.clone(),
        second.token.clone(),
        third.token.clone(),
        fourth.token.clone(),
    ];

    send_typed(
        &mut owner.stream,
        owner.key,
        3,
        &RoomCreateRequest {
            name: RoomName::parse("M4 Open Room").expect("room name"),
            password: None,
            settings: RoomSettings::new(4).expect("settings"),
        },
    )
    .await;
    receive_result(
        &mut owner.stream,
        owner.key,
        RoomCommand::Create,
        RoomCommandResult::Success,
    )
    .await;
    let open_id = RoomId::new(1).expect("room ID");
    let open_one = snapshot(
        open_id,
        "M4 Open Room",
        &owner.nickname,
        4,
        false,
        vec![member(&owner, 1, true, false)],
    );
    receive_state(&mut owner.stream, owner.key, &open_one).await;
    request_list(&mut second, 3, vec![open_one.summary().clone()]).await;

    send_typed(
        &mut second.stream,
        second.key,
        4,
        &RoomJoinRequest {
            room_id: open_id,
            password: None,
        },
    )
    .await;
    receive_result(
        &mut second.stream,
        second.key,
        RoomCommand::Join,
        RoomCommandResult::Success,
    )
    .await;
    let open_two = snapshot(
        open_id,
        "M4 Open Room",
        &owner.nickname,
        4,
        false,
        vec![
            member(&owner, 1, true, false),
            member(&second, 2, false, false),
        ],
    );
    receive_state(&mut second.stream, second.key, &open_two).await;
    receive_state(&mut owner.stream, owner.key, &open_two).await;
    receive_state(&mut second.stream, second.key, &open_two).await;

    send_typed(
        &mut second.stream,
        second.key,
        5,
        &RoomSettingsRequest {
            settings: RoomSettings::new(3).expect("settings"),
        },
    )
    .await;
    receive_result(
        &mut second.stream,
        second.key,
        RoomCommand::Settings,
        RoomCommandResult::NotOwner,
    )
    .await;
    request_state(&mut owner, 6, &open_two).await;
    send_typed(
        &mut second.stream,
        second.key,
        7,
        &RoomKickRequest {
            target: PlayerConnectionId::new(1).expect("owner connection"),
        },
    )
    .await;
    receive_result(
        &mut second.stream,
        second.key,
        RoomCommand::Kick,
        RoomCommandResult::NotOwner,
    )
    .await;
    request_state(&mut owner, 8, &open_two).await;

    send_typed(
        &mut owner.stream,
        owner.key,
        9,
        &RoomSettingsRequest {
            settings: RoomSettings::new(3).expect("settings"),
        },
    )
    .await;
    receive_result(
        &mut owner.stream,
        owner.key,
        RoomCommand::Settings,
        RoomCommandResult::Success,
    )
    .await;
    let open_three_capacity = snapshot(
        open_id,
        "M4 Open Room",
        &owner.nickname,
        3,
        false,
        vec![
            member(&owner, 1, true, false),
            member(&second, 2, false, false),
        ],
    );
    receive_state(&mut owner.stream, owner.key, &open_three_capacity).await;
    receive_state(&mut owner.stream, owner.key, &open_three_capacity).await;
    receive_state(&mut second.stream, second.key, &open_three_capacity).await;

    send_typed(
        &mut second.stream,
        second.key,
        10,
        &RoomReadyRequest { ready: true },
    )
    .await;
    receive_result(
        &mut second.stream,
        second.key,
        RoomCommand::Ready,
        RoomCommandResult::Success,
    )
    .await;
    let second_ready = snapshot(
        open_id,
        "M4 Open Room",
        &owner.nickname,
        3,
        false,
        vec![
            member(&owner, 1, true, false),
            member(&second, 2, false, true),
        ],
    );
    receive_state(&mut second.stream, second.key, &second_ready).await;
    receive_state(&mut owner.stream, owner.key, &second_ready).await;
    receive_state(&mut second.stream, second.key, &second_ready).await;
    send_typed(
        &mut owner.stream,
        owner.key,
        11,
        &RoomReadyRequest { ready: true },
    )
    .await;
    receive_result(
        &mut owner.stream,
        owner.key,
        RoomCommand::Ready,
        RoomCommandResult::Success,
    )
    .await;
    let both_ready = snapshot(
        open_id,
        "M4 Open Room",
        &owner.nickname,
        3,
        false,
        vec![
            member(&owner, 1, true, true),
            member(&second, 2, false, true),
        ],
    );
    receive_state(&mut owner.stream, owner.key, &both_ready).await;
    receive_state(&mut owner.stream, owner.key, &both_ready).await;
    receive_state(&mut second.stream, second.key, &both_ready).await;

    let chat = ChatText::parse("authoritative hello").expect("chat");
    send_typed(
        &mut second.stream,
        second.key,
        12,
        &RoomChatRequest { text: chat.clone() },
    )
    .await;
    receive_result(
        &mut second.stream,
        second.key,
        RoomCommand::Chat,
        RoomCommandResult::Success,
    )
    .await;
    let expected_chat = RoomChatEvent {
        room_id: open_id,
        sender: member(&second, 2, false, true),
        text: chat,
    };
    assert_eq!(
        receive_typed::<RoomChatEvent>(&mut owner.stream, owner.key).await,
        expected_chat
    );
    assert_eq!(
        receive_typed::<RoomChatEvent>(&mut second.stream, second.key).await,
        expected_chat
    );

    send_typed(
        &mut owner.stream,
        owner.key,
        13,
        &RoomKickRequest {
            target: PlayerConnectionId::new(2).expect("target connection"),
        },
    )
    .await;
    receive_result(
        &mut owner.stream,
        owner.key,
        RoomCommand::Kick,
        RoomCommandResult::Success,
    )
    .await;
    let after_kick = snapshot(
        open_id,
        "M4 Open Room",
        &owner.nickname,
        3,
        false,
        vec![member(&owner, 1, true, true)],
    );
    receive_state(&mut owner.stream, owner.key, &after_kick).await;
    receive_state(&mut owner.stream, owner.key, &after_kick).await;
    assert_eq!(
        receive_typed::<RoomMembershipEvent>(&mut second.stream, second.key).await,
        RoomMembershipEvent {
            room_id: open_id,
            kind: RoomMembershipKind::Kicked,
            member: member(&owner, 1, true, true),
        }
    );
    request_list(&mut second, 14, vec![after_kick.summary().clone()]).await;
    send_typed(&mut owner.stream, owner.key, 15, &RoomLeaveRequest).await;
    receive_result(
        &mut owner.stream,
        owner.key,
        RoomCommand::Leave,
        RoomCommandResult::Success,
    )
    .await;
    request_list(&mut second, 16, Vec::new()).await;

    send_typed(
        &mut second.stream,
        second.key,
        17,
        &RoomCreateRequest {
            name: RoomName::parse("M4 Secret Room").expect("room name"),
            password: Some(RoomPassword::parse("secret-pass").expect("password")),
            settings: RoomSettings::new(3).expect("settings"),
        },
    )
    .await;
    receive_result(
        &mut second.stream,
        second.key,
        RoomCommand::Create,
        RoomCommandResult::Success,
    )
    .await;
    let protected_id = RoomId::new(2).expect("room ID");
    let protected_one = snapshot(
        protected_id,
        "M4 Secret Room",
        &second.nickname,
        3,
        true,
        vec![member(&second, 2, true, false)],
    );
    receive_state(&mut second.stream, second.key, &protected_one).await;
    for (salt, password) in [
        (18, None),
        (
            19,
            Some(RoomPassword::parse("wrong-pass").expect("password")),
        ),
    ] {
        send_typed(
            &mut third.stream,
            third.key,
            salt,
            &RoomJoinRequest {
                room_id: protected_id,
                password,
            },
        )
        .await;
        receive_result(
            &mut third.stream,
            third.key,
            RoomCommand::Join,
            RoomCommandResult::InvalidPassword,
        )
        .await;
    }
    request_list(&mut third, 20, vec![protected_one.summary().clone()]).await;
    send_typed(
        &mut third.stream,
        third.key,
        21,
        &RoomJoinRequest {
            room_id: protected_id,
            password: Some(RoomPassword::parse("secret-pass").expect("password")),
        },
    )
    .await;
    receive_result(
        &mut third.stream,
        third.key,
        RoomCommand::Join,
        RoomCommandResult::Success,
    )
    .await;
    let protected_two = snapshot(
        protected_id,
        "M4 Secret Room",
        &second.nickname,
        3,
        true,
        vec![
            member(&second, 2, true, false),
            member(&third, 3, false, false),
        ],
    );
    receive_state(&mut third.stream, third.key, &protected_two).await;
    receive_state(&mut second.stream, second.key, &protected_two).await;
    receive_state(&mut third.stream, third.key, &protected_two).await;

    let owner_join = RoomJoinRequest {
        room_id: protected_id,
        password: Some(RoomPassword::parse("secret-pass").expect("password")),
    };
    let fourth_join = RoomJoinRequest {
        room_id: protected_id,
        password: Some(RoomPassword::parse("secret-pass").expect("password")),
    };
    tokio::join!(
        send_typed(&mut owner.stream, owner.key, 22, &owner_join),
        send_typed(&mut fourth.stream, fourth.key, 22, &fourth_join)
    );
    let owner_result =
        receive_typed::<RoomCommandResultResponse>(&mut owner.stream, owner.key).await;
    let fourth_result =
        receive_typed::<RoomCommandResultResponse>(&mut fourth.stream, fourth.key).await;
    assert_eq!(owner_result.command, RoomCommand::Join);
    assert_eq!(fourth_result.command, RoomCommand::Join);
    assert!(matches!(
        (owner_result.result, fourth_result.result),
        (RoomCommandResult::Success, RoomCommandResult::Full)
            | (RoomCommandResult::Full, RoomCommandResult::Success)
    ));
    let owner_won = owner_result.result == RoomCommandResult::Success;
    let admitted_member = if owner_won {
        member(&owner, 1, false, false)
    } else {
        member(&fourth, 4, false, false)
    };
    let protected_full = snapshot(
        protected_id,
        "M4 Secret Room",
        &second.nickname,
        3,
        true,
        vec![
            member(&second, 2, true, false),
            member(&third, 3, false, false),
            admitted_member.clone(),
        ],
    );
    if owner_won {
        receive_state(&mut owner.stream, owner.key, &protected_full).await;
        receive_state(&mut owner.stream, owner.key, &protected_full).await;
    } else {
        receive_state(&mut fourth.stream, fourth.key, &protected_full).await;
        receive_state(&mut fourth.stream, fourth.key, &protected_full).await;
    }
    receive_state(&mut second.stream, second.key, &protected_full).await;
    receive_state(&mut third.stream, third.key, &protected_full).await;

    assert_eq!(
        metric_sample(
            &metrics.render(),
            "pangya_game_rooms_active{service=\"game\"}",
        ),
        Some(1.0)
    );
    send_typed(&mut second.stream, second.key, 23, &RoomLeaveRequest).await;
    receive_result(
        &mut second.stream,
        second.key,
        RoomCommand::Leave,
        RoomCommandResult::Success,
    )
    .await;
    let transferred = snapshot(
        protected_id,
        "M4 Secret Room",
        &third.nickname,
        3,
        true,
        vec![member(&third, 3, true, false), admitted_member.clone()],
    );
    receive_state(&mut third.stream, third.key, &transferred).await;
    if owner_won {
        receive_state(&mut owner.stream, owner.key, &transferred).await;
    } else {
        receive_state(&mut fourth.stream, fourth.key, &transferred).await;
    }
    request_list(&mut second, 24, vec![transferred.summary().clone()]).await;

    drop(third);
    let admitted_owned = snapshot(
        protected_id,
        "M4 Secret Room",
        if owner_won {
            &owner.nickname
        } else {
            &fourth.nickname
        },
        3,
        true,
        vec![MemberSnapshot::new(
            admitted_member.connection_id(),
            admitted_member.account_id(),
            admitted_member.nickname().to_owned(),
            true,
            false,
            admitted_member.character_id(),
            admitted_member.character_iff_id(),
        )],
    );
    if owner_won {
        receive_state(&mut owner.stream, owner.key, &admitted_owned).await;
        drop(owner);
    } else {
        receive_state(&mut fourth.stream, fourth.key, &admitted_owned).await;
        drop(fourth);
    }
    assert_metric(&metrics, "pangya_game_rooms_active{service=\"game\"} 0").await;
    request_list(&mut second, 25, Vec::new()).await;

    let rendered = metrics.render();
    for fixed_label in [
        "pangya_game_room_events_total{event=\"created\"}",
        "pangya_game_queue_events_total{event=\"outbound_dropped\"}",
        "pangya_game_chat_events_total{event=\"accepted\"}",
        "pangya_game_unknown_opcode_actions_total{action=\"captured\"}",
    ] {
        assert!(
            metric_sample(&rendered, fixed_label).is_some(),
            "missing {fixed_label}"
        );
    }
    for secret in [
        "M4 Open Room",
        "M4 Secret Room",
        "secret-pass",
        "authoritative hello",
    ] {
        assert!(!rendered.contains(secret));
    }
    for token in &sensitive_tokens {
        assert!(!rendered.contains(token));
    }
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("bounded shutdown")
        .expect("join")
        .expect("serve");
    assert_eq!(
        metric_sample(
            &metrics.render(),
            "pangya_game_rooms_active{service=\"game\"}",
        ),
        Some(0.0)
    );
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_m4_m5_m6_unknown_policies_continue_or_close_and_known_wrong_state_always_closes(
    pool: PgPool,
) {
    let limits = GameRuntimeLimits {
        global_connections: 8,
        connections_per_source: 8,
        global_auth_per_window: 20,
        auth_per_window: 20,
        unknown_opcode_strikes: 3,
        ..GameRuntimeLimits::default()
    };

    let metrics = Arc::new(M2Metrics::default());
    let disconnect_service = game_service_with_policy(
        pool.clone(),
        limits.clone(),
        metrics.clone(),
        UnknownOpcodePolicy::Disconnect,
    );
    let (address, shutdown, task) = start_service(disconnect_service).await;
    let mut disconnected = connect_m4(&pool, address, "M4UnkDisc").await;
    send_packet(
        &mut disconnected.stream,
        disconnected.key,
        3,
        0x7777,
        b"unknown-disconnect-body",
    )
    .await;
    assert_closed(&mut disconnected.stream).await;
    assert_metric(
        &metrics,
        "pangya_game_unknown_opcode_actions_total{action=\"disconnected\"} 1",
    )
    .await;
    let mut disconnect_wrong_state = connect_m4(&pool, address, "M4DiscState").await;
    send_typed(
        &mut disconnect_wrong_state.stream,
        disconnect_wrong_state.key,
        4,
        &RoomStateRequest,
    )
    .await;
    assert_closed(&mut disconnect_wrong_state.stream).await;
    let mut disconnect_wrong_m5 = connect_m4(&pool, address, "M5DiscState").await;
    send_packet(
        &mut disconnect_wrong_m5.stream,
        disconnect_wrong_m5.key,
        5,
        pangya_protocol::SYNTHETIC_M5_C2S_START_SOLO,
        &[],
    )
    .await;
    assert_closed(&mut disconnect_wrong_m5.stream).await;
    let mut disconnect_wrong_m6 = connect_m4(&pool, address, "M6DiscState").await;
    send_packet(
        &mut disconnect_wrong_m6.stream,
        disconnect_wrong_m6.key,
        6,
        pangya_protocol::SYNTHETIC_M6_C2S_START_STROKE_TWO,
        &[],
    )
    .await;
    assert_closed(&mut disconnect_wrong_m6.stream).await;
    shutdown.cancel();
    task.await.expect("join").expect("serve");

    let metrics = Arc::new(M2Metrics::default());
    let ignore_service = game_service_with_policy(
        pool.clone(),
        limits.clone(),
        metrics.clone(),
        UnknownOpcodePolicy::Ignore,
    );
    let (address, shutdown, task) = start_service(ignore_service).await;
    let mut ignored = connect_m4(&pool, address, "M4UnkIgnore").await;
    send_packet(
        &mut ignored.stream,
        ignored.key,
        3,
        0x7778,
        b"unknown-ignore-body",
    )
    .await;
    request_list(&mut ignored, 4, Vec::new()).await;
    assert_metric(
        &metrics,
        "pangya_game_unknown_opcode_actions_total{action=\"ignored\"} 1",
    )
    .await;
    send_typed(
        &mut ignored.stream,
        ignored.key,
        5,
        &RoomCreateRequest {
            name: RoomName::parse("Ignore First").expect("room name"),
            password: None,
            settings: RoomSettings::new(2).expect("settings"),
        },
    )
    .await;
    receive_result(
        &mut ignored.stream,
        ignored.key,
        RoomCommand::Create,
        RoomCommandResult::Success,
    )
    .await;
    let ignore_room = snapshot(
        RoomId::new(1).expect("room ID"),
        "Ignore First",
        &ignored.nickname,
        2,
        false,
        vec![member(&ignored, 1, true, false)],
    );
    receive_state(&mut ignored.stream, ignored.key, &ignore_room).await;
    let mut ignore_peer = connect_m4(&pool, address, "M4IgnPeer").await;
    send_typed(
        &mut ignore_peer.stream,
        ignore_peer.key,
        5,
        &RoomCreateRequest {
            name: RoomName::parse("Ignore Second").expect("room name"),
            password: None,
            settings: RoomSettings::new(2).expect("settings"),
        },
    )
    .await;
    receive_result(
        &mut ignore_peer.stream,
        ignore_peer.key,
        RoomCommand::Create,
        RoomCommandResult::Success,
    )
    .await;
    let ignore_second = snapshot(
        RoomId::new(2).expect("room ID"),
        "Ignore Second",
        &ignore_peer.nickname,
        2,
        false,
        vec![member(&ignore_peer, 2, true, false)],
    );
    receive_state(&mut ignore_peer.stream, ignore_peer.key, &ignore_second).await;
    send_typed(
        &mut ignored.stream,
        ignored.key,
        6,
        &RoomJoinRequest {
            room_id: RoomId::new(2).expect("room ID"),
            password: None,
        },
    )
    .await;
    assert_closed(&mut ignored.stream).await;
    send_typed(
        &mut ignore_peer.stream,
        ignore_peer.key,
        6,
        &RoomLeaveRequest,
    )
    .await;
    receive_result(
        &mut ignore_peer.stream,
        ignore_peer.key,
        RoomCommand::Leave,
        RoomCommandResult::Success,
    )
    .await;
    assert_metric(&metrics, "pangya_game_rooms_active{service=\"game\"} 0").await;
    let mut ignore_wrong_m5 = connect_m4(&pool, address, "M5IgnState").await;
    send_packet(
        &mut ignore_wrong_m5.stream,
        ignore_wrong_m5.key,
        30,
        pangya_protocol::SYNTHETIC_M5_C2S_START_SOLO,
        &[],
    )
    .await;
    assert_closed(&mut ignore_wrong_m5.stream).await;
    let mut ignore_wrong_m6 = connect_m4(&pool, address, "M6IgnState").await;
    send_packet(
        &mut ignore_wrong_m6.stream,
        ignore_wrong_m6.key,
        31,
        pangya_protocol::SYNTHETIC_M6_C2S_START_STROKE_TWO,
        &[],
    )
    .await;
    assert_closed(&mut ignore_wrong_m6.stream).await;
    shutdown.cancel();
    task.await.expect("join").expect("serve");

    let metrics = Arc::new(M2Metrics::default());
    let capture_service = game_service_with_policy(
        pool.clone(),
        limits.clone(),
        metrics.clone(),
        UnknownOpcodePolicy::Capture,
    );
    let inspectable_service = Arc::clone(&capture_service);
    let (address, shutdown, task) = start_service(capture_service).await;
    let mut captured = connect_m4(&pool, address, "M4UnkCapture").await;
    let capture_body = b"unknown-capture-private-body";
    send_packet(&mut captured.stream, captured.key, 3, 0x7779, capture_body).await;
    request_list(&mut captured, 4, Vec::new()).await;
    let captures = inspectable_service.unknown_opcode_captures();
    assert_eq!(captures.len(), 1);
    assert_eq!(captures[0].state, pangya_game::GameState::InChannel);
    assert_eq!(captures[0].opcode, 0x7779);
    assert_eq!(captures[0].payload_len, capture_body.len());
    let rendered = metrics.render();
    assert_eq!(
        metric_sample(
            &rendered,
            "pangya_game_unknown_opcode_actions_total{action=\"captured\"}",
        ),
        Some(1.0)
    );
    assert!(!rendered.contains("unknown-capture-private-body"));
    assert!(!rendered.contains(&captured.token));
    let mut capture_wrong_m5 = connect_m4(&pool, address, "M5CapState").await;
    send_packet(
        &mut capture_wrong_m5.stream,
        capture_wrong_m5.key,
        5,
        pangya_protocol::SYNTHETIC_M5_C2S_START_SOLO,
        &[],
    )
    .await;
    assert_closed(&mut capture_wrong_m5.stream).await;
    let mut capture_wrong_m6 = connect_m4(&pool, address, "M6CapState").await;
    send_packet(
        &mut capture_wrong_m6.stream,
        capture_wrong_m6.key,
        6,
        pangya_protocol::SYNTHETIC_M6_C2S_START_STROKE_TWO,
        &[],
    )
    .await;
    assert_closed(&mut capture_wrong_m6.stream).await;

    send_typed(
        &mut captured.stream,
        captured.key,
        5,
        &RoomCreateRequest {
            name: RoomName::parse("Single Membership").expect("room name"),
            password: None,
            settings: RoomSettings::new(2).expect("settings"),
        },
    )
    .await;
    receive_result(
        &mut captured.stream,
        captured.key,
        RoomCommand::Create,
        RoomCommandResult::Success,
    )
    .await;
    let only_room = snapshot(
        RoomId::new(1).expect("room ID"),
        "Single Membership",
        &captured.nickname,
        2,
        false,
        vec![member(&captured, 1, true, false)],
    );
    receive_state(&mut captured.stream, captured.key, &only_room).await;
    send_typed(
        &mut captured.stream,
        captured.key,
        6,
        &RoomCreateRequest {
            name: RoomName::parse("Forbidden Second").expect("room name"),
            password: None,
            settings: RoomSettings::new(2).expect("settings"),
        },
    )
    .await;
    assert_closed(&mut captured.stream).await;
    assert_metric(
        &metrics,
        "pangya_connections_closed_total{service=\"game\",reason=\"protocol\"} 3",
    )
    .await;
    assert_metric(&metrics, "pangya_game_rooms_active{service=\"game\"} 0").await;
    shutdown.cancel();
    task.await.expect("join").expect("serve");
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_m4_command_chat_and_outbound_queues_are_bounded(pool: PgPool) {
    let limits = GameRuntimeLimits {
        global_connections: 8,
        connections_per_source: 8,
        global_auth_per_window: 20,
        auth_per_window: 20,
        packets_per_window: 500,
        room_commands_per_window: 3,
        chat_messages_per_window: 1,
        ..GameRuntimeLimits::default()
    };
    let (address, shutdown, task, metrics) = start_game(pool.clone(), limits).await;
    let mut owner = connect_m4(&pool, address, "M4ChatOwner").await;
    let mut member_client = connect_m4(&pool, address, "M4ChatMember").await;
    let mut command_client = connect_m4(&pool, address, "M4CommandBound").await;
    send_typed(
        &mut owner.stream,
        owner.key,
        3,
        &RoomCreateRequest {
            name: RoomName::parse("Bounded Chat").expect("room name"),
            password: None,
            settings: RoomSettings::new(2).expect("settings"),
        },
    )
    .await;
    receive_result(
        &mut owner.stream,
        owner.key,
        RoomCommand::Create,
        RoomCommandResult::Success,
    )
    .await;
    let room_id = RoomId::new(1).expect("room ID");
    let one = snapshot(
        room_id,
        "Bounded Chat",
        &owner.nickname,
        2,
        false,
        vec![member(&owner, 1, true, false)],
    );
    receive_state(&mut owner.stream, owner.key, &one).await;
    send_typed(
        &mut member_client.stream,
        member_client.key,
        3,
        &RoomJoinRequest {
            room_id,
            password: None,
        },
    )
    .await;
    receive_result(
        &mut member_client.stream,
        member_client.key,
        RoomCommand::Join,
        RoomCommandResult::Success,
    )
    .await;
    let two = snapshot(
        room_id,
        "Bounded Chat",
        &owner.nickname,
        2,
        false,
        vec![
            member(&owner, 1, true, false),
            member(&member_client, 2, false, false),
        ],
    );
    receive_state(&mut member_client.stream, member_client.key, &two).await;
    receive_state(&mut owner.stream, owner.key, &two).await;
    receive_state(&mut member_client.stream, member_client.key, &two).await;
    let first_chat = ChatText::parse("one bounded chat").expect("chat");
    send_typed(
        &mut owner.stream,
        owner.key,
        4,
        &RoomChatRequest {
            text: first_chat.clone(),
        },
    )
    .await;
    receive_result(
        &mut owner.stream,
        owner.key,
        RoomCommand::Chat,
        RoomCommandResult::Success,
    )
    .await;
    let chat_event = RoomChatEvent {
        room_id,
        sender: member(&owner, 1, true, false),
        text: first_chat,
    };
    assert_eq!(
        receive_typed::<RoomChatEvent>(&mut owner.stream, owner.key).await,
        chat_event
    );
    assert_eq!(
        receive_typed::<RoomChatEvent>(&mut member_client.stream, member_client.key).await,
        chat_event
    );
    send_typed(
        &mut owner.stream,
        owner.key,
        5,
        &RoomChatRequest {
            text: ChatText::parse("rate limited chat").expect("chat"),
        },
    )
    .await;
    assert_closed(&mut owner.stream).await;
    assert_metric(&metrics, "class=\"chat_connection\"} 1").await;
    assert_metric(
        &metrics,
        "pangya_game_chat_events_total{event=\"rate_limited\"} 1",
    )
    .await;
    let member_owned = snapshot(
        room_id,
        "Bounded Chat",
        &member_client.nickname,
        2,
        false,
        vec![member(&member_client, 2, true, false)],
    );
    receive_state(&mut member_client.stream, member_client.key, &member_owned).await;

    for salt in [6, 7, 8] {
        request_list(
            &mut command_client,
            salt,
            vec![member_owned.summary().clone()],
        )
        .await;
    }
    send_typed(
        &mut command_client.stream,
        command_client.key,
        9,
        &RoomListRequest,
    )
    .await;
    assert_closed(&mut command_client.stream).await;
    assert_metric(&metrics, "class=\"room_commands_connection\"} 1").await;
    send_typed(
        &mut member_client.stream,
        member_client.key,
        10,
        &RoomLeaveRequest,
    )
    .await;
    receive_result(
        &mut member_client.stream,
        member_client.key,
        RoomCommand::Leave,
        RoomCommandResult::Success,
    )
    .await;
    assert_metric(&metrics, "pangya_game_rooms_active{service=\"game\"} 0").await;
    shutdown.cancel();
    task.await.expect("join").expect("serve");

    let queue_limits = GameRuntimeLimits {
        global_connections: 8,
        connections_per_source: 8,
        global_auth_per_window: 20,
        auth_per_window: 20,
        global_packets_per_window: 1_000_000,
        source_packets_per_window: 1_000_000,
        packets_per_window: 1_000_000,
        global_bytes_per_window: 1024 * 1024 * 1024,
        source_bytes_per_window: 1024 * 1024 * 1024,
        bytes_per_window: 1024 * 1024 * 1024,
        room_commands_per_window: 1_000_000,
        outbound_room_event_capacity: 1,
        ..GameRuntimeLimits::default()
    };
    let (address, shutdown, task, metrics) = start_game(pool.clone(), queue_limits).await;
    let mut queue_owner = connect_m4(&pool, address, "M4QueueOwner").await;
    let mut queue_two = connect_m4(&pool, address, "M4QueueTwo").await;
    let mut queue_three = connect_m4(&pool, address, "M4QueueThree").await;
    let mut queue_four = connect_m4(&pool, address, "M4QueueFour").await;
    send_typed(
        &mut queue_owner.stream,
        queue_owner.key,
        3,
        &RoomCreateRequest {
            name: RoomName::parse("Queue Bound").expect("room name"),
            password: None,
            settings: RoomSettings::new(4).expect("settings"),
        },
    )
    .await;
    receive_result(
        &mut queue_owner.stream,
        queue_owner.key,
        RoomCommand::Create,
        RoomCommandResult::Success,
    )
    .await;
    let queue_id = RoomId::new(1).expect("room ID");
    let queue_join = RoomJoinRequest {
        room_id: queue_id,
        password: None,
    };
    tokio::join!(
        send_typed(&mut queue_two.stream, queue_two.key, 4, &queue_join),
        send_typed(&mut queue_three.stream, queue_three.key, 4, &queue_join),
        send_typed(&mut queue_four.stream, queue_four.key, 4, &queue_join),
    );
    assert_counter_at_least(
        &metrics,
        "pangya_game_room_events_total{event=\"joined\"} ",
        3,
    )
    .await;
    let flood_two = tokio::spawn(flood_ready(queue_two.stream, queue_two.key, 20_000));
    let flood_three = tokio::spawn(flood_ready(queue_three.stream, queue_three.key, 20_000));
    let flood_four = tokio::spawn(flood_ready(queue_four.stream, queue_four.key, 20_000));
    assert_counter_at_least(
        &metrics,
        "pangya_game_queue_events_total{event=\"outbound_dropped\"} ",
        1,
    )
    .await;
    assert_counter_at_least(
        &metrics,
        "pangya_connections_closed_total{service=\"game\",reason=\"limited\"} ",
        1,
    )
    .await;
    flood_two.abort();
    flood_three.abort();
    flood_four.abort();
    drop(queue_owner);
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("bounded shutdown")
        .expect("join")
        .expect("serve");
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_m5_encrypted_tcp_happy_path_persists_once_and_restarts_projection(pool: PgPool) {
    let traces = tracing_capture();
    let trace_start = traces.lock().expect("traces").len();
    let limits = GameRuntimeLimits {
        global_connections: 8,
        connections_per_source: 8,
        global_auth_per_window: 20,
        auth_per_window: 20,
        outbound_room_event_capacity: 2,
        ..GameRuntimeLimits::default()
    };
    let metrics = Arc::new(M2Metrics::default());
    let service = solo_service(
        pool.clone(),
        limits.clone(),
        metrics.clone(),
        Duration::from_secs(2),
        20,
    );
    let (address, shutdown, task) = start_service(service).await;
    let room_name = uuid::Uuid::new_v4().simple().to_string();
    let mut client = connect_m5_owner(&pool, address, "M5Happy", &room_name).await;
    let started = start_solo(&mut client).await;
    assert_eq!(started.course_id(), 1);
    assert_eq!(started.hole(), 1);
    assert_eq!(started.par(), 3);
    assert_ne!(started.match_id().as_u128(), 0);
    assert_eq!(started.seed().len(), 32);
    assert!(started.seed().iter().any(|byte| *byte != 0));
    assert_eq!(started.load_timeout_ms(), 2_000);
    let (expected_weather, expected_wind) =
        deterministic_conditions(MatchSeed::new(*started.seed())).expect("conditions");
    assert_eq!(
        started.weather(),
        match expected_weather {
            Weather::Clear => ProtocolWeather::Clear,
            Weather::Cloudy => ProtocolWeather::Cloudy,
            Weather::Rain => ProtocolWeather::Rain,
        }
    );
    assert_eq!(
        started.wind().speed(),
        f32::from(expected_wind.speed_tenths()) / 10.0
    );
    assert_eq!(
        started.wind().angle(),
        f32::from(expected_wind.angle_degrees())
    );

    // StartSolo transitions the authenticated client into InMatchLoading. Reports are still
    // fire-and-forget while the match intro is buffered.
    let exception_salt = exercise_exception_reports(&mut client.stream, client.key, 20).await;

    let catalog_fingerprint = m5_catalog().fingerprint();
    let persisted_begin: PersistedBeginRow = sqlx::query_as(
        "SELECT course_id, hole, par, catalog_sha256, seed, weather, wind_speed_tenths, \
                    wind_angle_degrees, reward_formula, status FROM matches WHERE id::text = $1",
    )
    .bind(started.match_id().to_string())
    .fetch_one(&pool)
    .await
    .expect("persisted begin");
    assert_eq!(persisted_begin.0, 1);
    assert_eq!((persisted_begin.1, persisted_begin.2), (1, 3));
    assert_eq!(persisted_begin.3, catalog_fingerprint.as_bytes());
    assert_eq!(persisted_begin.4, started.seed());
    assert_eq!(
        persisted_begin.5,
        match expected_weather {
            Weather::Clear => "clear",
            Weather::Cloudy => "cloudy",
            Weather::Rain => "rain",
        }
    );
    assert_eq!(
        persisted_begin.6,
        i16::try_from(expected_wind.speed_tenths()).expect("speed")
    );
    assert_eq!(
        persisted_begin.7,
        i16::try_from(expected_wind.angle_degrees()).expect("angle")
    );
    assert_eq!(
        (&persisted_begin.8, &persisted_begin.9),
        (&"solo-v1".to_owned(), &"loading".to_owned())
    );

    enter_playing(&mut client, &started).await;
    // The loading-complete event transitions this connection to InMatch.
    let _ = exercise_exception_reports(&mut client.stream, client.key, exception_salt).await;
    let action_power_canary = f32::from_bits(0x42f6_abcd);
    let result_x_canary = f32::from_bits(0x42ca_dcba);
    let first_action =
        ShotAction::new(1, 0, action_power_canary, 10.25, 0.5, -0.25).expect("action one");
    let first_result =
        ShotResult::new(1, result_x_canary, 2.5, -3.75, Lie::Fairway, false).expect("result one");
    relay_shot(&mut client, 6, first_action, first_result).await;
    let second_action = ShotAction::new(2, 1, 77.0, -5.0, 0.0, 0.0).expect("action two");
    let second_result = ShotResult::new(2, 0.125, 0.25, 0.5, Lie::Green, true).expect("result two");
    relay_shot(&mut client, 8, second_action, second_result).await;

    let before_finish: (String, i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT m.status, \
            (SELECT count(*) FROM match_players WHERE match_id = m.id), \
            (SELECT count(*) FROM currency_ledger WHERE match_id = m.id), \
            (SELECT count(*) FROM progression_ledger WHERE match_id = m.id), \
            (SELECT count(*) FROM match_audit_events WHERE match_id = m.id), \
            (SELECT pang + experience FROM profiles WHERE account_id = $2) \
         FROM matches m WHERE m.id::text = $1",
    )
    .bind(started.match_id().to_string())
    .bind(client.account_id.get())
    .fetch_one(&pool)
    .await
    .expect("pre-finish snapshot");
    assert_eq!(before_finish, ("in_game".to_owned(), 1, 0, 0, 1, 0));

    let (hole, balance) = finish_solo(&mut client, &started).await;
    assert_eq!(hole.match_id(), started.match_id());
    assert_eq!(hole.hole(), 1);
    assert_eq!(hole.strokes(), 2);
    assert_eq!(hole.score(), -1);
    assert_eq!(hole.pang(), 12);
    assert_eq!(hole.experience(), 5);
    assert_ne!(hole.result_id().as_u128(), 0);
    assert_eq!(balance, BalanceUpdate::new(12, 5));

    let committed: (String, String, i16, i16, bool, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT m.status, m.result_commit_key::text, mp.strokes, mp.score, mp.quit, \
                mp.pang_reward, mp.experience_reward, mp.pang_balance_after, \
                mp.experience_balance_after FROM matches m JOIN match_players mp \
                ON mp.match_id = m.id WHERE m.id::text = $1",
    )
    .bind(started.match_id().to_string())
    .fetch_one(&pool)
    .await
    .expect("committed match");
    assert_eq!(committed.0, "committed");
    assert_eq!(committed.1, hole.result_id().to_string());
    assert_eq!((committed.2, committed.3, committed.4), (2, -1, false));
    assert_eq!(
        (committed.5, committed.6, committed.7, committed.8),
        (12, 5, 12, 5)
    );
    let history: (i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM currency_ledger WHERE match_id::text = $1), \
                (SELECT count(*) FROM progression_ledger WHERE match_id::text = $1), \
                (SELECT count(*) FROM match_audit_events WHERE match_id::text = $1), \
                (SELECT pang FROM profiles WHERE account_id = $2), \
                (SELECT experience FROM profiles WHERE account_id = $2)",
    )
    .bind(started.match_id().to_string())
    .bind(client.account_id.get())
    .fetch_one(&pool)
    .await
    .expect("committed history");
    assert_eq!(history, (1, 1, 2, 12, 5));
    let audits: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT event, outcome, reason FROM match_audit_events WHERE match_id::text = $1 ORDER BY id",
    )
    .bind(started.match_id().to_string())
    .fetch_all(&pool)
    .await
    .expect("audits");
    assert_eq!(
        audits,
        vec![
            ("started".to_owned(), "success".to_owned(), None),
            ("committed".to_owned(), "success".to_owned(), None),
        ]
    );
    // Synthetic M5 settlement ends with Finished; no retail room-projection census follows.
    assert_no_synthetic_projection_refresh(&mut client.stream, client.key).await;

    send_typed(&mut client.stream, client.key, 11, &FinishHole::new()).await;
    assert_closed(&mut client.stream).await;
    let history_after_duplicate: (i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM currency_ledger WHERE match_id::text = $1), \
                (SELECT count(*) FROM progression_ledger WHERE match_id::text = $1), \
                (SELECT count(*) FROM match_audit_events WHERE match_id::text = $1), \
                (SELECT pang FROM profiles WHERE account_id = $2), \
                (SELECT experience FROM profiles WHERE account_id = $2)",
    )
    .bind(started.match_id().to_string())
    .bind(client.account_id.get())
    .fetch_one(&pool)
    .await
    .expect("duplicate history");
    assert_eq!(history_after_duplicate, history);

    let rendered = metrics.render();
    for expected in [
        "pangya_game_match_events_total{mode=\"solo_practice\",event=\"started\"} 1",
        "pangya_game_match_events_total{mode=\"solo_practice\",event=\"loading_complete\"} 1",
        "pangya_game_match_events_total{mode=\"solo_practice\",event=\"finished\"} 1",
        "pangya_game_commit_outcomes_total{mode=\"solo_practice\",outcome=\"begun\"} 1",
        "pangya_game_commit_outcomes_total{mode=\"solo_practice\",outcome=\"committed\"} 1",
        "pangya_game_shot_outcomes_total{mode=\"solo_practice\",outcome=\"accepted\"} 4",
        "pangya_game_matches_active{mode=\"solo_practice\"} 0",
    ] {
        let (key, value) = parse_expected_metric(expected);
        assert_eq!(metric_sample(&rendered, &key), Some(value), "{expected}");
    }
    for action in ["disconnected", "ignored", "captured", "strike_limit"] {
        assert_eq!(
            metric_sample(
                &rendered,
                &format!("pangya_game_unknown_opcode_actions_total{{action=\"{action}\"}}"),
            ),
            Some(0.0),
            "client reports are not unknown opcodes",
        );
    }
    let seed_hex = started
        .seed()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let action_value_canary = format!("{action_power_canary:?}");
    let result_value_canary = format!("{result_x_canary:?}");
    let action_bits_canary = format!("{:08x}", action_power_canary.to_bits());
    let result_bits_canary = format!("{:08x}", result_x_canary.to_bits());
    for sensitive in [
        room_name.as_str(),
        client.nickname.as_str(),
        seed_hex.as_str(),
        committed.1.as_str(),
        action_value_canary.as_str(),
        result_value_canary.as_str(),
        action_bits_canary.as_str(),
        result_bits_canary.as_str(),
        client.token.as_str(),
        "pang=12",
        "experience=5",
    ] {
        assert!(!rendered.contains(sensitive));
    }
    let trace_bytes = traces.lock().expect("traces").clone();
    let trace_text = String::from_utf8_lossy(&trace_bytes[trace_start..]);
    for sensitive in [
        room_name.as_str(),
        client.nickname.as_str(),
        seed_hex.as_str(),
        committed.1.as_str(),
        action_value_canary.as_str(),
        result_value_canary.as_str(),
        action_bits_canary.as_str(),
        result_bits_canary.as_str(),
        client.token.as_str(),
        "pang=12",
        "experience=5",
    ] {
        assert!(!trace_text.contains(sensitive), "trace leaked {sensitive}");
    }

    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(1), task)
        .await
        .expect("first service shutdown")
        .expect("first service join")
        .expect("first service serve");

    let restart_metrics = Arc::new(M2Metrics::default());
    let restarted = solo_service(
        pool.clone(),
        limits,
        restart_metrics,
        Duration::from_secs(2),
        20,
    );
    let (address, shutdown, task) = start_service(restarted).await;
    let fresh_token = issue_token(
        &pool,
        client.account_id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut fresh, key) = connect_game(address).await;
    send_packet(
        &mut fresh,
        key,
        12,
        2,
        &auth_payload(client.account_id.get(), &fresh_token),
    )
    .await;
    let player = read_player_info(&mut fresh, key).await;
    assert_eq!(
        player.0,
        u64::try_from(client.account_id.get()).expect("account")
    );
    assert_eq!(player.1, client.nickname.as_bytes());
    assert_eq!((player.2, player.3, player.4), (12, 0, 5));
    read_bootstrap_after_player(&mut fresh, key, 1).await;
    let unchanged: (String, i64, i64, i64) = sqlx::query_as(
        "SELECT status, \
                (SELECT count(*) FROM currency_ledger WHERE match_id::text = $1), \
                (SELECT count(*) FROM progression_ledger WHERE match_id::text = $1), \
                (SELECT count(*) FROM match_audit_events WHERE match_id::text = $1) \
         FROM matches WHERE id::text = $1",
    )
    .bind(started.match_id().to_string())
    .fetch_one(&pool)
    .await
    .expect("restart persistence");
    assert_eq!(unchanged, ("committed".to_owned(), 1, 1, 2));
    shutdown.cancel();
    task.await.expect("restart join").expect("restart serve");
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_m5_unclean_in_game_restart_recovers_before_fresh_auth(pool: PgPool) {
    // The loading deadline passed to each service below is only "long enough to finish
    // loading"; this test asserts startup recovery, never a loading timeout. Recovery
    // itself stays bounded by its own one-second budget.
    let limits = GameRuntimeLimits {
        global_connections: 4,
        connections_per_source: 4,
        global_auth_per_window: 10,
        auth_per_window: 10,
        ..GameRuntimeLimits::default()
    };
    let service = solo_service(
        pool.clone(),
        limits.clone(),
        Arc::new(M2Metrics::default()),
        Duration::from_secs(10),
        20,
    );
    let (address, _shutdown, task) = start_service(service).await;
    let mut client = connect_m5_owner(&pool, address, "M5Unclean", "Unclean Recovery").await;
    let started = start_solo(&mut client).await;
    enter_playing(&mut client, &started).await;
    let match_id = started.match_id().to_string();
    let account_id = client.account_id;
    let status: String = sqlx::query_scalar("SELECT status FROM matches WHERE id::text = $1")
        .bind(&match_id)
        .fetch_one(&pool)
        .await
        .expect("durable in-game status");
    assert_eq!(status, "in_game");

    // Simulate process loss: abort supervision without allowing connection or lobby cleanup.
    task.abort();
    assert!(task.await.expect_err("unclean task abort").is_cancelled());
    drop(client);
    let status: String = sqlx::query_scalar("SELECT status FROM matches WHERE id::text = $1")
        .bind(&match_id)
        .fetch_one(&pool)
        .await
        .expect("stale in-game status");
    assert_eq!(status, "in_game");

    // This is the same bounded repository call made by production before listener binding.
    let repository = PgRepository::new(pool.clone());
    let recovered = tokio::time::timeout(
        Duration::from_secs(1),
        pangya_domain::MatchRepository::abort_incomplete_matches(
            &repository,
            IncompleteMatchAbortLimit::new(100).expect("recovery limit"),
        ),
    )
    .await
    .expect("bounded recovery")
    .expect("startup recovery");
    assert_eq!(recovered, 1);
    wait_for_abort(&pool, &match_id, "startup_recovery").await;
    assert_no_match_reward(&pool, &match_id, account_id).await;

    // Only after recovery completes is a fresh GameService listener started and authenticated.
    let service = solo_service(
        pool.clone(),
        limits,
        Arc::new(M2Metrics::default()),
        Duration::from_secs(10),
        20,
    );
    let (address, shutdown, task) = start_service(service).await;
    let token = issue_token(&pool, account_id, SystemTime::now(), ServiceKind::Game).await;
    let (mut fresh, key) = connect_game(address).await;
    send_packet(
        &mut fresh,
        key,
        30,
        2,
        &auth_payload(account_id.get(), &token),
    )
    .await;
    read_bootstrap(&mut fresh, key, 1).await;
    shutdown.cancel();
    task.await.expect("fresh join").expect("fresh serve");
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_m5_shot_sequence_and_fixed_window_limits_are_independent(pool: PgPool) {
    let limits = GameRuntimeLimits {
        global_connections: 4,
        connections_per_source: 4,
        global_auth_per_window: 20,
        auth_per_window: 20,
        rate_window: Duration::from_secs(2),
        ..GameRuntimeLimits::default()
    };
    let metrics = Arc::new(M2Metrics::default());
    let service = solo_service(
        pool.clone(),
        limits,
        metrics.clone(),
        Duration::from_secs(1),
        4,
    );
    let (address, shutdown, task) = start_service(service).await;
    let mut client = connect_m5_owner(&pool, address, "M5ShotBound", "Shot Bounds").await;
    let started = start_solo(&mut client).await;
    enter_playing(&mut client, &started).await;
    let action = ShotAction::new(1, 1, 50.0, 0.0, 0.0, 0.0).expect("action");
    send_typed(&mut client.stream, client.key, 6, &action).await;
    receive_action_success(&mut client, action).await;

    // Exact duplicate coalesces without another relay, while changed content conflicts.
    send_typed(&mut client.stream, client.key, 7, &action).await;
    receive_solo_result(
        &mut client,
        SoloCommand::ShotAction,
        SoloCommandOutcome::Success,
    )
    .await;
    let conflict = ShotAction::new(1, 1, 51.0, 0.0, 0.0, 0.0).expect("conflict");
    send_typed(&mut client.stream, client.key, 8, &conflict).await;
    receive_solo_result(
        &mut client,
        SoloCommand::ShotAction,
        SoloCommandOutcome::InvalidSequence,
    )
    .await;
    let result = ShotResult::new(1, 1.0, 2.0, 3.0, Lie::Fairway, false).expect("result");
    send_typed(&mut client.stream, client.key, 9, &result).await;
    receive_shot_result_success(&mut client, result).await;

    // The fifth action/result packet hits only the M5 shot budget, not general packet limits.
    let next = ShotAction::new(2, 1, 50.0, 0.0, 0.0, 0.0).expect("next action");
    send_typed(&mut client.stream, client.key, 10, &next).await;
    receive_solo_result(
        &mut client,
        SoloCommand::ShotAction,
        SoloCommandOutcome::Timeout,
    )
    .await;
    send_typed(&mut client.stream, client.key, 11, &next).await;
    receive_solo_result(
        &mut client,
        SoloCommand::ShotAction,
        SoloCommandOutcome::Timeout,
    )
    .await;
    assert_metric(&metrics, "class=\"shot_packets_connection\"} 2").await;
    assert_metric(
        &metrics,
        "pangya_game_shot_outcomes_total{mode=\"solo_practice\",outcome=\"duplicate\"} 1",
    )
    .await;
    shutdown.cancel();
    task.await.expect("shot join").expect("shot serve");
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_m5_encrypted_tcp_abort_timeout_malformed_and_shutdown_paths_do_not_reward(
    pool: PgPool,
) {
    // No assertion below observes these two deadlines; they only have to outlast a loaded
    // runner's actor round trip. The deadlines this test does assert on are the 150ms
    // loading timeout and the bounded receives, which keep their original values.
    let limits = GameRuntimeLimits {
        global_connections: 8,
        connections_per_source: 8,
        global_auth_per_window: 50,
        auth_per_window: 50,
        idle_timeout: Duration::from_secs(10),
        command_timeout: Duration::from_secs(1),
        shutdown_grace: Duration::from_secs(1),
        ..GameRuntimeLimits::default()
    };

    // Disconnect while loading.
    let metrics = Arc::new(M2Metrics::default());
    let service = solo_service(
        pool.clone(),
        limits.clone(),
        metrics.clone(),
        Duration::from_secs(10),
        20,
    );
    let (address, shutdown, task) = start_service(service).await;
    let mut loading = connect_m5_owner(&pool, address, "M5AbortLoad", "Abort Loading").await;
    let loading_started = start_solo(&mut loading).await;
    let loading_id = loading_started.match_id().to_string();
    let loading_account = loading.account_id;
    loading.stream.shutdown().await.expect("loading disconnect");
    drop(loading);
    wait_for_abort(&pool, &loading_id, "disconnect").await;
    assert_no_match_reward(&pool, &loading_id, loading_account).await;
    assert_metric(
        &metrics,
        "pangya_game_match_events_total{mode=\"solo_practice\",event=\"aborted\"} 1",
    )
    .await;
    shutdown.cancel();
    task.await.expect("loading join").expect("loading serve");

    // A fresh service proves presence cleanup without scheduler-yield timing assumptions.
    let service = solo_service(
        pool.clone(),
        limits.clone(),
        Arc::new(M2Metrics::default()),
        Duration::from_secs(10),
        20,
    );
    let (address, shutdown, task) = start_service(service).await;
    let reconnect_token =
        issue_token(&pool, loading_account, SystemTime::now(), ServiceKind::Game).await;
    let (mut reconnect, reconnect_key) = connect_game(address).await;
    send_packet(
        &mut reconnect,
        reconnect_key,
        20,
        2,
        &auth_payload(loading_account.get(), &reconnect_token),
    )
    .await;
    read_bootstrap(&mut reconnect, reconnect_key, 1).await;
    send_packet(&mut reconnect, reconnect_key, 21, 4, &1_u32.to_le_bytes()).await;
    assert_eq!(
        receive_packet(&mut reconnect, reconnect_key).await.0,
        0x004e
    );
    send_typed(
        &mut reconnect,
        reconnect_key,
        22,
        &LoadingComplete::new(100).expect("loading"),
    )
    .await;
    assert_closed(&mut reconnect).await;
    assert_no_match_reward(&pool, &loading_id, loading_account).await;
    shutdown.cancel();
    task.await
        .expect("loading reconnect join")
        .expect("loading reconnect serve");

    // Disconnect after an accepted action in game.
    let metrics = Arc::new(M2Metrics::default());
    let service = solo_service(
        pool.clone(),
        limits.clone(),
        metrics.clone(),
        Duration::from_secs(10),
        20,
    );
    let (address, shutdown, task) = start_service(service).await;
    let mut playing = connect_m5_owner(&pool, address, "M5AbortPlay", "Abort Playing").await;
    let playing_started = start_solo(&mut playing).await;
    enter_playing(&mut playing, &playing_started).await;
    let action = ShotAction::new(1, 2, 88.0, 0.0, 0.0, 0.0).expect("abort action");
    send_typed(&mut playing.stream, playing.key, 6, &action).await;
    receive_action_success(&mut playing, action).await;
    let playing_id = playing_started.match_id().to_string();
    let playing_account = playing.account_id;
    playing.stream.shutdown().await.expect("playing disconnect");
    drop(playing);
    wait_for_abort(&pool, &playing_id, "disconnect").await;
    assert_no_match_reward(&pool, &playing_id, playing_account).await;
    shutdown.cancel();
    task.await.expect("playing join").expect("playing serve");

    // Actor loading timeout is visible on the encrypted wire and persisted once.
    let metrics = Arc::new(M2Metrics::default());
    let service = solo_service(
        pool.clone(),
        limits.clone(),
        metrics.clone(),
        Duration::from_millis(150),
        20,
    );
    let (address, shutdown, task) = start_service(service).await;
    let mut timed = connect_m5_owner(&pool, address, "M5LoadTimeout", "Loading Timeout").await;
    let timed_started = start_solo(&mut timed).await;
    // Still bounded, and the assertion is on the abort reason rather than on arrival speed,
    // so the wider window costs nothing and cannot be tripped by a busy runner.
    let aborted = tokio::time::timeout(
        Duration::from_secs(5),
        receive_typed::<MatchAborted>(&mut timed.stream, timed.key),
    )
    .await
    .expect("bounded timeout event");
    assert_eq!(
        aborted,
        MatchAborted::new(timed_started.match_id(), MatchAbortReason::LoadingTimeout)
    );
    let timed_id = timed_started.match_id().to_string();
    wait_for_abort(&pool, &timed_id, "loading_timeout").await;
    assert_no_match_reward(&pool, &timed_id, timed.account_id).await;
    for needle in [
        "pangya_game_match_events_total{mode=\"solo_practice\",event=\"started\"} 1",
        "pangya_game_match_events_total{mode=\"solo_practice\",event=\"loading_timeout\"} 1",
        "pangya_game_commit_outcomes_total{mode=\"solo_practice\",outcome=\"begun\"} 1",
        "pangya_game_matches_active{mode=\"solo_practice\"} 0",
    ] {
        assert_metric(&metrics, needle).await;
    }
    shutdown.cancel();
    task.await.expect("timeout join").expect("timeout serve");

    // A non-finite raw action is rejected by protocol decoding; cleanup aborts without reward.
    let metrics = Arc::new(M2Metrics::default());
    let service = solo_service(
        pool.clone(),
        limits.clone(),
        metrics,
        Duration::from_secs(10),
        20,
    );
    let (address, shutdown, task) = start_service(service).await;
    let mut malformed = connect_m5_owner(&pool, address, "M5Malformed", "Malformed Shot").await;
    let malformed_started = start_solo(&mut malformed).await;
    enter_playing(&mut malformed, &malformed_started).await;
    let mut body = Vec::new();
    body.extend_from_slice(&1_u32.to_le_bytes());
    body.push(0);
    body.extend_from_slice(&f32::NAN.to_le_bytes());
    body.extend_from_slice(&0_f32.to_le_bytes());
    body.extend_from_slice(&0_f32.to_le_bytes());
    body.extend_from_slice(&0_f32.to_le_bytes());
    send_packet(
        &mut malformed.stream,
        malformed.key,
        7,
        pangya_protocol::SYNTHETIC_M5_C2S_SHOT_ACTION,
        &body,
    )
    .await;
    assert_closed(&mut malformed.stream).await;
    let malformed_id = malformed_started.match_id().to_string();
    wait_for_abort(&pool, &malformed_id, "disconnect").await;
    assert_no_match_reward(&pool, &malformed_id, malformed.account_id).await;
    shutdown.cancel();
    task.await
        .expect("malformed join")
        .expect("malformed serve");

    // Service shutdown drains the active room and persists its terminal reason.
    let metrics = Arc::new(M2Metrics::default());
    let service = solo_service(pool.clone(), limits, metrics, Duration::from_secs(10), 20);
    let (address, shutdown, task) = start_service(service).await;
    let mut stopping = connect_m5_owner(&pool, address, "M5Shutdown", "Shutdown Match").await;
    send_typed(&mut stopping.stream, stopping.key, 4, &StartSolo::new()).await;
    receive_solo_result(
        &mut stopping,
        SoloCommand::StartSolo,
        SoloCommandOutcome::Success,
    )
    .await;
    // Cancel before draining SoloStarted/Loading so cleanup cannot depend on lagging local state.
    let stopping_account = stopping.account_id;
    shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("shutdown bound")
        .expect("shutdown join")
        .expect("shutdown serve");
    let stopping_id: String = sqlx::query_scalar(
        "SELECT id::text FROM matches WHERE id IN \
         (SELECT match_id FROM match_players WHERE account_id = $1)",
    )
    .bind(stopping_account.get())
    .fetch_one(&pool)
    .await
    .expect("shutdown match ID");
    wait_for_abort(&pool, &stopping_id, "shutdown").await;
    assert_no_match_reward(&pool, &stopping_id, stopping_account).await;
    assert_closed_after_draining(&mut stopping.stream).await;
}

async fn start_stroke_loading_pair(
    pool: &PgPool,
    address: std::net::SocketAddr,
    suffix: &str,
) -> (M4Client, M4Client, StrokeMatchStarted, u64, u64) {
    let mut owner = connect_m4(pool, address, &format!("M6Own{suffix}")).await;
    let mut peer = connect_m4(pool, address, &format!("M6Peer{suffix}")).await;
    send_typed(
        &mut owner.stream,
        owner.key,
        40,
        &RoomCreateRequest {
            name: RoomName::parse(&format!("Stroke {suffix}")).expect("room"),
            password: None,
            settings: RoomSettings::new(2).expect("settings"),
        },
    )
    .await;
    receive_result(
        &mut owner.stream,
        owner.key,
        RoomCommand::Create,
        RoomCommandResult::Success,
    )
    .await;
    let owner_state = receive_typed::<RoomStateResponse>(&mut owner.stream, owner.key).await;
    let room_id = owner_state.room.summary().id();
    let owner_connection = owner_state.room.members()[0].connection_id().get();
    send_typed(
        &mut peer.stream,
        peer.key,
        41,
        &RoomJoinRequest {
            room_id,
            password: None,
        },
    )
    .await;
    receive_result(
        &mut peer.stream,
        peer.key,
        RoomCommand::Join,
        RoomCommandResult::Success,
    )
    .await;
    let joined = receive_typed::<RoomStateResponse>(&mut peer.stream, peer.key).await;
    let peer_connection = joined.room.members()[1].connection_id().get();
    let _: RoomStateResponse = receive_typed(&mut owner.stream, owner.key).await;
    let _: RoomStateResponse = receive_typed(&mut peer.stream, peer.key).await;
    send_typed(
        &mut owner.stream,
        owner.key,
        42,
        &RoomReadyRequest { ready: true },
    )
    .await;
    receive_result(
        &mut owner.stream,
        owner.key,
        RoomCommand::Ready,
        RoomCommandResult::Success,
    )
    .await;
    let _: RoomStateResponse = receive_typed(&mut owner.stream, owner.key).await;
    let _: RoomStateResponse = receive_typed(&mut owner.stream, owner.key).await;
    let _: RoomStateResponse = receive_typed(&mut peer.stream, peer.key).await;
    send_typed(
        &mut peer.stream,
        peer.key,
        42,
        &RoomReadyRequest { ready: true },
    )
    .await;
    receive_result(
        &mut peer.stream,
        peer.key,
        RoomCommand::Ready,
        RoomCommandResult::Success,
    )
    .await;
    let _: RoomStateResponse = receive_typed(&mut peer.stream, peer.key).await;
    let _: RoomStateResponse = receive_typed(&mut owner.stream, owner.key).await;
    let _: RoomStateResponse = receive_typed(&mut peer.stream, peer.key).await;
    send_typed(&mut owner.stream, owner.key, 43, &StartStrokeTwo).await;
    assert_eq!(
        receive_typed::<StrokeCommandResult>(&mut owner.stream, owner.key).await,
        StrokeCommandResult::new(StrokeCommand::Start, StrokeCommandOutcome::Success)
    );
    let started = receive_typed::<StrokeMatchStarted>(&mut owner.stream, owner.key).await;
    assert_eq!(
        receive_typed::<StrokeMatchStarted>(&mut peer.stream, peer.key).await,
        started
    );
    for client in [&mut owner, &mut peer] {
        assert_eq!(
            receive_typed::<StrokePhase>(&mut client.stream, client.key).await,
            StrokePhase::new(started.match_id(), StrokePhaseKind::Loading)
        );
    }
    (owner, peer, started, owner_connection, peer_connection)
}

async fn enter_stroke_playing(
    owner: &mut M4Client,
    peer: &mut M4Client,
    started: &StrokeMatchStarted,
) -> u64 {
    send_typed(
        &mut peer.stream,
        peer.key,
        45,
        &StrokeLoadingComplete::new(100).expect("load"),
    )
    .await;
    assert_eq!(
        receive_typed::<StrokeCommandResult>(&mut peer.stream, peer.key).await,
        StrokeCommandResult::new(StrokeCommand::Load, StrokeCommandOutcome::Success)
    );
    send_typed(
        &mut owner.stream,
        owner.key,
        46,
        &StrokeLoadingComplete::new(100).expect("load"),
    )
    .await;
    assert_eq!(
        receive_typed::<StrokeCommandResult>(&mut owner.stream, owner.key).await,
        StrokeCommandResult::new(StrokeCommand::Load, StrokeCommandOutcome::Success)
    );
    let mut active = None;
    for client in [owner, peer] {
        assert_eq!(
            receive_typed::<StrokePhase>(&mut client.stream, client.key).await,
            StrokePhase::new(started.match_id(), StrokePhaseKind::Playing)
        );
        let turn = receive_typed::<StrokeTurnStarted>(&mut client.stream, client.key).await;
        if let Some(expected) = active {
            assert_eq!(turn.active_connection_id(), expected);
        } else {
            active = Some(turn.active_connection_id());
        }
    }
    active.expect("active stroke participant")
}

async fn assert_stroke_match_status(
    pool: &PgPool,
    match_id: uuid::Uuid,
    status: &str,
    expected_audit_terminal: &str,
) {
    let row: (String, i64) = sqlx::query_as(
        "SELECT status, (SELECT count(*) FROM match_audit_events \
         WHERE match_id = matches.id AND event = $2) FROM matches WHERE id = $1",
    )
    .bind(match_id)
    .bind(expected_audit_terminal)
    .fetch_one(pool)
    .await
    .expect("terminal match status");
    assert_eq!(row, (status.to_owned(), 1));
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_m6_encrypted_tcp_deadlines_persist_normative_terminal_policy(pool: PgPool) {
    let limits = GameRuntimeLimits {
        global_connections: 6,
        connections_per_source: 6,
        auth_per_window: 40,
        packets_per_window: 300,
        room_commands_per_window: 150,
        outbound_room_event_capacity: 16,
        ..GameRuntimeLimits::default()
    };

    // Loading deadline is an aggregate no-reward abort.
    let metrics = Arc::new(M2Metrics::default());
    let service = stroke_service_with_deadlines(
        pool.clone(),
        limits.clone(),
        metrics.clone(),
        Duration::from_millis(750),
        Duration::from_secs(2),
        Duration::from_secs(3),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut loading_owner, mut loading_peer, loading_started, _, _) =
        start_stroke_loading_pair(&pool, address, "DLoad").await;
    for client in [&mut loading_owner, &mut loading_peer] {
        assert_eq!(
            tokio::time::timeout(
                Duration::from_secs(3),
                receive_typed::<StrokeMatchAborted>(&mut client.stream, client.key),
            )
            .await
            .expect("bounded loading deadline"),
            StrokeMatchAborted::new(
                loading_started.match_id(),
                StrokeAbortReason::LoadingTimeout,
            )
        );
    }
    assert_stroke_match_status(&pool, loading_started.match_id(), "aborted", "aborted").await;
    let loading_ledgers: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM currency_ledger WHERE match_id = $1) + \
         (SELECT count(*) FROM progression_ledger WHERE match_id = $1)",
    )
    .bind(loading_started.match_id())
    .fetch_one(&pool)
    .await
    .expect("loading deadline ledgers");
    assert_eq!(loading_ledgers, 0);
    assert_metric(
        &metrics,
        "pangya_game_matches_active{mode=\"stroke_two\"} 0",
    )
    .await;
    shutdown.cancel();
    task.await
        .expect("loading deadline join")
        .expect("loading deadline service");

    // The active participant loses on a turn deadline and the other receives one reward pair.
    let metrics = Arc::new(M2Metrics::default());
    let service = stroke_service_with_deadlines(
        pool.clone(),
        limits.clone(),
        metrics.clone(),
        Duration::from_secs(2),
        Duration::from_millis(750),
        Duration::from_secs(3),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut turn_owner, mut turn_peer, turn_started, owner_connection, peer_connection) =
        start_stroke_loading_pair(&pool, address, "DTurn").await;
    assert_eq!(
        enter_stroke_playing(&mut turn_owner, &mut turn_peer, &turn_started).await,
        owner_connection
    );
    let mut turn_standings = None;
    for client in [&mut turn_owner, &mut turn_peer] {
        assert_eq!(
            receive_typed::<StrokePhase>(&mut client.stream, client.key).await,
            StrokePhase::new(turn_started.match_id(), StrokePhaseKind::ResultsPending)
        );
        let standings = receive_typed::<StrokeStandings>(&mut client.stream, client.key).await;
        if let Some(expected) = &turn_standings {
            assert_eq!(&standings, expected);
        } else {
            turn_standings = Some(standings);
        }
        let _: StrokeBalanceUpdate = receive_typed(&mut client.stream, client.key).await;
        assert_eq!(
            receive_typed::<StrokePhase>(&mut client.stream, client.key).await,
            StrokePhase::new(turn_started.match_id(), StrokePhaseKind::Finished)
        );
    }
    let entries = turn_standings.expect("turn standings");
    assert_eq!(entries.entries()[0].connection_id(), peer_connection);
    assert_eq!(
        entries.entries()[0].completion(),
        StrokeCompletion::WinnerByForfeit
    );
    assert_eq!(
        (
            entries.entries()[0].pang(),
            entries.entries()[0].experience()
        ),
        (10, 5)
    );
    assert_eq!(entries.entries()[1].connection_id(), owner_connection);
    assert_eq!(
        entries.entries()[1].completion(),
        StrokeCompletion::TurnTimeout
    );
    assert_eq!(
        (
            entries.entries()[1].pang(),
            entries.entries()[1].experience()
        ),
        (0, 0)
    );
    assert_stroke_match_status(&pool, turn_started.match_id(), "committed", "committed").await;
    let turn_ledgers: Vec<(String, i64)> = sqlx::query_as(
        "SELECT 'currency', count(*) FROM currency_ledger WHERE match_id = $1 \
         UNION ALL SELECT 'progression', count(*) FROM progression_ledger WHERE match_id = $1 \
         ORDER BY 1",
    )
    .bind(turn_started.match_id())
    .fetch_all(&pool)
    .await
    .expect("turn deadline ledgers");
    assert_eq!(
        turn_ledgers,
        vec![("currency".to_owned(), 1), ("progression".to_owned(), 1)]
    );
    assert_metric(
        &metrics,
        "pangya_game_matches_active{mode=\"stroke_two\"} 0",
    )
    .await;
    shutdown.cancel();
    task.await
        .expect("turn deadline join")
        .expect("turn deadline service");

    // An exact turn/game tie is actor-defined to choose the whole-game cap; both unfinished
    // participants complete as GameTimeout and the aggregate is atomically committed once.
    let metrics = Arc::new(M2Metrics::default());
    let service = stroke_service_with_deadlines(
        pool.clone(),
        limits,
        metrics.clone(),
        Duration::from_secs(2),
        Duration::from_millis(750),
        Duration::from_millis(750),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut game_owner, mut game_peer, game_started, _, _) =
        start_stroke_loading_pair(&pool, address, "DGame").await;
    let _active = enter_stroke_playing(&mut game_owner, &mut game_peer, &game_started).await;
    let mut game_standings = None;
    for client in [&mut game_owner, &mut game_peer] {
        assert_eq!(
            receive_typed::<StrokePhase>(&mut client.stream, client.key).await,
            StrokePhase::new(game_started.match_id(), StrokePhaseKind::ResultsPending)
        );
        let standings = receive_typed::<StrokeStandings>(&mut client.stream, client.key).await;
        if let Some(expected) = &game_standings {
            assert_eq!(&standings, expected);
        } else {
            game_standings = Some(standings);
        }
        let _: StrokeBalanceUpdate = receive_typed(&mut client.stream, client.key).await;
        assert_eq!(
            receive_typed::<StrokePhase>(&mut client.stream, client.key).await,
            StrokePhase::new(game_started.match_id(), StrokePhaseKind::Finished)
        );
    }
    assert!(
        game_standings
            .expect("game standings")
            .entries()
            .iter()
            .all(|entry| entry.completion() == StrokeCompletion::GameTimeout)
    );
    assert_stroke_match_status(&pool, game_started.match_id(), "committed", "committed").await;
    let game_ledgers: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM currency_ledger WHERE match_id = $1) + \
         (SELECT count(*) FROM progression_ledger WHERE match_id = $1)",
    )
    .bind(game_started.match_id())
    .fetch_one(&pool)
    .await
    .expect("game deadline ledgers");
    assert_eq!(game_ledgers, 0);
    assert_metric(
        &metrics,
        "pangya_game_matches_active{mode=\"stroke_two\"} 0",
    )
    .await;
    shutdown.cancel();
    task.await
        .expect("game deadline join")
        .expect("game deadline service");
}

async fn run_m6_shutdown_close_race(pool: &PgPool, suffix: &str, owner_closes_first: bool) {
    let metrics = Arc::new(M2Metrics::default());
    let service = stroke_service(
        pool.clone(),
        GameRuntimeLimits {
            global_connections: 4,
            connections_per_source: 4,
            auth_per_window: 20,
            packets_per_window: 200,
            room_commands_per_window: 100,
            outbound_room_event_capacity: 16,
            ..GameRuntimeLimits::default()
        },
        metrics.clone(),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut owner, mut peer, started, _, _) =
        start_stroke_loading_pair(pool, address, suffix).await;
    let _active = enter_stroke_playing(&mut owner, &mut peer, &started).await;
    if owner_closes_first {
        drop(owner);
        shutdown.cancel();
        drop(peer);
    } else {
        drop(peer);
        shutdown.cancel();
        drop(owner);
    }
    let service_result = tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .expect("bounded M6 shutdown race")
        .expect("M6 shutdown race join");

    let terminal: (String, i64, i64, Option<String>) = sqlx::query_as(
        "SELECT m.status, \
         (SELECT count(*) FROM match_audit_events WHERE match_id = m.id AND event = 'aborted'), \
         (SELECT count(*) FROM match_audit_events WHERE match_id = m.id AND event = 'committed'), \
         (SELECT reason FROM match_audit_events WHERE match_id = m.id AND event = 'aborted') \
         FROM matches m WHERE m.id = $1",
    )
    .bind(started.match_id())
    .fetch_one(pool)
    .await
    .expect("shutdown terminal authority");
    assert_eq!(service_result, Ok(()), "terminal at failure: {terminal:?}");
    assert_eq!(
        terminal,
        ("aborted".to_owned(), 1, 0, Some("shutdown".to_owned()))
    );
    let rewards: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM currency_ledger WHERE match_id = $1) + \
         (SELECT count(*) FROM progression_ledger WHERE match_id = $1)",
    )
    .bind(started.match_id())
    .fetch_one(pool)
    .await
    .expect("shutdown has no ledgers");
    assert_eq!(rewards, 0);
    type AbortedPlayerRow = (Option<String>, Option<i16>, Option<i64>, Option<i64>);
    let terminal_players: Vec<AbortedPlayerRow> = sqlx::query_as(
        "SELECT completion, place, pang_reward, experience_reward FROM match_players \
         WHERE match_id = $1 ORDER BY participant_order",
    )
    .bind(started.match_id())
    .fetch_all(pool)
    .await
    .expect("shutdown player rows");
    assert_eq!(
        terminal_players,
        vec![(None, None, None, None), (None, None, None, None)]
    );
    let incomplete: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM matches WHERE id = $1 AND status IN ('begun', 'loading', 'in_game')",
    )
    .bind(started.match_id())
    .fetch_one(pool)
    .await
    .expect("startup recovery not needed");
    assert_eq!(incomplete, 0);
    assert_eq!(
        metric_sample(
            &metrics.render(),
            "pangya_game_matches_active{mode=\"stroke_two\"}",
        ),
        Some(0.0)
    );
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_m6_shutdown_cancellation_beats_double_socket_close_in_either_order(pool: PgPool) {
    run_m6_shutdown_close_race(&pool, "SOwn", true).await;
    run_m6_shutdown_close_race(&pool, "SPeer", false).await;
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_m6_shutdown_replacement_retains_the_only_cleanup_claim(pool: PgPool) {
    let metrics = Arc::new(M2Metrics::default());
    let repository = Arc::new(BlockingStrokeCommitRepository::new(pool.clone()));
    let catalog = m5_catalog();
    let course = catalog
        .course_plan(CourseId::new(1).expect("course ID"), 1, 0)
        .expect("one-hole course");
    let service = Arc::new(
        GameService::new(
            Arc::clone(&repository),
            catalog.clone(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    global_connections: 4,
                    connections_per_source: 4,
                    auth_per_window: 20,
                    packets_per_window: 200,
                    room_commands_per_window: 100,
                    outbound_room_event_capacity: 16,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: Some(StrokeRuntimeConfig {
                    course,
                    catalog_fingerprint: catalog.fingerprint(),
                    loading_timeout: Duration::from_secs(30),
                    turn_timeout: Duration::from_secs(30),
                    game_timeout: Duration::from_secs(120),
                    commit_timeout: Duration::from_secs(2),
                    max_strokes: 10,
                    startup_recovery_limit: IncompleteMatchAbortLimit::new(100)
                        .expect("recovery limit"),
                    shot_packets_per_window: 120,
                }),
                economy: None,
                login_bonus: None,
                retail_bootstrap: false,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            metrics.clone(),
        )
        .expect("stroke game"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (owner, peer, started, _, _) = start_stroke_loading_pair(&pool, address, "SClaim").await;
    let (mut owner, mut peer) = (owner, peer);
    let _active = enter_stroke_playing(&mut owner, &mut peer, &started).await;

    drop(owner);
    tokio::time::timeout(Duration::from_secs(2), repository.commit_started.notified())
        .await
        .expect("first disconnect claimed settlement and entered persistence");
    shutdown.cancel();
    drop(peer);

    let service_result = tokio::time::timeout(Duration::from_secs(3), task)
        .await
        .expect("bounded deterministic shutdown claim race")
        .expect("deterministic shutdown join");
    assert_eq!(service_result, Ok(()));
    assert_eq!(repository.commit_calls.load(Ordering::Relaxed), 1);
    assert_eq!(repository.abort_calls.load(Ordering::Relaxed), 1);

    let terminal: (String, i64, i64, Option<String>) = sqlx::query_as(
        "SELECT m.status, \
         (SELECT count(*) FROM match_audit_events WHERE match_id = m.id AND event = 'aborted'), \
         (SELECT count(*) FROM match_audit_events WHERE match_id = m.id AND event = 'committed'), \
         (SELECT reason FROM match_audit_events WHERE match_id = m.id AND event = 'aborted') \
         FROM matches m WHERE m.id = $1",
    )
    .bind(started.match_id())
    .fetch_one(&pool)
    .await
    .expect("single abort and acknowledgement");
    assert_eq!(
        terminal,
        ("aborted".to_owned(), 1, 0, Some("shutdown".to_owned()))
    );
    let ledgers: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM currency_ledger WHERE match_id = $1) + \
         (SELECT count(*) FROM progression_ledger WHERE match_id = $1)",
    )
    .bind(started.match_id())
    .fetch_one(&pool)
    .await
    .expect("shutdown ledgers");
    assert_eq!(ledgers, 0);
    assert_eq!(
        metric_sample(
            &metrics.render(),
            "pangya_game_matches_active{mode=\"stroke_two\"}",
        ),
        Some(0.0)
    );
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_m6_disconnect_and_nonactive_giveup_persist_once_and_return_to_room(pool: PgPool) {
    let metrics = Arc::new(M2Metrics::default());
    let service = stroke_service(
        pool.clone(),
        GameRuntimeLimits {
            global_connections: 8,
            connections_per_source: 8,
            auth_per_window: 40,
            packets_per_window: 300,
            room_commands_per_window: 150,
            outbound_room_event_capacity: 16,
            ..GameRuntimeLimits::default()
        },
        metrics.clone(),
    );
    let (address, shutdown, task) = start_service(service).await;

    let (loading_owner, mut loading_peer, loading_started, _, _) =
        start_stroke_loading_pair(&pool, address, "Load").await;
    drop(loading_owner);
    let loading_room =
        receive_typed::<RoomStateResponse>(&mut loading_peer.stream, loading_peer.key).await;
    assert_eq!(loading_room.room.members().len(), 1);
    assert_eq!(
        loading_room.room.members()[0].account_id(),
        loading_peer.account_id
    );
    assert_eq!(
        receive_typed::<StrokeMatchAborted>(&mut loading_peer.stream, loading_peer.key).await,
        StrokeMatchAborted::new(
            loading_started.match_id(),
            StrokeAbortReason::LoadingDisconnect,
        )
    );
    send_typed(
        &mut loading_peer.stream,
        loading_peer.key,
        44,
        &RoomStateRequest,
    )
    .await;
    assert_eq!(
        receive_typed::<RoomStateResponse>(&mut loading_peer.stream, loading_peer.key).await,
        loading_room
    );
    let loading_audit: Vec<(String, Option<String>)> = sqlx::query_as(
        "SELECT event, reason FROM match_audit_events WHERE match_id = $1 ORDER BY id",
    )
    .bind(loading_started.match_id())
    .fetch_all(&pool)
    .await
    .expect("loading disconnect audit");
    assert_eq!(
        loading_audit,
        vec![
            ("started".to_owned(), None),
            ("aborted".to_owned(), Some("disconnect".to_owned())),
        ]
    );
    let loading_rewards: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM currency_ledger WHERE match_id = $1) + \
         (SELECT count(*) FROM progression_ledger WHERE match_id = $1)",
    )
    .bind(loading_started.match_id())
    .fetch_one(&pool)
    .await
    .expect("loading disconnect no rewards");
    assert_eq!(loading_rewards, 0);

    let (playing_owner, mut playing_peer, playing_started, owner_connection, peer_connection) =
        start_stroke_loading_pair(&pool, address, "Play").await;
    for client in [&mut playing_peer] {
        send_typed(
            &mut client.stream,
            client.key,
            45,
            &StrokeLoadingComplete::new(100).expect("load"),
        )
        .await;
        assert_eq!(
            receive_typed::<StrokeCommandResult>(&mut client.stream, client.key).await,
            StrokeCommandResult::new(StrokeCommand::Load, StrokeCommandOutcome::Success)
        );
    }
    let mut playing_owner = playing_owner;
    send_typed(
        &mut playing_owner.stream,
        playing_owner.key,
        46,
        &StrokeLoadingComplete::new(100).expect("load"),
    )
    .await;
    assert_eq!(
        receive_typed::<StrokeCommandResult>(&mut playing_owner.stream, playing_owner.key).await,
        StrokeCommandResult::new(StrokeCommand::Load, StrokeCommandOutcome::Success)
    );
    for client in [&mut playing_owner, &mut playing_peer] {
        assert_eq!(
            receive_typed::<StrokePhase>(&mut client.stream, client.key).await,
            StrokePhase::new(playing_started.match_id(), StrokePhaseKind::Playing)
        );
        assert_eq!(
            receive_typed::<StrokeTurnStarted>(&mut client.stream, client.key)
                .await
                .active_connection_id(),
            owner_connection
        );
    }
    let playing_owner_account = playing_owner.account_id;
    drop(playing_owner);
    assert_eq!(
        receive_typed::<StrokePhase>(&mut playing_peer.stream, playing_peer.key).await,
        StrokePhase::new(playing_started.match_id(), StrokePhaseKind::ResultsPending)
    );
    let playing_room =
        receive_typed::<RoomStateResponse>(&mut playing_peer.stream, playing_peer.key).await;
    assert_eq!(playing_room.room.members().len(), 1);
    let standings =
        receive_typed::<StrokeStandings>(&mut playing_peer.stream, playing_peer.key).await;
    assert_eq!(standings.match_id(), playing_started.match_id());
    let entries = standings.entries();
    assert_eq!(entries[0].connection_id(), peer_connection);
    assert_eq!(entries[0].completion(), StrokeCompletion::WinnerByForfeit);
    assert_eq!((entries[0].pang(), entries[0].experience()), (10, 5));
    assert_eq!(entries[1].connection_id(), owner_connection);
    assert_eq!(entries[1].completion(), StrokeCompletion::Disconnect);
    assert_eq!((entries[1].pang(), entries[1].experience()), (0, 0));
    assert_eq!(
        receive_typed::<StrokeBalanceUpdate>(&mut playing_peer.stream, playing_peer.key).await,
        StrokeBalanceUpdate::new(10, 5)
    );
    assert_eq!(
        receive_typed::<StrokePhase>(&mut playing_peer.stream, playing_peer.key).await,
        StrokePhase::new(playing_started.match_id(), StrokePhaseKind::Finished)
    );
    send_typed(
        &mut playing_peer.stream,
        playing_peer.key,
        47,
        &RoomStateRequest,
    )
    .await;
    assert_eq!(
        receive_typed::<RoomStateResponse>(&mut playing_peer.stream, playing_peer.key).await,
        playing_room
    );
    let persisted: Vec<(i64, String, i64, i64)> = sqlx::query_as(
        "SELECT account_id, completion, pang_reward, experience_reward FROM match_players \
         WHERE match_id = $1 ORDER BY participant_order",
    )
    .bind(playing_started.match_id())
    .fetch_all(&pool)
    .await
    .expect("disconnect settlement");
    assert_eq!(
        persisted,
        vec![
            (playing_owner_account.get(), "disconnect".to_owned(), 0, 0),
            (
                playing_peer.account_id.get(),
                "winner_by_forfeit".to_owned(),
                10,
                5,
            ),
        ],
        "participant account authority is persisted exactly once"
    );
    let loser_ledgers: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM currency_ledger WHERE match_id = $1 AND account_id = $2) + \
         (SELECT count(*) FROM progression_ledger WHERE match_id = $1 AND account_id = $2)",
    )
    .bind(playing_started.match_id())
    .bind(playing_owner_account.get())
    .fetch_one(&pool)
    .await
    .expect("disconnect loser no ledgers");
    assert_eq!(loser_ledgers, 0);

    let (mut give_owner, mut give_peer, give_started, give_owner_connection, give_peer_connection) =
        start_stroke_loading_pair(&pool, address, "Give").await;
    send_typed(
        &mut give_peer.stream,
        give_peer.key,
        48,
        &StrokeLoadingComplete::new(100).expect("load"),
    )
    .await;
    assert_eq!(
        receive_typed::<StrokeCommandResult>(&mut give_peer.stream, give_peer.key).await,
        StrokeCommandResult::new(StrokeCommand::Load, StrokeCommandOutcome::Success)
    );
    send_typed(
        &mut give_owner.stream,
        give_owner.key,
        49,
        &StrokeLoadingComplete::new(100).expect("load"),
    )
    .await;
    assert_eq!(
        receive_typed::<StrokeCommandResult>(&mut give_owner.stream, give_owner.key).await,
        StrokeCommandResult::new(StrokeCommand::Load, StrokeCommandOutcome::Success)
    );
    for client in [&mut give_owner, &mut give_peer] {
        assert_eq!(
            receive_typed::<StrokePhase>(&mut client.stream, client.key).await,
            StrokePhase::new(give_started.match_id(), StrokePhaseKind::Playing)
        );
        assert_eq!(
            receive_typed::<StrokeTurnStarted>(&mut client.stream, client.key)
                .await
                .active_connection_id(),
            give_owner_connection
        );
    }
    send_typed(&mut give_peer.stream, give_peer.key, 50, &StrokeGiveUp).await;
    assert_eq!(
        receive_typed::<StrokeCommandResult>(&mut give_peer.stream, give_peer.key).await,
        StrokeCommandResult::new(StrokeCommand::GiveUp, StrokeCommandOutcome::Success)
    );
    // The owner is the deterministic persistence coordinator. Dropping it immediately after the
    // terminal command response exercises transfer of an already-enqueued settlement event to
    // the surviving encrypted TCP connection; the peer must still receive the terminal result.
    let give_owner_account = give_owner.account_id;
    drop(give_owner);
    for client in [&mut give_peer] {
        let own_balance = StrokeBalanceUpdate::new(0, 0);
        assert_eq!(
            receive_typed::<StrokePhase>(&mut client.stream, client.key).await,
            StrokePhase::new(give_started.match_id(), StrokePhaseKind::ResultsPending)
        );
        let standings = receive_typed::<StrokeStandings>(&mut client.stream, client.key).await;
        assert_eq!(
            standings.entries()[0].connection_id(),
            give_owner_connection
        );
        assert_eq!(
            standings.entries()[0].completion(),
            StrokeCompletion::WinnerByForfeit
        );
        assert_eq!(standings.entries()[1].connection_id(), give_peer_connection);
        assert_eq!(
            standings.entries()[1].completion(),
            StrokeCompletion::GiveUp
        );
        assert_eq!(
            receive_typed::<StrokeBalanceUpdate>(&mut client.stream, client.key).await,
            own_balance
        );
        assert_eq!(
            receive_typed::<StrokePhase>(&mut client.stream, client.key).await,
            StrokePhase::new(give_started.match_id(), StrokePhaseKind::Finished)
        );
    }
    let give_players: Vec<(i64, i16, String, i64, i64)> = sqlx::query_as(
        "SELECT account_id, place, completion, pang_reward, experience_reward \
         FROM match_players WHERE match_id = $1 ORDER BY participant_order",
    )
    .bind(give_started.match_id())
    .fetch_all(&pool)
    .await
    .expect("give-up exact players");
    assert_eq!(
        give_players,
        vec![
            (
                give_owner_account.get(),
                1,
                "winner_by_forfeit".to_owned(),
                10,
                5,
            ),
            (give_peer.account_id.get(), 2, "give_up".to_owned(), 0, 0),
        ]
    );
    let give_currency: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT account_id, delta FROM currency_ledger WHERE match_id = $1 ORDER BY account_id",
    )
    .bind(give_started.match_id())
    .fetch_all(&pool)
    .await
    .expect("give-up currency ledger");
    let give_progression: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT account_id, delta FROM progression_ledger WHERE match_id = $1 ORDER BY account_id",
    )
    .bind(give_started.match_id())
    .fetch_all(&pool)
    .await
    .expect("give-up progression ledger");
    assert_eq!(give_currency, vec![(give_owner_account.get(), 10)]);
    assert_eq!(give_progression, vec![(give_owner_account.get(), 5)]);

    let rendered = metrics.render();
    assert!(rendered.contains(
        "pangya_game_commit_outcomes_total{mode=\"stroke_two\",outcome=\"committed\"} 2"
    ));
    assert!(rendered.contains(
        "pangya_game_commit_outcomes_total{mode=\"stroke_two\",outcome=\"idempotent\"} 0"
    ));
    assert!(rendered.contains("pangya_game_matches_active{mode=\"stroke_two\"} 0"));
    let _live = connect_m4(&pool, address, "M6StillLive").await;
    shutdown.cancel();
    assert!(task.await.expect("disconnect join").is_ok());
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_m6_encrypted_tcp_two_player_turns_and_atomic_settlement(pool: PgPool) {
    let metrics = Arc::new(M2Metrics::default());
    let service = stroke_service(
        pool.clone(),
        GameRuntimeLimits {
            global_connections: 4,
            connections_per_source: 4,
            auth_per_window: 20,
            packets_per_window: 200,
            room_commands_per_window: 100,
            outbound_room_event_capacity: 16,
            ..GameRuntimeLimits::default()
        },
        metrics.clone(),
    );
    let (address, shutdown, task) = start_service(service).await;
    let mut owner = connect_m4(&pool, address, "M6Owner").await;
    let mut peer = connect_m4(&pool, address, "M6Peer").await;
    sqlx::query("UPDATE profiles SET pang = 100, experience = 50 WHERE account_id = $1")
        .bind(peer.account_id.get())
        .execute(&pool)
        .await
        .expect("distinct peer starting projection");

    send_typed(
        &mut owner.stream,
        owner.key,
        3,
        &RoomCreateRequest {
            name: RoomName::parse("M6 Stroke").expect("room"),
            password: None,
            settings: RoomSettings::new(2).expect("settings"),
        },
    )
    .await;
    receive_result(
        &mut owner.stream,
        owner.key,
        RoomCommand::Create,
        RoomCommandResult::Success,
    )
    .await;
    let owner_state = receive_typed::<RoomStateResponse>(&mut owner.stream, owner.key).await;
    let room_id = owner_state.room.summary().id();
    let owner_connection = owner_state.room.members()[0].connection_id().get();

    send_typed(
        &mut peer.stream,
        peer.key,
        4,
        &RoomJoinRequest {
            room_id,
            password: None,
        },
    )
    .await;
    receive_result(
        &mut peer.stream,
        peer.key,
        RoomCommand::Join,
        RoomCommandResult::Success,
    )
    .await;
    let joined = receive_typed::<RoomStateResponse>(&mut peer.stream, peer.key).await;
    let peer_connection = joined.room.members()[1].connection_id().get();
    let _: RoomStateResponse = receive_typed(&mut owner.stream, owner.key).await;
    let _: RoomStateResponse = receive_typed(&mut peer.stream, peer.key).await;

    send_typed(
        &mut owner.stream,
        owner.key,
        5,
        &RoomReadyRequest { ready: true },
    )
    .await;
    receive_result(
        &mut owner.stream,
        owner.key,
        RoomCommand::Ready,
        RoomCommandResult::Success,
    )
    .await;
    let _: RoomStateResponse = receive_typed(&mut owner.stream, owner.key).await;
    let _: RoomStateResponse = receive_typed(&mut owner.stream, owner.key).await;
    let _: RoomStateResponse = receive_typed(&mut peer.stream, peer.key).await;
    send_typed(
        &mut peer.stream,
        peer.key,
        6,
        &RoomReadyRequest { ready: true },
    )
    .await;
    receive_result(
        &mut peer.stream,
        peer.key,
        RoomCommand::Ready,
        RoomCommandResult::Success,
    )
    .await;
    let _: RoomStateResponse = receive_typed(&mut peer.stream, peer.key).await;
    let _: RoomStateResponse = receive_typed(&mut owner.stream, owner.key).await;
    let _: RoomStateResponse = receive_typed(&mut peer.stream, peer.key).await;

    send_typed(&mut owner.stream, owner.key, 7, &StartStrokeTwo).await;
    assert_eq!(
        receive_typed::<StrokeCommandResult>(&mut owner.stream, owner.key).await,
        StrokeCommandResult::new(StrokeCommand::Start, StrokeCommandOutcome::Success)
    );
    let owner_started = receive_typed::<StrokeMatchStarted>(&mut owner.stream, owner.key).await;
    let peer_started = receive_typed::<StrokeMatchStarted>(&mut peer.stream, peer.key).await;
    assert_eq!(owner_started, peer_started);
    assert_eq!(owner_started.course_id(), 1);
    assert_eq!(owner_started.hole(), 1);
    assert_eq!(owner_started.par(), 3);
    assert_eq!(owner_started.load_timeout_ms(), 30_000);
    assert_eq!(owner_started.turn_timeout_ms(), 30_000);
    assert_eq!(owner_started.game_timeout_ms(), 120_000);
    assert_eq!(
        owner_started.participant_connection_ids(),
        [owner_connection, peer_connection]
    );
    assert!(owner_started.seed().iter().any(|byte| *byte != 0));
    let (expected_weather, expected_wind) =
        deterministic_conditions(MatchSeed::new(*owner_started.seed())).expect("conditions");
    assert_eq!(
        owner_started.weather(),
        match expected_weather {
            Weather::Clear => ProtocolWeather::Clear,
            Weather::Cloudy => ProtocolWeather::Cloudy,
            Weather::Rain => ProtocolWeather::Rain,
        }
    );
    assert_eq!(
        owner_started.wind().speed(),
        f32::from(expected_wind.speed_tenths()) / 10.0
    );
    assert_eq!(
        owner_started.wind().angle(),
        f32::from(expected_wind.angle_degrees())
    );
    for client in [&mut owner, &mut peer] {
        assert_eq!(
            receive_typed::<StrokePhase>(&mut client.stream, client.key).await,
            StrokePhase::new(owner_started.match_id(), StrokePhaseKind::Loading)
        );
    }
    // Stroke start transitions both connections into InStrokeLoading.
    let exception_salt = exercise_exception_reports(&mut owner.stream, owner.key, 20).await;

    send_typed(
        &mut peer.stream,
        peer.key,
        8,
        &StrokeLoadingComplete::new(100).expect("load"),
    )
    .await;
    assert_eq!(
        receive_typed::<StrokeCommandResult>(&mut peer.stream, peer.key).await,
        StrokeCommandResult::new(StrokeCommand::Load, StrokeCommandOutcome::Success)
    );
    send_typed(
        &mut owner.stream,
        owner.key,
        9,
        &StrokeLoadingComplete::new(100).expect("load"),
    )
    .await;
    assert_eq!(
        receive_typed::<StrokeCommandResult>(&mut owner.stream, owner.key).await,
        StrokeCommandResult::new(StrokeCommand::Load, StrokeCommandOutcome::Success)
    );
    for client in [&mut owner, &mut peer] {
        assert_eq!(
            receive_typed::<StrokePhase>(&mut client.stream, client.key).await,
            StrokePhase::new(owner_started.match_id(), StrokePhaseKind::Playing)
        );
        let turn = receive_typed::<StrokeTurnStarted>(&mut client.stream, client.key).await;
        assert_eq!(
            turn,
            StrokeTurnStarted::new(owner_started.match_id(), 1, owner_connection, 1, 30_000)
                .expect("first turn")
        );
    }
    // The playing phase transitions both connections into InStrokeMatch. A report cannot alter
    // the active turn, produce a reply, or consume a strike in this state.
    let _ = exercise_exception_reports(&mut owner.stream, owner.key, exception_salt).await;

    type PersistenceSnapshot = (String, Vec<(i16, Option<i16>, Option<i16>, Option<String>)>);
    let in_game_snapshot: PersistenceSnapshot = (
        sqlx::query_scalar("SELECT status FROM matches WHERE id = $1")
            .bind(owner_started.match_id())
            .fetch_one(&pool)
            .await
            .expect("in-game status"),
        sqlx::query_as(
            "SELECT participant_order, strokes, place, completion FROM match_players \
             WHERE match_id = $1 ORDER BY participant_order",
        )
        .bind(owner_started.match_id())
        .fetch_all(&pool)
        .await
        .expect("in-game players"),
    );
    assert_eq!(in_game_snapshot.0, "in_game");
    assert_eq!(
        in_game_snapshot.1,
        vec![(0, None, None, None), (1, None, None, None)]
    );

    let peer_action = StrokeShotAction::new(1, 1, 50.0, 0.0, 0.0, 0.0).expect("action");
    send_typed(&mut peer.stream, peer.key, 10, &peer_action).await;
    assert_eq!(
        receive_typed::<StrokeCommandResult>(&mut peer.stream, peer.key).await,
        StrokeCommandResult::new(StrokeCommand::Action, StrokeCommandOutcome::InvalidTurn)
    );

    let owner_action = StrokeShotAction::new(1, 1, 60.0, 0.0, 0.0, 0.0).expect("action");
    send_typed(&mut owner.stream, owner.key, 11, &owner_action).await;
    assert_eq!(
        receive_typed::<StrokeCommandResult>(&mut owner.stream, owner.key).await,
        StrokeCommandResult::new(StrokeCommand::Action, StrokeCommandOutcome::Success)
    );
    for client in [&mut owner, &mut peer] {
        let relay = receive_typed::<StrokeActionRelay>(&mut client.stream, client.key).await;
        assert_eq!(relay.connection_id(), owner_connection);
        assert_eq!(relay.action(), owner_action);
    }
    send_typed(&mut owner.stream, owner.key, 12, &owner_action).await;
    assert_eq!(
        receive_typed::<StrokeCommandResult>(&mut owner.stream, owner.key).await,
        StrokeCommandResult::new(StrokeCommand::Action, StrokeCommandOutcome::Success)
    );
    let owner_result = StrokeShotResult::new(1, 1.0, 0.0, 0.0, Lie::Green, true).expect("result");
    send_typed(&mut owner.stream, owner.key, 13, &owner_result).await;
    assert_eq!(
        receive_typed::<StrokeCommandResult>(&mut owner.stream, owner.key).await,
        StrokeCommandResult::new(StrokeCommand::Result, StrokeCommandOutcome::Success)
    );
    for client in [&mut owner, &mut peer] {
        let relay = receive_typed::<StrokeResultRelay>(&mut client.stream, client.key).await;
        assert_eq!(relay.connection_id(), owner_connection);
        assert_eq!(relay.result(), owner_result);
        let turn = receive_typed::<StrokeTurnStarted>(&mut client.stream, client.key).await;
        assert_eq!(
            turn,
            StrokeTurnStarted::new(owner_started.match_id(), 2, peer_connection, 1, 30_000)
                .expect("second turn")
        );
    }
    let after_shot_snapshot: PersistenceSnapshot = (
        sqlx::query_scalar("SELECT status FROM matches WHERE id = $1")
            .bind(owner_started.match_id())
            .fetch_one(&pool)
            .await
            .expect("post-shot status"),
        sqlx::query_as(
            "SELECT participant_order, strokes, place, completion FROM match_players \
             WHERE match_id = $1 ORDER BY participant_order",
        )
        .bind(owner_started.match_id())
        .fetch_all(&pool)
        .await
        .expect("post-shot players"),
    );
    assert_eq!(after_shot_snapshot, in_game_snapshot);

    send_typed(&mut peer.stream, peer.key, 14, &peer_action).await;
    assert_eq!(
        receive_typed::<StrokeCommandResult>(&mut peer.stream, peer.key).await,
        StrokeCommandResult::new(StrokeCommand::Action, StrokeCommandOutcome::Success)
    );
    for client in [&mut owner, &mut peer] {
        let relay = receive_typed::<StrokeActionRelay>(&mut client.stream, client.key).await;
        assert_eq!(relay.connection_id(), peer_connection);
        assert_eq!(relay.action(), peer_action);
    }
    let peer_result = StrokeShotResult::new(1, 2.0, 0.0, 0.0, Lie::Green, true).expect("result");
    send_typed(&mut peer.stream, peer.key, 15, &peer_result).await;
    assert_eq!(
        receive_typed::<StrokeCommandResult>(&mut peer.stream, peer.key).await,
        StrokeCommandResult::new(StrokeCommand::Result, StrokeCommandOutcome::Success)
    );
    let mut standings = Vec::new();
    let mut balances = Vec::new();
    for client in [&mut owner, &mut peer] {
        let relay = receive_typed::<StrokeResultRelay>(&mut client.stream, client.key).await;
        assert_eq!(relay.connection_id(), peer_connection);
        assert_eq!(relay.result(), peer_result);
        assert_eq!(
            receive_typed::<StrokePhase>(&mut client.stream, client.key).await,
            StrokePhase::new(owner_started.match_id(), StrokePhaseKind::ResultsPending)
        );
        standings.push(receive_typed::<StrokeStandings>(&mut client.stream, client.key).await);
        balances.push(receive_typed::<StrokeBalanceUpdate>(&mut client.stream, client.key).await);
        assert_eq!(
            receive_typed::<StrokePhase>(&mut client.stream, client.key).await,
            StrokePhase::new(owner_started.match_id(), StrokePhaseKind::Finished)
        );
    }
    assert_eq!(standings[0], standings[1]);
    assert_eq!(standings[0].match_id(), owner_started.match_id());
    let entries = standings[0].entries();
    assert_eq!(entries[0].connection_id(), owner_connection);
    assert_eq!(entries[0].place(), 1);
    assert_eq!(entries[0].completion(), StrokeCompletion::Holed);
    assert_eq!(entries[0].strokes(), 1);
    assert_eq!(entries[0].score(), Some(-2));
    assert_eq!((entries[0].pang(), entries[0].experience()), (14, 5));
    assert_eq!(entries[1].connection_id(), peer_connection);
    assert_eq!(entries[1].place(), 2);
    assert_eq!(entries[1].completion(), StrokeCompletion::Holed);
    assert_eq!(entries[1].strokes(), 1);
    assert_eq!(entries[1].score(), Some(-2));
    assert_eq!((entries[1].pang(), entries[1].experience()), (14, 5));
    assert_ne!(entries[0].player_result_id(), entries[1].player_result_id());
    assert_ne!(entries[0].player_result_id(), owner_started.match_id());
    assert_ne!(entries[1].player_result_id(), owner_started.match_id());
    assert_eq!(balances[0], StrokeBalanceUpdate::new(14, 5));
    assert_eq!(balances[1], StrokeBalanceUpdate::new(114, 55));
    assert_ne!(balances[0], balances[1]);
    // Synthetic M6 settlement ends with Finished; no retail room-projection census follows.
    assert_no_synthetic_projection_refresh(&mut owner.stream, owner.key).await;
    assert_no_synthetic_projection_refresh(&mut peer.stream, peer.key).await;

    let (matches, players, ledgers, records): (i64, i64, i64, i64) = tokio::try_join!(
        sqlx::query_scalar("SELECT count(*) FROM matches WHERE mode = 'stroke_two' AND status = 'committed'").fetch_one(&pool),
        sqlx::query_scalar("SELECT count(*) FROM match_players mp JOIN matches m ON m.id = mp.match_id WHERE m.mode = 'stroke_two' AND m.status = 'committed'").fetch_one(&pool),
        sqlx::query_scalar("SELECT (SELECT count(*) FROM currency_ledger WHERE reason = 'stroke-two-v1') + (SELECT count(*) FROM progression_ledger WHERE reason = 'stroke-two-v1')").fetch_one(&pool),
        sqlx::query_scalar("SELECT count(*) FROM course_records WHERE mode = 'stroke_two'").fetch_one(&pool),
    )
    .expect("M6 persisted counts");
    assert_eq!((matches, players, ledgers, records), (1, 2, 4, 2));
    type PlayerRow = (
        i16,
        i64,
        uuid::Uuid,
        i16,
        String,
        i16,
        i16,
        bool,
        i64,
        i64,
        i64,
        i64,
    );
    let persisted_players: Vec<PlayerRow> = sqlx::query_as(
        "SELECT participant_order, account_id, player_result_key, place, completion, strokes, \
         score, quit, pang_reward, experience_reward, pang_balance_after, \
         experience_balance_after FROM match_players WHERE match_id = $1 \
         ORDER BY participant_order",
    )
    .bind(owner_started.match_id())
    .fetch_all(&pool)
    .await
    .expect("exact match players");
    assert_eq!(
        persisted_players,
        vec![
            (
                0,
                owner.account_id.get(),
                entries[0].player_result_id(),
                1,
                "holed".to_owned(),
                1,
                -2,
                false,
                14,
                5,
                14,
                5,
            ),
            (
                1,
                peer.account_id.get(),
                entries[1].player_result_id(),
                2,
                "holed".to_owned(),
                1,
                -2,
                false,
                14,
                5,
                114,
                55,
            ),
        ]
    );
    let currency: Vec<(i64, uuid::Uuid, i64, i64)> = sqlx::query_as(
        "SELECT account_id, idempotency_key, delta, balance_after FROM currency_ledger \
         WHERE match_id = $1 ORDER BY account_id",
    )
    .bind(owner_started.match_id())
    .fetch_all(&pool)
    .await
    .expect("currency authority");
    assert_eq!(
        currency,
        vec![
            (
                owner.account_id.get(),
                entries[0].player_result_id(),
                14,
                14
            ),
            (
                peer.account_id.get(),
                entries[1].player_result_id(),
                14,
                114
            ),
        ]
    );
    let progression: Vec<(i64, uuid::Uuid, i64, i64)> = sqlx::query_as(
        "SELECT account_id, idempotency_key, delta, balance_after FROM progression_ledger \
         WHERE match_id = $1 ORDER BY account_id",
    )
    .bind(owner_started.match_id())
    .fetch_all(&pool)
    .await
    .expect("progression authority");
    assert_eq!(
        progression,
        vec![
            (owner.account_id.get(), entries[0].player_result_id(), 5, 5),
            (peer.account_id.get(), entries[1].player_result_id(), 5, 55),
        ]
    );
    let audit: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT event, outcome, reason FROM match_audit_events WHERE match_id = $1 \
         ORDER BY id",
    )
    .bind(owner_started.match_id())
    .fetch_all(&pool)
    .await
    .expect("audit rows");
    assert_eq!(
        audit,
        vec![
            ("started".to_owned(), "success".to_owned(), None),
            ("committed".to_owned(), "success".to_owned(), None),
        ]
    );
    let records: Vec<(i64, i16, i16, i64, uuid::Uuid, uuid::Uuid)> = sqlx::query_as(
        "SELECT account_id, best_score, best_strokes, rounds_completed, best_match_id, \
         best_player_result_key FROM course_records WHERE mode = 'stroke_two' \
         ORDER BY account_id",
    )
    .fetch_all(&pool)
    .await
    .expect("record authority");
    assert_eq!(
        records,
        vec![
            (
                owner.account_id.get(),
                -2,
                1,
                1,
                owner_started.match_id(),
                entries[0].player_result_id(),
            ),
            (
                peer.account_id.get(),
                -2,
                1,
                1,
                owner_started.match_id(),
                entries[1].player_result_id(),
            ),
        ]
    );
    let rendered = metrics.render();
    assert!(rendered.contains("pangya_game_matches_active{mode=\"stroke_two\"} 0"));
    assert!(rendered.contains("mode=\"stroke_two\",outcome=\"out_of_turn\"} 1"));
    assert!(rendered.contains("mode=\"stroke_two\",outcome=\"duplicate\"} 1"));
    for action in ["disconnected", "ignored", "captured", "strike_limit"] {
        assert_eq!(
            metric_sample(
                &rendered,
                &format!("pangya_game_unknown_opcode_actions_total{{action=\"{action}\"}}"),
            ),
            Some(0.0),
            "client reports are not unknown opcodes",
        );
    }
    for forbidden in ["match_id=", "result_key=", "seed=", "balance=", "x="] {
        assert!(!rendered.contains(forbidden));
    }
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());

    let persisted_owner: (i64, i64) =
        sqlx::query_as("SELECT pang, experience FROM profiles WHERE account_id = $1")
            .bind(owner.account_id.get())
            .fetch_one(&pool)
            .await
            .expect("owner balances");
    assert_eq!(
        (
            u64::try_from(persisted_owner.0).expect("pang"),
            u64::try_from(persisted_owner.1).expect("experience")
        ),
        (balances[0].pang(), balances[0].experience())
    );

    let restart = stroke_service(
        pool.clone(),
        GameRuntimeLimits::default(),
        Arc::new(M2Metrics::default()),
    );
    let (restart_address, restart_shutdown, restart_task) = start_service(restart).await;
    let token = issue_token(
        &pool,
        owner.account_id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut restarted, restart_key) = connect_game(restart_address).await;
    send_packet(
        &mut restarted,
        restart_key,
        16,
        2,
        &auth_payload(owner.account_id.get(), &token),
    )
    .await;
    let projection = read_player_info(&mut restarted, restart_key).await;
    assert_eq!(
        (projection.2, projection.4),
        (balances[0].pang(), balances[0].experience())
    );
    let peer_token =
        issue_token(&pool, peer.account_id, SystemTime::now(), ServiceKind::Game).await;
    let (mut restarted_peer, restarted_peer_key) = connect_game(restart_address).await;
    send_packet(
        &mut restarted_peer,
        restarted_peer_key,
        17,
        2,
        &auth_payload(peer.account_id.get(), &peer_token),
    )
    .await;
    let peer_projection = read_player_info(&mut restarted_peer, restarted_peer_key).await;
    assert_eq!(
        (peer_projection.2, peer_projection.4),
        (balances[1].pang(), balances[1].experience())
    );
    restart_shutdown.cancel();
    assert!(restart_task.await.expect("restart join").is_ok());
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_connection_task_bound_and_shutdown_grace_are_enforced(pool: PgPool) {
    let limits = GameRuntimeLimits {
        global_connections: 2,
        connections_per_source: 2,
        global_accepts_per_window: 10,
        accepts_per_window: 10,
        command_timeout: Duration::from_millis(50),
        shutdown_grace: Duration::from_millis(100),
        ..GameRuntimeLimits::default()
    };
    let (address, shutdown, task, metrics) = start_game(pool, limits).await;
    let (_first, _) = connect_game(address).await;
    let (_second, _) = connect_game(address).await;
    let mut excess = TcpStream::connect(address).await.expect("excess connect");
    assert_closed(&mut excess).await;
    assert_metric(&metrics, "class=\"connection_global\"} 1").await;
    assert_eq!(
        metric_sample(
            &metrics.render(),
            "pangya_connections_active{service=\"game\"}",
        ),
        Some(2.0)
    );
    shutdown.cancel();
    tokio::time::timeout(Duration::from_millis(200), task)
        .await
        .expect("shutdown grace bound")
        .expect("join")
        .expect("serve");
    assert_eq!(
        metric_sample(
            &metrics.render(),
            "pangya_connections_active{service=\"game\"}",
        ),
        Some(0.0)
    );
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_m7_encrypted_economy_is_catalog_priced_idempotent_and_restart_safe(pool: PgPool) {
    let account = create_account(&pool, "EconomyFlow", 1, 0x1000_0000).await;
    sqlx::query("UPDATE profiles SET pang = 5000 WHERE account_id = $1")
        .bind(account.account.id.get())
        .execute(&pool)
        .await
        .expect("fund profile");
    let metrics = Arc::new(M2Metrics::default());
    let (address, shutdown, task) = start_service(economy_service(pool.clone(), metrics)).await;
    let token = issue_token(
        &pool,
        account.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut stream, key) = connect_game(address).await;
    send_packet(
        &mut stream,
        key,
        1,
        2,
        &auth_payload(account.account.id.get(), &token),
    )
    .await;
    read_bootstrap(&mut stream, key, 1).await;
    send_packet(&mut stream, key, 2, 4, &1_u32.to_le_bytes()).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x004e);

    send_typed(&mut stream, key, 3, &ShopPageRequest::new(0)).await;
    let page = receive_typed::<ShopPage>(&mut stream, key).await;
    assert!(
        page.entries()
            .iter()
            .any(|offer| offer.type_id() == 0x1a00_0001 && offer.pang_price() == 25)
    );
    assert!(
        page.entries()
            .iter()
            .any(|offer| offer.type_id() == 0x1000_0001 && offer.pang_price() == 500)
    );

    let purchase_op = uuid::Uuid::new_v4();
    let purchase = PurchaseRequestPacket::new(purchase_op, 0x1a00_0001, 2).expect("purchase");
    send_typed(&mut stream, key, 4, &purchase).await;
    assert_eq!(
        receive_typed::<EconomyCommandResult>(&mut stream, key).await,
        EconomyCommandResult::new(EconomyCommand::Purchase, EconomyOutcome::Success)
    );
    let bought = receive_typed::<PurchaseCommitted>(&mut stream, key).await;
    assert_eq!((bought.quantity_after(), bought.pang_balance()), (2, 4950));
    send_typed(&mut stream, key, 5, &purchase).await;
    assert_eq!(
        receive_typed::<EconomyCommandResult>(&mut stream, key)
            .await
            .outcome(),
        EconomyOutcome::Success
    );
    assert_eq!(
        receive_typed::<PurchaseCommitted>(&mut stream, key).await,
        bought
    );

    for (salt, expected) in [(6, 1), (7, 0)] {
        let consume =
            ConsumeOneRequest::new(uuid::Uuid::new_v4(), bought.inventory_id()).expect("consume");
        send_typed(&mut stream, key, salt, &consume).await;
        assert_eq!(
            receive_typed::<EconomyCommandResult>(&mut stream, key)
                .await
                .outcome(),
            EconomyOutcome::Success
        );
        assert_eq!(
            receive_typed::<InventoryChanged>(&mut stream, key)
                .await
                .quantity_after(),
            expected
        );
    }

    let club_op = uuid::Uuid::new_v4();
    send_typed(
        &mut stream,
        key,
        8,
        &PurchaseRequestPacket::new(club_op, 0x1000_0001, 1).expect("club"),
    )
    .await;
    assert_eq!(
        receive_typed::<EconomyCommandResult>(&mut stream, key)
            .await
            .outcome(),
        EconomyOutcome::Success
    );
    let club = receive_typed::<PurchaseCommitted>(&mut stream, key).await;
    assert_eq!((club.durability(), club.pang_balance()), (Some(100), 4450));
    sqlx::query("UPDATE inventory_items SET durability = 90 WHERE id = $1")
        .bind(i64::try_from(club.inventory_id()).expect("id"))
        .execute(&pool)
        .await
        .expect("synthetic wear");
    send_typed(
        &mut stream,
        key,
        9,
        &RepairRequest::new(uuid::Uuid::new_v4(), club.inventory_id()).expect("repair"),
    )
    .await;
    assert_eq!(
        receive_typed::<EconomyCommandResult>(&mut stream, key)
            .await
            .outcome(),
        EconomyOutcome::Success
    );
    let repaired = receive_typed::<RepairCommitted>(&mut stream, key).await;
    assert_eq!(
        (repaired.durability(), repaired.pang_balance()),
        (100, 4420)
    );

    let character_id: i64 = sqlx::query_scalar("SELECT id FROM characters WHERE account_id=$1")
        .bind(account.account.id.get())
        .fetch_one(&pool)
        .await
        .expect("character");
    send_typed(
        &mut stream,
        key,
        10,
        &EquipRequest::new(
            uuid::Uuid::new_v4(),
            0,
            u64::try_from(character_id).expect("character"),
            Some(club.inventory_id()),
            None,
        )
        .expect("equip"),
    )
    .await;
    assert_eq!(
        receive_typed::<EconomyCommandResult>(&mut stream, key)
            .await
            .outcome(),
        EconomyOutcome::Success
    );
    let equipped = receive_typed::<EquipmentChanged>(&mut stream, key).await;
    assert_eq!(
        (equipped.club_id(), equipped.version()),
        (Some(club.inventory_id()), 1)
    );

    let counts:(i64,i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM economy_operations),(SELECT count(*) FROM shop_currency_ledger),(SELECT count(*) FROM item_ledger),(SELECT count(*) FROM equipment_ledger)").fetch_one(&pool).await.expect("counts");
    assert_eq!(counts, (6, 3, 5, 1));
    let pang: i64 = sqlx::query_scalar("SELECT pang FROM profiles WHERE account_id=$1")
        .bind(account.account.id.get())
        .fetch_one(&pool)
        .await
        .expect("pang");
    assert_eq!(pang, 4420);
    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());

    let (address, shutdown, task) = start_service(economy_service(
        pool.clone(),
        Arc::new(M2Metrics::default()),
    ))
    .await;
    let token = issue_token(
        &pool,
        account.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut restarted, key) = connect_game(address).await;
    send_packet(
        &mut restarted,
        key,
        1,
        2,
        &auth_payload(account.account.id.get(), &token),
    )
    .await;
    let (_, _, projected, _, _) = read_player_info(&mut restarted, key).await;
    assert_eq!(projected, 4420);
    assert_eq!(receive_packet(&mut restarted, key).await.0, 0x0072);
    for _ in 0..1 {
        assert_eq!(receive_packet(&mut restarted, key).await.0, 0x0073);
    }
    assert_eq!(receive_packet(&mut restarted, key).await.0, 0x004d);
    drop(restarted);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_m7_disabled_economy_refuses_each_command_without_closing(pool: PgPool) {
    let account = create_account(&pool, "EconomyOff", 1, 0x1000_0000).await;
    let (address, shutdown, task) = start_service(economy_service_with(
        pool.clone(),
        Arc::new(M2Metrics::default()),
        None,
    ))
    .await;
    let (mut stream, key) = connect_economy_client(&pool, address, account.account.id).await;

    // Every command decodes and is refused explicitly; none of them closes the connection.
    send_typed(&mut stream, key, 3, &ShopPageRequest::new(0)).await;
    assert_eq!(
        receive_typed::<EconomyCommandResult>(&mut stream, key).await,
        EconomyCommandResult::new(EconomyCommand::ShopPage, EconomyOutcome::Disabled)
    );
    send_typed(
        &mut stream,
        key,
        4,
        &PurchaseRequestPacket::new(uuid::Uuid::new_v4(), 0x1a00_0001, 1).expect("purchase"),
    )
    .await;
    assert_eq!(
        receive_typed::<EconomyCommandResult>(&mut stream, key).await,
        EconomyCommandResult::new(EconomyCommand::Purchase, EconomyOutcome::Disabled)
    );
    send_typed(
        &mut stream,
        key,
        5,
        &EquipRequest::new(uuid::Uuid::new_v4(), 0, 1, None, None).expect("equip"),
    )
    .await;
    assert_eq!(
        receive_typed::<EconomyCommandResult>(&mut stream, key).await,
        EconomyCommandResult::new(EconomyCommand::Equip, EconomyOutcome::Disabled)
    );
    send_typed(
        &mut stream,
        key,
        6,
        &ConsumeOneRequest::new(uuid::Uuid::new_v4(), 1).expect("consume"),
    )
    .await;
    assert_eq!(
        receive_typed::<EconomyCommandResult>(&mut stream, key).await,
        EconomyCommandResult::new(EconomyCommand::Consume, EconomyOutcome::Disabled)
    );
    send_typed(
        &mut stream,
        key,
        7,
        &RepairRequest::new(uuid::Uuid::new_v4(), 1).expect("repair"),
    )
    .await;
    assert_eq!(
        receive_typed::<EconomyCommandResult>(&mut stream, key).await,
        EconomyCommandResult::new(EconomyCommand::Repair, EconomyOutcome::Disabled)
    );

    // Nothing was persisted by a disabled economy.
    let operations: i64 = sqlx::query_scalar("SELECT count(*) FROM economy_operations")
        .fetch_one(&pool)
        .await
        .expect("operations");
    assert_eq!(operations, 0);
    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_m7_economy_reports_each_rejection_outcome_without_persisting(pool: PgPool) {
    let account = create_account(&pool, "EconomyReject", 1, 0x1000_0000).await;
    sqlx::query("UPDATE profiles SET pang = 5000 WHERE account_id = $1")
        .bind(account.account.id.get())
        .execute(&pool)
        .await
        .expect("fund profile");
    let metrics = Arc::new(M2Metrics::default());
    // Configure the purchase cap below the protocol's own hard cap of 99 so the runtime
    // policy check is reachable; `PurchaseRequestPacket::new` already refuses to build
    // anything above 99, so the wire type can never carry an over-protocol quantity.
    let (address, shutdown, task) = start_service(economy_service_with(
        pool.clone(),
        metrics.clone(),
        Some(EconomyRuntimeConfig {
            max_purchase_quantity: 50,
            ..default_economy()
        }),
    ))
    .await;
    let (mut stream, key) = connect_economy_client(&pool, address, account.account.id).await;
    let mut salt = 3_u8;

    // The v2 catalog sells exactly four offers, so page 1 is past the only page.
    send_typed(&mut stream, key, salt, &ShopPageRequest::new(1)).await;
    salt += 1;
    assert_eq!(
        receive_typed::<EconomyCommandResult>(&mut stream, key).await,
        EconomyCommandResult::new(EconomyCommand::ShopPage, EconomyOutcome::Invalid)
    );

    // Quantity above the configured cap is refused before any repository work.
    send_typed(
        &mut stream,
        key,
        salt,
        &PurchaseRequestPacket::new(uuid::Uuid::new_v4(), 0x1a00_0001, 51).expect("purchase"),
    )
    .await;
    salt += 1;
    assert_eq!(
        receive_typed::<EconomyCommandResult>(&mut stream, key)
            .await
            .outcome(),
        EconomyOutcome::Invalid
    );

    // 0x1a00_0002 exists in the catalog but is not sold, so it is not a shop offer.
    send_typed(
        &mut stream,
        key,
        salt,
        &PurchaseRequestPacket::new(uuid::Uuid::new_v4(), 0x1a00_0002, 1).expect("purchase"),
    )
    .await;
    salt += 1;
    assert_eq!(
        receive_typed::<EconomyCommandResult>(&mut stream, key)
            .await
            .outcome(),
        EconomyOutcome::Invalid
    );

    // An inventory row the account does not hold.
    send_typed(
        &mut stream,
        key,
        salt,
        &ConsumeOneRequest::new(uuid::Uuid::new_v4(), 999_999).expect("consume"),
    )
    .await;
    salt += 1;
    assert_eq!(
        receive_typed::<EconomyCommandResult>(&mut stream, key)
            .await
            .outcome(),
        EconomyOutcome::NotOwned
    );

    // Buy a consumable so a real inventory row exists for the incompatible-slot check.
    send_typed(
        &mut stream,
        key,
        salt,
        &PurchaseRequestPacket::new(uuid::Uuid::new_v4(), 0x1a00_0001, 1).expect("purchase"),
    )
    .await;
    salt += 1;
    assert_eq!(
        receive_typed::<EconomyCommandResult>(&mut stream, key)
            .await
            .outcome(),
        EconomyOutcome::Success
    );
    let consumable = receive_typed::<PurchaseCommitted>(&mut stream, key).await;

    let character_id: i64 = sqlx::query_scalar("SELECT id FROM characters WHERE account_id=$1")
        .bind(account.account.id.get())
        .fetch_one(&pool)
        .await
        .expect("character");
    let character = u64::try_from(character_id).expect("character id");

    // A consumable is not a club set, so the club slot rejects it on kind.
    send_typed(
        &mut stream,
        key,
        salt,
        &EquipRequest::new(
            uuid::Uuid::new_v4(),
            0,
            character,
            Some(consumable.inventory_id()),
            None,
        )
        .expect("equip"),
    )
    .await;
    salt += 1;
    assert_eq!(
        receive_typed::<EconomyCommandResult>(&mut stream, key)
            .await
            .outcome(),
        EconomyOutcome::Incompatible
    );

    // A stale optimistic version cannot commit an equipment change.
    send_typed(
        &mut stream,
        key,
        salt,
        &EquipRequest::new(uuid::Uuid::new_v4(), 7, character, None, None).expect("equip"),
    )
    .await;
    salt += 1;
    assert_eq!(
        receive_typed::<EconomyCommandResult>(&mut stream, key)
            .await
            .outcome(),
        EconomyOutcome::VersionConflict
    );

    // Replaying one operation id with different parameters is drift, not a replay.
    let reused = uuid::Uuid::new_v4();
    send_typed(
        &mut stream,
        key,
        salt,
        &PurchaseRequestPacket::new(reused, 0x1a00_0001, 2).expect("purchase"),
    )
    .await;
    salt += 1;
    assert_eq!(
        receive_typed::<EconomyCommandResult>(&mut stream, key)
            .await
            .outcome(),
        EconomyOutcome::Success
    );
    let _ = receive_typed::<PurchaseCommitted>(&mut stream, key).await;
    send_typed(
        &mut stream,
        key,
        salt,
        &PurchaseRequestPacket::new(reused, 0x1a00_0001, 3).expect("purchase"),
    )
    .await;
    assert_eq!(
        receive_typed::<EconomyCommandResult>(&mut stream, key)
            .await
            .outcome(),
        EconomyOutcome::IdempotencyDrift
    );

    // Only the two successful purchases moved money; every rejection was inert.
    let pang: i64 = sqlx::query_scalar("SELECT pang FROM profiles WHERE account_id=$1")
        .bind(account.account.id.get())
        .fetch_one(&pool)
        .await
        .expect("pang");
    assert_eq!(pang, 5000 - 25 - 50);

    let rendered = metrics.render();
    for expected in [
        "pangya_game_economy_outcomes_total{outcome=\"invalid\"} 3",
        "pangya_game_economy_outcomes_total{outcome=\"not_owned\"} 1",
        "pangya_game_economy_outcomes_total{outcome=\"incompatible\"} 1",
        "pangya_game_economy_outcomes_total{outcome=\"version_conflict\"} 1",
        "pangya_game_economy_outcomes_total{outcome=\"idempotency_drift\"} 1",
    ] {
        assert!(rendered.contains(expected), "missing {expected}");
    }
    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_m7_economy_reports_insufficient_pang_and_stack_limits(pool: PgPool) {
    let account = create_account(&pool, "EconomyLimits", 1, 0x1000_0000).await;
    sqlx::query("UPDATE profiles SET pang = 2500 WHERE account_id = $1")
        .bind(account.account.id.get())
        .execute(&pool)
        .await
        .expect("fund profile");
    let (address, shutdown, task) = start_service(economy_service(
        pool.clone(),
        Arc::new(M2Metrics::default()),
    ))
    .await;
    let (mut stream, key) = connect_economy_client(&pool, address, account.account.id).await;

    // 2500 Pang cannot cover a 500-Pang club after 99 consumables cost 2475.
    send_typed(
        &mut stream,
        key,
        3,
        &PurchaseRequestPacket::new(uuid::Uuid::new_v4(), 0x1a00_0001, 99).expect("purchase"),
    )
    .await;
    assert_eq!(
        receive_typed::<EconomyCommandResult>(&mut stream, key)
            .await
            .outcome(),
        EconomyOutcome::Success
    );
    let stacked = receive_typed::<PurchaseCommitted>(&mut stream, key).await;
    assert_eq!((stacked.quantity_after(), stacked.pang_balance()), (99, 25));

    // The stack is at its catalog maximum of 99.
    send_typed(
        &mut stream,
        key,
        4,
        &PurchaseRequestPacket::new(uuid::Uuid::new_v4(), 0x1a00_0001, 1).expect("purchase"),
    )
    .await;
    assert_eq!(
        receive_typed::<EconomyCommandResult>(&mut stream, key)
            .await
            .outcome(),
        EconomyOutcome::StackFull
    );

    // 25 Pang cannot cover the 500-Pang club set.
    send_typed(
        &mut stream,
        key,
        5,
        &PurchaseRequestPacket::new(uuid::Uuid::new_v4(), 0x1000_0001, 1).expect("purchase"),
    )
    .await;
    assert_eq!(
        receive_typed::<EconomyCommandResult>(&mut stream, key)
            .await
            .outcome(),
        EconomyOutcome::InsufficientPang
    );

    let pang: i64 = sqlx::query_scalar("SELECT pang FROM profiles WHERE account_id=$1")
        .bind(account.account.id.get())
        .fetch_one(&pool)
        .await
        .expect("pang");
    assert_eq!(pang, 25);
    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_m7_economy_commands_are_bounded_per_connection(pool: PgPool) {
    let account = create_account(&pool, "EconomyRate", 1, 0x1000_0000).await;
    let (address, shutdown, task) = start_service(economy_service_with(
        pool.clone(),
        Arc::new(M2Metrics::default()),
        Some(EconomyRuntimeConfig {
            commands_per_window: 2,
            ..default_economy()
        }),
    ))
    .await;
    let (mut stream, key) = connect_economy_client(&pool, address, account.account.id).await;

    for salt in 3..5 {
        send_typed(&mut stream, key, salt, &ShopPageRequest::new(0)).await;
        let _ = receive_typed::<ShopPage>(&mut stream, key).await;
    }
    // The third command exhausts the per-connection budget and closes the connection.
    send_typed(&mut stream, key, 5, &ShopPageRequest::new(0)).await;
    assert_closed(&mut stream).await;

    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_m7_economy_opcodes_require_authentication_and_channel_entry(pool: PgPool) {
    let account = create_account(&pool, "EconomyGate", 1, 0x1000_0000).await;
    let (address, shutdown, task) = start_service(economy_service(
        pool.clone(),
        Arc::new(M2Metrics::default()),
    ))
    .await;

    // Before authentication the connection has no identity to charge.
    let (mut unauthenticated, key) = connect_game(address).await;
    send_typed(&mut unauthenticated, key, 1, &ShopPageRequest::new(0)).await;
    assert_closed(&mut unauthenticated).await;

    // Authenticated but still outside a channel is equally refused.
    let token = issue_token(
        &pool,
        account.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut lobbyless, key) = connect_game(address).await;
    send_packet(
        &mut lobbyless,
        key,
        1,
        2,
        &auth_payload(account.account.id.get(), &token),
    )
    .await;
    read_bootstrap(&mut lobbyless, key, 1).await;
    send_typed(&mut lobbyless, key, 2, &ShopPageRequest::new(0)).await;
    assert_closed(&mut lobbyless).await;

    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_m7_economy_command_deadline_reports_timeout_without_persisting(pool: PgPool) {
    let account = create_account(&pool, "EconomySlow", 1, 0x1000_0000).await;
    sqlx::query("UPDATE profiles SET pang = 5000 WHERE account_id = $1")
        .bind(account.account.id.get())
        .execute(&pool)
        .await
        .expect("fund profile");
    let repository = Arc::new(BlockingStrokeCommitRepository::stalling_economy(
        pool.clone(),
    ));
    let service = Arc::new(
        GameService::new(
            repository,
            economy_catalog(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: Some(EconomyRuntimeConfig {
                    command_timeout: Duration::from_millis(100),
                    ..default_economy()
                }),
                login_bonus: None,
                retail_bootstrap: false,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("stalling economy service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut stream, key) = connect_economy_client(&pool, address, account.account.id).await;

    // The repository never answers, so the deadline decides the outcome.
    send_typed(
        &mut stream,
        key,
        3,
        &PurchaseRequestPacket::new(uuid::Uuid::new_v4(), 0x1a00_0001, 1).expect("purchase"),
    )
    .await;
    assert_eq!(
        receive_typed::<EconomyCommandResult>(&mut stream, key).await,
        EconomyCommandResult::new(EconomyCommand::Purchase, EconomyOutcome::Timeout)
    );

    // A timed-out command leaves the connection usable and the balance untouched.
    send_typed(&mut stream, key, 4, &ShopPageRequest::new(0)).await;
    let _ = receive_typed::<ShopPage>(&mut stream, key).await;
    let pang: i64 = sqlx::query_scalar("SELECT pang FROM profiles WHERE account_id=$1")
        .bind(account.account.id.get())
        .fetch_one(&pool)
        .await
        .expect("pang");
    assert_eq!(pang, 5000);

    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_bootstrap_emits_the_reference_derived_sequence(pool: PgPool) {
    let traces = tracing_capture();
    // The process-wide test subscriber is shared by parallel sqlx tests. Never clear it here:
    // another test may be writing concurrently; assertions must select their own correlation
    // identity instead.
    let account = create_account(&pool, "RetailBoot", 1, 0x1000_0000).await;
    let metrics = Arc::new(M2Metrics::default());
    let catalog = economy_catalog();
    let reward_definition = catalog
        .shop_offers()
        .iter()
        .find(|offer| offer.kind == pangya_domain::ItemKind::Consumable)
        .copied()
        .expect("consumable reward");
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            catalog,
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: None,
                login_bonus: Some(LoginBonusRuntimeConfig {
                    reward: LoginBonusReward {
                        definition: reward_definition,
                        quantity: 1,
                    },
                    calendar_days: 30,
                }),
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            metrics.clone(),
        )
        .expect("retail service")
        .with_clock(FixedGameClock(
            SystemTime::UNIX_EPOCH + Duration::from_secs(86_400 * 59),
        )),
    );
    let (address, shutdown, task) = start_service(service).await;
    let token = issue_token(
        &pool,
        account.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut stream, key) = connect_game_retail(address).await;
    // The retail auth packet a real client sends, not the synthetic one.
    send_typed(
        &mut stream,
        key,
        1,
        &pangya_protocol::RetailGameAuth {
            username: b"RetailBoot".to_vec(),
            user_id: u32::try_from(account.account.id.get()).expect("user id"),
            login_key: zeroize::Zeroizing::new(token.clone().into_bytes()),
            client_version: pangya_protocol::US852_SERVER_VERSION.to_vec(),
            session_key: zeroize::Zeroizing::new(Vec::new()),
        },
    )
    .await;

    // Three progress ticks, the full reply, then roster/caddie/equipment/inventory, the
    // channel list, the counter and achievement lists, and finally the two balances the lobby
    // header reads. Order is what keeps the client off its loading screen.
    let mut seen = Vec::new();
    for _ in 0..RETAIL_BOOTSTRAP_FRAMES {
        let (opcode, body) = receive_packet(&mut stream, key).await;
        seen.push((opcode, body));
    }
    let opcodes: Vec<u16> = seen.iter().map(|(opcode, _)| *opcode).collect();
    assert_eq!(
        opcodes,
        vec![
            0x0044, 0x0044, 0x0044, 0x0044, 0x0070, 0x0071, 0x0073, 0x00e1, 0x0072, 0x004d, 0x0131,
            0x021d, 0x021e, 0x0138, 0x0136, 0x0137, 0x0095, 0x0096
        ]
    );
    // Every U.S. course's Treasure Hunter point, all full (issues #5/#90; PacketDoc
    // `server/0131.ksy`).
    let courses = &seen[10].1;
    assert_eq!(courses[..2], [1, 21]);
    assert_eq!(courses.len(), 2 + 21 * 5);
    assert!(
        courses[2..]
            .chunks(5)
            .enumerate()
            .all(|(index, entry)| usize::from(entry[0]) == index
                && entry[1..] == 1_000_u32.to_le_bytes())
    );
    // This catalog ships no Achievement.iff and the player has no quests yet: each list is one
    // packet with nothing pending (PacketDoc `server/021d.ksy`, `021e.ksy`).
    assert_eq!(seen[11].1, vec![0; 12]);
    assert_eq!(seen[12].1, vec![0; 12]);
    // Card Holic (issue #5): no cards owned, so an empty inventory and an empty equipped list.
    assert_eq!(seen[13].1, vec![0, 0, 0, 0, 0, 0]);
    assert!(seen[14].1.is_empty());
    assert_eq!(seen[15].1, vec![0, 0]);

    // The three control frames are progress ticks 0..2.
    for (index, expected) in [0_u8, 1, 2].into_iter().enumerate() {
        assert_eq!(seen[index].1, vec![0xd2, expected]);
    }

    // The full reply must announce 852.00 or the client raises a version mismatch.
    let reply = &seen[3].1;
    assert_eq!(reply[0], 0x00);
    assert_eq!(u16::from_le_bytes([reply[1], reply[2]]), 6);
    assert_eq!(&reply[3..9], b"852.00");

    // Character roster carries the account's real starter character type id, as one whole
    // character block per entry (PacketDoc `server/0070.ksy`).
    let roster = &seen[4].1;
    assert_eq!(roster.len(), 4 + pangya_protocol::CHARACTER_BLOCK_BYTES);
    assert_eq!(u16::from_le_bytes([roster[0], roster[1]]), 1);
    assert_eq!(u16::from_le_bytes([roster[2], roster[3]]), 1);
    assert_eq!(
        u32::from_le_bytes([roster[4], roster[5], roster[6], roster[7]]),
        0x0400_0000
    );

    // The caddie container is empty but must still arrive.
    assert_eq!(seen[5].1, vec![0, 0, 0, 0]);
    // No mascots: an empty `0x00e1` list, then the equipment naming no mascot.
    assert_eq!(seen[7].1, vec![0]);
    assert_eq!(&seen[8].1[104..108], &[0; 4]);

    // The channel list advertises exactly one channel with a zero-padded name.
    let channels = &seen[9].1;
    assert_eq!(channels[0], 1);
    assert_eq!(&channels[1..10], b"pangya-rs");
    assert_eq!(channels[10], 0);

    // 0x0033 is fire-and-forget in the authenticated AwaitChannel state. Exercise every
    // reference-derived shape over encrypted TCP; none may disconnect or produce a response.
    let salt = exercise_exception_reports(&mut stream, key, 20).await;

    // Enter the channel before exercising menu services.
    send_packet(&mut stream, key, 2, 0x0004, &[1]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x004e);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x01f6);

    // The same four shapes are legal in InChannel too. They have no response and must not
    // increment the unknown-opcode strike counter.
    let _ = exercise_exception_reports(&mut stream, key, salt).await;

    // Login bonus status is the reference 0x0248 uncollected union, followed by an exactly-once
    // claim that emits the item status update before 0x0249 over encrypted TCP.
    send_packet(&mut stream, key, 3, 0x016e, &[]).await;
    let (status_opcode, status) = receive_packet(&mut stream, key).await;
    assert_eq!(status_opcode, 0x0248);
    assert_eq!(status.len(), 25);
    assert_eq!(status[4], 0, "the configured reward is initially unclaimed");
    assert_eq!(
        u32::from_le_bytes(status[5..9].try_into().expect("item id")),
        reward_definition.type_id.get()
    );
    assert_eq!(
        u32::from_le_bytes(status[21..25].try_into().expect("calendar day")),
        30,
        "the injected clock is the last day of the 30-day calendar"
    );
    send_packet(&mut stream, key, 4, 0x016f, &[]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0216);
    let (claim_opcode, claim) = receive_packet(&mut stream, key).await;
    assert_eq!(claim_opcode, 0x0249);
    assert_eq!(claim.len(), 25);
    assert_eq!(
        u32::from_le_bytes(claim[21..25].try_into().expect("calendar day")),
        30
    );
    let persisted_server_day: i64 =
        sqlx::query_scalar("SELECT server_day FROM login_bonus_claims WHERE account_id = $1")
            .bind(account.account.id.get())
            .fetch_one(&pool)
            .await
            .expect("server day");
    assert_eq!(persisted_server_day, 59);
    send_packet(&mut stream, key, 5, 0x016f, &[]).await;
    assert_eq!(
        receive_packet(&mut stream, key).await.0,
        0x0249,
        "retry is idempotent and has no second grant"
    );
    let claims: i64 =
        sqlx::query_scalar("SELECT count(*) FROM login_bonus_claims WHERE account_id = $1")
            .bind(account.account.id.get())
            .fetch_one(&pool)
            .await
            .expect("claim row");
    assert_eq!(claims, 1);

    // Daily quests are Tier D, but the retail button must receive an honest empty response rather
    // than hang modally or disconnect under the shipped unknown-opcode policy.
    send_packet(&mut stream, key, 6, 0x0151, &[]).await;
    let (delta_opcode, delta) = receive_packet(&mut stream, key).await;
    assert_eq!(delta_opcode, 0x0216);
    assert_eq!(delta.len(), 8);
    assert_eq!(&delta[4..], &[0; 4]);
    let (state_opcode, state) = receive_packet(&mut stream, key).await;
    assert_eq!(state_opcode, 0x0225);
    // Status 0, the durable refresh time, no acceptance yet, and an empty lineup: this catalog
    // ships no QuestItem.iff.
    assert_eq!(state.len(), 20);
    assert_eq!(&state[0..4], &[0; 4]);
    assert_ne!(&state[4..8], &[0; 4]);
    assert_eq!(&state[8..], &[0; 12]);

    // Issue #9: the achievement window (`0x0157`) is answered with `0x022D` pages, none for a
    // player without achievements, then `0x022C {0}`; a malformed request is `0x022C {1}` and
    // neither closes the session.
    let own = u32::try_from(account.account.id.get()).expect("user id");
    send_packet(&mut stream, key, 7, 0x0157, &own.to_le_bytes()).await;
    assert_eq!(receive_packet(&mut stream, key).await, (0x022c, vec![0; 4]));
    send_packet(&mut stream, key, 8, 0x0157, &[1, 2]).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x022c, vec![1, 0, 0, 0])
    );

    let rendered = metrics.render();
    for action in ["disconnected", "ignored", "captured", "strike_limit"] {
        assert_eq!(
            metric_sample(
                &rendered,
                &format!("pangya_game_unknown_opcode_actions_total{{action=\"{action}\"}}"),
            ),
            Some(0.0),
            "client reports are not unknown opcodes",
        );
    }
    assert!(
        metric_sample(
            &rendered,
            "pangya_packets_total{service=\"game\",direction=\"in\"}"
        )
        .is_some_and(|count| count >= 8.0),
        "each report remains in the frame counter: {rendered}"
    );
    let trace_text = String::from_utf8(traces.lock().expect("trace lock").clone()).expect("utf8");
    assert!(trace_text.contains("client reported an exception"));
    assert!(!trace_text.contains(&"x".repeat(513)));
    assert!(!trace_text.contains("safe\\n"));

    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_bulk_equipment_is_acknowledged_owned_and_restart_safe(pool: PgPool) {
    let account = create_account(&pool, "RetailBulk", 0, 0x1000_0000).await;
    let character_id: i64 = sqlx::query_scalar(
        "INSERT INTO characters (account_id, item_type_id, starter_key) \
         VALUES ($1, 0x04000000, 'e2e.bulk.alt') RETURNING id",
    )
    .bind(account.account.id.get())
    .fetch_one(&pool)
    .await
    .expect("supported alternate character");
    let service = retail_economy_service(pool.clone(), Arc::new(M2Metrics::default()));
    let (address, shutdown, task) = start_service(service).await;
    let token = issue_token(
        &pool,
        account.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut stream, key) = connect_game_retail(address).await;
    send_typed(
        &mut stream,
        key,
        1,
        &pangya_protocol::RetailGameAuth {
            username: b"RetailBulk".to_vec(),
            user_id: u32::try_from(account.account.id.get()).expect("user id"),
            login_key: zeroize::Zeroizing::new(token.into_bytes()),
            client_version: pangya_protocol::US852_SERVER_VERSION.to_vec(),
            session_key: zeroize::Zeroizing::new(Vec::new()),
        },
    )
    .await;
    for _ in 0..RETAIL_BOOTSTRAP_FRAMES {
        let _ = receive_packet(&mut stream, key).await;
    }
    send_packet(&mut stream, key, 2, 4, &[1]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x004e);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x01f6);

    // Tag 5 is the supported selected-character bulk update; the alternate row uses the
    // catalog's real starter character type rather than an invented item id.
    let mut valid = vec![5];
    valid.extend_from_slice(
        &u32::try_from(character_id)
            .expect("character")
            .to_le_bytes(),
    );
    send_packet(&mut stream, key, 3, 0x0020, &valid).await;
    let (opcode, body) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x006b);
    assert_eq!(body, [4, 5, valid[1], valid[2], valid[3], valid[4]]);

    // An exact encrypted retry (same salt, same body) reuses the durable operation and does not
    // bump the projection.
    send_packet(&mut stream, key, 3, 0x0020, &valid).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x006b, body.clone())
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT version FROM equipment_sets WHERE account_id = $1",)
            .bind(account.account.id.get())
            .fetch_one(&pool)
            .await
            .expect("equipment version"),
        1
    );

    // Subtype zero acknowledgements come from the durable projection, including after B
    // intervenes. The character body is reference-width (513 bytes); only the durable fields are
    // asserted here, while the remaining words stay opaque/zero.
    let mut character_a = vec![0_u8; 1 + 513];
    character_a[1..5].copy_from_slice(&0x0400_0000_u32.to_le_bytes());
    character_a[5..9].copy_from_slice(
        &u32::try_from(character_id)
            .expect("character")
            .to_le_bytes(),
    );
    character_a[9] = 7;
    send_packet(&mut stream, key, 5, 0x0020, &character_a).await;
    let (_, character_ack_a) = receive_packet(&mut stream, key).await;
    assert_eq!(&character_ack_a[0..2], &[4, 0]);
    assert_eq!(&character_ack_a[2..6], &character_a[1..5]);
    assert_eq!(&character_ack_a[6..10], &character_a[5..9]);
    assert_eq!(character_ack_a[10], 7);
    let mut character_b = character_a.clone();
    character_b[9] = 8;
    send_packet(&mut stream, key, 6, 0x0020, &character_b).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x006b);
    send_packet(&mut stream, key, 7, 0x0020, &character_a).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x006b, character_ack_a)
    );

    // Subtype 9 acknowledgements come from the durable projection, including after B intervenes.
    let mut cut_in_a = vec![9];
    cut_in_a.extend_from_slice(
        &u32::try_from(character_id)
            .expect("character")
            .to_le_bytes(),
    );
    cut_in_a.extend_from_slice(&(1_u8..=16).collect::<Vec<_>>());
    send_packet(&mut stream, key, 5, 0x0020, &cut_in_a).await;
    let cut_in_ack_a = {
        let mut body = vec![4, 9];
        body.extend_from_slice(&cut_in_a[1..]);
        body
    };
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x006b, cut_in_ack_a.clone())
    );
    let mut cut_in_b = cut_in_a.clone();
    cut_in_b[5..21].copy_from_slice(&(17_u8..=32).collect::<Vec<_>>());
    send_packet(&mut stream, key, 6, 0x0020, &cut_in_b).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x006b);
    send_packet(&mut stream, key, 7, 0x0020, &cut_in_a).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x006b, cut_in_ack_a)
    );

    // Ownership refusal is a status-1 0x006b response, not a protocol disconnect. A later valid
    // command proves the encrypted connection remains usable.
    let mut invalid = vec![5];
    invalid.extend_from_slice(&u32::MAX.to_le_bytes());
    send_packet(&mut stream, key, 5, 0x0020, &invalid).await;
    assert_eq!(receive_packet(&mut stream, key).await, (0x006b, vec![1, 5]));
    send_packet(&mut stream, key, 6, 0x0020, &valid).await;
    assert_eq!(receive_packet(&mut stream, key).await, (0x006b, body));
    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());

    // A newly constructed service projects the selected character from durable state.
    let service = retail_economy_service(pool.clone(), Arc::new(M2Metrics::default()));
    let (address, shutdown, task) = start_service(service).await;
    let token = issue_token(
        &pool,
        account.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut restarted, key) = connect_game_retail(address).await;
    send_typed(
        &mut restarted,
        key,
        1,
        &pangya_protocol::RetailGameAuth {
            username: b"RetailBulk".to_vec(),
            user_id: u32::try_from(account.account.id.get()).expect("user id"),
            login_key: zeroize::Zeroizing::new(token.into_bytes()),
            client_version: pangya_protocol::US852_SERVER_VERSION.to_vec(),
            session_key: zeroize::Zeroizing::new(Vec::new()),
        },
    )
    .await;
    let mut projected = None;
    for _ in 0..RETAIL_BOOTSTRAP_FRAMES {
        let frame = receive_packet(&mut restarted, key).await;
        if frame.0 == RetailEquipment::OPCODE {
            projected = Some(frame.1);
        }
    }
    let projected = projected.expect("retail equipment after restart");
    assert_eq!(
        u32::from_le_bytes([projected[4], projected[5], projected[6], projected[7]]),
        u32::try_from(character_id).expect("character")
    );
    drop(restarted);
    shutdown.cancel();
    assert!(task.await.expect("restart join").is_ok());
}

/// Issue #4: the shop surface a real client touches answers from durable state on the encrypted
/// wire, and a purchase reaches the client's inventory through `0x00aa` without a relog.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_shop_surface_answers_from_durable_state(pool: PgPool) {
    let buyer = create_account(&pool, "RShopBuyer", 0, 0x1000_0000).await;
    let friend = create_account(&pool, "RShopFriend", 0, 0x1000_0000).await;
    sqlx::query("UPDATE profiles SET pang = 1000, points = 7 WHERE account_id = $1")
        .bind(buyer.account.id.get())
        .execute(&pool)
        .await
        .expect("fund buyer");
    let service = retail_economy_service(pool.clone(), Arc::new(M2Metrics::default()));
    let (address, shutdown, task) = start_service(service).await;
    let (mut stream, key, _) =
        connect_retail_social_client(&pool, address, buyer.account.id, "RShopBuyer").await;

    // 0x0140 shop entry: the exact eight-byte state every reference sends.
    send_packet(&mut stream, key, 3, 0x0140, &[]).await;
    assert_eq!(receive_packet(&mut stream, key).await, (0x020e, vec![0; 8]));

    // 0x003d cookie balance: the stored balance, not a bootstrap copy.
    send_packet(&mut stream, key, 4, 0x003d, &[]).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0096, 7_u64.to_le_bytes().to_vec())
    );

    // 0x0098 rare shop open: pangbox's reply that avoids "No Draws Left".
    send_packet(&mut stream, key, 5, 0x0098, &[]).await;
    let mut rare = 50_i32.to_le_bytes().to_vec();
    rare.extend_from_slice(&[0; 8]);
    assert_eq!(receive_packet(&mut stream, key).await, (0x010b, rare));

    let mut purchase = pangya_protocol::PacketWriter::default();
    purchase.u8(0);
    purchase.u16_le(1);
    purchase.u32_le(u32::MAX);
    purchase.u32_le(0x1000_0001);
    purchase.u16_le(0);
    purchase.u16_le(0xffff);
    purchase.u32_le(1);
    purchase.u32_le(500);
    purchase.u32_le(0);
    purchase.u32_le(0);
    send_packet(&mut stream, key, 6, 0x001d, &purchase.into_inner()).await;
    let (opcode, body) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x00c8);
    assert_eq!(&body[..8], &500_u64.to_le_bytes());
    assert_eq!(&body[8..], &500_u64.to_le_bytes());
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0096);
    let (opcode, slot) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x00aa);
    let bought: i64 = sqlx::query_scalar(
        "SELECT id FROM inventory_items WHERE account_id = $1 AND item_type_id = $2",
    )
    .bind(buyer.account.id.get())
    .bind(0x1000_0001_i64)
    .fetch_one(&pool)
    .await
    .expect("bought club row");
    let mut expected = 1_u16.to_le_bytes().to_vec();
    expected.extend_from_slice(&0x1000_0001_u32.to_le_bytes());
    expected.extend_from_slice(&u32::try_from(bought).expect("slot").to_le_bytes());
    expected.extend_from_slice(&[0, 0, 0]);
    expected.extend_from_slice(&1_u16.to_le_bytes());
    expected.extend_from_slice(&[0; 25]);
    expected.extend_from_slice(&500_u64.to_le_bytes());
    expected.extend_from_slice(&7_u64.to_le_bytes());
    assert_eq!(
        slot, expected,
        "0x00aa names the durable row the client must file"
    );
    let (opcode, body) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0068);
    assert_eq!(&body[..4], &[0; 4]);

    // 0x0007 gift recipient check, typed-name form: found by login name.
    let mut check = vec![0_u8];
    check.extend_from_slice(&11_u16.to_le_bytes());
    check.extend_from_slice(b"rshopfriend");
    send_packet(&mut stream, key, 7, 0x0007, &check).await;
    let (opcode, body) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x00a1);
    assert_eq!(body.len(), 1 + 4 + 22 + 22 + 93 + 19 + 109 + 4);
    assert_eq!(body[0], 0);
    let friend_uid = u32::try_from(friend.account.id.get()).expect("friend uid");
    assert_eq!(&body[1..5], &friend_uid.to_le_bytes());
    assert!(body[5..27].starts_with(b"RShopFriend\0"));
    assert!(body[27..49].starts_with(b"NRShopFriend\0"));
    assert!(body[142..161].starts_with(b"RShopFriend@NT\0"));
    assert_eq!(&body[270..], &friend_uid.to_le_bytes());

    let mut missing = vec![1_u8];
    missing.extend_from_slice(&6_u16.to_le_bytes());
    missing.extend_from_slice(b"nobody");
    send_packet(&mut stream, key, 8, 0x0007, &missing).await;
    assert_eq!(receive_packet(&mut stream, key).await, (0x00a1, vec![2]));

    // 0x001f gift: refused with SuperSS's mailbox-delivery status, and nothing moves.
    let mut gift = pangya_protocol::PacketWriter::default();
    gift.u16_le(0);
    gift.u32_le(friend_uid);
    gift.u16_le(2);
    gift.bytes(b"hi");
    gift.u8(0);
    gift.u16_le(1);
    gift.u32_le(u32::MAX);
    gift.u32_le(0x1000_0001);
    gift.u16_le(0);
    gift.u16_le(0xffff);
    gift.u32_le(1);
    gift.u32_le(500);
    gift.u32_le(0);
    send_packet(&mut stream, key, 9, 0x001f, &gift.into_inner()).await;
    // Issue #7: the gift is bought and mailed (SuperSS `requestGiftItemShop`): `0x00c8`, then
    // `0x006a {0, pang, cookie}`.
    let mut spent = 0_u64.to_le_bytes().to_vec();
    spent.extend_from_slice(&500_u64.to_le_bytes());
    assert_eq!(receive_packet(&mut stream, key).await, (0x00c8, spent));
    let mut gifted_ok = 0_u32.to_le_bytes().to_vec();
    gifted_ok.extend_from_slice(&0_u64.to_le_bytes());
    gifted_ok.extend_from_slice(&7_u64.to_le_bytes());
    assert_eq!(receive_packet(&mut stream, key).await, (0x006a, gifted_ok));
    let pang: i64 = sqlx::query_scalar("SELECT pang FROM profiles WHERE account_id = $1")
        .bind(buyer.account.id.get())
        .fetch_one(&pool)
        .await
        .expect("buyer pang");
    assert_eq!(pang, 0, "the gift is charged at the catalog price");
    let mailed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM mails m JOIN mail_attachments a ON a.mail_id = m.id \
         WHERE m.recipient_account_id = $1 AND a.item_type_id = $2 AND a.claimed_at IS NULL",
    )
    .bind(friend.account.id.get())
    .bind(0x1000_0001_i64)
    .fetch_one(&pool)
    .await
    .expect("friend mailbox");
    assert_eq!(mailed, 1, "the gift waits in the recipient's mailbox");

    // The session is still live after every shop request.
    send_packet(&mut stream, key, 10, 0x005c, &[]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x00ba);

    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// Issue #7: a shop gift lands in the recipient's mailbox and reaches the inventory through the
/// claim's `0x0216` delta; letters, reads, deletes and the unread push all answer over
/// encrypted TCP, and a malformed mailbox frame never closes the session.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_mailbox_delivers_gifts_letters_and_claims(pool: PgPool) {
    let buyer = create_account(&pool, "MailBuyer", 0, 0x1000_0000).await;
    let friend = create_account(&pool, "MailFriend", 0, 0x1000_0000).await;
    for (account, pang) in [(&buyer, 1000_i64), (&friend, 1000)] {
        sqlx::query("UPDATE profiles SET pang = $2 WHERE account_id = $1")
            .bind(account.account.id.get())
            .bind(pang)
            .execute(&pool)
            .await
            .expect("fund");
    }
    let buyer_uid = u32::try_from(buyer.account.id.get()).expect("buyer uid");
    let friend_uid = u32::try_from(friend.account.id.get()).expect("friend uid");
    let service = retail_economy_service(pool.clone(), Arc::new(M2Metrics::default()));
    let (address, shutdown, task) = start_service(service).await;
    let (mut gifter, gifter_key, _) =
        connect_retail_social_client(&pool, address, buyer.account.id, "MailBuyer").await;
    let (mut friend_stream, friend_key, _) =
        connect_retail_social_client(&pool, address, friend.account.id, "MailFriend").await;

    // A club (500) and three consumables (3 x 25) as one gift.
    let mut gift = pangya_protocol::PacketWriter::default();
    gift.u16_le(0);
    gift.u32_le(friend_uid);
    gift.pstring(b"enjoy", 64).expect("message");
    gift.u8(0);
    gift.u16_le(2);
    for (type_id, quantity, price) in [(0x1000_0001_u32, 1_u32, 500_u32), (0x1a00_0001, 3, 75)] {
        gift.u32_le(u32::MAX);
        gift.u32_le(type_id);
        gift.u16_le(0);
        gift.u16_le(0xffff);
        gift.u32_le(quantity);
        gift.u32_le(price);
        gift.u32_le(0);
    }
    send_packet(&mut gifter, gifter_key, 3, 0x001f, &gift.into_inner()).await;
    let mut spent = 425_u64.to_le_bytes().to_vec();
    spent.extend_from_slice(&575_u64.to_le_bytes());
    assert_eq!(
        receive_packet(&mut gifter, gifter_key).await,
        (0x00c8, spent)
    );
    let (opcode, body) = receive_packet(&mut gifter, gifter_key).await;
    assert_eq!((opcode, &body[..4]), (0x006a, &[0_u8; 4][..]));

    // The online recipient is told at once (SuperSS new-mail push).
    let (opcode, unread) = receive_packet(&mut friend_stream, friend_key).await;
    assert_eq!(opcode, 0x0210);
    assert_eq!(&unread[..8], &[0, 0, 0, 0, 1, 0, 0, 0]);
    assert_eq!(unread.len(), 8 + 196);
    let mail_id = i32::from_le_bytes(unread[8..12].try_into().expect("mail id"));
    assert!(
        unread[12..42].starts_with(b"NMailBuyer\0"),
        "sender is the buyer"
    );
    assert!(unread[42..122].starts_with(b"enjoy\0"), "message preview");

    // 0x0143 page 1 -> 0x0211: status, page, pages, count, one 196-byte row.
    send_packet(
        &mut friend_stream,
        friend_key,
        3,
        0x0143,
        &1_i32.to_le_bytes(),
    )
    .await;
    let (opcode, page) = receive_packet(&mut friend_stream, friend_key).await;
    assert_eq!(opcode, 0x0211);
    assert_eq!(
        &page[..16],
        &[0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0]
    );
    let row = &page[16..];
    assert_eq!(row.len(), 196);
    assert_eq!(row[136], 0, "not yet read");
    assert_eq!(&row[137..141], &2_u32.to_le_bytes(), "two attachments");
    assert_eq!(
        &row[145..149],
        &0x1000_0001_u32.to_le_bytes(),
        "first attachment"
    );

    // 0x0144 read -> 0x0212.
    send_packet(
        &mut friend_stream,
        friend_key,
        4,
        0x0144,
        &mail_id.to_le_bytes(),
    )
    .await;
    let (opcode, read) = receive_packet(&mut friend_stream, friend_key).await;
    assert_eq!(opcode, 0x0212);
    assert_eq!(&read[..4], &[0; 4]);
    assert_eq!(&read[4..8], &mail_id.to_le_bytes());
    let mut at = 8;
    let mut pstr = |bytes: &[u8]| {
        let len = usize::from(u16::from_le_bytes([bytes[at], bytes[at + 1]]));
        let value = bytes[at + 2..at + 2 + len].to_vec();
        at += 2 + len;
        value
    };
    assert_eq!(pstr(&read), b"NMailBuyer");
    assert_eq!(pstr(&read).len(), 19, "YYYY-MM-DD hh:mm:ss");
    assert_eq!(pstr(&read), b"enjoy");
    assert_eq!(read[at], 1);
    assert_eq!(&read[at + 1..at + 5], &2_u32.to_le_bytes());
    assert_eq!(read.len(), at + 5 + 2 * 55);

    // 0x0146 claim -> 0x0216 deltas, then 0x0214 {0}; the items are in the inventory.
    send_packet(
        &mut friend_stream,
        friend_key,
        5,
        0x0146,
        &mail_id.to_le_bytes(),
    )
    .await;
    let (opcode, delta) = receive_packet(&mut friend_stream, friend_key).await;
    assert_eq!(opcode, 0x0216);
    assert_eq!(&delta[4..8], &2_u32.to_le_bytes());
    assert_eq!(delta.len(), 8 + 2 * 50);
    assert_eq!(
        receive_packet(&mut friend_stream, friend_key).await,
        (0x0214, vec![0; 4])
    );
    let club: i64 = sqlx::query_scalar(
        "SELECT id FROM inventory_items WHERE account_id = $1 AND item_type_id = 268435457",
    )
    .bind(friend.account.id.get())
    .fetch_one(&pool)
    .await
    .expect("claimed club");
    assert_eq!(
        &delta[13..17],
        &u32::try_from(club).expect("slot").to_le_bytes()
    );
    let stack: i64 = sqlx::query_scalar(
        "SELECT quantity FROM inventory_items WHERE account_id = $1 AND item_type_id = 436207617",
    )
    .bind(friend.account.id.get())
    .fetch_one(&pool)
    .await
    .expect("claimed consumables");
    assert_eq!(stack, 3);
    // A second claim finds nothing to take (SuperSS status 1).
    send_packet(
        &mut friend_stream,
        friend_key,
        6,
        0x0146,
        &mail_id.to_le_bytes(),
    )
    .await;
    assert_eq!(
        receive_packet(&mut friend_stream, friend_key).await,
        (0x0214, 1_u32.to_le_bytes().to_vec())
    );

    // 0x0145 letter -> 0x00c8 {900, 100}, 0x0213 {0}; the buyer is pushed 0x0210.
    let mut letter = pangya_protocol::PacketWriter::default();
    letter.u32_le(friend_uid);
    letter.u32_le(buyer_uid);
    letter.pstring(b"NMailBuyer", 64).expect("name");
    letter.u16_le(0);
    letter.pstring(b"thanks", 512).expect("body");
    letter.u64_le(100);
    letter.u8(0);
    send_packet(
        &mut friend_stream,
        friend_key,
        7,
        0x0145,
        &letter.into_inner(),
    )
    .await;
    let mut spent = 900_u64.to_le_bytes().to_vec();
    spent.extend_from_slice(&100_u64.to_le_bytes());
    assert_eq!(
        receive_packet(&mut friend_stream, friend_key).await,
        (0x00c8, spent)
    );
    assert_eq!(
        receive_packet(&mut friend_stream, friend_key).await,
        (0x0213, vec![0; 4])
    );
    let (opcode, pushed) = receive_packet(&mut gifter, gifter_key).await;
    assert_eq!((opcode, &pushed[4..8]), (0x0210, &1_u32.to_le_bytes()[..]));
    assert!(pushed[12..42].starts_with(b"NMailFriend\0"));

    // 0x0147 delete [1 id, page 1] -> 0x0215, now empty.
    let mut delete = 1_u32.to_le_bytes().to_vec();
    delete.extend_from_slice(&mail_id.to_le_bytes());
    delete.extend_from_slice(&1_u32.to_le_bytes());
    send_packet(&mut friend_stream, friend_key, 8, 0x0147, &delete).await;
    assert_eq!(
        receive_packet(&mut friend_stream, friend_key).await,
        (0x0215, vec![0, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0])
    );

    // A malformed mailbox frame is answered with SuperSS's error code, and the session lives.
    send_packet(&mut friend_stream, friend_key, 9, 0x0143, &[1, 0]).await;
    assert_eq!(
        receive_packet(&mut friend_stream, friend_key).await,
        (0x0211, 2_u32.to_le_bytes().to_vec())
    );
    send_packet(&mut friend_stream, friend_key, 10, 0x005c, &[]).await;
    assert_eq!(
        receive_packet(&mut friend_stream, friend_key).await.0,
        0x00ba
    );

    // The buyer's unread letter is pushed again at the next login.
    drop(gifter);
    let token = issue_token(
        &pool,
        buyer.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut again, again_key) = connect_game_retail(address).await;
    send_typed(
        &mut again,
        again_key,
        1,
        &pangya_protocol::RetailGameAuth {
            username: b"MailBuyer".to_vec(),
            user_id: buyer_uid,
            login_key: zeroize::Zeroizing::new(token.into_bytes()),
            client_version: pangya_protocol::US852_SERVER_VERSION.to_vec(),
            session_key: zeroize::Zeroizing::new(Vec::new()),
        },
    )
    .await;
    for _ in 0..RETAIL_BOOTSTRAP_FRAMES {
        let _ = receive_packet(&mut again, again_key).await;
    }
    // Social events, this push included, are delivered once the client has picked a channel.
    send_packet(&mut again, again_key, 2, 4, &[1]).await;
    let login = receive_frames_with(&mut again, again_key, &[0x0210]).await;
    assert!(
        login
            .iter()
            .any(|(opcode, body)| *opcode == 0x0210 && body[4..8] == 1_u32.to_le_bytes()),
        "unread mail is pushed at login: {:04x?}",
        login.iter().map(|(opcode, _)| *opcode).collect::<Vec<_>>()
    );

    drop(again);
    drop(friend_stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_room_equipment_changes_are_exactly_broadcast_and_replayed(pool: PgPool) {
    let owner = create_account(&pool, "REquipOwner", 0, 0x1000_0000).await;
    let guest = create_account(&pool, "REquipGuest", 0, 0x1000_0000).await;
    sqlx::query("UPDATE profiles SET pang = 1000 WHERE account_id = $1")
        .bind(owner.account.id.get())
        .execute(&pool)
        .await
        .expect("fund purchase");
    let owner_character: i64 =
        sqlx::query_scalar("SELECT id FROM characters WHERE account_id = $1")
            .bind(owner.account.id.get())
            .fetch_one(&pool)
            .await
            .expect("owner character");
    let owner_alt_character: i64 = sqlx::query_scalar(
        "INSERT INTO characters (account_id, item_type_id, starter_key) \
         VALUES ($1, 0x04000000, 'e2e.room.alt') RETURNING id",
    )
    .bind(owner.account.id.get())
    .fetch_one(&pool)
    .await
    .expect("supported alternate character");
    let owner_third_character: i64 = sqlx::query_scalar(
        "INSERT INTO characters (account_id, item_type_id, starter_key) \
         VALUES ($1, 0x04000000, 'e2e.room.third') RETURNING id",
    )
    .bind(owner.account.id.get())
    .fetch_one(&pool)
    .await
    .expect("third character");
    let service = retail_economy_service(pool.clone(), Arc::new(M2Metrics::default()));
    let (address, shutdown, task) = start_service(service).await;

    async fn connect_retail(
        pool: &PgPool,
        address: std::net::SocketAddr,
        account_id: pangya_domain::AccountId,
        username: &str,
    ) -> (TcpStream, u8, u32) {
        let token = issue_token(pool, account_id, SystemTime::now(), ServiceKind::Game).await;
        let (mut stream, key) = connect_game_retail(address).await;
        send_typed(
            &mut stream,
            key,
            1,
            &pangya_protocol::RetailGameAuth {
                username: username.as_bytes().to_vec(),
                user_id: u32::try_from(account_id.get()).expect("user id"),
                login_key: zeroize::Zeroizing::new(token.into_bytes()),
                client_version: pangya_protocol::US852_SERVER_VERSION.to_vec(),
                session_key: zeroize::Zeroizing::new(Vec::new()),
            },
        )
        .await;
        let mut connection_id = 0_u32;
        for index in 0..RETAIL_BOOTSTRAP_FRAMES {
            let (_, body) = receive_packet(&mut stream, key).await;
            if index == 3 {
                let at = 1 + 2 + 6 + 2 + 9 + 2 + 22 + 22 + 17 + 24;
                connection_id =
                    u32::from_le_bytes([body[at], body[at + 1], body[at + 2], body[at + 3]]);
            }
        }
        send_packet(&mut stream, key, 2, 4, &[1]).await;
        assert_eq!(receive_packet(&mut stream, key).await.0, 0x004e);
        assert_eq!(receive_packet(&mut stream, key).await.0, 0x01f6);
        (stream, key, connection_id)
    }

    let (mut host, host_key, host_connection) =
        connect_retail(&pool, address, owner.account.id, "REquipOwner").await;

    // Buy on the encrypted lobby connection before room admission. The subsequent two-client
    // census assertions pin that a committed economy mutation does not require relogging before
    // room/bootstrap projections are rebuilt.
    let mut purchase = pangya_protocol::PacketWriter::default();
    purchase.u8(0);
    purchase.u16_le(1);
    purchase.u32_le(0);
    purchase.u32_le(0x1000_0001);
    purchase.u16_le(0);
    purchase.u16_le(0);
    purchase.u32_le(1);
    purchase.u32_le(500);
    purchase.u32_le(0);
    send_packet(&mut host, host_key, 3, 0x001d, &purchase.into_inner()).await;
    assert_eq!(receive_packet(&mut host, host_key).await.0, 0x00c8);
    assert_eq!(receive_packet(&mut host, host_key).await.0, 0x0096);
    assert_eq!(receive_packet(&mut host, host_key).await.0, 0x00aa);
    assert_eq!(receive_packet(&mut host, host_key).await.0, 0x0068);

    let (mut visitor, visitor_key, _) =
        connect_retail(&pool, address, guest.account.id, "REquipGuest").await;

    // 0x000b is the lobby form. It persists while no room broadcast is possible.
    let mut lobby_change = vec![4];
    lobby_change.extend_from_slice(
        &u32::try_from(owner_alt_character)
            .expect("alternate character")
            .to_le_bytes(),
    );
    send_packet(&mut host, host_key, 3, 0x000b, &lobby_change).await;
    for _ in 0..100 {
        let current: i64 =
            sqlx::query_scalar("SELECT character_id FROM equipment_sets WHERE account_id = $1")
                .bind(owner.account.id.get())
                .fetch_one(&pool)
                .await
                .expect("lobby projection");
        if current == owner_alt_character {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT character_id FROM equipment_sets WHERE account_id = $1",
        )
        .bind(owner.account.id.get())
        .fetch_one(&pool)
        .await
        .expect("lobby projection"),
        owner_alt_character
    );

    // A lobby change the server refuses (a character the player doesn't own) is answered
    // with SuperSS's error 0x004b and the session stays up: it used to disconnect the
    // player, crashing the client on the start screen.
    let _ = drain_available(&mut host, host_key, Duration::from_millis(300)).await;
    let mut refused_change = vec![4];
    refused_change.extend_from_slice(&0x7fff_fff0_u32.to_le_bytes());
    send_packet(&mut host, host_key, 3, 0x000b, &refused_change).await;
    let (opcode, body) = receive_packet(&mut host, host_key).await;
    assert_eq!(
        (opcode, body.as_slice()),
        (0x004b, &1_u32.to_le_bytes()[..])
    );

    // Switching back, then sending the earlier change again as a new frame, applies it. The
    // operation id is scoped to the connection and frame, not just the body: a body-only key
    // replayed a stale ledger row from an earlier session and closed the connection.
    let lobby_character = |id: i64| {
        let mut body = vec![4];
        body.extend_from_slice(&u32::try_from(id).expect("character").to_le_bytes());
        body
    };
    for (salt, target) in [(4, owner_character), (9, owner_alt_character)] {
        send_packet(&mut host, host_key, salt, 0x000b, &lobby_character(target)).await;
        let mut current = 0;
        for _ in 0..100 {
            current = sqlx::query_scalar::<_, i64>(
                "SELECT character_id FROM equipment_sets WHERE account_id = $1",
            )
            .bind(owner.account.id.get())
            .fetch_one(&pool)
            .await
            .expect("lobby projection");
            if current == target {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(current, target, "lobby change to {target} applies");
    }
    let _ = drain_available(&mut host, host_key, Duration::from_millis(300)).await;

    let mut create = PacketWriter::default();
    create.u8(0);
    create.u32_le(30_000);
    create.u32_le(600_000);
    create.u8(4);
    create.u8(0);
    create.u8(3);
    create.u8(1);
    create.bytes(&[0; 5]);
    create.pstring(b"Equipment Room", 64).expect("name");
    create.pstring(b"", 64).expect("password");
    send_packet(&mut host, host_key, 4, 0x0008, &create.into_inner()).await;
    let (_, room_record) = receive_packet(&mut host, host_key).await;
    let _ = receive_packet(&mut host, host_key).await;
    let room_id = u16::from_le_bytes([
        room_record[2 + 64 + 5 + 17 + 3],
        room_record[2 + 64 + 5 + 17 + 4],
    ]);
    let mut join = PacketWriter::default();
    join.u16_le(room_id);
    join.pstring(b"", 64).expect("password");
    let join_payload = join.into_inner();
    send_packet(&mut visitor, visitor_key, 3, 0x0009, &join_payload).await;
    assert_eq!(receive_packet(&mut visitor, visitor_key).await.0, 0x0049);
    let _ = receive_packet(&mut visitor, visitor_key).await;
    let _ = drain_frames(&mut host, host_key, Duration::from_millis(100)).await;

    // 0x000c changes the current room loadout and emits packetdoc's exact 0x004b bytes to both
    // currently connected members. No rejoin is used to observe the peer notification.
    let mut room_change = vec![4];
    room_change.extend_from_slice(
        &u32::try_from(owner_character)
            .expect("owner character")
            .to_le_bytes(),
    );
    // An exact retry produces one durable mutation and one room broadcast.
    send_packet(&mut host, host_key, 5, 0x000c, &room_change).await;
    let expected = character_announce_prefix(
        host_connection,
        0x0400_0000,
        u32::try_from(owner_character).expect("owner character"),
    );
    assert_character_announce(receive_packet(&mut host, host_key).await, &expected);
    assert_character_announce(receive_packet(&mut visitor, visitor_key).await, &expected);
    assert_eq!(receive_packet(&mut host, host_key).await.0, 0x0048);
    assert_eq!(receive_packet(&mut visitor, visitor_key).await.0, 0x0048);

    // Intervening B and C mutations must not turn an exact A retry into a second announcement.
    let mut intervening_change = vec![4];
    intervening_change.extend_from_slice(
        &u32::try_from(owner_third_character)
            .expect("third character")
            .to_le_bytes(),
    );
    send_packet(&mut host, host_key, 6, 0x000c, &intervening_change).await;
    let intervening_expected = character_announce_prefix(
        host_connection,
        0x0400_0000,
        u32::try_from(owner_third_character).expect("third character"),
    );
    assert_character_announce(
        receive_packet(&mut host, host_key).await,
        &intervening_expected,
    );
    assert_character_announce(
        receive_packet(&mut visitor, visitor_key).await,
        &intervening_expected,
    );
    assert_eq!(receive_packet(&mut host, host_key).await.0, 0x0048);
    assert_eq!(receive_packet(&mut visitor, visitor_key).await.0, 0x0048);
    let mut final_change = vec![4];
    final_change.extend_from_slice(
        &u32::try_from(owner_alt_character)
            .expect("alternate character")
            .to_le_bytes(),
    );
    send_packet(&mut host, host_key, 7, 0x000c, &final_change).await;
    let final_expected = character_announce_prefix(
        host_connection,
        0x0400_0000,
        u32::try_from(owner_alt_character).expect("alternate character"),
    );
    assert_character_announce(receive_packet(&mut host, host_key).await, &final_expected);
    assert_character_announce(
        receive_packet(&mut visitor, visitor_key).await,
        &final_expected,
    );
    assert_eq!(receive_packet(&mut host, host_key).await.0, 0x0048);
    assert_eq!(receive_packet(&mut visitor, visitor_key).await.0, 0x0048);
    // A transport retry of the earlier room change (same salt, same body) replays its durable
    // operation silently. A new frame with the same body would apply again.
    send_packet(&mut host, host_key, 5, 0x000c, &room_change).await;
    assert!(
        drain_frames(&mut host, host_key, Duration::from_millis(150))
            .await
            .is_empty()
    );
    assert!(
        drain_frames(&mut visitor, visitor_key, Duration::from_millis(150))
            .await
            .is_empty()
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT version FROM equipment_sets WHERE account_id = $1",)
            .bind(owner.account.id.get())
            .fetch_one(&pool)
            .await
            .expect("room replay version"),
        6
    );

    // A later census must rebuild the member's character projection from the committed
    // equipment mutation, not the handover-time identity captured by the room actor.
    send_packet(&mut host, host_key, 9, 0x000d, &[0]).await;
    let (opcode, census) = receive_packet(&mut host, host_key).await;
    assert_eq!(opcode, 0x0048);
    assert_eq!(census[3], 2);
    let owner_character_at = 4 + 341 + 4;
    assert_eq!(
        u32::from_le_bytes(
            census[owner_character_at..owner_character_at + 4]
                .try_into()
                .expect("owner census character")
        ),
        u32::try_from(owner_alt_character).expect("alternate character census"),
    );
    let (opcode, peer_census) = receive_packet(&mut visitor, visitor_key).await;
    assert_eq!(opcode, 0x0048);
    assert_eq!(peer_census[3], 2);

    drop(visitor);
    drop(host);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

#[sqlx::test(migrator = "MIGRATOR")]
#[allow(deprecated)] // SO_LINGER is intentionally used to force the encrypted peer's write failure.
async fn game_retail_offline_note_encrypted_write_failure_retries_after_lease(pool: PgPool) {
    let sender = create_account(&pool, "LeaseSender", 1, 0x1000_0000).await;
    let recipient = create_account(&pool, "LeaseRecipient", 1, 0x1000_0000).await;
    sqlx::query("UPDATE profiles SET pang = 25 WHERE account_id = $1")
        .bind(sender.account.id.get())
        .execute(&pool)
        .await
        .expect("fund sender");
    let repository = Arc::new(BlockingStrokeCommitRepository::stalling_offline_claim(
        pool.clone(),
    ));
    pangya_domain::PlayerRepository::accept_offline_note(
        &*repository,
        OfflineNoteRequest {
            sender_id: sender.account.id,
            recipient_id: recipient.account.id,
            operation_id: [0x35; 32],
            message: b"retry after socket failure".to_vec(),
        },
    )
    .await
    .expect("queue note");
    let delivery_observation = Arc::new(OfflineNoteDeliveryObservation::default());
    let service = Arc::new(
        GameService::new(
            Arc::clone(&repository),
            economy_catalog(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits::default(),
                solo_practice: None,
                stroke_two: None,
                economy: None,
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            delivery_observation.clone(),
        )
        .expect("lease service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let token = issue_token(
        &pool,
        recipient.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut failed, key) = connect_game_retail(address).await;
    let claim_started = repository.offline_claim_started.notified();
    send_typed(
        &mut failed,
        key,
        1,
        &pangya_protocol::RetailGameAuth {
            username: b"LeaseRecipient".to_vec(),
            user_id: u32::try_from(recipient.account.id.get()).expect("recipient id"),
            login_key: zeroize::Zeroizing::new(token.into_bytes()),
            client_version: pangya_protocol::US852_SERVER_VERSION.to_vec(),
            session_key: zeroize::Zeroizing::new(Vec::new()),
        },
    )
    .await;
    tokio::time::timeout(E2E_RECEIVE_TIMEOUT, claim_started)
        .await
        .expect("offline claim began");
    let leased: (bool, bool) = sqlx::query_as(
        "SELECT delivered_at IS NULL, delivery_lease_token IS NOT NULL FROM offline_notes",
    )
    .fetch_one(&pool)
    .await
    .expect("lease state");
    assert_eq!(leased, (true, true));
    // RST the encrypted peer while claim_offline_notes is paused, then let the server attempt the
    // queued WhisperResponse. The failed write must not turn the lease into a delivered row.
    // The connection-close observation is the state transition proving the failed write path has
    // finished. A fixed sleep here races the handler's write and database work under contention.
    let failed_closed = delivery_observation.closed.notified();
    failed
        .set_linger(Some(Duration::ZERO))
        .expect("reset linger");
    drop(failed);
    repository.offline_claim_release.notify_one();
    tokio::time::timeout(E2E_RECEIVE_TIMEOUT, failed_closed)
        .await
        .expect("failed delivery connection closed");
    let delivered: bool = sqlx::query_scalar("SELECT delivered_at IS NOT NULL FROM offline_notes")
        .fetch_one(&pool)
        .await
        .expect("failed delivery state");
    assert!(!delivered, "socket failure acknowledged the note");

    sqlx::query("UPDATE offline_notes SET delivery_lease_until = now() - interval '1 second'")
        .execute(&pool)
        .await
        .expect("expire failed lease");
    // The packet becoming readable only proves the socket write reached the kernel. Wait for the
    // repository acknowledgement event before inspecting durable state.
    let retry_acknowledged = repository.offline_ack_completed.notified();
    let (mut retry, retry_key, _) =
        connect_retail_social_client(&pool, address, recipient.account.id, "LeaseRecipient").await;
    let (opcode, body) = receive_packet(&mut retry, retry_key).await;
    assert_eq!(opcode, WhisperResponse::OPCODE);
    assert_eq!(
        body,
        [
            0, 12, 0, 78, 76, 101, 97, 115, 101, 83, 101, 110, 100, 101, 114, 26, 0, 114, 101, 116,
            114, 121, 32, 97, 102, 116, 101, 114, 32, 115, 111, 99, 107, 101, 116, 32, 102, 97,
            105, 108, 117, 114, 101,
        ]
    );
    tokio::time::timeout(E2E_RECEIVE_TIMEOUT, retry_acknowledged)
        .await
        .expect("retry acknowledgement completed");
    let delivered: bool = sqlx::query_scalar("SELECT delivered_at IS NOT NULL FROM offline_notes")
        .fetch_one(&pool)
        .await
        .expect("retry delivery state");
    assert!(delivered, "retry was not acknowledged");
    drop(retry);
    shutdown.cancel();
    task.await.expect("lease join").expect("lease serve");
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_social_is_encrypted_multiclient_and_exactly_fanned_out(pool: PgPool) {
    let alice = create_account(&pool, "SocialAlice", 1, 0x1000_0000).await;
    let bob = create_account(&pool, "SocialBob", 1, 0x1000_0000).await;
    let offline = create_account(&pool, "SocialOffline", 1, 0x1000_0000).await;
    // Give this fixture a real LoginService credential; GameService still authenticates by
    // handover below, while the restarted login instance proves the persisted macro path.
    let policy = CredentialPolicy::new().expect("macro credential policy");
    let secret = pangya_login::CanonicalTransportSecret::parse(SECRET).expect("macro secret");
    let hash = policy.hash(&secret).expect("macro hash");
    sqlx::query("UPDATE credentials SET password_hash = $2 WHERE account_id = $1")
        .bind(alice.account.id.get())
        .bind(hash.expose_phc())
        .execute(&pool)
        .await
        .expect("macro credential");
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            economy_catalog(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    chat_messages_per_window: 20,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: None,
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("retail social service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut first, first_key, first_connection) =
        connect_retail_social_client(&pool, address, alice.account.id, "SocialAlice").await;
    let (mut second, second_key, second_connection) =
        connect_retail_social_client(&pool, address, bob.account.id, "SocialBob").await;
    sqlx::query("UPDATE profiles SET pang = 100 WHERE account_id = $1")
        .bind(alice.account.id.get())
        .execute(&pool)
        .await
        .expect("fund note sender");

    // A note resolves by durable user id, not by live presence. It is charged and acknowledged
    // only after the offline bridge accepts the row.
    let offline_id = u32::try_from(offline.account.id.get()).expect("offline id");
    send_typed(
        &mut first,
        first_key,
        5,
        &NoteSend {
            subtype: 0x0111,
            user_id: offline_id,
            message: b"queued while away".to_vec(),
            unknown: 0,
        },
    )
    .await;
    assert_eq!(
        receive_packet(&mut first, first_key).await.0,
        RetailPangBalance::OPCODE
    );
    let stored: (Vec<u8>, i64) = sqlx::query_as(
        "SELECT message, (SELECT pang FROM profiles WHERE account_id = $1) \
         FROM offline_notes WHERE sender_account_id = $2 AND recipient_account_id = $3",
    )
    .bind(alice.account.id.get())
    .bind(alice.account.id.get())
    .bind(offline.account.id.get())
    .fetch_one(&pool)
    .await
    .expect("offline note persisted");
    assert_eq!(stored.0, b"queued while away");
    assert_eq!(stored.1, 90);
    let (mut offline_stream, offline_key, _) =
        connect_retail_social_client(&pool, address, offline.account.id, "SocialOffline").await;
    let (opcode, body) = receive_packet(&mut offline_stream, offline_key).await;
    assert_eq!(opcode, WhisperResponse::OPCODE);
    // Literal PacketDoc golden bytes keep the E2E independent from the encoder under test.
    assert_eq!(
        body,
        [
            0, 12, 0, 78, 83, 111, 99, 105, 97, 108, 65, 108, 105, 99, 101, 17, 0, 113, 117, 101,
            117, 101, 100, 32, 119, 104, 105, 108, 101, 32, 97, 119, 97, 121
        ]
    );

    // Both sockets are independently encrypted, and lobby chat is broadcast to every member.
    let chat = GameChat::new(b"NSocialAlice".to_vec(), b"hello lobby".to_vec());
    send_typed(&mut first, first_key, 3, &chat).await;
    for (stream, key) in [(&mut first, first_key), (&mut second, second_key)] {
        let (opcode, body) = receive_packet(stream, key).await;
        assert_eq!(opcode, GameChatResponse::OPCODE);
        let expected = wire(
            &GameChatResponse {
                nickname: chat.nickname.clone(),
                message: chat.message.clone(),
            },
            &CompatibilityProfile::US_852,
        )
        .expect("chat response");
        assert_eq!(body, expected, "encrypted lobby fanout bytes");
    }

    // Whisper delivery is point-to-point with a sender acknowledgement.
    let whisper = Whisper::new(b"NSocialBob".to_vec(), b"private".to_vec());
    send_typed(&mut first, first_key, 4, &whisper).await;
    let (opcode, body) = receive_packet(&mut second, second_key).await;
    assert_eq!(opcode, WhisperResponse::OPCODE);
    assert_eq!(
        body,
        [
            0, 12, 0, 78, 83, 111, 99, 105, 97, 108, 65, 108, 105, 99, 101, 7, 0, 112, 114, 105,
            118, 97, 116, 101
        ]
    );
    let (opcode, body) = receive_packet(&mut first, first_key).await;
    assert_eq!(opcode, WhisperResponse::OPCODE);
    assert_eq!(
        body,
        [
            1, 10, 0, 78, 83, 111, 99, 105, 97, 108, 66, 111, 98, 7, 0, 112, 114, 105, 118, 97,
            116, 101
        ]
    );

    // Lounge action and the 0x00EB per-occupant query both remain process-wide and multi-client.
    let action = LoungeAction::emote(b"dance".to_vec());
    send_typed(&mut first, first_key, 5, &action).await;
    for (stream, key) in [(&mut first, first_key), (&mut second, second_key)] {
        let (opcode, body) = receive_packet(stream, key).await;
        assert_eq!(opcode, <LoungeActionResponse as EncodePacket>::OPCODE);
        assert_eq!(
            body,
            wire(
                &LoungeActionResponse::new(first_connection, {
                    let mut value = vec![action.action_type];
                    value.extend_from_slice(&action.action_payload);
                    value
                }),
                &CompatibilityProfile::US_852,
            )
            .expect("lounge action")
        );
    }
    send_packet(
        &mut first,
        first_key,
        6,
        <LoungeEnterRequest as DecodePacket>::OPCODE,
        &second_connection.to_le_bytes(),
    )
    .await;
    let (opcode, body) = receive_packet(&mut first, first_key).await;
    assert_eq!(opcode, LoungeEnterResponse::OPCODE);
    assert_eq!(
        body,
        wire(
            &LoungeEnterResponse {
                connection_id: second_connection
            },
            &CompatibilityProfile::US_852,
        )
        .expect("lounge enter")
    );

    // Blocked and offline targets are explicit client-safe refusal packets, not silent drops.
    send_packet(&mut second, second_key, 7, 0x0055, &[0]).await;
    send_typed(&mut first, first_key, 8, &whisper).await;
    let (opcode, body) = receive_packet(&mut first, first_key).await;
    assert_eq!(opcode, WhisperRefusalResponse::OPCODE);
    assert_eq!(
        body,
        wire(
            &WhisperRefusalResponse {
                status: 4,
                nickname: b"NSocialBob".to_vec()
            },
            &CompatibilityProfile::US_852,
        )
        .expect("blocked refusal")
    );
    send_typed(
        &mut first,
        first_key,
        9,
        &Whisper::new(b"Offline".to_vec(), b"gone".to_vec()),
    )
    .await;
    let (opcode, body) = receive_packet(&mut first, first_key).await;
    assert_eq!(opcode, WhisperRefusalResponse::OPCODE);
    assert_eq!(
        body,
        wire(
            &WhisperRefusalResponse {
                status: 5,
                nickname: b"Offline".to_vec()
            },
            &CompatibilityProfile::US_852,
        )
        .expect("offline refusal")
    );

    // Save a literal fixture through 0x0069 before the malformed-packet closure below. The
    // restarted LoginService assertion builds its expected 576-byte body independently.
    let macro_values: [Vec<u8>; 9] =
        std::array::from_fn(|index| format!("literal-macro-{index}").into_bytes());
    send_typed(
        &mut first,
        first_key,
        12,
        &MacroUpdate::new(macro_values.clone()),
    )
    .await;

    // User-info is a golden 13-packet sequence. Every wire body is canonicalized against its
    // independently typed PacketDoc contract, so this pins order and exact bytes, not only IDs.
    send_typed(
        &mut first,
        first_key,
        10,
        &UserInfoRequest {
            user_id: u32::try_from(bob.account.id.get()).expect("bob id"),
            request_type: 5,
        },
    )
    .await;
    let mut fanout = Vec::new();
    for _ in 0..13 {
        fanout.push(receive_packet(&mut first, first_key).await);
    }
    assert_eq!(
        fanout.iter().map(|(opcode, _)| *opcode).collect::<Vec<_>>(),
        vec![
            0x0157, 0x015e, 0x0156, 0x0158, 0x015d, 0x015c, 0x015c, 0x015b, 0x015a, 0x0159, 0x015c,
            0x0257, 0x0089,
        ]
    );
    let user_id = u32::try_from(bob.account.id.get()).expect("bob id");
    let character_uid: i64 =
        sqlx::query_scalar("SELECT character_id FROM equipment_sets WHERE account_id = $1")
            .bind(bob.account.id.get())
            .fetch_one(&pool)
            .await
            .expect("bob character");
    let character_uid = u32::try_from(character_uid).expect("character uid");
    let pang: i64 = sqlx::query_scalar("SELECT pang FROM profiles WHERE account_id = $1")
        .bind(bob.account.id.get())
        .fetch_one(&pool)
        .await
        .expect("bob pang");
    let pang = u32::try_from(pang).expect("bob pang width");

    // Independent PacketDoc reference fixtures. Keep these literal builders separate from the
    // protocol encoders so an encoder regression cannot make this E2E self-validate.
    fn fixed_nul(value: &[u8], width: usize) -> Vec<u8> {
        let mut bytes = vec![0; width];
        bytes[..value.len()].copy_from_slice(value);
        bytes
    }
    fn user_name_fixture(user_id: u32) -> Vec<u8> {
        let mut bytes = vec![5];
        bytes.extend_from_slice(&user_id.to_le_bytes());
        bytes.extend_from_slice(&[0xff, 0xff]);
        bytes.extend(fixed_nul(b"SocialBob", 22));
        bytes.extend(fixed_nul(b"NSocialBob", 22));
        bytes.extend(fixed_nul(&[], 21));
        bytes.extend(fixed_nul(&[], 24));
        bytes.extend_from_slice(&[0; 4 + 12 + 4 + 4 + 2]);
        bytes.extend_from_slice(&[0xff; 6]);
        bytes.extend_from_slice(&[0; 16]);
        bytes.extend(fixed_nul(&[], 128));
        bytes.extend_from_slice(&user_id.to_le_bytes());
        bytes.extend_from_slice(&[0; 4]);
        bytes
    }
    fn character_fixture(user_id: u32, character_uid: u32) -> Vec<u8> {
        let mut bytes = user_id.to_le_bytes().to_vec();
        let mut character = vec![0; pangya_protocol::CHARACTER_BLOCK_BYTES];
        character[0..4].copy_from_slice(&0x0400_0000_u32.to_le_bytes());
        character[4..8].copy_from_slice(&character_uid.to_le_bytes());
        bytes.extend(character);
        bytes
    }
    fn statistics_fixture(user_id: u32, pang: u32) -> Vec<u8> {
        let mut bytes = vec![5];
        bytes.extend_from_slice(&user_id.to_le_bytes());
        let mut body = vec![0; pangya_protocol::PLAYER_STATISTICS_BYTES];
        body[74..78].copy_from_slice(&0_u32.to_le_bytes());
        body[79..83].copy_from_slice(&pang.to_le_bytes());
        body[91..96].fill(0x7f);
        bytes.extend(body);
        bytes
    }
    fn counted_course_fixture(request_type: u8, user_id: u32) -> Vec<u8> {
        [
            vec![request_type],
            user_id.to_le_bytes().to_vec(),
            vec![0; 8],
        ]
        .concat()
    }
    fn short_info_fixture(request_type: u8, user_id: u32, tail: &[u8]) -> Vec<u8> {
        [
            vec![request_type],
            user_id.to_le_bytes().to_vec(),
            tail.to_vec(),
        ]
        .concat()
    }
    let mut equipment = vec![5];
    equipment.extend_from_slice(&user_id.to_le_bytes());
    equipment.extend_from_slice(&[0; 4]);
    equipment.extend_from_slice(&character_uid.to_le_bytes());
    equipment.extend_from_slice(&[0; 4]);
    equipment.extend_from_slice(&[0; 4]);
    equipment.extend_from_slice(&[0; 25 * 4]);
    let mut guild = user_id.to_le_bytes().to_vec();
    guild.extend_from_slice(&[0; 4]); // unknown_a
    guild.extend(fixed_nul(&[], 21)); // guild_name
    guild.extend_from_slice(&[0; 12]); // unknown_b, unknown_c, unknown_d
    guild.extend(fixed_nul(&[], 12)); // guild_emblem_id
    guild.extend_from_slice(&[0; 206]); // unknown_e
    guild.extend_from_slice(&u32::MAX.to_le_bytes()); // unknown_f
    guild.extend_from_slice(&[0; 22]); // unknown_g
    guild.extend_from_slice(&[
        0xc3, 0x41, 0x02, 0xf8, 0x28, 0x3a, 0x02, 0x78, 0x23, 0x09, 0x09, 0x60, 0xf1, 0x01, 0x0b,
        0xd0,
    ]); // unknown_h
    assert_eq!(guild.len(), 301, "PacketDoc 0x015d field layout");
    assert_eq!(&guild[0..4], &user_id.to_le_bytes());
    assert_eq!(&guild[4..8], &[0; 4]);
    assert_eq!(&guild[8..29], &[0; 21]);
    assert_eq!(&guild[29..41], &[0; 12]);
    assert_eq!(&guild[41..53], &[0; 12]);
    let mut trophies = vec![5];
    trophies.extend_from_slice(&user_id.to_le_bytes());
    trophies.extend_from_slice(&[0; 78]);
    let expected_packets = [
        user_name_fixture(user_id),
        character_fixture(user_id, character_uid),
        equipment,
        statistics_fixture(user_id, pang),
        guild,
        counted_course_fixture(0x33, user_id),
        counted_course_fixture(0x34, user_id),
        short_info_fixture(5, user_id, &[0, 0]),
        short_info_fixture(5, user_id, &[0, 0]),
        trophies,
        counted_course_fixture(5, user_id),
        short_info_fixture(5, user_id, &[0, 0]),
        [
            1_u32.to_le_bytes().to_vec(),
            vec![5],
            user_id.to_le_bytes().to_vec(),
        ]
        .concat(),
    ];
    for (index, expected) in expected_packets.into_iter().enumerate() {
        let actual = &fanout[index].1;
        let first_difference = actual
            .iter()
            .zip(&expected)
            .position(|(actual, expected)| actual != expected)
            .or_else(|| {
                (actual.len() != expected.len()).then_some(actual.len().min(expected.len()))
            });
        assert!(
            first_difference.is_none(),
            "golden fanout body {index}: first differing offset {first_difference:?}, actual len {}, expected len {}",
            actual.len(),
            expected.len(),
        );
    }

    // A malformed chat line is dropped without a broadcast, and the session stays up: closing
    // it crashed the real client. A fresh pre-auth socket still proves social packets are
    // out-of-state.
    send_packet(
        &mut first,
        first_key,
        11,
        <GameChat as EncodePacket>::OPCODE,
        &[0],
    )
    .await;
    let mut probe = [0_u8; 1];
    assert!(
        tokio::time::timeout(Duration::from_millis(600), first.read(&mut probe))
            .await
            .is_err(),
        "a malformed chat line is neither answered nor broadcast, and does not close the session"
    );
    let (mut pre_auth, pre_auth_key) = connect_game_retail(address).await;
    send_packet(
        &mut pre_auth,
        pre_auth_key,
        1,
        <GameChat as EncodePacket>::OPCODE,
        &[],
    )
    .await;
    assert_closed(&mut pre_auth).await;

    let persisted_macros: Vec<Vec<u8>> =
        sqlx::query_scalar("SELECT chat_macros FROM profiles WHERE account_id = $1")
            .bind(alice.account.id.get())
            .fetch_one(&pool)
            .await
            .expect("macro row");
    assert_eq!(persisted_macros, macro_values, "macro save before restart");
    drop(offline_stream);
    drop(second);
    shutdown.cancel();
    assert!(task.await.expect("social join").is_ok());

    let login_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("macro login bind");
    let login_address = login_listener.local_addr().expect("macro login address");
    let login = Arc::new(
        LoginService::new(
            Arc::new(PgRepository::new(pool.clone())),
            BoundedCredentialExecutor::new(
                Arc::new(policy),
                2,
                Duration::from_secs(1),
                Duration::from_secs(5),
            )
            .expect("macro executor"),
            LoginRuntimeConfig {
                auto_create_accounts: false,
                starter: starter(1, 0x1000_0000),
                allowed_character_types: vec![0x0400_0000],
                game_server: AdvertisedGameServer {
                    message_server: None,
                    id: 1,
                    name: "Macro Fixture".to_owned(),
                    ipv4: "127.0.0.1".to_owned(),
                    port: 1,
                    capacity: 1,
                },
                limits: LoginRuntimeLimits::default(),
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("macro login service"),
    );
    let login_shutdown = CancellationToken::new();
    let login_child = login_shutdown.clone();
    let login_task = tokio::spawn(async move { login.serve(login_listener, login_child).await });
    let (mut login_stream, login_key) = connect_login(login_address).await;
    send_packet(
        &mut login_stream,
        login_key,
        20,
        1,
        &login_payload("SocialAlice"),
    )
    .await;
    let mut macro_body = None;
    for expected_opcode in [1, 0x10, 6, 9, 2] {
        let (opcode, body) = receive_packet(&mut login_stream, login_key).await;
        assert_eq!(opcode, expected_opcode);
        if opcode == 6 {
            macro_body = Some(body);
        }
    }
    let mut expected_macro_body = Vec::with_capacity(9 * 64);
    for value in &macro_values {
        expected_macro_body.extend_from_slice(value);
        expected_macro_body.resize(expected_macro_body.len() + 64 - value.len(), 0);
    }
    assert_eq!(
        macro_body.expect("login macro response"),
        expected_macro_body
    );
    login_shutdown.cancel();
    assert!(login_task.await.expect("macro login join").is_ok());
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_social_rate_limit_closes_without_partial_delivery(pool: PgPool) {
    let account = create_account(&pool, "SocialRate", 1, 0x1000_0000).await;
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            economy_catalog(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    chat_messages_per_window: 1,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: None,
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("retail social rate service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut stream, key, _) =
        connect_retail_social_client(&pool, address, account.account.id, "SocialRate").await;
    // Exercise the whisper limiter with the actual whisper body/opcode, rather than a chat
    // packet that bypasses the 0x002a -> 0x0084 path under review.
    let whisper = Whisper::new(b"NSocialRate".to_vec(), b"one".to_vec());
    send_typed(&mut stream, key, 4, &whisper).await;
    let (opcode, body) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, WhisperResponse::OPCODE);
    assert_eq!(
        body,
        [
            0, 11, 0, 78, 83, 111, 99, 105, 97, 108, 82, 97, 116, 101, 3, 0, 111, 110, 101
        ]
    );
    let (opcode, body) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, WhisperResponse::OPCODE);
    assert_eq!(
        body,
        [
            1, 11, 0, 78, 83, 111, 99, 105, 97, 108, 82, 97, 116, 101, 3, 0, 111, 110, 101
        ]
    );
    send_typed(&mut stream, key, 4, &whisper).await;
    assert_closed(&mut stream).await;
    shutdown.cancel();
    assert!(task.await.expect("rate join").is_ok());
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_rooms_create_join_and_leave_over_tcp(pool: PgPool) {
    let owner = create_account(&pool, "RetailOwner", 1, 0x1000_0000).await;
    let guest = create_account(&pool, "RetailGuest", 1, 0x1000_0000).await;
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            economy_catalog(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: None,
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("retail service"),
    );
    let (address, shutdown, task) = start_service(service).await;

    async fn connect_retail(
        pool: &PgPool,
        address: std::net::SocketAddr,
        account_id: pangya_domain::AccountId,
        username: &str,
    ) -> (TcpStream, u8, u32) {
        let token = issue_token(pool, account_id, SystemTime::now(), ServiceKind::Game).await;
        let (mut stream, key) = connect_game_retail(address).await;
        send_typed(
            &mut stream,
            key,
            1,
            &pangya_protocol::RetailGameAuth {
                username: username.as_bytes().to_vec(),
                user_id: u32::try_from(account_id.get()).expect("user id"),
                login_key: zeroize::Zeroizing::new(token.into_bytes()),
                client_version: pangya_protocol::US852_SERVER_VERSION.to_vec(),
                session_key: zeroize::Zeroizing::new(Vec::new()),
            },
        )
        .await;
        // Drain the bootstrap frames, keeping the connection id out of the full reply: the
        // client matches it against every census record to find itself, so it has to be the
        // real one. Subtype, two pstrings, then the identity block's fixed head.
        let mut connection_id = 0_u32;
        for index in 0..RETAIL_BOOTSTRAP_FRAMES {
            let (_, body) = receive_packet(&mut stream, key).await;
            if index == 3 {
                let at = 1 + 2 + 6 + 2 + 9 + 2 + 22 + 22 + 17 + 24;
                connection_id =
                    u32::from_le_bytes([body[at], body[at + 1], body[at + 2], body[at + 3]]);
            }
        }
        // Enter the channel so room commands are in-state. Retail sends the one-byte sub-server
        // ID, not the synthetic `u32` channel ID.
        send_packet(&mut stream, key, 2, 4, &[1]).await;
        let (opcode, body) = receive_packet(&mut stream, key).await;
        assert_eq!(opcode, 0x004e);
        assert_eq!(body, [0x01]);
        // Upstream follows the connect response with an unclassified four-byte notice.
        let (opcode, body) = receive_packet(&mut stream, key).await;
        assert_eq!(opcode, 0x01f6);
        assert_eq!(body, [0; 4]);
        (stream, key, connection_id)
    }

    let (mut host, host_key, host_connection) =
        connect_retail(&pool, address, owner.account.id, "RetailOwner").await;

    // Create a room with the retail packet the client actually sends.
    let mut writer = pangya_protocol::PacketWriter::default();
    writer.u8(0);
    writer.u32_le(30_000);
    writer.u32_le(600_000);
    writer.u8(4);
    writer.u8(0);
    writer.u8(3);
    writer.u8(1);
    writer.bytes(&[0; 5]);
    writer.pstring(b"Retail Room", 64).expect("name");
    writer.pstring(b"", 64).expect("password");
    send_packet(&mut host, host_key, 3, 0x0008, &writer.into_inner()).await;

    let (opcode, body) = receive_packet(&mut host, host_key).await;
    assert_eq!(opcode, 0x0049);
    // Accepted carries a u16 status then the 210-byte room record.
    assert_eq!(u16::from_le_bytes([body[0], body[1]]), 0);
    // Creating a room immediately yields a census listing the creator as master.
    let (census_opcode, census) = receive_packet(&mut host, host_key).await;
    assert_eq!(census_opcode, 0x0048);
    assert_eq!(census[0], 0, "census kind = list");
    assert_eq!(census[3], 1, "one player in the room");
    // The record names the same connection the bootstrap told this client it was. Without the
    // match the client never finds its own row, so it never learns it is the master and its
    // Start button stays an inert Ready.
    assert_ne!(host_connection, 0, "bootstrap must name a real connection");
    assert_eq!(
        u32::from_le_bytes([census[4], census[5], census[6], census[7]]),
        host_connection
    );
    // The character field is the client's own catalog id, never the inventory id: the client
    // has no inventory but its own, and builds every player's model from this when the hole
    // loads. Feeding it an inventory id leaves it dereferencing a null mid-load.
    let character_at = 4 + 4 + 22 + 17 + 1 + 4 + 4;
    assert_eq!(
        u32::from_le_bytes([
            census[character_at],
            census[character_at + 1],
            census[character_at + 2],
            census[character_at + 3],
        ]),
        0x0400_0000
    );
    // Owner flag is bit 3, written after the fixed identity block.
    let flags_at = 4 + 4 + 22 + 17 + 1 + 4 + 4 + 4 + 16 + 4 + 4;
    assert_eq!(
        u16::from_le_bytes([census[flags_at], census[flags_at + 1]]) & (1 << 3),
        1 << 3,
        "creator is room master"
    );
    assert_eq!(body.len(), 2 + pangya_protocol::ROOM_RECORD_BYTES);
    assert_eq!(&body[2..13], b"Retail Room");
    let room_id = u16::from_le_bytes([body[2 + 64 + 5 + 17 + 3], body[2 + 64 + 5 + 17 + 4]]);
    assert_eq!(body[2 + 64 + 3], 4, "capacity");
    assert_eq!(body[2 + 64 + 4], 1, "occupancy");

    // Reports remain fire-and-forget after room admission too. Exercise valid, malformed,
    // oversize, and trailing bodies without reclassifying any as an unknown room command.
    let _ = exercise_exception_reports(&mut host, host_key, 30).await;

    // A second client joins the same room by number.
    let (mut visitor, visitor_key, visitor_connection) =
        connect_retail(&pool, address, guest.account.id, "RetailGuest").await;
    let mut join = pangya_protocol::PacketWriter::default();
    join.u16_le(room_id);
    join.pstring(b"", 64).expect("password");
    send_packet(&mut visitor, visitor_key, 3, 0x0009, &join.into_inner()).await;
    let (opcode, body) = receive_packet(&mut visitor, visitor_key).await;
    assert_eq!(opcode, 0x0049);
    assert_eq!(u16::from_le_bytes([body[0], body[1]]), 0);
    assert_eq!(body[2 + 64 + 4], 2, "room now holds both players");
    let (census_opcode, census) = receive_packet(&mut visitor, visitor_key).await;
    assert_eq!(census_opcode, 0x0048);
    assert_eq!(census[3], 2, "census lists both occupants");
    assert_eq!(
        census.len(),
        4 + 2 * pangya_protocol::ROOM_PLAYER_RECORD_BYTES + 1
    );
    // Joining broadcasts the new roster to the existing member. Drain that delivery before the
    // next mutation so the team-change assertion cannot mistake a stale join census for a second
    // team census.
    let host_join_frames = receive_frames_with(&mut host, host_key, &[0x0048]).await;
    assert_eq!(
        host_join_frames
            .iter()
            .filter(|(opcode, _)| *opcode == 0x0048)
            .count(),
        1,
        "host receives one census for the visitor join"
    );

    // Team changes are broadcast once as 0x007d plus one authoritative census; the requester
    // must not receive a direct duplicate of either frame.
    send_packet(&mut host, host_key, 4, 0x0010, &[1]).await;
    for (stream, key, who) in [
        (&mut host, host_key, "host"),
        (&mut visitor, visitor_key, "visitor"),
    ] {
        let frames = receive_frames_with(stream, key, &[0x007d, 0x0048]).await;
        let announces: Vec<_> = frames
            .iter()
            .filter(|(opcode, _)| *opcode == 0x007d)
            .collect();
        assert_eq!(announces.len(), 1, "{who} team announce");
        assert_eq!(announces[0].1.len(), 5, "{who} team announce width");
        assert_eq!(
            u32::from_le_bytes(announces[0].1[..4].try_into().expect("team connection")),
            host_connection,
            "{who} team announce names the requester"
        );
        assert_eq!(announces[0].1[4], 1, "{who} team announce selects blue");
        assert_eq!(
            frames
                .iter()
                .filter(|(opcode, _)| *opcode == 0x0048)
                .count(),
            1,
            "{who} team census"
        );
    }

    // 0x001c is a room resync while in the room, not the in-match shot-end opcode. It answers
    // with exactly one census and keeps the connection usable.
    send_packet(&mut host, host_key, 5, 0x001c, &[0, 0]).await;
    let resync = receive_frames_with(&mut host, host_key, &[0x0048]).await;
    assert_eq!(
        resync
            .iter()
            .filter(|(opcode, _)| *opcode == 0x0048)
            .count(),
        1
    );

    // The two invite requests are paired: 0x0029 is the lookup leg and receives 0x0130;
    // 0x00ba performs the invitation, receives 0x012f, and delivers 0x0083 to the invitee.
    send_packet(&mut visitor, visitor_key, 6, 0x000f, &[]).await;
    let (opcode, body) = receive_packet(&mut visitor, visitor_key).await;
    assert_eq!(opcode, 0x004c);
    assert_eq!(body, vec![0xff, 0xff]);
    let (opcode, body) = receive_packet(&mut visitor, visitor_key).await;
    assert_eq!(opcode, 0x0047);
    assert_eq!(body[0], 1, "the host's room is still listed");
    let _ = drain_available(&mut host, host_key, Duration::from_millis(500)).await;

    send_packet(
        &mut host,
        host_key,
        7,
        0x0029,
        &u32::try_from(guest.account.id.get())
            .expect("guest id")
            .to_le_bytes(),
    )
    .await;
    assert_eq!(receive_packet(&mut host, host_key).await.0, 0x0130);
    assert!(
        drain_available(&mut visitor, visitor_key, Duration::from_millis(300))
            .await
            .is_empty(),
        "lookup does not deliver an invitation"
    );
    let mut invite = pangya_protocol::PacketWriter::default();
    invite.pstring(b"RetailGuest", 64).expect("nickname");
    invite.u32_le(u32::try_from(guest.account.id.get()).expect("guest id"));
    send_packet(&mut host, host_key, 8, 0x00ba, &invite.into_inner()).await;
    assert_eq!(receive_packet(&mut host, host_key).await.0, 0x012f);
    assert_eq!(receive_packet(&mut visitor, visitor_key).await.0, 0x0083);

    // Rejoin consumes the pending invitation, then the owner kick removes the guest and sends
    // the retail 0x004c leave acknowledgement only to the removed connection.
    send_packet(&mut visitor, visitor_key, 9, 0x00b4, &[]).await;
    assert_eq!(receive_packet(&mut visitor, visitor_key).await.0, 0x0049);
    let rejoin_frames = receive_frames_with(&mut visitor, visitor_key, &[0x0048]).await;
    assert_eq!(
        rejoin_frames
            .iter()
            .filter(|(opcode, _)| *opcode == 0x0048)
            .count(),
        1,
        "rejoin census is drained before the kick acknowledgement"
    );
    let _ = drain_available(&mut host, host_key, Duration::from_millis(700)).await;
    send_packet(
        &mut host,
        host_key,
        10,
        0x0026,
        &visitor_connection.to_le_bytes(),
    )
    .await;
    let kicked_host = receive_opcodes_with(&mut host, host_key, &[0x0048]).await;
    assert_eq!(
        kicked_host
            .iter()
            .filter(|&&opcode| opcode == 0x0048)
            .count(),
        1
    );
    assert_eq!(receive_packet(&mut visitor, visitor_key).await.0, 0x004c);

    // The host is now alone. A kick the room refuses (the departed guest, the host itself, an
    // id of zero) is dropped without a reply, as the references do, and never closes the
    // session: a lone master's 0x0026 used to disconnect the client mid-room.
    for target in [visitor_connection, host_connection, 0] {
        send_packet(&mut host, host_key, 10, 0x0026, &target.to_le_bytes()).await;
        assert!(
            drain_available(&mut host, host_key, Duration::from_millis(250))
                .await
                .is_empty(),
            "a refused kick of {target} has no reply"
        );
    }
    send_packet(&mut host, host_key, 10, 0x001c, &[0, 0]).await;
    let after_refused_kicks = receive_frames_with(&mut host, host_key, &[0x0048]).await;
    assert_eq!(
        after_refused_kicks
            .iter()
            .filter(|(opcode, _)| *opcode == 0x0048)
            .count(),
        1,
        "the session survives refused kicks"
    );

    // A room chat line that doesn't decode, or that names another player, is dropped: the
    // client crashed when such a line closed its session.
    send_packet(&mut host, host_key, 10, 0x0003, &[0xff]).await;
    let mut foreign = pangya_protocol::PacketWriter::default();
    foreign.u16_le(5);
    foreign.bytes(b"Other");
    foreign.u16_le(2);
    foreign.bytes(b"hi");
    send_packet(&mut host, host_key, 10, 0x0003, &foreign.into_inner()).await;
    send_packet(&mut host, host_key, 10, 0x001c, &[0, 0]).await;
    let after_bad_chat = receive_frames_with(&mut host, host_key, &[0x0048]).await;
    assert!(
        after_bad_chat.iter().any(|(opcode, _)| *opcode == 0x0048),
        "the session survives a bad chat line"
    );

    // Repeat-hole has no authoritative semantics in the vendored references. It is a safe
    // deterministic refusal, not a disconnect or a partial room mutation.
    send_packet(&mut host, host_key, 11, 0x000a, &[0xff, 0xff, 1, 11, 1]).await;
    assert!(
        drain_available(&mut host, host_key, Duration::from_millis(250))
            .await
            .is_empty(),
        "unsupported repeat-hole edit has no misleading acknowledgement"
    );

    // US851 sends STATE_FLAG after the room has been idle. SuperSS-Dev reads its one-byte
    // value into a one-bit AFK field, but pangya-rs intentionally has no AFK aggregate or wire
    // response yet. The exact encrypted retail capture is therefore accepted as an ignored
    // observation, and a following room request proves the TCP session remains usable.
    send_packet(&mut host, host_key, 12, 0x000a, &[0xff, 0xff, 1, 9, 1]).await;
    assert!(
        drain_available(&mut host, host_key, Duration::from_millis(250))
            .await
            .is_empty(),
        "ignored AFK state has no invented acknowledgement"
    );
    send_packet(&mut host, host_key, 13, 0x001c, &[0, 0]).await;
    let after_afk = receive_frames_with(&mut host, host_key, &[0x0048]).await;
    assert_eq!(
        after_afk
            .iter()
            .filter(|(opcode, _)| *opcode == 0x0048)
            .count(),
        1,
        "the exact STATE_FLAG frame does not disconnect the encrypted TCP session"
    );

    // A truncated settings frame is malformed and closes the stream rather than being treated
    // as an empty edit or allowing a partial mutation.
    send_packet(&mut host, host_key, 14, 0x000a, &[0xff]).await;
    assert_closed(&mut host).await;

    drop(visitor);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_match_plays_and_settles_one_hole(pool: PgPool) {
    let catalog = economy_catalog();
    let course = catalog
        .course_plan(CourseId::new(7).expect("course ID"), 1, 0)
        .expect("one-hole course");
    let account = create_account(&pool, "RetailGolfer", 1, 0x1000_0000).await;
    // A running Pang % special card (effect 2, 50%) pays half the reward again, and a Treasure
    // Hunt card (effect 18, +5) adds to every hole's treasure points (issues #5/#90).
    sqlx::query(
        "INSERT INTO special_card_effects \
         (account_id, effect, card_type_id, amount, started_at, expires_at) \
         VALUES ($1, 2, 2088763395, 50, now(), now() + interval '1 hour'), \
                ($1, 18, 2088763425, 5, now(), now() + interval '1 hour')",
    )
    .bind(account.account.id.get())
    .execute(&pool)
    .await
    .expect("running special card");
    // A running type-1 item buff (Sweet Yam style, 30 %) adds to the experience rate (#26).
    sqlx::query(
        "INSERT INTO item_buffs (account_id, item_type_id, kind, percent, started_at, expires_at) \
         VALUES ($1, 436207795, 1, 30, now(), now() + interval '1 hour')",
    )
    .bind(account.account.id.get())
    .execute(&pool)
    .await
    .expect("running item buff");
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            catalog.clone(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: Some(SoloRuntimeConfig {
                    course,
                    catalog_fingerprint: catalog.fingerprint(),
                    loading_timeout: Duration::from_secs(30),
                    commit_timeout: Duration::from_secs(2),
                    max_strokes: 10,
                    startup_recovery_limit: IncompleteMatchAbortLimit::new(100)
                        .expect("recovery limit"),
                    shot_packets_per_window: 80,
                }),
                stroke_two: None,
                economy: None,
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("retail match service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let token = issue_token(
        &pool,
        account.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut stream, key) = connect_game_retail(address).await;
    send_typed(
        &mut stream,
        key,
        1,
        &pangya_protocol::RetailGameAuth {
            username: b"RetailGolfer".to_vec(),
            user_id: u32::try_from(account.account.id.get()).expect("user id"),
            login_key: zeroize::Zeroizing::new(token.into_bytes()),
            client_version: pangya_protocol::US852_SERVER_VERSION.to_vec(),
            session_key: zeroize::Zeroizing::new(Vec::new()),
        },
    )
    .await;
    // One more than usual: the running item buff's `0x0181` list.
    for _ in 0..=RETAIL_BOOTSTRAP_FRAMES {
        let _ = receive_packet(&mut stream, key).await;
    }
    // Retail sends the one-byte sub-server ID for channel entry, and gets two frames back.
    send_packet(&mut stream, key, 2, 4, &[1]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x004e);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x01f6);

    let (character_id, clubset_id, ball_type_id): (i64, i64, i64) = sqlx::query_as(
        "SELECT character_id, COALESCE(club_item_id, 0), 0::bigint \
         FROM equipment_sets WHERE account_id = $1",
    )
    .bind(account.account.id.get())
    .fetch_one(&pool)
    .await
    .expect("equipped practice items");

    // Create a one-player Practice room, then start it with the TC_ALL equipment submission the
    // retail Practice UI sends instead of enabling the ordinary Start button.
    let mut writer = pangya_protocol::PacketWriter::default();
    writer.u8(0);
    writer.u32_le(30_000);
    writer.u32_le(600_000);
    writer.u8(1);
    writer.u8(0x13);
    writer.u8(1);
    writer.u8(1);
    writer.bytes(&[0; 5]);
    writer.pstring(b"Hole One", 64).expect("name");
    writer.pstring(b"", 64).expect("password");
    send_packet(&mut stream, key, 3, 0x0008, &writer.into_inner()).await;
    eprintln!(
        "PROBE create -> {:#06x}",
        receive_packet(&mut stream, key).await.0
    );
    eprintln!(
        "PROBE census -> {:#06x}",
        receive_packet(&mut stream, key).await.0
    );

    // Start match: the client receives the pre-match framing, then the roster and the plan.
    // Weather and wind are not among them; upstream withholds both until every player has
    // reported its hole loaded, and a retail client crashes mid-load when told early.
    let mut practice_start = pangya_protocol::PacketWriter::default();
    practice_start.u8(7);
    practice_start.u32_le(u32::try_from(character_id).expect("character id"));
    practice_start.u32_le(0);
    practice_start.u32_le(u32::try_from(clubset_id).expect("clubset id"));
    practice_start.u32_le(u32::try_from(ball_type_id).expect("ball type id"));
    send_packet(&mut stream, key, 4, 0x000c, &practice_start.into_inner()).await;
    for expected in [0x0230_u16, 0x0231, 0x0077] {
        assert_eq!(
            receive_packet(&mut stream, key).await.0,
            expected,
            "match framing"
        );
    }
    assert_eq!(
        receive_packet(&mut stream, key).await.0,
        0x0076,
        "match start"
    );
    // The player's own statistics, which both reference servers send between the roster and
    // the plan and which the client waits on before it finishes building the hole.
    assert_eq!(
        receive_packet(&mut stream, key).await.0,
        0x0045,
        "player statistics"
    );
    let (opcode, info) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0052, "match plan");
    // Four header bytes, three u32 fields, eighteen holes, the seed, then eighteen collectible
    // counts. Both eighteens are fixed-width: the client reads each array by its own size, not
    // by how many holes the match actually has.
    assert_eq!(info.len(), 4 + 12 + 18 * 7 + 4 + 18);
    assert_eq!(
        receive_packet(&mut stream, key).await.0,
        0x016a,
        "mascot seed"
    );
    // The census modification that closes the start sequence.
    assert_eq!(
        receive_packet(&mut stream, key).await.0,
        0x0048,
        "start-of-match census update"
    );

    // Loading finished releases the withheld weather and wind, moves the hole into play, and
    // hands the player the turn.
    send_packet(&mut stream, key, 5, 0x0011, &[]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x009e, "weather");
    let (opcode, wind) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x005b, "wind");
    // The strength byte is zero-based, shown as `strength + 1` metres, and a default room
    // draws `0..=8` (SuperSS-Dev `GAME/course.cpp:35`, `:128-151`; `versus_base.cpp:360`).
    assert!(wind.first().is_some_and(|&strength| strength <= 8));
    let (opcode, hole_intro) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0053, "hole intro");
    let connection_id = u32::from_le_bytes(
        hole_intro[..4]
            .try_into()
            .expect("hole intro connection ID"),
    );
    // `0x0053` names the opening player itself, so no `0x0063` follows it — the three rate
    // tables do. A `0x0063` here reaches a client whose per-player scene objects do not exist
    // yet, and it dies dereferencing one.
    for _ in 0..3 {
        assert_eq!(
            receive_packet(&mut stream, key).await.0,
            0x0115,
            "hole rate table"
        );
    }

    // This U.S. 852 Practice flow waits for its own `0x0055` animation barrier. The frame does
    // not count a stroke; sync below does.
    let mut init_shot = vec![0, 0]; // normal-shot subtype, absent from the server announce
    init_shot.extend_from_slice(&[0xaa; 77]);
    send_packet(&mut stream, key, 6, 0x0012, &init_shot).await;
    let (opcode, init_echo) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0055, "Practice Init Shot animation barrier");
    assert_eq!(&init_echo[..4], &connection_id.to_le_bytes());
    assert_eq!(&init_echo[4..], &[0xaa; 77]);

    // Sync is the one authoritative stroke boundary and gets Practice's reduced 0x006e reply.
    let mut shot_sync = pangya_protocol::PacketWriter::default();
    shot_sync.u32_le(connection_id);
    shot_sync.f32_le(12.5);
    shot_sync.f32_le(3.0);
    shot_sync.f32_le(-8.25);
    shot_sync.bytes(&[2, 0, 0]); // playable, no bunker metadata
    shot_sync.u32_le(11);
    shot_sync.u32_le(7);
    shot_sync.u32_le(0x100);
    shot_sync.u32_le(0x200);
    shot_sync.u16_le(345);
    shot_sync.u8(0);
    send_packet(&mut stream, key, 7, 0x001b, &shot_sync.into_inner()).await;
    let (opcode, sync_reply) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x006e, "Practice shot sync");
    assert_eq!(sync_reply.len(), 19);
    assert_eq!(&sync_reply[..4], &connection_id.to_le_bytes());
    assert_eq!(sync_reply[4], 1, "hole number");

    // End Shot closes the animation and hands this flow's perpetual solo turn back.
    send_packet(&mut stream, key, 8, 0x001c, &[]).await;
    let (opcode, end_shot) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x00cc, "Practice end shot");
    assert_eq!(
        end_shot,
        [connection_id.to_le_bytes().as_slice(), &[0]].concat()
    );
    let (opcode, next_shot) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0063, "next Practice shot released");
    assert_eq!(next_shot, connection_id.to_le_bytes());

    // Comet relief in Practice is answered to the player alone (SuperSS `tourney_base.cpp`).
    let mut relief = Vec::new();
    for axis in [1.0_f32, 2.0, 3.0] {
        relief.extend_from_slice(&axis.to_le_bytes());
    }
    send_packet(&mut stream, key, 20, 0x0019, &relief).await;
    assert_eq!(receive_packet(&mut stream, key).await, (0x0060, relief));

    // Finishing marks that already-counted stroke as holed and settles durably. The Treasure
    // Hunter meter comes first: a hole in one earns 100 points, and the running Treasure Hunt
    // card (special effect 18) adds 5 (issues #5/#90).
    send_packet(&mut stream, key, 9, 0x0031, &[]).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0132, 105_u32.to_le_bytes().to_vec()),
        "treasure meter"
    );
    assert_eq!(
        receive_packet(&mut stream, key).await.0,
        0x0065,
        "hole finished"
    );
    let (opcode, standings) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0066, "Practice match finished");
    assert_eq!(standings[0], 1, "one authoritative standing");
    assert_eq!(&standings[1..5], &connection_id.to_le_bytes());
    assert_eq!(standings[5], 1, "first place");
    let (opcode, balance) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0095, "committed Pang balance");
    assert_eq!(u16::from_le_bytes([balance[0], balance[1]]), 273);

    let (pang, strokes, currency_rows, progression_rows): (i64, i16, i64, i64) = sqlx::query_as(
        "SELECT (SELECT pang FROM profiles WHERE account_id=$1), \
         (SELECT strokes FROM match_players WHERE account_id=$1), \
         (SELECT count(*) FROM currency_ledger), \
         (SELECT count(*) FROM progression_ledger)",
    )
    .bind(account.account.id.get())
    .fetch_one(&pool)
    .await
    .expect("settlement");
    // One physical shot is one authoritative stroke: 0x0012/0x001b/0x001c/0x0031 are phases,
    // not four separate shots.
    assert!(pang > 0, "the hole paid a Pang reward");
    assert_eq!(strokes, 1, "one physical shot counted once");
    assert_eq!(currency_rows, 1, "exactly one immutable Pang ledger row");
    assert_eq!(progression_rows, 1, "exactly one immutable EXP ledger row");
    let (pang_reward, experience_reward): (i64, i64) = sqlx::query_as(
        "SELECT pang_reward, experience_reward FROM match_players WHERE account_id = $1",
    )
    .bind(account.account.id.get())
    .fetch_one(&pool)
    .await
    .expect("reward");
    let bonus: (i64, i64) =
        sqlx::query_as("SELECT pang_bonus, experience_bonus FROM match_card_bonuses")
            .fetch_one(&pool)
            .await
            .expect("card bonus row");
    assert_eq!(
        bonus,
        (pang_reward / 2, experience_reward * 30 / 100),
        "the card pays half the Pang reward, the buff 30 % of the experience"
    );
    assert_eq!(
        u64::from_le_bytes(standings[18..26].try_into().expect("bonus")),
        u64::try_from(pang_reward / 2).expect("bonus"),
        "the standing shows the card bonus Pang"
    );

    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// Item use in solo Practice: an owned, equipped consumable is debited, the user gets its
/// `0x0216` line and the `0x005A` announcement (SuperSS `TourneyBase::requestUseActiveItem`,
/// `GAME/tourney_base.cpp:688-765`), the item leaves its slot, a use beyond the equipped count
/// is refused in silence, and the next shot lists the item on the live board.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_practice_item_use_is_debited_announced_and_reaches_the_live_board(
    pool: PgPool,
) {
    let catalog = economy_catalog();
    let course = catalog
        .course_plan(CourseId::new(7).expect("course ID"), 3, 0)
        .expect("three-hole course");
    let account = create_account(&pool, "PracticeItem", 1, 0x1000_0000).await;
    // Two of consumable 0x1a000001 owned, one of them equipped: one use this card.
    let consumable: i64 = sqlx::query_scalar(
        "INSERT INTO inventory_items (account_id, item_type_id, starter_key, quantity, inventory_class) \
         VALUES ($1, 0x1a000001, 'e2e.practice.item', 2, 'consumable') RETURNING id",
    )
    .bind(account.account.id.get())
    .fetch_one(&pool)
    .await
    .expect("consumable");
    sqlx::query(
        "INSERT INTO player_equipment_slots (account_id, slot_family, slot_index, inventory_item_id, item_type_id) \
         VALUES ($1, 'consumable', 0, $2, 0x1a000001)",
    )
    .bind(account.account.id.get())
    .bind(consumable)
    .execute(&pool)
    .await
    .expect("equip consumable");
    let board = pangya_domain::LiveBoard::default();
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            catalog.clone(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: Some(SoloRuntimeConfig {
                    course,
                    catalog_fingerprint: catalog.fingerprint(),
                    loading_timeout: Duration::from_secs(30),
                    commit_timeout: Duration::from_secs(2),
                    max_strokes: 10,
                    startup_recovery_limit: IncompleteMatchAbortLimit::new(100)
                        .expect("recovery limit"),
                    shot_packets_per_window: 80,
                }),
                stroke_two: None,
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("retail match service")
        .with_live_board(board.clone()),
    );
    let (address, shutdown, task) = start_service(service).await;
    let token = issue_token(
        &pool,
        account.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut stream, key) = connect_game_retail(address).await;
    send_typed(
        &mut stream,
        key,
        1,
        &pangya_protocol::RetailGameAuth {
            username: b"PracticeItem".to_vec(),
            user_id: u32::try_from(account.account.id.get()).expect("user id"),
            login_key: zeroize::Zeroizing::new(token.into_bytes()),
            client_version: pangya_protocol::US852_SERVER_VERSION.to_vec(),
            session_key: zeroize::Zeroizing::new(Vec::new()),
        },
    )
    .await;
    for _ in 0..RETAIL_BOOTSTRAP_FRAMES {
        let _ = receive_packet(&mut stream, key).await;
    }
    // Retail sends the one-byte sub-server ID for channel entry, and gets two frames back.
    send_packet(&mut stream, key, 2, 4, &[1]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x004e);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x01f6);

    let (character_id, clubset_id, ball_type_id): (i64, i64, i64) = sqlx::query_as(
        "SELECT character_id, COALESCE(club_item_id, 0), 0::bigint \
         FROM equipment_sets WHERE account_id = $1",
    )
    .bind(account.account.id.get())
    .fetch_one(&pool)
    .await
    .expect("equipped practice items");

    // Create a one-player Practice room, then start it with the TC_ALL equipment submission the
    // retail Practice UI sends instead of enabling the ordinary Start button.
    let mut writer = pangya_protocol::PacketWriter::default();
    writer.u8(0);
    writer.u32_le(30_000);
    writer.u32_le(600_000);
    writer.u8(1);
    writer.u8(0x13);
    writer.u8(3);
    writer.u8(1);
    writer.bytes(&[0; 5]);
    writer.pstring(b"Three Holes", 64).expect("name");
    writer.pstring(b"", 64).expect("password");
    send_packet(&mut stream, key, 3, 0x0008, &writer.into_inner()).await;
    assert_eq!(
        receive_packet(&mut stream, key).await.0,
        0x0049,
        "room created"
    );
    let _census = receive_packet(&mut stream, key).await;

    // Start match: the client receives the pre-match framing, then the roster and the plan.
    // Weather and wind are not among them; upstream withholds both until every player has
    // reported its hole loaded, and a retail client crashes mid-load when told early.
    let mut practice_start = pangya_protocol::PacketWriter::default();
    practice_start.u8(7);
    practice_start.u32_le(u32::try_from(character_id).expect("character id"));
    practice_start.u32_le(0);
    practice_start.u32_le(u32::try_from(clubset_id).expect("clubset id"));
    practice_start.u32_le(u32::try_from(ball_type_id).expect("ball type id"));
    send_packet(&mut stream, key, 4, 0x000c, &practice_start.into_inner()).await;
    for expected in [0x0230_u16, 0x0231, 0x0077] {
        assert_eq!(
            receive_packet(&mut stream, key).await.0,
            expected,
            "match framing"
        );
    }
    assert_eq!(
        receive_packet(&mut stream, key).await.0,
        0x0076,
        "match start"
    );
    // The player's own statistics, which both reference servers send between the roster and
    // the plan and which the client waits on before it finishes building the hole.
    assert_eq!(
        receive_packet(&mut stream, key).await.0,
        0x0045,
        "player statistics"
    );
    let (opcode, info) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0052, "match plan");
    // Four header bytes, three u32 fields, eighteen holes, the seed, then eighteen collectible
    // counts. Both eighteens are fixed-width: the client reads each array by its own size, not
    // by how many holes the match actually has.
    assert_eq!(info.len(), 4 + 12 + 18 * 7 + 4 + 18);
    assert_eq!(
        receive_packet(&mut stream, key).await.0,
        0x016a,
        "mascot seed"
    );
    // The census modification that closes the start sequence.
    assert_eq!(
        receive_packet(&mut stream, key).await.0,
        0x0048,
        "start-of-match census update"
    );

    // Loading finished releases the withheld weather and wind, moves the hole into play, and
    // hands the player the turn.
    // The client reports the hole it loaded (0x001a) before it finishes loading. A solo card
    // has no stroke aggregate, but the live board still takes its number, par, tee and pin:
    // the calculator reads its distance from them.
    let mut hole_info = vec![1_u8];
    hole_info.extend_from_slice(&[0; 8]);
    hole_info.push(4);
    for axis in [10.0_f32, 20.0, 110.0, 220.0] {
        hole_info.extend_from_slice(&axis.to_le_bytes());
    }
    send_packet(&mut stream, key, 4, 0x001a, &hole_info).await;
    send_packet(&mut stream, key, 5, 0x0011, &[]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x009e, "weather");
    let (opcode, wind) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x005b, "wind");
    // The strength byte is zero-based, shown as `strength + 1` metres, and a default room
    // draws `0..=8` (SuperSS-Dev `GAME/course.cpp:35`, `:128-151`; `versus_base.cpp:360`).
    assert!(wind.first().is_some_and(|&strength| strength <= 8));
    let (opcode, hole_intro) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0053, "hole intro");
    let live = board.get(account.account.id).expect("live hole");
    assert_eq!(
        (live.hole, live.par),
        (Some(1), Some(4)),
        "solo hole info reaches the board"
    );
    assert_eq!(
        live.pin.map(|pin| (pin.x, pin.z)),
        Some((110.0, 220.0)),
        "solo pin reaches the board"
    );
    let connection_id = u32::from_le_bytes(
        hole_intro[..4]
            .try_into()
            .expect("hole intro connection ID"),
    );
    // `0x0053` names the opening player itself, so no `0x0063` follows it — the three rate
    // tables do. A `0x0063` here reaches a client whose per-player scene objects do not exist
    // yet, and it dies dereferencing one.
    for _ in 0..3 {
        assert_eq!(
            receive_packet(&mut stream, key).await.0,
            0x0115,
            "hole rate table"
        );
    }

    // A Time Booster (0x0065, the speed as f32) is refused silently while the player owns
    // none, and answered with 0x00c7 {speed, player} once one is in the inventory.
    send_packet(&mut stream, key, 4, 0x0065, &2.0_f32.to_le_bytes()).await;
    assert!(
        drain_available(&mut stream, key, Duration::from_millis(250))
            .await
            .is_empty(),
        "no booster, no 0x00c7"
    );
    sqlx::query(
        "INSERT INTO inventory_items (account_id, item_type_id, starter_key, quantity, inventory_class) \
         VALUES ($1, 0x1a000011, 'e2e.practice.booster', 3, 'consumable')",
    )
    .bind(account.account.id.get())
    .execute(&pool)
    .await
    .expect("time booster");
    send_packet(&mut stream, key, 5, 0x0065, &2.0_f32.to_le_bytes()).await;
    let (opcode, body) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x00c7, "the booster is active");
    assert_eq!(&body[..4], &2.0_f32.to_le_bytes());
    assert_eq!(&body[4..], &connection_id.to_le_bytes());

    send_packet(&mut stream, key, 6, 0x0017, &0x1a00_0001_u32.to_le_bytes()).await;
    let (opcode, update) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0216, "the stack update comes first");
    let line = &update[8..];
    assert_eq!(&line[1..5], &0x1a00_0001_u32.to_le_bytes());
    assert_eq!(
        &line[13..21],
        &[2, 0, 0, 0, 1, 0, 0, 0],
        "two before, one after"
    );
    let (opcode, body) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x005a);
    assert_eq!(&body[..4], &0x1a00_0001_u32.to_le_bytes());
    assert_eq!(&body[8..], &connection_id.to_le_bytes());
    let remaining: i64 = sqlx::query_scalar("SELECT quantity FROM inventory_items WHERE id = $1")
        .bind(consumable)
        .fetch_one(&pool)
        .await
        .expect("debited consumable");
    assert_eq!(remaining, 1, "the use is debited durably");
    let slots: Vec<i64> = sqlx::query_scalar(
        "SELECT item_type_id FROM player_equipment_slots \
         WHERE account_id = $1 AND slot_family = 'consumable'",
    )
    .bind(account.account.id.get())
    .fetch_all(&pool)
    .await
    .expect("item bar");
    assert!(!slots.contains(&0x1a00_0001), "the used item left its slot");

    // A second use has no equipped slot left: refused without a reply, and the session lives.
    send_packet(&mut stream, key, 7, 0x0017, &0x1a00_0001_u32.to_le_bytes()).await;
    let mut init_shot = vec![0, 0];
    init_shot.extend_from_slice(&[0xaa; 77]);
    send_packet(&mut stream, key, 8, 0x0012, &init_shot).await;
    assert_eq!(
        receive_packet(&mut stream, key).await.0,
        0x0055,
        "the shot barrier, with no reply to the refused use before it"
    );
    let shot = board
        .get(account.account.id)
        .and_then(|hole| hole.last_shot)
        .expect("last shot");
    assert_eq!(
        shot.items.expect("items").as_slice(),
        &[0x1a00_0001],
        "the shot lists the item used for it"
    );

    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_practice_exit_to_lobby_mid_hole_keeps_the_session(pool: PgPool) {
    let catalog = economy_catalog();
    let course = catalog
        .course_plan(CourseId::new(7).expect("course ID"), 3, 0)
        .expect("three-hole course");
    let account = create_account(&pool, "PracticeExit", 1, 0x1000_0000).await;
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            catalog.clone(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: Some(SoloRuntimeConfig {
                    course,
                    catalog_fingerprint: catalog.fingerprint(),
                    loading_timeout: Duration::from_secs(30),
                    commit_timeout: Duration::from_secs(2),
                    max_strokes: 10,
                    startup_recovery_limit: IncompleteMatchAbortLimit::new(100)
                        .expect("recovery limit"),
                    shot_packets_per_window: 80,
                }),
                stroke_two: None,
                economy: None,
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("retail match service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let token = issue_token(
        &pool,
        account.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut stream, key) = connect_game_retail(address).await;
    send_typed(
        &mut stream,
        key,
        1,
        &pangya_protocol::RetailGameAuth {
            username: b"PracticeExit".to_vec(),
            user_id: u32::try_from(account.account.id.get()).expect("user id"),
            login_key: zeroize::Zeroizing::new(token.into_bytes()),
            client_version: pangya_protocol::US852_SERVER_VERSION.to_vec(),
            session_key: zeroize::Zeroizing::new(Vec::new()),
        },
    )
    .await;
    for _ in 0..RETAIL_BOOTSTRAP_FRAMES {
        let _ = receive_packet(&mut stream, key).await;
    }
    // Retail sends the one-byte sub-server ID for channel entry, and gets two frames back.
    send_packet(&mut stream, key, 2, 4, &[1]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x004e);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x01f6);

    let (character_id, clubset_id, ball_type_id): (i64, i64, i64) = sqlx::query_as(
        "SELECT character_id, COALESCE(club_item_id, 0), 0::bigint \
         FROM equipment_sets WHERE account_id = $1",
    )
    .bind(account.account.id.get())
    .fetch_one(&pool)
    .await
    .expect("equipped practice items");

    // Create a one-player Practice room, then start it with the TC_ALL equipment submission the
    // retail Practice UI sends instead of enabling the ordinary Start button.
    let mut writer = pangya_protocol::PacketWriter::default();
    writer.u8(0);
    writer.u32_le(30_000);
    writer.u32_le(600_000);
    writer.u8(1);
    writer.u8(0x13);
    writer.u8(3);
    writer.u8(1);
    writer.bytes(&[0; 5]);
    writer.pstring(b"Three Holes", 64).expect("name");
    writer.pstring(b"", 64).expect("password");
    send_packet(&mut stream, key, 3, 0x0008, &writer.into_inner()).await;
    assert_eq!(
        receive_packet(&mut stream, key).await.0,
        0x0049,
        "room created"
    );
    let _census = receive_packet(&mut stream, key).await;

    // Start match: the client receives the pre-match framing, then the roster and the plan.
    // Weather and wind are not among them; upstream withholds both until every player has
    // reported its hole loaded, and a retail client crashes mid-load when told early.
    let mut practice_start = pangya_protocol::PacketWriter::default();
    practice_start.u8(7);
    practice_start.u32_le(u32::try_from(character_id).expect("character id"));
    practice_start.u32_le(0);
    practice_start.u32_le(u32::try_from(clubset_id).expect("clubset id"));
    practice_start.u32_le(u32::try_from(ball_type_id).expect("ball type id"));
    send_packet(&mut stream, key, 4, 0x000c, &practice_start.into_inner()).await;
    for expected in [0x0230_u16, 0x0231, 0x0077] {
        assert_eq!(
            receive_packet(&mut stream, key).await.0,
            expected,
            "match framing"
        );
    }
    assert_eq!(
        receive_packet(&mut stream, key).await.0,
        0x0076,
        "match start"
    );
    // The player's own statistics, which both reference servers send between the roster and
    // the plan and which the client waits on before it finishes building the hole.
    assert_eq!(
        receive_packet(&mut stream, key).await.0,
        0x0045,
        "player statistics"
    );
    let (opcode, info) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0052, "match plan");
    // Four header bytes, three u32 fields, eighteen holes, the seed, then eighteen collectible
    // counts. Both eighteens are fixed-width: the client reads each array by its own size, not
    // by how many holes the match actually has.
    assert_eq!(info.len(), 4 + 12 + 18 * 7 + 4 + 18);
    assert_eq!(
        receive_packet(&mut stream, key).await.0,
        0x016a,
        "mascot seed"
    );
    // The census modification that closes the start sequence.
    assert_eq!(
        receive_packet(&mut stream, key).await.0,
        0x0048,
        "start-of-match census update"
    );

    // Loading finished releases the withheld weather and wind, moves the hole into play, and
    // hands the player the turn.
    send_packet(&mut stream, key, 5, 0x0011, &[]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x009e, "weather");
    let (opcode, wind) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x005b, "wind");
    // The strength byte is zero-based, shown as `strength + 1` metres, and a default room
    // draws `0..=8` (SuperSS-Dev `GAME/course.cpp:35`, `:128-151`; `versus_base.cpp:360`).
    assert!(wind.first().is_some_and(|&strength| strength <= 8));
    let (opcode, _hole_intro) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0053, "hole intro");
    // The hole's rate tables follow the intro.
    let _ = drain_available(&mut stream, key, Duration::from_millis(400)).await;
    // "Exit to Lobby" mid-hole sends the room leave (`0x000f`). It gives the card up and
    // returns the player to the lobby, as SuperSS's `room::leave` does; it is not a
    // protocol error.
    send_packet(&mut stream, key, 6, 0x000f, &[]).await;
    let frames = receive_frames_until(&mut stream, key, |frames| {
        frames.iter().any(|(opcode, _)| *opcode == 0x004c)
    })
    .await;
    assert!(
        frames.iter().any(|(opcode, _)| *opcode == 0x004c),
        "the room leave reply: {:04x?}",
        frames.iter().map(|(opcode, _)| *opcode).collect::<Vec<_>>()
    );
    // Still connected: a lobby request is answered.
    send_packet(&mut stream, key, 7, 0x0081, &[]).await;
    let after = receive_frames_until(&mut stream, key, |frames| !frames.is_empty()).await;
    assert!(!after.is_empty(), "the session stays up");

    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_practice_waits_for_each_hole_load_before_introducing_it(pool: PgPool) {
    let catalog = economy_catalog();
    let course = catalog
        .course_plan(CourseId::new(7).expect("course ID"), 3, 0)
        .expect("three-hole course");
    let account = create_account(&pool, "PracticeTwo", 1, 0x1000_0000).await;
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            catalog.clone(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: Some(SoloRuntimeConfig {
                    course,
                    catalog_fingerprint: catalog.fingerprint(),
                    loading_timeout: Duration::from_secs(30),
                    commit_timeout: Duration::from_secs(2),
                    max_strokes: 10,
                    startup_recovery_limit: IncompleteMatchAbortLimit::new(100)
                        .expect("recovery limit"),
                    shot_packets_per_window: 80,
                }),
                stroke_two: None,
                economy: None,
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("retail match service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let token = issue_token(
        &pool,
        account.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut stream, key) = connect_game_retail(address).await;
    send_typed(
        &mut stream,
        key,
        1,
        &pangya_protocol::RetailGameAuth {
            username: b"PracticeTwo".to_vec(),
            user_id: u32::try_from(account.account.id.get()).expect("user id"),
            login_key: zeroize::Zeroizing::new(token.into_bytes()),
            client_version: pangya_protocol::US852_SERVER_VERSION.to_vec(),
            session_key: zeroize::Zeroizing::new(Vec::new()),
        },
    )
    .await;
    for _ in 0..RETAIL_BOOTSTRAP_FRAMES {
        let _ = receive_packet(&mut stream, key).await;
    }
    // Retail sends the one-byte sub-server ID for channel entry, and gets two frames back.
    send_packet(&mut stream, key, 2, 4, &[1]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x004e);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x01f6);

    let (character_id, clubset_id, ball_type_id): (i64, i64, i64) = sqlx::query_as(
        "SELECT character_id, COALESCE(club_item_id, 0), 0::bigint \
         FROM equipment_sets WHERE account_id = $1",
    )
    .bind(account.account.id.get())
    .fetch_one(&pool)
    .await
    .expect("equipped practice items");

    // Create a one-player Practice room, then start it with the TC_ALL equipment submission the
    // retail Practice UI sends instead of enabling the ordinary Start button.
    let mut writer = pangya_protocol::PacketWriter::default();
    writer.u8(0);
    writer.u32_le(30_000);
    writer.u32_le(600_000);
    writer.u8(1);
    writer.u8(0x13);
    writer.u8(3);
    writer.u8(1);
    writer.bytes(&[0; 5]);
    writer.pstring(b"Three Holes", 64).expect("name");
    writer.pstring(b"", 64).expect("password");
    send_packet(&mut stream, key, 3, 0x0008, &writer.into_inner()).await;
    assert_eq!(
        receive_packet(&mut stream, key).await.0,
        0x0049,
        "room created"
    );
    let _census = receive_packet(&mut stream, key).await;

    // Start match: the client receives the pre-match framing, then the roster and the plan.
    // Weather and wind are not among them; upstream withholds both until every player has
    // reported its hole loaded, and a retail client crashes mid-load when told early.
    let mut practice_start = pangya_protocol::PacketWriter::default();
    practice_start.u8(7);
    practice_start.u32_le(u32::try_from(character_id).expect("character id"));
    practice_start.u32_le(0);
    practice_start.u32_le(u32::try_from(clubset_id).expect("clubset id"));
    practice_start.u32_le(u32::try_from(ball_type_id).expect("ball type id"));
    send_packet(&mut stream, key, 4, 0x000c, &practice_start.into_inner()).await;
    for expected in [0x0230_u16, 0x0231, 0x0077] {
        assert_eq!(
            receive_packet(&mut stream, key).await.0,
            expected,
            "match framing"
        );
    }
    assert_eq!(
        receive_packet(&mut stream, key).await.0,
        0x0076,
        "match start"
    );
    // The player's own statistics, which both reference servers send between the roster and
    // the plan and which the client waits on before it finishes building the hole.
    assert_eq!(
        receive_packet(&mut stream, key).await.0,
        0x0045,
        "player statistics"
    );
    let (opcode, info) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0052, "match plan");
    // Four header bytes, three u32 fields, eighteen holes, the seed, then eighteen collectible
    // counts. Both eighteens are fixed-width: the client reads each array by its own size, not
    // by how many holes the match actually has.
    assert_eq!(info.len(), 4 + 12 + 18 * 7 + 4 + 18);
    assert_eq!(
        receive_packet(&mut stream, key).await.0,
        0x016a,
        "mascot seed"
    );
    // The census modification that closes the start sequence.
    assert_eq!(
        receive_packet(&mut stream, key).await.0,
        0x0048,
        "start-of-match census update"
    );

    // Loading finished releases the withheld weather and wind, moves the hole into play, and
    // hands the player the turn.
    send_packet(&mut stream, key, 5, 0x0011, &[]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x009e, "weather");
    let (opcode, wind) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x005b, "wind");
    // The strength byte is zero-based, shown as `strength + 1` metres, and a default room
    // draws `0..=8` (SuperSS-Dev `GAME/course.cpp:35`, `:128-151`; `versus_base.cpp:360`).
    assert!(wind.first().is_some_and(|&strength| strength <= 8));
    let (opcode, hole_intro) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0053, "hole intro");
    let connection_id = u32::from_le_bytes(
        hole_intro[..4]
            .try_into()
            .expect("hole intro connection ID"),
    );
    // `0x0053` names the opening player itself, so no `0x0063` follows it — the three rate
    // tables do. A `0x0063` here reaches a client whose per-player scene objects do not exist
    // yet, and it dies dereferencing one.
    for _ in 0..3 {
        assert_eq!(
            receive_packet(&mut stream, key).await.0,
            0x0115,
            "hole rate table"
        );
    }

    // This U.S. 852 Practice flow waits for its own `0x0055` animation barrier. The frame does
    // not count a stroke; sync below does.
    let mut init_shot = vec![0, 0]; // normal-shot subtype, absent from the server announce
    init_shot.extend_from_slice(&[0xaa; 77]);
    send_packet(&mut stream, key, 6, 0x0012, &init_shot).await;
    let (opcode, init_echo) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0055, "Practice Init Shot animation barrier");
    assert_eq!(&init_echo[..4], &connection_id.to_le_bytes());
    assert_eq!(&init_echo[4..], &[0xaa; 77]);

    // Sync is the one authoritative stroke boundary and gets Practice's reduced 0x006e reply.
    let mut shot_sync = pangya_protocol::PacketWriter::default();
    shot_sync.u32_le(connection_id);
    shot_sync.f32_le(12.5);
    shot_sync.f32_le(3.0);
    shot_sync.f32_le(-8.25);
    shot_sync.bytes(&[2, 0, 0]); // playable, no bunker metadata
    shot_sync.u32_le(11);
    shot_sync.u32_le(7);
    shot_sync.u32_le(0x100);
    shot_sync.u32_le(0x200);
    shot_sync.u16_le(345);
    shot_sync.u8(0);
    send_packet(&mut stream, key, 7, 0x001b, &shot_sync.into_inner()).await;
    let (opcode, sync_reply) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x006e, "Practice shot sync");
    assert_eq!(sync_reply.len(), 19);
    assert_eq!(&sync_reply[..4], &connection_id.to_le_bytes());
    assert_eq!(sync_reply[4], 1, "hole number");

    // End Shot closes the animation and hands this flow's perpetual solo turn back.
    send_packet(&mut stream, key, 8, 0x001c, &[]).await;
    let (opcode, end_shot) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x00cc, "Practice end shot");
    assert_eq!(
        end_shot,
        [connection_id.to_le_bytes().as_slice(), &[0]].concat()
    );
    let (opcode, next_shot) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0063, "next Practice shot released");
    assert_eq!(next_shot, connection_id.to_le_bytes());

    // Finishing hole one answers 0x0065 alone: the next hole is introduced only once the
    // client reports it loaded (pangbox `game/room/room.go:767-777`, `:558-565`; SuperSS
    // `GAME/tourney_base.cpp:242-276`). The Treasure Hunter meter precedes it.
    send_packet(&mut stream, key, 9, 0x0031, &[]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0132);
    assert_eq!(
        receive_packet(&mut stream, key).await.0,
        0x0065,
        "hole one finished"
    );
    assert!(
        drain_available(&mut stream, key, Duration::from_millis(800))
            .await
            .is_empty(),
        "nothing more until hole two is loaded"
    );
    // Hole two loads: weather, wind, the opening player and the rate tables, as on hole one.
    send_packet(&mut stream, key, 10, 0x001a, &[0; 4]).await;
    send_packet(&mut stream, key, 11, 0x0011, &[]).await;
    let intro: Vec<u16> = receive_frames(&mut stream, key, 6)
        .await
        .into_iter()
        .map(|(opcode, _)| opcode)
        .collect();
    assert_eq!(
        intro,
        vec![0x009e, 0x005b, 0x0053, 0x0115, 0x0115, 0x0115],
        "hole two intro after its load"
    );
    // A repeated load report introduces nothing twice.
    send_packet(&mut stream, key, 12, 0x0011, &[]).await;
    assert!(
        drain_available(&mut stream, key, Duration::from_millis(600))
            .await
            .is_empty()
    );
    // The client asks for its first shot and gets it. Hole two and hole three then play the
    // same way: one shot, the finish answered by 0x0065 alone, the next hole introduced only
    // after its own 0x0011; the last finish settles the card.
    let mut salt = 13_u8;
    for hole in 2_u8..=3 {
        if hole == 3 {
            send_packet(&mut stream, key, salt, 0x0011, &[]).await;
            salt += 1;
            let intro: Vec<u16> = receive_frames(&mut stream, key, 6)
                .await
                .into_iter()
                .map(|(opcode, _)| opcode)
                .collect();
            assert_eq!(
                intro,
                vec![0x009e, 0x005b, 0x0053, 0x0115, 0x0115, 0x0115],
                "hole three intro after its load"
            );
        }
        send_packet(&mut stream, key, salt, 0x0034, &[]).await;
        salt += 1;
        assert_eq!(
            receive_packet(&mut stream, key).await.0,
            0x0090,
            "first shot released"
        );
        let mut shot = vec![0, 0];
        shot.extend_from_slice(&[hole; 77]);
        send_packet(&mut stream, key, salt, 0x0012, &shot).await;
        salt += 1;
        assert_eq!(receive_packet(&mut stream, key).await.0, 0x0055);
        let mut sync = pangya_protocol::PacketWriter::default();
        sync.u32_le(connection_id);
        sync.f32_le(1.0);
        sync.f32_le(0.0);
        sync.f32_le(1.0);
        sync.bytes(&[2, 0, 0]);
        sync.u32_le(1);
        sync.u32_le(1);
        sync.u32_le(0);
        sync.u32_le(0);
        sync.u16_le(10);
        sync.u8(0);
        send_packet(&mut stream, key, salt, 0x001b, &sync.into_inner()).await;
        salt += 1;
        let (opcode, sync_reply) = receive_packet(&mut stream, key).await;
        assert_eq!((opcode, sync_reply[4]), (0x006e, hole));
        send_packet(&mut stream, key, salt, 0x001c, &[]).await;
        salt += 1;
        assert_eq!(receive_packet(&mut stream, key).await.0, 0x00cc);
        assert_eq!(receive_packet(&mut stream, key).await.0, 0x0063);
        send_packet(&mut stream, key, salt, 0x0031, &[]).await;
        salt += 1;
        assert_eq!(
            receive_packet(&mut stream, key).await.0,
            0x0132,
            "hole {hole} treasure meter"
        );
        assert_eq!(
            receive_packet(&mut stream, key).await.0,
            0x0065,
            "hole {hole} finished"
        );
        if hole == 2 {
            assert!(
                drain_available(&mut stream, key, Duration::from_millis(800))
                    .await
                    .is_empty(),
                "nothing more until hole three is loaded"
            );
        }
    }
    assert_eq!(
        receive_packet(&mut stream, key).await.0,
        0x0066,
        "card settled"
    );
    let strokes: i16 =
        sqlx::query_scalar("SELECT strokes FROM match_players WHERE account_id = $1")
            .bind(account.account.id.get())
            .fetch_one(&pool)
            .await
            .expect("settlement");
    assert_eq!(strokes, 3, "one stroke on each of the three holes");

    // The results screen closes with the client's 0x0006: answered with its statistics
    // (0x0045), as SuperSS's Practice does, and only once.
    let _ = drain_available(&mut stream, key, Duration::from_millis(800)).await;
    send_packet(&mut stream, key, salt, 0x0006, &[0; 239]).await;
    assert_eq!(
        receive_packet(&mut stream, key).await.0,
        0x0045,
        "statistics"
    );
    send_packet(&mut stream, key, salt.wrapping_add(1), 0x0006, &[0; 239]).await;
    assert!(
        drain_available(&mut stream, key, Duration::from_millis(600))
            .await
            .is_empty(),
        "a second report is not answered"
    );

    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

fn artifact_catalog() -> Catalog {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../pangya-data/tests/fixtures/synthetic-catalog-artifacts");
    Catalog::load(&root, std::path::Path::new("manifest.toml")).expect("artifact catalog")
}

/// Penne Abacus, the odd-wind artifact (SuperSS-Dev `GAME/course.cpp:21`), and its mana.
const PENNE_ABACUS: u32 = 0x1A00_01A6;
const PENNE_ABACUS_MANA: u32 = 0x1A00_01A7;

/// A one-hole practice room whose master holds an artifact: the room carries it, the hole's
/// wind obeys it, and the master's end-of-game report spends one mana (#132; SuperSS-Dev
/// `GAME/channel.cpp:1465`, `GAME/course.cpp:368-370`, `GAME/game.cpp:1597-1620`).
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_room_artifact_shapes_the_wind_and_spends_mana(pool: PgPool) {
    let catalog = artifact_catalog();
    let course = catalog
        .course_plan(CourseId::new(7).expect("course ID"), 1, 0)
        .expect("one-hole course");
    let account = create_account(&pool, "ArtifactHost", 1, 0x1000_0000).await;
    for (type_id, key, quantity) in [
        (PENNE_ABACUS, "e2e.artifact", 1_i32),
        (PENNE_ABACUS_MANA, "e2e.artifact.mana", 3),
    ] {
        sqlx::query(
            "INSERT INTO inventory_items (account_id, item_type_id, starter_key, quantity, inventory_class) \
             VALUES ($1, $2, $3, $4, 'consumable')",
        )
        .bind(account.account.id.get())
        .bind(i64::from(type_id))
        .bind(key)
        .bind(quantity)
        .execute(&pool)
        .await
        .expect("artifact inventory");
    }
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            catalog.clone(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: Some(SoloRuntimeConfig {
                    course,
                    catalog_fingerprint: catalog.fingerprint(),
                    loading_timeout: Duration::from_secs(30),
                    commit_timeout: Duration::from_secs(2),
                    max_strokes: 10,
                    startup_recovery_limit: IncompleteMatchAbortLimit::new(100)
                        .expect("recovery limit"),
                    shot_packets_per_window: 80,
                }),
                stroke_two: None,
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("retail match service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let token = issue_token(
        &pool,
        account.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut stream, key) = connect_game_retail(address).await;
    send_typed(
        &mut stream,
        key,
        1,
        &pangya_protocol::RetailGameAuth {
            username: b"ArtifactHost".to_vec(),
            user_id: u32::try_from(account.account.id.get()).expect("user id"),
            login_key: zeroize::Zeroizing::new(token.into_bytes()),
            client_version: pangya_protocol::US852_SERVER_VERSION.to_vec(),
            session_key: zeroize::Zeroizing::new(Vec::new()),
        },
    )
    .await;
    for _ in 0..RETAIL_BOOTSTRAP_FRAMES {
        let _ = receive_packet(&mut stream, key).await;
    }
    send_packet(&mut stream, key, 2, 4, &[1]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x004e);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x01f6);

    let (character_id, clubset_id): (i64, i64) = sqlx::query_as(
        "SELECT character_id, COALESCE(club_item_id, 0) FROM equipment_sets WHERE account_id = $1",
    )
    .bind(account.account.id.get())
    .fetch_one(&pool)
    .await
    .expect("equipped practice items");

    // Room create carries the artifact in its trailing four bytes.
    let mut writer = pangya_protocol::PacketWriter::default();
    writer.u8(0);
    writer.u32_le(30_000);
    writer.u32_le(600_000);
    writer.u8(1);
    writer.u8(0x13);
    writer.u8(1);
    writer.u8(1);
    writer.bytes(&[0; 5]);
    writer.pstring(b"Odd Wind", 64).expect("name");
    writer.pstring(b"", 64).expect("password");
    writer.u32_le(PENNE_ABACUS);
    send_packet(&mut stream, key, 3, 0x0008, &writer.into_inner()).await;
    let (opcode, created) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0049, "room created");
    assert!(
        created
            .windows(4)
            .any(|window| window == PENNE_ABACUS.to_le_bytes()),
        "the room record carries the artifact"
    );
    let _census = receive_packet(&mut stream, key).await;

    let mut practice_start = pangya_protocol::PacketWriter::default();
    practice_start.u8(7);
    practice_start.u32_le(u32::try_from(character_id).expect("character id"));
    practice_start.u32_le(0);
    practice_start.u32_le(u32::try_from(clubset_id).expect("clubset id"));
    practice_start.u32_le(0);
    send_packet(&mut stream, key, 4, 0x000c, &practice_start.into_inner()).await;
    let start: Vec<u16> = receive_frames_with(&mut stream, key, &[0x0052])
        .await
        .into_iter()
        .map(|(opcode, _)| opcode)
        .collect();
    assert!(start.contains(&0x0052), "match plan in {start:04x?}");

    send_packet(&mut stream, key, 5, 0x0011, &[]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x009e, "weather");
    let (opcode, wind) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x005b, "wind");
    // Penne Abacus allows odd metres only; the byte is metres minus one.
    assert!(
        wind.first()
            .is_some_and(|&strength| strength % 2 == 0 && strength <= 8),
        "odd-metre wind, got {wind:?}"
    );
    let (opcode, hole_intro) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0053, "hole intro");
    let connection_id = u32::from_le_bytes(
        hole_intro[..4]
            .try_into()
            .expect("hole intro connection ID"),
    );
    for _ in 0..3 {
        assert_eq!(receive_packet(&mut stream, key).await.0, 0x0115);
    }
    let mut shot = vec![0, 0];
    shot.extend_from_slice(&[1; 77]);
    send_packet(&mut stream, key, 6, 0x0012, &shot).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0055);
    let mut sync = pangya_protocol::PacketWriter::default();
    sync.u32_le(connection_id);
    sync.f32_le(1.0);
    sync.f32_le(0.0);
    sync.f32_le(1.0);
    sync.bytes(&[2, 0, 0]);
    sync.u32_le(1);
    sync.u32_le(1);
    sync.u32_le(0);
    sync.u32_le(0);
    sync.u16_le(10);
    sync.u8(0);
    send_packet(&mut stream, key, 7, 0x001b, &sync.into_inner()).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x006e);
    send_packet(&mut stream, key, 8, 0x001c, &[]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x00cc);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0063);
    send_packet(&mut stream, key, 9, 0x0031, &[]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0132);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0065);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0066, "settled");
    let _ = drain_available(&mut stream, key, Duration::from_millis(800)).await;

    let mana = |pool: PgPool| async move {
        sqlx::query_scalar::<_, i64>(
            "SELECT quantity FROM inventory_items WHERE account_id = $1 AND item_type_id = $2",
        )
        .bind(account.account.id.get())
        .bind(i64::from(PENNE_ABACUS_MANA))
        .fetch_one(&pool)
        .await
        .expect("mana")
    };
    assert_eq!(
        mana(pool.clone()).await,
        3,
        "nothing is spent before the game ends"
    );

    // The end-of-game report spends one mana and tells the client, before the statistics.
    send_packet(&mut stream, key, 10, 0x0006, &[0; 239]).await;
    let (opcode, update) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0216, "mana update");
    assert!(
        update
            .windows(4)
            .any(|window| window == PENNE_ABACUS_MANA.to_le_bytes()),
        "the update names the mana"
    );
    assert_eq!(
        receive_packet(&mut stream, key).await.0,
        0x0045,
        "statistics"
    );
    assert_eq!(mana(pool.clone()).await, 2, "one mana spent");

    // A repeated report spends nothing more.
    send_packet(&mut stream, key, 11, 0x0006, &[0; 239]).await;
    let _ = drain_available(&mut stream, key, Duration::from_millis(600)).await;
    assert_eq!(mana(pool.clone()).await, 2, "spent once");

    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// A Practice card under `retail-v1`: the client's shot-sync Pang is bounded and the clamp
/// recorded, and the card pays SuperSS's Practice reward (`GAME/practice.cpp:94-115, 277-301`).
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_practice_settles_retail_v1_with_bounded_client_pang(pool: PgPool) {
    let catalog = economy_catalog();
    let course = catalog
        .course_plan(CourseId::new(7).expect("course ID"), 1, 0)
        .expect("one-hole course");
    let account = create_account(&pool, "RewardHost", 1, 0x1000_0000).await;
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            catalog.clone(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: Some(SoloRuntimeConfig {
                    course,
                    catalog_fingerprint: catalog.fingerprint(),
                    loading_timeout: Duration::from_secs(30),
                    commit_timeout: Duration::from_secs(2),
                    max_strokes: 10,
                    startup_recovery_limit: IncompleteMatchAbortLimit::new(100)
                        .expect("recovery limit"),
                    shot_packets_per_window: 80,
                }),
                stroke_two: None,
                economy: None,
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: Some(pangya_game::RetailRewardConfig::default()),
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("retail match service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let token = issue_token(
        &pool,
        account.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut stream, key) = connect_game_retail(address).await;
    send_typed(
        &mut stream,
        key,
        1,
        &pangya_protocol::RetailGameAuth {
            username: b"RewardHost".to_vec(),
            user_id: u32::try_from(account.account.id.get()).expect("user id"),
            login_key: zeroize::Zeroizing::new(token.into_bytes()),
            client_version: pangya_protocol::US852_SERVER_VERSION.to_vec(),
            session_key: zeroize::Zeroizing::new(Vec::new()),
        },
    )
    .await;
    for _ in 0..RETAIL_BOOTSTRAP_FRAMES {
        let _ = receive_packet(&mut stream, key).await;
    }
    send_packet(&mut stream, key, 2, 4, &[1]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x004e);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x01f6);

    let (character_id, clubset_id): (i64, i64) = sqlx::query_as(
        "SELECT character_id, COALESCE(club_item_id, 0) FROM equipment_sets WHERE account_id = $1",
    )
    .bind(account.account.id.get())
    .fetch_one(&pool)
    .await
    .expect("equipped practice items");

    // Room create carries the artifact in its trailing four bytes.
    let mut writer = pangya_protocol::PacketWriter::default();
    writer.u8(0);
    writer.u32_le(30_000);
    writer.u32_le(600_000);
    writer.u8(1);
    writer.u8(0x13);
    writer.u8(1);
    writer.u8(1);
    writer.bytes(&[0; 5]);
    writer.pstring(b"Odd Wind", 64).expect("name");
    writer.pstring(b"", 64).expect("password");
    send_packet(&mut stream, key, 3, 0x0008, &writer.into_inner()).await;
    let (opcode, _created) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0049, "room created");
    let _census = receive_packet(&mut stream, key).await;

    let mut practice_start = pangya_protocol::PacketWriter::default();
    practice_start.u8(7);
    practice_start.u32_le(u32::try_from(character_id).expect("character id"));
    practice_start.u32_le(0);
    practice_start.u32_le(u32::try_from(clubset_id).expect("clubset id"));
    practice_start.u32_le(0);
    send_packet(&mut stream, key, 4, 0x000c, &practice_start.into_inner()).await;
    let start: Vec<u16> = receive_frames_with(&mut stream, key, &[0x0052])
        .await
        .into_iter()
        .map(|(opcode, _)| opcode)
        .collect();
    assert!(start.contains(&0x0052), "match plan in {start:04x?}");

    send_packet(&mut stream, key, 5, 0x0011, &[]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x009e, "weather");
    let (opcode, wind) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x005b, "wind");
    assert!(wind.first().is_some_and(|&strength| strength <= 8));
    let (opcode, hole_intro) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0053, "hole intro");
    let connection_id = u32::from_le_bytes(
        hole_intro[..4]
            .try_into()
            .expect("hole intro connection ID"),
    );
    for _ in 0..3 {
        assert_eq!(receive_packet(&mut stream, key).await.0, 0x0115);
    }
    let mut shot = vec![0, 0];
    shot.extend_from_slice(&[1; 77]);
    send_packet(&mut stream, key, 6, 0x0012, &shot).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0055);
    let mut sync = pangya_protocol::PacketWriter::default();
    sync.u32_le(connection_id);
    sync.f32_le(1.0);
    sync.f32_le(0.0);
    sync.f32_le(1.0);
    sync.bytes(&[2, 0, 0]);
    // 9 000 Pang in one sync: the 4 000 step, then the one-hole 1 500 cap.
    sync.u32_le(9000);
    sync.u32_le(0);
    sync.u32_le(pangya_protocol::SHOT_DISPLAY_HOLED | pangya_protocol::SHOT_DISPLAY_CLEAR_BONUS);
    sync.u32_le(0);
    sync.u16_le(10);
    sync.u8(0);
    send_packet(&mut stream, key, 7, 0x001b, &sync.into_inner()).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x006e);
    send_packet(&mut stream, key, 8, 0x001c, &[]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x00cc);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0063);
    send_packet(&mut stream, key, 9, 0x0031, &[]).await;
    // The Treasure Hunter meter (`0x0132`) precedes the finish.
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0132);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0065);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0066, "settled");
    let _ = drain_available(&mut stream, key, Duration::from_millis(800)).await;

    let (formula,): (String,) = sqlx::query_as(
        "SELECT reward_formula FROM matches m JOIN match_players mp ON mp.match_id = m.id \
         WHERE mp.account_id = $1",
    )
    .bind(account.account.id.get())
    .fetch_one(&pool)
    .await
    .expect("match");
    assert_eq!(formula, "retail-v1");
    let row: (i64, i64, i64, bool, i16, i64, i64) = sqlx::query_as(
        "SELECT client_pang, client_bonus_pang, pang_clamped, cleared, holes_reached, \
                paid_pang, paid_experience FROM match_player_rewards WHERE account_id = $1",
    )
    .bind(account.account.id.get())
    .fetch_one(&pool)
    .await
    .expect("reward record");
    // Practice keeps a third: 1 500 / 3 = 500 Pang, and a third of the Blue Moon clear bonus
    // (50 x 1 hole / 2 = 25), 8; one experience for the hole.
    assert_eq!(row, (1500, 0, 7500, true, 1, 508, 1));
    let (pang, experience): (i64, i64) =
        sqlx::query_as("SELECT pang, experience FROM profiles WHERE account_id = $1")
            .bind(account.account.id.get())
            .fetch_one(&pool)
            .await
            .expect("profile");
    assert_eq!((pang, experience), (508, 1));

    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// Without the mana to pay for it, the artifact is not put on the room.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_room_artifact_needs_mana(pool: PgPool) {
    let account = create_account(&pool, "NoMana", 1, 0x1000_0000).await;
    sqlx::query(
        "INSERT INTO inventory_items (account_id, item_type_id, starter_key, quantity, inventory_class) \
         VALUES ($1, $2, 'e2e.artifact', 1, 'consumable')",
    )
    .bind(account.account.id.get())
    .bind(i64::from(PENNE_ABACUS))
    .execute(&pool)
    .await
    .expect("artifact");
    let service = retail_economy_service_with_catalog(
        pool.clone(),
        Arc::new(M2Metrics::default()),
        artifact_catalog(),
    );
    let (address, shutdown, task) = start_service(service).await;
    let token = issue_token(
        &pool,
        account.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut stream, key) = connect_game_retail(address).await;
    send_typed(
        &mut stream,
        key,
        1,
        &pangya_protocol::RetailGameAuth {
            username: b"NoMana".to_vec(),
            user_id: u32::try_from(account.account.id.get()).expect("user id"),
            login_key: zeroize::Zeroizing::new(token.into_bytes()),
            client_version: pangya_protocol::US852_SERVER_VERSION.to_vec(),
            session_key: zeroize::Zeroizing::new(Vec::new()),
        },
    )
    .await;
    for _ in 0..RETAIL_BOOTSTRAP_FRAMES {
        let _ = receive_packet(&mut stream, key).await;
    }
    send_packet(&mut stream, key, 2, 4, &[1]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x004e);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x01f6);
    let mut writer = pangya_protocol::PacketWriter::default();
    writer.u8(0);
    writer.u32_le(30_000);
    writer.u32_le(600_000);
    writer.u8(4);
    writer.u8(0);
    writer.u8(3);
    writer.u8(1);
    writer.bytes(&[0; 5]);
    writer.pstring(b"No Mana", 64).expect("name");
    writer.pstring(b"", 64).expect("password");
    writer.u32_le(PENNE_ABACUS);
    send_packet(&mut stream, key, 3, 0x0008, &writer.into_inner()).await;
    let (opcode, created) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0049, "room still created");
    assert!(
        !created
            .windows(4)
            .any(|window| window == PENNE_ABACUS.to_le_bytes()),
        "no artifact without mana"
    );
    let _ = drain_available(&mut stream, key, Duration::from_millis(500)).await;

    // The `0x000A` artifact setting (tag 13) is refused the same way...
    let mut edit = vec![0xff, 0xff, 1, 13];
    edit.extend_from_slice(&PENNE_ABACUS.to_le_bytes());
    send_packet(&mut stream, key, 4, 0x000a, &edit).await;
    assert!(
        drain_available(&mut stream, key, Duration::from_millis(500))
            .await
            .is_empty(),
        "refused without mana"
    );
    // ...and accepted once the master holds mana for it.
    sqlx::query(
        "INSERT INTO inventory_items (account_id, item_type_id, starter_key, quantity, inventory_class) \
         VALUES ($1, $2, 'e2e.artifact.mana', 1, 'consumable')",
    )
    .bind(account.account.id.get())
    .bind(i64::from(PENNE_ABACUS_MANA))
    .execute(&pool)
    .await
    .expect("mana");
    send_packet(&mut stream, key, 5, 0x000a, &edit).await;
    // `0x004A` has no artifact field (PacketDoc `server/004a.ksy`, SuperSS `pacote04A`); the
    // room list does. The accepted edit is announced like any other.
    let frames = receive_frames_with(&mut stream, key, &[0x004a]).await;
    assert!(
        frames.iter().any(|(opcode, _)| *opcode == 0x004a),
        "accepted edit is announced: {:04x?}",
        frames.iter().map(|(opcode, _)| *opcode).collect::<Vec<_>>()
    );
    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// A real client cannot start a versus room holding fewer players than its capacity, and the
/// smallest capacity its Make Room dialog offers is two. So the only match a real client can ever
/// begin is a two-player one, and this drives exactly that over TCP: two authenticated retail
/// clients, a full versus room, both ready, then all eighteen holes played turn by turn and
/// settled.
///
/// This supersedes the pin that the retail start built a `BeginSoloMatch` for whoever pressed
/// Start. What it asserts instead is the property that pin existed to expose: **both** accounts
/// are participants and both are paid once for the completed full card.
/// Issue #1: during a two-player stroke match, each player's aim, power shot, club change,
/// item use and pause reach both participants, in the order they were sent, over encrypted TCP.
/// Two retail clients in one two-player stroke match: created, joined, readied and started,
/// optionally past the hole-loaded barrier.
struct RetailPair {
    shutdown: CancellationToken,
    task: tokio::task::JoinHandle<Result<(), pangya_game::GameRuntimeError>>,
    host: TcpStream,
    host_key: u8,
    host_id: u32,
    guest: TcpStream,
    guest_key: u8,
    guest_id: u32,
    guest_account: AccountId,
    host_account: AccountId,
    /// The service's live board, as the admin API would read it.
    live: pangya_domain::LiveBoard,
}

async fn retail_two_player_match(pool: &PgPool, prefix: &str, loaded: bool) -> RetailPair {
    let catalog = economy_catalog();
    let course = catalog
        .course_plan(CourseId::new(7).expect("course ID"), 1, 0)
        .expect("one-hole course");
    retail_two_player_match_with(pool, prefix, loaded, catalog, course).await
}

/// [`retail_two_player_match`] over a given catalog and one-hole course plan.
async fn retail_two_player_match_with(
    pool: &PgPool,
    prefix: &str,
    loaded: bool,
    catalog: Catalog,
    course: MatchPlan,
) -> RetailPair {
    let host_name = format!("{prefix}Host");
    let guest_name = format!("{prefix}Guest");
    let owner = create_account(pool, &host_name, 1, 0x1000_0000).await;
    let visitor = create_account(pool, &guest_name, 1, 0x1000_0000).await;
    let live = pangya_domain::LiveBoard::default();
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            catalog.clone(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 400,
                    outbound_room_event_capacity: 256,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: Some(StrokeRuntimeConfig {
                    course,
                    catalog_fingerprint: catalog.fingerprint(),
                    loading_timeout: Duration::from_secs(30),
                    turn_timeout: Duration::from_secs(60),
                    game_timeout: Duration::from_secs(300),
                    commit_timeout: Duration::from_secs(10),
                    max_strokes: 30,
                    startup_recovery_limit: IncompleteMatchAbortLimit::new(100)
                        .expect("recovery limit"),
                    shot_packets_per_window: 120,
                }),
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("retail pair service")
        .with_live_board(live.clone()),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut host, host_key, host_id) =
        connect_retail_social_client(pool, address, owner.account.id, &host_name).await;
    let (mut guest, guest_key, guest_id) =
        connect_retail_social_client(pool, address, visitor.account.id, &guest_name).await;
    let mut create = pangya_protocol::PacketWriter::default();
    create.u8(0);
    create.u32_le(30_000);
    create.u32_le(600_000);
    create.u8(2);
    create.u8(0);
    create.u8(1);
    create.u8(0);
    create.bytes(&[0; 5]);
    create.pstring(b"Pair", 64).expect("room name");
    create.pstring(b"", 64).expect("room password");
    send_packet(&mut host, host_key, 3, 0x0008, &create.into_inner()).await;
    let (opcode, joined) = receive_packet(&mut host, host_key).await;
    assert_eq!(
        (opcode, u16::from_le_bytes([joined[0], joined[1]])),
        (0x0049, 0)
    );
    let room_number =
        u16::from_le_bytes([joined[2 + 64 + 5 + 17 + 3], joined[2 + 64 + 5 + 17 + 4]]);
    let _ = drain_available(&mut host, host_key, Duration::from_millis(600)).await;
    let mut join = pangya_protocol::PacketWriter::default();
    join.u16_le(room_number);
    join.pstring(b"", 64).expect("join password");
    send_packet(&mut guest, guest_key, 3, 0x0009, &join.into_inner()).await;
    let _ = drain_available(&mut guest, guest_key, Duration::from_millis(600)).await;
    let _ = drain_available(&mut host, host_key, Duration::from_millis(600)).await;
    send_packet(&mut guest, guest_key, 4, 0x000d, &[0]).await;
    let _ = drain_available(&mut guest, guest_key, Duration::from_millis(600)).await;
    let _ = drain_available(&mut host, host_key, Duration::from_millis(600)).await;
    send_packet(&mut host, host_key, 4, 0x000e, &0_u32.to_le_bytes()).await;
    // Each start sequence ends with the census modification addressed to that player
    // (`0x0048` kind 3). Waiting for it, rather than for a fixed window, keeps a late start
    // frame from landing in a caller's first assertion on a loaded runner (#140).
    let started = |frames: &[(u16, Vec<u8>)]| {
        frames
            .iter()
            .any(|(opcode, body)| *opcode == 0x0048 && body.first() == Some(&3))
    };
    for (stream, key) in [(&mut host, host_key), (&mut guest, guest_key)] {
        let frames = drain_frames_until_seen(stream, key, Duration::from_secs(15), started).await;
        assert!(started(&frames), "start sequence: {frames:04x?}");
    }
    if loaded {
        send_packet(&mut host, host_key, 5, 0x0011, &[]).await;
        send_packet(&mut guest, guest_key, 5, 0x0011, &[]).await;
        // The hole opens with weather, wind, `0x0053` and three `0x0115` rate tables, the
        // last frame before play.
        let opened = |frames: &[(u16, Vec<u8>)]| {
            frames
                .iter()
                .filter(|(opcode, _)| *opcode == 0x0115)
                .count()
                == 3
        };
        for (stream, key) in [(&mut host, host_key), (&mut guest, guest_key)] {
            let frames =
                drain_frames_until_seen(stream, key, Duration::from_secs(15), opened).await;
            assert!(opened(&frames), "hole opening: {frames:04x?}");
        }
    }
    RetailPair {
        shutdown,
        task,
        host,
        host_key,
        host_id,
        guest,
        guest_key,
        guest_id,
        guest_account: visitor.account.id,
        host_account: owner.account.id,
        live,
    }
}

/// The live board a read-only admin view reads follows each player's hole: the hole's wind and
/// course once it opens, the client's hole information (`0x001A`), the player's own ball from its
/// shot sync (`0x001B`), and nothing once the player is out of the match.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_live_board_follows_the_current_hole(pool: PgPool) {
    let mut pair = retail_two_player_match(&pool, "LiveBoard", true).await;
    let opened = pair.live.get(pair.host_account).expect("host on the board");
    // The room was opened on course ordinal 0, the first hole of its card.
    assert_eq!((opened.course, opened.hole_index), (Some(0), Some(0)));
    assert!(opened.wind.is_some() && opened.weather.is_some());
    // Hole information: number, par, tee, pin.
    let mut info = vec![3_u8];
    info.extend_from_slice(&0_u32.to_le_bytes());
    info.extend_from_slice(&0_u32.to_le_bytes());
    info.push(4);
    for value in [10.0_f32, 20.0, 40.0, 60.0] {
        info.extend_from_slice(&value.to_le_bytes());
    }
    send_packet(&mut pair.host, pair.host_key, 6, 0x001a, &info).await;
    // The host's own shot sync, then one naming another player, which is not the host's ball.
    let sync = |connection_id: u32, x: f32| {
        let mut body = connection_id.to_le_bytes().to_vec();
        for value in [x, 2.5_f32, 50.0] {
            body.extend_from_slice(&value.to_le_bytes());
        }
        body.extend_from_slice(&[2, 0, 0]);
        body.extend_from_slice(&[0; 12]);
        // Shot flags: one power shot (SuperSS `ShotSyncData::state_shot.shot`).
        body.extend_from_slice(&(1_u32 << 12).to_le_bytes());
        body.extend_from_slice(&[0; 3]);
        body
    };
    // The committed shot: subtype 0, then SuperSS `ShotData` for a 1W Tomahawk with the power
    // bar at 490 (a 13/14 gauge), spin click 0.3 and curve click -0.1.
    let mut commit = 0_u16.to_le_bytes().to_vec();
    for value in [490.0_f32, 140.0, -0.1, 0.3] {
        commit.extend_from_slice(&value.to_le_bytes());
    }
    commit.push(1);
    commit.extend_from_slice(&(1_u32 << 4).to_le_bytes());
    commit.extend_from_slice(&[0; 4]);
    commit.extend_from_slice(&0.05_f32.to_le_bytes());
    commit.extend_from_slice(&[0; 8]);
    commit.push(0);
    commit.extend_from_slice(&[0; 24]);
    send_packet(&mut pair.host, pair.host_key, 7, 0x0012, &commit).await;
    send_packet(
        &mut pair.host,
        pair.host_key,
        8,
        0x001b,
        &sync(pair.host_id, 30.0),
    )
    .await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let hole = loop {
        let hole = pair.live.get(pair.host_account).expect("host on the board");
        if hole.stroke == 1 || tokio::time::Instant::now() >= deadline {
            break hole;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!((hole.hole, hole.par), (Some(3), Some(4)));
    assert_eq!(hole.pin.map(|pin| (pin.x, pin.z)), Some((40.0, 60.0)));
    assert_eq!(
        hole.ball.map(|ball| (ball.x, ball.y, ball.z)),
        Some((30.0, Some(2.5), 50.0))
    );
    assert_eq!((hole.lie, hole.stroke), (Some(2), 1));
    // The last shot as the client reported it: club, gauge, click, special shot and the power
    // shot from the sync.
    let shot = hole.last_shot.expect("last shot");
    assert_eq!(
        (shot.club_index, shot.special_shot, shot.power_shots),
        (Some(0), Some(1 << 4), Some(1))
    );
    assert!((shot.gauge_fraction.expect("gauge") - 130.0 / 140.0).abs() < 1e-6);
    assert_eq!(
        (shot.spin, shot.curve, shot.aim),
        (Some(0.3), Some(-0.1), Some(0.05))
    );
    // The client's end data, where it sends it, adds its own range and launch power.
    let mut end = vec![0_u8; 87];
    end[0..4].copy_from_slice(&0.94_f32.to_le_bytes());
    end[63..67].copy_from_slice(&325.27_f32.to_le_bytes());
    end[67..71].copy_from_slice(&288.0_f32.to_le_bytes());
    send_packet(&mut pair.host, pair.host_key, 9, 0x012f, &end).await;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let ended = loop {
        let ended = pair
            .live
            .get(pair.host_account)
            .and_then(|hole| hole.last_shot)
            .and_then(|shot| shot.end);
        if ended.is_some() || tokio::time::Instant::now() >= deadline {
            break ended.expect("end data on the board");
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!((ended.power_club, ended.power_factor), (288.0, 325.27));
    // Leaving the room ends the host's entry.
    drop(pair.host);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while pair.live.get(pair.host_account).is_some() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(pair.live.get(pair.host_account).is_none());
    drop(pair.guest);
    pair.shutdown.cancel();
    let _ = pair.task.await;
}

/// Issue #24: whichever way a player leaves a two-player match (room leave or dropped
/// connection, while loading or mid-hole, before or after the other finished loading), the
/// remaining player is told who left (`0x0061`, `0x0040`), the match settles by forfeit with the
/// usual `0x0065`/`0x0066`, a quitter who used Leave keeps its session in the lobby, and a later
/// `0x0037` is harmless.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_quit_paths_never_strand_the_remaining_player(pool: PgPool) {
    #[derive(Clone, Copy, Debug)]
    enum When {
        MidHole,
        LoadingBeforeHost,
        LoadingAfterHost,
    }
    for (label, when, leave) in [
        ("MidLeave", When::MidHole, true),
        ("MidDrop", When::MidHole, false),
        ("LoadLeave", When::LoadingBeforeHost, true),
        ("LoadDrop", When::LoadingBeforeHost, false),
        ("LateDrop", When::LoadingAfterHost, false),
    ] {
        let mut pair =
            retail_two_player_match(&pool, &format!("Q{label}"), matches!(when, When::MidHole))
                .await;
        if matches!(when, When::LoadingAfterHost) {
            send_packet(&mut pair.host, pair.host_key, 5, 0x0011, &[]).await;
            assert!(
                drain_frames(&mut pair.host, pair.host_key, Duration::from_millis(600))
                    .await
                    .is_empty(),
                "{label}: one loaded player waits"
            );
        }
        if leave {
            send_packet(&mut pair.guest, pair.guest_key, 9, 0x000f, &[]).await;
            let quitter = receive_frames(&mut pair.guest, pair.guest_key, 2).await;
            let opcodes: Vec<u16> = quitter.iter().map(|(opcode, _)| *opcode).collect();
            assert_eq!(
                opcodes,
                vec![0x004c, 0x0047],
                "{label}: the quitter is returned to the lobby"
            );
            send_packet(&mut pair.guest, pair.guest_key, 10, 0x005c, &[]).await;
            assert_eq!(
                receive_packet(&mut pair.guest, pair.guest_key).await.0,
                0x00ba,
                "{label}: quitter session lives"
            );
        } else {
            drop(pair.guest);
        }
        // Still loading, the host hears only who left; otherwise the match settles at once.
        let mut host = if matches!(when, When::LoadingBeforeHost) {
            receive_frames(&mut pair.host, pair.host_key, 2).await
        } else {
            receive_frames_with(&mut pair.host, pair.host_key, &[0x0066]).await
        };
        assert_eq!(
            host[0],
            (0x0061, pair.guest_id.to_le_bytes().to_vec()),
            "{label}: who left"
        );
        assert_eq!(host[1].0, 0x0040, "{label}: the left-game notice");
        assert_eq!(host[1].1[0], 2, "{label}: notice subtype");
        if matches!(when, When::LoadingBeforeHost) {
            assert_eq!(host.len(), 2, "{label}: nothing else while still loading");
            send_packet(&mut pair.host, pair.host_key, 15, 0x0011, &[]).await;
            host.extend(receive_frames_with(&mut pair.host, pair.host_key, &[0x0066]).await);
        }
        // The treasure draw (`0x0133`) sits between the hole marker and the standings.
        let opcodes: Vec<u16> = host
            .iter()
            .map(|(opcode, _)| *opcode)
            .filter(|opcode| *opcode != 0x0133)
            .collect();
        assert_eq!(
            &opcodes[opcodes.len() - 2..],
            &[0x0065, 0x0066],
            "{label}: the survivor's match settles: {opcodes:04x?}"
        );
        let (_, finish) = host.last().expect("finish");
        assert_eq!(
            &finish[1..5],
            &pair.host_id.to_le_bytes(),
            "{label}: the survivor ranks first"
        );
        let forfeits: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM match_players mp JOIN matches m ON m.id = mp.match_id \
             WHERE mp.account_id = $1 AND m.status = 'committed' AND mp.quit",
        )
        .bind(pair.guest_account.get())
        .fetch_one(&pool)
        .await
        .expect("forfeit row");
        assert_eq!(
            forfeits, 1,
            "{label}: the quitter's forfeit is settled durably"
        );
        // Last-player teardown from the remaining client is harmless after settlement.
        send_packet(&mut pair.host, pair.host_key, 20, 0x0037, &[]).await;
        send_packet(&mut pair.host, pair.host_key, 21, 0x005c, &[]).await;
        assert_eq!(
            receive_frames(&mut pair.host, pair.host_key, 1)
                .await
                .iter()
                .map(|(opcode, _)| *opcode)
                .collect::<Vec<_>>(),
            vec![0x00ba],
            "{label}: 0x0037 is accepted silently and the session lives"
        );
        drop(pair.host);
        pair.shutdown.cancel();
        assert!(pair.task.await.expect("join").is_ok());
    }
}

/// Issue #24: lifetime statistics. A finisher's end-of-match `0x0006` is recorded once,
/// bounded by the settlement, and answered with the updated `0x0045`; a quitter, who never sends
/// one, is recorded at settlement as played and disconnected.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_match_statistics_record_once_and_answer_0045(pool: PgPool) {
    fn report(putts: u32, best_drive: f32) -> Vec<u8> {
        // PacketDoc `common/user_course_result_data.ksy`: 239 bytes, named fields first.
        let mut writer = pangya_protocol::PacketWriter::default();
        for value in [0_u32, putts, 95, 40] {
            writer.u32_le(value);
        }
        writer.f32_le(best_drive);
        for value in [1_u32, 0, 0, 230, 1, 1, 0] {
            writer.u32_le(value);
        }
        writer.u16_le(0);
        for value in [1_u32, 0, 1, 0] {
            writer.u32_le(value);
        }
        writer.f32_le(0.0);
        writer.f32_le(0.0);
        writer.u32_le(u32::MAX);
        writer.bytes(&[0; 161]);
        writer.into_inner()
    }
    async fn totals(pool: &PgPool, account: i64) -> Option<(i64, i64, i64, i64, i64, f32)> {
        sqlx::query_as(
            "SELECT strokes, putts, holes, games_played, disconnects, best_drive \
             FROM player_statistics WHERE account_id = $1",
        )
        .bind(account)
        .fetch_optional(pool)
        .await
        .expect("statistics row")
    }

    // Both play the hole out: one shot each, then both hole out.
    let mut pair = retail_two_player_match(&pool, "Stat", true).await;
    let mut shot = vec![0, 0];
    shot.extend_from_slice(&[0xab; 62]);
    for (stream, key) in [
        (&mut pair.host, pair.host_key),
        (&mut pair.guest, pair.guest_key),
    ] {
        send_packet(stream, key, 6, 0x0012, &shot).await;
        send_packet(stream, key, 7, 0x001c, &[]).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
    send_packet(&mut pair.host, pair.host_key, 8, 0x0031, &[]).await;
    send_packet(&mut pair.guest, pair.guest_key, 8, 0x0031, &[]).await;
    for (stream, key) in [
        (&mut pair.host, pair.host_key),
        (&mut pair.guest, pair.guest_key),
    ] {
        let frames = drain_frames_until(stream, key, 0x0066, Duration::from_secs(15)).await;
        assert!(
            frames.iter().any(|(opcode, _)| *opcode == 0x0066),
            "settled: {frames:04x?}"
        );
    }
    let host_account: i64 = sqlx::query_scalar(
        "SELECT mp.account_id FROM match_players mp WHERE mp.participant_order = 0",
    )
    .fetch_one(&pool)
    .await
    .expect("host account");
    assert_eq!(
        totals(&pool, host_account).await,
        None,
        "nothing before the report"
    );

    // The client claims two putts on a one-stroke card: the settlement caps it at one.
    send_packet(&mut pair.host, pair.host_key, 9, 0x0006, &report(2, 230.5)).await;
    let frames = receive_frames_with(&mut pair.host, pair.host_key, &[0x0045]).await;
    let (_, record) = frames
        .iter()
        .find(|(opcode, _)| *opcode == 0x0045)
        .unwrap_or_else(|| panic!("0x0045 answers the report: {frames:04x?}"));
    let word = |at: usize| u32::from_le_bytes(record[at..at + 4].try_into().expect("u32"));
    assert_eq!(
        (word(0), word(4)),
        (0, 1),
        "shots exclude the one bounded putt"
    );
    assert_eq!(f32::from_bits(word(16)), 230.5, "longest drive");
    assert_eq!(word(36), 1, "holes");
    assert_eq!(
        totals(&pool, host_account).await,
        Some((0, 1, 1, 1, 0, 230.5)),
        "recorded from the settlement and the bounded report"
    );
    send_packet(&mut pair.host, pair.host_key, 10, 0x0006, &report(0, 300.0)).await;
    assert!(
        !drain_available(&mut pair.host, pair.host_key, Duration::from_millis(800))
            .await
            .contains(&0x0045),
        "a repeated report records nothing"
    );
    assert_eq!(
        totals(&pool, host_account).await,
        Some((0, 1, 1, 1, 0, 230.5))
    );
    drop(pair.host);
    drop(pair.guest);
    pair.shutdown.cancel();
    assert!(pair.task.await.expect("join").is_ok());

    // A quitter never reports; it is recorded at settlement as played and disconnected.
    let mut pair = retail_two_player_match(&pool, "StatQuit", true).await;
    send_packet(&mut pair.guest, pair.guest_key, 9, 0x000f, &[]).await;
    let _ = drain_frames(&mut pair.guest, pair.guest_key, Duration::from_millis(1000)).await;
    let frames = drain_frames_until(
        &mut pair.host,
        pair.host_key,
        0x0066,
        Duration::from_secs(15),
    )
    .await;
    assert!(
        frames.iter().any(|(opcode, _)| *opcode == 0x0066),
        "settled: {frames:04x?}"
    );
    assert_eq!(
        totals(&pool, pair.guest_account.get()).await,
        Some((0, 0, 0, 1, 1, 0.0)),
        "the quitter's match counts as played and disconnected"
    );
    drop(pair.host);
    drop(pair.guest);
    pair.shutdown.cancel();
    assert!(pair.task.await.expect("join").is_ok());
}

/// Issue #24: a stroke match seats up to four. Four encrypted clients start one hole, the
/// second seat quits on its own turn, and the other three are told who left, are handed the turn
/// in roster order, play on, and settle with standings for all four seats, the quitter last.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_four_seat_match_plays_on_after_a_quit_and_settles_every_seat(pool: PgPool) {
    let catalog = economy_catalog();
    let course = catalog
        .course_plan(CourseId::new(7).expect("course ID"), 1, 0)
        .expect("one-hole course");
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            catalog.clone(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 400,
                    outbound_room_event_capacity: 256,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: Some(StrokeRuntimeConfig {
                    course,
                    catalog_fingerprint: catalog.fingerprint(),
                    loading_timeout: Duration::from_secs(30),
                    turn_timeout: Duration::from_secs(60),
                    game_timeout: Duration::from_secs(300),
                    commit_timeout: Duration::from_secs(10),
                    max_strokes: 30,
                    startup_recovery_limit: IncompleteMatchAbortLimit::new(100)
                        .expect("recovery limit"),
                    shot_packets_per_window: 120,
                }),
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("four-seat service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let mut accounts = Vec::new();
    let mut seats = Vec::new();
    for name in ["FourHost", "FourQuit", "FourThird", "FourLast"] {
        let account = create_account(&pool, name, 1, 0x1000_0000).await;
        let (stream, key, id) =
            connect_retail_social_client(&pool, address, account.account.id, name).await;
        accounts.push(account.account.id);
        seats.push((stream, key, id));
    }
    let ids: Vec<u32> = seats.iter().map(|(_, _, id)| *id).collect();

    // PacketDoc client 0008: unknown, shot timer, game timer, max players (four), type, holes.
    let mut create = pangya_protocol::PacketWriter::default();
    create.u8(0);
    create.u32_le(30_000);
    create.u32_le(600_000);
    create.u8(4);
    create.u8(0);
    create.u8(1);
    create.u8(0);
    create.bytes(&[0; 5]);
    create.pstring(b"Four", 64).expect("room name");
    create.pstring(b"", 64).expect("room password");
    {
        let (host, host_key, _) = &mut seats[0];
        send_packet(host, *host_key, 3, 0x0008, &create.into_inner()).await;
    }
    let (opcode, joined) = {
        let (host, host_key, _) = &mut seats[0];
        receive_packet(host, *host_key).await
    };
    assert_eq!(
        (opcode, u16::from_le_bytes([joined[0], joined[1]])),
        (0x0049, 0)
    );
    let room_number =
        u16::from_le_bytes([joined[2 + 64 + 5 + 17 + 3], joined[2 + 64 + 5 + 17 + 4]]);
    async fn drain_all(seats: &mut [(TcpStream, u8, u32)], budget: Duration) {
        for (stream, key, _) in seats.iter_mut() {
            let _ = drain_available(stream, *key, budget).await;
        }
    }
    drain_all(&mut seats, Duration::from_millis(400)).await;
    for seat in 1..4 {
        let mut join = pangya_protocol::PacketWriter::default();
        join.u16_le(room_number);
        join.pstring(b"", 64).expect("join password");
        let (stream, key, _) = &mut seats[seat];
        send_packet(stream, *key, 3, 0x0009, &join.into_inner()).await;
        drain_all(&mut seats, Duration::from_millis(400)).await;
        let (stream, key, _) = &mut seats[seat];
        send_packet(stream, *key, 4, 0x000d, &[0]).await;
        drain_all(&mut seats, Duration::from_millis(400)).await;
    }
    {
        let (host, host_key, _) = &mut seats[0];
        send_packet(host, *host_key, 4, 0x000e, &0_u32.to_le_bytes()).await;
    }
    drain_all(&mut seats, Duration::from_millis(1200)).await;
    let (matches, players): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM matches), (SELECT count(*) FROM match_players)",
    )
    .fetch_one(&pool)
    .await
    .expect("match rows");
    assert_eq!(
        (matches, players),
        (1, 4),
        "one durable match seats all four"
    );

    // Everyone loads; the hole opens on the host's turn for all four.
    for (stream, key, _) in &mut seats {
        send_packet(stream, *key, 5, 0x0011, &[]).await;
    }
    for (index, (stream, key, _)) in seats.iter_mut().enumerate() {
        let frames = receive_frames_with(stream, *key, &[0x0053]).await;
        assert!(
            frames.contains(&(0x0053, ids[0].to_le_bytes().to_vec())),
            "seat {index} is told the host opens the hole: {frames:04x?}"
        );
    }

    let mut committed_shot = vec![0, 0];
    committed_shot.extend_from_slice(&[0xab; 62]);
    // One shot ends the shooter's turn and hands it to the next seat in roster order.
    async fn shoot(
        seats: &mut [(TcpStream, u8, u32)],
        shooter: usize,
        next: usize,
        salt: u8,
        shot: &[u8],
    ) {
        let (stream, key, _) = &mut seats[shooter];
        send_packet(stream, *key, salt, 0x0012, shot).await;
        send_packet(stream, *key, salt.wrapping_add(1), 0x001c, &[]).await;
        let next_id = seats[next].2;
        for (index, (stream, key, _)) in seats.iter_mut().enumerate() {
            let frames = receive_frames_with(stream, *key, &[0x0063]).await;
            assert!(
                frames.contains(&(0x0063, next_id.to_le_bytes().to_vec())),
                "seat {index} sees the turn pass from seat {shooter} to seat {next}: {frames:04x?}"
            );
        }
    }
    shoot(&mut seats, 0, 1, 6, &committed_shot).await;

    // Seat two quits on its own turn: the session returns to the lobby and stays alive.
    let (mut quitter, quitter_key, quitter_id) = seats.remove(1);
    send_packet(&mut quitter, quitter_key, 9, 0x000f, &[]).await;
    let left: Vec<u16> = receive_frames(&mut quitter, quitter_key, 2)
        .await
        .iter()
        .map(|(opcode, _)| *opcode)
        .collect();
    assert_eq!(
        left,
        vec![0x004c, 0x0047],
        "the quitter is returned to the lobby"
    );
    for (index, (stream, key, _)) in seats.iter_mut().enumerate() {
        let frames = receive_frames_with(stream, *key, &[0x0061, 0x0040, 0x0063]).await;
        assert_eq!(
            frames.first(),
            Some(&(0x0061, quitter_id.to_le_bytes().to_vec())),
            "remaining seat {index} is told who left: {frames:04x?}"
        );
        assert_eq!(
            frames[1].0, 0x0040,
            "remaining seat {index}: the left-game notice"
        );
        assert!(
            frames.contains(&(0x0063, ids[2].to_le_bytes().to_vec())),
            "remaining seat {index}: the quitter's turn passes to the third seat: {frames:04x?}"
        );
        assert!(
            !frames
                .iter()
                .any(|(opcode, _)| matches!(opcode, 0x0065 | 0x0066)),
            "remaining seat {index}: three players play on: {frames:04x?}"
        );
    }

    // Now `seats` is host, third, last.
    shoot(&mut seats, 1, 2, 12, &committed_shot).await;
    shoot(&mut seats, 2, 0, 14, &committed_shot).await;
    for (index, salt) in [(0_usize, 20_u8), (1, 21)] {
        let (stream, key, _) = &mut seats[index];
        send_packet(stream, *key, salt, 0x0031, &[]).await;
        drain_all(&mut seats, Duration::from_millis(800)).await;
    }
    {
        let (stream, key, _) = &mut seats[2];
        send_packet(stream, *key, 22, 0x0031, &[]).await;
    }
    let expected_order = [ids[0], ids[2], ids[3], quitter_id];
    for (index, (stream, key, _)) in seats.iter_mut().enumerate() {
        let frames = drain_frames_until(stream, *key, 0x0066, Duration::from_secs(15)).await;
        let (_, finish) = frames
            .iter()
            .find(|(opcode, _)| *opcode == 0x0066)
            .unwrap_or_else(|| panic!("seat {index} gets standings: {frames:04x?}"));
        // RetailMatchFinish: a count, then 33-byte entries best place first.
        assert_eq!(finish[0], 4, "seat {index}: standings cover all four seats");
        let order: Vec<u32> = (0..4)
            .map(|entry| {
                let at = 1 + entry * 33;
                u32::from_le_bytes(finish[at..at + 4].try_into().expect("id"))
            })
            .collect();
        assert_eq!(
            order, expected_order,
            "seat {index}: places by strokes, quitter last"
        );
        let places: Vec<u8> = (0..4).map(|entry| finish[1 + entry * 33 + 4]).collect();
        assert_eq!(places, [1, 2, 3, 4], "seat {index}: places");
    }

    type SeatRow = (i64, i16, Option<i16>, Option<String>, bool);
    let rows: Vec<SeatRow> = sqlx::query_as(
        "SELECT mp.account_id, mp.participant_order, mp.place, mp.completion, mp.quit \
         FROM match_players mp JOIN matches m ON m.id = mp.match_id \
         WHERE m.status = 'committed' ORDER BY mp.participant_order",
    )
    .fetch_all(&pool)
    .await
    .expect("settled seats");
    assert_eq!(
        rows,
        vec![
            (
                accounts[0].get(),
                0,
                Some(1),
                Some("holed".to_owned()),
                false
            ),
            (
                accounts[1].get(),
                1,
                Some(4),
                Some("disconnect".to_owned()),
                true
            ),
            (
                accounts[2].get(),
                2,
                Some(2),
                Some("holed".to_owned()),
                false
            ),
            (
                accounts[3].get(),
                3,
                Some(3),
                Some("holed".to_owned()),
                false
            ),
        ],
        "every seat settles once, the quitter as a forfeit ranked last"
    );

    send_packet(&mut quitter, quitter_key, 10, 0x005c, &[]).await;
    assert_eq!(
        receive_packet(&mut quitter, quitter_key).await.0,
        0x00ba,
        "the quitter's session lives"
    );
    drop(quitter);
    drop(seats);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_match_actions_reach_every_participant_in_order(pool: PgPool) {
    let catalog = economy_catalog();
    let course = catalog
        .course_plan(CourseId::new(7).expect("course ID"), 1, 0)
        .expect("one-hole course");
    let owner = create_account(&pool, "RelayHost", 1, 0x1000_0000).await;
    let guest = create_account(&pool, "RelayGuest", 1, 0x1000_0000).await;
    // Two of consumable 0x1a000001 owned, one of them equipped: one use this match.
    let consumable: i64 = sqlx::query_scalar(
        "INSERT INTO inventory_items (account_id, item_type_id, starter_key, quantity, inventory_class) \
         VALUES ($1, 0x1a000001, 'e2e.relay.item', 2, 'consumable') RETURNING id",
    )
    .bind(owner.account.id.get())
    .fetch_one(&pool)
    .await
    .expect("consumable");
    sqlx::query(
        "INSERT INTO player_equipment_slots (account_id, slot_family, slot_index, inventory_item_id, item_type_id) \
         VALUES ($1, 'consumable', 0, $2, 0x1a000001)",
    )
    .bind(owner.account.id.get())
    .bind(consumable)
    .execute(&pool)
    .await
    .expect("equip consumable");
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            catalog.clone(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 400,
                    outbound_room_event_capacity: 256,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: Some(StrokeRuntimeConfig {
                    course,
                    catalog_fingerprint: catalog.fingerprint(),
                    loading_timeout: Duration::from_secs(30),
                    turn_timeout: Duration::from_secs(60),
                    game_timeout: Duration::from_secs(300),
                    commit_timeout: Duration::from_secs(10),
                    max_strokes: 30,
                    startup_recovery_limit: IncompleteMatchAbortLimit::new(100)
                        .expect("recovery limit"),
                    shot_packets_per_window: 120,
                }),
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("retail relay service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut host, host_key, host_id) =
        connect_retail_social_client(&pool, address, owner.account.id, "RelayHost").await;
    let (mut guest_stream, guest_key, guest_id) =
        connect_retail_social_client(&pool, address, guest.account.id, "RelayGuest").await;

    let mut create = pangya_protocol::PacketWriter::default();
    create.u8(0);
    create.u32_le(30_000);
    create.u32_le(600_000);
    create.u8(2);
    create.u8(0);
    create.u8(1);
    create.u8(0);
    create.bytes(&[0; 5]);
    create.pstring(b"Relay", 64).expect("room name");
    create.pstring(b"", 64).expect("room password");
    send_packet(&mut host, host_key, 3, 0x0008, &create.into_inner()).await;
    let (opcode, joined) = receive_packet(&mut host, host_key).await;
    assert_eq!(
        (opcode, u16::from_le_bytes([joined[0], joined[1]])),
        (0x0049, 0)
    );
    let room_number =
        u16::from_le_bytes([joined[2 + 64 + 5 + 17 + 3], joined[2 + 64 + 5 + 17 + 4]]);
    let _ = drain_available(&mut host, host_key, Duration::from_millis(600)).await;
    let mut join = pangya_protocol::PacketWriter::default();
    join.u16_le(room_number);
    join.pstring(b"", 64).expect("join password");
    send_packet(&mut guest_stream, guest_key, 3, 0x0009, &join.into_inner()).await;
    let _ = drain_available(&mut guest_stream, guest_key, Duration::from_millis(600)).await;
    let _ = drain_available(&mut host, host_key, Duration::from_millis(600)).await;
    send_packet(&mut guest_stream, guest_key, 4, 0x000d, &[0]).await;
    let _ = drain_available(&mut guest_stream, guest_key, Duration::from_millis(600)).await;
    let _ = drain_available(&mut host, host_key, Duration::from_millis(600)).await;
    send_packet(&mut host, host_key, 4, 0x000e, &0_u32.to_le_bytes()).await;
    let _ = drain_available(&mut host, host_key, Duration::from_millis(1200)).await;
    let _ = drain_available(&mut guest_stream, guest_key, Duration::from_millis(1200)).await;
    send_packet(&mut host, host_key, 5, 0x0011, &[]).await;
    send_packet(&mut guest_stream, guest_key, 5, 0x0011, &[]).await;
    let _ = drain_available(&mut host, host_key, Duration::from_millis(1200)).await;
    let _ = drain_available(&mut guest_stream, guest_key, Duration::from_millis(1200)).await;

    let announce = |id: u32, tail: &[u8]| {
        let mut body = id.to_le_bytes().to_vec();
        body.extend_from_slice(tail);
        body
    };

    // Aim, a meter press, power shot and club change from the host; the guest changes club.
    // PacketDoc client 0013/0014/0015/0016 bodies; announcements 0056/0058/0059.
    send_packet(&mut host, host_key, 6, 0x0013, &1.5_f32.to_le_bytes()).await;
    let mut meter = vec![1];
    meter.extend_from_slice(&140.0_f32.to_le_bytes());
    send_packet(&mut host, host_key, 7, 0x0014, &meter).await;
    send_packet(&mut host, host_key, 8, 0x0015, &[1]).await;
    send_packet(&mut host, host_key, 9, 0x0016, &[0x0d]).await;
    let expected = vec![
        (0x0056, announce(host_id, &1.5_f32.to_le_bytes())),
        (0x0058, announce(host_id, &[1])),
        (0x0059, announce(host_id, &[0x0d])),
    ];
    for (stream, key, who) in [
        (&mut host, host_key, "host"),
        (&mut guest_stream, guest_key, "guest"),
    ] {
        let frames = receive_frames(stream, key, expected.len()).await;
        assert_eq!(
            frames, expected,
            "{who} sees every host action once, in order"
        );
    }
    send_packet(&mut guest_stream, guest_key, 6, 0x0016, &[0x03]).await;
    for (stream, key, who) in [
        (&mut host, host_key, "host"),
        (&mut guest_stream, guest_key, "guest"),
    ] {
        let frames = receive_frames(stream, key, 1).await;
        assert_eq!(
            frames,
            vec![(0x0059, announce(guest_id, &[0x03]))],
            "{who} sees the guest's club change"
        );
    }

    // Item use: owned and equipped once, so the first use is debited and announced to both and
    // the second is refused in silence. The user also gets the `0x0216` line for its stack
    // (K4T `Game/GameBase.cs:961-977`), and the item leaves its item-bar slot.
    send_packet(
        &mut host,
        host_key,
        10,
        0x0017,
        &0x1a00_0001_u32.to_le_bytes(),
    )
    .await;
    let mut host_item = receive_frames(&mut host, host_key, 2).await;
    let guest_item = receive_frames(&mut guest_stream, guest_key, 1).await;
    let (opcode, update) = host_item.remove(0);
    assert_eq!(opcode, 0x0216, "the user's stack update comes first");
    assert_eq!(
        u32::from_le_bytes(update[4..8].try_into().expect("count")),
        1
    );
    let line = &update[8..];
    assert_eq!(line[0], 0x02);
    assert_eq!(&line[1..5], &0x1a00_0001_u32.to_le_bytes());
    assert_eq!(
        &line[13..21],
        &[2, 0, 0, 0, 1, 0, 0, 0],
        "two before, one after"
    );
    assert_eq!(host_item, guest_item, "both see the same announcement");
    assert_eq!(host_item.len(), 1);
    let (opcode, body) = &host_item[0];
    assert_eq!(*opcode, 0x005a);
    assert_eq!(body.len(), 12);
    assert_eq!(&body[..4], &0x1a00_0001_u32.to_le_bytes());
    assert_eq!(&body[8..], &host_id.to_le_bytes());
    let remaining: i64 = sqlx::query_scalar("SELECT quantity FROM inventory_items WHERE id = $1")
        .bind(consumable)
        .fetch_one(&pool)
        .await
        .expect("debited consumable");
    assert_eq!(remaining, 1, "the use is debited durably");
    let slots: Vec<i64> = sqlx::query_scalar(
        "SELECT item_type_id FROM player_equipment_slots \
         WHERE account_id = $1 AND slot_family = 'consumable'",
    )
    .bind(owner.account.id.get())
    .fetch_all(&pool)
    .await
    .expect("item bar");
    assert!(
        !slots.contains(&0x1a00_0001),
        "the used item left its slot: {slots:?}"
    );
    send_packet(
        &mut host,
        host_key,
        11,
        0x0017,
        &0x1a00_0001_u32.to_le_bytes(),
    )
    .await;
    assert!(
        drain_frames(&mut guest_stream, guest_key, Duration::from_millis(600))
            .await
            .is_empty(),
        "a second use beyond the equipped count is not announced"
    );
    let _ = drain_frames(&mut host, host_key, Duration::from_millis(200)).await;

    // Pause, a refused second pause, and the guest's resume. hsreina/SuperSS 0030 -> 008b.
    send_packet(&mut host, host_key, 12, 0x0030, &[1]).await;
    send_packet(&mut host, host_key, 13, 0x0030, &[1]).await;
    for (stream, key, who) in [
        (&mut host, host_key, "host"),
        (&mut guest_stream, guest_key, "guest"),
    ] {
        let frames = receive_frames(stream, key, 1).await;
        assert_eq!(
            frames,
            vec![(0x008b, announce(host_id, &[1]))],
            "{who} sees one pause; the second, while paused, is refused"
        );
    }
    send_packet(&mut guest_stream, guest_key, 7, 0x0030, &[0]).await;
    for (stream, key, who) in [
        (&mut host, host_key, "host"),
        (&mut guest_stream, guest_key, "guest"),
    ] {
        let frames = receive_frames(stream, key, 1).await;
        assert_eq!(
            frames,
            vec![(0x008b, announce(guest_id, &[0]))],
            "{who} sees the guest resume the match"
        );
    }

    // A body outside its documented enum is dropped unrelayed, and the session survives it.
    send_packet(&mut guest_stream, guest_key, 8, 0x0015, &[3]).await;
    send_packet(&mut guest_stream, guest_key, 9, 0x0016, &[0x0e, 0]).await;
    send_packet(
        &mut guest_stream,
        guest_key,
        10,
        0x0013,
        &1.0_f32.to_le_bytes(),
    )
    .await;
    for (stream, key, who) in [
        (&mut host, host_key, "host"),
        (&mut guest_stream, guest_key, "guest"),
    ] {
        let frames = receive_frames(stream, key, 1).await;
        assert_eq!(
            frames,
            vec![(0x0056, announce(guest_id, &1.0_f32.to_le_bytes()))],
            "{who} sees only the well-formed action"
        );
    }

    // Comet relief goes to everyone as the three coordinates alone (SuperSS 0019 -> 0060); an
    // aiming-arrow sequence is consumed without a reply or a relay (SuperSS reads and drops it).
    let mut relief = Vec::new();
    for axis in [12.5_f32, -3.0, 40.0] {
        relief.extend_from_slice(&axis.to_le_bytes());
    }
    send_packet(&mut host, host_key, 14, 0x0019, &relief).await;
    let mut arrows = vec![2_u8];
    arrows.extend_from_slice(&0b1_0001_u32.to_le_bytes());
    arrows.extend_from_slice(&0b0100_u32.to_le_bytes());
    send_packet(&mut guest_stream, guest_key, 11, 0x0042, &arrows).await;
    for (stream, key, who) in [
        (&mut host, host_key, "host"),
        (&mut guest_stream, guest_key, "guest"),
    ] {
        let frames = receive_frames(stream, key, 1).await;
        assert_eq!(
            frames,
            vec![(0x0060, relief.clone())],
            "{who} sees the relief once and nothing for the arrows"
        );
    }

    drop(guest_stream);
    drop(host);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_two_players_play_and_settle_full_card(pool: PgPool) {
    let catalog = economy_catalog();
    let course = catalog
        .course_plan(CourseId::new(7).expect("course ID"), 1, 0)
        .expect("one-hole course");
    let owner = create_account(&pool, "PartyHost", 1, 0x1000_0000).await;
    let guest = create_account(&pool, "PartyGuest", 1, 0x1000_0000).await;
    let wrong_state = create_account(&pool, "PartyChannel", 1, 0x1000_0000).await;
    let owner_character: i64 =
        sqlx::query_scalar("SELECT id FROM characters WHERE account_id = $1")
            .bind(owner.account.id.get())
            .fetch_one(&pool)
            .await
            .expect("owner character");
    sqlx::query("UPDATE profiles SET pang = 1000 WHERE account_id = $1")
        .bind(owner.account.id.get())
        .execute(&pool)
        .await
        .expect("fund purchase");
    // The host has a Pang % card (effect 2) and an EXP % card (effect 3) running: each doubles
    // its part of the reward at settlement (issues #5/#90).
    sqlx::query(
        "INSERT INTO special_card_effects \
         (account_id, effect, card_type_id, amount, started_at, expires_at) \
         VALUES ($1, 2, 2088763395, 100, now(), now() + interval '1 hour'), \
                ($1, 3, 2088763398, 100, now(), now() + interval '1 hour')",
    )
    .bind(owner.account.id.get())
    .execute(&pool)
    .await
    .expect("running special cards");
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            catalog.clone(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 400,
                    outbound_room_event_capacity: 256,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: Some(SoloRuntimeConfig {
                    course,
                    catalog_fingerprint: catalog.fingerprint(),
                    loading_timeout: Duration::from_secs(30),
                    commit_timeout: Duration::from_secs(10),
                    max_strokes: 30,
                    startup_recovery_limit: IncompleteMatchAbortLimit::new(100)
                        .expect("recovery limit"),
                    shot_packets_per_window: 80,
                }),
                stroke_two: Some(StrokeRuntimeConfig {
                    course,
                    catalog_fingerprint: catalog.fingerprint(),
                    loading_timeout: Duration::from_secs(30),
                    turn_timeout: Duration::from_secs(60),
                    game_timeout: Duration::from_secs(300),
                    commit_timeout: Duration::from_secs(10),
                    max_strokes: 30,
                    startup_recovery_limit: IncompleteMatchAbortLimit::new(100)
                        .expect("recovery limit"),
                    shot_packets_per_window: 120,
                }),
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("retail party service"),
    );
    let (address, shutdown, task) = start_service(service).await;

    async fn join_retail(
        pool: &PgPool,
        address: std::net::SocketAddr,
        account_id: pangya_domain::AccountId,
        username: &str,
        tokens: &mut Vec<String>,
    ) -> (TcpStream, u8) {
        let token = issue_token(pool, account_id, SystemTime::now(), ServiceKind::Game).await;
        tokens.push(token.clone());
        let (mut stream, key) = connect_game_retail(address).await;
        send_typed(
            &mut stream,
            key,
            1,
            &pangya_protocol::RetailGameAuth {
                username: username.as_bytes().to_vec(),
                user_id: u32::try_from(account_id.get()).expect("user id"),
                login_key: zeroize::Zeroizing::new(token.into_bytes()),
                client_version: pangya_protocol::US852_SERVER_VERSION.to_vec(),
                session_key: zeroize::Zeroizing::new(Vec::new()),
            },
        )
        .await;
        for _ in 0..RETAIL_BOOTSTRAP_FRAMES {
            let _ = receive_packet(&mut stream, key).await;
        }
        send_packet(&mut stream, key, 2, 4, &[1]).await;
        assert_eq!(receive_packet(&mut stream, key).await.0, 0x004e);
        assert_eq!(receive_packet(&mut stream, key).await.0, 0x01f6);
        (stream, key)
    }

    let traces = tracing_capture();
    let mut tokens = Vec::new();
    let (mut wrong_state_stream, wrong_state_key) = join_retail(
        &pool,
        address,
        wrong_state.account.id,
        "PartyChannel",
        &mut tokens,
    )
    .await;
    // The PacketDoc 0x000c shape is valid only in a room. In the channel it is refused with
    // SuperSS's `0x004b` error and the session stays up, while the same body still becomes
    // loading-time match traffic below.
    // `pangbox--packetdoc` `gameservice/client/000c.ksy:24-80`.
    send_packet(
        &mut wrong_state_stream,
        wrong_state_key,
        3,
        0x000c,
        &[3, 0, 0, 0, 0],
    )
    .await;
    assert_eq!(
        receive_packet(&mut wrong_state_stream, wrong_state_key).await,
        (0x004b, 1_u32.to_le_bytes().to_vec()),
        "a misplaced equipment change is refused, not fatal"
    );

    let (mut host, host_key) =
        join_retail(&pool, address, owner.account.id, "PartyHost", &mut tokens).await;

    // Purchase and equip a club on the already-encrypted lobby connection. The room and match
    // assertions below must observe this durable mutation without reconnecting the buyer.
    let mut purchase = pangya_protocol::PacketWriter::default();
    purchase.u8(0);
    purchase.u16_le(1);
    purchase.u32_le(0);
    purchase.u32_le(0x1000_0001);
    purchase.u16_le(0);
    purchase.u16_le(0);
    purchase.u32_le(1);
    purchase.u32_le(500);
    purchase.u32_le(0);
    send_packet(&mut host, host_key, 3, 0x001d, &purchase.into_inner()).await;
    assert_eq!(receive_packet(&mut host, host_key).await.0, 0x00c8);
    assert_eq!(receive_packet(&mut host, host_key).await.0, 0x0096);
    assert_eq!(receive_packet(&mut host, host_key).await.0, 0x00aa);
    assert_eq!(receive_packet(&mut host, host_key).await.0, 0x0068);
    let purchased_club: i64 = sqlx::query_scalar(
        "SELECT id FROM inventory_items WHERE account_id = $1 AND item_type_id = $2 ORDER BY id DESC LIMIT 1",
    )
    .bind(owner.account.id.get())
    .bind(0x1000_0001_i64)
    .fetch_one(&pool)
    .await
    .expect("purchased club inventory row");
    let mut equip_purchased = vec![3];
    equip_purchased.extend_from_slice(
        &u32::try_from(purchased_club)
            .expect("purchased club inventory id")
            .to_le_bytes(),
    );
    send_packet(&mut host, host_key, 4, 0x000b, &equip_purchased).await;
    for _ in 0..100 {
        let current: i64 =
            sqlx::query_scalar("SELECT club_item_id FROM equipment_sets WHERE account_id = $1")
                .bind(owner.account.id.get())
                .fetch_one(&pool)
                .await
                .expect("club projection");
        if current == purchased_club {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT club_item_id FROM equipment_sets WHERE account_id = $1",
        )
        .bind(owner.account.id.get())
        .fetch_one(&pool)
        .await
        .expect("club projection"),
        purchased_club
    );
    let purchased_club_u32 = u32::try_from(purchased_club).expect("purchased club id");
    let (mut visitor, visitor_key) =
        join_retail(&pool, address, guest.account.id, "PartyGuest", &mut tokens).await;

    // The host opens a two-player room, exactly as the client's Make Room dialog does.
    let mut create = pangya_protocol::PacketWriter::default();
    create.u8(0);
    create.u32_le(30_000);
    create.u32_le(600_000);
    create.u8(2); // capacity: the smallest a versus room offers
    create.u8(0);
    create.u8(18);
    create.u8(0);
    create.bytes(&[0; 5]);
    create.pstring(b"Party", 64).expect("room name");
    create.pstring(b"", 64).expect("room password");
    send_packet(&mut host, host_key, 3, 0x0008, &create.into_inner()).await;
    let (opcode, joined) = receive_packet(&mut host, host_key).await;
    assert_eq!(opcode, 0x0049, "room create is answered with a join result");
    assert_eq!(
        u16::from_le_bytes([joined[0], joined[1]]),
        0,
        "the room was created"
    );
    // The room record preserves the client's requested card shape and course.
    // The fixed room record includes the maximum-player byte before the card shape.
    assert_eq!(joined[2 + 64 + 5 + 17 + 1], 18, "the room runs a full card");
    assert_eq!(
        joined[2 + 64 + 5 + 17 + 6],
        0,
        "the room reports the requested course"
    );
    // The room number sits after the status, the name, the settings block and the identity
    // fields; the same offset the room create/join test reads it from.
    let room_number =
        u16::from_le_bytes([joined[2 + 64 + 5 + 17 + 3], joined[2 + 64 + 5 + 17 + 4]]);
    let _ = drain_available(&mut host, host_key, Duration::from_millis(600)).await;

    // The visitor joins, filling the room.
    let mut join = pangya_protocol::PacketWriter::default();
    join.u16_le(room_number);
    join.pstring(b"", 64).expect("join password");
    send_packet(&mut visitor, visitor_key, 3, 0x0009, &join.into_inner()).await;
    let (opcode, admitted) = receive_packet(&mut visitor, visitor_key).await;
    assert_eq!(opcode, 0x0049, "the join is answered");
    assert_eq!(
        u16::from_le_bytes([admitted[0], admitted[1]]),
        0,
        "the visitor is admitted to the room, not refused"
    );
    assert_eq!(
        receive_packet(&mut visitor, visitor_key).await.0,
        0x0048,
        "and sees the roster it joined"
    );
    // The host is sitting in the room, so it learns the visitor arrived only from a census of
    // its own. Without one the roster never fills on screen and Start is never offered.
    let host_frames = receive_opcodes_with(&mut host, host_key, &[0x0048]).await;
    assert!(
        host_frames.contains(&0x0048),
        "the host is told the room filled: {host_frames:04x?}"
    );

    // The room describes itself the way its creator asked for, not as a default versus room.
    // A client told its own room is something else renders the wrong header and gates Start on
    // the wrong rules — a practice room of one reported as versus never starts at all.
    // Exercise a non-empty encrypted PacketDoc 000A edit: natural wind is persisted in the
    // room profile and reflected by the authoritative 004A response.
    send_packet(
        &mut host,
        host_key,
        3,
        0x000a,
        &[0xff, 0xff, 1, 14, 1, 0, 0, 0],
    )
    .await;
    let described = receive_frames_with(&mut host, host_key, &[0x004a]).await;
    let status = described
        .iter()
        .find(|(opcode, _)| *opcode == 0x004a)
        .map(|(_, body)| body.clone())
        .unwrap_or_default();
    assert_eq!(status.get(2).copied(), Some(0), "the mode it was made with");
    assert_eq!(status.get(4).copied(), Some(18), "eighteen holes");
    assert_eq!(status.get(6).copied(), Some(1), "natural wind is enabled");
    assert_eq!(
        status.get(10).copied(),
        Some(2),
        "the capacity it was made with"
    );
    assert_eq!(
        status.get(13..17).map(<[u8]>::to_vec),
        Some(30_000_u32.to_le_bytes().to_vec()),
        "the shot timer it was made with"
    );

    // A real client edits the room on its way into a match. Unanswered it sits on a modal;
    // unrecognized it used to take the connection down with it, which looked exactly like a
    // client that had crashed.
    send_packet(&mut host, host_key, 4, 0x000a, &[0xff, 0xff, 0]).await;
    let edited = receive_opcodes_with(&mut host, host_key, &[0x004a, 0x0048]).await;
    assert!(
        edited.contains(&0x004a) && edited.contains(&0x0048),
        "a room edit is answered with the room and its roster: {edited:04x?}"
    );

    // Only the visitor marks ready. The client's button says Start for the room master and
    // Ready for everyone else, so a master never sends this — pressing Start is what says it.
    send_packet(&mut visitor, visitor_key, 4, 0x000d, &[0]).await;
    let _ = drain_available(&mut visitor, visitor_key, Duration::from_millis(600)).await;
    let _ = drain_available(&mut host, host_key, Duration::from_millis(600)).await;

    // The host starts. Both clients receive the same hole intro, because both are playing it.
    send_packet(&mut host, host_key, 5, 0x000e, &0_u32.to_le_bytes()).await;
    for (stream, key, who) in [
        (&mut host, host_key, "host"),
        (&mut visitor, visitor_key, "visitor"),
    ] {
        // The start sequence closes with this player's census update (`0x0048` kind 3); wait
        // for it rather than a fixed window, as the shared pair setup does (#140).
        let received = drain_frames_until_seen(stream, key, Duration::from_secs(15), |frames| {
            frames
                .iter()
                .any(|(opcode, body)| *opcode == 0x0048 && body.first() == Some(&3))
        })
        .await;
        let frames: Vec<u16> = received.iter().map(|(opcode, _)| *opcode).collect();
        for expected in [
            0x0230_u16, 0x0231, 0x0077, 0x0076, 0x0045, 0x0052, 0x016a, 0x0048,
        ] {
            assert!(
                frames.contains(&expected),
                "{who} receives {expected:#06x} of the hole intro: {frames:04x?}"
            );
        }
        // Weather and wind belong after the load, not during it. No reference server sends
        // either before every player has reported its hole loaded, and a retail client
        // crashes at the end of its load ramp when told early.
        for withheld in [0x009e_u16, 0x005b] {
            assert!(
                !frames.contains(&withheld),
                "{who} is not told {withheld:#06x} while still loading: {frames:04x?}"
            );
        }
        // The roster is what the client builds both players from, so it must be the full form
        // - subtype zero, then a count - and carry them whole. Stamping subtype zero on the
        // short timestamp body instead leaves the client parsing a player out of 19 bytes.
        let roster = received
            .iter()
            .find(|(opcode, _)| *opcode == 0x0076)
            .map(|(_, body)| body.clone())
            .unwrap_or_default();
        assert_eq!(roster.first().copied(), Some(0x00), "{who} roster subtype");
        assert_eq!(roster.get(1).copied(), Some(2), "{who} roster names both");
        assert!(
            roster.len() > 2 * 1024,
            "{who} roster carries whole players, not a stub: {} bytes",
            roster.len()
        );
        // Seat numbers are one-based, and the first entry is the host. The club inventory id
        // and catalog id sit in the reference PlayerData ClubSetInfo block. Both encrypted
        // clients receive the same fresh post-purchase equipment in 0x0076.
        assert_eq!(u16::from_le_bytes([roster[2], roster[3]]), 1);
        assert_eq!(&roster[4..13], b"PartyHost");
        // The reference PlayerData record is fixed-width, and ClubSetInfo is the adjacent
        // inventory/catalog pair. Search only within each fixed record so this remains resilient
        // to opaque fields while still pinning the exact wire values and both player views.
        let stride = 0x2f94;
        let host_entry = 4;
        let peer_entry = host_entry + stride;
        let purchased_club_wire = [
            purchased_club_u32.to_le_bytes().as_slice(),
            0x1000_0001_u32.to_le_bytes().as_slice(),
        ]
        .concat();
        assert!(
            roster[host_entry..host_entry + stride]
                .windows(purchased_club_wire.len())
                .any(|bytes| bytes == purchased_club_wire),
            "{who} sees purchased club"
        );
        assert!(
            !roster[peer_entry..peer_entry + stride]
                .windows(purchased_club_wire.len())
                .any(|bytes| bytes == purchased_club_wire),
            "{who} peer does not inherit buyer's purchased club"
        );
    }

    // A real client sends its room-equipment syncs after the match intro and before 0x0011;
    // the accepted match-opcode contract lists both 0x000b and 0x000c for this phase
    // (`crates/pangya-protocol/src/game.rs:834-849`). PacketDoc defines these two five-byte
    // 0x000c bodies as ClubSet and Character updates (`gameservice/client/000c.ksy:24-80`),
    // while the real-client trace records the same loading-time ordering
    // (`docs/evidence/REAL_CLIENT_PRACTICE_2026-08-09.md:32-42`). They are opaque loading
    // synchronization, not room mutations after the actor has entered InStrokeLoading.
    let mut loading_club = vec![3];
    loading_club.extend_from_slice(&purchased_club_u32.to_le_bytes());
    let mut loading_character = vec![4];
    loading_character.extend_from_slice(
        &u32::try_from(owner_character)
            .expect("owner character fits retail room-equipment body")
            .to_le_bytes(),
    );
    send_packet(&mut host, host_key, 6, 0x000c, &loading_club).await;
    send_packet(&mut host, host_key, 7, 0x000c, &loading_character).await;

    // Both load. The turn opens only once both have, and the resulting frames prove both
    // encrypted sockets survived the duplicated loading equipment synchronization.
    send_packet(&mut host, host_key, 8, 0x0011, &[]).await;
    let waiting = drain_available(&mut visitor, visitor_key, Duration::from_millis(500)).await;
    assert!(
        waiting.is_empty(),
        "one loaded player does not open the turn: {waiting:04x?}"
    );
    send_packet(&mut visitor, visitor_key, 6, 0x0011, &[]).await;
    for (stream, key, who) in [
        (&mut host, host_key, "host"),
        (&mut visitor, visitor_key, "visitor"),
    ] {
        let loaded_frames = receive_frames_until(stream, key, |seen| {
            seen.iter().any(|(opcode, _)| *opcode == 0x0053)
                && seen.iter().filter(|(opcode, _)| *opcode == 0x0115).count() == 3
        })
        .await;
        assert_retail_hole_intro_order(&loaded_frames, who);
        let frames: Vec<u16> = loaded_frames.iter().map(|(opcode, _)| *opcode).collect();
        assert!(
            frames.contains(&0x009e) && frames.contains(&0x005b),
            "{who} is told the weather and wind once loaded: {frames:04x?}"
        );
        assert!(
            frames.contains(&0x0053) && frames.iter().filter(|&&f| f == 0x0115).count() == 3,
            "{who} is told the hole started, and gets its three rate tables: {frames:04x?}"
        );
        assert!(
            !frames.contains(&0x0063),
            "{who} is not handed a turn before the hole is entered: {frames:04x?}"
        );
    }

    // One shot each, alternating. The shot itself is relayed to the other client unchanged.
    let mut salt = 7_u8;
    for host_shoots in [true, false] {
        {
            let (from, from_key) = if host_shoots {
                (&mut host, host_key)
            } else {
                (&mut visitor, visitor_key)
            };
            let mut committed_shot = vec![0, 0]; // normal-shot subtype is not relayed
            committed_shot.extend_from_slice(&[0xab; 62]); // observed U.S. 852 opaque body
            send_packet(from, from_key, salt, 0x0012, &committed_shot).await;
        }
        {
            let (other, other_key) = if host_shoots {
                (&mut visitor, visitor_key)
            } else {
                (&mut host, host_key)
            };
            let relayed = receive_opcodes_with(other, other_key, &[0x0055]).await;
            assert!(
                relayed.contains(&0x0055),
                "the other client sees the committed shot: {relayed:04x?}"
            );
        }
        salt = salt.wrapping_add(1);
        if host_shoots {
            // Real U.S. 851 sends its opaque sync and cumulative hole statistics before the
            // end-shot barrier: `/private/tmp/issue45-server-4f64913-restart.log`,
            // 2026-08-11T13:23:49.906575 (0012), 13:23:50.206577 (001b),
            // 13:23:54.356862 (0031), then 13:23:59.328564 (001c). PacketDoc identifies
            // 0012/001c/0031 in their respective gameservice client schemas; 001c documents
            // 001b as its preceding undocumented sync.
            send_packet(&mut host, host_key, salt, 0x001b, &[0; 54]).await;
            salt = salt.wrapping_add(1);
            send_packet(&mut host, host_key, salt, 0x0031, &[]).await;
            salt = salt.wrapping_add(1);
            // Replaying 0012 after the early 0031 is an actor-level duplicate, not a new
            // accepted action: it cannot replace the retained finish or relay a second 0055.
            let mut duplicate_shot = vec![0, 0];
            duplicate_shot.extend_from_slice(&[0xab; 62]);
            send_packet(&mut host, host_key, salt, 0x0012, &duplicate_shot).await;
            assert!(
                !drain_available(&mut visitor, visitor_key, Duration::from_millis(400))
                    .await
                    .contains(&0x0055),
                "duplicate 0012 is not relayed as a new accepted action"
            );
            salt = salt.wrapping_add(1);
        }
        {
            let (from, from_key) = if host_shoots {
                (&mut host, host_key)
            } else {
                (&mut visitor, visitor_key)
            };
            let _ = drain_available(from, from_key, Duration::from_millis(400)).await;
            send_packet(from, from_key, salt, 0x001c, &[]).await;
            let handover = receive_opcodes_with(from, from_key, &[0x0063]).await;
            assert!(
                handover.contains(&0x0063),
                "the accepted result advances to the next turn: {handover:04x?}"
            );
        }
        {
            let (other, other_key) = if host_shoots {
                (&mut visitor, visitor_key)
            } else {
                (&mut host, host_key)
            };
            let _ = drain_available(other, other_key, Duration::from_millis(600)).await;
        }
        salt = salt.wrapping_add(1);
    }

    // The cosmetic in-match chatter a real client sends around a shot must not drop it. The
    // shipped policy is `disconnect`, so an unlisted opcode here would end the session.
    salt = salt.wrapping_add(1);
    send_packet(&mut host, host_key, salt, 0x0034, &[]).await;
    let ready = receive_opcodes_with(&mut host, host_key, &[0x0090]).await;
    assert!(
        ready.contains(&0x0090),
        "the client is told it may take its first shot: {ready:04x?}"
    );
    // Aim, power, club, item and pause are relayed (issue #1, covered by
    // `game_retail_match_actions_reach_every_participant_in_order`); these two remain consumed.
    for opcode in [0x001a_u16, 0x0022] {
        salt = salt.wrapping_add(1);
        send_packet(&mut host, host_key, salt, opcode, &[0; 4]).await;
        let noise = drain_available(&mut host, host_key, Duration::from_millis(300)).await;
        assert!(
            noise.is_empty(),
            "{opcode:#06x} is accepted in silence, not answered: {noise:04x?}"
        );
    }
    // Loading progress is the exception: the client draws a bar per player and waits on all of
    // them, so its own progress is republished to the whole match rather than swallowed.
    salt = salt.wrapping_add(1);
    send_packet(&mut host, host_key, salt, 0x0048, &[7]).await;
    let echoed = receive_frames_with(&mut host, host_key, &[0x00a3]).await;
    let (_, body) = echoed
        .iter()
        .find(|(opcode, _)| *opcode == 0x00a3)
        .expect("progress reaches the room");
    assert_eq!(body[4], 7, "the progress the client reported");
    let seen = receive_frames_with(&mut visitor, visitor_key, &[0x00a3]).await;
    assert!(
        seen.iter().any(|(opcode, _)| *opcode == 0x00a3),
        "the other player's bar moves too: {:04x?}",
        seen.iter().map(|(opcode, _)| *opcode).collect::<Vec<_>>()
    );

    // The host's early 0031 was committed immediately after its accepted 001c above. Its
    // replay remains idempotent, while the visitor's ordinary post-result 0031 advances hole 2.
    send_packet(&mut host, host_key, salt, 0x0031, &[]).await;
    assert!(
        drain_available(&mut host, host_key, Duration::from_millis(400))
            .await
            .is_empty(),
        "replayed early 0031 has no second completion"
    );
    send_packet(&mut visitor, visitor_key, salt, 0x0031, &[]).await;
    let first_next = receive_frames_with(&mut host, host_key, &[0x0053]).await;
    let second_next = receive_frames_with(&mut visitor, visitor_key, &[0x0053]).await;
    assert_retail_hole_intro_order(&first_next, "hole 2 host");
    assert_retail_hole_intro_order(&second_next, "hole 2 visitor");
    assert!(
        !first_next.iter().any(|(opcode, _)| *opcode == 0x0063),
        "hole 2 uses introduction, not turn handover: {first_next:04x?}"
    );
    assert!(
        !second_next.iter().any(|(opcode, _)| *opcode == 0x0063),
        "hole 2 uses introduction, not turn handover: {second_next:04x?}"
    );

    let mut host_final_history = Vec::new();
    let mut visitor_final_history = Vec::new();
    for hole in 2..=18 {
        // Every next hole starts with the authoritative opening-player introduction.
        if hole > 2 {
            for (stream, key, who) in [
                (&mut host, host_key, "host"),
                (&mut visitor, visitor_key, "visitor"),
            ] {
                let frames = receive_frames_with(stream, key, &[0x0053]).await;
                assert_retail_hole_intro_order(&frames, &format!("hole {hole} {who}"));
                assert!(
                    !frames.iter().any(|(opcode, _)| *opcode == 0x0063),
                    "hole {hole} has no stale turn for {who}: {frames:04x?}"
                );
            }
        }
        let mut hole_salt = salt.wrapping_add(hole as u8);
        for host_shoots in [true, false] {
            let (from, from_key) = if host_shoots {
                (&mut host, host_key)
            } else {
                (&mut visitor, visitor_key)
            };
            let mut committed_shot = vec![0, 0];
            committed_shot.extend_from_slice(&[0xab; 62]);
            send_packet(from, from_key, hole_salt, 0x0012, &committed_shot).await;
            let (other, other_key) = if host_shoots {
                (&mut visitor, visitor_key)
            } else {
                (&mut host, host_key)
            };
            assert!(
                receive_opcodes_with(other, other_key, &[0x0055])
                    .await
                    .contains(&0x0055),
                "hole {hole} shot relay"
            );
            hole_salt = hole_salt.wrapping_add(1);
            let (from, from_key) = if host_shoots {
                (&mut host, host_key)
            } else {
                (&mut visitor, visitor_key)
            };
            send_packet(from, from_key, hole_salt, 0x001c, &[]).await;
            let handover = receive_frames_until(from, from_key, |seen| {
                seen.iter()
                    .any(|(opcode, _)| matches!(opcode, 0x00cc | 0x0053))
            })
            .await;
            assert!(
                handover.iter().any(|(opcode, _)| *opcode == 0x00cc)
                    || handover.iter().any(|(opcode, _)| *opcode == 0x0053),
                "hole {hole} end-shot boundary or queued intro: {handover:04x?}"
            );
            if handover.iter().any(|(opcode, _)| *opcode == 0x0053) {
                assert_retail_hole_intro_order(&handover, &format!("hole {hole} queued intro"));
            }
            let (other, other_key) = if host_shoots {
                (&mut visitor, visitor_key)
            } else {
                (&mut host, host_key)
            };
            let _ = drain_available(other, other_key, Duration::from_millis(1200)).await;
            hole_salt = hole_salt.wrapping_add(1);
        }
        send_packet(&mut host, host_key, hole_salt, 0x0031, &[]).await;
        // Before the last hole each player waits for its handover; on the last one, the
        // terminal wait below collects whatever arrives.
        let handed_over = |seen: &[(u16, Vec<u8>)]| {
            hole == 18 || seen.iter().any(|(opcode, _)| *opcode == 0x0063)
        };
        let host_waiting = receive_frames_until(&mut host, host_key, handed_over).await;
        let visitor_waiting = receive_frames_until(&mut visitor, visitor_key, handed_over).await;
        if hole < 18 {
            for (who, frames) in [("host", &host_waiting), ("visitor", &visitor_waiting)] {
                assert_eq!(
                    frames
                        .iter()
                        .filter(|(opcode, _)| *opcode == 0x0063)
                        .count(),
                    1,
                    "hole {hole} {who} receives one current-hole handover: {frames:04x?}"
                );
                assert!(!frames.iter().any(|(opcode, _)| *opcode == 0x0053));
            }
            send_packet(&mut visitor, visitor_key, hole_salt, 0x0031, &[]).await;
        } else {
            // The first final-hole finisher receives only its hole marker. The second completion
            // drives one retained terminal room event, which emits one marker and standings to
            // each captured socket; keep this history separate from earlier holes.
            host_final_history.extend(host_waiting);
            visitor_final_history.extend(visitor_waiting);
            send_packet(&mut visitor, visitor_key, hole_salt, 0x0031, &[]).await;
            // Wait for the terminal 0x0066 itself rather than a fixed window: on a contended
            // runner the settlement can land after two seconds, which made this test flaky.
            host_final_history.extend(
                drain_frames_until(&mut host, host_key, 0x0066, Duration::from_secs(15)).await,
            );
            visitor_final_history.extend(
                drain_frames_until(&mut visitor, visitor_key, 0x0066, Duration::from_secs(15))
                    .await,
            );
        }
        salt = hole_salt;
    }
    for (who, history) in [
        ("host", &host_final_history),
        ("visitor", &visitor_final_history),
    ] {
        // The first final-hole finisher also receives the ordinary nonterminal 0x0065 before the
        // opponent finishes. Identify the terminal marker by its required adjacent 0x0066 rather
        // than counting every 0x0065 in the final-hole trace.
        // The treasure draw (`0x0133`) sits between the terminal marker and the standings.
        let terminal_pairs = history
            .windows(3)
            .filter(|run| run[0].0 == 0x0065 && run[1].0 == 0x0133 && run[2].0 == 0x0066)
            .count();
        let match_finish_count = history
            .iter()
            .filter(|(opcode, _)| *opcode == 0x0066)
            .count();
        assert_eq!(
            terminal_pairs, 1,
            "{who} receives exactly one terminal 0065/0133/0066 run: {history:04x?}"
        );
        assert_eq!(
            match_finish_count, 1,
            "{who} receives exactly one terminal 0066 for the final hole: {history:04x?}"
        );
        // The room's one Treasure Hunter meter is shown to both once the last hole is done,
        // before the results (issues #5/#90; SuperSS `GAME/versus_base.cpp:4716-4746`).
        let treasure = history
            .iter()
            .position(|(opcode, _)| *opcode == 0x0132)
            .unwrap_or_else(|| panic!("{who} sees the treasure meter: {history:04x?}"));
        let finish = history
            .iter()
            .position(|(opcode, _)| *opcode == 0x0066)
            .expect("results");
        assert!(treasure < finish, "{who}: the meter precedes the results");
        let points = u32::from_le_bytes(history[treasure].1[..4].try_into().expect("points"));
        assert!(points > 0, "{who}: both finished holes earn points");
    }
    // One draw from the shared meter: both see the same items, dealt in turn, and each
    // player's share is filed once (`treasure_grants`).
    let draw_of = |history: &[(u16, Vec<u8>)]| {
        history
            .iter()
            .find(|(opcode, _)| *opcode == 0x0133)
            .map(|(_, body)| body.clone())
            .expect("treasure draw")
    };
    let host_draw = draw_of(&host_final_history);
    assert_eq!(
        host_draw,
        draw_of(&visitor_final_history),
        "one shared draw"
    );
    let boxes = i64::from(host_draw[0]);
    assert!(boxes >= 1, "a finished card opens at least one box");
    let (granted, settled): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM treasure_grants), \
                (SELECT count(*) FROM treasure_grant_settlements)",
    )
    .fetch_one(&pool)
    .await
    .expect("treasure grants");
    assert_eq!(
        (granted, settled),
        (boxes, 2),
        "every box filed once, to one of the two"
    );
    // The match cost its course exactly one treasure point (SuperSS `GAME/versus.cpp:43-57`).
    let spent: i64 =
        sqlx::query_scalar("SELECT count(*) FROM course_treasure_points WHERE points = 999")
            .fetch_one(&pool)
            .await
            .expect("course points");
    assert_eq!(spent, 1, "one course lost one point");

    // Both accounts are participants of the same match, and both were paid exactly once.
    let (matches, players): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM matches), (SELECT count(*) FROM match_players)",
    )
    .fetch_one(&pool)
    .await
    .expect("match rows");
    assert_eq!(matches, 1, "one durable match");
    assert_eq!(players, 2, "both players are participants of it");
    for (account, who) in [(owner.account.id, "host"), (guest.account.id, "guest")] {
        let rows: i64 =
            sqlx::query_scalar("SELECT count(*) FROM match_players WHERE account_id = $1")
                .bind(account.get())
                .fetch_one(&pool)
                .await
                .expect("participant row");
        assert_eq!(rows, 1, "{who} is scored");
    }
    let (currency_rows, progression_rows): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM currency_ledger), (SELECT count(*) FROM progression_ledger)",
    )
    .fetch_one(&pool)
    .await
    .expect("ledger rows");
    assert_eq!(currency_rows, 2, "one immutable Pang ledger row per player");
    assert_eq!(
        progression_rows, 2,
        "one immutable EXP ledger row per player"
    );

    // Only the host's cards pay: the bonus equals its match reward, once, and it is the host's
    // bonus Pang in both clients' standings and part of the experience shown.
    let (pang_reward, experience_reward): (i64, i64) = sqlx::query_as(
        "SELECT pang_reward, experience_reward FROM match_players WHERE account_id = $1",
    )
    .bind(owner.account.id.get())
    .fetch_one(&pool)
    .await
    .expect("host reward");
    let bonuses: Vec<(i64, i64, i64)> =
        sqlx::query_as("SELECT account_id, pang_bonus, experience_bonus FROM match_card_bonuses")
            .fetch_all(&pool)
            .await
            .expect("card bonuses");
    assert_eq!(
        bonuses,
        vec![(owner.account.id.get(), pang_reward, experience_reward)]
    );
    for (who, history) in [
        ("host", &host_final_history),
        ("visitor", &visitor_final_history),
    ] {
        let finish = &history
            .iter()
            .find(|(opcode, _)| *opcode == 0x0066)
            .expect("standings")
            .1;
        let mut shown: Vec<(u16, u64, u64)> = finish[1..]
            .as_chunks::<33>()
            .0
            .iter()
            .map(|line| {
                (
                    u16::from_le_bytes([line[7], line[8]]),
                    u64::from_le_bytes(line[9..17].try_into().expect("pang")),
                    u64::from_le_bytes(line[17..25].try_into().expect("bonus")),
                )
            })
            .collect();
        shown.sort_by_key(|line| line.2);
        let host_line = shown[1];
        assert_eq!(shown[0].2, 0, "{who}: the guest has no bonus");
        assert_eq!(
            host_line,
            (
                u16::try_from(experience_reward * 2).expect("experience"),
                u64::try_from(pang_reward).expect("pang"),
                u64::try_from(pang_reward).expect("bonus")
            ),
            "{who}: the host's line carries its card bonus"
        );
    }

    // Recent-player history is produced by the completed authenticated match, not by a fixture
    // insert. Both durable rows and the reference 260-byte response are pinned.
    let recent_rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM retail_recent_players WHERE account_id = $1 AND recent_account_id = $2",
    )
    .bind(owner.account.id.get())
    .bind(guest.account.id.get())
    .fetch_one(&pool)
    .await
    .expect("owner recent-player row");
    assert_eq!(recent_rows, 1, "completed match records its peer");
    let reverse_recent_rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM retail_recent_players WHERE account_id = $1 AND recent_account_id = $2",
    )
    .bind(guest.account.id.get())
    .bind(owner.account.id.get())
    .fetch_one(&pool)
    .await
    .expect("guest recent-player row");
    assert_eq!(reverse_recent_rows, 1, "history is reciprocal");
    send_packet(&mut host, host_key, salt.wrapping_add(2), 0x009c, &[]).await;
    let (history_opcode, history_body) = receive_packet(&mut host, host_key).await;
    assert_eq!(history_opcode, 0x010e);
    assert_eq!(history_body.len(), 260);
    assert_eq!(&history_body[4..15], b"NPartyGuest");
    assert_eq!(
        u32::from_le_bytes(history_body[48..52].try_into().expect("recent peer id")),
        u32::try_from(guest.account.id.get()).expect("recent peer id")
    );

    // SPEC 19.6 step 11: replaying the finish packet must not pay twice. Both clients resend
    // theirs, which is what a client does when it is unsure the server heard it.
    send_packet(&mut host, host_key, salt.wrapping_add(1), 0x0031, &[]).await;
    send_packet(&mut visitor, visitor_key, salt.wrapping_add(1), 0x0031, &[]).await;
    tokio::time::sleep(Duration::from_millis(800)).await;
    let bonus_rows: i64 = sqlx::query_scalar("SELECT count(*) FROM match_card_bonuses")
        .fetch_one(&pool)
        .await
        .expect("bonus rows");
    assert_eq!(bonus_rows, 1, "a replayed finish pays no second bonus");

    // SPEC 19.6 step 12: neither client's handover bearer may reach a log line.
    // The database commit key and both player payload keys prove that the settlement identity
    // reaching the terminal outbox is the same durable match, not a retained stale payload.
    let (match_id, commit_key): (Uuid, Uuid) =
        sqlx::query_as("SELECT id, result_commit_key FROM matches")
            .fetch_one(&pool)
            .await
            .expect("settlement identity");
    let player_keys: Vec<Uuid> = sqlx::query_scalar(
        "SELECT player_result_key FROM match_players WHERE match_id = $1 ORDER BY participant_order",
    )
    .bind(match_id)
    .fetch_all(&pool)
    .await
    .expect("player settlement identities");
    assert_eq!(player_keys.len(), 2);
    assert!(player_keys.iter().all(|key| *key != commit_key));

    let logged = String::from_utf8_lossy(&traces.lock().expect("traces").clone()).into_owned();
    // sqlx runs this integration target in parallel and the test subscriber is process-wide. The
    // match UUID is the structured correlation boundary; never count terminal registrations from
    // the whole capture, which can include another test's settlement.
    let match_logged = logged
        .lines()
        .filter(|line| line.contains(&format!("match_id={match_id}")))
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        match_logged.contains(&format!("result_key={commit_key}")),
        "observer records the committed settlement identity for this match: {match_logged}"
    );
    assert_eq!(
        match_logged
            .matches("stroke terminal payload registered")
            .count(),
        2,
        "observer records one valid registered terminal payload per seat for this match: {match_logged}"
    );

    // SPEC 19.6 step 12: neither client's handover bearer may reach a log line.
    for token in &tokens {
        assert!(
            !logged.contains(token.as_str()),
            "a handover bearer reached the logs"
        );
    }

    drop(host);
    drop(visitor);
    shutdown.cancel();
    task.await.expect("party join").expect("party serve");
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_issue11_my_room_visit_layout_character_mascot_and_restart(pool: PgPool) {
    let owner = create_account(&pool, "RoomOwner", 1, 0x1000_0000).await;
    let visitor = create_account(&pool, "RoomVisitor", 1, 0x1000_0000).await;
    let repository = PgRepository::new(pool.clone());
    sqlx::query(
        "INSERT INTO my_room_furniture (account_id, slot_index, item_type_id, unknown_prefix, unknown_suffix) VALUES ($1, 0, 134217780, $2, $3)",
    )
    .bind(owner.account.id.get())
    .bind([1_u8, 2, 3, 4].as_slice())
    .bind([5_u8; 19].as_slice())
    .execute(&pool)
    .await
    .expect("furniture");
    async fn connect(
        pool: &PgPool,
        address: std::net::SocketAddr,
        account: &pangya_domain::AccountAggregate,
        username: &str,
    ) -> (TcpStream, u8) {
        let token = issue_token(
            pool,
            account.account.id,
            SystemTime::now(),
            ServiceKind::Game,
        )
        .await;
        let (mut stream, key) = connect_game_retail(address).await;
        send_typed(
            &mut stream,
            key,
            1,
            &pangya_protocol::RetailGameAuth {
                username: username.as_bytes().to_vec(),
                user_id: u32::try_from(account.account.id.get()).expect("user id"),
                login_key: zeroize::Zeroizing::new(token.into_bytes()),
                client_version: pangya_protocol::US852_SERVER_VERSION.to_vec(),
                session_key: zeroize::Zeroizing::new(Vec::new()),
            },
        )
        .await;
        for _ in 0..RETAIL_BOOTSTRAP_FRAMES {
            let _ = receive_packet(&mut stream, key).await;
        }
        send_packet(&mut stream, key, 2, 4, &[1]).await;
        assert_eq!(receive_packet(&mut stream, key).await.0, 0x004e);
        assert_eq!(receive_packet(&mut stream, key).await.0, 0x01f6);
        (stream, key)
    }

    async fn visit(
        pool: &PgPool,
        address: std::net::SocketAddr,
        visitor: &pangya_domain::AccountAggregate,
        owner: &pangya_domain::AccountAggregate,
    ) {
        let (mut stream, key) = connect(pool, address, visitor, "RoomVisitor").await;
        let mut open = pangya_protocol::PacketWriter::default();
        open.u32_le(u32::try_from(visitor.account.id.get()).expect("visitor"));
        open.u32_le(u32::try_from(owner.account.id.get()).expect("owner"));
        send_packet(&mut stream, key, 3, 0x00b5, &open.into_inner()).await;
        assert_eq!(receive_packet(&mut stream, key).await.0, 0x012b);
        let mut info = pangya_protocol::PacketWriter::default();
        info.u32_le(u32::try_from(visitor.account.id.get()).expect("visitor"));
        info.u8(1);
        send_packet(&mut stream, key, 4, 0x00b7, &info.into_inner()).await;
        let (opcode, layout) = receive_packet(&mut stream, key).await;
        assert_eq!(opcode, 0x012d);
        assert_eq!(layout.len(), 6 + 27);
        assert_eq!(u16::from_le_bytes([layout[4], layout[5]]), 1);
        assert_eq!(
            u32::from_le_bytes([layout[10], layout[11], layout[12], layout[13]]),
            134217780
        );
        let (opcode, player) = receive_packet(&mut stream, key).await;
        assert_eq!(opcode, 0x0168);
        assert_eq!(
            player.len(),
            pangya_protocol::ROOM_PLAYER_IDENTITY_BYTES + pangya_protocol::CHARACTER_BLOCK_BYTES
        );
        let character = pangya_protocol::ROOM_PLAYER_IDENTITY_BYTES;
        assert_eq!(
            u32::from_le_bytes([
                player[character],
                player[character + 1],
                player[character + 2],
                player[character + 3]
            ]),
            0x0400_0000
        );
        // The visitor's own id/nickname must not be echoed into the owner's projection.
        assert_eq!(
            u32::from_le_bytes([player[101], player[102], player[103], player[104]]),
            u32::try_from(owner.account.id.get()).expect("owner id")
        );
        assert_eq!(&player[4..14], b"NRoomOwner");
        assert_ne!(&player[4..15], b"NRoomVisitor\0");
        // The reference only establishes 0x00e2 as the result of a mascot-message update. A
        // visitor receives the room layout/player projection, not an unsolicited mascot result.
        let unsolicited = drain_available(&mut stream, key, Duration::from_millis(150)).await;
        assert!(!unsolicited.contains(&0x00e2));
        // Both UCC requests are validly framed but unsupported: the encrypted wire receives the
        // explicit 0x0153 refusal, never a fabricated URL/key and never a silent disconnect.
        send_packet(&mut stream, key, 5, 0x00b9, &[1, 0, 0, 0, 0, 0]).await;
        let (opcode, refusal) = receive_packet(&mut stream, key).await;
        assert_eq!(opcode, 0x0153);
        assert_eq!(refusal, [1, 1, 0, 0x01, 0x10, 0x05]);
        send_packet(&mut stream, key, 6, 0x00c9, &[1, 0, 0, 0, 0, 0, 0, 0, 0, 0]).await;
        let (opcode, refusal) = receive_packet(&mut stream, key).await;
        assert_eq!(opcode, 0x0153);
        assert_eq!(refusal, [1, 1, 0, 0x01, 0x10, 0x05]);
        drop(stream);
    }

    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            economy_catalog(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: None,
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("retail service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    // Authenticate the owner before adding the mascot row so the bootstrap remains independent
    // of the later My Room mutation. The successful 0x0073 update then travels over this
    // encrypted socket while the visitor uses a second encrypted socket below.
    let (mut owner_stream, owner_key) = connect(&pool, address, &owner, "RoomOwner").await;
    let mascot_id: i64 = sqlx::query_scalar(
        "INSERT INTO inventory_items (account_id, item_type_id, starter_key, quantity, inventory_class) VALUES ($1, 1073741825, 'issue11.mascot', 1, 'mascot') RETURNING id",
    )
    .bind(owner.account.id.get())
    .fetch_one(&pool)
    .await
    .expect("mascot");
    repository
        .update_retail_equipment(
            owner.account.id,
            pangya_domain::EconomyOperationId::new(uuid::Uuid::new_v4()),
            owner.equipment.version,
            pangya_domain::RetailEquipmentChange::Mascot(
                u32::try_from(mascot_id).expect("mascot id"),
            ),
        )
        .await
        .expect("equip mascot");
    send_typed(
        &mut owner_stream,
        owner_key,
        3,
        &pangya_protocol::RetailMascotMessageUpdate {
            mascot_id: u32::try_from(mascot_id).expect("mascot id"),
            message: b"hello visitor".to_vec(),
        },
    )
    .await;
    let (opcode, mascot) = receive_packet(&mut owner_stream, owner_key).await;
    assert_eq!(opcode, 0x00e2);
    assert_eq!(mascot[0], 4);
    visit(&pool, address, &visitor, &owner).await;
    drop(owner_stream);
    shutdown.cancel();
    task.await.expect("first service").expect("serve");

    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            economy_catalog(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: None,
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("restarted retail service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    visit(&pool, address, &visitor, &owner).await;
    shutdown.cancel();
    task.await.expect("restarted service").expect("serve");
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_issue41_recent_player_history_caps_storage_rows_on_wire(pool: PgPool) {
    let owner = create_account(&pool, "Issue41Owner", 1, 0x1000_0000).await;
    let mut recent = Vec::new();
    for index in 0..7 {
        recent.push(create_account(&pool, &format!("Issue41Recent{index}"), 1, 0x1000_0000).await);
    }

    // The repository intentionally retains more rows than the retail packet can carry. The
    // response must preserve newest-first storage order while emitting exactly five fixed slots.
    for (index, player) in recent.iter().enumerate() {
        sqlx::query(
            "INSERT INTO retail_recent_players (account_id, recent_account_id, nickname, seen_at) \
             VALUES ($1, $2, $3, now() - ($4::double precision * interval '1 second'))",
        )
        .bind(owner.account.id.get())
        .bind(player.account.id.get())
        .bind(format!("NIssue41Recent{index}"))
        .bind(index as f64)
        .execute(&pool)
        .await
        .expect("recent-player fixture");
    }

    let service = retail_economy_service(pool.clone(), Arc::new(M2Metrics::default()));
    let (address, shutdown, task) = start_service(service).await;
    let (mut stream, key, _) =
        connect_retail_social_client(&pool, address, owner.account.id, "Issue41Owner").await;

    send_packet(&mut stream, key, 3, 0x009c, &[]).await;
    let (opcode, body) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x010e);
    let mut expected = vec![
        0_u8;
        pangya_protocol::RETAIL_RECENT_PLAYERS
            * pangya_protocol::RETAIL_RECENT_PLAYER_BYTES
    ];
    for (slot, player) in recent
        .iter()
        .take(pangya_protocol::RETAIL_RECENT_PLAYERS)
        .enumerate()
    {
        let offset = slot * pangya_protocol::RETAIL_RECENT_PLAYER_BYTES;
        let nickname = format!("NIssue41Recent{slot}");
        expected[offset + 4..offset + 4 + nickname.len()].copy_from_slice(nickname.as_bytes());
        expected[offset + 26..offset + 26 + nickname.len()].copy_from_slice(nickname.as_bytes());
        expected[offset + 48..offset + 52].copy_from_slice(
            &u32::try_from(player.account.id.get())
                .expect("wire recent-player id")
                .to_le_bytes(),
        );
    }
    assert_eq!(body, expected, "newest five rows in exact 010e wire layout");

    // A response that tried to encode all seven rows used to return an encoding error and close
    // the session. Prove the connection remains usable after the capped response.
    send_packet(&mut stream, key, 4, 0x005c, &[]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x00ba);

    drop(stream);
    shutdown.cancel();
    task.await.expect("join").expect("serve");
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_issue23_topology_utility_opcodes_work_over_encrypted_tcp(pool: PgPool) {
    let account = create_account(&pool, "Issue23Owner", 1, 0x1000_0000).await;
    // Recent-player history is asserted by the completed authenticated versus match below; this
    // topology test deliberately does not seed its durable table directly.

    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            economy_catalog(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1, 2],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: None,
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("retail service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let token = issue_token(
        &pool,
        account.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut stream, key) = connect_game_retail(address).await;
    send_typed(
        &mut stream,
        key,
        1,
        &pangya_protocol::RetailGameAuth {
            username: b"Issue23Owner".to_vec(),
            user_id: u32::try_from(account.account.id.get()).expect("user id"),
            login_key: zeroize::Zeroizing::new(token.into_bytes()),
            client_version: pangya_protocol::US852_SERVER_VERSION.to_vec(),
            session_key: zeroize::Zeroizing::new(Vec::new()),
        },
    )
    .await;
    for _ in 0..RETAIL_BOOTSTRAP_FRAMES {
        let _ = receive_packet(&mut stream, key).await;
    }
    // The client starts in channel A, selected from the two advertised sub-servers.
    send_packet(&mut stream, key, 2, 0x0004, &[1]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x004e);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x01f6);

    // Refresh, server time, and channel transition all answer on the encrypted wire.
    send_packet(&mut stream, key, 3, 0x0043, &[]).await;
    let (opcode, body) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x009f);
    assert_eq!(body.len(), 248, "one server and two advertised channels");
    assert_eq!(body[93], 2, "both channels are advertised");
    send_packet(&mut stream, key, 4, 0x005c, &[]).await;
    let (opcode, body) = receive_packet(&mut stream, key).await;
    assert_eq!((opcode, body.len()), (0x00ba, 16));
    // 0x0083 is a real transition: the client leaves A and moves to the distinct valid B.
    send_packet(&mut stream, key, 5, 0x0083, &[2]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x004e);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x01f6);

    // History is requested on the transitioned session; match-backed history is covered by the
    // completed authenticated versus E2E, not by a direct table fixture here.

    // Every issue-listed utility request is consumed without an unknown-opcode disconnect.
    // 0x0065 has conflicting reference bodies (item ID versus velocity). Send a bounded inert
    // exercise over encrypted TCP; the session must remain live without inventing a mutation.
    send_packet(&mut stream, key, 0x0065, 0x0065, &[0; 4]).await;
    for (salt, opcode) in [
        (0x0047, 0x0047),
        (0x0088, 0x0088),
        (0x00a1, 0x00a1),
        (0x00a2, 0x00a2),
        (0x00f4, 0x00f4),
        (0x00fb, 0x00fb),
        (0x00fe, 0x00fe),
    ] {
        send_packet(&mut stream, key, salt, opcode, &[]).await;
    }
    // The message-server request is handled, not inert: this deployment truthfully answers with
    // the zero-count `0x00fc` list.
    send_packet(&mut stream, key, 6, 0x008b, &[]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x00fc);
    send_packet(&mut stream, key, 7, 0x005c, &[]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x00ba);

    // A destination key is generated only for this configured topology.
    send_packet(&mut stream, key, 8, 0x0119, &1_u32.to_le_bytes()).await;
    let (opcode, body) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x01d4);
    assert!(body.len() > 4);

    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// Writes one header-plus-records client-schema table and returns its manifest block.
fn stat_client_table(
    base: &std::path::Path,
    filename: &str,
    kind: &str,
    record_size: usize,
    records: &[Vec<u8>],
) -> String {
    use sha2::Digest as _;
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&u16::try_from(records.len()).expect("count").to_le_bytes());
    bytes.extend_from_slice(&0_u16.to_le_bytes());
    bytes.extend_from_slice(&13_u32.to_le_bytes());
    for record in records {
        bytes.extend_from_slice(record);
    }
    std::fs::write(base.join(filename), &bytes).expect("table");
    let digest: String = sha2::Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!(
        "[[files]]\nfilename = \"{filename}\"\nsha256 = \"{digest}\"\nkind = \"{kind}\"\ncount = {}\nbinding = 0\nversion = 13\nrecord_size = {record_size}\n\n",
        records.len()
    )
}

const STAT_PART: u32 = 0x0800_0001;
const STAT_PART_RENTAL: u32 = 1_500;

/// A client-schema catalog whose one part opens a power and an accuracy slot, and whose
/// `Enchant.iff` prices power level 0 (2,100) and control level 0 (1,700) only.
fn character_stat_catalog(tag: &str) -> Catalog {
    let base = std::env::temp_dir().join(format!("pangya-e2e-stats-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("temp");
    let record = |type_id: u32, size: usize| {
        let mut record = vec![0_u8; size];
        record[0..4].copy_from_slice(&1_u32.to_le_bytes());
        record[4..8].copy_from_slice(&type_id.to_le_bytes());
        record
    };
    let mut manifest = String::from("manifest_version = 3\n\n");
    manifest += &stat_client_table(
        &base,
        "character.bin",
        "character",
        16,
        &[record(0x0400_0000, 16)],
    );
    manifest += &stat_client_table(
        &base,
        "club_set.bin",
        "club_set",
        16,
        &[record(0x1000_0000, 16)],
    );
    manifest += &stat_client_table(&base, "ball.bin", "ball", 16, &[record(0x1400_0000, 16)]);
    // An economy-enabled service needs one sold consumable; the row is otherwise irrelevant.
    let mut consumable = record(0x1800_0000, 208);
    consumable[pangya_data::CLIENT_PRICE_OFFSET..pangya_data::CLIENT_PRICE_OFFSET + 4]
        .copy_from_slice(&100_u32.to_le_bytes());
    consumable[pangya_data::CLIENT_SHOP_FLAG_OFFSET] = pangya_data::CLIENT_SHOP_LISTED_BIT;
    manifest += &stat_client_table(&base, "item.bin", "consumable", 208, &[consumable]);
    // `TimeLimitItem.iff`: the consumable starts a 50 % experience buff for two hours.
    let mut buff = vec![0_u8; 100];
    buff[4..8].copy_from_slice(&0x1800_0000_u32.to_le_bytes());
    buff[88..92].copy_from_slice(&1_u32.to_le_bytes());
    buff[92..96].copy_from_slice(&50_u32.to_le_bytes());
    buff[96..100].copy_from_slice(&120_u32.to_le_bytes());
    manifest += &stat_client_table(&base, "time_limit.bin", "time_limit_item", 100, &[buff]);
    let mut part = record(STAT_PART, 524);
    for (index, value) in [1_u16, 0, 1, 0, 0].into_iter().enumerate() {
        let offset = pangya_data::CLIENT_PART_STAT_SLOTS_OFFSET + 2 * index;
        part[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }
    // `valor_rental`, the second-to-last word: the part rents for 1,500 a week.
    part[516..520].copy_from_slice(&STAT_PART_RENTAL.to_le_bytes());
    manifest += &stat_client_table(&base, "part.bin", "character_part", 524, &[part]);
    let enchant = |type_id: u32, pang: u64| {
        let mut row = record(type_id, 16);
        row[8..16].copy_from_slice(&pang.to_le_bytes());
        row
    };
    manifest += &stat_client_table(
        &base,
        "enchant.bin",
        "enchant",
        16,
        &[enchant(0x3400_0000, 2_100), enchant(0x3410_0000, 1_700)],
    );
    std::fs::write(base.join("manifest.toml"), manifest).expect("manifest");
    let catalog =
        Catalog::load(&base, std::path::Path::new("manifest.toml")).expect("stat catalog");
    std::fs::remove_dir_all(&base).expect("cleanup");
    catalog
}

fn character_stat_service(pool: PgPool, tag: &str) -> Arc<GameService<PgRepository>> {
    character_stat_service_with(pool, tag, Duration::from_secs(10))
}

fn character_stat_service_with(
    pool: PgPool,
    tag: &str,
    rental_sweep_interval: Duration,
) -> Arc<GameService<PgRepository>> {
    Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool)),
            character_stat_catalog(tag),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    rental_sweep_interval,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("character stat service"),
    )
}

/// Authenticates a retail client and returns the bootstrap's `0x0070` roster body.
async fn connect_retail_with_roster(
    pool: &PgPool,
    address: std::net::SocketAddr,
    account_id: AccountId,
    username: &str,
) -> (TcpStream, u8, Vec<u8>) {
    let token = issue_token(pool, account_id, SystemTime::now(), ServiceKind::Game).await;
    let (mut stream, key) = connect_game_retail(address).await;
    send_typed(
        &mut stream,
        key,
        1,
        &pangya_protocol::RetailGameAuth {
            username: username.as_bytes().to_vec(),
            user_id: u32::try_from(account_id.get()).expect("user id"),
            login_key: zeroize::Zeroizing::new(token.into_bytes()),
            client_version: pangya_protocol::US852_SERVER_VERSION.to_vec(),
            session_key: zeroize::Zeroizing::new(Vec::new()),
        },
    )
    .await;
    let mut roster = Vec::new();
    for _ in 0..RETAIL_BOOTSTRAP_FRAMES {
        let (opcode, body) = receive_packet(&mut stream, key).await;
        if opcode == 0x0070 {
            roster = body;
        }
    }
    send_packet(&mut stream, key, 2, 4, &[1]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x004e);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x01f6);
    (stream, key, roster)
}

fn stat_request(stat: u32, character_iff_id: u32, character_uid: u32) -> Vec<u8> {
    encode_packet_payload(
        &pangya_protocol::RetailCharacterStatUpgrade(pangya_protocol::RetailCharacterStatRequest {
            stat,
            character_iff_id,
            character_uid,
        }),
        &CompatibilityProfile::US_852,
    )
    .expect("stat request")
    .to_vec()
}

fn status_and_stat(body: &[u8]) -> (u32, u32) {
    assert_eq!(body.len(), 8);
    (
        u32::from_le_bytes(body[0..4].try_into().expect("status")),
        u32::from_le_bytes(body[4..8].try_into().expect("stat")),
    )
}

async fn character_levels(pool: &PgPool, character_id: i64) -> (i16, i16, i16, i16, i16) {
    sqlx::query_as(
        "SELECT stat_power, stat_control, stat_accuracy, stat_spin, stat_curve \
         FROM characters WHERE id = $1",
    )
    .bind(character_id)
    .fetch_one(pool)
    .await
    .expect("levels")
}

async fn pang_of(pool: &PgPool, account_id: AccountId) -> i64 {
    sqlx::query_scalar("SELECT pang FROM profiles WHERE account_id = $1")
        .bind(account_id.get())
        .fetch_one(pool)
        .await
        .expect("pang")
}

/// Issue #17 over the real encrypted transport: an upgrade is capped by worn-part slots, priced
/// from `Enchant.iff`, charged once even when the exact frame is replayed, refused with
/// SuperSS-Dev's codes without closing the connection, and projected by the `0x0070` roster after
/// a server restart.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_character_stats_upgrade_downgrade_and_restart_projection(pool: PgPool) {
    let account = create_account(&pool, "RetailStats", 0, 0x1000_0000).await;
    let account_id = account.account.id;
    let character_id = account.character.id.get();
    let character_uid = u32::try_from(character_id).expect("character uid");
    let part_id: i64 = sqlx::query_scalar(
        "INSERT INTO inventory_items (account_id, item_type_id, starter_key, quantity, inventory_class) \
         VALUES ($1, $2, 'e2e.stats.part', 1, 'character_part') RETURNING id",
    )
    .bind(account_id.get())
    .bind(i64::from(STAT_PART))
    .fetch_one(&pool)
    .await
    .expect("part");
    sqlx::query(
        "INSERT INTO character_part_slots (account_id, character_id, slot_index, inventory_item_id, item_type_id) \
         VALUES ($1, $2, 0, $3, $4)",
    )
    .bind(account_id.get())
    .bind(character_id)
    .bind(part_id)
    .bind(i64::from(STAT_PART))
    .execute(&pool)
    .await
    .expect("worn part");
    sqlx::query("UPDATE profiles SET pang = 5000 WHERE account_id = $1")
        .bind(account_id.get())
        .execute(&pool)
        .await
        .expect("fund");

    let (address, shutdown, task) = start_service(character_stat_service(pool.clone(), "a")).await;
    let (mut stream, key, roster) =
        connect_retail_with_roster(&pool, address, account_id, "RetailStats").await;
    // A roster entry is one whole 513-byte character block, with its worn part and zero stats.
    assert_eq!(roster.len(), 4 + pangya_protocol::CHARACTER_BLOCK_BYTES);
    assert_eq!(&roster[4..8], &0x0400_0000_u32.to_le_bytes());
    assert_eq!(&roster[8..12], &character_uid.to_le_bytes());
    assert_eq!(&roster[16..20], &STAT_PART.to_le_bytes());
    assert_eq!(&roster[4 + 456..4 + 461], &[0; 5]);

    // Upgrade power: Pang spent, the 0xC9 status update, then the acknowledgement.
    let power = stat_request(0, 0x0400_0000, character_uid);
    send_packet(&mut stream, key, 3, 0x0188, &power).await;
    let (opcode, spent) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x00c8);
    assert_eq!(
        u64::from_le_bytes(spent[0..8].try_into().expect("remaining")),
        2_900
    );
    assert_eq!(
        u64::from_le_bytes(spent[8..16].try_into().expect("spent")),
        2_100
    );
    let (opcode, update) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0216);
    assert_eq!(update[8], 0xc9);
    assert_eq!(&update[9..13], &0x0400_0000_u32.to_le_bytes());
    assert_eq!(&update[13..17], &character_uid.to_le_bytes());
    assert_eq!(&update[33..43], &[1, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    let (opcode, ack) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x026f);
    assert_eq!(status_and_stat(&ack), (0, 0));
    assert_eq!(character_levels(&pool, character_id).await, (1, 0, 0, 0, 0));
    assert_eq!(pang_of(&pool, account_id).await, 2_900);

    // The exact encrypted frame again (same salt): the stored result is replayed, nothing is
    // charged or raised a second time.
    send_packet(&mut stream, key, 3, 0x0188, &power).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x00c8);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0216);
    let (opcode, ack) = receive_packet(&mut stream, key).await;
    assert_eq!((opcode, status_and_stat(&ack)), (0x026f, (0, 0)));
    assert_eq!(character_levels(&pool, character_id).await, (1, 0, 0, 0, 0));
    assert_eq!(pang_of(&pool, account_id).await, 2_900);
    let ledger: i64 =
        sqlx::query_scalar("SELECT count(*) FROM character_stat_operations WHERE account_id = $1")
            .bind(account_id.get())
            .fetch_one(&pool)
            .await
            .expect("ledger");
    assert_eq!(ledger, 1);

    // Refusals: the one power slot is used, spin has no slot, accuracy has a slot but no price,
    // the character is not owned, and the selector is past curve. Each is a single response.
    for (salt, payload, expected) in [
        (4, power.clone(), (0x0520_0503, 0)),
        (
            5,
            stat_request(3, 0x0400_0000, character_uid),
            (0x0520_0503, 3),
        ),
        (
            6,
            stat_request(2, 0x0400_0000, character_uid),
            (0x0520_0504, 2),
        ),
        (
            7,
            stat_request(0, 0x0400_0000, character_uid + 1),
            (0x0520_0501, 0),
        ),
        (
            8,
            stat_request(7, 0x0400_0000, character_uid),
            (0x0520_0502, 7),
        ),
    ] {
        send_packet(&mut stream, key, salt, 0x0188, &payload).await;
        let (opcode, body) = receive_packet(&mut stream, key).await;
        assert_eq!((opcode, status_and_stat(&body)), (0x026f, expected));
    }
    assert_eq!(character_levels(&pool, character_id).await, (1, 0, 0, 0, 0));
    assert_eq!(pang_of(&pool, account_id).await, 2_900);

    // Downgrade power: no Pang moves, so no 0x00C8, and no refund.
    send_packet(&mut stream, key, 9, 0x0189, &power).await;
    let (opcode, update) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0216);
    assert_eq!(&update[33..43], &[0; 10]);
    let (opcode, ack) = receive_packet(&mut stream, key).await;
    assert_eq!((opcode, status_and_stat(&ack)), (0x0270, (0, 0)));
    assert_eq!(character_levels(&pool, character_id).await, (0, 0, 0, 0, 0));
    assert_eq!(pang_of(&pool, account_id).await, 2_900);
    send_packet(&mut stream, key, 10, 0x0189, &power).await;
    let (opcode, ack) = receive_packet(&mut stream, key).await;
    assert_eq!((opcode, status_and_stat(&ack)), (0x0270, (0x0520_0553, 0)));

    // Slot unlock and mastery card apply are refused with SuperSS-Dev's codes.
    let mut expand = Vec::new();
    expand.extend_from_slice(&0x0400_0000_u32.to_le_bytes());
    expand.extend_from_slice(&character_uid.to_le_bytes());
    send_packet(&mut stream, key, 11, 0x0187, &expand).await;
    let (opcode, body) = receive_packet(&mut stream, key).await;
    assert_eq!(
        (opcode, body),
        (0x026e, 0x0520_0652_u32.to_le_bytes().to_vec())
    );
    let mut card = expand.clone();
    card.extend_from_slice(&0x7c00_0001_u32.to_le_bytes());
    card.extend_from_slice(&0_u32.to_le_bytes());
    card.extend_from_slice(&1_u32.to_le_bytes());
    send_packet(&mut stream, key, 12, 0x018a, &card).await;
    let (opcode, body) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0271);
    assert_eq!(status_and_stat(&body), (0x0520_0750, 0x7c00_0001));

    // Buy the power level back, then restart the server and check the roster projects it.
    send_packet(&mut stream, key, 13, 0x0188, &power).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x00c8);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0216);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x026f);
    assert_eq!(pang_of(&pool, account_id).await, 800);
    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());

    let (address, shutdown, task) = start_service(character_stat_service(pool.clone(), "b")).await;
    let (stream, _key, roster) =
        connect_retail_with_roster(&pool, address, account_id, "RetailStats").await;
    assert_eq!(&roster[4 + 456..4 + 461], &[1, 0, 0, 0, 0]);
    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

async fn inventory_row_quantity(pool: &PgPool, id: i64) -> Option<i64> {
    sqlx::query_scalar("SELECT quantity FROM inventory_items WHERE id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await
        .expect("inventory quantity")
}

/// Issue #26 over the real encrypted transport: the inventory screen's discard, rental, buff and
/// refill buttons each get their reference response, durable removals persist exactly once, and
/// nothing closes the connection.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_inventory_lifecycle_answers_every_button_without_disconnecting(pool: PgPool) {
    let account = create_account(&pool, "RetailInvLife", 0, 0x1000_0000).await;
    let account_id = account.account.id;
    let stack: i64 = sqlx::query_scalar(
        "INSERT INTO inventory_items (account_id, item_type_id, starter_key, quantity, inventory_class) \
         VALUES ($1, 436207617, 'e2e.inventory.stack', 5, 'consumable') RETURNING id",
    )
    .bind(account_id.get())
    .fetch_one(&pool)
    .await
    .expect("consumable stack");
    let rental: i64 = sqlx::query_scalar(
        "INSERT INTO inventory_items (account_id, item_type_id, starter_key, quantity, inventory_class, expires_at) \
         VALUES ($1, 134217729, 'e2e.inventory.rental', 1, 'character_part', now() + interval '1 day') RETURNING id",
    )
    .bind(account_id.get())
    .fetch_one(&pool)
    .await
    .expect("rental part");
    let stack_id = u32::try_from(stack).expect("stack id");
    let rental_id = u32::try_from(rental).expect("rental id");
    let service = retail_economy_service(pool.clone(), Arc::new(M2Metrics::default()));
    let (address, shutdown, task) = start_service(service).await;
    let (mut stream, key, _) =
        connect_retail_social_client(&pool, address, account_id, "RetailInvLife").await;

    let mut discard_two = Vec::new();
    discard_two.extend_from_slice(&0x1a00_0001_u32.to_le_bytes());
    discard_two.extend_from_slice(&2_u32.to_le_bytes());
    let mut expected = vec![1_u8];
    expected.extend_from_slice(&0x1a00_0001_u32.to_le_bytes());
    expected.extend_from_slice(&2_u32.to_le_bytes());
    expected.extend_from_slice(&stack_id.to_le_bytes());

    // Discard two: 0x00C5 success, three left.
    send_packet(&mut stream, key, 3, 0x0064, &discard_two).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x00c5, expected.clone())
    );
    assert_eq!(inventory_row_quantity(&pool, stack).await, Some(3));
    // The exact frame again (same salt) replays the stored result and removes nothing.
    send_packet(&mut stream, key, 3, 0x0064, &discard_two).await;
    assert_eq!(receive_packet(&mut stream, key).await, (0x00c5, expected));
    assert_eq!(inventory_row_quantity(&pool, stack).await, Some(3));

    // A club set is not an Item.iff row, more than owned, and a short body: one refusal byte each.
    let mut club = Vec::new();
    club.extend_from_slice(&0x1000_0000_u32.to_le_bytes());
    club.extend_from_slice(&1_u32.to_le_bytes());
    let mut too_many = Vec::new();
    too_many.extend_from_slice(&0x1a00_0001_u32.to_le_bytes());
    too_many.extend_from_slice(&4_u32.to_le_bytes());
    for (salt, body) in [(4, club), (5, too_many), (6, vec![1, 2, 3])] {
        send_packet(&mut stream, key, salt, 0x0064, &body).await;
        assert_eq!(receive_packet(&mut stream, key).await, (0x00c5, vec![0xff]));
    }
    assert_eq!(inventory_row_quantity(&pool, stack).await, Some(3));

    // Delete the rental part: 0x0190 success, then a refusal once it is gone.
    let rental_body = rental_id.to_le_bytes().to_vec();
    send_packet(&mut stream, key, 7, 0x00e7, &rental_body).await;
    let mut deleted = vec![0_u8];
    deleted.extend_from_slice(&0x0800_0001_u32.to_le_bytes());
    deleted.extend_from_slice(&rental_id.to_le_bytes());
    assert_eq!(receive_packet(&mut stream, key).await, (0x0190, deleted));
    assert_eq!(inventory_row_quantity(&pool, rental).await, None);
    send_packet(&mut stream, key, 8, 0x00e7, &rental_body).await;
    assert_eq!(receive_packet(&mut stream, key).await, (0x0190, vec![1]));

    // Extend, buff and refill are refused with their reference responses and change nothing.
    send_packet(&mut stream, key, 9, 0x00e6, &stack_id.to_le_bytes()).await;
    assert_eq!(receive_packet(&mut stream, key).await, (0x018f, vec![1]));
    send_packet(&mut stream, key, 10, 0x00d8, &0x1a00_0001_u32.to_le_bytes()).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0181, 0x0404_u32.to_le_bytes().to_vec())
    );
    let mut refill = Vec::new();
    refill.extend_from_slice(&0x1a00_0001_u32.to_le_bytes());
    refill.extend_from_slice(&0x1400_0000_u32.to_le_bytes());
    send_packet(&mut stream, key, 11, 0x00ec, &refill).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0197, vec![0; 11])
    );
    assert_eq!(inventory_row_quantity(&pool, stack).await, Some(3));

    // Discard the rest: the row is gone and the connection is still serving requests.
    let mut discard_rest = Vec::new();
    discard_rest.extend_from_slice(&0x1a00_0001_u32.to_le_bytes());
    discard_rest.extend_from_slice(&3_u32.to_le_bytes());
    send_packet(&mut stream, key, 12, 0x0064, &discard_rest).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x00c5);
    assert_eq!(inventory_row_quantity(&pool, stack).await, None);
    send_packet(&mut stream, key, 13, 0x00d8, &0x1a00_0001_u32.to_le_bytes()).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0181);

    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// Issue #26: a part rented from the shop (`0x001d` option 1) is charged its `Part.iff` rental
/// price for seven days and filed by `0x00aa` with SuperSS's rental flag, end date and days
/// (`GAME/item_manager.cpp:259-266`); renting it again while it runs is refused; extending it
/// (`0x00e6`) charges the price again for seven days from now and answers `0x00c8` then
/// `0x018f` (`GAME/channel.cpp:6747-6760`); a relog lists it with flag `0x60` and its window.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_parts_rent_for_a_week_and_extend(pool: PgPool) {
    let account = create_account(&pool, "RetailRent", 0, 0x1000_0000).await;
    let account_id = account.account.id;
    sqlx::query("UPDATE profiles SET pang = 5000 WHERE account_id = $1")
        .bind(account_id.get())
        .execute(&pool)
        .await
        .expect("fund");
    let (address, shutdown, task) =
        start_service(character_stat_service(pool.clone(), "rent")).await;
    let (mut stream, key, _) =
        connect_retail_with_roster(&pool, address, account_id, "RetailRent").await;

    let mut rent = shop_line(STAT_PART, STAT_PART_RENTAL);
    rent[0] = 1;
    send_packet(&mut stream, key, 3, 0x001d, &rent).await;
    let frames = receive_frames(&mut stream, key, 4).await;
    let opcodes: Vec<u16> = frames.iter().map(|(opcode, _)| *opcode).collect();
    assert_eq!(opcodes, [0x00c8, 0x0096, 0x00aa, 0x0068]);
    let spent = &frames[0].1;
    assert_eq!(
        u64::from_le_bytes(spent[0..8].try_into().expect("left")),
        3_500
    );
    assert_eq!(
        u64::from_le_bytes(spent[8..16].try_into().expect("spent")),
        1_500
    );
    let (row_id, hours_left, end_year): (i64, f64, i32) = sqlx::query_as(
        "SELECT id, EXTRACT(EPOCH FROM expires_at - now())::float8 / 3600, \
                EXTRACT(YEAR FROM expires_at AT TIME ZONE 'UTC')::int \
         FROM inventory_items WHERE account_id = $1 AND item_type_id = $2",
    )
    .bind(account_id.get())
    .bind(i64::from(STAT_PART))
    .fetch_one(&pool)
    .await
    .expect("rented row");
    assert!(
        (167.0..=168.0).contains(&hours_left),
        "seven days: {hours_left} hours"
    );
    let assign = &frames[2].1;
    assert_eq!(&assign[2..6], &STAT_PART.to_le_bytes());
    assert_eq!(
        &assign[6..10],
        &u32::try_from(row_id).expect("id").to_le_bytes()
    );
    assert_eq!(&assign[10..13], &[7, 0, 6], "seven days, time flag 6");
    let year = u16::try_from(end_year).expect("year");
    assert_eq!(&assign[15..17], &year.to_le_bytes(), "the end date's year");

    // Renting it again while it runs is refused and charges nothing.
    send_packet(&mut stream, key, 4, 0x001d, &rent).await;
    let refused = drain_frames(&mut stream, key, Duration::from_millis(900)).await;
    assert!(!refused.iter().any(|(opcode, _)| *opcode == 0x00aa));

    // Extend: the price again, seven days from now.
    sqlx::query("UPDATE inventory_items SET expires_at = now() + interval '1 day' WHERE id = $1")
        .bind(row_id)
        .execute(&pool)
        .await
        .expect("age the rental");
    let id = u32::try_from(row_id).expect("id");
    send_packet(&mut stream, key, 5, 0x00e6, &id.to_le_bytes()).await;
    let (opcode, spent) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x00c8);
    assert_eq!(
        u64::from_le_bytes(spent[0..8].try_into().expect("left")),
        2_000
    );
    let mut extended = vec![0_u8];
    extended.extend_from_slice(&STAT_PART.to_le_bytes());
    extended.extend_from_slice(&id.to_le_bytes());
    assert_eq!(receive_packet(&mut stream, key).await, (0x018f, extended));
    let hours: f64 = sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM expires_at - now())::float8 / 3600 FROM inventory_items WHERE id = $1",
    )
    .bind(row_id)
    .fetch_one(&pool)
    .await
    .expect("extended");
    assert!(
        (167.0..=168.0).contains(&hours),
        "extended to a week: {hours}"
    );
    // Short of Pang: refused, nothing moves.
    sqlx::query("UPDATE profiles SET pang = 10 WHERE account_id = $1")
        .bind(account_id.get())
        .execute(&pool)
        .await
        .expect("drain");
    send_packet(&mut stream, key, 6, 0x00e6, &id.to_le_bytes()).await;
    assert_eq!(receive_packet(&mut stream, key).await, (0x018f, vec![1]));
    drop(stream);

    // A relog lists the rental with flag 0x60, its hours left and its window.
    let token = issue_token(&pool, account_id, SystemTime::now(), ServiceKind::Game).await;
    let (mut stream, key) = connect_game_retail(address).await;
    send_typed(
        &mut stream,
        key,
        1,
        &pangya_protocol::RetailGameAuth {
            username: b"RetailRent".to_vec(),
            user_id: u32::try_from(account_id.get()).expect("user id"),
            login_key: zeroize::Zeroizing::new(token.into_bytes()),
            client_version: pangya_protocol::US852_SERVER_VERSION.to_vec(),
            session_key: zeroize::Zeroizing::new(Vec::new()),
        },
    )
    .await;
    let mut inventory = Vec::new();
    for _ in 0..RETAIL_BOOTSTRAP_FRAMES {
        let (opcode, body) = receive_packet(&mut stream, key).await;
        if opcode == 0x0073 {
            inventory.extend_from_slice(&body);
        }
    }
    let mut needle = id.to_le_bytes().to_vec();
    needle.extend_from_slice(&STAT_PART.to_le_bytes());
    let at = inventory
        .windows(8)
        .position(|window| window == needle.as_slice())
        .expect("rental row listed");
    let row = &inventory[at..];
    assert_eq!(row[23], 0x60, "rental flag");
    let start = i64::from_le_bytes(row[24..32].try_into().expect("start"));
    let end = i64::from_le_bytes(row[32..40].try_into().expect("end"));
    assert_eq!(end - start, 7 * 86_400);
    assert!(u32::from_le_bytes(row[8..12].try_into().expect("hours")) >= 167);
    drop(stream);

    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// Issues #19/#90: a part bought for an owned caddie goes on that caddie for the days bought,
/// priced from `CaddieItem.iff` and filed by `0x00aa` as `{part, caddie id, hours, flag 2}`
/// (SuperSS `item_manager.cpp:493-526`, `:1044-1098`); the same part again adds its days; a part
/// for a caddie the player does not own is refused with `0x0068 {11}` (`channel.cpp:5970-5978`);
/// the roster shows the part and its hours; and a caddie on holiday cannot be equipped, answered
/// as a success with no caddie (`player.cpp:1206-1218`).
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_caddie_parts_and_holiday_equip(pool: PgPool) {
    let account = create_account(&pool, "RetailCadPart", 0, 0x1000_0000).await;
    let account_id = account.account.id;
    let caddie_id: i64 = sqlx::query_scalar(
        "INSERT INTO inventory_items \
         (account_id, item_type_id, starter_key, quantity, inventory_class) \
         VALUES ($1, 469762064, 'e2e.caddie.part', 1, 'caddie') RETURNING id",
    )
    .bind(account_id.get())
    .fetch_one(&pool)
    .await
    .expect("caddie");
    sqlx::query("UPDATE profiles SET pang = 5000 WHERE account_id = $1")
        .bind(account_id.get())
        .execute(&pool)
        .await
        .expect("fund");
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            caddie_catalog(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("caddie service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut stream, key, _) =
        connect_retail_with_roster(&pool, address, account_id, "RetailCadPart").await;
    let wire_id = u32::try_from(caddie_id).expect("caddie id");
    let line = |type_id: u32, days: u16, price: u32| {
        let mut purchase = pangya_protocol::PacketWriter::default();
        purchase.u8(0);
        purchase.u16_le(1);
        purchase.u32_le(u32::MAX);
        purchase.u32_le(type_id);
        purchase.u16_le(days);
        purchase.u16_le(0);
        purchase.u32_le(1);
        purchase.u32_le(price);
        purchase.u32_le(0);
        purchase.u32_le(0);
        purchase.into_inner()
    };

    // Seven days of Pippin's part: 750 Pang, on the caddie for 168 hours.
    send_packet(&mut stream, key, 3, 0x001d, &line(0x2200_0002, 7, 750)).await;
    let frames = drain_frames(&mut stream, key, Duration::from_millis(900)).await;
    let opcodes: Vec<u16> = frames.iter().map(|(opcode, _)| *opcode).collect();
    assert_eq!(opcodes, [0x00c8, 0x0096, 0x00aa, 0x0068]);
    assert_eq!(
        u64::from_le_bytes(frames[0].1[0..8].try_into().expect("left")),
        4_250
    );
    let row = &frames[2].1[2..];
    assert_eq!(&row[0..4], &0x2200_0002_u32.to_le_bytes());
    assert_eq!(&row[4..8], &wire_id.to_le_bytes(), "filed under the caddie");
    assert_eq!(&row[8..11], &[168, 0, 2], "168 hours, time flag 2");
    // The same part again: seven more days on top.
    send_packet(&mut stream, key, 4, 0x001d, &line(0x2200_0002, 7, 750)).await;
    let _ = drain_frames(&mut stream, key, Duration::from_millis(900)).await;
    let (part, hours): (Option<i64>, f64) = sqlx::query_as(
        "SELECT parts_type_id, EXTRACT(EPOCH FROM parts_until - now())::float8 / 3600 \
         FROM caddie_employment WHERE inventory_item_id = $1",
    )
    .bind(caddie_id)
    .fetch_one(&pool)
    .await
    .expect("part");
    assert_eq!(part, Some(0x2200_0002));
    assert!((335.0..=336.0).contains(&hours), "two weeks: {hours}");
    // Papel's part without Papel: refused with 11, nothing charged.
    send_packet(&mut stream, key, 5, 0x001d, &line(0x2000_2001, 7, 750)).await;
    let (opcode, body) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0068);
    assert_eq!(&body[..4], &11_u32.to_le_bytes());
    // Days with no price are refused.
    send_packet(&mut stream, key, 6, 0x001d, &line(0x2200_0002, 15, 0)).await;
    let (opcode, body) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0068);
    assert_eq!(&body[..4], &1_u32.to_le_bytes());
    let pang: i64 = sqlx::query_scalar("SELECT pang FROM profiles WHERE account_id = $1")
        .bind(account_id.get())
        .fetch_one(&pool)
        .await
        .expect("pang");
    assert_eq!(pang, 3_500);

    // Equip, unequip, equip again (#172): the same body sent again is a new change, so the
    // caddie ends up worn, as the client is told.
    let mut equip = vec![1];
    equip.extend_from_slice(&wire_id.to_le_bytes());
    let mut worn = vec![4, 1];
    worn.extend_from_slice(&wire_id.to_le_bytes());
    let caddie_slot = |pool: PgPool| async move {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM player_equipment_slots \
             WHERE account_id = $1 AND slot_family = 'caddie'",
        )
        .bind(account_id.get())
        .fetch_one(&pool)
        .await
        .expect("caddie slot")
    };
    send_packet(&mut stream, key, 7, 0x0020, &equip).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x006b, worn.clone())
    );
    send_packet(&mut stream, key, 8, 0x0020, &[1, 0, 0, 0, 0]).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x006b, vec![4, 1, 0, 0, 0, 0])
    );
    assert_eq!(caddie_slot(pool.clone()).await, 0);
    send_packet(&mut stream, key, 9, 0x0020, &equip).await;
    assert_eq!(receive_packet(&mut stream, key).await, (0x006b, worn));
    assert_eq!(
        caddie_slot(pool.clone()).await,
        1,
        "the stored caddie matches the reply"
    );

    // On holiday the same request no longer equips it: answered as a success with no caddie,
    // and nothing is worn.
    sqlx::query(
        "UPDATE caddie_employment SET employed_until = now() - interval '1 hour' \
         WHERE inventory_item_id = $1",
    )
    .bind(caddie_id)
    .execute(&pool)
    .await
    .expect("holiday");
    send_packet(&mut stream, key, 10, 0x0020, &equip).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x006b, vec![4, 1, 0, 0, 0, 0])
    );
    assert_eq!(caddie_slot(pool.clone()).await, 0);
    drop(stream);

    // The roster carries the part and its hours.
    let token = issue_token(&pool, account_id, SystemTime::now(), ServiceKind::Game).await;
    let (mut stream, key) = connect_game_retail(address).await;
    send_typed(
        &mut stream,
        key,
        1,
        &pangya_protocol::RetailGameAuth {
            username: b"RetailCadPart".to_vec(),
            user_id: u32::try_from(account_id.get()).expect("user id"),
            login_key: zeroize::Zeroizing::new(token.into_bytes()),
            client_version: pangya_protocol::US852_SERVER_VERSION.to_vec(),
            session_key: zeroize::Zeroizing::new(Vec::new()),
        },
    )
    .await;
    let mut roster = None;
    for _ in 0..RETAIL_BOOTSTRAP_FRAMES {
        let (opcode, body) = receive_packet(&mut stream, key).await;
        if opcode == 0x0071 {
            roster = Some(body);
        }
    }
    let roster = roster.expect("roster");
    let caddie = &roster[4..];
    assert_eq!(&caddie[8..12], &0x2200_0002_u32.to_le_bytes(), "the part");
    let hours = u16::from_le_bytes([caddie[20], caddie[21]]);
    assert!((335..=336).contains(&hours), "hours left: {hours}");
    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// Issue #26: a worn rental part that runs out while its player is online comes off within one
/// sweep, as SuperSS's ten-second warehouse check does (`SESSION/player_manager.cpp:489-560`),
/// and the player is shown the change as the `0x006b` character reply, without relogging.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_rentals_expire_while_online(pool: PgPool) {
    let account = create_account(&pool, "RetailExpire", 0, 0x1000_0000).await;
    let account_id = account.account.id;
    let character_id = account.character.id.get();
    let part_id: i64 = sqlx::query_scalar(
        "INSERT INTO inventory_items \
         (account_id, item_type_id, starter_key, quantity, inventory_class, expires_at) \
         VALUES ($1, $2, 'e2e.expire.part', 1, 'character_part', now() + interval '1 hour') \
         RETURNING id",
    )
    .bind(account_id.get())
    .bind(i64::from(STAT_PART))
    .fetch_one(&pool)
    .await
    .expect("rented part");
    sqlx::query(
        "INSERT INTO character_part_slots (account_id, character_id, slot_index, inventory_item_id, item_type_id) \
         VALUES ($1, $2, 0, $3, $4)",
    )
    .bind(account_id.get())
    .bind(character_id)
    .bind(part_id)
    .bind(i64::from(STAT_PART))
    .execute(&pool)
    .await
    .expect("worn part");

    let service = character_stat_service_with(pool.clone(), "expire", Duration::from_millis(200));
    let (address, shutdown, task) = start_service(service).await;
    let (mut stream, key, roster) =
        connect_retail_with_roster(&pool, address, account_id, "RetailExpire").await;
    assert_eq!(&roster[16..20], &STAT_PART.to_le_bytes(), "worn at login");
    // Nothing happens while it runs.
    assert!(
        drain_frames(&mut stream, key, Duration::from_millis(700))
            .await
            .is_empty()
    );

    sqlx::query(
        "UPDATE inventory_items SET expires_at = now() - interval '1 second' WHERE id = $1",
    )
    .bind(part_id)
    .execute(&pool)
    .await
    .expect("run out");
    let frames = drain_frames(&mut stream, key, Duration::from_millis(1500)).await;
    assert_eq!(frames.len(), 1, "one update: {frames:?}");
    let (opcode, body) = &frames[0];
    assert_eq!(*opcode, 0x006b);
    assert_eq!(&body[..2], &[4, 0], "applied, character parts");
    assert_eq!(body.len(), 2 + pangya_protocol::CHARACTER_BLOCK_BYTES);
    assert_eq!(&body[2 + 12..2 + 16], &[0; 4], "the part is off");
    let worn: i64 =
        sqlx::query_scalar("SELECT count(*) FROM character_part_slots WHERE account_id = $1")
            .bind(account_id.get())
            .fetch_one(&pool)
            .await
            .expect("slots");
    assert_eq!(worn, 0);
    assert_eq!(
        inventory_row_quantity(&pool, part_id).await,
        Some(1),
        "the row stays owned, to renew or delete"
    );
    // Once off, later sweeps send nothing.
    assert!(
        drain_frames(&mut stream, key, Duration::from_millis(700))
            .await
            .is_empty()
    );

    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// Issue #26: an item with a `TimeLimitItem.iff` row starts its buff when used (`0x00d8`), as
/// SuperSS `channel::requestUseItemBuff` does (`GAME/channel.cpp:13327-13480`): one item leaves
/// the stack and `0x0181` answers `2, 1, typeid` and the 65-byte `ItemBuff` carrying the whole
/// run; the same item again adds its minutes and keeps the start; an item not owned is refused
/// with SuperSS's code; and a relog lists the running buff with the time left.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_item_buffs_start_extend_and_list_at_login(pool: PgPool) {
    let account = create_account(&pool, "RetailBuff", 0, 0x1000_0000).await;
    let account_id = account.account.id;
    let stack: i64 = sqlx::query_scalar(
        "INSERT INTO inventory_items (account_id, item_type_id, starter_key, quantity, inventory_class) \
         VALUES ($1, 402653184, 'e2e.buff.stack', 2, 'consumable') RETURNING id",
    )
    .bind(account_id.get())
    .fetch_one(&pool)
    .await
    .expect("buff item");
    let (address, shutdown, task) =
        start_service(character_stat_service(pool.clone(), "buff")).await;
    let (mut stream, key, _) =
        connect_retail_with_roster(&pool, address, account_id, "RetailBuff").await;

    let item = 0x1800_0000_u32.to_le_bytes();
    let tempo = |body: &[u8]| {
        let high = u32::from(u16::from_le_bytes([body[12 + 56], body[12 + 57]]));
        let low = u32::from(u16::from_le_bytes([body[12 + 58], body[12 + 59]]));
        high * 0xffff + low
    };
    send_packet(&mut stream, key, 3, 0x00d8, &item).await;
    let (opcode, first) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0181);
    assert_eq!(first.len(), 12 + 65);
    assert_eq!(&first[..12], &[2, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0x18]);
    assert_eq!(&first[12 + 4..12 + 8], &item);
    assert_eq!(&first[12 + 60..12 + 64], &1_u32.to_le_bytes(), "type 1");
    assert_eq!(first[12 + 64], 1, "in use");
    assert_eq!(tempo(&first), 7_200, "two hours");
    assert_eq!(inventory_row_quantity(&pool, stack).await, Some(1));

    // Again while it runs: two more hours on the end, the same start.
    send_packet(&mut stream, key, 4, 0x00d8, &item).await;
    let (opcode, second) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0181);
    assert_eq!(
        &second[12 + 28..12 + 44],
        &first[12 + 28..12 + 44],
        "same start"
    );
    assert!(
        (14_399..=14_400).contains(&tempo(&second)),
        "four hours in all"
    );
    assert_eq!(
        inventory_row_quantity(&pool, stack).await,
        None,
        "the stack is used up"
    );

    // None left: SuperSS's not-owned code, low 16 bits only.
    send_packet(&mut stream, key, 5, 0x00d8, &item).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0181, 0x0402_u32.to_le_bytes().to_vec())
    );
    drop(stream);

    // A relog lists the running buff, with the time left.
    let token = issue_token(&pool, account_id, SystemTime::now(), ServiceKind::Game).await;
    let (mut stream, key) = connect_game_retail(address).await;
    send_typed(
        &mut stream,
        key,
        1,
        &pangya_protocol::RetailGameAuth {
            username: b"RetailBuff".to_vec(),
            user_id: u32::try_from(account_id.get()).expect("user id"),
            login_key: zeroize::Zeroizing::new(token.into_bytes()),
            client_version: pangya_protocol::US852_SERVER_VERSION.to_vec(),
            session_key: zeroize::Zeroizing::new(Vec::new()),
        },
    )
    .await;
    let mut list = None;
    for _ in 0..=RETAIL_BOOTSTRAP_FRAMES {
        let (opcode, body) = receive_packet(&mut stream, key).await;
        if opcode == 0x0181 {
            list = Some(body);
        }
    }
    let list = list.expect("buffs listed at login");
    assert_eq!(list.len(), 5 + 65);
    assert_eq!(&list[..5], &[0, 0, 0, 0, 1]);
    assert_eq!(&list[5 + 4..5 + 8], &item);
    let high = u32::from(u16::from_le_bytes([list[5 + 56], list[5 + 57]]));
    let low = u32::from(u16::from_le_bytes([list[5 + 58], list[5 + 59]]));
    assert!(
        (14_000..=14_400).contains(&(high * 0xffff + low)),
        "time left"
    );
    drop(stream);

    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// A client-schema catalog with three daily quests (difficulties 1, 2, 2, as in the U.S. table),
/// each with one objective counting to three, and a reward of two `0x1a000001` consumables.
fn daily_quest_catalog() -> Catalog {
    let base = std::env::temp_dir().join(format!("pangya-e2e-quests-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("temp");
    let record = |type_id: u32, size: usize| {
        let mut record = vec![0_u8; size];
        record[0..4].copy_from_slice(&1_u32.to_le_bytes());
        record[4..8].copy_from_slice(&type_id.to_le_bytes());
        record
    };
    let word = |record: &mut Vec<u8>, offset: usize, value: u32| {
        record[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    };
    let mut manifest = String::from("manifest_version = 3\n\n");
    manifest += &stat_client_table(
        &base,
        "character.bin",
        "character",
        16,
        &[record(0x0400_0000, 16)],
    );
    manifest += &stat_client_table(
        &base,
        "club_set.bin",
        "club_set",
        16,
        &[record(0x1000_0000, 16)],
    );
    manifest += &stat_client_table(&base, "ball.bin", "ball", 16, &[record(0x1400_0000, 16)]);
    let mut consumable = record(0x1a00_0001, 208);
    word(&mut consumable, pangya_data::CLIENT_PRICE_OFFSET, 100);
    consumable[pangya_data::CLIENT_SHOP_FLAG_OFFSET] = pangya_data::CLIENT_SHOP_LISTED_BIT;
    manifest += &stat_client_table(&base, "item.bin", "consumable", 208, &[consumable]);
    let quests: Vec<Vec<u8>> = [
        (0x7800_0004_u32, 1_u32, 0x7480_0001_u32),
        (0x7800_0005, 2, 0x7480_0002),
        (0x7800_0006, 2, 0x7480_0003),
    ]
    .into_iter()
    .map(|(type_id, difficulty, objective)| {
        let mut quest = record(type_id, 196);
        word(
            &mut quest,
            pangya_data::CLIENT_QUEST_TYPE_OFFSET,
            difficulty,
        );
        word(
            &mut quest,
            pangya_data::CLIENT_QUEST_OBJECTIVE_COUNT_OFFSET,
            1,
        );
        word(
            &mut quest,
            pangya_data::CLIENT_QUEST_OBJECTIVES_OFFSET,
            objective,
        );
        word(
            &mut quest,
            pangya_data::CLIENT_QUEST_REWARD_OFFSET,
            0x7400_0006,
        );
        quest
    })
    .collect();
    manifest += &stat_client_table(&base, "quest_item.bin", "quest_item", 196, &quests);
    let stuff = |type_id: u32, entry: u32, quantity: u32| {
        let mut row = record(type_id, 192);
        word(
            &mut row,
            pangya_data::CLIENT_QUEST_STUFF_ENTRIES_OFFSET,
            entry,
        );
        word(
            &mut row,
            pangya_data::CLIENT_QUEST_STUFF_ENTRIES_OFFSET + 20,
            quantity,
        );
        row
    };
    manifest += &stat_client_table(
        &base,
        "quest_stuff.bin",
        "quest_stuff",
        192,
        &[
            stuff(0x7400_0006, 0x1a00_0001, 2),
            stuff(0x7480_0001, 0x6c40_000a, 3),
            stuff(0x7480_0002, 0x6c40_000a, 3),
            stuff(0x7480_0003, 0x6c40_000a, 3),
        ],
    );
    // One achievement at the PAK's real 1,512-byte width (issue #9), tracking the second
    // objective with the first as its accumulating base.
    let mut achievement = record(0x4c00_0001, pangya_data::CLIENT_ACHIEVEMENT_RECORD_BYTES);
    word(
        &mut achievement,
        pangya_data::CLIENT_ACHIEVEMENT_BASE_OBJECTIVE_OFFSET,
        0x7480_0001,
    );
    word(
        &mut achievement,
        pangya_data::CLIENT_ACHIEVEMENT_OBJECTIVES_OFFSET,
        0x7480_0002,
    );
    word(
        &mut achievement,
        pangya_data::CLIENT_ACHIEVEMENT_OBJECTIVES_OFFSET + 4,
        0x7480_0001,
    );
    manifest += &stat_client_table(
        &base,
        "achievement.bin",
        "achievement",
        pangya_data::CLIENT_ACHIEVEMENT_RECORD_BYTES,
        &[achievement],
    );
    std::fs::write(base.join("manifest.toml"), manifest).expect("manifest");
    let catalog =
        Catalog::load(&base, std::path::Path::new("manifest.toml")).expect("quest catalog");
    std::fs::remove_dir_all(&base).expect("cleanup");
    catalog
}

fn quest_ids_body(ids: &[u32]) -> Vec<u8> {
    let mut body = u32::try_from(ids.len())
        .expect("count")
        .to_le_bytes()
        .to_vec();
    for id in ids {
        body.extend_from_slice(&id.to_le_bytes());
    }
    body
}

fn le_u32_at(body: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(body[offset..offset + 4].try_into().expect("u32"))
}

/// Issue #8 over the real encrypted transport: the panel's four requests get the reference
/// replies on one connection, the lineup is durable, accept creates counters, a completed quest
/// pays its consumable reward once, dismiss removes quests, and malformed or refused requests
/// get their refusals without closing anything.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_daily_quests_lineup_accept_reward_and_dismiss(pool: PgPool) {
    let account = create_account(&pool, "RetailQuest", 0, 0x1000_0000).await;
    let account_id = account.account.id;
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            daily_quest_catalog(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("quest service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut stream, key, _) =
        connect_retail_with_roster(&pool, address, account_id, "RetailQuest").await;

    // Issue #9: login created the catalog's one achievement, and the window lists it with both
    // objectives at zero, in catalog order, then opens with `0x022C {0}`.
    let achievements: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM player_quests WHERE account_id = $1 AND kind = 'achievement'",
    )
    .bind(account_id.get())
    .fetch_one(&pool)
    .await
    .expect("achievements");
    assert_eq!(achievements, 1);
    let own = u32::try_from(account_id.get()).expect("user id");
    send_packet(&mut stream, key, 2, 0x0157, &own.to_le_bytes()).await;
    let (opcode, page) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x022d);
    assert_eq!(page.len(), 12 + 12 + 2 * 12);
    assert_eq!(
        (
            le_u32_at(&page, 0),
            le_u32_at(&page, 4),
            le_u32_at(&page, 8)
        ),
        (0, 1, 1)
    );
    assert_eq!(le_u32_at(&page, 12), 0x4c00_0001);
    assert_eq!(le_u32_at(&page, 20), 2);
    assert_eq!(
        (le_u32_at(&page, 24), le_u32_at(&page, 36)),
        (0x7480_0002, 0x7480_0001)
    );
    assert_eq!(receive_packet(&mut stream, key).await, (0x022c, vec![0; 4]));

    // Status: three one-step quest announcements, then the lineup.
    send_packet(&mut stream, key, 3, 0x0151, &[]).await;
    let (opcode, update) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0216);
    assert_eq!(le_u32_at(&update, 4), 3);
    assert_eq!(update.len(), 8 + 3 * 50);
    let ids: Vec<u32> = (0..3)
        .map(|index| le_u32_at(&update, 8 + index * 50 + 5))
        .collect();
    let (opcode, status) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0225);
    assert_eq!(le_u32_at(&status, 0), 0);
    assert_eq!(le_u32_at(&status, 12), 3);
    let mut lineup: Vec<u32> = (0..3)
        .map(|index| le_u32_at(&status, 16 + index * 4))
        .collect();
    lineup.sort_unstable();
    assert_eq!(lineup, vec![0x7800_0004, 0x7800_0005, 0x7800_0006]);
    assert_eq!(
        le_u32_at(&status, 28),
        0,
        "nothing removed on the first lineup"
    );
    let stored: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM player_quests WHERE account_id = $1 AND kind = 'daily'",
    )
    .bind(account_id.get())
    .fetch_one(&pool)
    .await
    .expect("stored quests");
    assert_eq!(stored, 3);

    // Opening the panel again the same day announces nothing new.
    send_packet(&mut stream, key, 4, 0x0151, &[]).await;
    let (opcode, update) = receive_packet(&mut stream, key).await;
    assert_eq!((opcode, update.len()), (0x0216, 8));
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0225);

    // Accept the first quest: its counter at zero, then the 0x0226 entry.
    send_packet(&mut stream, key, 5, 0x0152, &quest_ids_body(&ids[..1])).await;
    let (opcode, update) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0216);
    assert_eq!(le_u32_at(&update, 4), 1);
    assert_eq!(le_u32_at(&update, 9), 0x6c40_000a);
    let counter_id = le_u32_at(&update, 13);
    let (opcode, accepted) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0226);
    assert_eq!(accepted.len(), 8 + 33);
    assert_eq!((le_u32_at(&accepted, 0), le_u32_at(&accepted, 4)), (0, 1));
    assert_eq!(le_u32_at(&accepted, 13), ids[0]);
    assert_eq!(le_u32_at(&accepted, 17), 3);
    assert_eq!(le_u32_at(&accepted, 29), 0x6c40_000a);
    assert_eq!(le_u32_at(&accepted, 33), counter_id);

    // Claiming before the counter is complete is refused and changes nothing.
    send_packet(&mut stream, key, 6, 0x0153, &quest_ids_body(&ids[..1])).await;
    let (opcode, refused) = receive_packet(&mut stream, key).await;
    assert_eq!(
        (opcode, le_u32_at(&refused, 0), le_u32_at(&refused, 4)),
        (0x0227, 500_050, 0)
    );

    // Complete it directly (the match hooks are exercised by the evaluator's unit tests), then
    // claim: reward then 0x0227.
    sqlx::query(
        "UPDATE player_quest_counters c SET value = target FROM player_quests q \
         WHERE c.account_id = $1 AND q.account_id = c.account_id AND q.id = c.quest_id \
           AND q.kind = 'daily'",
    )
    .bind(account_id.get())
    .execute(&pool)
    .await
    .expect("complete");
    send_packet(&mut stream, key, 7, 0x0153, &quest_ids_body(&ids[..1])).await;
    let (opcode, update) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0216);
    assert_eq!(
        le_u32_at(&update, 4),
        2,
        "the granted stack and the removed counter"
    );
    assert_eq!(le_u32_at(&update, 9), 0x1a00_0001);
    assert_eq!((le_u32_at(&update, 21), le_u32_at(&update, 25)), (0, 2));
    let (opcode, claimed) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0227);
    assert_eq!(
        claimed,
        [0_u32, 1, ids[0]]
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect::<Vec<_>>()
    );
    let reward: i64 = sqlx::query_scalar(
        "SELECT quantity FROM inventory_items WHERE account_id = $1 AND item_type_id = 436207617",
    )
    .bind(account_id.get())
    .fetch_one(&pool)
    .await
    .expect("reward stack");
    assert_eq!(reward, 2);

    // Dismiss the other two; a zero-count accept and a short dismiss get their refusals.
    send_packet(&mut stream, key, 8, 0x0154, &quest_ids_body(&ids[1..])).await;
    let (opcode, update) = receive_packet(&mut stream, key).await;
    assert_eq!((opcode, update.len()), (0x0216, 8));
    let (opcode, dismissed) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0228);
    assert_eq!((le_u32_at(&dismissed, 0), le_u32_at(&dismissed, 4)), (0, 2));
    send_packet(&mut stream, key, 9, 0x0152, &0_u32.to_le_bytes()).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0226, vec![1, 0, 0, 0, 0, 0, 0, 0])
    );
    send_packet(&mut stream, key, 10, 0x0154, &[1, 0, 0]).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0228, vec![1, 0, 0, 0, 0, 0, 0, 0])
    );
    let remaining: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM player_quests WHERE account_id = $1 AND kind = 'daily'",
    )
    .bind(account_id.get())
    .fetch_one(&pool)
    .await
    .expect("remaining quests");
    assert_eq!(remaining, 0);

    // The connection still serves the panel.
    send_packet(&mut stream, key, 11, 0x0151, &[]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0216);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0225);

    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// A client-schema catalog whose only caddie, Pippin (`0x1c000010`), is employed by the month at
/// 30,000 pang, at the PAK's real 224-byte `Caddie.iff` width.
fn caddie_catalog() -> Catalog {
    let base = std::env::temp_dir().join(format!("pangya-e2e-caddies-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("temp");
    let record = |type_id: u32, size: usize| {
        let mut record = vec![0_u8; size];
        record[0..4].copy_from_slice(&1_u32.to_le_bytes());
        record[4..8].copy_from_slice(&type_id.to_le_bytes());
        record
    };
    let mut manifest = String::from("manifest_version = 3\n\n");
    for (filename, kind, type_id) in [
        ("character.bin", "character", 0x0400_0000),
        ("club_set.bin", "club_set", 0x1000_0000),
        ("ball.bin", "ball", 0x1400_0000),
    ] {
        manifest += &stat_client_table(&base, filename, kind, 16, &[record(type_id, 16)]);
    }
    let consumables = [0x1a00_0001_u32, 0x1a00_0002].map(|type_id| {
        let mut consumable = record(type_id, 208);
        consumable[pangya_data::CLIENT_PRICE_OFFSET..pangya_data::CLIENT_PRICE_OFFSET + 4]
            .copy_from_slice(&100_u32.to_le_bytes());
        consumable[pangya_data::CLIENT_SHOP_FLAG_OFFSET] = pangya_data::CLIENT_SHOP_LISTED_BIT;
        consumable
    });
    manifest += &stat_client_table(&base, "item.bin", "consumable", 208, &consumables);
    // Magic Box recipes at the real 140-byte width, each taking 0x1a000001: 1 makes one
    // 0x1a000002 from two; 2 does too, from level 10; 3 draws from random box 2; 4 makes the set
    // 0x24000001.
    let recipe = |sequence: u32, level: u32, receive: u32, quantity: u32, random_box: u32| {
        let mut recipe = vec![0_u8; pangya_data::CLIENT_MAGIC_BOX_RECORD_BYTES];
        for (offset, value) in [
            (0, sequence),
            (4, 1),
            (16, level),
            (24, receive),
            (28, quantity),
            (32, 0x1a00_0001),
            (48, if sequence == 1 { 2 } else { 1 }),
            (64, random_box),
        ] {
            recipe[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        recipe
    };
    manifest += &stat_client_table(
        &base,
        "magic_box.bin",
        "caddie_magic_box",
        pangya_data::CLIENT_MAGIC_BOX_RECORD_BYTES,
        &[
            recipe(1, 0, 0x1a00_0002, 1, 0),
            recipe(2, 10, 0x1a00_0002, 1, 0),
            recipe(3, 0, 0, 0, 2),
            recipe(4, 0, 0x2400_0001, 1, 0),
        ],
    );
    // Random box 2 holds one part, which its row times at ten days (`time_shop` at 0x6a/0x6b).
    let mut draw = Vec::new();
    for value in [2_u32, 0x0801_0032, 1, 100] {
        draw.extend_from_slice(&value.to_le_bytes());
    }
    manifest += &stat_client_table(
        &base,
        "magic_box_random.bin",
        "caddie_magic_box_random",
        16,
        &[draw],
    );
    let mut timed = record(0x0801_0032, 524);
    timed[0x6a] = 1;
    timed[0x6b] = 10;
    manifest += &stat_client_table(
        &base,
        "part.bin",
        "character_part",
        524,
        &[timed, record(0x0800_0001, 524), record(0x0800_0002, 524)],
    );
    // The set 0x24000001 holds the parts 0x08000001 and 0x08000002, at the PAK's width.
    let mut set = record(0x2400_0001, pangya_data::CLIENT_PAK_SET_ITEM_RECORD_BYTES);
    let at = pangya_data::CLIENT_PAK_SET_ITEM_CONTENTS_OFFSET;
    set[at..at + 4].copy_from_slice(&0x0800_0001_u32.to_le_bytes());
    set[at + 4..at + 8].copy_from_slice(&0x0800_0002_u32.to_le_bytes());
    manifest += &stat_client_table(
        &base,
        "set_item.bin",
        "set_item",
        pangya_data::CLIENT_PAK_SET_ITEM_RECORD_BYTES,
        &[set],
    );
    // One achievement whose single objective is one Magic Box exchange (counter 0x6C400082),
    // at the PAK's real QuestStuff and Achievement widths.
    let mut objective = record(
        0x7480_0001,
        pangya_data::CLIENT_PAK_QUEST_STUFF_RECORD_BYTES,
    );
    let at = pangya_data::CLIENT_PAK_QUEST_STUFF_ENTRIES_OFFSET;
    objective[at..at + 4].copy_from_slice(&0x6c40_0082_u32.to_le_bytes());
    objective[at + 20..at + 24].copy_from_slice(&1_u32.to_le_bytes());
    manifest += &stat_client_table(
        &base,
        "quest_stuff.bin",
        "quest_stuff",
        pangya_data::CLIENT_PAK_QUEST_STUFF_RECORD_BYTES,
        &[objective],
    );
    let mut achievement = record(0x4c00_0001, pangya_data::CLIENT_ACHIEVEMENT_RECORD_BYTES);
    let at = pangya_data::CLIENT_ACHIEVEMENT_OBJECTIVES_OFFSET;
    achievement[at..at + 4].copy_from_slice(&0x7480_0001_u32.to_le_bytes());
    manifest += &stat_client_table(
        &base,
        "achievement.bin",
        "achievement",
        pangya_data::CLIENT_ACHIEVEMENT_RECORD_BYTES,
        &[achievement],
    );
    let mut pippin = record(0x1c00_0010, pangya_data::CLIENT_PAK_CADDIE_RECORD_BYTES);
    let at = pangya_data::CLIENT_PAK_CADDIE_MONTHLY_FEE_OFFSET;
    pippin[at..at + 4].copy_from_slice(&30_000_u32.to_le_bytes());
    manifest += &stat_client_table(
        &base,
        "caddie.bin",
        "caddie",
        pangya_data::CLIENT_PAK_CADDIE_RECORD_BYTES,
        &[pippin],
    );
    // Caddie parts (#19): one of Pippin's (0x22000002) and one of Papel's (0x20002001), at the
    // PAK's 260-byte width, sold for Pang with 1/7/15/30-day prices at the record's end.
    let parts = [0x2200_0002_u32, 0x2000_2001].map(|type_id| {
        let mut part = record(type_id, 260);
        part[pangya_data::CLIENT_PRICE_OFFSET..pangya_data::CLIENT_PRICE_OFFSET + 4]
            .copy_from_slice(&250_u32.to_le_bytes());
        part[pangya_data::CLIENT_SHOP_FLAG_OFFSET] = pangya_data::CLIENT_SHOP_LISTED_BIT;
        for (index, price) in [250_u16, 750, 0, 2_000].into_iter().enumerate() {
            part[248 + 2 * index..250 + 2 * index].copy_from_slice(&price.to_le_bytes());
        }
        part
    });
    manifest += &stat_client_table(&base, "caddie_item.bin", "caddie_item", 260, &parts);
    std::fs::write(base.join("manifest.toml"), manifest).expect("manifest");
    let catalog =
        Catalog::load(&base, std::path::Path::new("manifest.toml")).expect("caddie catalog");
    std::fs::remove_dir_all(&base).expect("cleanup");
    catalog
}

/// Issue #19 over the real encrypted transport: the roster carries an owned monthly caddie whose
/// month ran out, the fee is refused without the pang and paid with it, the notice flag is saved
/// silently, a Magic Box recipe runs and refuses, and nothing closes the session.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_caddie_roster_holiday_and_fee(pool: PgPool) {
    let account = create_account(&pool, "RetailCaddie", 0, 0x1000_0000).await;
    let account_id = account.account.id;
    let caddie_id: i64 = sqlx::query_scalar(
        "INSERT INTO inventory_items \
         (account_id, item_type_id, starter_key, quantity, inventory_class, created_at) \
         VALUES ($1, 469762064, 'e2e.caddie', 1, 'caddie', now() - interval '31 days') \
         RETURNING id",
    )
    .bind(account_id.get())
    .fetch_one(&pool)
    .await
    .expect("caddie");
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            caddie_catalog(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    // Caddie requests share the chat budget; this test sends more than ten.
                    chat_messages_per_window: 50,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: None,
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("caddie service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let token = issue_token(&pool, account_id, SystemTime::now(), ServiceKind::Game).await;
    let (mut stream, key) = connect_game_retail(address).await;
    send_typed(
        &mut stream,
        key,
        1,
        &pangya_protocol::RetailGameAuth {
            username: b"RetailCaddie".to_vec(),
            user_id: u32::try_from(account_id.get()).expect("user id"),
            login_key: zeroize::Zeroizing::new(token.into_bytes()),
            client_version: pangya_protocol::US852_SERVER_VERSION.to_vec(),
            session_key: zeroize::Zeroizing::new(Vec::new()),
        },
    )
    .await;
    let mut roster = None;
    for _ in 0..RETAIL_BOOTSTRAP_FRAMES {
        let (opcode, body) = receive_packet(&mut stream, key).await;
        if opcode == 0x0071 {
            roster = Some(body);
        }
    }
    let roster = roster.expect("caddie roster");
    let wire_id = u32::try_from(caddie_id).expect("caddie id");
    let mut expected = vec![1, 0, 1, 0];
    expected.extend_from_slice(&wire_id.to_le_bytes());
    expected.extend_from_slice(&0x1c00_0010_u32.to_le_bytes());
    expected.extend_from_slice(&[0; 4]); // no part
    expected.push(0); // level
    expected.extend_from_slice(&[0; 4]); // experience
    expected.push(2); // monthly
    expected.extend_from_slice(&[0, 0]); // on holiday: no days left
    expected.extend_from_slice(&[0, 0]);
    expected.push(1); // purchased
    expected.extend_from_slice(&[0, 0]); // no notice yet
    assert_eq!(roster, expected);
    send_packet(&mut stream, key, 2, 4, &[1]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x004e);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x01f6);

    // Without the pang the fee is refused; a stranger's id and a short body are too.
    send_packet(&mut stream, key, 3, 0x0039, &wire_id.to_le_bytes()).await;
    assert_eq!(receive_packet(&mut stream, key).await, (0x0093, vec![1]));
    send_packet(&mut stream, key, 4, 0x0039, &999_999_u32.to_le_bytes()).await;
    assert_eq!(receive_packet(&mut stream, key).await, (0x0093, vec![1]));
    send_packet(&mut stream, key, 5, 0x0039, &[1]).await;
    assert_eq!(receive_packet(&mut stream, key).await, (0x0093, vec![1]));

    sqlx::query("UPDATE profiles SET pang = 31000 WHERE account_id = $1")
        .bind(account_id.get())
        .execute(&pool)
        .await
        .expect("fund");
    send_packet(&mut stream, key, 6, 0x0039, &wire_id.to_le_bytes()).await;
    let mut paid = vec![2];
    paid.extend_from_slice(&wire_id.to_le_bytes());
    paid.extend_from_slice(&1000_u64.to_le_bytes());
    assert_eq!(receive_packet(&mut stream, key).await, (0x0093, paid));
    let (pang, days): (i64, f64) = sqlx::query_as(
        "SELECT (SELECT pang FROM profiles WHERE account_id = $1), \
                (SELECT EXTRACT(EPOCH FROM employed_until - now())::float8 / 86400 \
                 FROM caddie_employment WHERE inventory_item_id = $2)",
    )
    .bind(account_id.get())
    .bind(caddie_id)
    .fetch_one(&pool)
    .await
    .expect("employment");
    assert_eq!(pang, 1000);
    assert!(
        (29.9..=30.0).contains(&days),
        "employed thirty days from now: {days}"
    );

    // The notice has no reply; the next request is answered on the same connection.
    let mut notice = wire_id.to_le_bytes().to_vec();
    notice.push(1);
    send_packet(&mut stream, key, 7, 0x006b, &notice).await;
    send_packet(&mut stream, key, 8, 0x0039, &wire_id.to_le_bytes()).await;
    assert_eq!(receive_packet(&mut stream, key).await, (0x0093, vec![1]));
    let notice: bool = sqlx::query_scalar(
        "SELECT holiday_notice FROM caddie_employment WHERE inventory_item_id = $1",
    )
    .bind(caddie_id)
    .fetch_one(&pool)
    .await
    .expect("notice");
    assert!(notice);

    // Cadie's Magic Box: two 0x1a000001 become one 0x1a000002, item deltas then 0x022F; an
    // unknown recipe or a short stack is 0x022F with the reference's error code alone.
    let stack: i64 = sqlx::query_scalar(
        "INSERT INTO inventory_items \
         (account_id, item_type_id, starter_key, quantity, inventory_class) \
         VALUES ($1, 436207617, 'e2e.magic.stack', 3, 'consumable') RETURNING id",
    )
    .bind(account_id.get())
    .fetch_one(&pool)
    .await
    .expect("stack");
    let stack_id = u32::try_from(stack).expect("stack id");
    let magic = |recipe: u16| {
        let mut body = recipe.to_le_bytes().to_vec();
        body.extend_from_slice(&1_u32.to_le_bytes());
        body.push(1);
        body.extend_from_slice(&0x1a00_0001_u32.to_le_bytes());
        body.extend_from_slice(&stack_id.to_le_bytes());
        body
    };
    // No such recipe: SuperSS's 23108 (`channel.cpp:7004-7006`).
    send_packet(&mut stream, key, 9, 0x0158, &magic(9)).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x022f, 23_108_u32.to_le_bytes().to_vec())
    );
    send_packet(&mut stream, key, 10, 0x0158, &magic(0)).await;
    let (opcode, update) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0216);
    assert_eq!(le_u32_at(&update, 4), 2, "the ingredient and the grant");
    assert_eq!(
        (
            le_u32_at(&update, 9),
            le_u32_at(&update, 21),
            le_u32_at(&update, 25)
        ),
        (0x1a00_0001, 3, 1)
    );
    assert_eq!(
        (
            le_u32_at(&update, 59),
            le_u32_at(&update, 71),
            le_u32_at(&update, 75)
        ),
        (0x1a00_0002, 0, 1)
    );
    let (opcode, result) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x022f);
    assert_eq!(
        (
            le_u32_at(&result, 0),
            le_u32_at(&result, 4),
            le_u32_at(&result, 8)
        ),
        (0, 0, 1)
    );
    assert_eq!(
        (
            le_u32_at(&result, 12),
            le_u32_at(&result, 20),
            le_u32_at(&result, 24)
        ),
        (0x1a00_0002, 1, 1)
    );
    // The exchange counts toward the Magic Box achievement, which clears: its counter, the
    // cleared objective, then the achievement now concluded (status 4).
    let (opcode, counters) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0216);
    assert_eq!(
        (
            le_u32_at(&counters, 4),
            le_u32_at(&counters, 9),
            le_u32_at(&counters, 25)
        ),
        (1, 0x6c40_0082, 1)
    );
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (
            0x022e,
            [1_u32, 0x4c00_0001, 0x7480_0001]
                .iter()
                .flat_map(|value| value.to_le_bytes())
                .collect::<Vec<_>>()
        )
    );
    let (opcode, update) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0220);
    assert_eq!(
        (le_u32_at(&update, 4), le_u32_at(&update, 9)),
        (1, 0x4c00_0001)
    );
    assert_eq!(le_u32_at(&update, 17), 4, "concluded");
    // One left: the next exchange is short and changes nothing (SuperSS's 23114,
    // `channel.cpp:7038-7040`).
    send_packet(&mut stream, key, 11, 0x0158, &magic(0)).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x022f, 23_114_u32.to_le_bytes().to_vec())
    );
    let left: i64 = sqlx::query_scalar("SELECT quantity FROM inventory_items WHERE id = $1")
        .bind(stack)
        .fetch_one(&pool)
        .await
        .expect("left");
    assert_eq!(left, 1);

    sqlx::query("UPDATE inventory_items SET quantity = 10 WHERE id = $1")
        .bind(stack)
        .execute(&pool)
        .await
        .expect("restock");
    // Below the recipe's level: 23111 (`channel.cpp:7022-7024`).
    send_packet(&mut stream, key, 12, 0x0158, &magic(1)).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x022f, 23_111_u32.to_le_bytes().to_vec())
    );
    let by_opcode = |frames: &[(u16, Vec<u8>)], wanted: u16| {
        frames
            .iter()
            .find(|(opcode, _)| *opcode == wanted)
            .map(|(_, body)| body.clone())
            .expect("frame")
    };
    // A random box's timed part: ten days, shown as `flag_time` 2 with its end and its hours.
    send_packet(&mut stream, key, 13, 0x0158, &magic(2)).await;
    let frames = drain_frames(&mut stream, key, Duration::from_millis(900)).await;
    let update = by_opcode(&frames, 0x0216);
    assert_eq!(le_u32_at(&update, 59), 0x0801_0032);
    assert_eq!(le_u32_at(&update, 67), 2, "flag_time 2");
    assert_eq!(le_u32_at(&update, 79), 240, "240 hours");
    let ends = le_u32_at(&update, 75);
    let result = by_opcode(&frames, 0x022f);
    assert_eq!(
        (
            le_u32_at(&result, 12),
            le_u32_at(&result, 20),
            le_u32_at(&result, 24),
            le_u32_at(&result, 28)
        ),
        (0x0801_0032, 1, ends, 2)
    );
    let (flag, days): (Option<i16>, f64) = sqlx::query_as(
        "SELECT time_flag, EXTRACT(EPOCH FROM expires_at - now())::float8 / 86400 \
         FROM inventory_items WHERE account_id = $1 AND item_type_id = 134283314",
    )
    .bind(account_id.get())
    .fetch_one(&pool)
    .await
    .expect("timed part");
    assert_eq!(flag, Some(0x20));
    assert!((9.9..=10.0).contains(&days), "ten days: {days}");
    // A set is granted as its parts, shown as the set with its first part's id.
    send_packet(&mut stream, key, 14, 0x0158, &magic(3)).await;
    let frames = drain_frames(&mut stream, key, Duration::from_millis(900)).await;
    let update = by_opcode(&frames, 0x0216);
    assert_eq!(le_u32_at(&update, 4), 3, "the ingredient and two parts");
    assert_eq!(
        (le_u32_at(&update, 59), le_u32_at(&update, 109)),
        (0x0800_0001, 0x0800_0002)
    );
    let first_part = le_u32_at(&update, 63);
    let result = by_opcode(&frames, 0x022f);
    assert_eq!(
        (
            le_u32_at(&result, 12),
            le_u32_at(&result, 16),
            le_u32_at(&result, 20),
            le_u32_at(&result, 24)
        ),
        (0x2400_0001, first_part, 1, 1)
    );
    // Owned now: the set again is 23115 (`channel.cpp:7030-7032`), with nothing taken.
    send_packet(&mut stream, key, 15, 0x0158, &magic(3)).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x022f, 23_115_u32.to_le_bytes().to_vec())
    );
    let left: i64 = sqlx::query_scalar("SELECT quantity FROM inventory_items WHERE id = $1")
        .bind(stack)
        .fetch_one(&pool)
        .await
        .expect("left");
    assert_eq!(left, 8);

    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

const CARD_PACK_ONE: u32 = 0x7cc0_0000;
const CARD_GOLD_TICKET: u32 = 0x7cc0_0001;
/// The volume-1 cards, by rarity; the volume-2 card can only come from a ticket.
const CARDS_BOOK_ONE: [u32; 4] = [0x7c00_0000, 0x7c00_0001, 0x7c00_0002, 0x7c00_0003];
const CARD_BOOK_TWO: u32 = 0x7c40_0000;

/// Which `Card.iff` generation a card catalog is laid out as (issue #162).
#[derive(Clone, Copy, Debug)]
enum CardTable {
    /// The U.S. base table: 336-byte records, rarity at 0x98, volume at 330.
    Us,
    /// The PAK table the server deploys: 360-byte records, every field 16 bytes later.
    Pak,
}

impl CardTable {
    const fn width(self) -> usize {
        match self {
            Self::Us => pangya_data::CLIENT_CARD_RECORD_BYTES,
            Self::Pak => pangya_data::CLIENT_PAK_CARD_RECORD_BYTES,
        }
    }

    /// `(rarity, volume, effect, minutes)` offsets.
    const fn offsets(self) -> (usize, usize, usize, usize) {
        match self {
            Self::Us => (
                pangya_data::CLIENT_CARD_RARITY_OFFSET,
                pangya_data::CLIENT_CARD_VOLUME_OFFSET,
                pangya_data::CLIENT_CARD_EFFECT_OFFSET,
                pangya_data::CLIENT_CARD_MINUTES_OFFSET,
            ),
            Self::Pak => (
                pangya_data::CLIENT_PAK_CARD_RARITY_OFFSET,
                pangya_data::CLIENT_PAK_CARD_VOLUME_OFFSET,
                pangya_data::CLIENT_PAK_CARD_EFFECT_OFFSET,
                pangya_data::CLIENT_PAK_CARD_MINUTES_OFFSET,
            ),
        }
    }
}

/// A client-schema catalog with Pangya Card Pack #1, the Gold Card Ticket, four book-one cards
/// (one of each rarity) and one book-two caddie card, laid out as `table`.
fn card_catalog(tag: &str, table: CardTable) -> Catalog {
    card_catalog_with(tag, table, &[])
}

/// [`card_catalog`] plus special cards given as `(type id, effect, amount, minutes)`.
fn card_catalog_with(tag: &str, table: CardTable, specials: &[(u32, u16, u16, u16)]) -> Catalog {
    card_catalog_with_parts(tag, table, specials, &[])
}

/// [`card_catalog_with`] plus 544-byte PAK `Part.iff` rows given as `(type id, [character,
/// caddie, npc] card slots)`.
fn card_catalog_with_parts(
    tag: &str,
    table: CardTable,
    specials: &[(u32, u16, u16, u16)],
    parts: &[(u32, [u16; 3])],
) -> Catalog {
    let (rarity_at, volume_at, effect_at, minutes_at) = table.offsets();
    let base = std::env::temp_dir().join(format!(
        "pangya-e2e-cards-{tag}-{table:?}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("temp");
    let record = |type_id: u32, size: usize| {
        let mut record = vec![0_u8; size];
        record[0..4].copy_from_slice(&1_u32.to_le_bytes());
        record[4..8].copy_from_slice(&type_id.to_le_bytes());
        record
    };
    let card = |type_id: u32, rarity: u8, volume: u16| {
        let mut row = record(type_id, table.width());
        row[rarity_at] = rarity;
        row[volume_at..volume_at + 2].copy_from_slice(&volume.to_le_bytes());
        row
    };
    let mut manifest = String::from("manifest_version = 3\n\n");
    manifest += &stat_client_table(
        &base,
        "character.bin",
        "character",
        16,
        &[record(0x0400_0000, 16)],
    );
    manifest += &stat_client_table(
        &base,
        "club_set.bin",
        "club_set",
        16,
        &[record(0x1000_0000, 16)],
    );
    manifest += &stat_client_table(&base, "ball.bin", "ball", 16, &[record(0x1400_0000, 16)]);
    let mut consumable = record(0x1800_0000, 208);
    consumable[pangya_data::CLIENT_PRICE_OFFSET..pangya_data::CLIENT_PRICE_OFFSET + 4]
        .copy_from_slice(&100_u32.to_le_bytes());
    consumable[pangya_data::CLIENT_SHOP_FLAG_OFFSET] = pangya_data::CLIENT_SHOP_LISTED_BIT;
    let patcher = record(0x1a00_018f, 208);
    let remover = record(0x1a00_00c2, 208);
    manifest += &stat_client_table(
        &base,
        "item.bin",
        "consumable",
        208,
        &[consumable, patcher, remover],
    );
    let mut cards = vec![
        card(CARD_PACK_ONE, 0, 0),
        card(CARD_GOLD_TICKET, 0, 0),
        card(CARD_BOOK_TWO, 0, 2),
    ];
    for (rarity, type_id) in CARDS_BOOK_ONE.into_iter().enumerate() {
        cards.push(card(type_id, u8::try_from(rarity).expect("rarity"), 1));
    }
    for &(type_id, effect, amount, minutes) in specials {
        let mut row = card(type_id, 0, 0);
        row[effect_at..effect_at + 2].copy_from_slice(&effect.to_le_bytes());
        row[effect_at + 2..effect_at + 4].copy_from_slice(&amount.to_le_bytes());
        row[minutes_at..minutes_at + 2].copy_from_slice(&minutes.to_le_bytes());
        cards.push(row);
    }
    manifest += &stat_client_table(&base, "card.bin", "card", table.width(), &cards);
    if !parts.is_empty() {
        let width = pangya_data::CLIENT_PAK_PART_RECORD_BYTES;
        let at = pangya_data::CLIENT_PAK_PART_STAT_SLOTS_OFFSET
            + pangya_data::CLIENT_PART_CARD_SLOTS_AFTER_STAT_SLOTS;
        let rows: Vec<Vec<u8>> = parts
            .iter()
            .map(|&(type_id, slots)| {
                let mut row = record(type_id, width);
                for (index, count) in slots.into_iter().enumerate() {
                    row[at + 2 * index..at + 2 * index + 2].copy_from_slice(&count.to_le_bytes());
                }
                row
            })
            .collect();
        manifest += &stat_client_table(&base, "part.bin", "character_part", width, &rows);
    }
    std::fs::write(base.join("manifest.toml"), manifest).expect("manifest");
    let catalog =
        Catalog::load(&base, std::path::Path::new("manifest.toml")).expect("card catalog");
    std::fs::remove_dir_all(&base).expect("cleanup");
    catalog
}

/// Issue #5: the Card Holic inventory arrives at login, and opening a pack consumes it, draws
/// three distinct cards from its book, persists them and answers `0x0154`; a replayed frame
/// returns the same draw, a ticket yields one card, and a pack the player does not hold fails
/// with SuperSS's single code.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_card_packs_open_once_and_list_in_card_holic(pool: PgPool) {
    game_retail_card_packs_open_once_and_list_in_card_holic_on(pool, CardTable::Us).await;
}

/// The same against the PAK `Card.iff` the server deploys (issue #162).
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_card_packs_open_once_and_list_in_card_holic_pak(pool: PgPool) {
    game_retail_card_packs_open_once_and_list_in_card_holic_on(pool, CardTable::Pak).await;
}

async fn game_retail_card_packs_open_once_and_list_in_card_holic_on(
    pool: PgPool,
    table: CardTable,
) {
    let owner = create_account(&pool, "CardOwner", 0, 0x1000_0000).await;
    let mut pack_ids = Vec::new();
    for (key, type_id) in [
        ("e2e.card.pack", CARD_PACK_ONE),
        ("e2e.card.ticket", CARD_GOLD_TICKET),
    ] {
        let id: i64 = sqlx::query_scalar(
            "INSERT INTO inventory_items (account_id, item_type_id, starter_key, quantity, inventory_class) \
             VALUES ($1, $2, $3, 1, 'card') RETURNING id",
        )
        .bind(owner.account.id.get())
        .bind(i64::from(type_id))
        .bind(key)
        .fetch_one(&pool)
        .await
        .expect("card row");
        pack_ids.push(u32::try_from(id).expect("id"));
    }
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            card_catalog("packs", table),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("card service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let token = issue_token(
        &pool,
        owner.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut stream, key) = connect_game_retail(address).await;
    send_typed(
        &mut stream,
        key,
        1,
        &pangya_protocol::RetailGameAuth {
            username: b"CardOwner".to_vec(),
            user_id: u32::try_from(owner.account.id.get()).expect("user id"),
            login_key: zeroize::Zeroizing::new(token.into_bytes()),
            client_version: pangya_protocol::US852_SERVER_VERSION.to_vec(),
            session_key: zeroize::Zeroizing::new(Vec::new()),
        },
    )
    .await;
    let mut card_holic = None;
    let mut warehouse = Vec::new();
    for _ in 0..RETAIL_BOOTSTRAP_FRAMES {
        let (opcode, body) = receive_packet(&mut stream, key).await;
        match opcode {
            0x0138 => card_holic = Some(body),
            0x0073 => warehouse = body,
            _ => {}
        }
    }
    send_packet(&mut stream, key, 2, 4, &[1]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x004e);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x01f6);
    let card_holic = card_holic.expect("0x0138 at login");
    assert_eq!(
        u16::from_le_bytes([card_holic[4], card_holic[5]]),
        2,
        "both packs listed"
    );
    for (index, (id, type_id)) in pack_ids
        .iter()
        .zip([CARD_PACK_ONE, CARD_GOLD_TICKET])
        .enumerate()
    {
        let entry = &card_holic[6 + index * 58..6 + (index + 1) * 58];
        assert_eq!(&entry[0..4], &id.to_le_bytes());
        assert_eq!(&entry[4..8], &type_id.to_le_bytes());
        assert_eq!(&entry[20..24], &1_u32.to_le_bytes());
    }
    assert!(
        !warehouse
            .windows(4)
            .any(|bytes| bytes == CARD_PACK_ONE.to_le_bytes()),
        "cards are not listed in the warehouse"
    );

    let open = |type_id: u32, id: u32| {
        let mut body = type_id.to_le_bytes().to_vec();
        body.extend_from_slice(&id.to_le_bytes());
        body
    };
    send_packet(
        &mut stream,
        key,
        3,
        0x00ca,
        &open(CARD_PACK_ONE, pack_ids[0]),
    )
    .await;
    let (opcode, opened) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0154);
    assert_eq!(opened.len(), 4 + 59 + 3 * 62, "pack record and three cards");
    assert_eq!(&opened[0..4], &[0; 4]);
    assert_eq!(&opened[4..8], &pack_ids[0].to_le_bytes());
    assert_eq!(opened[4 + 58], 3);
    let drawn: Vec<u32> = (0..3)
        .map(|index| {
            let at = 63 + index * 62 + 4;
            u32::from_le_bytes(opened[at..at + 4].try_into().expect("card id"))
        })
        .collect();
    assert!(
        drawn.iter().all(|card| CARDS_BOOK_ONE.contains(card)),
        "book one only: {drawn:08x?}"
    );
    let mut distinct = drawn.clone();
    distinct.sort_unstable();
    distinct.dedup();
    assert_eq!(distinct.len(), 3, "a pack never repeats a card");

    // The client resends the same frame: the same draw, nothing opened twice.
    send_packet(
        &mut stream,
        key,
        3,
        0x00ca,
        &open(CARD_PACK_ONE, pack_ids[0]),
    )
    .await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0154, opened.clone())
    );
    let owned: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT item_type_id, quantity FROM inventory_items \
         WHERE account_id = $1 AND inventory_class = 'card' ORDER BY id",
    )
    .bind(owner.account.id.get())
    .fetch_all(&pool)
    .await
    .expect("cards");
    assert_eq!(
        owned.len(),
        4,
        "ticket plus three drawn cards; the pack is used up"
    );
    assert_eq!(owned[0], (i64::from(CARD_GOLD_TICKET), 1));

    // A pack that is gone, or a row that is not the named pack, fails with code 1.
    send_packet(
        &mut stream,
        key,
        4,
        0x00ca,
        &open(CARD_PACK_ONE, pack_ids[0]),
    )
    .await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0154, 1_u32.to_le_bytes().to_vec())
    );
    send_packet(
        &mut stream,
        key,
        5,
        0x00ca,
        &open(CARD_PACK_ONE, pack_ids[1]),
    )
    .await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0154, 1_u32.to_le_bytes().to_vec())
    );

    // A ticket draws one card from every book.
    send_packet(
        &mut stream,
        key,
        6,
        0x00ca,
        &open(CARD_GOLD_TICKET, pack_ids[1]),
    )
    .await;
    let (opcode, ticket) = receive_packet(&mut stream, key).await;
    assert_eq!((opcode, ticket.len()), (0x0154, 4 + 59 + 62));
    let card = u32::from_le_bytes(ticket[67..71].try_into().expect("card id"));
    assert!(CARDS_BOOK_ONE.contains(&card) || card == CARD_BOOK_TWO);

    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// Logs a retail client in and returns its bootstrap `0x0070` roster and `0x0137` bodies.
async fn connect_retail_cards(
    pool: &PgPool,
    address: std::net::SocketAddr,
    account_id: AccountId,
    username: &str,
) -> (TcpStream, u8, Vec<u8>, Vec<u8>) {
    let token = issue_token(pool, account_id, SystemTime::now(), ServiceKind::Game).await;
    let (mut stream, key) = connect_game_retail(address).await;
    send_typed(
        &mut stream,
        key,
        1,
        &pangya_protocol::RetailGameAuth {
            username: username.as_bytes().to_vec(),
            user_id: u32::try_from(account_id.get()).expect("user id"),
            login_key: zeroize::Zeroizing::new(token.into_bytes()),
            client_version: pangya_protocol::US852_SERVER_VERSION.to_vec(),
            session_key: zeroize::Zeroizing::new(Vec::new()),
        },
    )
    .await;
    let (mut roster, mut equipped) = (Vec::new(), Vec::new());
    for _ in 0..RETAIL_BOOTSTRAP_FRAMES {
        let (opcode, body) = receive_packet(&mut stream, key).await;
        match opcode {
            0x0070 => roster = body,
            0x0137 => equipped = body,
            _ => {}
        }
    }
    send_packet(&mut stream, key, 2, 4, &[1]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x004e);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x01f6);
    (stream, key, roster, equipped)
}

/// The third caddie card slot (7) opens only while a worn part's `Part.iff` caddie count is
/// non-zero (SuperSS `isEquipedPartSlotThirdCaddieCardSlot`); an authored count opens it too.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_third_caddie_card_slot_needs_a_worn_part_that_opens_it(pool: PgPool) {
    const HEADSET: u32 = 0x0802_2806;
    let owner = create_account(&pool, "CardSlotSeven", 0, 0x1000_0000).await;
    let account = owner.account.id;
    let character_id = owner.character.id.get();
    let character_type = owner.character.item_type_id.get();
    let insert = |type_id: u32, key: &'static str, class: &'static str| {
        let pool = pool.clone();
        async move {
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO inventory_items (account_id, item_type_id, starter_key, quantity, inventory_class) \
                 VALUES ($1, $2, $3, 1, $4) RETURNING id",
            )
            .bind(account.get())
            .bind(i64::from(type_id))
            .bind(key)
            .bind(class)
            .fetch_one(&pool)
            .await
            .expect("row");
            id
        }
    };
    let card = insert(CARD_BOOK_TWO, "e2e.slot7.card", "card").await;
    let headset = insert(HEADSET, "e2e.slot7.headset", "character_part").await;
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            card_catalog_with_parts("slot7", CardTable::Pak, &[], &[(HEADSET, [0, 1, 0])]),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("card slot service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut stream, key, _, _) =
        connect_retail_cards(&pool, address, account, "CardSlotSeven").await;
    let equip: Vec<u8> = [
        character_type,
        u32::try_from(character_id).expect("character id"),
        CARD_BOOK_TWO,
        u32::try_from(card).expect("card id"),
        7,
    ]
    .iter()
    .flat_map(|value| value.to_le_bytes())
    .collect();

    // Unclothed: no part opens slot 7, so the equip is refused and the card stays put.
    send_packet(&mut stream, key, 3, 0x018a, &equip).await;
    let (opcode, refused) = receive_packet(&mut stream, key).await;
    assert_eq!(
        (opcode, &refused[0..4]),
        (0x0271, &0x0520_0750_u32.to_le_bytes()[..])
    );

    // Wearing the headset, whose `Part.iff` caddie count is one, opens it.
    sqlx::query(
        "INSERT INTO character_part_slots (account_id, character_id, slot_index, inventory_item_id, item_type_id) \
         VALUES ($1, $2, 0, $3, $4)",
    )
    .bind(account.get())
    .bind(character_id)
    .bind(headset)
    .bind(i64::from(HEADSET))
    .execute(&pool)
    .await
    .expect("worn headset");
    send_packet(&mut stream, key, 4, 0x018a, &equip).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0216);
    let (opcode, body) = receive_packet(&mut stream, key).await;
    assert_eq!(
        (opcode, &body[0..4], &body[4..8]),
        (0x0271, &[0_u8; 4][..], &CARD_BOOK_TWO.to_le_bytes()[..])
    );
    let slotted: i64 = sqlx::query_scalar(
        "SELECT card_type_id FROM character_card_slots WHERE character_id = $1 AND slot = 7",
    )
    .bind(character_id)
    .fetch_one(&pool)
    .await
    .expect("slot 7");
    assert_eq!(slotted, i64::from(CARD_BOOK_TWO));

    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// Issue #5: a card goes into a character slot from the card inventory and comes back out with a
/// remover; slots 4 and 8 take the Club Patcher; each change answers SuperSS's `0x0216` slot
/// update and its own result, replays exactly, and shows in the next login's `0x0137` and
/// character block.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_card_slots_equip_patch_remove_and_persist(pool: PgPool) {
    game_retail_card_slots_equip_patch_remove_and_persist_on(pool, CardTable::Us).await;
}

/// The same against the PAK `Card.iff` the server deploys (issue #162).
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_card_slots_equip_patch_remove_and_persist_pak(pool: PgPool) {
    game_retail_card_slots_equip_patch_remove_and_persist_on(pool, CardTable::Pak).await;
}

async fn game_retail_card_slots_equip_patch_remove_and_persist_on(pool: PgPool, table: CardTable) {
    let owner = create_account(&pool, "CardSlots", 0, 0x1000_0000).await;
    let account = owner.account.id;
    let (character_id, character_type): (i64, i64) = sqlx::query_as(
        "SELECT id, item_type_id FROM characters WHERE account_id = $1 ORDER BY id LIMIT 1",
    )
    .bind(account.get())
    .fetch_one(&pool)
    .await
    .expect("character");
    let insert = |type_id: u32, key: &'static str, quantity: i64, class: &'static str| {
        let pool = pool.clone();
        async move {
            let id: i64 = sqlx::query_scalar(
                "INSERT INTO inventory_items (account_id, item_type_id, starter_key, quantity, inventory_class) \
                 VALUES ($1, $2, $3, $4, $5) RETURNING id",
            )
            .bind(account.get())
            .bind(i64::from(type_id))
            .bind(key)
            .bind(quantity)
            .bind(class)
            .fetch_one(&pool)
            .await
            .expect("row");
            u32::try_from(id).expect("id")
        }
    };
    let first_card = insert(CARDS_BOOK_ONE[1], "e2e.slot.card1", 1, "card").await;
    let second_card = insert(CARDS_BOOK_ONE[2], "e2e.slot.card2", 1, "card").await;
    insert(0x1a00_018f, "e2e.slot.patcher", 1, "consumable").await;
    let remover = insert(0x1a00_00c2, "e2e.slot.remover", 2, "consumable").await;
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            card_catalog("slots", table),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("card slot service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut stream, key, _, equipped) =
        connect_retail_cards(&pool, address, account, "CardSlots").await;
    assert_eq!(equipped, vec![0, 0], "nothing equipped yet");

    let character = u32::try_from(character_id).expect("character id");
    let character_type = u32::try_from(character_type).expect("character type");
    let request = |item_type: u32, item: u32, slot: u32| {
        [character_type, character, item_type, item, slot]
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect::<Vec<u8>>()
    };
    let ok = |card: u32| {
        let mut body = 0_u32.to_le_bytes().to_vec();
        body.extend_from_slice(&card.to_le_bytes());
        body
    };

    // Equip into slot 1: the slot update, then 0x0271 success.
    let equip = request(CARDS_BOOK_ONE[1], first_card, 1);
    send_packet(&mut stream, key, 3, 0x018a, &equip).await;
    let (opcode, update) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0216);
    assert_eq!(
        u32::from_le_bytes(update[4..8].try_into().expect("count")),
        2
    );
    assert_eq!(update.len(), 8 + 2 * 50);
    let slot_item = &update[58..108];
    assert_eq!(slot_item[0], 0xcb);
    assert_eq!(&slot_item[1..5], &character_type.to_le_bytes());
    assert_eq!(&slot_item[45..49], &CARDS_BOOK_ONE[1].to_le_bytes());
    assert_eq!(slot_item[49], 1, "the slot");
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0271, ok(CARDS_BOOK_ONE[1]))
    );
    // The same frame again replays; nothing moves twice.
    send_packet(&mut stream, key, 3, 0x018a, &equip).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0216);
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0271, ok(CARDS_BOOK_ONE[1]))
    );

    // Slot 4 needs the Club Patcher, so 0x018A is refused there; 0x018B uses one up.
    let patch = request(CARDS_BOOK_ONE[2], second_card, 4);
    send_packet(&mut stream, key, 4, 0x018a, &patch).await;
    let (opcode, refused) = receive_packet(&mut stream, key).await;
    assert_eq!(
        (opcode, &refused[0..4]),
        (0x0271, &0x0520_0750_u32.to_le_bytes()[..])
    );
    send_packet(&mut stream, key, 5, 0x018b, &patch).await;
    let (opcode, update) = receive_packet(&mut stream, key).await;
    assert_eq!(
        (
            opcode,
            u32::from_le_bytes(update[4..8].try_into().expect("count"))
        ),
        (0x0216, 3)
    );
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0272, ok(CARDS_BOOK_ONE[2]))
    );

    // Remove slot 1 with a remover: the card comes back as a new row.
    send_packet(
        &mut stream,
        key,
        6,
        0x018c,
        &request(0x1a00_00c2, remover, 1),
    )
    .await;
    let (opcode, update) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0216);
    assert_eq!(
        update[8 + 100 + 45..8 + 100 + 49],
        [0; 4],
        "the slot is emptied"
    );
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0273, ok(CARDS_BOOK_ONE[1]))
    );
    // Removing from the now-empty slot is refused.
    send_packet(
        &mut stream,
        key,
        7,
        0x018c,
        &request(0x1a00_00c2, remover, 1),
    )
    .await;
    let (opcode, refused) = receive_packet(&mut stream, key).await;
    assert_eq!(
        (opcode, &refused[0..4]),
        (0x0273, &0x0520_0850_u32.to_le_bytes()[..])
    );

    let slots: Vec<(i16, i64)> = sqlx::query_as(
        "SELECT slot, card_type_id FROM character_card_slots WHERE character_id = $1 ORDER BY slot",
    )
    .bind(character_id)
    .fetch_all(&pool)
    .await
    .expect("slots");
    assert_eq!(slots, vec![(4, i64::from(CARDS_BOOK_ONE[2]))]);
    let owned: Vec<(i64, i64)> = sqlx::query_as(
        "SELECT item_type_id, quantity FROM inventory_items WHERE account_id = $1 \
         AND item_type_id IN ($2, $3, $4, $5) ORDER BY item_type_id",
    )
    .bind(account.get())
    .bind(i64::from(CARDS_BOOK_ONE[1]))
    .bind(i64::from(CARDS_BOOK_ONE[2]))
    .bind(0x1a00_018f_i64)
    .bind(0x1a00_00c2_i64)
    .fetch_all(&pool)
    .await
    .expect("rows");
    assert_eq!(
        owned,
        vec![(0x1a00_00c2, 1), (i64::from(CARDS_BOOK_ONE[1]), 1)],
        "patcher used up, one remover left, the removed card back, the slotted card gone"
    );
    drop(stream);

    // The next login shows the slot in 0x0137 and in the character block.
    let (stream, _, roster, equipped) =
        connect_retail_cards(&pool, address, account, "CardSlots").await;
    assert_eq!(u16::from_le_bytes([equipped[0], equipped[1]]), 1);
    let entry = &equipped[2..67];
    assert_eq!(&entry[4..8], &CARDS_BOOK_ONE[2].to_le_bytes());
    assert_eq!(&entry[8..12], &character_type.to_le_bytes());
    assert_eq!(&entry[12..16], &character.to_le_bytes());
    assert_eq!(&entry[24..28], &4_u32.to_le_bytes());
    assert_eq!(entry[64], 1);
    let cards_at = 4 + 465;
    assert_eq!(
        &roster[cards_at + 12..cards_at + 16],
        &CARDS_BOOK_ONE[2].to_le_bytes()
    );
    assert_eq!(&roster[cards_at..cards_at + 4], &[0; 4]);
    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// Issue #5/#90: a card slotted while seated in a room reaches the other members without a
/// rejoin. Each gets `0x004B` type 4 with the whole character block, card slots included, as
/// SuperSS sends for an in-room character change (`GAME/channel.cpp:5052-5061`).
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_card_slot_in_a_room_is_announced_to_members(pool: PgPool) {
    game_retail_card_slot_in_a_room_is_announced_to_members_on(pool, CardTable::Us).await;
}

/// The same against the PAK `Card.iff` the server deploys (issue #162).
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_card_slot_in_a_room_is_announced_to_members_pak(pool: PgPool) {
    game_retail_card_slot_in_a_room_is_announced_to_members_on(pool, CardTable::Pak).await;
}

async fn game_retail_card_slot_in_a_room_is_announced_to_members_on(
    pool: PgPool,
    table: CardTable,
) {
    let owner = create_account(&pool, "CardRoomHost", 0, 0x1000_0000).await;
    let guest = create_account(&pool, "CardRoomGuest", 0, 0x1000_0000).await;
    let account = owner.account.id;
    let (character_id, character_type): (i64, i64) = sqlx::query_as(
        "SELECT id, item_type_id FROM characters WHERE account_id = $1 ORDER BY id LIMIT 1",
    )
    .bind(account.get())
    .fetch_one(&pool)
    .await
    .expect("character");
    let card: i64 = sqlx::query_scalar(
        "INSERT INTO inventory_items (account_id, item_type_id, starter_key, quantity, inventory_class) \
         VALUES ($1, $2, 'e2e.room.card', 1, 'card') RETURNING id",
    )
    .bind(account.get())
    .bind(i64::from(CARDS_BOOK_ONE[1]))
    .fetch_one(&pool)
    .await
    .expect("card row");
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            card_catalog("room", table),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("card room service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut host, host_key, _, _) =
        connect_retail_cards(&pool, address, account, "CardRoomHost").await;
    let (mut visitor, visitor_key, _, _) =
        connect_retail_cards(&pool, address, guest.account.id, "CardRoomGuest").await;

    let mut create = PacketWriter::default();
    create.u8(0);
    create.u32_le(30_000);
    create.u32_le(600_000);
    create.u8(4);
    create.u8(0);
    create.u8(3);
    create.u8(1);
    create.bytes(&[0; 5]);
    create.pstring(b"Card Room", 64).expect("name");
    create.pstring(b"", 64).expect("password");
    send_packet(&mut host, host_key, 3, 0x0008, &create.into_inner()).await;
    let (_, room_record) = receive_packet(&mut host, host_key).await;
    let _ = receive_packet(&mut host, host_key).await;
    let room_id = u16::from_le_bytes([
        room_record[2 + 64 + 5 + 17 + 3],
        room_record[2 + 64 + 5 + 17 + 4],
    ]);
    let mut join = PacketWriter::default();
    join.u16_le(room_id);
    join.pstring(b"", 64).expect("password");
    send_packet(&mut visitor, visitor_key, 3, 0x0009, &join.into_inner()).await;
    assert_eq!(receive_packet(&mut visitor, visitor_key).await.0, 0x0049);
    let _ = drain_frames(&mut visitor, visitor_key, Duration::from_millis(100)).await;
    let _ = drain_frames(&mut host, host_key, Duration::from_millis(100)).await;

    let character = u32::try_from(character_id).expect("character id");
    let equip = [
        u32::try_from(character_type).expect("character type"),
        character,
        CARDS_BOOK_ONE[1],
        u32::try_from(card).expect("card id"),
        1,
    ]
    .iter()
    .flat_map(|value| value.to_le_bytes())
    .collect::<Vec<u8>>();
    send_packet(&mut host, host_key, 4, 0x018a, &equip).await;

    let cards_at = 9 + 465;
    for (stream, key) in [(&mut host, host_key), (&mut visitor, visitor_key)] {
        let frames = receive_frames_with(stream, key, &[0x004b]).await;
        let announces: Vec<&Vec<u8>> = frames
            .iter()
            .filter(|(opcode, _)| *opcode == 0x004b)
            .map(|(_, body)| body)
            .collect();
        assert_eq!(announces.len(), 1, "one announce per member: {frames:?}");
        let body = announces[0];
        assert_eq!(&body[..5], &[0, 0, 0, 0, 4]);
        assert_eq!(&body[13..17], &character.to_le_bytes());
        assert_eq!(
            &body[cards_at..cards_at + 4],
            &CARDS_BOOK_ONE[1].to_le_bytes(),
            "slot 1 carries the new card"
        );
    }
    drop(visitor);
    drop(host);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// Issues #5/#90: special cards (`0x00BD`) pay experience or Pang at once, or start a timed
/// effect that a second use of the same card extends; each answers SuperSS's `0x0160`, a replayed
/// frame uses nothing twice, a card not owned or not special is refused, and the running effect
/// is listed in the next login's `0x0137`.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_special_cards_pay_out_or_run_for_their_minutes(pool: PgPool) {
    game_retail_special_cards_pay_out_or_run_for_their_minutes_on(pool, CardTable::Us).await;
}

/// The same against the PAK `Card.iff` the server deploys (issue #162).
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_special_cards_pay_out_or_run_for_their_minutes_pak(pool: PgPool) {
    game_retail_special_cards_pay_out_or_run_for_their_minutes_on(pool, CardTable::Pak).await;
}

async fn game_retail_special_cards_pay_out_or_run_for_their_minutes_on(
    pool: PgPool,
    table: CardTable,
) {
    const EXPERIENCE_CARD: u32 = 0x7c80_0000;
    const PANG_CARD: u32 = 0x7c80_0009;
    const PANG_RATE_CARD: u32 = 0x7c80_0003;
    let owner = create_account(&pool, "SpecialCards", 0, 0x1000_0000).await;
    let account = owner.account.id;
    sqlx::query("UPDATE profiles SET pang = 100, experience = 7 WHERE account_id = $1")
        .bind(account.get())
        .execute(&pool)
        .await
        .expect("balances");
    for (type_id, key) in [
        (EXPERIENCE_CARD, "e2e.special.exp"),
        (PANG_CARD, "e2e.special.pang"),
        (PANG_RATE_CARD, "e2e.special.rate1"),
        (PANG_RATE_CARD, "e2e.special.rate2"),
    ] {
        sqlx::query(
            "INSERT INTO inventory_items (account_id, item_type_id, starter_key, quantity, inventory_class) \
             VALUES ($1, $2, $3, 1, 'card')",
        )
        .bind(account.get())
        .bind(i64::from(type_id))
        .bind(key)
        .execute(&pool)
        .await
        .expect("card row");
    }
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            card_catalog_with(
                "special",
                table,
                &[
                    (EXPERIENCE_CARD, 1, 25, 0),
                    (PANG_CARD, 4, 2000, 0),
                    (PANG_RATE_CARD, 2, 10, 120),
                ],
            ),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("special card service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut stream, key, _, equipped) =
        connect_retail_cards(&pool, address, account, "SpecialCards").await;
    assert_eq!(equipped, vec![0, 0], "nothing running yet");

    // Experience card: 0x0160 success with zero dates. 7 + 25 passes Rookie F's 30, so 0x010F
    // announces level 1, then 0x01D9 carries level 1 and the 2 experience within it.
    send_packet(&mut stream, key, 3, 0x00bd, &EXPERIENCE_CARD.to_le_bytes()).await;
    let (opcode, used) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0160);
    assert_eq!(used.len(), 62);
    assert_eq!(&used[0..4], &[0; 4]);
    assert_eq!(&used[8..12], &EXPERIENCE_CARD.to_le_bytes());
    assert_eq!(&used[28..60], &[0; 32], "an instant card has no dates");
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x010f, vec![0, 0, 0, 0, 1, 1])
    );
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x01d9, vec![1, 0, 0, 0, 2, 0, 0, 0])
    );
    // Replaying the frame uses nothing twice.
    send_packet(&mut stream, key, 3, 0x00bd, &EXPERIENCE_CARD.to_le_bytes()).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0160);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x010f);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x01d9);

    // Pang card: 0x0160, then the balance in 0x00C8.
    send_packet(&mut stream, key, 4, 0x00bd, &PANG_CARD.to_le_bytes()).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0160);
    let (opcode, pang) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x00c8);
    assert_eq!(&pang[0..8], &2100_u64.to_le_bytes());

    // A timed card starts its effect, and the same card again extends it by its minutes.
    send_packet(&mut stream, key, 5, 0x00bd, &PANG_RATE_CARD.to_le_bytes()).await;
    let (opcode, first) = receive_packet(&mut stream, key).await;
    assert_eq!((opcode, &first[0..4]), (0x0160, &[0_u8; 4][..]));
    assert_ne!(&first[28..44], &[0; 16], "a timed card has a start date");
    send_packet(&mut stream, key, 6, 0x00bd, &PANG_RATE_CARD.to_le_bytes()).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0160);
    let minutes: f64 = sqlx::query_scalar(
        "SELECT EXTRACT(EPOCH FROM expires_at - started_at)::float8 / 60 \
         FROM special_card_effects WHERE account_id = $1 AND effect = 2",
    )
    .bind(account.get())
    .fetch_one(&pool)
    .await
    .expect("effect");
    assert!(
        (minutes - 240.0).abs() < 1.0,
        "two uses run 240 minutes, got {minutes}"
    );

    // No card left, and a card that is not special, are refused with SuperSS's codes.
    send_packet(&mut stream, key, 7, 0x00bd, &PANG_RATE_CARD.to_le_bytes()).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0160, 0x0550_0352_u32.to_le_bytes().to_vec())
    );
    send_packet(
        &mut stream,
        key,
        8,
        0x00bd,
        &CARDS_BOOK_ONE[0].to_le_bytes(),
    )
    .await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0160, 0x0550_0354_u32.to_le_bytes().to_vec())
    );

    let (pang, experience, rank): (i64, i64, i32) =
        sqlx::query_as("SELECT pang, experience, rank::int4 FROM profiles WHERE account_id = $1")
            .bind(account.get())
            .fetch_one(&pool)
            .await
            .expect("profile");
    assert_eq!((pang, experience, rank), (2100, 32, 1));
    let left: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM inventory_items WHERE account_id = $1 AND inventory_class = 'card'",
    )
    .bind(account.get())
    .fetch_one(&pool)
    .await
    .expect("cards");
    assert_eq!(left, 0, "every card was used once");
    drop(stream);

    // The next login lists the running effect: kind 2, effect and amount, both dates.
    let (stream, _, _, equipped) =
        connect_retail_cards(&pool, address, account, "SpecialCards").await;
    assert_eq!(u16::from_le_bytes([equipped[0], equipped[1]]), 1);
    let entry = &equipped[2..67];
    assert_eq!(&entry[4..8], &PANG_RATE_CARD.to_le_bytes());
    assert_eq!(&entry[16..20], &2_u32.to_le_bytes());
    assert_eq!(&entry[20..24], &10_u32.to_le_bytes());
    assert_ne!(&entry[28..44], &[0; 16]);
    assert_ne!(&entry[44..60], &[0; 16]);
    assert_eq!(&entry[60..64], &2_u32.to_le_bytes());
    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// Issue #5: three cards and the exact rarity fee become one new card; the replies follow
/// SuperSS (`0x00C8`, `0x0216`, `0x0229`, `0x022A`), a replayed frame charges nothing twice, and a
/// wrong fee, a Secret card or a card not owned is refused with `0x022A` and changes nothing.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_card_exchange_charges_once_and_grants_one_card(pool: PgPool) {
    game_retail_card_exchange_charges_once_and_grants_one_card_on(pool, CardTable::Us).await;
}

/// The same against the PAK `Card.iff` the server deploys (issue #162).
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_card_exchange_charges_once_and_grants_one_card_pak(pool: PgPool) {
    game_retail_card_exchange_charges_once_and_grants_one_card_on(pool, CardTable::Pak).await;
}

async fn game_retail_card_exchange_charges_once_and_grants_one_card_on(
    pool: PgPool,
    table: CardTable,
) {
    let owner = create_account(&pool, "CardSwap", 0, 0x1000_0000).await;
    let account = owner.account.id;
    for (index, type_id) in [
        CARDS_BOOK_ONE[0],
        CARDS_BOOK_ONE[0],
        CARDS_BOOK_ONE[1],
        CARDS_BOOK_ONE[3],
    ]
    .into_iter()
    .enumerate()
    {
        sqlx::query(
            "INSERT INTO inventory_items (account_id, item_type_id, starter_key, quantity, inventory_class) \
             VALUES ($1, $2, $3, 1, 'card')",
        )
        .bind(account.get())
        .bind(i64::from(type_id))
        .bind(format!("e2e.swap.{index}"))
        .execute(&pool)
        .await
        .expect("card");
    }
    sqlx::query("UPDATE profiles SET pang = 10000 WHERE account_id = $1")
        .bind(account.get())
        .execute(&pool)
        .await
        .expect("pang");
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            card_catalog("swap", table),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("card exchange service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut stream, key, _, _) = connect_retail_cards(&pool, address, account, "CardSwap").await;
    let exchange = |pang: u64, cards: [u32; 3]| {
        let mut body = pang.to_le_bytes().to_vec();
        for card in cards {
            body.extend_from_slice(&card.to_le_bytes());
        }
        body
    };
    let refused = (0x022a, 0x0540_0150_u32.to_le_bytes().to_vec());

    // A wrong fee and a Secret card are refused before anything moves.
    let inputs = [CARDS_BOOK_ONE[0], CARDS_BOOK_ONE[0], CARDS_BOOK_ONE[1]];
    send_packet(&mut stream, key, 3, 0x0155, &exchange(3_000, inputs)).await;
    assert_eq!(receive_packet(&mut stream, key).await, refused);
    send_packet(
        &mut stream,
        key,
        4,
        0x0155,
        &exchange(
            3_000,
            [CARDS_BOOK_ONE[0], CARDS_BOOK_ONE[0], CARDS_BOOK_ONE[3]],
        ),
    )
    .await;
    assert_eq!(receive_packet(&mut stream, key).await, refused);

    // N + N + R = 1,000 + 1,000 + 2,000.
    let frame = exchange(4_000, inputs);
    send_packet(&mut stream, key, 5, 0x0155, &frame).await;
    let (opcode, pang) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x00c8);
    assert_eq!(&pang[0..8], &6_000_u64.to_le_bytes(), "balance after");
    assert_eq!(&pang[8..16], &4_000_u64.to_le_bytes(), "fee");
    let (opcode, items) = receive_packet(&mut stream, key).await;
    assert_eq!((opcode, items.len()), (0x0216, 8 + 4 * 50));
    let (opcode, rarity) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0229);
    let (opcode, result) = receive_packet(&mut stream, key).await;
    assert_eq!((opcode, &result[0..4]), (0x022a, &[0_u8; 4][..]));
    let granted = u32::from_le_bytes(result[4..8].try_into().expect("card"));
    assert!(CARDS_BOOK_ONE.contains(&granted) || granted == CARD_BOOK_TWO);
    let expected_rarity = CARDS_BOOK_ONE
        .iter()
        .position(|card| *card == granted)
        .map_or(0, |index| u32::try_from(index).expect("rarity"));
    assert_eq!(rarity, expected_rarity.to_le_bytes().to_vec());

    // The same frame again: the same replies, no second charge.
    send_packet(&mut stream, key, 5, 0x0155, &frame).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x00c8, pang.clone())
    );
    let _ = receive_packet(&mut stream, key).await;
    let _ = receive_packet(&mut stream, key).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x022a, result.clone())
    );
    let balance: i64 = sqlx::query_scalar("SELECT pang FROM profiles WHERE account_id = $1")
        .bind(account.get())
        .fetch_one(&pool)
        .await
        .expect("balance");
    assert_eq!(balance, 6_000);
    let owned: Vec<i64> = sqlx::query_scalar(
        "SELECT item_type_id FROM inventory_items WHERE account_id = $1 AND inventory_class = 'card' \
         ORDER BY id",
    )
    .bind(account.get())
    .fetch_all(&pool)
    .await
    .expect("cards");
    assert_eq!(
        owned,
        vec![i64::from(CARDS_BOOK_ONE[3]), i64::from(granted)]
    );

    // The two Normal cards are gone now, so the same three cannot be given again.
    send_packet(&mut stream, key, 6, 0x0155, &exchange(4_000, inputs)).await;
    assert_eq!(receive_packet(&mut stream, key).await, refused);

    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// A client-schema catalog that sells a character (Max, `0x04000004`, 10,000 pang) and a set
/// (`0x24400016`, 1 pang: one part and five consumables), at the PAK's real Character.iff
/// (396), SetItem.iff (244) and Part.iff (544) widths.
fn bundle_shop_catalog() -> Catalog {
    let base = std::env::temp_dir().join(format!("pangya-e2e-bundles-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("temp");
    let priced = |type_id: u32, size: usize, price: u32| {
        let mut record = vec![0_u8; size];
        record[0..4].copy_from_slice(&1_u32.to_le_bytes());
        record[4..8].copy_from_slice(&type_id.to_le_bytes());
        if size > pangya_data::CLIENT_PRICED_RECORD_BYTES {
            record[pangya_data::CLIENT_PRICE_OFFSET..pangya_data::CLIENT_PRICE_OFFSET + 4]
                .copy_from_slice(&price.to_le_bytes());
            record[pangya_data::CLIENT_SHOP_FLAG_OFFSET] = pangya_data::CLIENT_SHOP_LISTED_BIT;
        }
        record
    };
    let mut manifest = String::from("manifest_version = 3\n\n");
    manifest += &stat_client_table(
        &base,
        "character.bin",
        "character",
        396,
        &[
            priced(0x0400_0000, 396, 10_000),
            priced(0x0400_0004, 396, 10_000),
        ],
    );
    manifest += &stat_client_table(
        &base,
        "club_set.bin",
        "club_set",
        16,
        &[priced(0x1000_0000, 16, 0)],
    );
    manifest += &stat_client_table(&base, "ball.bin", "ball", 16, &[priced(0x1400_0000, 16, 0)]);
    manifest += &stat_client_table(
        &base,
        "item.bin",
        "consumable",
        208,
        &[priced(0x1a00_0001, 208, 100)],
    );
    manifest += &stat_client_table(
        &base,
        "part.bin",
        "character_part",
        pangya_data::CLIENT_PAK_PART_RECORD_BYTES,
        &[priced(
            0x0800_6046,
            pangya_data::CLIENT_PAK_PART_RECORD_BYTES,
            500,
        )],
    );
    let mut set = priced(
        0x2440_0016,
        pangya_data::CLIENT_PAK_SET_ITEM_RECORD_BYTES,
        1,
    );
    let at = pangya_data::CLIENT_PAK_SET_ITEM_CONTENTS_OFFSET;
    set[at - 4..at].copy_from_slice(&2_u32.to_le_bytes());
    set[at..at + 4].copy_from_slice(&0x0800_6046_u32.to_le_bytes());
    set[at + 4..at + 8].copy_from_slice(&0x1a00_0001_u32.to_le_bytes());
    let quantities = at + 4 * pangya_data::SET_ITEM_CONTENT_SLOTS;
    set[quantities + 2..quantities + 4].copy_from_slice(&5_u16.to_le_bytes());
    manifest += &stat_client_table(
        &base,
        "set_item.bin",
        "set_item",
        pangya_data::CLIENT_PAK_SET_ITEM_RECORD_BYTES,
        &[set],
    );
    std::fs::write(base.join("manifest.toml"), manifest).expect("manifest");
    let catalog =
        Catalog::load(&base, std::path::Path::new("manifest.toml")).expect("bundle catalog");
    std::fs::remove_dir_all(&base).expect("cleanup");
    catalog
}

/// Logs a retail client in and returns the stream with its bootstrap frames by opcode.
async fn retail_login_frames(
    pool: &PgPool,
    address: std::net::SocketAddr,
    account_id: AccountId,
    username: &str,
) -> (TcpStream, u8, Vec<(u16, Vec<u8>)>) {
    let token = issue_token(pool, account_id, SystemTime::now(), ServiceKind::Game).await;
    let (mut stream, key) = connect_game_retail(address).await;
    send_typed(
        &mut stream,
        key,
        1,
        &pangya_protocol::RetailGameAuth {
            username: username.as_bytes().to_vec(),
            user_id: u32::try_from(account_id.get()).expect("user id"),
            login_key: zeroize::Zeroizing::new(token.into_bytes()),
            client_version: pangya_protocol::US852_SERVER_VERSION.to_vec(),
            session_key: zeroize::Zeroizing::new(Vec::new()),
        },
    )
    .await;
    let mut frames = Vec::new();
    for _ in 0..RETAIL_BOOTSTRAP_FRAMES {
        frames.push(receive_packet(&mut stream, key).await);
    }
    send_packet(&mut stream, key, 2, 4, &[1]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x004e);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x01f6);
    (stream, key, frames)
}

fn shop_line(item_type_id: u32, price: u32) -> Vec<u8> {
    let mut purchase = pangya_protocol::PacketWriter::default();
    purchase.u8(0);
    purchase.u16_le(1);
    purchase.u32_le(u32::MAX);
    purchase.u32_le(item_type_id);
    purchase.u16_le(0);
    purchase.u16_le(0xffff);
    purchase.u32_le(1);
    purchase.u32_le(price);
    purchase.u32_le(0);
    purchase.u32_le(0);
    purchase.into_inner()
}

/// The owner's first real session: the shop's characters and sets were refused. Over the
/// encrypted wire a character is bought into `characters` and a set into its contents, each
/// answered like any purchase (`0x00c8`, `0x0096`, `0x00aa` naming every granted row, `0x0068`);
/// buying either again is refused unchanged; and a relog shows both.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_shop_sells_characters_and_sets(pool: PgPool) {
    let buyer = create_account(&pool, "RBundleBuyer", 0, 0x1000_0000).await;
    let account_id = buyer.account.id;
    sqlx::query("UPDATE profiles SET pang = 10001 WHERE account_id = $1")
        .bind(account_id.get())
        .execute(&pool)
        .await
        .expect("fund");
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            bundle_shop_catalog(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("bundle shop service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut stream, key, _) =
        retail_login_frames(&pool, address, account_id, "RBundleBuyer").await;

    // The character: 10,000 pang, one new characters row named in 0x00aa.
    send_packet(&mut stream, key, 3, 0x001d, &shop_line(0x0400_0004, 10_000)).await;
    let (opcode, spent) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x00c8);
    assert_eq!(
        (le_u32_at(&spent, 0), le_u32_at(&spent, 8)),
        (1, 10_000),
        "remaining then spent"
    );
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0096);
    let (opcode, slots) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x00aa);
    let max_id: i64 =
        sqlx::query_scalar("SELECT id FROM characters WHERE account_id = $1 AND item_type_id = $2")
            .bind(account_id.get())
            .bind(0x0400_0004_i64)
            .fetch_one(&pool)
            .await
            .expect("bought character");
    assert_eq!(u16::from_le_bytes([slots[0], slots[1]]), 1);
    assert_eq!(
        (le_u32_at(&slots, 2), le_u32_at(&slots, 6)),
        (0x0400_0004, u32::try_from(max_id).expect("id"))
    );
    let (opcode, result) = receive_packet(&mut stream, key).await;
    assert_eq!((opcode, le_u32_at(&result, 0)), (0x0068, 0));

    // The set: one pang for a part and five consumables, both rows in one 0x00aa.
    send_packet(&mut stream, key, 4, 0x001d, &shop_line(0x2440_0016, 1)).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x00c8);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0096);
    let (opcode, slots) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x00aa);
    assert_eq!(u16::from_le_bytes([slots[0], slots[1]]), 2);
    let entry = 4 + 4 + 2 + 1 + 2 + 16 + 9;
    assert_eq!(le_u32_at(&slots, 2), 0x0800_6046);
    assert_eq!(le_u32_at(&slots, 2 + entry), 0x1a00_0001);
    let (opcode, result) = receive_packet(&mut stream, key).await;
    assert_eq!((opcode, le_u32_at(&result, 0)), (0x0068, 0));
    let (pang, parts, stack): (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT pang FROM profiles WHERE account_id = $1), \
                (SELECT count(*) FROM inventory_items WHERE account_id = $1 AND item_type_id = $2), \
                (SELECT COALESCE(sum(quantity), 0)::bigint FROM inventory_items \
                 WHERE account_id = $1 AND item_type_id = $3)",
    )
    .bind(account_id.get())
    .bind(0x0800_6046_i64)
    .bind(0x1a00_0001_i64)
    .fetch_one(&pool)
    .await
    .expect("state");
    assert_eq!((pang, parts), (0, 1));
    assert!(stack >= 5, "the five consumables landed: {stack}");

    // Buying the character again is refused unchanged.
    sqlx::query("UPDATE profiles SET pang = 20000 WHERE account_id = $1")
        .bind(account_id.get())
        .execute(&pool)
        .await
        .expect("refund");
    send_packet(&mut stream, key, 5, 0x001d, &shop_line(0x0400_0004, 10_000)).await;
    let (opcode, refused) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0068);
    assert_ne!(le_u32_at(&refused, 0), 0);
    drop(stream);

    // A relog shows both characters in the roster and the set's part in the inventory.
    let (_stream, _, frames) =
        retail_login_frames(&pool, address, account_id, "RBundleBuyer").await;
    let roster = &frames
        .iter()
        .find(|(opcode, _)| *opcode == 0x0070)
        .expect("roster")
        .1;
    assert_eq!(
        u16::from_le_bytes([roster[2], roster[3]]),
        2,
        "two characters"
    );
    let inventory = &frames
        .iter()
        .find(|(opcode, _)| *opcode == 0x0073)
        .expect("inventory")
        .1;
    assert!(
        inventory
            .windows(4)
            .any(|window| window == 0x0800_6046_u32.to_le_bytes()),
        "the set's part is in the inventory"
    );
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// A client-schema catalog whose Papel prizes are Spin Mastery and the Papel coupon, both
/// consumables, plus the other two coupons.
fn papel_catalog() -> Catalog {
    let base = std::env::temp_dir().join(format!("pangya-e2e-papel-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("temp");
    let record = |type_id: u32, size: usize| {
        let mut record = vec![0_u8; size];
        record[0..4].copy_from_slice(&1_u32.to_le_bytes());
        record[4..8].copy_from_slice(&type_id.to_le_bytes());
        record
    };
    let mut manifest = String::from("manifest_version = 3\n\n");
    for (filename, kind, type_id) in [
        ("character.bin", "character", 0x0400_0000),
        ("club_set.bin", "club_set", 0x1000_0000),
        ("ball.bin", "ball", 0x1400_0000),
    ] {
        manifest += &stat_client_table(&base, filename, kind, 16, &[record(type_id, 16)]);
    }
    let consumables = [0x1800_0000_u32, 0x1a00_0028, 0x1a00_0029, 0x1a00_002a].map(|type_id| {
        let mut consumable = record(type_id, 208);
        consumable[pangya_data::CLIENT_PRICE_OFFSET..pangya_data::CLIENT_PRICE_OFFSET + 4]
            .copy_from_slice(&100_u32.to_le_bytes());
        consumable[pangya_data::CLIENT_SHOP_FLAG_OFFSET] = pangya_data::CLIENT_SHOP_LISTED_BIT;
        consumable
    });
    manifest += &stat_client_table(&base, "item.bin", "consumable", 208, &consumables);
    std::fs::write(base.join("manifest.toml"), manifest).expect("manifest");
    let catalog =
        Catalog::load(&base, std::path::Path::new("manifest.toml")).expect("papel catalog");
    std::fs::remove_dir_all(&base).expect("cleanup");
    catalog
}

/// Decodes a `0x021B`/`0x026C` draw into (coupon id, balls as (type, inventory id, quantity),
/// Pang).
fn papel_draw(body: &[u8]) -> (u32, Vec<(u32, u32, u32)>, u64) {
    let word = |at: usize| u32::from_le_bytes(body[at..at + 4].try_into().expect("u32"));
    assert_eq!(word(0), 0, "draw status");
    let count = word(8) as usize;
    assert_eq!(body.len(), 12 + count * 20 + 16);
    let balls = (0..count)
        .map(|index| {
            let at = 12 + index * 20;
            assert!(word(at) <= 2, "ball colour");
            (word(at + 4), word(at + 8), word(at + 12))
        })
        .collect();
    let pang_at = 12 + count * 20;
    let pang = u64::from_le_bytes(body[pang_at..pang_at + 8].try_into().expect("pang"));
    (word(4), balls, pang)
}

/// Issue #13: Papel Shuffle charges 900 Pang (or uses a coupon when one is owned), draws one to
/// five balls, grants them and answers `0x0216`, `0x00FB`, `0x021B`; a replay grants nothing
/// twice; too little Pang is refused with `0x0102`; Big Papel charges 10,000 for ten balls and
/// answers `0x00C8`, `0x0216`, `0x00FB`, `0x026C`. Nothing disconnects.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_papel_shuffle_and_big_papel_pay_draw_and_grant_once(pool: PgPool) {
    let owner = create_account(&pool, "PapelPlayer", 0, 0x1000_0000).await;
    let account = owner.account.id;
    sqlx::query("UPDATE profiles SET pang = 2000 WHERE account_id = $1")
        .bind(account.get())
        .execute(&pool)
        .await
        .expect("pang");
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            papel_catalog(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("papel service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut stream, key, _) =
        connect_retail_with_roster(&pool, address, account, "PapelPlayer").await;
    let owned = |pool: PgPool| async move {
        sqlx::query_scalar::<_, i64>(
            "SELECT COALESCE(sum(quantity), 0)::bigint FROM inventory_items \
             WHERE account_id = $1 AND item_type_id IN (402653184, 436207657)",
        )
        .bind(account.get())
        .fetch_one(&pool)
        .await
        .expect("prizes")
    };

    // Pang pays the first play.
    send_packet(&mut stream, key, 3, 0x014b, &[]).await;
    let (opcode, update) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0216);
    let (opcode, remaining) = receive_packet(&mut stream, key).await;
    assert_eq!(
        (opcode, remaining),
        (0x00fb, vec![0xff, 0xff, 0xff, 0xff, 0xfd, 0xff, 0xff, 0xff])
    );
    let (opcode, result) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x021b);
    let (coupon, balls, pang) = papel_draw(&result);
    assert_eq!((coupon, pang), (0, 1_100), "900 Pang, no coupon");
    assert!((1..=5).contains(&balls.len()));
    let won: u32 = balls.iter().map(|(_, _, quantity)| quantity).sum();
    assert!(balls.iter().all(|(type_id, id, quantity)| {
        [0x1800_0000, 0x1a00_0029].contains(type_id) && *id > 0 && (1..=3).contains(quantity)
    }));
    assert_eq!(
        u32::from_le_bytes(update[4..8].try_into().expect("count")) as usize,
        balls.len()
    );
    assert_eq!(owned(pool.clone()).await, i64::from(won));

    // The same frame again: the same balls, nothing paid or granted twice.
    send_packet(&mut stream, key, 3, 0x014b, &[]).await;
    let _ = receive_packet(&mut stream, key).await;
    let _ = receive_packet(&mut stream, key).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x021b, result.clone())
    );
    assert_eq!(owned(pool.clone()).await, i64::from(won));

    // A coupon pays when one is owned: its id is reported and the Pang stays.
    let coupon_id: i64 = sqlx::query_scalar(
        "INSERT INTO inventory_items (account_id, item_type_id, starter_key, quantity, inventory_class) \
         VALUES ($1, 436207656, 'e2e.papel.coupon', 1, 'consumable') RETURNING id",
    )
    .bind(account.get())
    .fetch_one(&pool)
    .await
    .expect("coupon");
    send_packet(&mut stream, key, 4, 0x014b, &[]).await;
    let _ = receive_packet(&mut stream, key).await;
    let _ = receive_packet(&mut stream, key).await;
    let (opcode, result) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x021b);
    let (coupon, _, pang) = papel_draw(&result);
    assert_eq!((i64::from(coupon), pang), (coupon_id, 1_100));

    // Too little Pang and no coupon: refused with SuperSS's 0x0102, nothing changes.
    sqlx::query("DELETE FROM inventory_items WHERE account_id = $1 AND item_type_id IN (436207656, 436207657, 436207658)")
        .bind(account.get())
        .execute(&pool)
        .await
        .expect("drop coupons");
    sqlx::query("UPDATE profiles SET pang = 500 WHERE account_id = $1")
        .bind(account.get())
        .execute(&pool)
        .await
        .expect("pang");
    send_packet(&mut stream, key, 5, 0x014b, &[]).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x021b, 0x0102_u32.to_le_bytes().to_vec())
    );

    // Big Papel: 10,000 Pang for ten balls.
    sqlx::query("UPDATE profiles SET pang = 10000 WHERE account_id = $1")
        .bind(account.get())
        .execute(&pool)
        .await
        .expect("pang");
    send_packet(&mut stream, key, 6, 0x0186, &[]).await;
    let (opcode, spent) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x00c8);
    assert_eq!(&spent[0..8], &0_u64.to_le_bytes());
    assert_eq!(&spent[8..16], &10_000_u64.to_le_bytes());
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0216);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x00fb);
    let (opcode, result) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x026c);
    let (coupon, balls, pang) = papel_draw(&result);
    assert_eq!((coupon, balls.len(), pang), (0, 10, 0));
    // Without the Pang the next Big Papel is refused.
    send_packet(&mut stream, key, 7, 0x0186, &[]).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x026c, 0x0102_u32.to_le_bytes().to_vec())
    );

    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// A client-schema catalog whose only Scratchy prizes are two consumables, plus the Scratchy
/// card `0x1A0000A3`.
fn scratchy_catalog() -> Catalog {
    let base = std::env::temp_dir().join(format!("pangya-e2e-scratchy-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("temp");
    let record = |type_id: u32, size: usize| {
        let mut record = vec![0_u8; size];
        record[0..4].copy_from_slice(&1_u32.to_le_bytes());
        record[4..8].copy_from_slice(&type_id.to_le_bytes());
        record
    };
    let mut manifest = String::from("manifest_version = 3\n\n");
    for (filename, kind, type_id) in [
        ("character.bin", "character", 0x0400_0000),
        ("club_set.bin", "club_set", 0x1000_0000),
        ("ball.bin", "ball", 0x1400_0000),
    ] {
        manifest += &stat_client_table(&base, filename, kind, 16, &[record(type_id, 16)]);
    }
    let consumables = [0x1800_000b_u32, 0x1800_0006, 0x1a00_00a3].map(|type_id| {
        let mut consumable = record(type_id, 208);
        consumable[pangya_data::CLIENT_PRICE_OFFSET..pangya_data::CLIENT_PRICE_OFFSET + 4]
            .copy_from_slice(&100_u32.to_le_bytes());
        consumable[pangya_data::CLIENT_SHOP_FLAG_OFFSET] = pangya_data::CLIENT_SHOP_LISTED_BIT;
        consumable
    });
    manifest += &stat_client_table(&base, "item.bin", "consumable", 208, &consumables);
    std::fs::write(base.join("manifest.toml"), manifest).expect("manifest");
    let catalog =
        Catalog::load(&base, std::path::Path::new("manifest.toml")).expect("scratchy catalog");
    std::fs::remove_dir_all(&base).expect("cleanup");
    catalog
}

/// Issue #13: the Scratchy menu opens with `0x01EB`; a card reveals one prize, answered with
/// `0x0216` (card spent, prize added) then `0x00DD`; a replay grants nothing twice; without a
/// card `0x00DD` carries K4T's 3000036; any serial gets `0x00DE` 2500118. Nothing disconnects.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_scratchy_spends_a_card_for_one_prize_once(pool: PgPool) {
    let owner = create_account(&pool, "ScratchyPlayer", 0, 0x1000_0000).await;
    let account = owner.account.id;
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            scratchy_catalog(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("scratchy service")
        .with_scratchy_table(
            ScratchyTable::parse(
                "card 0x1a0000a3\ncard 0x1a000030\n\
                 prize 0x1800000b 20 1 1\nprize 0x18000006 20 5 1\n",
            )
            .expect("scratchy table"),
        ),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut stream, key, _) =
        connect_retail_with_roster(&pool, address, account, "ScratchyPlayer").await;
    let card_id: i64 = sqlx::query_scalar(
        "INSERT INTO inventory_items (account_id, item_type_id, starter_key, quantity, inventory_class) \
         VALUES ($1, 436207779, 'e2e.scratchy.card', 2, 'consumable') RETURNING id",
    )
    .bind(account.get())
    .fetch_one(&pool)
    .await
    .expect("card");
    let quantity_of = |pool: PgPool, type_ids: &'static str| async move {
        sqlx::query_scalar::<_, i64>(&format!(
            "SELECT COALESCE(sum(quantity), 0)::bigint FROM inventory_items \
             WHERE account_id = $1 AND item_type_id IN ({type_ids})"
        ))
        .bind(account.get())
        .fetch_one(&pool)
        .await
        .expect("quantity")
    };
    let word =
        |body: &[u8], at: usize| u32::from_le_bytes(body[at..at + 4].try_into().expect("u32"));

    send_packet(&mut stream, key, 3, 0x012a, &[]).await;
    assert_eq!(receive_packet(&mut stream, key).await, (0x01eb, vec![0; 5]));

    send_packet(&mut stream, key, 4, 0x0070, &[]).await;
    let (opcode, update) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0216);
    assert_eq!(word(&update, 4), 2, "card and prize");
    assert_eq!(&update[9..13], &0x1a00_00a3_u32.to_le_bytes(), "card first");
    let (opcode, result) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x00dd);
    assert_eq!(result.len(), 8 + 20);
    assert_eq!((word(&result, 0), word(&result, 4)), (0, 1));
    let (prize, prize_id, won) = (word(&result, 12), word(&result, 16), word(&result, 20));
    assert!([0x1800_000b, 0x1800_0006].contains(&prize));
    assert!(prize_id > 0 && i64::from(prize_id) != card_id);
    assert!(won == 1 || (prize == 0x1800_0006 && won == 5));
    let prizes = "402653195, 402653190";
    assert_eq!(quantity_of(pool.clone(), prizes).await, i64::from(won));
    assert_eq!(quantity_of(pool.clone(), "436207779").await, 1);

    // The same frame again: the same prize, nothing spent or granted twice.
    send_packet(&mut stream, key, 4, 0x0070, &[]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0216);
    assert_eq!(receive_packet(&mut stream, key).await, (0x00dd, result));
    assert_eq!(quantity_of(pool.clone(), prizes).await, i64::from(won));
    assert_eq!(quantity_of(pool.clone(), "436207779").await, 1);

    // The last card, then none: refused with K4T's code.
    send_packet(&mut stream, key, 5, 0x0070, &[]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0216);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x00dd);
    assert_eq!(quantity_of(pool.clone(), "436207779").await, 0);
    send_packet(&mut stream, key, 6, 0x0070, &[]).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x00dd, 3_000_036_u32.to_le_bytes().to_vec())
    );

    let mut serial = 13_u32.to_le_bytes().to_vec();
    serial.extend_from_slice(b"ABCDEFGHIJKLM");
    send_packet(&mut stream, key, 7, 0x0071, &serial).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x00de, 2_500_118_u32.to_le_bytes().to_vec())
    );

    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// Issue #18 over the encrypted wire: a club set stat upgrade (`0x004B`) costs its
/// `Enchant.iff` price up to the `ClubSet.iff` ceiling, a downgrade below zero is refused, both
/// answer `0x00A5`, and a relog shows the bought level in the club's inventory entry.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_club_set_stats_upgrade_to_the_catalog_ceiling(pool: PgPool) {
    let base = std::env::temp_dir().join(format!("pangya-e2e-club-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("temp");
    let record = |type_id: u32, size: usize| {
        let mut record = vec![0_u8; size];
        record[0..4].copy_from_slice(&1_u32.to_le_bytes());
        record[4..8].copy_from_slice(&type_id.to_le_bytes());
        record
    };
    let mut manifest = String::from("manifest_version = 3\n\n");
    manifest += &stat_client_table(
        &base,
        "character.bin",
        "character",
        16,
        &[record(0x0400_0000, 16)],
    );
    // Air Knight at the PAK's 236-byte width: power 6 with a ceiling of 7.
    let mut club = record(0x1000_0000, pangya_data::CLIENT_PAK_CLUB_SET_RECORD_BYTES);
    let at = pangya_data::CLIENT_PAK_CLUB_SET_STATS_OFFSET;
    for (index, value) in [6_u16, 6, 4, 3, 3, 7, 9, 4, 3, 3].into_iter().enumerate() {
        club[at + 2 * index..at + 2 * index + 2].copy_from_slice(&value.to_le_bytes());
    }
    manifest += &stat_client_table(
        &base,
        "club_set.bin",
        "club_set",
        pangya_data::CLIENT_PAK_CLUB_SET_RECORD_BYTES,
        &[club],
    );
    manifest += &stat_client_table(&base, "ball.bin", "ball", 16, &[record(0x1400_0000, 16)]);
    let mut consumable = record(0x1a00_0001, 208);
    consumable[pangya_data::CLIENT_PRICE_OFFSET..pangya_data::CLIENT_PRICE_OFFSET + 4]
        .copy_from_slice(&100_u32.to_le_bytes());
    consumable[pangya_data::CLIENT_SHOP_FLAG_OFFSET] = pangya_data::CLIENT_SHOP_LISTED_BIT;
    manifest += &stat_client_table(&base, "item.bin", "consumable", 208, &[consumable]);
    let enchant = |type_id: u32, pang: u64| {
        let mut row = record(type_id, 16);
        row[8..16].copy_from_slice(&pang.to_le_bytes());
        row
    };
    manifest += &stat_client_table(
        &base,
        "enchant.bin",
        "enchant",
        16,
        &[enchant(0x3400_0000, 2_100), enchant(0x3400_0001, 2_300)],
    );
    std::fs::write(base.join("manifest.toml"), manifest).expect("manifest");
    let catalog =
        Catalog::load(&base, std::path::Path::new("manifest.toml")).expect("club catalog");
    std::fs::remove_dir_all(&base).expect("cleanup");

    let golfer = create_account(&pool, "RClubSmith", 1, 0x1000_0000).await;
    let account_id = golfer.account.id;
    sqlx::query("UPDATE profiles SET pang = 5000 WHERE account_id = $1")
        .bind(account_id.get())
        .execute(&pool)
        .await
        .expect("fund");
    let club_id: i64 = sqlx::query_scalar(
        "SELECT id FROM inventory_items WHERE account_id = $1 AND item_type_id = 268435456",
    )
    .bind(account_id.get())
    .fetch_one(&pool)
    .await
    .expect("club row");
    let wire_id = u32::try_from(club_id).expect("club id");
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            catalog,
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("club service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut stream, key, _) = retail_login_frames(&pool, address, account_id, "RClubSmith").await;
    let request = |option: u8, stat: u8| {
        let mut body = vec![option, stat];
        body.extend_from_slice(&wire_id.to_le_bytes());
        body
    };

    // Power 6 → 7 for 2,100 pang: the result, then the new balance.
    send_packet(&mut stream, key, 3, 0x004b, &request(1, 0)).await;
    let mut expected = vec![1, 1, 0];
    expected.extend_from_slice(&wire_id.to_le_bytes());
    expected.extend_from_slice(&2_100_u64.to_le_bytes());
    assert_eq!(receive_packet(&mut stream, key).await, (0x00a5, expected));
    let (opcode, balance) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0095);
    assert!(
        balance
            .windows(8)
            .any(|window| window == 2_900_u64.to_le_bytes()),
        "the new balance: {balance:?}"
    );
    // Power is at its ceiling of 7; control has nothing to remove.
    send_packet(&mut stream, key, 4, 0x004b, &request(1, 0)).await;
    assert_eq!(receive_packet(&mut stream, key).await, (0x00a5, vec![0]));
    send_packet(&mut stream, key, 5, 0x004b, &request(3, 1)).await;
    assert_eq!(receive_packet(&mut stream, key).await, (0x00a5, vec![0]));
    drop(stream);

    let (_stream, _, frames) = retail_login_frames(&pool, address, account_id, "RClubSmith").await;
    let inventory = &frames
        .iter()
        .find(|(opcode, _)| *opcode == 0x0073)
        .expect("inventory")
        .1;
    let entry = inventory
        .windows(8)
        .position(|window| {
            window[..4] == wire_id.to_le_bytes() && window[4..] == 0x1000_0000_u32.to_le_bytes()
        })
        .expect("club entry");
    assert_eq!(
        &inventory[entry + 12..entry + 22],
        &[1, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        "one bought power level"
    );
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// The owner's playtest: caddies, mascots and hair dyes failed with "db error". Over the
/// encrypted wire every kind the shop sells is bought once, each answered like any purchase
/// (`0x00c8`, `0x0096`, `0x00aa`, `0x0068 {0}`): a monthly caddie arrives with thirty days, a
/// dye recolours the starter character and names it in `0x00aa`, a free row costs nothing, and
/// a second caddie is refused.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_shop_sells_every_listed_kind(pool: PgPool) {
    const CADDIE: u32 = 0x1c00_001b;
    const DYE: u32 = 0x3c00_0002;
    let base = std::env::temp_dir().join(format!("pangya-e2e-kinds-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("temp");
    let priced = |type_id: u32, size: usize, price: u32| {
        let mut record = vec![0_u8; size];
        record[0..4].copy_from_slice(&1_u32.to_le_bytes());
        record[4..8].copy_from_slice(&type_id.to_le_bytes());
        record[pangya_data::CLIENT_PRICE_OFFSET..pangya_data::CLIENT_PRICE_OFFSET + 4]
            .copy_from_slice(&price.to_le_bytes());
        record[pangya_data::CLIENT_SHOP_FLAG_OFFSET] = pangya_data::CLIENT_SHOP_LISTED_BIT;
        record
    };
    let mut manifest = String::from("manifest_version = 3\n\n");
    let mut table = |file: &str, kind: &str, size: usize, records: &[Vec<u8>]| {
        manifest += &stat_client_table(&base, file, kind, size, records);
    };
    table(
        "character.bin",
        "character",
        396,
        &[priced(0x0400_0000, 396, 10)],
    );
    table(
        "club_set.bin",
        "club_set",
        236,
        &[priced(0x1000_0000, 236, 0), priced(0x1000_0001, 236, 10)],
    );
    table(
        "ball.bin",
        "ball",
        208,
        &[priced(0x1400_0000, 208, 0), priced(0x1400_0001, 208, 10)],
    );
    // A free consumable: listed at zero.
    table(
        "item.bin",
        "consumable",
        208,
        &[priced(0x1800_0025, 208, 0)],
    );
    let mut caddie = priced(CADDIE, pangya_data::CLIENT_PAK_CADDIE_RECORD_BYTES, 10);
    let fee = pangya_data::CLIENT_PAK_CADDIE_MONTHLY_FEE_OFFSET;
    caddie[fee..fee + 4].copy_from_slice(&500_u32.to_le_bytes());
    table(
        "caddie.bin",
        "caddie",
        pangya_data::CLIENT_PAK_CADDIE_RECORD_BYTES,
        &[caddie],
    );
    table(
        "caddie_item.bin",
        "caddie_item",
        244,
        &[priced(0x2000_0001, 244, 10)],
    );
    table("mascot.bin", "mascot", 284, &[priced(0x4000_001f, 284, 10)]);
    table("card.bin", "card", 336, &[priced(0x7c80_0001, 336, 10)]);
    table(
        "furniture.bin",
        "furniture",
        472,
        &[priced(0x4800_0001, 472, 10)],
    );
    table("skin.bin", "skin", 204, &[priced(0x3800_0001, 204, 10)]);
    // Raven Black (colour 1) for character 0, the starter.
    let mut dye = priced(DYE, 172, 10);
    dye[168] = 1;
    table("hair_style.bin", "hair_style", 172, &[dye]);
    std::fs::write(base.join("manifest.toml"), manifest).expect("manifest");
    let catalog =
        Catalog::load(&base, std::path::Path::new("manifest.toml")).expect("every-kind catalog");
    std::fs::remove_dir_all(&base).expect("cleanup");

    let buyer = create_account(&pool, "RKindBuyer", 0, 0x1000_0000).await;
    let account_id = buyer.account.id;
    sqlx::query("UPDATE profiles SET pang = 1000 WHERE account_id = $1")
        .bind(account_id.get())
        .execute(&pool)
        .await
        .expect("fund");
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            catalog,
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("every-kind service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut stream, key, _) = retail_login_frames(&pool, address, account_id, "RKindBuyer").await;
    let mut sequence = 3_u8;
    // Buys one line and returns its 0x00aa body, asserting the purchase succeeded.
    let mut buy = async |stream: &mut TcpStream, type_id: u32| -> Vec<u8> {
        send_packet(stream, key, sequence, 0x001d, &shop_line(type_id, 0)).await;
        sequence = sequence.wrapping_add(1);
        assert_eq!(receive_packet(stream, key).await.0, 0x00c8, "{type_id:#x}");
        assert_eq!(receive_packet(stream, key).await.0, 0x0096);
        let (opcode, slots) = receive_packet(stream, key).await;
        assert_eq!(opcode, 0x00aa, "{type_id:#x} is granted");
        assert_eq!(le_u32_at(&slots, 2), type_id);
        let (opcode, result) = receive_packet(stream, key).await;
        assert_eq!((opcode, le_u32_at(&result, 0)), (0x0068, 0), "{type_id:#x}");
        slots
    };

    let slots = buy(&mut stream, CADDIE).await;
    assert_eq!(
        (u16::from_le_bytes([slots[10], slots[11]]), slots[12]),
        (30, 2),
        "a monthly caddie arrives with thirty days"
    );
    let slots = buy(&mut stream, DYE).await;
    let starter: i64 = sqlx::query_scalar(
        "SELECT id FROM characters WHERE account_id = $1 AND item_type_id = 67108864",
    )
    .bind(account_id.get())
    .fetch_one(&pool)
    .await
    .expect("starter");
    assert_eq!(
        le_u32_at(&slots, 6),
        u32::try_from(starter).expect("id"),
        "the dye names the character it recoloured"
    );
    for type_id in [
        0x4000_001f,
        0x7c80_0001,
        0x4800_0001,
        0x3800_0001,
        0x1400_0001,
        0x1000_0001,
        0x1800_0025,
    ] {
        buy(&mut stream, type_id).await;
    }
    // A caddie part is not a loose row: it goes on its caddie for the days bought, so one for a
    // caddie the player does not own, with no days, is refused (#19).
    send_packet(
        &mut stream,
        key,
        sequence,
        0x001d,
        &shop_line(0x2000_0001, 0),
    )
    .await;
    sequence = sequence.wrapping_add(1);
    let (opcode, refused) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0068);
    assert_ne!(le_u32_at(&refused, 0), 0);
    // A second caddie is refused unchanged.
    send_packet(&mut stream, key, sequence, 0x001d, &shop_line(CADDIE, 0)).await;
    let (opcode, refused) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0068);
    assert_ne!(le_u32_at(&refused, 0), 0);
    drop(stream);

    let (pang, hair, owned): (i64, i16, i64) = sqlx::query_as(
        "SELECT (SELECT pang FROM profiles WHERE account_id = $1), \
                (SELECT hair_color FROM characters WHERE id = $2), \
                (SELECT count(*) FROM inventory_items WHERE account_id = $1)",
    )
    .bind(account_id.get())
    .bind(starter)
    .fetch_one(&pool)
    .await
    .expect("state");
    assert_eq!(pang, 1000 - 8 * 10, "eight priced rows, one free");
    assert_eq!(hair, 1);
    assert_eq!(owned, 8, "every kind but the dye is an inventory row");
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// A client-schema catalog with the Spinning Cube, its key, the opened cube and one of the
/// cube's prizes (a Scratchy card), all consumables.
fn box_catalog() -> Catalog {
    let base = std::env::temp_dir().join(format!("pangya-e2e-box-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("temp");
    let record = |type_id: u32, size: usize| {
        let mut record = vec![0_u8; size];
        record[0..4].copy_from_slice(&1_u32.to_le_bytes());
        record[4..8].copy_from_slice(&type_id.to_le_bytes());
        record
    };
    let mut manifest = String::from("manifest_version = 3\n\n");
    for (filename, kind, type_id) in [
        ("character.bin", "character", 0x0400_0000),
        ("club_set.bin", "club_set", 0x1000_0000),
        ("ball.bin", "ball", 0x1400_0000),
    ] {
        manifest += &stat_client_table(&base, filename, kind, 16, &[record(type_id, 16)]);
    }
    let consumables = [0x1a00_015b_u32, 0x1a00_015c, 0x1a00_0161, 0x1a00_0033].map(|type_id| {
        let mut consumable = record(type_id, 208);
        consumable[pangya_data::CLIENT_PRICE_OFFSET..pangya_data::CLIENT_PRICE_OFFSET + 4]
            .copy_from_slice(&100_u32.to_le_bytes());
        consumable[pangya_data::CLIENT_SHOP_FLAG_OFFSET] = pangya_data::CLIENT_SHOP_LISTED_BIT;
        consumable
    });
    manifest += &stat_client_table(&base, "item.bin", "consumable", 208, &consumables);
    std::fs::write(base.join("manifest.toml"), manifest).expect("manifest");
    let catalog = Catalog::load(&base, std::path::Path::new("manifest.toml")).expect("box catalog");
    std::fs::remove_dir_all(&base).expect("cleanup");
    catalog
}

/// Issue #13: opening the Spinning Cube needs its key; it spends both, leaves an opened cube,
/// and mails the prize, answering `0x0216`, `0x00A7`, `0x00AA`, `0x019D` and the unread list
/// `0x0210`; a replay mails nothing twice; an unknown or unowned box and a missing key are
/// refused with SuperSS's codes. Nothing disconnects.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_box_open_spends_box_and_key_and_mails_the_prize_once(pool: PgPool) {
    let owner = create_account(&pool, "BoxPlayer", 0, 0x1000_0000).await;
    let account = owner.account.id;
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            box_catalog(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("box service")
        .with_box_tables(
            BoxTables::parse(
                "box 0x1a00015b 0x1a000161 0 Openned Spinning Cube\n\
                 prize 0x1a000033 800 1 0 0\n\
                 prize 0x1a000010 800 2000 0 0\n\
                 box 0x1a000208 0 0 Openned Papel Box\n\
                 prize 0x1a000033 1 1 0 0\n",
            )
            .expect("box table"),
        ),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut stream, key, _) =
        connect_retail_with_roster(&pool, address, account, "BoxPlayer").await;
    let insert = |pool: PgPool, type_id: i64, quantity: i64, tag: &'static str| async move {
        sqlx::query_scalar::<_, i64>(
            "INSERT INTO inventory_items (account_id, item_type_id, starter_key, quantity, inventory_class) \
             VALUES ($1, $2, $3, $4, 'consumable') RETURNING id",
        )
        .bind(account.get())
        .bind(type_id)
        .bind(tag)
        .bind(quantity)
        .fetch_one(&pool)
        .await
        .expect("insert")
    };
    let mails = |pool: PgPool| async move {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM mails m JOIN mail_attachments a ON a.mail_id = m.id \
             WHERE m.recipient_account_id = $1 AND m.kind = 'box' AND a.item_type_id = 436207667",
        )
        .bind(account.get())
        .fetch_one(&pool)
        .await
        .expect("mails")
    };
    let cube = 0x1a00_015b_u32.to_le_bytes();
    let cube_id = insert(pool.clone(), 436_207_963, 2, "e2e.box.cube").await;

    // No key: SuperSS's 0x0107.
    send_packet(&mut stream, key, 3, 0x00ef, &cube).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x019d, 0x0107_u32.to_le_bytes().to_vec())
    );

    let key_id = insert(pool.clone(), 436_207_964, 1, "e2e.box.key").await;
    send_packet(&mut stream, key, 4, 0x00ef, &cube).await;
    let (opcode, update) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0216);
    assert_eq!(
        &update[9..13],
        &0x1a00_0161_u32.to_le_bytes(),
        "opened cube"
    );
    let mut spent = vec![2_u8];
    spent.extend_from_slice(&cube);
    spent.extend_from_slice(&u32::try_from(cube_id).expect("id").to_le_bytes());
    spent.extend_from_slice(&1_u16.to_le_bytes());
    spent.extend_from_slice(&0x1a00_015c_u32.to_le_bytes());
    spent.extend_from_slice(&u32::try_from(key_id).expect("id").to_le_bytes());
    spent.extend_from_slice(&0_u16.to_le_bytes());
    assert_eq!(receive_packet(&mut stream, key).await, (0x00a7, spent));
    let (opcode, balances) = receive_packet(&mut stream, key).await;
    assert_eq!(
        (opcode, balances.len(), &balances[..2]),
        (0x00aa, 18, &[0, 0][..])
    );
    let mut result = 0_u32.to_le_bytes().to_vec();
    result.extend_from_slice(&cube);
    result.extend_from_slice(&0x1a00_0033_u32.to_le_bytes());
    result.extend_from_slice(&1_u32.to_le_bytes());
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x019d, result.clone())
    );
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0210);
    assert_eq!(mails(pool.clone()).await, 1);

    // The same frame again: the same answer, nothing spent or mailed twice.
    send_packet(&mut stream, key, 4, 0x00ef, &cube).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0216);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x00a7);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x00aa);
    assert_eq!(receive_packet(&mut stream, key).await, (0x019d, result));
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0210);
    assert_eq!(mails(pool.clone()).await, 1);

    // An unknown box, and a known one not owned.
    send_packet(&mut stream, key, 5, 0x00ef, &0x1234_5678_u32.to_le_bytes()).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x019d, 0x0106_u32.to_le_bytes().to_vec())
    );
    send_packet(&mut stream, key, 6, 0x00ef, &0x1a00_0208_u32.to_le_bytes()).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x019d, 0x0102_u32.to_le_bytes().to_vec())
    );

    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// Issue #18 over the encrypted wire: a workshop level-up (`0x0164`) spends its item and draws
/// the one stat still under its `ClubSetWorkShopLevelUpLimit.iff` ceiling; a cancel (`0x0166`)
/// gives the point back for the set's only recovery point, a second cancel is refused, a
/// confirm (`0x0165`) keeps it, and a confirm with nothing pending is refused.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_club_workshop_level_up_cycle(pool: PgPool) {
    const STONE: u32 = 0x1a00_0001;
    let base = std::env::temp_dir().join(format!("pangya-e2e-workshop-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("temp");
    let record = |type_id: u32, size: usize| {
        let mut record = vec![0_u8; size];
        record[0..4].copy_from_slice(&1_u32.to_le_bytes());
        record[4..8].copy_from_slice(&type_id.to_le_bytes());
        record
    };
    let mut manifest = String::from("manifest_version = 3\n\n");
    manifest += &stat_client_table(
        &base,
        "character.bin",
        "character",
        16,
        &[record(0x0400_0000, 16)],
    );
    // Slots [8, 9, 8, 3, 3] add up to 31: workshop type 0, rank 0, one recovery point.
    let mut club = record(0x1000_0000, pangya_data::CLIENT_PAK_CLUB_SET_RECORD_BYTES);
    let at = pangya_data::CLIENT_PAK_CLUB_SET_STATS_OFFSET;
    for (index, value) in [6_u16, 6, 4, 3, 3, 8, 9, 8, 3, 3].into_iter().enumerate() {
        club[at + 2 * index..at + 2 * index + 2].copy_from_slice(&value.to_le_bytes());
    }
    let workshop = pangya_data::CLIENT_PAK_CLUB_SET_WORKSHOP_OFFSET;
    club[workshop + 8..workshop + 12].copy_from_slice(&1_u32.to_le_bytes());
    manifest += &stat_client_table(
        &base,
        "club_set.bin",
        "club_set",
        pangya_data::CLIENT_PAK_CLUB_SET_RECORD_BYTES,
        &[club],
    );
    manifest += &stat_client_table(&base, "ball.bin", "ball", 16, &[record(0x1400_0000, 16)]);
    let mut consumable = record(STONE, 208);
    consumable[pangya_data::CLIENT_PRICE_OFFSET..pangya_data::CLIENT_PRICE_OFFSET + 4]
        .copy_from_slice(&100_u32.to_le_bytes());
    consumable[pangya_data::CLIENT_SHOP_FLAG_OFFSET] = pangya_data::CLIENT_SHOP_LISTED_BIT;
    manifest += &stat_client_table(&base, "item.bin", "consumable", 208, &[consumable]);
    // Only curve has room at rank 0: its ceiling is 4 against a slot of 3.
    let mut limit = vec![0_u8; pangya_data::CLIENT_CLUB_WORKSHOP_LIMIT_RECORD_BYTES];
    for (index, value) in [8_u16, 9, 8, 3, 4].into_iter().enumerate() {
        limit[8 + 2 * index..10 + 2 * index].copy_from_slice(&value.to_le_bytes());
    }
    manifest += &stat_client_table(
        &base,
        "workshop_limit.bin",
        "club_workshop_level_limit",
        pangya_data::CLIENT_CLUB_WORKSHOP_LIMIT_RECORD_BYTES,
        &[limit],
    );
    let mut prob = vec![0_u8; pangya_data::CLIENT_CLUB_WORKSHOP_PROB_RECORD_BYTES];
    for index in 0..5 {
        prob[4 + 4 * index..8 + 4 * index].copy_from_slice(&100_u32.to_le_bytes());
    }
    manifest += &stat_client_table(
        &base,
        "workshop_prob.bin",
        "club_workshop_level_prob",
        pangya_data::CLIENT_CLUB_WORKSHOP_PROB_RECORD_BYTES,
        &[prob],
    );
    std::fs::write(base.join("manifest.toml"), manifest).expect("manifest");
    let catalog =
        Catalog::load(&base, std::path::Path::new("manifest.toml")).expect("workshop catalog");
    std::fs::remove_dir_all(&base).expect("cleanup");

    let golfer = create_account(&pool, "RWorkshop", 1, 0x1000_0000).await;
    let account_id = golfer.account.id;
    let club_id: i64 = sqlx::query_scalar(
        "SELECT id FROM inventory_items WHERE account_id = $1 AND item_type_id = 268435456",
    )
    .bind(account_id.get())
    .fetch_one(&pool)
    .await
    .expect("club row");
    let stone_id: i64 = sqlx::query_scalar(
        "INSERT INTO inventory_items \
         (account_id, item_type_id, starter_key, quantity, inventory_class) \
         VALUES ($1, $2, 'stone.workshop', 3, 'consumable') RETURNING id",
    )
    .bind(account_id.get())
    .bind(i64::from(STONE))
    .fetch_one(&pool)
    .await
    .expect("stones");
    let wire_id = u32::try_from(club_id).expect("club id");
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            catalog,
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("workshop service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut stream, key, _) = retail_login_frames(&pool, address, account_id, "RWorkshop").await;
    let mut level_up = STONE.to_le_bytes().to_vec();
    level_up.extend_from_slice(&1_u16.to_le_bytes());
    level_up.extend_from_slice(&wire_id.to_le_bytes());
    let words = |values: &[u32]| -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    };
    // The 0xCC entry's workshop block: c[5], mastery, level, rank, recovery.
    let workshop_block = |entry: &[u8]| -> (Vec<u16>, u32) {
        assert_eq!(entry.len(), 8 + 1 + 72);
        assert_eq!(entry[8], 0xCC);
        assert_eq!(le_u32_at(entry, 13), wire_id);
        let block = &entry[8 + 1 + 4 + 4 + 4 + 12 + 25..];
        let stats = (0..5)
            .map(|index| u16::from_le_bytes([block[2 * index], block[2 * index + 1]]))
            .collect();
        (stats, le_u32_at(block, 19))
    };

    send_packet(&mut stream, key, 3, 0x0164, &level_up).await;
    let (opcode, spent) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0216);
    assert_eq!((spent[8], le_u32_at(&spent, 9)), (0x02, STONE));
    assert_eq!(
        (
            le_u32_at(&spent, 13),
            le_u32_at(&spent, 21),
            le_u32_at(&spent, 25)
        ),
        (u32::try_from(stone_id).expect("id"), 3, 2),
        "one of three stones spent"
    );
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x023d, words(&[0, 4]))
    );

    send_packet(&mut stream, key, 4, 0x0166, &[]).await;
    let (opcode, status) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0216);
    assert_eq!(workshop_block(&status), (vec![0, 0, 0, 0, 0], 1));
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x023f, words(&[0, wire_id]))
    );

    send_packet(&mut stream, key, 5, 0x0164, &level_up).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0216);
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x023d, words(&[0, 4]))
    );
    // The one recovery point is spent.
    send_packet(&mut stream, key, 6, 0x0166, &[]).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x023f, words(&[0x0530_0250]))
    );
    send_packet(&mut stream, key, 7, 0x0165, &[]).await;
    let (opcode, status) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0216);
    assert_eq!(workshop_block(&status), (vec![0, 0, 0, 0, 1], 1));
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x023e, words(&[0, 4, wire_id]))
    );
    send_packet(&mut stream, key, 8, 0x0165, &[]).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x023e, words(&[0x0530_0300]))
    );
    // Curve is at its ceiling now: no stat has room, so nothing is spent.
    send_packet(&mut stream, key, 9, 0x0164, &level_up).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x023d, words(&[0x0530_0200]))
    );
    drop(stream);

    let (stats, recovery, stones): (Vec<i16>, i32, i64) = sqlx::query_as(
        "SELECT p.workshop_stats, p.workshop_recovery, i.quantity FROM club_set_progress p \
         JOIN inventory_items i ON i.account_id = p.account_id AND i.id = $2 \
         WHERE p.inventory_item_id = $1",
    )
    .bind(club_id)
    .bind(stone_id)
    .fetch_one(&pool)
    .await
    .expect("state");
    assert_eq!((stats, recovery, stones), (vec![0, 0, 0, 0, 1], 1, 1));
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// Issue #18 over the encrypted wire: a rank-up (`0x0167`) spends the set's mastery on rank 1
/// and one accuracy point, answered by the set's workshop entry in `0x0216` and
/// `0x0240 {0, stat, club}`; a second rank-up the mastery cannot pay is refused; and transform
/// answers with nothing offered are refused with SuperSS-Dev's codes.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_club_workshop_rank_up(pool: PgPool) {
    let base = std::env::temp_dir().join(format!("pangya-e2e-rank-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("temp");
    let record = |type_id: u32, size: usize| {
        let mut record = vec![0_u8; size];
        record[0..4].copy_from_slice(&1_u32.to_le_bytes());
        record[4..8].copy_from_slice(&type_id.to_le_bytes());
        record
    };
    let mut manifest = String::from("manifest_version = 3\n\n");
    manifest += &stat_client_table(
        &base,
        "character.bin",
        "character",
        16,
        &[record(0x0400_0000, 16)],
    );
    // Slots [8, 12, 7, 3, 4] add up to 34: workshop type 0 at rank 0, never transforming.
    let mut club = record(0x1000_0000, pangya_data::CLIENT_PAK_CLUB_SET_RECORD_BYTES);
    let at = pangya_data::CLIENT_PAK_CLUB_SET_STATS_OFFSET;
    for (index, value) in [6_u16, 6, 4, 3, 3, 8, 12, 7, 3, 4].into_iter().enumerate() {
        club[at + 2 * index..at + 2 * index + 2].copy_from_slice(&value.to_le_bytes());
    }
    manifest += &stat_client_table(
        &base,
        "club_set.bin",
        "club_set",
        pangya_data::CLIENT_PAK_CLUB_SET_RECORD_BYTES,
        &[club],
    );
    manifest += &stat_client_table(&base, "ball.bin", "ball", 16, &[record(0x1400_0000, 16)]);
    let mut consumable = record(0x1a00_0001, 208);
    consumable[pangya_data::CLIENT_PRICE_OFFSET..pangya_data::CLIENT_PRICE_OFFSET + 4]
        .copy_from_slice(&100_u32.to_le_bytes());
    consumable[pangya_data::CLIENT_SHOP_FLAG_OFFSET] = pangya_data::CLIENT_SHOP_LISTED_BIT;
    manifest += &stat_client_table(&base, "item.bin", "consumable", 208, &[consumable]);
    // Rank 1 lets accuracy reach 8.
    let mut limit = vec![0_u8; pangya_data::CLIENT_CLUB_WORKSHOP_LIMIT_RECORD_BYTES];
    limit[4..8].copy_from_slice(&1_u32.to_le_bytes());
    for (index, value) in [14_u16, 12, 8, 5, 5].into_iter().enumerate() {
        limit[8 + 2 * index..10 + 2 * index].copy_from_slice(&value.to_le_bytes());
    }
    manifest += &stat_client_table(
        &base,
        "workshop_limit.bin",
        "club_workshop_level_limit",
        pangya_data::CLIENT_CLUB_WORKSHOP_LIMIT_RECORD_BYTES,
        &[limit],
    );
    let mut costs = vec![0_u8; pangya_data::CLIENT_CLUB_WORKSHOP_RANK_EXP_RECORD_BYTES];
    for (index, value) in [0_u32, 1_200, 5_300, 17_600, 35_000, 90_000]
        .into_iter()
        .enumerate()
    {
        costs[4 + 4 * index..8 + 4 * index].copy_from_slice(&value.to_le_bytes());
    }
    manifest += &stat_client_table(
        &base,
        "workshop_rank.bin",
        "club_workshop_rank_exp",
        pangya_data::CLIENT_CLUB_WORKSHOP_RANK_EXP_RECORD_BYTES,
        &[costs],
    );
    std::fs::write(base.join("manifest.toml"), manifest).expect("manifest");
    let catalog =
        Catalog::load(&base, std::path::Path::new("manifest.toml")).expect("rank catalog");
    std::fs::remove_dir_all(&base).expect("cleanup");

    let golfer = create_account(&pool, "RRankSmith", 1, 0x1000_0000).await;
    let account_id = golfer.account.id;
    let club_id: i64 = sqlx::query_scalar(
        "SELECT id FROM inventory_items WHERE account_id = $1 AND item_type_id = 268435456",
    )
    .bind(account_id.get())
    .fetch_one(&pool)
    .await
    .expect("club row");
    sqlx::query(
        "INSERT INTO club_set_progress (inventory_item_id, account_id, workshop_mastery) \
         VALUES ($1, $2, 1500)",
    )
    .bind(club_id)
    .bind(account_id.get())
    .execute(&pool)
    .await
    .expect("mastery");
    let wire_id = u32::try_from(club_id).expect("club id");
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            catalog,
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("rank service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut stream, key, _) = retail_login_frames(&pool, address, account_id, "RRankSmith").await;
    let words = |values: &[u32]| -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    };
    let mut rank_up = 0_u32.to_le_bytes().to_vec();
    rank_up.extend_from_slice(&0_u16.to_le_bytes());
    rank_up.extend_from_slice(&wire_id.to_le_bytes());

    send_packet(&mut stream, key, 3, 0x0167, &rank_up).await;
    let (opcode, status) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0216);
    assert_eq!(
        (le_u32_at(&status, 4), status[8]),
        (1, 0xCC),
        "the set alone"
    );
    let block = &status[8 + 1 + 4 + 4 + 4 + 12 + 25..];
    assert_eq!(
        (
            u16::from_le_bytes([block[4], block[5]]),
            le_u32_at(block, 10),
            le_u32_at(block, 15)
        ),
        (1, 300, 1),
        "one accuracy point, 300 mastery left, rank 1"
    );
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0240, words(&[0, 2, wire_id]))
    );
    send_packet(&mut stream, key, 4, 0x0167, &rank_up).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0240, words(&[0x0530_0350]))
    );
    send_packet(&mut stream, key, 5, 0x0168, &[]).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0242, words(&[0x0530_0450]))
    );
    send_packet(&mut stream, key, 6, 0x0169, &[]).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0243, words(&[0x0530_0400]))
    );
    drop(stream);
    let (stats, mastery, rank): (Vec<i16>, i32, i32) = sqlx::query_as(
        "SELECT workshop_stats, workshop_mastery, workshop_rank FROM club_set_progress \
         WHERE inventory_item_id = $1",
    )
    .bind(club_id)
    .fetch_one(&pool)
    .await
    .expect("state");
    assert_eq!((stats, mastery, rank), (vec![0, 0, 1, 0, 0], 300, 1));
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// Issue #18 over the encrypted wire: the workshop tools. Abbot Coating Spray (`0x016B`)
/// restores recovery points, then a second spray has nothing to do; a UCIM chip (`0x016C`)
/// moves 300 mastery to another set; Titan Cleansing Powder (Hard) (`0x016D`) clears the set
/// and refunds half its rank's mastery and half its bought levels' pang (`0x00c8`).
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_club_workshop_tools(pool: PgPool) {
    const SPRAY: u32 = 0x1a00_0210;
    const CHIP: u32 = 0x1a00_0211;
    const POWDER: u32 = 0x1a00_024b;
    let base = std::env::temp_dir().join(format!("pangya-e2e-tools-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("temp");
    let record = |type_id: u32, size: usize| {
        let mut record = vec![0_u8; size];
        record[0..4].copy_from_slice(&1_u32.to_le_bytes());
        record[4..8].copy_from_slice(&type_id.to_le_bytes());
        record
    };
    let mut manifest = String::from("manifest_version = 3\n\n");
    manifest += &stat_client_table(
        &base,
        "character.bin",
        "character",
        16,
        &[record(0x0400_0000, 16)],
    );
    // Two sets with slots adding to 34 (rank 0), workshop type 0.
    let club = |type_id: u32| {
        let mut club = record(type_id, pangya_data::CLIENT_PAK_CLUB_SET_RECORD_BYTES);
        let at = pangya_data::CLIENT_PAK_CLUB_SET_STATS_OFFSET;
        for (index, value) in [6_u16, 6, 4, 3, 3, 8, 12, 7, 3, 4].into_iter().enumerate() {
            club[at + 2 * index..at + 2 * index + 2].copy_from_slice(&value.to_le_bytes());
        }
        club
    };
    manifest += &stat_client_table(
        &base,
        "club_set.bin",
        "club_set",
        pangya_data::CLIENT_PAK_CLUB_SET_RECORD_BYTES,
        &[club(0x1000_0000), club(0x1000_0001)],
    );
    manifest += &stat_client_table(&base, "ball.bin", "ball", 16, &[record(0x1400_0000, 16)]);
    let item = |type_id: u32| {
        let mut item = record(type_id, 208);
        item[pangya_data::CLIENT_PRICE_OFFSET..pangya_data::CLIENT_PRICE_OFFSET + 4]
            .copy_from_slice(&100_u32.to_le_bytes());
        item[pangya_data::CLIENT_SHOP_FLAG_OFFSET] = pangya_data::CLIENT_SHOP_LISTED_BIT;
        item
    };
    manifest += &stat_client_table(
        &base,
        "item.bin",
        "consumable",
        208,
        &[item(SPRAY), item(CHIP), item(POWDER)],
    );
    let mut costs = vec![0_u8; pangya_data::CLIENT_CLUB_WORKSHOP_RANK_EXP_RECORD_BYTES];
    for (index, value) in [0_u32, 1_200, 5_300, 17_600, 35_000, 90_000]
        .into_iter()
        .enumerate()
    {
        costs[4 + 4 * index..8 + 4 * index].copy_from_slice(&value.to_le_bytes());
    }
    manifest += &stat_client_table(
        &base,
        "workshop_rank.bin",
        "club_workshop_rank_exp",
        pangya_data::CLIENT_CLUB_WORKSHOP_RANK_EXP_RECORD_BYTES,
        &[costs],
    );
    let enchant = |type_id: u32, pang: u64| {
        let mut row = record(type_id, 16);
        row[8..16].copy_from_slice(&pang.to_le_bytes());
        row
    };
    manifest += &stat_client_table(
        &base,
        "enchant.bin",
        "enchant",
        16,
        &[enchant(0x3400_0000, 2_100), enchant(0x3400_0001, 2_300)],
    );
    std::fs::write(base.join("manifest.toml"), manifest).expect("manifest");
    let catalog =
        Catalog::load(&base, std::path::Path::new("manifest.toml")).expect("tools catalog");
    std::fs::remove_dir_all(&base).expect("cleanup");

    let golfer = create_account(&pool, "RToolSmith", 1, 0x1000_0000).await;
    let account_id = golfer.account.id;
    let insert = |type_id: u32, key: &'static str, quantity: i64, class: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "INSERT INTO inventory_items \
                 (account_id, item_type_id, starter_key, quantity, inventory_class) \
                 VALUES ($1, $2, $3, $4, $5) RETURNING id",
            )
            .bind(account_id.get())
            .bind(i64::from(type_id))
            .bind(key)
            .bind(quantity)
            .bind(class)
            .fetch_one(&pool)
            .await
            .expect("row")
        }
    };
    let from: i64 = sqlx::query_scalar(
        "SELECT id FROM inventory_items WHERE account_id = $1 AND item_type_id = 268435456",
    )
    .bind(account_id.get())
    .fetch_one(&pool)
    .await
    .expect("club row");
    let to = insert(0x1000_0001, "tools.to", 1, "club_set").await;
    for (type_id, key) in [
        (SPRAY, "tools.spray"),
        (CHIP, "tools.chip"),
        (POWDER, "tools.powder"),
    ] {
        insert(type_id, key, 2, "consumable").await;
    }
    // Two bought power levels, two workshop points (rank 1), 450 mastery, two recovery spent.
    sqlx::query(
        "INSERT INTO club_set_progress \
         (inventory_item_id, account_id, stats, workshop_stats, workshop_mastery, \
          workshop_recovery, workshop_rank) \
         VALUES ($1, $2, '{2,0,0,0,0}', '{1,1,0,0,0}', 450, 2, 1)",
    )
    .bind(from)
    .bind(account_id.get())
    .execute(&pool)
    .await
    .expect("progress");
    let (from_wire, to_wire) = (
        u32::try_from(from).expect("id"),
        u32::try_from(to).expect("id"),
    );
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            catalog,
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("tools service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut stream, key, _) = retail_login_frames(&pool, address, account_id, "RToolSmith").await;
    let words = |values: &[u32]| -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    };
    let pang_before: i64 = sqlx::query_scalar("SELECT pang FROM profiles WHERE account_id = $1")
        .bind(account_id.get())
        .fetch_one(&pool)
        .await
        .expect("pang");

    send_packet(&mut stream, key, 3, 0x016b, &words(&[SPRAY, from_wire])).await;
    let (opcode, update) = receive_packet(&mut stream, key).await;
    assert_eq!(
        (opcode, le_u32_at(&update, 4)),
        (0x0216, 2),
        "the spray, then the set"
    );
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0246, words(&[0]))
    );
    send_packet(&mut stream, key, 4, 0x016b, &words(&[SPRAY, from_wire])).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0246, words(&[0x0530_0150])),
        "nothing left to recover"
    );

    send_packet(
        &mut stream,
        key,
        5,
        0x016c,
        &words(&[CHIP, from_wire, to_wire, 1]),
    )
    .await;
    let (opcode, update) = receive_packet(&mut stream, key).await;
    assert_eq!(
        (opcode, le_u32_at(&update, 4)),
        (0x0216, 3),
        "the chip, then both sets"
    );
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0245, words(&[0]))
    );

    send_packet(&mut stream, key, 6, 0x016d, &words(&[POWDER, from_wire])).await;
    let (opcode, refund) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x00c8);
    assert_eq!(
        u64::from_le_bytes(refund[8..16].try_into().expect("u64")),
        2_200,
        "half of 2,100 + 2,300"
    );
    let (opcode, update) = receive_packet(&mut stream, key).await;
    assert_eq!(
        (opcode, le_u32_at(&update, 4)),
        (0x0216, 3),
        "powder, workshop, stats"
    );
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0247, words(&[0, 0x1000_0000, from_wire]))
    );
    drop(stream);

    let (stats, points, mastery, to_mastery, pang): (Vec<i16>, Vec<i16>, i32, i32, i64) =
        sqlx::query_as(
            "SELECT f.stats, f.workshop_stats, f.workshop_mastery, t.workshop_mastery, \
                    (SELECT pang FROM profiles WHERE account_id = f.account_id) \
             FROM club_set_progress f, club_set_progress t \
             WHERE f.inventory_item_id = $1 AND t.inventory_item_id = $2",
        )
        .bind(from)
        .bind(to)
        .fetch_one(&pool)
        .await
        .expect("state");
    assert_eq!(
        (stats, points, mastery, to_mastery, pang),
        (vec![0; 5], vec![0; 5], 150 + 600, 300, pang_before + 2_200)
    );
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// Issue #25: equipment effect activations in a two-player match. A worn, owned wing (`0x0138`)
/// and earcuff (`0x0171`) and the paws (`0x015C`) are announced to both players by account uid
/// (`0x0203`, `0x024C`, `0x0236`); an unworn wing is dropped in silence; an unworn glove
/// (`0x0180`) and an unowned ring (`0x015D`) are refused to the sender alone; and a cut-in (`0x00E5`)
/// or Japan-only ring (`0x0196`) leaves the session alive.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_equipment_effects_relay_what_is_worn(pool: PgPool) {
    const WING: u32 = 0x0800_7001;
    const EARCUFF: u32 = 0x0800_7002;
    let mut pair = retail_two_player_match(&pool, "Fx", true).await;
    let (host_account, character): (i64, i64) = sqlx::query_as(
        "SELECT a.id, p.selected_character_id FROM accounts a \
         JOIN profiles p ON p.account_id = a.id WHERE a.username_display = 'FxHost'",
    )
    .fetch_one(&pool)
    .await
    .expect("host");
    for (slot, type_id) in [(5_i16, WING), (6, EARCUFF)] {
        let item: i64 = sqlx::query_scalar(
            "INSERT INTO inventory_items \
             (account_id, item_type_id, starter_key, quantity, inventory_class) \
             VALUES ($1, $2, $3, 1, 'character_part') RETURNING id",
        )
        .bind(host_account)
        .bind(i64::from(type_id))
        .bind(format!("fx.part.{slot}"))
        .fetch_one(&pool)
        .await
        .expect("part");
        sqlx::query(
            "INSERT INTO character_part_slots \
             (account_id, character_id, slot_index, inventory_item_id, item_type_id) \
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(host_account)
        .bind(character)
        .bind(slot)
        .bind(item)
        .bind(i64::from(type_id))
        .execute(&pool)
        .await
        .expect("worn");
    }
    let uid = u32::try_from(host_account).expect("uid");
    let words = |values: &[u32]| -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    };

    send_packet(
        &mut pair.host,
        pair.host_key,
        6,
        0x0138,
        &WING.to_le_bytes(),
    )
    .await;
    send_packet(&mut pair.host, pair.host_key, 7, 0x015c, &[]).await;
    let mut earcuff = EARCUFF.to_le_bytes().to_vec();
    earcuff.push(1);
    earcuff.extend_from_slice(&0.75_f32.to_le_bytes());
    send_packet(&mut pair.host, pair.host_key, 8, 0x0171, &earcuff).await;
    let mut announced = words(&[0, EARCUFF, uid]);
    announced.push(1);
    announced.extend_from_slice(&0.75_f32.to_le_bytes());
    let expected = vec![
        (0x0203, words(&[uid, WING])),
        (0x0236, words(&[uid])),
        (0x024c, announced),
    ];
    for (stream, key, who) in [
        (&mut pair.host, pair.host_key, "host"),
        (&mut pair.guest, pair.guest_key, "guest"),
    ] {
        let frames = receive_frames(stream, key, expected.len()).await;
        assert_eq!(frames, expected, "{who} sees each worn effect once");
    }

    // An unworn wing is dropped; an unworn glove and a ring are refused to the host alone.
    send_packet(
        &mut pair.host,
        pair.host_key,
        9,
        0x0138,
        &0x0800_7003_u32.to_le_bytes(),
    )
    .await;
    send_packet(
        &mut pair.host,
        pair.host_key,
        10,
        0x0180,
        &0x0800_7004_u32.to_le_bytes(),
    )
    .await;
    let mut ring = 0x7000_0001_u32.to_le_bytes().to_vec();
    ring.extend_from_slice(&5_u32.to_le_bytes());
    ring.push(1);
    send_packet(&mut pair.host, pair.host_key, 11, 0x015d, &ring).await;
    // A cut-in naming another player is refused; a Japan-only ring is not answered; neither
    // ends the session.
    send_packet(&mut pair.host, pair.host_key, 12, 0x00e5, &[0; 15]).await;
    send_packet(&mut pair.host, pair.host_key, 13, 0x0196, &[0; 4]).await;
    send_packet(&mut pair.host, pair.host_key, 14, 0x015c, &[]).await;
    assert_eq!(
        receive_frames(&mut pair.host, pair.host_key, 4).await,
        vec![
            (0x0265, words(&[0x0037_0000])),
            (0x0237, words(&[0x0033_0000])),
            (0x018d, vec![0, 1, 0]),
            (0x0236, words(&[uid])),
        ]
    );
    assert_eq!(
        receive_frames(&mut pair.guest, pair.guest_key, 1).await,
        vec![(0x0236, words(&[uid]))],
        "the guest sees only the paws"
    );
    drop(pair.host);
    drop(pair.guest);
    pair.shutdown.cancel();
    assert!(pair.task.await.expect("join").is_ok());
}

/// Issue #25: cut-ins. Over a catalog that carries `CutinInfomation.iff`, an owned cut-in skin
/// (`0x00E5`, `active = 0`) and the cut-in the host's character wears (`active = 1`, matched by
/// the shot condition) are both announced to both players with their layers (`0x018D`); a
/// cut-in skin the host does not own is refused to the host alone.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_cut_ins_play_what_is_owned_or_worn(pool: PgPool) {
    const OWNED: u32 = 0x3940_0000;
    const WORN: u32 = 0x3940_0001;
    const UNOWNED: u32 = 0x3940_0002;
    let base = std::env::temp_dir().join(format!("pangya-e2e-cutin-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("temp");
    let record = |type_id: u32, size: usize| {
        let mut record = vec![0_u8; size];
        record[0..4].copy_from_slice(&1_u32.to_le_bytes());
        record[4..8].copy_from_slice(&type_id.to_le_bytes());
        record
    };
    let mut manifest = String::from("manifest_version = 3\n\n");
    manifest += &stat_client_table(
        &base,
        "character.bin",
        "character",
        16,
        &[record(0x0400_0000, 16)],
    );
    // The starter club needs a priced-width row so the inventory can project it.
    manifest += &stat_client_table(
        &base,
        "club_set.bin",
        "club_set",
        pangya_data::CLIENT_PAK_CLUB_SET_RECORD_BYTES,
        &[record(
            0x1000_0000,
            pangya_data::CLIENT_PAK_CLUB_SET_RECORD_BYTES,
        )],
    );
    manifest += &stat_client_table(&base, "ball.bin", "ball", 16, &[record(0x1400_0000, 16)]);
    let mut consumable = record(0x1a00_0001, 208);
    consumable[pangya_data::CLIENT_PRICE_OFFSET..pangya_data::CLIENT_PRICE_OFFSET + 4]
        .copy_from_slice(&100_u32.to_le_bytes());
    consumable[pangya_data::CLIENT_SHOP_FLAG_OFFSET] = pangya_data::CLIENT_SHOP_LISTED_BIT;
    manifest += &stat_client_table(&base, "item.bin", "consumable", 208, &[consumable]);
    manifest += &stat_client_table(
        &base,
        "skin.bin",
        "skin",
        208,
        &[record(OWNED, 208), record(WORN, 208), record(UNOWNED, 208)],
    );
    // A client Course.iff row proves the course exists; its par is declared, as on homelab.
    manifest += &stat_client_table(
        &base,
        "course.bin",
        "course",
        16,
        &[record(0x2800_0007, 16)],
    );
    // One cut-in per skin: condition 1 (power shot) except the worn one's 2, sector 1, one
    // named layer, duration 6.
    let cut_in = |type_id: u32, condition: u32, sprite: &[u8]| {
        let mut row = vec![0_u8; pangya_data::CLIENT_CUT_IN_RECORD_BYTES];
        row[4..8].copy_from_slice(&type_id.to_le_bytes());
        row[16..20].copy_from_slice(&condition.to_le_bytes());
        row[20..24].copy_from_slice(&1_u32.to_le_bytes());
        row[28..28 + sprite.len()].copy_from_slice(sprite);
        row[204..208].copy_from_slice(&6_u32.to_le_bytes());
        row
    };
    manifest += &stat_client_table(
        &base,
        "cut_in.bin",
        "cut_in_information",
        pangya_data::CLIENT_CUT_IN_RECORD_BYTES,
        &[
            cut_in(OWNED, 1, b"Layer_Nuri01.PNG"),
            cut_in(WORN, 2, b"Layer_hana01.PNG"),
            cut_in(UNOWNED, 1, b"Layer_Cecil01.PNG"),
        ],
    );
    std::fs::write(base.join("manifest.toml"), manifest).expect("manifest");
    let catalog =
        Catalog::load(&base, std::path::Path::new("manifest.toml")).expect("cut-in catalog");
    std::fs::remove_dir_all(&base).expect("cleanup");
    let course = catalog
        .declared_course_plan(CourseId::new(0x2800_0007).expect("course"), 1, 0, 3)
        .expect("one-hole course");
    let mut pair = retail_two_player_match_with(&pool, "Cut", true, catalog, course).await;

    let (host_account, character): (i64, i64) = sqlx::query_as(
        "SELECT a.id, p.selected_character_id FROM accounts a \
         JOIN profiles p ON p.account_id = a.id WHERE a.username_display = 'CutHost'",
    )
    .fetch_one(&pool)
    .await
    .expect("host");
    let mut ids = Vec::new();
    for (type_id, key) in [(OWNED, "cut.owned"), (WORN, "cut.worn")] {
        ids.push(
            sqlx::query_scalar::<_, i64>(
                "INSERT INTO inventory_items \
                 (account_id, item_type_id, starter_key, quantity, inventory_class) \
                 VALUES ($1, $2, $3, 1, 'skin') RETURNING id",
            )
            .bind(host_account)
            .bind(i64::from(type_id))
            .bind(key)
            .fetch_one(&pool)
            .await
            .expect("skin"),
        );
    }
    // The character wears the second skin in its first cut-in slot.
    let mut worn = u32::try_from(ids[1]).expect("id").to_le_bytes().to_vec();
    worn.extend_from_slice(&[0; 12]);
    sqlx::query(
        "INSERT INTO player_equipment_slots \
         (account_id, slot_family, slot_index, inventory_item_id, item_type_id, character_id, \
          cut_in_opaque) VALUES ($1, 'cut_in', 0, NULL, 0, $2, $3)",
    )
    .bind(host_account)
    .bind(character)
    .bind(worn)
    .execute(&pool)
    .await
    .expect("worn cut-in");
    let uid = u32::try_from(host_account).expect("uid");
    let request = |condition: u32, type_id: u32, active: u8| {
        let mut body = uid.to_le_bytes().to_vec();
        body.extend_from_slice(&condition.to_le_bytes());
        body.extend_from_slice(&0_u16.to_le_bytes());
        body.extend_from_slice(&type_id.to_le_bytes());
        body.push(active);
        body
    };
    let played = |type_id: u32, condition: u32, sprite: &[u8]| {
        let mut body = vec![1];
        for value in [type_id, 1, condition, 0, 0, 0, 0, 6] {
            body.extend_from_slice(&value.to_le_bytes());
        }
        let mut first = [0_u8; 40];
        first[..sprite.len()].copy_from_slice(sprite);
        body.extend_from_slice(&first);
        body.extend_from_slice(&[0; 120]);
        (0x018d, body)
    };

    send_packet(
        &mut pair.host,
        pair.host_key,
        6,
        0x00e5,
        &request(1, OWNED, 0),
    )
    .await;
    send_packet(
        &mut pair.host,
        pair.host_key,
        7,
        0x00e5,
        &request(2, 0x0400_0000, 1),
    )
    .await;
    let expected = vec![
        played(OWNED, 1, b"Layer_Nuri01.PNG"),
        played(WORN, 2, b"Layer_hana01.PNG"),
    ];
    for (stream, key, who) in [
        (&mut pair.host, pair.host_key, "host"),
        (&mut pair.guest, pair.guest_key, "guest"),
    ] {
        let frames = receive_frames(stream, key, expected.len()).await;
        assert_eq!(frames, expected, "{who} sees both cut-ins");
    }
    send_packet(
        &mut pair.host,
        pair.host_key,
        8,
        0x00e5,
        &request(1, UNOWNED, 0),
    )
    .await;
    assert_eq!(
        receive_frames(&mut pair.host, pair.host_key, 1).await,
        vec![(0x018d, vec![0, 1, 0])]
    );
    assert!(
        drain_frames(&mut pair.guest, pair.guest_key, Duration::from_millis(500))
            .await
            .is_empty(),
        "the guest sees no refusal"
    );
    drop(pair.host);
    drop(pair.guest);
    pair.shutdown.cancel();
    assert!(pair.task.await.expect("join").is_ok());
}

/// Issue #17 over the encrypted wire: mastery slot unlocks (`0x0187`) from
/// `CharacterMastery.iff`. The first step needs two of an item: one is refused, three unlock it
/// (`0x0216` with the spent row and the character's `0xCD` mastery entry, then `0x026E {0}`);
/// the second step also needs an uncleared achievement objective and is refused.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_mastery_slots_unlock_from_the_catalog(pool: PgPool) {
    const TICKET: u32 = 0x1a00_02a6;
    let base = std::env::temp_dir().join(format!("pangya-e2e-mastery-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("temp");
    let record = |type_id: u32, size: usize| {
        let mut record = vec![0_u8; size];
        record[0..4].copy_from_slice(&1_u32.to_le_bytes());
        record[4..8].copy_from_slice(&type_id.to_le_bytes());
        record
    };
    let priced = |type_id: u32| {
        let mut row = record(type_id, 208);
        row[pangya_data::CLIENT_PRICE_OFFSET..pangya_data::CLIENT_PRICE_OFFSET + 4]
            .copy_from_slice(&100_u32.to_le_bytes());
        row[pangya_data::CLIENT_SHOP_FLAG_OFFSET] = pangya_data::CLIENT_SHOP_LISTED_BIT;
        row
    };
    let mut manifest = String::from("manifest_version = 3\n\n");
    manifest += &stat_client_table(
        &base,
        "character.bin",
        "character",
        16,
        &[record(0x0400_0000, 16)],
    );
    manifest += &stat_client_table(
        &base,
        "club_set.bin",
        "club_set",
        pangya_data::CLIENT_PAK_CLUB_SET_RECORD_BYTES,
        &[record(
            0x1000_0000,
            pangya_data::CLIENT_PAK_CLUB_SET_RECORD_BYTES,
        )],
    );
    manifest += &stat_client_table(&base, "ball.bin", "ball", 16, &[record(0x1400_0000, 16)]);
    manifest += &stat_client_table(
        &base,
        "item.bin",
        "consumable",
        208,
        &[priced(0x1a00_0001), priced(TICKET)],
    );
    let step = |seq: u32, level: u32, conditions: &[(u32, u32)]| {
        let mut row = vec![0_u8; pangya_data::CLIENT_CHARACTER_MASTERY_RECORD_BYTES];
        for (at, value) in [(4, 0x0400_0000_u32), (8, seq), (12, 1), (16, level)] {
            row[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        for (index, (type_id, quantity)) in conditions.iter().enumerate() {
            row[20 + 4 * index..24 + 4 * index].copy_from_slice(&type_id.to_le_bytes());
            row[40 + 4 * index..44 + 4 * index].copy_from_slice(&quantity.to_le_bytes());
        }
        row
    };
    manifest += &stat_client_table(
        &base,
        "mastery.bin",
        "character_mastery",
        pangya_data::CLIENT_CHARACTER_MASTERY_RECORD_BYTES,
        &[
            step(1, 0, &[(TICKET, 2)]),
            step(2, 0, &[(TICKET, 1), (0x7480_0330, 1)]),
        ],
    );
    std::fs::write(base.join("manifest.toml"), manifest).expect("manifest");
    let catalog =
        Catalog::load(&base, std::path::Path::new("manifest.toml")).expect("mastery catalog");
    std::fs::remove_dir_all(&base).expect("cleanup");

    let golfer = create_account(&pool, "RMastery", 1, 0x1000_0000).await;
    let account_id = golfer.account.id;
    let character: i64 =
        sqlx::query_scalar("SELECT selected_character_id FROM profiles WHERE account_id = $1")
            .bind(account_id.get())
            .fetch_one(&pool)
            .await
            .expect("character");
    let ticket: i64 = sqlx::query_scalar(
        "INSERT INTO inventory_items \
         (account_id, item_type_id, starter_key, quantity, inventory_class) \
         VALUES ($1, $2, 'mastery.tickets', 1, 'consumable') RETURNING id",
    )
    .bind(account_id.get())
    .bind(i64::from(TICKET))
    .fetch_one(&pool)
    .await
    .expect("tickets");
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            catalog,
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("mastery service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut stream, key, _) = retail_login_frames(&pool, address, account_id, "RMastery").await;
    let character_wire = u32::try_from(character).expect("id");
    let mut expand = 0x0400_0000_u32.to_le_bytes().to_vec();
    expand.extend_from_slice(&character_wire.to_le_bytes());
    let refused = (0x026e, 0x0520_0650_u32.to_le_bytes().to_vec());

    send_packet(&mut stream, key, 3, 0x0187, &expand).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        refused,
        "one ticket of two"
    );
    sqlx::query("UPDATE inventory_items SET quantity = 3 WHERE id = $1")
        .bind(ticket)
        .execute(&pool)
        .await
        .expect("more tickets");
    send_packet(&mut stream, key, 4, 0x0187, &expand).await;
    let (opcode, update) = receive_packet(&mut stream, key).await;
    assert_eq!((opcode, le_u32_at(&update, 4)), (0x0216, 2));
    assert_eq!(
        (
            update[8],
            le_u32_at(&update, 9),
            le_u32_at(&update, 21),
            le_u32_at(&update, 25)
        ),
        (0x02, TICKET, 3, 1),
        "two tickets spent"
    );
    let mastery_entry = &update[8 + 50..];
    assert_eq!(
        (
            mastery_entry[0],
            le_u32_at(mastery_entry, 1),
            le_u32_at(mastery_entry, 1 + 4 + 4 + 16 + 25)
        ),
        (0xCD, 0x0400_0000, 1)
    );
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x026e, 0_u32.to_le_bytes().to_vec())
    );
    send_packet(&mut stream, key, 5, 0x0187, &expand).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        refused,
        "the second step's objective is not cleared"
    );
    drop(stream);
    let mastery: i32 = sqlx::query_scalar("SELECT mastery FROM characters WHERE id = $1")
        .bind(character)
        .fetch_one(&pool)
        .await
        .expect("mastery");
    assert_eq!(mastery, 1);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// Issue #20 over the encrypted wire: the legacy Tiki shop. It opens (`0x01E7`) and reports a
/// zero balance (`0x01E8`); a purchase without points is refused (`0x01EA {1}`); a hat with a Tiki
/// block is handed in for its three points (`0x0216` then `0x01E9 {0, 3}`); and those points buy
/// one `PointShop.iff` lot of five consumables (`0x0216` then `0x01EA {0, 0}`).
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_legacy_tiki_shop_trades_both_ways(pool: PgPool) {
    const HAT: u32 = 0x0800_0800;
    const POTION: u32 = 0x1800_002c;
    let base = std::env::temp_dir().join(format!("pangya-e2e-tiki-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("temp");
    let record = |type_id: u32, size: usize| {
        let mut record = vec![0_u8; size];
        record[0..4].copy_from_slice(&1_u32.to_le_bytes());
        record[4..8].copy_from_slice(&type_id.to_le_bytes());
        record
    };
    let priced = |type_id: u32, size: usize| {
        let mut row = record(type_id, size);
        row[pangya_data::CLIENT_PRICE_OFFSET..pangya_data::CLIENT_PRICE_OFFSET + 4]
            .copy_from_slice(&100_u32.to_le_bytes());
        row[pangya_data::CLIENT_SHOP_FLAG_OFFSET] = pangya_data::CLIENT_SHOP_LISTED_BIT;
        row
    };
    let mut manifest = String::from("manifest_version = 3\n\n");
    manifest += &stat_client_table(
        &base,
        "character.bin",
        "character",
        16,
        &[record(0x0400_0000, 16)],
    );
    manifest += &stat_client_table(
        &base,
        "club_set.bin",
        "club_set",
        pangya_data::CLIENT_PAK_CLUB_SET_RECORD_BYTES,
        &[record(
            0x1000_0000,
            pangya_data::CLIENT_PAK_CLUB_SET_RECORD_BYTES,
        )],
    );
    manifest += &stat_client_table(&base, "ball.bin", "ball", 16, &[record(0x1400_0000, 16)]);
    manifest += &stat_client_table(
        &base,
        "item.bin",
        "consumable",
        208,
        &[priced(0x1a00_0001, 208), priced(POTION, 208)],
    );
    // A hat whose Tiki block gives three points a lot: kind 1, mileage 5, Tiki pang 200.
    let mut hat = priced(HAT, pangya_data::CLIENT_PAK_PART_RECORD_BYTES);
    let tiki = pangya_data::CLIENT_TIKI_OFFSET;
    hat[tiki + 4..tiki + 8].copy_from_slice(&3_u32.to_le_bytes());
    hat[tiki + 8..tiki + 10].copy_from_slice(&5_u16.to_le_bytes());
    hat[tiki + 16..tiki + 20].copy_from_slice(&1_u32.to_le_bytes());
    hat[tiki + 20..tiki + 24].copy_from_slice(&200_u32.to_le_bytes());
    manifest += &stat_client_table(
        &base,
        "part.bin",
        "character_part",
        pangya_data::CLIENT_PAK_PART_RECORD_BYTES,
        &[hat],
    );
    let mut offer = vec![0_u8; pangya_data::CLIENT_POINT_SHOP_RECORD_BYTES];
    for (at, value) in [(0, 1_u32), (4, POTION), (8, 3), (12, 5)] {
        offer[at..at + 4].copy_from_slice(&value.to_le_bytes());
    }
    manifest += &stat_client_table(
        &base,
        "point_shop.bin",
        "point_shop",
        pangya_data::CLIENT_POINT_SHOP_RECORD_BYTES,
        &[offer],
    );
    std::fs::write(base.join("manifest.toml"), manifest).expect("manifest");
    let catalog =
        Catalog::load(&base, std::path::Path::new("manifest.toml")).expect("tiki catalog");
    std::fs::remove_dir_all(&base).expect("cleanup");

    let golfer = create_account(&pool, "RTiki", 1, 0x1000_0000).await;
    let account_id = golfer.account.id;
    let hat_id: i64 = sqlx::query_scalar(
        "INSERT INTO inventory_items \
         (account_id, item_type_id, starter_key, quantity, inventory_class) \
         VALUES ($1, $2, 'tiki.hat', 1, 'character_part') RETURNING id",
    )
    .bind(account_id.get())
    .bind(i64::from(HAT))
    .fetch_one(&pool)
    .await
    .expect("hat");
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            catalog,
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("tiki service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut stream, key, _) = retail_login_frames(&pool, address, account_id, "RTiki").await;
    let words = |values: &[u32]| -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    };
    let mut buy = vec![1];
    buy.extend_from_slice(&words(&[POTION, 1, 3]));

    send_packet(&mut stream, key, 3, 0x0126, &[]).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x01e7, words(&[0]))
    );
    send_packet(&mut stream, key, 4, 0x0127, &[]).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x01e8, words(&[0, 0]))
    );
    send_packet(&mut stream, key, 5, 0x0129, &buy).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x01ea, words(&[1]))
    );

    let mut hand_in = vec![1];
    hand_in.extend_from_slice(&words(&[HAT, u32::try_from(hat_id).expect("id"), 1, 999]));
    send_packet(&mut stream, key, 6, 0x0128, &hand_in).await;
    let (opcode, update) = receive_packet(&mut stream, key).await;
    assert_eq!(
        (opcode, le_u32_at(&update, 4), le_u32_at(&update, 9)),
        (0x0216, 1, HAT)
    );
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x01e9, words(&[0, 3]))
    );

    send_packet(&mut stream, key, 7, 0x0129, &buy).await;
    let (opcode, update) = receive_packet(&mut stream, key).await;
    assert_eq!(
        (
            opcode,
            le_u32_at(&update, 9),
            le_u32_at(&update, 21),
            le_u32_at(&update, 25)
        ),
        (0x0216, POTION, 0, 5),
        "five potions granted"
    );
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x01ea, words(&[0, 0]))
    );
    drop(stream);
    let (points, hats, potions): (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT legacy_tiki_points FROM profiles WHERE account_id = $1), \
                (SELECT count(*) FROM inventory_items WHERE account_id = $1 AND item_type_id = $2), \
                (SELECT COALESCE(sum(quantity), 0)::BIGINT FROM inventory_items \
                 WHERE account_id = $1 AND item_type_id = $3)",
    )
    .bind(account_id.get())
    .bind(i64::from(HAT))
    .bind(i64::from(POTION))
    .fetch_one(&pool)
    .await
    .expect("state");
    assert_eq!((points, hats, potions), (0, 0, 5));
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// Issue #20 over the encrypted wire: Tiki recycling (`0x018D`). Two hats worth 600 mileage
/// each cost 200 pang a line (`0x00C8`); with 500 mileage already held, the 1,700 total mints one
/// Tiki point and leaves 700 (`0x0216`: both hats, the mileage stack, the new Tiki point), and
/// the reply reports the 1,200 earned and no bonus (`0x0274`). A hat no longer owned is refused.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_tiki_recycle_mints_points_from_mileage(pool: PgPool) {
    const HAT: u32 = 0x0800_0800;
    const MILEAGE: u32 = 0x1a00_02a7;
    const TIKI: u32 = 0x1a00_02a6;
    let base = std::env::temp_dir().join(format!("pangya-e2e-recycle-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("temp");
    let record = |type_id: u32, size: usize| {
        let mut record = vec![0_u8; size];
        record[0..4].copy_from_slice(&1_u32.to_le_bytes());
        record[4..8].copy_from_slice(&type_id.to_le_bytes());
        record
    };
    let priced = |type_id: u32, size: usize| {
        let mut row = record(type_id, size);
        row[pangya_data::CLIENT_PRICE_OFFSET..pangya_data::CLIENT_PRICE_OFFSET + 4]
            .copy_from_slice(&100_u32.to_le_bytes());
        row[pangya_data::CLIENT_SHOP_FLAG_OFFSET] = pangya_data::CLIENT_SHOP_LISTED_BIT;
        row
    };
    let mut manifest = String::from("manifest_version = 3\n\n");
    manifest += &stat_client_table(
        &base,
        "character.bin",
        "character",
        16,
        &[record(0x0400_0000, 16)],
    );
    manifest += &stat_client_table(
        &base,
        "club_set.bin",
        "club_set",
        pangya_data::CLIENT_PAK_CLUB_SET_RECORD_BYTES,
        &[record(
            0x1000_0000,
            pangya_data::CLIENT_PAK_CLUB_SET_RECORD_BYTES,
        )],
    );
    manifest += &stat_client_table(&base, "ball.bin", "ball", 16, &[record(0x1400_0000, 16)]);
    manifest += &stat_client_table(
        &base,
        "item.bin",
        "consumable",
        208,
        &[
            priced(0x1a00_0001, 208),
            priced(TIKI, 208),
            priced(MILEAGE, 208),
        ],
    );
    // 600 mileage a hat, no bonus weight, Cookie kind, 200 pang a line.
    let mut hat = priced(HAT, pangya_data::CLIENT_PAK_PART_RECORD_BYTES);
    let tiki = pangya_data::CLIENT_TIKI_OFFSET;
    hat[tiki + 8..tiki + 10].copy_from_slice(&600_u16.to_le_bytes());
    hat[tiki + 16..tiki + 20].copy_from_slice(&2_u32.to_le_bytes());
    hat[tiki + 20..tiki + 24].copy_from_slice(&200_u32.to_le_bytes());
    manifest += &stat_client_table(
        &base,
        "part.bin",
        "character_part",
        pangya_data::CLIENT_PAK_PART_RECORD_BYTES,
        &[hat],
    );
    std::fs::write(base.join("manifest.toml"), manifest).expect("manifest");
    let catalog =
        Catalog::load(&base, std::path::Path::new("manifest.toml")).expect("recycle catalog");
    std::fs::remove_dir_all(&base).expect("cleanup");

    let golfer = create_account(&pool, "RRecycler", 1, 0x1000_0000).await;
    let account_id = golfer.account.id;
    sqlx::query("UPDATE profiles SET pang = 1000 WHERE account_id = $1")
        .bind(account_id.get())
        .execute(&pool)
        .await
        .expect("fund");
    let insert = |type_id: u32, key: &'static str, quantity: i64, class: &'static str| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, i64>(
                "INSERT INTO inventory_items \
                 (account_id, item_type_id, starter_key, quantity, inventory_class) \
                 VALUES ($1, $2, $3, $4, $5) RETURNING id",
            )
            .bind(account_id.get())
            .bind(i64::from(type_id))
            .bind(key)
            .bind(quantity)
            .bind(class)
            .fetch_one(&pool)
            .await
            .expect("row")
        }
    };
    let first = insert(HAT, "recycle.hat.1", 1, "character_part").await;
    let second = insert(HAT, "recycle.hat.2", 1, "character_part").await;
    insert(MILEAGE, "recycle.mileage", 500, "consumable").await;
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            catalog,
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("recycle service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut stream, key, _) = retail_login_frames(&pool, address, account_id, "RRecycler").await;
    let words = |values: &[u32]| -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    };
    let wire = |id: i64| u32::try_from(id).expect("id");
    let recycle = words(&[2, HAT, wire(first), 1, HAT, wire(second), 1]);

    send_packet(&mut stream, key, 3, 0x018d, &recycle).await;
    let (opcode, spent) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x00c8);
    assert_eq!(
        (le_u32_at(&spent, 0), le_u32_at(&spent, 8)),
        (600, 400),
        "two lines at 200 pang"
    );
    let (opcode, update) = receive_packet(&mut stream, key).await;
    assert_eq!((opcode, le_u32_at(&update, 4)), (0x0216, 4));
    let entry = |index: usize| {
        let at = 8 + 50 * index;
        (
            le_u32_at(&update, at + 1),
            le_u32_at(&update, at + 13),
            le_u32_at(&update, at + 17),
        )
    };
    assert_eq!(
        [entry(0), entry(1), entry(2), entry(3)],
        [(HAT, 1, 0), (HAT, 1, 0), (MILEAGE, 500, 700), (TIKI, 0, 1)]
    );
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0274, words(&[0, 1_200, 0]))
    );
    send_packet(
        &mut stream,
        key,
        4,
        0x018d,
        &words(&[1, HAT, wire(first), 1]),
    )
    .await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0274, words(&[0x0520_0900])),
        "that hat is gone"
    );
    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// Issue #16: the Grand Prix menu round-trips instead of dead-ending. Entering the lobby
/// answers `0x0250` with the player's average score; entering an event the catalog does not hold
/// is refused with SuperSS-Dev's code (`0x0253 {0x06700001}`); leaving a room the player
/// never entered changes nothing; leaving the lobby answers `0x0251`; and the session stays.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_grand_prix_lobby_round_trips_and_gates_rooms(pool: PgPool) {
    let player = create_account(&pool, "RGrandPrix", 1, 0x1000_0000).await;
    let service = retail_economy_service(pool.clone(), Arc::new(M2Metrics::default()));
    let (address, shutdown, task) = start_service(service).await;
    let (mut stream, key, _) =
        connect_retail_social_client(&pool, address, player.account.id, "RGrandPrix").await;
    let words = |values: &[u32]| -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    };

    send_packet(&mut stream, key, 3, 0x0176, &[]).await;
    let mut joined = words(&[0, 0, 0]);
    joined.extend_from_slice(&0.0_f32.to_le_bytes());
    assert_eq!(receive_packet(&mut stream, key).await, (0x0250, joined));
    send_packet(&mut stream, key, 4, 0x0179, &0x6c00_0001_u32.to_le_bytes()).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0253, words(&[0x0670_0001])),
        "no such event in the catalog"
    );
    let mut leave_room = vec![0];
    leave_room.extend_from_slice(&(-1_i16).to_le_bytes());
    leave_room.extend_from_slice(&[0; 16]);
    send_packet(&mut stream, key, 5, 0x017a, &leave_room).await;
    send_packet(&mut stream, key, 6, 0x0177, &[]).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0251, words(&[0])),
        "leaving a room never entered sends nothing; leaving the lobby answers"
    );
    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// Issue #25: rings. A character block (`0x0020` subtype 0) carrying an owned ring in an aux
/// slot persists it and echoes it back at block offset `0x1a4`; a block naming a ring the
/// player does not own is refused with a status-1 `0x006b` and leaves the worn rings alone.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_owned_rings_persist_in_the_aux_slots(pool: PgPool) {
    const OWNED: u32 = 0x7000_0000;
    const UNOWNED: u32 = 0x7000_0001;
    let account = create_account(&pool, "RingBearer", 0, 0x1000_0000).await;
    let account_id = account.account.id.get();
    // The catalog's real starter character, as the bulk-equipment test dresses it.
    let character_type: i64 = 0x0400_0000;
    let character_id: i64 = sqlx::query_scalar(
        "INSERT INTO characters (account_id, item_type_id, starter_key) \
         VALUES ($1, $2, 'e2e.ring.character') RETURNING id",
    )
    .bind(account_id)
    .bind(character_type)
    .fetch_one(&pool)
    .await
    .expect("character");
    let service = retail_economy_service(pool.clone(), Arc::new(M2Metrics::default()));
    let (address, shutdown, task) = start_service(service).await;
    let token = issue_token(
        &pool,
        account.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut stream, key) = connect_game_retail(address).await;
    send_typed(
        &mut stream,
        key,
        1,
        &pangya_protocol::RetailGameAuth {
            username: b"RingBearer".to_vec(),
            user_id: u32::try_from(account_id).expect("user id"),
            login_key: zeroize::Zeroizing::new(token.into_bytes()),
            client_version: pangya_protocol::US852_SERVER_VERSION.to_vec(),
            session_key: zeroize::Zeroizing::new(Vec::new()),
        },
    )
    .await;
    for _ in 0..RETAIL_BOOTSTRAP_FRAMES {
        let _ = receive_packet(&mut stream, key).await;
    }
    send_packet(&mut stream, key, 2, 4, &[1]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x004e);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x01f6);

    // Granted after the bootstrap: this synthetic catalog has no `AuxPart.iff`, and the warehouse
    // projection refuses a row it cannot classify.
    sqlx::query(
        "INSERT INTO inventory_items \
         (account_id, item_type_id, starter_key, quantity, inventory_class) \
         VALUES ($1, $2, 'e2e.ring', 1, 'aux_part')",
    )
    .bind(account_id)
    .bind(i64::from(OWNED))
    .execute(&pool)
    .await
    .expect("owned ring");
    const AUX: usize = 1 + 0x1a4;
    let mut block = vec![0_u8; 1 + 513];
    block[1..5].copy_from_slice(&u32::try_from(character_type).expect("type").to_le_bytes());
    block[5..9].copy_from_slice(&u32::try_from(character_id).expect("id").to_le_bytes());
    block[AUX + 8..AUX + 12].copy_from_slice(&OWNED.to_le_bytes());
    send_packet(&mut stream, key, 3, 0x0020, &block).await;
    let (opcode, ack) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x006b);
    assert_eq!(&ack[0..2], &[4, 0]);
    assert_eq!(
        &ack[1 + AUX..1 + AUX + 20],
        &[[0; 4], [0; 4], OWNED.to_le_bytes(), [0; 4], [0; 4]].concat(),
        "the ring comes back in the third aux slot"
    );
    let worn: Vec<(i16, i64)> = sqlx::query_as(
        "SELECT slot_index, item_type_id FROM character_aux_part_slots \
         WHERE account_id = $1 AND character_id = $2",
    )
    .bind(account_id)
    .bind(character_id)
    .fetch_all(&pool)
    .await
    .expect("aux slots");
    assert_eq!(worn, vec![(2, i64::from(OWNED))]);

    let mut unowned = block.clone();
    unowned[AUX..AUX + 4].copy_from_slice(&UNOWNED.to_le_bytes());
    send_packet(&mut stream, key, 4, 0x0020, &unowned).await;
    assert_eq!(receive_packet(&mut stream, key).await, (0x006b, vec![1, 0]));
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM character_aux_part_slots WHERE account_id = $1")
            .bind(account_id)
            .fetch_one(&pool)
            .await
            .expect("count");
    assert_eq!(count, 1, "a refused block leaves the worn rings alone");
    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// An equipped mascot survives login (issue #202). An admin (the builder's own storage call)
/// equips a mascot; login lists it in `0x00e1`, names it in the `0x0072` mascot word and the
/// handover, and the client's post-login `0x0020` `Mascot` echo of that id keeps it equipped.
/// Login used to send mascot 0, so the client echoed `Mascot(0)` and took the mascot off.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_login_projects_the_equipped_mascot_so_the_echo_keeps_it(pool: PgPool) {
    const MASCOT_TYPE: i64 = 0x4000_0001;
    // The synthetic catalog has no `Mascot.iff`, and login refuses a row it cannot classify, so
    // this one carries the starter kit plus one mascot.
    let base = std::env::temp_dir().join(format!("pangya-e2e-mascot-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("temp");
    let priced = |type_id: u32, size: usize, price: u32| {
        let mut record = vec![0_u8; size];
        record[0..4].copy_from_slice(&1_u32.to_le_bytes());
        record[4..8].copy_from_slice(&type_id.to_le_bytes());
        record[pangya_data::CLIENT_PRICE_OFFSET..pangya_data::CLIENT_PRICE_OFFSET + 4]
            .copy_from_slice(&price.to_le_bytes());
        record[pangya_data::CLIENT_SHOP_FLAG_OFFSET] = pangya_data::CLIENT_SHOP_LISTED_BIT;
        record
    };
    let mut manifest = String::from("manifest_version = 3\n\n");
    let mut table = |file: &str, kind: &str, size: usize, records: &[Vec<u8>]| {
        manifest += &stat_client_table(&base, file, kind, size, records);
    };
    table(
        "character.bin",
        "character",
        396,
        &[priced(0x0400_0000, 396, 10)],
    );
    table(
        "club_set.bin",
        "club_set",
        236,
        &[priced(0x1000_0000, 236, 0)],
    );
    table("ball.bin", "ball", 208, &[priced(0x1400_0000, 208, 0)]);
    table(
        "item.bin",
        "consumable",
        208,
        &[priced(0x1800_0025, 208, 0)],
    );
    table(
        "mascot.bin",
        "mascot",
        284,
        &[priced(u32::try_from(MASCOT_TYPE).expect("type"), 284, 10)],
    );
    std::fs::write(base.join("manifest.toml"), manifest).expect("manifest");
    let catalog =
        Catalog::load(&base, std::path::Path::new("manifest.toml")).expect("mascot catalog");
    std::fs::remove_dir_all(&base).expect("cleanup");

    let account = create_account(&pool, "MascotKeeper", 0, 0x1000_0000).await;
    let account_id = account.account.id.get();
    let mascot_id: i64 = sqlx::query_scalar(
        "INSERT INTO inventory_items (account_id, item_type_id, starter_key, quantity, inventory_class) \
         VALUES ($1, $2, 'e2e.mascot', 1, 'mascot') RETURNING id",
    )
    .bind(account_id)
    .bind(MASCOT_TYPE)
    .fetch_one(&pool)
    .await
    .expect("mascot");
    let mascot_uid = u32::try_from(mascot_id).expect("mascot id");
    PgRepository::new(pool.clone())
        .update_retail_equipment(
            account.account.id,
            pangya_domain::EconomyOperationId::new(uuid::Uuid::new_v4()),
            account.equipment.version,
            pangya_domain::RetailEquipmentChange::Mascot(mascot_uid),
        )
        .await
        .expect("admin equips the mascot");
    sqlx::query(
        "INSERT INTO mascot_messages (account_id, inventory_item_id, message) VALUES ($1, $2, 'hi')",
    )
    .bind(account_id)
    .bind(mascot_id)
    .execute(&pool)
    .await
    .expect("mascot message");

    let service =
        retail_economy_service_with_catalog(pool.clone(), Arc::new(M2Metrics::default()), catalog);
    let (address, shutdown, task) = start_service(service).await;
    let (mut stream, key, frames) =
        retail_login_frames(&pool, address, account.account.id, "MascotKeeper").await;
    let position = |wanted: u16| {
        frames
            .iter()
            .position(|(opcode, _)| *opcode == wanted)
            .unwrap_or_else(|| panic!("no {wanted:#06x} at login"))
    };
    assert!(
        position(0x0073) < position(0x00e1) && position(0x00e1) < position(0x0072),
        "warehouse, mascots, then equipment, as SuperSS-Dev sends them"
    );
    let list = &frames[position(0x00e1)].1;
    assert_eq!(list.len(), 1 + pangya_protocol::RETAIL_MASCOT_INFO_BYTES);
    assert_eq!(list[0], 1, "one owned mascot");
    assert_eq!(&list[1..5], &mascot_uid.to_le_bytes());
    assert_eq!(
        &list[5..9],
        &u32::try_from(MASCOT_TYPE).expect("type").to_le_bytes()
    );
    assert_eq!(&list[14..16], b"hi", "the equipped mascot's message");
    let equipment = &frames[position(0x0072)].1;
    assert_eq!(
        &equipment[104..108],
        &mascot_uid.to_le_bytes(),
        "UserEquip::mascot_id names the equipped mascot"
    );
    let mascot_type = u32::try_from(MASCOT_TYPE).expect("type").to_le_bytes();
    assert!(
        frames
            .iter()
            .filter(|(opcode, _)| *opcode == 0x0073)
            .all(|(_, body)| !body.windows(4).any(|word| word == mascot_type)),
        "the mascot is not also a warehouse row"
    );
    // The client's echo of what it was told: the same mascot stays on.
    let mut echo = vec![8_u8];
    echo.extend_from_slice(&mascot_uid.to_le_bytes());
    send_packet(&mut stream, key, 3, 0x0020, &echo).await;
    let (opcode, ack) = receive_packet(&mut stream, key).await;
    assert_eq!((opcode, &ack[0..2]), (0x006b, &[4_u8, 8][..]));
    let equipped: Option<i64> = sqlx::query_scalar(
        "SELECT inventory_item_id FROM player_equipment_slots \
         WHERE account_id = $1 AND slot_family = 'mascot'",
    )
    .bind(account_id)
    .fetch_optional(&pool)
    .await
    .expect("mascot slot");
    assert_eq!(equipped, Some(mascot_id), "the mascot is still equipped");
    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// A character block (`0x0020` subtype 0) names slots with no owned row (uid 0): the character's
/// own default parts, and bare slot markers such as the `0x0810_2000` the homelab client sent on
/// 2026-12-20. SuperSS-Dev `player::checkCharacterEquipedPart` keeps the defaults and resets the
/// rest; refusing them refused the client's whole outfit, owned and admin-equipped parts included,
/// so every in-game outfit change failed with a status-1 `0x006b`.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_character_block_keeps_default_parts_beside_owned_ones(pool: PgPool) {
    // Character 0 (0x0400_0000): its default parts carry 0x0800_0400 plus the slot at bit 13.
    const DEFAULT_SLOT_1: u32 = 0x0800_0400 | (1 << 13);
    const OWNED_SLOT_0: u32 = 0x0800_0022;
    const FOREIGN_DEFAULT: u32 = 0x0800_0400 | (4 << 18);
    // The shape of the client's slot-1 marker, for character 0 and slot 2: no part, no default bit.
    const SLOT_MARKER_2: u32 = 0x0800_0000 | (2 << 13);
    let account = create_account(&pool, "DefaultParts", 0, 0x1000_0000).await;
    let account_id = account.account.id.get();
    let character_type: i64 = 0x0400_0000;
    let character_id: i64 = sqlx::query_scalar(
        "INSERT INTO characters (account_id, item_type_id, starter_key) \
         VALUES ($1, $2, 'e2e.default.character') RETURNING id",
    )
    .bind(account_id)
    .bind(character_type)
    .fetch_one(&pool)
    .await
    .expect("character");
    let service = retail_economy_service(pool.clone(), Arc::new(M2Metrics::default()));
    let (address, shutdown, task) = start_service(service).await;
    let token = issue_token(
        &pool,
        account.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut stream, key) = connect_game_retail(address).await;
    send_typed(
        &mut stream,
        key,
        1,
        &pangya_protocol::RetailGameAuth {
            username: b"DefaultParts".to_vec(),
            user_id: u32::try_from(account_id).expect("user id"),
            login_key: zeroize::Zeroizing::new(token.into_bytes()),
            client_version: pangya_protocol::US852_SERVER_VERSION.to_vec(),
            session_key: zeroize::Zeroizing::new(Vec::new()),
        },
    )
    .await;
    for _ in 0..RETAIL_BOOTSTRAP_FRAMES {
        let _ = receive_packet(&mut stream, key).await;
    }
    send_packet(&mut stream, key, 2, 4, &[1]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x004e);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x01f6);

    // Granted after the bootstrap: this synthetic catalog has no `Part.iff`, and the warehouse
    // projection refuses a row it cannot classify.
    let owned_part: i64 = sqlx::query_scalar(
        "INSERT INTO inventory_items \
         (account_id, item_type_id, starter_key, quantity, inventory_class) \
         VALUES ($1, $2, 'e2e.default.owned', 1, 'character_part') RETURNING id",
    )
    .bind(account_id)
    .bind(i64::from(OWNED_SLOT_0))
    .fetch_one(&pool)
    .await
    .expect("owned part");

    const TYPES: usize = 1 + 0x00c;
    const UIDS: usize = 1 + 0x06c;
    let mut block = vec![0_u8; 1 + 513];
    block[1..5].copy_from_slice(&u32::try_from(character_type).expect("type").to_le_bytes());
    block[5..9].copy_from_slice(&u32::try_from(character_id).expect("id").to_le_bytes());
    block[TYPES..TYPES + 4].copy_from_slice(&OWNED_SLOT_0.to_le_bytes());
    block[UIDS..UIDS + 4].copy_from_slice(&u32::try_from(owned_part).expect("uid").to_le_bytes());
    block[TYPES + 4..TYPES + 8].copy_from_slice(&DEFAULT_SLOT_1.to_le_bytes());
    block[TYPES + 8..TYPES + 12].copy_from_slice(&SLOT_MARKER_2.to_le_bytes());
    send_packet(&mut stream, key, 3, 0x0020, &block).await;
    let (opcode, ack) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x006b);
    assert_eq!(
        &ack[0..2],
        &[4, 0],
        "the outfit with a default part is accepted"
    );
    assert_eq!(
        &ack[1 + TYPES..1 + TYPES + 12],
        &[
            OWNED_SLOT_0.to_le_bytes(),
            DEFAULT_SLOT_1.to_le_bytes(),
            [0; 4]
        ]
        .concat(),
        "the owned and default parts come back; the bare marker is taken off"
    );
    assert_eq!(
        &ack[1 + UIDS..1 + UIDS + 8],
        &[
            u32::try_from(owned_part).expect("uid").to_le_bytes(),
            [0; 4]
        ]
        .concat(),
        "the default part has no owned row"
    );
    let worn: Vec<(i16, i64, Option<i64>)> = sqlx::query_as(
        "SELECT slot_index, item_type_id, inventory_item_id FROM character_part_slots \
         WHERE account_id = $1 AND character_id = $2 ORDER BY slot_index",
    )
    .bind(account_id)
    .bind(character_id)
    .fetch_all(&pool)
    .await
    .expect("part slots");
    assert_eq!(
        worn,
        vec![
            (0, i64::from(OWNED_SLOT_0), Some(owned_part)),
            (1, i64::from(DEFAULT_SLOT_1), None),
        ]
    );

    // Another character's default part is not this character's to wear without a row: it is
    // taken off, and the rest of the outfit still applies.
    let mut foreign = block.clone();
    foreign[TYPES + 4..TYPES + 8].copy_from_slice(&FOREIGN_DEFAULT.to_le_bytes());
    send_packet(&mut stream, key, 4, 0x0020, &foreign).await;
    let (opcode, ack) = receive_packet(&mut stream, key).await;
    assert_eq!((opcode, &ack[0..2]), (0x006b, &[4_u8, 0][..]));
    assert_eq!(
        &ack[1 + TYPES..1 + TYPES + 8],
        &[OWNED_SLOT_0.to_le_bytes(), [0; 4]].concat()
    );

    // An owned part still needs its own row: a uid naming nothing the player owns is refused.
    let mut unowned = block.clone();
    unowned[UIDS..UIDS + 4].copy_from_slice(&999_999_u32.to_le_bytes());
    send_packet(&mut stream, key, 5, 0x0020, &unowned).await;
    assert_eq!(receive_packet(&mut stream, key).await, (0x006b, vec![1, 0]));
    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// Issue #25: ring effects in a two-player match. A ring the host owns and wears in an aux slot
/// is announced to both players by account uid (`0x015D` → `0x0237`), as are a two-ring terrain
/// effect (`0x0181` → `0x0266`) and a glove activation naming a worn ring (`0x0180` → `0x0265`).
/// A terrain effect whose second ring is owned but not worn is refused to the host alone.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_worn_rings_relay_their_effects(pool: PgPool) {
    const POWER: u32 = 0x7000_0000;
    const CONTROL: u32 = 0x7000_0001;
    const SPARE: u32 = 0x7000_0002;
    let mut pair = retail_two_player_match(&pool, "Rg", true).await;
    let (host_account, character): (i64, i64) = sqlx::query_as(
        "SELECT a.id, p.selected_character_id FROM accounts a \
         JOIN profiles p ON p.account_id = a.id WHERE a.username_display = 'RgHost'",
    )
    .fetch_one(&pool)
    .await
    .expect("host");
    for type_id in [POWER, CONTROL, SPARE] {
        sqlx::query(
            "INSERT INTO inventory_items \
             (account_id, item_type_id, starter_key, quantity, inventory_class) \
             VALUES ($1, $2, $3, 1, 'aux_part')",
        )
        .bind(host_account)
        .bind(i64::from(type_id))
        .bind(format!("rg.ring.{type_id:x}"))
        .execute(&pool)
        .await
        .expect("ring");
    }
    for (slot, type_id) in [(0_i16, POWER), (1, CONTROL)] {
        sqlx::query(
            "INSERT INTO character_aux_part_slots \
             (account_id, character_id, slot_index, item_type_id) VALUES ($1, $2, $3, $4)",
        )
        .bind(host_account)
        .bind(character)
        .bind(slot)
        .bind(i64::from(type_id))
        .execute(&pool)
        .await
        .expect("worn ring");
    }
    let uid = u32::try_from(host_account).expect("uid");
    let words = |values: &[u32]| -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    };

    let mut ring = POWER.to_le_bytes().to_vec();
    ring.extend_from_slice(&120_u32.to_le_bytes());
    ring.push(4);
    send_packet(&mut pair.host, pair.host_key, 6, 0x015d, &ring).await;
    send_packet(
        &mut pair.host,
        pair.host_key,
        7,
        0x0181,
        &words(&[2, POWER, CONTROL, 9]),
    )
    .await;
    send_packet(
        &mut pair.host,
        pair.host_key,
        8,
        0x0180,
        &CONTROL.to_le_bytes(),
    )
    .await;
    let mut ring_announced = words(&[0, uid, POWER]);
    ring_announced.push(4);
    let expected = vec![
        (0x0237, ring_announced),
        (0x0266, words(&[0, 2, POWER, CONTROL, 9, uid])),
        (0x0265, words(&[0, CONTROL, uid])),
    ];
    for (stream, key, who) in [
        (&mut pair.host, pair.host_key, "host"),
        (&mut pair.guest, pair.guest_key, "guest"),
    ] {
        let frames = receive_frames(stream, key, expected.len()).await;
        assert_eq!(frames, expected, "{who} sees each worn ring's effect once");
    }

    // Owned but not worn: refused to the host alone, as is a ring named once and not worn.
    send_packet(
        &mut pair.host,
        pair.host_key,
        9,
        0x0181,
        &words(&[2, POWER, SPARE, 9]),
    )
    .await;
    let mut spare = SPARE.to_le_bytes().to_vec();
    spare.extend_from_slice(&0_u32.to_le_bytes());
    spare.push(1);
    send_packet(&mut pair.host, pair.host_key, 10, 0x015d, &spare).await;
    assert_eq!(
        receive_frames(&mut pair.host, pair.host_key, 2).await,
        vec![
            (0x0266, words(&[0x0034_0000])),
            (0x0237, words(&[0x0033_0000])),
        ]
    );
    assert!(
        drain_frames(&mut pair.guest, pair.guest_key, Duration::from_millis(500))
            .await
            .is_empty(),
        "the guest sees no refusal"
    );
    drop(pair.host);
    drop(pair.guest);
    pair.shutdown.cancel();
    assert!(pair.task.await.expect("join").is_ok());
}

/// A client-schema catalog with two Rookie Grand Prix events — `0x100`, a one-hole instance
/// that takes one ticket, and `0x200`, locked until `0x100` is cleared — plus the ticket.
fn grand_prix_catalog() -> Catalog {
    let base = std::env::temp_dir().join(format!("pangya-e2e-gp-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("temp");
    let record = |type_id: u32, size: usize| {
        let mut record = vec![0_u8; size];
        record[0..4].copy_from_slice(&1_u32.to_le_bytes());
        record[4..8].copy_from_slice(&type_id.to_le_bytes());
        record
    };
    let mut manifest = String::from("manifest_version = 3\n\n");
    manifest += &stat_client_table(
        &base,
        "character.bin",
        "character",
        16,
        &[record(0x0400_0000, 16)],
    );
    manifest += &stat_client_table(
        &base,
        "club_set.bin",
        "club_set",
        pangya_data::CLIENT_PAK_CLUB_SET_RECORD_BYTES,
        &[record(
            0x1000_0000,
            pangya_data::CLIENT_PAK_CLUB_SET_RECORD_BYTES,
        )],
    );
    manifest += &stat_client_table(&base, "ball.bin", "ball", 16, &[record(0x1400_0000, 16)]);
    let mut ticket = record(GP_TICKET, 208);
    ticket[pangya_data::CLIENT_PRICE_OFFSET..pangya_data::CLIENT_PRICE_OFFSET + 4]
        .copy_from_slice(&1_u32.to_le_bytes());
    ticket[pangya_data::CLIENT_SHOP_FLAG_OFFSET] = pangya_data::CLIENT_SHOP_LISTED_BIT;
    manifest += &stat_client_table(&base, "item.bin", "consumable", 208, &[ticket]);
    manifest += &stat_client_table(
        &base,
        "course.bin",
        "course",
        16,
        &[record(0x2800_0007, 16)],
    );
    // `IFF::GrandPrixData`, packed: link @8, name @18, ticket @84, course @140, holes @148,
    // clear prerequisite @292, lock @296.
    let event = |type_id: u32, requires: u32, name: &[u8]| {
        let mut row = record(type_id, pangya_data::CLIENT_GRAND_PRIX_DATA_RECORD_BYTES);
        row[8..12].copy_from_slice(&type_id.to_le_bytes());
        row[18..18 + name.len()].copy_from_slice(name);
        row[84..88].copy_from_slice(&GP_TICKET.to_le_bytes());
        row[88..92].copy_from_slice(&1_u32.to_le_bytes());
        row[140..144].copy_from_slice(&6_u32.to_le_bytes());
        row[148] = 1;
        // AI class 1, and every finisher earns two tickets back.
        row[172..176].copy_from_slice(&1_u32.to_le_bytes());
        row[180..184].copy_from_slice(&GP_TICKET.to_le_bytes());
        row[200..204].copy_from_slice(&2_u32.to_le_bytes());
        row[292..296].copy_from_slice(&requires.to_le_bytes());
        row[296..300].copy_from_slice(&u32::from(requires != 0).to_le_bytes());
        row
    };
    manifest += &stat_client_table(
        &base,
        "grand_prix.bin",
        "grand_prix_data",
        pangya_data::CLIENT_GRAND_PRIX_DATA_RECORD_BYTES,
        &[
            event(0x100, 0, b"Rookie Cup"),
            event(0x200, 0x100, b"Rookie Cup II"),
        ],
    );
    // Three class-1 AI golfers: `active, id, name[36], better, character, class`.
    let golfer = |id: u32| {
        let mut row = vec![0_u8; pangya_data::CLIENT_GRAND_PRIX_AI_RECORD_BYTES];
        row[0..4].copy_from_slice(&1_u32.to_le_bytes());
        row[4..8].copy_from_slice(&id.to_le_bytes());
        row[52..56].copy_from_slice(&1_u32.to_le_bytes());
        row
    };
    manifest += &stat_client_table(
        &base,
        "grand_prix_ai.bin",
        "grand_prix_ai_optional_data",
        pangya_data::CLIENT_GRAND_PRIX_AI_RECORD_BYTES,
        &[golfer(1), golfer(2), golfer(3)],
    );
    // `IFF::GrandPrixRankReward`: active, link @4, rank @8, trophy @72. Every rank the player
    // can reach among three golfers holds a trophy, so the finish always wins one.
    let rank_reward = |rank: u32| {
        let mut row = vec![0_u8; pangya_data::CLIENT_GRAND_PRIX_RANK_REWARD_RECORD_BYTES];
        row[0..4].copy_from_slice(&1_u32.to_le_bytes());
        row[4..8].copy_from_slice(&0x100_u32.to_le_bytes());
        row[8..12].copy_from_slice(&rank.to_le_bytes());
        row[72..76].copy_from_slice(&(GP_TROPHY + rank).to_le_bytes());
        row
    };
    manifest += &stat_client_table(
        &base,
        "grand_prix_rank_reward.bin",
        "grand_prix_rank_reward",
        pangya_data::CLIENT_GRAND_PRIX_RANK_REWARD_RECORD_BYTES,
        &[
            rank_reward(1),
            rank_reward(2),
            rank_reward(3),
            rank_reward(4),
        ],
    );
    std::fs::write(base.join("manifest.toml"), manifest).expect("manifest");
    let catalog =
        Catalog::load(&base, std::path::Path::new("manifest.toml")).expect("Grand Prix catalog");
    std::fs::remove_dir_all(&base).expect("cleanup");
    catalog
}

const GP_TICKET: u32 = 0x1a00_0264;
/// Rank `n`'s trophy in [`grand_prix_catalog`] is `GP_TROPHY + n`.
const GP_TROPHY: u32 = 0x7880_0000;

/// Issue #16: a Rookie Grand Prix is playable. Entry is refused while the player holds no ticket
/// (`0x06700009`) or the event is locked behind an uncleared one (`0x0670000A`); with a
/// ticket, `0x0179` opens a one-seat room carrying the event (`0x0049`), and starting it spends
/// the ticket (`0x0216`), acknowledges the start (`0x0253 {0}`) and sends the drawn AI field
/// (`0x0256`) after the roster. Finishing the card shows the podium (`0x0258`), pays the event's
/// reward (`0x0216`) and records the clear (`0x025A`), which unlocks
/// the second event and is listed when the lobby next opens (`0x0250`); `0x017A` leaves with
/// `0x0254`.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_rookie_grand_prix_plays_and_records_its_clear(pool: PgPool) {
    let catalog = grand_prix_catalog();
    let course = catalog
        .declared_course_plan(CourseId::new(0x2800_0007).expect("course"), 1, 0, 3)
        .expect("one-hole course");
    let account = create_account(&pool, "GpRookie", 1, 0x1000_0000).await;
    let account_id = account.account.id.get();
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            catalog.clone(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: Some(SoloRuntimeConfig {
                    course,
                    catalog_fingerprint: catalog.fingerprint(),
                    loading_timeout: Duration::from_secs(30),
                    commit_timeout: Duration::from_secs(2),
                    max_strokes: 10,
                    startup_recovery_limit: IncompleteMatchAbortLimit::new(100)
                        .expect("recovery limit"),
                    shot_packets_per_window: 80,
                }),
                stroke_two: None,
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("Grand Prix service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let token = issue_token(
        &pool,
        account.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut stream, key) = connect_game_retail(address).await;
    send_typed(
        &mut stream,
        key,
        1,
        &pangya_protocol::RetailGameAuth {
            username: b"GpRookie".to_vec(),
            user_id: u32::try_from(account_id).expect("user id"),
            login_key: zeroize::Zeroizing::new(token.into_bytes()),
            client_version: pangya_protocol::US852_SERVER_VERSION.to_vec(),
            session_key: zeroize::Zeroizing::new(Vec::new()),
        },
    )
    .await;
    for _ in 0..RETAIL_BOOTSTRAP_FRAMES {
        let _ = receive_packet(&mut stream, key).await;
    }
    send_packet(&mut stream, key, 2, 4, &[1]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x004e);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x01f6);
    let words = |values: &[u32]| -> Vec<u8> {
        values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect()
    };

    send_packet(&mut stream, key, 3, 0x0179, &0x100_u32.to_le_bytes()).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0253, words(&[0x0670_0009])),
        "no ticket"
    );
    sqlx::query(
        "INSERT INTO inventory_items \
         (account_id, item_type_id, starter_key, quantity, inventory_class) \
         VALUES ($1, $2, 'e2e.gp.ticket', 2, 'consumable')",
    )
    .bind(account_id)
    .bind(i64::from(GP_TICKET))
    .execute(&pool)
    .await
    .expect("tickets");
    send_packet(&mut stream, key, 4, 0x0179, &0x200_u32.to_le_bytes()).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0253, words(&[0x0670_000a])),
        "locked behind the first event"
    );
    send_packet(&mut stream, key, 5, 0x0179, &0x100_u32.to_le_bytes()).await;
    let (opcode, room) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0049, "Grand Prix room opened");
    assert_eq!(
        room[room.len() - 16..],
        words(&[1, 0x100, 0x100, 0]),
        "the room carries its event"
    );
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0048, "census");

    let mut start = pangya_protocol::PacketWriter::default();
    start.u8(7);
    start.bytes(&[0; 16]);
    send_packet(&mut stream, key, 6, 0x000c, &start.into_inner()).await;
    let (opcode, spent) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0216, "ticket spent");
    assert_eq!(spent.len(), 4 + 4 + 50);
    let started: Vec<u16> = [0x0253_u16, 0x0230, 0x0231, 0x0077, 0x0076, 0x0256].to_vec();
    let mut seen = Vec::new();
    let mut acknowledged = Vec::new();
    for _ in 0..started.len() {
        let (opcode, body) = receive_packet(&mut stream, key).await;
        if opcode == 0x0253 || opcode == 0x0256 {
            acknowledged.push(body);
        }
        seen.push(opcode);
    }
    assert_eq!(seen, started, "start sequence");
    assert_eq!(acknowledged[0], words(&[0]));
    // The AI field: three golfers, each with its one 40-byte hole.
    let field = &acknowledged[1];
    assert_eq!(field[..6], [0, 0, 0, 0, 3, 0]);
    assert_eq!(field.len(), 6 + 3 * (4 + 1 + 40));
    let remaining: i64 = sqlx::query_scalar(
        "SELECT quantity FROM inventory_items WHERE account_id = $1 AND item_type_id = $2",
    )
    .bind(account_id)
    .bind(i64::from(GP_TICKET))
    .fetch_one(&pool)
    .await
    .expect("ticket row");
    assert_eq!(remaining, 1);
    for expected in [0x0045_u16, 0x0052, 0x016a, 0x0048] {
        assert_eq!(receive_packet(&mut stream, key).await.0, expected);
    }

    // Play the one hole: load, shot, sync, end, finish.
    send_packet(&mut stream, key, 7, 0x0011, &[]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x009e);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x005b);
    let (opcode, hole_intro) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0053);
    let connection_id = u32::from_le_bytes(hole_intro[..4].try_into().expect("connection"));
    for _ in 0..3 {
        assert_eq!(receive_packet(&mut stream, key).await.0, 0x0115);
    }
    let mut shot = vec![0, 0];
    shot.extend_from_slice(&[1; 77]);
    send_packet(&mut stream, key, 8, 0x0012, &shot).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0055);
    let mut sync = pangya_protocol::PacketWriter::default();
    sync.u32_le(connection_id);
    sync.f32_le(1.0);
    sync.f32_le(0.0);
    sync.f32_le(1.0);
    sync.bytes(&[2, 0, 0]);
    sync.u32_le(1);
    sync.u32_le(1);
    sync.u32_le(0);
    sync.u32_le(0);
    sync.u16_le(10);
    sync.u8(0);
    send_packet(&mut stream, key, 9, 0x001b, &sync.into_inner()).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x006e);
    send_packet(&mut stream, key, 10, 0x001c, &[]).await;
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x00cc);
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x0063);
    send_packet(&mut stream, key, 11, 0x0031, &[]).await;
    let finished: Vec<(u16, Vec<u8>)> = receive_frames_with(&mut stream, key, &[0x025a]).await;
    let opcodes: Vec<u16> = finished.iter().map(|(opcode, _)| *opcode).collect();
    assert_eq!(
        opcodes[..3],
        [0x0132, 0x0065, 0x0066],
        "treasure meter, hole finished, card settled"
    );
    // Then the podium, the rank's trophy and its count, the event's reward and the clear, in
    // SuperSS's order (`grand_prix.cpp:1568-1581`).
    let tail: Vec<u16> = opcodes
        .iter()
        .copied()
        .filter(|opcode| matches!(opcode, 0x0258 | 0x025c | 0x0216 | 0x025a))
        .collect();
    assert_eq!(
        tail,
        [0x0258, 0x025c, 0x0216, 0x0216, 0x025a],
        "finish frames: {opcodes:x?}"
    );
    let (_, clear) = finished.last().expect("clear");
    let position = u32::from_le_bytes(clear[8..12].try_into().expect("position"));
    assert_eq!(clear[..8], words(&[0, 0x100]));
    assert!((1..=4).contains(&position), "ranked among three golfers");
    let (_, trophy) = finished
        .iter()
        .find(|(opcode, _)| *opcode == 0x025c)
        .expect("trophy");
    assert_eq!(trophy[..], words(&[0, GP_TROPHY + position]));
    let trophies: Vec<(i64, i32)> = sqlx::query_as(
        "SELECT trophy_type_id, quantity FROM grand_prix_trophies WHERE account_id = $1",
    )
    .bind(account_id)
    .fetch_all(&pool)
    .await
    .expect("trophies");
    assert_eq!(trophies, [(i64::from(GP_TROPHY + position), 1)]);
    let tickets: i64 = sqlx::query_scalar(
        "SELECT quantity FROM inventory_items WHERE account_id = $1 AND item_type_id = $2",
    )
    .bind(account_id)
    .bind(i64::from(GP_TICKET))
    .fetch_one(&pool)
    .await
    .expect("tickets");
    assert_eq!(tickets, 3, "one spent, two earned back");

    // Leaving the room answers 0x0254 after the room-left frame; the lobby then lists the clear
    // and the second event opens.
    let mut leave = vec![0];
    leave.extend_from_slice(&(-1_i16).to_le_bytes());
    leave.extend_from_slice(&[0; 16]);
    send_packet(&mut stream, key, 12, 0x017a, &leave).await;
    let left: Vec<u16> = receive_frames_with(&mut stream, key, &[0x0254])
        .await
        .into_iter()
        .map(|(opcode, _)| opcode)
        .collect();
    assert!(left.contains(&0x0254), "Grand Prix room left: {left:x?}");
    send_packet(&mut stream, key, 13, 0x0176, &[]).await;
    let (opcode, lobby) = receive_packet(&mut stream, key).await;
    assert_eq!(opcode, 0x0250);
    assert_eq!(lobby[8..20], words(&[1, 0x100, position]), "one clear");
    send_packet(&mut stream, key, 14, 0x0179, &0x200_u32.to_le_bytes()).await;
    assert_eq!(
        receive_packet(&mut stream, key).await.0,
        0x0049,
        "the second event is unlocked"
    );
    // The player's profile lists the trophy for the current season (`0x0257`, PacketDoc
    // `server/0257.ksy`): season, uid, count, then slot, trophy and count.
    let uid = u32::try_from(account_id).expect("uid");
    let mut info = uid.to_le_bytes().to_vec();
    info.push(5);
    send_packet(&mut stream, key, 15, 0x002f, &info).await;
    let profile = drain_frames(&mut stream, key, Duration::from_millis(900)).await;
    let (_, listed) = profile
        .iter()
        .find(|(opcode, _)| *opcode == 0x0257)
        .expect("Grand Prix trophies");
    assert_eq!(
        listed[..7],
        [&[5][..], &uid.to_le_bytes(), &[1, 0]].concat()
    );
    assert_eq!(listed[11..], words(&[GP_TROPHY + position, 1]));
    drop(stream);

    // The next login lists the player's own trophies for the current season (`0x025D`,
    // SuperSS `login_task.cpp:195-198`): season, count twice, then slot, trophy and count.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let token = issue_token(
        &pool,
        account.account.id,
        SystemTime::now(),
        ServiceKind::Game,
    )
    .await;
    let (mut stream, key) = connect_game_retail(address).await;
    send_typed(
        &mut stream,
        key,
        1,
        &pangya_protocol::RetailGameAuth {
            username: b"GpRookie".to_vec(),
            user_id: uid,
            login_key: zeroize::Zeroizing::new(token.into_bytes()),
            client_version: pangya_protocol::US852_SERVER_VERSION.to_vec(),
            session_key: zeroize::Zeroizing::new(Vec::new()),
        },
    )
    .await;
    let bootstrap = drain_frames(&mut stream, key, Duration::from_millis(1500)).await;
    let (_, own) = bootstrap
        .iter()
        .find(|(opcode, _)| *opcode == 0x025d)
        .expect("own Grand Prix trophies at login");
    assert_eq!(own[..9], [&[5][..], &words(&[1, 1])].concat());
    assert_eq!(own[13..], words(&[GP_TROPHY + position, 1]));
    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// The first 17 bytes of a `0x004b` type-4 announce: zero status, type, connection, then the
/// character block's catalog id and inventory id. The rest of the block is the stored character.
fn character_announce_prefix(connection_id: u32, type_id: u32, uid: u32) -> Vec<u8> {
    let mut prefix = vec![0, 0, 0, 0, 4];
    prefix.extend_from_slice(&connection_id.to_le_bytes());
    prefix.extend_from_slice(&type_id.to_le_bytes());
    prefix.extend_from_slice(&uid.to_le_bytes());
    prefix
}

fn assert_character_announce(frame: (u16, Vec<u8>), prefix: &[u8]) {
    assert_eq!(frame.0, 0x004b);
    assert_eq!(&frame.1[..prefix.len()], prefix);
    assert_eq!(frame.1.len(), 9 + pangya_protocol::CHARACTER_BLOCK_BYTES);
}
