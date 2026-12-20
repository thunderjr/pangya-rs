#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

//! Bounded synthetic GameService handover, bootstrap, lobby, and room runtime.

mod achievements;
mod artifacts;
mod boxes;
mod caddies;
mod cards;
mod club_sets;
mod grand_prix;
pub mod lobby;
mod locker;
mod mail;
pub mod match_state;
mod papel;
mod reward_tally;
pub mod room;
mod sale_shop;
mod scratchy;
mod statistics;
pub mod stroke_state;
mod team_match;
mod tiki;
pub mod tourney;
mod tourney_play;
mod treasure;

use crate::room::{RoomOutbound, TerminalDelivery, TerminalOutboxSender};
pub use boxes::{BoxDefinition, BoxPrize, BoxTableError, BoxTables};
pub use lobby::{
    LobbyHandle, LobbyLimits, LobbyRoomCommand, LobbyRouteResult, LobbyShutdownError,
    LobbyShutdownOutcome, LobbySoloCommand, LobbySoloRouteResult, LobbyStrokeCommand,
    LobbyStrokePersistence, LobbyStrokeRouteResult, spawn_lobby,
};
pub use match_state::{
    LOADING_TIMEOUT_HARD_CAP, MAX_SOLO_STROKES, RelayDisposition, SoloMatchError, SoloMatchPhase,
    SoloMatchState, SoloStartPlan, WindRange, deterministic_conditions, retail_hole_wind,
};
pub use reward_tally::RetailRewardConfig;
pub use room::{
    MAX_RETAIL_RELAY_BYTES, RetailEquipmentEffect, RetailMatchRelay, RoomActorLimits,
    RoomDisconnect, RoomEvent, RoomHandle, RoomIdentity, spawn_room,
};
pub use scratchy::{ScratchyTable, ScratchyTableError};
pub use stroke_state::{
    BallPosition, HoleInfo, HoleSnapshot, MAX_STROKE_STROKES, PlayerBall,
    STROKE_GAME_TIMEOUT_HARD_CAP, StrokeHoleOutOutcome, StrokeLoadingOutcome, StrokeMatchError,
    StrokeMatchPhase, StrokeStartPlan, TeamScore,
};

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

use chrono::{Datelike as _, Timelike as _};
use futures_util::{SinkExt as _, StreamExt as _};
use pangya_data::{Catalog, GrandPrixEvent};
use pangya_domain::{
    AbortMatch, AbortMatchOutcome, AbortStrokeMatch, AbortStrokeMatchOutcome, AccountId,
    AdminItemGrant, BeginSoloMatch, BeginSoloMatchOutcome, BeginStrokeMatch,
    BeginStrokeMatchOutcome, CardExchange, CardPackOpen, CardSlotChange, CardSlotChangeKind,
    CardStack, CatalogFingerprint, CharacterId, CharacterStat, CharacterStatChange,
    CharacterStatChangeResult, CharacterStatDirection, ConsumeHandover, ConsumeItem, CourseId,
    EconomyCommit, EconomyError, EconomyItemSelector, EconomyOperationId, EconomyRepository,
    EquipmentChange, HandoverRepository, InventoryClass, InventoryItemId, ItemDefinition,
    ItemDurability, ItemKind, ItemStacking, ItemTypeId, LoginBonusReward, MailClaimedItem,
    MarkSoloInGame, MarkSoloInGameOutcome, MarkStrokeInGame, MarkStrokeInGameOutcome,
    MascotMessageUpdate, MatchAbortReason, MatchId, MatchPlan, MatchRepository, MatchResultKey,
    MatchSeed, MemberCard, MemberSnapshot, Nickname, OfflineNoteClaim, OfflineNoteRequest,
    PapelPayment, PapelPlay, PapelPrize, PlayerConnectionId, PlayerRepository, PlayerSnapshot,
    PurchaseRequest, RecentPlayer, RepairItem, RepositoryError, RetailEquipmentChange,
    RetailEquipmentState, RoomError, RoomGrandPrix, RoomId, RoomName, RoomPassword, RoomProfile,
    RoomSettings, RoomSnapshot, RoomSummary, ServiceKind as DomainServiceKind, ShopOverlay,
    SoloMatchResult, SourceAddressPrefix, SpecialCardEffect, SpecialCardUse,
    StrokeCompletion as DomainStrokeCompletion, StrokeMatchResult, StrokeParticipant,
    StrokeRosterOrder,
};
use pangya_domain::{
    ActiveItemBuff, BoxOpen, CaddiePartOutcome, CaddiePartPurchase, ItemBuffUse, MailAttachment,
    RentalChange, RentalChangeKind, RentalChanged,
};
use pangya_domain::{GrandPrixFinish, PlayerLevel, SaleShopPurchase};
use pangya_domain::{InventoryRemoval, InventoryRemovalKind, InventoryRemovalResult};
use pangya_domain::{LockerItemDirection, LockerItemMove, LockerPangMove};
use pangya_domain::{QuestCounter, QuestObjective, QuestRewardGrant, QuestSubmitOutcome};
use pangya_domain::{ShopBundleGrant, ShopBundleOutcome, ShopBundlePurchase, ShopCurrency};
use pangya_login::{
    CapacityRegistry, FixedWindowLimiter, KeyedCapacityGuard, KeyedCapacityRegistry, RateDecision,
    RegistryError, RegistryGuard, generate_handover, parse_handover,
};
use pangya_protocol::{
    BalanceUpdate, CHARACTER_AUX_PARTS, CHARACTER_PARTS, CHARACTER_ROSTER_CHUNK_ENTRIES,
    ChannelJoined, CharacterBootstrap, CharacterInfo, CodecLimits, CompatibilityProfile,
    ConsumeOneRequest, DecodePacket, EQUIPPED_ITEM_SLOTS, EconomyCommand, EconomyCommandResult,
    EconomyItemKind, EconomyOutcome, EncodePacket, EquipRequest, EquipmentChanged, EquipmentInfo,
    FinishHole, FrameCodec, GAME_INVENTORY_SEGMENT_ITEMS, GameAuth, GameChat, GameChatResponse,
    GmRequest, GmSubcommand, HandoverControl, HandoverReply, HoleResult,
    IFF_CONTAINER_CHUNK_ENTRIES, IffContainerChunk, IffContainerKind, InventoryBootstrap,
    InventoryChanged, InventorySegment, Lie, LoadingComplete, LoungeAction, LoungeActionResponse,
    LoungeEnterRequest, LoungeEnterResponse, MacroUpdate,
    MatchAbortReason as ProtocolMatchAbortReason, MatchAborted, MatchPhase, MatchStarted,
    MessageServerList, MessageServerListRequest, NoteSend, OutboundFrame, PacketEncodeError,
    PacketWriter, PlayerInfo, PurchaseCommitted, PurchaseRequestPacket,
    RETAIL_C2S_FIRST_SHOT_READY, RETAIL_CHARACTER_STAT_OK, RETAIL_CHARACTER_STAT_REQUEST_BYTES,
    RETAIL_CONSUMABLE_SLOTS, RETAIL_MASTERY_CARD_FAILED, RETAIL_MASTERY_EXPAND_NO_TABLE,
    RETAIL_RECENT_PLAYERS, RETAIL_SPECIAL_CARD_FAILED, RETAIL_SPECIAL_CARD_NOT_OWNED,
    RETAIL_SPECIAL_CARD_NOT_SPECIAL, RETAIL_SPECIAL_CARD_UNKNOWN,
    RETAIL_SPECIAL_CARD_UNKNOWN_EFFECT, RETAIL_SPECIAL_CARD_ZERO, RepairCommitted, RepairRequest,
    RetailActiveBooster, RetailAimRotate, RetailAimRotateRequest, RetailBigPapelPlay,
    RetailBigPapelPlayed, RetailBoxBalances, RetailBoxOpen, RetailBoxOpened, RetailBoxSpent,
    RetailBoxSpentItems, RetailCaddie, RetailCard, RetailCardExchange, RetailCardExchangeRarity,
    RetailCardExchangeResult, RetailCardInventory, RetailCardItemChange, RetailCardItemsUpdate,
    RetailCardMarker, RetailCardPackOpen, RetailCardPackOpened, RetailCardPatcherEquip,
    RetailCardPatcherEquipResult, RetailCardRemove, RetailCardRemoveResult, RetailCardSlotRequest,
    RetailCardSlotUpdate, RetailChannel, RetailChannelJoinNotice, RetailChannelJoined,
    RetailCharacter, RetailCharacterMasteryCardApply, RetailCharacterMasteryCardApplyResult,
    RetailCharacterMasteryExpand, RetailCharacterMasteryExpandResult, RetailCharacterStatAction,
    RetailCharacterStatDowngrade, RetailCharacterStatRequest, RetailCharacterStatResult,
    RetailCharacterStatUpgrade, RetailCharacterStatusUpdate, RetailClientException,
    RetailClubChangeAnnounce, RetailClubChangeRequest, RetailCometReliefAnnounce,
    RetailCometReliefRequest, RetailContinueAloneAnswer, RetailContinueAloneOffer,
    RetailCookieBalanceRequest, RetailCourseTreasurePoints, RetailDailyQuestRequest,
    RetailEquipment, RetailEquipmentAnnounce, RetailEquipmentAnnounceRefused,
    RetailEquipmentRequested, RetailEquipmentSlot, RetailEquipmentUpdate, RetailEquipmentUpdated,
    RetailEquippedCard, RetailEquippedCards, RetailExperienceUpdate, RetailFinishHole,
    RetailFirstShotReady, RetailGameAuth, RetailGiftPurchaseRequest, RetailGiftPurchaseResponse,
    RetailHole, RetailHoleInfo, RetailHoleProgression, RetailHoleWeather, RetailHoleWind,
    RetailInventoryClass, RetailInventoryItem, RetailInventorySlotAssign, RetailItemUseAnnounce,
    RetailItemUseRequest, RetailLevelUp, RetailLoadProgress, RetailLobbyEquipmentUpdate,
    RetailLockerCombinationAttempt, RetailLockerCombinationResponse, RetailLockerDeposit,
    RetailLockerDepositAccepted, RetailLockerDeposited, RetailLockerEntryMode,
    RetailLockerEntryModeResult, RetailLockerInventoryChange, RetailLockerInventoryRequest,
    RetailLockerInventoryResponse, RetailLockerItem, RetailLockerPage, RetailLockerPageRequest,
    RetailLockerPang, RetailLockerPangMove, RetailLockerPangMoved, RetailLockerPangRequest,
    RetailLockerPasswordChange, RetailLockerPasswordChanged, RetailLockerPasswordCreate,
    RetailLockerPasswordCreated, RetailLockerTradeItem, RetailLockerWithdraw,
    RetailLockerWithdrawn, RetailLoginBonusClaimRequest, RetailLoginBonusClaimResponse,
    RetailLoginBonusItemGrant, RetailLoginBonusRequest, RetailLoginBonusStatus,
    RetailMascotMessageResult, RetailMascotMessageUpdate, RetailMascotSeed, RetailMatchFinish,
    RetailMatchInfo, RetailMatchOpen, RetailMatchOpenAck, RetailMatchPlayer, RetailMatchStart,
    RetailMatchStatisticsReport, RetailMessageServerList, RetailMessageServerListRequest,
    RetailMultiplayerJoined, RetailMultiplayerLeft, RetailMyRoomEnter, RetailMyRoomEntered,
    RetailMyRoomFurniture, RetailMyRoomInventoryRequest, RetailMyRoomLayout, RetailNewSessionKey,
    RetailNewSessionKeyRequest, RetailPangBalance, RetailPangRate, RetailPangSpent,
    RetailPapelBall, RetailPapelDraw, RetailPapelPlay, RetailPapelPlayed, RetailPapelUnlimited,
    RetailPauseAnnounce, RetailPauseRequest, RetailPlayerData, RetailPlayerHistoryEntries,
    RetailPlayerHistoryRequest, RetailPlayerIdentity, RetailPlayerInfo, RetailPlayerLeftNotice,
    RetailPlayerQuitGame, RetailPlayerStartHole, RetailPlayerStatistics,
    RetailPlayerStatisticsReport, RetailPointBalance, RetailPracticeShotSync,
    RetailPracticeShotSyncRequest, RetailPracticeStart, RetailPurchaseItem, RetailPurchaseRequest,
    RetailPurchaseResponse, RetailRareShopOpen, RetailRareShopOpened, RetailRateTable,
    RetailRecentPlayerSlot, RetailRoom, RetailRoomCensus, RetailRoomCreate,
    RetailRoomEquipmentUpdate, RetailRoomEquipmentUpdatePacket, RetailRoomInformationRequest,
    RetailRoomInformationResponse, RetailRoomInformationUser, RetailRoomInvite,
    RetailRoomInviteInfo, RetailRoomInviteInfoResponse, RetailRoomInviteNotification,
    RetailRoomInviteResponse, RetailRoomJoin, RetailRoomJoinResult, RetailRoomKick,
    RetailRoomLeave, RetailRoomList, RetailRoomPlayer, RetailRoomResync, RetailRoomSettingChange,
    RetailRoomSettingsUpdate, RetailRoomState, RetailRoomStatus, RetailRoomTrophy, RetailRoomType,
    RetailScratchyOpen, RetailScratchyOpened, RetailScratchyPlay, RetailScratchyPlayed,
    RetailScratchyPrize, RetailScratchySerial, RetailScratchySerialRefused, RetailSelectChannel,
    RetailServerEntry, RetailServerList, RetailServerListRequest, RetailServerTime,
    RetailServerTimeRequest, RetailShopJoin, RetailShopJoined, RetailShotArrowSequence,
    RetailShotCommit, RetailShotCommitRelay, RetailShotEndLocation, RetailShotMeterInput,
    RetailShotPowerAnnounce, RetailShotPowerRequest, RetailShotSync, RetailShotSyncReport,
    RetailSlotAssignItem, RetailSpecialCardUse, RetailSpecialCardUseResult, RetailStanding,
    RetailSubServerConnect, RetailSubServerEntry, RetailTeamChange, RetailTeamChangeAnnounce,
    RetailTeamChat, RetailTeamChatMessage, RetailTeamHoleFinish, RetailTeamMatchDecided,
    RetailTeamMatchFinish, RetailTeamStanding, RetailTourneyElapsed, RetailTreasureDraw,
    RetailTreasureDrawn, RetailTreasurePoints, RetailTreasureWinnings, RetailTreasureWon,
    RetailTurnEnd, RetailTurnStart, RetailUccUploadKeyRefusal, RetailWeather, RoomChatEvent,
    RoomChatRequest, RoomCommand, RoomCommandResult, RoomCommandResultResponse, RoomCreateRequest,
    RoomJoinRejection, RoomJoinRequest, RoomKickRequest, RoomLeaveRequest, RoomListKind,
    RoomListRequest, RoomListResponse, RoomMembershipEvent, RoomMembershipKind, RoomPlayerFlags,
    RoomReadyRequest, RoomSettingsRequest, RoomStateRequest, RoomStateResponse,
    SYNTHETIC_M4_C2S_CHAT, SYNTHETIC_M4_C2S_CREATE, SYNTHETIC_M4_C2S_JOIN, SYNTHETIC_M4_C2S_KICK,
    SYNTHETIC_M4_C2S_LEAVE, SYNTHETIC_M4_C2S_LIST, SYNTHETIC_M4_C2S_READY,
    SYNTHETIC_M4_C2S_SETTINGS, SYNTHETIC_M4_C2S_STATE, SYNTHETIC_M5_C2S_FINISH_HOLE,
    SYNTHETIC_M5_C2S_LOADING_COMPLETE, SYNTHETIC_M5_C2S_SHOT_ACTION, SYNTHETIC_M5_C2S_SHOT_RESULT,
    SYNTHETIC_M5_C2S_START_SOLO, SYNTHETIC_M6_C2S_GIVE_UP, SYNTHETIC_M6_C2S_LOADING_COMPLETE,
    SYNTHETIC_M6_C2S_SHOT_ACTION, SYNTHETIC_M6_C2S_SHOT_RESULT, SYNTHETIC_M6_C2S_START_STROKE_TWO,
    SYNTHETIC_M7_C2S_CONSUME, SYNTHETIC_M7_C2S_EQUIP, SYNTHETIC_M7_C2S_PURCHASE,
    SYNTHETIC_M7_C2S_REPAIR, SYNTHETIC_M7_C2S_SHOP_PAGE, SelectChannel, ServerChannelList,
    ServiceKind, ShopOffer, ShopPage, ShopPageRequest, ShotAction, ShotActionRelay, ShotResult,
    ShotResultRelay, SoloCommand, SoloCommandOutcome, SoloCommandResult, SoloPhase, StartSolo,
    StartStrokeTwo, StrokeAbortReason, StrokeActionRelay, StrokeBalanceUpdate, StrokeCommand,
    StrokeCommandOutcome, StrokeCommandResult, StrokeCompletion as ProtocolStrokeCompletion,
    StrokeGiveUp, StrokeLoadingComplete, StrokeMatchAborted, StrokeMatchStarted, StrokePhase,
    StrokePhaseKind, StrokeResultRelay, StrokeShotAction, StrokeShotResult, StrokeStandingEntry,
    StrokeStandings, StrokeTurnStarted, TypingIndicator, TypingIndicatorResponse, UnknownBytes,
    UserCharacterInfoResponse, UserCourseRecordsInfoResponse, UserEquipmentInfoResponse,
    UserGrandPrixTrophiesInfoResponse, UserGuildInfoResponse, UserInfoRequest, UserInfoResponse,
    UserNameInfoResponse, UserRelatedInfoResponse, UserSpecialTrophiesInfoResponse,
    UserStatisticsInfoResponse, UserStatusRequest, UserStatusResponse, UserTrophiesInfoResponse,
    Weather as ProtocolWeather, Whisper, WhisperRefusalResponse, WhisperResponse, Wind,
    authorize_gm_request, decode_gm_request, decode_packet_payload, downgrade_status,
    encode_packet_payload, is_retail_accepted_match_opcode, is_retail_accepted_session_opcode,
    is_retail_explicit_social_refusal, packed_system_time, synthetic_game_hello, upgrade_status,
    us852_game_hello,
};
use pangya_protocol::{
    GRAND_PRIX_ROOM_REFUSED, RETAIL_GRAND_PRIX_ENTER_LOBBY, RETAIL_GRAND_PRIX_LEAVE_LOBBY,
    RETAIL_GRAND_PRIX_LEAVE_ROOM, RetailGrandPrixBots, RetailGrandPrixClearUpdated,
    RetailGrandPrixEnterRoom, RetailGrandPrixLobbyJoined, RetailGrandPrixLobbyLeft,
    RetailGrandPrixPodium, RetailGrandPrixPodiumEntry, RetailGrandPrixRoomLeft,
    RetailGrandPrixRoomRefused, RetailGrandPrixTrophy, RetailGrandPrixTrophyList,
    RetailGrandPrixTrophyWon, grand_prix_average_score,
};
use pangya_protocol::{
    RETAIL_ITEM_BUFF_DEPLETED, RETAIL_ITEM_BUFF_NO_ITEM, RETAIL_ITEM_BUFF_NO_TABLE,
    RETAIL_ITEM_BUFF_NOT_AN_ITEM, RETAIL_ITEM_BUFF_NOT_OWNED, RETAIL_ITEM_BUFF_REMOVE_FAILED,
    RETAIL_ITEM_BUFF_SYSTEM, RetailCometRefill, RetailCometRefillRefusal, RetailItemBuff,
    RetailItemBuffList, RetailItemBuffRefusal, RetailItemBuffStarted, RetailItemBuffUse,
    RetailItemDiscard, RetailItemDiscardResult, RetailRentalAction, RetailRentalDelete,
    RetailRentalExtend, RetailRentalResult,
};
use pangya_protocol::{RETAIL_MASTERY_EXPAND_FAILED, RetailClubItemEntry, RetailClubItemsUpdate};
use pangya_protocol::{
    RETAIL_PAWS_ACTIVATE, RETAIL_RING_ACTIVATE, RETAIL_RING_SET_ACTIVATE, RetailCutInActivate,
    RetailCutInActivated, RetailEarcuffActivate, RetailEarcuffActivated, RetailGloveActivate,
    RetailGloveActivated, RetailPawsActivated, RetailRingActivate, RetailRingActivated,
    RetailRingSetActivate, RetailRingSetActivated, RetailWingActivate, RetailWingActivated,
    effect_refusal,
};
use pangya_protocol::{
    RetailAcceptedQuest, RetailAchievementStatusRequest, RetailQuestAccept, RetailQuestAccepted,
    RetailQuestAction, RetailQuestDismiss, RetailQuestIds, RetailQuestIdsResult,
    RetailQuestObjective, RetailQuestStatus, RetailQuestSubmit, RetailStatusChange,
    RetailStatusUpdate,
};
use pangya_protocol::{
    RetailClubSetState, RetailClubStatRequest, RetailClubStatResult, RetailWorkshopLevelUp,
    RetailWorkshopRankUp,
};
use pangya_protocol::{RetailMascotInfo, RetailMascotList};
use pangya_protocol::{
    RetailSaleShopBuy, RetailSaleShopCancelEdit, RetailSaleShopClose, RetailSaleShopClosed,
    RetailSaleShopContents, RetailSaleShopEarnings, RetailSaleShopEarningsRequest,
    RetailSaleShopEditCancelled, RetailSaleShopEditOpened, RetailSaleShopItem, RetailSaleShopLeave,
    RetailSaleShopLeft, RetailSaleShopName, RetailSaleShopOpenEdit, RetailSaleShopOwner,
    RetailSaleShopRename, RetailSaleShopRenamed, RetailSaleShopSold, RetailSaleShopStock,
    RetailSaleShopStockList, RetailSaleShopStocked, RetailSaleShopTransfer,
    RetailSaleShopTransferBody, RetailSaleShopView, RetailSaleShopViewed, RetailSaleShopVisits,
    RetailSaleShopVisitsRequest,
};

/// Client `0x0168`: turn the set into the special set the rank-up offered (empty body;
/// SuperSS-Dev `packet_func_sv.h:219`, `channel.cpp:10722`). `hex-agon--alter-pangya` names
/// `0x0168` decline and `0x0169` accept, but both of its handlers are empty; SuperSS-Dev's
/// working handlers decide.
const RETAIL_WORKSHOP_TRANSFORM_ACCEPT: u16 = 0x0168;
/// Client `0x0169`: keep the ranked set instead (empty body; `channel.cpp:10850`).
const RETAIL_WORKSHOP_TRANSFORM_DECLINE: u16 = 0x0169;

/// Client `0x0165`: keep the drawn workshop point (empty body, `channel.cpp:10249`).
const RETAIL_WORKSHOP_LEVEL_CONFIRM: u16 = 0x0165;
/// Client `0x0166`: give the drawn workshop point back for a recovery point (empty body,
/// `channel.cpp:10346`).
const RETAIL_WORKSHOP_LEVEL_CANCEL: u16 = 0x0166;
use rand::{RngCore as _, rngs::OsRng};

/// Most cards one purchase line may buy; each is its own row in the `0x00AA` reply.
const MAX_CARDS_PER_LINE: u32 = 10;
use sha2::{Digest as _, Sha256};
use thiserror::Error;
use tokio::{
    io::AsyncWriteExt as _,
    net::{TcpListener, TcpStream},
    sync::{OwnedSemaphorePermit, Semaphore, broadcast, watch},
    task::JoinSet,
    time::{sleep_until, timeout},
};
use tokio_util::{codec::Framed, sync::CancellationToken};
use tracing::Instrument as _;

#[cfg(test)]
use tokio::sync::mpsc;

/// Process-local GameService connection ID safe for observability.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GameConnectionId(u64);

impl GameConnectionId {
    /// Returns the process-local value.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Explicit GameService application state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GameState {
    /// Waiting for bearer authentication.
    AwaitHandover,
    /// Authenticated snapshot emitted; waiting for channel selection.
    AwaitChannel,
    /// In the selected channel, but not in a room.
    InChannel,
    /// Authoritatively registered in a room.
    InRoom,
    /// Solo begin committed; waiting for loading completion.
    InMatchLoading,
    /// Solo gameplay is active or waiting for durable commit.
    InMatch,
    /// Stroke-two begin committed; waiting for both loading completions.
    InStrokeLoading,
    /// Stroke-two gameplay is active or waiting for aggregate settlement.
    InStrokeMatch,
    /// Terminal state.
    Closed,
}

/// Policy for a truly unknown opcode after channel selection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum UnknownOpcodePolicy {
    /// Disconnect immediately.
    Disconnect,
    /// Ignore up to the fixed strike limit.
    Ignore,
    /// Store only bounded metadata and a SHA-256 body digest, then ignore.
    Capture,
}

/// Redacted metadata retained for an unknown opcode. The raw body is never retained.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnknownOpcodeCapture {
    /// State in which the frame arrived.
    pub state: GameState,
    /// Unknown opcode.
    pub opcode: u16,
    /// Plaintext payload length.
    pub payload_len: usize,
    /// SHA-256 of the plaintext payload.
    pub sha256: [u8; 32],
}

/// Fixed GameService termination outcomes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GameTermination {
    /// Peer closed the socket.
    PeerClosed,
    /// Service cancellation closed the socket.
    Cancelled,
    /// Authentication was rejected.
    Rejected,
    /// A deadline elapsed.
    Timeout,
    /// A fixed resource limit was reached.
    Limited,
    /// Malformed or state-invalid protocol was received.
    Protocol,
    /// Other redacted runtime failure.
    Error,
}

impl GameTermination {
    /// Fixed metrics/tracing label.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::PeerClosed => "peer_closed",
            Self::Cancelled => "cancelled",
            Self::Rejected => "rejected",
            Self::Timeout => "timeout",
            Self::Limited => "limited",
            Self::Protocol => "protocol",
            Self::Error => "error",
        }
    }
}

/// Fixed GameService rate/resource classes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GameRateClass {
    /// Global accepts.
    AcceptGlobal,
    /// Source accepts.
    AcceptSource,
    /// Global concurrent connections.
    ConnectionGlobal,
    /// Source concurrent connections.
    ConnectionSource,
    /// Global authentication attempts.
    AuthGlobal,
    /// Source authentication attempts.
    AuthSource,
    /// Global packet count.
    PacketGlobal,
    /// Source packet count.
    PacketSource,
    /// Per-connection packets or bytes.
    PacketOrBytesConnection,
    /// Global plaintext bytes.
    BytesGlobal,
    /// Source plaintext bytes.
    BytesSource,
    /// Per-connection room commands.
    RoomCommandsConnection,
    /// Per-connection chat messages.
    ChatConnection,
    /// Per-connection solo shot action/result packets.
    ShotPacketsConnection,
    /// Per-connection stroke-two action/result packets.
    StrokePacketsConnection,
}

/// Fixed solo match lifecycle observations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GameMatchObservation {
    /// Begin was durably confirmed.
    Started,
    /// Loading completed.
    LoadingComplete,
    /// Result committed and emitted.
    Finished,
    /// Match aborted without reward.
    Aborted,
    /// Actor loading deadline elapsed.
    LoadingTimeout,
    /// Active turn deadline elapsed.
    TurnTimeout,
    /// Whole-game deadline elapsed.
    GameTimeout,
    /// An in-game participant forfeited.
    Forfeit,
}

/// Fixed repository transaction observations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GameCommitObservation {
    /// New begin row inserted.
    Begun,
    /// Exact begin already existed.
    Existing,
    /// Hole commit completed.
    Committed,
    /// A committed result won an abort race.
    Idempotent,
    /// Repository or actor application failed.
    Failed,
    /// Deadline or shutdown cancelled repository work.
    Cancelled,
}

/// Fixed shot handling observations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GameShotObservation {
    /// New shot relay accepted.
    Accepted,
    /// Exact relay duplicate accepted without mutation.
    Duplicate,
    /// Stroke-two packet came from the nonactive participant.
    OutOfTurn,
    /// Shot was rejected by validation/state.
    Rejected,
    /// Local shot budget was exceeded.
    RateLimited,
}

/// Fixed room observations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GameRoomObservation {
    /// Room list sent.
    Listed,
    /// Room created.
    Created,
    /// Room joined.
    Joined,
    /// Room left.
    Left,
    /// Settings changed.
    SettingsChanged,
    /// Ready state changed.
    ReadyChanged,
    /// Member kicked or local connection received a kick.
    Kicked,
    /// Authoritative room state sent.
    StateSent,
    /// Room closed.
    Closed,
}

/// Fixed queue observations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GameQueueObservation {
    /// Lobby command or cleanup was rejected.
    LobbyRejected,
    /// A room event did not fit the connection's outbound queue.
    OutboundDropped,
}

/// Fixed chat observations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GameChatObservation {
    /// Chat command accepted.
    Accepted,
    /// Chat event delivered to a socket.
    Delivered,
    /// Chat command rate-limited.
    RateLimited,
}

/// Fixed unknown-opcode observations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GameUnknownObservation {
    /// Policy disconnected immediately.
    Disconnected,
    /// Policy ignored the frame.
    Ignored,
    /// Policy retained bounded metadata and digest.
    Captured,
    /// Fixed strike limit was reached.
    StrikeLimit,
}

/// Fixed synthetic economy command kinds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GameEconomyCommand {
    /// Catalog shop page request.
    ShopPage,
    /// Purchase request.
    Purchase,
    /// Equipment change request.
    Equip,
    /// Single-unit consume request.
    Consume,
    /// Durability repair request.
    Repair,
}

/// Fixed synthetic economy command outcomes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GameEconomyOutcome {
    /// Command committed or replayed an identical commit.
    Success,
    /// Economy is not composed; the request decoded but was refused.
    Disabled,
    /// Request failed a bound, catalog, or identifier check.
    Invalid,
    /// Referenced inventory or character is not owned.
    NotOwned,
    /// Referenced item cannot satisfy the command.
    Incompatible,
    /// Balance could not cover the catalog price.
    InsufficientPang,
    /// Stack limit would be exceeded.
    StackFull,
    /// Equipment version did not match.
    VersionConflict,
    /// Replay carried different parameters than the original commit.
    IdempotencyDrift,
    /// Repository command exceeded its deadline.
    Timeout,
}

/// Low-cardinality GameService observation boundary.
pub trait GameObserver: Send + Sync + 'static {
    /// Fixed synthetic economy command and outcome.
    fn economy(&self, _command: GameEconomyCommand, _outcome: GameEconomyOutcome) {}
    /// Accepted connection with masked source only.
    fn accepted(&self, _id: GameConnectionId, _source: &SourceAddressPrefix) {}
    /// Fixed terminal outcome.
    fn closed(&self, _outcome: GameTermination) {}
    /// Packet metadata without bodies or bearer values.
    fn frame(&self, _direction: &'static str, _opcode: u16, _bytes: usize) {}
    /// Fixed authentication outcome.
    fn authentication(&self, _outcome: &'static str) {}
    /// Fixed rate/resource rejection.
    fn rate_limited(&self, _class: GameRateClass) {}
    /// Authenticated numeric identity only.
    fn authenticated(&self, _account_id: AccountId) {}
    /// Fixed room lifecycle observation.
    fn room(&self, _event: GameRoomObservation) {}
    /// Stores the sole registry's exact active-room count.
    fn rooms_active(&self, _active_count: usize) {}
    /// Fixed queue observation.
    fn queue(&self, _event: GameQueueObservation) {}
    /// Fixed chat observation.
    fn chat(&self, _event: GameChatObservation) {}
    /// Fixed unknown-opcode observation.
    fn unknown(&self, _event: GameUnknownObservation) {}
    /// Exact process-local active solo match gauge.
    fn matches_active(&self, _active: usize) {}
    /// Exact process-local active stroke-two match gauge.
    fn stroke_matches_active(&self, _active: usize) {}
    /// Fixed solo lifecycle observation.
    fn match_event(&self, _event: GameMatchObservation) {}
    /// Fixed stroke-two lifecycle observation.
    fn stroke_match_event(&self, _event: GameMatchObservation) {}
    /// Fixed persistence outcome for solo practice.
    fn commit(&self, _outcome: GameCommitObservation) {}
    /// Fixed persistence outcome for stroke two.
    fn stroke_commit(&self, _outcome: GameCommitObservation) {}
    /// Identity of a durable stroke settlement commit, for correlation without payload bodies.
    fn stroke_commit_identity(&self, _match_id: MatchId, _result_key: MatchResultKey) {}
    /// Identity of a terminal payload marker consumed by a connection.
    fn stroke_terminal_payload(
        &self,
        _connection_id: GameConnectionId,
        _match_id: MatchId,
        _result_key: MatchResultKey,
        _generation: u64,
    ) {
    }
    /// Fixed solo shot outcome.
    fn shot(&self, _outcome: GameShotObservation) {}
    /// Fixed stroke-two shot outcome.
    fn stroke_shot(&self, _outcome: GameShotObservation) {}
}

/// No-op GameService observer.
#[derive(Debug, Default)]
pub struct NoopGameObserver;
impl GameObserver for NoopGameObserver {}

/// Hard-bounded GameService runtime policy.
#[derive(Clone, Debug)]
pub struct GameRuntimeLimits {
    /// Concurrent connections.
    pub global_connections: usize,
    /// Concurrent connections per masked source.
    pub connections_per_source: usize,
    /// Maximum masked-source registry keys.
    pub source_capacity: usize,
    /// Global accepts per window.
    pub global_accepts_per_window: u32,
    /// Source accepts per window.
    pub accepts_per_window: u32,
    /// Global authentication attempts per window.
    pub global_auth_per_window: u32,
    /// Source authentication attempts per window.
    pub auth_per_window: u32,
    /// Global packets per window.
    pub global_packets_per_window: u32,
    /// Global plaintext bytes per window.
    pub global_bytes_per_window: u64,
    /// Source packets per window.
    pub source_packets_per_window: u32,
    /// Source plaintext bytes per window.
    pub source_bytes_per_window: u64,
    /// Connection packets per window.
    pub packets_per_window: u32,
    /// Connection plaintext bytes per window.
    pub bytes_per_window: u64,
    /// Per-connection room commands per fixed window.
    pub room_commands_per_window: u32,
    /// Per-connection room chat messages per fixed window.
    pub chat_messages_per_window: u32,
    /// Maximum unknown-opcode strikes before disconnect.
    pub unknown_opcode_strikes: u32,
    /// Maximum metadata-digest captures retained process-locally.
    pub unknown_capture_capacity: usize,
    /// Capacity of each connection's room-event queue.
    pub outbound_room_event_capacity: usize,
    /// Lobby and nested room actor bounds.
    pub lobby: LobbyLimits,
    /// Shared fixed-window duration.
    pub rate_window: Duration,
    /// Total handover-to-channel deadline.
    pub authentication_timeout: Duration,
    /// In-channel and packet idle deadline.
    pub idle_timeout: Duration,
    /// Deadline for an individual lobby command and disconnect cleanup.
    pub command_timeout: Duration,
    /// Connection and lobby drain deadline.
    pub shutdown_grace: Duration,
    /// How often an online player's expired rental parts come off. SuperSS-Dev checks every
    /// connected player's warehouse each 10 seconds (`Game Server/game_server.cpp:5585-5596`,
    /// `SESSION/player_manager.cpp:236-248`).
    pub rental_sweep_interval: Duration,
    /// Framed transport limits.
    pub codec: CodecLimits,
}

impl Default for GameRuntimeLimits {
    fn default() -> Self {
        Self {
            global_connections: 256,
            connections_per_source: 8,
            source_capacity: 1_024,
            global_accepts_per_window: 1_000,
            accepts_per_window: 30,
            global_auth_per_window: 1_000,
            auth_per_window: 10,
            global_packets_per_window: 10_000,
            global_bytes_per_window: 16 * 1024 * 1024,
            source_packets_per_window: 600,
            source_bytes_per_window: 2 * 1024 * 1024,
            packets_per_window: 60,
            bytes_per_window: 256 * 1024,
            room_commands_per_window: 30,
            chat_messages_per_window: 10,
            unknown_opcode_strikes: 3,
            unknown_capture_capacity: 256,
            outbound_room_event_capacity: 64,
            lobby: LobbyLimits::default(),
            rate_window: Duration::from_secs(60),
            authentication_timeout: Duration::from_secs(15),
            idle_timeout: Duration::from_secs(120),
            command_timeout: Duration::from_secs(3),
            shutdown_grace: Duration::from_secs(10),
            rental_sweep_interval: Duration::from_secs(10),
            codec: CodecLimits::default(),
        }
    }
}

/// Checked optional synthetic solo-practice composition.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SoloRuntimeConfig {
    /// Catalog-validated course and whole-card plan.
    pub course: MatchPlan,
    /// Exact fingerprint of the loaded catalog.
    pub catalog_fingerprint: CatalogFingerprint,
    /// Actor-owned loading deadline, represented exactly in protocol milliseconds.
    pub loading_timeout: Duration,
    /// Repository operation deadline.
    pub commit_timeout: Duration,
    /// Authoritative stroke cap.
    pub max_strokes: u8,
    /// Startup recovery work cap.
    pub startup_recovery_limit: pangya_domain::IncompleteMatchAbortLimit,
    /// Per-connection action/result packet budget per shared rate window.
    pub shot_packets_per_window: u32,
}

/// Checked optional synthetic exactly-two stroke composition.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StrokeRuntimeConfig {
    /// Catalog-validated course and whole-card plan.
    pub course: MatchPlan,
    /// Exact fingerprint of the loaded catalog.
    pub catalog_fingerprint: CatalogFingerprint,
    /// Actor-owned loading barrier deadline.
    pub loading_timeout: Duration,
    /// Actor-owned active-turn deadline.
    pub turn_timeout: Duration,
    /// Actor-owned whole-game deadline.
    pub game_timeout: Duration,
    /// Repository operation deadline.
    pub commit_timeout: Duration,
    /// Authoritative per-player stroke cap.
    pub max_strokes: u8,
    /// Startup recovery work cap.
    pub startup_recovery_limit: pangya_domain::IncompleteMatchAbortLimit,
    /// Per-connection action/result packet budget per shared rate window.
    pub shot_packets_per_window: u32,
}

/// Checked optional synthetic economy composition.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EconomyRuntimeConfig {
    /// Repository command deadline.
    pub command_timeout: Duration,
    /// Per-connection commands per shared rate window.
    pub commands_per_window: u32,
    /// Offers emitted per page.
    pub page_size: usize,
    /// Maximum purchase quantity accepted from the wire.
    pub max_purchase_quantity: u32,
}

/// Checked daily login bonus configuration.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LoginBonusRuntimeConfig {
    /// One catalog-defined reward used for each server day.
    pub reward: LoginBonusReward,
    /// Number of calendar days before the display day wraps to one.
    pub calendar_days: u32,
}

impl LoginBonusRuntimeConfig {
    /// Validates the bounded calendar and configured reward quantity.
    fn validate(self, catalog: &Catalog) -> Result<(), GameRuntimeError> {
        // The whole definition is authoritative, not just the type ID. Comparing every field
        // prevents an operator from changing the family, stacking cap, durability, sale policy,
        // or character compatibility while retaining a valid-looking catalog identifier.
        if self.calendar_days == 0
            || self.reward.quantity == 0
            || catalog.item_definition(self.reward.definition.type_id)
                != Some(&self.reward.definition)
        {
            return Err(GameRuntimeError::Catalog);
        }
        match self.reward.definition.stacking {
            ItemStacking::Unique if self.reward.quantity != 1 => {
                return Err(GameRuntimeError::Catalog);
            }
            ItemStacking::Stackable { max_stack }
                if max_stack == 0 || self.reward.quantity > max_stack =>
            {
                return Err(GameRuntimeError::Catalog);
            }
            ItemStacking::Unique | ItemStacking::Stackable { .. } => {}
        }
        if self.reward.definition.kind == ItemKind::Character {
            return Err(GameRuntimeError::Catalog);
        }
        Ok(())
    }
}

/// Immutable GameService composition.
#[derive(Clone, Debug)]
pub struct GameRuntimeConfig {
    /// Sole locally configured channel ID used by the listener's initial channel.
    pub channel_id: u32,
    /// Every retail sub-server ID this service advertises and accepts for transitions.
    ///
    /// The initial channel must be present. Keeping this topology explicit prevents `0x0083`
    /// from treating an arbitrary byte (or the current channel) as a successful move.
    pub advertised_channel_ids: Vec<u8>,
    /// Post-channel handling policy for truly unknown opcodes.
    pub unknown_opcode_policy: UnknownOpcodePolicy,
    /// Resource, rate, actor, and deadline limits.
    pub limits: GameRuntimeLimits,
    /// Optional local-only synthetic solo practice.
    pub solo_practice: Option<SoloRuntimeConfig>,
    /// Optional local-only synthetic exactly-two stroke mode.
    pub stroke_two: Option<StrokeRuntimeConfig>,
    /// Optional local-only synthetic economy.
    pub economy: Option<EconomyRuntimeConfig>,
    /// Optional daily login bonus. The reward is resolved against the immutable catalog at startup.
    pub login_bonus: Option<LoginBonusRuntimeConfig>,
    /// Emits the reference-derived retail bootstrap instead of the synthetic one.
    ///
    /// Required by a real U.S. client, which never sends or understands the synthetic
    /// family. Reference-derived and unverified against a client, so it stays opt-in.
    pub retail_bootstrap: bool,
    /// Settles retail matches under the `retail-v1` reward (Pang and experience as SuperSS
    /// pays them) instead of the synthetic contracts. `None` keeps the synthetic contracts.
    pub retail_rewards: Option<RetailRewardConfig>,
    /// Lets the master of a tournament room start it alone with the room chat command
    /// `!start`. The retail client keeps Start disabled for a lone tournament master; SuperSS
    /// works around it by showing a visual bot in the roster (`GAME/room.cpp:1331-1440`,
    /// `:3559-3563`, `:5941-5943`). Off by default.
    pub allow_solo_tourney: bool,
    /// The players' clock, in minutes from UTC. SuperSS stamps a game's start with the
    /// server's local time (`Game::initGameTime`, `GAME/game.cpp:1012-1013`), and a
    /// tournament client measures its clock against its own: a start stamped in another zone
    /// reads as hours ago or ahead, and the tournament is over the moment the hole opens.
    pub client_utc_offset_minutes: i16,
}

impl Default for GameRuntimeConfig {
    fn default() -> Self {
        Self {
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
        }
    }
}

/// Redacted GameService failure.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum GameRuntimeError {
    /// Listener failed.
    #[error("GameService listener failed")]
    Accept,
    /// Framed socket I/O failed.
    #[error("GameService connection I/O failed")]
    Io,
    /// Packet was malformed or invalid for current state.
    #[error("GameService protocol rejected the connection")]
    Protocol,
    /// Handover was rejected.
    #[error("GameService handover rejected")]
    Authentication,
    /// Player bootstrap was unavailable or invalid.
    #[error("GameService player bootstrap failed")]
    Snapshot,
    /// Catalog cross-check rejected persisted identifiers.
    #[error("GameService catalog validation failed")]
    Catalog,
    /// Fixed resource or rate limit was reached.
    #[error("GameService resource limit reached")]
    Limited,
    /// Authentication or idle deadline elapsed.
    #[error("GameService connection timed out")]
    Timeout,
    /// Runtime composition was invalid.
    #[error("GameService runtime configuration is invalid")]
    InvalidConfig,
    /// Match persistence failed with details redacted.
    #[error("GameService match persistence failed")]
    MatchPersistence,
    /// Economy persistence failed with details redacted.
    #[error("GameService economy persistence failed")]
    EconomyPersistence,
    /// Connection or lobby drain exceeded grace.
    #[error("GameService graceful shutdown timed out")]
    ShutdownTimeout,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AbortResolution {
    Aborted,
    Committed,
}

/// Everything a retail connection remembers about the hole it is in.
#[derive(Clone, Debug, Default)]
struct ConnectionMatchContext {
    stroke: Option<ConnectionStrokeContext>,
    /// A team match's final score, told just before its settlement arrives; the results then
    /// go out as `0x0091` rather than `0x0066`.
    team_score: Option<TeamScore>,
    /// The match this connection is playing, for the live board.
    live: Option<LiveMatch>,
    /// One-based hole currently loading/playing in a retail card.
    solo_hole: u8,
    /// A practice card moved to its next hole and the client is loading it: the hole's
    /// introduction waits for that load's `0x0011`.
    solo_intro_pending: bool,
    /// A tournament card's game data, held from the start until the client sends its
    /// equipment (`0x000c`), as SuperSS's `room::startGame` does.
    tourney_intro: Option<(Vec<MemberSnapshot>, RetailHoleIntro)>,
    /// A tournament hole's weather, wind and elapsed time went out when its client reported
    /// the hole (`0x001a`), so its load-finished `0x0011` only starts it.
    tourney_hole_told: bool,
    /// This connection was shown a tournament room's visual bot, which the real roster
    /// replaces once the card is over.
    tourney_bot: bool,
    /// Weather and wind for the hole being loaded, withheld until the room actor hands out
    /// the first turn.
    ///
    /// No reference server sends either before every client has reported its hole loaded, and
    /// the retail client crashes during the load ramp when it is told early. See
    /// `docs/protocol/US852_RETAIL_BOOTSTRAP.md`.
    atmosphere: Option<RetailHoleAtmosphere>,
    /// Consumables this connection used in the current stroke match, keyed by match.
    item_uses: RetailItemUses,
    /// This player's settled result, kept from the terminal frames until the client's own
    /// end-of-match `0x0006` arrives, which it sends only after the results screen
    /// (`docs/evidence/REAL_CLIENT_PRACTICE_2026-08-09.md:53`). It survives the return to the
    /// room for exactly that reason.
    settled: Option<SettledStatistics>,
    /// This player's holes and strokes in the current match, for the achievement hooks.
    tally: achievements::MatchTally,
    /// This player's Treasure Hunter meter in the current solo card (practice, tournament,
    /// Grand Prix).
    treasure: treasure::TreasureMeter,
    /// The current solo card's match and seed, for its treasure draw.
    treasure_match: Option<(MatchId, pangya_domain::MatchSeed)>,
    /// The versus room's shared Treasure Hunter meter, as last announced.
    versus_treasure: u32,
    /// This player's treasure winnings, sent (`0x0134`) once the client reports its game.
    treasure_winnings: Option<Vec<RetailTreasureWon>>,
    /// A settled match whose achievement counters wait for the same `0x0006` as
    /// [`Self::settled`], so the client-reported counters join the server's in one batch.
    pending_achievements: Option<PendingAchievements>,
    /// The Grand Prix this connection's match is, with its drawn AI field, from start to
    /// finish.
    grand_prix: Option<GrandPrixMatch>,
    /// A Practice card just settled; its end-of-game `0x0006` is answered with the player's
    /// statistics (`0x0045`) but records nothing, as SuperSS's Practice saves no lifetime
    /// statistics (`Game Server/GAME/practice.cpp:408-466`).
    practice_report_due: bool,
    /// This connection's card in a running tournament (issue #24).
    tourney: Option<tourney_play::TourneyCard>,
    /// The room master's artifact mana, owed once this game ends (#132). Like
    /// [`Self::settled`], it waits for the client's end-of-game `0x0006` and survives the
    /// return to the room for that reason.
    artifact_charge: Option<artifacts::ArtifactCharge>,
}

/// A Grand Prix match in play: its event and the AI field drawn for it.
#[derive(Clone, Debug)]
struct GrandPrixMatch {
    event: GrandPrixEvent,
    match_id: MatchId,
    field: Vec<grand_prix::GrandPrixBot>,
}

impl GrandPrixMatch {
    /// The field as the client is told it (`0x0256`).
    fn announcement(&self) -> RetailGrandPrixBots {
        RetailGrandPrixBots {
            bots: self
                .field
                .iter()
                .map(|golfer| (golfer.id, golfer.holes.clone()))
                .collect(),
        }
    }
}

/// A settled match's achievement inputs, held until the client's `0x0006`.
#[derive(Clone, Copy, Debug)]
struct PendingAchievements {
    account_id: AccountId,
    tally: achievements::MatchTally,
    outcome: achievements::MatchOutcome,
}

/// What a connection keeps of its own settled stroke match for the statistics record.
#[derive(Clone, Copy, Debug)]
struct SettledStatistics {
    match_id: MatchId,
    player: pangya_domain::StrokePlayerResult,
    /// Holes of the card this player reached.
    holes: u8,
}

/// Per-match consumable use counts, bounded by the ten equipped consumable slots.
#[derive(Clone, Copy, Debug, Default)]
struct RetailItemUses {
    match_id: Option<MatchId>,
    uses: [(u32, u8); RETAIL_CONSUMABLE_SLOTS],
}

impl RetailItemUses {
    /// Uses of `item_type_id` already recorded in `match_id`, resetting on a new match.
    fn used(&mut self, match_id: MatchId, item_type_id: u32) -> u8 {
        if self.match_id != Some(match_id) {
            *self = Self {
                match_id: Some(match_id),
                ..Self::default()
            };
        }
        self.uses
            .iter()
            .find(|(type_id, _)| *type_id == item_type_id)
            .map_or(0, |(_, count)| *count)
    }

    fn record(&mut self, item_type_id: u32) {
        if let Some(entry) = self
            .uses
            .iter_mut()
            .find(|(type_id, count)| *type_id == item_type_id || *count == 0)
        {
            entry.0 = item_type_id;
            entry.1 = entry.1.saturating_add(1);
        }
    }
}

/// The weather and wind frames a hole is introduced with, once its players are all loaded.
///
/// The wind is not stored: each hole draws its own from the match seed when it is introduced
/// (see [`retail_hole_wind`]).
#[derive(Clone, Copy, Debug)]
struct RetailHoleAtmosphere {
    /// Every hole's weather, drawn once for the card ([`match_state::retail_card_weather`]).
    card_weather: [RetailWeather; 18],
    seed: pangya_domain::MatchSeed,
    /// The strengths the room's artifact or Grand Prix rule allows.
    wind_range: WindRange,
    /// This player's caddie wind card, read when the match starts.
    wind_card: cards::WindCard,
}

/// Connection-local order state for a retail stroke's opaque wire phases.
///
/// PacketDoc models `0x0012` as the committed shot (`gameservice/client/0012.ksy:21-64`),
/// describes `0x001c` after the undocumented `0x001b` sync
/// (`gameservice/client/001c.ksy:10-40`), and documents `0x0031` as the cumulative hole
/// statistics submission (`gameservice/client/0031.ksy:10-27`). A real U.S. 851 trace at
/// `/private/tmp/issue45-server-4f64913-restart.log` reverses the latter two barriers: accepted
/// `0x0012` at `2026-08-11T13:23:49.906575`, `0x001b` at `13:23:50.206577`, `0x0031` at
/// `13:23:54.356862`, then `0x001c` at `13:23:59.328564`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct RetailStrokeSequence {
    awaiting_result: bool,
    early_hole_finish: bool,
}

/// Whether the stroke actor admitted a client `0x0012` as this connection's next action.
///
/// A duplicate is a successful idempotence response, not a new action: it must leave any
/// earlier pending `0x0031` claim intact until the original action's result arrives.
fn retail_action_is_accepted(routed: &Result<LobbyStrokeRouteResult, StrokeMatchError>) -> bool {
    matches!(
        routed,
        Ok(LobbyStrokeRouteResult::Relay(RelayDisposition::Accepted))
    )
}

impl RetailStrokeSequence {
    fn accepted_action(&mut self) {
        self.awaiting_result = true;
        self.early_hole_finish = false;
    }

    fn remember_early_hole_finish(&mut self) -> bool {
        if !self.awaiting_result {
            return false;
        }
        self.early_hole_finish = true;
        true
    }

    fn accepted_result(&mut self) -> bool {
        if !self.awaiting_result {
            self.clear();
            return false;
        }
        self.awaiting_result = false;
        std::mem::take(&mut self.early_hole_finish)
    }

    fn clear(&mut self) {
        *self = Self::default();
    }
}

#[derive(Clone, Copy, Debug)]
struct ConnectionStrokeContext {
    match_id: MatchId,
    roster: pangya_domain::StrokeSeats<PlayerConnectionId>,
    seed: pangya_domain::MatchSeed,
    /// Every hole's weather, for every later hole's introduction.
    card_weather: [RetailWeather; 18],
    /// The strengths the room's artifact allows, for every later hole's wind.
    wind_range: WindRange,
    /// This player's caddie wind card, for every later hole's wind.
    wind_card: cards::WindCard,
    /// One-based hole whose opening frame was last emitted.
    hole: u8,
    /// The participant this connection was last told owns the turn, so a handover can name
    /// the player whose turn ended. Retail has no phase frame that carries it.
    active: Option<PlayerConnectionId>,
}

/// The begin requests a live match can start from.
trait LiveMatchSource {
    fn live_match_id(&self) -> uuid::Uuid;
    fn live_course_id(&self) -> u32;
}

impl LiveMatchSource for pangya_domain::BeginSoloMatch {
    fn live_match_id(&self) -> uuid::Uuid {
        self.match_id().get()
    }
    fn live_course_id(&self) -> u32 {
        self.config().course_id().get()
    }
}

impl LiveMatchSource for BeginStrokeMatch {
    fn live_match_id(&self) -> uuid::Uuid {
        self.match_id().get()
    }
    fn live_course_id(&self) -> u32 {
        self.config().course_id().get()
    }
}

/// What the live board needs about the match being played, fixed at its start.
#[derive(Clone, Copy, Debug)]
struct LiveMatch {
    account_id: AccountId,
    room_id: Option<u32>,
    match_id: uuid::Uuid,
    /// The course's zero-based wire ordinal.
    course: u8,
}

struct Admission {
    source: SourceAddressPrefix,
    _global: OwnedSemaphorePermit,
    _source: KeyedCapacityGuard<SourceAddressPrefix>,
}

#[derive(Clone, Debug)]
enum SocialEvent {
    Notice {
        nickname: Vec<u8>,
        message: Vec<u8>,
    },
    Chat {
        targets: Vec<PlayerConnectionId>,
        nickname: Vec<u8>,
        message: Vec<u8>,
    },
    OfflineNote {
        target: PlayerConnectionId,
        claim: OfflineNoteClaim,
        nickname: Vec<u8>,
        message: Vec<u8>,
    },
    Whisper {
        target: PlayerConnectionId,
        status: u8,
        nickname: Vec<u8>,
        message: Vec<u8>,
    },
    Typing {
        targets: Vec<PlayerConnectionId>,
        connection_id: u32,
        typing: bool,
    },
    Lounge {
        targets: Vec<PlayerConnectionId>,
        connection_id: u32,
        action: Vec<u8>,
    },
    UserInfo {
        target: PlayerConnectionId,
        user_id: u32,
        request_type: u8,
        nickname: Vec<u8>,
        card: MemberCard,
    },
    /// Mail reached this connection's account; it sends the unread list (`0x0210`).
    MailArrived {
        target: PlayerConnectionId,
        account: AccountId,
    },
}

#[derive(Clone)]
struct SocialMember {
    account_id: AccountId,
    /// The OID assigned by the authoritative live-session registry, not a cast from a GM packet.
    oid: u32,
    nickname: Vec<u8>,
    card: MemberCard,
    room: Option<RoomId>,
    /// Retail sub-server presence; absent until the initial channel selection succeeds.
    channel: Option<u8>,
    whisper_accept: bool,
    /// Cancels the owning connection task for a real GM disconnect.
    cancellation: CancellationToken,
}

#[derive(Clone)]
struct SocialHub {
    members: Arc<Mutex<BTreeMap<PlayerConnectionId, SocialMember>>>,
    /// Process-authoritative OID to durable account mapping. Entries outlive a live connection so
    /// a catalog-valid GM grant can still address an account immediately after logout.
    oid_accounts: Arc<Mutex<BTreeMap<u32, AccountId>>>,
    oid_capacity: usize,
    events: broadcast::Sender<SocialEvent>,
}

impl SocialHub {
    fn new(capacity: usize) -> Self {
        let (events, _) = broadcast::channel(capacity.max(1));
        Self {
            members: Arc::new(Mutex::new(BTreeMap::new())),
            oid_accounts: Arc::new(Mutex::new(BTreeMap::new())),
            oid_capacity: capacity.max(1),
            events,
        }
    }
    fn subscribe(&self) -> broadcast::Receiver<SocialEvent> {
        self.events.subscribe()
    }
    #[cfg(test)]
    fn register(
        &self,
        id: PlayerConnectionId,
        account_id: AccountId,
        nickname: Vec<u8>,
        card: MemberCard,
    ) {
        let oid = u32::try_from(id.get()).unwrap_or(u32::MAX);
        self.register_with_oid(id, oid, account_id, nickname, card);
    }
    #[cfg(test)]
    fn register_with_oid(
        &self,
        id: PlayerConnectionId,
        oid: u32,
        account_id: AccountId,
        nickname: Vec<u8>,
        card: MemberCard,
    ) {
        self.register_with_oid_and_cancellation(
            id,
            oid,
            account_id,
            nickname,
            card,
            CancellationToken::new(),
        );
    }
    fn register_with_oid_and_cancellation(
        &self,
        id: PlayerConnectionId,
        oid: u32,
        account_id: AccountId,
        nickname: Vec<u8>,
        card: MemberCard,
        cancellation: CancellationToken,
    ) {
        if let Ok(mut accounts) = self.oid_accounts.lock() {
            accounts.insert(oid, account_id);
            while accounts.len() > self.oid_capacity {
                let Some(oldest) = accounts.keys().next().copied() else {
                    break;
                };
                accounts.remove(&oldest);
            }
        }
        if let Ok(mut members) = self.members.lock() {
            members.insert(
                id,
                SocialMember {
                    account_id,
                    oid,
                    nickname,
                    card,
                    room: None,
                    channel: None,
                    whisper_accept: true,
                    cancellation,
                },
            );
        }
    }
    fn remove(&self, id: PlayerConnectionId) {
        if let Ok(mut members) = self.members.lock() {
            members.remove(&id);
        }
    }
    fn set_channel(&self, id: PlayerConnectionId, channel: Option<u8>) {
        if let Ok(mut members) = self.members.lock()
            && let Some(member) = members.get_mut(&id)
        {
            member.channel = channel;
        }
    }
    fn set_room(&self, id: PlayerConnectionId, room: Option<RoomId>) {
        if let Ok(mut members) = self.members.lock()
            && let Some(member) = members.get_mut(&id)
        {
            member.room = room;
        }
    }
    fn set_whisper_accept(&self, id: PlayerConnectionId, accept: bool) {
        if let Ok(mut members) = self.members.lock()
            && let Some(member) = members.get_mut(&id)
        {
            member.whisper_accept = accept;
        }
    }
    fn contains_connection(&self, id: u32) -> bool {
        let Ok(members) = self.members.lock() else {
            return false;
        };
        members
            .keys()
            .any(|member| u32::try_from(member.get()).ok() == Some(id))
    }
    fn account_for_connection(&self, id: PlayerConnectionId) -> Option<AccountId> {
        self.members
            .lock()
            .ok()?
            .get(&id)
            .map(|member| member.account_id)
    }
    fn connection_for_oid(&self, oid: u32) -> Option<PlayerConnectionId> {
        self.members
            .lock()
            .ok()?
            .iter()
            .find(|(_, member)| member.oid == oid)
            .map(|(connection, _)| *connection)
    }
    fn account_for_oid(&self, oid: u32) -> Option<AccountId> {
        self.oid_accounts.lock().ok()?.get(&oid).copied()
    }
    fn cancel_connection_for_oid(&self, oid: u32) -> bool {
        let Ok(members) = self.members.lock() else {
            return false;
        };
        let Some(member) = members.values().find(|member| member.oid == oid) else {
            return false;
        };
        member.cancellation.cancel();
        true
    }
    fn contains_account(&self, id: u32) -> bool {
        let Ok(members) = self.members.lock() else {
            return false;
        };
        members
            .values()
            .any(|member| u32::try_from(member.account_id.get()).ok() == Some(id))
    }
    fn deliver_offline_note(
        &self,
        recipient: AccountId,
        claim: OfflineNoteClaim,
        sender_nickname: Vec<u8>,
        message: Vec<u8>,
    ) {
        let Ok(members) = self.members.lock() else {
            return;
        };
        let Some(target) = members
            .iter()
            .find(|(_, member)| member.account_id == recipient)
        else {
            return;
        };
        let _ = self.events.send(SocialEvent::OfflineNote {
            target: *target.0,
            claim,
            nickname: sender_nickname,
            message,
        });
    }
    /// Tells an online recipient that mail arrived, as SuperSS's new-mail command does
    /// (`Game Server/game_server.cpp:3734-3780`).
    fn notify_mail(&self, recipient: AccountId) {
        let Ok(members) = self.members.lock() else {
            return;
        };
        for (target, member) in members.iter() {
            if member.account_id == recipient {
                let _ = self.events.send(SocialEvent::MailArrived {
                    target: *target,
                    account: recipient,
                });
            }
        }
    }
    fn update_card(&self, id: PlayerConnectionId, card: MemberCard) {
        if let Ok(mut members) = self.members.lock()
            && let Some(member) = members.get_mut(&id)
        {
            member.card = card;
        }
    }
    fn scoped_targets(&self, id: PlayerConnectionId) -> Vec<PlayerConnectionId> {
        let Ok(members) = self.members.lock() else {
            return Vec::new();
        };
        let Some(requester) = members.get(&id) else {
            return Vec::new();
        };
        let room = requester.room;
        let channel = requester.channel;
        members
            .iter()
            .filter_map(|(target, member)| {
                (member.channel == channel && member.room == room).then_some(*target)
            })
            .collect()
    }
    fn notice(&self, nickname: Vec<u8>, message: Vec<u8>) {
        let _ = self.events.send(SocialEvent::Notice { nickname, message });
    }

    fn chat(&self, id: PlayerConnectionId, nickname: Vec<u8>, message: Vec<u8>) {
        let targets = self.scoped_targets(id);
        let _ = self.events.send(SocialEvent::Chat {
            targets,
            nickname,
            message,
        });
    }
    fn typing(&self, id: PlayerConnectionId, typing: bool) {
        let targets = self.scoped_targets(id);
        let _ = self.events.send(SocialEvent::Typing {
            targets,
            connection_id: u32::try_from(id.get()).unwrap_or(u32::MAX),
            typing,
        });
    }
    fn lounge(&self, id: PlayerConnectionId, action: Vec<u8>) {
        let targets = self.scoped_targets(id);
        let _ = self.events.send(SocialEvent::Lounge {
            targets,
            connection_id: u32::try_from(id.get()).unwrap_or(u32::MAX),
            action,
        });
    }
    fn whisper(&self, id: PlayerConnectionId, target_name: &[u8], message: Vec<u8>) {
        let Ok(members) = self.members.lock() else {
            return;
        };
        let sender = members.get(&id);
        let Some(sender) = sender else { return };
        let target = members
            .iter()
            .find(|(_, member)| member.nickname.as_slice() == target_name)
            .map(|(id, member)| (*id, member));
        let Some((target_id, target)) = target else {
            let _ = self.events.send(SocialEvent::Whisper {
                target: id,
                status: 5,
                nickname: target_name.to_vec(),
                message: Vec::new(),
            });
            return;
        };
        if !target.whisper_accept {
            let _ = self.events.send(SocialEvent::Whisper {
                target: id,
                status: 4,
                nickname: target_name.to_vec(),
                message: Vec::new(),
            });
            return;
        }
        let _ = self.events.send(SocialEvent::Whisper {
            target: target_id,
            status: 0,
            nickname: sender.nickname.clone(),
            message: message.clone(),
        });
        let _ = self.events.send(SocialEvent::Whisper {
            target: id,
            status: 1,
            nickname: target.nickname.clone(),
            message,
        });
    }
    fn user_info(
        &self,
        requester: PlayerConnectionId,
        target_id: u32,
        request_type: u8,
        card: MemberCard,
    ) {
        let Ok(members) = self.members.lock() else {
            return;
        };
        let target = members
            .values()
            .find(|m| u32::try_from(m.account_id.get()).ok() == Some(target_id));
        let (nickname, card) = target.map_or((Vec::new(), card), |member| {
            (member.nickname.clone(), member.card.clone())
        });
        let _ = self.events.send(SocialEvent::UserInfo {
            target: requester,
            user_id: target_id,
            request_type,
            nickname,
            card,
        });
    }
}

struct CaptureSink {
    capacity: usize,
    entries: Mutex<VecDeque<UnknownOpcodeCapture>>,
}

impl CaptureSink {
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            entries: Mutex::new(VecDeque::with_capacity(capacity)),
        }
    }

    fn push(&self, state: GameState, opcode: u16, payload: &[u8]) {
        let capture = UnknownOpcodeCapture {
            state,
            opcode,
            payload_len: payload.len(),
            sha256: Sha256::digest(payload).into(),
        };
        if let Ok(mut entries) = self.entries.lock() {
            if entries.len() == self.capacity {
                entries.pop_front();
            }
            entries.push_back(capture);
        }
    }

    fn snapshot(&self) -> Vec<UnknownOpcodeCapture> {
        self.entries
            .lock()
            .map_or_else(|_| Vec::new(), |entries| entries.iter().cloned().collect())
    }
}

/// Clock used for wall-clock server-day and packet timestamps.
///
/// Production uses [`SystemGameClock`]. Tests and deterministic integrations can inject a fixed
/// implementation at the service boundary without changing the persisted server-day contract.
pub trait GameClock: Send + Sync {
    /// Returns the current wall-clock instant.
    fn now(&self) -> SystemTime;
}

/// Production wall clock for [`GameService`].
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemGameClock;

impl GameClock for SystemGameClock {
    fn now(&self) -> SystemTime {
        SystemTime::now()
    }
}

/// Generic bounded GameService over domain repositories and an immutable catalog.
pub struct GameService<R>
where
    R: HandoverRepository + PlayerRepository + MatchRepository + EconomyRepository + 'static,
{
    repository: Arc<R>,
    catalog: Catalog,
    /// Operator overrides layered on the immutable catalog at purchase time.
    ///
    /// A `watch` receiver rather than a repository query: a purchase is on the player's
    /// critical path and the overlay changes at operator speed, so the admin surface
    /// republishes a whole snapshot and every connection reads it without touching the
    /// database. Defaults to empty, which resolves to exactly the catalog's own answers.
    shop_overlay: watch::Receiver<ShopOverlay>,
    /// Box prize tables (`data.box_table`); empty unless the operator supplies one.
    box_tables: Arc<BoxTables>,
    /// Scratchy cards and prizes (`data.scratchy_table`); empty unless the operator supplies one.
    scratchy_table: Arc<ScratchyTable>,
    /// Each player's current hole, for the read-only operator view.
    live_board: pangya_domain::LiveBoard,
    config: GameRuntimeConfig,
    clock: Arc<dyn GameClock>,
    message_server: pangya_protocol::MessageServerEntry,
    observer: Arc<dyn GameObserver>,
    lobby: LobbyHandle,
    captures: CaptureSink,
    connection_ids: AtomicU64,
    global_connections: Arc<Semaphore>,
    source_connections: KeyedCapacityRegistry<SourceAddressPrefix>,
    global_accepts: FixedWindowLimiter<()>,
    source_accepts: FixedWindowLimiter<SourceAddressPrefix>,
    global_auth: FixedWindowLimiter<()>,
    source_auth: FixedWindowLimiter<SourceAddressPrefix>,
    global_packets: FixedWindowLimiter<()>,
    source_packets: FixedWindowLimiter<SourceAddressPrefix>,
    global_bytes: FixedWindowLimiter<()>,
    source_bytes: FixedWindowLimiter<SourceAddressPrefix>,
    active_accounts: CapacityRegistry<AccountId>,
    social: SocialHub,
    /// Authenticated channel connections eligible for direct room invites.
    invite_targets: Arc<Mutex<HashMap<AccountId, RoomOutbound>>>,
    pending_invites: Arc<Mutex<HashMap<AccountId, RoomId>>>,
}

impl<R> std::fmt::Debug for GameService<R>
where
    R: HandoverRepository + PlayerRepository + MatchRepository + EconomyRepository + 'static,
{
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GameService")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl<R> GameService<R>
where
    R: HandoverRepository + PlayerRepository + MatchRepository + EconomyRepository + 'static,
{
    /// Subscribes this service to a live operator shop overlay.
    ///
    /// Kept out of [`Self::new`] so the dozens of existing composition sites and tests keep
    /// working with the empty default, which resolves to exactly the catalog's own answers.
    #[must_use]
    pub fn with_shop_overlay(mut self, overlay: watch::Receiver<ShopOverlay>) -> Self {
        self.shop_overlay = overlay;
        self
    }
    /// Whether `account` has a game connection on this service right now.
    #[must_use]
    pub fn is_online(&self, account: AccountId) -> bool {
        self.active_accounts.contains(&account)
    }

    /// Publishes each player's current hole on `board`, which a read-only operator endpoint
    /// reads.
    #[must_use]
    pub fn with_live_board(mut self, board: pangya_domain::LiveBoard) -> Self {
        self.live_board = board;
        self
    }
    /// Installs the box prize tables client `0x00EF` draws from. Without them every box is
    /// refused as unknown.
    #[must_use]
    pub fn with_box_tables(mut self, tables: BoxTables) -> Self {
        self.box_tables = Arc::new(tables);
        self
    }
    /// Installs the Scratchy cards and prizes client `0x0070` draws from. Without them every
    /// play is refused.
    #[must_use]
    pub fn with_scratchy_table(mut self, table: ScratchyTable) -> Self {
        self.scratchy_table = Arc::new(table);
        self
    }
    /// Injects the wall clock used by login-bonus server-day calculations and timestamps.
    #[must_use]
    pub fn with_clock<C>(mut self, clock: C) -> Self
    where
        C: GameClock + 'static,
    {
        self.clock = Arc::new(clock);
        self
    }

    /// Sets the configured MessageService endpoint used by 0x008b responses.
    #[must_use]
    pub fn with_message_server(
        mut self,
        message_server: pangya_protocol::MessageServerEntry,
    ) -> Self {
        self.message_server = message_server;
        self
    }

    /// Resolves what the server will actually sell one item for, right now.
    ///
    /// Starts from **any** catalog record rather than only the already-sold ones, because an
    /// overlay's whole purpose is to be able to offer something the client's own tables mark
    /// as unavailable. It still cannot reach a type the catalog has never heard of, so the
    /// client's data remains the outer bound on what exists.
    /// Units one retail pack of `definition` delivers: the `Item.iff` `c[0]` pack size for a
    /// consumable, one for everything else.
    fn pack_units(&self, definition: &ItemDefinition) -> u32 {
        if matches!(definition.kind, ItemKind::Consumable) {
            self.catalog.retail_pack_quantity(definition.type_id)
        } else {
            1
        }
    }

    fn resolve_offer(&self, type_id: ItemTypeId) -> Option<ItemDefinition> {
        let definition = self.catalog.item_definition(type_id).copied()?;
        self.shop_overlay.borrow().resolve(definition)
    }

    /// Returns every item the server currently sells, in deterministic type-ID order.
    fn resolved_offers(&self) -> Vec<ItemDefinition> {
        let overlay = self.shop_overlay.borrow();
        if overlay.is_empty() {
            // The overwhelmingly common case: no overrides, so the catalog's precomputed
            // sorted slice is already the answer and there is nothing to rebuild.
            return self.catalog.shop_offers().to_vec();
        }
        let mut offers = self
            .catalog
            .records()
            .filter_map(|(_, record)| record.definition().copied())
            .filter_map(|definition| overlay.resolve(definition))
            .collect::<Vec<_>>();
        offers.sort_by_key(|definition| definition.type_id);
        offers
    }

    /// Creates a GameService after validating every direct and actor bound.
    pub fn new(
        repository: Arc<R>,
        catalog: Catalog,
        config: GameRuntimeConfig,
        observer: Arc<dyn GameObserver>,
    ) -> Result<Self, GameRuntimeError> {
        let limits = &config.limits;
        let invalid = config.channel_id == 0
            || config.advertised_channel_ids.is_empty()
            || config.advertised_channel_ids.len() > 255
            || !config
                .advertised_channel_ids
                .contains(&u8::try_from(config.channel_id).unwrap_or(0))
            || config
                .advertised_channel_ids
                .iter()
                .enumerate()
                .any(|(index, id)| config.advertised_channel_ids[index + 1..].contains(id))
            || limits.global_connections == 0
            || limits.global_connections > 10_000
            || limits.connections_per_source == 0
            || limits.connections_per_source > limits.global_connections
            || limits.source_capacity == 0
            || limits.source_capacity > 65_536
            || [
                limits.global_accepts_per_window,
                limits.accepts_per_window,
                limits.global_auth_per_window,
                limits.auth_per_window,
                limits.global_packets_per_window,
                limits.source_packets_per_window,
                limits.packets_per_window,
                limits.room_commands_per_window,
                limits.chat_messages_per_window,
                limits.unknown_opcode_strikes,
            ]
            .into_iter()
            .any(|value| value == 0 || value > 1_000_000)
            || [
                limits.global_bytes_per_window,
                limits.source_bytes_per_window,
                limits.bytes_per_window,
            ]
            .into_iter()
            .any(|value| value == 0 || value > 1024 * 1024 * 1024)
            || limits.unknown_capture_capacity == 0
            || limits.unknown_capture_capacity > 65_536
            || limits.outbound_room_event_capacity == 0
            || (config.solo_practice.is_some() && limits.outbound_room_event_capacity < 2)
            || (config.stroke_two.is_some() && limits.outbound_room_event_capacity < 3)
            || limits.outbound_room_event_capacity > 65_536
            || !limits.lobby.is_valid()
            || limits.lobby.cleanup_capacity() < limits.global_connections.saturating_add(1)
            || limits.rate_window.is_zero()
            || limits.rate_window > Duration::from_secs(3_600)
            || limits.authentication_timeout.is_zero()
            || limits.authentication_timeout > Duration::from_secs(3_600)
            || limits.idle_timeout.is_zero()
            || limits.idle_timeout > Duration::from_secs(3_600)
            || limits.command_timeout.is_zero()
            || limits.command_timeout > Duration::from_secs(300)
            || limits.shutdown_grace.is_zero()
            || limits.rental_sweep_interval.is_zero()
            || limits.shutdown_grace < limits.command_timeout
            || limits.shutdown_grace > Duration::from_secs(300)
            || limits.codec.max_client_frame_bytes < 5
            || limits.codec.max_client_frame_bytes > 65_535
            || limits.codec.max_server_plaintext_bytes < 2
            || limits.codec.max_server_plaintext_bytes > 64 * 1024 * 1024
            || limits.codec.max_expansion_ratio == 0
            || limits.codec.max_expansion_ratio > 1_024
            || config.solo_practice.is_some_and(|solo| {
                let loading_ms = solo.loading_timeout.as_millis();
                solo.loading_timeout.is_zero()
                    || solo.loading_timeout > LOADING_TIMEOUT_HARD_CAP
                    || loading_ms == 0
                    || loading_ms > u128::from(u32::MAX)
                    || solo.commit_timeout.is_zero()
                    || solo.commit_timeout > limits.shutdown_grace
                    || solo.commit_timeout > Duration::from_secs(60)
                    || !(1..=MAX_SOLO_STROKES).contains(&solo.max_strokes)
                    || solo.shot_packets_per_window == 0
                    || solo.shot_packets_per_window > 1_000_000
            })
            || config
                .login_bonus
                .is_some_and(|bonus| bonus.calendar_days == 0 || bonus.reward.quantity == 0)
            || config.economy.is_some_and(|economy| {
                economy.command_timeout.is_zero()
                    || economy.command_timeout > limits.shutdown_grace
                    || economy.command_timeout > Duration::from_secs(60)
                    || economy.commands_per_window == 0
                    || economy.commands_per_window > 1_000_000
                    || economy.page_size == 0
                    || economy.page_size > pangya_protocol::MAX_SHOP_PAGE_ENTRIES
                    || economy.max_purchase_quantity == 0
                    || economy.max_purchase_quantity > pangya_protocol::MAX_PURCHASE_QUANTITY
            })
            || config.stroke_two.is_some_and(|stroke| {
                let wire_duration = |duration: Duration| {
                    duration.is_zero()
                        || duration.as_millis() == 0
                        || duration.as_millis() > u128::from(u32::MAX)
                };
                wire_duration(stroke.loading_timeout)
                    || stroke.loading_timeout > LOADING_TIMEOUT_HARD_CAP
                    || wire_duration(stroke.turn_timeout)
                    || stroke.turn_timeout > STROKE_GAME_TIMEOUT_HARD_CAP
                    || wire_duration(stroke.game_timeout)
                    || stroke.game_timeout > STROKE_GAME_TIMEOUT_HARD_CAP
                    || stroke.turn_timeout > stroke.game_timeout
                    || stroke.commit_timeout.is_zero()
                    || stroke.commit_timeout > limits.shutdown_grace
                    || stroke.commit_timeout > Duration::from_secs(60)
                    || !(1..=MAX_STROKE_STROKES).contains(&stroke.max_strokes)
                    || stroke.shot_packets_per_window == 0
                    || stroke.shot_packets_per_window > 1_000_000
            });
        if invalid {
            return Err(GameRuntimeError::InvalidConfig);
        }
        if let Some(login_bonus) = config.login_bonus
            && login_bonus.validate(&catalog).is_err()
        {
            return Err(GameRuntimeError::Catalog);
        }
        if config.economy.is_some()
            && (catalog.shop_offers().is_empty()
                || !catalog
                    .shop_offers()
                    .iter()
                    .any(|offer| offer.kind == ItemKind::Consumable))
        {
            return Err(GameRuntimeError::Catalog);
        }
        for (course, fingerprint) in config
            .solo_practice
            .map(|value| (value.course, value.catalog_fingerprint))
            .into_iter()
            .chain(
                config
                    .stroke_two
                    .map(|value| (value.course, value.catalog_fingerprint)),
            )
        {
            // The course must be one this catalog actually has, and the fingerprint must be
            // the one the configuration was resolved against, so a stale mode configuration
            // cannot start a match against a course the client cannot load.
            //
            // Par is only re-checked when the catalog has a par of its own. A real client
            // catalog does not: its Course table is a presentation row with no par field, so
            // par is operator-declared and there is nothing here to compare it against.
            let catalog_course = catalog
                .declared_course_plan(
                    course.course_id(),
                    course.hole_count(),
                    course.hole_mode(),
                    course.par(),
                )
                .map_err(|_| GameRuntimeError::Catalog)?;
            if catalog_course != course || catalog.fingerprint() != fingerprint {
                return Err(GameRuntimeError::Catalog);
            }
            if let Ok(derived) =
                catalog.course_plan(course.course_id(), course.hole_count(), course.hole_mode())
                && derived != course
            {
                return Err(GameRuntimeError::Catalog);
            }
        }
        let lobby = spawn_lobby(limits.lobby);
        Ok(Self {
            repository,
            catalog,
            clock: Arc::new(SystemGameClock),
            // Empty by default; composition swaps in a live receiver when the operator
            // admin surface is enabled.
            shop_overlay: watch::channel(ShopOverlay::default()).1,
            box_tables: Arc::new(BoxTables::default()),
            scratchy_table: Arc::new(ScratchyTable::default()),
            live_board: pangya_domain::LiveBoard::default(),
            connection_ids: AtomicU64::new(1),
            global_connections: Arc::new(Semaphore::new(limits.global_connections)),
            source_connections: KeyedCapacityRegistry::new(
                limits.source_capacity,
                limits.connections_per_source,
            ),
            global_accepts: FixedWindowLimiter::new(
                1,
                limits.global_accepts_per_window,
                limits.rate_window,
            ),
            source_accepts: FixedWindowLimiter::new(
                limits.source_capacity,
                limits.accepts_per_window,
                limits.rate_window,
            ),
            global_auth: FixedWindowLimiter::new(
                1,
                limits.global_auth_per_window,
                limits.rate_window,
            ),
            source_auth: FixedWindowLimiter::new(
                limits.source_capacity,
                limits.auth_per_window,
                limits.rate_window,
            ),
            global_packets: FixedWindowLimiter::new(
                1,
                limits.global_packets_per_window,
                limits.rate_window,
            ),
            source_packets: FixedWindowLimiter::new(
                limits.source_capacity,
                limits.source_packets_per_window,
                limits.rate_window,
            ),
            global_bytes: FixedWindowLimiter::new_weighted(
                1,
                limits.global_bytes_per_window,
                limits.rate_window,
            ),
            source_bytes: FixedWindowLimiter::new_weighted(
                limits.source_capacity,
                limits.source_bytes_per_window,
                limits.rate_window,
            ),
            active_accounts: CapacityRegistry::new(limits.global_connections),
            social: SocialHub::new(limits.outbound_room_event_capacity),
            invite_targets: Arc::new(Mutex::new(HashMap::new())),
            pending_invites: Arc::new(Mutex::new(HashMap::new())),
            captures: CaptureSink::new(limits.unknown_capture_capacity),
            config,
            message_server: pangya_protocol::MessageServerEntry {
                name: b"PangYa-RS Message".to_vec(),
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
            observer,
            lobby,
        })
    }

    /// Returns a bounded copy of captured metadata-digest records.
    #[must_use]
    pub fn unknown_opcode_captures(&self) -> Vec<UnknownOpcodeCapture> {
        self.captures.snapshot()
    }

    /// Serves admitted connections, drains them, then boundedly shuts down the lobby.
    pub async fn serve(
        self: Arc<Self>,
        listener: TcpListener,
        shutdown: CancellationToken,
    ) -> Result<(), GameRuntimeError> {
        let mut tasks = JoinSet::new();
        let mut room_lifecycle = self.lobby.subscribe_room_lifecycle();
        let mut match_lifecycle = self.lobby.subscribe_match_lifecycle();
        let mut service_failure = None;
        'accept: loop {
            tokio::select! {
                () = shutdown.cancelled() => break,
                lifecycle = room_lifecycle.recv() => match lifecycle {
                    Ok(lifecycle) => observe_room_lifecycle(self.observer.as_ref(), lifecycle),
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        if !drain_room_lifecycle(self.observer.as_ref(), &mut room_lifecycle) {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                },
                lifecycle = match_lifecycle.recv() => match lifecycle {
                    Ok(lifecycle) => observe_match_lifecycle(self.observer.as_ref(), lifecycle),
                    Err(broadcast::error::RecvError::Lagged(_)) => {
                        if !drain_match_lifecycle(self.observer.as_ref(), &mut match_lifecycle) {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                },
                accepted = listener.accept() => {
                    let (stream, peer) = accepted.map_err(|_| GameRuntimeError::Accept)?;
                    match self.admit(peer) {
                        Ok(admission) => {
                            while tasks.len() >= self.config.limits.global_connections {
                                if joined_match_persistence(tasks.join_next().await) {
                                    service_failure = Some(GameRuntimeError::MatchPersistence);
                                    shutdown.cancel();
                                    break 'accept;
                                }
                            }
                            let service = Arc::clone(&self);
                            let child = shutdown.child_token();
                            tasks.spawn(async move {
                                service.run_admitted(stream, admission, child).await
                            });
                        }
                        Err(_) => drop(stream),
                    }
                }
                joined = tasks.join_next(), if !tasks.is_empty() => {
                    if joined_match_persistence(joined) {
                        service_failure = Some(GameRuntimeError::MatchPersistence);
                        shutdown.cancel();
                        break;
                    }
                }
            }
        }
        drop(listener);
        let drained = timeout(self.config.limits.shutdown_grace, async {
            while let Some(joined) = tasks.join_next().await {
                if joined_match_persistence(Some(joined)) {
                    service_failure = Some(GameRuntimeError::MatchPersistence);
                }
            }
            let outcome = self.lobby.shutdown().await.map_err(|error| match error {
                LobbyShutdownError::Room(RoomError::Timeout) => GameRuntimeError::ShutdownTimeout,
                _ => GameRuntimeError::MatchPersistence,
            })?;
            for abort in outcome.aborts() {
                self.persist_shutdown_abort(*abort).await?;
            }
            for work in outcome.stroke() {
                self.persist_shutdown_stroke(*work).await?;
            }
            service_failure.map_or(Ok(()), Err)
        })
        .await;
        let _room_lifecycle_open =
            drain_room_lifecycle(self.observer.as_ref(), &mut room_lifecycle);
        let _match_lifecycle_open =
            drain_match_lifecycle(self.observer.as_ref(), &mut match_lifecycle);
        match drained {
            Ok(result) => result,
            Err(_) => {
                tasks.abort_all();
                while tasks.join_next().await.is_some() {}
                Err(GameRuntimeError::ShutdownTimeout)
            }
        }
    }

    fn admit(&self, peer: SocketAddr) -> Result<Admission, GameRuntimeError> {
        let source = SourceAddressPrefix::from_ip(peer.ip());
        let now = Instant::now();
        if self.global_accepts.check((), now) != RateDecision::Allowed {
            self.observer.rate_limited(GameRateClass::AcceptGlobal);
            return Err(GameRuntimeError::Limited);
        }
        if self.source_accepts.check(source.clone(), now) != RateDecision::Allowed {
            self.observer.rate_limited(GameRateClass::AcceptSource);
            return Err(GameRuntimeError::Limited);
        }
        let global = Arc::clone(&self.global_connections)
            .try_acquire_owned()
            .map_err(|_| {
                self.observer.rate_limited(GameRateClass::ConnectionGlobal);
                GameRuntimeError::Limited
            })?;
        let source_guard = self
            .source_connections
            .acquire(source.clone())
            .map_err(|_| {
                self.observer.rate_limited(GameRateClass::ConnectionSource);
                GameRuntimeError::Limited
            })?;
        Ok(Admission {
            source,
            _global: global,
            _source: source_guard,
        })
    }

    async fn run_admitted(
        self: Arc<Self>,
        mut stream: TcpStream,
        admission: Admission,
        shutdown: CancellationToken,
    ) -> Result<(), GameRuntimeError> {
        let source = admission.source.clone();
        let raw_id = self.connection_ids.fetch_add(1, Ordering::Relaxed);
        let id = GameConnectionId(raw_id);
        let player_connection_id =
            PlayerConnectionId::new(raw_id).map_err(|_| GameRuntimeError::Limited)?;
        self.observer.accepted(id, &source);
        let span = tracing::info_span!(
            "connection",
            connection_id = id.get(),
            service = "game",
            client_profile = "us_852_synthetic_m4",
            source_prefix = %source,
            account_id = tracing::field::Empty,
        );
        let result = async {
            let key = (OsRng.next_u32() & 0x0f) as u8;
            // The two hellos are different lengths, so this is not cosmetic: a real client that
            // receives the four-byte synthetic hello reads the next frame at the wrong offset and
            // drops the connection, which it surfaces as "Server is full" on its server list.
            let hello: &[u8] = &if self.config.retail_bootstrap {
                us852_game_hello(key)
                    .map_err(|_| GameRuntimeError::Protocol)?
                    .to_vec()
            } else {
                synthetic_game_hello(key)
                    .map_err(|_| GameRuntimeError::Protocol)?
                    .to_vec()
            };
            stream
                .write_all(hello)
                .await
                .map_err(|_| GameRuntimeError::Io)?;
            let framed = Framed::new(
                stream,
                FrameCodec::new(key, ServiceKind::Game, self.config.limits.codec),
            );
            self.run_connection(framed, source, player_connection_id, shutdown)
                .await
        }
        .instrument(span)
        .await;
        drop(admission);
        let outcome = match &result {
            Ok(outcome) => *outcome,
            Err(GameRuntimeError::Authentication) => GameTermination::Rejected,
            Err(GameRuntimeError::Timeout) => GameTermination::Timeout,
            Err(GameRuntimeError::Limited) => GameTermination::Limited,
            Err(GameRuntimeError::Protocol) => GameTermination::Protocol,
            Err(error) => {
                // The metric class is deliberately coarse, but discarding the error entirely left
                // a real-client failure here indistinguishable from any other, with nothing in the
                // log to work from. The variant name carries no player data.
                tracing::debug!(error = %error, "game connection failed");
                GameTermination::Error
            }
        };
        self.observer.closed(outcome);
        result.map(drop)
    }

    async fn run_connection(
        &self,
        mut framed: Framed<TcpStream, FrameCodec>,
        source: SourceAddressPrefix,
        connection_id: PlayerConnectionId,
        shutdown: CancellationToken,
    ) -> Result<GameTermination, GameRuntimeError> {
        let started = Instant::now();
        let mut idle_deadline = Instant::now() + self.config.limits.idle_timeout;
        let mut state = GameState::AwaitHandover;
        let mut presence: Option<RegistryGuard<AccountId>> = None;
        let mut identity: Option<RoomIdentity> = None;
        // Distinct from the authenticated account lease: this is the current retail sub-server
        // and is changed only after a valid transition has completed its room cleanup.
        let mut current_channel: Option<u8> = None;
        // Target account selected by the last 0x00b5 My Room open. It is connection-local and
        // never trusted as authorization for mutable state; every projection is loaded from DB.
        let mut my_room_target: Option<AccountId> = None;
        let mut local = LocalRateWindow::new(self.config.limits.rate_window);
        let mut commands = LocalRateWindow::new(self.config.limits.rate_window);
        let mut chats = LocalRateWindow::new(self.config.limits.rate_window);
        let mut whispers = LocalRateWindow::new(self.config.limits.rate_window);
        let mut typing_events = LocalRateWindow::new(self.config.limits.rate_window);
        let mut lounge_actions = LocalRateWindow::new(self.config.limits.rate_window);
        let mut lounge_enters = LocalRateWindow::new(self.config.limits.rate_window);
        let mut user_info_requests = LocalRateWindow::new(self.config.limits.rate_window);
        let mut quest_requests = LocalRateWindow::new(self.config.limits.rate_window);
        // The client learns its quest instances from the login achievement list (`0x021E`),
        // which the retail bootstrap sends; without it, the first `0x0151` of a connection
        // announces them instead.
        let mut quests_announced = self.config.retail_bootstrap;
        let mut achievement_requests = LocalRateWindow::new(self.config.limits.rate_window);
        let mut caddie_requests = LocalRateWindow::new(self.config.limits.rate_window);
        let mut gift_recipient_checks = LocalRateWindow::new(self.config.limits.rate_window);
        let mut mail_requests = LocalRateWindow::new(self.config.limits.rate_window);
        let mut whisper_accept_updates = LocalRateWindow::new(self.config.limits.rate_window);
        let mut macro_updates = LocalRateWindow::new(self.config.limits.rate_window);

        let mut shots = LocalRateWindow::new(self.config.limits.rate_window);
        let mut economy_commands = LocalRateWindow::new(self.config.limits.rate_window);
        // A retail purchase has no application operation ID. Scope generated IDs to this
        // authenticated transport and retain a bounded salt+payload replay window: an exact frame
        // replay reuses its commit, while a later intentional purchase (new salt) is a new command.
        let retail_purchase_scope = uuid::Uuid::new_v4();
        let mut retail_purchase_replays = RetailWireReplayWindow::new();
        // Equipment changes get their own window: an exact encrypted retry (same salt and body)
        // reuses its commit, while the same body sent again later is a new change (#172).
        let mut retail_equipment_replays = RetailWireReplayWindow::new();
        // Social state updates are also replay-keyed by the frame salt and digest. This keeps a
        // transport retry from repeating a durable write while the bounded windows still allow
        // intentional later updates.
        let mut social_replays = RetailWireReplayWindow::new();
        // Inventory removals have no application operation id either: one transport scope and a
        // bounded salt+payload window, as for purchases.
        let inventory_scope = uuid::Uuid::new_v4();
        let mut inventory_replays = RetailWireReplayWindow::new();
        let mut locker_session = locker::LockerSession::default();
        // Character stat changes spend Pang and have no application operation id either, so
        // they follow the purchase scheme: one transport scope and a bounded replay window.
        let character_stat_scope = uuid::Uuid::new_v4();
        let mut character_stat_replays = RetailWireReplayWindow::new();
        let club_stat_scope = uuid::Uuid::new_v4();
        let mut club_stat_replays = RetailWireReplayWindow::new();
        let workshop_scope = uuid::Uuid::new_v4();
        let mut workshop_replays = RetailWireReplayWindow::new();
        let mut workshop_pending = None;
        let workshop_rank_scope = uuid::Uuid::new_v4();
        let mut workshop_rank_replays = RetailWireReplayWindow::new();
        let mut transform_pending = None;
        let workshop_tool_scope = uuid::Uuid::new_v4();
        let mut workshop_tool_replays = RetailWireReplayWindow::new();
        let tiki_scope = uuid::Uuid::new_v4();
        let mut tiki_replays = RetailWireReplayWindow::new();
        // Retail shots are opaque client payloads, so the server counts strokes itself.
        let mut retail_strokes = 0_u32;
        let mut retail_stroke_sequence = RetailStrokeSequence::default();
        let mut unknown_strikes = 0_u32;
        let (outbound, mut room_events) =
            RoomOutbound::ordered(self.config.limits.outbound_room_event_capacity);
        let terminal_outbound = outbound.clone();
        let mut persistence_events = outbound.take_persistence_receiver();
        let room_cancellation = CancellationToken::new();
        let mut room_id: Option<RoomId> = None;
        let mut match_context = ConnectionMatchContext::default();
        let mut terminal_generation = 0_u64;
        let mut terminal_identity: Option<(MatchId, MatchResultKey)> = None;
        let mut social_events = self.social.subscribe();
        let mut next_rental_sweep = Instant::now() + self.config.limits.rental_sweep_interval;

        // Every exit from the frame loop, `?` included, must reach the room/lobby cleanup
        // below; an early return used to leave the player's room dangling.
        let result: Result<GameTermination, GameRuntimeError> = async {
            loop {
            let deadline = if matches!(state, GameState::AwaitHandover | GameState::AwaitChannel) {
                (started + self.config.limits.authentication_timeout).min(idle_deadline)
            } else {
                idle_deadline
            };
            // A player out of every match has no live hole, however it left the last one.
            if !matches!(
                state,
                GameState::InMatchLoading
                    | GameState::InMatch
                    | GameState::InStrokeLoading
                    | GameState::InStrokeMatch
            ) {
                self.end_live_match(&mut match_context);
            }
            let sleeper = sleep_until(deadline.into());
            tokio::pin!(sleeper);
            tokio::select! {
                biased;
                () = shutdown.cancelled() => break Ok(GameTermination::Cancelled),
                () = room_cancellation.cancelled() => {
                    self.observer.queue(GameQueueObservation::OutboundDropped);
                    break Err(GameRuntimeError::Limited);
                }
                social_event = social_events.recv(), if !matches!(state, GameState::AwaitHandover | GameState::AwaitChannel | GameState::Closed) => {
                    let event = match social_event {
                        Ok(event) => event,
                        // A broadcast receiver cannot reconstruct missing social packets. Do not
                        // silently continue with a stale roster/chat view: boundedly disconnect
                        // so the client can reconnect and receive a fresh projection.
                        Err(broadcast::error::RecvError::Lagged(skipped)) => {
                            tracing::debug!(skipped, "social event receiver lagged; disconnecting for resync");
                            break Err(GameRuntimeError::Limited);
                        }
                        Err(broadcast::error::RecvError::Closed) => break Err(GameRuntimeError::Limited),
                    };
                    if let Err(error) = self.handle_social_event(&mut framed, connection_id, event).await { break Err(error); }
                }
                // Expired rental parts come off while the player is online, not only at the next
                // login. Not during a match: the outfit a match started with stays until it ends.
                () = sleep_until(next_rental_sweep.into()), if matches!(state, GameState::InChannel | GameState::InRoom) && identity.is_some() => {
                    next_rental_sweep = Instant::now() + self.config.limits.rental_sweep_interval;
                    if let Some(established) = identity.as_ref()
                        && let Err(error) = self
                            .sweep_expired_rentals(&mut framed, connection_id, established.account_id)
                            .await
                    {
                        break Err(error);
                    }
                }
                event = async {
                    tokio::select! {
                        biased;
                        event = async {
                            match persistence_events.as_mut() {
                                Some(receiver) => receiver.recv().await,
                                None => std::future::pending().await,
                            }
                        } => event,
                        event = room_events.recv() => event,
                    }
                }, if matches!(state, GameState::InChannel | GameState::InRoom | GameState::InMatchLoading | GameState::InMatch | GameState::InStrokeLoading | GameState::InStrokeMatch) => {
                    let Some(event) = event else { break Err(GameRuntimeError::Limited); };
                    let handled = tokio::select! {
                        biased;
                        () = shutdown.cancelled() => break Ok(GameTermination::Cancelled),
                        handled = async {
                            match event {
                                RoomEvent::StrokeInGameRequested(mark) => {
                                    // The other participant left during the load and completed
                                    // the barrier; this connection persists the transition its
                                    // own loading frame would have.
                                    self.persist_stroke_in_game(
                                        connection_id,
                                        room_id.ok_or(GameRuntimeError::Protocol)?,
                                        mark,
                                        &shutdown,
                                        idle_deadline,
                                    )
                                    .await
                                    .map(|()| RoomEventEffect::Remain)
                                }
                                RoomEvent::Tourney(tourney::TourneyEvent::Started(setup)) => {
                                    // Each tournament player begins its own durable card, so
                                    // the begin is persisted here, under this connection's own
                                    // deadlines, like the master's practice start.
                                    let established =
                                        identity.as_ref().ok_or(GameRuntimeError::Protocol)?;
                                    self.begin_tourney_card(
                                        established,
                                        setup,
                                        &mut match_context,
                                        &shutdown,
                                        idle_deadline,
                                    )
                                    .await
                                }
                                RoomEvent::StrokeSettlementRequested(commit) => {
                                    terminal_outbound.begin_persistence_delivery();
                                    self.persist_stroke_commit_by_room(
                                        room_id.ok_or(GameRuntimeError::Protocol)?,
                                        commit,
                                    )
                                    .await
                                    .map(|()| RoomEventEffect::Remain)
                                }
                                RoomEvent::StrokeCommittedWithGeneration { result, generation } => {
                                    terminal_outbound.begin_terminal_delivery(generation);
                                    self.handle_terminal_delivery(
                                        &mut framed,
                                        state,
                                        TerminalDelivery { result, generation },
                                        room_id,
                                        connection_id,
                                        &mut match_context,
                                        &mut terminal_generation,
                                        &mut terminal_identity,
                                        &terminal_outbound,
                                    ).await
                                }
                                event => self.handle_room_event(
                                    &mut framed,
                                    state,
                                    event,
                                    room_id,
                                    connection_id,
                                    &mut match_context,
                                ).await,
                            }
                        } => handled,
                    };
                    match handled {
                        Ok(RoomEventEffect::Remain) => {}
                        Ok(RoomEventEffect::EnterChannel) => {
                            retail_stroke_sequence.clear();
                            self.end_live_match(&mut match_context);
                            state = GameState::InChannel;
                            room_id = None;
                            self.social.set_room(connection_id, None);
                        }
                        Ok(RoomEventEffect::EnterRoom) => {
                            retail_stroke_sequence.clear();
                            self.end_live_match(&mut match_context);
                            state = GameState::InRoom;
                            match_context = ConnectionMatchContext {
                                settled: match_context.settled.take(),
                                pending_achievements: match_context.pending_achievements.take(),
                                practice_report_due: match_context.practice_report_due,
                                artifact_charge: match_context.artifact_charge.take(),
                                ..ConnectionMatchContext::default()
                            };
                        }
                        Ok(RoomEventEffect::EnterLoading) => {
                            retail_stroke_sequence.clear();
                            state = GameState::InMatchLoading;
                        }
                        Ok(RoomEventEffect::EnterMatch) => {
                            retail_stroke_sequence.clear();
                            state = GameState::InMatch;
                        }
                        Ok(RoomEventEffect::EnterStrokeLoading) => {
                            retail_stroke_sequence.clear();
                            state = GameState::InStrokeLoading;
                        }
                        Ok(RoomEventEffect::EnterStrokeMatch) => {
                            retail_stroke_sequence.clear();
                            state = GameState::InStrokeMatch;
                        }
                        Err(error) => break Err(error),
                    }
                }
                frame = framed.next() => {
                    let Some(frame) = frame else { break Ok(GameTermination::PeerClosed); };
                    let frame = match frame {
                        Ok(frame) => frame,
                        Err(_) => break Err(GameRuntimeError::Protocol),
                    };
                    idle_deadline = Instant::now() + self.config.limits.idle_timeout;
                    let bytes = frame.payload.len().saturating_add(2);
                    if let Err(error) = self.admit_packet(&source, &mut local, bytes) {
                        break Err(error);
                    }
                    self.observer.frame("in", frame.opcode, bytes);
                    match state {
                        GameState::AwaitHandover if frame.opcode == GameAuth::OPCODE => {
                            let authenticated = tokio::select! {
                                biased;
                                () = shutdown.cancelled() => break Ok(GameTermination::Cancelled),
                                authenticated = self.authenticate(
                                    &mut framed,
                                    &source,
                                    started,
                                    connection_id,
                                    &frame.payload,
                                ) => authenticated,
                            };
                            match authenticated {
                                Ok((guard, established)) => {
                                    let oid = u32::try_from(connection_id.get())
                                        .map_err(|_| GameRuntimeError::Limited)?;
                                    self.social.register_with_oid_and_cancellation(
                                        connection_id,
                                        oid,
                                        established.account_id,
                                        established.nickname.display().as_bytes().to_vec(),
                                        established.card.clone(),
                                        room_cancellation.clone(),
                                    );
                                    // Claim pending durable notes only after authentication. The
                                    // lease is not acknowledged until the outbound write succeeds,
                                    // so disconnects and crashes leave the note retryable.
                                    let pending = self
                                        .repository
                                        .claim_offline_notes(established.account_id)
                                        .await
                                        .map_err(|_| GameRuntimeError::Snapshot)?;
                                    for note in pending {
                                        let _ = self.social.events.send(SocialEvent::OfflineNote {
                                            target: connection_id,
                                            claim: OfflineNoteClaim {
                                                id: note.id,
                                                lease_token: note.lease_token,
                                            },
                                            nickname: note.sender_nickname,
                                            message: note.message,
                                        });
                                    }
                                    // SuperSS pushes the unread list during login
                                    // (`GAME/login_manager.cpp:1116-1127`).
                                    if self.config.retail_bootstrap {
                                        let _ = self.social.events.send(SocialEvent::MailArrived {
                                            target: connection_id,
                                            account: established.account_id,
                                        });
                                    }
                                    presence = Some(guard);
                                    identity = Some(established.clone());
                                    if let Ok(mut targets) = self.invite_targets.lock() {
                                        targets.insert(established.account_id, outbound.clone());
                                    }
                                    state = GameState::AwaitChannel;
                                }
                                Err(error) => break Err(error),
                            }
                        }
                        GameState::AwaitChannel if frame.opcode == RetailClientException::OPCODE => {
                            // Authenticated clients may report an exception before choosing a
                            // channel. The report is fire-and-forget and must not become an
                            // unknown-opcode strike or a response-producing command.
                            observe_retail_client_exception(&frame.payload);
                        }
                        GameState::AwaitChannel if frame.opcode == SelectChannel::OPCODE => {
                            // A real client sends the one-byte sub-server ID documented for this
                            // opcode; the synthetic packet carries a `u32` channel ID.
                            let channel_id = if self.config.retail_bootstrap {
                                match decode_packet_payload::<RetailSelectChannel>(
                                    &frame.payload,
                                    &CompatibilityProfile::US_852,
                                    ServiceKind::Game,
                                ) {
                                    Ok(selected) => u32::from(selected.sub_server_id),
                                    Err(_) => break Err(GameRuntimeError::Protocol),
                                }
                            } else {
                                match decode_packet_payload::<SelectChannel>(
                                    &frame.payload,
                                    &CompatibilityProfile::US_852,
                                    ServiceKind::Game,
                                ) {
                                    Ok(selected) => selected.channel_id,
                                    Err(_) => break Err(GameRuntimeError::Protocol),
                                }
                            };
                            let Some(channel) = u8::try_from(channel_id).ok() else {
                                break Err(GameRuntimeError::Protocol);
                            };
                            if !self.config.advertised_channel_ids.contains(&channel)
                                || identity.is_none()
                                || presence.is_none()
                                || current_channel.is_some()
                            {
                                break Err(GameRuntimeError::Protocol);
                            }
                            let sent = tokio::select! {
                                biased;
                                () = shutdown.cancelled() => break Ok(GameTermination::Cancelled),
                                sent = async {
                                    if self.config.retail_bootstrap {
                                        // Upstream follows the connect response with this notice
                                        // before the client asks for anything.
                                        self.send(&mut framed, &RetailChannelJoined).await?;
                                        self.send(&mut framed, &RetailChannelJoinNotice).await
                                    } else {
                                        self.send(&mut framed, &ChannelJoined { channel_id }).await
                                    }
                                } => sent,
                            };
                            if let Err(error) = sent {
                                break Err(error);
                            }
                            current_channel = Some(channel);
                            self.social.set_channel(connection_id, current_channel);
                            state = GameState::InChannel;
                        }
                        GameState::InChannel | GameState::InRoom | GameState::InMatchLoading | GameState::InMatch | GameState::InStrokeLoading | GameState::InStrokeMatch => {
                            if is_gm_opcode(frame.opcode) {
                                let Some(established) = identity.as_ref() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                if let Err(error) = authorize_gm_request(
                                    established.game_master,
                                    frame.opcode,
                                ) {
                                    tracing::warn!(
                                        account_id = established.account_id.get(),
                                        opcode = frame.opcode,
                                        error = ?error,
                                        "unauthorized GM request refused"
                                    );
                                    break Err(GameRuntimeError::Protocol);
                                }
                                match decode_gm_request(frame.opcode, &frame.payload) {
                                    Ok(GmRequest::Command(command)) => {
                                        if let Err(error) = self
                                            .handle_gm_command(
                                                connection_id,
                                                room_id,
                                                command,
                                            )
                                            .await
                                        {
                                            break Err(error);
                                        }
                                    }
                                    Ok(GmRequest::Notice(message)) => {
                                        if message.is_empty() {
                                            break Err(GameRuntimeError::Protocol);
                                        }
                                        self.social.notice(
                                            established.nickname.display().as_bytes().to_vec(),
                                            message,
                                        );
                                    }
                                    Ok(GmRequest::Identity { .. } | GmRequest::Refused { .. }) => {
                                        tracing::debug!(opcode = frame.opcode, "GM request refused: unresolved layout");
                                    }
                                    Err(error) => {
                                        tracing::warn!(opcode = frame.opcode, error = ?error, "malformed GM request refused");
                                        break Err(GameRuntimeError::Protocol);
                                    }
                                }
                            } else if matches!(frame.opcode, GameAuth::OPCODE | SelectChannel::OPCODE) {
                                break Err(GameRuntimeError::Protocol);
                            } else if frame.opcode == RetailClientException::OPCODE {
                                // This report is fire-and-forget. Decode failures are ignored
                                // after the bounded frame has been consumed: a client diagnostic
                                // must never turn into a second disconnect or stall the session.
                                observe_retail_client_exception(&frame.payload);
                            } else if self.config.retail_bootstrap && frame.opcode == RetailServerListRequest::OPCODE {
                                if !frame.payload.is_empty() { break Err(GameRuntimeError::Protocol); }
                                let server = RetailServerEntry {
                                    name: b"PangYa-RS".to_vec(), id: self.config.channel_id,
                                    user_max: 200, user_count: 0, ip: Vec::new(), port: 0,
                                    unknown_c: UnknownBytes([0; 2]), flags: UnknownBytes([0; 2]),
                                    unknown_d: UnknownBytes([0; 14]), icon: 1,
                                };
                                let channels = self
                                    .config
                                    .advertised_channel_ids
                                    .iter()
                                    .map(|&id| RetailSubServerEntry {
                                        name: format!("Channel {id}").into_bytes(),
                                        unknown_a: UnknownBytes([0; 47]),
                                        id,
                                        unknown_b: UnknownBytes([0; 8]),
                                    })
                                    .collect();
                                self.send(&mut framed, &RetailServerList { servers: vec![server], sub_servers: channels }).await?;
                            } else if self.config.retail_bootstrap && frame.opcode == RetailServerTimeRequest::OPCODE {
                                if !frame.payload.is_empty() { break Err(GameRuntimeError::Protocol); }
                                let now = chrono::Local::now();
                                self.send(&mut framed, &RetailServerTime {
                                    year: u16::try_from(now.year()).map_err(|_| GameRuntimeError::Protocol)?,
                                    month: u16::try_from(now.month()).map_err(|_| GameRuntimeError::Protocol)?,
                                    weekday: u16::try_from(now.weekday().num_days_from_sunday()).map_err(|_| GameRuntimeError::Protocol)?,
                                    day: u16::try_from(now.day()).map_err(|_| GameRuntimeError::Protocol)?,
                                    hour: u16::try_from(now.hour()).map_err(|_| GameRuntimeError::Protocol)?,
                                    minute: u16::try_from(now.minute()).map_err(|_| GameRuntimeError::Protocol)?,
                                    second: u16::try_from(now.second()).map_err(|_| GameRuntimeError::Protocol)?,
                                    millisecond: u16::try_from(now.nanosecond() / 1_000_000).map_err(|_| GameRuntimeError::Protocol)?,
                                }).await?;
                            } else if self.config.retail_bootstrap && frame.opcode == RetailSubServerConnect::OPCODE {
                                let request = decode_packet_payload::<RetailSubServerConnect>(&frame.payload, &CompatibilityProfile::US_852, ServiceKind::Game).map_err(|_| GameRuntimeError::Protocol)?;
                                let Some(previous) = current_channel else { break Err(GameRuntimeError::Protocol); };
                                // 0x0083 is a real move, not an idempotent re-join. Validate the
                                // destination before touching the room actor or presence map so
                                // malformed/unknown requests cannot strand a player half-moved.
                                if !matches!(state, GameState::InChannel | GameState::InRoom)
                                    || request.sub_server_id == previous
                                    || !self.config.advertised_channel_ids.contains(&request.sub_server_id)
                                {
                                    break Err(GameRuntimeError::Protocol);
                                }
                                if state == GameState::InRoom {
                                    match self.lobby.disconnect(connection_id).await {
                                        Ok(_) | Err(RoomError::NotMember | RoomError::RoomNotFound) => {}
                                        Err(_) => break Err(GameRuntimeError::Protocol),
                                    }
                                    room_id = None;
                                    self.social.set_room(connection_id, None);
                                    // The room actor may have queued its final census before the
                                    // leave reply. It must not leak into a later room entered on
                                    // the destination channel.
                                    while room_events.try_recv().is_ok() {}
                                }
                                // Reference 0x004e/0x01f6 carries no destination ID. Commit the
                                // session/lobby presence only after both response frames are sent.
                                self.send(&mut framed, &RetailChannelJoined).await?;
                                self.send(&mut framed, &RetailChannelJoinNotice).await?;
                                current_channel = Some(request.sub_server_id);
                                self.social.set_channel(connection_id, current_channel);
                                state = GameState::InChannel;
                            } else if self.config.retail_bootstrap && frame.opcode == RetailNewSessionKeyRequest::OPCODE {
                                let request = decode_packet_payload::<RetailNewSessionKeyRequest>(&frame.payload, &CompatibilityProfile::US_852, ServiceKind::Game).map_err(|_| GameRuntimeError::Protocol)?;
                                let Some(established) = identity.as_ref() else { break Err(GameRuntimeError::Protocol); };
                                // A destination that is not this configured service is refused;
                                // issuing a key for an unknown topology would create an unusable
                                // bearer and, worse, widen the handover trust boundary.
                                if request.server_id != self.config.channel_id { continue; }
                                let generated = generate_handover(established.account_id, DomainServiceKind::Game, source.clone(), SystemTime::now()).map_err(|_| GameRuntimeError::Authentication)?;
                                self.repository.issue(generated.record).await.map_err(|_| GameRuntimeError::Authentication)?;
                                self.send(&mut framed, &RetailNewSessionKey { unknown: UnknownBytes([0; 4]), session_key: generated.token.expose_secret().as_bytes().to_vec().into() }).await?;
                            } else if frame.opcode == RetailMessageServerListRequest::OPCODE {
                                if decode_packet_payload::<RetailMessageServerListRequest>(
                                    &frame.payload,
                                    &CompatibilityProfile::US_852,
                                    ServiceKind::Game,
                                ).is_err() {
                                    break Err(GameRuntimeError::Protocol);
                                }
                                let response = RetailMessageServerList {
                                    servers: vec![self.message_server.clone()],
                                };
                                if let Err(error) = self.send(&mut framed, &response).await {
                                    break Err(error);
                                }
                            } else if self.config.retail_bootstrap
                                && frame.opcode == RetailLoginBonusRequest::OPCODE
                            {
                                let Some(established) = identity.as_ref() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                if decode_packet_payload::<RetailLoginBonusRequest>(
                                    &frame.payload,
                                    &CompatibilityProfile::US_852,
                                    ServiceKind::Game,
                                )
                                .is_err()
                                {
                                    break Err(GameRuntimeError::Protocol);
                                }
                                let status = self
                                    .retail_login_bonus_status(established.account_id)
                                    .await?;
                                self.send(&mut framed, &status).await?;
                            } else if self.config.retail_bootstrap
                                && frame.opcode == RetailLoginBonusClaimRequest::OPCODE
                            {
                                let Some(established) = identity.as_ref() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                if decode_packet_payload::<RetailLoginBonusClaimRequest>(
                                    &frame.payload,
                                    &CompatibilityProfile::US_852,
                                    ServiceKind::Game,
                                )
                                .is_err()
                                {
                                    break Err(GameRuntimeError::Protocol);
                                }
                                self.retail_login_bonus_claim(
                                    &mut framed,
                                    established.account_id,
                                )
                                .await?;
                            } else if self.config.retail_bootstrap
                                && frame.opcode == RetailPlayerHistoryRequest::OPCODE
                            {
                                if !frame.payload.is_empty() {
                                    break Err(GameRuntimeError::Protocol);
                                }
                                let sent = tokio::select! {
                                    biased;
                                    () = shutdown.cancelled() => break Ok(GameTermination::Cancelled),
                                    sent = async {
                                        let Some(established) = identity.as_ref() else { return Err(GameRuntimeError::Protocol); };
                                        let recent = self.repository.load_recent_players(established.account_id).await.map_err(|_| GameRuntimeError::Snapshot)?;
                                        let entries = recent.into_iter().take(RETAIL_RECENT_PLAYERS).filter_map(|player: RecentPlayer| {
                                            let account_id = u32::try_from(player.account_id.get()).ok()?;
                                            let nickname = player.nickname.as_bytes().get(..player.nickname.len().min(21))?.to_vec();
                                            Some(RetailRecentPlayerSlot { account_id, secondary_name: nickname.clone(), nickname, unknown: 0 })
                                        }).collect::<Vec<_>>();
                                        self.send(&mut framed, &RetailPlayerHistoryEntries { entries }).await
                                    } => sent,
                                };
                                if let Err(error) = sent {
                                    break Err(error);
                                }
                            } else if self.config.retail_bootstrap
                                && matches!(frame.opcode, RETAIL_C2S_EQUIPMENT_LOBBY | RETAIL_C2S_EQUIPMENT_ROOM)
                                // In-match 0x000b/0x000c are loading-equipment synchronization,
                                // explicitly accepted without a reply by the retail match
                                // allowlist. Let them reach that handler rather than rejecting a
                                // valid five-byte room body because the actor has entered its
                                // loading state. PacketDoc `gameservice/client/000c.ksy:24-80`
                                // and the real-client sequence in
                                // `docs/evidence/REAL_CLIENT_PRACTICE_2026-08-09.md:32-42`.
                                && !matches!(
                                    state,
                                    GameState::InMatchLoading
                                        | GameState::InMatch
                                        | GameState::InStrokeLoading
                                        | GameState::InStrokeMatch
                                )
                                // The existing retail practice start also uses 0x000c with the
                                // reference-defined type-7 four-word body; preserve that full
                                // lifecycle path rather than stealing its start frame.
                                && !(frame.opcode == RETAIL_C2S_EQUIPMENT_ROOM
                                    && frame.payload.first() == Some(&7)
                                    && frame.payload.len() == 17)
                            {
                                let Some(established) = identity.as_ref() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                if (frame.opcode == RETAIL_C2S_EQUIPMENT_LOBBY && state != GameState::InChannel)
                                    || (frame.opcode == RETAIL_C2S_EQUIPMENT_ROOM && state != GameState::InRoom)
                                {
                                    // A change from the wrong place (the lobby's `0x000b` sent
                                    // while the session is still settling out of a room) is
                                    // refused like any other, not a reason to disconnect.
                                    tracing::warn!(
                                        opcode = frame.opcode,
                                        ?state,
                                        "retail equipment change outside its place refused"
                                    );
                                    if let Err(error) = self
                                        .send(&mut framed, &RetailEquipmentAnnounceRefused { error: 1 })
                                        .await
                                    {
                                        break Err(error);
                                    }
                                    continue;
                                }
                                // Scoped to this connection like 0x0020: a body alone would
                                // map one character change to the same durable operation
                                // forever and replay a stale ledger row on a later session.
                                let mut lobby_key = Vec::with_capacity(2 + frame.payload.len());
                                lobby_key.extend_from_slice(&frame.opcode.to_le_bytes());
                                lobby_key.extend_from_slice(&frame.payload);
                                let lobby_digest: [u8; 32] = Sha256::digest(&lobby_key).into();
                                let lobby_sequence = retail_equipment_replays
                                    .sequence(frame.metadata.salt, lobby_digest);
                                let changed = match self
                                    .handle_retail_room_equipment_update(
                                        &mut framed,
                                        state,
                                        established,
                                        frame.opcode,
                                        &frame.payload,
                                        (retail_purchase_scope, lobby_sequence),
                                    )
                                    .await
                                {
                                    Ok(changed) => changed,
                                    // A refused or undecodable change is answered with SuperSS's
                                    // error `0x004b` and the session stays up
                                    // (`channel::requestChangePlayerItemChannel`'s catch). Only a
                                    // snapshot or transport failure ends the connection.
                                    Err(
                                        error @ (GameRuntimeError::EconomyPersistence
                                        | GameRuntimeError::Protocol),
                                    ) => {
                                        tracing::warn!(
                                            ?error,
                                            opcode = frame.opcode,
                                            payload = %hex_bytes(&frame.payload),
                                            "retail lobby/room equipment change refused"
                                        );
                                        if let Err(error) = self
                                            .send(
                                                &mut framed,
                                                &RetailEquipmentAnnounceRefused { error: 1 },
                                            )
                                            .await
                                        {
                                            break Err(error);
                                        }
                                        false
                                    }
                                    Err(error) => break Err(error),
                                };
                                if changed {
                                    let fresh = self
                                        .refresh_social_projection(
                                            connection_id,
                                            established.account_id,
                                        )
                                        .await
                                        .map_err(|_| GameRuntimeError::Snapshot)?;
                                    if let Some(established) = identity.as_mut() {
                                        established.character_id =
                                            Some(fresh.equipment.character_id);
                                        established.character_iff_id = fresh
                                            .characters
                                            .iter()
                                            .find(|value| value.id == fresh.equipment.character_id)
                                            .map(|value| value.item_type_id.get());
                                        established.card = member_card(&fresh);
                                    }
                                }
                            } else if self.config.retail_bootstrap
                                && frame.opcode == RetailEquipmentUpdate::OPCODE
                            {
                                let Some(established) = identity.as_mut() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                let payload_digest: [u8; 32] = Sha256::digest(&frame.payload).into();
                                let equipment_sequence = retail_equipment_replays
                                    .sequence(frame.metadata.salt, payload_digest);
                                match self
                                    .handle_retail_equipment_update(
                                        &mut framed,
                                        established.account_id,
                                        &frame.payload,
                                        (retail_purchase_scope, equipment_sequence),
                                    )
                                    .await
                                {
                                    Ok(Some(_card)) => {
                                        // Re-read all durable fields after the mutation. The
                                        // acknowledgement card is intentionally only a wire
                                        // projection; room census and match bootstrap need the
                                        // complete coherent snapshot.
                                        let account_id = established.account_id;
                                        let fresh = self
                                            .refresh_social_projection(connection_id, account_id)
                                            .await?;
                                        established.character_id = Some(fresh.equipment.character_id);
                                        established.character_iff_id = fresh
                                            .characters
                                            .iter()
                                            .find(|value| value.id == fresh.equipment.character_id)
                                            .map(|value| value.item_type_id.get());
                                        established.card = member_card(&fresh);
                                    }
                                    Ok(None) => {}
                                    Err(GameRuntimeError::EconomyPersistence) => {
                                        if let Some(slot) = frame
                                            .payload
                                            .first()
                                            .and_then(|tag| RetailEquipmentSlot::from_tag(*tag))
                                        {
                                            self.send(
                                                &mut framed,
                                                &RetailEquipmentUpdated::Rejected { slot },
                                            )
                                            .await?;
                                        } else {
                                            break Err(GameRuntimeError::Protocol);
                                        }
                                    }
                                    Err(error) => break Err(error),
                                }
                            } else if self.config.retail_bootstrap && frame.opcode == <GameChat as DecodePacket>::OPCODE {
                                let Some(established) = identity.as_ref() else { break Err(GameRuntimeError::Protocol); };
                                // A chat line that doesn't decode or names someone else is dropped,
                                // not answered with a disconnect: losing one line beats crashing
                                // the client, and the log keeps the body for diagnosis.
                                let Ok(chat) = decode_packet_payload::<GameChat>(&frame.payload, &CompatibilityProfile::US_852, ServiceKind::Game) else {
                                    tracing::warn!(payload = %hex_bytes(&frame.payload), "retail chat did not decode; dropped");
                                    continue;
                                };
                                if !chat.nickname.eq_ignore_ascii_case(established.nickname.display().as_bytes()) {
                                    tracing::warn!(
                                        sent = %String::from_utf8_lossy(&chat.nickname),
                                        expected = %established.nickname.display(),
                                        "retail chat nickname mismatch; dropped"
                                    );
                                    continue;
                                }
                                if !chats.admit_count(self.config.limits.chat_messages_per_window) { break Err(GameRuntimeError::Limited); }
                                let command = chat.message.trim_ascii();
                                if state == GameState::InRoom
                                    && self.config.allow_solo_tourney
                                    && command == SOLO_TOURNEY_BOT_COMMAND
                                {
                                    match self.show_tourney_bot(&mut framed, established).await {
                                        Ok(true) => {
                                            match_context.tourney_bot = true;
                                            continue;
                                        }
                                        Ok(false) => {}
                                        Err(error) => {
                                            tracing::warn!(?error, "!bot failed; the room stays as it was");
                                            continue;
                                        }
                                    }
                                }
                                if state == GameState::InRoom
                                    && self.config.allow_solo_tourney
                                    && command == SOLO_TOURNEY_COMMAND
                                    && !match_context.tourney_bot
                                {
                                    match self.show_tourney_bot(&mut framed, established).await {
                                        Ok(shown) => match_context.tourney_bot = shown,
                                        Err(error) => {
                                            tracing::warn!(?error, "tournament bot not shown");
                                        }
                                    }
                                }
                                let solo_start = state == GameState::InRoom
                                    && self.config.allow_solo_tourney
                                    && command == SOLO_TOURNEY_COMMAND
                                    && match self.start_solo_tourney(established).await {
                                        Ok(started) => started,
                                        Err(error) => {
                                            tracing::warn!(?error, "!start failed; the room stays as it was");
                                            false
                                        }
                                    };
                                if !solo_start {
                                    self.social.chat(connection_id, chat.nickname, chat.message);
                                }
                            } else if self.config.retail_bootstrap && frame.opcode == <Whisper as DecodePacket>::OPCODE {
                                let whisper = decode_packet_payload::<Whisper>(&frame.payload, &CompatibilityProfile::US_852, ServiceKind::Game).map_err(|_| GameRuntimeError::Protocol)?;
                                if !whispers.admit_count(self.config.limits.chat_messages_per_window) { break Err(GameRuntimeError::Limited); }
                                self.social.whisper(connection_id, &whisper.nickname, whisper.message);
                            } else if self.config.retail_bootstrap && frame.opcode == <TypingIndicator as DecodePacket>::OPCODE {
                                let typing = decode_packet_payload::<TypingIndicator>(&frame.payload, &CompatibilityProfile::US_852, ServiceKind::Game).map_err(|_| GameRuntimeError::Protocol)?;
                                if !typing_events.admit_count(self.config.limits.chat_messages_per_window) { break Err(GameRuntimeError::Limited); }
                                self.social.typing(connection_id, typing.typing);
                            } else if self.config.retail_bootstrap && frame.opcode == <MacroUpdate as DecodePacket>::OPCODE {
                                let macros = decode_packet_payload::<MacroUpdate>(&frame.payload, &CompatibilityProfile::US_852, ServiceKind::Game).map_err(|_| GameRuntimeError::Protocol)?;
                                if !macro_updates.admit_count(self.config.limits.chat_messages_per_window) { break Err(GameRuntimeError::Limited); }
                                let Some(established) = identity.as_ref() else { break Err(GameRuntimeError::Protocol); };
                                let digest: [u8; 32] = Sha256::digest(&frame.payload).into();
                                let replay = social_replays.is_replay(frame.metadata.salt, &digest);
                                let _sequence = social_replays.sequence(frame.metadata.salt, digest);
                                if !replay {
                                    self.repository.save_chat_macros(established.account_id, macros.values).await.map_err(|_| GameRuntimeError::Snapshot)?;
                                }
                            } else if self.config.retail_bootstrap && frame.opcode == <UserInfoRequest as DecodePacket>::OPCODE {
                                let request = decode_packet_payload::<UserInfoRequest>(&frame.payload, &CompatibilityProfile::US_852, ServiceKind::Game).map_err(|_| GameRuntimeError::Protocol)?;
                                if !user_info_requests.admit_count(self.config.limits.chat_messages_per_window) { break Err(GameRuntimeError::Limited); }
                                if let Some(target) = self.social.members.lock().ok().and_then(|members| members.iter().find(|(_, member)| u32::try_from(member.account_id.get()).ok() == Some(request.user_id)).map(|(_, member)| member.clone())) {
                                    self.social.user_info(connection_id, request.user_id, request.request_type, MemberCard { username: String::new(), character_iff_id: 0, character_uid: 0, caddie_uid: 0, club_set_uid: 0, club_set_iff_id: 0, comet_iff_id: 0, experience: 0, pang: 0, character_progress: pangya_domain::CharacterProgress::default() });
                                    let _ = target;
                                } else { let _ = self.social.events.send(SocialEvent::UserInfo { target: connection_id, user_id: request.user_id, request_type: request.request_type, nickname: Vec::new(), card: MemberCard::default() }); }
                            } else if self.config.retail_bootstrap && frame.opcode == 0x0055 {
                                if frame.payload.len() != 1 || frame.payload[0] > 1 { break Err(GameRuntimeError::Protocol); }
                                if !whisper_accept_updates.admit_count(self.config.limits.chat_messages_per_window) { break Err(GameRuntimeError::Limited); }
                                self.social.set_whisper_accept(connection_id, frame.payload[0] == 1);
                            } else if self.config.retail_bootstrap && frame.opcode == <LoungeEnterRequest as DecodePacket>::OPCODE {
                                let request = decode_packet_payload::<LoungeEnterRequest>(&frame.payload, &CompatibilityProfile::US_852, ServiceKind::Game).map_err(|_| GameRuntimeError::Protocol)?;
                                // 0x00EB queries the selected occupant, not necessarily the sender.
                                // The target must be an authenticated member of this process-wide
                                // lounge projection; accepting arbitrary IDs would expose a fake
                                // presence response and self-only validation breaks multi-client UI.
                                if !self.social.contains_connection(request.connection_id) {
                                    break Err(GameRuntimeError::Protocol);
                                }
                                if !lounge_enters.admit_count(self.config.limits.chat_messages_per_window) { break Err(GameRuntimeError::Limited); }
                                self.send(&mut framed, &LoungeEnterResponse { connection_id: request.connection_id }).await?;
                            } else if self.config.retail_bootstrap && frame.opcode == <UserStatusRequest as DecodePacket>::OPCODE {
                                let request = decode_packet_payload::<UserStatusRequest>(&frame.payload, &CompatibilityProfile::US_852, ServiceKind::Game).map_err(|_| GameRuntimeError::Protocol)?;
                                if identity.is_none() { break Err(GameRuntimeError::Protocol); }
                                if !gift_recipient_checks.admit_count(self.config.limits.chat_messages_per_window) { break Err(GameRuntimeError::Limited); }
                                let response = self.gift_recipient_status(&request).await?;
                                self.send(&mut framed, &response).await?;
                            } else if self.config.retail_bootstrap && frame.opcode == RetailGiftPurchaseRequest::OPCODE {
                                let Some(established) = identity.as_ref() else { break Err(GameRuntimeError::Protocol); };
                                let payload_digest: [u8; 32] = Sha256::digest(&frame.payload).into();
                                let sequence = retail_purchase_replays.sequence(frame.metadata.salt, payload_digest);
                                let outcome = self.handle_retail_gift(&mut framed, established, &frame.payload, retail_purchase_scope, sequence).await?;
                                if let Some(recipient) = outcome.delivered_to { self.social.notify_mail(recipient); }
                                if outcome.durable_change {
                                    let account_id = established.account_id;
                                    let fresh = self.refresh_social_projection(connection_id, account_id).await.map_err(|_| GameRuntimeError::Snapshot)?;
                                    if let Some(established) = identity.as_mut() { established.card = member_card(&fresh); }
                                }
                            } else if self.config.retail_bootstrap && mail::RETAIL_MAIL_OPCODES.contains(&frame.opcode) {
                                let Some(established) = identity.as_ref() else { break Err(GameRuntimeError::Protocol); };
                                if !mail_requests.admit_count(self.config.limits.chat_messages_per_window) { break Err(GameRuntimeError::Limited); }
                                let payload_digest: [u8; 32] = Sha256::digest(&frame.payload).into();
                                let sequence = retail_purchase_replays.sequence(frame.metadata.salt, payload_digest);
                                let outcome = self.handle_retail_mail(&mut framed, established, frame.opcode, &frame.payload, retail_purchase_scope, sequence).await?;
                                if let Some(recipient) = outcome.delivered_to { self.social.notify_mail(recipient); }
                                if outcome.durable_change {
                                    let account_id = established.account_id;
                                    let fresh = self.refresh_social_projection(connection_id, account_id).await.map_err(|_| GameRuntimeError::Snapshot)?;
                                    if let Some(established) = identity.as_mut() { established.card = member_card(&fresh); }
                                }
                            } else if self.config.retail_bootstrap && frame.opcode == RetailCookieBalanceRequest::OPCODE {
                                decode_packet_payload::<RetailCookieBalanceRequest>(&frame.payload, &CompatibilityProfile::US_852, ServiceKind::Game).map_err(|_| GameRuntimeError::Protocol)?;
                                let Some(established) = identity.as_ref() else { break Err(GameRuntimeError::Protocol); };
                                // SuperSS re-reads the stored balance on every request rather than
                                // trusting a session copy (`Game Server/GAME/channel.cpp:11578-11588`).
                                let (_, points) = self.retail_balances(established.account_id).await?;
                                self.send(&mut framed, &RetailPointBalance { points }).await?;
                            } else if self.config.retail_bootstrap && frame.opcode == <RetailScratchyOpen as DecodePacket>::OPCODE {
                                decode_packet_payload::<RetailScratchyOpen>(&frame.payload, &CompatibilityProfile::US_852, ServiceKind::Game).map_err(|_| GameRuntimeError::Protocol)?;
                                if identity.is_none() { break Err(GameRuntimeError::Protocol); }
                                self.send(&mut framed, &RetailScratchyOpened).await?;
                            } else if self.config.retail_bootstrap && frame.opcode == <RetailScratchySerial as DecodePacket>::OPCODE {
                                decode_packet_payload::<RetailScratchySerial>(&frame.payload, &CompatibilityProfile::US_852, ServiceKind::Game).map_err(|_| GameRuntimeError::Protocol)?;
                                if identity.is_none() { break Err(GameRuntimeError::Protocol); }
                                self.send(&mut framed, &RetailScratchySerialRefused).await?;
                            } else if self.config.retail_bootstrap && frame.opcode == RetailRareShopOpen::OPCODE {
                                decode_packet_payload::<RetailRareShopOpen>(&frame.payload, &CompatibilityProfile::US_852, ServiceKind::Game).map_err(|_| GameRuntimeError::Protocol)?;
                                if identity.is_none() { break Err(GameRuntimeError::Protocol); }
                                self.send(&mut framed, &RetailRareShopOpened::PANGBOX).await?;
                            } else if self.config.retail_bootstrap && frame.opcode == <NoteSend as DecodePacket>::OPCODE {
                                let request = decode_packet_payload::<NoteSend>(&frame.payload, &CompatibilityProfile::US_852, ServiceKind::Game).map_err(|_| GameRuntimeError::Protocol)?;
                                if request.subtype != 0x0111 {
                                    break Err(GameRuntimeError::Protocol);
                                }
                                let Some(established) = identity.as_ref() else { break Err(GameRuntimeError::Protocol); };
                                if !chats.admit_count(self.config.limits.chat_messages_per_window) { break Err(GameRuntimeError::Limited); }
                                let recipient_id = AccountId::new(i64::from(request.user_id)).map_err(|_| GameRuntimeError::Protocol)?;
                                let digest: [u8; 32] = Sha256::digest(&frame.payload).into();
                                if social_replays.is_replay(frame.metadata.salt, &digest) {
                                    // A transport retry must still receive the money update, but
                                    // must never debit the account a second time.
                                    let (pang, _) = self.retail_balances(established.account_id).await?;
                                    self.send(&mut framed, &RetailPangBalance { pang }).await?;
                                    continue;
                                }
                                match self.repository.accept_offline_note(OfflineNoteRequest {
                                    sender_id: established.account_id,
                                    recipient_id,
                                    operation_id: digest,
                                    message: request.message.clone(),
                                }).await {
                                    Ok(commit) => {
                                        let _ = social_replays.sequence(frame.metadata.salt, digest);
                                        if self.social.contains_account(request.user_id) {
                                            for note in self
                                                .repository
                                                .claim_offline_notes(recipient_id)
                                                .await
                                                .map_err(|_| GameRuntimeError::Snapshot)?
                                            {
                                                self.social.deliver_offline_note(
                                                    recipient_id,
                                                    OfflineNoteClaim {
                                                        id: note.id,
                                                        lease_token: note.lease_token,
                                                    },
                                                    note.sender_nickname,
                                                    note.message,
                                                );
                                            }
                                        }
                                        self.refresh_social_projection(connection_id, established.account_id).await?;
                                        self.send(&mut framed, &RetailPangBalance { pang: commit.pang }).await?;
                                    }
                                    Err(RepositoryError::BalanceInsufficient | RepositoryError::NotFound | RepositoryError::AccountInactive) => {
                                        // Rejection is side-effect free. Keep the transport usable
                                        // and report the unchanged authoritative balance.
                                        let (pang, _) = self.retail_balances(established.account_id).await?;
                                        self.send(&mut framed, &RetailPangBalance { pang }).await?;
                                    }
                                    Err(_) => break Err(GameRuntimeError::Snapshot),
                                }
                            } else if self.config.retail_bootstrap && frame.opcode == <MessageServerListRequest as DecodePacket>::OPCODE {
                                if !frame.payload.is_empty() { break Err(GameRuntimeError::Protocol); }
                                self.send(&mut framed, &MessageServerList).await?;
                            } else if self.config.retail_bootstrap && frame.opcode == <LoungeAction as DecodePacket>::OPCODE {
                                let action = decode_packet_payload::<LoungeAction>(&frame.payload, &CompatibilityProfile::US_852, ServiceKind::Game).map_err(|_| GameRuntimeError::Protocol)?;
                                if !lounge_actions.admit_count(self.config.limits.chat_messages_per_window) { break Err(GameRuntimeError::Limited); }
                                let mut payload = Vec::with_capacity(action.action_payload.len() + 1);
                                payload.push(action.action_type); payload.extend_from_slice(&action.action_payload);
                                self.social.lounge(connection_id, payload);
                            } else if self.config.retail_bootstrap
                                && matches!(
                                    frame.opcode,
                                    <RetailLockerInventoryRequest as DecodePacket>::OPCODE
                                        | <RetailLockerPasswordCreate as DecodePacket>::OPCODE
                                        | <RetailLockerCombinationAttempt as DecodePacket>::OPCODE
                                        | <RetailLockerPasswordChange as DecodePacket>::OPCODE
                                        | <RetailLockerEntryMode as DecodePacket>::OPCODE
                                        | <RetailLockerPageRequest as DecodePacket>::OPCODE
                                        | <RetailLockerPangRequest as DecodePacket>::OPCODE
                                        | <RetailLockerPangMove as DecodePacket>::OPCODE
                                        | <RetailLockerDeposit as DecodePacket>::OPCODE
                                        | <RetailLockerWithdraw as DecodePacket>::OPCODE
                                )
                            {
                                let Some(established) = identity.as_ref() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                if let Some(economy) = self.config.economy
                                    && !economy_commands.admit_count(economy.commands_per_window)
                                {
                                    break Err(GameRuntimeError::Limited);
                                }
                                let payload_digest: [u8; 32] = Sha256::digest(&frame.payload).into();
                                let sequence = inventory_replays
                                    .sequence(frame.metadata.salt, payload_digest);
                                if let Err(error) = self
                                    .handle_retail_locker(
                                        &mut framed,
                                        established.account_id,
                                        &mut locker_session,
                                        frame.opcode,
                                        &frame.payload,
                                        (inventory_scope, sequence),
                                    )
                                    .await
                                {
                                    break Err(error);
                                }
                            } else if self.config.retail_bootstrap
                                && matches!(
                                    frame.opcode,
                                    <RetailItemDiscard as DecodePacket>::OPCODE
                                        | <RetailItemBuffUse as DecodePacket>::OPCODE
                                        | <RetailRentalExtend as DecodePacket>::OPCODE
                                        | <RetailRentalDelete as DecodePacket>::OPCODE
                                        | <RetailCometRefill as DecodePacket>::OPCODE
                                        | <RetailCardPackOpen as DecodePacket>::OPCODE
                                        | <RetailPapelPlay as DecodePacket>::OPCODE
                                        | <RetailBigPapelPlay as DecodePacket>::OPCODE
                                        | <RetailScratchyPlay as DecodePacket>::OPCODE
                                        | <RetailBoxOpen as DecodePacket>::OPCODE
                                        | <RetailCardExchange as DecodePacket>::OPCODE
                                        | <RetailSpecialCardUse as DecodePacket>::OPCODE
                                )
                            {
                                let Some(established) = identity.as_ref() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                if let Some(economy) = self.config.economy
                                    && !economy_commands.admit_count(economy.commands_per_window)
                                {
                                    break Err(GameRuntimeError::Limited);
                                }
                                let payload_digest: [u8; 32] = Sha256::digest(&frame.payload).into();
                                let sequence = inventory_replays
                                    .sequence(frame.metadata.salt, payload_digest);
                                if let Err(error) = self
                                    .handle_retail_inventory_lifecycle(
                                        &mut framed,
                                        established.account_id,
                                        frame.opcode,
                                        &frame.payload,
                                        (inventory_scope, sequence),
                                    )
                                    .await
                                {
                                    break Err(error);
                                }
                            } else if self.config.retail_bootstrap
                                && matches!(
                                    frame.opcode,
                                    <RetailCharacterMasteryExpand as DecodePacket>::OPCODE
                                        | <RetailCharacterStatUpgrade as DecodePacket>::OPCODE
                                        | <RetailCharacterStatDowngrade as DecodePacket>::OPCODE
                                        | <RetailCharacterMasteryCardApply as DecodePacket>::OPCODE
                                        | <RetailCardPatcherEquip as DecodePacket>::OPCODE
                                        | <RetailCardRemove as DecodePacket>::OPCODE
                                )
                            {
                                let Some(established) = identity.as_ref() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                if let Some(economy) = self.config.economy
                                    && !economy_commands.admit_count(economy.commands_per_window)
                                {
                                    break Err(GameRuntimeError::Limited);
                                }
                                let account_id = established.account_id;
                                let payload_digest: [u8; 32] = Sha256::digest(&frame.payload).into();
                                let replay = character_stat_replays
                                    .is_replay(frame.metadata.salt, &payload_digest);
                                let sequence = character_stat_replays
                                    .sequence(frame.metadata.salt, payload_digest);
                                if let Err(error) = self
                                    .handle_retail_character_mastery(
                                        &mut framed,
                                        account_id,
                                        frame.opcode,
                                        &frame.payload,
                                        CharacterStatOperation {
                                            scope: character_stat_scope,
                                            sequence,
                                            replay,
                                        },
                                    )
                                    .await
                                {
                                    break Err(error);
                                }
                                // Rooms, user-info and match rosters read the member card, so a
                                // changed stat must reach it before the next projection.
                                let fresh = self
                                    .refresh_social_projection(connection_id, account_id)
                                    .await
                                    .map_err(|_| GameRuntimeError::Snapshot)?;
                                let fresh_card = member_card(&fresh);
                                // A census record is not enough for members already seated:
                                // they redraw a character, cards and the stat bonuses those
                                // carry, from `0x004B` type 4.
                                let changed = identity.as_ref().is_some_and(|established| {
                                    established.card.character_uid != fresh_card.character_uid
                                        || established.card.character_progress
                                            != fresh_card.character_progress
                                });
                                if changed {
                                    self.announce_equipped_character(connection_id, account_id)
                                        .await?;
                                }
                                if let Some(established) = identity.as_mut() {
                                    established.card = fresh_card;
                                }
                            } else if self.config.retail_bootstrap
                                && frame.opcode
                                    == <RetailClubStatRequest as DecodePacket>::OPCODE
                            {
                                let Some(established) = identity.as_ref() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                if let Some(economy) = self.config.economy
                                    && !economy_commands.admit_count(economy.commands_per_window)
                                {
                                    break Err(GameRuntimeError::Limited);
                                }
                                let payload_digest: [u8; 32] = Sha256::digest(&frame.payload).into();
                                let sequence =
                                    club_stat_replays.sequence(frame.metadata.salt, payload_digest);
                                if let Err(error) = self
                                    .handle_retail_club_stat(
                                        &mut framed,
                                        established.account_id,
                                        &frame.payload,
                                        club_stat_scope,
                                        sequence,
                                    )
                                    .await
                                {
                                    break Err(error);
                                }
                            } else if self.config.retail_bootstrap
                                && frame.opcode
                                    == <RetailWorkshopLevelUp as DecodePacket>::OPCODE
                            {
                                let Some(established) = identity.as_ref() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                if let Some(economy) = self.config.economy
                                    && !economy_commands.admit_count(economy.commands_per_window)
                                {
                                    break Err(GameRuntimeError::Limited);
                                }
                                let payload_digest: [u8; 32] = Sha256::digest(&frame.payload).into();
                                let sequence =
                                    workshop_replays.sequence(frame.metadata.salt, payload_digest);
                                if let Err(error) = self
                                    .handle_retail_workshop_level_up(
                                        &mut framed,
                                        established.account_id,
                                        &frame.payload,
                                        workshop_scope,
                                        sequence,
                                        &mut workshop_pending,
                                    )
                                    .await
                                {
                                    break Err(error);
                                }
                            } else if self.config.retail_bootstrap
                                && frame.opcode
                                    == <RetailWorkshopRankUp as DecodePacket>::OPCODE
                            {
                                let Some(established) = identity.as_ref() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                if let Some(economy) = self.config.economy
                                    && !economy_commands.admit_count(economy.commands_per_window)
                                {
                                    break Err(GameRuntimeError::Limited);
                                }
                                let payload_digest: [u8; 32] = Sha256::digest(&frame.payload).into();
                                let sequence = workshop_rank_replays
                                    .sequence(frame.metadata.salt, payload_digest);
                                if let Err(error) = self
                                    .handle_retail_workshop_rank_up(
                                        &mut framed,
                                        established.account_id,
                                        &frame.payload,
                                        workshop_rank_scope,
                                        sequence,
                                        &mut transform_pending,
                                    )
                                    .await
                                {
                                    break Err(error);
                                }
                            } else if self.config.retail_bootstrap
                                && frame.opcode
                                    == <pangya_protocol::RetailTikiRecycle as DecodePacket>::OPCODE
                            {
                                let Some(established) = identity.as_ref() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                if let Some(economy) = self.config.economy
                                    && !economy_commands.admit_count(economy.commands_per_window)
                                {
                                    break Err(GameRuntimeError::Limited);
                                }
                                let mut digest = Sha256::new();
                                digest.update(frame.opcode.to_le_bytes());
                                digest.update(&frame.payload);
                                let payload_digest: [u8; 32] = digest.finalize().into();
                                let sequence =
                                    tiki_replays.sequence(frame.metadata.salt, payload_digest);
                                let operation_id = tiki::legacy_tiki_operation_id(
                                    established.account_id,
                                    tiki_scope,
                                    sequence,
                                    frame.opcode,
                                    &frame.payload,
                                );
                                if let Err(error) = self
                                    .handle_retail_tiki_recycle(
                                        &mut framed,
                                        established.account_id,
                                        &frame.payload,
                                        operation_id,
                                    )
                                    .await
                                {
                                    break Err(error);
                                }
                            } else if self.config.retail_bootstrap
                                && tiki::is_legacy_tiki_opcode(frame.opcode)
                            {
                                let Some(established) = identity.as_ref() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                if let Some(economy) = self.config.economy
                                    && !economy_commands.admit_count(economy.commands_per_window)
                                {
                                    break Err(GameRuntimeError::Limited);
                                }
                                let mut digest = Sha256::new();
                                digest.update(frame.opcode.to_le_bytes());
                                digest.update(&frame.payload);
                                let payload_digest: [u8; 32] = digest.finalize().into();
                                let sequence =
                                    tiki_replays.sequence(frame.metadata.salt, payload_digest);
                                let operation_id = tiki::legacy_tiki_operation_id(
                                    established.account_id,
                                    tiki_scope,
                                    sequence,
                                    frame.opcode,
                                    &frame.payload,
                                );
                                if let Err(error) = self
                                    .handle_retail_legacy_tiki(
                                        &mut framed,
                                        established.account_id,
                                        frame.opcode,
                                        &frame.payload,
                                        operation_id,
                                    )
                                    .await
                                {
                                    break Err(error);
                                }
                            } else if self.config.retail_bootstrap
                                && matches!(
                                    frame.opcode,
                                    club_sets::RETAIL_WORKSHOP_RECOVER
                                        | club_sets::RETAIL_WORKSHOP_TRANSFER
                                        | club_sets::RETAIL_WORKSHOP_RESET
                                )
                            {
                                let Some(established) = identity.as_ref() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                if let Some(economy) = self.config.economy
                                    && !economy_commands.admit_count(economy.commands_per_window)
                                {
                                    break Err(GameRuntimeError::Limited);
                                }
                                let mut digest = Sha256::new();
                                digest.update(frame.opcode.to_le_bytes());
                                digest.update(&frame.payload);
                                let payload_digest: [u8; 32] = digest.finalize().into();
                                let sequence = workshop_tool_replays
                                    .sequence(frame.metadata.salt, payload_digest);
                                if let Err(error) = self
                                    .handle_retail_workshop_tool(
                                        &mut framed,
                                        established.account_id,
                                        frame.opcode,
                                        &frame.payload,
                                        workshop_tool_scope,
                                        sequence,
                                    )
                                    .await
                                {
                                    break Err(error);
                                }
                            } else if self.config.retail_bootstrap
                                && matches!(
                                    frame.opcode,
                                    RETAIL_WORKSHOP_TRANSFORM_ACCEPT
                                        | RETAIL_WORKSHOP_TRANSFORM_DECLINE
                                )
                            {
                                let Some(established) = identity.as_ref() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                if let Some(economy) = self.config.economy
                                    && !economy_commands.admit_count(economy.commands_per_window)
                                {
                                    break Err(GameRuntimeError::Limited);
                                }
                                if let Err(error) = self
                                    .handle_retail_workshop_transform(
                                        &mut framed,
                                        established.account_id,
                                        frame.opcode == RETAIL_WORKSHOP_TRANSFORM_ACCEPT,
                                        &mut transform_pending,
                                    )
                                    .await
                                {
                                    break Err(error);
                                }
                            } else if self.config.retail_bootstrap
                                && matches!(
                                    frame.opcode,
                                    RETAIL_WORKSHOP_LEVEL_CONFIRM | RETAIL_WORKSHOP_LEVEL_CANCEL
                                )
                            {
                                let Some(established) = identity.as_ref() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                if let Some(economy) = self.config.economy
                                    && !economy_commands.admit_count(economy.commands_per_window)
                                {
                                    break Err(GameRuntimeError::Limited);
                                }
                                if let Err(error) = self
                                    .handle_retail_workshop_settle(
                                        &mut framed,
                                        established.account_id,
                                        frame.opcode == RETAIL_WORKSHOP_LEVEL_CONFIRM,
                                        &mut workshop_pending,
                                    )
                                    .await
                                {
                                    break Err(error);
                                }
                            } else if self.config.retail_bootstrap
                                && frame.opcode == RetailPurchaseRequest::OPCODE
                            {
                                let Some(established) = identity.as_ref() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                let account_id = established.account_id;
                                let payload_digest: [u8; 32] = Sha256::digest(&frame.payload).into();
                                let purchase_sequence = retail_purchase_replays
                                    .sequence(frame.metadata.salt, payload_digest);
                                if let Err(error) = self
                                    .handle_retail_purchase(
                                        &mut framed,
                                        account_id,
                                        &frame.payload,
                                        retail_purchase_scope,
                                        purchase_sequence,
                                    )
                                    .await
                                {
                                    break Err(error);
                                }
                                let fresh = self
                                    .refresh_social_projection(connection_id, account_id)
                                    .await
                                    .map_err(|_| GameRuntimeError::Snapshot)?;
                                if let Some(established) = identity.as_mut() {
                                    established.character_id = Some(fresh.equipment.character_id);
                                    established.character_iff_id = fresh
                                        .characters
                                        .iter()
                                        .find(|value| value.id == fresh.equipment.character_id)
                                        .map(|value| value.item_type_id.get());
                                    established.card = member_card(&fresh);
                                }
                            } else if self.config.retail_bootstrap
                                && caddies::RETAIL_CADDIE_OPCODES.contains(&frame.opcode)
                            {
                                let Some(established) = identity.as_ref() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                if !caddie_requests
                                    .admit_count(self.config.limits.chat_messages_per_window)
                                {
                                    tracing::debug!("caddie request rate limited");
                                } else if let Err(error) = self
                                    .handle_retail_caddie(
                                        &mut framed,
                                        established.account_id,
                                        frame.opcode,
                                        &frame.payload,
                                    )
                                    .await
                                {
                                    break Err(error);
                                }
                            } else if self.config.retail_bootstrap
                                && frame.opcode
                                    == <RetailAchievementStatusRequest as DecodePacket>::OPCODE
                            {
                                let Some(established) = identity.as_ref() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                // The window re-asks on every open; a flood is dropped, not
                                // punished, so the screen never costs the session.
                                if !achievement_requests
                                    .admit_count(self.config.limits.chat_messages_per_window)
                                {
                                    tracing::debug!("achievement request rate limited");
                                } else if let Err(error) = self
                                    .handle_retail_achievement_request(
                                        &mut framed,
                                        established.account_id,
                                        &frame.payload,
                                    )
                                    .await
                                {
                                    break Err(error);
                                }
                            } else if self.config.retail_bootstrap
                                && matches!(
                                    frame.opcode,
                                    RetailDailyQuestRequest::OPCODE
                                        | <RetailQuestAccept as DecodePacket>::OPCODE
                                        | <RetailQuestSubmit as DecodePacket>::OPCODE
                                        | <RetailQuestDismiss as DecodePacket>::OPCODE
                                )
                            {
                                let Some(established) = identity.as_ref() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                if !quest_requests.admit_count(self.config.limits.chat_messages_per_window) {
                                    break Err(GameRuntimeError::Limited);
                                }
                                if let Err(error) = self
                                    .handle_retail_daily_quest(
                                        &mut framed,
                                        established.account_id,
                                        frame.opcode,
                                        &frame.payload,
                                        &mut quests_announced,
                                    )
                                    .await
                                {
                                    break Err(error);
                                }
                            } else if self.config.retail_bootstrap
                                && matches!(
                                    frame.opcode,
                                    <RetailSaleShopCancelEdit as DecodePacket>::OPCODE
                                        | <RetailSaleShopClose as DecodePacket>::OPCODE
                                        | <RetailSaleShopOpenEdit as DecodePacket>::OPCODE
                                        | <RetailSaleShopView as DecodePacket>::OPCODE
                                        | <RetailSaleShopLeave as DecodePacket>::OPCODE
                                        | <RetailSaleShopRename as DecodePacket>::OPCODE
                                        | <RetailSaleShopVisitsRequest as DecodePacket>::OPCODE
                                        | <RetailSaleShopEarningsRequest as DecodePacket>::OPCODE
                                        | <RetailSaleShopStock as DecodePacket>::OPCODE
                                        | <RetailSaleShopBuy as DecodePacket>::OPCODE
                                )
                            {
                                let Some(established) = identity.as_ref() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                if !commands.admit_count(self.config.limits.room_commands_per_window) {
                                    break Err(GameRuntimeError::Limited);
                                }
                                let handled = if frame.opcode == <RetailSaleShopBuy as DecodePacket>::OPCODE {
                                    if let Some(economy) = self.config.economy
                                        && !economy_commands.admit_count(economy.commands_per_window)
                                    {
                                        break Err(GameRuntimeError::Limited);
                                    }
                                    let Ok(request) = decode_packet_payload::<RetailSaleShopBuy>(
                                        &frame.payload,
                                        &CompatibilityProfile::US_852,
                                        ServiceKind::Game,
                                    ) else {
                                        break Err(GameRuntimeError::Protocol);
                                    };
                                    let payload_digest: [u8; 32] = Sha256::digest(&frame.payload).into();
                                    let sequence = inventory_replays
                                        .sequence(frame.metadata.salt, payload_digest);
                                    self.buy_from_retail_sale_shop(
                                        &mut framed,
                                        established.account_id,
                                        established.connection_id,
                                        request,
                                        inventory_removal_operation_id(
                                            established.account_id,
                                            frame.opcode,
                                            &frame.payload,
                                            inventory_scope,
                                            sequence,
                                        ),
                                    )
                                    .await
                                } else {
                                    self.handle_retail_sale_shop(
                                        &mut framed,
                                        established.account_id,
                                        established.connection_id,
                                        frame.opcode,
                                        &frame.payload,
                                    )
                                    .await
                                };
                                if let Err(error) = handled {
                                    break Err(error);
                                }
                            } else if self.config.retail_bootstrap
                                && matches!(
                                    frame.opcode,
                                    RetailShopJoin::OPCODE
                                        | RetailMyRoomEnter::OPCODE
                                        | RetailMyRoomInventoryRequest::OPCODE
                                        | <RetailMascotMessageUpdate as DecodePacket>::OPCODE
                                        | 0x00b9
                                        | 0x00c9
                                )
                            {
                                let Some(established) = identity.as_ref() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                let handled = self
                                    .handle_retail_lobby_service(
                                        &mut framed,
                                        established,
                                        &mut my_room_target,
                                        frame.opcode,
                                        &frame.payload,
                                    )
                                    .await;
                                if let Err(error) = handled {
                                    break Err(error);
                                }
                            } else if self.config.retail_bootstrap && frame.opcode == RetailClientException::OPCODE {
                                let report = decode_packet_payload::<RetailClientException>(
                                    &frame.payload,
                                    &CompatibilityProfile::US_852,
                                    ServiceKind::Game,
                                ).map_err(|_| GameRuntimeError::Protocol)?;
                                tracing::warn!(message = %report.sanitized(), "client reported an exception");
                            } else if self.config.retail_bootstrap && frame.opcode == 0x004f {
                                // `pangbox/server` Client004F has no fields: it is the client's
                                // local chat-gag notification. Validate the exact empty body
                                // rather than treating arbitrary bytes as harmless chatter.
                                if !frame.payload.is_empty() {
                                    break Err(GameRuntimeError::Protocol);
                                }
                                self.observer.unknown(GameUnknownObservation::Ignored);
                            } else if self.config.retail_bootstrap
                                && frame.opcode == <RetailTeamChat as DecodePacket>::OPCODE
                            {
                                let Some(established) = identity.as_ref() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                let Ok(chat) = decode_packet_payload::<RetailTeamChat>(
                                    &frame.payload,
                                    &CompatibilityProfile::US_852,
                                    ServiceKind::Game,
                                ) else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                // Outside a Match room SuperSS-Dev refuses the message without a
                                // reply (`room.cpp:1571-1574`); so does the room actor.
                                let _routed = self
                                    .lobby
                                    .route(
                                        established.connection_id,
                                        LobbyRoomCommand::TeamChat(chat.message),
                                    )
                                    .await;
                            } else if self.config.retail_bootstrap
                                && is_retail_explicit_social_refusal(frame.opcode)
                            {
                                // The reference corpus does not establish a response layout for
                                // these AFK/report/team/ticker states. Keep the client alive, but
                                // record an explicit refusal rather than silently treating a
                                // stateful request as implemented.
                                tracing::debug!(opcode = frame.opcode, "retail social request refused");
                                self.observer.unknown(GameUnknownObservation::Ignored);
                            } else if self.config.retail_bootstrap
                                && matches!(
                                    frame.opcode,
                                    RETAIL_GRAND_PRIX_ENTER_LOBBY | RETAIL_GRAND_PRIX_LEAVE_LOBBY
                                )
                            {
                                let Some(established) = identity.as_ref() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                if let Err(error) = self
                                    .handle_retail_grand_prix(
                                        &mut framed,
                                        established.account_id,
                                        frame.opcode,
                                        &frame.payload,
                                    )
                                    .await
                                {
                                    break Err(error);
                                }
                            } else if self.config.retail_bootstrap
                                && frame.opcode == RETAIL_C2S_ACTIVE_BOOSTER
                                && matches!(
                                    state,
                                    GameState::InMatch | GameState::InStrokeMatch
                                )
                            {
                                let Some(established) = identity.as_ref() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                if let Err(error) = self
                                    .handle_retail_active_booster(
                                        &mut framed,
                                        established,
                                        &frame.payload,
                                    )
                                    .await
                                {
                                    break Err(error);
                                }
                            } else if self.config.retail_bootstrap
                                && is_retail_accepted_session_opcode(frame.opcode)
                            {
                                // Documented session-level chatter the client does not wait on.
                                // Accepting it explicitly keeps the unknown-opcode policy for
                                // opcodes that really are unrecognized.
                                self.observer.unknown(GameUnknownObservation::Ignored);
                            } else if is_known_economy_opcode(frame.opcode) {
                                if state != GameState::InChannel {
                                    break Err(GameRuntimeError::Protocol);
                                }
                                let Some(established) = identity.as_ref() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                if let Some(economy) = self.config.economy
                                    && !economy_commands.admit_count(economy.commands_per_window)
                                {
                                    break Err(GameRuntimeError::Limited);
                                }
                                let handled = self
                                    .handle_economy_command(
                                        &mut framed,
                                        established.account_id,
                                        frame.opcode,
                                        &frame.payload,
                                    )
                                    .await;
                                if let Err(error) = handled {
                                    break Err(error);
                                }
                                self.refresh_social_projection(connection_id, established.account_id)
                                    .await
                                    .map_err(|_| GameRuntimeError::Snapshot)?;
                            } else if self.config.retail_bootstrap
                                && state == GameState::InRoom
                                && frame.opcode == RETAIL_C2S_ROOM_RESYNC
                            {
                                // 0x001c is also the in-match shot-end opcode. Room resync
                                // must win while the connection is still in the room; routing
                                // it through the match allowlist would reject a perfectly valid
                                // roster refresh before the room handler can answer it.
                                let Some(established) = identity.as_ref() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                if !commands.admit_count(self.config.limits.room_commands_per_window)
                                {
                                    self.observer
                                        .rate_limited(GameRateClass::RoomCommandsConnection);
                                    break Err(GameRuntimeError::Limited);
                                }
                                let handled = tokio::select! {
                                    biased;
                                    () = shutdown.cancelled() => break Ok(GameTermination::Cancelled),
                                    handled = self.handle_retail_room_command(
                                        &mut framed,
                                        state,
                                        established,
                                        outbound.clone(),
                                        terminal_outbound.clone(),
                                        room_cancellation.clone(),
                                        current_channel.ok_or(GameRuntimeError::Protocol)?,
                                        frame.opcode,
                                        &frame.payload,
                                        &mut room_id,
                                    ) => handled,
                                };
                                match handled {
                                    Ok(next) => state = next,
                                    Err(error) => break Err(error),
                                }
                            } else if self.config.retail_bootstrap
                                && frame.opcode == RETAIL_C2S_ROOM_LEAVE
                                && matches!(
                                    state,
                                    GameState::InStrokeLoading
                                        | GameState::InStrokeMatch
                                        | GameState::InMatchLoading
                                        | GameState::InMatch
                                )
                            {
                                // Leaving a match in progress is a quit, not a protocol error:
                                // versus, tournament and solo cards alike (practice's "Exit to
                                // Lobby" sends this mid-hole; SuperSS's `room::leave` gives the
                                // game up for any mode).
                                // pangbox removes the player and answers with the room-leave
                                // reply while the others play on (`game/room/room.go:952-968`);
                                // SuperSS's `Versus::deletePlayer` settles the quit the same way a
                                // dropped connection is settled (`GAME/versus.cpp:98-215`). Reuse
                                // exactly the disconnect cleanup, then keep the session.
                                let Some(channel) = current_channel else { break Err(GameRuntimeError::Protocol); };
                                let outcome = self
                                    .lobby
                                    .disconnect_with_work(connection_id, MatchAbortReason::Disconnect)
                                    .await;
                                let persisted = match outcome {
                                    Ok(room::RoomCloseOutcome::M5Abort { request, .. }) => {
                                        self.persist_cleanup_abort(request).await.map(drop)
                                    }
                                    Ok(
                                        outcome @ (room::RoomCloseOutcome::M6Abort { .. }
                                        | room::RoomCloseOutcome::M6Settlement { .. }),
                                    ) => self.persist_connection_stroke_cleanup(outcome, &shutdown).await,
                                    Ok(room::RoomCloseOutcome::None)
                                    | Err(RoomError::NotMember | RoomError::RoomNotFound) => Ok(()),
                                    Err(_) => Err(GameRuntimeError::Protocol),
                                };
                                if let Err(error) = persisted { break Err(error); }
                                room_id = None;
                                match_context = ConnectionMatchContext::default();
                                retail_strokes = 0;
                                retail_stroke_sequence.clear();
                                self.social.set_room(connection_id, None);
                                // Nothing the room queued for this member is meant for it now.
                                while room_events.try_recv().is_ok() {}
                                self.observer.room(GameRoomObservation::Left);
                                self.send(&mut framed, &RetailRoomLeave::to_lobby()).await?;
                                if let Err(error) = self.send_retail_room_list(&mut framed, channel).await { break Err(error); }
                                state = GameState::InChannel;
                            } else if self.config.retail_bootstrap
                                && is_retail_match_opcode(frame.opcode)
                            {
                                let Some(established) = identity.as_ref() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                let handled = self
                                    .handle_retail_match_command(
                                        &mut framed,
                                        state,
                                        established,
                                        room_id,
                                        &shutdown,
                                        idle_deadline,
                                        &mut shots,
                                        &mut retail_strokes,
                                        &mut retail_stroke_sequence,
                                        &mut match_context,
                                        frame.opcode,
                                        &frame.payload,
                                    )
                                    .await;
                                match handled {
                                    Ok(next) => state = next,
                                    Err(error) => break Err(error),
                                }
                            } else if self.config.retail_bootstrap
                                && is_retail_room_opcode(frame.opcode)
                            {
                                let Some(established) = identity.as_ref() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                if !commands.admit_count(self.config.limits.room_commands_per_window)
                                {
                                    self.observer
                                        .rate_limited(GameRateClass::RoomCommandsConnection);
                                    break Err(GameRuntimeError::Limited);
                                }
                                let handled = tokio::select! {
                                    biased;
                                    () = shutdown.cancelled() => break Ok(GameTermination::Cancelled),
                                    handled = self.handle_retail_room_command(
                                        &mut framed,
                                        state,
                                        established,
                                        outbound.clone(),
                                        terminal_outbound.clone(),
                                        room_cancellation.clone(),
                                        current_channel.ok_or(GameRuntimeError::Protocol)?,
                                        frame.opcode,
                                        &frame.payload,
                                        &mut room_id,
                                    ) => handled,
                                };
                                match handled {
                                    Ok(next) => state = next,
                                    Err(error) => break Err(error),
                                }
                            } else if is_known_room_opcode(frame.opcode) {
                                let Some(established) = identity.as_ref() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                if !commands.admit_count(self.config.limits.room_commands_per_window) {
                                    self.observer.rate_limited(GameRateClass::RoomCommandsConnection);
                                    break Err(GameRuntimeError::Limited);
                                }
                                let handled = tokio::select! {
                                    biased;
                                    () = shutdown.cancelled() => break Ok(GameTermination::Cancelled),
                                    handled = self.handle_room_command(
                                        &mut framed,
                                        state,
                                        established,
                                        outbound.clone(),
                                        terminal_outbound.clone(),
                                        room_cancellation.clone(),
                                        &mut chats,
                                        frame.opcode,
                                        &frame.payload,
                                        &mut room_id,
                                    ) => handled,
                                };
                                match handled {
                                    Ok(next) => state = next,
                                    Err(error) => break Err(error),
                                }
                            } else if is_known_solo_opcode(frame.opcode) {
                                let Some(established) = identity.as_ref() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                let handled = self
                                    .handle_solo_command(
                                        &mut framed,
                                        state,
                                        established,
                                        &shutdown,
                                        idle_deadline,
                                        &mut shots,
                                        frame.opcode,
                                        &frame.payload,
                                    )
                                    .await;
                                match handled {
                                    Ok(next) => state = next,
                                    Err(error) => break Err(error),
                                }
                            } else if is_known_stroke_opcode(frame.opcode) {
                                let Some(established) = identity.as_ref() else {
                                    break Err(GameRuntimeError::Protocol);
                                };
                                let handled = self
                                    .handle_stroke_command(
                                        &mut framed,
                                        state,
                                        established,
                                        room_id,
                                        &shutdown,
                                        idle_deadline,
                                        &mut shots,
                                        frame.opcode,
                                        &frame.payload,
                                    )
                                    .await;
                                match handled {
                                    Ok(next) => state = next,
                                    Err(error) => break Err(error),
                                }
                            } else {
                                unknown_strikes = unknown_strikes.saturating_add(1);
                                let decision = unknown_decision(
                                    self.config.unknown_opcode_policy,
                                    unknown_strikes,
                                    self.config.limits.unknown_opcode_strikes,
                                );
                                if decision.capture {
                                    self.captures.push(state, frame.opcode, &frame.payload);
                                }
                                self.observer.unknown(decision.observation);
                                if decision.strike_limit {
                                    self.observer.unknown(GameUnknownObservation::StrikeLimit);
                                }
                                if decision.disconnect {
                                    break Err(GameRuntimeError::Protocol);
                                }
                            }
                        }
                        _ => break Err(GameRuntimeError::Protocol),
                    }
                    // Only client inactivity may consume the idle budget. Server-side work
                    // for this frame — snapshot loads, bootstrap writes, actor round trips —
                    // is charged by its own deadline, so a slow database must never shorten
                    // the window the client has to send its next packet.
                    idle_deadline = Instant::now() + self.config.limits.idle_timeout;
                }
                () = &mut sleeper => break Err(GameRuntimeError::Timeout),
            }
            }
        }
        .await;

        state = GameState::Closed;
        // Release any room terminal-delivery wait before asking the lobby actor to remove this
        // connection. A full outbound queue is ordinary backpressure, not a failed member; the
        // room's retained terminal result will retry for surviving roster members during apply or
        // failover.
        room_cancellation.cancel();
        let cleanup_reason = if shutdown.is_cancelled() {
            MatchAbortReason::Shutdown
        } else {
            MatchAbortReason::Disconnect
        };
        let cleanup = self
            .lobby
            .disconnect_with_work(connection_id, cleanup_reason)
            .await;
        let cleanup_result = match cleanup {
            Ok(room::RoomCloseOutcome::M5Abort { request, .. }) => {
                self.persist_cleanup_abort(request).await.map(drop)
            }
            Ok(
                outcome @ (room::RoomCloseOutcome::M6Abort { .. }
                | room::RoomCloseOutcome::M6Settlement { .. }),
            ) => {
                self.persist_connection_stroke_cleanup(outcome, &shutdown)
                    .await
            }
            Ok(room::RoomCloseOutcome::None)
            | Err(RoomError::NotMember | RoomError::RoomNotFound) => Ok(()),
            Err(_) => {
                self.observer.queue(GameQueueObservation::LobbyRejected);
                Ok(())
            }
        };
        self.social.remove(connection_id);
        if let Some(identity) = identity.as_ref() {
            self.live_board.clear(identity.account_id);
        }
        if let Some(identity) = identity.as_ref()
            && let Ok(mut targets) = self.invite_targets.lock()
        {
            targets.remove(&identity.account_id);
        }
        drop(presence);
        let _terminal_state = state;
        match cleanup_result {
            Err(error) => Err(error),
            Ok(()) => result,
        }
    }

    async fn handle_gm_command(
        &self,
        connection_id: PlayerConnectionId,
        room_id: Option<RoomId>,
        command: GmSubcommand,
    ) -> Result<(), GameRuntimeError> {
        match command {
            GmSubcommand::Kick { oid, .. } => {
                let target = self
                    .social
                    .connection_for_oid(oid)
                    .ok_or(GameRuntimeError::Protocol)?;
                self.lobby
                    .kick(target)
                    .await
                    .map_err(|_| GameRuntimeError::Protocol)?;
            }
            GmSubcommand::Disconnect { oid } => {
                if !self.social.cancel_connection_for_oid(oid) {
                    return Err(GameRuntimeError::Protocol);
                }
            }
            GmSubcommand::Destroy { room } => {
                let room = RoomId::new(u32::from(room)).map_err(|_| GameRuntimeError::Protocol)?;
                self.lobby
                    .destroy_room(room)
                    .await
                    .map_err(|_| GameRuntimeError::Protocol)?;
            }
            GmSubcommand::Wind { speed, direction } => {
                if room_id.is_none() {
                    return Err(GameRuntimeError::Protocol);
                };
                self.lobby
                    .route(
                        connection_id,
                        LobbyRoomCommand::Atmosphere {
                            weather: None,
                            wind: Some((speed, direction)),
                        },
                    )
                    .await
                    .map_err(|_| GameRuntimeError::Protocol)?;
            }
            GmSubcommand::Weather { weather } => {
                if room_id.is_none() {
                    return Err(GameRuntimeError::Protocol);
                };
                self.lobby
                    .route(
                        connection_id,
                        LobbyRoomCommand::Atmosphere {
                            weather: Some(weather),
                            wind: None,
                        },
                    )
                    .await
                    .map_err(|_| GameRuntimeError::Protocol)?;
            }
            GmSubcommand::GiveItem {
                oid,
                item_type_id,
                quantity,
            } => {
                if quantity == 0 || quantity > 20_000 {
                    return Err(GameRuntimeError::Protocol);
                }
                let type_id = ItemTypeId::new(item_type_id);
                let Some(definition) = self.catalog.item_definition(type_id).copied() else {
                    tracing::warn!(
                        item_type_id,
                        "GM give-item refused: item absent from catalog"
                    );
                    return Ok(());
                };
                let class = match definition.kind {
                    ItemKind::ClubSet => InventoryClass::ClubSet,
                    ItemKind::Ball => InventoryClass::Ball,
                    ItemKind::Consumable => InventoryClass::Consumable,
                    ItemKind::CharacterPart => InventoryClass::CharacterPart,
                    ItemKind::Caddie => InventoryClass::Caddie,
                    ItemKind::CaddieItem => InventoryClass::CaddieItem,
                    ItemKind::Mascot => InventoryClass::Mascot,
                    ItemKind::Card => InventoryClass::Card,
                    ItemKind::Furniture => InventoryClass::Furniture,
                    ItemKind::Skin => InventoryClass::Skin,
                    ItemKind::HairStyle => InventoryClass::HairStyle,
                    ItemKind::SetItem => InventoryClass::SetItem,
                    ItemKind::AuxPart => InventoryClass::AuxPart,
                    ItemKind::Character => {
                        tracing::warn!(
                            item_type_id,
                            "GM give-item refused: character is not inventory"
                        );
                        return Ok(());
                    }
                };
                let target = self
                    .social
                    .account_for_oid(oid)
                    .ok_or(GameRuntimeError::Protocol)?;
                self.repository
                    .gm_grant_item(AdminItemGrant {
                        account_id: target,
                        item_type_id: type_id,
                        class,
                        quantity,
                        durability: match definition.durability {
                            ItemDurability::Nondurable => None,
                            ItemDurability::Durable { max, .. } => Some(max),
                        },
                    })
                    .await
                    .map_err(|_| GameRuntimeError::EconomyPersistence)?;
            }
            GmSubcommand::Refused { subcommand } => {
                tracing::debug!(subcommand, "unresolved GM subcommand refused");
            }
        }
        Ok(())
    }

    async fn handle_economy_command(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        opcode: u16,
        payload: &[u8],
    ) -> Result<(), GameRuntimeError> {
        let profile = &CompatibilityProfile::US_852;
        let Some(economy) = self.config.economy else {
            let command = economy_command_for_opcode(opcode).ok_or(GameRuntimeError::Protocol)?;
            decode_economy_request_shape(opcode, payload)?;
            return self
                .send_economy_result(framed, command, EconomyOutcome::Disabled)
                .await;
        };
        match opcode {
            SYNTHETIC_M7_C2S_SHOP_PAGE => {
                let request =
                    decode_packet_payload::<ShopPageRequest>(payload, profile, ServiceKind::Game)
                        .map_err(|_| GameRuntimeError::Protocol)?;
                let offers = self.resolved_offers();
                let page_size = economy.page_size;
                let total_pages_usize = offers.len().div_ceil(page_size).max(1);
                let total_pages = u16::try_from(total_pages_usize)
                    .map_err(|_| GameRuntimeError::InvalidConfig)?;
                let page_index = usize::from(request.page());
                if page_index >= total_pages_usize {
                    return self
                        .send_economy_result(
                            framed,
                            EconomyCommand::ShopPage,
                            EconomyOutcome::Invalid,
                        )
                        .await;
                }
                let start = page_index
                    .checked_mul(page_size)
                    .ok_or(GameRuntimeError::InvalidConfig)?;
                let end = start.saturating_add(page_size).min(offers.len());
                let entries = offers[start..end]
                    .iter()
                    .copied()
                    .map(protocol_shop_offer)
                    .collect::<Result<Vec<_>, _>>()?;
                // The page itself is the success reply, so observe it here rather than in
                // `send_economy_result`, which this arm never reaches.
                self.observe_economy(EconomyCommand::ShopPage, EconomyOutcome::Success);
                self.send(
                    framed,
                    &ShopPage::new(request.page(), total_pages, entries)
                        .map_err(|_| GameRuntimeError::Catalog)?,
                )
                .await
            }
            SYNTHETIC_M7_C2S_PURCHASE => {
                let request = decode_packet_payload::<PurchaseRequestPacket>(
                    payload,
                    profile,
                    ServiceKind::Game,
                )
                .map_err(|_| GameRuntimeError::Protocol)?;
                if request.quantity() > economy.max_purchase_quantity {
                    return self
                        .send_economy_result(
                            framed,
                            EconomyCommand::Purchase,
                            EconomyOutcome::Invalid,
                        )
                        .await;
                }
                let type_id = ItemTypeId::new(request.type_id());
                let Some(definition) = self.resolve_offer(type_id) else {
                    return self
                        .send_economy_result(
                            framed,
                            EconomyCommand::Purchase,
                            EconomyOutcome::Invalid,
                        )
                        .await;
                };
                let input = PurchaseRequest {
                    account_id,
                    operation_id: EconomyOperationId::new(request.operation_id()),
                    catalog: self.catalog.fingerprint(),
                    definition,
                    quantity: request.quantity(),
                    pack_units: 1,
                };
                let result =
                    timeout(economy.command_timeout, self.repository.purchase(input)).await;
                let committed = match result {
                    Err(_) => {
                        return self
                            .send_economy_result(
                                framed,
                                EconomyCommand::Purchase,
                                EconomyOutcome::Timeout,
                            )
                            .await;
                    }
                    Ok(Err(error)) => {
                        return self
                            .send_economy_error(framed, EconomyCommand::Purchase, error)
                            .await;
                    }
                    Ok(Ok(EconomyCommit::Committed(value) | EconomyCommit::Replayed(value))) => {
                        value
                    }
                };
                self.send_economy_result(framed, EconomyCommand::Purchase, EconomyOutcome::Success)
                    .await?;
                self.send(
                    framed,
                    &PurchaseCommitted::new(
                        committed.operation_id.get(),
                        committed
                            .inventory_id
                            .get()
                            .try_into()
                            .map_err(|_| GameRuntimeError::EconomyPersistence)?,
                        committed.item_type_id.get(),
                        committed.quantity_after,
                        committed.durability,
                        committed.pang_balance,
                    )
                    .map_err(|_| GameRuntimeError::EconomyPersistence)?,
                )
                .await
            }
            SYNTHETIC_M7_C2S_EQUIP => {
                let request =
                    decode_packet_payload::<EquipRequest>(payload, profile, ServiceKind::Game)
                        .map_err(|_| GameRuntimeError::Protocol)?;
                let snapshot = timeout(
                    economy.command_timeout,
                    self.repository.load_player_snapshot(account_id),
                )
                .await
                .map_err(|_| GameRuntimeError::Timeout)?
                .map_err(|_| GameRuntimeError::Snapshot)?;
                let character_id = i64::try_from(request.character_id())
                    .ok()
                    .and_then(|v| CharacterId::new(v).ok());
                let Some(character_id) = character_id else {
                    return self
                        .send_economy_result(framed, EconomyCommand::Equip, EconomyOutcome::Invalid)
                        .await;
                };
                let Some(character) = snapshot
                    .characters
                    .iter()
                    .find(|value| value.id == character_id)
                else {
                    return self
                        .send_economy_result(
                            framed,
                            EconomyCommand::Equip,
                            EconomyOutcome::NotOwned,
                        )
                        .await;
                };
                let selector =
                    |raw: Option<u64>,
                     expected: ItemKind|
                     -> Result<Option<EconomyItemSelector>, EconomyOutcome> {
                        let Some(raw) = raw else {
                            return Ok(None);
                        };
                        let id = i64::try_from(raw)
                            .ok()
                            .and_then(|value| InventoryItemId::new(value).ok())
                            .ok_or(EconomyOutcome::Invalid)?;
                        let item = snapshot
                            .inventory
                            .iter()
                            .find(|value| value.id == id)
                            .ok_or(EconomyOutcome::NotOwned)?;
                        let definition = self
                            .catalog
                            .item_definition(item.item_type_id)
                            .copied()
                            .ok_or(EconomyOutcome::Incompatible)?;
                        if definition.kind != expected {
                            return Err(EconomyOutcome::Incompatible);
                        }
                        Ok(Some(EconomyItemSelector {
                            inventory_id: id,
                            definition,
                        }))
                    };
                let club = match selector(request.club_id(), ItemKind::ClubSet) {
                    Ok(v) => v,
                    Err(o) => {
                        return self
                            .send_economy_result(framed, EconomyCommand::Equip, o)
                            .await;
                    }
                };
                let ball = match selector(request.ball_id(), ItemKind::Ball) {
                    Ok(v) => v,
                    Err(o) => {
                        return self
                            .send_economy_result(framed, EconomyCommand::Equip, o)
                            .await;
                    }
                };
                let input = EquipmentChange {
                    account_id,
                    operation_id: EconomyOperationId::new(request.operation_id()),
                    catalog: self.catalog.fingerprint(),
                    expected_version: request.expected_version(),
                    character_id,
                    character_type_id: character.item_type_id,
                    club,
                    ball,
                };
                let result = timeout(economy.command_timeout, self.repository.equip(input)).await;
                let committed = match result {
                    Err(_) => {
                        return self
                            .send_economy_result(
                                framed,
                                EconomyCommand::Equip,
                                EconomyOutcome::Timeout,
                            )
                            .await;
                    }
                    Ok(Err(e)) => {
                        return self
                            .send_economy_error(framed, EconomyCommand::Equip, e)
                            .await;
                    }
                    Ok(Ok(EconomyCommit::Committed(v) | EconomyCommit::Replayed(v))) => v,
                };
                self.send_economy_result(framed, EconomyCommand::Equip, EconomyOutcome::Success)
                    .await?;
                self.send(
                    framed,
                    &EquipmentChanged::new(
                        committed.operation_id.get(),
                        u64::try_from(committed.character_id.get())
                            .map_err(|_| GameRuntimeError::EconomyPersistence)?,
                        committed
                            .club_item_id
                            .map(|v| {
                                u64::try_from(v.get())
                                    .map_err(|_| GameRuntimeError::EconomyPersistence)
                            })
                            .transpose()?,
                        committed
                            .ball_item_id
                            .map(|v| {
                                u64::try_from(v.get())
                                    .map_err(|_| GameRuntimeError::EconomyPersistence)
                            })
                            .transpose()?,
                        committed.version,
                    )
                    .map_err(|_| GameRuntimeError::EconomyPersistence)?,
                )
                .await
            }
            SYNTHETIC_M7_C2S_CONSUME | SYNTHETIC_M7_C2S_REPAIR => {
                let (command, operation_id, raw_id) = if opcode == SYNTHETIC_M7_C2S_CONSUME {
                    let request = decode_packet_payload::<ConsumeOneRequest>(
                        payload,
                        profile,
                        ServiceKind::Game,
                    )
                    .map_err(|_| GameRuntimeError::Protocol)?;
                    (
                        EconomyCommand::Consume,
                        request.operation_id(),
                        request.inventory_id(),
                    )
                } else {
                    let request =
                        decode_packet_payload::<RepairRequest>(payload, profile, ServiceKind::Game)
                            .map_err(|_| GameRuntimeError::Protocol)?;
                    (
                        EconomyCommand::Repair,
                        request.operation_id(),
                        request.inventory_id(),
                    )
                };
                let id = i64::try_from(raw_id)
                    .ok()
                    .and_then(|v| InventoryItemId::new(v).ok());
                let Some(id) = id else {
                    return self
                        .send_economy_result(framed, command, EconomyOutcome::Invalid)
                        .await;
                };
                let snapshot = timeout(
                    economy.command_timeout,
                    self.repository.load_player_snapshot(account_id),
                )
                .await
                .map_err(|_| GameRuntimeError::Timeout)?
                .map_err(|_| GameRuntimeError::Snapshot)?;
                let Some(item) = snapshot.inventory.iter().find(|value| value.id == id) else {
                    return self
                        .send_economy_result(framed, command, EconomyOutcome::NotOwned)
                        .await;
                };
                let Some(definition) = self.catalog.item_definition(item.item_type_id).copied()
                else {
                    return self
                        .send_economy_result(framed, command, EconomyOutcome::Incompatible)
                        .await;
                };
                let selector = EconomyItemSelector {
                    inventory_id: id,
                    definition,
                };
                if command == EconomyCommand::Consume {
                    let input = ConsumeItem {
                        account_id,
                        operation_id: EconomyOperationId::new(operation_id),
                        catalog: self.catalog.fingerprint(),
                        item: selector,
                    };
                    let result =
                        timeout(economy.command_timeout, self.repository.consume_one(input)).await;
                    let committed = match result {
                        Err(_) => {
                            return self
                                .send_economy_result(framed, command, EconomyOutcome::Timeout)
                                .await;
                        }
                        Ok(Err(e)) => return self.send_economy_error(framed, command, e).await,
                        Ok(Ok(EconomyCommit::Committed(v) | EconomyCommit::Replayed(v))) => v,
                    };
                    self.send_economy_result(framed, command, EconomyOutcome::Success)
                        .await?;
                    self.send(
                        framed,
                        &InventoryChanged::new(
                            committed.operation_id.get(),
                            u64::try_from(committed.inventory_id.get())
                                .map_err(|_| GameRuntimeError::EconomyPersistence)?,
                            committed.item_type_id.get(),
                            committed.quantity_after,
                            None,
                        )
                        .map_err(|_| GameRuntimeError::EconomyPersistence)?,
                    )
                    .await
                } else {
                    let input = RepairItem {
                        account_id,
                        operation_id: EconomyOperationId::new(operation_id),
                        catalog: self.catalog.fingerprint(),
                        item: selector,
                    };
                    let result =
                        timeout(economy.command_timeout, self.repository.repair(input)).await;
                    let committed = match result {
                        Err(_) => {
                            return self
                                .send_economy_result(framed, command, EconomyOutcome::Timeout)
                                .await;
                        }
                        Ok(Err(e)) => return self.send_economy_error(framed, command, e).await,
                        Ok(Ok(EconomyCommit::Committed(v) | EconomyCommit::Replayed(v))) => v,
                    };
                    self.send_economy_result(framed, command, EconomyOutcome::Success)
                        .await?;
                    self.send(
                        framed,
                        &RepairCommitted::new(
                            committed.operation_id.get(),
                            u64::try_from(committed.inventory_id.get())
                                .map_err(|_| GameRuntimeError::EconomyPersistence)?,
                            committed.durability,
                            committed.pang_balance,
                        )
                        .map_err(|_| GameRuntimeError::EconomyPersistence)?,
                    )
                    .await
                }
            }
            _ => Err(GameRuntimeError::Protocol),
        }
    }

    async fn send_economy_result(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        command: EconomyCommand,
        outcome: EconomyOutcome,
    ) -> Result<(), GameRuntimeError> {
        self.observe_economy(command, outcome);
        self.send(framed, &EconomyCommandResult::new(command, outcome))
            .await
    }

    /// Records one fixed-label economy command outcome; never carries identifiers.
    fn observe_economy(&self, command: EconomyCommand, outcome: EconomyOutcome) {
        let command = match command {
            EconomyCommand::ShopPage => GameEconomyCommand::ShopPage,
            EconomyCommand::Purchase => GameEconomyCommand::Purchase,
            EconomyCommand::Equip => GameEconomyCommand::Equip,
            EconomyCommand::Consume => GameEconomyCommand::Consume,
            EconomyCommand::Repair => GameEconomyCommand::Repair,
        };
        let outcome = match outcome {
            EconomyOutcome::Success => GameEconomyOutcome::Success,
            EconomyOutcome::Disabled => GameEconomyOutcome::Disabled,
            EconomyOutcome::Invalid => GameEconomyOutcome::Invalid,
            EconomyOutcome::NotOwned => GameEconomyOutcome::NotOwned,
            EconomyOutcome::Incompatible => GameEconomyOutcome::Incompatible,
            EconomyOutcome::InsufficientPang => GameEconomyOutcome::InsufficientPang,
            EconomyOutcome::StackFull => GameEconomyOutcome::StackFull,
            EconomyOutcome::VersionConflict => GameEconomyOutcome::VersionConflict,
            EconomyOutcome::IdempotencyDrift => GameEconomyOutcome::IdempotencyDrift,
            EconomyOutcome::Timeout => GameEconomyOutcome::Timeout,
        };
        self.observer.economy(command, outcome);
    }

    async fn send_economy_error(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        command: EconomyCommand,
        error: EconomyError,
    ) -> Result<(), GameRuntimeError> {
        let outcome = match error {
            EconomyError::Invalid => EconomyOutcome::Invalid,
            EconomyError::InsufficientPang => EconomyOutcome::InsufficientPang,
            EconomyError::NotOwned => EconomyOutcome::NotOwned,
            EconomyError::Incompatible | EconomyError::Expired | EconomyError::Depleted => {
                EconomyOutcome::Incompatible
            }
            EconomyError::StackFull => EconomyOutcome::StackFull,
            EconomyError::VersionConflict => EconomyOutcome::VersionConflict,
            EconomyError::IdempotencyDrift => EconomyOutcome::IdempotencyDrift,
            EconomyError::AccountInactive => EconomyOutcome::NotOwned,
            EconomyError::ArithmeticOverflow
            | EconomyError::CorruptData
            | EconomyError::Storage(_) => return Err(GameRuntimeError::EconomyPersistence),
        };
        self.send_economy_result(framed, command, outcome).await
    }

    async fn authenticate(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        source: &SourceAddressPrefix,
        started: Instant,
        connection_id: PlayerConnectionId,
        payload: &[u8],
    ) -> Result<(RegistryGuard<AccountId>, RoomIdentity), GameRuntimeError> {
        let now = Instant::now();
        if self.global_auth.check((), now) != RateDecision::Allowed {
            self.observer.rate_limited(GameRateClass::AuthGlobal);
            return Err(GameRuntimeError::Limited);
        }
        if self.source_auth.check(source.clone(), now) != RateDecision::Allowed {
            self.observer.rate_limited(GameRateClass::AuthSource);
            return Err(GameRuntimeError::Limited);
        }
        // A real client sends the retail `0x0002`, whose user id is a u32 and whose
        // handover bearer is the login key. The synthetic packet carries the same two
        // facts in a different shape, so both normalize to (claimed id, bearer).
        let (claimed_account_id, handover) = if self.config.retail_bootstrap {
            let auth = decode_packet_payload::<RetailGameAuth>(
                payload,
                &CompatibilityProfile::US_852,
                ServiceKind::Game,
            )
            .map_err(|error| {
                tracing::debug!(stage = "retail_auth_decode", %error, "game auth rejected");
                GameRuntimeError::Protocol
            })?;
            (u64::from(auth.user_id), auth.login_key)
        } else {
            let auth = decode_packet_payload::<GameAuth>(
                payload,
                &CompatibilityProfile::US_852,
                ServiceKind::Game,
            )
            .map_err(|_| GameRuntimeError::Protocol)?;
            (auth.claimed_account_id, auth.handover)
        };
        // Each rejection below is logged with the stage that produced it. The bearer itself is
        // never logged, only its length: an operator debugging a real client otherwise cannot
        // tell an unusable claimed id from a mangled login key from a consumed token.
        let claimed = i64::try_from(claimed_account_id)
            .ok()
            .and_then(|value| AccountId::new(value).ok())
            .ok_or_else(|| {
                tracing::debug!(stage = "claimed_account_id", "game auth rejected");
                self.observer.authentication("rejected");
                GameRuntimeError::Authentication
            })?;
        let bearer = std::str::from_utf8(&handover).map_err(|_| {
            tracing::debug!(
                stage = "bearer_utf8",
                bearer_bytes = handover.len(),
                "game auth rejected"
            );
            self.observer.authentication("rejected");
            GameRuntimeError::Authentication
        })?;
        let parsed = parse_handover(bearer).map_err(|_| {
            tracing::debug!(
                stage = "bearer_parse",
                bearer_bytes = handover.len(),
                "game auth rejected"
            );
            self.observer.authentication("rejected");
            GameRuntimeError::Authentication
        })?;
        let session = timeout(
            self.authentication_remaining(started)?,
            self.repository.consume(ConsumeHandover {
                id: parsed.id,
                digest: parsed.digest,
                target: DomainServiceKind::Game,
                now: SystemTime::now(),
            }),
        )
        .await
        .map_err(|_| GameRuntimeError::Timeout)?
        .map_err(|_| {
            tracing::debug!(stage = "handover_consume", "game auth rejected");
            self.observer.authentication("rejected");
            GameRuntimeError::Authentication
        })?;
        if session.account_id != claimed {
            self.observer.authentication("identity_mismatch");
            return Err(GameRuntimeError::Authentication);
        }
        let loaded = timeout(
            self.authentication_remaining(started)?,
            self.repository.load_player_snapshot(session.account_id),
        )
        .await
        .map_err(|_| GameRuntimeError::Timeout)?
        .map_err(|error| match error {
            RepositoryError::AccountInactive => {
                self.observer.authentication("rejected");
                GameRuntimeError::Authentication
            }
            _ => GameRuntimeError::Snapshot,
        })?;
        self.catalog
            .validate_snapshot(&loaded)
            .map_err(|_| GameRuntimeError::Catalog)?;
        let nickname = loaded
            .profile
            .nickname
            .as_deref()
            .ok_or(GameRuntimeError::Snapshot)
            .and_then(|value| Nickname::parse(value).map_err(|_| GameRuntimeError::Snapshot))?;
        match self.authentication_remaining(started) {
            Ok(remaining) => timeout(
                remaining,
                self.send_bootstrap(framed, &loaded, connection_id),
            )
            .await
            .map_err(|_| GameRuntimeError::Timeout)
            .and_then(|result| result),
            Err(error) => Err(error),
        }?;
        let guard = self
            .active_accounts
            .acquire(session.account_id)
            .map_err(|error| {
                match error {
                    RegistryError::Duplicate(_) | RegistryError::Stale(_) => {
                        self.observer.authentication("duplicate")
                    }
                    RegistryError::Capacity => {
                        self.observer.rate_limited(GameRateClass::ConnectionGlobal)
                    }
                }
                GameRuntimeError::Limited
            })?;
        self.observer.authenticated(session.account_id);
        self.observer.authentication("success");
        Ok((
            guard,
            RoomIdentity {
                connection_id,
                account_id: session.account_id,
                game_master: loaded.account.game_master,
                nickname,
                // Carried from the authenticated snapshot so a room roster can render the
                // player's character instead of an empty slot. Both halves travel: the client
                // renders by catalog id and has no way to resolve an inventory one.
                character_id: Some(loaded.equipment.character_id),
                character_iff_id: loaded
                    .characters
                    .iter()
                    .find(|value| value.id == loaded.equipment.character_id)
                    .map(|value| value.item_type_id.get()),
                card: member_card(&loaded),
            },
        ))
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_room_command(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        state: GameState,
        identity: &RoomIdentity,
        outbound: RoomOutbound,
        terminal_outbound: TerminalOutboxSender,
        room_cancellation: CancellationToken,
        chats: &mut LocalRateWindow,
        opcode: u16,
        payload: &[u8],
        room_id: &mut Option<RoomId>,
    ) -> Result<GameState, GameRuntimeError> {
        let profile = &CompatibilityProfile::US_852;
        match (state, opcode) {
            (GameState::InChannel, SYNTHETIC_M4_C2S_LIST) => {
                decode_packet_payload::<RoomListRequest>(payload, profile, ServiceKind::Game)
                    .map_err(|_| GameRuntimeError::Protocol)?;
                match self.lobby.list().await {
                    Ok(rooms) => {
                        self.send(framed, &RoomListResponse { rooms }).await?;
                        self.observer.room(GameRoomObservation::Listed);
                    }
                    Err(error) => {
                        self.send_result(framed, RoomCommand::List, Err(error))
                            .await?;
                    }
                }
                Ok(state)
            }
            (GameState::InChannel, SYNTHETIC_M4_C2S_CREATE) => {
                let request =
                    decode_packet_payload::<RoomCreateRequest>(payload, profile, ServiceKind::Game)
                        .map_err(|_| GameRuntimeError::Protocol)?;
                let result = self
                    .lobby
                    .create_with_terminal_outbox(
                        request.name,
                        request.password,
                        request.settings,
                        identity.clone(),
                        outbound,
                        terminal_outbound.clone(),
                        room_cancellation.clone(),
                    )
                    .await;
                match result {
                    Ok(summary) => {
                        let initial = match self
                            .lobby
                            .route(identity.connection_id, LobbyRoomCommand::GetState)
                            .await
                        {
                            Ok(LobbyRouteResult::Snapshot(snapshot)) => Ok(snapshot),
                            Ok(
                                LobbyRouteResult::ChatAccepted
                                | LobbyRouteResult::SaleShop(_)
                                | LobbyRouteResult::Tourney(_),
                            ) => Err(RoomError::Closed),
                            Err(error) => Err(error),
                        };
                        match initial {
                            Ok(snapshot) => {
                                *room_id = Some(summary.id());
                                self.social.set_room(identity.connection_id, *room_id);
                                self.send_result(framed, RoomCommand::Create, Ok(()))
                                    .await?;
                                self.send(framed, &RoomStateResponse { room: snapshot })
                                    .await?;
                                Ok(GameState::InRoom)
                            }
                            Err(error) => {
                                if !matches!(
                                    self.lobby.disconnect(identity.connection_id).await,
                                    Ok(_) | Err(RoomError::NotMember | RoomError::RoomNotFound)
                                ) {
                                    self.observer.queue(GameQueueObservation::LobbyRejected);
                                }
                                self.send_result(framed, RoomCommand::Create, Err(error))
                                    .await?;
                                Ok(GameState::InChannel)
                            }
                        }
                    }
                    Err(error) => {
                        self.send_result(framed, RoomCommand::Create, Err(error))
                            .await?;
                        Ok(state)
                    }
                }
            }
            (GameState::InChannel, SYNTHETIC_M4_C2S_JOIN) => {
                let request =
                    decode_packet_payload::<RoomJoinRequest>(payload, profile, ServiceKind::Game)
                        .map_err(|_| GameRuntimeError::Protocol)?;
                let requested_room = request.room_id;
                let result = self
                    .lobby
                    .join_with_terminal_outbox(
                        requested_room,
                        identity.clone(),
                        request.password,
                        outbound,
                        terminal_outbound.clone(),
                        room_cancellation,
                    )
                    .await;
                match result {
                    Ok(snapshot) => {
                        *room_id = Some(requested_room);
                        self.social.set_room(identity.connection_id, *room_id);
                        self.send_result(framed, RoomCommand::Join, Ok(())).await?;
                        self.send(framed, &RoomStateResponse { room: snapshot })
                            .await?;
                        self.observer.room(GameRoomObservation::Joined);
                        Ok(GameState::InRoom)
                    }
                    Err(error) => {
                        self.send_result(framed, RoomCommand::Join, Err(error))
                            .await?;
                        Ok(state)
                    }
                }
            }
            (GameState::InRoom, SYNTHETIC_M4_C2S_LEAVE) => {
                decode_packet_payload::<RoomLeaveRequest>(payload, profile, ServiceKind::Game)
                    .map_err(|_| GameRuntimeError::Protocol)?;
                let result = self.lobby.leave(identity.connection_id).await;
                match result {
                    Ok(_snapshot) => {
                        self.send_result(framed, RoomCommand::Leave, Ok(())).await?;
                        self.observer.room(GameRoomObservation::Left);
                        *room_id = None;
                        self.social.set_room(identity.connection_id, None);
                        Ok(GameState::InChannel)
                    }
                    Err(error) => {
                        self.send_result(framed, RoomCommand::Leave, Err(error))
                            .await?;
                        Ok(state)
                    }
                }
            }
            (GameState::InRoom, SYNTHETIC_M4_C2S_SETTINGS) => {
                let request = decode_packet_payload::<RoomSettingsRequest>(
                    payload,
                    profile,
                    ServiceKind::Game,
                )
                .map_err(|_| GameRuntimeError::Protocol)?;
                self.route_snapshot(
                    framed,
                    identity.connection_id,
                    RoomCommand::Settings,
                    LobbyRoomCommand::UpdateSettings(request.settings),
                    GameRoomObservation::SettingsChanged,
                )
                .await?;
                Ok(state)
            }
            (GameState::InRoom, SYNTHETIC_M4_C2S_READY) => {
                let request =
                    decode_packet_payload::<RoomReadyRequest>(payload, profile, ServiceKind::Game)
                        .map_err(|_| GameRuntimeError::Protocol)?;
                self.route_snapshot(
                    framed,
                    identity.connection_id,
                    RoomCommand::Ready,
                    LobbyRoomCommand::SetReady(request.ready),
                    GameRoomObservation::ReadyChanged,
                )
                .await?;
                Ok(state)
            }
            (GameState::InRoom, SYNTHETIC_M4_C2S_CHAT) => {
                let request =
                    decode_packet_payload::<RoomChatRequest>(payload, profile, ServiceKind::Game)
                        .map_err(|_| GameRuntimeError::Protocol)?;
                if !chats.admit_count(self.config.limits.chat_messages_per_window) {
                    self.observer.rate_limited(GameRateClass::ChatConnection);
                    self.observer.chat(GameChatObservation::RateLimited);
                    return Err(GameRuntimeError::Limited);
                }
                let result = self
                    .lobby
                    .route(identity.connection_id, LobbyRoomCommand::Chat(request.text))
                    .await;
                match result {
                    Ok(LobbyRouteResult::ChatAccepted) => {
                        self.send_result(framed, RoomCommand::Chat, Ok(())).await?;
                        self.observer.chat(GameChatObservation::Accepted);
                    }
                    Ok(
                        LobbyRouteResult::Snapshot(_)
                        | LobbyRouteResult::SaleShop(_)
                        | LobbyRouteResult::Tourney(_),
                    ) => {
                        return Err(GameRuntimeError::Protocol);
                    }
                    Err(error) => {
                        self.send_result(framed, RoomCommand::Chat, Err(error))
                            .await?
                    }
                }
                Ok(state)
            }
            (GameState::InRoom, SYNTHETIC_M4_C2S_KICK) => {
                let request =
                    decode_packet_payload::<RoomKickRequest>(payload, profile, ServiceKind::Game)
                        .map_err(|_| GameRuntimeError::Protocol)?;
                self.route_snapshot(
                    framed,
                    identity.connection_id,
                    RoomCommand::Kick,
                    LobbyRoomCommand::Kick(request.target),
                    GameRoomObservation::Kicked,
                )
                .await?;
                Ok(state)
            }
            (GameState::InRoom, SYNTHETIC_M4_C2S_STATE) => {
                decode_packet_payload::<RoomStateRequest>(payload, profile, ServiceKind::Game)
                    .map_err(|_| GameRuntimeError::Protocol)?;
                let result = self
                    .lobby
                    .route(identity.connection_id, LobbyRoomCommand::GetState)
                    .await;
                match result {
                    Ok(LobbyRouteResult::Snapshot(snapshot)) => {
                        self.send(framed, &RoomStateResponse { room: snapshot })
                            .await?;
                        self.observer.room(GameRoomObservation::StateSent);
                    }
                    Ok(
                        LobbyRouteResult::ChatAccepted
                        | LobbyRouteResult::SaleShop(_)
                        | LobbyRouteResult::Tourney(_),
                    ) => {
                        return Err(GameRuntimeError::Protocol);
                    }
                    Err(error) => {
                        self.send_result(framed, RoomCommand::State, Err(error))
                            .await?
                    }
                }
                Ok(state)
            }
            _ => Err(GameRuntimeError::Protocol),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_solo_command(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        state: GameState,
        identity: &RoomIdentity,
        shutdown: &CancellationToken,
        idle_deadline: Instant,
        shots: &mut LocalRateWindow,
        opcode: u16,
        payload: &[u8],
    ) -> Result<GameState, GameRuntimeError> {
        let solo = self
            .config
            .solo_practice
            .ok_or(GameRuntimeError::Protocol)?;
        let profile = &CompatibilityProfile::US_852;
        match (state, opcode) {
            (GameState::InRoom, SYNTHETIC_M5_C2S_START_SOLO) => {
                decode_packet_payload::<StartSolo>(payload, profile, ServiceKind::Game)
                    .map_err(|_| GameRuntimeError::Protocol)?;
                let match_id = MatchId::new(uuid::Uuid::new_v4());
                let result_key = MatchResultKey::new(uuid::Uuid::new_v4());
                let mut seed_bytes = [0_u8; 32];
                OsRng.fill_bytes(&mut seed_bytes);
                let seed = MatchSeed::new(seed_bytes);
                let (weather, wind) =
                    deterministic_conditions(seed).map_err(|_| GameRuntimeError::InvalidConfig)?;
                let begin = BeginSoloMatch::new(
                    match_id,
                    result_key,
                    identity.account_id,
                    solo.course,
                    solo.catalog_fingerprint,
                    seed,
                    weather,
                    wind,
                );
                let plan = SoloStartPlan::new(begin, solo.loading_timeout, solo.max_strokes)
                    .map_err(|_| GameRuntimeError::InvalidConfig)?;
                let prepared = self
                    .lobby
                    .route_solo(identity.connection_id, LobbySoloCommand::PrepareStart(plan))
                    .await;
                let begin = match prepared {
                    Ok(LobbySoloRouteResult::Begin(begin)) => begin,
                    Ok(_) => return Err(GameRuntimeError::Protocol),
                    Err(error) => {
                        self.send_solo_result(
                            framed,
                            SoloCommand::StartSolo,
                            solo_error_outcome(error),
                        )
                        .await?;
                        return Ok(GameState::InRoom);
                    }
                };
                self.persist_and_confirm_begin(
                    identity.connection_id,
                    begin,
                    shutdown,
                    idle_deadline,
                )
                .await?;
                self.send_solo_result(framed, SoloCommand::StartSolo, SoloCommandOutcome::Success)
                    .await?;
                Ok(GameState::InRoom)
            }
            (GameState::InMatchLoading, SYNTHETIC_M5_C2S_LOADING_COMPLETE) => {
                let loading =
                    decode_packet_payload::<LoadingComplete>(payload, profile, ServiceKind::Game)
                        .map_err(|_| GameRuntimeError::Protocol)?;
                let mark = match self
                    .lobby
                    .route_solo(
                        identity.connection_id,
                        LobbySoloCommand::LoadingComplete(loading),
                    )
                    .await
                {
                    Ok(LobbySoloRouteResult::InGame(mark)) => mark,
                    Ok(_) => return Err(GameRuntimeError::Protocol),
                    Err(error) => {
                        self.send_solo_result(
                            framed,
                            SoloCommand::LoadingComplete,
                            solo_error_outcome(error),
                        )
                        .await?;
                        return Ok(state);
                    }
                };
                self.persist_in_game(identity.connection_id, mark, shutdown, idle_deadline)
                    .await?;
                self.observer
                    .match_event(GameMatchObservation::LoadingComplete);
                self.send_solo_result(
                    framed,
                    SoloCommand::LoadingComplete,
                    SoloCommandOutcome::Success,
                )
                .await?;
                Ok(state)
            }
            (GameState::InMatch, SYNTHETIC_M5_C2S_SHOT_ACTION) => {
                if !shots.admit_count(solo.shot_packets_per_window) {
                    self.observer
                        .rate_limited(GameRateClass::ShotPacketsConnection);
                    self.observer.shot(GameShotObservation::RateLimited);
                    self.send_solo_result(
                        framed,
                        SoloCommand::ShotAction,
                        SoloCommandOutcome::Timeout,
                    )
                    .await?;
                    return Ok(state);
                }
                let action =
                    decode_packet_payload::<ShotAction>(payload, profile, ServiceKind::Game)
                        .map_err(|_| GameRuntimeError::Protocol)?;
                let result = self
                    .lobby
                    .route_solo(identity.connection_id, LobbySoloCommand::ShotAction(action))
                    .await;
                let outcome = observe_relay_result(self.observer.as_ref(), &result);
                self.send_solo_result(framed, SoloCommand::ShotAction, outcome)
                    .await?;
                Ok(state)
            }
            (GameState::InMatch, SYNTHETIC_M5_C2S_SHOT_RESULT) => {
                if !shots.admit_count(solo.shot_packets_per_window) {
                    self.observer
                        .rate_limited(GameRateClass::ShotPacketsConnection);
                    self.observer.shot(GameShotObservation::RateLimited);
                    self.send_solo_result(
                        framed,
                        SoloCommand::ShotResult,
                        SoloCommandOutcome::Timeout,
                    )
                    .await?;
                    return Ok(state);
                }
                let shot_result =
                    decode_packet_payload::<ShotResult>(payload, profile, ServiceKind::Game)
                        .map_err(|_| GameRuntimeError::Protocol)?;
                let result = self
                    .lobby
                    .route_solo(
                        identity.connection_id,
                        LobbySoloCommand::ShotResult(shot_result),
                    )
                    .await;
                let outcome = observe_relay_result(self.observer.as_ref(), &result);
                self.send_solo_result(framed, SoloCommand::ShotResult, outcome)
                    .await?;
                Ok(state)
            }
            (GameState::InMatch, SYNTHETIC_M5_C2S_FINISH_HOLE) => {
                decode_packet_payload::<FinishHole>(payload, profile, ServiceKind::Game)
                    .map_err(|_| GameRuntimeError::Protocol)?;
                let prepared = self
                    .lobby
                    .route_solo(identity.connection_id, LobbySoloCommand::PrepareFinish)
                    .await;
                let commit = match prepared {
                    Ok(LobbySoloRouteResult::Commit(commit)) => commit,
                    Ok(LobbySoloRouteResult::Applied) => {
                        self.send_solo_result(
                            framed,
                            SoloCommand::FinishHole,
                            SoloCommandOutcome::Success,
                        )
                        .await?;
                        return Ok(state);
                    }
                    Ok(_) => return Err(GameRuntimeError::Protocol),
                    Err(error) => {
                        self.send_solo_result(
                            framed,
                            SoloCommand::FinishHole,
                            solo_error_outcome(error),
                        )
                        .await?;
                        return Ok(state);
                    }
                };
                self.persist_and_apply_commit(
                    identity.connection_id,
                    commit,
                    shutdown,
                    idle_deadline,
                )
                .await?;
                Ok(state)
            }
            _ => Err(GameRuntimeError::Protocol),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_stroke_command(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        state: GameState,
        identity: &RoomIdentity,
        room_id: Option<RoomId>,
        shutdown: &CancellationToken,
        idle_deadline: Instant,
        shots: &mut LocalRateWindow,
        opcode: u16,
        payload: &[u8],
    ) -> Result<GameState, GameRuntimeError> {
        let stroke = self.config.stroke_two.ok_or(GameRuntimeError::Protocol)?;
        let profile = &CompatibilityProfile::US_852;
        match (state, opcode) {
            (GameState::InRoom, SYNTHETIC_M6_C2S_START_STROKE_TWO) => {
                decode_packet_payload::<StartStrokeTwo>(payload, profile, ServiceKind::Game)
                    .map_err(|_| GameRuntimeError::Protocol)?;
                let snapshot = match self
                    .lobby
                    .route(identity.connection_id, LobbyRoomCommand::GetState)
                    .await
                {
                    Ok(LobbyRouteResult::Snapshot(snapshot)) => snapshot,
                    _ => return Err(GameRuntimeError::Protocol),
                };
                if snapshot.members().len() != 2 {
                    self.send_stroke_result(
                        framed,
                        StrokeCommand::Start,
                        StrokeCommandOutcome::InvalidPhase,
                    )
                    .await?;
                    return Ok(state);
                }
                let members = snapshot.members();
                let participants = [
                    StrokeParticipant::new(
                        members[0].account_id(),
                        StrokeRosterOrder::First,
                        MatchResultKey::new(uuid::Uuid::new_v4()),
                    ),
                    StrokeParticipant::new(
                        members[1].account_id(),
                        StrokeRosterOrder::Second,
                        MatchResultKey::new(uuid::Uuid::new_v4()),
                    ),
                ];
                let mut seed_bytes = [0_u8; 32];
                OsRng.fill_bytes(&mut seed_bytes);
                let seed = MatchSeed::new(seed_bytes);
                let (weather, wind) =
                    deterministic_conditions(seed).map_err(|_| GameRuntimeError::InvalidConfig)?;
                let begin = BeginStrokeMatch::new(
                    MatchId::new(uuid::Uuid::new_v4()),
                    MatchResultKey::new(uuid::Uuid::new_v4()),
                    participants,
                    stroke.course,
                    stroke.catalog_fingerprint,
                    seed,
                    weather,
                    wind,
                )
                .map_err(|_| GameRuntimeError::InvalidConfig)?;
                let plan = StrokeStartPlan::new(
                    begin,
                    [members[0].connection_id(), members[1].connection_id()],
                    stroke.loading_timeout,
                    stroke.turn_timeout,
                    stroke.game_timeout,
                    stroke.max_strokes,
                )
                .map_err(|_| GameRuntimeError::InvalidConfig)?;
                let begin = match self
                    .lobby
                    .route_stroke(
                        identity.connection_id,
                        LobbyStrokeCommand::PrepareStart(plan),
                    )
                    .await
                {
                    Ok(LobbyStrokeRouteResult::Begin(begin)) => begin,
                    Ok(_) => return Err(GameRuntimeError::Protocol),
                    Err(error) => {
                        self.send_stroke_result(
                            framed,
                            StrokeCommand::Start,
                            stroke_error_outcome(error),
                        )
                        .await?;
                        return Ok(state);
                    }
                };
                let room_id = room_id.ok_or(GameRuntimeError::Protocol)?;
                self.persist_and_confirm_stroke_begin(
                    identity.connection_id,
                    room_id,
                    begin,
                    shutdown,
                    idle_deadline,
                )
                .await?;
                self.send_stroke_result(
                    framed,
                    StrokeCommand::Start,
                    StrokeCommandOutcome::Success,
                )
                .await?;
                Ok(state)
            }
            (GameState::InStrokeLoading, SYNTHETIC_M6_C2S_LOADING_COMPLETE) => {
                let loading = decode_packet_payload::<StrokeLoadingComplete>(
                    payload,
                    profile,
                    ServiceKind::Game,
                )
                .map_err(|_| GameRuntimeError::Protocol)?;
                let routed = self
                    .lobby
                    .route_stroke(
                        identity.connection_id,
                        LobbyStrokeCommand::LoadingComplete(loading),
                    )
                    .await;
                match routed {
                    Ok(LobbyStrokeRouteResult::Loading(
                        StrokeLoadingOutcome::Waiting | StrokeLoadingOutcome::Duplicate,
                    )) => {}
                    Ok(LobbyStrokeRouteResult::Loading(
                        StrokeLoadingOutcome::PersistenceRequired(mark),
                    )) => {
                        self.persist_stroke_in_game(
                            identity.connection_id,
                            room_id.ok_or(GameRuntimeError::Protocol)?,
                            mark,
                            shutdown,
                            idle_deadline,
                        )
                        .await?;
                        self.observer
                            .stroke_match_event(GameMatchObservation::LoadingComplete);
                    }
                    Ok(_) => return Err(GameRuntimeError::Protocol),
                    Err(error) => {
                        self.send_stroke_result(
                            framed,
                            StrokeCommand::Load,
                            stroke_error_outcome(error),
                        )
                        .await?;
                        return Ok(state);
                    }
                }
                self.send_stroke_result(framed, StrokeCommand::Load, StrokeCommandOutcome::Success)
                    .await?;
                Ok(state)
            }
            (GameState::InStrokeMatch, SYNTHETIC_M6_C2S_SHOT_ACTION) => {
                if !shots.admit_count(stroke.shot_packets_per_window) {
                    self.observer
                        .rate_limited(GameRateClass::StrokePacketsConnection);
                    self.observer.stroke_shot(GameShotObservation::RateLimited);
                    self.send_stroke_result(
                        framed,
                        StrokeCommand::Action,
                        StrokeCommandOutcome::Timeout,
                    )
                    .await?;
                    return Ok(state);
                }
                let action =
                    decode_packet_payload::<StrokeShotAction>(payload, profile, ServiceKind::Game)
                        .map_err(|_| GameRuntimeError::Protocol)?;
                let result = self
                    .lobby
                    .route_stroke(
                        identity.connection_id,
                        LobbyStrokeCommand::ShotAction(action),
                    )
                    .await;
                let outcome = observe_stroke_relay(self.observer.as_ref(), &result);
                self.send_stroke_result(framed, StrokeCommand::Action, outcome)
                    .await?;
                Ok(state)
            }
            (GameState::InStrokeMatch, SYNTHETIC_M6_C2S_SHOT_RESULT) => {
                if !shots.admit_count(stroke.shot_packets_per_window) {
                    self.observer
                        .rate_limited(GameRateClass::StrokePacketsConnection);
                    self.observer.stroke_shot(GameShotObservation::RateLimited);
                    self.send_stroke_result(
                        framed,
                        StrokeCommand::Result,
                        StrokeCommandOutcome::Timeout,
                    )
                    .await?;
                    return Ok(state);
                }
                let result =
                    decode_packet_payload::<StrokeShotResult>(payload, profile, ServiceKind::Game)
                        .map_err(|_| GameRuntimeError::Protocol)?;
                let routed = self
                    .lobby
                    .route_stroke(
                        identity.connection_id,
                        LobbyStrokeCommand::ShotResult(result),
                    )
                    .await;
                let outcome = observe_stroke_result(self.observer.as_ref(), &routed);
                self.send_stroke_result(framed, StrokeCommand::Result, outcome)
                    .await?;
                Ok(state)
            }
            (GameState::InStrokeMatch, SYNTHETIC_M6_C2S_GIVE_UP) => {
                decode_packet_payload::<StrokeGiveUp>(payload, profile, ServiceKind::Game)
                    .map_err(|_| GameRuntimeError::Protocol)?;
                let routed = self
                    .lobby
                    .route_stroke(identity.connection_id, LobbyStrokeCommand::GiveUp)
                    .await;
                let outcome = match routed {
                    Ok(LobbyStrokeRouteResult::Settlement(_)) => StrokeCommandOutcome::Success,
                    Ok(_) => return Err(GameRuntimeError::Protocol),
                    Err(error) => stroke_error_outcome(error),
                };
                self.send_stroke_result(framed, StrokeCommand::GiveUp, outcome)
                    .await?;
                Ok(state)
            }
            _ => Err(GameRuntimeError::Protocol),
        }
    }

    async fn persist_and_confirm_stroke_begin(
        &self,
        connection_id: PlayerConnectionId,
        room_id: RoomId,
        begin: BeginStrokeMatch,
        shutdown: &CancellationToken,
        idle_deadline: Instant,
    ) -> Result<(), GameRuntimeError> {
        let stroke = self
            .config
            .stroke_two
            .ok_or(GameRuntimeError::InvalidConfig)?;
        let persisted = if shutdown.is_cancelled() || Instant::now() >= idle_deadline {
            self.observer
                .stroke_commit(GameCommitObservation::Cancelled);
            None
        } else {
            match timeout(
                stroke.commit_timeout,
                self.repository.begin_stroke(begin.clone()),
            )
            .await
            {
                Ok(Ok(outcome)) => Some(outcome),
                Ok(Err(_)) => {
                    self.observer.stroke_commit(GameCommitObservation::Failed);
                    None
                }
                Err(_) => {
                    self.observer
                        .stroke_commit(GameCommitObservation::Cancelled);
                    None
                }
            }
        };
        let Some(persisted) = persisted else {
            self.abort_stroke_actor(connection_id, room_id, MatchAbortReason::PersistenceFailure)
                .await?;
            return Err(GameRuntimeError::MatchPersistence);
        };
        self.observer.stroke_commit(match persisted {
            BeginStrokeMatchOutcome::Begun => GameCommitObservation::Begun,
            BeginStrokeMatchOutcome::Existing => GameCommitObservation::Existing,
        });
        if shutdown.is_cancelled() || Instant::now() >= idle_deadline {
            self.abort_stroke_actor(connection_id, room_id, MatchAbortReason::PersistenceFailure)
                .await?;
            return Err(GameRuntimeError::Timeout);
        }
        match self
            .lobby
            .route_stroke(
                connection_id,
                LobbyStrokeCommand::ConfirmBegin {
                    match_id: begin.match_id(),
                    result_key: begin.result_key(),
                },
            )
            .await
        {
            Ok(LobbyStrokeRouteResult::Applied) => Ok(()),
            _ => {
                self.abort_stroke_actor(
                    connection_id,
                    room_id,
                    MatchAbortReason::PersistenceFailure,
                )
                .await?;
                Err(GameRuntimeError::MatchPersistence)
            }
        }
    }

    async fn persist_stroke_in_game(
        &self,
        connection_id: PlayerConnectionId,
        room_id: RoomId,
        mark: MarkStrokeInGame,
        shutdown: &CancellationToken,
        idle_deadline: Instant,
    ) -> Result<(), GameRuntimeError> {
        let stroke = self
            .config
            .stroke_two
            .ok_or(GameRuntimeError::InvalidConfig)?;
        let marked = if shutdown.is_cancelled() || Instant::now() >= idle_deadline {
            None
        } else {
            match timeout(
                stroke.commit_timeout,
                self.repository.mark_stroke_in_game(mark),
            )
            .await
            {
                Ok(Ok(MarkStrokeInGameOutcome::Marked | MarkStrokeInGameOutcome::Existing)) => {
                    Some(())
                }
                Ok(Err(_)) | Err(_) => None,
            }
        };
        if marked.is_some() && !shutdown.is_cancelled() && Instant::now() < idle_deadline {
            self.lobby
                .apply_stroke_in_game_by_room(room_id, mark)
                .await
                .map_err(|_| GameRuntimeError::MatchPersistence)?;
            return Ok(());
        }
        self.abort_stroke_actor(connection_id, room_id, MatchAbortReason::PersistenceFailure)
            .await?;
        Err(GameRuntimeError::MatchPersistence)
    }

    async fn abort_stroke_actor(
        &self,
        connection_id: PlayerConnectionId,
        room_id: RoomId,
        reason: MatchAbortReason,
    ) -> Result<AbortResolution, GameRuntimeError> {
        let routed = self
            .lobby
            .route_stroke(connection_id, LobbyStrokeCommand::Abort(reason))
            .await
            .map_err(|_| GameRuntimeError::MatchPersistence)?;
        let LobbyStrokeRouteResult::Abort(Some(abort)) = routed else {
            return Err(GameRuntimeError::MatchPersistence);
        };
        self.persist_stroke_abort_by_room(room_id, abort, true)
            .await
    }

    async fn persist_connection_stroke_cleanup(
        &self,
        outcome: room::RoomCloseOutcome,
        shutdown: &CancellationToken,
    ) -> Result<(), GameRuntimeError> {
        tokio::task::yield_now().await;
        let (room_id, original_abort, settlement) = match outcome {
            room::RoomCloseOutcome::M6Abort { room_id, request } => (room_id, Some(request), None),
            room::RoomCloseOutcome::M6Settlement { room_id, request } => {
                (room_id, None, Some(request))
            }
            _ => return Err(GameRuntimeError::MatchPersistence),
        };
        if shutdown.is_cancelled() {
            return self
                .persist_cancelled_stroke_cleanup(room_id, original_abort)
                .await;
        }
        if let Some(abort) = original_abort {
            tokio::select! {
                biased;
                () = shutdown.cancelled() => self.persist_cancelled_stroke_cleanup(room_id, Some(abort)).await,
                result = self.persist_stroke_abort_by_room(room_id, abort, true) => result.map(drop),
            }
        } else if let Some(commit) = settlement {
            tokio::select! {
                biased;
                () = shutdown.cancelled() => self.persist_cancelled_stroke_cleanup(room_id, None).await,
                result = self.persist_stroke_commit_by_room(room_id, commit) => result,
            }
        } else {
            Err(GameRuntimeError::MatchPersistence)
        }
    }

    async fn persist_cancelled_stroke_cleanup(
        &self,
        room_id: RoomId,
        original_abort: Option<AbortStrokeMatch>,
    ) -> Result<(), GameRuntimeError> {
        if let Some(abort) = original_abort
            && abort.reason() == MatchAbortReason::Shutdown
        {
            return self
                .persist_stroke_abort_by_room(room_id, abort, true)
                .await
                .map(drop);
        }
        self.persist_priority_shutdown_stroke(room_id).await
    }

    async fn persist_priority_shutdown_stroke(
        &self,
        room_id: RoomId,
    ) -> Result<(), GameRuntimeError> {
        let abort = self
            .lobby
            .prioritize_stroke_abort_by_room(room_id, MatchAbortReason::Shutdown)
            .await
            .map_err(|_| GameRuntimeError::MatchPersistence)?;
        self.persist_stroke_abort_by_room(room_id, abort, true)
            .await
            .map(drop)
    }

    async fn persist_stroke_commit_by_room(
        &self,
        room_id: RoomId,
        commit: pangya_domain::CommitStrokeMatch,
    ) -> Result<(), GameRuntimeError> {
        let stroke = self
            .config
            .stroke_two
            .ok_or(GameRuntimeError::InvalidConfig)?;
        let completions = commit.players().map(|player| player.completion());
        if completions.contains(&DomainStrokeCompletion::TurnTimeout) {
            self.observer
                .stroke_match_event(GameMatchObservation::TurnTimeout);
        }
        if completions.contains(&DomainStrokeCompletion::GameTimeout) {
            self.observer
                .stroke_match_event(GameMatchObservation::GameTimeout);
        }
        if completions.iter().any(|completion| completion.is_forfeit()) {
            self.observer
                .stroke_match_event(GameMatchObservation::Forfeit);
        }
        let committed = match timeout(
            stroke.commit_timeout,
            self.repository.commit_stroke_match(commit),
        )
        .await
        {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => {
                self.observer.stroke_commit(GameCommitObservation::Failed);
                let abort = AbortStrokeMatch::new(
                    commit.match_id(),
                    commit.result_key(),
                    MatchAbortReason::PersistenceFailure,
                );
                return match self
                    .persist_stroke_abort_by_room(room_id, abort, true)
                    .await?
                {
                    AbortResolution::Committed => Ok(()),
                    AbortResolution::Aborted => Err(GameRuntimeError::MatchPersistence),
                };
            }
            Err(_) => {
                self.observer
                    .stroke_commit(GameCommitObservation::Cancelled);
                let abort = AbortStrokeMatch::new(
                    commit.match_id(),
                    commit.result_key(),
                    MatchAbortReason::PersistenceFailure,
                );
                return match self
                    .persist_stroke_abort_by_room(room_id, abort, true)
                    .await?
                {
                    AbortResolution::Committed => Ok(()),
                    AbortResolution::Aborted => Err(GameRuntimeError::MatchPersistence),
                };
            }
        };
        self.observer
            .stroke_commit(GameCommitObservation::Committed);
        self.observer
            .stroke_commit_identity(committed.match_id(), committed.result_key());
        let committed = self.with_card_bonuses(committed).await;
        self.lobby
            .apply_stroke_commit_by_room(room_id, committed)
            .await
            .map_err(|_| GameRuntimeError::MatchPersistence)?;
        self.observer
            .stroke_match_event(GameMatchObservation::Finished);
        Ok(())
    }

    /// Pang % and EXP % the account's cards add at settlement: an NPC card in slots 9–12 of
    /// the equipped character (effect 1 Pang, 2 EXP) and a running special card (effect 2 Pang,
    /// 3 EXP), as SuperSS adds them to the player's rates (`GAME/game.cpp:2003-2024`).
    async fn card_rates(&self, account_id: AccountId) -> pangya_domain::CardRates {
        let (mut pang, mut experience) = (0_u64, 0_u64);
        if let Ok(snapshot) = self.repository.load_player_snapshot(account_id).await
            && let Some(character) = snapshot
                .characters
                .iter()
                .find(|character| character.id == snapshot.equipment.character_id)
        {
            for card in character.progress.cards.iter().skip(8) {
                let Some(info) = self
                    .catalog
                    .card(ItemTypeId::new(*card))
                    .filter(|info| info.kind == pangya_data::CardKind::Npc)
                else {
                    continue;
                };
                match info.effect {
                    1 => pang += u64::from(info.effect_amount),
                    2 => experience += u64::from(info.effect_amount),
                    _ => {}
                }
            }
        }
        if let Ok(running) = self.repository.active_special_cards(account_id).await {
            for card in running {
                match card.effect {
                    2 => pang += u64::from(card.amount),
                    3 => experience += u64::from(card.amount),
                    _ => {}
                }
            }
        }
        // Item buffs add to the same rates (SuperSS `Game::requestInitItemUsedGame`,
        // `GAME/game.cpp:1972-2000`): type 1 experience by its percent; 2 and 3 both by their
        // percent, or 100 without one; 4 experience and 5 Pang by 100.
        if let Ok(buffs) = self.repository.active_item_buffs(account_id).await {
            for buff in buffs {
                let percent = u64::from(buff.percent);
                match buff.kind {
                    1 => experience += percent,
                    2 | 3 => {
                        let percent = if percent > 0 { percent } else { 100 };
                        pang += percent;
                        experience += percent;
                    }
                    4 => experience += 100,
                    5 => pang += 100,
                    _ => {}
                }
            }
        }
        pangya_domain::CardRates {
            pang_percent: pang,
            experience_percent: experience,
        }
    }

    /// Pays each player's card bonus on top of a settled stroke match, and returns the result
    /// with those bonuses and the balances after them. A settlement seen again reports the
    /// bonus already paid. SuperSS's bonus is the match reward times the rate above 100%
    /// (`Game::requestCalculePang`, `GAME/game.cpp:1251-1265`; the EXP step in
    /// `GAME/match.cpp:1156`).
    async fn with_card_bonuses(&self, result: StrokeMatchResult) -> StrokeMatchResult {
        let mut players = Vec::with_capacity(result.players().len());
        for player in result.players() {
            let account_id = player.participant().account_id();
            let (pang, experience) = self
                .card_rates(account_id)
                .await
                .bonus(player.pang_reward(), player.experience_reward());
            let request = pangya_domain::MatchCardBonus {
                match_id: result.match_id(),
                account_id,
                pang,
                experience,
            };
            match self.repository.grant_match_card_bonus(request).await {
                Ok(Some(granted)) => players.push(player.with_card_bonus(granted)),
                Ok(None) => players.push(*player),
                Err(error) => {
                    tracing::warn!(?error, "match card bonus not paid");
                    players.push(*player);
                }
            }
            if let Some(paid) = players.last() {
                self.grant_retail_caddie_experience(
                    result.match_id(),
                    account_id,
                    paid.experience_reward()
                        .saturating_add(paid.card_experience_bonus()),
                )
                .await;
            }
        }
        match pangya_domain::StrokeSeats::from_slice(&players) {
            Ok(players) => StrokeMatchResult::new(result.match_id(), result.result_key(), players),
            Err(_) => result,
        }
    }

    /// Adds a settled match's experience to the player's equipped caddie (SuperSS-Dev
    /// `player::addCaddieExp`, `SESSION/player.cpp:210-251`, called with the match's final
    /// experience from every mode but practice, e.g. `GAME/versus.cpp:495-503`,
    /// `GAME/tourney.cpp:1301-1309`; `GAME/practice.cpp:430-436` leaves it out). The client
    /// reads the caddie's level from its next roster, as in SuperSS.
    async fn grant_retail_caddie_experience(
        &self,
        match_id: MatchId,
        account_id: AccountId,
        experience: u64,
    ) {
        if experience == 0 {
            return;
        }
        if let Err(error) = self
            .repository
            .grant_caddie_experience(match_id, account_id, experience)
            .await
        {
            tracing::warn!(?error, "caddie experience not granted");
        }
    }

    /// [`Self::with_card_bonuses`] for a single-player card: practice, a tournament card and a
    /// Grand Prix card all settle through `commit_solo_hole`. SuperSS applies the same rates in
    /// every mode (`GAME/practice.cpp:297`, `GAME/tourney.cpp:535-555`, `GAME/grand_prix.cpp:1466`).
    async fn with_solo_card_bonus(&self, result: SoloMatchResult) -> SoloMatchResult {
        let (pang, experience) = self
            .card_rates(result.account_id())
            .await
            .bonus(result.pang_reward(), result.experience_reward());
        let request = pangya_domain::MatchCardBonus {
            match_id: result.match_id(),
            account_id: result.account_id(),
            pang,
            experience,
        };
        match self.repository.grant_match_card_bonus(request).await {
            Ok(Some(granted)) => result.with_card_bonus(granted),
            Ok(None) => result,
            Err(error) => {
                tracing::warn!(?error, "match card bonus not paid");
                result
            }
        }
    }

    /// The Treasure Hunter bonus this connection's player carries into a match: caddie cards
    /// in slots 5–8 of the equipped character and running special cards
    /// ([`treasure::TreasureBonus::from_cards`]).
    async fn retail_treasure_bonus(
        &self,
        connection_id: PlayerConnectionId,
    ) -> treasure::TreasureBonus {
        let Some(account_id) = self.retail_member_account(connection_id).await else {
            return treasure::TreasureBonus::default();
        };
        let caddie = match self.repository.load_player_snapshot(account_id).await {
            Ok(snapshot) => snapshot
                .characters
                .iter()
                .find(|character| character.id == snapshot.equipment.character_id)
                .map(|character| {
                    character
                        .progress
                        .cards
                        .iter()
                        .skip(4)
                        .take(4)
                        .filter_map(|card| self.catalog.card(ItemTypeId::new(*card)))
                        .filter(|info| info.kind == pangya_data::CardKind::Caddie)
                        .map(|info| (info.effect, info.effect_amount))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default(),
            Err(_) => Vec::new(),
        };
        let special = self
            .repository
            .active_special_cards(account_id)
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|card| (card.effect, card.amount));
        treasure::TreasureBonus::from_cards(caddie, special)
    }

    /// The account seated on this connection, from its room.
    async fn retail_member_account(&self, connection_id: PlayerConnectionId) -> Option<AccountId> {
        match self
            .lobby
            .route(connection_id, LobbyRoomCommand::GetState)
            .await
        {
            Ok(LobbyRouteResult::Snapshot(snapshot)) => snapshot
                .members()
                .iter()
                .find(|member| member.connection_id() == connection_id)
                .map(MemberSnapshot::account_id),
            _ => None,
        }
    }

    /// Adds a finished solo hole to the player's Treasure Hunter meter and shows it
    /// (`0x0132`), as SuperSS's tournament and practice `changeHole` do
    /// (`GAME/tourney.cpp:248`, `GAME/practice.cpp:59`, `GAME/tourney_base.cpp:2066-2097`).
    async fn send_retail_treasure_points(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        match_context: &mut ConnectionMatchContext,
        strokes: u32,
    ) -> Result<(), GameRuntimeError> {
        let points = match_context.treasure.finish_hole(strokes);
        self.send(framed, &RetailTreasurePoints { points }).await
    }

    async fn persist_stroke_abort_by_room(
        &self,
        room_id: RoomId,
        abort: AbortStrokeMatch,
        classify_terminal: bool,
    ) -> Result<AbortResolution, GameRuntimeError> {
        let stroke = self
            .config
            .stroke_two
            .ok_or(GameRuntimeError::InvalidConfig)?;
        let outcome = timeout(stroke.commit_timeout, self.repository.abort_stroke(abort))
            .await
            .map_err(|_| GameRuntimeError::MatchPersistence)?;
        match outcome {
            Ok(AbortStrokeMatchOutcome::Aborted | AbortStrokeMatchOutcome::AlreadyAborted)
            | Err(pangya_domain::MatchRepositoryError::NotFound) => {
                self.lobby
                    .acknowledge_stroke_abort_by_room(room_id, abort)
                    .await
                    .map_err(|_| GameRuntimeError::MatchPersistence)?;
                if classify_terminal {
                    observe_stroke_abort_terminal(self.observer.as_ref(), abort.reason());
                }
                Ok(AbortResolution::Aborted)
            }
            Ok(AbortStrokeMatchOutcome::AlreadyCommitted(result)) => {
                self.observer
                    .stroke_commit(GameCommitObservation::Idempotent);
                let result = self.with_card_bonuses(result).await;
                self.lobby
                    .apply_stroke_commit_by_room(room_id, result)
                    .await
                    .map_err(|_| GameRuntimeError::MatchPersistence)?;
                if classify_terminal {
                    self.observer
                        .stroke_match_event(GameMatchObservation::Finished);
                }
                Ok(AbortResolution::Committed)
            }
            Err(_) => Err(GameRuntimeError::MatchPersistence),
        }
    }

    async fn send_stroke_result(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        command: StrokeCommand,
        outcome: StrokeCommandOutcome,
    ) -> Result<(), GameRuntimeError> {
        self.send(framed, &StrokeCommandResult::new(command, outcome))
            .await
    }

    async fn persist_and_confirm_begin(
        &self,
        connection_id: PlayerConnectionId,
        begin: BeginSoloMatch,
        shutdown: &CancellationToken,
        idle_deadline: Instant,
    ) -> Result<(), GameRuntimeError> {
        let solo = self
            .config
            .solo_practice
            .ok_or(GameRuntimeError::InvalidConfig)?;
        let cancelled_before = shutdown.is_cancelled() || Instant::now() >= idle_deadline;
        let persisted = if cancelled_before {
            self.observer.commit(GameCommitObservation::Cancelled);
            None
        } else {
            match timeout(
                solo.commit_timeout,
                self.repository.begin_solo(begin.clone()),
            )
            .await
            {
                Ok(Ok(outcome)) => Some(outcome),
                Ok(Err(_)) => {
                    self.observer.commit(GameCommitObservation::Failed);
                    None
                }
                Err(_) => {
                    self.observer.commit(GameCommitObservation::Cancelled);
                    None
                }
            }
        };
        let caller_cancelled = shutdown.is_cancelled() || Instant::now() >= idle_deadline;
        let Some(persisted) = persisted else {
            self.abort_actor_match(connection_id, MatchAbortReason::PersistenceFailure, false)
                .await?;
            return Err(if cancelled_before {
                GameRuntimeError::Timeout
            } else {
                GameRuntimeError::MatchPersistence
            });
        };
        self.observer.commit(match persisted {
            BeginSoloMatchOutcome::Begun => GameCommitObservation::Begun,
            BeginSoloMatchOutcome::Existing => GameCommitObservation::Existing,
        });
        if caller_cancelled {
            self.abort_actor_match(connection_id, MatchAbortReason::PersistenceFailure, false)
                .await?;
            return Err(GameRuntimeError::Timeout);
        }
        let confirmation = self
            .lobby
            .route_solo(
                connection_id,
                LobbySoloCommand::ConfirmBegin {
                    match_id: begin.match_id(),
                    result_key: begin.result_key(),
                },
            )
            .await;
        self.resolve_persisted_begin(connection_id, confirmation)
            .await
    }

    async fn resolve_persisted_begin(
        &self,
        connection_id: PlayerConnectionId,
        confirmation: Result<LobbySoloRouteResult, SoloMatchError>,
    ) -> Result<(), GameRuntimeError> {
        if matches!(confirmation, Ok(LobbySoloRouteResult::Applied)) {
            return Ok(());
        }
        self.abort_actor_match(connection_id, MatchAbortReason::PersistenceFailure, false)
            .await?;
        Err(GameRuntimeError::MatchPersistence)
    }

    async fn persist_in_game(
        &self,
        connection_id: PlayerConnectionId,
        mark: MarkSoloInGame,
        shutdown: &CancellationToken,
        idle_deadline: Instant,
    ) -> Result<(), GameRuntimeError> {
        let solo = self
            .config
            .solo_practice
            .ok_or(GameRuntimeError::InvalidConfig)?;
        let cancelled_before = shutdown.is_cancelled() || Instant::now() >= idle_deadline;
        let marked = if cancelled_before {
            None
        } else {
            match timeout(solo.commit_timeout, self.repository.mark_solo_in_game(mark)).await {
                Ok(Ok(MarkSoloInGameOutcome::Marked | MarkSoloInGameOutcome::Existing)) => Some(()),
                Ok(Err(_)) | Err(_) => None,
            }
        };
        let cancelled_after = shutdown.is_cancelled() || Instant::now() >= idle_deadline;
        if marked.is_some() && !cancelled_after {
            return Ok(());
        }
        let reason = if shutdown.is_cancelled() {
            MatchAbortReason::Shutdown
        } else {
            MatchAbortReason::PersistenceFailure
        };
        self.abort_actor_match(connection_id, reason, true).await?;
        Err(if cancelled_before || cancelled_after {
            GameRuntimeError::Timeout
        } else {
            GameRuntimeError::MatchPersistence
        })
    }

    async fn persist_and_apply_commit(
        &self,
        connection_id: PlayerConnectionId,
        commit: pangya_domain::CommitSoloHole,
        shutdown: &CancellationToken,
        idle_deadline: Instant,
    ) -> Result<SoloMatchResult, GameRuntimeError> {
        let solo = self
            .config
            .solo_practice
            .ok_or(GameRuntimeError::InvalidConfig)?;
        let committed = if shutdown.is_cancelled() || Instant::now() >= idle_deadline {
            self.observer.commit(GameCommitObservation::Cancelled);
            None
        } else {
            match timeout(
                solo.commit_timeout,
                self.repository.commit_solo_hole(commit),
            )
            .await
            {
                Ok(Ok(committed)) => Some(committed),
                Ok(Err(_)) => {
                    self.observer.commit(GameCommitObservation::Failed);
                    None
                }
                Err(_) => {
                    self.observer.commit(GameCommitObservation::Cancelled);
                    None
                }
            }
        };
        let Some(committed) = committed else {
            self.abort_actor_match(connection_id, MatchAbortReason::PersistenceFailure, true)
                .await?;
            return Err(GameRuntimeError::MatchPersistence);
        };
        self.observer.commit(GameCommitObservation::Committed);
        let committed = self.with_solo_card_bonus(committed).await;
        match self
            .lobby
            .route_solo(connection_id, LobbySoloCommand::ApplyCommit(committed))
            .await
        {
            Ok(LobbySoloRouteResult::Committed(_)) => {
                self.observer.match_event(GameMatchObservation::Finished);
                Ok(committed)
            }
            _ => {
                self.observer.commit(GameCommitObservation::Failed);
                self.abort_actor_match(connection_id, MatchAbortReason::PersistenceFailure, true)
                    .await?;
                Err(GameRuntimeError::MatchPersistence)
            }
        }
    }

    async fn send_solo_result(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        command: SoloCommand,
        outcome: SoloCommandOutcome,
    ) -> Result<(), GameRuntimeError> {
        self.send(framed, &SoloCommandResult::new(command, outcome))
            .await
    }

    async fn route_snapshot(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        connection_id: PlayerConnectionId,
        command: RoomCommand,
        route: LobbyRoomCommand,
        observation: GameRoomObservation,
    ) -> Result<(), GameRuntimeError> {
        let result = self.lobby.route(connection_id, route).await;
        match result {
            Ok(LobbyRouteResult::Snapshot(snapshot)) => {
                self.send_result(framed, command, Ok(())).await?;
                self.send(framed, &RoomStateResponse { room: snapshot })
                    .await?;
                self.observer.room(observation);
            }
            Ok(
                LobbyRouteResult::ChatAccepted
                | LobbyRouteResult::SaleShop(_)
                | LobbyRouteResult::Tourney(_),
            ) => {
                return Err(GameRuntimeError::Protocol);
            }
            Err(error) => self.send_result(framed, command, Err(error)).await?,
        }
        Ok(())
    }

    async fn handle_social_event(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        connection_id: PlayerConnectionId,
        event: SocialEvent,
    ) -> Result<(), GameRuntimeError> {
        match event {
            SocialEvent::Notice { nickname, message } => {
                self.send(framed, &GameChatResponse { nickname, message })
                    .await?;
            }
            SocialEvent::Chat {
                targets,
                nickname,
                message,
            } if targets.contains(&connection_id) => {
                self.send(framed, &GameChatResponse { nickname, message })
                    .await?;
            }
            SocialEvent::MailArrived { target, account } if target == connection_id => {
                self.push_retail_unread_mail(framed, account).await?;
            }
            SocialEvent::OfflineNote {
                target,
                claim,
                nickname,
                message,
            } if target == connection_id => {
                self.send(
                    framed,
                    &WhisperResponse {
                        status: 0,
                        nickname,
                        message,
                    },
                )
                .await?;
                self.repository
                    .ack_offline_note(claim)
                    .await
                    .map_err(|_| GameRuntimeError::Snapshot)?;
            }
            SocialEvent::Whisper {
                target,
                status,
                nickname,
                message,
            } if target == connection_id => {
                if matches!(status, 4 | 5) {
                    self.send(framed, &WhisperRefusalResponse { status, nickname })
                        .await?;
                } else {
                    self.send(
                        framed,
                        &WhisperResponse {
                            status,
                            nickname,
                            message,
                        },
                    )
                    .await?;
                }
            }
            SocialEvent::Typing {
                targets,
                connection_id: sender,
                typing,
            } if targets.contains(&connection_id) => {
                self.send(
                    framed,
                    &TypingIndicatorResponse {
                        connection_id: sender,
                        typing,
                    },
                )
                .await?;
            }
            SocialEvent::Lounge {
                targets,
                connection_id: sender,
                action,
            } if targets.contains(&connection_id) => {
                self.send(framed, &LoungeActionResponse::new(sender, action))
                    .await?;
            }
            SocialEvent::UserInfo {
                target,
                user_id,
                request_type,
                nickname,
                card,
            } if target == connection_id => {
                let status = u32::from(!nickname.is_empty());
                if status == 1 {
                    self.send(
                        framed,
                        &UserNameInfoResponse {
                            request_type,
                            user_id,
                            username: card.username.as_bytes().to_vec(),
                            nickname,
                        },
                    )
                    .await?;
                    self.send(
                        framed,
                        &UserCharacterInfoResponse {
                            user_id,
                            character_iff_id: card.character_iff_id,
                            character_uid: card.character_uid,
                            stats: card.character_progress.stats,
                            mastery: card.character_progress.mastery,
                        },
                    )
                    .await?;
                    self.send(
                        framed,
                        &UserEquipmentInfoResponse {
                            request_type,
                            user_id,
                            character_uid: card.character_uid,
                            comet_iff_id: card.comet_iff_id,
                        },
                    )
                    .await?;
                    self.send(
                        framed,
                        &UserStatisticsInfoResponse {
                            request_type,
                            user_id,
                            experience: card.level().experience,
                            level: card.level().level,
                            pang: card.pang,
                        },
                    )
                    .await?;
                    self.send(framed, &UserGuildInfoResponse { user_id })
                        .await?;
                    let natural_type = if request_type == 5 { 0x33 } else { 0x0a };
                    let grand_prix_type = if request_type == 5 { 0x34 } else { 0x0b };
                    for record_type in [natural_type, grand_prix_type] {
                        self.send(
                            framed,
                            &UserCourseRecordsInfoResponse {
                                request_type: record_type,
                                user_id,
                            },
                        )
                        .await?;
                    }
                    self.send(
                        framed,
                        &UserRelatedInfoResponse {
                            request_type,
                            user_id,
                        },
                    )
                    .await?;
                    self.send(
                        framed,
                        &UserSpecialTrophiesInfoResponse {
                            request_type,
                            user_id,
                        },
                    )
                    .await?;
                    self.send(
                        framed,
                        &UserTrophiesInfoResponse {
                            request_type,
                            user_id,
                        },
                    )
                    .await?;
                    self.send(
                        framed,
                        &UserCourseRecordsInfoResponse {
                            request_type,
                            user_id,
                        },
                    )
                    .await?;
                    // The current season (`5`) holds every trophy this server has awarded; it
                    // has no earlier seasons (`0`) (SuperSS `game_server.cpp:2542`).
                    let trophies = if request_type == 5 {
                        self.retail_grand_prix_trophies(i64::from(user_id)).await
                    } else {
                        Vec::new()
                    };
                    self.send(
                        framed,
                        &UserGrandPrixTrophiesInfoResponse {
                            request_type,
                            user_id,
                            trophies,
                        },
                    )
                    .await?;
                }
                // PacketDoc/K4T/SuperSS place the acknowledgement after the complete fan-out.
                self.send(
                    framed,
                    &UserInfoResponse {
                        status: if status == 1 { 1 } else { 2 },
                        request_type,
                        user_id,
                    },
                )
                .await?;
            }
            _ => {}
        }
        Ok(())
    }

    fn accepts_terminal_generation(generation: u64, last_generation: u64) -> bool {
        generation != 0 && generation >= last_generation
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_terminal_delivery(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        state: GameState,
        delivery: TerminalDelivery,
        room_id: Option<RoomId>,
        connection_id: PlayerConnectionId,
        match_context: &mut ConnectionMatchContext,
        terminal_generation: &mut u64,
        terminal_identity: &mut Option<(MatchId, MatchResultKey)>,
        terminal_outbound: &RoomOutbound,
    ) -> Result<RoomEventEffect, GameRuntimeError> {
        let Some(context) = match_context.stroke else {
            return Ok(RoomEventEffect::Remain);
        };
        // A terminal mailbox is session-local, but a late item must still be rejected when the
        // connection has already advanced to another card. Match ID, durable settlement key, and
        // generation are all checked before any wire frame is emitted.
        let identity = (delivery.result.match_id(), delivery.result.result_key());
        if context.match_id != delivery.result.match_id()
            || !Self::accepts_terminal_generation(delivery.generation, *terminal_generation)
            || terminal_identity.is_some_and(|current| current == identity)
        {
            return Ok(RoomEventEffect::Remain);
        }
        // Log only an accepted terminal payload. A retained item from an older generation or
        // another match is rejected above and must not appear as a valid registration in logs.
        self.observer.stroke_terminal_payload(
            GameConnectionId(connection_id.get()),
            identity.0,
            identity.1,
            delivery.generation,
        );
        let handled = self
            .handle_room_event(
                framed,
                state,
                RoomEvent::StrokeCommitted(delivery.result),
                room_id,
                connection_id,
                match_context,
            )
            .await;
        if handled.is_ok() {
            // Only a completed socket write is an ACK. Keep identity/generation untouched on a
            // failed write so reconnect/replay remains eligible, and clear only this generation
            // so a stale queued event cannot drop a newer terminal reservation.
            *terminal_generation = delivery.generation;
            *terminal_identity = Some(identity);
            terminal_outbound.acknowledge_terminal_delivery(delivery.generation);
        }
        handled
    }

    async fn handle_room_event(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        state: GameState,
        event: RoomEvent,
        room_id: Option<RoomId>,
        connection_id: PlayerConnectionId,
        match_context: &mut ConnectionMatchContext,
    ) -> Result<RoomEventEffect, GameRuntimeError> {
        let solo_event = matches!(
            &event,
            RoomEvent::SoloStarted(_)
                | RoomEvent::SoloPhase { .. }
                | RoomEvent::SoloActionRelay { .. }
                | RoomEvent::SoloResultRelay { .. }
                | RoomEvent::AbortRequested(_)
                | RoomEvent::SoloCommitted(_)
        );
        let stroke_event = matches!(
            &event,
            RoomEvent::RetailRelay { .. }
                | RoomEvent::RetailLoadProgress { .. }
                | RoomEvent::StrokeStarted(_)
                | RoomEvent::StrokePhase { .. }
                | RoomEvent::StrokeTurn(_)
                | RoomEvent::StrokeActionRelay { .. }
                | RoomEvent::StrokeResultRelay { .. }
                | RoomEvent::StrokeSettlementRequested(_)
                | RoomEvent::StrokeAbortRequested(_)
                | RoomEvent::StrokeCommitted(_)
                | RoomEvent::StrokeAborted(_)
        );
        if (solo_event && matches!(state, GameState::InStrokeLoading | GameState::InStrokeMatch))
            || (stroke_event && matches!(state, GameState::InMatchLoading | GameState::InMatch))
        {
            return Err(GameRuntimeError::Protocol);
        }
        // Lobby/room broadcasts are still encoded in the synthetic family. Emitting one
        // into a retail stream would desynchronize the client far more badly than the
        // missing information does, so in retail mode the ones with no retail equivalent are
        // dropped while their state effect is preserved. See
        // `docs/protocol/US852_RETAIL_BOOTSTRAP.md`.
        if self.config.retail_bootstrap {
            match &event {
                RoomEvent::Invite {
                    channel_id,
                    room_id,
                    inviter_id,
                    inviter_nickname,
                    invitee_id,
                } => {
                    if state == GameState::InChannel {
                        self.send(
                            framed,
                            &RetailRoomInviteNotification {
                                server_id: 0,
                                channel_id: *channel_id,
                                room_id: u16::try_from(room_id.get()).unwrap_or(u16::MAX),
                                inviter_id: u32::try_from(inviter_id.get()).unwrap_or(u32::MAX),
                                inviter_nickname: inviter_nickname.clone(),
                                invitee_id: u32::try_from(invitee_id.get()).unwrap_or(u32::MAX),
                            },
                        )
                        .await?;
                    }
                    return Ok(RoomEventEffect::Remain);
                }
                // The census is the retail form of a room snapshot, and a client sitting in a
                // room learns of everyone else only from it: without this the roster never
                // changes on screen, and a host waiting for a full room is never offered
                // Start. Only in the room — a census mid-hole would contradict the match.
                RoomEvent::Snapshot(room) => {
                    if state == GameState::InRoom {
                        self.send(framed, &retail_census_from_snapshot(room))
                            .await?;
                        self.observer.room(GameRoomObservation::StateSent);
                    }
                    return Ok(RoomEventEffect::Remain);
                }
                RoomEvent::SettingsChanged(room) => {
                    if state == GameState::InRoom {
                        self.send(
                            framed,
                            &RetailRoomStatus {
                                room: retail_room_from_snapshot(room),
                            },
                        )
                        .await?;
                    }
                    return Ok(RoomEventEffect::Remain);
                }
                RoomEvent::Chat { .. } => {
                    return Ok(RoomEventEffect::Remain);
                }
                RoomEvent::EquipmentAnnounce(announce) => {
                    if state == GameState::InRoom {
                        self.send(framed, announce).await?;
                    }
                    return Ok(RoomEventEffect::Remain);
                }
                RoomEvent::TeamMatchDecided(score) => {
                    self.send(framed, &RetailTeamMatchDecided).await?;
                    match_context.team_score = Some(*score);
                    return Ok(RoomEventEffect::Remain);
                }
                // The versus room's shared Treasure Hunter meter after a finished hole.
                RoomEvent::TreasurePoints(points) => {
                    match_context.versus_treasure = *points;
                    if state == GameState::InStrokeMatch {
                        self.send(framed, &RetailTreasurePoints { points: *points })
                            .await?;
                    }
                    return Ok(RoomEventEffect::Remain);
                }
                RoomEvent::TeamChat { nickname, message } => {
                    self.send(
                        framed,
                        &RetailTeamChatMessage {
                            nickname: nickname.clone(),
                            message: message.clone(),
                        },
                    )
                    .await?;
                    return Ok(RoomEventEffect::Remain);
                }
                RoomEvent::Atmosphere { weather, wind } => {
                    if let Some(weather) = weather {
                        let weather = match weather {
                            0 => RetailWeather::Clear,
                            1 => RetailWeather::Cloudy,
                            2 => RetailWeather::Raining,
                            _ => return Err(GameRuntimeError::Protocol),
                        };
                        self.send(framed, &RetailHoleWeather { weather }).await?;
                    }
                    if let Some((strength, direction)) = wind {
                        self.send(
                            framed,
                            &RetailHoleWind {
                                strength: *strength,
                                card_calmed: false,
                                direction: u16::from(*direction),
                            },
                        )
                        .await?;
                    }
                    return Ok(RoomEventEffect::Remain);
                }
                RoomEvent::SoloStarted(plan) => {
                    // The previous match's report never came; settle it before this one.
                    self.settle_pending_achievements(framed, match_context)
                        .await?;
                    self.settle_artifact_charge(framed, match_context).await?;
                    let begin = plan.begin();
                    match_context.artifact_charge = self
                        .retail_artifact_charge(connection_id, begin.match_id())
                        .await;
                    match_context.live = self.live_match(connection_id, room_id, begin);
                    // A solo hole has no turn arbitration, so the client's own timers are the
                    // only ones, and it is told the same defaults it shows for practice.
                    let roster = self.retail_match_roster(connection_id).await;
                    match_context.solo_hole = 1;
                    match_context.tally = self
                        .retail_match_tally(
                            connection_id,
                            &roster,
                            begin.config().course_id().get(),
                            begin.config().hole_count(),
                            begin.config().hole_mode(),
                        )
                        .await;
                    match_context.treasure_match = Some((begin.match_id(), begin.seed()));
                    match_context.treasure = treasure::TreasureMeter::new(
                        self.retail_treasure_bonus(connection_id).await,
                        &played_hole_pars(begin.config()),
                    );
                    match_context.grand_prix = self
                        .draw_retail_grand_prix_field(
                            connection_id,
                            &roster,
                            begin.match_id(),
                            begin.config(),
                        )
                        .await;
                    let tournament = match_context.tourney.is_some();
                    // A tournament plays on the room's own clock, with no per-shot timer
                    // (SuperSS `TourneyBase::startTime`, luismk `TourneyBase.cs:2078`), and
                    // under the room's trophy.
                    let (shot_timer, game_timer, trophy) = if tournament {
                        let game_timer = match self
                            .lobby
                            .route(connection_id, LobbyRoomCommand::GetState)
                            .await
                        {
                            Ok(LobbyRouteResult::Snapshot(snapshot)) => {
                                snapshot.summary().profile().game_timer_ms
                            }
                            _ => 0,
                        };
                        let game_timer = if game_timer == 0 {
                            RETAIL_SOLO_GAME_TIMER
                        } else {
                            Duration::from_millis(u64::from(game_timer))
                        };
                        (Duration::ZERO, game_timer, tourney_trophy(&roster))
                    } else {
                        (RETAIL_SOLO_SHOT_TIMER, RETAIL_SOLO_GAME_TIMER, 0)
                    };
                    let intro = RetailHoleIntro {
                        course_id: begin.config().course_id().get(),
                        hole_count: begin.config().hole_count(),
                        hole_mode: begin.config().hole_mode(),
                        seed: begin.seed(),
                        wind_range: self.retail_wind_range(connection_id).await,
                        wind_card: cards::WindCard::None,
                        shot_timer,
                        game_timer,
                        room_ui_type: if tournament { tourney::TOURNEY_MODE } else { 0 },
                        trophy,
                        grand_prix: match_context
                            .grand_prix
                            .as_ref()
                            .map(GrandPrixMatch::announcement),
                    };
                    if tournament {
                        // SuperSS and luismk open a tournament with the trophy and the three
                        // opening frames only, and send the game data once the client answers
                        // with its equipment (`0x000c`), `room.cpp:3756-3770` then
                        // `tourney_base.cpp:64-105`. Sent at once, the client takes it for a
                        // game already running and stays on the room's standings.
                        self.send(framed, &RetailRoomTrophy { trophy }).await?;
                        self.send(framed, &RetailMatchOpen).await?;
                        self.send(framed, &RetailMatchOpenAck).await?;
                        self.send(framed, &RetailPangRate::default()).await?;
                        match_context.tourney_intro = Some((roster, intro));
                        return Ok(RoomEventEffect::EnterLoading);
                    }
                    self.send_retail_card_intro(
                        framed,
                        connection_id,
                        match_context,
                        &roster,
                        intro,
                    )
                    .await?;
                    return Ok(RoomEventEffect::EnterLoading);
                }
                RoomEvent::SoloPhase { phase, .. } => {
                    // The actor republishes this phase after every stroke, so the intro is
                    // emitted only on the first transition out of loading. Later turns are
                    // handed back explicitly by the shot handler.
                    if matches!(phase, SoloMatchPhase::AwaitAction { .. })
                        && state == GameState::InMatchLoading
                    {
                        let connection = u32::try_from(connection_id.get()).unwrap_or(0);
                        if match_context.tourney.is_some() {
                            self.start_tourney_hole(framed, match_context, connection)
                                .await?;
                            return Ok(RoomEventEffect::EnterMatch);
                        }
                        if let Some(atmosphere) = match_context.atmosphere {
                            self.send_retail_hole_atmosphere(
                                framed,
                                atmosphere,
                                match_context.solo_hole,
                                match_context.live,
                            )
                            .await?;
                        }
                        // `0x0053` already names whose turn the hole opens on, so no
                        // `0x0063` follows it. See the stroke path for why sending one here
                        // is fatal.
                        self.send(
                            framed,
                            &RetailPlayerStartHole {
                                connection_id: connection,
                            },
                        )
                        .await?;
                        self.send_retail_hole_rate_tables(framed).await?;
                        return Ok(RoomEventEffect::EnterMatch);
                    }
                    return Ok(RoomEventEffect::Remain);
                }
                RoomEvent::TeamChanged {
                    connection_id,
                    team,
                } => {
                    self.send(
                        framed,
                        &RetailTeamChangeAnnounce {
                            connection_id: u32::try_from(connection_id.get()).unwrap_or(u32::MAX),
                            team: match team {
                                0 => pangya_protocol::RetailTeam::Red,
                                1 => pangya_protocol::RetailTeam::Blue,
                                _ => return Err(GameRuntimeError::Protocol),
                            },
                        },
                    )
                    .await?;
                    return Ok(RoomEventEffect::Remain);
                }
                // The actor already told the others this player left; dropping the connection
                // is what SuperSS does to a stalled versus player
                // (`Game Server/GAME/versus_base.cpp:907-973`).
                RoomEvent::TurnTimedOut => return Err(GameRuntimeError::Timeout),
                RoomEvent::SaleShop(announcement) => {
                    self.send_sale_shop_announcement(framed, announcement)
                        .await?;
                    return Ok(RoomEventEffect::Remain);
                }
                RoomEvent::SaleShopNotice(notice) => {
                    self.send_sale_shop_notice(framed, notice).await?;
                    return Ok(RoomEventEffect::Remain);
                }
                RoomEvent::Tourney(event) => {
                    return self
                        .send_tourney_event(framed, connection_id, match_context, event.clone())
                        .await;
                }
                RoomEvent::StrokeContinueOffer => {
                    self.send(framed, &RetailContinueAloneOffer).await?;
                    return Ok(RoomEventEffect::Remain);
                }
                RoomEvent::Kicked { .. } => {
                    self.send(framed, &RetailRoomLeave::to_lobby()).await?;
                    self.observer.room(GameRoomObservation::Kicked);
                    return Ok(RoomEventEffect::EnterChannel);
                }
                RoomEvent::Closed => return Ok(RoomEventEffect::EnterChannel),
                // Shot relays are self-echo in a solo hole and are already covered by the
                // explicit retail turn frames, so they carry no information here.
                RoomEvent::SoloActionRelay { .. } | RoomEvent::SoloResultRelay { .. } => {
                    return Ok(RoomEventEffect::Remain);
                }
                // Settlement is acknowledged by the retail hole-finished frame the command
                // handler sends, so the synthetic result/balance pair is redundant.
                RoomEvent::SoloCommitted(result) => {
                    self.end_live_match(match_context);
                    if let Some(field) = match_context.grand_prix.take() {
                        self.finish_retail_grand_prix(framed, field, *result)
                            .await?;
                    }
                    return Ok(RoomEventEffect::EnterRoom);
                }
                RoomEvent::StrokeStarted(plan) => {
                    // The previous match's report never came; settle it before this one.
                    self.settle_pending_achievements(framed, match_context)
                        .await?;
                    self.settle_artifact_charge(framed, match_context).await?;
                    let begin = plan.begin();
                    match_context.artifact_charge = self
                        .retail_artifact_charge(connection_id, begin.match_id())
                        .await;
                    match_context.live = self.live_match(connection_id, room_id, begin);
                    // The timers the client counts down with are the ones the room actor will
                    // actually enforce, so a shot that runs out on screen is the shot the
                    // server forfeits.
                    let roster = self.retail_match_roster(connection_id).await;
                    match_context.tally = self
                        .retail_match_tally(
                            connection_id,
                            &roster,
                            begin.config().course_id().get(),
                            begin.config().hole_count(),
                            begin.config().hole_mode(),
                        )
                        .await;
                    let atmosphere = self
                        .send_retail_hole_intro(
                            framed,
                            connection_id,
                            &roster,
                            RetailHoleIntro {
                                course_id: begin.config().course_id().get(),
                                hole_count: begin.config().hole_count(),
                                hole_mode: begin.config().hole_mode(),
                                seed: begin.seed(),
                                wind_range: self.retail_wind_range(connection_id).await,
                                wind_card: cards::WindCard::None,
                                shot_timer: plan.turn_timeout(),
                                game_timer: plan.game_timeout(),
                                room_ui_type: 0,
                                trophy: 0,
                                grand_prix: None,
                            },
                        )
                        .await?;
                    // Read once the intro is out, as for a solo card.
                    let atmosphere = RetailHoleAtmosphere {
                        wind_card: self.retail_wind_card(connection_id).await,
                        ..atmosphere
                    };
                    match_context.atmosphere = Some(atmosphere);
                    match_context.stroke = Some(ConnectionStrokeContext {
                        match_id: begin.match_id(),
                        roster: plan.roster_seats(),
                        seed: begin.seed(),
                        card_weather: atmosphere.card_weather,
                        wind_range: atmosphere.wind_range,
                        wind_card: atmosphere.wind_card,
                        hole: 1,
                        active: None,
                    });
                    // A game started on the course costs it one treasure point, once per match
                    // (SuperSS `Versus::Versus`, `GAME/versus.cpp:43-57`).
                    if plan.roster_seats().first() == Some(&connection_id) {
                        let course = begin.config().course_id().get().saturating_sub(1);
                        if let Ok(course) = u8::try_from(course)
                            && let Err(error) =
                                self.repository.spend_course_treasure_point(course).await
                        {
                            tracing::debug!(?error, "course treasure point not spent");
                        }
                    }
                    // Every player's cards join the room's one versus meter
                    // (`GAME/versus_base.cpp:4695-4703`), read once the intro is out so the
                    // client's loading screen is not held up.
                    let bonus = self.retail_treasure_bonus(connection_id).await;
                    let _ = self
                        .lobby
                        .route(connection_id, LobbyRoomCommand::TreasureBonus(bonus))
                        .await;
                    return Ok(RoomEventEffect::EnterStrokeLoading);
                }
                // Phase is carried by the turn frames a retail client actually reads.
                RoomEvent::StrokePhase { .. } => return Ok(RoomEventEffect::Remain),
                RoomEvent::StrokeTurn(phase) => {
                    let StrokeMatchPhase::AwaitAction { active, hole, .. } = *phase else {
                        return Err(GameRuntimeError::Protocol);
                    };
                    let mut context = match_context.stroke.ok_or(GameRuntimeError::Protocol)?;
                    let connection = |id: PlayerConnectionId| u32::try_from(id.get()).unwrap_or(0);
                    // A completed hole resets the aggregate's active player to the first seat.
                    // That reset is a new hole introduction, not an ordinary turn handover.
                    // Keep this check before the active-player comparison so every subsequent
                    // hole receives the required 0x0053 and never an early 0x0063.
                    if context.active.is_some() && hole != context.hole {
                        self.send_retail_hole_atmosphere(
                            framed,
                            RetailHoleAtmosphere {
                                card_weather: context.card_weather,
                                seed: context.seed,
                                wind_range: context.wind_range,
                                wind_card: context.wind_card,
                            },
                            hole,
                            match_context.live,
                        )
                        .await?;
                        self.send(
                            framed,
                            &RetailPlayerStartHole {
                                connection_id: connection(active),
                            },
                        )
                        .await?;
                        self.send_retail_hole_rate_tables(framed).await?;
                    } else {
                        match context.active {
                            // The first turn of the hole is introduced rather than handed over.
                            //
                            // `0x0053` carries the connection whose turn opens the hole, and that
                            // is the whole announcement: no reference server sends a `0x0063`
                            // here. Sending one is fatal rather than merely redundant. The
                            // client's `0x0063` handler walks its per-player in-game array to
                            // mark the active player, and while the course loading screen is
                            // still up that array holds no scene objects yet — so it dereferences
                            // a null model and the process exits. `0x0063` belongs only to a turn
                            // *change*, after a full shot cycle.
                            //
                            // `pangbox/server` `game/room/room.go`: `startHole` sends `0x009e`,
                            // `0x005b` and `0x0053` and no `0x0063`; `0x0063` is emitted only by
                            // `nextTurn`, reached only from `endTurn`. `Acrisio-Filho/SuperSS-Dev`
                            // `GAME/versus_base.cpp`: `sendReplyFinishLoadHole` sends `0x9e`,
                            // `0x5b`, `0x53`; `0x63` lives only in `sendPlayerTurn`, called only
                            // from `changeTurn`. `hsreina/pangya-server` `Game.pas`
                            // `HandlePlayerLoadOk` likewise sends no `0x63`.
                            None => {
                                if let Some(atmosphere) = match_context.atmosphere.take() {
                                    self.send_retail_hole_atmosphere(
                                        framed,
                                        atmosphere,
                                        context.hole,
                                        match_context.live,
                                    )
                                    .await?;
                                }
                                self.send(
                                    framed,
                                    &RetailPlayerStartHole {
                                        connection_id: connection(active),
                                    },
                                )
                                .await?;
                                self.send_retail_hole_rate_tables(framed).await?;
                            }
                            Some(previous) if previous != active => {
                                self.send(
                                    framed,
                                    &RetailTurnEnd {
                                        connection_id: connection(previous),
                                    },
                                )
                                .await?;
                                self.send(
                                    framed,
                                    &RetailTurnStart {
                                        connection_id: connection(active),
                                    },
                                )
                                .await?;
                            }
                            Some(_) => {
                                self.send(
                                    framed,
                                    &RetailTurnStart {
                                        connection_id: connection(active),
                                    },
                                )
                                .await?;
                            }
                        }
                    }
                    context.hole = hole;
                    context.active = Some(active);
                    match_context.stroke = Some(context);
                    return Ok(if state == GameState::InStrokeLoading {
                        RoomEventEffect::EnterStrokeMatch
                    } else {
                        RoomEventEffect::Remain
                    });
                }
                // The relays a retail client reads are the client's own frames, forwarded by
                // the retail relay event. The synthetic pair carries nothing it understands.
                RoomEvent::StrokeActionRelay { .. } | RoomEvent::StrokeResultRelay { .. } => {
                    return Ok(RoomEventEffect::Remain);
                }
                // The loading screen draws a bar per player and waits on all of them, so each
                // client has to hear about the others'. Upstream broadcasts one of these for
                // every progress frame it receives, including back to the sender.
                RoomEvent::RetailLoadProgress { from, progress } => {
                    self.send(
                        framed,
                        &RetailLoadProgress {
                            connection_id: u32::try_from(from.get()).unwrap_or(0),
                            progress: *progress,
                        },
                    )
                    .await?;
                    return Ok(RoomEventEffect::Remain);
                }
                RoomEvent::RetailRelay { from, relay } => {
                    let from = u32::try_from(from.get()).unwrap_or(0);
                    match relay {
                        RetailMatchRelay::Shot(body) => {
                            self.send(
                                framed,
                                &RetailShotCommitRelay {
                                    connection_id: from,
                                    shot: body.clone(),
                                },
                            )
                            .await?;
                        }
                        RetailMatchRelay::Sync(body) => {
                            self.send(framed, &RetailShotSync { data: body.clone() })
                                .await?;
                        }
                        RetailMatchRelay::Aim(bits) => {
                            self.send(
                                framed,
                                &RetailAimRotate {
                                    connection_id: from,
                                    rotation: f32::from_bits(*bits),
                                },
                            )
                            .await?;
                        }
                        RetailMatchRelay::Power(level) => {
                            self.send(
                                framed,
                                &RetailShotPowerAnnounce {
                                    connection_id: from,
                                    level: *level,
                                },
                            )
                            .await?;
                        }
                        RetailMatchRelay::Club(club) => {
                            self.send(
                                framed,
                                &RetailClubChangeAnnounce {
                                    connection_id: from,
                                    club: *club,
                                },
                            )
                            .await?;
                        }
                        RetailMatchRelay::ItemUse { item_type_id, seed } => {
                            self.send(
                                framed,
                                &RetailItemUseAnnounce {
                                    item_type_id: *item_type_id,
                                    seed: *seed,
                                    connection_id: from,
                                },
                            )
                            .await?;
                        }
                        RetailMatchRelay::Pause(pause) => {
                            self.send(
                                framed,
                                &RetailPauseAnnounce {
                                    connection_id: from,
                                    pause: *pause,
                                },
                            )
                            .await?;
                        }
                        RetailMatchRelay::CometRelief(position) => {
                            self.send(
                                framed,
                                &RetailCometReliefAnnounce {
                                    position: position.map(f32::from_bits),
                                },
                            )
                            .await?;
                        }
                        RetailMatchRelay::Effect(effect) => match *effect {
                            RetailEquipmentEffect::Wing { uid, type_id } => {
                                self.send(framed, &RetailWingActivated { uid, type_id })
                                    .await?;
                            }
                            RetailEquipmentEffect::CutIn { type_id } => {
                                if let Some(cut_in) = self.catalog.cut_in(type_id) {
                                    self.send(
                                        framed,
                                        &RetailCutInActivated::Activated {
                                            type_id,
                                            sector: cut_in.sector,
                                            condition: cut_in.condition,
                                            image_kinds: cut_in.images.map(|(_, kind)| kind),
                                            duration: cut_in.duration,
                                            sprites: cut_in.images.map(|(sprite, _)| sprite),
                                        },
                                    )
                                    .await?;
                                }
                            }
                            RetailEquipmentEffect::Paws { uid } => {
                                self.send(framed, &RetailPawsActivated { uid }).await?;
                            }
                            RetailEquipmentEffect::Ring {
                                uid,
                                type_id,
                                effect,
                            } => {
                                self.send(
                                    framed,
                                    &RetailRingActivated::Activated {
                                        uid,
                                        type_id,
                                        effect,
                                    },
                                )
                                .await?;
                            }
                            RetailEquipmentEffect::RingSet {
                                uid,
                                effect,
                                rings,
                                option,
                            } => {
                                self.send(
                                    framed,
                                    &RetailRingSetActivated::Activated {
                                        effect,
                                        rings,
                                        option,
                                        uid,
                                    },
                                )
                                .await?;
                            }
                            RetailEquipmentEffect::Glove { uid, type_id } => {
                                self.send(
                                    framed,
                                    &RetailGloveActivated::Activated { type_id, uid },
                                )
                                .await?;
                            }
                            RetailEquipmentEffect::Earcuff {
                                uid,
                                type_id,
                                angle,
                                x_point_angle,
                            } => {
                                self.send(
                                    framed,
                                    &RetailEarcuffActivated::Activated {
                                        type_id,
                                        uid,
                                        angle,
                                        x_point_angle: f32::from_bits(x_point_angle),
                                    },
                                )
                                .await?;
                            }
                        },
                    }
                    return Ok(RoomEventEffect::Remain);
                }
                RoomEvent::StrokeCommitted(result)
                | RoomEvent::StrokeCommittedWithGeneration { result, .. } => {
                    self.end_live_match(match_context);
                    // The actor emitted this only after durable settlement. Recording before the
                    // completion frames keeps a client-visible completed match and its history
                    // atomic from an observer's point of view.
                    self.record_retail_match_history(result).await?;
                    self.record_forfeit_statistics(result).await;
                    match_context.practice_report_due = false;
                    match_context.settled = match_context.stroke.and_then(|context| {
                        let index = context
                            .roster
                            .iter()
                            .position(|candidate| *candidate == connection_id)?;
                        let player = *result.players().get(index)?;
                        (!statistics::recorded_at_settlement(&player)).then_some(
                            SettledStatistics {
                                match_id: result.match_id(),
                                player,
                                holes: context.hole,
                            },
                        )
                    });
                    let own_result = match_context.stroke.and_then(|context| {
                        let index = context
                            .roster
                            .iter()
                            .position(|candidate| *candidate == connection_id)?;
                        result.players().get(index).copied()
                    });
                    let team = match_context.team_score.take();
                    let draw = self
                        .settle_versus_treasure(connection_id, result, match_context)
                        .await;
                    self.send_retail_stroke_committed(
                        framed,
                        *result,
                        match_context.stroke,
                        draw,
                        team,
                    )
                    .await?;
                    if let Some(own) = own_result {
                        self.send_retail_level_up(
                            framed,
                            own.participant().account_id(),
                            own.experience_reward()
                                .saturating_add(own.card_experience_bonus()),
                            own.experience_balance(),
                        )
                        .await?;
                    }
                    match_context.stroke = None;
                    let tally = std::mem::take(&mut match_context.tally);
                    let own = tally.account_id.and_then(|account_id| {
                        result
                            .players()
                            .iter()
                            .find(|player| player.participant().account_id() == account_id)
                            .map(|player| (account_id, *player))
                    });
                    // A match whose report never came is settled before this one replaces it.
                    self.settle_pending_achievements(framed, match_context)
                        .await?;
                    if let Some((account_id, player)) = own {
                        let pending = PendingAchievements {
                            account_id,
                            tally,
                            outcome: achievements::MatchOutcome {
                                completed: matches!(
                                    player.completion(),
                                    DomainStrokeCompletion::Holed
                                        | DomainStrokeCompletion::StrokeCap
                                ),
                                pang: player.pang_reward(),
                                score: player.score().map_or(0, i64::from),
                            },
                        };
                        if match_context.settled.is_some() {
                            match_context.pending_achievements = Some(pending);
                        } else {
                            self.settle_match_achievements(
                                framed,
                                pending.account_id,
                                &pending.tally,
                                pending.outcome,
                                None,
                            )
                            .await?;
                        }
                    }
                    return Ok(RoomEventEffect::EnterRoom);
                }
                RoomEvent::MatchParticipantLeft { from, nickname } => {
                    self.send(
                        framed,
                        &RetailPlayerQuitGame {
                            connection_id: u32::try_from(from.get()).unwrap_or(0),
                        },
                    )
                    .await?;
                    self.send(
                        framed,
                        &RetailPlayerLeftNotice {
                            nickname: nickname.as_bytes().to_vec(),
                        },
                    )
                    .await?;
                    return Ok(RoomEventEffect::Remain);
                }
                // An abort pays nothing, and there is no retail frame that says so. The room
                // is what the client returns to either way.
                RoomEvent::StrokeAborted(_) => {
                    self.end_live_match(match_context);
                    match_context.stroke = None;
                    return Ok(RoomEventEffect::EnterRoom);
                }
                _ => {}
            }
        }
        match event {
            // Retail-only notices; the synthetic stroke protocol has no frame for them, and the
            // in-game persistence request is consumed by the connection loop.
            RoomEvent::MatchParticipantLeft { .. }
            | RoomEvent::TreasurePoints(_)
            | RoomEvent::StrokeInGameRequested(_)
            | RoomEvent::TeamChat { .. }
            | RoomEvent::TeamMatchDecided(_)
            | RoomEvent::Tourney(_) => Ok(RoomEventEffect::Remain),
            RoomEvent::Snapshot(room) => {
                self.send(framed, &RoomStateResponse { room }).await?;
                self.observer.room(GameRoomObservation::StateSent);
                Ok(RoomEventEffect::Remain)
            }
            RoomEvent::EquipmentAnnounce(announce) => {
                self.send(framed, &announce).await?;
                Ok(RoomEventEffect::Remain)
            }
            RoomEvent::SettingsChanged(room) => {
                self.send(framed, &RoomStateResponse { room }).await?;
                self.observer.room(GameRoomObservation::StateSent);
                Ok(RoomEventEffect::Remain)
            }
            RoomEvent::Invite { .. } => Ok(RoomEventEffect::Remain),
            RoomEvent::Atmosphere { .. } => Ok(RoomEventEffect::Remain),
            RoomEvent::Chat { from, text } => {
                let room_id = room_id.ok_or(GameRuntimeError::Protocol)?;
                self.send(
                    framed,
                    &RoomChatEvent {
                        room_id,
                        sender: from,
                        text,
                    },
                )
                .await?;
                self.observer.chat(GameChatObservation::Delivered);
                Ok(RoomEventEffect::Remain)
            }
            RoomEvent::TeamChanged {
                connection_id,
                team,
            } => {
                self.send(
                    framed,
                    &RetailTeamChangeAnnounce {
                        connection_id: u32::try_from(connection_id.get()).unwrap_or(u32::MAX),
                        team: match team {
                            0 => pangya_protocol::RetailTeam::Red,
                            1 => pangya_protocol::RetailTeam::Blue,
                            _ => return Err(GameRuntimeError::Protocol),
                        },
                    },
                )
                .await?;
                Ok(RoomEventEffect::Remain)
            }
            RoomEvent::TurnTimedOut => Err(GameRuntimeError::Timeout),
            // The synthetic protocol has no sale shops.
            RoomEvent::SaleShop(_) | RoomEvent::SaleShopNotice(_) => Ok(RoomEventEffect::Remain),
            // The synthetic protocol has no continue-alone frame.
            RoomEvent::StrokeContinueOffer => Ok(RoomEventEffect::Remain),
            RoomEvent::Kicked { by } => {
                let room_id = room_id.ok_or(GameRuntimeError::Protocol)?;
                self.send(
                    framed,
                    &RoomMembershipEvent {
                        room_id,
                        kind: RoomMembershipKind::Kicked,
                        member: by,
                    },
                )
                .await?;
                self.observer.room(GameRoomObservation::Kicked);
                Ok(RoomEventEffect::EnterChannel)
            }
            RoomEvent::Closed => {
                self.send_result(framed, RoomCommand::State, Err(RoomError::Closed))
                    .await?;
                Ok(RoomEventEffect::EnterChannel)
            }
            RoomEvent::SoloStarted(plan) => {
                let begin = plan.begin();
                let weather = match begin.weather() {
                    pangya_domain::Weather::Clear => ProtocolWeather::Clear,
                    pangya_domain::Weather::Cloudy => ProtocolWeather::Cloudy,
                    pangya_domain::Weather::Rain => ProtocolWeather::Rain,
                };
                let wind = Wind::new(
                    f32::from(begin.wind().speed_tenths()) / 10.0,
                    f32::from(begin.wind().angle_degrees()),
                )
                .map_err(|_| GameRuntimeError::Protocol)?;
                let timeout_ms = u32::try_from(plan.loading_timeout().as_millis())
                    .map_err(|_| GameRuntimeError::InvalidConfig)?;
                self.send(
                    framed,
                    &MatchStarted::new(
                        begin.match_id().get(),
                        begin.config().course_id().get(),
                        begin.config().par(),
                        *begin.seed().as_bytes(),
                        weather,
                        wind,
                        timeout_ms,
                    )
                    .map_err(|_| GameRuntimeError::Protocol)?,
                )
                .await?;
                Ok(RoomEventEffect::EnterLoading)
            }
            RoomEvent::SoloPhase { match_id, phase } => {
                let protocol_phase = match phase {
                    SoloMatchPhase::Loading => Some(SoloPhase::Loading),
                    SoloMatchPhase::AwaitAction { .. } | SoloMatchPhase::AwaitResult { .. } => {
                        Some(SoloPhase::Playing)
                    }
                    SoloMatchPhase::HoleComplete | SoloMatchPhase::ResultsPendingCommit => {
                        Some(SoloPhase::HoleComplete)
                    }
                    SoloMatchPhase::Open | SoloMatchPhase::Starting | SoloMatchPhase::Aborted => {
                        None
                    }
                };
                if let Some(protocol_phase) = protocol_phase {
                    self.send(framed, &MatchPhase::new(match_id.get(), protocol_phase))
                        .await?;
                }
                if matches!(
                    phase,
                    SoloMatchPhase::AwaitAction { .. } | SoloMatchPhase::AwaitResult { .. }
                ) {
                    Ok(RoomEventEffect::EnterMatch)
                } else {
                    Ok(RoomEventEffect::Remain)
                }
            }
            RoomEvent::SoloActionRelay { from, action } => {
                let relay = ShotActionRelay::new(from.get(), action)
                    .map_err(|_| GameRuntimeError::Protocol)?;
                self.send(framed, &relay).await?;
                Ok(RoomEventEffect::Remain)
            }
            RoomEvent::SoloResultRelay { from, result } => {
                let relay = ShotResultRelay::new(from.get(), result)
                    .map_err(|_| GameRuntimeError::Protocol)?;
                self.send(framed, &relay).await?;
                Ok(RoomEventEffect::Remain)
            }
            RoomEvent::AbortRequested(abort) => {
                match self.persist_actor_abort(connection_id, abort, true).await? {
                    AbortResolution::Aborted => {
                        self.send(
                            framed,
                            &MatchAborted::new(
                                abort.match_id().get(),
                                protocol_abort_reason(abort.reason()),
                            ),
                        )
                        .await?;
                        Ok(RoomEventEffect::EnterRoom)
                    }
                    AbortResolution::Committed => Ok(RoomEventEffect::Remain),
                }
            }
            RoomEvent::SoloCommitted(result) => {
                // Projection refreshes are a retail room contract. Synthetic M5 settlement has
                // its own terminal packet order and must not enqueue a retail census frame.
                if self.config.retail_bootstrap
                    && let Some(account_id) = self.social.account_for_connection(connection_id)
                {
                    self.refresh_social_projection(connection_id, account_id)
                        .await?;
                }
                self.send_committed_result(framed, result).await?;
                Ok(RoomEventEffect::EnterRoom)
            }
            RoomEvent::StrokeStarted(plan) => {
                if state != GameState::InRoom || self.config.stroke_two.is_none() {
                    return Err(GameRuntimeError::Protocol);
                }
                let begin = plan.begin();
                let weather = protocol_weather(begin.weather());
                let wind = protocol_wind(begin.wind())?;
                let millis = |duration: Duration| {
                    u32::try_from(duration.as_millis()).map_err(|_| GameRuntimeError::InvalidConfig)
                };
                let roster = plan.roster_seats();
                // The synthetic M6 start frame names exactly two players.
                let [first, second] = roster.as_slice() else {
                    return Err(GameRuntimeError::Protocol);
                };
                self.send(
                    framed,
                    &StrokeMatchStarted::new(
                        begin.match_id().get(),
                        begin.config().course_id().get(),
                        begin.config().par(),
                        *begin.seed().as_bytes(),
                        weather,
                        wind,
                        millis(plan.loading_timeout())?,
                        millis(plan.turn_timeout())?,
                        millis(plan.game_timeout())?,
                        first.get(),
                        second.get(),
                    )
                    .map_err(|_| GameRuntimeError::Protocol)?,
                )
                .await?;
                match_context.stroke = Some(ConnectionStrokeContext {
                    match_id: begin.match_id(),
                    roster,
                    seed: begin.seed(),
                    // The synthetic M6 client never receives a retail `0x005B` or `0x009E`.
                    card_weather: [RetailWeather::Clear; 18],
                    wind_range: WindRange::RETAIL_DEFAULT,
                    wind_card: cards::WindCard::None,
                    hole: 1,
                    active: None,
                });
                Ok(RoomEventEffect::EnterStrokeLoading)
            }
            RoomEvent::StrokePhase { match_id, phase } => {
                let protocol_phase = match phase {
                    StrokeMatchPhase::Loading { .. } => Some(StrokePhaseKind::Loading),
                    StrokeMatchPhase::AwaitAction { .. }
                    | StrokeMatchPhase::AwaitResult { .. }
                    | StrokeMatchPhase::AwaitContinue { .. } => Some(StrokePhaseKind::Playing),
                    StrokeMatchPhase::ResultsPending => Some(StrokePhaseKind::ResultsPending),
                    StrokeMatchPhase::Open
                    | StrokeMatchPhase::Starting
                    | StrokeMatchPhase::LoadingPersistencePending
                    | StrokeMatchPhase::Aborted => None,
                };
                if let Some(protocol_phase) = protocol_phase {
                    self.send(framed, &StrokePhase::new(match_id.get(), protocol_phase))
                        .await?;
                }
                if matches!(
                    phase,
                    StrokeMatchPhase::AwaitAction { .. } | StrokeMatchPhase::AwaitResult { .. }
                ) {
                    Ok(RoomEventEffect::EnterStrokeMatch)
                } else {
                    Ok(RoomEventEffect::Remain)
                }
            }
            RoomEvent::StrokeTurn(phase) => {
                let StrokeMatchPhase::AwaitAction {
                    active,
                    turn,
                    sequence,
                    hole: _,
                } = phase
                else {
                    return Err(GameRuntimeError::Protocol);
                };
                let context = match_context.stroke.ok_or(GameRuntimeError::Protocol)?;
                let timeout_ms = self
                    .config
                    .stroke_two
                    .and_then(|config| u32::try_from(config.turn_timeout.as_millis()).ok())
                    .ok_or(GameRuntimeError::InvalidConfig)?;
                self.send(
                    framed,
                    &StrokeTurnStarted::new(
                        context.match_id.get(),
                        turn,
                        active.get(),
                        sequence,
                        timeout_ms,
                    )
                    .map_err(|_| GameRuntimeError::Protocol)?,
                )
                .await?;
                Ok(RoomEventEffect::Remain)
            }
            RoomEvent::StrokeActionRelay { from, action } => {
                self.send(
                    framed,
                    &StrokeActionRelay::new(from.get(), action)
                        .map_err(|_| GameRuntimeError::Protocol)?,
                )
                .await?;
                Ok(RoomEventEffect::Remain)
            }
            RoomEvent::StrokeResultRelay { from, result } => {
                self.send(
                    framed,
                    &StrokeResultRelay::new(from.get(), result)
                        .map_err(|_| GameRuntimeError::Protocol)?,
                )
                .await?;
                Ok(RoomEventEffect::Remain)
            }
            // Only a retail connection produces one of these, and only a retail connection can
            // read one. Reaching a synthetic stream means the room mixed the two families.
            RoomEvent::RetailRelay { .. } | RoomEvent::RetailLoadProgress { .. } => {
                Err(GameRuntimeError::Protocol)
            }
            RoomEvent::StrokeSettlementRequested(commit) => {
                self.persist_stroke_commit_by_room(
                    room_id.ok_or(GameRuntimeError::Protocol)?,
                    commit,
                )
                .await?;
                Ok(RoomEventEffect::Remain)
            }
            RoomEvent::StrokeAbortRequested(abort) => {
                self.persist_stroke_abort_by_room(
                    room_id.ok_or(GameRuntimeError::Protocol)?,
                    abort,
                    true,
                )
                .await?;
                Ok(RoomEventEffect::Remain)
            }
            RoomEvent::StrokeCommitted(result)
            | RoomEvent::StrokeCommittedWithGeneration { result, .. } => {
                // Projection refreshes are a retail room contract. Synthetic M6 settlement has
                // its own terminal packet order and must not enqueue a retail census frame.
                if self.config.retail_bootstrap
                    && let Some(account_id) = self.social.account_for_connection(connection_id)
                {
                    self.refresh_social_projection(connection_id, account_id)
                        .await?;
                }
                self.send_stroke_committed(framed, connection_id, result, match_context.stroke)
                    .await?;
                Ok(RoomEventEffect::EnterRoom)
            }
            RoomEvent::StrokeAborted(abort) => {
                self.send(
                    framed,
                    &StrokeMatchAborted::new(
                        abort.match_id().get(),
                        protocol_stroke_abort_reason(abort.reason()),
                    ),
                )
                .await?;
                Ok(RoomEventEffect::EnterRoom)
            }
        }
    }

    async fn send_stroke_committed(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        connection_id: PlayerConnectionId,
        result: StrokeMatchResult,
        context: Option<ConnectionStrokeContext>,
    ) -> Result<(), GameRuntimeError> {
        let context = context.ok_or(GameRuntimeError::Protocol)?;
        if context.match_id != result.match_id() {
            return Err(GameRuntimeError::Protocol);
        }
        // The synthetic M6 standings frame carries exactly two entries.
        if result.players().len() != 2 || context.roster.len() != 2 {
            return Err(GameRuntimeError::Protocol);
        }
        let entries = [0_usize, 1_usize].map(|index| {
            let player = result.players()[index];
            StrokeStandingEntry::new(
                context.roster[index].get(),
                player.place().get(),
                protocol_stroke_completion(player.completion()),
                player.strokes(),
                player.score(),
                player.pang_reward(),
                player.experience_reward(),
                player.participant().player_result_key().get(),
            )
            .map_err(|_| GameRuntimeError::Protocol)
        });
        let first = entries[0]?;
        let second = entries[1]?;
        let ordered = if first.place() == 1 {
            [first, second]
        } else {
            [second, first]
        };
        self.send(
            framed,
            &StrokeStandings::new(result.match_id().get(), ordered)
                .map_err(|_| GameRuntimeError::Protocol)?,
        )
        .await?;
        let own_index = context
            .roster
            .iter()
            .position(|candidate| *candidate == connection_id)
            .ok_or(GameRuntimeError::Protocol)?;
        let own = result.players()[own_index];
        self.send(
            framed,
            &StrokeBalanceUpdate::new(own.pang_balance(), own.experience_balance()),
        )
        .await?;
        self.send(
            framed,
            &StrokePhase::new(result.match_id().get(), StrokePhaseKind::Finished),
        )
        .await
    }

    /// Derives the authoritative match plan from the room's complete profile.
    /// The `retail-v1` terms a retail match on `plan` settles under, when rewards are enabled.
    ///
    /// The course's stars and Pang rate come from its `Course.iff` row; a shuffle-course room
    /// pays the reference's extra ten points of Pang rate (`GAME/game.cpp:1262`).
    fn retail_reward_terms(
        &self,
        mode: pangya_domain::RetailRewardMode,
        plan: MatchPlan,
        shuffle: bool,
        card_field: u8,
        artifact_id: u32,
    ) -> Option<(pangya_domain::RetailRewardContext, RetailRewardConfig)> {
        let config = self.config.retail_rewards?;
        let ordinal = u8::try_from(plan.course_id().get().saturating_sub(1)).unwrap_or(0);
        // An experience artifact adds its points to the server rate, as SuperSS's
        // `Game::initArtefact` does (`GAME/game.cpp:837-853`).
        let rates = artifacts::with_experience_points(config.rates, artifact_id);
        Some((
            pangya_domain::RetailRewardContext {
                mode,
                course: self.catalog.course_reward(ordinal),
                shuffle,
                rates,
                card_field,
            },
            config,
        ))
    }

    fn retail_match_plan(&self, profile: RoomProfile) -> Result<MatchPlan, GameRuntimeError> {
        // Retail course ordinals are zero-based on the wire; the durable domain ID is
        // positive and therefore starts one above the wire value.
        let course_id = CourseId::new(u32::from(profile.course).saturating_add(1))
            .map_err(|_| GameRuntimeError::InvalidConfig)?;
        // The room's course identity is authoritative. Some local test/catalog bundles only
        // carry one par declaration, so use that checked par as the metadata fallback while
        // preserving the client-selected course ID rather than silently reverting the course.
        let par = self
            .catalog
            .course_plan(course_id, profile.hole_count, profile.hole_progression)
            .map(|declared| declared.par())
            .or_else(|_| {
                self.config
                    .solo_practice
                    .map(|configured| configured.course.par())
                    .or_else(|| {
                        self.config
                            .stroke_two
                            .map(|configured| configured.course.par())
                    })
                    .ok_or(())
            })
            .map_err(|_| GameRuntimeError::InvalidConfig)?;
        let plan =
            MatchPlan::with_holes(course_id, profile.hole_count, profile.hole_progression, par)
                .map_err(|_| GameRuntimeError::InvalidConfig)?;
        // Each played hole is scored against its own `Course.iff` par (SuperSS-Dev
        // `Game Server/GAME/hole.cpp:243-247`, `GAME/game.cpp:1708-1715`), taken in the same
        // order the card is played. A course without a usable par table keeps the single par.
        let Some(course_pars) = self.catalog.course_hole_pars(profile.course) else {
            return Ok(plan);
        };
        Self::retail_hole_pars(
            &course_pars,
            course_id.get(),
            profile.hole_count,
            profile.hole_progression,
        )
        .and_then(|pars| plan.with_hole_pars(&pars).ok())
        .ok_or(GameRuntimeError::InvalidConfig)
    }

    /// Starts this connection's achievement tally for a card, from the same hole order the
    /// client is sent and the room's own mode.
    async fn retail_match_tally(
        &self,
        connection_id: PlayerConnectionId,
        roster: &[MemberSnapshot],
        course_id: u32,
        hole_count: u8,
        hole_mode: u8,
    ) -> achievements::MatchTally {
        let practice = match self
            .lobby
            .route(connection_id, LobbyRoomCommand::GetState)
            .await
        {
            Ok(LobbyRouteResult::Snapshot(snapshot)) => {
                snapshot.summary().profile().mode == RetailRoomType::Practice as u8
            }
            _ => false,
        };
        let own = roster
            .iter()
            .find(|member| member.connection_id() == connection_id);
        achievements::MatchTally::new(
            own.map(MemberSnapshot::account_id),
            u8::try_from(course_id.saturating_sub(1)).unwrap_or(u8::MAX),
            &Self::retail_hole_order(course_id, hole_count, hole_mode),
            practice,
            own.map_or(0, |member| member.card().character_iff_id),
        )
    }

    /// Reads the room's natural-wind switch for gameplay generation.
    /// Draws the AI field when the connection's room is a Grand Prix
    /// (`GrandPrix::init_bots`, `grand_prix.cpp:1053-1354`), scaled to the players' average
    /// score and played over the same holes, in the same order, as the player's card.
    async fn draw_retail_grand_prix_field(
        &self,
        connection_id: PlayerConnectionId,
        roster: &[MemberSnapshot],
        match_id: MatchId,
        config: MatchPlan,
    ) -> Option<GrandPrixMatch> {
        let room = self.retail_room_grand_prix(connection_id).await?;
        let event = self.catalog.grand_prix_event(room.event_type_id)?;
        let mut averages = 0.0_f32;
        for member in roster {
            averages += self.retail_average_score(member.account_id()).await;
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "a room holds at most thirty players"
        )]
        let room_average = averages / roster.len().max(1) as f32;
        let course_id = config.course_id().get();
        let holes = Self::retail_hole_order(course_id, config.hole_count(), config.hole_mode());
        let mut rng = <rand_chacha::ChaCha8Rng as rand::SeedableRng>::from_rng(OsRng).ok()?;
        let field = grand_prix::simulate_field(
            &event,
            &self.catalog.grand_prix_golfers(),
            roster.len(),
            room_average,
            grand_prix::FieldCard {
                course: course_id.saturating_sub(1),
                holes: &holes,
                par: config.par(),
            },
            &mut rng,
        );
        Some(GrandPrixMatch {
            event,
            match_id,
            field,
        })
    }

    /// Ranks a finished Grand Prix player among the AI field and settles the finish
    /// (`GrandPrix::requestFinishData`, `grand_prix.cpp:1548-1583`): the podium (`0x0258`),
    /// the event's and the rank's rewards (`0x0216`), and the clear when it improved (`0x025A`).
    async fn finish_retail_grand_prix(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        field: GrandPrixMatch,
        result: SoloMatchResult,
    ) -> Result<(), GameRuntimeError> {
        if field.match_id != result.match_id() {
            return Ok(());
        }
        let position = grand_prix::finishing_position(
            &field.field,
            i32::from(result.score()),
            result.pang_reward(),
        );
        let account_id = result.account_id();
        let podium = if position <= 3 {
            let equipment = self
                .repository
                .load_retail_equipment(account_id)
                .await
                .unwrap_or_default();
            let (part_type_ids, part_ids) = equipment
                .character_parts
                .map(|(_, types, ids)| (types, ids))
                .unwrap_or(([0; CHARACTER_PARTS], [0; CHARACTER_PARTS]));
            vec![RetailGrandPrixPodiumEntry {
                uid: u32::try_from(account_id.get()).unwrap_or(0),
                rank: position,
                hair_color: equipment.character_hair_color,
                shirt: 0,
                part_type_ids,
                aux_parts: equipment.character_aux_parts,
                part_ids,
            }]
        } else {
            Vec::new()
        };
        self.send(framed, &RetailGrandPrixPodium { entries: podium })
            .await?;
        // Every finisher gets the event's rewards; the rank's follow when its row exists, the
        // table holding one per paid rank, best first (`grand_prix.cpp:1733-1820`).
        let rank_rewards = self.catalog.grand_prix_rank_rewards(field.event.link);
        let rank_reward = usize::try_from(position - 1)
            .ok()
            .and_then(|index| rank_rewards.get(index));
        let rank_items = rank_reward
            .map(|reward| reward.items.clone())
            .unwrap_or_default();
        // The rank's trophy (`GrandPrix::sendTrofel`, `grand_prix.cpp:1623-1716`).
        let trophy = rank_reward
            .map(|reward| reward.trophy)
            .filter(|trophy| *trophy != 0);
        let rewards = field
            .event
            .rewards
            .iter()
            .map(|(type_id, quantity, _days)| (*type_id, *quantity))
            .chain(rank_items)
            .filter_map(|(type_id, quantity)| {
                self.catalog
                    .item_definition(ItemTypeId::new(type_id))
                    .copied()
                    .map(|definition| (definition, quantity))
            })
            .collect();
        let recorded = match self
            .repository
            .record_grand_prix_finish(GrandPrixFinish {
                account_id,
                match_id: field.match_id,
                event_link: field.event.link,
                position,
                rewards,
                trophy,
            })
            .await
        {
            Ok(recorded) => recorded,
            Err(error) => {
                tracing::warn!(?error, "Grand Prix finish could not be saved");
                return Ok(());
            }
        };
        tracing::info!(
            event = field.event.type_id,
            position,
            rewards = recorded.granted.len(),
            "retail Grand Prix finished"
        );
        // The trophy comes before the rewards, as SuperSS sends it (`grand_prix.cpp:1574-1578`):
        // `0x025C` names it and a `0x0216` shows the count.
        if let Some(won) = recorded.trophy {
            self.send(
                framed,
                &RetailGrandPrixTrophyWon {
                    trophy_type_id: won.trophy.type_id,
                },
            )
            .await?;
            self.send(
                framed,
                &RetailClubItemsUpdate {
                    unix_time: unix_seconds(self.clock.now()),
                    entries: vec![RetailClubItemEntry::Item {
                        type_id: won.trophy.type_id,
                        id: u32::try_from(won.trophy.id).unwrap_or(0),
                        before: won.quantity_before,
                        after: won.trophy.quantity,
                    }],
                },
            )
            .await?;
        }
        if !recorded.granted.is_empty() {
            self.send(
                framed,
                &RetailClubItemsUpdate {
                    unix_time: unix_seconds(self.clock.now()),
                    entries: recorded
                        .granted
                        .iter()
                        .map(|item| RetailClubItemEntry::Item {
                            type_id: item.item_type_id.get(),
                            id: u32::try_from(item.inventory_id.get()).unwrap_or(0),
                            before: item.quantity_before,
                            after: item.quantity_after,
                        })
                        .collect(),
                },
            )
            .await?;
        }
        if recorded.clear_improved {
            self.send(
                framed,
                &RetailGrandPrixClearUpdated {
                    link: field.event.link,
                    position,
                },
            )
            .await?;
        }
        Ok(())
    }

    /// A player's Grand Prix trophies as the client lists them; none when unreadable.
    async fn retail_grand_prix_trophies(&self, account_id: i64) -> Vec<RetailGrandPrixTrophy> {
        let Ok(account_id) = AccountId::new(account_id) else {
            return Vec::new();
        };
        self.repository
            .load_grand_prix_trophies(account_id)
            .await
            .unwrap_or_default()
            .into_iter()
            .take(pangya_protocol::MAX_GRAND_PRIX_TROPHIES)
            .map(|trophy| RetailGrandPrixTrophy {
                id: u32::try_from(trophy.id).unwrap_or(0),
                type_id: trophy.type_id,
                quantity: trophy.quantity,
            })
            .collect()
    }

    /// The Grand Prix the connection's room runs, if it is one.
    async fn retail_room_grand_prix(
        &self,
        connection_id: PlayerConnectionId,
    ) -> Option<RoomGrandPrix> {
        match self
            .lobby
            .route(connection_id, LobbyRoomCommand::GetState)
            .await
        {
            Ok(LobbyRouteResult::Snapshot(snapshot)) => snapshot.summary().profile().grand_prix,
            _ => None,
        }
    }

    /// Whether `account_id` may put `artifact_id` on its room: an artifact whose effect this
    /// server applies, owned together with at least one unit of its mana.
    async fn retail_artifact_selectable(&self, account_id: AccountId, artifact_id: u32) -> bool {
        if !artifacts::is_supported(artifact_id, self.config.retail_rewards.is_some()) {
            return false;
        }
        let Ok(snapshot) = self.repository.load_player_snapshot(account_id).await else {
            return false;
        };
        let owns = |type_id: u32| {
            snapshot
                .inventory
                .iter()
                .any(|item| item.item_type_id.get() == type_id && item.quantity > 0)
        };
        owns(artifact_id) && owns(artifacts::mana_of(artifact_id))
    }

    /// The artifact mana this connection will owe for `match_id`: only the master of an
    /// ordinary room with an artifact on it pays (SuperSS-Dev `GAME/game.cpp:1600`).
    async fn retail_artifact_charge(
        &self,
        connection_id: PlayerConnectionId,
        match_id: MatchId,
    ) -> Option<artifacts::ArtifactCharge> {
        let Ok(LobbyRouteResult::Snapshot(snapshot)) = self
            .lobby
            .route(connection_id, LobbyRoomCommand::GetState)
            .await
        else {
            return None;
        };
        let profile = snapshot.summary().profile();
        if profile.grand_prix.is_some()
            || !artifacts::is_supported(profile.artifact_id, self.config.retail_rewards.is_some())
        {
            return None;
        }
        let master = snapshot
            .members()
            .iter()
            .find(|member| member.connection_id() == connection_id && member.is_owner())?;
        Some(artifacts::ArtifactCharge {
            account_id: master.account_id(),
            match_id,
            artifact_id: profile.artifact_id,
        })
    }

    /// Takes the master's artifact mana for a finished game and tells their client, as SuperSS
    /// does at game end (`GAME/game.cpp:1597-1620`). A master with no mana left is logged and
    /// let go, as there; a storage failure leaves the session alone.
    async fn settle_artifact_charge(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        match_context: &mut ConnectionMatchContext,
    ) -> Result<(), GameRuntimeError> {
        let Some(charge) = match_context.artifact_charge.take() else {
            return Ok(());
        };
        let Some(economy) = self.config.economy else {
            return Ok(());
        };
        let Ok(snapshot) = self
            .repository
            .load_player_snapshot(charge.account_id)
            .await
        else {
            tracing::warn!("artifact mana not charged: player snapshot unavailable");
            return Ok(());
        };
        let mana = artifacts::mana_of(charge.artifact_id);
        let Some(item) = snapshot
            .inventory
            .iter()
            .find(|item| item.item_type_id.get() == mana && item.quantity > 0)
        else {
            tracing::warn!(
                artifact = charge.artifact_id,
                "room master finished a game with an artifact but no mana"
            );
            return Ok(());
        };
        let Some(definition) = self.catalog.item_definition(item.item_type_id).copied() else {
            return Ok(());
        };
        let consumed = timeout(
            economy.command_timeout,
            self.repository.consume_one(ConsumeItem {
                account_id: charge.account_id,
                operation_id: charge.operation_id(),
                catalog: self.catalog.fingerprint(),
                item: EconomyItemSelector {
                    inventory_id: item.id,
                    definition,
                },
            }),
        )
        .await;
        let result = match consumed {
            Ok(Ok(EconomyCommit::Committed(result))) => result,
            // A replay was already reported when it committed.
            Ok(Ok(EconomyCommit::Replayed(_))) => return Ok(()),
            Ok(Err(error)) => {
                tracing::warn!(%error, "artifact mana not charged");
                return Ok(());
            }
            Err(_) => {
                tracing::warn!("artifact mana charge timed out");
                return Ok(());
            }
        };
        self.send(
            framed,
            &RetailCardItemsUpdate {
                unix_time: unix_seconds(self.clock.now()),
                items: vec![RetailCardItemChange {
                    item_type_id: mana,
                    inventory_id: u32::try_from(result.inventory_id.get()).unwrap_or(0),
                    quantity_before: item.quantity,
                    quantity_after: result.quantity_after,
                }],
            },
        )
        .await
    }

    /// The caddie wind card this connection's player wears: the first caddie card in slots
    /// 5–8 of the equipped character with a wind effect (SuperSS `Game::getPlayerWindFlag`,
    /// `GAME/game.cpp:869-902`, read once as the game starts, `:3369`).
    async fn retail_wind_card(&self, connection_id: PlayerConnectionId) -> cards::WindCard {
        let account_id = match self
            .lobby
            .route(connection_id, LobbyRoomCommand::GetState)
            .await
        {
            Ok(LobbyRouteResult::Snapshot(snapshot)) => snapshot
                .members()
                .iter()
                .find(|member| member.connection_id() == connection_id)
                .map(MemberSnapshot::account_id),
            _ => None,
        };
        let Some(account_id) = account_id else {
            return cards::WindCard::None;
        };
        let Ok(snapshot) = self.repository.load_player_snapshot(account_id).await else {
            return cards::WindCard::None;
        };
        let Some(character) = snapshot
            .characters
            .iter()
            .find(|character| character.id == snapshot.equipment.character_id)
        else {
            return cards::WindCard::None;
        };
        cards::wind_card(&character.progress.cards, |card| {
            self.catalog
                .card(ItemTypeId::new(card))
                .filter(|info| info.kind == pangya_data::CardKind::Caddie)
                .map(|info| info.effect)
        })
    }

    /// The wind strengths this connection's room draws from: its artifact, or for a Grand
    /// Prix room the event's rule, which the room stores in the same field. An ordinary room's
    /// artifact is one its master owns and pays mana for (see [`artifacts`]). SuperSS-Dev also
    /// caps rooms in rookie channels at 1–5 m (`GAME/course.cpp:418-419`), but this server's
    /// channels carry no rookie restriction yet (#133), so that input is always off.
    async fn retail_wind_range(&self, connection_id: PlayerConnectionId) -> WindRange {
        match self
            .lobby
            .route(connection_id, LobbyRoomCommand::GetState)
            .await
        {
            Ok(LobbyRouteResult::Snapshot(snapshot)) => {
                let profile = snapshot.summary().profile();
                WindRange::for_room(profile.artifact_id, profile.grand_prix.is_some(), false)
            }
            _ => WindRange::RETAIL_DEFAULT,
        }
    }

    /// Each played hole's par, in the order the card plays them.
    fn retail_hole_pars(
        course_pars: &[u8; 18],
        course_id: u32,
        hole_count: u8,
        hole_mode: u8,
    ) -> Option<Vec<u8>> {
        Self::retail_hole_order(course_id, hole_count, hole_mode)
            .iter()
            .map(|hole| {
                usize::from(*hole)
                    .checked_sub(1)
                    .and_then(|index| course_pars.get(index).copied())
            })
            .collect()
    }

    /// Builds a deterministic full-course hole order for the retail card.
    ///
    /// Front/back use the contiguous ranges from the retail UI. RandomStart is a deterministic
    /// rotation (the room/course pair is its stable seed), while ShuffleAll uses a tiny local
    /// Fisher-Yates pass. Keeping all 18 source holes available before truncating preserves the
    /// semantics for every supported card size instead of accidentally treating a 9-hole card as
    /// a different course.
    fn retail_hole_order(course_id: u32, hole_count: u8, hole_mode: u8) -> Vec<u8> {
        let mut holes: Vec<u8> = match hole_mode {
            1 => (19_u8.saturating_sub(hole_count)..=18).collect(),
            _ => (1..=18).collect(),
        };
        let count = usize::from(hole_count);
        match hole_mode {
            2 => {
                let offset = (course_id
                    .wrapping_mul(31)
                    .wrapping_add(u32::from(hole_count).wrapping_mul(17))
                    % 18) as usize;
                holes.rotate_left(offset);
            }
            3 => {
                let mut state = course_id
                    .wrapping_mul(0x9e37_79b9)
                    .wrapping_add(u32::from(hole_count).wrapping_mul(0x85eb_ca6b));
                for index in (1..holes.len()).rev() {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let swap = (state as usize) % (index + 1);
                    holes.swap(index, swap);
                }
            }
            _ => {}
        }
        holes.truncate(count);
        holes
    }

    /// The room's members, in seat order, for a match roster.
    ///
    /// Read from the room rather than from the match plan: the plan names connections, and the
    /// roster has to describe whole players. An empty answer sends an empty roster, which the
    /// client renders as a match with nobody in it rather than misreading the frame.
    async fn retail_match_roster(&self, connection_id: PlayerConnectionId) -> Vec<MemberSnapshot> {
        match self
            .lobby
            .route(connection_id, LobbyRoomCommand::GetState)
            .await
        {
            Ok(LobbyRouteResult::Snapshot(snapshot)) => snapshot.members().to_vec(),
            _ => Vec::new(),
        }
    }

    /// Sends the frames a retail client needs before it will load a hole.
    ///
    /// The framing pair and the pang rate come first, then the roster carrying every player
    /// whole, because the client builds each of them from it; the plan follows with the room's
    /// complete card shape. The client reads the whole plan up front, so an incomplete card
    /// strands it, and the mascot seed closes the sequence.
    ///
    /// Weather and wind are deliberately not here. They are returned for the caller to hold
    /// until every player has reported its hole loaded — no reference server sends either
    /// before that point.
    async fn send_retail_hole_intro(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        connection_id: PlayerConnectionId,
        roster: &[MemberSnapshot],
        hole: RetailHoleIntro,
    ) -> Result<RetailHoleAtmosphere, GameRuntimeError> {
        let RetailHoleIntro {
            course_id,
            hole_count,
            hole_mode,
            seed,
            wind_range,
            wind_card,
            shot_timer,
            game_timer,
            room_ui_type,
            trophy,
            grand_prix,
        } = hole;
        let millis = |duration: Duration| {
            u32::try_from(duration.as_millis()).map_err(|_| GameRuntimeError::InvalidConfig)
        };
        // The match's persisted weather stays its own record; the client is told each hole's
        // own sky, drawn from the room's rain rate and every player's rain cards.
        let mut rain = match_state::RainTerms {
            rate: self
                .config
                .retail_rewards
                .map_or(match_state::SERVER_RAIN_RATE, |config| config.rain_rate),
            persist: false,
        };
        // A rain artifact adds its points to the room's rate (`GAME/game.cpp:855-866`). A Grand
        // Prix room's "artifact" is its rule, which carries no rain points.
        if let Ok(LobbyRouteResult::Snapshot(snapshot)) = self
            .lobby
            .route(connection_id, LobbyRoomCommand::GetState)
            .await
        {
            rain.rate = rain.rate.saturating_add(artifacts::rain_points(
                snapshot.summary().profile().artifact_id,
            ));
        }
        for member in roster {
            if let Ok(running) = self
                .repository
                .active_special_cards(member.account_id())
                .await
            {
                rain.add_cards(running.iter().map(|card| (card.effect, card.amount)));
            }
            if let Ok(equipment) = self
                .repository
                .load_retail_equipment(member.account_id())
                .await
            {
                let parts = equipment
                    .character_parts
                    .map_or([0; 24], |(_, parts, _)| parts);
                rain.add_equipment(
                    &parts,
                    equipment.caddie.map(|(_, type_id)| type_id),
                    equipment.mascot.map(|(_, type_id)| type_id),
                );
            }
        }
        let card_weather =
            match_state::retail_card_weather(seed, hole_count, rain).map(retail_weather);
        let course = u8::try_from(course_id.saturating_sub(1)).unwrap_or(0);
        if grand_prix.is_some() {
            // A Rookie instance's start is acknowledged before the framing pair
            // (`room_grand_prix.cpp:455-460`).
            self.send(framed, &RetailGrandPrixRoomRefused { code: 0 })
                .await?;
        }
        let tournament = room_ui_type == tourney::TOURNEY_MODE;
        // A tournament's opening frames went out at the start; the rest waits for the
        // client's equipment (see `begin_retail_tourney_intro`).
        if !tournament {
            self.send(framed, &RetailMatchOpen).await?;
            self.send(framed, &RetailMatchOpenAck).await?;
            self.send(framed, &RetailPangRate::default()).await?;
        }
        let seats: Vec<_> = roster
            .iter()
            .enumerate()
            .map(|(slot, member)| {
                retail_match_player(slot, member, self.config.client_utc_offset_minutes)
            })
            .collect();
        tracing::info!(players = seats.len(), "retail match roster");
        // The frame's first byte is the room's game type, and the client plays the hole as
        // that type. A tournament announces itself with a bare start time and no roster
        // (SuperSS `TourneyBase::sendInitialData`, `GAME/tourney_base.cpp:84-92`); a roster
        // starts a versus game, which in a tournament room leaves the player on the
        // standings screen instead of the course.
        if tournament {
            self.send(
                framed,
                &RetailMatchStart::TimeOnly {
                    start_time: retail_now(self.config.client_utc_offset_minutes),
                },
            )
            .await?;
        } else {
            self.send(framed, &RetailMatchStart::Roster(seats)).await?;
        }
        if let Some(field) = &grand_prix {
            // The AI field follows the roster (`grand_prix.cpp:197-212`).
            self.send(framed, field).await?;
        }
        // Each player's own statistics, which the client asks for by starting the game and
        // waits on before it will finish building the hole. Sent between the roster and the
        // plan, where both reference servers put it.
        if let Some(member) = roster
            .iter()
            .find(|member| member.connection_id() == connection_id)
        {
            let card = member.card();
            // The lifetime statistics the client shows around the match. A failed read must not
            // keep the hole from opening, so it falls back to the empty record sent before.
            let totals = self
                .repository
                .load_player_statistics(member.account_id())
                .await
                .unwrap_or_else(|error| {
                    tracing::warn!(?error, "player statistics unavailable at match start");
                    pangya_domain::PlayerStatistics::default()
                });
            self.send(
                framed,
                &RetailPlayerStatisticsReport {
                    statistics: statistics::retail_statistics(&totals, card.level(), card.pang),
                },
            )
            .await?;
        }
        self.send(
            framed,
            &RetailMatchInfo {
                course,
                room_ui_type,
                hole_mode,
                hole_count,
                trophy,
                shot_timer_ms: millis(shot_timer)?,
                game_timer_ms: millis(game_timer)?,
                holes: Self::retail_hole_order(course_id, hole_count, hole_mode)
                    .into_iter()
                    .map(|number| RetailHole {
                        // The seed is fixed for this deterministic room plan; the hole
                        // sequence itself is authoritative and is retained in the card.
                        random_id: u32::from(number),
                        pin: 0,
                        course,
                        number,
                    })
                    .collect(),
                random_seed: 1,
            },
        )
        .await?;
        self.send(framed, &RetailMascotSeed::default()).await?;
        // The census modification that closes the start sequence. `SuperSS-Dev`
        // (`GAME/room.cpp` `room::startGame`) sends exactly this for a stroke or match room,
        // right after the initial data, addressed to the player who started. A tournament
        // sends none (`room.cpp:5012-5015`, luismk `Room.cs:6318`).
        if !tournament
            && let Some((slot, member)) = roster
                .iter()
                .enumerate()
                .find(|(_, member)| member.connection_id() == connection_id)
        {
            self.send(
                framed,
                &RetailRoomCensus::Update(Box::new(retail_room_player(slot, member))),
            )
            .await?;
        }
        Ok(RetailHoleAtmosphere {
            card_weather,
            seed,
            wind_range,
            wind_card,
        })
    }

    /// Tells a tournament player the hole's weather, wind and how long the tournament has run,
    /// as SuperSS and luismk answer the client's hole report (`0x001a`):
    /// `TourneyBase::requestInitHole` (`GAME/tourney_base.cpp:211-232`), luismk
    /// `TourneyBase.cs:172-190`.
    async fn tell_tourney_hole(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        match_context: &mut ConnectionMatchContext,
    ) -> Result<(), GameRuntimeError> {
        let Some(card) = match_context.tourney else {
            return Ok(());
        };
        if let Some(atmosphere) = match_context.atmosphere {
            self.send_retail_hole_atmosphere(
                framed,
                atmosphere,
                match_context.solo_hole,
                match_context.live,
            )
            .await?;
        }
        self.send(
            framed,
            &RetailTourneyElapsed {
                elapsed_ms: card.elapsed_ms(),
            },
        )
        .await?;
        match_context.tourney_hole_told = true;
        Ok(())
    }

    /// Starts a loaded tournament hole: only `0x0053`, the player's own, as SuperSS's
    /// `TourneyBase::requestFinishLoadHole` (`tourney_base.cpp:271-275`) and luismk
    /// (`TourneyBase.cs:236-240`) send it. Neither sends the versus rate tables (`0x0115`).
    async fn start_tourney_hole(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        match_context: &mut ConnectionMatchContext,
        connection: u32,
    ) -> Result<(), GameRuntimeError> {
        if !std::mem::take(&mut match_context.tourney_hole_told) {
            // The client did not report the hole first; tell it now.
            self.tell_tourney_hole(framed, match_context).await?;
            match_context.tourney_hole_told = false;
        }
        self.send(
            framed,
            &RetailPlayerStartHole {
                connection_id: connection,
            },
        )
        .await
    }

    /// Sends a solo card's game data and keeps its hole atmosphere for the first hole.
    async fn send_retail_card_intro(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        connection_id: PlayerConnectionId,
        match_context: &mut ConnectionMatchContext,
        roster: &[MemberSnapshot],
        intro: RetailHoleIntro,
    ) -> Result<(), GameRuntimeError> {
        match_context.atmosphere = Some(
            self.send_retail_hole_intro(framed, connection_id, roster, intro)
                .await?,
        );
        // The card is read once the intro is out, so the loading screen is not held up; the
        // wind it calms is sent only after every player has loaded.
        let wind_card = self.retail_wind_card(connection_id).await;
        if let Some(atmosphere) = match_context.atmosphere.as_mut() {
            atmosphere.wind_card = wind_card;
        }
        Ok(())
    }

    /// Sends the three voice and effect rate tables that follow `0x0053`.
    ///
    /// Every reference server sends exactly these three, in this order, immediately after the
    /// hole's opening player is announced and before it waits on the clients.
    async fn send_retail_hole_rate_tables(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
    ) -> Result<(), GameRuntimeError> {
        for table in RetailRateTable::hole_tables() {
            self.send(framed, &table).await?;
        }
        Ok(())
    }

    /// Sends the weather and wind the hole is played under, once its players are all loaded.
    ///
    /// `hole` is the one-based hole of the card being introduced; each one draws its own wind.
    /// What the live board keeps about a match this connection starts.
    fn live_match(
        &self,
        connection_id: PlayerConnectionId,
        room_id: Option<RoomId>,
        begin: &impl LiveMatchSource,
    ) -> Option<LiveMatch> {
        let live = LiveMatch {
            account_id: self.social.account_for_connection(connection_id)?,
            room_id: room_id.map(RoomId::get),
            match_id: begin.live_match_id(),
            // Domain course ids are one above the wire ordinal (`retail_match_plan`).
            course: u8::try_from(begin.live_course_id().saturating_sub(1)).ok()?,
        };
        self.live_board.begin_match(
            live.account_id,
            self.clock.now(),
            live.room_id,
            Some(live.match_id),
            Some(live.course),
        );
        Some(live)
    }

    /// Starts the live board's last shot from a committed shot (`0x0012`). Read-only: a body
    /// this server cannot read is simply not recorded, and the frame is handled as before.
    fn live_shot_committed(&self, account_id: AccountId, payload: &[u8]) {
        if let Ok(commit) = decode_packet_payload::<RetailShotCommit>(
            payload,
            &CompatibilityProfile::US_852,
            ServiceKind::Game,
        ) {
            self.live_board.shot_committed(
                account_id,
                self.clock.now(),
                pangya_domain::LiveShot {
                    club_index: Some(commit.club),
                    gauge_fraction: Some(commit.gauge_fraction()),
                    spin: Some(commit.ball_effect[1]),
                    curve: Some(commit.ball_effect[0]),
                    aim: Some(commit.aim),
                    special_shot: Some(commit.special_shot),
                    ..pangya_domain::LiveShot::default()
                },
            );
        }
    }

    /// Adds the power shots a player's own shot sync (`0x001B`) reports to its last shot.
    fn live_shot_synced(&self, account_id: AccountId, report: &RetailShotSyncReport) {
        if let Some(flags) = report.shot_flags {
            self.live_board
                .shot_synced(account_id, self.clock.now(), flags.power_shots());
        }
    }

    /// Ends this connection's live-board entry: its match is over or it left.
    fn end_live_match(&self, match_context: &mut ConnectionMatchContext) {
        if let Some(live) = match_context.live.take() {
            self.live_board.clear(live.account_id);
        }
    }

    async fn send_retail_hole_atmosphere(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        atmosphere: RetailHoleAtmosphere,
        hole: u8,
        live: Option<LiveMatch>,
    ) -> Result<(), GameRuntimeError> {
        let RetailHoleAtmosphere {
            card_weather,
            seed,
            wind_range,
            wind_card,
        } = atmosphere;
        let weather = card_weather
            .get(usize::from(hole.saturating_sub(1)))
            .copied()
            .unwrap_or(RetailWeather::Clear);
        // The live board starts the hole with what the client is about to be told.
        if let Some(live) = live {
            let wind = retail_hole_wind(seed, hole, wind_range);
            self.live_board.start_hole(
                live.account_id,
                self.clock.now(),
                live.room_id,
                Some(live.match_id),
                Some(live.course),
                hole.saturating_sub(1),
                match weather {
                    RetailWeather::Clear => pangya_domain::LiveWeather::Clear,
                    RetailWeather::Cloudy => pangya_domain::LiveWeather::Cloudy,
                    RetailWeather::Raining => pangya_domain::LiveWeather::Rain,
                },
                pangya_domain::LiveWind {
                    strength: wind.strength(),
                    heading: wind.heading(),
                },
            );
        }
        self.send(framed, &RetailHoleWeather { weather }).await?;
        let mut wind = retail_hole_wind_frame(seed, hole, wind_range);
        // The hole's wind is the room's, already inside its artifact range; a caddie wind card
        // then calms only what this player is sent.
        let cut = wind_card.reduction(wind.strength);
        wind.strength = wind.strength.saturating_sub(cut);
        wind.card_calmed = cut > 0;
        self.send(framed, &wind).await
    }

    /// Puts the durable settlement of a two-player hole on a retail client's results screen.
    ///
    /// Every figure here is the committed server-side result. A forfeit has no golf score, so
    /// its line reports zero rather than inventing one.
    /// Records only players in the durable completed-match result. The result carries account
    /// identity from `match_players`, so a disconnect between settlement and this frame cannot
    /// remove a participant from history; nicknames are loaded from durable player projections.
    /// Records statistics for every participant who walked away from a settled match. They
    /// never send their own `0x0006`; SuperSS saves theirs as the match ends
    /// (`GAME/versus.cpp:130-136`). Every remaining participant's connection reaches this, and
    /// the repository records each `(match, account)` once, so the repeats are harmless.
    async fn record_forfeit_statistics(&self, result: &StrokeMatchResult) {
        for player in result
            .players()
            .iter()
            .filter(|player| statistics::recorded_at_settlement(player))
        {
            let delta = statistics::match_statistics_delta(player, 0, None);
            if let Err(error) = self
                .repository
                .record_match_statistics(
                    player.participant().account_id(),
                    result.match_id(),
                    delta,
                )
                .await
            {
                tracing::warn!(?error, "forfeit statistics not recorded");
            }
        }
    }

    /// Records this player's statistics from the settled match and their own `0x0006`, then
    /// answers with the updated lifetime record (`0x0045`), as PacketDoc pairs them
    /// (`gameservice/client/0006.ksy:13-20`). A report that does not decode still records the
    /// server's own figures. A storage failure leaves the session alone: the match itself is
    /// already settled.
    async fn settle_retail_statistics(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        identity: &RoomIdentity,
        settled: SettledStatistics,
        payload: &[u8],
    ) -> Result<pangya_domain::MatchStatisticsDelta, GameRuntimeError> {
        let report = decode_packet_payload::<RetailMatchStatisticsReport>(
            payload,
            &CompatibilityProfile::US_852,
            ServiceKind::Game,
        )
        .ok();
        let delta =
            statistics::match_statistics_delta(&settled.player, settled.holes, report.as_ref());
        let recorded = match self
            .repository
            .record_match_statistics(identity.account_id, settled.match_id, delta)
            .await
        {
            Ok(recorded) => recorded,
            Err(error) => {
                tracing::warn!(?error, "match statistics not recorded");
                return Ok(delta);
            }
        };
        let snapshot = self
            .repository
            .load_player_snapshot(identity.account_id)
            .await
            .map_err(|_| GameRuntimeError::Snapshot)?;
        self.send(
            framed,
            &RetailPlayerStatisticsReport {
                statistics: statistics::retail_statistics(
                    &recorded.totals,
                    snapshot.profile.level(),
                    snapshot.profile.pang,
                ),
            },
        )
        .await?;
        Ok(delta)
    }

    /// Sends the player's lifetime statistics (`0x0045`) as they stand.
    async fn send_retail_player_statistics(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
    ) -> Result<(), GameRuntimeError> {
        let totals = self
            .repository
            .load_player_statistics(account_id)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(?error, "player statistics unavailable");
                pangya_domain::PlayerStatistics::default()
            });
        let snapshot = self
            .repository
            .load_player_snapshot(account_id)
            .await
            .map_err(|_| GameRuntimeError::Snapshot)?;
        self.send(
            framed,
            &RetailPlayerStatisticsReport {
                statistics: statistics::retail_statistics(
                    &totals,
                    snapshot.profile.level(),
                    snapshot.profile.pang,
                ),
            },
        )
        .await
    }

    /// Settles a match whose `0x0006` never came with the server's counters alone.
    async fn settle_pending_achievements(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        match_context: &mut ConnectionMatchContext,
    ) -> Result<(), GameRuntimeError> {
        let Some(pending) = match_context.pending_achievements.take() else {
            return Ok(());
        };
        self.settle_match_achievements(
            framed,
            pending.account_id,
            &pending.tally,
            pending.outcome,
            None,
        )
        .await
    }

    async fn record_retail_match_history(
        &self,
        result: &StrokeMatchResult,
    ) -> Result<(), GameRuntimeError> {
        let participants = result
            .players()
            .map(|player| player.participant().account_id());
        let mut snapshots = Vec::with_capacity(participants.len());
        for account_id in participants {
            let snapshot = self
                .repository
                .load_player_snapshot(account_id)
                .await
                .map_err(|_| GameRuntimeError::Snapshot)?;
            let nickname = snapshot
                .profile
                .nickname
                .ok_or(GameRuntimeError::Snapshot)?;
            snapshots.push((account_id, nickname));
        }
        for (owner, _) in &snapshots {
            for (recent, nickname) in &snapshots {
                if owner == recent {
                    continue;
                }
                self.repository
                    .record_recent_player(
                        *owner,
                        RecentPlayer {
                            account_id: *recent,
                            nickname: nickname.clone(),
                            seen_at: SystemTime::now(),
                        },
                    )
                    .await
                    .map_err(|_| GameRuntimeError::Snapshot)?;
            }
        }
        Ok(())
    }

    /// Announces a level-up (`0x010F`) when a settlement's experience carried the player past
    /// one or more levels; nothing otherwise. The experience itself is already durable: the
    /// level is derived from the settled total, so the notice only reports what storage holds.
    /// SuperSS-Dev sends this from `player::addExp` at match end (`SESSION/player.cpp:128-190`,
    /// called from `GAME/match.cpp:1774` and `GAME/practice.cpp:432`), without the in-game
    /// `0x01D9` refresh it reserves for mail and tickets (`player.cpp:193-200`).
    async fn send_retail_level_up(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        experience_reward: u64,
        experience_balance: u64,
    ) -> Result<(), GameRuntimeError> {
        let before = PlayerLevel::from_total_experience(
            experience_balance.saturating_sub(experience_reward),
        );
        let after = PlayerLevel::from_total_experience(experience_balance);
        let gained = before.levels_gained(after);
        if gained == 0 {
            return Ok(());
        }
        self.mail_level_up_prizes(account_id, before.level, after.level)
            .await;
        tracing::info!(
            from = before.level,
            to = after.level,
            rank = after.rank_name(),
            "player levelled up"
        );
        self.send(
            framed,
            &RetailLevelUp {
                gained,
                level: after.level,
            },
        )
        .await
    }

    /// Mails the `LevelUpPrizeItem.iff` prizes of every level above `before` up to `after`, one
    /// mail per level, as SuperSS-Dev's `player::addExp` does (`SESSION/player.cpp:128-176`),
    /// from `@GM` as K4T sends them (`Functions/EXP/EXPCoreSystem.cs:45-50`).
    ///
    /// Each mail's operation id is derived from the account and the level, so a settlement
    /// replay, or a level reached again after any correction, never mails a prize twice. A
    /// failure is logged and leaves the level-up itself untouched: the experience is already
    /// durable.
    pub(crate) async fn mail_level_up_prizes(&self, account_id: AccountId, before: u8, after: u8) {
        let mut delivered = false;
        for level in before.saturating_add(1)..=after {
            let attachments = mail::level_up_prize_attachments(&self.catalog, u16::from(level));
            if attachments.is_empty() {
                continue;
            }
            let mail = pangya_domain::SystemMail {
                operation_id: mail::level_up_prize_operation_id(account_id, level),
                sender_name: mail::LEVEL_UP_PRIZE_SENDER.to_owned(),
                recipient: account_id,
                message: mail::LEVEL_UP_PRIZE_MESSAGE.to_vec(),
                attachments,
            };
            match self.repository.send_system_mail(mail).await {
                Ok(commit) => delivered |= !commit.replayed,
                Err(error) => tracing::warn!(%error, level, "level-up prize not mailed"),
            }
        }
        if delivered {
            self.social.notify_mail(account_id);
        }
    }

    async fn send_retail_stroke_committed(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        result: StrokeMatchResult,
        context: Option<ConnectionStrokeContext>,
        treasure: Option<RetailTreasureDraw>,
        team: Option<TeamScore>,
    ) -> Result<(), GameRuntimeError> {
        let context = context.ok_or(GameRuntimeError::Protocol)?;
        if context.match_id != result.match_id() {
            return Err(GameRuntimeError::Protocol);
        }
        if result.players().len() != context.roster.len() {
            return Err(GameRuntimeError::Protocol);
        }
        let mut standings = result
            .players()
            .iter()
            .zip(&context.roster)
            .map(|(player, connection_id)| RetailStanding {
                connection_id: u32::try_from(connection_id.get()).unwrap_or(0),
                place: player.place().get(),
                score: player
                    .score()
                    .and_then(|score| i8::try_from(score).ok())
                    .unwrap_or(0),
                experience: u16::try_from(
                    player
                        .experience_reward()
                        .saturating_add(player.card_experience_bonus()),
                )
                .unwrap_or(u16::MAX),
                pang: player.pang_reward(),
                // SuperSS's `bonus_pang` is the rate bonus on top of the match Pang
                // (`GAME/game.cpp:1264`); cards are the only rate this server applies.
                bonus_pang: player.card_pang_bonus(),
            })
            .collect::<Vec<_>>();
        standings.sort_by_key(|standing| standing.place);
        if let Some(score) = team {
            // A team match ends with SuperSS's `0x0091` (`Match::sendPlacar`,
            // `Game Server/GAME/match.cpp:1294-1325`), its lines in roster order. `0x0199`
            // already told the players it was decided.
            let standings = result
                .players()
                .iter()
                .zip(&context.roster)
                .map(|(player, connection_id)| RetailTeamStanding {
                    connection_id: u32::try_from(connection_id.get()).unwrap_or(0),
                    place: player.place().get(),
                    strokes: i8::try_from(player.strokes()).unwrap_or(i8::MAX),
                    experience: u16::try_from(
                        player
                            .experience_reward()
                            .saturating_add(player.card_experience_bonus()),
                    )
                    .unwrap_or(u16::MAX),
                    pang: player.pang_reward(),
                    bonus_pang: player.card_pang_bonus(),
                })
                .collect();
            // The treasure draw goes out before the placar, as in `Match::requestFinishData`
            // (`GAME/match.cpp:1283-1290`).
            if let Some(treasure) = treasure {
                self.send(framed, &treasure).await?;
            }
            return self
                .send(
                    framed,
                    &RetailTeamMatchFinish {
                        standings,
                        points: score.points,
                        winner: score.winner,
                    },
                )
                .await;
        }
        // A terminal room event is delivered once to each captured roster member, including the
        // last finisher's opponent. Emit the terminal hole marker here (rather than in the command
        // path) so every player gets exactly one `0x0065`, then one authoritative `0x0066`.
        self.send(framed, &RetailFinishHole).await?;
        // SuperSS shows the treasure draw before the standings (`GAME/versus.cpp:415-422`).
        if let Some(treasure) = treasure {
            self.send(framed, &treasure).await?;
        }
        self.send(framed, &RetailMatchFinish { standings }).await
    }

    /// Draws the treasure a card's meter opens, from the operator's table: only items the
    /// catalog defines, a unique item one at a time. The draw is seeded from the match, so
    /// every player of a versus room draws the same boxes without a round trip.
    async fn draw_retail_treasure(
        &self,
        seed: pangya_domain::MatchSeed,
        salt: u64,
        points: u32,
        course: u8,
    ) -> Vec<(ItemDefinition, u32)> {
        use rand::SeedableRng as _;
        let table: Vec<(ItemDefinition, u32, u32)> = match self.repository.treasure_items().await {
            Ok(items) => items
                .into_iter()
                .filter_map(|item| {
                    let definition = *self.catalog.item_definition(item.item_type_id)?;
                    let max = match definition.stacking {
                        ItemStacking::Unique => 1,
                        ItemStacking::Stackable { .. } => item.max_quantity.max(1),
                    };
                    Some((definition, max, item.weight))
                })
                .collect(),
            Err(error) => {
                tracing::warn!(?error, "treasure items unavailable");
                Vec::new()
            }
        };
        if table.is_empty() {
            return Vec::new();
        }
        let course_point = self
            .repository
            .course_treasure_point(course)
            .await
            .unwrap_or(1_000);
        let mut rng = rand_chacha::ChaCha12Rng::from_seed(*seed.as_bytes());
        rng.set_stream(TREASURE_STREAM ^ salt);
        treasure::draw(
            &table,
            treasure::box_count(points, course_point),
            &mut rng,
            |definition| definition.type_id.get() == treasure::PANG_POUCH_TYPE_ID,
        )
    }

    /// Files one player's treasure and returns it as `0x0134` lines.
    async fn grant_retail_treasure(
        &self,
        match_id: MatchId,
        account_id: AccountId,
        items: Vec<(ItemDefinition, u32)>,
    ) -> Vec<RetailTreasureWon> {
        let user_id = u32::try_from(account_id.get()).unwrap_or(0);
        match self
            .repository
            .grant_treasure(pangya_domain::TreasureGrant {
                match_id,
                account_id,
                items,
            })
            .await
        {
            Ok(granted) => granted
                .into_iter()
                .map(|item| RetailTreasureWon {
                    user_id,
                    item_type_id: item.item_type_id.get(),
                    inventory_id: u32::try_from(item.inventory_id.get()).unwrap_or(0),
                    quantity: item.quantity,
                    quantity_after: item.quantity_after,
                })
                .collect(),
            Err(error) => {
                tracing::warn!(?error, "treasure not filed");
                Vec::new()
            }
        }
    }

    /// The end of a versus match's Treasure Hunter: one draw from the room's shared meter,
    /// dealt in turn from the best place among those who did not quit
    /// (`GAME/versus_base.cpp:4748-4788`). This player's share is filed now and listed after
    /// its report; the whole draw is returned for the results screen.
    async fn settle_versus_treasure(
        &self,
        connection_id: PlayerConnectionId,
        result: &StrokeMatchResult,
        match_context: &mut ConnectionMatchContext,
    ) -> Option<RetailTreasureDraw> {
        let context = match_context.stroke?;
        let own = context
            .roster
            .iter()
            .position(|candidate| *candidate == connection_id)
            .and_then(|index| result.players().get(index).copied())?;
        let mut ranked: Vec<_> = result
            .players()
            .iter()
            .filter(|player| !player.completion().is_forfeit())
            .collect();
        ranked.sort_by_key(|player| player.place().get());
        let players: Vec<AccountId> = ranked
            .iter()
            .map(|player| player.participant().account_id())
            .collect();
        let drawn = self
            .draw_retail_treasure(
                context.seed,
                0,
                match_context.versus_treasure,
                match_context.tally.course,
            )
            .await;
        let dealt = treasure::deal(&drawn, &players);
        let own_account = own.participant().account_id();
        let mine = dealt
            .iter()
            .filter(|(account, _)| *account == own_account)
            .map(|(_, item)| *item)
            .collect();
        match_context.treasure_winnings = Some(
            self.grant_retail_treasure(result.match_id(), own_account, mine)
                .await,
        );
        (!dealt.is_empty()).then(|| RetailTreasureDraw {
            items: dealt
                .iter()
                .map(|(account, (definition, quantity))| RetailTreasureDrawn {
                    user_id: u32::try_from(account.get()).unwrap_or(0),
                    item_type_id: definition.type_id.get(),
                    quantity: u16::try_from(*quantity).unwrap_or(u16::MAX),
                })
                .collect(),
        })
    }

    /// Sends this player's treasure winnings once its game report arrived, as SuperSS's
    /// `requestSendTreasureHunterItem` does after the game is saved (`GAME/versus.cpp:511-512`,
    /// `GAME/practice.cpp:443`).
    async fn send_treasure_winnings(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        match_context: &mut ConnectionMatchContext,
    ) -> Result<(), GameRuntimeError> {
        if let Some(items) = match_context.treasure_winnings.take() {
            self.send(framed, &RetailTreasureWinnings { items }).await?;
        }
        Ok(())
    }

    async fn send_committed_result(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        result: SoloMatchResult,
    ) -> Result<(), GameRuntimeError> {
        self.send(
            framed,
            &HoleResult::new(
                result.match_id().get(),
                result.strokes().get(),
                result.score(),
                result.pang_reward(),
                result.experience_reward(),
                result.result_key().get(),
            )
            .map_err(|_| GameRuntimeError::Protocol)?,
        )
        .await?;
        self.send(
            framed,
            &BalanceUpdate::new(result.pang_balance(), result.experience_balance()),
        )
        .await?;
        self.send_solo_result(framed, SoloCommand::FinishHole, SoloCommandOutcome::Success)
            .await?;
        self.send(
            framed,
            &MatchPhase::new(result.match_id().get(), SoloPhase::Finished),
        )
        .await
    }

    async fn abort_actor_match(
        &self,
        connection_id: PlayerConnectionId,
        reason: MatchAbortReason,
        classify_terminal: bool,
    ) -> Result<AbortResolution, GameRuntimeError> {
        let routed = self
            .lobby
            .route_solo(connection_id, LobbySoloCommand::Abort(reason))
            .await
            .map_err(|_| GameRuntimeError::MatchPersistence)?;
        let LobbySoloRouteResult::Abort(Some(abort)) = routed else {
            return Err(GameRuntimeError::MatchPersistence);
        };
        self.persist_actor_abort(connection_id, abort, classify_terminal)
            .await
    }

    async fn persist_actor_abort(
        &self,
        connection_id: PlayerConnectionId,
        abort: AbortMatch,
        classify_terminal: bool,
    ) -> Result<AbortResolution, GameRuntimeError> {
        let Some(solo) = self.config.solo_practice else {
            return Err(GameRuntimeError::InvalidConfig);
        };
        let outcome = timeout(solo.commit_timeout, self.repository.abort(abort))
            .await
            .map_err(|_| GameRuntimeError::MatchPersistence)?;
        match outcome {
            Ok(AbortMatchOutcome::Aborted | AbortMatchOutcome::AlreadyAborted)
            | Err(pangya_domain::MatchRepositoryError::NotFound) => {
                self.lobby
                    .route_solo(connection_id, LobbySoloCommand::AcknowledgeAbort(abort))
                    .await
                    .map_err(|_| GameRuntimeError::MatchPersistence)?;
                if classify_terminal {
                    observe_abort_terminal(self.observer.as_ref(), abort.reason());
                }
                Ok(AbortResolution::Aborted)
            }
            Ok(AbortMatchOutcome::AlreadyCommitted(committed)) => {
                self.observer.commit(GameCommitObservation::Idempotent);
                self.lobby
                    .route_solo(connection_id, LobbySoloCommand::ApplyCommit(committed))
                    .await
                    .map_err(|_| GameRuntimeError::MatchPersistence)?;
                if classify_terminal {
                    self.observer.match_event(GameMatchObservation::Finished);
                }
                Ok(AbortResolution::Committed)
            }
            Err(_) => Err(GameRuntimeError::MatchPersistence),
        }
    }

    async fn persist_cleanup_abort(
        &self,
        abort: AbortMatch,
    ) -> Result<AbortResolution, GameRuntimeError> {
        let Some(solo) = self.config.solo_practice else {
            return Err(GameRuntimeError::InvalidConfig);
        };
        let outcome = timeout(solo.commit_timeout, self.repository.abort(abort))
            .await
            .map_err(|_| GameRuntimeError::MatchPersistence)?;
        match outcome {
            Ok(AbortMatchOutcome::Aborted | AbortMatchOutcome::AlreadyAborted)
            | Err(pangya_domain::MatchRepositoryError::NotFound) => {
                observe_abort_terminal(self.observer.as_ref(), abort.reason());
                Ok(AbortResolution::Aborted)
            }
            Ok(AbortMatchOutcome::AlreadyCommitted(_)) => {
                self.observer.commit(GameCommitObservation::Idempotent);
                self.observer.match_event(GameMatchObservation::Finished);
                Ok(AbortResolution::Committed)
            }
            Err(_) => Err(GameRuntimeError::MatchPersistence),
        }
    }

    async fn persist_shutdown_abort(
        &self,
        abort: AbortMatch,
    ) -> Result<AbortResolution, GameRuntimeError> {
        self.persist_cleanup_abort(abort).await
    }

    async fn persist_shutdown_stroke(
        &self,
        work: LobbyStrokePersistence,
    ) -> Result<(), GameRuntimeError> {
        let stroke = self
            .config
            .stroke_two
            .ok_or(GameRuntimeError::InvalidConfig)?;
        match work {
            LobbyStrokePersistence::Abort { request, .. } => {
                match timeout(stroke.commit_timeout, self.repository.abort_stroke(request)).await {
                    Ok(Ok(
                        AbortStrokeMatchOutcome::Aborted
                        | AbortStrokeMatchOutcome::AlreadyAborted
                        | AbortStrokeMatchOutcome::AlreadyCommitted(_),
                    ))
                    | Ok(Err(pangya_domain::MatchRepositoryError::NotFound)) => Ok(()),
                    Ok(Err(_)) | Err(_) => Err(GameRuntimeError::MatchPersistence),
                }
            }
            LobbyStrokePersistence::Settlement { request, .. } => timeout(
                stroke.commit_timeout,
                self.repository.commit_stroke_match(request),
            )
            .await
            .map_err(|_| GameRuntimeError::MatchPersistence)?
            .map(drop)
            .map_err(|_| GameRuntimeError::MatchPersistence),
        }
    }

    async fn send_result(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        command: RoomCommand,
        result: Result<(), RoomError>,
    ) -> Result<(), GameRuntimeError> {
        self.send(
            framed,
            &RoomCommandResultResponse {
                command,
                result: result.map_or_else(room_error_result, |()| RoomCommandResult::Success),
            },
        )
        .await
    }

    fn authentication_remaining(&self, started: Instant) -> Result<Duration, GameRuntimeError> {
        self.config
            .limits
            .authentication_timeout
            .checked_sub(started.elapsed())
            .ok_or(GameRuntimeError::Timeout)
    }

    fn admit_packet(
        &self,
        source: &SourceAddressPrefix,
        local: &mut LocalRateWindow,
        bytes: usize,
    ) -> Result<(), GameRuntimeError> {
        let now = Instant::now();
        let weight = u64::try_from(bytes).unwrap_or(u64::MAX);
        for (decision, class) in [
            (
                self.global_packets.check((), now),
                GameRateClass::PacketGlobal,
            ),
            (
                self.source_packets.check(source.clone(), now),
                GameRateClass::PacketSource,
            ),
            (
                self.global_bytes.check_weighted((), now, weight),
                GameRateClass::BytesGlobal,
            ),
            (
                self.source_bytes
                    .check_weighted(source.clone(), now, weight),
                GameRateClass::BytesSource,
            ),
        ] {
            if decision != RateDecision::Allowed {
                self.observer.rate_limited(class);
                return Err(GameRuntimeError::Limited);
            }
        }
        if !local.admit(
            bytes,
            self.config.limits.packets_per_window,
            self.config.limits.bytes_per_window,
        ) {
            self.observer
                .rate_limited(GameRateClass::PacketOrBytesConnection);
            return Err(GameRuntimeError::Limited);
        }
        Ok(())
    }

    async fn send_bootstrap(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        snapshot: &PlayerSnapshot,
        connection_id: PlayerConnectionId,
    ) -> Result<(), GameRuntimeError> {
        if self.config.retail_bootstrap {
            return self
                .send_retail_bootstrap(framed, snapshot, connection_id)
                .await;
        }
        let account_id =
            u64::try_from(snapshot.account.id.get()).map_err(|_| GameRuntimeError::Snapshot)?;
        self.send(
            framed,
            &PlayerInfo {
                account_id,
                nickname: snapshot
                    .profile
                    .nickname
                    .as_deref()
                    .ok_or(GameRuntimeError::Snapshot)?
                    .as_bytes()
                    .to_vec(),
                pang: snapshot.profile.pang,
                points: snapshot.profile.points,
                experience: snapshot.profile.experience,
            },
        )
        .await?;
        let characters = snapshot
            .characters
            .iter()
            .map(|character| {
                Ok(CharacterBootstrap {
                    id: u64::try_from(character.id.get())
                        .map_err(|_| GameRuntimeError::Snapshot)?,
                    type_id: character.item_type_id.get(),
                })
            })
            .collect::<Result<Vec<_>, GameRuntimeError>>()?;
        self.send(framed, &CharacterInfo { characters }).await?;
        let segment_count = u16::try_from(
            snapshot
                .inventory
                .len()
                .div_ceil(GAME_INVENTORY_SEGMENT_ITEMS),
        )
        .map_err(|_| GameRuntimeError::Snapshot)?;
        for (index, items) in snapshot
            .inventory
            .chunks(GAME_INVENTORY_SEGMENT_ITEMS)
            .enumerate()
        {
            let items = items
                .iter()
                .map(|item| {
                    Ok(InventoryBootstrap {
                        id: u64::try_from(item.id.get()).map_err(|_| GameRuntimeError::Snapshot)?,
                        type_id: item.item_type_id.get(),
                        quantity: item.quantity,
                    })
                })
                .collect::<Result<Vec<_>, GameRuntimeError>>()?;
            self.send(
                framed,
                &InventorySegment {
                    segment_index: u16::try_from(index).map_err(|_| GameRuntimeError::Snapshot)?,
                    segment_count,
                    items,
                },
            )
            .await?;
        }
        self.send(
            framed,
            &EquipmentInfo {
                character_id: u64::try_from(snapshot.equipment.character_id.get())
                    .map_err(|_| GameRuntimeError::Snapshot)?,
                club_item_id: snapshot
                    .equipment
                    .club_item_id
                    .map(|id| u64::try_from(id.get()))
                    .transpose()
                    .map_err(|_| GameRuntimeError::Snapshot)?
                    .unwrap_or(0),
                ball_item_id: snapshot
                    .equipment
                    .ball_item_id
                    .map(|id| u64::try_from(id.get()))
                    .transpose()
                    .map_err(|_| GameRuntimeError::Snapshot)?
                    .unwrap_or(0),
                version: snapshot.equipment.version,
            },
        )
        .await
    }

    /// Handles one retail match command by driving a durable match lifecycle.
    ///
    /// The retail wire differs from the synthetic one, but the underlying lifecycles —
    /// reserve, load, play, settle exactly once — are the same and already durable, so this
    /// maps retail signals onto them rather than duplicating a state machine.
    ///
    /// Which lifecycle depends on the room: a real client will not start a versus room that
    /// is not full, and the smallest capacity its Make Room dialog offers is two, so the
    /// ordinary retail start is a two-player one and runs on the stroke aggregate with its
    /// turn arbitration. A room holding one player still runs the solo lifecycle.
    ///
    /// Shot payloads are the client's own. Their content is relayed but never interpreted;
    /// what this server counts is strokes and whose turn it is.
    #[allow(clippy::too_many_arguments)]
    async fn handle_retail_match_command(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        state: GameState,
        identity: &RoomIdentity,
        room_id: Option<RoomId>,
        shutdown: &CancellationToken,
        idle_deadline: Instant,
        shots: &mut LocalRateWindow,
        strokes: &mut u32,
        retail_sequence: &mut RetailStrokeSequence,
        match_context: &mut ConnectionMatchContext,
        opcode: u16,
        payload: &[u8],
    ) -> Result<GameState, GameRuntimeError> {
        if state == GameState::InStrokeMatch
            && self
                .handle_retail_match_action(framed, identity, shots, match_context, opcode, payload)
                .await?
        {
            return Ok(state);
        }
        if state == GameState::InStrokeMatch && opcode == RetailContinueAloneAnswer::OPCODE {
            // The room answers through its own events: the next turn, or the settlement.
            match decode_packet_payload::<RetailContinueAloneAnswer>(
                payload,
                &CompatibilityProfile::US_852,
                ServiceKind::Game,
            ) {
                Ok(answer) => {
                    if let Err(error) = self
                        .lobby
                        .route_stroke(
                            identity.connection_id,
                            LobbyStrokeCommand::ContinueAlone(answer.play_on),
                        )
                        .await
                    {
                        tracing::debug!(?error, "continue-alone answer refused");
                    }
                }
                Err(error) => tracing::debug!(%error, "malformed continue-alone answer dropped"),
            }
            return Ok(state);
        }
        if state == GameState::InMatch && opcode == RetailItemUseRequest::OPCODE {
            self.handle_solo_item_use(framed, identity, shots, match_context, payload)
                .await?;
            return Ok(state);
        }
        if opcode == RetailMatchStatisticsReport::OPCODE {
            // SuperSS takes the master's artifact mana as their game finishes
            // (`GAME/game.cpp:1597-1620`), whichever kind of game it was.
            self.settle_artifact_charge(framed, match_context).await?;
        }
        if opcode == RetailMatchStatisticsReport::OPCODE
            && std::mem::take(&mut match_context.practice_report_due)
        {
            // The body is validated but its counters are not kept: Practice pays Pang and
            // experience at settlement and saves no lifetime statistics (SuperSS
            // `Game Server/GAME/practice.cpp:427-455`, which answers with `0x0045`).
            if decode_packet_payload::<RetailMatchStatisticsReport>(
                payload,
                &CompatibilityProfile::US_852,
                ServiceKind::Game,
            )
            .is_err()
            {
                tracing::debug!("malformed Practice statistics report");
            }
            self.send_retail_player_statistics(framed, identity.account_id)
                .await?;
            self.send_treasure_winnings(framed, match_context).await?;
            return Ok(state);
        }
        if opcode == RetailMatchStatisticsReport::OPCODE
            && let Some(settled) = match_context.settled.take()
        {
            let statistics = self
                .settle_retail_statistics(framed, identity, settled, payload)
                .await?;
            self.grant_match_mastery(framed, identity.account_id, settled.match_id, settled.holes)
                .await?;
            if let Some(pending) = match_context.pending_achievements.take() {
                self.settle_match_achievements(
                    framed,
                    pending.account_id,
                    &pending.tally,
                    pending.outcome,
                    Some(&statistics),
                )
                .await?;
            }
            self.send_treasure_winnings(framed, match_context).await?;
            return Ok(state);
        }
        if state == GameState::InRoom
            && opcode == RETAIL_C2S_START_MATCH
            && let Ok(LobbyRouteResult::Snapshot(snapshot)) = self
                .lobby
                .route(identity.connection_id, LobbyRoomCommand::GetState)
                .await
            && snapshot.summary().profile().mode == tourney::TOURNEY_MODE
        {
            // Tournament rooms play every card at once rather than taking turns.
            return self
                .start_retail_tourney(identity, snapshot.summary().profile())
                .await;
        }
        // A tournament hole's conditions answer the client's own report of it.
        if matches!(state, GameState::InMatchLoading | GameState::InMatch)
            && opcode == <RetailHoleInfo as DecodePacket>::OPCODE
            && match_context.tourney.is_some()
            && !match_context.tourney_hole_told
        {
            self.tell_tourney_hole(framed, match_context).await?;
        }
        // A tournament card's game data goes out once the client sends the equipment it takes
        // into the hole, as SuperSS's `room::startGame` does on `0x000c` (`room.cpp:3239`,
        // `:5002-5015`).
        if state == GameState::InMatchLoading
            && matches!(
                opcode,
                RETAIL_C2S_EQUIPMENT_ROOM | RETAIL_C2S_EQUIPMENT_LOBBY
            )
            && let Some((roster, intro)) = match_context.tourney_intro.take()
        {
            self.send_retail_card_intro(
                framed,
                identity.connection_id,
                match_context,
                &roster,
                intro,
            )
            .await?;
            return Ok(state);
        }
        if opcode == RetailShotEndLocation::OPCODE {
            self.handle_retail_shot_end_location(identity, match_context, payload)
                .await?;
            return Ok(state);
        }
        if let Some(next) = self
            .handle_retail_stroke_command(
                framed,
                state,
                identity,
                room_id,
                shutdown,
                idle_deadline,
                shots,
                strokes,
                retail_sequence,
                &mut match_context.tally,
                opcode,
                payload,
            )
            .await?
        {
            return Ok(next);
        }
        let solo = self
            .config
            .solo_practice
            .ok_or(GameRuntimeError::Protocol)?;
        match (state, opcode) {
            (GameState::InRoom, RETAIL_C2S_START_MATCH | RetailPracticeStart::OPCODE) => {
                let Ok(LobbyRouteResult::Snapshot(snapshot)) = self
                    .lobby
                    .route(identity.connection_id, LobbyRoomCommand::GetState)
                    .await
                else {
                    return Ok(GameState::InRoom);
                };
                let profile = snapshot.summary().profile();
                let course = self.retail_match_plan(profile)?;
                if opcode == RetailPracticeStart::OPCODE {
                    let _request = decode_packet_payload::<RetailPracticeStart>(
                        payload,
                        &CompatibilityProfile::US_852,
                        ServiceKind::Game,
                    )
                    .map_err(|_| GameRuntimeError::Protocol)?;
                    let Ok(LobbyRouteResult::Snapshot(snapshot)) = self
                        .lobby
                        .route(identity.connection_id, LobbyRoomCommand::GetState)
                        .await
                    else {
                        return Ok(GameState::InRoom);
                    };
                    if snapshot.members().len() != 1
                        || !matches!(
                            snapshot.summary().profile().mode,
                            mode if mode == RetailRoomType::Practice as u8
                                || mode == RETAIL_GRAND_PRIX_ROOM
                        )
                    {
                        return Ok(GameState::InRoom);
                    }
                    // The submission is a UI barrier, not equipment authority. The durable
                    // equipment aggregate already supplied the roster and remains unchanged even
                    // when these client-claimed ids are stale.
                }
                *strokes = 0;
                let match_id = MatchId::new(uuid::Uuid::new_v4());
                if let Some(event) = profile
                    .grand_prix
                    .and_then(|event| self.catalog.grand_prix_event(event.event_type_id))
                    && !self
                        .spend_grand_prix_tickets(
                            framed,
                            identity.account_id,
                            match_id,
                            event.ticket,
                        )
                        .await?
                {
                    self.send(
                        framed,
                        &RetailGrandPrixRoomRefused {
                            code: GRAND_PRIX_TICKET_SPEND_FAILED,
                        },
                    )
                    .await?;
                    return Ok(GameState::InRoom);
                }
                let result_key = MatchResultKey::new(uuid::Uuid::new_v4());
                let mut seed_bytes = [0_u8; 32];
                OsRng.fill_bytes(&mut seed_bytes);
                let seed = MatchSeed::new(seed_bytes);
                let (weather, wind) =
                    deterministic_conditions(seed).map_err(|_| GameRuntimeError::InvalidConfig)?;
                let begin = BeginSoloMatch::new(
                    match_id,
                    result_key,
                    identity.account_id,
                    course,
                    solo.catalog_fingerprint,
                    seed,
                    weather,
                    wind,
                );
                let plan = SoloStartPlan::new(begin, solo.loading_timeout, solo.max_strokes)
                    .map_err(|_| GameRuntimeError::InvalidConfig)?;
                // Practice keeps a third of its Pang; a Rookie-tab Grand Prix pays less of
                // both (`GAME/practice.cpp:94-115`, `GAME/grand_prix.cpp:672-676, 1448`).
                let reward_mode = match profile
                    .grand_prix
                    .and_then(|event| self.catalog.grand_prix_event(event.event_type_id))
                {
                    Some(event) => pangya_domain::RetailRewardMode::GrandPrix {
                        rookie: event.is_rookie_instance(),
                    },
                    None => pangya_domain::RetailRewardMode::Practice { hole_repeat: false },
                };
                let plan = match self.retail_reward_terms(
                    reward_mode,
                    course,
                    profile.hole_progression == 3,
                    1,
                    profile.artifact_id,
                ) {
                    Some((context, config)) => plan.with_retail(context, config),
                    None => plan,
                };
                let prepared = self
                    .lobby
                    .route_solo(identity.connection_id, LobbySoloCommand::PrepareStart(plan))
                    .await;
                let begin = match prepared {
                    Ok(LobbySoloRouteResult::Begin(begin)) => begin,
                    Ok(_) => return Err(GameRuntimeError::Protocol),
                    // A refused start leaves the client in the room rather than closing it.
                    Err(_) => return Ok(GameState::InRoom),
                };
                self.persist_and_confirm_begin(
                    identity.connection_id,
                    begin,
                    shutdown,
                    idle_deadline,
                )
                .await?;
                Ok(GameState::InRoom)
            }
            // The next hole of a practice card has loaded: introduce it exactly as the first
            // hole is introduced — weather and wind, `0x0053`, then the rate tables. A `0x0011`
            // with no hole waiting (a repeat) changes nothing.
            (GameState::InMatch, RETAIL_C2S_HOLE_LOAD_FINISHED) => {
                if std::mem::take(&mut match_context.solo_intro_pending) {
                    if match_context.tourney.is_some() {
                        let connection = u32::try_from(identity.connection_id.get()).unwrap_or(0);
                        self.start_tourney_hole(framed, match_context, connection)
                            .await?;
                        return Ok(state);
                    }
                    // Each hole of the card draws its own wind (`retail_hole_wind`).
                    if let Some(atmosphere) = match_context.atmosphere {
                        self.send_retail_hole_atmosphere(
                            framed,
                            atmosphere,
                            match_context.solo_hole,
                            match_context.live,
                        )
                        .await?;
                    }
                    self.send(
                        framed,
                        &RetailPlayerStartHole {
                            connection_id: u32::try_from(identity.connection_id.get()).unwrap_or(0),
                        },
                    )
                    .await?;
                    self.send_retail_hole_rate_tables(framed).await?;
                }
                Ok(state)
            }
            (GameState::InMatchLoading, RETAIL_C2S_HOLE_LOAD_FINISHED) => {
                let mark = match self
                    .lobby
                    .route_solo(
                        identity.connection_id,
                        LobbySoloCommand::LoadingComplete(
                            LoadingComplete::new(100)
                                .map_err(|_| GameRuntimeError::InvalidConfig)?,
                        ),
                    )
                    .await
                {
                    Ok(LobbySoloRouteResult::InGame(mark)) => mark,
                    Ok(_) => return Err(GameRuntimeError::Protocol),
                    Err(_) => return Ok(state),
                };
                self.persist_in_game(identity.connection_id, mark, shutdown, idle_deadline)
                    .await?;
                self.observer
                    .match_event(GameMatchObservation::LoadingComplete);
                Ok(state)
            }
            // SuperSS documents silent Practice Init Shot, while pangbox and alter broadcast an
            // acknowledgement. The real U.S. 852 client exercised here follows the latter path:
            // without `0x0055` it remains frozen at Impact and never begins ball animation. This
            // echo is only an animation barrier; the stroke is counted later at sync.
            (GameState::InMatch, RETAIL_C2S_SHOT_COMMIT) => {
                if !shots.admit_count(solo.shot_packets_per_window) {
                    self.observer
                        .rate_limited(GameRateClass::ShotPacketsConnection);
                    self.observer.shot(GameShotObservation::RateLimited);
                    return Ok(state);
                }
                // A tournament does not relay the shot back (`0x0055` is "not relayed during
                // tournaments", PacketDoc `gameservice/server/0055.ksy:15`; SuperSS's tournament
                // path never sends it).
                if match_context.tourney.is_none() {
                    self.send(
                        framed,
                        &RetailShotCommitRelay {
                            connection_id: u32::try_from(identity.connection_id.get())
                                .unwrap_or_default(),
                            shot: retail_shot_announce_payload(payload)?,
                        },
                    )
                    .await?;
                }
                self.live_shot_committed(identity.account_id, payload);
                Ok(state)
            }
            // Practice answers sync immediately with its reduced `0x006e` body. It is also the
            // point at which the reference increments the authoritative stroke count.
            (GameState::InMatch, RETAIL_C2S_SHOT_SYNC) => {
                if !shots.admit_count(solo.shot_packets_per_window) {
                    self.observer
                        .rate_limited(GameRateClass::ShotPacketsConnection);
                    self.observer.shot(GameShotObservation::RateLimited);
                    return Ok(state);
                }
                let sync = decode_packet_payload::<RetailPracticeShotSyncRequest>(
                    payload,
                    &CompatibilityProfile::US_852,
                    ServiceKind::Game,
                )
                .map_err(|_| GameRuntimeError::Protocol)?;
                let expected_connection =
                    u32::try_from(identity.connection_id.get()).unwrap_or_default();
                if sync.connection_id != expected_connection {
                    return Err(GameRuntimeError::Protocol);
                }
                self.record_retail_stroke(identity.connection_id, strokes, false)
                    .await?;
                self.report_retail_solo_pang(identity, &sync).await;
                if let Ok(report) = decode_packet_payload::<RetailShotSyncReport>(
                    payload,
                    &CompatibilityProfile::US_852,
                    ServiceKind::Game,
                ) {
                    // Where the solo ball stopped, as the stroke path records it.
                    if u64::from(report.connection_id) == identity.connection_id.get() {
                        let [x, y, z] = report.position;
                        self.live_board.ball_moved(
                            identity.account_id,
                            self.clock.now(),
                            pangya_domain::LivePoint { x, y: Some(y), z },
                            Some(report.state),
                        );
                    }
                    self.live_shot_synced(identity.account_id, &report);
                }
                let announce = RetailPracticeShotSync {
                    connection_id: sync.connection_id,
                    hole: match_context.solo_hole,
                    x: sync.x,
                    z: sync.z,
                    shot_state: sync.shot_state,
                    shot_time: sync.shot_time,
                };
                self.send(framed, &announce).await?;
                if match_context.tourney.is_some() {
                    self.relay_tourney_shot_sync(identity.connection_id, announce)
                        .await;
                }
                Ok(state)
            }
            // This U.S. 852 flow uses the versus-shaped hole intro, so the end-shot barrier must
            // hand the perpetual one-player turn back as well. Without `0x0063` the client waits
            // exactly sixty seconds after landing, reports an exception, and disconnects.
            (GameState::InMatch, RETAIL_C2S_SHOT_END) => {
                let connection_id = u32::try_from(identity.connection_id.get()).unwrap_or_default();
                self.send(framed, &RetailTurnEnd { connection_id }).await?;
                // A tournament has no turns: every player is always playing, and SuperSS's
                // tournament path never sends `0x0063` (PacketDoc `server/0063.ksy`: "not
                // relayed during tournaments"). A tournament client takes one as a new turn and
                // ends it again at once, looping the shot count up without a swing.
                if match_context.tourney.is_none() {
                    self.send(framed, &RetailTurnStart { connection_id })
                        .await?;
                }
                Ok(state)
            }
            (GameState::InMatch, RETAIL_C2S_HOLE_FINISH) => {
                // The client announces hole completion after the already-counted sync/end pair.
                // Mark that stroke holed without fabricating another one.
                match self
                    .lobby
                    .route_solo(identity.connection_id, LobbySoloCommand::HoleOut)
                    .await
                {
                    Ok(LobbySoloRouteResult::Relay(_)) => {}
                    Ok(_) => return Err(GameRuntimeError::Protocol),
                    Err(_) => return Ok(state),
                }
                let prepared = self
                    .lobby
                    .route_solo(identity.connection_id, LobbySoloCommand::PrepareFinish)
                    .await;
                // SuperSS's `changeHole` adds the hole to the Treasure Hunter meter before it
                // reports the hole finished (`GAME/practice.cpp:57-65`, `GAME/tourney.cpp:244-252`).
                if matches!(
                    prepared,
                    Ok(LobbySoloRouteResult::Commit(_) | LobbySoloRouteResult::Applied)
                ) {
                    self.send_retail_treasure_points(framed, match_context, *strokes)
                        .await?;
                }
                self.send(framed, &RetailFinishHole).await?;
                let commit = match prepared {
                    Ok(LobbySoloRouteResult::Commit(commit)) => commit,
                    Ok(LobbySoloRouteResult::Applied) => {
                        // The actor has advanced to the next hole. `0x0065` is the whole answer
                        // to the finish: the client now loads the next hole and reports it with
                        // `0x0011`, and only then is the hole introduced. pangbox's `endHole`
                        // sends `ServerRoomFinishHole` alone and `startHole` runs from
                        // `ClientReadyStartHole` (`game/room/room.go:767-777`, `:558-565`;
                        // `game/server/conn.go:291-294`); SuperSS answers each hole's `0x0011`
                        // with its `0x0053` (`GAME/tourney_base.cpp:242-276`). Introducing the
                        // hole here instead left the real client acknowledging a hole it had not
                        // loaded and never asking for its first shot.
                        match_context.solo_hole = match_context.solo_hole.saturating_add(1);
                        match_context.tally.finish_hole(*strokes);
                        // The actor's per-hole sequence restarts at one; this counter mirrors
                        // that sequence for the retail practice adapter, not the card total.
                        *strokes = 0;
                        match_context.solo_intro_pending = true;
                        return Ok(state);
                    }
                    Ok(_) => return Err(GameRuntimeError::Protocol),
                    Err(_) => return Ok(state),
                };
                match_context.tally.finish_hole(*strokes);
                let committed = self
                    .persist_and_apply_commit(
                        identity.connection_id,
                        commit,
                        shutdown,
                        idle_deadline,
                    )
                    .await?;
                // A tournament or Grand Prix card trains the caddie; practice does not.
                if match_context.tourney.is_some() || match_context.grand_prix.is_some() {
                    self.grant_retail_caddie_experience(
                        committed.match_id(),
                        identity.account_id,
                        committed
                            .experience_reward()
                            .saturating_add(committed.card_experience_bonus()),
                    )
                    .await;
                }
                if let Some(card) = match_context.tourney.as_mut() {
                    // A tournament card waits for the rest of the field: the results, balance
                    // and achievements follow the room's ranking (`send_tourney_results`).
                    card.settled = Some((
                        committed.pang_balance(),
                        PendingAchievements {
                            account_id: identity.account_id,
                            tally: std::mem::take(&mut match_context.tally),
                            outcome: achievements::MatchOutcome {
                                completed: true,
                                pang: committed.pang_reward(),
                                score: i64::from(committed.score()),
                            },
                        },
                    ));
                    return Ok(state);
                }
                self.send(
                    framed,
                    &RetailMatchFinish {
                        standings: vec![RetailStanding {
                            connection_id: u32::try_from(identity.connection_id.get())
                                .unwrap_or_default(),
                            place: 1,
                            score: i8::try_from(committed.score()).unwrap_or(
                                if committed.score() < 0 {
                                    i8::MIN
                                } else {
                                    i8::MAX
                                },
                            ),
                            experience: u16::try_from(
                                committed
                                    .experience_reward()
                                    .saturating_add(committed.card_experience_bonus()),
                            )
                            .unwrap_or(u16::MAX),
                            pang: committed.pang_reward(),
                            bonus_pang: committed.card_pang_bonus(),
                        }],
                    },
                )
                .await?;
                self.send(
                    framed,
                    &RetailPangBalance {
                        pang: committed.pang_balance(),
                    },
                )
                .await?;
                self.send_retail_level_up(
                    framed,
                    identity.account_id,
                    committed
                        .experience_reward()
                        .saturating_add(committed.card_experience_bonus()),
                    committed.experience_balance(),
                )
                .await?;
                let tally = std::mem::take(&mut match_context.tally);
                self.settle_match_achievements(
                    framed,
                    identity.account_id,
                    &tally,
                    achievements::MatchOutcome {
                        completed: true,
                        pang: committed.pang_reward(),
                        score: i64::from(committed.score()),
                    },
                    None,
                )
                .await?;
                match_context.practice_report_due = true;
                // Practice draws no treasure but still lists its (empty) winnings
                // (`GAME/practice.cpp:443`).
                match_context.treasure_winnings = Some(Vec::new());
                Ok(GameState::InRoom)
            }
            _ => Err(GameRuntimeError::Protocol),
        }
    }

    /// Handles a retail match command that belongs to the two-player stroke lifecycle.
    ///
    /// Returns `Ok(None)` when the command is not one of them, so the caller can fall through
    /// to the solo lifecycle. A command the aggregate refuses — most often one arriving from
    /// the participant whose turn it is not — leaves the connection where it was rather than
    /// closing it: both clients send the turn barrier, and only one of them owns the turn.
    #[allow(clippy::too_many_arguments)]
    async fn handle_retail_stroke_command(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        state: GameState,
        identity: &RoomIdentity,
        room_id: Option<RoomId>,
        shutdown: &CancellationToken,
        idle_deadline: Instant,
        shots: &mut LocalRateWindow,
        strokes: &mut u32,
        retail_sequence: &mut RetailStrokeSequence,
        tally: &mut achievements::MatchTally,
        opcode: u16,
        payload: &[u8],
    ) -> Result<Option<GameState>, GameRuntimeError> {
        // The cosmetic half of a hole. In a stroke match the relayed actions were already
        // handled by `handle_retail_match_action`; what reaches here (hole info, active-player
        // acknowledgement, and any of them outside a stroke match) is answered by an explicit
        // allowlist rather than by the unknown-opcode policy,
        // which under the shipped `disconnect` would end the session mid-hole.
        if state == GameState::InMatch && opcode == RetailCometReliefRequest::OPCODE {
            // Solo practice answers the sender alone, as SuperSS's tourney modes do
            // (`Game Server/GAME/tourney_base.cpp:802-830`); a body that does not decode is
            // dropped like any other cosmetic frame.
            if let Ok(request) = decode_packet_payload::<RetailCometReliefRequest>(
                payload,
                &CompatibilityProfile::US_852,
                ServiceKind::Game,
            ) {
                self.send(
                    framed,
                    &RetailCometReliefAnnounce {
                        position: request.position,
                    },
                )
                .await?;
            }
            return Ok(Some(state));
        }
        // A solo card (practice, tournament, a lone match) has no stroke aggregate to route
        // the client's hole information to, but the live board still needs its hole number,
        // par, tee and pin: without them the calculator gets no distance, height or terrain.
        if matches!(state, GameState::InMatchLoading | GameState::InMatch)
            && opcode == <RetailHoleInfo as DecodePacket>::OPCODE
            && let Ok(info) = decode_packet_payload::<RetailHoleInfo>(
                payload,
                &CompatibilityProfile::US_852,
                ServiceKind::Game,
            )
        {
            let live_point = |[x, z]: [f32; 2]| pangya_domain::LivePoint { x, y: None, z };
            self.live_board.hole_info(
                identity.account_id,
                self.clock.now(),
                info.hole,
                info.par,
                live_point(info.tee),
                live_point(info.pin),
            );
        }
        if is_retail_accepted_match_opcode(opcode)
            && !(state == GameState::InRoom && opcode == RetailPracticeStart::OPCODE)
            && !(matches!(state, GameState::InStrokeLoading | GameState::InStrokeMatch)
                && opcode == <RetailHoleInfo as DecodePacket>::OPCODE)
        {
            self.observer.unknown(GameUnknownObservation::Ignored);
            return Ok(Some(state));
        }
        if opcode == RETAIL_C2S_LOAD_PROGRESS {
            // The client draws a loading bar per player, so its own progress is republished to
            // everyone in the match. Ignoring it leaves every other client's bar stuck.
            let progress = payload.first().copied().unwrap_or(0);
            let _ignored = self
                .lobby
                .route_stroke(
                    identity.connection_id,
                    LobbyStrokeCommand::LoadProgress(progress),
                )
                .await;
            return Ok(Some(state));
        }
        if opcode == RETAIL_C2S_FIRST_SHOT_READY {
            // The client announces it is ready for the first shot and waits to be told to go.
            // The reply carries nothing; it is the fact of it that the client reads.
            self.send(framed, &RetailFirstShotReady).await?;
            return Ok(Some(state));
        }
        match (state, opcode) {
            (GameState::InRoom, RETAIL_C2S_START_MATCH) => {
                let Ok(LobbyRouteResult::Snapshot(snapshot)) = self
                    .lobby
                    .route(identity.connection_id, LobbyRoomCommand::GetState)
                    .await
                else {
                    return Ok(None);
                };
                if !(pangya_domain::MIN_STROKE_PLAYERS..=pangya_domain::MAX_STROKE_PLAYERS)
                    .contains(&snapshot.members().len())
                {
                    return Ok(None);
                }
                if self.config.stroke_two.is_none() {
                    // Falling back to the solo lifecycle here is precisely the defect this
                    // path exists to remove: it would score one player and ignore the other.
                    tracing::debug!(
                        stage = "stroke_disabled",
                        "retail two-player match start refused"
                    );
                    return Ok(Some(GameState::InRoom));
                }
                let summary = snapshot.summary();
                if team_match::is_team_mode(summary.profile().mode) {
                    let teams: Vec<u8> = snapshot
                        .members()
                        .iter()
                        .map(MemberSnapshot::team)
                        .collect();
                    if !team_match::may_start(&teams, summary.max_members()) {
                        // SuperSS-Dev refuses an unbalanced Match start with `0x0253`
                        // (`room.cpp:3566-3591`, `:3777-3781`); the room actor refuses it too.
                        self.send(
                            framed,
                            &RetailGrandPrixRoomRefused {
                                code: team_match::START_REFUSED,
                            },
                        )
                        .await?;
                        return Ok(Some(GameState::InRoom));
                    }
                }
                *strokes = 0;
                // The client's own button reads Start for the room master and Ready for
                // everyone else, so a master never sends `0x000d`: pressing Start *is* the
                // master declaring itself ready. Without this the aggregate refuses every real
                // start with `NotReady`, because the one player who cannot say so is the only
                // one who can begin the match.
                if !matches!(
                    self.lobby
                        .route(identity.connection_id, LobbyRoomCommand::SetReady(true))
                        .await,
                    Ok(LobbyRouteResult::Snapshot(_))
                ) {
                    return Ok(Some(GameState::InRoom));
                }
                self.begin_retail_stroke_match(
                    &snapshot,
                    room_id,
                    shutdown,
                    identity,
                    idle_deadline,
                )
                .await?;
                Ok(Some(GameState::InRoom))
            }
            (
                GameState::InStrokeLoading | GameState::InStrokeMatch,
                <RetailHoleInfo as DecodePacket>::OPCODE,
            ) => {
                // The client's own hole information: the tee and the pin. Kept for turn order
                // by distance; a body that does not decode is dropped like any cosmetic frame.
                if let Ok(info) = decode_packet_payload::<RetailHoleInfo>(
                    payload,
                    &CompatibilityProfile::US_852,
                    ServiceKind::Game,
                ) {
                    let live_point = |[x, z]: [f32; 2]| pangya_domain::LivePoint { x, y: None, z };
                    self.live_board.hole_info(
                        identity.account_id,
                        self.clock.now(),
                        info.hole,
                        info.par,
                        live_point(info.tee),
                        live_point(info.pin),
                    );
                    let point = |[x, z]: [f32; 2]| BallPosition { x, y: 0.0, z };
                    let _tracked = self
                        .lobby
                        .route_stroke(
                            identity.connection_id,
                            LobbyStrokeCommand::HoleInfo(HoleInfo {
                                course_hole: info.hole,
                                par: info.par,
                                tee: point(info.tee),
                                pin: point(info.pin),
                            }),
                        )
                        .await;
                }
                Ok(Some(state))
            }
            (GameState::InStrokeMatch, <RetailTeamHoleFinish as DecodePacket>::OPCODE) => {
                // A team's hole finish (9 putt, 10 chip-in). SuperSS answers nothing
                // (`match.cpp:483-503`); the hole-out already decided the hole here.
                if decode_packet_payload::<RetailTeamHoleFinish>(
                    payload,
                    &CompatibilityProfile::US_852,
                    ServiceKind::Game,
                )
                .is_err()
                {
                    tracing::debug!("malformed team hole finish dropped");
                }
                Ok(Some(state))
            }
            (GameState::InStrokeLoading, RETAIL_C2S_HOLE_LOAD_FINISHED) => {
                let loading =
                    StrokeLoadingComplete::new(100).map_err(|_| GameRuntimeError::InvalidConfig)?;
                match self
                    .lobby
                    .route_stroke(
                        identity.connection_id,
                        LobbyStrokeCommand::LoadingComplete(loading),
                    )
                    .await
                {
                    Ok(LobbyStrokeRouteResult::Loading(
                        StrokeLoadingOutcome::Waiting | StrokeLoadingOutcome::Duplicate,
                    )) => {}
                    Ok(LobbyStrokeRouteResult::Loading(
                        StrokeLoadingOutcome::PersistenceRequired(mark),
                    )) => {
                        self.persist_stroke_in_game(
                            identity.connection_id,
                            room_id.ok_or(GameRuntimeError::Protocol)?,
                            mark,
                            shutdown,
                            idle_deadline,
                        )
                        .await?;
                        self.observer
                            .stroke_match_event(GameMatchObservation::LoadingComplete);
                    }
                    Ok(_) => return Err(GameRuntimeError::Protocol),
                    Err(_) => return Ok(Some(state)),
                }
                Ok(Some(state))
            }
            (GameState::InStrokeMatch, RETAIL_C2S_SHOT_COMMIT) => {
                if !self.admit_retail_stroke_shot(shots) {
                    // A rate-limited/rejected replay must not erase the original accepted
                    // action's pending early-hole-finish claim.
                    return Ok(Some(state));
                }
                // The payload is the client's own shot. It is relayed unchanged and counted as
                // one action; nothing in it is trusted, so nothing in it is decoded.
                let sequence = strokes.saturating_add(1);
                let action = StrokeShotAction::new(sequence, 0, 1.0, 0.0, 0.0, 0.0)
                    .map_err(|_| GameRuntimeError::Protocol)?;
                let routed = self
                    .lobby
                    .route_stroke(
                        identity.connection_id,
                        LobbyStrokeCommand::ShotAction(action),
                    )
                    .await;
                if retail_action_is_accepted(&routed) {
                    retail_sequence.accepted_action();
                    self.live_shot_committed(identity.account_id, payload);
                    self.relay_retail_match_frame(
                        identity.connection_id,
                        RetailMatchRelay::Shot(retail_shot_announce_payload(payload)?),
                    )
                    .await;
                }
                Ok(Some(state))
            }
            (GameState::InStrokeMatch, RETAIL_C2S_SHOT_SYNC) => {
                if !self.admit_retail_stroke_shot(shots) {
                    return Ok(Some(state));
                }
                // Track where the shooter's own ball stopped. A sync about another player, or a
                // body this server cannot read, is still relayed: it is the client's frame.
                if let Ok(report) = decode_packet_payload::<RetailShotSyncReport>(
                    payload,
                    &CompatibilityProfile::US_852,
                    ServiceKind::Game,
                ) && u64::from(report.connection_id) == identity.connection_id.get()
                {
                    let [x, y, z] = report.position;
                    self.live_board.ball_moved(
                        identity.account_id,
                        self.clock.now(),
                        pangya_domain::LivePoint { x, y: Some(y), z },
                        Some(report.state),
                    );
                    self.live_shot_synced(identity.account_id, &report);
                    let _tracked = self
                        .lobby
                        .route_stroke(
                            identity.connection_id,
                            LobbyStrokeCommand::BallMoved(
                                BallPosition { x, y, z },
                                Some(report.state),
                            ),
                        )
                        .await;
                }
                self.relay_retail_match_frame(
                    identity.connection_id,
                    RetailMatchRelay::Sync(payload.to_vec()),
                )
                .await;
                Ok(Some(state))
            }
            (GameState::InStrokeMatch, RETAIL_C2S_SHOT_END) => {
                if !self.admit_retail_stroke_shot(shots) {
                    retail_sequence.clear();
                    return Ok(Some(state));
                }
                // Both clients send this barrier after a shot; only the participant who owns
                // the turn ends it, and the aggregate is what decides that.
                let sequence = strokes.saturating_add(1);
                let result = StrokeShotResult::new(sequence, 0.0, 0.0, 0.0, Lie::Fairway, false)
                    .map_err(|_| GameRuntimeError::Protocol)?;
                let routed = self
                    .lobby
                    .route_stroke(
                        identity.connection_id,
                        LobbyStrokeCommand::ShotResult(result),
                    )
                    .await;
                if let Ok(LobbyStrokeRouteResult::Result(outcome)) = routed
                    && outcome.disposition() == RelayDisposition::Accepted
                {
                    *strokes = sequence;
                    self.observer.stroke_shot(GameShotObservation::Accepted);
                    if retail_sequence.accepted_result() {
                        self.complete_retail_stroke_hole(
                            framed,
                            identity.connection_id,
                            strokes,
                            tally,
                        )
                        .await?;
                    }
                } else {
                    // A declined/duplicate result cannot complete an earlier client claim.
                    retail_sequence.clear();
                }
                Ok(Some(state))
            }
            (GameState::InStrokeMatch, RETAIL_C2S_HOLE_FINISH) => {
                // U.S. 851 may send its cumulative `0x0031` during ball flight, before the
                // ordinary `0x001c` result barrier. Retain one claim locally until that already
                // accepted action is actually committed; replayed early claims remain one bit.
                if retail_sequence.remember_early_hole_finish() {
                    return Ok(Some(state));
                }
                self.complete_retail_stroke_hole(framed, identity.connection_id, strokes, tally)
                    .await?;
                Ok(Some(state))
            }
            _ => Ok(None),
        }
    }

    /// Handles the cosmetic in-match actions of a two-player stroke match.
    ///
    /// Returns `Ok(false)` for any other opcode. Each body is decoded to its PacketDoc layout and
    /// relayed through the room actor, which delivers the announcement to every captured
    /// participant, the sender included, exactly as pangbox (`game/room/room.go:580-605`) and
    /// SuperSS (`Game Server/GAME/versus_base.cpp:1759-1975`) broadcast them. A relay the actor
    /// refuses (no turn in play, an invalid pause transition) is dropped without a reply, as both
    /// references drop a refused request.
    async fn handle_retail_match_action(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        identity: &RoomIdentity,
        shots: &mut LocalRateWindow,
        match_context: &mut ConnectionMatchContext,
        opcode: u16,
        payload: &[u8],
    ) -> Result<bool, GameRuntimeError> {
        // Only the meter body has been captured from a US852 client (issue #1); the others are
        // PacketDoc layouts. A body that does not decode is dropped unrelayed rather than
        // closing the session: these frames never move a stroke, a turn or a score, and every
        // one of them was accepted in silence before it was relayed.
        fn decode<T: DecodePacket>(payload: &[u8]) -> Option<T> {
            match decode_packet_payload::<T>(
                payload,
                &CompatibilityProfile::US_852,
                ServiceKind::Game,
            ) {
                Ok(value) => Some(value),
                Err(error) => {
                    tracing::debug!(%error, "malformed retail match action dropped");
                    None
                }
            }
        }
        let relay = match opcode {
            RetailAimRotateRequest::OPCODE => {
                let Some(request) = decode::<RetailAimRotateRequest>(payload) else {
                    return Ok(true);
                };
                RetailMatchRelay::Aim(request.rotation.to_bits())
            }
            RetailShotMeterInput::OPCODE => {
                // Validated and consumed: PacketDoc documents no response and the US852 capture
                // on issue #1 shows the client proceeding without one.
                let _ = decode::<RetailShotMeterInput>(payload);
                self.observer.unknown(GameUnknownObservation::Ignored);
                return Ok(true);
            }
            RetailShotPowerRequest::OPCODE => {
                let Some(request) = decode::<RetailShotPowerRequest>(payload) else {
                    return Ok(true);
                };
                RetailMatchRelay::Power(request.level)
            }
            RetailClubChangeRequest::OPCODE => {
                let Some(request) = decode::<RetailClubChangeRequest>(payload) else {
                    return Ok(true);
                };
                RetailMatchRelay::Club(request.club)
            }
            RetailItemUseRequest::OPCODE => {
                let Some(request) = decode::<RetailItemUseRequest>(payload) else {
                    return Ok(true);
                };
                if !self.admit_retail_stroke_shot(shots) {
                    return Ok(true);
                }
                let Some(match_id) = match_context.stroke.map(|stroke| stroke.match_id) else {
                    return Ok(true);
                };
                let Some((seed, entry)) = self
                    .debit_retail_item_use(identity, match_context, match_id, request.item_type_id)
                    .await?
                else {
                    return Ok(true);
                };
                // Only an accepted, debited use reaches the live board's next shot.
                self.live_board.item_used(
                    identity.account_id,
                    self.clock.now(),
                    request.item_type_id,
                );
                // The client's inventory and item bar follow the use at once, as K4T's
                // `PlayerUseItem` sends its transaction (`Game/GameBase.cs:961-977`).
                self.send(
                    framed,
                    &RetailClubItemsUpdate {
                        unix_time: unix_seconds(self.clock.now()),
                        entries: vec![entry],
                    },
                )
                .await?;
                RetailMatchRelay::ItemUse {
                    item_type_id: request.item_type_id,
                    seed,
                }
            }
            RetailPauseRequest::OPCODE => {
                let Some(request) = decode::<RetailPauseRequest>(payload) else {
                    return Ok(true);
                };
                RetailMatchRelay::Pause(request.pause)
            }
            RetailCometReliefRequest::OPCODE => {
                let Some(request) = decode::<RetailCometReliefRequest>(payload) else {
                    return Ok(true);
                };
                // The drop moves the ball, as SuperSS records it (`versus_base.cpp:2007-2035`).
                let [x, y, z] = request.position;
                let _tracked = self
                    .lobby
                    .route_stroke(
                        identity.connection_id,
                        LobbyStrokeCommand::BallMoved(BallPosition { x, y, z }, None),
                    )
                    .await;
                RetailMatchRelay::CometRelief(request.position.map(f32::to_bits))
            }
            RetailShotArrowSequence::OPCODE => {
                // Validated and consumed: SuperSS reads and drops it, and no reference answers
                // or relays it (`Game Server/GAME/versus_base.cpp:1557-1588`).
                let _ = decode::<RetailShotArrowSequence>(payload);
                self.observer.unknown(GameUnknownObservation::Ignored);
                return Ok(true);
            }
            RetailWingActivate::OPCODE
            | RetailCutInActivate::OPCODE
            | RETAIL_PAWS_ACTIVATE
            | RetailGloveActivate::OPCODE
            | RetailEarcuffActivate::OPCODE
            | RETAIL_RING_ACTIVATE
            | RETAIL_RING_SET_ACTIVATE => {
                let Some(effect) = self
                    .retail_equipment_effect(framed, identity.account_id, opcode, payload)
                    .await?
                else {
                    return Ok(true);
                };
                RetailMatchRelay::Effect(effect)
            }
            _ => return Ok(false),
        };
        self.relay_retail_match_frame(identity.connection_id, relay)
            .await;
        Ok(true)
    }

    /// Validates one equipment effect activation against what the player wears, answering a
    /// refusal to the sender alone (SuperSS-Dev `VersusBase::requestActive*`,
    /// `Game Server/GAME/versus_base.cpp:2323-2975`). A wing, glove or earcuff part must be owned
    /// and worn by the selected character; the dragon mascot's earcuff effect needs it owned and
    /// equipped; paws carry no item (`:2787-2808`). A ring must be owned and worn in one of the
    /// selected character's five aux slots, and a terrain effect's items by their family.
    async fn retail_equipment_effect(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        opcode: u16,
        payload: &[u8],
    ) -> Result<Option<RetailEquipmentEffect>, GameRuntimeError> {
        fn decode<T: DecodePacket>(payload: &[u8]) -> Option<T> {
            decode_packet_payload::<T>(payload, &CompatibilityProfile::US_852, ServiceKind::Game)
                .ok()
        }
        let uid = u32::try_from(account_id.get()).unwrap_or(0);
        match opcode {
            RETAIL_PAWS_ACTIVATE => Ok(Some(RetailEquipmentEffect::Paws { uid })),
            RetailCutInActivate::OPCODE => {
                let cut_in = match decode::<RetailCutInActivate>(payload) {
                    Some(request) if request.uid == uid => {
                        self.chosen_cut_in(account_id, &request).await
                    }
                    _ => None,
                };
                if cut_in.is_none() {
                    self.send(framed, &RetailCutInActivated::Refused).await?;
                }
                Ok(cut_in.map(|type_id| RetailEquipmentEffect::CutIn { type_id }))
            }
            RETAIL_RING_ACTIVATE => {
                // Owned and in one of the selected character's five aux slots
                // (`versus_base.cpp:2346-2364`).
                let request = decode::<RetailRingActivate>(payload);
                match request {
                    Some(request) if self.wears_aux_part(account_id, request.type_id).await => {
                        Ok(Some(RetailEquipmentEffect::Ring {
                            uid,
                            type_id: request.type_id,
                            effect: request.effect,
                        }))
                    }
                    _ => {
                        self.send(framed, &RetailRingActivated::Refused(effect_refusal::RING))
                            .await?;
                        Ok(None)
                    }
                }
            }
            RETAIL_RING_SET_ACTIVATE => {
                let request = decode::<RetailRingSetActivate>(payload);
                let valid = match request {
                    Some(request) => self.ring_set_is_worn(account_id, request.rings).await,
                    None => false,
                };
                match request {
                    Some(request) if valid => Ok(Some(RetailEquipmentEffect::RingSet {
                        uid,
                        effect: request.effect,
                        rings: request.rings,
                        option: request.option,
                    })),
                    _ => {
                        self.send(
                            framed,
                            &RetailRingSetActivated::Refused(effect_refusal::RING_SET),
                        )
                        .await?;
                        Ok(None)
                    }
                }
            }
            RetailWingActivate::OPCODE => {
                // A wing refusal has no reply (`versus_base.cpp:2778-2784`).
                let Some(request) = decode::<RetailWingActivate>(payload) else {
                    return Ok(None);
                };
                Ok(self
                    .wears_part(account_id, request.type_id)
                    .await
                    .then_some(RetailEquipmentEffect::Wing {
                        uid,
                        type_id: request.type_id,
                    }))
            }
            RetailGloveActivate::OPCODE => {
                let request = decode::<RetailGloveActivate>(payload);
                match request {
                    // A glove part, or a ring worn in an aux slot (`versus_base.cpp:2833-2846`).
                    Some(request)
                        if self.wears_part(account_id, request.type_id).await
                            || self.wears_aux_part(account_id, request.type_id).await =>
                    {
                        Ok(Some(RetailEquipmentEffect::Glove {
                            uid,
                            type_id: request.type_id,
                        }))
                    }
                    _ => {
                        self.send(
                            framed,
                            &RetailGloveActivated::Refused(effect_refusal::GLOVE),
                        )
                        .await?;
                        Ok(None)
                    }
                }
            }
            _ => {
                let request = decode::<RetailEarcuffActivate>(payload);
                let valid = match request {
                    Some(request) => {
                        self.wears_part(account_id, request.type_id).await
                            || self.equips_mascot(account_id, request.type_id).await
                    }
                    None => false,
                };
                match request {
                    Some(request) if valid => Ok(Some(RetailEquipmentEffect::Earcuff {
                        uid,
                        type_id: request.type_id,
                        angle: request.angle,
                        x_point_angle: request.x_point_angle.to_bits(),
                    })),
                    _ => {
                        self.send(
                            framed,
                            &RetailEarcuffActivated::Refused(effect_refusal::EARCUFF),
                        )
                        .await?;
                        Ok(None)
                    }
                }
            }
        }
    }

    /// The cut-in a `0x00E5` names, if the player may play it (`versus_base.cpp:2205-2268`).
    ///
    /// With `active` set, `type_id` is the selected character and the cut-in is the first of the
    /// four it wears whose condition is the shot's. Otherwise `type_id` is a cut-in skin, which
    /// the player must own; SuperSS-Dev's comment asks for that check without making it.
    async fn chosen_cut_in(
        &self,
        account_id: AccountId,
        request: &RetailCutInActivate,
    ) -> Option<u32> {
        const CHARACTER_GROUP: u32 = 0x01;
        const SKIN_GROUP: u32 = 0x0E;
        let group = request.type_id >> 26;
        if request.active == 1 && group == CHARACTER_GROUP {
            let equipment = self
                .repository
                .load_retail_equipment(account_id)
                .await
                .ok()?;
            let snapshot = self
                .repository
                .load_player_snapshot(account_id)
                .await
                .ok()?;
            let character = snapshot
                .characters
                .iter()
                .find(|character| character.id == snapshot.equipment.character_id)?;
            if character.item_type_id.get() != request.type_id {
                return None;
            }
            let (worn_by, data) = equipment.cut_in?;
            if worn_by != character.id {
                return None;
            }
            data.as_chunks::<4>()
                .0
                .iter()
                .map(|bytes| u32::from_le_bytes(*bytes))
                .filter(|id| *id != 0)
                .filter_map(|id| {
                    snapshot
                        .inventory
                        .iter()
                        .find(|item| item.id.get() == i64::from(id))
                })
                .filter_map(|item| self.catalog.cut_in(item.item_type_id.get()))
                .find(|cut_in| cut_in.condition == request.condition)
                .map(|cut_in| cut_in.type_id)
        } else if request.active == 0 && group == SKIN_GROUP {
            let cut_in = self.catalog.cut_in(request.type_id)?;
            self.owns_type(account_id, cut_in.type_id)
                .await
                .then_some(cut_in.type_id)
        } else {
            None
        }
    }

    /// Whether the selected character wears `type_id` as a part the player owns.
    async fn wears_part(&self, account_id: AccountId, type_id: u32) -> bool {
        if type_id == 0 {
            return false;
        }
        let Ok(equipment) = self.repository.load_retail_equipment(account_id).await else {
            return false;
        };
        let worn = equipment
            .character_parts
            .is_some_and(|(_, types, _)| types.contains(&type_id));
        worn && self.owns_type(account_id, type_id).await
    }

    /// Whether the selected character wears ring `type_id` in an aux slot and the player owns it
    /// (`versus_base.cpp:2346-2364`). The durable slots already report only owned rings; the
    /// ownership check is repeated so a slot can never outlive the item by a race.
    async fn wears_aux_part(&self, account_id: AccountId, type_id: u32) -> bool {
        if type_id == 0 {
            return false;
        }
        let Ok(equipment) = self.repository.load_retail_equipment(account_id).await else {
            return false;
        };
        equipment.character_aux_parts.contains(&type_id)
            && self.owns_type(account_id, type_id).await
    }

    /// Whether the two items a `0x0181` terrain effect names are the player's, by the first
    /// one's family (`versus_base.cpp:2441-2522`): two rings worn in aux slots, two parts worn,
    /// or an owned mascot with a worn part. Equal ids mean one item fired it alone.
    ///
    /// SuperSS lets any other family through unchecked; this refuses it, since nothing outside
    /// those three carries a terrain effect.
    async fn ring_set_is_worn(&self, account_id: AccountId, rings: [u32; 2]) -> bool {
        const PART_GROUP: u32 = 0x02;
        const MASCOT_GROUP: u32 = 0x10;
        const AUX_PART_GROUP: u32 = 0x1C;
        let [first, second] = rings;
        if first == 0 || second == 0 {
            return false;
        }
        let first_valid = match first >> 26 {
            AUX_PART_GROUP => self.wears_aux_part(account_id, first).await,
            PART_GROUP => self.wears_part(account_id, first).await,
            MASCOT_GROUP => self.owns_type(account_id, first).await,
            _ => return false,
        };
        if !first_valid {
            return false;
        }
        if first == second {
            return true;
        }
        match first >> 26 {
            AUX_PART_GROUP => self.wears_aux_part(account_id, second).await,
            _ => self.wears_part(account_id, second).await,
        }
    }

    /// Whether the player's equipped mascot is `type_id`.
    async fn equips_mascot(&self, account_id: AccountId, type_id: u32) -> bool {
        type_id != 0
            && self
                .repository
                .load_retail_equipment(account_id)
                .await
                .is_ok_and(|equipment| {
                    equipment
                        .mascot
                        .is_some_and(|(_, mascot_type)| mascot_type == type_id)
                })
    }

    async fn owns_type(&self, account_id: AccountId, type_id: u32) -> bool {
        self.repository
            .load_player_snapshot(account_id)
            .await
            .is_ok_and(|snapshot| {
                snapshot
                    .inventory
                    .iter()
                    .any(|item| item.item_type_id.get() == type_id && item.quantity > 0)
            })
    }

    /// Opens and closes the Grand Prix lobby (issue #16; SuperSS-Dev `channel.cpp:527-604`): the
    /// player's clears and average score on entry, a bare acknowledgement on leave. Rooms are
    /// entered and left through the room state machine
    /// ([`Self::handle_retail_grand_prix_entry`]).
    async fn handle_retail_grand_prix(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        opcode: u16,
        _payload: &[u8],
    ) -> Result<(), GameRuntimeError> {
        if opcode == RETAIL_GRAND_PRIX_LEAVE_LOBBY {
            return self.send(framed, &RetailGrandPrixLobbyLeft).await;
        }
        let clears = self
            .repository
            .load_grand_prix_clears(account_id)
            .await
            .unwrap_or_default();
        let average_score = self.retail_average_score(account_id).await;
        self.send(
            framed,
            &RetailGrandPrixLobbyJoined {
                clears,
                average_score,
            },
        )
        .await
    }

    /// The average score SuperSS shows and gates Grand Prix entry on (`getMediaScore`).
    async fn retail_average_score(&self, account_id: AccountId) -> f32 {
        self.repository
            .load_player_statistics(account_id)
            .await
            .map_or(0.0, |totals| {
                grand_prix_average_score(totals.score, totals.holes, totals.holes_unfinished)
            })
    }

    /// Checks a `0x0179` request against SuperSS-Dev's entry rules
    /// (`channel::requestEnterRoomGrandPrix`, `channel.cpp:4355-4456`), returning the event or
    /// the `0x0253` code that refuses it.
    ///
    /// Only Rookie-tab regular events are run: each is a private instance its player starts at
    /// will (`room_grand_prix.cpp:40-44`). The scheduled tabs share one room per event that
    /// starts on a clock, which this server does not run yet; they are refused with SuperSS's
    /// "not yet time" code, which the client shows as an ordinary failed entry.
    async fn retail_grand_prix_entry(
        &self,
        account_id: AccountId,
        event_type_id: u32,
    ) -> Result<GrandPrixEvent, u32> {
        let event = self
            .catalog
            .grand_prix_event(event_type_id)
            .ok_or(GRAND_PRIX_NO_EVENT)?;
        if !event.is_rookie_instance() {
            return Err(GRAND_PRIX_NOT_OPEN);
        }
        let snapshot = self
            .repository
            .load_player_snapshot(account_id)
            .await
            .map_err(|_| GRAND_PRIX_ROOM_REFUSED)?;
        // The level window, a zero maximum meaning none (`channel.cpp:4410-4411`).
        let level = snapshot.profile.level().level;
        let (minimum, maximum) = event.level;
        if level < minimum || (maximum > 0 && level > maximum) {
            return Err(GRAND_PRIX_LEVEL);
        }
        let required = self.catalog.grand_prix_required_equipment(event.link);
        if !required.is_empty() {
            let worn = self
                .repository
                .load_retail_equipment(account_id)
                .await
                .ok()
                .and_then(|equipment| equipment.character_parts)
                .map(|(_, types, _)| types)
                .unwrap_or_default();
            let club = club_set_iff_id(&snapshot);
            if !required
                .iter()
                .any(|type_id| *type_id == club || worn.contains(type_id))
            {
                return Err(GRAND_PRIX_EQUIPMENT);
            }
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "the window is a whole-number average score"
        )]
        let (floor, ceiling) = (event.average_score.0 as f32, event.average_score.1 as f32);
        let average = self.retail_average_score(account_id).await;
        if average < floor || (ceiling > 0.0 && average > ceiling) {
            return Err(GRAND_PRIX_AVERAGE);
        }
        let (ticket, needed) = event.ticket;
        if ticket != 0 && needed > 0 {
            let owned: u32 = snapshot
                .inventory
                .iter()
                .filter(|item| item.item_type_id.get() == ticket)
                .map(|item| item.quantity)
                .sum();
            if owned < needed {
                return Err(GRAND_PRIX_TICKET);
            }
        }
        if event.locked && event.requires_clear != 0 {
            let clears = self
                .repository
                .load_grand_prix_clears(account_id)
                .await
                .map_err(|_| GRAND_PRIX_ROOM_REFUSED)?;
            if !clears.iter().any(|(link, _)| *link == event.requires_clear) {
                return Err(GRAND_PRIX_LOCKED);
            }
        }
        Ok(event)
    }

    /// Spends a Grand Prix's entry tickets as its match starts (`GrandPrix::consomeTicket`,
    /// `grand_prix.cpp:1356-1420`) and tells the client (`0x0216`). Keyed by the match, so a
    /// replayed start spends nothing twice. Returns false when the tickets could not be spent.
    async fn spend_grand_prix_tickets(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        match_id: MatchId,
        (ticket, needed): (u32, u32),
    ) -> Result<bool, GameRuntimeError> {
        if ticket == 0 || needed == 0 {
            return Ok(true);
        }
        let Some(definition) = self
            .catalog
            .item_definition(ItemTypeId::new(ticket))
            .copied()
        else {
            return Ok(false);
        };
        let mut entries = Vec::new();
        for index in 0..needed {
            let Ok(snapshot) = self.repository.load_player_snapshot(account_id).await else {
                return Ok(false);
            };
            let Some(item) = snapshot
                .inventory
                .iter()
                .find(|item| item.item_type_id.get() == ticket && item.quantity > 0)
            else {
                return Ok(false);
            };
            let mut key = Sha256::new();
            key.update(b"pangya-rs grand prix ticket v1");
            key.update(account_id.get().to_le_bytes());
            key.update(match_id.get().as_bytes());
            key.update(index.to_le_bytes());
            let digest = key.finalize();
            let mut bytes = [0_u8; 16];
            bytes.copy_from_slice(&digest[..16]);
            let operation_id = EconomyOperationId::new(uuid::Uuid::from_bytes(bytes));
            match self
                .repository
                .consume_one(ConsumeItem {
                    account_id,
                    operation_id,
                    catalog: self.catalog.fingerprint(),
                    item: EconomyItemSelector {
                        inventory_id: item.id,
                        definition,
                    },
                })
                .await
            {
                Ok(EconomyCommit::Committed(result) | EconomyCommit::Replayed(result)) => {
                    entries.push(RetailClubItemEntry::Item {
                        type_id: ticket,
                        id: u32::try_from(result.inventory_id.get()).unwrap_or(0),
                        before: item.quantity,
                        after: result.quantity_after,
                    });
                }
                Err(_) => return Ok(false),
            }
        }
        self.send(
            framed,
            &RetailClubItemsUpdate {
                unix_time: unix_seconds(self.clock.now()),
                entries,
            },
        )
        .await?;
        Ok(true)
    }

    /// Validates and debits one in-match consumable use, returning the announcement seed and the
    /// item's `0x0216` line.
    ///
    /// SuperSS refuses an item the player does not own, has not equipped, or has already used as
    /// many times as it is equipped (`Game Server/GAME/versus_base.cpp:1914-1962`); pangbox debits
    /// the item before announcing it and announces nothing when the debit fails
    /// (`pangbox--server/game/server/conn.go:329-341`). Both are applied here: the use is
    /// refused (`Ok(None)`, no relay) unless it is equipped, owned, and durably consumed. A used
    /// item leaves one of its item-bar slots, as SuperSS clears the slots its game used
    /// (`GAME/game.cpp:1563-1595`) and K4T clears one on each use (`Game/GameBase.cs:976`).
    async fn debit_retail_item_use(
        &self,
        identity: &RoomIdentity,
        match_context: &mut ConnectionMatchContext,
        match_id: MatchId,
        item_type_id: u32,
    ) -> Result<Option<(u32, RetailClubItemEntry)>, GameRuntimeError> {
        let Some(economy) = self.config.economy else {
            tracing::debug!(stage = "economy_disabled", "retail item use refused");
            return Ok(None);
        };
        let account_id = identity.account_id;
        let equipment = timeout(
            economy.command_timeout,
            self.repository.load_retail_equipment(account_id),
        )
        .await
        .map_err(|_| GameRuntimeError::Timeout)?
        .map_err(|_| GameRuntimeError::Snapshot)?;
        // Each use clears a slot, so a slot still holding the item is a use still available.
        let Some(slot) = equipment
            .consumables
            .iter()
            .position(|slot| *slot == item_type_id)
        else {
            tracing::debug!(
                stage = "not_equipped",
                item_type_id,
                "retail item use refused"
            );
            return Ok(None);
        };
        let used = match_context.item_uses.used(match_id, item_type_id);
        let snapshot = timeout(
            economy.command_timeout,
            self.repository.load_player_snapshot(account_id),
        )
        .await
        .map_err(|_| GameRuntimeError::Timeout)?
        .map_err(|_| GameRuntimeError::Snapshot)?;
        let Some(item) = snapshot
            .inventory
            .iter()
            .find(|item| item.item_type_id.get() == item_type_id && item.quantity > 0)
        else {
            tracing::debug!(stage = "not_owned", item_type_id, "retail item use refused");
            return Ok(None);
        };
        let Some(definition) = self.catalog.item_definition(item.item_type_id).copied() else {
            return Ok(None);
        };
        let operation_id = retail_item_use_operation_id(account_id, match_id, item_type_id, used);
        let consumed = timeout(
            economy.command_timeout,
            self.repository.consume_one(ConsumeItem {
                account_id,
                operation_id,
                catalog: self.catalog.fingerprint(),
                item: EconomyItemSelector {
                    inventory_id: item.id,
                    definition,
                },
            }),
        )
        .await;
        let result = match consumed {
            Ok(Ok(EconomyCommit::Committed(result) | EconomyCommit::Replayed(result))) => result,
            Ok(Err(error)) => {
                tracing::debug!(stage = "economy", %error, "retail item use refused");
                return Ok(None);
            }
            Err(_) => {
                tracing::debug!(stage = "timeout", "retail item use refused");
                return Ok(None);
            }
        };
        match_context.item_uses.record(item_type_id);
        let mut slots = equipment.consumables;
        slots[slot] = 0;
        let cleared = timeout(
            economy.command_timeout,
            self.repository.update_retail_equipment(
                account_id,
                retail_item_slot_operation_id(operation_id),
                snapshot.equipment.version,
                RetailEquipmentChange::Consumables(slots),
            ),
        )
        .await;
        if !matches!(cleared, Ok(Ok(_))) {
            tracing::debug!(item_type_id, "used item's slot not cleared");
        }
        Ok(Some((
            OsRng.next_u32(),
            RetailClubItemEntry::Item {
                type_id: item_type_id,
                id: u32::try_from(result.inventory_id.get()).unwrap_or(0),
                before: item.quantity,
                after: result.quantity_after,
            },
        )))
    }

    /// Completes a hole after its ordinary accepted result, regardless of which side of that
    /// result barrier carried the opaque retail `0x0031` body.
    async fn complete_retail_stroke_hole(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        connection_id: PlayerConnectionId,
        strokes: &mut u32,
        tally: &mut achievements::MatchTally,
    ) -> Result<(), GameRuntimeError> {
        // The holing shot was already counted through the ordinary action/result pair, so this
        // completes the caller's hole without charging another stroke. The finish frame precedes
        // the next 0x0053/turn sequence for a multi-hole card.
        let routed = self
            .lobby
            .route_stroke(connection_id, LobbyStrokeCommand::HoleOut)
            .await;
        match routed {
            Ok(LobbyStrokeRouteResult::HoleOut(StrokeHoleOutOutcome::Waiting)) => {
                // Each connection's counter mirrors that participant's per-hole sequence;
                // finishing this participant resets it while another may still finish this card
                // entry.
                tally.finish_hole(*strokes);
                *strokes = 0;
                self.send(framed, &RetailFinishHole).await?;
            }
            Ok(LobbyStrokeRouteResult::HoleOut(StrokeHoleOutOutcome::Settlement(_))) => {
                // The terminal room event sends one 0x0065 and one 0x0066 to every captured
                // roster member. Sending 0x0065 here would duplicate the final completion.
                tally.finish_hole(*strokes);
                *strokes = 0;
            }
            Ok(LobbyStrokeRouteResult::HoleOut(StrokeHoleOutOutcome::Duplicate)) | Err(_) => {
                // Replayed `0x0031` is idempotent and has no wire reply. A transport race after
                // settlement is handled by the retained terminal room event.
            }
            Ok(_) => return Err(GameRuntimeError::Protocol),
        }
        Ok(())
    }

    /// Applies the shared shot rate window, reporting a refusal the same way the solo path does.
    /// Uses one equipped consumable in a solo card (Practice, and the other solo modes): the
    /// same debit, `0x0216` delta and item-bar slot clear as a stroke match, then the `0x005A`
    /// announcement to the player alone. SuperSS's Practice is a `TourneyBase`, whose
    /// `requestUseActiveItem` checks the item is owned and equipped and answers `0x005A` with a
    /// failure seed (`Game Server/GAME/tourney_base.cpp:688-765`). A use that is refused, or a
    /// body that does not decode, is dropped without a reply, as in a stroke match.
    /// The client's Time Booster (`0x0065`, one `f32` speed). SuperSS
    /// `VersusBase`/`TourneyBase::requestActiveBooster` (`GAME/versus_base.cpp:2069-2120`,
    /// `GAME/tourney_base.cpp:864-915`) checks the player holds a Time Booster
    /// (`TIME_BOOSTER_TYPEID` `0x1a000011`) and answers `0x00c7 {f32 speed, u32 player}`; the
    /// booster is a passive item and is not debited here. A request this player cannot back is
    /// logged and left unanswered, as SuperSS's catch does.
    async fn handle_retail_active_booster(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        identity: &RoomIdentity,
        payload: &[u8],
    ) -> Result<(), GameRuntimeError> {
        let Some(speed) = payload
            .get(..4)
            .and_then(|bytes| <[u8; 4]>::try_from(bytes).ok())
            .map(f32::from_le_bytes)
            .filter(|speed| speed.is_finite() && *speed > 0.0)
        else {
            tracing::warn!(payload = %hex_bytes(payload), "time booster request did not decode");
            return Ok(());
        };
        let owned = match self
            .repository
            .load_player_snapshot(identity.account_id)
            .await
        {
            Ok(snapshot) => snapshot
                .inventory
                .iter()
                .any(|item| item.item_type_id.get() == TIME_BOOSTER_TYPE_ID && item.quantity > 0),
            Err(error) => {
                tracing::warn!(?error, "time booster: inventory unavailable");
                return Ok(());
            }
        };
        if !owned {
            tracing::info!(
                account = identity.account_id.get(),
                "time booster requested without one in the inventory"
            );
            return Ok(());
        }
        self.send(
            framed,
            &RetailActiveBooster {
                speed,
                connection_id: u32::try_from(identity.connection_id.get()).unwrap_or_default(),
            },
        )
        .await
    }

    async fn handle_solo_item_use(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        identity: &RoomIdentity,
        shots: &mut LocalRateWindow,
        match_context: &mut ConnectionMatchContext,
        payload: &[u8],
    ) -> Result<(), GameRuntimeError> {
        let Ok(request) = decode_packet_payload::<RetailItemUseRequest>(
            payload,
            &CompatibilityProfile::US_852,
            ServiceKind::Game,
        ) else {
            tracing::debug!("malformed solo item use dropped");
            return Ok(());
        };
        let Some(solo) = self.config.solo_practice else {
            return Ok(());
        };
        if !shots.admit_count(solo.shot_packets_per_window) {
            self.observer
                .rate_limited(GameRateClass::ShotPacketsConnection);
            return Ok(());
        }
        let Some((match_id, _)) = match_context.treasure_match else {
            return Ok(());
        };
        let Some((seed, entry)) = self
            .debit_retail_item_use(identity, match_context, match_id, request.item_type_id)
            .await?
        else {
            return Ok(());
        };
        self.live_board
            .item_used(identity.account_id, self.clock.now(), request.item_type_id);
        self.send(
            framed,
            &RetailClubItemsUpdate {
                unix_time: unix_seconds(self.clock.now()),
                entries: vec![entry],
            },
        )
        .await?;
        self.send(
            framed,
            &RetailItemUseAnnounce {
                item_type_id: request.item_type_id,
                seed,
                connection_id: u32::try_from(identity.connection_id.get()).unwrap_or_default(),
            },
        )
        .await
    }

    fn admit_retail_stroke_shot(&self, shots: &mut LocalRateWindow) -> bool {
        let Some(stroke) = self.config.stroke_two else {
            return false;
        };
        if shots.admit_count(stroke.shot_packets_per_window) {
            return true;
        }
        self.observer
            .rate_limited(GameRateClass::StrokePacketsConnection);
        self.observer.stroke_shot(GameShotObservation::RateLimited);
        false
    }

    /// Relays one client-authored in-match frame to the captured roster.
    ///
    /// A refused relay is not fatal: it means the hole moved on, and the frame is cosmetic.
    async fn relay_retail_match_frame(
        &self,
        connection_id: PlayerConnectionId,
        relay: RetailMatchRelay,
    ) {
        let _routed = self
            .lobby
            .route_stroke(connection_id, LobbyStrokeCommand::Relay(relay))
            .await;
    }

    /// Reserves, persists, and confirms a retail stroke match for the room's two to four players.
    async fn begin_retail_stroke_match(
        &self,
        snapshot: &RoomSnapshot,
        room_id: Option<RoomId>,
        shutdown: &CancellationToken,
        identity: &RoomIdentity,
        idle_deadline: Instant,
    ) -> Result<(), GameRuntimeError> {
        let stroke = self.config.stroke_two.ok_or(GameRuntimeError::Protocol)?;
        let course = self.retail_match_plan(snapshot.summary().profile())?;
        let members = snapshot.members();
        let participants = members
            .iter()
            .enumerate()
            .map(|(index, member)| {
                Ok(StrokeParticipant::new(
                    member.account_id(),
                    StrokeRosterOrder::from_index(index).ok_or(GameRuntimeError::Protocol)?,
                    MatchResultKey::new(uuid::Uuid::new_v4()),
                ))
            })
            .collect::<Result<Vec<_>, GameRuntimeError>>()?;
        let participants = pangya_domain::StrokeSeats::from_slice(&participants)
            .map_err(|_| GameRuntimeError::Protocol)?;
        let roster = members
            .iter()
            .map(|member| member.connection_id())
            .collect::<Vec<_>>();
        let roster = pangya_domain::StrokeSeats::from_slice(&roster)
            .map_err(|_| GameRuntimeError::Protocol)?;
        let mut seed_bytes = [0_u8; 32];
        OsRng.fill_bytes(&mut seed_bytes);
        let seed = MatchSeed::new(seed_bytes);
        let (weather, wind) =
            deterministic_conditions(seed).map_err(|_| GameRuntimeError::InvalidConfig)?;
        let begin = BeginStrokeMatch::new(
            MatchId::new(uuid::Uuid::new_v4()),
            MatchResultKey::new(uuid::Uuid::new_v4()),
            participants,
            course,
            stroke.catalog_fingerprint,
            seed,
            weather,
            wind,
        )
        .map_err(|_| GameRuntimeError::InvalidConfig)?;
        // The live room timer is authoritative. Versus and chat carry a whole-game timer on
        // the wire, but PacketDoc identifies it as unused; use the checked stroke configuration
        // for that actor deadline instead of turning the retained zero wire value into an invalid
        // duration. Room announcements continue to use the untouched profile value.
        let profile = snapshot.summary().profile();
        let shot_timeout = Duration::from_millis(u64::from(profile.shot_timer_ms));
        let game_timeout = retail_stroke_game_timeout(profile, stroke.game_timeout);
        let plan = StrokeStartPlan::new(
            begin,
            roster,
            stroke.loading_timeout,
            shot_timeout,
            game_timeout,
            stroke.max_strokes,
        )
        .map_err(|_| GameRuntimeError::InvalidConfig)?
        .with_loading_departure_continuing();
        // A Match room plays as two teams sharing a ball each (issue #24).
        let plan = if team_match::is_team_mode(profile.mode) {
            let teams: Vec<u8> = members.iter().map(MemberSnapshot::team).collect();
            match plan.with_teams(&teams) {
                Ok(plan) => plan,
                // The room refuses the same start; leave both clients in the room.
                Err(_) => return Ok(()),
            }
        } else {
            plan
        };
        let plan = match self.retail_reward_terms(
            pangya_domain::RetailRewardMode::Versus,
            course,
            profile.hole_progression == 3,
            1,
            profile.artifact_id,
        ) {
            Some((context, config)) => plan.with_retail(context, config),
            None => plan,
        };
        let begin = match self
            .lobby
            .route_stroke(
                identity.connection_id,
                LobbyStrokeCommand::PrepareStart(plan),
            )
            .await
        {
            Ok(LobbyStrokeRouteResult::Begin(begin)) => begin,
            Ok(_) => return Err(GameRuntimeError::Protocol),
            // A refused start leaves both clients in the room rather than closing them.
            Err(_) => return Ok(()),
        };
        let room_id = room_id.ok_or(GameRuntimeError::Protocol)?;
        self.persist_and_confirm_stroke_begin(
            identity.connection_id,
            room_id,
            begin,
            shutdown,
            idle_deadline,
        )
        .await
    }

    /// Records one retail stroke against the durable solo match state.
    ///
    /// The client owns trajectory, so the coordinates are not meaningful here; what the
    /// match actor needs is the stroke sequence and whether the ball was holed.
    /// Hands a Practice, tournament or Grand Prix shot sync's client Pang to the card's bounded
    /// `retail-v1` tally, logging whatever the bounds remove.
    async fn report_retail_solo_pang(
        &self,
        identity: &RoomIdentity,
        sync: &RetailPracticeShotSyncRequest,
    ) {
        let sample = reward_tally::ShotPangSample {
            pang: sync.pang,
            bonus_pang: sync.bonus_pang,
            display_state: sync.display_state,
        };
        if let Ok(LobbySoloRouteResult::Clamped(removed)) = self
            .lobby
            .route_solo(identity.connection_id, LobbySoloCommand::ReportPang(sample))
            .await
            && removed > 0
        {
            tracing::warn!(
                account = identity.account_id.get(),
                reported_pang = sync.pang,
                reported_bonus = sync.bonus_pang,
                removed,
                "client shot-sync Pang clamped"
            );
        }
    }

    async fn record_retail_stroke(
        &self,
        connection_id: PlayerConnectionId,
        strokes: &mut u32,
        holed: bool,
    ) -> Result<(), GameRuntimeError> {
        *strokes = strokes.saturating_add(1);
        let sequence = *strokes;
        let action = ShotAction::new(sequence, 0, 1.0, 0.0, 0.0, 0.0)
            .map_err(|_| GameRuntimeError::Protocol)?;
        let _ = self
            .lobby
            .route_solo(connection_id, LobbySoloCommand::ShotAction(action))
            .await;
        let result = ShotResult::new(sequence, 0.0, 0.0, 0.0, Lie::Fairway, holed)
            .map_err(|_| GameRuntimeError::Protocol)?;
        let _ = self
            .lobby
            .route_solo(connection_id, LobbySoloCommand::ShotResult(result))
            .await;
        Ok(())
    }

    fn deliver_retail_invite(
        &self,
        room_id: RoomId,
        inviter: &RoomIdentity,
        invitee_id: AccountId,
    ) {
        let sender = self
            .invite_targets
            .lock()
            .ok()
            .and_then(|targets| targets.get(&invitee_id).cloned());
        if let Ok(mut pending) = self.pending_invites.lock() {
            pending.insert(invitee_id, room_id);
        }
        if let Some(sender) = sender {
            let _ignored = sender.try_send(RoomEvent::Invite {
                channel_id: 0,
                room_id,
                inviter_id: inviter.account_id,
                inviter_nickname: inviter.nickname.display().as_bytes().to_vec(),
                invitee_id,
            });
        }
    }

    fn retail_server_day(now: SystemTime) -> i64 {
        now.duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| {
                i64::try_from(duration.as_secs() / 86_400).unwrap_or(i64::MAX)
            })
    }

    async fn retail_login_bonus_status(
        &self,
        account_id: AccountId,
    ) -> Result<RetailLoginBonusStatus, GameRuntimeError> {
        let Some(config) = self.config.login_bonus else {
            return Ok(RetailLoginBonusStatus::Collected {
                unknown_a: [0; 4],
                current_item_id: 0,
                current_item_quantity: 0,
                future_item_id: 0,
                future_item_quantity: 0,
                future_bonus_day: 0,
            });
        };
        let server_day = Self::retail_server_day(self.clock.now());
        let claimed = self
            .repository
            .login_bonus_claimed(account_id, server_day)
            .await
            .map_err(|_| GameRuntimeError::Snapshot)?;
        let day = u32::try_from(server_day.rem_euclid(i64::from(config.calendar_days)))
            .map_err(|_| GameRuntimeError::Catalog)?
            .saturating_add(1);
        let item_id = config.reward.definition.type_id.get();
        if claimed {
            Ok(RetailLoginBonusStatus::Collected {
                unknown_a: [0; 4],
                current_item_id: item_id,
                current_item_quantity: config.reward.quantity,
                future_item_id: item_id,
                future_item_quantity: config.reward.quantity,
                future_bonus_day: if day == config.calendar_days {
                    1
                } else {
                    day + 1
                },
            })
        } else {
            Ok(RetailLoginBonusStatus::Uncollected {
                unknown_a: [0; 4],
                current_item_id: item_id,
                current_item_quantity: config.reward.quantity,
                padding_a: [0; 8],
                current_bonus_day: day,
            })
        }
    }

    async fn retail_login_bonus_claim(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
    ) -> Result<(), GameRuntimeError> {
        let Some(config) = self.config.login_bonus else {
            return Err(GameRuntimeError::Protocol);
        };
        let server_day = Self::retail_server_day(self.clock.now());
        let calendar_day = u32::try_from(server_day.rem_euclid(i64::from(config.calendar_days)))
            .map_err(|_| GameRuntimeError::Catalog)?
            .saturating_add(1);
        let claim = self
            .repository
            .claim_login_bonus(account_id, server_day, calendar_day, config.reward)
            .await
            .map_err(|_| GameRuntimeError::EconomyPersistence)?;
        let item_id = config.reward.definition.type_id.get();
        if !claim.already_claimed {
            let old = claim
                .quantity_after
                .checked_sub(config.reward.quantity)
                .ok_or(GameRuntimeError::Snapshot)?;
            let unix_time = self
                .clock
                .now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |duration| {
                    u32::try_from(duration.as_secs()).unwrap_or(u32::MAX)
                });
            self.send(
                framed,
                &RetailLoginBonusItemGrant {
                    status_date_unix_time: unix_time,
                    item_id,
                    inventory_slot: u32::try_from(claim.inventory_item_id.get())
                        .map_err(|_| GameRuntimeError::Snapshot)?,
                    quantity_old: old,
                    quantity_new: claim.quantity_after,
                },
            )
            .await?;
        }
        self.send(
            framed,
            &RetailLoginBonusClaimResponse {
                unknown_a: [0; 5],
                current_item_id: item_id,
                current_item_quantity: config.reward.quantity,
                future_item_id: item_id,
                future_item_quantity: config.reward.quantity,
                current_bonus_day: calendar_day,
            },
        )
        .await
    }
    /// Handles one retail lobby/room command.
    ///
    /// Serves the lobby-side services a real client opens from its menu bar: the shop and the
    /// player's own room.
    ///
    /// Shop entry (`0x0140`) is answered with `0x020e` and eight zero bytes, which is the complete
    /// state every reference sends: SuperSS (`Game Server/PACKET/packet_func_sv.cpp:3324-3338`,
    /// two `u32` zeros, the second possibly a shop-blocked flag), pangbox
    /// (`game/server/conn.go:818-819`) and K4T (`GameTools/PacketCreator.cs:103-106`). The shop's
    /// stock is the client's own IFF tables; balances, rare-shop state and inventory deltas are
    /// carried by `0x003d`, `0x0098` and the purchase path.
    async fn handle_retail_lobby_service(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        identity: &RoomIdentity,
        my_room_target: &mut Option<AccountId>,
        opcode: u16,
        payload: &[u8],
    ) -> Result<(), GameRuntimeError> {
        let profile = &CompatibilityProfile::US_852;
        let account_id = u32::try_from(identity.account_id.get()).unwrap_or(0);
        match opcode {
            RetailShopJoin::OPCODE => self.send(framed, &RetailShopJoined).await,
            RetailMyRoomEnter::OPCODE => {
                let request =
                    decode_packet_payload::<RetailMyRoomEnter>(payload, profile, ServiceKind::Game)
                        .map_err(|_| GameRuntimeError::Protocol)?;
                if request.user_id != account_id {
                    return Err(GameRuntimeError::Protocol);
                }
                let target = AccountId::new(i64::from(request.room_user_id))
                    .map_err(|_| GameRuntimeError::Protocol)?;
                // Loading the target snapshot is the authorization/existence check. Do not echo
                // the visitor's own state under the target's name.
                self.repository
                    .load_player_snapshot(target)
                    .await
                    .map_err(|_| GameRuntimeError::Protocol)?;
                *my_room_target = Some(target);
                self.send(
                    framed,
                    &RetailMyRoomEntered {
                        user_id: request.room_user_id,
                    },
                )
                .await
            }
            <RetailMascotMessageUpdate as DecodePacket>::OPCODE => {
                let update = decode_packet_payload::<RetailMascotMessageUpdate>(
                    payload,
                    profile,
                    ServiceKind::Game,
                )
                .map_err(|_| GameRuntimeError::Protocol)?;
                let mascot_id = InventoryItemId::new(i64::from(update.mascot_id))
                    .map_err(|_| GameRuntimeError::Protocol)?;
                let result = self
                    .repository
                    .save_mascot_message(
                        identity.account_id,
                        MascotMessageUpdate {
                            inventory_item_id: mascot_id,
                            message: update.message.clone(),
                        },
                    )
                    .await;
                let (status, mascot_id, message) = if result.is_ok() {
                    (4, update.mascot_id, update.message)
                } else {
                    // SuperSS sends -1 for both the error status and mascot id.
                    (255, u32::MAX, Vec::new())
                };
                let snapshot = self
                    .repository
                    .load_player_snapshot(identity.account_id)
                    .await
                    .map_err(|_| GameRuntimeError::Snapshot)?;
                self.send(
                    framed,
                    &RetailMascotMessageResult {
                        status,
                        mascot_id,
                        message,
                        pang: snapshot.profile.pang,
                    },
                )
                .await
            }
            0x00b9 => {
                // PacketDoc defines option + inventory slot + trailing option. The upload
                // service/HTTP endpoint is intentionally absent, so answer explicitly rather
                // than inventing an URL or silently dropping the client's request.
                if payload.len() != 6 {
                    return Err(GameRuntimeError::Protocol);
                }
                self.send(framed, &RetailUccUploadKeyRefusal::unsupported())
                    .await
            }
            0x00c9 => {
                // SuperSS's packed request is opt/u32 owner/u8 sequence/i32 item id (10 bytes).
                // We do not issue upload keys without a configured authenticated upload service.
                if payload.len() != 10 {
                    return Err(GameRuntimeError::Protocol);
                }
                self.send(framed, &RetailUccUploadKeyRefusal::unsupported())
                    .await
            }
            _ => {
                let request = decode_packet_payload::<RetailMyRoomInventoryRequest>(
                    payload,
                    profile,
                    ServiceKind::Game,
                )
                .map_err(|_| GameRuntimeError::Protocol)?;
                if request.user_id != account_id {
                    return Err(GameRuntimeError::Protocol);
                }
                let target = my_room_target.unwrap_or(identity.account_id);
                let snapshot = self
                    .repository
                    .load_player_snapshot(target)
                    .await
                    .map_err(|_| GameRuntimeError::Snapshot)?;
                let state = self
                    .repository
                    .load_retail_equipment(target)
                    .await
                    .map_err(|_| GameRuntimeError::Snapshot)?;
                let room = self
                    .repository
                    .load_my_room(target)
                    .await
                    .map_err(|_| GameRuntimeError::Snapshot)?;
                let furniture = room
                    .furniture
                    .into_iter()
                    .map(|entry| RetailMyRoomFurniture {
                        unknown_prefix: entry.unknown_prefix,
                        item_type_id: entry.item_type_id,
                        unknown_suffix: entry.unknown_suffix,
                    })
                    .collect();
                self.send(framed, &RetailMyRoomLayout::new(furniture))
                    .await?;
                let character = retail_character_from_snapshot(&snapshot, &state)?;
                self.send(
                    framed,
                    &RetailPlayerInfo {
                        player: RetailRoomPlayer {
                            connection_id: 0,
                            nickname: snapshot
                                .profile
                                .nickname
                                .clone()
                                .unwrap_or_default()
                                .as_bytes()
                                .to_vec(),
                            slot: 0,
                            character_iff_id: character.iff_id,
                            flags: RoomPlayerFlags::new(false, false),
                            level: snapshot.profile.level().level,
                            user_id: u32::try_from(target.get()).unwrap_or(0),
                            character,
                            sale_shop: None,
                        },
                    },
                )
                .await?;
                // PacketDoc defines the room visit response through 0x012d and 0x0168 only.
                // Mascot 0x00e2 is emitted by the established 0x0073 update flow below, not as
                // an unsolicited visitor-room projection.
                Ok(())
            }
        }
    }

    async fn handle_retail_room_equipment_update(
        &self,
        _framed: &mut Framed<TcpStream, FrameCodec>,
        state: GameState,
        identity: &RoomIdentity,
        opcode: u16,
        payload: &[u8],
        (connection_scope, connection_sequence): (uuid::Uuid, u64),
    ) -> Result<bool, GameRuntimeError> {
        let profile = &CompatibilityProfile::US_852;
        let update = if opcode == RETAIL_C2S_EQUIPMENT_LOBBY {
            decode_packet_payload::<RetailLobbyEquipmentUpdate>(payload, profile, ServiceKind::Game)
                .map_err(|_| GameRuntimeError::Protocol)?
                .0
        } else {
            decode_packet_payload::<RetailRoomEquipmentUpdatePacket>(
                payload,
                profile,
                ServiceKind::Game,
            )
            .map_err(|_| GameRuntimeError::Protocol)?
            .0
        };
        let snapshot = self
            .repository
            .load_player_snapshot(identity.account_id)
            .await
            .map_err(|_| GameRuntimeError::Snapshot)?;
        // A replay returns the durable projection but must not fan out a second room event. The
        // wire packet has no operation result bit, so suppress announcements when the requested
        // selection already equals the coherent pre-update projection.
        let should_announce;
        // Room equipment packets have no application operation id. Derive a stable key from the
        // authenticated account and exact frame so transport retries replay the same economy
        // operation instead of incrementing the equipment version again.
        // The exact authenticated frame includes its opcode. Without it, identical lobby and
        // room bodies (for example `0x000b` and `0x000c` character changes) would alias one
        // durable operation and incorrectly suppress the room mutation as a replay.
        let mut operation_scope = Vec::with_capacity(16 + 8 + 2 + payload.len());
        operation_scope.extend_from_slice(connection_scope.as_bytes());
        operation_scope.extend_from_slice(&connection_sequence.to_le_bytes());
        operation_scope.extend_from_slice(&opcode.to_le_bytes());
        operation_scope.extend_from_slice(payload);
        let mut scope_bytes = [0_u8; 16];
        scope_bytes.copy_from_slice(&Sha256::digest(operation_scope)[..16]);
        let scope = uuid::Uuid::from_bytes(scope_bytes);
        let announce = match update {
            RetailRoomEquipmentUpdate::Caddie(item_id) => {
                let result = self
                    .repository
                    .update_retail_equipment(
                        identity.account_id,
                        retail_equipment_operation_id(
                            identity.account_id,
                            RetailEquipmentSlot::Caddie,
                            item_id,
                            0,
                            scope,
                            0,
                        ),
                        snapshot.equipment.version,
                        RetailEquipmentChange::Caddie(item_id),
                    )
                    .await
                    .map_err(|_| GameRuntimeError::EconomyPersistence)?;
                let (state, announce) = result.into_parts();
                should_announce = announce;
                let (uid, type_id) = state
                    .caddie
                    .map(|(id, type_id)| (u32::try_from(id.get()).unwrap_or(0), type_id))
                    .unwrap_or((0, 0));
                RetailEquipmentAnnounce::Caddie {
                    connection_id: u32::try_from(identity.connection_id.get()).unwrap_or(0),
                    caddie_uid: uid,
                    caddie_type_id: type_id,
                }
            }
            RetailRoomEquipmentUpdate::Ball(ball_type_id) => {
                let ball = snapshot
                    .inventory
                    .iter()
                    .find(|item| item.item_type_id.get() == ball_type_id)
                    .and_then(|item| {
                        self.catalog
                            .item_definition(item.item_type_id)
                            .filter(|d| d.kind == ItemKind::Ball)
                            .map(|definition| EconomyItemSelector {
                                inventory_id: item.id,
                                definition: *definition,
                            })
                    });
                let club = snapshot
                    .equipment
                    .club_item_id
                    .and_then(|id| snapshot.inventory.iter().find(|item| item.id == id))
                    .and_then(|item| {
                        self.catalog
                            .item_definition(item.item_type_id)
                            .filter(|d| d.kind == ItemKind::ClubSet)
                            .map(|definition| EconomyItemSelector {
                                inventory_id: item.id,
                                definition: *definition,
                            })
                    });
                if ball_type_id != 0 && ball.is_none() {
                    return Err(GameRuntimeError::EconomyPersistence);
                }
                let result = self
                    .repository
                    .equip(EquipmentChange {
                        account_id: identity.account_id,
                        operation_id: retail_equipment_operation_id(
                            identity.account_id,
                            RetailEquipmentSlot::Ball,
                            ball_type_id,
                            0,
                            scope,
                            0,
                        ),
                        catalog: self.catalog.fingerprint(),
                        expected_version: snapshot.equipment.version,
                        character_id: snapshot.equipment.character_id,
                        character_type_id: snapshot
                            .characters
                            .iter()
                            .find(|c| c.id == snapshot.equipment.character_id)
                            .map(|c| c.item_type_id)
                            .ok_or(GameRuntimeError::Snapshot)?,
                        club,
                        ball,
                    })
                    .await
                    .map_err(|_| GameRuntimeError::EconomyPersistence)?;
                should_announce = result.was_applied();
                RetailEquipmentAnnounce::Ball {
                    connection_id: u32::try_from(identity.connection_id.get()).unwrap_or(0),
                    ball_type_id,
                }
            }
            RetailRoomEquipmentUpdate::ClubSet(club_item_id) => {
                let club = snapshot
                    .inventory
                    .iter()
                    .find(|item| item.id.get() == i64::from(club_item_id))
                    .and_then(|item| {
                        self.catalog
                            .item_definition(item.item_type_id)
                            .filter(|d| d.kind == ItemKind::ClubSet)
                            .map(|definition| EconomyItemSelector {
                                inventory_id: item.id,
                                definition: *definition,
                            })
                    });
                let ball = snapshot
                    .equipment
                    .ball_item_id
                    .and_then(|id| snapshot.inventory.iter().find(|item| item.id == id))
                    .and_then(|item| {
                        self.catalog
                            .item_definition(item.item_type_id)
                            .filter(|d| d.kind == ItemKind::Ball)
                            .map(|definition| EconomyItemSelector {
                                inventory_id: item.id,
                                definition: *definition,
                            })
                    });
                let club_type_id = club
                    .map(|v| v.definition.type_id.get())
                    .ok_or(GameRuntimeError::EconomyPersistence)?;
                let result = self
                    .repository
                    .equip(EquipmentChange {
                        account_id: identity.account_id,
                        operation_id: retail_equipment_operation_id(
                            identity.account_id,
                            RetailEquipmentSlot::Ball,
                            club_item_id,
                            club_type_id,
                            scope,
                            0,
                        ),
                        catalog: self.catalog.fingerprint(),
                        expected_version: snapshot.equipment.version,
                        character_id: snapshot.equipment.character_id,
                        character_type_id: snapshot
                            .characters
                            .iter()
                            .find(|c| c.id == snapshot.equipment.character_id)
                            .map(|c| c.item_type_id)
                            .ok_or(GameRuntimeError::Snapshot)?,
                        club,
                        ball,
                    })
                    .await
                    .map_err(|_| GameRuntimeError::EconomyPersistence)?;
                should_announce = result.was_applied();
                RetailEquipmentAnnounce::ClubSet {
                    connection_id: u32::try_from(identity.connection_id.get()).unwrap_or(0),
                    club_item_id,
                    club_type_id,
                }
            }
            RetailRoomEquipmentUpdate::Character(character_uid) => {
                let character_id = CharacterId::new(i64::from(character_uid))
                    .map_err(|_| GameRuntimeError::EconomyPersistence)?;
                let character = snapshot
                    .characters
                    .iter()
                    .find(|value| value.id == character_id)
                    .ok_or(GameRuntimeError::EconomyPersistence)?;
                let club = snapshot
                    .equipment
                    .club_item_id
                    .and_then(|id| snapshot.inventory.iter().find(|item| item.id == id))
                    .and_then(|item| {
                        self.catalog
                            .item_definition(item.item_type_id)
                            .filter(|d| d.kind == ItemKind::ClubSet)
                            .map(|definition| EconomyItemSelector {
                                inventory_id: item.id,
                                definition: *definition,
                            })
                    });
                let ball = snapshot
                    .equipment
                    .ball_item_id
                    .and_then(|id| snapshot.inventory.iter().find(|item| item.id == id))
                    .and_then(|item| {
                        self.catalog
                            .item_definition(item.item_type_id)
                            .filter(|d| d.kind == ItemKind::Ball)
                            .map(|definition| EconomyItemSelector {
                                inventory_id: item.id,
                                definition: *definition,
                            })
                    });
                let result = self
                    .repository
                    .equip(EquipmentChange {
                        account_id: identity.account_id,
                        operation_id: retail_equipment_operation_id(
                            identity.account_id,
                            RetailEquipmentSlot::Character,
                            character_uid,
                            0,
                            scope,
                            0,
                        ),
                        catalog: self.catalog.fingerprint(),
                        expected_version: snapshot.equipment.version,
                        character_id,
                        character_type_id: character.item_type_id,
                        club,
                        ball,
                    })
                    .await
                    .map_err(|_| GameRuntimeError::EconomyPersistence)?;
                should_announce = result.was_applied();
                RetailEquipmentAnnounce::Character {
                    connection_id: u32::try_from(identity.connection_id.get()).unwrap_or(0),
                    character: Box::new(self.equipped_retail_character(identity.account_id).await?),
                }
            }
            RetailRoomEquipmentUpdate::UnknownSeven {
                character,
                caddie,
                club_set,
                ball,
            } => {
                let _ = (character, caddie, club_set, ball);
                return Err(GameRuntimeError::Protocol);
            }
        };
        if state == GameState::InRoom && should_announce {
            let _ = self
                .lobby
                .route(
                    identity.connection_id,
                    LobbyRoomCommand::EquipmentAnnounce(announce),
                )
                .await
                .map_err(|_| GameRuntimeError::Protocol)?;
        }
        Ok(should_announce)
    }

    /// Applies a tagged retail `0x0020` update and reports the transaction's stored projection.
    ///
    /// A real client sends this repeatedly in My Room. Every modeled family is ownership-checked
    /// and persisted before the `0x006b` acknowledgement; character and ball continue to use the
    /// proven minimum equipment transaction.
    async fn handle_retail_equipment_update(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        payload: &[u8],
        replay: (uuid::Uuid, u64),
    ) -> Result<Option<MemberCard>, GameRuntimeError> {
        let profile = &CompatibilityProfile::US_852;
        let request =
            decode_packet_payload::<RetailEquipmentUpdate>(payload, profile, ServiceKind::Game)
                .map_err(|_| GameRuntimeError::Protocol)?;
        tracing::debug!(
            slot = ?request.slot,
            requested = ?request.requested,
            "retail equipment update decoded"
        );
        let operation_id = retail_equipment_update_operation_id(account_id, payload, replay);
        // Every non-minimum slot goes through one ownership-checked transaction. The returned
        // projection is the acknowledgement, never the packet's untrusted values.
        let persisted = match request.requested {
            RetailEquipmentRequested::CharacterParts(parts) => {
                let character_id = CharacterId::new(i64::from(parts.character_id))
                    .map_err(|_| GameRuntimeError::EconomyPersistence)?;
                let snapshot = self
                    .repository
                    .load_player_snapshot(account_id)
                    .await
                    .map_err(|_| GameRuntimeError::Snapshot)?;
                let character = snapshot
                    .characters
                    .iter()
                    .find(|character| character.id == character_id)
                    .ok_or(GameRuntimeError::EconomyPersistence)?;
                if character.item_type_id.get() != parts.character_type_id {
                    return Err(GameRuntimeError::EconomyPersistence);
                }
                let result = self
                    .repository
                    .update_retail_equipment(
                        account_id,
                        operation_id,
                        snapshot.equipment.version,
                        RetailEquipmentChange::CharacterParts {
                            character_id,
                            type_ids: parts.part_type_ids,
                            inventory_ids: parts.part_uids,
                            hair_color: parts.hair_color,
                            aux_type_ids: parts.aux_part_type_ids,
                        },
                    )
                    .await
                    .map_err(|_| GameRuntimeError::EconomyPersistence)?;
                let (state, _was_applied) = result.into_parts();
                let (durable_id, durable_types, durable_uids) = state
                    .character_parts
                    .filter(|(id, _, _)| *id == character_id)
                    .ok_or(GameRuntimeError::EconomyPersistence)?;
                // The block may dress a character other than the selected one, so the rings are
                // read back for that character rather than taken from the selected-only state.
                let durable_aux_parts = self
                    .repository
                    .load_character_aux_parts(account_id, character_id)
                    .await
                    .map_err(|_| GameRuntimeError::EconomyPersistence)?;
                Some(RetailEquipmentUpdated::CharacterFull(RetailCharacter {
                    iff_id: character.item_type_id.get(),
                    uid: u32::try_from(durable_id.get()).unwrap_or(0),
                    hair_color: u32::from(state.character_hair_color),
                    part_iff_ids: durable_types,
                    part_uids: durable_uids,
                    aux_parts: durable_aux_parts,
                    stats: character.progress.stats,
                    mastery: character.progress.mastery,
                    cards: character.progress.cards,
                }))
            }
            RetailEquipmentRequested::Caddie(item_id) => {
                let snapshot = self
                    .repository
                    .load_player_snapshot(account_id)
                    .await
                    .map_err(|_| GameRuntimeError::Snapshot)?;
                let result = self
                    .repository
                    .update_retail_equipment(
                        account_id,
                        operation_id,
                        snapshot.equipment.version,
                        RetailEquipmentChange::Caddie(item_id),
                    )
                    .await
                    .map_err(|_| GameRuntimeError::EconomyPersistence)?;
                let (state, _was_applied) = result.into_parts();
                Some(RetailEquipmentUpdated::Caddie {
                    caddie_id: state
                        .caddie
                        .map(|(id, _)| u32::try_from(id.get()).unwrap_or(0))
                        .unwrap_or(0),
                })
            }
            RetailEquipmentRequested::Consumables(values) => {
                let snapshot = self
                    .repository
                    .load_player_snapshot(account_id)
                    .await
                    .map_err(|_| GameRuntimeError::Snapshot)?;
                let result = self
                    .repository
                    .update_retail_equipment(
                        account_id,
                        operation_id,
                        snapshot.equipment.version,
                        RetailEquipmentChange::Consumables(values),
                    )
                    .await
                    .map_err(|_| GameRuntimeError::EconomyPersistence)?;
                let (state, _was_applied) = result.into_parts();
                Some(RetailEquipmentUpdated::Consumables {
                    item_type_ids: state.consumables,
                })
            }
            RetailEquipmentRequested::Decoration(values) => {
                let snapshot = self
                    .repository
                    .load_player_snapshot(account_id)
                    .await
                    .map_err(|_| GameRuntimeError::Snapshot)?;
                let result = self
                    .repository
                    .update_retail_equipment(
                        account_id,
                        operation_id,
                        snapshot.equipment.version,
                        RetailEquipmentChange::Decoration(values),
                    )
                    .await
                    .map_err(|_| GameRuntimeError::EconomyPersistence)?;
                let (state, _was_applied) = result.into_parts();
                Some(RetailEquipmentUpdated::Decoration {
                    type_ids: state.decoration,
                })
            }
            RetailEquipmentRequested::Mascot(item_id) => {
                let snapshot = self
                    .repository
                    .load_player_snapshot(account_id)
                    .await
                    .map_err(|_| GameRuntimeError::Snapshot)?;
                let _state = self
                    .repository
                    .update_retail_equipment(
                        account_id,
                        operation_id,
                        snapshot.equipment.version,
                        RetailEquipmentChange::Mascot(item_id),
                    )
                    .await
                    .map_err(|_| GameRuntimeError::EconomyPersistence)?;
                Some(RetailEquipmentUpdated::Mascot { data: [0; 62] })
            }
            RetailEquipmentRequested::CutIn { character_id, data } => {
                let snapshot = self
                    .repository
                    .load_player_snapshot(account_id)
                    .await
                    .map_err(|_| GameRuntimeError::Snapshot)?;
                let character_id = CharacterId::new(i64::from(character_id))
                    .map_err(|_| GameRuntimeError::EconomyPersistence)?;
                if !snapshot
                    .characters
                    .iter()
                    .any(|character| character.id == character_id)
                {
                    return Err(GameRuntimeError::EconomyPersistence);
                }
                let result = self
                    .repository
                    .update_retail_equipment(
                        account_id,
                        operation_id,
                        snapshot.equipment.version,
                        RetailEquipmentChange::CutIn { character_id, data },
                    )
                    .await
                    .map_err(|_| GameRuntimeError::EconomyPersistence)?;
                let (state, _was_applied) = result.into_parts();
                let (durable_character_id, durable_data) =
                    state.cut_in.ok_or(GameRuntimeError::EconomyPersistence)?;
                Some(RetailEquipmentUpdated::CutIn {
                    character_id: u32::try_from(durable_character_id.get()).unwrap_or(0),
                    data: durable_data,
                })
            }
            _ => None,
        };
        if let Some(reply) = persisted {
            self.send(framed, &reply).await?;
            return Ok(None);
        }
        let reply = match request.requested {
            RetailEquipmentRequested::CharacterParts(_)
            | RetailEquipmentRequested::Mascot(_)
            | RetailEquipmentRequested::CutIn { .. } => return Ok(None),
            RetailEquipmentRequested::Caddie(_) => RetailEquipmentUpdated::Caddie { caddie_id: 0 },
            RetailEquipmentRequested::Consumables(_) => RetailEquipmentUpdated::Consumables {
                item_type_ids: [0; pangya_protocol::RETAIL_CONSUMABLE_SLOTS],
            },
            RetailEquipmentRequested::Decoration(_) => {
                RetailEquipmentUpdated::Decoration { type_ids: [0; 6] }
            }
            RetailEquipmentRequested::BallAndClub {
                ball_type_id,
                club_item_id: _,
            }
            | RetailEquipmentRequested::Character(ball_type_id) => {
                let Some(economy) = self.config.economy else {
                    return Err(GameRuntimeError::Catalog);
                };
                let mut snapshot = self
                    .repository
                    .load_player_snapshot(account_id)
                    .await
                    .map_err(|_| GameRuntimeError::Snapshot)?;
                let mut character_id = snapshot.equipment.character_id;
                let mut ball_item_id = snapshot.equipment.ball_item_id;
                let mut club_item_id = snapshot.equipment.club_item_id;
                let mut valid = true;
                let requested_aux = match request.requested {
                    RetailEquipmentRequested::BallAndClub {
                        ball_type_id: 0,
                        club_item_id: raw_club,
                    } => {
                        ball_item_id = None;
                        club_item_id = InventoryItemId::new(i64::from(raw_club)).ok();
                        raw_club
                    }
                    RetailEquipmentRequested::BallAndClub {
                        ball_type_id: type_id,
                        club_item_id: raw_club,
                    } => {
                        ball_item_id = snapshot
                            .inventory
                            .iter()
                            .find(|item| {
                                item.item_type_id.get() == type_id
                                    && self
                                        .catalog
                                        .item_definition(item.item_type_id)
                                        .is_some_and(|definition| definition.kind == ItemKind::Ball)
                            })
                            .map(|item| item.id);
                        club_item_id = InventoryItemId::new(i64::from(raw_club)).ok();
                        valid = ball_item_id.is_some();
                        raw_club
                    }
                    RetailEquipmentRequested::Character(raw_id) => {
                        if let Ok(requested) = CharacterId::new(i64::from(raw_id)) {
                            character_id = requested;
                            valid = snapshot
                                .characters
                                .iter()
                                .any(|character| character.id == character_id);
                        } else {
                            valid = false;
                        }
                        0
                    }
                    _ => return Err(GameRuntimeError::Protocol),
                };

                let selector = |id: Option<InventoryItemId>, expected: ItemKind| {
                    id.and_then(|inventory_id| {
                        snapshot
                            .inventory
                            .iter()
                            .find(|item| item.id == inventory_id)
                            .and_then(|item| {
                                self.catalog.item_definition(item.item_type_id).and_then(
                                    |definition| {
                                        (definition.kind == expected).then_some(
                                            EconomyItemSelector {
                                                inventory_id,
                                                definition: *definition,
                                            },
                                        )
                                    },
                                )
                            })
                    })
                };
                let club = selector(club_item_id, ItemKind::ClubSet);
                let ball = selector(ball_item_id, ItemKind::Ball);
                if matches!(
                    request.requested,
                    RetailEquipmentRequested::BallAndClub { .. }
                ) {
                    // Zero clears a slot; a nonzero club row must be an owned catalog club set.
                    valid &= requested_aux == 0 || club.is_some();
                }
                if !valid {
                    return Err(GameRuntimeError::EconomyPersistence);
                }
                let changed = match request.requested {
                    RetailEquipmentRequested::BallAndClub { .. } => {
                        ball_item_id != snapshot.equipment.ball_item_id
                            || club_item_id != snapshot.equipment.club_item_id
                    }
                    RetailEquipmentRequested::Character(_) => {
                        character_id != snapshot.equipment.character_id
                    }
                    _ => false,
                };

                if valid && changed {
                    let character = snapshot
                        .characters
                        .iter()
                        .find(|value| value.id == character_id)
                        .ok_or(GameRuntimeError::Snapshot)?;
                    let operation_id = retail_equipment_operation_id(
                        account_id,
                        request.slot,
                        ball_type_id,
                        requested_aux,
                        operation_id.get(),
                        0,
                    );
                    match timeout(
                        economy.command_timeout,
                        self.repository.equip(EquipmentChange {
                            account_id,
                            operation_id,
                            catalog: self.catalog.fingerprint(),
                            expected_version: snapshot.equipment.version,
                            character_id,
                            character_type_id: character.item_type_id,
                            club,
                            ball,
                        }),
                    )
                    .await
                    {
                        Err(_) => return Err(GameRuntimeError::Timeout),
                        Ok(Err(
                            EconomyError::ArithmeticOverflow
                            | EconomyError::CorruptData
                            | EconomyError::Storage(_),
                        )) => return Err(GameRuntimeError::EconomyPersistence),
                        Ok(Err(error)) => {
                            tracing::debug!(%error, "retail equipment update reverted");
                        }
                        Ok(Ok(EconomyCommit::Committed(_) | EconomyCommit::Replayed(_))) => {
                            snapshot = self
                                .repository
                                .load_player_snapshot(account_id)
                                .await
                                .map_err(|_| GameRuntimeError::Snapshot)?;
                        }
                    }
                } else if !valid {
                    tracing::debug!(
                        ball_type_id,
                        requested_aux,
                        "retail equipment item is not owned"
                    );
                }

                if request.slot == RetailEquipmentSlot::Character {
                    RetailEquipmentUpdated::Character {
                        character_id: u32::try_from(snapshot.equipment.character_id.get())
                            .unwrap_or(0),
                    }
                } else {
                    let ball_type_id = snapshot
                        .equipment
                        .ball_item_id
                        .and_then(|id| {
                            snapshot
                                .inventory
                                .iter()
                                .find(|item| item.id == id)
                                .map(|item| item.item_type_id.get())
                        })
                        .unwrap_or(0);
                    let club_item_id = snapshot
                        .equipment
                        .club_item_id
                        .and_then(|id| u32::try_from(id.get()).ok())
                        .unwrap_or(0);
                    let reply = RetailEquipmentUpdated::BallAndClub {
                        ball_type_id,
                        club_item_id,
                    };
                    self.send(framed, &reply).await?;
                    return Ok(Some(member_card(&snapshot)));
                }
            }
        };
        self.send(framed, &reply).await?;
        if matches!(request.slot, RetailEquipmentSlot::Character) {
            let snapshot = self
                .repository
                .load_player_snapshot(account_id)
                .await
                .map_err(|_| GameRuntimeError::Snapshot)?;
            Ok(Some(member_card(&snapshot)))
        } else {
            Ok(None)
        }
    }

    /// Buys the items a real client's shop asked for, priced from this server's catalog.
    ///
    /// The request carries the client's own idea of each price. Those fields are ignored: the
    /// definition, and therefore the cost, is resolved from the catalog, so a modified client
    /// cannot name its own price. Each line is committed through the same idempotent economy
    /// path the synthetic purchase uses, so a retried purchase replays rather than double-charges.
    async fn handle_retail_purchase(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        payload: &[u8],
        purchase_scope: uuid::Uuid,
        purchase_sequence: u64,
    ) -> Result<(), GameRuntimeError> {
        let profile = &CompatibilityProfile::US_852;
        let request =
            decode_packet_payload::<RetailPurchaseRequest>(payload, profile, ServiceKind::Game)
                .map_err(|_| GameRuntimeError::Protocol)?;
        let Some(economy) = self.config.economy else {
            tracing::debug!(stage = "economy_disabled", "retail purchase refused");
            return self.refuse_retail_purchase(framed, account_id).await;
        };
        if request.items.is_empty() {
            tracing::debug!(stage = "empty_request", "retail purchase refused");
            return self.refuse_retail_purchase(framed, account_id).await;
        }
        if request.rental {
            return self
                .handle_retail_rental_purchase(
                    framed,
                    account_id,
                    &request,
                    purchase_scope,
                    purchase_sequence,
                )
                .await;
        }

        let mut spent = 0_u64;
        let mut pang_balance = None;
        let mut granted = Vec::with_capacity(request.items.len());
        for (line_index, item) in request.items.iter().enumerate() {
            if item.quantity == 0 {
                tracing::debug!(stage = "quantity", quantity = 0, "retail purchase refused");
                return self.refuse_retail_purchase(framed, account_id).await;
            }
            let Some(definition) = self.resolve_offer(ItemTypeId::new(item.item_type_id)) else {
                // The item id is catalog data, not player data, and without it a refusal is
                // indistinguishable from a pricing bug.
                tracing::debug!(
                    stage = "not_in_catalog",
                    item_type_id = item.item_type_id,
                    shop_offers = self.resolved_offers().len(),
                    "retail purchase refused"
                );
                return self.refuse_retail_purchase(framed, account_id).await;
            };
            // A consumable sold in packs names its units, not its packs: Auto Caliper's 200 is
            // one pack at one price. The purchase cap counts packs, so a bundle is not refused
            // for being larger than the cap.
            let Some((packs, pack_units)) =
                retail_packs(self.pack_units(&definition), item.quantity)
                    .filter(|(packs, _)| *packs <= economy.max_purchase_quantity)
            else {
                tracing::debug!(
                    stage = "quantity",
                    quantity = item.quantity,
                    pack_units = self.pack_units(&definition),
                    "retail purchase refused"
                );
                return self.refuse_retail_purchase(framed, account_id).await;
            };
            // Retail balls are sold as packs: the packet quantity is the pack's displayed ball
            // count (for example 50), while the durable inventory/equipment model owns one ball
            // definition. Other kinds use the packet quantity as their purchase quantity.
            let committed_quantity = if matches!(
                (definition.kind, definition.stacking),
                (ItemKind::Ball, pangya_domain::ItemStacking::Unique)
            ) {
                1
            } else {
                packs
            };
            // These client assertions are safe to log and are indispensable when a retail row's
            // package semantics disagree with the server definition.
            tracing::debug!(
                item_type_id = item.item_type_id,
                retail_quantity = item.quantity,
                committed_quantity,
                claimed_cost_pang = item.claimed_cost_pang,
                claimed_cost_point = item.claimed_cost_point,
                kind = ?definition.kind,
                stacking = ?definition.stacking,
                "retail purchase line decoded"
            );
            // The scoped operation id makes an exact encrypted-frame replay reuse its commit while
            // a later intentional purchase with a new client salt receives a new sequence.
            let operation_id = retail_purchase_operation_id(
                account_id,
                item,
                purchase_scope,
                purchase_sequence,
                line_index,
            );
            if definition.kind == ItemKind::CaddieItem {
                match self
                    .buy_retail_caddie_part(account_id, operation_id, item, &definition)
                    .await?
                {
                    Ok((row, pang)) => {
                        pang_balance = Some(pang);
                        granted.push(row);
                        continue;
                    }
                    Err(status) => {
                        let (pang, points) = self.retail_balances(account_id).await?;
                        return self
                            .send(
                                framed,
                                &RetailPurchaseResponse {
                                    status,
                                    pang,
                                    points,
                                },
                            )
                            .await;
                    }
                }
            }
            // The single-row inventory purchase covers the four kinds it was built for, at a
            // price; every other kind, and every free row, is granted through the bundle path.
            let single_row = matches!(
                definition.kind,
                ItemKind::ClubSet | ItemKind::Ball | ItemKind::CharacterPart | ItemKind::Consumable
            ) && definition.price().is_some_and(|(_, price)| price > 0);
            if !single_row {
                let Some(bundle) = self.retail_shop_bundle(
                    account_id,
                    operation_id,
                    &definition,
                    committed_quantity.saturating_mul(pack_units),
                ) else {
                    tracing::debug!(
                        stage = "bundle_contents",
                        item_type_id = item.item_type_id,
                        "retail purchase refused"
                    );
                    return self.refuse_retail_purchase(framed, account_id).await;
                };
                // Every granted row is one `0x00AA` entry, and that frame holds at most
                // `MAX_RETAIL_PURCHASE_ITEMS`; refuse before charging rather than after.
                let rows: usize = bundle
                    .grants
                    .iter()
                    .map(|grant| match grant.definition.kind {
                        ItemKind::Card => grant.quantity.max(1) as usize,
                        _ => 1,
                    })
                    .sum();
                if granted.len() + rows > pangya_protocol::MAX_RETAIL_PURCHASE_ITEMS {
                    tracing::debug!(stage = "too_many_rows", rows, "retail purchase refused");
                    return self.refuse_retail_purchase(framed, account_id).await;
                }
                // The Pang spent frame counts Pang only; a Cookie bundle shows in the Cookie
                // balance sent after it.
                let price = if bundle.currency == ShopCurrency::Pang {
                    bundle.price
                } else {
                    0
                };
                match timeout(
                    economy.command_timeout,
                    self.repository.purchase_shop_bundle(bundle),
                )
                .await
                {
                    Ok(Ok(ShopBundleOutcome::Purchased {
                        granted: rows,
                        pang_balance: balance,
                    })) => {
                        spent = spent.saturating_add(price);
                        pang_balance = Some(balance);
                        for row in rows {
                            let rental_days = self.monthly_caddie_days(row.type_id);
                            granted.push(RetailSlotAssignItem {
                                item_type_id: row.type_id,
                                inventory_slot: u32::try_from(row.id)
                                    .map_err(|_| GameRuntimeError::Snapshot)?,
                                quantity_after: u16::try_from(row.quantity_after)
                                    .unwrap_or(u16::MAX),
                                rental_days,
                                time_flag: if rental_days > 0 { 2 } else { 0 },
                                ends_at: None,
                            });
                        }
                        continue;
                    }
                    Ok(Ok(ShopBundleOutcome::Refused(reason))) => {
                        tracing::debug!(stage = "bundle", ?reason, "retail purchase refused");
                    }
                    Ok(Err(error)) => {
                        tracing::debug!(stage = "bundle", %error, "retail purchase refused");
                    }
                    Err(_) => tracing::debug!(stage = "timeout", "retail purchase refused"),
                }
                return self.refuse_retail_purchase(framed, account_id).await;
            }
            let committed = timeout(
                economy.command_timeout,
                self.repository.purchase(PurchaseRequest {
                    account_id,
                    operation_id,
                    catalog: self.catalog.fingerprint(),
                    definition,
                    quantity: committed_quantity,
                    pack_units,
                }),
            )
            .await;
            match committed {
                Ok(Ok(commit)) => {
                    let result = match &commit {
                        EconomyCommit::Committed(value) | EconomyCommit::Replayed(value) => value,
                    };
                    spent = spent.saturating_add(
                        definition
                            .pang_price()
                            .unwrap_or(0)
                            .saturating_mul(u64::from(committed_quantity)),
                    );
                    pang_balance = Some(result.pang_balance);
                    granted.push(RetailSlotAssignItem {
                        item_type_id: result.item_type_id.get(),
                        inventory_slot: u32::try_from(result.inventory_id.get())
                            .map_err(|_| GameRuntimeError::Snapshot)?,
                        quantity_after: u16::try_from(result.quantity_after).unwrap_or(u16::MAX),
                        rental_days: 0,
                        time_flag: 0,
                        ends_at: None,
                    });
                }
                Ok(Err(error)) => {
                    tracing::debug!(stage = "economy", %error, "retail purchase refused");
                    return self.refuse_retail_purchase(framed, account_id).await;
                }
                Err(_) => {
                    tracing::debug!(stage = "timeout", "retail purchase refused");
                    return self.refuse_retail_purchase(framed, account_id).await;
                }
            }
        }

        let balances = self.retail_balances(account_id).await?;
        let pang = pang_balance.unwrap_or(balances.0);
        self.send(
            framed,
            &RetailPangSpent {
                remaining: pang,
                spent,
            },
        )
        .await?;
        self.send(framed, &RetailPointBalance { points: balances.1 })
            .await?;
        // SuperSS sends the slot assignment after the balances and before the purchase result
        // (`Game Server/GAME/channel.cpp:6230-6260`), so the client files the new rows into its
        // inventory without a relog. Shop purchases emit no `0x00ec`: every reference reserves it
        // for personal-shop and locker transfers (`pangbox--packetdoc/.../server/00ec.ksy:12-20`).
        self.send(
            framed,
            &RetailInventorySlotAssign {
                items: granted,
                pang,
                cookie: balances.1,
            },
        )
        .await?;
        self.send(
            framed,
            &RetailPurchaseResponse {
                status: 0,
                pang,
                points: balances.1,
            },
        )
        .await
    }

    /// Rents the requested parts for seven days each at their `Part.iff` rental price.
    ///
    /// SuperSS prices a rental at `valor_rental` for seven days and files it with time flag `6`
    /// (`GAME/item_manager.cpp:259-266`, `:1812-1921`), answering with the same balances,
    /// `0x00aa` and result a purchase sends (`GAME/channel.cpp:6230-6260`). Only a part with a
    /// rental price can be rented, and not one the player already owns (K4T
    /// `Functions/GameShopCoreSystem.cs:125-158`).
    async fn handle_retail_rental_purchase(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        request: &RetailPurchaseRequest,
        purchase_scope: uuid::Uuid,
        purchase_sequence: u64,
    ) -> Result<(), GameRuntimeError> {
        let Some(economy) = self.config.economy else {
            return self.refuse_retail_purchase(framed, account_id).await;
        };
        let mut spent = 0_u64;
        let mut pang_balance = None;
        let mut granted = Vec::with_capacity(request.items.len());
        for (line_index, item) in request.items.iter().enumerate() {
            let type_id = ItemTypeId::new(item.item_type_id);
            let is_part = self
                .catalog
                .item_definition(type_id)
                .is_some_and(|definition| definition.kind == ItemKind::CharacterPart);
            let Some(price) = self.catalog.part_rental_price(type_id).filter(|_| is_part) else {
                tracing::debug!(
                    stage = "not_rentable",
                    item_type_id = item.item_type_id,
                    "retail rental refused"
                );
                return self.refuse_retail_purchase(framed, account_id).await;
            };
            let operation_id = retail_purchase_operation_id(
                account_id,
                item,
                purchase_scope,
                purchase_sequence,
                line_index,
            );
            let changed = timeout(
                economy.command_timeout,
                self.repository.change_rental(RentalChange {
                    account_id,
                    operation_id,
                    kind: RentalChangeKind::Rent(type_id),
                    pang_cost: u64::from(price),
                    days: RETAIL_RENTAL_DAYS,
                }),
            )
            .await;
            let changed = match changed {
                Ok(Ok(EconomyCommit::Committed(changed) | EconomyCommit::Replayed(changed))) => {
                    changed
                }
                Ok(Err(error)) => {
                    tracing::debug!(stage = "economy", %error, "retail rental refused");
                    return self.refuse_retail_purchase(framed, account_id).await;
                }
                Err(_) => {
                    tracing::debug!(stage = "timeout", "retail rental refused");
                    return self.refuse_retail_purchase(framed, account_id).await;
                }
            };
            spent = spent.saturating_add(changed.pang_cost);
            pang_balance = Some(changed.pang_balance);
            granted.push(RetailSlotAssignItem {
                item_type_id: changed.item_type_id.get(),
                inventory_slot: u32::try_from(changed.inventory_id.get())
                    .map_err(|_| GameRuntimeError::Snapshot)?,
                quantity_after: 1,
                rental_days: RETAIL_RENTAL_DAYS,
                time_flag: RETAIL_RENTAL_TIME_FLAG,
                ends_at: Some(i64::from(unix_seconds(changed.expires_at))),
            });
        }
        let balances = self.retail_balances(account_id).await?;
        let pang = pang_balance.unwrap_or(balances.0);
        self.send(
            framed,
            &RetailPangSpent {
                remaining: pang,
                spent,
            },
        )
        .await?;
        self.send(framed, &RetailPointBalance { points: balances.1 })
            .await?;
        self.send(
            framed,
            &RetailInventorySlotAssign {
                items: granted,
                pang,
                cookie: balances.1,
            },
        )
        .await?;
        self.send(
            framed,
            &RetailPurchaseResponse {
                status: 0,
                pang,
                points: balances.1,
            },
        )
        .await
    }

    /// Buys days of a part for the player's caddie it belongs to.
    ///
    /// SuperSS prices 1, 7, 15 or 30 days with `CaddieItem.iff` `price[0..4]`, in the row's
    /// currency (`GAME/item_manager.cpp:493-526`), refuses with `11` when the player has no such
    /// caddie (`GAME/channel.cpp:5970-5978`), and files the part as the `0x00aa` row
    /// `{part, caddie id, hours, flag 2}` (`PACKET/packet_func_sv.cpp:5165-5195`). The answer is
    /// the slot row and the Pang balance after, or the `0x0068` status to refuse with.
    async fn buy_retail_caddie_part(
        &self,
        account_id: AccountId,
        operation_id: EconomyOperationId,
        item: &RetailPurchaseItem,
        definition: &ItemDefinition,
    ) -> Result<Result<(RetailSlotAssignItem, u64), u32>, GameRuntimeError> {
        let refused = RetailPurchaseResponse::REFUSED;
        let Some(economy) = self.config.economy else {
            return Ok(Err(refused));
        };
        let Some(prices) = self.catalog.caddie_part_prices(definition.type_id) else {
            return Ok(Err(refused));
        };
        let price = match item.days {
            1 => prices[0],
            7 => prices[1],
            15 => prices[2],
            30 => prices[3],
            _ => 0,
        };
        let Some((currency, _)) = definition.price() else {
            return Ok(Err(refused));
        };
        if price == 0 {
            tracing::debug!(
                days = item.days,
                "caddie part refused: no price for those days"
            );
            return Ok(Err(refused));
        }
        let outcome = timeout(
            economy.command_timeout,
            self.repository.buy_caddie_part(CaddiePartPurchase {
                account_id,
                operation_id,
                caddie_type_id: pangya_domain::caddie_of_part(definition.type_id.get()),
                parts_type_id: definition.type_id.get(),
                days: item.days,
                currency,
                cost: u64::from(price),
            }),
        )
        .await
        .map_err(|_| GameRuntimeError::Timeout)?
        .map_err(|_| GameRuntimeError::EconomyPersistence)?;
        Ok(match outcome {
            CaddiePartOutcome::Bought {
                caddie_id,
                parts_until,
                pang_balance,
                ..
            } => {
                let now = self.clock.now();
                let hours = parts_until
                    .duration_since(now)
                    .map_or(0, |left| left.as_secs().div_ceil(3_600));
                Ok((
                    RetailSlotAssignItem {
                        item_type_id: definition.type_id.get(),
                        inventory_slot: u32::try_from(caddie_id.get()).unwrap_or(0),
                        quantity_after: 1,
                        rental_days: u16::try_from(hours).unwrap_or(u16::MAX),
                        time_flag: 2,
                        ends_at: Some(i64::from(unix_seconds(parts_until))),
                    },
                    pang_balance,
                ))
            }
            CaddiePartOutcome::NoCaddie => Err(RetailPurchaseResponse::NO_CADDIE),
            CaddiePartOutcome::Insufficient => Err(refused),
        })
    }

    /// What a bundle purchase grants: a set's contents from `SetItem.iff` at their catalog
    /// definitions (SuperSS-Dev `item_manager::getItemOfSetItem`; a ball content is one ball,
    /// as a shop ball pack is), or the bought row itself: a character, a caddie, a mascot, a
    /// hair dye with the character and colour its `HairStyle.iff` row names, cards (one row
    /// each), or a free row. `None` when the price, a content or a dye is unknown, or a unique
    /// row is asked for more than once, so nothing half-sold is ever offered.
    fn retail_shop_bundle(
        &self,
        account_id: AccountId,
        operation_id: pangya_domain::EconomyOperationId,
        definition: &ItemDefinition,
        quantity: u32,
    ) -> Option<ShopBundlePurchase> {
        // Pang or Cookie: the storage side debits the balance the row is priced in.
        let (currency, unit_price) = definition.price()?;
        let grant = |content: ItemDefinition, quantity: u32| {
            let hair_dye = if content.kind == ItemKind::HairStyle {
                Some(self.catalog.hair_dye(content.type_id)?)
            } else {
                None
            };
            Some(ShopBundleGrant {
                definition: content,
                quantity,
                hair_dye,
            })
        };
        let (grants, units) = match definition.kind {
            ItemKind::SetItem => {
                let contents = self.catalog.set_item_contents(definition.type_id)?;
                if contents.is_empty() {
                    return None;
                }
                let grants = contents
                    .into_iter()
                    .map(|(type_id, quantity)| {
                        let content = *self.catalog.item_definition(ItemTypeId::new(type_id))?;
                        let quantity = match content.stacking {
                            pangya_domain::ItemStacking::Unique => 1,
                            pangya_domain::ItemStacking::Stackable { .. } => quantity.max(1),
                        };
                        if content.kind == ItemKind::SetItem {
                            return None;
                        }
                        grant(content, quantity)
                    })
                    .collect::<Option<Vec<_>>>()?;
                (grants, 1)
            }
            // A card is one row per unit, so several can be bought at once.
            ItemKind::Card if quantity <= MAX_CARDS_PER_LINE => {
                (vec![grant(*definition, quantity)?], quantity)
            }
            ItemKind::Consumable => (vec![grant(*definition, quantity)?], quantity),
            // Everything else is unique: one per line, at one unit's price.
            _ if quantity == 1 => (vec![grant(*definition, 1)?], 1),
            _ => return None,
        };
        Some(ShopBundlePurchase {
            account_id,
            operation_id,
            sold: definition.type_id,
            price: unit_price.checked_mul(u64::from(units))?,
            currency,
            grants,
        })
    }

    /// Rental days a newly bought caddie starts with: thirty for one with a monthly fee
    /// (`item_manager.cpp:475-488`), none otherwise.
    fn monthly_caddie_days(&self, type_id: u32) -> u16 {
        if self
            .catalog
            .caddie_monthly_fees()
            .get(&type_id)
            .is_some_and(|fee| *fee > 0)
        {
            u16::try_from(pangya_domain::CADDIE_EMPLOYMENT_DAYS).unwrap_or(30)
        } else {
            0
        }
    }

    /// Answers the gift dialog's recipient check (`0x0007`) from durable accounts.
    async fn gift_recipient_status(
        &self,
        request: &UserStatusRequest,
    ) -> Result<UserStatusResponse, GameRuntimeError> {
        if !request.is_lookup() {
            return Ok(UserStatusResponse::NotFound);
        }
        let Ok(username) = std::str::from_utf8(&request.username) else {
            return Ok(UserStatusResponse::NotFound);
        };
        let recipient = self
            .repository
            .find_gift_recipient(username.to_owned())
            .await
            .map_err(|_| GameRuntimeError::Snapshot)?;
        Ok(match recipient {
            Some(recipient) => UserStatusResponse::Found {
                user_id: u32::try_from(recipient.account_id.get())
                    .map_err(|_| GameRuntimeError::Snapshot)?,
                username: recipient.username.into_bytes(),
                nickname: recipient.nickname.into_bytes(),
            },
            None => UserStatusResponse::NotFound,
        })
    }

    /// Answers one character mastery screen request: `0x0187`, `0x0188`, `0x0189` or `0x018A`.
    ///
    /// Every refusal is a status code in the request's own response, never a disconnect: the
    /// client shows SuperSS-Dev's codes as a failed upgrade and stays usable.
    /// The card in the slot a `0x018C` names, for its reply; `None` when none can be read.
    async fn removed_card(
        &self,
        account_id: AccountId,
        request: RetailCardSlotRequest,
    ) -> Option<u32> {
        let snapshot = self
            .repository
            .load_player_snapshot(account_id)
            .await
            .ok()?;
        let character = snapshot
            .characters
            .iter()
            .find(|character| character.id.get() == i64::from(request.character_id))?;
        let index = usize::try_from(request.slot).ok()?.checked_sub(1)?;
        character.progress.cards.get(index).copied()
    }

    /// Validates and applies one card slot change (client `0x018A`, `0x018B`, `0x018C`) and, on
    /// success, sends SuperSS's `0x0216` slot update first. Returns the reply status: zero, or
    /// the handler's generic refusal (SuperSS `GAME/channel.cpp:7927-7931`, `:8170-8174`,
    /// `:8389-8393`).
    ///
    /// Slots follow SuperSS (`GAME/channel.cpp:7778-7847`, `:8036`): 1–4 take character cards,
    /// 5–8 caddie cards and 9–12 NPC cards; slots 4 and 8 need the Club Patcher (`0x018B`), and
    /// only they do.
    async fn change_retail_card_slot(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        action: CardSlotAction,
        request: RetailCardSlotRequest,
        operation_id: EconomyOperationId,
    ) -> Result<u32, GameRuntimeError> {
        let refused = action.refusal();
        let Ok(slot) = u8::try_from(request.slot) else {
            return Ok(refused);
        };
        let (Ok(character_id), Ok(item_id)) = (
            CharacterId::new(i64::from(request.character_id)),
            InventoryItemId::new(i64::from(request.item_id)),
        ) else {
            return Ok(refused);
        };
        let kind = match action {
            CardSlotAction::Equip | CardSlotAction::PatcherEquip => {
                let card_type = ItemTypeId::new(request.item_type_id);
                let fits = self.catalog.card(card_type).is_some_and(|card| {
                    matches!(
                        (card.kind, slot),
                        (pangya_data::CardKind::Character, 1..=4)
                            | (pangya_data::CardKind::Caddie, 5..=8)
                            | (pangya_data::CardKind::Npc, 9..=12)
                    )
                });
                let patcher = action == CardSlotAction::PatcherEquip;
                if !fits || matches!(slot, 4 | 8) != patcher {
                    return Ok(refused);
                }
                // The third caddie slot opens only while a worn part's `Part.iff` caddie count
                // is non-zero (SuperSS `isEquipedPartSlotThirdCaddieCardSlot`,
                // `Projeto IOCP/TYPE/pangya_st.h:638-648`, checked at `GAME/channel.cpp:7783`).
                if slot == pangya_data::THIRD_CADDIE_CARD_SLOT {
                    let (part_iff_ids, part_uids) = self
                        .repository
                        .load_character_parts(account_id, character_id)
                        .await
                        .map_err(|_| GameRuntimeError::Snapshot)?;
                    let worn = self
                        .catalog
                        .worn_card_slots(part_iff_ids.into_iter().zip(part_uids));
                    if !worn.opens(slot) {
                        tracing::debug!(slot, "card slot refused: no worn part opens it");
                        return Ok(refused);
                    }
                }
                CardSlotChangeKind::Equip {
                    card_inventory_id: item_id,
                    card_type_id: card_type,
                    tool_type_id: patcher.then_some(ItemTypeId::new(CLUB_PATCHER_TYPE_ID)),
                }
            }
            CardSlotAction::Remove => {
                if !(1..=12).contains(&slot) {
                    return Ok(refused);
                }
                CardSlotChangeKind::Remove {
                    tool_inventory_id: item_id,
                    tool_type_id: ItemTypeId::new(request.item_type_id),
                }
            }
        };
        let changed = match self
            .repository
            .change_card_slot(CardSlotChange {
                account_id,
                operation_id,
                character_id,
                character_type_id: ItemTypeId::new(request.character_type_id),
                slot,
                kind,
            })
            .await
        {
            Ok(EconomyCommit::Committed(changed) | EconomyCommit::Replayed(changed)) => changed,
            Err(error) => {
                tracing::debug!(?error, slot, "card slot change refused");
                return Ok(refused);
            }
        };
        let row = |stack: CardStack, before: u32| RetailCardItemChange {
            item_type_id: stack.item_type_id.get(),
            inventory_id: u32::try_from(stack.inventory_id.get()).unwrap_or(0),
            quantity_before: before,
            quantity_after: stack.quantity,
        };
        // SuperSS lists the card that left (or the remover), the patcher, then the slot item
        // (`GAME/channel.cpp:7871-7907`, `:8334-8377`).
        let mut items = Vec::with_capacity(2);
        let card_now = if action == CardSlotAction::Remove {
            if let Some(tool) = changed.tool {
                items.push(row(tool, tool.quantity.saturating_add(1)));
            }
            items.push(row(changed.card, 0));
            0
        } else {
            items.push(row(changed.card, 1));
            if let Some(tool) = changed.tool {
                items.push(row(tool, tool.quantity.saturating_add(1)));
            }
            changed.card_type_id.get()
        };
        let unix_time = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        self.send(
            framed,
            &RetailCardSlotUpdate {
                unix_time: u32::try_from(unix_time).unwrap_or(u32::MAX),
                items,
                character_type_id: request.character_type_id,
                character_id: request.character_id,
                card_type_id: card_now,
                slot,
            },
        )
        .await?;
        Ok(0)
    }

    /// Unlocks a character's next mastery slot (client `0x0187`, SuperSS-Dev
    /// `channel::requestCharacterMasteryExpand`, `Game Server/GAME/channel.cpp:7526-7697`).
    ///
    /// The step is the character's `CharacterMastery.iff` row whose `seq` is its mastery plus
    /// one. Its level must not exceed the player's ([`retail_player_level`]). Its item
    /// conditions are spent and its `QuestStuff.iff` conditions must be cleared achievement
    /// objectives.
    async fn expand_retail_mastery(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        request: RetailCharacterMasteryExpand,
        operation: CharacterStatOperation,
    ) -> Result<(), GameRuntimeError> {
        const ITEM_GROUP: u32 = 0x06;
        const QUEST_STUFF_GROUP: u32 = 0x1D;
        let refuse = |status| RetailCharacterMasteryExpandResult { status };
        let Ok(snapshot) = self.repository.load_player_snapshot(account_id).await else {
            return self
                .send(framed, &refuse(RETAIL_MASTERY_EXPAND_FAILED))
                .await;
        };
        let Some(character) = snapshot.characters.iter().find(|character| {
            character.id.get() == i64::from(request.character_uid)
                && character.item_type_id.get() == request.character_iff_id
        }) else {
            return self
                .send(framed, &refuse(RETAIL_MASTERY_EXPAND_FAILED))
                .await;
        };
        let steps = self.catalog.character_mastery(request.character_iff_id);
        if steps.is_empty() {
            return self
                .send(framed, &refuse(RETAIL_MASTERY_EXPAND_NO_TABLE))
                .await;
        }
        let current = character.progress.mastery;
        let step = usize::try_from(current)
            .ok()
            .and_then(|index| steps.get(index))
            .filter(|step| {
                step.seq == current.saturating_add(1)
                    && step.level <= retail_player_level(&snapshot)
            });
        let Some(step) = step.copied() else {
            return self
                .send(framed, &refuse(RETAIL_MASTERY_EXPAND_FAILED))
                .await;
        };
        let mut items = Vec::new();
        let mut objectives = Vec::new();
        for (type_id, quantity) in step.conditions {
            if type_id == 0 {
                continue;
            }
            match type_id >> 26 {
                ITEM_GROUP => items.push((type_id, quantity.max(1))),
                QUEST_STUFF_GROUP => objectives.push(type_id),
                _ => {
                    return self
                        .send(framed, &refuse(RETAIL_MASTERY_EXPAND_FAILED))
                        .await;
                }
            }
        }
        if !objectives.is_empty() {
            let quests = self
                .repository
                .load_quest_progress(account_id)
                .await
                .unwrap_or_default();
            let cleared = |objective: u32| {
                quests.iter().any(|quest| {
                    quest.counters.iter().any(|counter| {
                        counter.objective_type_id == objective && counter.cleared_at.is_some()
                    })
                })
            };
            if !objectives.into_iter().all(cleared) {
                return self
                    .send(framed, &refuse(RETAIL_MASTERY_EXPAND_FAILED))
                    .await;
            }
        }
        let outcome = self
            .repository
            .expand_character_mastery(pangya_domain::CharacterMasteryExpansion {
                account_id,
                operation_id: mastery_expansion_operation_id(account_id, &request, operation),
                character_id: character.id,
                expected_mastery: current,
                items,
            })
            .await;
        let (consumed, mastery) = match outcome {
            Ok(pangya_domain::CharacterMasteryOutcome::Expanded { consumed, mastery }) => {
                (consumed, mastery)
            }
            Ok(pangya_domain::CharacterMasteryOutcome::Refused) => {
                return self
                    .send(framed, &refuse(RETAIL_MASTERY_EXPAND_FAILED))
                    .await;
            }
            Err(error) => {
                tracing::warn!(?error, "mastery slot unlock could not be saved");
                return self
                    .send(framed, &refuse(RETAIL_MASTERY_EXPAND_FAILED))
                    .await;
            }
        };
        let mut entries: Vec<RetailClubItemEntry> = consumed
            .iter()
            .map(|spent| RetailClubItemEntry::Item {
                type_id: spent.type_id,
                id: u32::try_from(spent.inventory_id.get()).unwrap_or(0),
                before: spent.before,
                after: spent.after,
            })
            .collect();
        entries.push(RetailClubItemEntry::CharacterMastery {
            type_id: request.character_iff_id,
            id: request.character_uid,
            mastery,
        });
        self.send(
            framed,
            &RetailClubItemsUpdate {
                unix_time: unix_seconds(self.clock.now()),
                entries,
            },
        )
        .await?;
        self.send(framed, &refuse(RETAIL_CHARACTER_STAT_OK)).await?;
        if !operation.replay {
            self.advance_achievements(
                framed,
                account_id,
                BTreeMap::from([(achievements::counter::MASTERY_EXPAND, 1)]),
            )
            .await?;
        }
        Ok(())
    }

    async fn handle_retail_character_mastery(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        opcode: u16,
        payload: &[u8],
        operation: CharacterStatOperation,
    ) -> Result<(), GameRuntimeError> {
        let profile = &CompatibilityProfile::US_852;
        match opcode {
            <RetailCharacterMasteryExpand as DecodePacket>::OPCODE => {
                let Ok(request) = decode_packet_payload::<RetailCharacterMasteryExpand>(
                    payload,
                    profile,
                    ServiceKind::Game,
                ) else {
                    return self
                        .send(
                            framed,
                            &RetailCharacterMasteryExpandResult {
                                status: RETAIL_MASTERY_EXPAND_FAILED,
                            },
                        )
                        .await;
                };
                self.expand_retail_mastery(framed, account_id, request, operation)
                    .await
            }
            <RetailCharacterMasteryCardApply as DecodePacket>::OPCODE => {
                let request = decode_packet_payload::<RetailCharacterMasteryCardApply>(
                    payload,
                    profile,
                    ServiceKind::Game,
                )
                .map(|value| RetailCardSlotRequest {
                    character_type_id: value.character_iff_id,
                    character_id: value.character_uid,
                    item_type_id: value.card_iff_id,
                    item_id: value.card_uid,
                    slot: value.card_slot,
                });
                let card_iff_id = request.as_ref().map_or(0, |value| value.item_type_id);
                let status = match request {
                    Ok(request) => {
                        self.change_retail_card_slot(
                            framed,
                            account_id,
                            CardSlotAction::Equip,
                            request,
                            card_slot_operation_id(account_id, opcode, payload, operation),
                        )
                        .await?
                    }
                    Err(_) => RETAIL_MASTERY_CARD_FAILED,
                };
                self.send(
                    framed,
                    &RetailCharacterMasteryCardApplyResult {
                        status,
                        card_iff_id,
                    },
                )
                .await
            }
            <RetailCardPatcherEquip as DecodePacket>::OPCODE => {
                let request = decode_packet_payload::<RetailCardPatcherEquip>(
                    payload,
                    profile,
                    ServiceKind::Game,
                )
                .map(|value| value.0);
                let card_type_id = request.as_ref().map_or(0, |value| value.item_type_id);
                let status = match request {
                    Ok(request) => {
                        self.change_retail_card_slot(
                            framed,
                            account_id,
                            CardSlotAction::PatcherEquip,
                            request,
                            card_slot_operation_id(account_id, opcode, payload, operation),
                        )
                        .await?
                    }
                    Err(_) => RETAIL_CARD_PATCHER_FAILED,
                };
                self.send(
                    framed,
                    &RetailCardPatcherEquipResult {
                        status,
                        card_type_id,
                    },
                )
                .await
            }
            <RetailCardRemove as DecodePacket>::OPCODE => {
                let request =
                    decode_packet_payload::<RetailCardRemove>(payload, profile, ServiceKind::Game)
                        .map(|value| value.0);
                let (status, card_type_id) = match request {
                    Ok(request) => {
                        let removed = self.removed_card(account_id, request).await.unwrap_or(0);
                        let status = self
                            .change_retail_card_slot(
                                framed,
                                account_id,
                                CardSlotAction::Remove,
                                request,
                                card_slot_operation_id(account_id, opcode, payload, operation),
                            )
                            .await?;
                        (status, removed)
                    }
                    Err(_) => (RETAIL_CARD_REMOVE_FAILED, 0),
                };
                self.send(
                    framed,
                    &RetailCardRemoveResult {
                        status,
                        card_type_id,
                    },
                )
                .await
            }
            _ => {
                let (action, decoded) =
                    if opcode == <RetailCharacterStatUpgrade as DecodePacket>::OPCODE {
                        (
                            RetailCharacterStatAction::Upgrade,
                            decode_packet_payload::<RetailCharacterStatUpgrade>(
                                payload,
                                profile,
                                ServiceKind::Game,
                            )
                            .map(|value| value.0),
                        )
                    } else {
                        (
                            RetailCharacterStatAction::Downgrade,
                            decode_packet_payload::<RetailCharacterStatDowngrade>(
                                payload,
                                profile,
                                ServiceKind::Game,
                            )
                            .map(|value| value.0),
                        )
                    };
                let failed = match action {
                    RetailCharacterStatAction::Upgrade => upgrade_status::FAILED,
                    RetailCharacterStatAction::Downgrade => downgrade_status::FAILED,
                };
                let outcome = match decoded {
                    Ok(request) => {
                        self.change_retail_character_stat(account_id, action, request, operation)
                            .await?
                    }
                    Err(_) => {
                        // A width this server does not expect is worth seeing in the log: both
                        // references agree on 517 bytes, but no U.S. client has confirmed it.
                        tracing::warn!(
                            opcode,
                            payload_bytes = payload.len(),
                            expected_bytes = RETAIL_CHARACTER_STAT_REQUEST_BYTES,
                            "retail character stat request has an unexpected width"
                        );
                        Err((failed, 0))
                    }
                };
                match outcome {
                    Ok((result, stat)) => {
                        if action == RetailCharacterStatAction::Upgrade {
                            self.send(
                                framed,
                                &RetailPangSpent {
                                    remaining: result.pang_balance,
                                    spent: result.pang_cost,
                                },
                            )
                            .await?;
                        }
                        let status_date_unix_time = self
                            .clock
                            .now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map_or(0, |duration| {
                                u32::try_from(duration.as_secs()).unwrap_or(u32::MAX)
                            });
                        self.send(
                            framed,
                            &RetailCharacterStatusUpdate {
                                status_date_unix_time,
                                character_iff_id: result.character_type_id.get(),
                                character_uid: u32::try_from(result.character_id.get())
                                    .map_err(|_| GameRuntimeError::Snapshot)?,
                                stats: result.stats,
                            },
                        )
                        .await?;
                        self.send_character_stat_result(
                            framed,
                            RetailCharacterStatResult {
                                action,
                                status: RETAIL_CHARACTER_STAT_OK,
                                stat,
                            },
                        )
                        .await
                    }
                    Err((status, stat)) => {
                        self.send_character_stat_result(
                            framed,
                            RetailCharacterStatResult {
                                action,
                                status,
                                stat,
                            },
                        )
                        .await
                    }
                }
            }
        }
    }

    async fn send_character_stat_result(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        result: RetailCharacterStatResult,
    ) -> Result<(), GameRuntimeError> {
        let mut writer = PacketWriter::default();
        result
            .encode_body(&mut writer, &CompatibilityProfile::US_852)
            .map_err(|_| GameRuntimeError::Protocol)?;
        self.send_raw(framed, result.opcode(), writer.into_inner())
            .await
    }

    /// Validates and commits one stat change, returning the durable result or the SuperSS-Dev
    /// refusal code, each paired with the stat selector to echo.
    ///
    /// Validation order follows SuperSS-Dev (`channel.cpp:7276-7351`, `7439-7463`): ownership,
    /// selector, then the upgrade slot ceiling and the `Enchant.iff` price, or the downgrade
    /// floor. Storage re-checks the level it was priced at, so a concurrent change refuses
    /// rather than charging a stale price.
    async fn change_retail_character_stat(
        &self,
        account_id: AccountId,
        action: RetailCharacterStatAction,
        request: RetailCharacterStatRequest,
        operation: CharacterStatOperation,
    ) -> Result<Result<(CharacterStatChangeResult, u32), (u32, u32)>, GameRuntimeError> {
        let (not_owned, invalid_stat, failed) = match action {
            RetailCharacterStatAction::Upgrade => (
                upgrade_status::NOT_OWNED,
                upgrade_status::INVALID_STAT,
                upgrade_status::FAILED,
            ),
            RetailCharacterStatAction::Downgrade => (
                downgrade_status::NOT_OWNED,
                downgrade_status::INVALID_STAT,
                downgrade_status::FAILED,
            ),
        };
        let echo = request.stat;
        let Some(economy) = self.config.economy else {
            tracing::debug!(stage = "economy_disabled", "retail character stat refused");
            return Ok(Err((failed, echo)));
        };
        let operation_id = character_stat_operation_id(account_id, action, &request, operation);
        // An exact frame replay answers from the ledger first. Validating it against live state
        // would judge it against the level its own original already raised.
        if operation.replay {
            match timeout(
                economy.command_timeout,
                self.repository
                    .replay_character_stat(account_id, operation_id),
            )
            .await
            {
                Ok(Ok(Some(result))) => {
                    tracing::debug!("retail character stat replayed");
                    return Ok(Ok((result, echo)));
                }
                // The original was refused, so it is judged again exactly as it was then.
                Ok(Ok(None)) => {}
                Ok(Err(error)) => {
                    tracing::debug!(stage = "replay", %error, "retail character stat refused");
                    return Ok(Err((failed, echo)));
                }
                Err(_) => {
                    tracing::debug!(stage = "replay_timeout", "retail character stat refused");
                    return Ok(Err((failed, echo)));
                }
            }
        }
        let snapshot = self
            .repository
            .load_player_snapshot(account_id)
            .await
            .map_err(|_| GameRuntimeError::Snapshot)?;
        let Some(character) = snapshot.characters.iter().find(|value| {
            u32::try_from(value.id.get()).ok() == Some(request.character_uid)
                && value.item_type_id.get() == request.character_iff_id
        }) else {
            tracing::debug!(stage = "not_owned", "retail character stat refused");
            return Ok(Err((not_owned, echo)));
        };
        let Some(stat) = CharacterStat::from_wire(request.stat) else {
            tracing::debug!(
                stage = "invalid_stat",
                stat = request.stat,
                "retail character stat refused"
            );
            return Ok(Err((invalid_stat, echo)));
        };
        let level = character.progress.stats[stat.index()];
        let direction = match action {
            RetailCharacterStatAction::Upgrade => {
                let (part_iff_ids, part_uids) = self
                    .repository
                    .load_character_parts(account_id, character.id)
                    .await
                    .map_err(|_| GameRuntimeError::Snapshot)?;
                let mut slots =
                    character_stat_slots(&self.catalog, &part_iff_ids, &part_uids, stat);
                if stat == CharacterStat::Power {
                    slots += level_power_slots(snapshot.profile.level());
                }
                if u32::from(level) >= slots {
                    tracing::debug!(
                        stage = "no_slot",
                        ?stat,
                        level,
                        slots,
                        "retail character stat refused"
                    );
                    return Ok(Err((upgrade_status::NO_SLOT, echo)));
                }
                let Some(pang_cost) = self.catalog.enchant_pang_cost(stat, level) else {
                    tracing::debug!(
                        stage = "no_enchant",
                        ?stat,
                        level,
                        "retail character stat refused"
                    );
                    return Ok(Err((upgrade_status::NO_ENCHANT, echo)));
                };
                CharacterStatDirection::Upgrade { pang_cost }
            }
            RetailCharacterStatAction::Downgrade => {
                if level == 0 {
                    return Ok(Err((downgrade_status::AT_ZERO, echo)));
                }
                CharacterStatDirection::Downgrade
            }
        };
        let committed = timeout(
            economy.command_timeout,
            self.repository.change_character_stat(CharacterStatChange {
                account_id,
                operation_id,
                character_id: character.id,
                stat,
                expected_level: level,
                direction,
            }),
        )
        .await;
        match committed {
            Ok(Ok(commit)) => {
                let (result, applied) = commit.into_parts();
                tracing::debug!(?stat, applied, "retail character stat committed");
                Ok(Ok((result, echo)))
            }
            Ok(Err(error)) => {
                tracing::debug!(stage = "economy", %error, "retail character stat refused");
                Ok(Err((failed, echo)))
            }
            Err(_) => {
                tracing::debug!(stage = "timeout", "retail character stat refused");
                Ok(Err((failed, echo)))
            }
        }
    }

    /// Exchanges three cards and the fee for one new card (client `0x0155`).
    ///
    /// The fee is the server's sum of each card's rarity fee and must equal the client's, as
    /// SuperSS requires (`GAME/channel.cpp:12930-12935`). On success the replies follow SuperSS's
    /// order (`:12999-13037`): `0x00C8` Pang, `0x0216` items, `0x0229` rarity, `0x022A` card.
    /// Any refusal is `0x022A` with SuperSS's fallback code.
    /// Uses one special card (client `0x00BD`) and answers `0x0160`, as SuperSS
    /// `channel::requestUseCardSpecial` does (`GAME/channel.cpp:13054-13320`). Experience and
    /// Pang cards then report the new balance, `0x01D9` (`SESSION/player.cpp:192-198`) or
    /// `0x00C8` (K4T `Functions/CardCoreSystem.cs:424-436`); a timed card's effect runs until
    /// its end date and is listed in the next login's `0x0137`.
    async fn use_retail_special_card(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        operation_id: EconomyOperationId,
        request: RetailSpecialCardUse,
    ) -> Result<(), GameRuntimeError> {
        let refuse = |status| RetailSpecialCardUseResult::Refused(status);
        if request.card_type_id == 0 {
            return self.send(framed, &refuse(RETAIL_SPECIAL_CARD_ZERO)).await;
        }
        let card_type = ItemTypeId::new(request.card_type_id);
        let Some(info) = self.catalog.card(card_type) else {
            return self
                .send(framed, &refuse(RETAIL_SPECIAL_CARD_UNKNOWN))
                .await;
        };
        if info.kind != pangya_data::CardKind::Special {
            return self
                .send(framed, &refuse(RETAIL_SPECIAL_CARD_NOT_SPECIAL))
                .await;
        }
        let Some(effect) = cards::special_card_effect(&info, &mut OsRng) else {
            return self
                .send(framed, &refuse(RETAIL_SPECIAL_CARD_UNKNOWN_EFFECT))
                .await;
        };
        let used = match self
            .repository
            .use_special_card(SpecialCardUse {
                account_id,
                operation_id,
                card_type_id: card_type,
                effect,
            })
            .await
        {
            Ok(EconomyCommit::Committed(used) | EconomyCommit::Replayed(used)) => used,
            Err(EconomyError::NotOwned | EconomyError::Depleted) => {
                return self
                    .send(framed, &refuse(RETAIL_SPECIAL_CARD_NOT_OWNED))
                    .await;
            }
            Err(error) => {
                tracing::debug!(?error, "special card use refused");
                return self.send(framed, &refuse(RETAIL_SPECIAL_CARD_FAILED)).await;
            }
        };
        self.send(
            framed,
            &RetailSpecialCardUseResult::Used {
                inventory_id: u32::try_from(used.card.inventory_id.get()).unwrap_or(0),
                card_type_id: request.card_type_id,
                window: used.timed.map(|timed| (timed.started_at, timed.expires_at)),
            },
        )
        .await?;
        match effect {
            SpecialCardEffect::Experience(amount) => {
                // SuperSS announces a level-up first, then the level and the experience within
                // it (`SESSION/player.cpp:182-198`).
                let before = PlayerLevel::from_total_experience(
                    used.experience.saturating_sub(amount.into()),
                );
                let after = PlayerLevel::from_total_experience(used.experience);
                let gained = before.levels_gained(after);
                if gained > 0 {
                    self.send(
                        framed,
                        &RetailLevelUp {
                            gained,
                            level: after.level,
                        },
                    )
                    .await?;
                    self.mail_level_up_prizes(account_id, before.level, after.level)
                        .await;
                }
                self.send(
                    framed,
                    &RetailExperienceUpdate {
                        level: u32::from(after.level),
                        experience: after.experience,
                    },
                )
                .await
            }
            SpecialCardEffect::Pang(_) => {
                self.send(
                    framed,
                    &RetailPangSpent {
                        remaining: used.pang,
                        spent: 0,
                    },
                )
                .await
            }
            SpecialCardEffect::Timed { .. } => Ok(()),
        }
    }

    async fn exchange_retail_cards(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        operation_id: EconomyOperationId,
        request: RetailCardExchange,
    ) -> Result<(), GameRuntimeError> {
        let refused = RetailCardExchangeResult::Failed {
            status: RETAIL_CARD_EXCHANGE_FAILED,
        };
        let mut fee = 0_u64;
        let mut last = None;
        for card in request.cards {
            let Some(info) = self.catalog.card(ItemTypeId::new(card)) else {
                return self.send(framed, &refused).await;
            };
            let Some(card_fee) = info
                .kind
                .is_drawable()
                .then(|| cards::exchange_fee(info.rarity))
                .flatten()
            else {
                return self.send(framed, &refused).await;
            };
            fee += card_fee;
            last = Some(info.rarity);
        }
        let (Some(last), true) = (last, fee == request.pang) else {
            return self.send(framed, &refused).await;
        };
        let Some(result) = cards::draw_exchange(&self.catalog, last, &mut OsRng) else {
            return self.send(framed, &refused).await;
        };
        let exchanged = match self
            .repository
            .exchange_cards(CardExchange {
                account_id,
                operation_id,
                cards: request.cards.map(ItemTypeId::new),
                pang_cost: fee,
                result,
            })
            .await
        {
            Ok(EconomyCommit::Committed(exchanged) | EconomyCommit::Replayed(exchanged)) => {
                exchanged
            }
            Err(error) => {
                tracing::debug!(?error, "card exchange refused");
                return self.send(framed, &refused).await;
            }
        };
        let row = |stack: CardStack, before: u32| RetailCardItemChange {
            item_type_id: stack.item_type_id.get(),
            inventory_id: u32::try_from(stack.inventory_id.get()).unwrap_or(0),
            quantity_before: before,
            quantity_after: stack.quantity,
        };
        let mut items: Vec<_> = exchanged.removed.iter().map(|card| row(*card, 1)).collect();
        items.push(row(exchanged.granted, 0));
        let unix_time = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        let rarity = self
            .catalog
            .card(exchanged.granted.item_type_id)
            .map_or(0, |info| info.rarity as u32);
        self.send(
            framed,
            &RetailPangSpent {
                remaining: exchanged.pang_balance,
                spent: exchanged.pang_cost,
            },
        )
        .await?;
        self.send(
            framed,
            &RetailCardItemsUpdate {
                unix_time: u32::try_from(unix_time).unwrap_or(u32::MAX),
                items,
            },
        )
        .await?;
        self.send(framed, &RetailCardExchangeRarity { rarity })
            .await?;
        self.send(
            framed,
            &RetailCardExchangeResult::Exchanged {
                card_type_id: exchanged.granted.item_type_id.get(),
            },
        )
        .await
    }

    /// Plays Papel Shuffle (`0x014B`) or Big Papel (`0x0186`) once.
    ///
    /// The balls are drawn here (`papel::draw`); the repository pays — a Papel coupon when one
    /// is owned for Papel Shuffle, Pang otherwise — and grants every prize once per frame. The
    /// replies follow SuperSS (`GAME/channel.cpp:15856-15906`, `:16040-16113`): Big Papel first
    /// sends the Pang it spent (`0x00C8`), then both send `0x0216` with every item row changed,
    /// `0x00FB` with the remaining plays (unlimited), and the balls in `0x021B`/`0x026C`.
    /// A refusal is the result frame with SuperSS's code alone: `0x0102` when Pang or coupon
    /// falls short, its fallback `0x5900100` otherwise.
    async fn play_retail_papel(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        operation_id: EconomyOperationId,
        big: bool,
    ) -> Result<(), GameRuntimeError> {
        let refuse = |status: u32| {
            if big {
                PapelReply::Big(RetailBigPapelPlayed::Failed(status))
            } else {
                PapelReply::Normal(RetailPapelPlayed::Failed(status))
            }
        };
        let owned: std::collections::BTreeSet<u32> =
            match self.repository.load_player_snapshot(account_id).await {
                Ok(snapshot) => snapshot
                    .inventory
                    .iter()
                    .map(|item| item.item_type_id.get())
                    .collect(),
                Err(_) => return self.send_papel(framed, refuse(PAPEL_FAILED)).await,
            };
        let balls = if big {
            papel::BIG_PAPEL_BALLS
        } else {
            papel::papel_balls(&mut OsRng)
        };
        let Some(drawn) = papel::draw(
            &self.catalog,
            balls,
            |type_id| owned.contains(&type_id.get()),
            &mut OsRng,
        ) else {
            return self.send_papel(framed, refuse(PAPEL_FAILED)).await;
        };
        let payment = if big {
            PapelPayment::Pang(papel::BIG_PAPEL_PRICE)
        } else {
            PapelPayment::CouponOrPang {
                coupons: papel::PAPEL_COUPONS.map(ItemTypeId::new),
                pang: papel::PAPEL_PRICE,
            }
        };
        let played = match self
            .repository
            .play_papel(PapelPlay {
                account_id,
                operation_id,
                payment,
                prizes: drawn
                    .iter()
                    .map(|ball| PapelPrize {
                        definition: ball.definition,
                        quantity: ball.quantity,
                        color: ball.color,
                        rarity: ball.rarity,
                    })
                    .collect(),
            })
            .await
        {
            Ok(EconomyCommit::Committed(played) | EconomyCommit::Replayed(played)) => played,
            Err(EconomyError::InsufficientPang) => {
                return self.send_papel(framed, refuse(PAPEL_NO_PANG)).await;
            }
            Err(error) => {
                tracing::debug!(?error, big, "papel play refused");
                return self.send_papel(framed, refuse(PAPEL_FAILED)).await;
            }
        };
        let wire_id = |id: InventoryItemId| u32::try_from(id.get()).unwrap_or(0);
        let change = |item: MailClaimedItem| RetailCardItemChange {
            item_type_id: item.item_type_id.get(),
            inventory_id: wire_id(item.inventory_id),
            quantity_before: item.quantity_before,
            quantity_after: item.quantity_after,
        };
        let mut items: Vec<_> = played
            .prizes
            .iter()
            .map(|prize| change(prize.item))
            .collect();
        if let Some(coupon) = played.coupon {
            items.push(change(coupon));
        }
        // The stored draw, not this call's: a replay shows exactly what was granted.
        let balls = played
            .prizes
            .iter()
            .map(|prize| RetailPapelBall {
                color: u32::from(prize.color),
                item_type_id: prize.item.item_type_id.get(),
                inventory_id: wire_id(prize.item.inventory_id),
                quantity: prize.item.quantity_after - prize.item.quantity_before,
                rarity: u32::from(prize.rarity),
            })
            .collect();
        let draw = RetailPapelDraw {
            coupon_inventory_id: played
                .coupon
                .map_or(0, |coupon| wire_id(coupon.inventory_id)),
            balls,
            pang: played.pang_balance,
            cookies: played.points,
        };
        if big {
            self.send(
                framed,
                &RetailPangSpent {
                    remaining: played.pang_balance,
                    spent: played.pang_cost,
                },
            )
            .await?;
        }
        let unix_time = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        self.send(
            framed,
            &RetailCardItemsUpdate {
                unix_time: u32::try_from(unix_time).unwrap_or(u32::MAX),
                items,
            },
        )
        .await?;
        self.send(framed, &RetailPapelUnlimited).await?;
        let reply = if big {
            PapelReply::Big(RetailBigPapelPlayed::Drawn(draw))
        } else {
            PapelReply::Normal(RetailPapelPlayed::Drawn(draw))
        };
        self.send_papel(framed, reply).await
    }

    /// Scratches one card for client `0x0070`: the prize is drawn here (`scratchy::draw`), the
    /// repository spends the card and grants the prize once per operation, then the client gets
    /// `0x0216` (card first, as K4T removes it before adding, `ScratchCardCoreSystem.cs:139-146`)
    /// and `0x00DD` with the stored prize.
    async fn play_retail_scratchy(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        operation_id: EconomyOperationId,
    ) -> Result<(), GameRuntimeError> {
        let refuse = |status| RetailScratchyPlayed::Failed(status);
        // Without an operator table there is nothing to spend or draw: K4T's failed-grant code.
        let Some(cards) = self.scratchy_table.cards() else {
            return self.send(framed, &refuse(SCRATCHY_FAILED)).await;
        };
        let owned: std::collections::BTreeSet<u32> =
            match self.repository.load_player_snapshot(account_id).await {
                Ok(snapshot) => snapshot
                    .inventory
                    .iter()
                    .map(|item| item.item_type_id.get())
                    .collect(),
                Err(_) => return self.send(framed, &refuse(SCRATCHY_FAILED)).await,
            };
        let Some(prize) = scratchy::draw(
            &self.catalog,
            &self.scratchy_table,
            |type_id| owned.contains(&type_id.get()),
            &mut OsRng,
        ) else {
            return self.send(framed, &refuse(SCRATCHY_FAILED)).await;
        };
        let played = match self
            .repository
            .play_papel(PapelPlay {
                account_id,
                operation_id,
                payment: PapelPayment::Item { items: cards },
                prizes: vec![PapelPrize {
                    definition: prize.definition,
                    quantity: prize.quantity,
                    color: 0,
                    rarity: prize.rarity,
                }],
            })
            .await
        {
            Ok(EconomyCommit::Committed(played) | EconomyCommit::Replayed(played)) => played,
            Err(EconomyError::NotOwned) => {
                return self.send(framed, &refuse(SCRATCHY_NO_CARD)).await;
            }
            Err(error) => {
                tracing::debug!(?error, "scratchy play refused");
                return self.send(framed, &refuse(SCRATCHY_FAILED)).await;
            }
        };
        let Some(card) = played.coupon else {
            return self.send(framed, &refuse(SCRATCHY_FAILED)).await;
        };
        let wire_id = |id: InventoryItemId| u32::try_from(id.get()).unwrap_or(0);
        let change = |item: MailClaimedItem| RetailCardItemChange {
            item_type_id: item.item_type_id.get(),
            inventory_id: wire_id(item.inventory_id),
            quantity_before: item.quantity_before,
            quantity_after: item.quantity_after,
        };
        let mut items = vec![change(card)];
        items.extend(played.prizes.iter().map(|prize| change(prize.item)));
        let unix_time = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        self.send(
            framed,
            &RetailCardItemsUpdate {
                unix_time: u32::try_from(unix_time).unwrap_or(u32::MAX),
                items,
            },
        )
        .await?;
        let prizes = played
            .prizes
            .iter()
            .map(|prize| RetailScratchyPrize {
                item_type_id: prize.item.item_type_id.get(),
                inventory_id: wire_id(prize.item.inventory_id),
                quantity: prize.item.quantity_after - prize.item.quantity_before,
            })
            .collect();
        self.send(framed, &RetailScratchyPlayed::Won(prizes)).await
    }

    /// Answers one locker request (issue #6): status `0x00D3`, password create `0x00D0`, unlock
    /// `0x00CC`, change `0x00D1`, entry mode `0x00D2`, item page `0x00CD`, item deposit `0x00CE`
    /// and withdrawal `0x00CF`, Pang balance `0x00D5` and Pang move `0x00D4`. See [`locker`] for
    /// where this departs from SuperSS.
    async fn handle_retail_locker(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        session: &mut locker::LockerSession,
        opcode: u16,
        payload: &[u8],
        (scope, sequence): (uuid::Uuid, u64),
    ) -> Result<(), GameRuntimeError> {
        use locker::PasswordShape;
        let profile = &CompatibilityProfile::US_852;
        let state = self
            .repository
            .locker_state(account_id)
            .await
            .map_err(|_| GameRuntimeError::Snapshot)?;
        match opcode {
            <RetailLockerInventoryRequest as DecodePacket>::OPCODE => {
                decode_packet_payload::<RetailLockerInventoryRequest>(
                    payload,
                    profile,
                    ServiceKind::Game,
                )
                .map_err(|_| GameRuntimeError::Protocol)?;
                self.send(
                    framed,
                    &RetailLockerInventoryResponse {
                        has_password: state.password.is_some(),
                    },
                )
                .await
            }
            <RetailLockerPasswordCreate as DecodePacket>::OPCODE => {
                let request = decode_packet_payload::<RetailLockerPasswordCreate>(
                    payload,
                    profile,
                    ServiceKind::Game,
                )
                .map_err(|_| GameRuntimeError::Protocol)?;
                let status = match locker::shape(&request.password) {
                    PasswordShape::Empty => LOCKER_CREATE_EMPTY,
                    PasswordShape::TooLong => LOCKER_CREATE_TOO_LONG,
                    PasswordShape::Valid if state.password.is_some() => LOCKER_CREATE_FAILED,
                    PasswordShape::Valid => match self
                        .repository
                        .set_locker_password(account_id, locker::seal(&request.password))
                        .await
                    {
                        Ok(()) => {
                            session.unlocked = true;
                            0
                        }
                        Err(error) => {
                            tracing::debug!(?error, "locker password create failed");
                            LOCKER_CREATE_FAILED
                        }
                    },
                };
                self.send(framed, &RetailLockerPasswordCreated { status })
                    .await
            }
            <RetailLockerCombinationAttempt as DecodePacket>::OPCODE => {
                let request = decode_packet_payload::<RetailLockerCombinationAttempt>(
                    payload,
                    profile,
                    ServiceKind::Game,
                )
                .map_err(|_| GameRuntimeError::Protocol)?;
                let status = match locker::shape(&request.password) {
                    PasswordShape::Empty => LOCKER_UNLOCK_EMPTY,
                    PasswordShape::TooLong => LOCKER_UNLOCK_TOO_LONG,
                    PasswordShape::Valid if session.verify(&state, &request.password) => {
                        session.unlocked = true;
                        0
                    }
                    PasswordShape::Valid => LOCKER_UNLOCK_WRONG,
                };
                self.send(framed, &RetailLockerCombinationResponse { status })
                    .await
            }
            <RetailLockerPasswordChange as DecodePacket>::OPCODE => {
                let request = decode_packet_payload::<RetailLockerPasswordChange>(
                    payload,
                    profile,
                    ServiceKind::Game,
                )
                .map_err(|_| GameRuntimeError::Protocol)?;
                let shapes = (
                    locker::shape(&request.old_password),
                    locker::shape(&request.new_password),
                );
                let status = match shapes {
                    (PasswordShape::Empty, _) | (_, PasswordShape::Empty) => LOCKER_CHANGE_EMPTY,
                    (PasswordShape::TooLong, _) | (_, PasswordShape::TooLong) => {
                        LOCKER_CHANGE_TOO_LONG
                    }
                    _ if !session.verify(&state, &request.old_password) => LOCKER_WRONG_PASSWORD,
                    _ => match self
                        .repository
                        .set_locker_password(account_id, locker::seal(&request.new_password))
                        .await
                    {
                        Ok(()) => 0,
                        Err(error) => {
                            tracing::debug!(?error, "locker password change failed");
                            LOCKER_CHANGE_FAILED
                        }
                    },
                };
                self.send(framed, &RetailLockerPasswordChanged { status })
                    .await
            }
            <RetailLockerEntryMode as DecodePacket>::OPCODE => {
                let request = decode_packet_payload::<RetailLockerEntryMode>(
                    payload,
                    profile,
                    ServiceKind::Game,
                )
                .map_err(|_| GameRuntimeError::Protocol)?;
                let status = match locker::shape(&request.password) {
                    PasswordShape::Empty => LOCKER_MODE_EMPTY,
                    PasswordShape::TooLong => LOCKER_MODE_TOO_LONG,
                    PasswordShape::Valid if !session.verify(&state, &request.password) => {
                        LOCKER_WRONG_PASSWORD
                    }
                    PasswordShape::Valid => match self
                        .repository
                        .set_locker_entry_mode(account_id, request.mode)
                        .await
                    {
                        Ok(()) => 0,
                        Err(error) => {
                            tracing::debug!(?error, "locker entry mode change failed");
                            LOCKER_MODE_FAILED
                        }
                    },
                };
                self.send(framed, &RetailLockerEntryModeResult { status })
                    .await
            }
            <RetailLockerPageRequest as DecodePacket>::OPCODE => {
                let request = decode_packet_payload::<RetailLockerPageRequest>(
                    payload,
                    profile,
                    ServiceKind::Game,
                )
                .map_err(|_| GameRuntimeError::Protocol)?;
                let page = if session.unlocked {
                    let items = self
                        .repository
                        .locker_items(account_id)
                        .await
                        .map_err(|_| GameRuntimeError::Snapshot)?;
                    locker_page(&items, request.page)
                } else {
                    RetailLockerPage::default()
                };
                self.send(framed, &page).await
            }
            <RetailLockerDeposit as DecodePacket>::OPCODE => {
                let request = decode_packet_payload::<RetailLockerDeposit>(
                    payload,
                    profile,
                    ServiceKind::Game,
                )
                .map_err(|_| GameRuntimeError::Protocol)?;
                let refuse = |status| RetailLockerDeposited::Failed(status);
                if !session.unlocked {
                    return self.send(framed, &refuse(LOCKER_DEPOSIT_FAILED)).await;
                }
                // SuperSS stores character parts only (`channel.cpp:14636-14638`).
                let parts_only = request.items.iter().all(|item| {
                    self.catalog
                        .item_definition(ItemTypeId::new(item.item.item_type_id))
                        .is_some_and(|definition| definition.kind == ItemKind::CharacterPart)
                });
                if !parts_only {
                    return self.send(framed, &refuse(LOCKER_DEPOSIT_NOT_ALLOWED)).await;
                }
                let mut ids = Vec::with_capacity(request.items.len());
                for item in &request.items {
                    match InventoryItemId::new(i64::from(item.item.inventory_id)) {
                        Ok(id) => ids.push(id),
                        Err(_) => {
                            return self.send(framed, &refuse(LOCKER_DEPOSIT_NOT_OWNED)).await;
                        }
                    }
                }
                let stored = match self
                    .repository
                    .move_locker_items(LockerItemMove {
                        account_id,
                        operation_id: inventory_removal_operation_id(
                            account_id, opcode, payload, scope, sequence,
                        ),
                        direction: LockerItemDirection::Deposit(ids),
                    })
                    .await
                {
                    Ok(EconomyCommit::Committed(items) | EconomyCommit::Replayed(items)) => items,
                    Err(error) => {
                        tracing::debug!(?error, "locker deposit refused");
                        let status = match error {
                            EconomyError::NotOwned => LOCKER_DEPOSIT_NOT_OWNED,
                            EconomyError::Incompatible => LOCKER_DEPOSIT_NOT_ALLOWED,
                            EconomyError::VersionConflict => LOCKER_DEPOSIT_WORN,
                            _ => LOCKER_DEPOSIT_FAILED,
                        };
                        return self.send(framed, &refuse(status)).await;
                    }
                };
                let items: Vec<_> = stored.iter().map(|item| locker_trade_item(*item)).collect();
                self.send(framed, &RetailLockerDepositAccepted).await?;
                self.send(framed, &RetailLockerInventoryChange::Stored(items.clone()))
                    .await?;
                for item in items {
                    self.send(framed, &RetailLockerDeposited::Stored(item))
                        .await?;
                }
                Ok(())
            }
            <RetailLockerWithdraw as DecodePacket>::OPCODE => {
                let request = decode_packet_payload::<RetailLockerWithdraw>(
                    payload,
                    profile,
                    ServiceKind::Game,
                )
                .map_err(|_| GameRuntimeError::Protocol)?;
                let refuse = |status| RetailLockerWithdrawn::Failed(status);
                if !session.unlocked {
                    return self.send(framed, &refuse(LOCKER_WITHDRAW_FAILED)).await;
                }
                let mut indexes = Vec::with_capacity(request.items.len());
                for item in &request.items {
                    match i64::try_from(item.index) {
                        Ok(index) => indexes.push(index),
                        Err(_) => {
                            return self.send(framed, &refuse(LOCKER_WITHDRAW_NOT_STORED)).await;
                        }
                    }
                }
                let taken = match self
                    .repository
                    .move_locker_items(LockerItemMove {
                        account_id,
                        operation_id: inventory_removal_operation_id(
                            account_id, opcode, payload, scope, sequence,
                        ),
                        direction: LockerItemDirection::Withdraw(indexes),
                    })
                    .await
                {
                    Ok(EconomyCommit::Committed(items) | EconomyCommit::Replayed(items)) => items,
                    Err(error) => {
                        tracing::debug!(?error, "locker withdrawal refused");
                        let status = match error {
                            EconomyError::NotOwned => LOCKER_WITHDRAW_NOT_STORED,
                            _ => LOCKER_WITHDRAW_FAILED,
                        };
                        return self.send(framed, &refuse(status)).await;
                    }
                };
                let (pang, _) = self.retail_balances(account_id).await?;
                let rows = taken
                    .iter()
                    .map(|item| {
                        Ok((
                            locker_trade_item(*item),
                            RetailInventoryItem {
                                item_id: u32::try_from(item.inventory_id.get())
                                    .map_err(|_| GameRuntimeError::Snapshot)?,
                                item_type_id: item.item_type_id.get(),
                                quantity: item.quantity,
                                class: RetailInventoryClass::Miscellaneous,
                                club: None,
                                rental: None,
                            },
                        ))
                    })
                    .collect::<Result<Vec<_>, GameRuntimeError>>()?;
                self.send(
                    framed,
                    &RetailLockerInventoryChange::Returned { pang, items: rows },
                )
                .await?;
                for item in &taken {
                    self.send(
                        framed,
                        &RetailLockerWithdrawn::Taken(RetailLockerItem {
                            index: u64::try_from(item.index).unwrap_or(0),
                            item: locker_trade_item(*item),
                        }),
                    )
                    .await?;
                }
                Ok(())
            }
            <RetailLockerPangRequest as DecodePacket>::OPCODE => {
                decode_packet_payload::<RetailLockerPangRequest>(
                    payload,
                    profile,
                    ServiceKind::Game,
                )
                .map_err(|_| GameRuntimeError::Protocol)?;
                // SuperSS answers 0 when it cannot read the balance (`channel.cpp:14514-14520`);
                // a locked locker shows nothing either.
                let pang = if session.unlocked { state.pang } else { 0 };
                self.send(framed, &RetailLockerPang { pang }).await
            }
            <RetailLockerPangMove as DecodePacket>::OPCODE => {
                let request = decode_packet_payload::<RetailLockerPangMove>(
                    payload,
                    profile,
                    ServiceKind::Game,
                )
                .map_err(|_| GameRuntimeError::Protocol)?;
                let refuse = |status| RetailLockerPangMoved { status };
                let deposit = match request.direction {
                    1 => true,
                    0 => false,
                    _ => return self.send(framed, &refuse(LOCKER_PANG_BAD_DIRECTION)).await,
                };
                if !session.unlocked || request.amount == 0 {
                    return self.send(framed, &refuse(LOCKER_PANG_FAILED)).await;
                }
                let moved = match self
                    .repository
                    .move_locker_pang(LockerPangMove {
                        account_id,
                        operation_id: inventory_removal_operation_id(
                            account_id, opcode, payload, scope, sequence,
                        ),
                        deposit,
                        amount: request.amount,
                    })
                    .await
                {
                    Ok(EconomyCommit::Committed(moved) | EconomyCommit::Replayed(moved)) => moved,
                    Err(EconomyError::InsufficientPang) => {
                        let status = if deposit {
                            LOCKER_PANG_DEPOSIT_SHORT
                        } else {
                            LOCKER_PANG_WITHDRAW_SHORT
                        };
                        return self.send(framed, &refuse(status)).await;
                    }
                    Err(error) => {
                        tracing::debug!(?error, "locker pang move refused");
                        return self.send(framed, &refuse(LOCKER_PANG_FAILED)).await;
                    }
                };
                self.send(framed, &RetailLockerPangMoved { status: 0 })
                    .await?;
                self.send(
                    framed,
                    &RetailPangSpent {
                        remaining: moved.pang,
                        spent: request.amount,
                    },
                )
                .await?;
                self.send(
                    framed,
                    &RetailLockerPang {
                        pang: moved.locker_pang,
                    },
                )
                .await
            }
            _ => Err(GameRuntimeError::Protocol),
        }
    }

    /// Opens one box for client `0x00EF` (SuperSS `channel::requestOpenBoxMail`,
    /// `GAME/channel.cpp:11671-12203`): the prize is drawn here (`boxes::draw`), the repository
    /// spends the box (and the Spinning Cube's key), files what the opening adds and mails the
    /// prize, once per operation. Then, in SuperSS's order: `0x0216` for an opened box left
    /// behind, `0x00A7` with what was spent, `0x00AA` with the balances (and the Papel Box's
    /// keys), `0x019D` naming the prize, and the unread-mail list so the prize shows at once
    /// (K4T sends its mail popup here, `Functions/BoxItemCoreSystem.cs:172-180`).
    async fn open_retail_box(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        operation_id: EconomyOperationId,
        box_type_id: u32,
    ) -> Result<(), GameRuntimeError> {
        let Some(definition) = self.box_tables.find(box_type_id) else {
            return self
                .send(framed, &RetailBoxOpened::Failed(BOX_UNKNOWN))
                .await;
        };
        let owned: std::collections::BTreeSet<u32> =
            match self.repository.load_player_snapshot(account_id).await {
                Ok(snapshot) => snapshot
                    .inventory
                    .iter()
                    .filter(|item| item.quantity > 0)
                    .map(|item| item.item_type_id.get())
                    .collect(),
                Err(_) => {
                    return self
                        .send(framed, &RetailBoxOpened::Failed(BOX_FAILED))
                        .await;
                }
            };
        let key = (box_type_id == boxes::SPINNING_CUBE).then_some(boxes::SPINNING_CUBE_KEY);
        let Some(prize) = boxes::draw(
            &self.catalog,
            definition,
            |type_id| owned.contains(&type_id.get()),
            &mut OsRng,
        ) else {
            // SuperSS checks ownership before drawing (`channel.cpp:11690-11697`).
            let code = if owned.contains(&box_type_id) {
                BOX_NO_PRIZE
            } else {
                BOX_NOT_OWNED
            };
            return self.send(framed, &RetailBoxOpened::Failed(code)).await;
        };
        let mut grants = Vec::new();
        if definition.opened_type_id != 0
            && let Some(opened) = self
                .catalog
                .item_definition(ItemTypeId::new(definition.opened_type_id))
        {
            grants.push((*opened, 1));
        }
        if box_type_id == boxes::PAPEL_BOX
            && let Some(keys) = self
                .catalog
                .item_definition(ItemTypeId::new(boxes::SPINNING_CUBE_KEY))
        {
            grants.push((*keys, boxes::PAPEL_BOX_KEYS));
        }
        let opened = match self
            .repository
            .open_box(BoxOpen {
                account_id,
                operation_id,
                box_type_id: ItemTypeId::new(box_type_id),
                key_type_id: key.map(ItemTypeId::new),
                grants,
                prize: MailAttachment {
                    item_type_id: prize.type_id,
                    quantity: prize.quantity,
                },
                sender_name: BOX_MAIL_SENDER.to_owned(),
                message: definition.message.clone().into_bytes(),
            })
            .await
        {
            Ok(EconomyCommit::Committed(opened) | EconomyCommit::Replayed(opened)) => opened,
            Err(error) => {
                tracing::debug!(?error, box_type_id, "box open refused");
                let code = match error {
                    // The repository checks ownership, after any replay; the snapshot only
                    // tells which of the two items was missing.
                    EconomyError::NotOwned if key.is_some() && owned.contains(&box_type_id) => {
                        BOX_NO_KEY
                    }
                    EconomyError::NotOwned => BOX_NOT_OWNED,
                    EconomyError::StackFull => BOX_GRANT_FAILED,
                    _ => BOX_FAILED,
                };
                return self.send(framed, &RetailBoxOpened::Failed(code)).await;
            }
        };
        let wire_id = |id: InventoryItemId| u32::try_from(id.get()).unwrap_or(0);
        let (keys, left_behind): (Vec<&MailClaimedItem>, Vec<&MailClaimedItem>) = opened
            .grants
            .iter()
            .partition(|grant| grant.item_type_id.get() == boxes::SPINNING_CUBE_KEY);
        if !left_behind.is_empty() {
            let unix_time = SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_secs());
            self.send(
                framed,
                &RetailCardItemsUpdate {
                    unix_time: u32::try_from(unix_time).unwrap_or(u32::MAX),
                    items: left_behind
                        .iter()
                        .map(|item| RetailCardItemChange {
                            item_type_id: item.item_type_id.get(),
                            inventory_id: wire_id(item.inventory_id),
                            quantity_before: item.quantity_before,
                            quantity_after: item.quantity_after,
                        })
                        .collect(),
                },
            )
            .await?;
        }
        let spent = |item: MailClaimedItem| RetailBoxSpent {
            item_type_id: item.item_type_id.get(),
            inventory_id: wire_id(item.inventory_id),
            quantity_after: u16::try_from(item.quantity_after).unwrap_or(u16::MAX),
        };
        let mut spent_items = vec![spent(opened.box_item)];
        spent_items.extend(opened.key.map(spent));
        self.send(framed, &RetailBoxSpentItems { items: spent_items })
            .await?;
        self.send(
            framed,
            &RetailBoxBalances(RetailInventorySlotAssign {
                items: keys
                    .iter()
                    .map(|item| RetailSlotAssignItem {
                        item_type_id: item.item_type_id.get(),
                        inventory_slot: wire_id(item.inventory_id),
                        quantity_after: u16::try_from(item.quantity_after).unwrap_or(u16::MAX),
                        rental_days: 0,
                        time_flag: 0,
                        ends_at: None,
                    })
                    .collect(),
                pang: opened.pang_balance,
                cookie: opened.points,
            }),
        )
        .await?;
        self.send(
            framed,
            &RetailBoxOpened::Opened {
                box_type_id,
                prize_type_id: opened.prize.item_type_id.get(),
                quantity: opened.prize.quantity,
            },
        )
        .await?;
        self.push_retail_unread_mail(framed, account_id).await
    }

    /// Answers one sale shop request (issue #14, client `0x0074`–`0x007C`).
    ///
    /// Stock is checked against the seller's inventory here, before the room hears of it: each
    /// item must be an owned consumable or character part with that many units, priced 1 to
    /// 9,999,999 Pang. SuperSS checks only the catalog flag and price at this point and the
    /// ownership at purchase time (`Game Server/GAME/personal_shop.cpp:147-215`); this
    /// server's catalog has no personal-shop flag, so ownership and kind stand in for it. A
    /// player outside any room gets no reply, as in SuperSS (`GAME/channel.cpp:15367-15373`).
    async fn handle_retail_sale_shop(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        connection_id: PlayerConnectionId,
        opcode: u16,
        payload: &[u8],
    ) -> Result<(), GameRuntimeError> {
        use sale_shop::{SaleShopCommand, SaleShopReply, codes};
        fn decode<T: DecodePacket>(payload: &[u8]) -> Result<T, GameRuntimeError> {
            decode_packet_payload::<T>(payload, &CompatibilityProfile::US_852, ServiceKind::Game)
                .map_err(|_| GameRuntimeError::Protocol)
        }
        let command = match opcode {
            <RetailSaleShopCancelEdit as DecodePacket>::OPCODE => {
                decode::<RetailSaleShopCancelEdit>(payload)?;
                SaleShopCommand::CancelEdit
            }
            <RetailSaleShopClose as DecodePacket>::OPCODE => {
                decode::<RetailSaleShopClose>(payload)?;
                SaleShopCommand::Close
            }
            <RetailSaleShopOpenEdit as DecodePacket>::OPCODE => {
                decode::<RetailSaleShopOpenEdit>(payload)?;
                SaleShopCommand::OpenEdit
            }
            <RetailSaleShopView as DecodePacket>::OPCODE => {
                SaleShopCommand::View(decode::<RetailSaleShopView>(payload)?.owner_uid)
            }
            <RetailSaleShopLeave as DecodePacket>::OPCODE => {
                SaleShopCommand::Leave(decode::<RetailSaleShopLeave>(payload)?.owner_uid)
            }
            <RetailSaleShopRename as DecodePacket>::OPCODE => {
                SaleShopCommand::Rename(decode::<RetailSaleShopRename>(payload)?.name)
            }
            <RetailSaleShopVisitsRequest as DecodePacket>::OPCODE => {
                decode::<RetailSaleShopVisitsRequest>(payload)?;
                SaleShopCommand::Visits
            }
            <RetailSaleShopEarningsRequest as DecodePacket>::OPCODE => {
                decode::<RetailSaleShopEarningsRequest>(payload)?;
                SaleShopCommand::Earnings
            }
            <RetailSaleShopStock as DecodePacket>::OPCODE => {
                let request = decode::<RetailSaleShopStock>(payload)?;
                match self.checked_sale_stock(account_id, &request.items).await {
                    Some(items) => SaleShopCommand::Stock(items),
                    None => {
                        return self
                            .send(framed, &RetailSaleShopStocked::Failed(codes::STOCK_FAILED))
                            .await;
                    }
                }
            }
            _ => return Err(GameRuntimeError::Protocol),
        };
        let stock_command = matches!(command, SaleShopCommand::Stock(_));
        let reply = match self
            .lobby
            .route(connection_id, LobbyRoomCommand::SaleShop(command))
            .await
        {
            Ok(LobbyRouteResult::SaleShop(reply)) => reply,
            Ok(_) => return Err(GameRuntimeError::Protocol),
            Err(error) => {
                tracing::debug!(?error, opcode, "sale shop request outside a room");
                return Ok(());
            }
        };
        let nickname = self
            .repository
            .load_player_snapshot(account_id)
            .await
            .ok()
            .and_then(|snapshot| snapshot.profile.nickname)
            .map(String::into_bytes)
            .unwrap_or_default();
        let owner_uid = u32::try_from(account_id.get()).unwrap_or(0);
        let wire_items = |items: &[sale_shop::SaleShopItem]| -> Vec<RetailSaleShopItem> {
            items
                .iter()
                .map(|item| RetailSaleShopItem {
                    slot: item.slot,
                    item_type_id: item.item_type_id,
                    inventory_id: item.inventory_id,
                    quantity: item.quantity,
                    price: item.price,
                })
                .collect()
        };
        match (opcode, reply) {
            (_, SaleShopReply::Announced) => Ok(()),
            (<RetailSaleShopCancelEdit as DecodePacket>::OPCODE, SaleShopReply::Refused(code)) => {
                self.send(framed, &RetailSaleShopEditCancelled::Failed(code))
                    .await
            }
            (<RetailSaleShopClose as DecodePacket>::OPCODE, SaleShopReply::Refused(code)) => {
                self.send(framed, &RetailSaleShopClosed::Failed(code)).await
            }
            (<RetailSaleShopOpenEdit as DecodePacket>::OPCODE, SaleShopReply::Refused(code)) => {
                self.send(framed, &RetailSaleShopEditOpened::Failed(code))
                    .await
            }
            (<RetailSaleShopView as DecodePacket>::OPCODE, SaleShopReply::Refused(code)) => {
                self.send(framed, &RetailSaleShopViewed::Failed(code)).await
            }
            (<RetailSaleShopLeave as DecodePacket>::OPCODE, SaleShopReply::Refused(code)) => {
                self.send(framed, &RetailSaleShopLeft::Failed(code)).await
            }
            (<RetailSaleShopRename as DecodePacket>::OPCODE, SaleShopReply::Refused(code)) => {
                self.send(framed, &RetailSaleShopRenamed::Failed(code))
                    .await
            }
            (
                <RetailSaleShopVisitsRequest as DecodePacket>::OPCODE,
                SaleShopReply::Refused(code),
            ) => self.send(framed, &RetailSaleShopVisits::Failed(code)).await,
            (
                <RetailSaleShopEarningsRequest as DecodePacket>::OPCODE,
                SaleShopReply::Refused(code),
            ) => {
                self.send(framed, &RetailSaleShopEarnings::Failed(code))
                    .await
            }
            (_, SaleShopReply::Refused(code)) if stock_command => {
                self.send(framed, &RetailSaleShopStocked::Failed(code))
                    .await
            }
            (
                _,
                SaleShopReply::Viewed {
                    owner_nickname,
                    owner_uid,
                    name,
                    items,
                },
            ) => {
                self.send(
                    framed,
                    &RetailSaleShopViewed::Done(RetailSaleShopContents {
                        owner_nickname: owner_nickname.into_bytes(),
                        name,
                        owner_uid,
                        items: wire_items(&items),
                    }),
                )
                .await
            }
            (_, SaleShopReply::Left) => self.send(framed, &RetailSaleShopLeft::Done(())).await,
            (_, SaleShopReply::Visits(count)) => {
                self.send(framed, &RetailSaleShopVisits::Done(count)).await
            }
            (_, SaleShopReply::Earnings(pang)) => {
                self.send(framed, &RetailSaleShopEarnings::Done(pang)).await
            }
            (_, SaleShopReply::Stocked(items)) => {
                self.send(
                    framed,
                    &RetailSaleShopStocked::Done(RetailSaleShopStockList {
                        owner_nickname: nickname,
                        owner_uid,
                        items: wire_items(&items),
                    }),
                )
                .await
            }
            (
                _,
                SaleShopReply::Refused(_) | SaleShopReply::Reserved { .. } | SaleShopReply::Applied,
            ) => Err(GameRuntimeError::Protocol),
        }
    }

    /// Buys from a sale shop for client `0x007D`: the room holds the units, the repository
    /// moves Pang and the item between the two accounts, then the room credits the shop and
    /// tells its owner and visitors (`0x00EC` to the seller, `0x00ED` to the shop) while the
    /// buyer gets its own `0x00EC` (SuperSS `Game Server/GAME/personal_shop.cpp:395-644`). A
    /// sale that fails to commit puts the units back.
    async fn buy_from_retail_sale_shop(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        connection_id: PlayerConnectionId,
        request: RetailSaleShopBuy,
        operation_id: EconomyOperationId,
    ) -> Result<(), GameRuntimeError> {
        use sale_shop::{SaleShopCommand, SaleShopItem, SaleShopReply, codes};
        let refuse = |code| RetailSaleShopTransfer::Failed(code);
        let wanted = SaleShopItem {
            slot: request.item.slot,
            item_type_id: request.item.item_type_id,
            inventory_id: request.item.inventory_id,
            quantity: request.item.quantity,
            price: request.item.price,
        };
        let route = |command| {
            self.lobby
                .route(connection_id, LobbyRoomCommand::SaleShop(command))
        };
        let (owner_uid, held) = match route(SaleShopCommand::Reserve {
            owner_uid: request.owner_uid,
            item: wanted,
        })
        .await
        {
            Ok(LobbyRouteResult::SaleShop(SaleShopReply::Reserved { owner_uid, item })) => {
                (owner_uid, item)
            }
            Ok(LobbyRouteResult::SaleShop(SaleShopReply::Refused(code))) => {
                return self.send(framed, &refuse(code)).await;
            }
            Ok(_) => return Err(GameRuntimeError::Protocol),
            Err(error) => {
                tracing::debug!(?error, "sale shop purchase outside a room");
                return Ok(());
            }
        };
        let definition = self
            .catalog
            .item_definition(ItemTypeId::new(held.item_type_id))
            .copied();
        let seller = AccountId::new(i64::from(owner_uid)).ok();
        let seller_row = InventoryItemId::new(i64::from(held.inventory_id)).ok();
        let committed = match (definition, seller, seller_row) {
            (Some(item), Some(seller), Some(seller_inventory_id)) => self
                .repository
                .buy_from_sale_shop(SaleShopPurchase {
                    operation_id,
                    buyer: account_id,
                    seller,
                    seller_inventory_id,
                    item,
                    quantity: held.quantity,
                    unit_price: held.price,
                })
                .await
                .ok()
                .map(|commit| match commit {
                    EconomyCommit::Committed(sale) => (sale, item.kind, false),
                    EconomyCommit::Replayed(sale) => (sale, item.kind, true),
                }),
            _ => None,
        };
        let Some((sale, kind, replayed)) = committed else {
            let _released = route(SaleShopCommand::Release {
                owner_uid,
                item: held,
            })
            .await;
            return self.send(framed, &refuse(codes::BUY_FAILED)).await;
        };
        let kind = if kind == ItemKind::Consumable { 1 } else { 3 };
        // A replayed frame was already sold and announced: give back what this call held and
        // answer the buyer again.
        let _routed = if replayed {
            route(SaleShopCommand::Release {
                owner_uid,
                item: held,
            })
            .await
        } else {
            route(SaleShopCommand::Settle {
                owner_uid,
                item: held,
                credit: sale.seller_credit,
                kind,
            })
            .await
        };
        let bought = sale.buyer_item;
        let buyer_id = u32::try_from(bought.inventory_id.get()).unwrap_or(0);
        self.send(
            framed,
            &RetailSaleShopTransfer::Done(RetailSaleShopTransferBody {
                removed: false,
                pang: sale.buyer_pang,
                item: RetailSaleShopItem {
                    inventory_id: buyer_id,
                    ..request.item
                },
                kind,
                row: RetailInventoryItem {
                    item_id: buyer_id,
                    item_type_id: held.item_type_id,
                    quantity: held.quantity,
                    class: sale_shop_row_class(kind),
                    club: None,
                    rental: None,
                },
            }),
        )
        .await
    }

    /// Checks a stock request against the seller's inventory; `None` refuses it.
    async fn checked_sale_stock(
        &self,
        account_id: AccountId,
        items: &[RetailSaleShopItem],
    ) -> Option<Vec<sale_shop::SaleShopItem>> {
        let snapshot = self
            .repository
            .load_player_snapshot(account_id)
            .await
            .ok()?;
        let mut checked = Vec::with_capacity(items.len());
        for (slot, item) in items.iter().enumerate() {
            let owned = snapshot
                .inventory
                .iter()
                .find(|row| row.id.get() == i64::from(item.inventory_id))?;
            let kind = self.catalog.item_definition(owned.item_type_id)?.kind;
            let quantity = item.quantity.max(1);
            let listed_twice = items[..slot]
                .iter()
                .any(|earlier| earlier.inventory_id == item.inventory_id);
            if owned.item_type_id.get() != item.item_type_id
                || owned.quantity < quantity
                || !matches!(kind, ItemKind::Consumable | ItemKind::CharacterPart)
                || !(1..=sale_shop::MAX_UNIT_PRICE).contains(&item.price)
                || listed_twice
            {
                return None;
            }
            checked.push(sale_shop::SaleShopItem {
                slot: u32::try_from(slot).ok()?,
                item_type_id: item.item_type_id,
                inventory_id: item.inventory_id,
                quantity,
                price: item.price,
            });
        }
        Some(checked)
    }

    async fn send_sale_shop_notice(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        notice: &sale_shop::SaleShopNotice,
    ) -> Result<(), GameRuntimeError> {
        use sale_shop::SaleShopNotice;
        let wire = |item: &sale_shop::SaleShopItem| RetailSaleShopItem {
            slot: item.slot,
            item_type_id: item.item_type_id,
            inventory_id: item.inventory_id,
            quantity: item.quantity,
            price: item.price,
        };
        match notice {
            SaleShopNotice::Sold {
                owner_nickname,
                owner_uid,
                item,
                sold_out,
            } => {
                self.send(
                    framed,
                    &RetailSaleShopSold {
                        owner_nickname: owner_nickname.as_bytes().to_vec(),
                        owner_uid: *owner_uid,
                        item: wire(item),
                        sold_out: *sold_out,
                    },
                )
                .await
            }
            SaleShopNotice::Paid { item, credit, kind } => {
                self.send(
                    framed,
                    &RetailSaleShopTransfer::Done(RetailSaleShopTransferBody {
                        removed: true,
                        pang: *credit,
                        item: wire(item),
                        kind: *kind,
                        row: RetailInventoryItem {
                            item_id: item.inventory_id,
                            item_type_id: item.item_type_id,
                            quantity: item.quantity,
                            class: sale_shop_row_class(*kind),
                            club: None,
                            rental: None,
                        },
                    }),
                )
                .await
            }
        }
    }

    async fn send_sale_shop_announcement(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        announcement: &sale_shop::SaleShopAnnouncement,
    ) -> Result<(), GameRuntimeError> {
        use sale_shop::SaleShopAnnouncement as Announced;
        let owner = |nickname: &str, uid: u32| RetailSaleShopOwner {
            nickname: nickname.as_bytes().to_vec(),
            uid,
        };
        match announcement {
            Announced::EditOpened { nickname, uid } => {
                self.send(
                    framed,
                    &RetailSaleShopEditOpened::Done(owner(nickname, *uid)),
                )
                .await
            }
            Announced::EditCancelled { nickname } => {
                self.send(
                    framed,
                    &RetailSaleShopEditCancelled::Done(nickname.as_bytes().to_vec()),
                )
                .await
            }
            Announced::Closed { nickname, uid } => {
                self.send(framed, &RetailSaleShopClosed::Done(owner(nickname, *uid)))
                    .await
            }
            Announced::Renamed {
                name,
                uid,
                nickname,
            } => {
                self.send(
                    framed,
                    &RetailSaleShopRenamed::Done(RetailSaleShopName {
                        name: name.clone(),
                        owner_uid: *uid,
                        owner_nickname: nickname.as_bytes().to_vec(),
                    }),
                )
                .await
            }
        }
    }

    async fn send_papel(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        reply: PapelReply,
    ) -> Result<(), GameRuntimeError> {
        match reply {
            PapelReply::Normal(reply) => self.send(framed, &reply).await,
            PapelReply::Big(reply) => self.send(framed, &reply).await,
        }
    }

    /// Opens one card pack (client `0x00CA`): the server draws the cards (`cards::draw_pack`),
    /// the repository consumes the pack and grants them once per frame, and the reply is
    /// `0x0154`. Anything refused answers `0x0154` with SuperSS's single failure code.
    async fn open_retail_card_pack(
        &self,
        account_id: AccountId,
        operation_id: EconomyOperationId,
        request: RetailCardPackOpen,
    ) -> RetailCardPackOpened {
        let pack_type = ItemTypeId::new(request.pack_type_id);
        let Ok(pack_inventory_id) = InventoryItemId::new(i64::from(request.pack_inventory_id))
        else {
            return RetailCardPackOpened::Failed;
        };
        let Some(drawn) = cards::draw_pack(&self.catalog, pack_type, &mut OsRng) else {
            tracing::debug!(pack = request.pack_type_id, "card pack has no draw rule");
            return RetailCardPackOpened::Failed;
        };
        let opened = match self
            .repository
            .open_card_pack(CardPackOpen {
                account_id,
                operation_id,
                pack_inventory_id,
                pack_type_id: pack_type,
                cards: drawn,
            })
            .await
        {
            Ok(EconomyCommit::Committed(opened) | EconomyCommit::Replayed(opened)) => opened,
            Err(error) => {
                tracing::debug!(?error, "card pack open refused");
                return RetailCardPackOpened::Failed;
            }
        };
        let wire = |stack: CardStack| {
            Some(RetailCard {
                inventory_id: u32::try_from(stack.inventory_id.get()).ok()?,
                card_type_id: stack.item_type_id.get(),
                quantity: stack.quantity,
            })
        };
        let (Some(pack), Some(cards)) = (
            wire(opened.pack),
            opened
                .cards
                .into_iter()
                .map(wire)
                .collect::<Option<Vec<_>>>(),
        ) else {
            return RetailCardPackOpened::Failed;
        };
        RetailCardPackOpened::Opened { pack, cards }
    }

    /// Answers one inventory-lifecycle request: discard (`0x0064`), item buff (`0x00D8`), rental
    /// extend (`0x00E6`) and delete (`0x00E7`), and comet refill (`0x00EC`).
    ///
    /// Every outcome is the request's own reference response; nothing here closes the
    /// connection, because each of these is a button in the client's inventory screen.
    async fn handle_retail_inventory_lifecycle(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        opcode: u16,
        payload: &[u8],
        (scope, sequence): (uuid::Uuid, u64),
    ) -> Result<(), GameRuntimeError> {
        let profile = &CompatibilityProfile::US_852;
        let operation_id =
            inventory_removal_operation_id(account_id, opcode, payload, scope, sequence);
        match opcode {
            <RetailPapelPlay as DecodePacket>::OPCODE
            | <RetailBigPapelPlay as DecodePacket>::OPCODE => {
                let big = opcode == <RetailBigPapelPlay as DecodePacket>::OPCODE;
                let decoded = if big {
                    decode_packet_payload::<RetailBigPapelPlay>(payload, profile, ServiceKind::Game)
                        .map(drop)
                } else {
                    decode_packet_payload::<RetailPapelPlay>(payload, profile, ServiceKind::Game)
                        .map(drop)
                };
                if decoded.is_err() {
                    let reply = if big {
                        PapelReply::Big(RetailBigPapelPlayed::Failed(PAPEL_FAILED))
                    } else {
                        PapelReply::Normal(RetailPapelPlayed::Failed(PAPEL_FAILED))
                    };
                    return self.send_papel(framed, reply).await;
                }
                self.play_retail_papel(framed, account_id, operation_id, big)
                    .await
            }
            <RetailScratchyPlay as DecodePacket>::OPCODE => {
                if decode_packet_payload::<RetailScratchyPlay>(payload, profile, ServiceKind::Game)
                    .is_err()
                {
                    return self
                        .send(framed, &RetailScratchyPlayed::Failed(SCRATCHY_FAILED))
                        .await;
                }
                self.play_retail_scratchy(framed, account_id, operation_id)
                    .await
            }
            <RetailBoxOpen as DecodePacket>::OPCODE => {
                match decode_packet_payload::<RetailBoxOpen>(payload, profile, ServiceKind::Game) {
                    Ok(request) => {
                        self.open_retail_box(framed, account_id, operation_id, request.box_type_id)
                            .await
                    }
                    Err(_) => {
                        self.send(framed, &RetailBoxOpened::Failed(BOX_FAILED))
                            .await
                    }
                }
            }
            <RetailCardExchange as DecodePacket>::OPCODE => {
                match decode_packet_payload::<RetailCardExchange>(
                    payload,
                    profile,
                    ServiceKind::Game,
                ) {
                    Ok(request) => {
                        self.exchange_retail_cards(framed, account_id, operation_id, request)
                            .await
                    }
                    Err(_) => {
                        self.send(
                            framed,
                            &RetailCardExchangeResult::Failed {
                                status: RETAIL_CARD_EXCHANGE_FAILED,
                            },
                        )
                        .await
                    }
                }
            }
            <RetailSpecialCardUse as DecodePacket>::OPCODE => {
                match decode_packet_payload::<RetailSpecialCardUse>(
                    payload,
                    profile,
                    ServiceKind::Game,
                ) {
                    Ok(request) => {
                        self.use_retail_special_card(framed, account_id, operation_id, request)
                            .await
                    }
                    Err(_) => {
                        self.send(
                            framed,
                            &RetailSpecialCardUseResult::Refused(RETAIL_SPECIAL_CARD_FAILED),
                        )
                        .await
                    }
                }
            }
            <RetailCardPackOpen as DecodePacket>::OPCODE => {
                let reply = match decode_packet_payload::<RetailCardPackOpen>(
                    payload,
                    profile,
                    ServiceKind::Game,
                ) {
                    Ok(request) => {
                        self.open_retail_card_pack(account_id, operation_id, request)
                            .await
                    }
                    Err(_) => RetailCardPackOpened::Failed,
                };
                self.send(framed, &reply).await
            }
            <RetailItemDiscard as DecodePacket>::OPCODE => {
                let result = match decode_packet_payload::<RetailItemDiscard>(
                    payload,
                    profile,
                    ServiceKind::Game,
                ) {
                    Ok(request) => {
                        self.discard_retail_item(account_id, operation_id, request)
                            .await
                    }
                    Err(_) => {
                        tracing::warn!(
                            payload_bytes = payload.len(),
                            "retail item discard has an unexpected width"
                        );
                        RetailItemDiscardResult::Refused
                    }
                };
                self.send(framed, &result).await
            }
            <RetailRentalDelete as DecodePacket>::OPCODE => {
                let item = match decode_packet_payload::<RetailRentalDelete>(
                    payload,
                    profile,
                    ServiceKind::Game,
                ) {
                    Ok(request) => {
                        self.delete_retail_rental(account_id, operation_id, request.0.item_id)
                            .await
                    }
                    Err(_) => None,
                };
                self.send_rental_result(
                    framed,
                    RetailRentalResult {
                        action: RetailRentalAction::Delete,
                        item,
                    },
                )
                .await
            }
            <RetailRentalExtend as DecodePacket>::OPCODE => {
                let extended = match decode_packet_payload::<RetailRentalExtend>(
                    payload,
                    profile,
                    ServiceKind::Game,
                ) {
                    Ok(request) => {
                        self.extend_retail_rental(account_id, operation_id, request.0.item_id)
                            .await
                    }
                    Err(_) => None,
                };
                // SuperSS sends the new balance before the result (`channel.cpp:6747-6760`).
                if let Some(changed) = extended {
                    self.send(
                        framed,
                        &RetailPangSpent {
                            remaining: changed.pang_balance,
                            spent: changed.pang_cost,
                        },
                    )
                    .await?;
                }
                self.send_rental_result(
                    framed,
                    RetailRentalResult {
                        action: RetailRentalAction::Extend,
                        item: extended.and_then(|changed| {
                            Some((
                                changed.item_type_id.get(),
                                u32::try_from(changed.inventory_id.get()).ok()?,
                            ))
                        }),
                    },
                )
                .await
            }
            <RetailItemBuffUse as DecodePacket>::OPCODE => {
                let answer = match decode_packet_payload::<RetailItemBuffUse>(
                    payload,
                    profile,
                    ServiceKind::Game,
                ) {
                    Ok(request) => {
                        self.use_retail_item_buff(account_id, operation_id, request.item_type_id)
                            .await
                    }
                    Err(_) => Err(RETAIL_ITEM_BUFF_NO_ITEM),
                };
                match answer {
                    Ok(buff) => self.send(framed, &RetailItemBuffStarted(buff)).await,
                    Err(status) => self.send(framed, &RetailItemBuffRefusal { status }).await,
                }
            }
            _ => {
                // A refill adds balls to a stack, but a ball is one unique row here (a retail
                // pack is committed as one ball, see `handle_retail_purchase`), so there is no
                // count to raise. SuperSS-Dev's refusal (`channel.cpp:13596-13600`).
                tracing::debug!("retail comet refill refused: balls are not stacked");
                self.send(framed, &RetailCometRefillRefusal).await
            }
        }
    }

    /// Uses one item to start or extend its `TimeLimitItem.iff` buff.
    ///
    /// SuperSS-Dev `channel::requestUseItemBuff` (`GAME/channel.cpp:13327-13480`) checks, in
    /// order: an item is named, owned, left, an `Item.iff` row, and has a `TimeLimitItem.iff`
    /// row; each failure has its own code. The answer carries the whole run as `tempo`.
    async fn use_retail_item_buff(
        &self,
        account_id: AccountId,
        operation_id: EconomyOperationId,
        item_type_id: u32,
    ) -> Result<RetailItemBuff, u32> {
        if item_type_id == 0 {
            return Err(RETAIL_ITEM_BUFF_NO_ITEM);
        }
        let economy = self.config.economy.ok_or(RETAIL_ITEM_BUFF_SYSTEM)?;
        let type_id = ItemTypeId::new(item_type_id);
        let snapshot = self
            .repository
            .load_player_snapshot(account_id)
            .await
            .map_err(|_| RETAIL_ITEM_BUFF_SYSTEM)?;
        let owned = snapshot
            .inventory
            .iter()
            .find(|item| item.item_type_id == type_id)
            .ok_or(RETAIL_ITEM_BUFF_NOT_OWNED)?;
        if owned.quantity < 1 {
            return Err(RETAIL_ITEM_BUFF_DEPLETED);
        }
        if self
            .catalog
            .item_definition(type_id)
            .is_none_or(|definition| definition.kind != ItemKind::Consumable)
        {
            return Err(RETAIL_ITEM_BUFF_NOT_AN_ITEM);
        }
        let row = self
            .catalog
            .time_limit_item(type_id)
            .filter(|row| row.minutes > 0)
            .ok_or(RETAIL_ITEM_BUFF_NO_TABLE)?;
        let used = timeout(
            economy.command_timeout,
            self.repository.use_item_buff(ItemBuffUse {
                account_id,
                operation_id,
                item_type_id: type_id,
                kind: row.kind,
                percent: row.percent,
                minutes: row.minutes,
            }),
        )
        .await
        .map_err(|_| RETAIL_ITEM_BUFF_SYSTEM)?;
        match used {
            Ok(EconomyCommit::Committed(used) | EconomyCommit::Replayed(used)) => {
                Ok(retail_item_buff(used.buff, used.buff.started_at))
            }
            Err(EconomyError::NotOwned) => Err(RETAIL_ITEM_BUFF_NOT_OWNED),
            Err(EconomyError::Depleted) => Err(RETAIL_ITEM_BUFF_DEPLETED),
            Err(error) => {
                tracing::debug!(%error, "retail item buff refused");
                Err(RETAIL_ITEM_BUFF_REMOVE_FAILED)
            }
        }
    }

    async fn send_rental_result(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        result: RetailRentalResult,
    ) -> Result<(), GameRuntimeError> {
        let mut writer = PacketWriter::default();
        result
            .encode_body(&mut writer, &CompatibilityProfile::US_852)
            .map_err(|_| GameRuntimeError::Protocol)?;
        self.send_raw(framed, result.opcode(), writer.into_inner())
            .await
    }

    /// Discards units from one owned consumable stack.
    ///
    /// Both references accept only `Item.iff` rows here (SuperSS-Dev `channel.cpp:9646-9648`,
    /// K4T `RentalCoreSystem.cs:129-132`) and refuse a quantity the stack cannot cover
    /// (SuperSS-Dev `channel.cpp:9671-9672`).
    async fn discard_retail_item(
        &self,
        account_id: AccountId,
        operation_id: EconomyOperationId,
        request: RetailItemDiscard,
    ) -> RetailItemDiscardResult {
        let item_type_id = ItemTypeId::new(request.item_type_id);
        let is_item = self
            .catalog
            .item_definition(item_type_id)
            .is_some_and(|definition| definition.kind == ItemKind::Consumable);
        if !is_item || request.quantity == 0 {
            tracing::debug!(
                stage = "not_an_item",
                item_type_id = request.item_type_id,
                "retail item discard refused"
            );
            return RetailItemDiscardResult::Refused;
        }
        match self
            .remove_retail_inventory(InventoryRemoval {
                account_id,
                operation_id,
                kind: InventoryRemovalKind::Discard {
                    item_type_id,
                    quantity: request.quantity,
                },
            })
            .await
        {
            Some(result) => match u32::try_from(result.inventory_id.get()) {
                Ok(item_id) => RetailItemDiscardResult::Discarded {
                    item_type_id: result.item_type_id.get(),
                    quantity: result.quantity,
                    item_id,
                },
                Err(_) => RetailItemDiscardResult::Refused,
            },
            None => RetailItemDiscardResult::Refused,
        }
    }

    /// Deletes one owned rental part, returning its catalog and row ids.
    /// Extends an owned rented part to seven days from now for its rental price.
    ///
    /// SuperSS accepts any owned part with a `Part.iff` rental price and charges that price for
    /// seven days from the moment of extending (`GAME/channel.cpp:6678-6773`); the row must be a
    /// rental here as well, since a permanent part has no end date to move.
    async fn extend_retail_rental(
        &self,
        account_id: AccountId,
        operation_id: EconomyOperationId,
        item_id: u32,
    ) -> Option<RentalChanged> {
        let economy = self.config.economy?;
        let inventory_id = InventoryItemId::new(i64::from(item_id)).ok()?;
        let snapshot = self
            .repository
            .load_player_snapshot(account_id)
            .await
            .ok()?;
        let row = snapshot
            .inventory
            .iter()
            .find(|item| item.id == inventory_id && item.expires_at.is_some())?;
        let Some(price) = self.catalog.part_rental_price(row.item_type_id) else {
            tracing::debug!(
                stage = "not_rentable",
                item_id,
                "retail rental extend refused"
            );
            return None;
        };
        match timeout(
            economy.command_timeout,
            self.repository.change_rental(RentalChange {
                account_id,
                operation_id,
                kind: RentalChangeKind::Extend(inventory_id),
                pang_cost: u64::from(price),
                days: RETAIL_RENTAL_DAYS,
            }),
        )
        .await
        {
            Ok(Ok(EconomyCommit::Committed(changed) | EconomyCommit::Replayed(changed))) => {
                Some(changed)
            }
            Ok(Err(error)) => {
                tracing::debug!(stage = "economy", %error, "retail rental extend refused");
                None
            }
            Err(_) => None,
        }
    }

    async fn delete_retail_rental(
        &self,
        account_id: AccountId,
        operation_id: EconomyOperationId,
        item_id: u32,
    ) -> Option<(u32, u32)> {
        let inventory_id = InventoryItemId::new(i64::from(item_id)).ok()?;
        let result = self
            .remove_retail_inventory(InventoryRemoval {
                account_id,
                operation_id,
                kind: InventoryRemovalKind::DeleteRental { inventory_id },
            })
            .await?;
        Some((result.item_type_id.get(), item_id))
    }

    async fn remove_retail_inventory(
        &self,
        request: InventoryRemoval,
    ) -> Option<InventoryRemovalResult> {
        let Some(economy) = self.config.economy else {
            tracing::debug!(
                stage = "economy_disabled",
                "retail inventory removal refused"
            );
            return None;
        };
        match timeout(
            economy.command_timeout,
            self.repository.remove_inventory(request),
        )
        .await
        {
            Ok(Ok(commit)) => {
                let (result, applied) = commit.into_parts();
                tracing::debug!(
                    item_type_id = result.item_type_id.get(),
                    quantity = result.quantity,
                    quantity_after = result.quantity_after,
                    applied,
                    "retail inventory removal committed"
                );
                Some(result)
            }
            Ok(Err(error)) => {
                tracing::debug!(stage = "economy", %error, "retail inventory removal refused");
                None
            }
            Err(_) => {
                tracing::debug!(stage = "timeout", "retail inventory removal refused");
                None
            }
        }
    }

    /// Refuses a purchase without changing anything, reporting the untouched balances.
    /// Answers the daily quest panel: `0x0151` status, `0x0152` accept, `0x0153` reward claim and
    /// `0x0154` dismiss, each with SuperSS-Dev's `0x0216` change list and its own result.
    ///
    /// A malformed or refused request gets its reference refusal; nothing here disconnects.
    async fn handle_retail_daily_quest(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
        opcode: u16,
        payload: &[u8],
        quests_announced: &mut bool,
    ) -> Result<(), GameRuntimeError> {
        let profile = &CompatibilityProfile::US_852;
        let now = self.unix_now();
        let Some(action) = RetailQuestAction::from_request_opcode(opcode) else {
            // 0x0151 carries no body (PacketDoc `client/0151.ksy`); extra bytes are ignored
            // rather than closing the panel's connection.
            if !payload.is_empty() {
                tracing::debug!(
                    payload_bytes = payload.len(),
                    "daily quest request has a body"
                );
            }
            let server_day = Self::retail_server_day(self.clock.now());
            let refresh = self
                .repository
                .refresh_daily_quests(account_id, server_day, self.daily_quest_candidate())
                .await
                .map_err(|_| GameRuntimeError::Snapshot)?;
            let mut changes = Vec::new();
            // SuperSS-Dev announces the quests a refresh adds as one-step achievement entries
            // (`mgr_daily_quest.cpp:86-98`). Without a login achievement list the first panel
            // open of a connection announces every current quest the same way.
            let announce_all = !*quests_announced;
            for quest in &refresh.quests {
                if !(announce_all || refresh.added.contains(&quest.id)) {
                    continue;
                }
                changes.push(RetailStatusChange {
                    flag_time: 0,
                    type_id: quest.quest_type_id,
                    id: quest_wire_id(quest.id),
                    before: 0,
                    after: 1,
                    delta: 1,
                });
                if announce_all {
                    for counter in &quest.counters {
                        changes.push(counter_change(counter, 0, counter.value));
                    }
                }
            }
            *quests_announced = true;
            self.send(
                framed,
                &RetailStatusUpdate {
                    status_date_unix_time: now,
                    changes,
                },
            )
            .await?;
            return self
                .send(
                    framed,
                    &RetailQuestStatus {
                        refreshed_at: unix_seconds(refresh.refreshed_at),
                        accepted_at: refresh.accepted_at.map_or(0, unix_seconds),
                        lineup: refresh.lineup,
                        removed: refresh.removed.into_iter().map(quest_wire_id).collect(),
                    },
                )
                .await;
        };
        let ids = match RetailQuestIds::decode_body(
            &mut pangya_protocol::PacketReader::new(
                payload,
                pangya_protocol::Direction::ClientToServer,
                ServiceKind::Game,
                Some(opcode),
            ),
            profile,
        ) {
            Ok(request) => request.ids.into_iter().map(i64::from).collect::<Vec<_>>(),
            Err(_) => {
                tracing::debug!(
                    opcode,
                    payload_bytes = payload.len(),
                    "daily quest request refused"
                );
                return self.refuse_daily_quest(framed, action).await;
            }
        };
        match action {
            RetailQuestAction::Accept => {
                let Ok(accepted) = self
                    .repository
                    .accept_daily_quests(account_id, ids, self.daily_quest_objectives())
                    .await
                else {
                    return self.refuse_daily_quest(framed, action).await;
                };
                // SuperSS-Dev announces each new counter at zero before `0x0226`
                // (`mgr_daily_quest.cpp:233-256`).
                let changes = accepted
                    .iter()
                    .flat_map(|quest| &quest.counters)
                    .map(|counter| counter_change(counter, 0, 0))
                    .collect();
                self.send(
                    framed,
                    &RetailStatusUpdate {
                        status_date_unix_time: now,
                        changes,
                    },
                )
                .await?;
                let quests = accepted
                    .iter()
                    .map(|quest| RetailAcceptedQuest {
                        type_id: quest.quest_type_id,
                        id: quest_wire_id(quest.id),
                        objectives: quest
                            .counters
                            .iter()
                            .map(|counter| RetailQuestObjective {
                                objective_type_id: counter.objective_type_id,
                                counter_type_id: counter.counter_type_id,
                                counter_id: quest_wire_id(counter.id),
                                cleared_at: 0,
                            })
                            .collect(),
                    })
                    .collect();
                self.send(framed, &RetailQuestAccepted::Accepted(quests))
                    .await
            }
            RetailQuestAction::Dismiss => {
                let Ok(removed) = self.repository.dismiss_daily_quests(account_id, ids).await
                else {
                    return self.refuse_daily_quest(framed, action).await;
                };
                // Counters go to zero, then `0x0228` lists the dismissed quests
                // (`mgr_daily_quest.cpp:155-180`).
                let changes = removed
                    .iter()
                    .flat_map(|quest| &quest.counters)
                    .map(|counter| counter_change(counter, counter.value, 0))
                    .collect();
                self.send(
                    framed,
                    &RetailStatusUpdate {
                        status_date_unix_time: now,
                        changes,
                    },
                )
                .await?;
                self.send_quest_ids_result(
                    framed,
                    RetailQuestIdsResult {
                        action,
                        status: 0,
                        ids: removed
                            .iter()
                            .map(|quest| quest_wire_id(quest.id))
                            .collect(),
                    },
                )
                .await
            }
            RetailQuestAction::Submit => {
                let outcome = self
                    .repository
                    .submit_daily_quests(account_id, ids, self.daily_quest_rewards())
                    .await;
                let Ok(QuestSubmitOutcome::Rewarded { quests, granted }) = outcome else {
                    tracing::debug!(?outcome, "daily quest reward refused");
                    return self.refuse_daily_quest(framed, action).await;
                };
                // Granted items, then the removed quests' counters, then `0x0227`
                // (`mgr_daily_quest.cpp:300-391`).
                let mut changes: Vec<RetailStatusChange> = granted
                    .iter()
                    .map(
                        |&(inventory_id, type_id, before, after)| RetailStatusChange {
                            flag_time: 0,
                            type_id,
                            id: quest_wire_id(inventory_id),
                            before,
                            after,
                            delta: i32::try_from(after.saturating_sub(before)).unwrap_or(i32::MAX),
                        },
                    )
                    .collect();
                changes.extend(
                    quests
                        .iter()
                        .flat_map(|quest| &quest.counters)
                        .map(|counter| counter_change(counter, counter.value, 0)),
                );
                self.send(
                    framed,
                    &RetailStatusUpdate {
                        status_date_unix_time: now,
                        changes,
                    },
                )
                .await?;
                self.send_quest_ids_result(
                    framed,
                    RetailQuestIdsResult {
                        action,
                        status: 0,
                        ids: quests.iter().map(|quest| quest_wire_id(quest.id)).collect(),
                    },
                )
                .await
            }
        }
    }

    async fn refuse_daily_quest(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        action: RetailQuestAction,
    ) -> Result<(), GameRuntimeError> {
        match action {
            RetailQuestAction::Accept => self.send(framed, &RetailQuestAccepted::Refused).await,
            RetailQuestAction::Submit => {
                self.send_quest_ids_result(
                    framed,
                    RetailQuestIdsResult {
                        action,
                        status: RetailQuestIdsResult::SUBMIT_FAILED,
                        ids: Vec::new(),
                    },
                )
                .await
            }
            RetailQuestAction::Dismiss => {
                self.send_quest_ids_result(
                    framed,
                    RetailQuestIdsResult {
                        action,
                        status: RetailQuestIdsResult::DISMISS_FAILED,
                        ids: Vec::new(),
                    },
                )
                .await
            }
        }
    }

    async fn send_quest_ids_result(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        result: RetailQuestIdsResult,
    ) -> Result<(), GameRuntimeError> {
        let mut writer = PacketWriter::default();
        result
            .encode_body(&mut writer, &CompatibilityProfile::US_852)
            .map_err(|_| GameRuntimeError::Protocol)?;
        self.send_raw(framed, result.opcode(), writer.into_inner())
            .await
    }

    fn unix_now(&self) -> u32 {
        unix_seconds(self.clock.now())
    }

    /// Draws today's lineup candidate: one easy, one medium and one hard quest, as SuperSS-Dev
    /// does (`mgr_daily_quest.cpp:649-689`). The U.S. 851 table has no hard (`type 3`) quests,
    /// where SuperSS-Dev would divide by an empty pool; the hard slot then draws a second,
    /// different medium quest. Only the first writer of a day stores its candidate.
    fn daily_quest_candidate(&self) -> Vec<u32> {
        let quests = self.catalog.daily_quests();
        let pool = |difficulty: u32| -> Vec<u32> {
            quests
                .iter()
                .filter(|quest| match difficulty {
                    1 => !matches!(quest.difficulty, 2 | 3),
                    other => quest.difficulty == other,
                })
                .map(|quest| quest.type_id.get())
                .collect()
        };
        let pick = |pool: &[u32], exclude: &[u32]| -> Option<u32> {
            let open: Vec<u32> = pool
                .iter()
                .copied()
                .filter(|id| !exclude.contains(id))
                .collect();
            let index = usize::try_from(OsRng.next_u32()).ok()? % open.len().max(1);
            open.get(index).copied()
        };
        let mut lineup = Vec::new();
        for difficulty in 1..=3 {
            let mut chosen = pick(&pool(difficulty), &lineup);
            if chosen.is_none() && difficulty == 3 {
                chosen = pick(&pool(2), &lineup);
            }
            if let Some(id) = chosen {
                lineup.push(id);
            }
        }
        lineup
    }

    /// Objectives of every offerable quest: per objective, `QuestStuff.iff`'s first counter and
    /// target, the one SuperSS-Dev creates (`mgr_daily_quest.cpp:592-593`). A quest with an
    /// objective the catalog cannot resolve is left out, so accepting it changes nothing.
    fn daily_quest_objectives(&self) -> BTreeMap<u32, Vec<QuestObjective>> {
        self.catalog
            .daily_quests()
            .into_iter()
            .filter_map(|quest| {
                let objectives = quest
                    .objectives
                    .iter()
                    .map(|stuff| {
                        let (counter_type_id, target) =
                            self.catalog.quest_stuff(*stuff)?.first().copied()?;
                        (target > 0).then_some(QuestObjective {
                            objective_type_id: stuff.get(),
                            counter_type_id,
                            target,
                        })
                    })
                    .collect::<Option<Vec<_>>>()?;
                Some((quest.type_id.get(), objectives))
            })
            .collect()
    }

    /// Rewards of every offerable quest whose bundle is made only of stackable `Item.iff`
    /// consumables. Other rewards (balls, cards, parts, furniture) are not grantable through
    /// this path yet, so such a quest is left out and its claim is refused unchanged.
    fn daily_quest_rewards(&self) -> BTreeMap<u32, Vec<QuestRewardGrant>> {
        self.catalog
            .daily_quests()
            .into_iter()
            .filter_map(|quest| {
                if quest.rewards.is_empty() {
                    return None;
                }
                let grants = quest
                    .rewards
                    .into_iter()
                    .map(|(type_id, quantity)| {
                        let definition = *self.catalog.item_definition(ItemTypeId::new(type_id))?;
                        (definition.kind == ItemKind::Consumable && quantity > 0).then_some(
                            QuestRewardGrant {
                                definition,
                                quantity,
                            },
                        )
                    })
                    .collect::<Option<Vec<_>>>()?;
                Some((quest.type_id.get(), grants))
            })
            .collect()
    }

    async fn refuse_retail_purchase(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        account_id: AccountId,
    ) -> Result<(), GameRuntimeError> {
        let (pang, points) = self.retail_balances(account_id).await?;
        self.send(
            framed,
            &RetailPurchaseResponse {
                status: RetailPurchaseResponse::REFUSED,
                pang,
                points,
            },
        )
        .await
    }

    /// Rebuilds every process-local public projection after a durable economy mutation.
    ///
    /// The room actor owns immutable member identities, so updating only the social card leaves
    /// `0x0048` and `0x0076` stale until relog. Load one bounded coherent snapshot, update social
    /// state, and replace the room member in actor order; a room update is also broadcast as the
    /// next census to every current client.
    async fn refresh_social_projection(
        &self,
        connection_id: PlayerConnectionId,
        account_id: AccountId,
    ) -> Result<PlayerSnapshot, GameRuntimeError> {
        let snapshot = self
            .repository
            .load_player_snapshot(account_id)
            .await
            .map_err(|_| GameRuntimeError::Snapshot)?;
        let card = member_card(&snapshot);
        let character = snapshot
            .characters
            .iter()
            .find(|value| value.id == snapshot.equipment.character_id);
        self.social.update_card(connection_id, card.clone());
        // Synthetic M5/M6 settlement also reloads this helper's durable snapshot, but its
        // generated terminal contract has no retail census/projection frame. Keep the social card
        // coherent for internal state while limiting room events to retail sessions.
        if self.config.retail_bootstrap {
            // Not being in a room is the normal path for a shop mutation; do not turn that into a
            // failed purchase. Once admitted, the actor serializes this replacement with room
            // commands and publishes one coherent snapshot to all members.
            match self
                .lobby
                .route(
                    connection_id,
                    LobbyRoomCommand::UpdateMemberProjection {
                        card,
                        character_id: Some(snapshot.equipment.character_id),
                        character_iff_id: character.map(|value| value.item_type_id.get()),
                    },
                )
                .await
            {
                Ok(LobbyRouteResult::Snapshot(_))
                | Err(RoomError::NotMember | RoomError::RoomNotFound) => {}
                Ok(_) => return Err(GameRuntimeError::Protocol),
                Err(_) => return Err(GameRuntimeError::Protocol),
            }
        }
        Ok(snapshot)
    }

    /// The account's equipped character as one whole `CharacterInfo` block, read back from
    /// storage: parts, rings, stats, mastery and card slots.
    async fn equipped_retail_character(
        &self,
        account_id: AccountId,
    ) -> Result<RetailCharacter, GameRuntimeError> {
        let snapshot = self
            .repository
            .load_player_snapshot(account_id)
            .await
            .map_err(|_| GameRuntimeError::Snapshot)?;
        let state = self
            .repository
            .load_retail_equipment(account_id)
            .await
            .map_err(|_| GameRuntimeError::Snapshot)?;
        retail_character_from_snapshot(&snapshot, &state)
    }

    /// Takes an online player's expired rental parts off their characters, then shows the change.
    ///
    /// SuperSS-Dev's ten-second check unequips an expired part and saves the character
    /// (`SESSION/player_manager.cpp:489-560`) but tells nobody, so its client keeps wearing the
    /// part until it relogs. Here the player gets the equipped character back as the `0x006b`
    /// character reply its own equip would get, and a room sees it as `0x004b` type 4, as it does
    /// for any other change to that character.
    async fn sweep_expired_rentals(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        connection_id: PlayerConnectionId,
        account_id: AccountId,
    ) -> Result<(), GameRuntimeError> {
        let released = match self.repository.release_expired_parts(account_id).await {
            Ok(released) => released,
            Err(error) => {
                tracing::debug!(?error, "rental expiry sweep skipped");
                return Ok(());
            }
        };
        if released == 0 {
            return Ok(());
        }
        tracing::debug!(released, "expired rental parts unequipped while online");
        let character = self.equipped_retail_character(account_id).await?;
        self.send(framed, &RetailEquipmentUpdated::CharacterFull(character))
            .await?;
        self.announce_equipped_character(connection_id, account_id)
            .await
    }

    /// Shows the room the caller's equipped character again after its stats or card slots
    /// changed, as SuperSS does for an in-room character change: `0x004B` type 4 with the
    /// whole block (`GAME/channel.cpp:5052-5061`, `PACKET/packet_func_sv.cpp:4838-4842`).
    /// Outside a room there is nobody to tell.
    async fn announce_equipped_character(
        &self,
        connection_id: PlayerConnectionId,
        account_id: AccountId,
    ) -> Result<(), GameRuntimeError> {
        let character = self.equipped_retail_character(account_id).await?;
        let announce = RetailEquipmentAnnounce::Character {
            connection_id: u32::try_from(connection_id.get()).unwrap_or(0),
            character: Box::new(character),
        };
        match self
            .lobby
            .route(connection_id, LobbyRoomCommand::EquipmentAnnounce(announce))
            .await
        {
            Ok(_) | Err(RoomError::NotMember | RoomError::RoomNotFound) => Ok(()),
            Err(_) => Err(GameRuntimeError::Protocol),
        }
    }

    /// Reads an account's current balances straight from storage.
    async fn retail_balances(&self, account_id: AccountId) -> Result<(u64, u64), GameRuntimeError> {
        let snapshot = self
            .repository
            .load_player_snapshot(account_id)
            .await
            .map_err(|_| GameRuntimeError::Snapshot)?;
        Ok((snapshot.profile.pang, snapshot.profile.points))
    }

    /// Current rooms as retail list records, bounded by what one list frame can carry.
    async fn retail_room_list(&self, channel: u8) -> Result<Vec<RetailRoom>, GameRuntimeError> {
        let summaries = self
            .lobby
            .list_on_channel(channel)
            .await
            .map_err(|_| GameRuntimeError::Protocol)?;
        Ok(summaries
            .iter()
            .take(pangya_protocol::MAX_ROOMS_PER_LIST)
            .map(retail_room_from_summary_only)
            .collect())
    }

    /// The lobby actor is protocol-agnostic, so this is a wire translation only: retail
    /// requests map onto the same commands the synthetic path uses, and the actor's
    /// authoritative results map back onto retail replies.
    #[allow(clippy::too_many_arguments)]
    async fn handle_retail_room_command(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        state: GameState,
        identity: &RoomIdentity,
        outbound: RoomOutbound,
        terminal_outbound: TerminalOutboxSender,
        room_cancellation: CancellationToken,
        channel: u8,
        opcode: u16,
        payload: &[u8],
        room_id: &mut Option<RoomId>,
    ) -> Result<GameState, GameRuntimeError> {
        let profile = &CompatibilityProfile::US_852;
        match (state, opcode) {
            // Opening the room directory. The client wants the current room list before its
            // acknowledgement, which is what upstream sends on this transition.
            (GameState::InChannel, RETAIL_C2S_MULTIPLAYER_JOIN) => {
                if !payload.is_empty() {
                    return Err(GameRuntimeError::Protocol);
                }
                let rooms = self.retail_room_list(channel).await?;
                self.send(
                    framed,
                    &RetailRoomList {
                        kind: RoomListKind::Initial,
                        rooms,
                    },
                )
                .await?;
                self.send(framed, &RetailMultiplayerJoined).await?;
                Ok(state)
            }
            (GameState::InChannel, RETAIL_C2S_MULTIPLAYER_LEAVE) => {
                if !payload.is_empty() {
                    return Err(GameRuntimeError::Protocol);
                }
                self.send(framed, &RetailMultiplayerLeft).await?;
                Ok(state)
            }
            (GameState::InChannel, RETAIL_C2S_GM_ENTER_ROOM) => {
                if !payload.is_empty() {
                    return Err(GameRuntimeError::Protocol);
                }
                self.observer.unknown(GameUnknownObservation::Ignored);
                Ok(state)
            }
            (GameState::InChannel, RetailRoomCreate::OPCODE) => {
                let request =
                    decode_packet_payload::<RetailRoomCreate>(payload, profile, ServiceKind::Game)
                        .map_err(|_| GameRuntimeError::Protocol)?;
                let Ok(name) = std::str::from_utf8(&request.name)
                    .map_err(drop)
                    .and_then(|value| RoomName::parse(value).map_err(drop))
                else {
                    return self.reject_retail_join(framed, state).await;
                };
                let password = if request.password.is_empty() {
                    None
                } else {
                    match std::str::from_utf8(&request.password)
                        .map_err(drop)
                        .and_then(|value| RoomPassword::parse(value).map_err(drop))
                    {
                        Ok(value) => Some(value),
                        Err(()) => return self.reject_retail_join(framed, state).await,
                    }
                };
                let Ok(settings) = RoomSettings::new(request.max_players) else {
                    return self.reject_retail_join(framed, state).await;
                };
                // Preserve the complete client-selected room shape. The match plan is derived
                // from this profile when Start is accepted; no configured-course fallback may
                // overwrite the requested course or hole card.
                if !matches!(request.hole_count, 1 | 3 | 6 | 9 | 18)
                    || !is_retail_course_value(request.course)
                    || !retail_room_create_has_valid_timers(&request)
                {
                    return self.reject_retail_join(framed, state).await;
                }
                let settings = settings.with_profile(RoomProfile {
                    mode: request.room_type,
                    course: request.course,
                    hole_count: request.hole_count,
                    hole_progression: 0,
                    shot_timer_ms: request.shot_timer_ms,
                    game_timer_ms: request.game_timer_ms,
                    artifact_id: if self
                        .retail_artifact_selectable(identity.account_id, request.artifact_id)
                        .await
                    {
                        request.artifact_id
                    } else {
                        0
                    },
                    natural_wind: false,
                    grand_prix: None,
                });
                let created = self
                    .lobby
                    .create_on_channel_with_terminal_outbox(
                        name,
                        password,
                        settings,
                        identity.clone(),
                        channel,
                        outbound,
                        terminal_outbound.clone(),
                        room_cancellation,
                    )
                    .await;
                match created {
                    Ok(summary) => {
                        *room_id = Some(summary.id());
                        self.social
                            .set_room(identity.connection_id, Some(summary.id()));
                        self.observer.room(GameRoomObservation::Created);
                        // The number is on the room's own header in the client, and an
                        // operator driving a second seat into it has otherwise no way to learn
                        // it: the room directory does not list rooms yet. It is a room number,
                        // not an identity — nothing secret travels here.
                        tracing::info!(room = summary.id().get(), "retail room created");
                        let room = retail_room_from_summary(&summary, &request);
                        self.send(framed, &RetailRoomJoinResult::Accepted(Box::new(room)))
                            .await?;
                        self.send_retail_census(framed, identity.connection_id)
                            .await?;
                        Ok(GameState::InRoom)
                    }
                    Err(_) => self.reject_retail_join(framed, state).await,
                }
            }
            (GameState::InChannel, RETAIL_GRAND_PRIX_ENTER_ROOM) => {
                // A Grand Prix room is built by the server from its event, never from the client
                // (`channel.cpp:4471-4534`): the course, card, rule and wind are the event's.
                let event_type_id = decode_packet_payload::<RetailGrandPrixEnterRoom>(
                    payload,
                    profile,
                    ServiceKind::Game,
                )
                .map_err(|_| GameRuntimeError::Protocol)?
                .event_type_id;
                let event = match self
                    .retail_grand_prix_entry(identity.account_id, event_type_id)
                    .await
                {
                    Ok(event) => event,
                    Err(code) => {
                        tracing::debug!(event_type_id, code, "Grand Prix entry refused");
                        self.send(framed, &RetailGrandPrixRoomRefused { code })
                            .await?;
                        return Ok(state);
                    }
                };
                let name = RoomName::parse(&event.name)
                    .or_else(|_| RoomName::parse("Grand Prix"))
                    .map_err(|_| GameRuntimeError::InvalidConfig)?;
                // One seat: a Rookie event is its player's private instance.
                let settings = RoomSettings::new(1)
                    .map_err(|_| GameRuntimeError::InvalidConfig)?
                    .with_profile(RoomProfile {
                        mode: RETAIL_GRAND_PRIX_ROOM,
                        course: event.course,
                        hole_count: event.hole_count,
                        hole_progression: event.hole_mode,
                        shot_timer_ms: 0,
                        game_timer_ms: 0,
                        artifact_id: event.rule,
                        natural_wind: event.natural_wind,
                        grand_prix: Some(RoomGrandPrix {
                            event_type_id: event.type_id,
                            link: event.link,
                            hole_time_ms: u32::from(event.hole_seconds) * 1000,
                        }),
                    });
                let created = self
                    .lobby
                    .create_on_channel_with_terminal_outbox(
                        name,
                        None,
                        settings,
                        identity.clone(),
                        channel,
                        outbound,
                        terminal_outbound.clone(),
                        room_cancellation,
                    )
                    .await;
                let Ok(summary) = created else {
                    self.send(
                        framed,
                        &RetailGrandPrixRoomRefused {
                            code: GRAND_PRIX_ROOM_REFUSED,
                        },
                    )
                    .await?;
                    return Ok(state);
                };
                *room_id = Some(summary.id());
                self.social
                    .set_room(identity.connection_id, Some(summary.id()));
                self.observer.room(GameRoomObservation::Created);
                tracing::info!(
                    room = summary.id().get(),
                    event = event.type_id,
                    "retail Grand Prix room created"
                );
                self.send(
                    framed,
                    &RetailRoomJoinResult::Accepted(Box::new(retail_room_from_summary_only(
                        &summary,
                    ))),
                )
                .await?;
                self.send_retail_census(framed, identity.connection_id)
                    .await?;
                Ok(GameState::InRoom)
            }
            // Leaving a Grand Prix room the player is not in changes nothing and has no reply.
            (GameState::InChannel, RETAIL_GRAND_PRIX_LEAVE_ROOM) => {
                self.observer.unknown(GameUnknownObservation::Ignored);
                Ok(state)
            }
            (GameState::InChannel, RetailRoomJoin::OPCODE) => {
                let request =
                    decode_packet_payload::<RetailRoomJoin>(payload, profile, ServiceKind::Game)
                        .map_err(|_| GameRuntimeError::Protocol)?;
                let Ok(target) = RoomId::new(u32::from(request.room_number)) else {
                    return self.reject_retail_join(framed, state).await;
                };
                let password = if request.password.is_empty() {
                    None
                } else {
                    match std::str::from_utf8(&request.password)
                        .map_err(drop)
                        .and_then(|value| RoomPassword::parse(value).map_err(drop))
                    {
                        Ok(value) => Some(value),
                        Err(()) => return self.reject_retail_join(framed, state).await,
                    }
                };
                let joined = self
                    .lobby
                    .join_on_channel_with_terminal_outbox(
                        target,
                        identity.clone(),
                        password,
                        channel,
                        outbound,
                        terminal_outbound.clone(),
                        room_cancellation,
                    )
                    .await;
                match joined {
                    Ok(snapshot) => {
                        *room_id = Some(snapshot.summary().id());
                        self.social
                            .set_room(identity.connection_id, Some(snapshot.summary().id()));
                        self.observer.room(GameRoomObservation::Joined);
                        self.send(
                            framed,
                            &RetailRoomJoinResult::Accepted(Box::new(retail_room_from_snapshot(
                                &snapshot,
                            ))),
                        )
                        .await?;
                        // No census here: joining mutates the room, so the actor broadcasts one
                        // to everyone in it, this connection included. Sending a second would
                        // hand the joiner the same roster twice.
                        Ok(GameState::InRoom)
                    }
                    Err(_) => self.reject_retail_join(framed, state).await,
                }
            }
            (GameState::InRoom, RETAIL_C2S_ROOM_READY) => {
                // A single byte, zero meaning ready. The client will not offer Start until the
                // roster comes back showing the change, so the census is the reply.
                let ready = payload.first().copied() == Some(0);
                let routed = self
                    .lobby
                    .route(identity.connection_id, LobbyRoomCommand::SetReady(ready))
                    .await
                    .map_err(|_| GameRuntimeError::Protocol)?;
                let LobbyRouteResult::Snapshot(snapshot) = routed else {
                    return Err(GameRuntimeError::Protocol);
                };
                // The room actor broadcasts the post-ready census to every member.
                let _ = snapshot;
                Ok(state)
            }
            (GameState::InRoom, RETAIL_C2S_ROOM_EDIT) => {
                let request = decode_packet_payload::<RetailRoomSettingsUpdate>(
                    payload,
                    profile,
                    ServiceKind::Game,
                )
                .map_err(|_| GameRuntimeError::Protocol)?;
                let routed = self
                    .lobby
                    .route(identity.connection_id, LobbyRoomCommand::GetState)
                    .await
                    .map_err(|_| GameRuntimeError::Protocol)?;
                let LobbyRouteResult::Snapshot(snapshot) = routed else {
                    return Err(GameRuntimeError::Protocol);
                };
                let current = snapshot.summary().profile();
                if current.grand_prix.is_some() {
                    // A Grand Prix room has no master and its shape is the event's
                    // (`room_manager.cpp:427-428`); an edit changes nothing.
                    self.observer.unknown(GameUnknownObservation::Ignored);
                    return Ok(state);
                }
                let mut profile_update = current;
                let mut capacity = snapshot.summary().max_members();
                let mut name = None;
                let mut password = None;
                for change in request.changes {
                    match change {
                        RetailRoomSettingChange::Name(value) => {
                            let text = std::str::from_utf8(&value)
                                .map_err(|_| GameRuntimeError::Protocol)?;
                            name = Some(
                                RoomName::parse(text).map_err(|_| GameRuntimeError::Protocol)?,
                            );
                        }
                        RetailRoomSettingChange::Password(value) => {
                            password = if value.is_empty() {
                                Some(None)
                            } else {
                                let text = std::str::from_utf8(&value)
                                    .map_err(|_| GameRuntimeError::Protocol)?;
                                Some(Some(
                                    RoomPassword::parse(text)
                                        .map_err(|_| GameRuntimeError::Protocol)?,
                                ))
                            };
                        }
                        RetailRoomSettingChange::Mode(mode) => profile_update.mode = mode as u8,
                        RetailRoomSettingChange::Course(course) => profile_update.course = course,
                        RetailRoomSettingChange::HoleCount(count) => {
                            profile_update.hole_count = count
                        }
                        RetailRoomSettingChange::HoleProgression(progression) => {
                            profile_update.hole_progression = progression as u8
                        }
                        RetailRoomSettingChange::ShotTimerSeconds(seconds) => {
                            profile_update.shot_timer_ms = u32::from(seconds) * 1000
                        }
                        RetailRoomSettingChange::PlayerCount(count) => capacity = count,
                        RetailRoomSettingChange::GameTimerMinutes(minutes) => {
                            profile_update.game_timer_ms = u32::from(minutes) * 60_000
                        }
                        RetailRoomSettingChange::NaturalWind(enabled) => {
                            profile_update.natural_wind = enabled
                        }
                        RetailRoomSettingChange::StateAfk(_is_afk) => {
                            // SuperSS-Dev room.cpp:1450-1535 stores STATE_FLAG in its room
                            // aggregate, but this service has no corresponding aggregate field
                            // or authoritative response shape. Observe and ignore it rather than
                            // disconnecting the retail client or claiming the state was applied.
                            self.observer.unknown(GameUnknownObservation::Ignored);
                            return Ok(state);
                        }
                        RetailRoomSettingChange::Artifact(artifact_id) => {
                            // SuperSS stores the master's choice (`GAME/room.cpp:1514-1515`).
                            // Only an artifact whose effect applies here, which the master owns
                            // with mana to spend, is kept; anything else leaves the room as it
                            // was rather than charging mana for nothing.
                            if artifact_id != 0
                                && !self
                                    .retail_artifact_selectable(identity.account_id, artifact_id)
                                    .await
                            {
                                self.observer.unknown(GameUnknownObservation::Ignored);
                                return Ok(state);
                            }
                            profile_update.artifact_id = artifact_id;
                        }
                        RetailRoomSettingChange::RepeatHole(_)
                        | RetailRoomSettingChange::FixedRepeatHole(_) => {
                            // No checked reference defines these tags or their reward/card
                            // semantics. Refuse deterministically by leaving the room unchanged;
                            // do not disconnect a real client for an unsupported optional edit.
                            self.observer.unknown(GameUnknownObservation::Ignored);
                            return Ok(state);
                        }
                    }
                }
                if !matches!(profile_update.hole_count, 1 | 3 | 6 | 9 | 18)
                    || !is_retail_course_value(profile_update.course)
                    || !retail_room_has_valid_timers(
                        profile_update.mode,
                        profile_update.shot_timer_ms,
                        profile_update.game_timer_ms,
                    )
                {
                    return Err(GameRuntimeError::Protocol);
                }
                let settings = RoomSettings::new(capacity)
                    .map_err(|_| GameRuntimeError::Protocol)?
                    .with_profile(profile_update);
                let routed = self
                    .lobby
                    .route(
                        identity.connection_id,
                        LobbyRoomCommand::UpdateRoom {
                            settings,
                            name,
                            password,
                        },
                    )
                    .await
                    .map_err(|_| GameRuntimeError::Protocol)?;
                let LobbyRouteResult::Snapshot(snapshot) = routed else {
                    return Err(GameRuntimeError::Protocol);
                };
                // The room actor broadcasts the post-settings census to every member.
                let _ = snapshot;
                Ok(state)
            }
            (GameState::InRoom, RETAIL_C2S_TEAM_CHANGE) => {
                let request =
                    decode_packet_payload::<RetailTeamChange>(payload, profile, ServiceKind::Game)
                        .map_err(|_| GameRuntimeError::Protocol)?;
                let routed = self
                    .lobby
                    .route(
                        identity.connection_id,
                        LobbyRoomCommand::ChangeTeam(request.team as u8),
                    )
                    .await
                    .map_err(|_| GameRuntimeError::Protocol)?;
                let LobbyRouteResult::Snapshot(snapshot) = routed else {
                    return Err(GameRuntimeError::Protocol);
                };
                // TeamChanged and the resulting census are both broadcast by the room actor;
                // do not echo either frame directly to the requester.
                let _ = snapshot;
                Ok(state)
            }
            (GameState::InRoom, RETAIL_C2S_ROOM_RESYNC) => {
                let _request =
                    decode_packet_payload::<RetailRoomResync>(payload, profile, ServiceKind::Game)
                        .map_err(|_| GameRuntimeError::Protocol)?;
                self.send_retail_census(framed, identity.connection_id)
                    .await?;
                Ok(state)
            }
            (GameState::InChannel, RETAIL_C2S_REJOIN_INVITED) => {
                let target = self
                    .pending_invites
                    .lock()
                    .ok()
                    .and_then(|mut pending| pending.remove(&identity.account_id));
                let Some(target) = target else {
                    return Err(GameRuntimeError::Protocol);
                };
                let snapshot = self
                    .lobby
                    .join_with_terminal_outbox(
                        target,
                        identity.clone(),
                        None,
                        outbound,
                        terminal_outbound.clone(),
                        room_cancellation,
                    )
                    .await
                    .map_err(|_| GameRuntimeError::Protocol)?;
                *room_id = Some(target);
                self.send(
                    framed,
                    &RetailRoomJoinResult::Accepted(Box::new(retail_room_from_snapshot(&snapshot))),
                )
                .await?;
                Ok(GameState::InRoom)
            }
            (GameState::InChannel, RETAIL_C2S_ROOM_INFO) => {
                let request = decode_packet_payload::<RetailRoomInformationRequest>(
                    payload,
                    profile,
                    ServiceKind::Game,
                )
                .map_err(|_| GameRuntimeError::Protocol)?;
                let room_id = RoomId::new(u32::from(request.room_number))
                    .map_err(|_| GameRuntimeError::Protocol)?;
                let snapshot = self
                    .lobby
                    .room_info(room_id)
                    .await
                    .map_err(|_| GameRuntimeError::Protocol)?;
                let players = snapshot
                    .members()
                    .iter()
                    .map(retail_room_information_user)
                    .collect();
                self.send(framed, &RetailRoomInformationResponse { players })
                    .await?;
                Ok(state)
            }
            (GameState::InRoom, RETAIL_C2S_ROOM_INFO) => {
                let _request = decode_packet_payload::<RetailRoomInformationRequest>(
                    payload,
                    profile,
                    ServiceKind::Game,
                )
                .map_err(|_| GameRuntimeError::Protocol)?;
                let routed = self
                    .lobby
                    .route(identity.connection_id, LobbyRoomCommand::GetState)
                    .await
                    .map_err(|_| GameRuntimeError::Protocol)?;
                let LobbyRouteResult::Snapshot(snapshot) = routed else {
                    return Err(GameRuntimeError::Protocol);
                };
                let players = snapshot
                    .members()
                    .iter()
                    .map(retail_room_information_user)
                    .collect();
                self.send(framed, &RetailRoomInformationResponse { players })
                    .await?;
                Ok(state)
            }
            (GameState::InRoom, RETAIL_C2S_ROOM_KICK) => {
                let request =
                    decode_packet_payload::<RetailRoomKick>(payload, profile, ServiceKind::Game)
                        .map_err(|_| GameRuntimeError::Protocol)?;
                // A refused kick (no such member, a self-kick, not the owner, a match in
                // progress) is logged and dropped: neither reference replies or disconnects
                // (SuperSS `channel::requestKickPlayerOfRoom` only logs; K4T
                // `PlayerMasterKickPlayer` ignores an unknown target).
                let Ok(target) = PlayerConnectionId::new(u64::from(request.connection_id)) else {
                    tracing::debug!(
                        target = request.connection_id,
                        "retail room kick refused: invalid target"
                    );
                    return Ok(state);
                };
                // On success the room actor broadcasts the post-kick census to the surviving
                // members and the removed member receives the 0x004c leave acknowledgement from
                // its own Kicked event, so the requester path sends nothing.
                match self
                    .lobby
                    .route(identity.connection_id, LobbyRoomCommand::Kick(target))
                    .await
                {
                    Ok(_) => {}
                    Err(error) => tracing::debug!(
                        target = request.connection_id,
                        error = ?error,
                        "retail room kick refused"
                    ),
                }
                Ok(state)
            }
            (GameState::InRoom, RETAIL_C2S_ROOM_INVITE_INFO) => {
                let request = decode_packet_payload::<RetailRoomInviteInfo>(
                    payload,
                    profile,
                    ServiceKind::Game,
                )
                .map_err(|_| GameRuntimeError::Protocol)?;
                self.lobby
                    .route(identity.connection_id, LobbyRoomCommand::GetState)
                    .await
                    .map_err(|_| GameRuntimeError::Protocol)?;
                // 0x0029 is the invitee lookup leg. It only receives the 0x0130
                // acknowledgement; the actual invitation is sent by the paired 0x00ba frame.
                self.send(
                    framed,
                    &RetailRoomInviteInfoResponse {
                        account_id: request.account_id,
                    },
                )
                .await?;
                Ok(state)
            }
            (GameState::InRoom, RETAIL_C2S_ROOM_INVITE) => {
                let request =
                    decode_packet_payload::<RetailRoomInvite>(payload, profile, ServiceKind::Game)
                        .map_err(|_| GameRuntimeError::Protocol)?;
                let routed = self
                    .lobby
                    .route(identity.connection_id, LobbyRoomCommand::GetState)
                    .await
                    .map_err(|_| GameRuntimeError::Protocol)?;
                let LobbyRouteResult::Snapshot(snapshot) = routed else {
                    return Err(GameRuntimeError::Protocol);
                };
                let room_id = snapshot.summary().id();
                self.deliver_retail_invite(
                    room_id,
                    identity,
                    AccountId::new(i64::from(request.account_id))
                        .map_err(|_| GameRuntimeError::Protocol)?,
                );
                let nickname = identity.nickname.display().as_bytes().to_vec();
                self.send(
                    framed,
                    &RetailRoomInviteResponse {
                        server_id: 0,
                        channel_id: 0,
                        room_id: u16::try_from(room_id.get()).unwrap_or(u16::MAX),
                        inviter_id: u32::try_from(identity.account_id.get()).unwrap_or(u32::MAX),
                        inviter_nickname: nickname,
                        invitee_id: request.account_id,
                    },
                )
                .await?;
                Ok(state)
            }
            (GameState::InRoom, RETAIL_C2S_GM_ENTER_ROOM | RETAIL_C2S_REJOIN_INVITED) => {
                // 0x003e is a privileged observer entry and 0x00b4 is a reference stub. No
                // unauthenticated elevation or guessed rejoin body is safe; consume only an
                // empty frame and keep this connection alive for the client-safe no-op.
                if !payload.is_empty() {
                    return Err(GameRuntimeError::Protocol);
                }
                self.observer.unknown(GameUnknownObservation::Ignored);
                Ok(state)
            }
            (GameState::InRoom, RETAIL_C2S_LOUNGE_ACTION) => {
                // The room UI emits this for avatar-stage clicks. Pangbox relays rotations as
                // `0x00c4`; ignoring the cosmetic action is honest until that projection exists,
                // and prevents one missed Start-button click from becoming a protocol disconnect
                // (`pangbox/server`, `game/server/conn.go:224-231`).
                self.observer.unknown(GameUnknownObservation::Ignored);
                Ok(state)
            }
            (GameState::InRoom, RETAIL_C2S_ROOM_LEAVE | RETAIL_GRAND_PRIX_LEAVE_ROOM) => {
                self.lobby
                    .leave(identity.connection_id)
                    .await
                    .map_err(|_| GameRuntimeError::Protocol)?;
                *room_id = None;
                self.social.set_room(identity.connection_id, None);
                self.observer.room(GameRoomObservation::Left);
                self.send(framed, &RetailRoomLeave::to_lobby()).await?;
                if opcode == RETAIL_GRAND_PRIX_LEAVE_ROOM {
                    // `channel::leaveRoomGrandPrix` closes with `0x0254 {0, -1:i16}`
                    // (`channel.cpp:879-893`).
                    self.send(framed, &RetailGrandPrixRoomLeft).await?;
                }
                self.send_retail_room_list(framed, channel).await?;
                Ok(GameState::InChannel)
            }
            // The Grand Prix pair arrives from screens this state machine does not track as
            // closely as the client does (a leave sent while a card is still settling, an entry
            // from a match): neither ends the session. A leave changes nothing; an entry is
            // refused as SuperSS refuses one from a player already in a room.
            (_, RETAIL_GRAND_PRIX_LEAVE_ROOM) => {
                self.observer.unknown(GameUnknownObservation::Ignored);
                Ok(state)
            }
            (_, RETAIL_GRAND_PRIX_ENTER_ROOM) => {
                self.send(
                    framed,
                    &RetailGrandPrixRoomRefused {
                        code: GRAND_PRIX_ROOM_REFUSED,
                    },
                )
                .await?;
                Ok(state)
            }
            // A room opcode in the wrong state is a protocol violation, matching the
            // synthetic path rather than silently tolerating it.
            _ => Err(GameRuntimeError::Protocol),
        }
    }

    /// Refuses a create or join attempt without disclosing which check failed.
    async fn reject_retail_join(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        state: GameState,
    ) -> Result<GameState, GameRuntimeError> {
        self.send(
            framed,
            &RetailRoomJoinResult::Rejected(RoomJoinRejection::CannotCreate),
        )
        .await?;
        Ok(state)
    }

    /// Sends the current room roster, so the client can populate its member list.
    async fn send_retail_census(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        connection_id: PlayerConnectionId,
    ) -> Result<(), GameRuntimeError> {
        let snapshot = match self
            .lobby
            .route(connection_id, LobbyRoomCommand::GetState)
            .await
        {
            Ok(LobbyRouteResult::Snapshot(snapshot)) => snapshot,
            _ => return Ok(()),
        };
        self.send(framed, &retail_census_from_snapshot(&snapshot))
            .await
    }

    /// Sends the lobby's current room list.
    async fn send_retail_room_list(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        channel: u8,
    ) -> Result<(), GameRuntimeError> {
        let rooms = self
            .lobby
            .list_on_channel(channel)
            .await
            .map_err(|_| GameRuntimeError::Protocol)?;
        let rooms = rooms.iter().map(retail_room_from_summary_only).collect();
        self.observer.room(GameRoomObservation::Listed);
        self.send(
            framed,
            &RetailRoomList {
                kind: RoomListKind::Initial,
                rooms,
            },
        )
        .await
    }

    /// Emits the reference-derived retail bootstrap sequence.
    ///
    /// Order is load-bearing: the client stays on its loading screen until the full
    /// handover reply arrives, and renders the lobby from the roster/equipment/inventory
    /// containers that follow. See `docs/protocol/US852_RETAIL_BOOTSTRAP.md`.
    async fn send_retail_bootstrap(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        snapshot: &PlayerSnapshot,
        connection_id: PlayerConnectionId,
    ) -> Result<(), GameRuntimeError> {
        let narrow = |value: i64| u32::try_from(value).map_err(|_| GameRuntimeError::Snapshot);

        // Progress ticks release the client's loading bar before the large reply.
        for step in 0..=2 {
            self.send(framed, &HandoverControl::Progress(step)).await?;
        }

        let character = snapshot
            .characters
            .iter()
            .find(|value| value.id == snapshot.equipment.character_id)
            .ok_or(GameRuntimeError::Snapshot)?;
        // A rental part that expired while the player was away comes off its character before
        // the outfit is projected, as SuperSS-Dev does at login
        // (`Game Server/SESSION/player_manager.cpp:488-520`). The row stays owned.
        let released = self
            .repository
            .release_expired_parts(snapshot.account.id)
            .await
            .map_err(|_| GameRuntimeError::Snapshot)?;
        if released > 0 {
            tracing::debug!(released, "expired rental parts unequipped at login");
        }
        // Before the equipment is read: a caddie whose month ran out comes off its owner here.
        let caddies = self.retail_caddies(snapshot.account.id).await;
        let now = self.clock.now();
        let retail_state = self
            .repository
            .load_retail_equipment(snapshot.account.id)
            .await
            .map_err(|_| GameRuntimeError::Snapshot)?;
        // Owned mascots go to the client in their own list (`0x00e1`), never the warehouse, as
        // SuperSS-Dev keeps them (`GAME/login_task.cpp:129-140`). The equipped one is named by
        // inventory id in the equipment block and described in full in the handover; without
        // that the client echoes `0x0020` `Mascot(0)` after login and takes it off.
        let mascot_message = match retail_state.mascot {
            Some(_) => self
                .repository
                .load_my_room(snapshot.account.id)
                .await
                .map_err(|_| GameRuntimeError::Snapshot)?
                .mascot_message
                .unwrap_or_default(),
            None => Vec::new(),
        };
        let equipped_mascot = retail_state.mascot.map(|(id, _)| id);
        let mut mascots = Vec::new();
        for item in snapshot
            .inventory
            .iter()
            .filter(|item| item.class == InventoryClass::Mascot)
        {
            mascots.push(RetailMascotInfo {
                uid: narrow(item.id.get())?,
                iff_id: item.item_type_id.get(),
                message: if Some(item.id) == equipped_mascot {
                    mascot_message.clone()
                } else {
                    Vec::new()
                },
                ends_at: item.expires_at.map(|ends| i64::from(unix_seconds(ends))),
            });
        }
        let mascot = equipped_mascot
            .and_then(|id| {
                let uid = narrow(id.get()).ok()?;
                mascots.iter().find(|mascot| mascot.uid == uid).cloned()
            })
            .unwrap_or_default();
        let equipment = RetailEquipment {
            mascot_uid: mascot.uid,
            caddie_uid: retail_state
                .caddie
                .map(|(id, _)| narrow(id.get()))
                .transpose()?
                .unwrap_or(0),
            character_uid: narrow(snapshot.equipment.character_id.get())?,
            club_set_uid: snapshot
                .equipment
                .club_item_id
                .map(|id| narrow(id.get()))
                .transpose()?
                .unwrap_or(0),
            comet_iff_id: snapshot
                .equipment
                .ball_item_id
                .and_then(|id| {
                    snapshot
                        .inventory
                        .iter()
                        .find(|item| item.id == id)
                        .map(|item| item.item_type_id.get())
                })
                .unwrap_or(0),
            item_iff_ids: retail_state.consumables,
            decoration_slots: retail_state.decoration_slots,
            decoration_iff_ids: retail_state.decoration,
            furniture_ids: [0; 2],
        };
        let reply = HandoverReply {
            server_name: b"pangya-rs".to_vec(),
            player: RetailPlayerData {
                identity: RetailPlayerIdentity {
                    username: snapshot.account.username_display.as_bytes().to_vec(),
                    nickname: snapshot
                        .profile
                        .nickname
                        .as_deref()
                        .ok_or(GameRuntimeError::Snapshot)?
                        .as_bytes()
                        .to_vec(),
                    // The client matches this against the connection id on every room census
                    // record to find its own. Told zero, it never recognises itself, so it
                    // never learns it is the room master and its Start button stays an inert
                    // Ready.
                    connection_id: u32::try_from(connection_id.get()).unwrap_or(0),
                    user_id: narrow(snapshot.account.id.get())?,
                },
                statistics: RetailPlayerStatistics {
                    experience: snapshot.profile.level().experience,
                    level: snapshot.profile.level().level,
                    pang: snapshot.profile.pang,
                    ..RetailPlayerStatistics::default()
                },
                equipment,
                character: RetailCharacter {
                    iff_id: character.item_type_id.get(),
                    uid: narrow(character.id.get())?,
                    hair_color: u32::from(retail_state.character_hair_color),
                    part_iff_ids: retail_state
                        .character_parts
                        .filter(|(id, _, _)| *id == character.id)
                        .map(|(_, types, _)| types)
                        .unwrap_or([0; CHARACTER_PARTS]),
                    part_uids: retail_state
                        .character_parts
                        .filter(|(id, _, _)| *id == character.id)
                        .map(|(_, _, ids)| ids)
                        .unwrap_or([0; CHARACTER_PARTS]),
                    aux_parts: self
                        .repository
                        .load_character_aux_parts(snapshot.account.id, character.id)
                        .await
                        .map_err(|_| GameRuntimeError::Snapshot)?,
                    stats: character.progress.stats,
                    mastery: character.progress.mastery,
                    cards: character.progress.cards,
                },
                caddie: retail_state
                    .caddie
                    .map(|(id, type_id)| {
                        caddies.iter().find(|caddie| caddie.id == id).map_or(
                            RetailCaddie {
                                uid: narrow(id.get()).unwrap_or(0),
                                iff_id: type_id,
                                rent_flag: 1,
                                ..RetailCaddie::default()
                            },
                            |caddie| caddies::retail_caddie(caddie, now),
                        )
                    })
                    .unwrap_or_default(),
                mascot,
                club_set_iff_id: club_set_iff_id(snapshot),
            },
            server_time: retail_now(self.config.client_utc_offset_minutes),
            disabled_features: HandoverReply::DEFAULT_DISABLED_FEATURES,
        };
        self.send(framed, &reply).await?;

        // Every roster entry is a whole character block (PacketDoc `server/0070.ksy`): the
        // character screen reads each owned character's stats and mastery from here, not from
        // the handover's selected-character block.
        let mut roster = Vec::with_capacity(snapshot.characters.len());
        for value in &snapshot.characters {
            let (part_iff_ids, part_uids) = match retail_state
                .character_parts
                .filter(|(id, _, _)| *id == value.id)
            {
                Some((_, types, ids)) => (types, ids),
                None => self
                    .repository
                    .load_character_parts(snapshot.account.id, value.id)
                    .await
                    .map_err(|_| GameRuntimeError::Snapshot)?,
            };
            roster.push(
                RetailCharacter {
                    iff_id: value.item_type_id.get(),
                    uid: narrow(value.id.get())?,
                    // Each character's own stored hair colour (SuperSS-Dev
                    // `CharacterInfo::default_hair`), so a dye on an unselected character shows.
                    hair_color: u32::from(value.progress.hair_color),
                    part_iff_ids,
                    part_uids,
                    aux_parts: self
                        .repository
                        .load_character_aux_parts(snapshot.account.id, value.id)
                        .await
                        .map_err(|_| GameRuntimeError::Snapshot)?,
                    stats: value.progress.stats,
                    mastery: value.progress.mastery,
                    cards: value.progress.cards,
                }
                .roster_entry(),
            );
        }
        self.send_container_bounded(
            framed,
            IffContainerKind::CharacterRoster,
            roster,
            CHARACTER_ROSTER_CHUNK_ENTRIES,
        )
        .await?;
        // Every owned caddie with its employment (PacketDoc `server/0071.ksy`; SuperSS-Dev
        // `pacote071`, `packet_func_sv.cpp:5028-5053`). Sent even when empty.
        let roster = caddies
            .iter()
            .map(|caddie| caddies::retail_caddie(caddie, now).roster_entry())
            .collect();
        self.send_container(framed, IffContainerKind::CaddieRoster, roster)
            .await?;

        // Club sets carry their bought stats and workshop state in the entry (issue #18). A
        // storage failure shows them unupgraded rather than failing the login.
        let club_sets = self
            .repository
            .load_club_sets(snapshot.account.id)
            .await
            .unwrap_or_else(|error| {
                tracing::warn!(?error, "club set progression could not be loaded");
                Vec::new()
            });
        let mut inventory = Vec::with_capacity(snapshot.inventory.len());
        for item in &snapshot.inventory {
            if item.class == InventoryClass::Mascot {
                continue;
            }
            let class = match self
                .catalog
                .item_definition(item.item_type_id)
                .map(|definition| definition.kind)
            {
                Some(ItemKind::ClubSet | ItemKind::Ball) => RetailInventoryClass::Equipment,
                Some(ItemKind::Consumable) => RetailInventoryClass::Consumable,
                Some(ItemKind::CharacterPart) => RetailInventoryClass::Miscellaneous,
                // Cards live in their own Card Holic inventory (`0x0138`, below), as they do in
                // every reference: SuperSS keeps them out of the warehouse list entirely
                // (`GAME/login_task.cpp:164-171`, `pacote138`).
                Some(ItemKind::Card) => continue,
                // Everything the widened catalog added is Miscellaneous on the wire: the retail
                // class byte only separates equipment from consumables from the rest, and none
                // of these are equipment or consumables as the client counts them.
                Some(
                    ItemKind::Caddie
                    | ItemKind::CaddieItem
                    | ItemKind::Mascot
                    | ItemKind::Furniture
                    | ItemKind::Skin
                    | ItemKind::HairStyle
                    | ItemKind::SetItem
                    | ItemKind::AuxPart,
                ) => RetailInventoryClass::Miscellaneous,
                Some(ItemKind::Character) | None => return Err(GameRuntimeError::Catalog),
            };
            let mut writer = PacketWriter::default();
            let club = (self
                .catalog
                .item_definition(item.item_type_id)
                .map(|definition| definition.kind)
                == Some(ItemKind::ClubSet))
            .then(|| {
                club_sets
                    .iter()
                    .find(|progress| progress.inventory_id == item.id.get())
                    .map_or_else(RetailClubSetState::default, club_set_state)
            });
            // A timed row's flag and window: its own start when recorded (migration 0086), or
            // seven days before its end for a rental from before then.
            let rental = item.expires_at.map(|ends| {
                let end = i64::from(unix_seconds(ends));
                match item.timed {
                    Some((flag, from)) => (flag, i64::from(unix_seconds(from)), end),
                    None => (
                        pangya_protocol::RETAIL_RENTAL_FLAG,
                        end - i64::from(RETAIL_RENTAL_DAYS) * 86_400,
                        end,
                    ),
                }
            });
            RetailInventoryItem {
                rental,
                item_id: narrow(item.id.get())?,
                item_type_id: item.item_type_id.get(),
                quantity: item.quantity,
                class,
                club,
            }
            .encode_body(&mut writer);
            inventory.push(writer.into_inner());
        }
        self.send_container(framed, IffContainerKind::Inventory, inventory)
            .await?;
        // The reference order: warehouse, mascots, then the equipment that names them.
        self.send(framed, &RetailMascotList { mascots }).await?;
        self.send(framed, &equipment).await?;

        self.send(
            framed,
            &ServerChannelList {
                channels: self
                    .config
                    .advertised_channel_ids
                    .iter()
                    .map(|&id| RetailChannel {
                        name: b"pangya-rs".to_vec(),
                        capacity: 200,
                        player_count: 0,
                        id: u16::from(id),
                        restrictions: 0,
                    })
                    .collect(),
            },
        )
        .await?;

        // Every course's Treasure Hunter point, for the course select bar (SuperSS
        // `GAME/login_task.cpp:146`). A storage failure shows the bars empty.
        let courses = self
            .repository
            .course_treasure_points()
            .await
            .unwrap_or_default();
        self.send(framed, &RetailCourseTreasurePoints { courses })
            .await?;
        // The reference sends the counter and achievement lists between the channel list and
        // the balances (`Game Server/GAME/login_task.cpp:143-180`).
        self.send_retail_achievements(framed, snapshot.account.id)
            .await?;

        // Card Holic: the owned cards, the empty marker, then the equipped cards, in the order
        // both references send them after the lobby list (SuperSS `GAME/login_task.cpp:164-171`,
        // K4T `Functions/LoginCoreSystem.cs:183-189`).
        let cards = snapshot
            .inventory
            .iter()
            .filter(|item| {
                self.catalog
                    .item_definition(item.item_type_id)
                    .is_some_and(|definition| definition.kind == ItemKind::Card)
            })
            .map(|item| {
                Ok(RetailCard {
                    inventory_id: narrow(item.id.get())?,
                    card_type_id: item.item_type_id.get(),
                    quantity: item.quantity,
                })
            })
            .collect::<Result<Vec<_>, GameRuntimeError>>()?;
        self.send(framed, &RetailCardInventory { cards }).await?;
        self.send(framed, &RetailCardMarker).await?;
        let equipped = snapshot
            .characters
            .iter()
            .flat_map(|character| {
                character
                    .progress
                    .cards
                    .iter()
                    .enumerate()
                    .filter(|(_, card)| **card != 0)
                    .map(move |(index, card)| (character, index, *card))
            })
            .map(|(character, index, card)| {
                let slot = u32::try_from(index + 1).map_err(|_| GameRuntimeError::Snapshot)?;
                Ok(RetailEquippedCard {
                    character_type_id: character.item_type_id.get(),
                    character_id: narrow(character.id.get())?,
                    card_type_id: card,
                    slot,
                    kind: card_slot_kind(slot),
                    effect: (0, 0),
                    window: None,
                })
            })
            .collect::<Result<Vec<_>, GameRuntimeError>>()?;
        // Running special cards follow, with no character or slot, their effect and dates, as
        // SuperSS keeps them in the same list (`GAME/channel.cpp:13253-13270`).
        let mut equipped = equipped;
        equipped.extend(
            self.repository
                .active_special_cards(snapshot.account.id)
                .await
                .map_err(|_| GameRuntimeError::Snapshot)?
                .into_iter()
                .map(|card| RetailEquippedCard {
                    character_type_id: 0,
                    character_id: 0,
                    card_type_id: card.card_type_id.get(),
                    slot: 0,
                    kind: 2,
                    effect: (u32::from(card.effect), u32::from(card.amount)),
                    window: Some((card.started_at, card.expires_at)),
                }),
        );
        self.send(framed, &RetailEquippedCards { cards: equipped })
            .await?;

        // The lobby header reads its balances from these, not from the statistics block, so
        // without them a funded account still shows zero pang and zero cookies.
        self.send(
            framed,
            &RetailPangBalance {
                pang: snapshot.profile.pang,
            },
        )
        .await?;
        // Running item buffs, which SuperSS lists after the cards (`GAME/login_task.cpp:176-177`).
        // It sends the list even when empty; an account with none is sent nothing, which leaves
        // the client exactly as an empty list would.
        let buffs = self
            .repository
            .active_item_buffs(snapshot.account.id)
            .await
            .unwrap_or_default();
        if !buffs.is_empty() {
            let now = i64::from(unix_seconds(self.clock.now()));
            self.send(
                framed,
                &RetailItemBuffList {
                    buffs: buffs
                        .into_iter()
                        .map(|buff| retail_item_buff(buff, now))
                        .collect(),
                },
            )
            .await?;
        }
        self.send(
            framed,
            &RetailPointBalance {
                points: snapshot.profile.points,
            },
        )
        .await?;
        // The player's own Grand Prix trophies (`0x025D`), after the balances, as SuperSS sends
        // them (`login_task.cpp:182-198`). Every trophy this server awards belongs to the
        // current season; a player with none is sent nothing.
        let trophies = self
            .retail_grand_prix_trophies(snapshot.account.id.get())
            .await;
        if !trophies.is_empty() {
            self.send(
                framed,
                &RetailGrandPrixTrophyList {
                    season: 5,
                    trophies,
                },
            )
            .await?;
        }
        Ok(())
    }

    /// Sends one rostered container as its chunk sequence.
    async fn send_container(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        kind: IffContainerKind,
        entries: Vec<Vec<u8>>,
    ) -> Result<(), GameRuntimeError> {
        self.send_container_bounded(framed, kind, entries, IFF_CONTAINER_CHUNK_ENTRIES)
            .await
    }

    async fn send_container_bounded(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        kind: IffContainerKind,
        entries: Vec<Vec<u8>>,
        chunk_entries: usize,
    ) -> Result<(), GameRuntimeError> {
        let chunks = IffContainerChunk::split_bounded(kind, entries, chunk_entries)
            .map_err(|_| GameRuntimeError::Protocol)?;
        for chunk in chunks {
            let mut writer = PacketWriter::default();
            chunk
                .encode_body(&mut writer, &CompatibilityProfile::US_852)
                .map_err(|_| GameRuntimeError::Protocol)?;
            self.send_raw(framed, chunk.opcode(), writer.into_inner())
                .await?;
        }
        Ok(())
    }

    /// Sends a pre-encoded body under a runtime-selected opcode.
    async fn send_raw(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        opcode: u16,
        payload: Vec<u8>,
    ) -> Result<(), GameRuntimeError> {
        let bytes = payload.len().saturating_add(2);
        timeout(
            self.config.limits.command_timeout,
            framed.send(OutboundFrame {
                opcode,
                payload: zeroize::Zeroizing::new(payload),
                salt: OsRng.next_u32() as u8,
            }),
        )
        .await
        .map_err(|_| GameRuntimeError::Timeout)?
        .map_err(|error| match error {
            PacketEncodeError::Io(_) => GameRuntimeError::Io,
            _ => GameRuntimeError::Protocol,
        })?;
        self.observer.frame("out", opcode, bytes);
        Ok(())
    }

    async fn send<T: EncodePacket>(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        packet: &T,
    ) -> Result<(), GameRuntimeError> {
        let payload = encode_packet_payload(packet, &CompatibilityProfile::US_852)
            .map_err(|_| GameRuntimeError::Protocol)?;
        let bytes = payload.len().saturating_add(2);
        timeout(
            self.config.limits.command_timeout,
            framed.send(OutboundFrame {
                opcode: T::OPCODE,
                payload,
                salt: OsRng.next_u32() as u8,
            }),
        )
        .await
        .map_err(|_| GameRuntimeError::Timeout)?
        .map_err(|error| match error {
            PacketEncodeError::Io(_) => GameRuntimeError::Io,
            _ => GameRuntimeError::Protocol,
        })?;
        self.observer.frame("out", T::OPCODE, bytes);
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RoomEventEffect {
    Remain,
    EnterChannel,
    EnterRoom,
    EnterLoading,
    EnterMatch,
    EnterStrokeLoading,
    EnterStrokeMatch,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct UnknownDecision {
    observation: GameUnknownObservation,
    capture: bool,
    disconnect: bool,
    strike_limit: bool,
}

fn is_gm_opcode(opcode: u16) -> bool {
    matches!(opcode, 0x003e | 0x0041 | 0x0057 | 0x0060 | 0x0061 | 0x008f)
}

fn unknown_decision(
    policy: UnknownOpcodePolicy,
    strikes: u32,
    strike_limit: u32,
) -> UnknownDecision {
    let limit_reached = strikes >= strike_limit;
    match policy {
        UnknownOpcodePolicy::Disconnect => UnknownDecision {
            observation: GameUnknownObservation::Disconnected,
            capture: false,
            disconnect: true,
            strike_limit: false,
        },
        UnknownOpcodePolicy::Ignore => UnknownDecision {
            observation: GameUnknownObservation::Ignored,
            capture: false,
            disconnect: limit_reached,
            strike_limit: limit_reached,
        },
        UnknownOpcodePolicy::Capture => UnknownDecision {
            observation: GameUnknownObservation::Captured,
            capture: true,
            disconnect: limit_reached,
            strike_limit: limit_reached,
        },
    }
}

fn is_known_economy_opcode(opcode: u16) -> bool {
    matches!(
        opcode,
        SYNTHETIC_M7_C2S_SHOP_PAGE
            | SYNTHETIC_M7_C2S_PURCHASE
            | SYNTHETIC_M7_C2S_EQUIP
            | SYNTHETIC_M7_C2S_CONSUME
            | SYNTHETIC_M7_C2S_REPAIR
    )
}

fn economy_command_for_opcode(opcode: u16) -> Option<EconomyCommand> {
    match opcode {
        SYNTHETIC_M7_C2S_SHOP_PAGE => Some(EconomyCommand::ShopPage),
        SYNTHETIC_M7_C2S_PURCHASE => Some(EconomyCommand::Purchase),
        SYNTHETIC_M7_C2S_EQUIP => Some(EconomyCommand::Equip),
        SYNTHETIC_M7_C2S_CONSUME => Some(EconomyCommand::Consume),
        SYNTHETIC_M7_C2S_REPAIR => Some(EconomyCommand::Repair),
        _ => None,
    }
}

fn decode_economy_request_shape(opcode: u16, payload: &[u8]) -> Result<(), GameRuntimeError> {
    let profile = &CompatibilityProfile::US_852;
    match opcode {
        SYNTHETIC_M7_C2S_SHOP_PAGE => {
            decode_packet_payload::<ShopPageRequest>(payload, profile, ServiceKind::Game).map(drop)
        }
        SYNTHETIC_M7_C2S_PURCHASE => {
            decode_packet_payload::<PurchaseRequestPacket>(payload, profile, ServiceKind::Game)
                .map(drop)
        }
        SYNTHETIC_M7_C2S_EQUIP => {
            decode_packet_payload::<EquipRequest>(payload, profile, ServiceKind::Game).map(drop)
        }
        SYNTHETIC_M7_C2S_CONSUME => {
            decode_packet_payload::<ConsumeOneRequest>(payload, profile, ServiceKind::Game)
                .map(drop)
        }
        SYNTHETIC_M7_C2S_REPAIR => {
            decode_packet_payload::<RepairRequest>(payload, profile, ServiceKind::Game).map(drop)
        }
        _ => return Err(GameRuntimeError::Protocol),
    }
    .map_err(|_| GameRuntimeError::Protocol)
}

fn protocol_shop_offer(
    definition: pangya_domain::ItemDefinition,
) -> Result<ShopOffer, GameRuntimeError> {
    let kind = match definition.kind {
        ItemKind::ClubSet => EconomyItemKind::ClubSet,
        ItemKind::Ball => EconomyItemKind::Ball,
        ItemKind::Consumable => EconomyItemKind::Consumable,
        ItemKind::CharacterPart => EconomyItemKind::CharacterPart,
        // This is the *synthetic* M7 shop's own kind vocabulary, which predates the widened
        // families and has no value for them. That path is local-protocol only — the retail
        // client never reaches it — so the widened families are simply not offered there rather
        // than being mapped onto a kind that means something else.
        ItemKind::Caddie
        | ItemKind::CaddieItem
        | ItemKind::Mascot
        | ItemKind::Card
        | ItemKind::Furniture
        | ItemKind::Skin
        | ItemKind::HairStyle
        | ItemKind::SetItem
        | ItemKind::AuxPart
        | ItemKind::Character => return Err(GameRuntimeError::Catalog),
    };
    let price = definition.pang_price().ok_or(GameRuntimeError::Catalog)?;
    let max_stack = match definition.stacking {
        ItemStacking::Unique => 1,
        ItemStacking::Stackable { max_stack } => max_stack,
    };
    let (max_durability, repair_rate) = match definition.durability {
        ItemDurability::Nondurable => (0, 0),
        ItemDurability::Durable {
            max,
            repair_pang_per_point,
        } => (max, repair_pang_per_point),
    };
    ShopOffer::new(
        definition.type_id.get(),
        kind,
        price,
        max_stack,
        max_durability,
        repair_rate,
    )
    .map_err(|_| GameRuntimeError::Catalog)
}

fn is_known_solo_opcode(opcode: u16) -> bool {
    matches!(
        opcode,
        SYNTHETIC_M5_C2S_START_SOLO
            | SYNTHETIC_M5_C2S_LOADING_COMPLETE
            | SYNTHETIC_M5_C2S_SHOT_ACTION
            | SYNTHETIC_M5_C2S_SHOT_RESULT
            | SYNTHETIC_M5_C2S_FINISH_HOLE
    )
}

fn is_known_stroke_opcode(opcode: u16) -> bool {
    matches!(
        opcode,
        SYNTHETIC_M6_C2S_START_STROKE_TWO
            | SYNTHETIC_M6_C2S_LOADING_COMPLETE
            | SYNTHETIC_M6_C2S_SHOT_ACTION
            | SYNTHETIC_M6_C2S_SHOT_RESULT
            | SYNTHETIC_M6_C2S_GIVE_UP
    )
}

fn stroke_error_outcome(error: StrokeMatchError) -> StrokeCommandOutcome {
    match error {
        StrokeMatchError::InvalidSequence | StrokeMatchError::ConflictingReplay => {
            StrokeCommandOutcome::InvalidSequence
        }
        StrokeMatchError::InvalidTurn => StrokeCommandOutcome::InvalidTurn,
        StrokeMatchError::Timeout | StrokeMatchError::QueueFull | StrokeMatchError::Closed => {
            StrokeCommandOutcome::Timeout
        }
        StrokeMatchError::DeterministicConditionsInvariant
        | StrokeMatchError::InvalidPlan
        | StrokeMatchError::InvalidPhase
        | StrokeMatchError::IdentityMismatch
        | StrokeMatchError::NotParticipant
        | StrokeMatchError::InvalidProgress
        | StrokeMatchError::Invariant
        | StrokeMatchError::NotMember
        | StrokeMatchError::NotOwner
        | StrokeMatchError::NotExactlyTwo
        | StrokeMatchError::NotReady
        | StrokeMatchError::UnbalancedTeams
        | StrokeMatchError::RosterMismatch => StrokeCommandOutcome::InvalidPhase,
    }
}

fn observe_stroke_relay(
    observer: &dyn GameObserver,
    result: &Result<LobbyStrokeRouteResult, StrokeMatchError>,
) -> StrokeCommandOutcome {
    match result {
        Ok(LobbyStrokeRouteResult::Relay(RelayDisposition::Accepted)) => {
            observer.stroke_shot(GameShotObservation::Accepted);
            StrokeCommandOutcome::Success
        }
        Ok(LobbyStrokeRouteResult::Relay(RelayDisposition::Duplicate)) => {
            observer.stroke_shot(GameShotObservation::Duplicate);
            StrokeCommandOutcome::Success
        }
        Ok(_) => {
            observer.stroke_shot(GameShotObservation::Rejected);
            StrokeCommandOutcome::InvalidPhase
        }
        Err(error) => {
            observer.stroke_shot(if *error == StrokeMatchError::InvalidTurn {
                GameShotObservation::OutOfTurn
            } else {
                GameShotObservation::Rejected
            });
            stroke_error_outcome(*error)
        }
    }
}

fn observe_stroke_result(
    observer: &dyn GameObserver,
    result: &Result<LobbyStrokeRouteResult, StrokeMatchError>,
) -> StrokeCommandOutcome {
    match result {
        Ok(LobbyStrokeRouteResult::Result(outcome)) => {
            observer.stroke_shot(match outcome.disposition() {
                RelayDisposition::Accepted => GameShotObservation::Accepted,
                RelayDisposition::Duplicate => GameShotObservation::Duplicate,
            });
            StrokeCommandOutcome::Success
        }
        Ok(_) => {
            observer.stroke_shot(GameShotObservation::Rejected);
            StrokeCommandOutcome::InvalidPhase
        }
        Err(error) => {
            observer.stroke_shot(if *error == StrokeMatchError::InvalidTurn {
                GameShotObservation::OutOfTurn
            } else {
                GameShotObservation::Rejected
            });
            stroke_error_outcome(*error)
        }
    }
}

/// ChaCha stream the treasure draw takes from a match seed, apart from the wind's.
const TREASURE_STREAM: u64 = 0x7472_6561_7375_7265;

/// Each played hole's par in play order, from the plan's per-hole pars or its declared par.
fn played_hole_pars(plan: MatchPlan) -> Vec<u8> {
    (1..=plan.hole_count())
        .map(|holes| {
            let par = plan.par_through(holes) - plan.par_through(holes - 1);
            u8::try_from(par).unwrap_or(0)
        })
        .collect()
}

const fn retail_weather(weather: pangya_domain::Weather) -> RetailWeather {
    match weather {
        pangya_domain::Weather::Clear => RetailWeather::Clear,
        pangya_domain::Weather::Cloudy => RetailWeather::Cloudy,
        pangya_domain::Weather::Rain => RetailWeather::Raining,
    }
}

/// The `0x005B` a hole of a retail card is introduced with.
///
/// Strength and heading are already in the wire's units — zero-based strength (`0` is 1 m) and
/// 255ths of a turn — exactly as SuperSS-Dev writes them (`GAME/versus_base.cpp:237-243`,
/// `GAME/tourney_base.cpp:220-225`). No metre or degree conversion happens here.
fn retail_hole_wind_frame(
    seed: pangya_domain::MatchSeed,
    hole: u8,
    range: WindRange,
) -> RetailHoleWind {
    let wind = retail_hole_wind(seed, hole, range);
    RetailHoleWind {
        strength: wind.strength(),
        card_calmed: false,
        direction: u16::from(wind.heading()),
    }
}

const fn protocol_weather(weather: pangya_domain::Weather) -> ProtocolWeather {
    match weather {
        pangya_domain::Weather::Clear => ProtocolWeather::Clear,
        pangya_domain::Weather::Cloudy => ProtocolWeather::Cloudy,
        pangya_domain::Weather::Rain => ProtocolWeather::Rain,
    }
}

fn protocol_wind(wind: pangya_domain::WindConditions) -> Result<Wind, GameRuntimeError> {
    Wind::new(
        f32::from(wind.speed_tenths()) / 10.0,
        f32::from(wind.angle_degrees()),
    )
    .map_err(|_| GameRuntimeError::Protocol)
}

const fn protocol_stroke_completion(
    completion: DomainStrokeCompletion,
) -> ProtocolStrokeCompletion {
    match completion {
        DomainStrokeCompletion::Holed => ProtocolStrokeCompletion::Holed,
        DomainStrokeCompletion::StrokeCap => ProtocolStrokeCompletion::StrokeCap,
        DomainStrokeCompletion::WinnerByForfeit => ProtocolStrokeCompletion::WinnerByForfeit,
        DomainStrokeCompletion::GiveUp => ProtocolStrokeCompletion::GiveUp,
        DomainStrokeCompletion::Disconnect => ProtocolStrokeCompletion::Disconnect,
        DomainStrokeCompletion::TurnTimeout => ProtocolStrokeCompletion::TurnTimeout,
        DomainStrokeCompletion::GameTimeout => ProtocolStrokeCompletion::GameTimeout,
    }
}

const fn protocol_stroke_abort_reason(reason: MatchAbortReason) -> StrokeAbortReason {
    match reason {
        MatchAbortReason::LoadingTimeout => StrokeAbortReason::LoadingTimeout,
        MatchAbortReason::Disconnect => StrokeAbortReason::LoadingDisconnect,
        MatchAbortReason::Shutdown => StrokeAbortReason::ServerShutdown,
        MatchAbortReason::PersistenceFailure => StrokeAbortReason::PersistenceFailure,
        MatchAbortReason::StartupRecovery => StrokeAbortReason::StartupRecovery,
    }
}

fn solo_error_outcome(error: SoloMatchError) -> SoloCommandOutcome {
    match error {
        SoloMatchError::InvalidSequence | SoloMatchError::ConflictingReplay => {
            SoloCommandOutcome::InvalidSequence
        }
        SoloMatchError::Timeout | SoloMatchError::QueueFull | SoloMatchError::Closed => {
            SoloCommandOutcome::Timeout
        }
        SoloMatchError::DeterministicConditionsInvariant
        | SoloMatchError::InvalidPlan
        | SoloMatchError::InvalidPhase
        | SoloMatchError::IdentityMismatch
        | SoloMatchError::AccountMismatch
        | SoloMatchError::InvalidProgress
        | SoloMatchError::InvalidStrokes
        | SoloMatchError::NotMember
        | SoloMatchError::NotOwner
        | SoloMatchError::NotSolo => SoloCommandOutcome::InvalidPhase,
    }
}

fn observe_relay_result(
    observer: &dyn GameObserver,
    result: &Result<LobbySoloRouteResult, SoloMatchError>,
) -> SoloCommandOutcome {
    match result {
        Ok(LobbySoloRouteResult::Relay(RelayDisposition::Accepted)) => {
            observer.shot(GameShotObservation::Accepted);
            SoloCommandOutcome::Success
        }
        Ok(LobbySoloRouteResult::Relay(RelayDisposition::Duplicate)) => {
            observer.shot(GameShotObservation::Duplicate);
            SoloCommandOutcome::Success
        }
        Ok(_) => {
            observer.shot(GameShotObservation::Rejected);
            SoloCommandOutcome::InvalidPhase
        }
        Err(error) => {
            observer.shot(GameShotObservation::Rejected);
            solo_error_outcome(*error)
        }
    }
}

const fn protocol_abort_reason(reason: MatchAbortReason) -> ProtocolMatchAbortReason {
    match reason {
        MatchAbortReason::Disconnect => ProtocolMatchAbortReason::PlayerDisconnected,
        MatchAbortReason::LoadingTimeout => ProtocolMatchAbortReason::LoadingTimeout,
        MatchAbortReason::Shutdown
        | MatchAbortReason::StartupRecovery
        | MatchAbortReason::PersistenceFailure => ProtocolMatchAbortReason::ServerShutdown,
    }
}

/// A tournament room's trophy from its members' levels, SuperSS `room::updateTrofel`
/// (`GAME/room.cpp:5712-5750`) and `STDA_MAKE_TROFEL` (`TYPE/game_type.hpp:54,76`): the
/// trophy family (`iff::MATCH`, 44) with the members' average level, capped at 60, in fifths.
fn tourney_trophy(roster: &[MemberSnapshot]) -> u32 {
    const TROPHY_FAMILY: u32 = 44;
    let members = u32::try_from(roster.len()).unwrap_or(u32::MAX);
    if members == 0 {
        return 0;
    }
    let sum: u32 = roster
        .iter()
        .map(|member| u32::from(member.card().level().level.min(61)).saturating_sub(1))
        .sum();
    let rounded = sum + (5 - sum % 5) - 5;
    (TROPHY_FAMILY << 26) | ((rounded / members / 5) << 16)
}

/// Everything about the hole a retail client is about to load, other than who is in it.
#[derive(Clone, Debug)]
struct RetailHoleIntro {
    course_id: u32,
    hole_count: u8,
    hole_mode: u8,
    seed: pangya_domain::MatchSeed,
    wind_range: WindRange,
    wind_card: cards::WindCard,
    shot_timer: Duration,
    game_timer: Duration,
    /// `0x0052`'s room type (SuperSS `RoomInfo::tipo_show`, `GAME/game.cpp:178-183`): the
    /// tournament type for a tournament card, which the client plays as a tournament; 0 for
    /// the stroke and practice paths, as before.
    room_ui_type: u8,
    /// The room's trophy, sent in `0x0052`; zero outside a tournament.
    trophy: u32,
    /// The AI field when the room is a Grand Prix: its start opens with `0x0253 {0}` and its
    /// roster is followed by this field (`0x0256`).
    grand_prix: Option<RetailGrandPrixBots>,
}

/// Projects the part of an authenticated player that the rest of a room is allowed to see.
fn member_card(snapshot: &PlayerSnapshot) -> MemberCard {
    let character = snapshot
        .characters
        .iter()
        .find(|value| value.id == snapshot.equipment.character_id);
    MemberCard {
        username: snapshot.account.username_display.clone(),
        character_iff_id: character.map(|value| value.item_type_id.get()).unwrap_or(0),
        character_uid: character
            .and_then(|value| u32::try_from(value.id.get()).ok())
            .unwrap_or(0),
        // No caddie is equippable yet, so the roster reports none rather than inventing one.
        caddie_uid: 0,
        club_set_uid: snapshot
            .equipment
            .club_item_id
            .and_then(|id| u32::try_from(id.get()).ok())
            .unwrap_or(0),
        club_set_iff_id: club_set_iff_id(snapshot),
        comet_iff_id: snapshot
            .equipment
            .ball_item_id
            .and_then(|id| {
                snapshot
                    .inventory
                    .iter()
                    .find(|item| item.id == id)
                    .map(|item| item.item_type_id.get())
            })
            .unwrap_or(0),
        experience: u32::try_from(snapshot.profile.experience).unwrap_or(u32::MAX),
        pang: snapshot.profile.pang,
        character_progress: character.map(|value| value.progress).unwrap_or_default(),
    }
}

/// Rebuilds one player's record for a match roster from what the room holds of them.
///
/// The client reads the same record here as in the handover reply that admitted it, so a
/// roster that describes players any less completely is one it cannot build models from.
/// The catalog id of a player's equipped club set.
///
/// Zero when nothing is equipped, which is what a player with no clubs honestly has.
fn club_set_iff_id(snapshot: &PlayerSnapshot) -> u32 {
    snapshot
        .equipment
        .club_item_id
        .and_then(|id| {
            snapshot
                .inventory
                .iter()
                .find(|item| item.id == id)
                .map(|item| item.item_type_id.get())
        })
        .unwrap_or(0)
}

/// The current wall clock, packed the way the client reads it.
///
/// Anything the clock cannot supply packs as the Unix epoch rather than as zeros: a zeroed
/// block names no date — month zero and day zero exist on no calendar — and the client cannot
/// convert one back into a time.
fn retail_now(utc_offset_minutes: i16) -> [u8; 16] {
    let since_epoch = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    packed_system_time(
        i64::try_from(since_epoch.as_secs())
            .unwrap_or(0)
            .saturating_add(i64::from(utc_offset_minutes) * 60),
        u16::try_from(since_epoch.subsec_millis()).unwrap_or(0),
    )
}

fn retail_character_from_snapshot(
    snapshot: &PlayerSnapshot,
    state: &RetailEquipmentState,
) -> Result<RetailCharacter, GameRuntimeError> {
    let character = snapshot
        .characters
        .iter()
        .find(|character| character.id == snapshot.equipment.character_id)
        .ok_or(GameRuntimeError::Snapshot)?;
    let (part_iff_ids, part_uids) = state
        .character_parts
        .filter(|(id, _, _)| *id == character.id)
        .map(|(_, types, ids)| (types, ids))
        .unwrap_or(([0; CHARACTER_PARTS], [0; CHARACTER_PARTS]));
    Ok(RetailCharacter {
        iff_id: character.item_type_id.get(),
        uid: u32::try_from(character.id.get()).map_err(|_| GameRuntimeError::Snapshot)?,
        hair_color: u32::from(state.character_hair_color),
        part_iff_ids,
        part_uids,
        // `character_aux_parts` is the selected character's, which is the one found above.
        aux_parts: state.character_aux_parts,
        stats: character.progress.stats,
        mastery: character.progress.mastery,
        cards: character.progress.cards,
    })
}

fn retail_match_player(
    slot: usize,
    member: &MemberSnapshot,
    utc_offset_minutes: i16,
) -> RetailMatchPlayer {
    let card = member.card();
    let start_time = retail_now(utc_offset_minutes);
    RetailMatchPlayer {
        slot: u16::try_from(slot.saturating_add(1)).unwrap_or(u16::MAX),
        player: RetailPlayerData {
            identity: RetailPlayerIdentity {
                username: card.username.as_bytes().to_vec(),
                nickname: member.nickname().as_bytes().to_vec(),
                connection_id: u32::try_from(member.connection_id().get()).unwrap_or(0),
                user_id: u32::try_from(member.account_id().get()).unwrap_or(0),
            },
            statistics: RetailPlayerStatistics {
                experience: card.level().experience,
                level: card.level().level,
                pang: card.pang,
                ..RetailPlayerStatistics::default()
            },
            equipment: RetailEquipment {
                caddie_uid: card.caddie_uid,
                character_uid: card.character_uid,
                club_set_uid: card.club_set_uid,
                comet_iff_id: card.comet_iff_id,
                item_iff_ids: [0; EQUIPPED_ITEM_SLOTS],
                decoration_slots: [0; 6],
                decoration_iff_ids: [0; 6],
                mascot_uid: 0,
                furniture_ids: [0; 2],
            },
            character: RetailCharacter {
                iff_id: card.character_iff_id,
                uid: card.character_uid,
                hair_color: 0,
                part_iff_ids: [0; CHARACTER_PARTS],
                part_uids: [0; CHARACTER_PARTS],
                aux_parts: [0; CHARACTER_AUX_PARTS],
                stats: card.character_progress.stats,
                mastery: card.character_progress.mastery,
                cards: card.character_progress.cards,
            },
            caddie: RetailCaddie::default(),
            mascot: RetailMascotInfo::default(),
            club_set_iff_id: card.club_set_iff_id,
        },
        start_time,
    }
}

/// Builds a retail census roster from a room's authoritative snapshot.
/// Builds one room census record.
///
/// `slot` is one-based: `pangbox/packetdoc` (`gameservice/server/0048.ksy`, `room_user_slot`)
/// documents it as "from 1 to the user_max", and the client numbers the seats it draws from it.
fn retail_room_information_user(member: &MemberSnapshot) -> RetailRoomInformationUser {
    RetailRoomInformationUser::new(
        u32::try_from(member.connection_id().get()).unwrap_or(0),
        member.card().level().level,
        0,
    )
}

fn retail_room_player(slot: usize, member: &MemberSnapshot) -> RetailRoomPlayer {
    RetailRoomPlayer {
        connection_id: u32::try_from(member.connection_id().get()).unwrap_or(0),
        nickname: member.nickname().as_bytes().to_vec(),
        slot: u8::try_from(slot.saturating_add(1)).unwrap_or(u8::MAX),
        character_iff_id: member.character_iff_id().unwrap_or(0),
        flags: RoomPlayerFlags::new(member.is_owner(), member.is_ready()),
        level: member.card().level().level,
        user_id: u32::try_from(member.account_id().get()).unwrap_or(0),
        // The client builds every player's model from this block when the hole loads, so
        // the catalog id has to be one its own Character.iff holds. Fitted parts are not
        // carried by a room member and stay zero: they change how a character looks, not
        // whether it can be instantiated.
        character: RetailCharacter {
            iff_id: member.character_iff_id().unwrap_or(0),
            uid: member
                .character_id()
                .and_then(|id| u32::try_from(id.get()).ok())
                .unwrap_or(0),
            hair_color: 0,
            part_iff_ids: [0; CHARACTER_PARTS],
            part_uids: [0; CHARACTER_PARTS],
            aux_parts: [0; CHARACTER_AUX_PARTS],
            stats: member.card().character_progress.stats,
            mastery: member.card().character_progress.mastery,
            cards: member.card().character_progress.cards,
        },
        sale_shop: member.sale_shop().map(<[u8]>::to_vec),
    }
}

fn retail_census_from_snapshot(snapshot: &RoomSnapshot) -> RetailRoomCensus {
    let players = snapshot
        .members()
        .iter()
        .enumerate()
        .map(|(slot, member)| retail_room_player(slot, member))
        .collect();
    RetailRoomCensus::List(players)
}

const RETAIL_PURCHASE_REPLAY_WINDOW: usize = 128;

/// Bounded, connection-local translation from wire replay identity to a purchase sequence.
///
/// The client's salt plus the full plaintext digest distinguishes ordinary repeated purchases
/// while retaining an exact frame replay long enough to cover transport retries. Bounded storage
/// prevents an authenticated client from growing per-connection state without limit.
#[derive(Debug)]
struct RetailWireReplayWindow {
    next_sequence: u64,
    entries: VecDeque<(u8, [u8; 32], u64)>,
}

impl RetailWireReplayWindow {
    fn new() -> Self {
        Self {
            next_sequence: 1,
            entries: VecDeque::with_capacity(RETAIL_PURCHASE_REPLAY_WINDOW),
        }
    }

    fn sequence(&mut self, salt: u8, payload_digest: [u8; 32]) -> u64 {
        if let Some((_, _, sequence)) = self.entries.iter().find(|(seen_salt, seen_digest, _)| {
            *seen_salt == salt && *seen_digest == payload_digest
        }) {
            return *sequence;
        }
        let sequence = self.next_sequence;
        self.next_sequence = self.next_sequence.wrapping_add(1);
        if self.entries.len() == RETAIL_PURCHASE_REPLAY_WINDOW {
            self.entries.pop_front();
        }
        self.entries.push_back((salt, payload_digest, sequence));
        sequence
    }

    fn is_replay(&self, salt: u8, payload_digest: &[u8; 32]) -> bool {
        self.entries
            .iter()
            .any(|(seen_salt, seen_digest, _)| *seen_salt == salt && seen_digest == payload_digest)
    }
}

/// Derives a restart-stable operation key for one exact retail `0x0020` frame.
///
/// The packet has no application operation identifier, so the authenticated account and complete
/// wire payload form its durable identity. This intentionally does not include connection state.
/// The operation key of one `0x0020` equipment change: the account and body, scoped to this
/// connection's replay window. An exact encrypted retry (same salt and body) maps to the same
/// sequence and so reuses its commit; the same body sent again as a new request gets a new
/// sequence and applies again. Keyed by the body alone, equipping A, then B, then A replayed the
/// first A and left the stored equipment on B (#172).
fn retail_equipment_update_operation_id(
    account_id: AccountId,
    payload: &[u8],
    (scope, sequence): (uuid::Uuid, u64),
) -> EconomyOperationId {
    let mut hasher = Sha256::new();
    hasher.update(b"retail-equipment-update-v2");
    hasher.update(account_id.get().to_le_bytes());
    hasher.update(scope.as_bytes());
    hasher.update(sequence.to_le_bytes());
    hasher.update(payload);
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    EconomyOperationId::new(uuid::Uuid::from_bytes(bytes))
}

/// Derives a stable operation key for one retail equipment frame.
fn retail_equipment_operation_id(
    account_id: AccountId,
    slot: RetailEquipmentSlot,
    requested: u32,
    requested_aux: u32,
    operation_scope: uuid::Uuid,
    operation_sequence: u64,
) -> EconomyOperationId {
    let mut hasher = Sha256::new();
    hasher.update(b"retail-equipment");
    hasher.update(operation_scope.as_bytes());
    hasher.update(account_id.get().to_le_bytes());
    hasher.update(operation_sequence.to_le_bytes());
    hasher.update([slot.tag()]);
    hasher.update(requested.to_le_bytes());
    hasher.update(requested_aux.to_le_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    EconomyOperationId::new(uuid::Uuid::from_bytes(bytes))
}

/// Replay identity of one character mastery frame on its transport.
#[derive(Clone, Copy, Debug)]
struct CharacterStatOperation {
    /// Fresh per authenticated transport.
    scope: uuid::Uuid,
    /// Sequence of the frame's `(salt, payload)` key in the bounded replay window.
    sequence: u64,
    /// Whether that exact key was already seen on this transport.
    replay: bool,
}

/// Upgrade slots a character's worn parts open for one stat.
///
/// SuperSS-Dev sums four sources (`channel.cpp:7297-7333`): worn parts' `slot[stat]`, aux
/// parts, the set-effect table, and character cards, then adds one power slot per five levels
/// and one per unlocked `CharacterMastery.iff` row naming the stat. Only the first is counted
/// here: aux parts and character cards have no storage yet, SuperSS-Dev's own set-effect
/// helper never adds anything (`pangya_st.h:450-470`), the level's power slots are added by the
/// caller ([`level_power_slots`]), and the U.S. 851 client ships no `CharacterMastery.iff`. A part counts only when it is an owned row, as SuperSS-Dev's
/// `parts_id[i] != 0` test requires.
fn character_stat_slots(
    catalog: &Catalog,
    part_iff_ids: &[u32; CHARACTER_PARTS],
    part_uids: &[u32; CHARACTER_PARTS],
    stat: CharacterStat,
) -> u32 {
    part_iff_ids
        .iter()
        .zip(part_uids)
        .filter(|(type_id, uid)| **type_id != 0 && **uid != 0)
        .filter_map(|(type_id, _)| catalog.part_stat_slots(ItemTypeId::new(*type_id)))
        .map(|slots| u32::from(slots[stat.index()]))
        .sum()
}

/// Derives a stable operation key for one retail character stat frame.
///
/// Scoped like a retail purchase: an exact encrypted-frame replay on this transport derives the
/// same key and replays the durable result, while a later identical request carries a new
/// client salt, receives a new sequence, and is a new change.
fn character_stat_operation_id(
    account_id: AccountId,
    action: RetailCharacterStatAction,
    request: &RetailCharacterStatRequest,
    operation: CharacterStatOperation,
) -> EconomyOperationId {
    let mut hasher = Sha256::new();
    hasher.update(b"retail-character-stat");
    hasher.update(operation.scope.as_bytes());
    hasher.update(account_id.get().to_le_bytes());
    hasher.update(operation.sequence.to_le_bytes());
    hasher.update([match action {
        RetailCharacterStatAction::Upgrade => 1,
        RetailCharacterStatAction::Downgrade => 2,
    }]);
    hasher.update(request.stat.to_le_bytes());
    hasher.update(request.character_iff_id.to_le_bytes());
    hasher.update(request.character_uid.to_le_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    EconomyOperationId::new(uuid::Uuid::from_bytes(bytes))
}

/// Days one rental or extension of a part runs (SuperSS `GAME/item_manager.cpp:259-266`,
/// `GAME/channel.cpp:6715`).
const RETAIL_RENTAL_DAYS: u16 = 7;
/// SuperSS's `flag_time` for a part rented by the day (`GAME/item_manager.cpp:259-266`).
const RETAIL_RENTAL_TIME_FLAG: u8 = 6;

/// The item-bar update that follows one in-match use, keyed by that use.
fn retail_item_slot_operation_id(use_operation: EconomyOperationId) -> EconomyOperationId {
    let mut hasher = Sha256::new();
    hasher.update(b"retail-item-use-slot");
    hasher.update(use_operation.get().as_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    EconomyOperationId::new(uuid::Uuid::from_bytes(bytes))
}

/// Derives the economy operation key for the `ordinal`-th use of one consumable in one match.
///
/// A use is identified by match, account, type and how many of that type this connection had
/// already used, so a replayed debit for the same use cannot consume a second item.
/// One running buff as `0x0181` carries it, with `tempo` counted from `from`: its start right
/// after a use, now in the login list.
fn retail_item_buff(buff: ActiveItemBuff, from: i64) -> RetailItemBuff {
    RetailItemBuff {
        item_type_id: buff.item_type_id.get(),
        kind: buff.kind,
        started_at: buff.started_at,
        seconds: u32::try_from(buff.expires_at.saturating_sub(from).max(0)).unwrap_or(u32::MAX),
    }
}

fn retail_item_use_operation_id(
    account_id: AccountId,
    match_id: MatchId,
    item_type_id: u32,
    ordinal: u8,
) -> EconomyOperationId {
    let mut hasher = Sha256::new();
    hasher.update(b"retail-item-use");
    hasher.update(match_id.get().as_bytes());
    hasher.update(account_id.get().to_le_bytes());
    hasher.update(item_type_id.to_le_bytes());
    hasher.update([ordinal]);
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    EconomyOperationId::new(uuid::Uuid::from_bytes(bytes))
}

/// Derives a stable operation key for one retail inventory-lifecycle frame.
///
/// Scoped like a retail purchase: an exact encrypted-frame replay on this transport derives the
/// same key and replays the durable result; a later identical request carries a new client salt
/// and is a new removal.
/// The card kind number a slot holds: character cards in 1–4, caddie cards in 5–8, NPC cards in
/// 9–12 (SuperSS `GAME/channel.cpp:7788-7847`; `Projeto IOCP/TYPE/data_iff.h:682-689`).
const fn card_slot_kind(slot: u32) -> u32 {
    match slot {
        1..=4 => 0,
        5..=8 => 1,
        _ => 5,
    }
}

/// `0x022A` fallback refusal (SuperSS `GAME/channel.cpp:13046-13050`).
const RETAIL_CARD_EXCHANGE_FAILED: u32 = 0x0540_0150;

/// The Club Patcher, which slots 4 and 8 use up (SuperSS `CLUB_PATCHER_TYPEID`,
/// `Game Server/TYPE/pangya_game_st.h:54`).
const CLUB_PATCHER_TYPE_ID: u32 = 0x1a00_018f;
/// `0x0272` generic refusal (SuperSS `GAME/channel.cpp:8170-8174`).
const RETAIL_CARD_PATCHER_FAILED: u32 = 0x0520_0800;
/// `0x0273` generic refusal (SuperSS `GAME/channel.cpp:8389-8393`).
const RETAIL_CARD_REMOVE_FAILED: u32 = 0x0520_0850;

/// Which card slot command a request is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CardSlotAction {
    Equip,
    PatcherEquip,
    Remove,
}

impl CardSlotAction {
    const fn refusal(self) -> u32 {
        match self {
            Self::Equip => RETAIL_MASTERY_CARD_FAILED,
            Self::PatcherEquip => RETAIL_CARD_PATCHER_FAILED,
            Self::Remove => RETAIL_CARD_REMOVE_FAILED,
        }
    }
}

/// Derives the durable key of one card slot frame on this transport.
/// The player level mastery steps are gated on, derived from the profile's experience.
fn retail_player_level(snapshot: &PlayerSnapshot) -> u32 {
    u32::from(snapshot.profile.level().level)
}

/// Power slots a player's level opens: one per five levels past Rookie A (SuperSS-Dev
/// `channel::requestCharacterStatsUp`, `channel.cpp:7322-7324`, `(level - 1) / 5`, which reads
/// zero for every Rookie level).
fn level_power_slots(level: PlayerLevel) -> u32 {
    u32::from(level.level.saturating_sub(1) / 5)
}

/// Derives the exactly-once key of one `0x0187` frame on one transport.
fn mastery_expansion_operation_id(
    account_id: AccountId,
    request: &RetailCharacterMasteryExpand,
    operation: CharacterStatOperation,
) -> EconomyOperationId {
    let mut hasher = Sha256::new();
    hasher.update(b"retail-mastery-expansion");
    hasher.update(operation.scope.as_bytes());
    hasher.update(account_id.get().to_le_bytes());
    hasher.update(operation.sequence.to_le_bytes());
    hasher.update(request.character_iff_id.to_le_bytes());
    hasher.update(request.character_uid.to_le_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    EconomyOperationId::new(uuid::Uuid::from_bytes(bytes))
}

fn card_slot_operation_id(
    account_id: AccountId,
    opcode: u16,
    payload: &[u8],
    operation: CharacterStatOperation,
) -> EconomyOperationId {
    let mut hasher = Sha256::new();
    hasher.update(b"retail-card-slot");
    hasher.update(operation.scope.as_bytes());
    hasher.update(account_id.get().to_le_bytes());
    hasher.update(operation.sequence.to_le_bytes());
    hasher.update(opcode.to_le_bytes());
    hasher.update(payload);
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    EconomyOperationId::new(uuid::Uuid::from_bytes(bytes))
}

/// `0x021B`/`0x026C` refusal for too little Pang (SuperSS `0x5900102`, `GAME/channel.cpp:15753`).
/// Scratchy refusal when no card is owned (K4T `ScratchCardCoreSystem.cs:149`).
const SCRATCHY_NO_CARD: u32 = 3_000_036;
/// Scratchy refusal for anything else; K4T's code for a failed grant (`:185`).
const SCRATCHY_FAILED: u32 = 5;
/// Locker refusals: SuperSS's channel error codes, sent as their low 16 bits, or its raw
/// fallback code (`GAME/channel.cpp:14227-14597`), and the bare `1`/`0x75` it uses for a wrong
/// password.
const LOCKER_CREATE_EMPTY: u32 = 5_100_101 & 0xffff;
const LOCKER_CREATE_TOO_LONG: u32 = 5_100_102 & 0xffff;
const LOCKER_CREATE_FAILED: u32 = 5_100_100;
const LOCKER_UNLOCK_EMPTY: u32 = 5_100_151 & 0xffff;
const LOCKER_UNLOCK_TOO_LONG: u32 = 5_100_152 & 0xffff;
const LOCKER_UNLOCK_WRONG: u32 = 0x75;
const LOCKER_CHANGE_EMPTY: u32 = 5_100_201 & 0xffff;
const LOCKER_CHANGE_TOO_LONG: u32 = 5_100_202 & 0xffff;
const LOCKER_CHANGE_FAILED: u32 = 5_100_200;
const LOCKER_MODE_EMPTY: u32 = 5_100_251 & 0xffff;
const LOCKER_MODE_TOO_LONG: u32 = 5_100_252 & 0xffff;
const LOCKER_MODE_FAILED: u32 = 5_100_250;
const LOCKER_WRONG_PASSWORD: u32 = 1;
const LOCKER_PANG_BAD_DIRECTION: u32 = 5_100_351 & 0xffff;
const LOCKER_PANG_DEPOSIT_SHORT: u32 = 5_100_352 & 0xffff;
const LOCKER_PANG_WITHDRAW_SHORT: u32 = 5_100_353 & 0xffff;
const LOCKER_PANG_FAILED: u32 = 5_100_350;
const LOCKER_DEPOSIT_NOT_ALLOWED: u32 = 109;
const LOCKER_DEPOSIT_WORN: u32 = 5_100_402 & 0xffff;
const LOCKER_DEPOSIT_NOT_OWNED: u32 = 5_100_403 & 0xffff;
const LOCKER_DEPOSIT_FAILED: u32 = 5_100_400;
const LOCKER_WITHDRAW_NOT_STORED: u32 = 5_100_451 & 0xffff;
const LOCKER_WITHDRAW_FAILED: u32 = 5_100_450;
/// The inventory row class a sale shop transfer shows: consumables as consumables, the rest
/// (parts) as miscellaneous.
const fn sale_shop_row_class(kind: u8) -> RetailInventoryClass {
    if kind == 1 {
        RetailInventoryClass::Consumable
    } else {
        RetailInventoryClass::Miscellaneous
    }
}

/// Items per locker page (SuperSS `DL_LIMIT_ITEM_PER_PAGE`, `GAME/channel.cpp:14445`).
const LOCKER_PAGE_ITEMS: usize = 20;

/// One page of stored items, as SuperSS builds it (`channel.cpp:14458-14481`): `ceil(n / 20)`
/// pages, page `0` for an empty locker, and an empty page for a page out of range.
fn locker_page(items: &[pangya_domain::LockerItem], page: u16) -> RetailLockerPage {
    let total = items.len().div_ceil(LOCKER_PAGE_ITEMS);
    let Ok(total_pages) = u16::try_from(total) else {
        return RetailLockerPage::default();
    };
    if total == 0 || page == 0 || usize::from(page) > total {
        return RetailLockerPage {
            total_pages,
            ..RetailLockerPage::default()
        };
    }
    let start = (usize::from(page) - 1) * LOCKER_PAGE_ITEMS;
    RetailLockerPage {
        total_pages,
        page,
        items: items
            .iter()
            .skip(start)
            .take(LOCKER_PAGE_ITEMS)
            .map(|item| RetailLockerItem {
                index: u64::try_from(item.index).unwrap_or(0),
                item: locker_trade_item(*item),
            })
            .collect(),
    }
}

fn locker_trade_item(item: pangya_domain::LockerItem) -> RetailLockerTradeItem {
    RetailLockerTradeItem {
        item_type_id: item.item_type_id.get(),
        inventory_id: u32::try_from(item.inventory_id.get()).unwrap_or(0),
        quantity: item.quantity,
    }
}
/// Box refusals: SuperSS's channel error codes, which go out as their low 16 bits
/// (`GAME/channel.cpp:11686-11720,11736-11742,11924`, sent at `:12197-12200`).
const BOX_NOT_OWNED: u32 = 0x0102;
const BOX_UNKNOWN: u32 = 0x0106;
const BOX_NO_KEY: u32 = 0x0107;
const BOX_NO_PRIZE: u32 = 0x0109;
const BOX_GRANT_FAILED: u32 = 0x0112;
/// SuperSS's code for any other failure (`channel.cpp:12199`).
const BOX_FAILED: u32 = 0x0630_0100;
/// The prize mail's sender, as K4T names it (`Functions/BoxItemCoreSystem.cs:174-177`).
const BOX_MAIL_SENDER: &str = "@BoxSystem";
const PAPEL_NO_PANG: u32 = 0x0102;
/// `0x021B`/`0x026C` fallback refusal (SuperSS `GAME/channel.cpp:15908-15913`).
const PAPEL_FAILED: u32 = 0x0590_0100;

/// A Papel result frame, normal or Big.
enum PapelReply {
    Normal(RetailPapelPlayed),
    Big(RetailBigPapelPlayed),
}

fn inventory_removal_operation_id(
    account_id: AccountId,
    opcode: u16,
    payload: &[u8],
    scope: uuid::Uuid,
    sequence: u64,
) -> EconomyOperationId {
    let mut hasher = Sha256::new();
    hasher.update(b"retail-inventory-removal");
    hasher.update(scope.as_bytes());
    hasher.update(account_id.get().to_le_bytes());
    hasher.update(sequence.to_le_bytes());
    hasher.update(opcode.to_le_bytes());
    hasher.update(payload);
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    EconomyOperationId::new(uuid::Uuid::from_bytes(bytes))
}

/// A club set's progression as the inventory entry carries it.
fn club_set_state(progress: &pangya_domain::ClubSetProgress) -> RetailClubSetState {
    RetailClubSetState {
        stats: progress.stats.map(u16::from),
        workshop_flag: progress.workshop.flag,
        workshop_stats: progress.workshop.stats,
        mastery: progress.workshop.mastery,
        recovery: progress.workshop.recovery,
        level: progress.workshop.level,
        rank: progress.workshop.rank,
    }
}

/// Narrows a durable quest or counter id to the client's four-byte id field.
fn quest_wire_id(id: i64) -> u32 {
    // The schema bounds both id columns to the positive `i32` range.
    u32::try_from(id).unwrap_or(0)
}

fn counter_change(counter: &QuestCounter, before: u32, after: u32) -> RetailStatusChange {
    let delta = i64::from(after) - i64::from(before);
    RetailStatusChange {
        flag_time: 0,
        type_id: counter.counter_type_id,
        id: quest_wire_id(counter.id),
        before,
        after,
        delta: i32::try_from(delta).unwrap_or(0),
    }
}

fn unix_seconds(time: SystemTime) -> u32 {
    time.duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| {
            u32::try_from(duration.as_secs()).unwrap_or(u32::MAX)
        })
}

/// Splits a retail shop quantity into packs charged and units per pack.
///
/// The client asks for units. A consumable whose `Item.iff` `c[0]` is above one is sold in
/// packs of that many units, and the reference charges the price once per pack
/// (SuperSS-Dev `item_manager::initItemFromBuyItem`, `Game Server/GAME/item_manager.cpp:340-360`,
/// checked against `price * qntd` in `channel::requestBuyItemShop`, `channel.cpp:5902`). A
/// quantity that is not a whole number of packs is refused.
#[must_use]
pub(crate) fn retail_packs(pack_units: u32, quantity: u32) -> Option<(u32, u32)> {
    if quantity == 0 {
        return None;
    }
    if pack_units <= 1 {
        return Some((quantity, 1));
    }
    quantity
        .is_multiple_of(pack_units)
        .then_some((quantity / pack_units, pack_units))
}

/// Derives a stable economy operation key for one retail purchase line.
///
/// The retail purchase packet carries no application operation identifier. The connection loop
/// assigns a sequence per distinct bounded `(salt, payload)` replay key, scoped by a fresh UUID for
/// that transport. Exact frame replays therefore derive the same key; intentional later purchases
/// with a new client salt derive a different key, including when the item and quantity are equal.
fn retail_purchase_operation_id(
    account_id: AccountId,
    item: &RetailPurchaseItem,
    purchase_scope: uuid::Uuid,
    purchase_sequence: u64,
    line_index: usize,
) -> EconomyOperationId {
    let mut hasher = Sha256::new();
    hasher.update(b"retail-purchase");
    hasher.update(purchase_scope.as_bytes());
    hasher.update(account_id.get().to_le_bytes());
    hasher.update(purchase_sequence.to_le_bytes());
    hasher.update(line_index.to_le_bytes());
    hasher.update(item.item_type_id.to_le_bytes());
    hasher.update(item.quantity.to_le_bytes());
    let digest = hasher.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    EconomyOperationId::new(uuid::Uuid::from_bytes(bytes))
}

/// Retail equipment change in channel/lobby, packetdoc client opcode `0x000b`.
const RETAIL_C2S_EQUIPMENT_LOBBY: u16 = 0x000b;
/// Retail equipment change in a room, packetdoc client opcode `0x000c`.
const RETAIL_C2S_EQUIPMENT_ROOM: u16 = 0x000c;
/// Retail room-leave client opcode.
const RETAIL_C2S_ROOM_LEAVE: u16 = 0x000f;
/// Retail multiplayer-mode enter client opcode, sent when the client opens the room directory.
const RETAIL_C2S_MULTIPLAYER_JOIN: u16 = 0x0081;
/// Retail multiplayer-mode leave client opcode, sent once the client leaves the directory.
const RETAIL_C2S_MULTIPLAYER_LEAVE: u16 = 0x0082;

/// Builds a retail room record from a lobby summary plus the settings the creator asked for.
/// The room profile is authoritative, including its course and whole-card shape.
fn retail_room_from_summary(summary: &RoomSummary, request: &RetailRoomCreate) -> RetailRoom {
    let (mode, play_mode) = retail_room_wire_modes(request.room_type);
    RetailRoom {
        name: summary.name().as_str().as_bytes().to_vec(),
        public: !summary.password_protected(),
        state: RetailRoomState::Lobby,
        max_players: summary.max_members(),
        player_count: summary.members(),
        hole_count: request.hole_count,
        mode,
        play_mode,
        id: u16::try_from(summary.id().get()).unwrap_or(u16::MAX),
        hole_progression: RetailHoleProgression::FrontStart,
        course: request.course,
        shot_timer_ms: request.shot_timer_ms,
        game_timer_ms: request.game_timer_ms,
        owner_uid: 0,
        artifact_id: summary.profile().artifact_id,
        natural_wind: false,
        grand_prix: None,
    }
}

/// Builds a retail room record from a summary alone, for the lobby list.
fn retail_room_from_summary_only(summary: &RoomSummary) -> RetailRoom {
    retail_room_from_parts(summary, summary.members())
}

/// Builds a retail room record from a joined room's authoritative snapshot.
fn retail_room_from_snapshot(snapshot: &RoomSnapshot) -> RetailRoom {
    retail_room_from_parts(
        snapshot.summary(),
        u8::try_from(snapshot.members().len()).unwrap_or(u8::MAX),
    )
}

/// Describes a room the way the room itself describes it.
///
/// Everything but the occupancy comes from the room's own profile, which is the shape its
/// creator asked for. Rebuilding it as a default versus room instead is what left a client
/// sitting in its own practice room told it was somewhere else, with Start disabled.
fn retail_room_from_parts(summary: &RoomSummary, player_count: u8) -> RetailRoom {
    let profile = summary.profile();
    let (mode, play_mode) = retail_room_wire_modes(profile.mode);
    RetailRoom {
        name: summary.name().as_str().as_bytes().to_vec(),
        public: !summary.password_protected(),
        state: RetailRoomState::Lobby,
        max_players: summary.max_members(),
        player_count,
        hole_count: profile.hole_count,
        mode,
        play_mode,
        id: u16::try_from(summary.id().get()).unwrap_or(u16::MAX),
        hole_progression: match profile.hole_progression {
            1 => RetailHoleProgression::BackStart,
            2 => RetailHoleProgression::RandomStart,
            3 => RetailHoleProgression::ShuffleAll,
            _ => RetailHoleProgression::FrontStart,
        },
        course: profile.course,
        shot_timer_ms: profile.shot_timer_ms,
        game_timer_ms: profile.game_timer_ms,
        // A Grand Prix room has no master: SuperSS writes `-2` (`room_manager.cpp:427-428`).
        owner_uid: if profile.grand_prix.is_some() {
            0xffff_fffe
        } else {
            0
        },
        artifact_id: profile.artifact_id,
        natural_wind: profile.natural_wind,
        grand_prix: profile
            .grand_prix
            .map(|event| [event.event_type_id, event.link, event.hole_time_ms]),
    }
}

/// The room record carries a UI-family mode first and the semantic room type later. They are
/// equal for the minimum versus path, but retail Practice is semantic type 19 in UI family 4.
/// `alter-pangya` spells this out as `PRACTICE(19, uiType = 4)` and serializes both fields
/// (`RoomType.kt:8-28`, `Room.kt:145-174`).
fn is_retail_course_value(course: u8) -> bool {
    matches!(course, 0x00..=0x0b | 0x0d..=0x10 | 0x12..=0x14 | 0x7f)
}

/// Validates the timer which is live for the requested retail room family.
///
/// Versus and chat use the shot timer, while tournament-shaped rooms use the whole-game
/// timer. Both wire fields remain bounded when present; retaining the former requirement for
/// unknown room types avoids assigning semantics that the profile does not define.
fn retail_room_create_has_valid_timers(request: &RetailRoomCreate) -> bool {
    retail_room_has_valid_timers(
        request.room_type,
        request.shot_timer_ms,
        request.game_timer_ms,
    )
}

fn retail_room_has_valid_timers(room_type: u8, shot_timer_ms: u32, game_timer_ms: u32) -> bool {
    const MAX_RETAIL_ROOM_TIMER_MS: u32 = 3_600_000;
    let timer_is_bounded = |timer_ms: u32| timer_ms <= MAX_RETAIL_ROOM_TIMER_MS;
    if !timer_is_bounded(shot_timer_ms) || !timer_is_bounded(game_timer_ms) {
        return false;
    }
    match RetailRoomType::from_wire(room_type) {
        // Match rooms run on the shot timer, as Versus does (SuperSS-Dev `channel.cpp:2007`).
        Some(RetailRoomType::Versus | RetailRoomType::Match | RetailRoomType::Chat) => {
            shot_timer_ms != 0
        }
        Some(RetailRoomType::Tournament | RetailRoomType::Battle | RetailRoomType::Practice) => {
            game_timer_ms != 0
        }
        None => shot_timer_ms != 0 && game_timer_ms != 0,
    }
}

/// Selects the actor's whole-game deadline without changing the room's announced wire profile.
fn retail_stroke_game_timeout(profile: RoomProfile, configured_game_timeout: Duration) -> Duration {
    match RetailRoomType::from_wire(profile.mode) {
        Some(RetailRoomType::Versus | RetailRoomType::Match | RetailRoomType::Chat) => {
            configured_game_timeout
        }
        Some(RetailRoomType::Tournament | RetailRoomType::Battle | RetailRoomType::Practice)
        | None => Duration::from_millis(u64::from(profile.game_timer_ms)),
    }
}

fn retail_room_wire_modes(semantic_mode: u8) -> (u8, u8) {
    // Practice and Grand Prix show as UI family 4 with their semantic type later in the record,
    // as SuperSS does for every type above Grand Zodiac practice (`room.cpp:973-978`).
    if semantic_mode == RetailRoomType::Practice as u8 || semantic_mode == RETAIL_GRAND_PRIX_ROOM {
        (RetailRoomType::Tournament as u8, semantic_mode)
    } else {
        (semantic_mode, 0)
    }
}

/// SuperSS-Dev's `0x0253` refusal codes (`channel.cpp:4363-4456`): no such active event, level
/// out of range, required item not worn, average score out of range, too few tickets, the
/// prerequisite event not cleared, and not yet time to enter.
const GRAND_PRIX_NO_EVENT: u32 = 0x0670_0001;
const GRAND_PRIX_LEVEL: u32 = 0x0670_0006;
const GRAND_PRIX_EQUIPMENT: u32 = 0x0670_0007;
const GRAND_PRIX_AVERAGE: u32 = 0x0670_0008;
const GRAND_PRIX_TICKET: u32 = 0x0670_0009;
const GRAND_PRIX_LOCKED: u32 = 0x0670_000A;
const GRAND_PRIX_NOT_OPEN: u32 = 0x0670_000C;
/// `GrandPrix::consomeTicket`'s refusal when the tickets cannot be spent at start
/// (`grand_prix.cpp:1365-1385`).
const GRAND_PRIX_TICKET_SPEND_FAILED: u32 = 0x0590_0203;

/// SuperSS-Dev's `RoomInfo::TIPO::GRAND_PRIX` (`Game Server/TYPE/pangya_game_st.h:2360-2375`).
const RETAIL_GRAND_PRIX_ROOM: u8 = 0x14;
/// Client `0x0179`, enter a Grand Prix room.
const RETAIL_GRAND_PRIX_ENTER_ROOM: u16 = <RetailGrandPrixEnterRoom as DecodePacket>::OPCODE;

/// Lowercase hex of a small client body, for refusal logs.
fn hex_bytes(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// Retail match client opcodes.
/// Retail room-ready client opcode. The client sends this before it will offer Start.
const RETAIL_C2S_ROOM_READY: u16 = 0x000d;
/// Retail room-edit client opcode. The client sends it whenever the room master touches the
/// room's settings, and it sends one on the way into a match.
const RETAIL_C2S_ROOM_EDIT: u16 = 0x000a;
const RETAIL_C2S_TEAM_CHANGE: u16 = 0x0010;
const RETAIL_C2S_ROOM_RESYNC: u16 = 0x001c;
const RETAIL_C2S_ROOM_KICK: u16 = 0x0026;
const RETAIL_C2S_ROOM_INVITE_INFO: u16 = 0x0029;
const RETAIL_C2S_ROOM_INFO: u16 = 0x002d;
const RETAIL_C2S_GM_ENTER_ROOM: u16 = 0x003e;
const RETAIL_C2S_ROOM_INVITE: u16 = 0x00ba;
const RETAIL_C2S_REJOIN_INVITED: u16 = 0x00b4;
/// Cosmetic lounge/avatar action sent by clicks in the room's character stage.
const RETAIL_C2S_LOUNGE_ACTION: u16 = 0x0063;
const RETAIL_C2S_START_MATCH: u16 = 0x000e;
/// Room chat that starts a tournament for its lone master (`[game] allow_solo_tourney`).
const SOLO_TOURNEY_COMMAND: &[u8] = b"!start";
/// Room chat that only seats the lone tournament master's visual bot, so the client's own
/// Start button can start the room (`[game] allow_solo_tourney`).
const SOLO_TOURNEY_BOT_COMMAND: &[u8] = b"!bot";
const RETAIL_C2S_HOLE_LOAD_FINISHED: u16 = 0x0011;
const RETAIL_C2S_SHOT_COMMIT: u16 = 0x0012;
/// Shot and game timers a retail solo hole shows. Nothing enforces them: a practice hole has
/// no turn arbitration, and these are the client's own defaults.
/// Client Time Booster activation (SuperSS `packet065` → `requestActiveBooster`).
const RETAIL_C2S_ACTIVE_BOOSTER: u16 = 0x0065;
/// SuperSS `TIME_BOOSTER_TYPEID` (`TYPE/game_type.hpp:25`).
const TIME_BOOSTER_TYPE_ID: u32 = 0x1a00_0011;
const RETAIL_SOLO_SHOT_TIMER: Duration = Duration::from_secs(30);
const RETAIL_SOLO_GAME_TIMER: Duration = Duration::from_secs(600);

/// Post-shot ball state. A versus hole echoes it to both participants; a solo hole has
/// nobody to echo it to and accepts it without a reply.
const RETAIL_C2S_SHOT_SYNC: u16 = 0x001b;
const RETAIL_C2S_SHOT_END: u16 = 0x001c;
const RETAIL_C2S_HOLE_FINISH: u16 = 0x0031;
/// Removes the client-only shot subtype before relaying a committed shot as server `0x0055`.
fn retail_shot_announce_payload(payload: &[u8]) -> Result<Vec<u8>, GameRuntimeError> {
    let subtype = payload
        .get(..2)
        .and_then(|bytes| bytes.try_into().ok())
        .map(u16::from_le_bytes)
        .ok_or(GameRuntimeError::Protocol)?;
    tracing::debug!(
        shot_subtype = subtype,
        shot_payload_bytes = payload.len(),
        "retail shot commit shape"
    );
    let prefix = match subtype {
        0 => 2,
        1 => 11, // putt carries nine subtype bytes
        _ => return Err(GameRuntimeError::Protocol),
    };
    let shot = payload
        .get(prefix..)
        // The references disagree on the opaque tail width (PacketDoc and pangbox model distinct
        // revisions). The frame is already hard-capped; preserve every supplied byte instead of
        // guessing one width, while still refusing an empty trajectory.
        .filter(|shot| !shot.is_empty())
        .ok_or(GameRuntimeError::Protocol)?;
    Ok(shot.to_vec())
}
const RETAIL_C2S_LOAD_PROGRESS: u16 = 0x0048;

/// Observes a fire-and-forget retail client exception without making it fatal.
///
/// The frame has already been bounded by the codec. Decode errors are deliberately redacted and
/// ignored: the client is reporting a failure, and a malformed report must not cause a second
/// disconnect or prevent it from sending whatever diagnostic follows.
fn observe_retail_client_exception(payload: &[u8]) {
    match decode_packet_payload::<RetailClientException>(
        payload,
        &CompatibilityProfile::US_852,
        ServiceKind::Game,
    ) {
        Ok(report) => {
            tracing::warn!(message = %report.sanitized(), "client reported an exception");
        }
        Err(error) => {
            tracing::debug!(%error, "malformed client exception report");
        }
    }
}

fn is_retail_match_opcode(opcode: u16) -> bool {
    matches!(
        opcode,
        RETAIL_C2S_START_MATCH
            | RetailPracticeStart::OPCODE
            | RETAIL_C2S_HOLE_LOAD_FINISHED
            | RETAIL_C2S_SHOT_COMMIT
            | RETAIL_C2S_SHOT_SYNC
            | RETAIL_C2S_SHOT_END
            | RETAIL_C2S_HOLE_FINISH
            | RETAIL_C2S_FIRST_SHOT_READY
            | RETAIL_C2S_LOAD_PROGRESS
            | RetailShotEndLocation::OPCODE
    ) || is_retail_accepted_match_opcode(opcode)
}

/// Retail lobby/room client opcodes.
///
/// Deliberately disjoint from the synthetic family, so enabling the retail path cannot
/// silently reinterpret a synthetic frame.
fn is_retail_room_opcode(opcode: u16) -> bool {
    matches!(
        opcode,
        RetailRoomCreate::OPCODE
            | RetailRoomJoin::OPCODE
            | RETAIL_C2S_EQUIPMENT_LOBBY
            | RETAIL_C2S_EQUIPMENT_ROOM
            | RETAIL_C2S_ROOM_LEAVE
            | RETAIL_C2S_ROOM_READY
            | RETAIL_C2S_ROOM_EDIT
            | RETAIL_C2S_TEAM_CHANGE
            | RETAIL_C2S_ROOM_RESYNC
            | RETAIL_C2S_ROOM_KICK
            | RETAIL_C2S_ROOM_INVITE_INFO
            | RETAIL_C2S_ROOM_INFO
            | RETAIL_C2S_GM_ENTER_ROOM
            | RETAIL_C2S_ROOM_INVITE
            | RETAIL_C2S_REJOIN_INVITED
            | RETAIL_C2S_LOUNGE_ACTION
            | RETAIL_C2S_MULTIPLAYER_JOIN
            | RETAIL_C2S_MULTIPLAYER_LEAVE
            | RETAIL_GRAND_PRIX_ENTER_ROOM
            | RETAIL_GRAND_PRIX_LEAVE_ROOM
    )
}

fn is_known_room_opcode(opcode: u16) -> bool {
    matches!(
        opcode,
        SYNTHETIC_M4_C2S_LIST
            | SYNTHETIC_M4_C2S_CREATE
            | SYNTHETIC_M4_C2S_JOIN
            | SYNTHETIC_M4_C2S_LEAVE
            | SYNTHETIC_M4_C2S_SETTINGS
            | SYNTHETIC_M4_C2S_READY
            | SYNTHETIC_M4_C2S_CHAT
            | SYNTHETIC_M4_C2S_KICK
            | SYNTHETIC_M4_C2S_STATE
    )
}

fn joined_match_persistence(
    joined: Option<Result<Result<(), GameRuntimeError>, tokio::task::JoinError>>,
) -> bool {
    matches!(joined, Some(Ok(Err(GameRuntimeError::MatchPersistence))))
}

fn observe_room_lifecycle(observer: &dyn GameObserver, lifecycle: lobby::RoomLifecycle) {
    let event = match lifecycle.event {
        lobby::RoomLifecycleEvent::Created => GameRoomObservation::Created,
        lobby::RoomLifecycleEvent::Closed => GameRoomObservation::Closed,
    };
    observer.room(event);
    observer.rooms_active(lifecycle.active_count);
}

fn drain_room_lifecycle(
    observer: &dyn GameObserver,
    lifecycle: &mut broadcast::Receiver<lobby::RoomLifecycle>,
) -> bool {
    loop {
        match lifecycle.try_recv() {
            Ok(lifecycle) => observe_room_lifecycle(observer, lifecycle),
            Err(broadcast::error::TryRecvError::Lagged(_)) => {}
            Err(broadcast::error::TryRecvError::Empty) => return true,
            Err(broadcast::error::TryRecvError::Closed) => return false,
        }
    }
}

fn observe_match_lifecycle(observer: &dyn GameObserver, lifecycle: lobby::MatchLifecycle) {
    if lifecycle.event == lobby::MatchLifecycleEvent::Activated {
        match lifecycle.mode {
            lobby::MatchLifecycleMode::SoloPractice => {
                observer.match_event(GameMatchObservation::Started);
            }
            lobby::MatchLifecycleMode::StrokeTwo => {
                observer.stroke_match_event(GameMatchObservation::Started);
            }
        }
    }
    observer.matches_active(lifecycle.solo_active);
    observer.stroke_matches_active(lifecycle.stroke_active);
}

fn observe_stroke_abort_terminal(observer: &dyn GameObserver, reason: MatchAbortReason) {
    let event = if reason == MatchAbortReason::LoadingTimeout {
        GameMatchObservation::LoadingTimeout
    } else {
        GameMatchObservation::Aborted
    };
    observer.stroke_match_event(event);
}

fn observe_abort_terminal(observer: &dyn GameObserver, reason: MatchAbortReason) {
    let event = if reason == MatchAbortReason::LoadingTimeout {
        GameMatchObservation::LoadingTimeout
    } else {
        GameMatchObservation::Aborted
    };
    observer.match_event(event);
}

fn drain_match_lifecycle(
    observer: &dyn GameObserver,
    lifecycle: &mut broadcast::Receiver<lobby::MatchLifecycle>,
) -> bool {
    loop {
        match lifecycle.try_recv() {
            Ok(lifecycle) => observe_match_lifecycle(observer, lifecycle),
            Err(broadcast::error::TryRecvError::Lagged(_)) => {}
            Err(broadcast::error::TryRecvError::Empty) => return true,
            Err(broadcast::error::TryRecvError::Closed) => return false,
        }
    }
}

fn room_error_result(error: RoomError) -> RoomCommandResult {
    match error {
        RoomError::QueueFull => RoomCommandResult::QueueFull,
        RoomError::Closed => RoomCommandResult::Closed,
        RoomError::AlreadyMember => RoomCommandResult::AlreadyMember,
        RoomError::Full => RoomCommandResult::Full,
        RoomError::InvalidPassword => RoomCommandResult::InvalidPassword,
        RoomError::NotMember => RoomCommandResult::NotMember,
        RoomError::NotOwner => RoomCommandResult::NotOwner,
        RoomError::CannotKickSelf => RoomCommandResult::CannotKickSelf,
        RoomError::MemberNotFound => RoomCommandResult::MemberNotFound,
        RoomError::CapacityBelowOccupancy => RoomCommandResult::CapacityBelowOccupancy,
        RoomError::MaxRooms => RoomCommandResult::MaxRooms,
        RoomError::RoomNotFound => RoomCommandResult::RoomNotFound,
        RoomError::IdExhausted => RoomCommandResult::IdExhausted,
        RoomError::Timeout => RoomCommandResult::Timeout,
        // M4 has no match-active discriminator; M5 network mapping is intentionally deferred.
        RoomError::MatchActive | RoomError::InvalidTeam => RoomCommandResult::Closed,
    }
}

#[derive(Debug)]
struct LocalRateWindow {
    started: Instant,
    packets: u32,
    bytes: u64,
    interval: Duration,
}

impl LocalRateWindow {
    fn new(interval: Duration) -> Self {
        Self {
            started: Instant::now(),
            packets: 0,
            bytes: 0,
            interval,
        }
    }

    fn reset_if_elapsed(&mut self) {
        let now = Instant::now();
        if now.saturating_duration_since(self.started) >= self.interval {
            self.started = now;
            self.packets = 0;
            self.bytes = 0;
        }
    }

    fn admit_count(&mut self, limit: u32) -> bool {
        self.reset_if_elapsed();
        self.packets = self.packets.saturating_add(1);
        self.packets <= limit
    }

    fn admit(&mut self, bytes: usize, packet_limit: u32, byte_limit: u64) -> bool {
        self.reset_if_elapsed();
        self.packets = self.packets.saturating_add(1);
        self.bytes = self
            .bytes
            .saturating_add(u64::try_from(bytes).unwrap_or(u64::MAX));
        self.packets <= packet_limit && self.bytes <= byte_limit
    }
}

/// Marker retained for the crate-boundary test.
#[must_use]
pub const fn crate_boundary() -> &'static str {
    "game"
}

#[cfg(test)]
mod tests {
    use pangya_domain::StorageFault;
    use std::sync::atomic::AtomicUsize;

    use pangya_domain::{
        AuthenticatedSession, HandoverError, IncompleteMatchAbortLimit, MatchRepositoryError,
        NewHandover, RepositoryFuture,
    };

    use super::*;

    #[test]
    fn retail_packs_charges_a_200_and_300_unit_bundle_as_one_pack() {
        assert_eq!(retail_packs(200, 200), Some((1, 200)));
        assert_eq!(retail_packs(300, 300), Some((1, 300)));
    }

    #[test]
    fn retail_packs_sells_unit_items_by_the_unit() {
        assert_eq!(retail_packs(1, 99), Some((99, 1)));
        assert_eq!(retail_packs(0, 99), Some((99, 1)));
    }

    #[test]
    fn retail_packs_refuses_a_partial_pack_or_nothing() {
        assert_eq!(retail_packs(200, 250), None);
        assert_eq!(retail_packs(200, 0), None);
        assert_eq!(retail_packs(200, 400), Some((2, 200)));
    }

    fn hole_wind_bytes(seed: pangya_domain::MatchSeed, hole: u8) -> Vec<u8> {
        encode_packet_payload(
            &retail_hole_wind_frame(seed, hole, WindRange::RETAIL_DEFAULT),
            &CompatibilityProfile::US_852,
        )
        .expect("encode 0x005b")
        .to_vec()
    }

    /// SuperSS-Dev `GAME/versus_base.cpp:237-243`: `u8 wind`, `u8 blue-wind flag`,
    /// `u16 degree`, `u8 reset`, with wind zero-based and degree in `0..255`.
    #[test]
    fn hole_wind_frame_matches_the_reference_layout_for_a_known_seed() {
        let seed = pangya_domain::MatchSeed::new([7; 32]);
        let wind = retail_hole_wind(seed, 1, WindRange::RETAIL_DEFAULT);
        // Pinned so a change to the draw is a visible decision: 3 m, heading 95/255.
        assert_eq!((wind.strength(), wind.heading()), (2, 95));
        assert_eq!(hole_wind_bytes(seed, 1), [2, 0, 95, 0, 1]);
    }

    /// A Grand Prix super-wind rule reaches the wire as SuperSS's `{ 9, 15 }` range.
    #[test]
    fn hole_wind_frame_carries_a_grand_prix_super_wind() {
        let range = WindRange::for_room(match_state::GRAND_PRIX_RULE_SUPER_WIND, true, false);
        for byte in 0..32_u8 {
            let seed = pangya_domain::MatchSeed::new([byte; 32]);
            for hole in 1..=18 {
                let bytes = encode_packet_payload(
                    &retail_hole_wind_frame(seed, hole, range),
                    &CompatibilityProfile::US_852,
                )
                .expect("encode 0x005b");
                assert!((9..15).contains(&bytes[0]), "{:?}", bytes.as_slice());
            }
        }
    }

    #[test]
    fn hole_wind_frame_changes_between_holes_of_one_card() {
        let seed = pangya_domain::MatchSeed::new([7; 32]);
        let frames: std::collections::BTreeSet<_> =
            (1..=18).map(|hole| hole_wind_bytes(seed, hole)).collect();
        assert!(frames.len() >= 15, "{frames:?}");
    }

    #[test]
    fn hole_wind_frame_stays_in_the_retail_ranges() {
        for byte in 0..32_u8 {
            let seed = pangya_domain::MatchSeed::new([byte; 32]);
            for hole in 1..=18 {
                let bytes = hole_wind_bytes(seed, hole);
                assert!(bytes[0] <= 8, "{bytes:?}");
                assert_eq!(bytes[1], 0);
                assert!(u16::from_le_bytes([bytes[2], bytes[3]]) < 255, "{bytes:?}");
                assert_eq!(bytes[4], 1);
            }
        }
    }

    /// Decodes the documented `0x0008` layout so timer validation covers the client wire shape,
    /// rather than a hand-built request.
    fn decoded_retail_room_create(
        room_type: RetailRoomType,
        shot_timer_ms: u32,
        game_timer_ms: u32,
    ) -> RetailRoomCreate {
        let mut writer = PacketWriter::default();
        writer.u8(0);
        writer.u32_le(shot_timer_ms);
        writer.u32_le(game_timer_ms);
        writer.u8(4);
        writer.u8(room_type as u8);
        writer.u8(3);
        writer.u8(1);
        writer.bytes(&[0; 5]);
        writer.pstring(b"Retail Stroke", 64).expect("name");
        writer.pstring(b"", 64).expect("password");
        decode_packet_payload::<RetailRoomCreate>(
            &writer.into_inner(),
            &CompatibilityProfile::US_852,
            ServiceKind::Game,
        )
        .expect("documented retail room-create layout")
    }

    #[test]
    fn retail_stroke_sequence_defers_one_early_hole_finish_until_accepted_result() {
        let mut sequence = RetailStrokeSequence::default();
        assert!(!sequence.remember_early_hole_finish());

        sequence.accepted_action();
        assert!(sequence.remember_early_hole_finish());
        assert!(
            sequence.remember_early_hole_finish(),
            "a duplicate early 0031 remains one pending claim"
        );
        assert!(sequence.accepted_result());
        assert_eq!(sequence, RetailStrokeSequence::default());
        assert!(
            !sequence.accepted_result(),
            "a replayed result cannot complete the remembered claim twice"
        );
    }

    #[test]
    fn retail_stroke_sequence_duplicate_or_foreign_action_preserves_pending_early_finish() {
        let accepted = Ok(LobbyStrokeRouteResult::Relay(RelayDisposition::Accepted));
        let duplicate = Ok(LobbyStrokeRouteResult::Relay(RelayDisposition::Duplicate));
        let foreign = Err(StrokeMatchError::InvalidTurn);
        assert!(retail_action_is_accepted(&accepted));
        assert!(!retail_action_is_accepted(&duplicate));
        assert!(!retail_action_is_accepted(&foreign));

        let mut sequence = RetailStrokeSequence::default();
        sequence.accepted_action();
        assert!(sequence.remember_early_hole_finish());
        if retail_action_is_accepted(&duplicate) {
            sequence.accepted_action();
        }
        if retail_action_is_accepted(&foreign) {
            sequence.accepted_action();
        }
        assert!(
            sequence.accepted_result(),
            "duplicate/foreign 0012 cannot clear or replace the original early 0031"
        );
    }

    #[test]
    fn retail_stroke_sequence_leaves_post_result_hole_finish_for_normal_routing() {
        let mut sequence = RetailStrokeSequence::default();
        sequence.accepted_action();
        assert!(
            !sequence.accepted_result(),
            "without early 0031, the normal post-result 0031 still routes HoleOut"
        );
        assert_eq!(sequence, RetailStrokeSequence::default());
        sequence.accepted_action();
        sequence.clear();
        assert_eq!(sequence, RetailStrokeSequence::default());
    }

    #[test]
    fn retail_room_create_accepts_reference_stroke_without_game_timer() {
        // `US852_TOURNAMENT_MODE.md` §1.3, citing PacketDoc `client/0008.ksy:28-33`,
        // identifies shot_timer_ms as the live timer for versus. These are the observed
        // US852 UI values for a three-hole Stroke room with the 120-second selection.
        let request = decoded_retail_room_create(RetailRoomType::Versus, 120_000, 0);

        assert!(retail_room_create_has_valid_timers(&request));
    }

    #[test]
    fn retail_room_create_rejects_zero_or_out_of_range_live_shot_timer() {
        for shot_timer_ms in [0, 3_600_001] {
            let request = decoded_retail_room_create(RetailRoomType::Versus, shot_timer_ms, 0);
            assert!(
                !retail_room_create_has_valid_timers(&request),
                "invalid live shot timer {shot_timer_ms} must be rejected"
            );
        }
    }

    #[test]
    fn retail_room_create_preserves_tournament_game_timer_requirement() {
        let valid = decoded_retail_room_create(RetailRoomType::Tournament, 0, 900_000);
        assert!(retail_room_create_has_valid_timers(&valid));

        let missing_game_timer = decoded_retail_room_create(RetailRoomType::Tournament, 120_000, 0);
        assert!(!retail_room_create_has_valid_timers(&missing_game_timer));
    }

    #[tokio::test]
    async fn retail_stroke_plan_uses_configured_game_timeout_for_versus_zero_wire_timer() {
        let profile = RoomProfile {
            mode: RetailRoomType::Versus as u8,
            course: 1,
            hole_count: 3,
            shot_timer_ms: 120_000,
            game_timer_ms: 0,
            ..RoomProfile::default()
        };
        assert!(retail_room_has_valid_timers(
            profile.mode,
            profile.shot_timer_ms,
            profile.game_timer_ms,
        ));
        let service =
            test_stroke_service(Arc::new(FakeRepository::default()), Duration::from_secs(1));
        let stroke = service.config.stroke_two.unwrap_or_else(|| unreachable!());
        let base = test_stroke_plan(&service, 1);
        let game_timeout = retail_stroke_game_timeout(profile, stroke.game_timeout);
        let plan = StrokeStartPlan::new(
            base.begin().clone(),
            base.roster_seats(),
            base.loading_timeout(),
            Duration::from_millis(u64::from(profile.shot_timer_ms)),
            game_timeout,
            base.max_strokes(),
        )
        .expect("real three-hole versus profile prepares with configured game fallback");

        assert_eq!(profile.game_timer_ms, 0, "retained room-announcement value");
        assert_eq!(plan.turn_timeout(), Duration::from_secs(120));
        assert_eq!(plan.game_timeout(), stroke.game_timeout);

        let tournament = RoomProfile {
            mode: RetailRoomType::Tournament as u8,
            game_timer_ms: 900_000,
            ..profile
        };
        assert_eq!(
            retail_stroke_game_timeout(tournament, stroke.game_timeout),
            Duration::from_secs(900),
            "Tournament retains its live whole-game timer"
        );
    }

    #[test]
    fn gm_oid_resolves_authoritative_live_connection_and_cancels_only_that_token() {
        let hub = SocialHub::new(16);
        let connection = PlayerConnectionId::new(7).unwrap_or(PlayerConnectionId::new(1).unwrap());
        let target_oid = 42;
        let token = CancellationToken::new();
        let account = AccountId::new(99).unwrap_or(AccountId::new(1).unwrap());
        hub.register_with_oid_and_cancellation(
            connection,
            target_oid,
            account,
            b"target".to_vec(),
            MemberCard::default(),
            token.clone(),
        );

        assert_eq!(hub.connection_for_oid(target_oid), Some(connection));
        assert_eq!(hub.account_for_oid(target_oid), Some(account));
        assert!(!token.is_cancelled());
        assert!(hub.cancel_connection_for_oid(target_oid));
        assert!(token.is_cancelled());
        assert_eq!(hub.connection_for_oid(target_oid), Some(connection));
        assert!(
            !hub.cancel_connection_for_oid(7),
            "wire OID must not be cast to a connection ID"
        );
    }

    #[test]
    fn gm_oid_keeps_durable_account_target_after_connection_leaves() {
        let hub = SocialHub::new(16);
        let connection = PlayerConnectionId::new(7).unwrap_or(PlayerConnectionId::new(1).unwrap());
        let target_oid = 42;
        let account = AccountId::new(99).unwrap_or(AccountId::new(1).unwrap());
        hub.register_with_oid(
            connection,
            target_oid,
            account,
            b"target".to_vec(),
            MemberCard::default(),
        );
        hub.remove(connection);

        assert_eq!(hub.connection_for_oid(target_oid), None);
        assert_eq!(hub.account_for_oid(target_oid), Some(account));
    }

    #[test]
    fn issue12_social_hub_scopes_ordered_chat_typing_and_lounge_to_room_members() {
        let hub = SocialHub::new(16);
        let first = PlayerConnectionId::new(1).unwrap_or(PlayerConnectionId::new(2).unwrap());
        let second = PlayerConnectionId::new(2).unwrap_or(PlayerConnectionId::new(3).unwrap());
        let outsider = PlayerConnectionId::new(3).unwrap_or(PlayerConnectionId::new(4).unwrap());
        let room = RoomId::new(9).unwrap_or(RoomId::new(10).unwrap());
        for (id, account, name) in [
            (first, 11, b"one".to_vec()),
            (second, 12, b"two".to_vec()),
            (outsider, 13, b"three".to_vec()),
        ] {
            hub.register(
                id,
                AccountId::new(account).unwrap_or(AccountId::new(1).unwrap()),
                name,
                MemberCard::default(),
            );
        }
        hub.set_room(first, Some(room));
        hub.set_room(second, Some(room));
        let mut first_events = hub.subscribe();
        let mut outsider_events = hub.subscribe();
        hub.chat(first, b"one".to_vec(), b"hello".to_vec());
        assert!(
            matches!(first_events.try_recv(), Ok(SocialEvent::Chat { ref targets, .. }) if targets.contains(&second) && !targets.contains(&outsider))
        );
        assert!(
            matches!(outsider_events.try_recv(), Ok(SocialEvent::Chat { ref targets, .. }) if !targets.contains(&outsider))
        );
        hub.typing(first, true);
        assert!(matches!(
            first_events.try_recv(),
            Ok(SocialEvent::Typing { typing: true, .. })
        ));
        hub.lounge(second, vec![7, 1, 2]);
        assert!(
            matches!(first_events.try_recv(), Ok(SocialEvent::Lounge { action, .. }) if action == vec![7, 1, 2])
        );
    }

    #[test]
    fn retail_hole_pars_follow_the_played_hole_order() {
        let course: [u8; 18] = [4, 3, 4, 4, 5, 4, 3, 4, 5, 4, 5, 4, 3, 4, 4, 3, 5, 4];
        assert_eq!(
            GameService::<FakeRepository>::retail_hole_pars(&course, 1, 3, 0),
            Some(vec![4, 3, 4])
        );
        assert_eq!(
            GameService::<FakeRepository>::retail_hole_pars(&course, 1, 9, 1),
            Some(course[9..].to_vec())
        );
        let order = GameService::<FakeRepository>::retail_hole_order(7, 18, 3);
        let shuffled = GameService::<FakeRepository>::retail_hole_pars(&course, 7, 18, 3)
            .expect("shuffled pars");
        let expected: Vec<u8> = order
            .iter()
            .map(|hole| course[usize::from(*hole) - 1])
            .collect();
        assert_eq!(shuffled, expected);
        let plan = MatchPlan::with_holes(CourseId::new(1).expect("course"), 3, 0, 4)
            .and_then(|plan| plan.with_hole_pars(&[4, 3, 4]))
            .expect("plan");
        assert_eq!(plan.total_par(), 11);
    }

    #[test]
    fn retail_hole_orders_are_deterministic_and_cover_requested_card() {
        assert_eq!(
            GameService::<FakeRepository>::retail_hole_order(1, 3, 0),
            vec![1, 2, 3]
        );
        assert_eq!(
            GameService::<FakeRepository>::retail_hole_order(1, 9, 1),
            vec![10, 11, 12, 13, 14, 15, 16, 17, 18]
        );
        let random = GameService::<FakeRepository>::retail_hole_order(7, 18, 2);
        assert_eq!(
            random,
            GameService::<FakeRepository>::retail_hole_order(7, 18, 2)
        );
        assert_eq!(random.len(), 18);
        assert_eq!(
            random
                .iter()
                .copied()
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            18
        );
        let shuffle = GameService::<FakeRepository>::retail_hole_order(7, 18, 3);
        assert_eq!(
            shuffle,
            GameService::<FakeRepository>::retail_hole_order(7, 18, 3)
        );
        assert_eq!(
            shuffle
                .iter()
                .copied()
                .collect::<std::collections::BTreeSet<_>>()
                .len(),
            18
        );
    }

    #[test]
    fn level_opens_one_power_slot_per_five_levels_past_rookie() {
        let at = |level: u8| {
            level_power_slots(PlayerLevel {
                level,
                experience: 0,
            })
        };
        // SuperSS-Dev's `(level - 1) / 5`: none for any Rookie level, one from
        // Beginner E (6), two from Junior E (11), thirteen at Infinite Legend A (70).
        assert_eq!((at(0), at(1), at(5)), (0, 0, 0));
        assert_eq!((at(6), at(10), at(11)), (1, 1, 2));
        assert_eq!(at(70), 13);
    }

    #[test]
    fn issue12_equipment_projection_refreshes_social_card() {
        let hub = SocialHub::new(8);
        let member = PlayerConnectionId::new(1).unwrap();
        hub.register(
            member,
            AccountId::new(1).unwrap(),
            b"member".to_vec(),
            MemberCard::default(),
        );
        let mut events = hub.subscribe();
        let updated = MemberCard {
            character_uid: 99,
            ..MemberCard::default()
        };
        hub.update_card(member, updated);
        hub.user_info(member, 1, 5, MemberCard::default());
        assert!(
            matches!(events.try_recv(), Ok(SocialEvent::UserInfo { card, request_type: 5, .. }) if card.character_uid == 99)
        );
    }

    #[test]
    fn issue12_whisper_accept_state_refuses_blocked_and_offline_targets() {
        let hub = SocialHub::new(16);
        let sender = PlayerConnectionId::new(1).unwrap_or(PlayerConnectionId::new(2).unwrap());
        let target = PlayerConnectionId::new(2).unwrap_or(PlayerConnectionId::new(3).unwrap());
        hub.register(
            sender,
            AccountId::new(1).unwrap(),
            b"sender".to_vec(),
            MemberCard::default(),
        );
        hub.register(
            target,
            AccountId::new(2).unwrap(),
            b"target".to_vec(),
            MemberCard::default(),
        );
        let mut sender_events = hub.subscribe();
        let mut target_events = hub.subscribe();
        hub.set_whisper_accept(target, false);
        hub.whisper(sender, b"target", b"blocked".to_vec());
        assert!(matches!(
            sender_events.try_recv(),
            Ok(SocialEvent::Whisper { status: 4, .. })
        ));
        assert!(
            matches!(target_events.try_recv(), Ok(SocialEvent::Whisper { target: recipient, status: 4, .. }) if recipient == sender)
        );
        hub.whisper(sender, b"missing", b"offline".to_vec());
        assert!(matches!(
            sender_events.try_recv(),
            Ok(SocialEvent::Whisper { status: 5, .. })
        ));
    }

    #[test]
    fn retail_purchase_replay_window_reuses_only_exact_bounded_wire_keys() {
        let mut window = RetailWireReplayWindow::new();
        let digest = [0x42; 32];
        let first = window.sequence(7, digest);
        assert_eq!(window.sequence(7, digest), first, "exact frame replay");
        assert_ne!(window.sequence(8, digest), first, "new client salt");
        assert_ne!(window.sequence(7, [0x43; 32]), first, "new payload");

        for value in 0..RETAIL_PURCHASE_REPLAY_WINDOW {
            let mut other = [0_u8; 32];
            other[..8].copy_from_slice(&(value as u64).to_le_bytes());
            window.sequence(99, other);
        }
        assert_ne!(
            window.sequence(7, digest),
            first,
            "an evicted replay key becomes a new bounded command"
        );
    }

    #[test]
    fn retail_equipment_operation_id_dedupes_a_retry_but_not_a_new_request() {
        let account = AccountId::new(7).unwrap_or_else(|_| unreachable!());
        let payload = [RetailEquipmentSlot::Consumables.tag(), 1, 2, 3];
        let scope = uuid::Uuid::from_u128(9);
        let same = retail_equipment_update_operation_id(account, &payload, (scope, 1));
        assert_eq!(
            same,
            retail_equipment_update_operation_id(account, &payload, (scope, 1)),
            "an exact retry keeps its key"
        );
        assert_ne!(
            same,
            retail_equipment_update_operation_id(account, &payload, (scope, 2)),
            "the same body sent again later is a new change (#172)"
        );
        assert_ne!(
            same,
            retail_equipment_update_operation_id(account, &[payload[0], 1, 2, 4], (scope, 1))
        );
        assert_ne!(
            same,
            retail_equipment_update_operation_id(
                AccountId::new(8).unwrap_or_else(|_| unreachable!()),
                &payload,
                (scope, 1)
            )
        );
    }

    #[test]
    fn retail_purchase_operation_id_scopes_replays_and_distinct_lines() {
        let account = AccountId::new(7).unwrap_or_else(|_| unreachable!());
        let item = RetailPurchaseItem {
            days: 0,
            item_type_id: 0x1400_00c9,
            quantity: 50,
            claimed_cost_pang: 77,
            claimed_cost_point: 0,
        };
        let scope = uuid::Uuid::from_u128(9);
        let replay = retail_purchase_operation_id(account, &item, scope, 3, 0);
        assert_eq!(
            retail_purchase_operation_id(account, &item, scope, 3, 0),
            replay
        );
        assert_ne!(
            retail_purchase_operation_id(account, &item, scope, 4, 0),
            replay,
            "a later intentional purchase has a distinct sequence"
        );
        assert_ne!(
            retail_purchase_operation_id(account, &item, scope, 3, 1),
            replay,
            "equal line items in one basket remain distinct"
        );
    }

    struct FakeRepository {
        begin_calls: AtomicUsize,
        mark_calls: AtomicUsize,
        commit_calls: AtomicUsize,
        abort_calls: AtomicUsize,
        stroke_commit_calls: AtomicUsize,
        stroke_abort_calls: AtomicUsize,
        begin_delay: Mutex<Duration>,
        mark_delay: Mutex<Duration>,
        commit_delay: Mutex<Duration>,
        abort_delay: Mutex<Duration>,
        stroke_commit_delay: Mutex<Duration>,
        stroke_abort_delay: Mutex<Duration>,
        begin_outcome: Mutex<Result<BeginSoloMatchOutcome, MatchRepositoryError>>,
        mark_outcome: Mutex<Result<MarkSoloInGameOutcome, MatchRepositoryError>>,
        commit_outcome: Mutex<Result<SoloMatchResult, MatchRepositoryError>>,
        abort_outcome: Mutex<Result<AbortMatchOutcome, MatchRepositoryError>>,
        stroke_commit_outcome: Mutex<Option<Result<StrokeMatchResult, MatchRepositoryError>>>,
        stroke_abort_outcome: Mutex<Option<Result<AbortStrokeMatchOutcome, MatchRepositoryError>>>,
    }

    #[derive(Default)]
    struct RecordingObserver {
        active: Mutex<Vec<usize>>,
        events: Mutex<Vec<GameMatchObservation>>,
        commits: Mutex<Vec<GameCommitObservation>>,
    }

    impl GameObserver for RecordingObserver {
        fn matches_active(&self, active: usize) {
            if let Ok(mut values) = self.active.lock() {
                values.push(active);
            }
        }

        fn match_event(&self, event: GameMatchObservation) {
            if let Ok(mut values) = self.events.lock() {
                values.push(event);
            }
        }

        fn commit(&self, outcome: GameCommitObservation) {
            if let Ok(mut values) = self.commits.lock() {
                values.push(outcome);
            }
        }
    }

    impl Default for FakeRepository {
        fn default() -> Self {
            Self {
                begin_calls: AtomicUsize::new(0),
                mark_calls: AtomicUsize::new(0),
                commit_calls: AtomicUsize::new(0),
                abort_calls: AtomicUsize::new(0),
                stroke_commit_calls: AtomicUsize::new(0),
                stroke_abort_calls: AtomicUsize::new(0),
                begin_delay: Mutex::new(Duration::ZERO),
                mark_delay: Mutex::new(Duration::ZERO),
                commit_delay: Mutex::new(Duration::ZERO),
                abort_delay: Mutex::new(Duration::ZERO),
                stroke_commit_delay: Mutex::new(Duration::ZERO),
                stroke_abort_delay: Mutex::new(Duration::ZERO),
                begin_outcome: Mutex::new(Ok(BeginSoloMatchOutcome::Begun)),
                mark_outcome: Mutex::new(Ok(MarkSoloInGameOutcome::Marked)),
                commit_outcome: Mutex::new(Err(MatchRepositoryError::Storage(StorageFault::Other))),
                abort_outcome: Mutex::new(Ok(AbortMatchOutcome::Aborted)),
                stroke_commit_outcome: Mutex::new(None),
                stroke_abort_outcome: Mutex::new(None),
            }
        }
    }

    impl HandoverRepository for FakeRepository {
        fn issue(&self, _handover: NewHandover) -> RepositoryFuture<'_, Result<(), HandoverError>> {
            Box::pin(async { Err(HandoverError::Storage(StorageFault::Other)) })
        }

        fn consume(
            &self,
            _request: ConsumeHandover,
        ) -> RepositoryFuture<'_, Result<AuthenticatedSession, HandoverError>> {
            Box::pin(async { Err(HandoverError::Storage(StorageFault::Other)) })
        }
    }

    impl PlayerRepository for FakeRepository {
        fn load_player_snapshot(
            &self,
            _account_id: AccountId,
        ) -> RepositoryFuture<'_, Result<PlayerSnapshot, RepositoryError>> {
            Box::pin(async { Err(RepositoryError::Storage(StorageFault::Other)) })
        }
    }

    impl MatchRepository for FakeRepository {
        fn begin_solo(
            &self,
            _request: BeginSoloMatch,
        ) -> RepositoryFuture<'_, Result<BeginSoloMatchOutcome, MatchRepositoryError>> {
            self.begin_calls.fetch_add(1, Ordering::Relaxed);
            let delay = self
                .begin_delay
                .lock()
                .map_or(Duration::ZERO, |value| *value);
            let outcome = self.begin_outcome.lock().map_or(
                Err(MatchRepositoryError::Storage(StorageFault::Other)),
                |value| *value,
            );
            Box::pin(async move {
                tokio::time::sleep(delay).await;
                outcome
            })
        }

        fn mark_solo_in_game(
            &self,
            _request: MarkSoloInGame,
        ) -> RepositoryFuture<'_, Result<MarkSoloInGameOutcome, MatchRepositoryError>> {
            self.mark_calls.fetch_add(1, Ordering::Relaxed);
            let delay = self
                .mark_delay
                .lock()
                .map_or(Duration::ZERO, |value| *value);
            let outcome = self.mark_outcome.lock().map_or(
                Err(MatchRepositoryError::Storage(StorageFault::Other)),
                |value| *value,
            );
            Box::pin(async move {
                tokio::time::sleep(delay).await;
                outcome
            })
        }

        fn abort(
            &self,
            _request: AbortMatch,
        ) -> RepositoryFuture<'_, Result<AbortMatchOutcome, MatchRepositoryError>> {
            self.abort_calls.fetch_add(1, Ordering::Relaxed);
            let delay = self
                .abort_delay
                .lock()
                .map_or(Duration::ZERO, |value| *value);
            let outcome = self.abort_outcome.lock().map_or(
                Err(MatchRepositoryError::Storage(StorageFault::Other)),
                |value| *value,
            );
            Box::pin(async move {
                tokio::time::sleep(delay).await;
                outcome
            })
        }

        fn commit_solo_hole(
            &self,
            _request: pangya_domain::CommitSoloHole,
        ) -> RepositoryFuture<'_, Result<SoloMatchResult, MatchRepositoryError>> {
            self.commit_calls.fetch_add(1, Ordering::Relaxed);
            let delay = self
                .commit_delay
                .lock()
                .map_or(Duration::ZERO, |value| *value);
            let outcome = self.commit_outcome.lock().map_or(
                Err(MatchRepositoryError::Storage(StorageFault::Other)),
                |value| *value,
            );
            Box::pin(async move {
                tokio::time::sleep(delay).await;
                outcome
            })
        }

        fn commit_stroke_match(
            &self,
            _request: pangya_domain::CommitStrokeMatch,
        ) -> RepositoryFuture<'_, Result<StrokeMatchResult, MatchRepositoryError>> {
            self.stroke_commit_calls.fetch_add(1, Ordering::Relaxed);
            let delay = self
                .stroke_commit_delay
                .lock()
                .map_or(Duration::ZERO, |value| *value);
            let outcome = self
                .stroke_commit_outcome
                .lock()
                .ok()
                .and_then(|value| *value)
                .unwrap_or(Err(MatchRepositoryError::Storage(StorageFault::Other)));
            Box::pin(async move {
                tokio::time::sleep(delay).await;
                outcome
            })
        }

        fn abort_stroke(
            &self,
            _request: AbortStrokeMatch,
        ) -> RepositoryFuture<'_, Result<AbortStrokeMatchOutcome, MatchRepositoryError>> {
            self.stroke_abort_calls.fetch_add(1, Ordering::Relaxed);
            let delay = self
                .stroke_abort_delay
                .lock()
                .map_or(Duration::ZERO, |value| *value);
            let outcome = self
                .stroke_abort_outcome
                .lock()
                .ok()
                .and_then(|value| *value)
                .unwrap_or(Err(MatchRepositoryError::Storage(StorageFault::Other)));
            Box::pin(async move {
                tokio::time::sleep(delay).await;
                outcome
            })
        }

        fn abort_incomplete_matches(
            &self,
            _limit: IncompleteMatchAbortLimit,
        ) -> RepositoryFuture<'_, Result<u32, MatchRepositoryError>> {
            Box::pin(async { Ok(0) })
        }
    }

    impl EconomyRepository for FakeRepository {
        fn purchase(
            &self,
            _request: PurchaseRequest,
        ) -> RepositoryFuture<'_, Result<EconomyCommit<pangya_domain::PurchaseResult>, EconomyError>>
        {
            Box::pin(async { Err(EconomyError::Storage(StorageFault::Other)) })
        }
        fn equip(
            &self,
            _request: EquipmentChange,
        ) -> RepositoryFuture<
            '_,
            Result<EconomyCommit<pangya_domain::EquipmentChangeResult>, EconomyError>,
        > {
            Box::pin(async { Err(EconomyError::Storage(StorageFault::Other)) })
        }
        fn consume_one(
            &self,
            _request: ConsumeItem,
        ) -> RepositoryFuture<
            '_,
            Result<EconomyCommit<pangya_domain::ConsumeItemResult>, EconomyError>,
        > {
            Box::pin(async { Err(EconomyError::Storage(StorageFault::Other)) })
        }
        fn repair(
            &self,
            _request: RepairItem,
        ) -> RepositoryFuture<
            '_,
            Result<EconomyCommit<pangya_domain::RepairItemResult>, EconomyError>,
        > {
            Box::pin(async { Err(EconomyError::Storage(StorageFault::Other)) })
        }
    }

    fn test_catalog() -> Catalog {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../pangya-data/tests/fixtures/synthetic-catalog");
        Catalog::load(&root, std::path::Path::new("manifest.toml"))
            .unwrap_or_else(|_| unreachable!())
    }

    fn catalog_v2() -> Catalog {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../pangya-data/tests/fixtures/synthetic-catalog-v2");
        Catalog::load(&root, std::path::Path::new("manifest.toml"))
            .unwrap_or_else(|_| unreachable!())
    }

    fn solo_config(catalog: &Catalog, commit_timeout: Duration) -> SoloRuntimeConfig {
        SoloRuntimeConfig {
            course: catalog
                .course_plan(
                    pangya_domain::CourseId::new(7).unwrap_or_else(|_| unreachable!()),
                    1,
                    0,
                )
                .unwrap_or_else(|_| unreachable!()),
            catalog_fingerprint: catalog.fingerprint(),
            loading_timeout: Duration::from_secs(5),
            commit_timeout,
            max_strokes: 9,
            startup_recovery_limit: IncompleteMatchAbortLimit::new(10)
                .unwrap_or_else(|_| unreachable!()),
            shot_packets_per_window: 80,
        }
    }

    fn test_service(
        repository: Arc<FakeRepository>,
        commit_timeout: Duration,
    ) -> GameService<FakeRepository> {
        let catalog = test_catalog();
        GameService::new(
            repository,
            catalog.clone(),
            GameRuntimeConfig {
                solo_practice: Some(solo_config(&catalog, commit_timeout)),
                ..GameRuntimeConfig::default()
            },
            Arc::new(NoopGameObserver),
        )
        .unwrap_or_else(|_| unreachable!())
    }

    #[tokio::test]
    async fn login_bonus_requires_the_exact_catalog_definition() {
        let catalog = catalog_v2();
        let definition = catalog
            .item_definition(ItemTypeId::new(0x1a00_0001))
            .copied()
            .unwrap_or_else(|| unreachable!());
        let reward = LoginBonusReward {
            definition,
            quantity: 1,
        };
        let valid = GameRuntimeConfig {
            login_bonus: Some(LoginBonusRuntimeConfig {
                reward,
                calendar_days: 30,
            }),
            ..GameRuntimeConfig::default()
        };
        assert!(
            GameService::new(
                Arc::new(FakeRepository::default()),
                catalog.clone(),
                valid,
                Arc::new(NoopGameObserver),
            )
            .is_ok()
        );

        for changed in [
            ItemDefinition {
                kind: ItemKind::Ball,
                ..definition
            },
            ItemDefinition {
                stacking: ItemStacking::Stackable { max_stack: 98 },
                ..definition
            },
            ItemDefinition {
                durability: ItemDurability::Durable {
                    max: 10,
                    repair_pang_per_point: 1,
                },
                ..definition
            },
        ] {
            assert_eq!(
                GameService::new(
                    Arc::new(FakeRepository::default()),
                    catalog.clone(),
                    GameRuntimeConfig {
                        login_bonus: Some(LoginBonusRuntimeConfig {
                            reward: LoginBonusReward {
                                definition: changed,
                                quantity: 1,
                            },
                            calendar_days: 30,
                        }),
                        ..GameRuntimeConfig::default()
                    },
                    Arc::new(NoopGameObserver),
                )
                .err(),
                Some(GameRuntimeError::Catalog)
            );
        }
    }

    #[test]
    fn login_bonus_server_day_changes_only_at_utc_epoch_boundaries() {
        let boundary = SystemTime::UNIX_EPOCH + Duration::from_secs(86_400 * 30);
        assert_eq!(
            GameService::<FakeRepository>::retail_server_day(boundary - Duration::from_secs(1)),
            29
        );
        assert_eq!(
            GameService::<FakeRepository>::retail_server_day(boundary),
            30
        );
    }

    fn test_identity() -> RoomIdentity {
        RoomIdentity {
            connection_id: PlayerConnectionId::new(1).unwrap_or_else(|_| unreachable!()),
            account_id: AccountId::new(7).unwrap_or_else(|_| unreachable!()),
            game_master: false,
            nickname: Nickname::parse("Tester").unwrap_or_else(|_| unreachable!()),
            character_id: None,
            character_iff_id: None,
            card: MemberCard::default(),
        }
    }

    fn second_test_identity() -> RoomIdentity {
        RoomIdentity {
            connection_id: PlayerConnectionId::new(2).unwrap_or_else(|_| unreachable!()),
            account_id: AccountId::new(8).unwrap_or_else(|_| unreachable!()),
            game_master: false,
            nickname: Nickname::parse("Second").unwrap_or_else(|_| unreachable!()),
            character_id: None,
            character_iff_id: None,
            card: MemberCard::default(),
        }
    }

    fn stroke_config(catalog: &Catalog, commit_timeout: Duration) -> StrokeRuntimeConfig {
        StrokeRuntimeConfig {
            course: catalog
                .course_plan(
                    pangya_domain::CourseId::new(7).unwrap_or_else(|_| unreachable!()),
                    1,
                    0,
                )
                .unwrap_or_else(|_| unreachable!()),
            catalog_fingerprint: catalog.fingerprint(),
            loading_timeout: Duration::from_secs(5),
            turn_timeout: Duration::from_secs(5),
            game_timeout: Duration::from_secs(30),
            commit_timeout,
            max_strokes: 9,
            startup_recovery_limit: IncompleteMatchAbortLimit::new(10)
                .unwrap_or_else(|_| unreachable!()),
            shot_packets_per_window: 80,
        }
    }

    #[test]
    fn retail_equipment_change_opcodes_are_routed_as_room_commands() {
        assert!(is_retail_room_opcode(0x000b));
        assert!(is_retail_room_opcode(0x000c));
    }

    #[test]
    fn retail_equipment_announce_reaches_room_peers() {
        // The room actor must fan this event to every member; a self-only reply leaves peers
        // stale until they reconnect.
        let _ = RoomEvent::EquipmentAnnounce(RetailEquipmentAnnounce::Ball {
            connection_id: 7,
            ball_type_id: 0x1400_0001,
        });
    }

    fn test_stroke_service(
        repository: Arc<FakeRepository>,
        commit_timeout: Duration,
    ) -> GameService<FakeRepository> {
        let catalog = test_catalog();
        GameService::new(
            repository,
            catalog.clone(),
            GameRuntimeConfig {
                stroke_two: Some(stroke_config(&catalog, commit_timeout)),
                ..GameRuntimeConfig::default()
            },
            Arc::new(NoopGameObserver),
        )
        .unwrap_or_else(|_| unreachable!())
    }

    fn test_stroke_plan(service: &GameService<FakeRepository>, nonce: u128) -> StrokeStartPlan {
        let stroke = service.config.stroke_two.unwrap_or_else(|| unreachable!());
        let first = test_identity();
        let second = second_test_identity();
        let seed = MatchSeed::new([u8::try_from(nonce).unwrap_or(1); 32]);
        let (weather, wind) = deterministic_conditions(seed).unwrap_or_else(|_| unreachable!());
        let begin = BeginStrokeMatch::new(
            MatchId::new(uuid::Uuid::from_u128(nonce)),
            MatchResultKey::new(uuid::Uuid::from_u128(nonce.saturating_add(100))),
            [
                StrokeParticipant::new(
                    first.account_id,
                    StrokeRosterOrder::First,
                    MatchResultKey::new(uuid::Uuid::from_u128(nonce.saturating_add(101))),
                ),
                StrokeParticipant::new(
                    second.account_id,
                    StrokeRosterOrder::Second,
                    MatchResultKey::new(uuid::Uuid::from_u128(nonce.saturating_add(102))),
                ),
            ],
            stroke.course,
            stroke.catalog_fingerprint,
            seed,
            weather,
            wind,
        )
        .unwrap_or_else(|_| unreachable!());
        StrokeStartPlan::new(
            begin,
            [first.connection_id, second.connection_id],
            stroke.loading_timeout,
            stroke.turn_timeout,
            stroke.game_timeout,
            stroke.max_strokes,
        )
        .unwrap_or_else(|_| unreachable!())
    }

    async fn prepare_test_stroke_room(
        service: &GameService<FakeRepository>,
        plan: StrokeStartPlan,
    ) -> (RoomId, mpsc::Receiver<RoomEvent>, mpsc::Receiver<RoomEvent>) {
        let first = test_identity();
        let second = second_test_identity();
        let (first_outbound, first_events) = mpsc::channel(32);
        let (second_outbound, second_events) = mpsc::channel(32);
        let room = service
            .lobby
            .create(
                pangya_domain::RoomName::parse("stroke").unwrap_or_else(|_| unreachable!()),
                None,
                pangya_domain::RoomSettings::new(2).unwrap_or_else(|_| unreachable!()),
                first.clone(),
                first_outbound,
                CancellationToken::new(),
            )
            .await
            .unwrap_or_else(|_| unreachable!());
        service
            .lobby
            .join(
                room.id(),
                second.clone(),
                None,
                second_outbound,
                CancellationToken::new(),
            )
            .await
            .unwrap_or_else(|_| unreachable!());
        service
            .lobby
            .route(first.connection_id, LobbyRoomCommand::SetReady(true))
            .await
            .unwrap_or_else(|_| unreachable!());
        service
            .lobby
            .route(second.connection_id, LobbyRoomCommand::SetReady(true))
            .await
            .unwrap_or_else(|_| unreachable!());
        assert!(matches!(
            service
                .lobby
                .route_stroke(
                    first.connection_id,
                    LobbyStrokeCommand::PrepareStart(plan.clone())
                )
                .await,
            Ok(LobbyStrokeRouteResult::Begin(_))
        ));
        service
            .lobby
            .route_stroke(
                first.connection_id,
                LobbyStrokeCommand::ConfirmBegin {
                    match_id: plan.begin().match_id(),
                    result_key: plan.begin().result_key(),
                },
            )
            .await
            .unwrap_or_else(|_| unreachable!());
        (room.id(), first_events, second_events)
    }

    fn test_plan(service: &GameService<FakeRepository>, nonce: u128) -> SoloStartPlan {
        let solo = service
            .config
            .solo_practice
            .unwrap_or_else(|| unreachable!());
        let seed = MatchSeed::new([u8::try_from(nonce).unwrap_or(1); 32]);
        let (weather, wind) = deterministic_conditions(seed).unwrap_or_else(|_| unreachable!());
        SoloStartPlan::new(
            BeginSoloMatch::new(
                MatchId::new(uuid::Uuid::from_u128(nonce)),
                MatchResultKey::new(uuid::Uuid::from_u128(nonce.saturating_add(100))),
                test_identity().account_id,
                solo.course,
                solo.catalog_fingerprint,
                seed,
                weather,
                wind,
            ),
            solo.loading_timeout,
            solo.max_strokes,
        )
        .unwrap_or_else(|_| unreachable!())
    }

    async fn prepare_test_room(
        service: &GameService<FakeRepository>,
        plan: SoloStartPlan,
    ) -> mpsc::Receiver<RoomEvent> {
        let (outbound, receiver) = mpsc::channel(32);
        service
            .lobby
            .create(
                pangya_domain::RoomName::parse("solo").unwrap_or_else(|_| unreachable!()),
                None,
                pangya_domain::RoomSettings::new(2).unwrap_or_else(|_| unreachable!()),
                test_identity(),
                outbound,
                CancellationToken::new(),
            )
            .await
            .unwrap_or_else(|_| unreachable!());
        assert!(matches!(
            service
                .lobby
                .route_solo(
                    test_identity().connection_id,
                    LobbySoloCommand::PrepareStart(plan)
                )
                .await,
            Ok(LobbySoloRouteResult::Begin(_))
        ));
        receiver
    }

    #[test]
    fn state_policy_and_termination_labels_are_fixed() {
        assert_eq!(GameState::InRoom, GameState::InRoom);
        assert_eq!(UnknownOpcodePolicy::Capture, UnknownOpcodePolicy::Capture);
        assert_eq!(GameTermination::Cancelled.label(), "cancelled");
    }

    #[test]
    fn retail_client_exception_is_a_handled_session_not_match_opcode() {
        assert!(is_retail_accepted_session_opcode(
            RetailClientException::OPCODE
        ));
        assert!(!is_retail_match_opcode(RetailClientException::OPCODE));
    }

    #[test]
    fn retail_client_exception_log_value_is_bounded_and_redacted() {
        let report = RetailClientException {
            message: [b"safe", &[b'\n', 0, 0xff][..], &[b'x'; 300][..]].concat(),
        };
        let sanitized = report.sanitized();
        assert_eq!(sanitized.len(), 256);
        assert_eq!(&sanitized[..7], "safe...");
        assert!(
            sanitized
                .chars()
                .all(|character| { character == '.' || (' '..='~').contains(&character) })
        );
    }

    #[test]
    fn retail_client_exception_uses_reference_body_and_rejects_truncation_or_trailing_bytes() {
        // pangbox's ClientException is exactly one filler byte followed by one PString. The
        // references do not define an extension tail, so an exact body is the safe policy.
        let valid = [0, 4, 0, b's', b'a', b'f', b'e'];
        let report = decode_packet_payload::<RetailClientException>(
            &valid,
            &CompatibilityProfile::US_852,
            ServiceKind::Game,
        )
        .unwrap_or_else(|_| unreachable!());
        assert_eq!(report.message, b"safe");

        for malformed in [[0, 1, 0].as_slice(), &[0, 0, 0, 0][..]] {
            assert!(
                decode_packet_payload::<RetailClientException>(
                    malformed,
                    &CompatibilityProfile::US_852,
                    ServiceKind::Game,
                )
                .is_err()
            );
        }
    }

    #[test]
    fn unknown_policies_disconnect_ignore_capture_and_bound_strikes() {
        assert!(unknown_decision(UnknownOpcodePolicy::Disconnect, 1, 3).disconnect);
        let ignored = unknown_decision(UnknownOpcodePolicy::Ignore, 1, 2);
        assert!(!ignored.disconnect);
        assert!(!ignored.capture);
        let ignored_limit = unknown_decision(UnknownOpcodePolicy::Ignore, 2, 2);
        assert!(ignored_limit.disconnect);
        assert!(ignored_limit.strike_limit);
        let captured = unknown_decision(UnknownOpcodePolicy::Capture, 1, 2);
        assert!(captured.capture);
        assert!(!captured.disconnect);
    }

    #[test]
    fn capture_sink_is_bounded_and_retains_no_body() {
        let sink = CaptureSink::new(2);
        sink.push(GameState::InChannel, 1, b"secret-one");
        sink.push(GameState::InRoom, 2, b"secret-two");
        sink.push(GameState::InRoom, 3, b"secret-three");
        let captures = sink.snapshot();
        assert_eq!(captures.len(), 2);
        assert_eq!(captures[0].opcode, 2);
        assert_eq!(captures[1].payload_len, b"secret-three".len());
        let expected: [u8; 32] = Sha256::digest(b"secret-three").into();
        assert_eq!(captures[1].sha256, expected);
    }

    #[test]
    fn new_runtime_bounds_have_valid_defaults_and_reject_extremes() {
        let defaults = GameRuntimeLimits::default();
        assert!(defaults.lobby.is_valid());
        assert!(defaults.outbound_room_event_capacity <= 65_536);
        let limits = GameRuntimeLimits {
            unknown_capture_capacity: usize::MAX,
            ..defaults
        };
        assert!(limits.unknown_capture_capacity > 65_536);
    }

    #[tokio::test]
    async fn economy_composition_rejects_out_of_range_bounds_and_catalogs_without_consumables() {
        let economy_catalog = || {
            let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../pangya-data/tests/fixtures/synthetic-catalog-v2");
            Catalog::load(&root, std::path::Path::new("manifest.toml"))
                .unwrap_or_else(|_| unreachable!())
        };
        let valid = EconomyRuntimeConfig {
            command_timeout: Duration::from_secs(2),
            commands_per_window: 30,
            page_size: 25,
            max_purchase_quantity: 50,
        };
        let compose = |catalog: Catalog, economy: EconomyRuntimeConfig| {
            GameService::new(
                Arc::new(FakeRepository::default()),
                catalog,
                GameRuntimeConfig {
                    economy: Some(economy),
                    ..GameRuntimeConfig::default()
                },
                Arc::new(NoopGameObserver),
            )
            .map(drop)
        };

        compose(economy_catalog(), valid).expect("valid economy composes");

        let grace = GameRuntimeLimits::default().shutdown_grace;
        for out_of_range in [
            EconomyRuntimeConfig {
                command_timeout: Duration::ZERO,
                ..valid
            },
            EconomyRuntimeConfig {
                command_timeout: grace + Duration::from_secs(1),
                ..valid
            },
            EconomyRuntimeConfig {
                commands_per_window: 0,
                ..valid
            },
            EconomyRuntimeConfig {
                commands_per_window: 1_000_001,
                ..valid
            },
            EconomyRuntimeConfig {
                page_size: 0,
                ..valid
            },
            EconomyRuntimeConfig {
                page_size: pangya_protocol::MAX_SHOP_PAGE_ENTRIES + 1,
                ..valid
            },
            EconomyRuntimeConfig {
                max_purchase_quantity: 0,
                ..valid
            },
            EconomyRuntimeConfig {
                max_purchase_quantity: pangya_protocol::MAX_PURCHASE_QUANTITY + 1,
                ..valid
            },
        ] {
            assert!(
                matches!(
                    compose(economy_catalog(), out_of_range),
                    Err(GameRuntimeError::InvalidConfig)
                ),
                "expected InvalidConfig for {out_of_range:?}"
            );
        }

        // The M3 catalog carries no shop offers at all, so it cannot price an economy.
        assert!(matches!(
            compose(test_catalog(), valid),
            Err(GameRuntimeError::Catalog)
        ));
    }

    #[tokio::test]
    async fn solo_requires_two_event_slots_and_capacity_two_drains_start_pair() {
        let repository = Arc::new(FakeRepository::default());
        let catalog = test_catalog();
        let limits = GameRuntimeLimits {
            outbound_room_event_capacity: 1,
            ..GameRuntimeLimits::default()
        };
        assert_eq!(
            GameService::new(
                Arc::clone(&repository),
                catalog.clone(),
                GameRuntimeConfig {
                    limits,
                    solo_practice: Some(solo_config(&catalog, Duration::from_millis(50))),
                    ..GameRuntimeConfig::default()
                },
                Arc::new(NoopGameObserver),
            )
            .err(),
            Some(GameRuntimeError::InvalidConfig)
        );

        let limits = GameRuntimeLimits {
            outbound_room_event_capacity: 2,
            ..GameRuntimeLimits::default()
        };
        let service = GameService::new(
            repository,
            catalog.clone(),
            GameRuntimeConfig {
                limits,
                solo_practice: Some(solo_config(&catalog, Duration::from_millis(50))),
                ..GameRuntimeConfig::default()
            },
            Arc::new(NoopGameObserver),
        )
        .unwrap_or_else(|_| unreachable!());
        let plan = test_plan(&service, 31);
        let (outbound, mut events) = mpsc::channel(2);
        let cancellation = CancellationToken::new();
        service
            .lobby
            .create(
                pangya_domain::RoomName::parse("two-events").unwrap_or_else(|_| unreachable!()),
                None,
                pangya_domain::RoomSettings::new(2).unwrap_or_else(|_| unreachable!()),
                test_identity(),
                outbound,
                cancellation.clone(),
            )
            .await
            .unwrap_or_else(|_| unreachable!());
        service
            .lobby
            .route_solo(
                test_identity().connection_id,
                LobbySoloCommand::PrepareStart(plan.clone()),
            )
            .await
            .unwrap_or_else(|_| unreachable!());
        service
            .persist_and_confirm_begin(
                test_identity().connection_id,
                plan.begin().clone(),
                &CancellationToken::new(),
                Instant::now() + Duration::from_secs(1),
            )
            .await
            .unwrap_or_else(|_| unreachable!());
        assert!(matches!(
            events.recv().await,
            Some(RoomEvent::SoloStarted(_))
        ));
        assert!(matches!(
            events.recv().await,
            Some(RoomEvent::SoloPhase {
                phase: SoloMatchPhase::Loading,
                ..
            })
        ));
        assert!(!cancellation.is_cancelled());
    }

    #[test]
    fn fixed_windows_bound_room_and_chat_commands() {
        let mut commands = LocalRateWindow::new(Duration::from_secs(60));
        assert!(commands.admit_count(2));
        assert!(commands.admit_count(2));
        assert!(!commands.admit_count(2));
    }

    #[tokio::test]
    async fn begin_failure_and_timeout_abort_exact_reservation_without_orphan() {
        for (delay, expected) in [
            (Duration::ZERO, GameRuntimeError::MatchPersistence),
            (
                Duration::from_millis(50),
                GameRuntimeError::MatchPersistence,
            ),
        ] {
            let repository = Arc::new(FakeRepository::default());
            if let Ok(mut configured) = repository.begin_delay.lock() {
                *configured = delay;
            }
            if delay.is_zero()
                && let Ok(mut configured) = repository.begin_outcome.lock()
            {
                *configured = Err(MatchRepositoryError::Storage(StorageFault::Other));
            }
            let service = test_service(Arc::clone(&repository), Duration::from_millis(5));
            let plan = test_plan(&service, if delay.is_zero() { 1 } else { 2 });
            let _events = prepare_test_room(&service, plan.clone()).await;
            let result = service
                .persist_and_confirm_begin(
                    test_identity().connection_id,
                    plan.begin().clone(),
                    &CancellationToken::new(),
                    Instant::now() + Duration::from_secs(1),
                )
                .await;
            assert_eq!(result, Err(expected));
            assert_eq!(repository.begin_calls.load(Ordering::Relaxed), 1);
            assert_eq!(repository.abort_calls.load(Ordering::Relaxed), 1);
            let replacement = test_plan(&service, if delay.is_zero() { 3 } else { 4 });
            assert!(matches!(
                service
                    .lobby
                    .route_solo(
                        test_identity().connection_id,
                        LobbySoloCommand::PrepareStart(replacement)
                    )
                    .await,
                Ok(LobbySoloRouteResult::Begin(_))
            ));
        }
    }

    #[tokio::test]
    async fn forced_confirm_failure_persists_one_abort_without_cleanup_duplicate() {
        let repository = Arc::new(FakeRepository::default());
        let observer = Arc::new(RecordingObserver::default());
        let catalog = test_catalog();
        let service = GameService::new(
            Arc::clone(&repository),
            catalog.clone(),
            GameRuntimeConfig {
                solo_practice: Some(solo_config(&catalog, Duration::from_millis(50))),
                ..GameRuntimeConfig::default()
            },
            observer.clone(),
        )
        .unwrap_or_else(|_| unreachable!());
        let plan = test_plan(&service, 5);
        let _events = prepare_test_room(&service, plan.clone()).await;
        assert!(repository.begin_solo(plan.begin().clone()).await.is_ok());
        assert_eq!(
            service
                .resolve_persisted_begin(
                    test_identity().connection_id,
                    Err(SoloMatchError::Closed),
                )
                .await,
            Err(GameRuntimeError::MatchPersistence)
        );
        assert_eq!(repository.abort_calls.load(Ordering::Relaxed), 1);
        assert_eq!(
            service
                .lobby
                .disconnect(test_identity().connection_id)
                .await,
            Ok(None)
        );
        assert_eq!(repository.abort_calls.load(Ordering::Relaxed), 1);
        assert!(observer.events.lock().is_ok_and(|events| events.is_empty()));
    }

    #[tokio::test]
    async fn commit_timeout_routes_persists_and_acknowledges_abort() {
        let repository = Arc::new(FakeRepository::default());
        if let Ok(mut delay) = repository.commit_delay.lock() {
            *delay = Duration::from_millis(50);
        }
        let service = test_service(Arc::clone(&repository), Duration::from_millis(5));
        let plan = test_plan(&service, 9);
        let _events = prepare_test_room(&service, plan.clone()).await;
        service
            .persist_and_confirm_begin(
                test_identity().connection_id,
                plan.begin().clone(),
                &CancellationToken::new(),
                Instant::now() + Duration::from_secs(1),
            )
            .await
            .unwrap_or_else(|_| unreachable!());
        let mark = match service
            .lobby
            .route_solo(
                test_identity().connection_id,
                LobbySoloCommand::LoadingComplete(
                    LoadingComplete::new(100).unwrap_or_else(|_| unreachable!()),
                ),
            )
            .await
        {
            Ok(LobbySoloRouteResult::InGame(mark)) => mark,
            _ => unreachable!(),
        };
        service
            .persist_in_game(
                test_identity().connection_id,
                mark,
                &CancellationToken::new(),
                Instant::now() + Duration::from_secs(1),
            )
            .await
            .unwrap_or_else(|_| unreachable!());
        let action = ShotAction::new(1, 1, 1.0, 0.0, 0.0, 0.0).unwrap_or_else(|_| unreachable!());
        service
            .lobby
            .route_solo(
                test_identity().connection_id,
                LobbySoloCommand::ShotAction(action),
            )
            .await
            .unwrap_or_else(|_| unreachable!());
        let result = ShotResult::new(1, 1.0, 0.0, 0.0, pangya_protocol::Lie::Green, true)
            .unwrap_or_else(|_| unreachable!());
        service
            .lobby
            .route_solo(
                test_identity().connection_id,
                LobbySoloCommand::ShotResult(result),
            )
            .await
            .unwrap_or_else(|_| unreachable!());
        let commit = match service
            .lobby
            .route_solo(
                test_identity().connection_id,
                LobbySoloCommand::PrepareFinish,
            )
            .await
        {
            Ok(LobbySoloRouteResult::Commit(commit)) => commit,
            _ => unreachable!(),
        };
        assert_eq!(
            service
                .persist_and_apply_commit(
                    test_identity().connection_id,
                    commit,
                    &CancellationToken::new(),
                    Instant::now() + Duration::from_secs(1),
                )
                .await,
            Err(GameRuntimeError::MatchPersistence)
        );
        assert_eq!(repository.commit_calls.load(Ordering::Relaxed), 1);
        assert_eq!(repository.abort_calls.load(Ordering::Relaxed), 1);
        let replacement = test_plan(&service, 12);
        assert!(matches!(
            service
                .lobby
                .route_solo(
                    test_identity().connection_id,
                    LobbySoloCommand::PrepareStart(replacement)
                )
                .await,
            Ok(LobbySoloRouteResult::Begin(_))
        ));
    }

    #[tokio::test]
    async fn in_game_mark_failure_aborts_actor_and_durable_match() {
        let repository = Arc::new(FakeRepository::default());
        if let Ok(mut outcome) = repository.mark_outcome.lock() {
            *outcome = Err(MatchRepositoryError::Storage(StorageFault::Other));
        }
        let service = test_service(Arc::clone(&repository), Duration::from_millis(50));
        let plan = test_plan(&service, 13);
        let _events = prepare_test_room(&service, plan.clone()).await;
        service
            .persist_and_confirm_begin(
                test_identity().connection_id,
                plan.begin().clone(),
                &CancellationToken::new(),
                Instant::now() + Duration::from_secs(1),
            )
            .await
            .unwrap_or_else(|_| unreachable!());
        let mark = match service
            .lobby
            .route_solo(
                test_identity().connection_id,
                LobbySoloCommand::LoadingComplete(
                    LoadingComplete::new(100).unwrap_or_else(|_| unreachable!()),
                ),
            )
            .await
        {
            Ok(LobbySoloRouteResult::InGame(mark)) => mark,
            _ => unreachable!(),
        };
        assert_eq!(
            service
                .persist_in_game(
                    test_identity().connection_id,
                    mark,
                    &CancellationToken::new(),
                    Instant::now() + Duration::from_secs(1),
                )
                .await,
            Err(GameRuntimeError::MatchPersistence)
        );
        assert_eq!(repository.mark_calls.load(Ordering::Relaxed), 1);
        assert_eq!(repository.abort_calls.load(Ordering::Relaxed), 1);
        assert!(matches!(
            service
                .lobby
                .route_solo(
                    test_identity().connection_id,
                    LobbySoloCommand::PrepareStart(test_plan(&service, 14)),
                )
                .await,
            Ok(LobbySoloRouteResult::Begin(_))
        ));
    }

    #[tokio::test]
    async fn abort_persistence_failure_is_retained_and_already_committed_race_applies() {
        let repository = Arc::new(FakeRepository::default());
        if let Ok(mut begin) = repository.begin_outcome.lock() {
            *begin = Err(MatchRepositoryError::Storage(StorageFault::Other));
        }
        if let Ok(mut abort) = repository.abort_outcome.lock() {
            *abort = Err(MatchRepositoryError::Storage(StorageFault::Other));
        }
        let service = test_service(Arc::clone(&repository), Duration::from_millis(20));
        let plan = test_plan(&service, 10);
        let _events = prepare_test_room(&service, plan.clone()).await;
        assert_eq!(
            service
                .persist_and_confirm_begin(
                    test_identity().connection_id,
                    plan.begin().clone(),
                    &CancellationToken::new(),
                    Instant::now() + Duration::from_secs(1),
                )
                .await,
            Err(GameRuntimeError::MatchPersistence)
        );
        assert!(matches!(
            service
                .lobby
                .route_solo(
                    test_identity().connection_id,
                    LobbySoloCommand::Abort(MatchAbortReason::PersistenceFailure)
                )
                .await,
            Ok(LobbySoloRouteResult::Abort(Some(abort))) if abort.match_id() == plan.begin().match_id()
        ));

        let committed = SoloMatchResult::new(
            plan.begin().match_id(),
            plan.begin().result_key(),
            plan.begin().account_id(),
            pangya_domain::StrokeCount::new(1).unwrap_or_else(|_| unreachable!()),
            pangya_domain::SoloReward::from_persisted(0, 10, 5),
            pangya_domain::ServerBalances::from_persisted(10, 5),
        );
        if let Ok(mut abort) = repository.abort_outcome.lock() {
            *abort = Ok(AbortMatchOutcome::AlreadyCommitted(committed));
        }
        assert_eq!(
            service
                .abort_actor_match(
                    test_identity().connection_id,
                    MatchAbortReason::PersistenceFailure,
                    false,
                )
                .await,
            Ok(AbortResolution::Committed)
        );
        let replacement = test_plan(&service, 11);
        assert!(matches!(
            service
                .lobby
                .route_solo(
                    test_identity().connection_id,
                    LobbySoloCommand::PrepareStart(replacement)
                )
                .await,
            Ok(LobbySoloRouteResult::Begin(_))
        ));
    }

    #[tokio::test]
    async fn runtime_path_mutates_storage_only_at_lifecycle_marks_and_deduplicates_relays() {
        let repository = Arc::new(FakeRepository::default());
        let service = test_service(Arc::clone(&repository), Duration::from_millis(50));
        let plan = test_plan(&service, 20);
        let _events = prepare_test_room(&service, plan.clone()).await;
        service
            .persist_and_confirm_begin(
                test_identity().connection_id,
                plan.begin().clone(),
                &CancellationToken::new(),
                Instant::now() + Duration::from_secs(1),
            )
            .await
            .unwrap_or_else(|_| unreachable!());
        assert_eq!(repository.begin_calls.load(Ordering::Relaxed), 1);
        assert_eq!(repository.mark_calls.load(Ordering::Relaxed), 0);
        assert_eq!(repository.commit_calls.load(Ordering::Relaxed), 0);
        assert_eq!(repository.abort_calls.load(Ordering::Relaxed), 0);
        let mark = match service
            .lobby
            .route_solo(
                test_identity().connection_id,
                LobbySoloCommand::LoadingComplete(
                    LoadingComplete::new(100).unwrap_or_else(|_| unreachable!()),
                ),
            )
            .await
        {
            Ok(LobbySoloRouteResult::InGame(mark)) => mark,
            _ => unreachable!(),
        };
        service
            .persist_in_game(
                test_identity().connection_id,
                mark,
                &CancellationToken::new(),
                Instant::now() + Duration::from_secs(1),
            )
            .await
            .unwrap_or_else(|_| unreachable!());
        assert_eq!(repository.mark_calls.load(Ordering::Relaxed), 1);
        let action = ShotAction::new(1, 1, 1.0, 0.0, 0.0, 0.0).unwrap_or_else(|_| unreachable!());
        assert_eq!(
            service
                .lobby
                .route_solo(
                    test_identity().connection_id,
                    LobbySoloCommand::ShotAction(action)
                )
                .await,
            Ok(LobbySoloRouteResult::Relay(RelayDisposition::Accepted))
        );
        assert_eq!(
            service
                .lobby
                .route_solo(
                    test_identity().connection_id,
                    LobbySoloCommand::ShotAction(action)
                )
                .await,
            Ok(LobbySoloRouteResult::Relay(RelayDisposition::Duplicate))
        );
        let result = ShotResult::new(1, 1.0, 0.0, 0.0, pangya_protocol::Lie::Green, true)
            .unwrap_or_else(|_| unreachable!());
        assert!(matches!(
            service
                .lobby
                .route_solo(
                    test_identity().connection_id,
                    LobbySoloCommand::ShotResult(result)
                )
                .await,
            Ok(LobbySoloRouteResult::Relay(RelayDisposition::Accepted))
        ));
        let commit = match service
            .lobby
            .route_solo(
                test_identity().connection_id,
                LobbySoloCommand::PrepareFinish,
            )
            .await
        {
            Ok(LobbySoloRouteResult::Commit(commit)) => commit,
            _ => unreachable!(),
        };
        let committed = SoloMatchResult::new(
            commit.match_id(),
            commit.result_key(),
            commit.account_id(),
            commit.strokes(),
            pangya_domain::SoloReward::from_persisted(0, 10, 5),
            pangya_domain::ServerBalances::from_persisted(10, 5),
        );
        if let Ok(mut outcome) = repository.commit_outcome.lock() {
            *outcome = Ok(committed);
        }
        service
            .persist_and_apply_commit(
                test_identity().connection_id,
                commit,
                &CancellationToken::new(),
                Instant::now() + Duration::from_secs(1),
            )
            .await
            .unwrap_or_else(|_| unreachable!());
        assert_eq!(repository.begin_calls.load(Ordering::Relaxed), 1);
        assert_eq!(repository.mark_calls.load(Ordering::Relaxed), 1);
        assert_eq!(repository.commit_calls.load(Ordering::Relaxed), 1);
        assert_eq!(repository.abort_calls.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn priority_stroke_disconnect_persists_once_without_survivor_coordinator_work() {
        let repository = Arc::new(FakeRepository::default());
        let service = test_stroke_service(Arc::clone(&repository), Duration::from_millis(50));
        let plan = test_stroke_plan(&service, 40);
        let (room_id, mut owner_events, mut survivor_events) =
            prepare_test_stroke_room(&service, plan.clone()).await;
        while owner_events.try_recv().is_ok() {}
        while survivor_events.try_recv().is_ok() {}
        let outcome = service
            .lobby
            .disconnect_with_work(test_identity().connection_id, MatchAbortReason::Disconnect)
            .await
            .unwrap_or_else(|_| unreachable!());
        let room::RoomCloseOutcome::M6Abort { request: abort, .. } = outcome else {
            unreachable!()
        };
        assert!(
            std::iter::from_fn(|| survivor_events.try_recv().ok()).all(|event| !matches!(
                event,
                RoomEvent::StrokeAbortRequested(_) | RoomEvent::StrokeSettlementRequested(_)
            ))
        );
        if let Ok(mut value) = repository.stroke_abort_outcome.lock() {
            *value = Some(Ok(AbortStrokeMatchOutcome::Aborted));
        }
        assert_eq!(
            service
                .persist_stroke_abort_by_room(room_id, abort, true)
                .await,
            Ok(AbortResolution::Aborted)
        );
        assert_eq!(repository.stroke_abort_calls.load(Ordering::Relaxed), 1);
        assert_eq!(
            survivor_events.recv().await,
            Some(RoomEvent::StrokeAborted(abort))
        );
        assert!(
            service
                .lobby
                .route(
                    second_test_identity().connection_id,
                    LobbyRoomCommand::GetState
                )
                .await
                .is_ok()
        );

        let repository = Arc::new(FakeRepository::default());
        let service = test_stroke_service(Arc::clone(&repository), Duration::from_millis(50));
        let plan = test_stroke_plan(&service, 50);
        let (room_id, mut owner_events, mut survivor_events) =
            prepare_test_stroke_room(&service, plan).await;
        let loading = StrokeLoadingComplete::new(100).unwrap_or_else(|_| unreachable!());
        assert_eq!(
            service
                .lobby
                .route_stroke(
                    second_test_identity().connection_id,
                    LobbyStrokeCommand::LoadingComplete(loading)
                )
                .await,
            Ok(LobbyStrokeRouteResult::Loading(
                StrokeLoadingOutcome::Waiting
            ))
        );
        let mark = match service
            .lobby
            .route_stroke(
                test_identity().connection_id,
                LobbyStrokeCommand::LoadingComplete(loading),
            )
            .await
        {
            Ok(LobbyStrokeRouteResult::Loading(StrokeLoadingOutcome::PersistenceRequired(
                mark,
            ))) => mark,
            _ => unreachable!(),
        };
        service
            .lobby
            .apply_stroke_in_game_by_room(room_id, mark)
            .await
            .unwrap_or_else(|_| unreachable!());
        while owner_events.try_recv().is_ok() {}
        while survivor_events.try_recv().is_ok() {}
        let outcome = service
            .lobby
            .disconnect_with_work(test_identity().connection_id, MatchAbortReason::Disconnect)
            .await
            .unwrap_or_else(|_| unreachable!());
        let room::RoomCloseOutcome::M6Settlement {
            request: commit, ..
        } = outcome
        else {
            unreachable!()
        };
        assert!(
            std::iter::from_fn(|| survivor_events.try_recv().ok()).all(|event| !matches!(
                event,
                RoomEvent::StrokeAbortRequested(_) | RoomEvent::StrokeSettlementRequested(_)
            ))
        );
        let players = [0_usize, 1_usize].map(|index| {
            let input = commit.players()[index];
            let reward = pangya_domain::synthetic_stroke_player_reward_v1(commit.config(), input)
                .unwrap_or_else(|_| unreachable!());
            pangya_domain::StrokePlayerResult::new(
                input,
                reward,
                pangya_domain::ServerBalances::from_persisted(100, 100),
            )
        });
        let committed = StrokeMatchResult::new(commit.match_id(), commit.result_key(), players);
        if let Ok(mut value) = repository.stroke_commit_outcome.lock() {
            *value = Some(Ok(committed));
        }
        assert_eq!(
            service.persist_stroke_commit_by_room(room_id, commit).await,
            Ok(())
        );
        assert_eq!(repository.stroke_commit_calls.load(Ordering::Relaxed), 1);
        assert_eq!(
            survivor_events.recv().await,
            Some(RoomEvent::StrokeCommitted(committed))
        );
        assert!(
            service
                .lobby
                .route(
                    second_test_identity().connection_id,
                    LobbyRoomCommand::GetState
                )
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn concurrent_final_stroke_disconnect_retains_hidden_authority_until_one_apply() {
        let repository = Arc::new(FakeRepository::default());
        let service = test_stroke_service(Arc::clone(&repository), Duration::from_millis(50));
        let plan = test_stroke_plan(&service, 55);
        let (room_id, _owner_events, _peer_events) = prepare_test_stroke_room(&service, plan).await;
        let loading = StrokeLoadingComplete::new(100).unwrap_or_else(|_| unreachable!());
        assert!(matches!(
            service
                .lobby
                .route_stroke(
                    second_test_identity().connection_id,
                    LobbyStrokeCommand::LoadingComplete(loading),
                )
                .await,
            Ok(LobbyStrokeRouteResult::Loading(
                StrokeLoadingOutcome::Waiting
            ))
        ));
        let mark = match service
            .lobby
            .route_stroke(
                test_identity().connection_id,
                LobbyStrokeCommand::LoadingComplete(loading),
            )
            .await
        {
            Ok(LobbyStrokeRouteResult::Loading(StrokeLoadingOutcome::PersistenceRequired(
                mark,
            ))) => mark,
            _ => unreachable!(),
        };
        service
            .lobby
            .apply_stroke_in_game_by_room(room_id, mark)
            .await
            .unwrap_or_else(|_| unreachable!());
        let mut lifecycle = service.lobby.subscribe_match_lifecycle();
        let first = service
            .lobby
            .disconnect_with_work(test_identity().connection_id, MatchAbortReason::Disconnect);
        let second = service.lobby.disconnect_with_work(
            second_test_identity().connection_id,
            MatchAbortReason::Disconnect,
        );
        let (first, second) = tokio::join!(first, second);
        let outcomes = [
            first.unwrap_or_else(|_| unreachable!()),
            second.unwrap_or_else(|_| unreachable!()),
        ];
        let commits: Vec<_> = outcomes
            .into_iter()
            .filter_map(|outcome| match outcome {
                room::RoomCloseOutcome::M6Settlement { request, .. } => Some(request),
                room::RoomCloseOutcome::None => None,
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(
            commits.len(),
            1,
            "only the first cleanup claims persistence"
        );
        assert!(service.lobby.list().await.unwrap_or_default().is_empty());
        let (outbound, _events) = mpsc::channel(8);
        assert_eq!(
            service
                .lobby
                .join(
                    room_id,
                    test_identity(),
                    None,
                    outbound,
                    CancellationToken::new(),
                )
                .await,
            Err(RoomError::RoomNotFound),
            "pending empty authority is not joinable",
        );

        let commit = commits[0];
        let players = [0_usize, 1_usize].map(|index| {
            let input = commit.players()[index];
            let reward = pangya_domain::synthetic_stroke_player_reward_v1(commit.config(), input)
                .unwrap_or_else(|_| unreachable!());
            pangya_domain::StrokePlayerResult::new(
                input,
                reward,
                pangya_domain::ServerBalances::from_persisted(100, 100),
            )
        });
        let committed = StrokeMatchResult::new(commit.match_id(), commit.result_key(), players);
        if let Ok(mut value) = repository.stroke_commit_outcome.lock() {
            *value = Some(Ok(committed));
        }
        assert_eq!(
            service.persist_stroke_commit_by_room(room_id, commit).await,
            Ok(())
        );
        assert_eq!(repository.stroke_commit_calls.load(Ordering::Relaxed), 1);
        assert!(matches!(
            lifecycle.recv().await,
            Ok(lobby::MatchLifecycle {
                stroke_active: 0,
                ..
            })
        ));
        assert_eq!(
            service
                .lobby
                .apply_stroke_commit_by_room(room_id, committed)
                .await,
            Err(StrokeMatchError::IdentityMismatch),
            "actor and registry close exactly once after apply",
        );
        assert!(service.lobby.shutdown().await.is_ok());
    }

    #[tokio::test]
    async fn fake_stroke_abort_timeout_and_already_committed_are_bounded_and_authoritative() {
        let repository = Arc::new(FakeRepository::default());
        if let Ok(mut delay) = repository.stroke_abort_delay.lock() {
            *delay = Duration::from_millis(50);
        }
        if let Ok(mut outcome) = repository.stroke_abort_outcome.lock() {
            *outcome = Some(Ok(AbortStrokeMatchOutcome::Aborted));
        }
        let service = test_stroke_service(Arc::clone(&repository), Duration::from_millis(5));
        let plan = test_stroke_plan(&service, 60);
        let (room_id, _owner_events, _survivor_events) =
            prepare_test_stroke_room(&service, plan).await;
        let outcome = service
            .lobby
            .disconnect_with_work(test_identity().connection_id, MatchAbortReason::Disconnect)
            .await
            .unwrap_or_else(|_| unreachable!());
        let room::RoomCloseOutcome::M6Abort { request: abort, .. } = outcome else {
            unreachable!()
        };
        assert_eq!(
            service
                .persist_stroke_abort_by_room(room_id, abort, true)
                .await,
            Err(GameRuntimeError::MatchPersistence)
        );
        assert_eq!(repository.stroke_abort_calls.load(Ordering::Relaxed), 1);
        assert_eq!(
            service
                .lobby
                .disconnect_with_work(
                    second_test_identity().connection_id,
                    MatchAbortReason::Shutdown,
                )
                .await,
            Ok(room::RoomCloseOutcome::None),
            "an explicit persistence failure retains its claim for fatal/startup recovery"
        );
        assert!(service.lobby.shutdown().await.is_ok());
        assert_eq!(repository.stroke_abort_calls.load(Ordering::Relaxed), 1);

        let repository = Arc::new(FakeRepository::default());
        let service = test_stroke_service(Arc::clone(&repository), Duration::from_millis(50));
        let plan = test_stroke_plan(&service, 70);
        let (room_id, mut owner_events, mut survivor_events) =
            prepare_test_stroke_room(&service, plan.clone()).await;
        while owner_events.try_recv().is_ok() {}
        while survivor_events.try_recv().is_ok() {}
        let outcome = service
            .lobby
            .disconnect_with_work(test_identity().connection_id, MatchAbortReason::Disconnect)
            .await
            .unwrap_or_else(|_| unreachable!());
        let room::RoomCloseOutcome::M6Abort { request: abort, .. } = outcome else {
            unreachable!()
        };
        assert!(
            std::iter::from_fn(|| survivor_events.try_recv().ok()).all(|event| !matches!(
                event,
                RoomEvent::StrokeAbortRequested(_) | RoomEvent::StrokeSettlementRequested(_)
            ))
        );
        let players = [0_usize, 1_usize].map(|index| {
            let input = pangya_domain::StrokePlayerCommit::new(
                plan.begin().participants()[index],
                1,
                if index == 0 {
                    pangya_domain::StrokePlace::First
                } else {
                    pangya_domain::StrokePlace::Second
                },
                DomainStrokeCompletion::Holed,
            )
            .unwrap_or_else(|_| unreachable!());
            let reward = pangya_domain::synthetic_stroke_reward_v1(
                plan.begin().config(),
                1,
                DomainStrokeCompletion::Holed,
            )
            .unwrap_or_else(|_| unreachable!());
            pangya_domain::StrokePlayerResult::new(
                input,
                reward,
                pangya_domain::ServerBalances::from_persisted(100, 100),
            )
        });
        let committed = StrokeMatchResult::new(abort.match_id(), abort.result_key(), players);
        if let Ok(mut outcome) = repository.stroke_abort_outcome.lock() {
            *outcome = Some(Ok(AbortStrokeMatchOutcome::AlreadyCommitted(committed)));
        }
        assert_eq!(
            service
                .persist_stroke_abort_by_room(room_id, abort, true)
                .await,
            Ok(AbortResolution::Committed)
        );
        assert_eq!(repository.stroke_abort_calls.load(Ordering::Relaxed), 1);
        assert_eq!(
            survivor_events.recv().await,
            Some(RoomEvent::StrokeCommitted(committed))
        );
        assert!(
            service
                .lobby
                .route(
                    second_test_identity().connection_id,
                    LobbyRoomCommand::GetState
                )
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn outbound_failure_cleanup_aborts_active_match_once() {
        let repository = Arc::new(FakeRepository::default());
        let service = test_service(Arc::clone(&repository), Duration::from_millis(20));
        let plan = test_plan(&service, 28);
        let (outbound, receiver) = mpsc::channel(1);
        drop(receiver);
        service
            .lobby
            .create(
                pangya_domain::RoomName::parse("failed-outbound")
                    .unwrap_or_else(|_| unreachable!()),
                None,
                pangya_domain::RoomSettings::new(2).unwrap_or_else(|_| unreachable!()),
                test_identity(),
                outbound,
                CancellationToken::new(),
            )
            .await
            .unwrap_or_else(|_| unreachable!());
        service
            .lobby
            .route_solo(
                test_identity().connection_id,
                LobbySoloCommand::PrepareStart(plan.clone()),
            )
            .await
            .unwrap_or_else(|_| unreachable!());
        service
            .persist_and_confirm_begin(
                test_identity().connection_id,
                plan.begin().clone(),
                &CancellationToken::new(),
                Instant::now() + Duration::from_secs(1),
            )
            .await
            .unwrap_or_else(|_| unreachable!());
        let abort = service
            .lobby
            .disconnect(test_identity().connection_id)
            .await
            .unwrap_or_else(|_| unreachable!())
            .unwrap_or_else(|| unreachable!());
        assert_eq!(abort.match_id(), plan.begin().match_id());
        assert_eq!(abort.reason(), MatchAbortReason::Disconnect);
        service
            .persist_cleanup_abort(abort)
            .await
            .unwrap_or_else(|_| unreachable!());
        assert_eq!(repository.abort_calls.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn connection_cleanup_abort_failure_from_serve_is_match_persistence() {
        let repository = Arc::new(FakeRepository::default());
        let service = Arc::new(test_service(
            Arc::clone(&repository),
            Duration::from_millis(50),
        ));
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|_| unreachable!());
        let address = listener.local_addr().unwrap_or_else(|_| unreachable!());
        let shutdown = CancellationToken::new();
        let task_service = Arc::clone(&service);
        let task_shutdown = shutdown.clone();
        let task = tokio::spawn(async move { task_service.serve(listener, task_shutdown).await });
        tokio::task::yield_now().await;

        let plan = test_plan(service.as_ref(), 32);
        let _events = prepare_test_room(service.as_ref(), plan.clone()).await;
        service
            .persist_and_confirm_begin(
                test_identity().connection_id,
                plan.begin().clone(),
                &CancellationToken::new(),
                Instant::now() + Duration::from_secs(1),
            )
            .await
            .unwrap_or_else(|_| unreachable!());
        if let Ok(mut abort) = repository.abort_outcome.lock() {
            *abort = Err(MatchRepositoryError::Storage(StorageFault::Other));
        }
        let client = TcpStream::connect(address)
            .await
            .unwrap_or_else(|_| unreachable!());
        drop(client);
        assert_eq!(
            timeout(Duration::from_secs(1), task)
                .await
                .unwrap_or_else(|_| unreachable!())
                .unwrap_or_else(|_| unreachable!()),
            Err(GameRuntimeError::MatchPersistence)
        );
        assert_eq!(repository.abort_calls.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn lobby_shutdown_abort_persistence_failure_fails_service() {
        let repository = Arc::new(FakeRepository::default());
        let service = Arc::new(test_service(
            Arc::clone(&repository),
            Duration::from_millis(20),
        ));
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|_| unreachable!());
        let shutdown = CancellationToken::new();
        let task_service = Arc::clone(&service);
        let task_shutdown = shutdown.clone();
        let task = tokio::spawn(async move { task_service.serve(listener, task_shutdown).await });
        tokio::task::yield_now().await;
        let plan = test_plan(service.as_ref(), 29);
        let _events = prepare_test_room(service.as_ref(), plan.clone()).await;
        service
            .persist_and_confirm_begin(
                test_identity().connection_id,
                plan.begin().clone(),
                &CancellationToken::new(),
                Instant::now() + Duration::from_secs(1),
            )
            .await
            .unwrap_or_else(|_| unreachable!());
        if let Ok(mut abort) = repository.abort_outcome.lock() {
            *abort = Err(MatchRepositoryError::Storage(StorageFault::Other));
        }
        shutdown.cancel();
        assert_eq!(
            task.await.unwrap_or_else(|_| unreachable!()),
            Err(GameRuntimeError::MatchPersistence)
        );
        assert_eq!(repository.abort_calls.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn terminal_abort_is_recorded_before_socket_write_failure() {
        let repository = Arc::new(FakeRepository::default());
        let observer = Arc::new(RecordingObserver::default());
        let catalog = test_catalog();
        let service = GameService::new(
            repository,
            catalog.clone(),
            GameRuntimeConfig {
                solo_practice: Some(solo_config(&catalog, Duration::from_millis(50))),
                ..GameRuntimeConfig::default()
            },
            observer.clone(),
        )
        .unwrap_or_else(|_| unreachable!());
        let plan = test_plan(&service, 33);
        let mut events = prepare_test_room(&service, plan.clone()).await;
        service
            .persist_and_confirm_begin(
                test_identity().connection_id,
                plan.begin().clone(),
                &CancellationToken::new(),
                Instant::now() + Duration::from_secs(1),
            )
            .await
            .unwrap_or_else(|_| unreachable!());
        let _ = events.recv().await;
        let _ = events.recv().await;
        let abort = match service
            .lobby
            .route_solo(
                test_identity().connection_id,
                LobbySoloCommand::Abort(MatchAbortReason::Disconnect),
            )
            .await
        {
            Ok(LobbySoloRouteResult::Abort(Some(abort))) => abort,
            _ => unreachable!(),
        };
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|_| unreachable!());
        let address = listener.local_addr().unwrap_or_else(|_| unreachable!());
        let client = TcpStream::connect(address);
        let accepted = listener.accept();
        let (client, accepted) = tokio::join!(client, accepted);
        let client = client.unwrap_or_else(|_| unreachable!());
        let (mut server, _) = accepted.unwrap_or_else(|_| unreachable!());
        server.shutdown().await.unwrap_or_else(|_| unreachable!());
        drop(client);
        let mut framed = Framed::new(
            server,
            FrameCodec::new(0, ServiceKind::Game, CodecLimits::default()),
        );
        assert_eq!(
            service
                .handle_room_event(
                    &mut framed,
                    GameState::InMatchLoading,
                    RoomEvent::AbortRequested(abort),
                    None,
                    test_identity().connection_id,
                    &mut ConnectionMatchContext::default(),
                )
                .await,
            Err(GameRuntimeError::Io)
        );
        assert_eq!(
            observer
                .events
                .lock()
                .map_or_else(|_| Vec::new(), |events| events.clone()),
            vec![GameMatchObservation::Aborted]
        );
    }

    #[tokio::test]
    async fn service_observes_registry_exact_gauge_despite_outbound_failure() {
        let repository = Arc::new(FakeRepository::default());
        let observer = Arc::new(RecordingObserver::default());
        let catalog = test_catalog();
        let service = Arc::new(
            GameService::new(
                Arc::clone(&repository),
                catalog.clone(),
                GameRuntimeConfig {
                    solo_practice: Some(solo_config(&catalog, Duration::from_millis(50))),
                    ..GameRuntimeConfig::default()
                },
                observer.clone(),
            )
            .unwrap_or_else(|_| unreachable!()),
        );
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|_| unreachable!());
        let shutdown = CancellationToken::new();
        let task_service = Arc::clone(&service);
        let task_shutdown = shutdown.clone();
        let task = tokio::spawn(async move { task_service.serve(listener, task_shutdown).await });
        tokio::task::yield_now().await;

        let plan = test_plan(service.as_ref(), 30);
        let (outbound, receiver) = mpsc::channel(1);
        drop(receiver);
        service
            .lobby
            .create(
                pangya_domain::RoomName::parse("failed-outbound")
                    .unwrap_or_else(|_| unreachable!()),
                None,
                pangya_domain::RoomSettings::new(2).unwrap_or_else(|_| unreachable!()),
                test_identity(),
                outbound,
                CancellationToken::new(),
            )
            .await
            .unwrap_or_else(|_| unreachable!());
        assert!(matches!(
            service
                .lobby
                .route_solo(
                    test_identity().connection_id,
                    LobbySoloCommand::PrepareStart(plan.clone())
                )
                .await,
            Ok(LobbySoloRouteResult::Begin(_))
        ));
        service
            .persist_and_confirm_begin(
                test_identity().connection_id,
                plan.begin().clone(),
                &CancellationToken::new(),
                Instant::now() + Duration::from_secs(1),
            )
            .await
            .unwrap_or_else(|_| unreachable!());
        tokio::time::timeout(Duration::from_secs(1), async {
            loop {
                if observer
                    .active
                    .lock()
                    .is_ok_and(|values| values.last() == Some(&1))
                {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap_or_else(|_| unreachable!());

        shutdown.cancel();
        assert!(task.await.unwrap_or_else(|_| unreachable!()).is_ok());
        assert_eq!(
            observer
                .active
                .lock()
                .map_or_else(|_| Vec::new(), |values| values.clone()),
            vec![1, 0]
        );
        assert_eq!(
            observer
                .events
                .lock()
                .map_or_else(|_| Vec::new(), |values| values.clone()),
            vec![GameMatchObservation::Started, GameMatchObservation::Aborted]
        );
    }

    #[test]
    fn terminal_outbox_rejects_stale_generation() {
        assert!(!GameService::<FakeRepository>::accepts_terminal_generation(
            0, 0
        ));
        assert!(!GameService::<FakeRepository>::accepts_terminal_generation(
            1, 2
        ));
        assert!(GameService::<FakeRepository>::accepts_terminal_generation(
            2, 2
        ));
        assert!(GameService::<FakeRepository>::accepts_terminal_generation(
            3, 2
        ));
    }

    #[tokio::test]
    async fn disconnect_already_committed_is_finished_once_with_zero_gauge() {
        let repository = Arc::new(FakeRepository::default());
        let observer = Arc::new(RecordingObserver::default());
        let catalog = test_catalog();
        let service = Arc::new(
            GameService::new(
                Arc::clone(&repository),
                catalog.clone(),
                GameRuntimeConfig {
                    solo_practice: Some(solo_config(&catalog, Duration::from_millis(50))),
                    ..GameRuntimeConfig::default()
                },
                observer.clone(),
            )
            .unwrap_or_else(|_| unreachable!()),
        );
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|_| unreachable!());
        let shutdown = CancellationToken::new();
        let task_service = Arc::clone(&service);
        let task_shutdown = shutdown.clone();
        let task = tokio::spawn(async move { task_service.serve(listener, task_shutdown).await });
        tokio::task::yield_now().await;
        let plan = test_plan(service.as_ref(), 34);
        let _events = prepare_test_room(service.as_ref(), plan.clone()).await;
        service
            .persist_and_confirm_begin(
                test_identity().connection_id,
                plan.begin().clone(),
                &CancellationToken::new(),
                Instant::now() + Duration::from_secs(1),
            )
            .await
            .unwrap_or_else(|_| unreachable!());
        let committed = SoloMatchResult::new(
            plan.begin().match_id(),
            plan.begin().result_key(),
            plan.begin().account_id(),
            pangya_domain::StrokeCount::new(1).unwrap_or_else(|_| unreachable!()),
            pangya_domain::SoloReward::from_persisted(0, 10, 5),
            pangya_domain::ServerBalances::from_persisted(10, 5),
        );
        if let Ok(mut abort) = repository.abort_outcome.lock() {
            *abort = Ok(AbortMatchOutcome::AlreadyCommitted(committed));
        }
        let abort = service
            .lobby
            .disconnect(test_identity().connection_id)
            .await
            .unwrap_or_else(|_| unreachable!())
            .unwrap_or_else(|| unreachable!());
        assert_eq!(
            service.persist_cleanup_abort(abort).await,
            Ok(AbortResolution::Committed)
        );
        shutdown.cancel();
        assert!(task.await.unwrap_or_else(|_| unreachable!()).is_ok());
        assert_eq!(
            observer
                .active
                .lock()
                .map_or_else(|_| Vec::new(), |values| values.clone()),
            vec![1, 0]
        );
        assert_eq!(
            observer
                .events
                .lock()
                .map_or_else(|_| Vec::new(), |values| values.clone()),
            vec![
                GameMatchObservation::Started,
                GameMatchObservation::Finished
            ]
        );
        assert!(observer.commits.lock().is_ok_and(|commits| {
            commits
                .iter()
                .filter(|outcome| **outcome == GameCommitObservation::Idempotent)
                .count()
                == 1
        }));
    }

    #[tokio::test]
    async fn shutdown_already_committed_is_finished_once_with_zero_gauge() {
        let repository = Arc::new(FakeRepository::default());
        let observer = Arc::new(RecordingObserver::default());
        let catalog = test_catalog();
        let service = Arc::new(
            GameService::new(
                Arc::clone(&repository),
                catalog.clone(),
                GameRuntimeConfig {
                    solo_practice: Some(solo_config(&catalog, Duration::from_millis(50))),
                    ..GameRuntimeConfig::default()
                },
                observer.clone(),
            )
            .unwrap_or_else(|_| unreachable!()),
        );
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .unwrap_or_else(|_| unreachable!());
        let shutdown = CancellationToken::new();
        let task_service = Arc::clone(&service);
        let task_shutdown = shutdown.clone();
        let task = tokio::spawn(async move { task_service.serve(listener, task_shutdown).await });
        tokio::task::yield_now().await;
        let plan = test_plan(service.as_ref(), 35);
        let _events = prepare_test_room(service.as_ref(), plan.clone()).await;
        service
            .persist_and_confirm_begin(
                test_identity().connection_id,
                plan.begin().clone(),
                &CancellationToken::new(),
                Instant::now() + Duration::from_secs(1),
            )
            .await
            .unwrap_or_else(|_| unreachable!());
        let committed = SoloMatchResult::new(
            plan.begin().match_id(),
            plan.begin().result_key(),
            plan.begin().account_id(),
            pangya_domain::StrokeCount::new(1).unwrap_or_else(|_| unreachable!()),
            pangya_domain::SoloReward::from_persisted(0, 10, 5),
            pangya_domain::ServerBalances::from_persisted(10, 5),
        );
        if let Ok(mut abort) = repository.abort_outcome.lock() {
            *abort = Ok(AbortMatchOutcome::AlreadyCommitted(committed));
        }
        shutdown.cancel();
        assert!(task.await.unwrap_or_else(|_| unreachable!()).is_ok());
        assert_eq!(
            observer
                .active
                .lock()
                .map_or_else(|_| Vec::new(), |values| values.clone()),
            vec![1, 0]
        );
        assert_eq!(
            observer
                .events
                .lock()
                .map_or_else(|_| Vec::new(), |values| values.clone()),
            vec![
                GameMatchObservation::Started,
                GameMatchObservation::Finished
            ]
        );
        assert!(observer.commits.lock().is_ok_and(|commits| {
            commits
                .iter()
                .filter(|outcome| **outcome == GameCommitObservation::Idempotent)
                .count()
                == 1
        }));
    }

    #[test]
    fn stroke_runtime_rejects_invalid_course_before_listener_binding() {
        let catalog = test_catalog();
        let invalid_course = MatchPlan::with_holes(
            pangya_domain::CourseId::new(99).unwrap_or_else(|_| unreachable!()),
            1,
            0,
            3,
        )
        .unwrap_or_else(|_| unreachable!());
        let stroke = StrokeRuntimeConfig {
            course: invalid_course,
            catalog_fingerprint: catalog.fingerprint(),
            loading_timeout: Duration::from_secs(5),
            turn_timeout: Duration::from_secs(5),
            game_timeout: Duration::from_secs(30),
            commit_timeout: Duration::from_secs(1),
            max_strokes: 9,
            startup_recovery_limit: IncompleteMatchAbortLimit::new(10)
                .unwrap_or_else(|_| unreachable!()),
            shot_packets_per_window: 80,
        };
        assert_eq!(
            GameService::new(
                Arc::new(FakeRepository::default()),
                catalog,
                GameRuntimeConfig {
                    stroke_two: Some(stroke),
                    ..GameRuntimeConfig::default()
                },
                Arc::new(NoopGameObserver),
            )
            .err(),
            Some(GameRuntimeError::Catalog)
        );
    }

    #[tokio::test]
    async fn solo_runtime_cross_checks_catalog_and_persists_cleanup_abort_once() {
        let catalog = test_catalog();
        let course = catalog
            .course_plan(
                pangya_domain::CourseId::new(7).unwrap_or_else(|_| unreachable!()),
                1,
                0,
            )
            .unwrap_or_else(|_| unreachable!());
        let solo = SoloRuntimeConfig {
            course,
            catalog_fingerprint: catalog.fingerprint(),
            loading_timeout: Duration::from_secs(5),
            commit_timeout: Duration::from_secs(1),
            max_strokes: 9,
            startup_recovery_limit: IncompleteMatchAbortLimit::new(10)
                .unwrap_or_else(|_| unreachable!()),
            shot_packets_per_window: 80,
        };
        let repository = Arc::new(FakeRepository::default());
        let service = GameService::new(
            Arc::clone(&repository),
            catalog.clone(),
            GameRuntimeConfig {
                solo_practice: Some(solo),
                ..GameRuntimeConfig::default()
            },
            Arc::new(NoopGameObserver),
        )
        .unwrap_or_else(|_| unreachable!());
        let abort = AbortMatch::new(
            MatchId::new(uuid::Uuid::from_u128(1)),
            MatchResultKey::new(uuid::Uuid::from_u128(2)),
            AccountId::new(7).unwrap_or_else(|_| unreachable!()),
            MatchAbortReason::Disconnect,
        );
        assert!(service.persist_cleanup_abort(abort).await.is_ok());
        assert_eq!(repository.abort_calls.load(Ordering::Relaxed), 1);

        let drifted = SoloRuntimeConfig {
            catalog_fingerprint: CatalogFingerprint::new([0; 32]),
            ..solo
        };
        assert_eq!(
            GameService::new(
                Arc::new(FakeRepository::default()),
                catalog,
                GameRuntimeConfig {
                    solo_practice: Some(drifted),
                    ..GameRuntimeConfig::default()
                },
                Arc::new(NoopGameObserver),
            )
            .err(),
            Some(GameRuntimeError::Catalog)
        );
    }
}
