#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

//! Bounded U.S. 852 packet primitives, state registry, and Tokio codec.

mod codec;
mod error;
mod game;
mod gm;
mod login;
mod m4_room;
mod m5_solo;
mod m6_stroke;
mod m7_economy;
mod profile;
mod reader;
mod registry;
mod social;
mod us852_achievement;
mod us852_bootstrap;
mod us852_box;
mod us852_caddie;
mod us852_card;
mod us852_character;
mod us852_club;
mod us852_effects;
mod us852_grand_prix;
mod us852_inventory;
mod us852_locker;
mod us852_mail;
mod us852_match;
mod us852_match_relay;
mod us852_match_statistics;
mod us852_papel;
mod us852_quest;
mod us852_room;
mod us852_sale_shop;
mod us852_scratchy;
mod us852_tiki;
mod us852_tourney;
mod writer;

pub use codec::{CodecLimits, FrameCodec, FrameMetadata, InboundFrame, OutboundFrame};
pub use error::{ErrorClass, PacketDecodeError, PacketEncodeError};
pub use game::{
    ChannelJoined, CharacterBootstrap, CharacterInfo, EquipmentInfo, GAME_INVENTORY_SEGMENT_ITEMS,
    GameAuth, InventoryBootstrap, InventorySegment, MAX_CLIENT_EXCEPTION_BYTES,
    MAX_GAME_HANDOVER_BYTES, PlayerInfo, RETAIL_ACCEPTED_MATCH_OPCODES,
    RETAIL_ACCEPTED_SESSION_OPCODES, RETAIL_C2S_FIRST_SHOT_READY, RETAIL_EXPLICIT_SOCIAL_REFUSALS,
    RETAIL_LOGIN_BONUS_CLAIM_OPCODE, RETAIL_RECENT_PLAYER_BYTES, RETAIL_RECENT_PLAYERS,
    RetailChannelJoinNotice, RetailChannelJoined, RetailClientException, RetailFirstShotReady,
    RetailLoginBonusClaimRequest, RetailLoginBonusClaimResponse, RetailLoginBonusItemGrant,
    RetailLoginBonusRequest, RetailLoginBonusStatus, RetailMessageServerList,
    RetailMessageServerListRequest, RetailNewSessionKey, RetailNewSessionKeyRequest,
    RetailPlayerHistory, RetailPlayerHistoryEntries, RetailPlayerHistoryRequest,
    RetailRecentPlayerSlot, RetailSelectChannel, RetailServerEntry, RetailServerList,
    RetailServerListRequest, RetailServerTime, RetailServerTimeRequest, RetailSubServerConnect,
    RetailSubServerEntry, SelectChannel, is_retail_accepted_match_opcode,
    is_retail_accepted_session_opcode, is_retail_explicit_social_refusal, synthetic_game_hello,
    us852_game_hello,
};
pub use gm::{
    GM_COMMAND, GM_DESTROY_ROOM, GM_DISCONNECT_USER, GM_ENTER_ROOM, GM_IDENTITY, GM_NOTICE,
    GmRequest, GmRequestError, GmSubcommand, authorize_gm_request, decode_gm_request,
};
pub use login::{
    ChatMacros, CheckNickname, EmptyMessageServerList, GameServerEntry, GameServerList, GhostLogin,
    LOGIN_ERROR_ALREADY_LOGGED_IN, LOGIN_ERROR_DUPLICATE_CONNECTION,
    LOGIN_ERROR_INVALID_CREDENTIALS, LOGIN_ERROR_INVALID_RECONNECT_TOKEN,
    LOGIN_STATUS_SET_CHARACTER, LOGIN_STATUS_SET_NICKNAME, LoginKey, LoginRequest, LoginResult,
    LoginSuccess, MAX_LOGIN_SERVER_CHANNELS, MessageServerEntry,
    MessageServerList as LoginMessageServerList, NICKNAME_CHECK_BAD_WORD,
    NICKNAME_CHECK_DATABASE_ERROR, NICKNAME_CHECK_IN_USE, NICKNAME_CHECK_INVALID,
    NICKNAME_CHECK_NOT_ENOUGH_COOKIE, NICKNAME_CHECK_SAME_NICKNAME, NICKNAME_CHECK_SUCCESS,
    NicknameCheckResult, ReconnectRequest, SelectCharacter, SelectServer, ServerChannelEntry,
    SessionKey, SetNickname, us852_login_hello,
};
pub use m4_room::{
    MAX_ROOM_MEMBERS, MAX_ROOM_SUMMARIES, RoomChatEvent, RoomChatRequest, RoomCommand,
    RoomCommandResult, RoomCommandResultResponse, RoomCreateRequest, RoomJoinRequest,
    RoomKickRequest, RoomLeaveRequest, RoomListRequest, RoomListResponse, RoomMembershipEvent,
    RoomMembershipKind, RoomReadyRequest, RoomSettingsRequest, RoomStateRequest, RoomStateResponse,
    SYNTHETIC_M4_C2S_CHAT, SYNTHETIC_M4_C2S_CREATE, SYNTHETIC_M4_C2S_JOIN, SYNTHETIC_M4_C2S_KICK,
    SYNTHETIC_M4_C2S_LEAVE, SYNTHETIC_M4_C2S_LIST, SYNTHETIC_M4_C2S_READY,
    SYNTHETIC_M4_C2S_SETTINGS, SYNTHETIC_M4_C2S_STATE, SYNTHETIC_M4_S2C_CHAT,
    SYNTHETIC_M4_S2C_COMMAND_RESULT, SYNTHETIC_M4_S2C_LIST, SYNTHETIC_M4_S2C_MEMBERSHIP_EVENT,
    SYNTHETIC_M4_S2C_STATE, synthetic_m4_registry,
};
pub use m5_solo::{
    BalanceUpdate, FinishHole, HoleResult, Lie, LoadingComplete, MatchAbortReason, MatchAborted,
    MatchPhase, MatchStarted, SYNTHETIC_M5_C2S_FINISH_HOLE, SYNTHETIC_M5_C2S_LOADING_COMPLETE,
    SYNTHETIC_M5_C2S_SHOT_ACTION, SYNTHETIC_M5_C2S_SHOT_RESULT, SYNTHETIC_M5_C2S_START_SOLO,
    SYNTHETIC_M5_S2C_BALANCE_UPDATE, SYNTHETIC_M5_S2C_COMMAND_RESULT, SYNTHETIC_M5_S2C_HOLE_RESULT,
    SYNTHETIC_M5_S2C_MATCH_ABORTED, SYNTHETIC_M5_S2C_MATCH_PHASE, SYNTHETIC_M5_S2C_MATCH_STARTED,
    SYNTHETIC_M5_S2C_SHOT_ACTION_RELAY, SYNTHETIC_M5_S2C_SHOT_RESULT_RELAY, ShotAction,
    ShotActionRelay, ShotResult, ShotResultRelay, SoloCommand, SoloCommandOutcome,
    SoloCommandResult, SoloPhase, StartSolo, Weather, Wind, synthetic_m5_registry,
};
pub use m6_stroke::{
    SYNTHETIC_M6_C2S_GIVE_UP, SYNTHETIC_M6_C2S_LOADING_COMPLETE, SYNTHETIC_M6_C2S_SHOT_ACTION,
    SYNTHETIC_M6_C2S_SHOT_RESULT, SYNTHETIC_M6_C2S_START_STROKE_TWO, SYNTHETIC_M6_S2C_ACTION_RELAY,
    SYNTHETIC_M6_S2C_BALANCE_UPDATE, SYNTHETIC_M6_S2C_COMMAND_RESULT,
    SYNTHETIC_M6_S2C_MATCH_ABORTED, SYNTHETIC_M6_S2C_MATCH_STARTED, SYNTHETIC_M6_S2C_PHASE,
    SYNTHETIC_M6_S2C_RESULT_RELAY, SYNTHETIC_M6_S2C_STANDINGS, SYNTHETIC_M6_S2C_TURN_STARTED,
    StartStrokeTwo, StrokeAbortReason, StrokeActionRelay, StrokeBalanceUpdate, StrokeCommand,
    StrokeCommandOutcome, StrokeCommandResult, StrokeCompletion, StrokeGiveUp,
    StrokeLoadingComplete, StrokeMatchAborted, StrokeMatchStarted, StrokePhase, StrokePhaseKind,
    StrokeResultRelay, StrokeShotAction, StrokeShotResult, StrokeStandingEntry, StrokeStandings,
    StrokeTurnStarted, synthetic_m6_registry,
};
pub use m7_economy::{
    ConsumeOneRequest, EconomyCommand, EconomyCommandResult, EconomyItemKind, EconomyOutcome,
    EquipRequest, EquipmentChanged, InventoryChanged, MAX_PURCHASE_QUANTITY, MAX_SHOP_PAGE_ENTRIES,
    PurchaseCommitted, PurchaseRequestPacket, RepairCommitted, RepairRequest,
    SYNTHETIC_M7_C2S_CONSUME, SYNTHETIC_M7_C2S_EQUIP, SYNTHETIC_M7_C2S_PURCHASE,
    SYNTHETIC_M7_C2S_REPAIR, SYNTHETIC_M7_C2S_SHOP_PAGE, SYNTHETIC_M7_S2C_COMMAND_RESULT,
    SYNTHETIC_M7_S2C_EQUIPMENT_CHANGED, SYNTHETIC_M7_S2C_INVENTORY_CHANGED,
    SYNTHETIC_M7_S2C_PURCHASE_COMMITTED, SYNTHETIC_M7_S2C_REPAIR_COMMITTED,
    SYNTHETIC_M7_S2C_SHOP_PAGE, ShopOffer, ShopPage, ShopPageRequest, synthetic_m7_registry,
};
pub use profile::{
    ClientVersion, CompatibilityProfile, ConnectionState, Direction, ProfileError, Region,
    ServiceKind,
};
pub use reader::PacketReader;
pub use registry::{PacketRegistry, RegistryKey, RegistryLookup};
pub use social::{
    GameChat, GameChatResponse, LoungeAction, LoungeActionResponse, LoungeEnterRequest,
    LoungeEnterResponse, MacroUpdate, MessageServerList, MessageServerListRequest, NoteSend,
    TypingIndicator, TypingIndicatorResponse, USER_STATUS_NICKNAME_BYTES, USER_STATUS_NT_ID_BYTES,
    USER_STATUS_USERNAME_BYTES, UserCharacterInfoResponse, UserCourseRecordsInfoResponse,
    UserEquipmentInfoResponse, UserGrandPrixTrophiesInfoResponse, UserGuildInfoResponse,
    UserInfoRequest, UserInfoResponse, UserNameInfoResponse, UserRelatedInfoResponse,
    UserSpecialTrophiesInfoResponse, UserStatisticsInfoResponse, UserStatusRequest,
    UserStatusResponse, UserTrophiesInfoResponse, Whisper, WhisperRefusalResponse, WhisperResponse,
};
pub use us852_achievement::{
    RETAIL_ACHIEVEMENT_GROUPS_PER_PACKET, RETAIL_ACHIEVEMENT_PROGRESS_PER_PACKET,
    RETAIL_COUNTERS_PER_PACKET, RetailAchievementGroup, RetailAchievementList,
    RetailAchievementProgress, RetailAchievementProgressList, RetailAchievementStatus,
    RetailAchievementStatusRequest, RetailAchievementStatusResult, RetailAchievementUpdate,
    RetailClearedObjective, RetailCounter, RetailCounterList, RetailObjectiveProgress,
    RetailObjectivesCleared,
};
pub use us852_bootstrap::{
    CHANNEL_NAME_BYTES, CHARACTER_AUX_PARTS, CHARACTER_BLOCK_BYTES, CHARACTER_CARDS,
    CHARACTER_PARTS, CHARACTER_ROSTER_CHUNK_ENTRIES, CHARACTER_STATS, EQUIPPED_ITEM_SLOTS,
    HISTORY_COURSES, HISTORY_SEASONS, HandoverControl, HandoverRejection, HandoverReply,
    IFF_CONTAINER_CHUNK_ENTRIES, IffContainerChunk, IffContainerKind, MAX_BOOTSTRAP_STRING_BYTES,
    MAX_SERVER_CHANNELS, PLAYER_STATISTICS_BYTES, PLAYER_TROPHIES_BYTES,
    RETAIL_INVENTORY_ENTRY_BYTES, RETAIL_MASCOT_INFO_BYTES, RETAIL_RENTAL_FLAG, RETAIL_TIMED_FLAG,
    RetailCaddie, RetailChannel, RetailCharacter, RetailClubSetState, RetailCourseStatistics,
    RetailEquipment, RetailGameAuth, RetailInventoryClass, RetailInventoryItem, RetailLevelUp,
    RetailMascotInfo, RetailMascotList, RetailPangBalance, RetailPlayerData, RetailPlayerIdentity,
    RetailPlayerStatistics, RetailPlayerStatisticsReport, RetailPointBalance, RetailYards,
    STATISTICS_COURSE_SLOTS, ServerChannelList, US852_SERVER_VERSION, packed_system_time,
};
pub use us852_box::{
    RetailBoxBalances, RetailBoxOpen, RetailBoxOpened, RetailBoxSpent, RetailBoxSpentItems,
};
pub use us852_caddie::{
    MAX_RETAIL_MAGIC_BOX_INGREDIENTS, RETAIL_MAGIC_BOX_ADD_FAILED, RETAIL_MAGIC_BOX_ALREADY_OWNED,
    RETAIL_MAGIC_BOX_EMPTY_BOX, RETAIL_MAGIC_BOX_EMPTY_SET, RETAIL_MAGIC_BOX_FAILED,
    RETAIL_MAGIC_BOX_INACTIVE, RETAIL_MAGIC_BOX_INGREDIENTS, RETAIL_MAGIC_BOX_LEVEL,
    RETAIL_MAGIC_BOX_NO_RECIPE, RETAIL_MAGIC_BOX_OUT_OF_DATE, RETAIL_MAGIC_BOX_TOO_MANY,
    RETAIL_MAGIC_BOX_UNKNOWN_RESULT, RETAIL_MAGIC_BOX_WRONG_INGREDIENT, RetailCaddieHolidayNotice,
    RetailCaddieHolidayPaid, RetailCaddieHolidayPay, RetailMagicBoxExchange,
    RetailMagicBoxIngredient, RetailMagicBoxResult,
};
pub use us852_card::{
    MAX_RETAIL_CARD_ENTRIES, RETAIL_SPECIAL_CARD_FAILED, RETAIL_SPECIAL_CARD_NOT_OWNED,
    RETAIL_SPECIAL_CARD_NOT_SPECIAL, RETAIL_SPECIAL_CARD_UNKNOWN,
    RETAIL_SPECIAL_CARD_UNKNOWN_EFFECT, RETAIL_SPECIAL_CARD_ZERO, RetailCard, RetailCardExchange,
    RetailCardExchangeRarity, RetailCardExchangeResult, RetailCardInventory, RetailCardItemChange,
    RetailCardItemsUpdate, RetailCardMarker, RetailCardPackOpen, RetailCardPackOpened,
    RetailCardPatcherEquip, RetailCardPatcherEquipResult, RetailCardRemove, RetailCardRemoveResult,
    RetailCardSlotRequest, RetailCardSlotUpdate, RetailEquippedCard, RetailEquippedCards,
    RetailExperienceUpdate, RetailSpecialCardUse, RetailSpecialCardUseResult,
};
pub use us852_character::{
    RETAIL_CHARACTER_STAT_OK, RETAIL_CHARACTER_STAT_REQUEST_BYTES, RETAIL_MASTERY_CARD_FAILED,
    RETAIL_MASTERY_EXPAND_FAILED, RETAIL_MASTERY_EXPAND_NO_TABLE, RetailCharacterMasteryCardApply,
    RetailCharacterMasteryCardApplyResult, RetailCharacterMasteryExpand,
    RetailCharacterMasteryExpandResult, RetailCharacterStatAction, RetailCharacterStatDowngrade,
    RetailCharacterStatRequest, RetailCharacterStatResult, RetailCharacterStatUpgrade,
    RetailCharacterStatusUpdate, downgrade_status, upgrade_status,
};
pub use us852_club::{
    RetailClubItemEntry, RetailClubItemsUpdate, RetailClubSetResetResult, RetailClubStatRequest,
    RetailClubStatResult, RetailClubWorkshopStatus, RetailMasteryTransferResult,
    RetailRecoveryResult, RetailWorkshopItemUse, RetailWorkshopLevelDrawn, RetailWorkshopLevelKept,
    RetailWorkshopLevelUndone, RetailWorkshopLevelUp, RetailWorkshopRankUp, RetailWorkshopRanked,
    RetailWorkshopTransfer, RetailWorkshopTransformDeclined, RetailWorkshopTransformOffer,
    RetailWorkshopTransformed, rank_refusal, tool_refusal, workshop_refusal,
};
pub use us852_effects::{
    RETAIL_JP_RING_ACTIVATIONS, RETAIL_PAWS_ACTIVATE, RETAIL_RING_ACTIVATE,
    RETAIL_RING_SET_ACTIVATE, RetailCutInActivate, RetailCutInActivated, RetailEarcuffActivate,
    RetailEarcuffActivated, RetailGloveActivate, RetailGloveActivated, RetailPawsActivated,
    RetailRingActivate, RetailRingActivated, RetailRingSetActivate, RetailRingSetActivated,
    RetailWingActivate, RetailWingActivated, effect_refusal,
};
pub use us852_grand_prix::{
    GRAND_PRIX_ROOM_REFUSED, MAX_GRAND_PRIX_TROPHIES, RETAIL_GRAND_PRIX_ENTER_LOBBY,
    RETAIL_GRAND_PRIX_LEAVE_LOBBY, RETAIL_GRAND_PRIX_LEAVE_ROOM, RetailGrandPrixBotHole,
    RetailGrandPrixBots, RetailGrandPrixClearUpdated, RetailGrandPrixEnterRoom,
    RetailGrandPrixLobbyJoined, RetailGrandPrixLobbyLeft, RetailGrandPrixPodium,
    RetailGrandPrixPodiumEntry, RetailGrandPrixRoomLeft, RetailGrandPrixRoomRefused,
    RetailGrandPrixTrophy, RetailGrandPrixTrophyList, RetailGrandPrixTrophyWon,
    grand_prix_average_score,
};
pub use us852_inventory::{
    RETAIL_ITEM_BUFF_BYTES, RETAIL_ITEM_BUFF_DEPLETED, RETAIL_ITEM_BUFF_NO_ITEM,
    RETAIL_ITEM_BUFF_NO_TABLE, RETAIL_ITEM_BUFF_NOT_AN_ITEM, RETAIL_ITEM_BUFF_NOT_OWNED,
    RETAIL_ITEM_BUFF_REMOVE_FAILED, RETAIL_ITEM_BUFF_SYSTEM, RetailCometRefill,
    RetailCometRefillRefusal, RetailItemBuff, RetailItemBuffList, RetailItemBuffRefusal,
    RetailItemBuffStarted, RetailItemBuffUse, RetailItemDiscard, RetailItemDiscardResult,
    RetailRentalAction, RetailRentalDelete, RetailRentalExtend, RetailRentalRequest,
    RetailRentalResult,
};
pub use us852_locker::{
    LOCKER_ITEM_BYTES, LOCKER_MAX_ITEMS_PER_MOVE, LOCKER_PASSWORD_MAX, LOCKER_TRADE_ITEM_BYTES,
    RetailLockerCombinationAttempt, RetailLockerCombinationResponse, RetailLockerDeposit,
    RetailLockerDepositAccepted, RetailLockerDeposited, RetailLockerEntryMode,
    RetailLockerEntryModeResult, RetailLockerInventoryChange, RetailLockerInventoryRequest,
    RetailLockerInventoryResponse, RetailLockerItem, RetailLockerPage, RetailLockerPageRequest,
    RetailLockerPang, RetailLockerPangMove, RetailLockerPangMoved, RetailLockerPangRequest,
    RetailLockerPasswordChange, RetailLockerPasswordChanged, RetailLockerPasswordCreate,
    RetailLockerPasswordCreated, RetailLockerTradeItem, RetailLockerWithdraw,
    RetailLockerWithdrawn,
};
pub use us852_mail::{
    MAX_RETAIL_MAIL_DELETES, MAX_RETAIL_MAIL_MESSAGE_BYTES, MAX_RETAIL_MAIL_SEND_ITEMS,
    RETAIL_MAIL_ITEM_BYTES, RETAIL_MAIL_RECORD_BYTES, RetailItemStatusChange,
    RetailItemStatusUpdate, RetailMailClaimRequest, RetailMailClaimResult, RetailMailDeleteRequest,
    RetailMailItem, RetailMailRead, RetailMailReadRequest, RetailMailRecord, RetailMailSendItem,
    RetailMailSendRequest, RetailMailSendResult, RetailMailbox, RetailMailboxAfterDelete,
    RetailMailboxPage, RetailMailboxRequest, RetailUnreadMail,
};
pub use us852_match::{
    MAX_MATCH_HOLES, MAX_MATCH_STANDINGS, RATE_TABLE_BYTES, RETAIL_STANDING_BYTES,
    RetailActiveBooster, RetailAimRotate, RetailCourseTreasurePoints, RetailFinishHole, RetailHole,
    RetailHoleWeather, RetailHoleWind, RetailLoadProgress, RetailMascotSeed, RetailMatchFinish,
    RetailMatchInfo, RetailMatchOpen, RetailMatchOpenAck, RetailMatchPlayer, RetailMatchStart,
    RetailPangRate, RetailPlayerStartHole, RetailPracticeShotSync, RetailPracticeShotSyncRequest,
    RetailRateTable, RetailRoomTrophy, RetailShotCommitRelay, RetailShotSync, RetailStanding,
    RetailTeamHoleFinish, RetailTeamMatchDecided, RetailTeamMatchFinish, RetailTeamStanding,
    RetailTourneyElapsed, RetailTreasureDraw, RetailTreasureDrawn, RetailTreasurePoints,
    RetailTreasureWinnings, RetailTreasureWon, RetailTurnEnd, RetailTurnStart, RetailWeather,
    SHOT_DISPLAY_CLEAR_BONUS, SHOT_DISPLAY_HOLED,
};
pub use us852_match_relay::{
    RETAIL_MAX_CLUB_INDEX, RetailAimRotateRequest, RetailClubChangeAnnounce,
    RetailClubChangeRequest, RetailCometReliefAnnounce, RetailCometReliefRequest,
    RetailContinueAloneAnswer, RetailContinueAloneOffer, RetailHoleInfo, RetailItemUseAnnounce,
    RetailItemUseRequest, RetailPauseAnnounce, RetailPauseRequest, RetailPlayerLeftNotice,
    RetailPlayerQuitGame, RetailShotArrowSequence, RetailShotCommit, RetailShotFlags,
    RetailShotMeterInput, RetailShotPowerAnnounce, RetailShotPowerRequest, RetailShotSyncReport,
};
pub use us852_match_statistics::RetailMatchStatisticsReport;
pub use us852_papel::{
    RetailBigPapelPlay, RetailBigPapelPlayed, RetailPapelBall, RetailPapelDraw, RetailPapelPlay,
    RetailPapelPlayed, RetailPapelUnlimited,
};
pub use us852_quest::{
    MAX_RETAIL_QUEST_IDS, RetailAcceptedQuest, RetailQuestAccept, RetailQuestAccepted,
    RetailQuestAction, RetailQuestDismiss, RetailQuestIds, RetailQuestIdsResult,
    RetailQuestObjective, RetailQuestStatus, RetailQuestSubmit, RetailStatusChange,
    RetailStatusUpdate,
};
pub use us852_room::{
    MAX_RETAIL_GIFT_MESSAGE_BYTES, MAX_RETAIL_PURCHASE_ITEMS, MAX_RETAIL_ROOM_SETTING_CHANGES,
    MAX_ROOM_PLAYERS, MAX_ROOMS_PER_LIST, RETAIL_CONSUMABLE_SLOTS, RETAIL_TICKET_REPORT_TYPE_ID,
    ROOM_NAME_BYTES, ROOM_PLAYER_IDENTITY_BYTES, ROOM_PLAYER_RECORD_BYTES, ROOM_RECORD_BYTES,
    RetailCookieBalanceRequest, RetailDailyQuestDelta, RetailDailyQuestRequest,
    RetailDailyQuestState, RetailEquipmentAnnounce, RetailEquipmentAnnounceRefused,
    RetailEquipmentRequested, RetailEquipmentSlot, RetailEquipmentUpdate, RetailEquipmentUpdated,
    RetailGiftPurchaseRequest, RetailGiftPurchaseResponse, RetailHoleProgression,
    RetailInventorySlotAssign, RetailLobbyEquipmentUpdate, RetailMascotMessageResult,
    RetailMascotMessageUpdate, RetailMultiplayerJoined, RetailMultiplayerLeft, RetailMyRoomEnter,
    RetailMyRoomEntered, RetailMyRoomFurniture, RetailMyRoomInventoryRequest, RetailMyRoomLayout,
    RetailPangSpent, RetailPlayerInfo, RetailPracticeStart, RetailPurchaseItem,
    RetailPurchaseRequest, RetailPurchaseResponse, RetailRareShopOpen, RetailRareShopOpened,
    RetailRoom, RetailRoomCensus, RetailRoomCreate, RetailRoomEquipmentUpdate,
    RetailRoomEquipmentUpdatePacket, RetailRoomInformationRequest, RetailRoomInformationResponse,
    RetailRoomInformationUser, RetailRoomInvite, RetailRoomInviteInfo,
    RetailRoomInviteInfoResponse, RetailRoomInviteNotification, RetailRoomInviteResponse,
    RetailRoomJoin, RetailRoomJoinResult, RetailRoomKick, RetailRoomLeave, RetailRoomList,
    RetailRoomPlayer, RetailRoomResync, RetailRoomSettingChange, RetailRoomSettingsUpdate,
    RetailRoomState, RetailRoomStatus, RetailRoomType, RetailShopJoin, RetailShopJoined,
    RetailSlotAssignItem, RetailTeam, RetailTeamChange, RetailTeamChangeAnnounce, RetailTeamChat,
    RetailTeamChatMessage, RetailUccUploadKeyRefusal, RoomCensusKind, RoomJoinRejection,
    RoomListKind, RoomPlayerFlags,
};
pub use us852_sale_shop::{
    RetailSaleShopBuy, RetailSaleShopCancelEdit, RetailSaleShopClose, RetailSaleShopClosed,
    RetailSaleShopContents, RetailSaleShopEarnings, RetailSaleShopEarningsRequest,
    RetailSaleShopEditCancelled, RetailSaleShopEditOpened, RetailSaleShopItem, RetailSaleShopLeave,
    RetailSaleShopLeft, RetailSaleShopName, RetailSaleShopOpenEdit, RetailSaleShopOwner,
    RetailSaleShopRename, RetailSaleShopRenamed, RetailSaleShopSold, RetailSaleShopStock,
    RetailSaleShopStockList, RetailSaleShopStocked, RetailSaleShopTransfer,
    RetailSaleShopTransferBody, RetailSaleShopView, RetailSaleShopViewed, RetailSaleShopVisits,
    RetailSaleShopVisitsRequest, SALE_SHOP_ITEM_BYTES, SALE_SHOP_MAX_ITEMS, SALE_SHOP_NAME_MAX,
};
pub use us852_scratchy::{
    RetailScratchyOpen, RetailScratchyOpened, RetailScratchyPlay, RetailScratchyPlayed,
    RetailScratchyPrize, RetailScratchySerial, RetailScratchySerialRefused,
    SCRATCHY_SERIAL_REFUSED,
};
pub use us852_tiki::{
    LEGACY_TIKI_REFUSED, MAX_LEGACY_TIKI_LINES, RETAIL_LEGACY_TIKI_OPEN, RETAIL_LEGACY_TIKI_POINTS,
    RetailLegacyTikiBought, RetailLegacyTikiHandedIn, RetailLegacyTikiOpened,
    RetailLegacyTikiPoints, RetailTikiBuy, RetailTikiBuyLine, RetailTikiHandIn,
    RetailTikiHandInLine, RetailTikiRecycle, RetailTikiRecycleLine, RetailTikiRecycled,
    TIKI_RECYCLE_REFUSED,
};
pub use us852_tourney::{
    RETAIL_SHOT_END_LOCATION_BYTES, RETAIL_TOURNEY_MEDALS, RETAIL_TOURNEY_NO_TEAM,
    RetailShotEndAnnounce, RetailShotEndLocation, RetailTourneyFinishNotice, RetailTourneyOutcome,
    RetailTourneyPlacard, RetailTourneyPlayerState, RetailTourneyProgress, RetailTourneyWinnings,
    ShotEndFields,
};
pub use writer::PacketWriter;

/// Explicit storage for fields whose meaning is not established.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnknownBytes<const N: usize>(pub [u8; N]);

/// Decodes one typed packet payload.
pub trait DecodePacket: Sized {
    /// Wire opcode.
    const OPCODE: u16;
    /// Decode using a selected compatibility profile.
    ///
    /// # Errors
    /// Returns a contextual error for malformed or unsupported fields.
    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError>;
}

/// Encodes one typed packet payload.
pub trait EncodePacket {
    /// Wire opcode.
    const OPCODE: u16;
    /// Encode using a selected compatibility profile.
    ///
    /// # Errors
    /// Returns an error when a value cannot fit its wire representation.
    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError>;
}

/// Encodes a typed packet body without its opcode.
///
/// This is the safe composition boundary used by the runtime before the bounded
/// transport encoder adds the opcode, compression, and encryption.
///
/// # Errors
/// Returns the packet model's checked encoding error.
pub fn encode_packet_payload<T: EncodePacket>(
    packet: &T,
    profile: &CompatibilityProfile,
) -> Result<zeroize::Zeroizing<Vec<u8>>, PacketEncodeError> {
    let mut writer = PacketWriter::new();
    packet.encode(&mut writer, profile)?;
    Ok(zeroize::Zeroizing::new(writer.into_inner()))
}

/// Decodes a typed packet body using redacted contextual errors.
///
/// # Errors
/// Returns a checked packet decoding error. Packet implementations decide
/// whether an unknown tail is part of their provisional layout.
pub fn decode_packet_payload<T: DecodePacket>(
    payload: &[u8],
    profile: &CompatibilityProfile,
    service: ServiceKind,
) -> Result<T, PacketDecodeError> {
    let mut reader =
        PacketReader::new(payload, Direction::ClientToServer, service, Some(T::OPCODE));
    T::decode(&mut reader, profile)
}
