//! Runtime-neutral room rules wrapped by one bounded Tokio owner task.

use std::{
    num::NonZeroUsize,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use pangya_domain::{
    AbortMatch, AbortStrokeMatch, AccountId, BeginSoloMatch, BeginStrokeMatch, CharacterId,
    ChatText, CommitSoloHole, CommitStrokeMatch, MAX_STROKE_PLAYERS, MIN_STROKE_PLAYERS,
    MarkSoloInGame, MarkStrokeInGame, MatchAbortReason, MatchId, MatchResultKey, MemberCard,
    MemberSnapshot, Nickname, PlayerConnectionId, RoomError, RoomId, RoomName, RoomPassword,
    RoomSettings, RoomSnapshot, RoomSummary, SoloMatchResult, StrokeMatchResult, StrokeSeats,
};
use pangya_protocol::{
    LoadingComplete, RetailTourneyProgress, ShotAction, ShotResult, StrokeLoadingComplete,
    StrokeShotAction, StrokeShotResult,
};
use rand::{RngCore as _, rngs::OsRng};
use sha2::{Digest as _, Sha256};
use subtle::ConstantTimeEq as _;
use tokio::{
    sync::{mpsc, oneshot},
    time::{Instant, sleep_until, timeout},
};
use tokio_util::sync::CancellationToken;

use crate::{
    match_state::{
        RelayDisposition, SoloMatchError, SoloMatchPhase, SoloMatchState, SoloStartPlan,
    },
    sale_shop::{
        self, SaleShopAnnouncement, SaleShopCommand, SaleShopReply, SaleShops, ShopActor,
        ShopMember,
    },
    stroke_state::{
        BallPosition, StrokeDeadline, StrokeDeadlineOutcome, StrokeHoleOutOutcome,
        StrokeLoadingOutcome, StrokeMatchError, StrokeMatchPhase, StrokeMatchState,
        StrokeRelayOutcome, StrokeStartPlan,
    },
    team_match,
    tourney::{
        self, Tourney, TourneyCommand, TourneyEvent, TourneyReply, TourneySetup, TourneyStanding,
    },
};

/// The participant a stroke phase is waiting on, if any.
const fn active_participant(phase: StrokeMatchPhase) -> Option<PlayerConnectionId> {
    match phase {
        StrokeMatchPhase::AwaitAction { active, .. }
        | StrokeMatchPhase::AwaitResult { active, .. } => Some(active),
        _ => None,
    }
}

/// Identity established by the connection/authentication boundary.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RoomIdentity {
    /// Process-local connection identity.
    pub connection_id: PlayerConnectionId,
    /// Durable authenticated account identity.
    pub account_id: AccountId,
    /// Server-side capability loaded from the account row.
    pub game_master: bool,
    /// Validated display nickname.
    pub nickname: Nickname,
    /// The account's selected character, so a room roster can render it.
    pub character_id: Option<CharacterId>,
    /// That character's catalog id, which is what the client resolves the model by.
    pub character_iff_id: Option<u32>,
    /// What the rest of the room sees of this player, including in a match roster.
    pub card: MemberCard,
}

/// The largest client-authored in-match payload this server will relay.
pub const MAX_RETAIL_RELAY_BYTES: usize = 256;

/// A client-authored in-match frame relayed to the participants without interpretation.
///
/// The client computes trajectory and ball state, so these carry its own bytes. This server's
/// authority is the stroke count and turn arbitration around them, never their content.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RetailMatchRelay {
    /// The committed shot, announced to the participants.
    Shot(Vec<u8>),
    /// Post-shot ball state, echoed to the participants.
    Sync(Vec<u8>),
    /// Validated aim rotation (`0x0013` → `0x0056`), as `f32` bits.
    Aim(u32),
    /// Validated power-shot level (`0x0015` → `0x0058`).
    Power(u8),
    /// Validated club index (`0x0016` → `0x0059`).
    Club(u8),
    /// An owned, equipped, already-debited consumable (`0x0017` → `0x005a`).
    ItemUse {
        /// Consumable type id.
        item_type_id: u32,
        /// Per-use seed carried in the announcement's middle word.
        seed: u32,
    },
    /// Pause (`true`) or resume (`false`) (`0x0030` → `0x008b`). The actor freezes the match
    /// clocks and only relays a transition it accepted.
    Pause(bool),
    /// A validated equipment effect activation (issue #25), named by the player's account uid.
    Effect(RetailEquipmentEffect),
    /// Validated comet relief position (`0x0019` → `0x0060`), as `f32` bits.
    CometRelief([u32; 3]),
}

/// One equipment effect activation, announced to every participant (SuperSS-Dev
/// `VersusBase::requestActive*`, `Game Server/GAME/versus_base.cpp:2742-2975`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetailEquipmentEffect {
    /// A worn wing part (`0x0138` → `0x0203`).
    Wing {
        /// Account uid.
        uid: u32,
        /// Part catalog id.
        type_id: u32,
    },
    /// A cut-in the player wears or owns (`0x00E5` → `0x018D`); each receiver reads its layers
    /// from `CutinInfomation.iff`.
    CutIn {
        /// Cut-in catalog id.
        type_id: u32,
    },
    /// Paws (`0x015C` → `0x0236`).
    Paws {
        /// Account uid.
        uid: u32,
    },
    /// A worn ring (`0x015D` → `0x0237`).
    Ring {
        /// Account uid.
        uid: u32,
        /// Ring catalog id.
        type_id: u32,
        /// Which effect.
        effect: u8,
    },
    /// A terrain effect from worn rings, parts or a mascot (`0x0181` → `0x0266`).
    RingSet {
        /// Account uid.
        uid: u32,
        /// Which effect.
        effect: u32,
        /// The two items' catalog ids.
        rings: [u32; 2],
        /// Effect option.
        option: u32,
    },
    /// A worn glove part or ring (`0x0180` → `0x0265`).
    Glove {
        /// Account uid.
        uid: u32,
        /// Part catalog id.
        type_id: u32,
    },
    /// A worn earcuff or the equipped dragon mascot turned the wind (`0x0171` → `0x024C`).
    Earcuff {
        /// Account uid.
        uid: u32,
        /// Part or mascot catalog id.
        type_id: u32,
        /// Which way.
        angle: u8,
        /// The new wind angle, as `f32` bits.
        x_point_angle: u32,
    },
}

impl RetailMatchRelay {
    /// The relayed client bytes; empty for decoded actions.
    #[must_use]
    pub fn body(&self) -> &[u8] {
        match self {
            Self::Shot(body) | Self::Sync(body) => body,
            Self::Aim(_)
            | Self::Power(_)
            | Self::Club(_)
            | Self::ItemUse { .. }
            | Self::Pause(_)
            | Self::Effect(_)
            | Self::CometRelief(_) => &[],
        }
    }

    /// Whether the payload is within the relay bound.
    #[must_use]
    pub fn is_bounded(&self) -> bool {
        self.body().len() <= MAX_RETAIL_RELAY_BYTES
    }
}

/// Bounded event delivered to a room member.
#[derive(Clone, Debug, PartialEq)]
pub enum RoomEvent {
    /// Membership/settings/ready state changed.
    Snapshot(RoomSnapshot),
    /// A validated retail equipment change is broadcast to every room member.
    EquipmentAnnounce(pangya_protocol::RetailEquipmentAnnounce),
    /// Accepted owner settings edit, including the retail status announcement.
    SettingsChanged(RoomSnapshot),
    /// Direct invitation for an authenticated channel connection.
    Invite {
        /// Server/channel identity.
        channel_id: u8,
        /// Room number.
        room_id: RoomId,
        /// Inviter account.
        inviter_id: AccountId,
        /// Inviter display name.
        inviter_nickname: Vec<u8>,
        /// Invited account.
        invitee_id: AccountId,
    },
    /// GM-updated weather/wind is broadcast to every member of this room.
    Atmosphere {
        /// Optional weather value.
        weather: Option<u8>,
        /// Optional `(strength, direction)` wind value.
        wind: Option<(u8, u8)>,
    },
    /// A validated chat message was broadcast.
    Chat {
        /// Authoritative sender projection.
        from: MemberSnapshot,
        /// Validated text.
        text: ChatText,
    },
    /// Every other participant left; this one is asked whether to play on alone (server
    /// `0x0092`, SuperSS `Game Server/GAME/versus_base.cpp:3452-3462`).
    StrokeContinueOffer,
    /// This connection let its turn run out and was forfeited; it is dropped, as SuperSS drops a
    /// stalled versus player's socket (`Game Server/GAME/versus_base.cpp:907-973`).
    TurnTimedOut,
    /// A sale shop opened, closed, finished editing or was renamed (issue #14).
    SaleShop(SaleShopAnnouncement),
    /// Tournament progress (issue #24).
    Tourney(TourneyEvent),
    /// A sale, as one member hears it (issue #14).
    SaleShopNotice(crate::sale_shop::SaleShopNotice),
    /// The owner removed this connection.
    Kicked {
        /// Authoritative owner projection.
        by: MemberSnapshot,
    },
    /// A teammate's team chat (server `0x00B0`).
    TeamChat {
        /// Sender's nickname.
        nickname: Vec<u8>,
        /// Message, as the sender's client wrote it.
        message: Vec<u8>,
    },
    /// A member changed teams in a team-capable room.
    TeamChanged {
        /// Member whose team changed.
        connection_id: PlayerConnectionId,
        /// New team, reference values 0 red or 1 blue.
        team: u8,
    },
    /// A persisted checked solo plan was confirmed and loading started.
    SoloStarted(SoloStartPlan),
    /// Authoritative solo phase changed for an exact match.
    SoloPhase {
        /// Durable match identity.
        match_id: MatchId,
        /// Authoritative phase projection.
        phase: SoloMatchPhase,
    },
    /// Validated action relayed with authoritative connection identity.
    SoloActionRelay {
        /// Sole authoritative sender.
        from: PlayerConnectionId,
        /// Validated action.
        action: ShotAction,
    },
    /// Validated result relayed with authoritative connection identity.
    SoloResultRelay {
        /// Sole authoritative sender.
        from: PlayerConnectionId,
        /// Validated result.
        result: ShotResult,
    },
    /// A durable idempotent abort must be applied without reward.
    AbortRequested(AbortMatch),
    /// Trusted persisted result committed and the room returned to open.
    SoloCommitted(SoloMatchResult),
    /// Persisted checked stroke plan confirmed for both captured participants.
    StrokeStarted(StrokeStartPlan),
    /// The versus room's shared Treasure Hunter meter after a finished hole (`0x0132`).
    TreasurePoints(u32),
    /// Authoritative stroke phase changed.
    StrokePhase {
        /// Durable match identity.
        match_id: MatchId,
        /// Pure authoritative phase.
        phase: StrokeMatchPhase,
    },
    /// A new turn started; broadcast identically to both participants.
    StrokeTurn(StrokeMatchPhase),
    /// Newly accepted validated stroke action.
    StrokeActionRelay {
        /// Captured sender connection.
        from: PlayerConnectionId,
        /// Validated protocol value.
        action: StrokeShotAction,
    },
    /// Newly accepted validated stroke result.
    StrokeResultRelay {
        /// Captured sender connection.
        from: PlayerConnectionId,
        /// Validated protocol value.
        result: StrokeShotResult,
    },
    /// One participant's hole-loading progress, for everyone else's loading bar.
    RetailLoadProgress {
        /// Captured sender connection.
        from: PlayerConnectionId,
        /// How far along the client says it is.
        progress: u8,
    },
    /// A participant's own in-match frame, relayed unchanged to the captured roster.
    RetailRelay {
        /// Captured sender connection.
        from: PlayerConnectionId,
        /// The client's payload and what it is.
        relay: RetailMatchRelay,
    },
    /// Exactly one connected coordinator must persist this aggregate settlement.
    StrokeSettlementRequested(CommitStrokeMatch),
    /// Exactly one connected coordinator must persist this no-reward abort.
    StrokeAbortRequested(AbortStrokeMatch),
    /// Trusted persisted aggregate committed and room returned open.
    StrokeCommitted(StrokeMatchResult),
    /// Terminal settlement carrying its connection-generation fence. This remains in the same
    /// ordered outbox as every ordinary event, unlike the removed side mailbox.
    StrokeCommittedWithGeneration {
        /// Durable settlement result.
        result: StrokeMatchResult,
        /// Connection generation fence used to reject stale replay.
        generation: u64,
    },
    /// Exact durable stroke abort was acknowledged.
    StrokeAborted(AbortStrokeMatch),
    /// A participant left the match in progress; the others are told who.
    MatchParticipantLeft {
        /// The departed participant.
        from: PlayerConnectionId,
        /// Their display nickname.
        nickname: String,
    },
    /// A departure completed the loading barrier; the receiving participant persists the
    /// durable in-game transition exactly as its own loading frame would have.
    StrokeInGameRequested(MarkStrokeInGame),
    /// The room shut down.
    Closed,
}

/// Hard bounds for one room actor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RoomActorLimits {
    normal_capacity: NonZeroUsize,
    control_capacity: NonZeroUsize,
    control_timeout: Duration,
}

impl RoomActorLimits {
    /// Creates actor queue bounds. Nonzero types make unbounded/zero queues unrepresentable.
    #[must_use]
    pub const fn new(
        normal_capacity: NonZeroUsize,
        control_capacity: NonZeroUsize,
        control_timeout: Duration,
    ) -> Self {
        Self {
            normal_capacity,
            control_capacity,
            control_timeout,
        }
    }

    /// Returns whether allocation and timeout bounds are suitable for production composition.
    #[must_use]
    pub const fn is_valid(self) -> bool {
        self.normal_capacity.get() <= 65_536
            && self.control_capacity.get() <= 65_536
            && !self.control_timeout.is_zero()
            && self.control_timeout.as_secs() <= 300
    }
}

impl Default for RoomActorLimits {
    fn default() -> Self {
        Self::new(
            NonZeroUsize::new(64).unwrap_or(NonZeroUsize::MIN),
            NonZeroUsize::new(16).unwrap_or(NonZeroUsize::MIN),
            Duration::from_secs(2),
        )
    }
}

#[derive(Clone, Debug)]
pub(crate) enum RoomActorEvent {
    Summary(RoomSummary),
    Closed(RoomId),
}

#[derive(Clone)]
struct PasswordDigest {
    salt: [u8; 32],
    digest: [u8; 32],
}

impl PasswordDigest {
    fn new(password: &RoomPassword) -> Self {
        let mut salt = [0_u8; 32];
        OsRng.fill_bytes(&mut salt);
        Self {
            salt,
            digest: digest_password(&salt, password.expose_bytes()),
        }
    }

    fn verifies(&self, password: Option<&RoomPassword>) -> bool {
        password.is_some_and(|password| {
            let candidate = digest_password(&self.salt, password.expose_bytes());
            bool::from(self.digest.ct_eq(&candidate))
        })
    }
}

fn digest_password(salt: &[u8; 32], password: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(salt);
    hasher.update(password);
    hasher.finalize().into()
}

/// One committed stroke settlement addressed to exactly one live session.
///
/// This is deliberately separate from the ordinary room-event queue: terminal delivery must not
/// be displaced by relays or room projections. `generation` rejects a late delivery from an older
/// card, while the match/result pair is the durable settlement idempotency key.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct TerminalDelivery {
    pub(crate) result: StrokeMatchResult,
    pub(crate) generation: u64,
}

/// Per-session bounded outbound queue with one slot reserved for terminal settlement.
#[derive(Clone)]
pub enum RoomOutbound {
    /// Compatibility sender used by runtime-neutral unit tests and non-network callers.
    Legacy(mpsc::Sender<RoomEvent>),
    /// Production session outbox. Its underlying queue has one extra slot, while the mutex
    /// enforces that ordinary events leave that slot available for terminal settlement.
    Ordered {
        /// Shared queue sender serialized with ordinary-capacity checks.
        sender: Arc<Mutex<mpsc::Sender<RoomEvent>>>,
        /// Retained terminal payload for this session. It remains available after the queue marker
        /// is consumed until the socket write acknowledges the exact generation.
        terminal_payload: Arc<Mutex<Option<(StrokeMatchResult, u64)>>>,
        /// Generation of the terminal marker currently in the ordered queue, if any.
        terminal_queued_generation: Arc<AtomicU64>,
        /// Whether the reserved persistence-control marker is currently queued.
        persistence_queued: Arc<AtomicBool>,
        /// Priority control channel used for settlement persistence requests.
        persistence_sender: mpsc::UnboundedSender<RoomEvent>,
        /// Receiver moved into the owning game connection's event loop.
        persistence_receiver: Arc<Mutex<Option<mpsc::UnboundedReceiver<RoomEvent>>>>,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum OrdinarySendResult {
    Sent,
    Backpressured { terminal_pending: bool },
    Closed,
}

impl From<mpsc::Sender<RoomEvent>> for RoomOutbound {
    fn from(sender: mpsc::Sender<RoomEvent>) -> Self {
        Self::Legacy(sender)
    }
}

pub(crate) type TerminalOutboxSender = RoomOutbound;

impl RoomOutbound {
    /// Creates an outbox whose ordinary capacity is `capacity` plus one reserved terminal slot.
    pub fn ordered(capacity: usize) -> (Self, mpsc::Receiver<RoomEvent>) {
        // Terminal settlement has one reserved slot; persistence uses a priority control channel
        // so ordinary room traffic cannot delay the commit request.
        let (sender, receiver) = mpsc::channel(capacity.saturating_add(1));
        let (persistence_sender, persistence_receiver) = mpsc::unbounded_channel();
        (
            Self::Ordered {
                sender: Arc::new(Mutex::new(sender)),
                terminal_payload: Arc::new(Mutex::new(None)),
                terminal_queued_generation: Arc::new(AtomicU64::new(0)),
                persistence_queued: Arc::new(AtomicBool::new(false)),
                persistence_sender,
                persistence_receiver: Arc::new(Mutex::new(Some(persistence_receiver))),
            },
            receiver,
        )
    }

    fn try_send_ordinary(&self, event: RoomEvent) -> OrdinarySendResult {
        match self {
            Self::Legacy(sender) => match sender.try_send(event) {
                Ok(()) => OrdinarySendResult::Sent,
                Err(mpsc::error::TrySendError::Full(_)) => OrdinarySendResult::Backpressured {
                    terminal_pending: false,
                },
                Err(mpsc::error::TrySendError::Closed(_)) => OrdinarySendResult::Closed,
            },
            Self::Ordered {
                sender,
                terminal_payload,
                ..
            } => {
                let Ok(sender) = sender.lock() else {
                    return OrdinarySendResult::Closed;
                };
                // The final queue slot is reserved exclusively for terminal settlement. Holding
                // this lock while reading the retained payload makes the backpressure decision
                // atomic with terminal enqueue.
                let terminal_pending = terminal_payload
                    .lock()
                    .is_ok_and(|payload| payload.is_some());
                if sender.capacity() <= 1 {
                    return OrdinarySendResult::Backpressured { terminal_pending };
                }
                match sender.try_send(event) {
                    Ok(()) => OrdinarySendResult::Sent,
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        OrdinarySendResult::Backpressured { terminal_pending }
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => OrdinarySendResult::Closed,
                }
            }
        }
    }

    pub(crate) fn try_send(&self, event: RoomEvent) -> bool {
        matches!(self.try_send_ordinary(event), OrdinarySendResult::Sent)
    }

    /// Takes this session's priority persistence receiver for its game connection.
    pub(crate) fn take_persistence_receiver(&self) -> Option<mpsc::UnboundedReceiver<RoomEvent>> {
        match self {
            Self::Legacy(_) => None,
            Self::Ordered {
                persistence_receiver,
                ..
            } => persistence_receiver.lock().ok()?.take(),
        }
    }

    /// Enqueues the persistence coordinator marker on the priority control channel. This is
    /// deliberately non-blocking: ordinary room traffic cannot delay the one event that commits
    /// the match.
    pub(crate) fn try_send_persistence(&self, event: RoomEvent) -> bool {
        let Self::Ordered {
            persistence_sender,
            persistence_queued,
            ..
        } = self
        else {
            return self.try_send(event);
        };
        if persistence_queued.swap(true, Ordering::AcqRel) {
            return true;
        }
        if persistence_sender.send(event).is_err() {
            persistence_queued.store(false, Ordering::Release);
            return false;
        }
        true
    }

    /// Marks the persistence marker consumed without acknowledging the durable operation.
    pub(crate) fn begin_persistence_delivery(&self) {
        if let Self::Ordered {
            persistence_queued, ..
        } = self
        {
            persistence_queued.store(false, Ordering::Release);
        }
    }

    pub(crate) fn terminal_pending_generation(&self) -> Option<u64> {
        match self {
            Self::Legacy(_) => None,
            Self::Ordered {
                terminal_payload, ..
            } => terminal_payload
                .lock()
                .ok()
                .and_then(|payload| payload.map(|(_, generation)| generation)),
        }
    }

    #[cfg(test)]
    pub(crate) fn terminal_pending_delivery(&self) -> bool {
        self.terminal_pending_generation().is_some()
    }

    /// A successful socket write acknowledges only the generation that produced it. A stale
    /// connection event can therefore never clear a newer pending terminal delivery.
    pub(crate) fn acknowledge_terminal_delivery(&self, generation: u64) {
        if let Self::Ordered {
            terminal_payload,
            terminal_queued_generation,
            ..
        } = self
        {
            let Ok(mut payload) = terminal_payload.lock() else {
                return;
            };
            if payload.is_some_and(|(_, current)| current == generation) {
                *payload = None;
                terminal_queued_generation.store(0, Ordering::Release);
            }
        }
    }

    /// Marks the exact terminal queue marker as consumed by the session writer. The payload stays
    /// retained until `acknowledge_terminal_delivery` confirms that both socket frames completed.
    pub(crate) fn begin_terminal_delivery(&self, generation: u64) {
        if let Self::Ordered {
            terminal_queued_generation,
            ..
        } = self
        {
            let _ = terminal_queued_generation.compare_exchange(
                generation,
                0,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
    }

    async fn send_terminal(
        &self,
        cancellation: &CancellationToken,
        delivery: TerminalDelivery,
    ) -> bool {
        let event = match self {
            Self::Legacy(_) => RoomEvent::StrokeCommitted(delivery.result),
            Self::Ordered {
                terminal_payload,
                terminal_queued_generation,
                ..
            } => {
                let Ok(mut payload) = terminal_payload.lock() else {
                    return false;
                };
                if payload.is_some_and(|(_, current)| current == delivery.generation)
                    && terminal_queued_generation.load(Ordering::Acquire) == delivery.generation
                {
                    return true;
                }
                *payload = Some((delivery.result, delivery.generation));
                terminal_queued_generation.store(delivery.generation, Ordering::Release);
                drop(payload);
                RoomEvent::StrokeCommittedWithGeneration {
                    result: delivery.result,
                    generation: delivery.generation,
                }
            }
        };
        loop {
            if cancellation.is_cancelled() {
                if let Self::Ordered {
                    terminal_queued_generation,
                    ..
                } = self
                {
                    let _ = terminal_queued_generation.compare_exchange(
                        delivery.generation,
                        0,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    );
                }
                return false;
            }
            let sent = match self {
                Self::Legacy(sender) => match sender.try_send(event.clone()) {
                    Ok(()) => return true,
                    Err(mpsc::error::TrySendError::Closed(_)) => return false,
                    Err(mpsc::error::TrySendError::Full(_)) => false,
                },
                Self::Ordered {
                    sender,
                    terminal_payload,
                    terminal_queued_generation,
                    ..
                } => {
                    let Ok(sender) = sender.lock() else {
                        return false;
                    };
                    match sender.try_send(event.clone()) {
                        Ok(()) => return true,
                        Err(mpsc::error::TrySendError::Closed(_))
                        | Err(mpsc::error::TrySendError::Full(_)) => {
                            terminal_queued_generation.store(0, Ordering::Release);
                            if sender.is_closed() {
                                if let Ok(mut payload) = terminal_payload.lock()
                                    && payload
                                        .is_some_and(|(_, current)| current == delivery.generation)
                                {
                                    *payload = None;
                                }
                                return false;
                            }
                            false
                        }
                    }
                }
            };
            debug_assert!(!sent);
            tokio::select! {
                biased;
                () = cancellation.cancelled() => return false,
                () = tokio::task::yield_now() => {}
            }
        }
    }
}

struct Member {
    identity: RoomIdentity,
    owner: bool,
    ready: bool,
    team: u8,
    joined_order: u64,
    outbound: RoomOutbound,
    cancellation: CancellationToken,
}

impl Member {
    fn snapshot(&self) -> MemberSnapshot {
        MemberSnapshot::new(
            self.identity.connection_id,
            self.identity.account_id,
            self.identity.nickname.display().to_owned(),
            self.owner,
            self.ready,
            self.identity.character_id,
            self.identity.character_iff_id,
        )
        .with_team(self.team)
        .with_card(self.identity.card.clone())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum MatchDeadlineKind {
    SoloLoading,
    StrokeLoading,
    StrokeTurn(u64),
    StrokeGame(u64),
    GrandPrixCountdown,
}

#[derive(Clone, Copy, Debug)]
struct ScheduledDeadline {
    at: Instant,
    kind: MatchDeadlineKind,
}

// A settlement carries the whole roster with each player's retail-v1 evidence. These values
// are built once per match end and stay `Copy` across the room, lobby and connection tasks;
// boxing them would only trade that for an allocation.
#[expect(
    clippy::large_enum_variant,
    reason = "one settlement per match end; kept Copy across actor boundaries"
)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PendingStrokePersistence {
    Abort(AbortStrokeMatch),
    Settlement(CommitStrokeMatch),
}

impl PendingStrokePersistence {
    fn outcome(self, room_id: RoomId) -> RoomCloseOutcome {
        match self {
            Self::Abort(request) => RoomCloseOutcome::M6Abort { room_id, request },
            Self::Settlement(request) => RoomCloseOutcome::M6Settlement { room_id, request },
        }
    }

    fn event(self) -> RoomEvent {
        match self {
            Self::Abort(request) => RoomEvent::StrokeAbortRequested(request),
            Self::Settlement(request) => RoomEvent::StrokeSettlementRequested(request),
        }
    }
}

#[derive(Default)]
struct DeadlineScheduler {
    solo_loading: Option<Instant>,
    stroke_loading: Option<Instant>,
    stroke_turn: Option<(Instant, u64)>,
    stroke_game: Option<(Instant, u64)>,
    /// When a participant paused the stroke match; its turn and game clocks are frozen while set.
    stroke_paused_at: Option<Instant>,
    /// Pauses accepted in the current stroke match.
    stroke_pauses: u8,
    /// A scheduled Grand Prix: the next countdown notice and the start.
    grand_prix: Option<(Instant, Instant)>,
}

/// Pauses one stroke match accepts. SuperSS refuses a fourth (`m_count_pause++ >= 3`,
/// `Game Server/GAME/versus_base.cpp:3105`).
const MAX_STROKE_PAUSES: u8 = 3;

/// How long a due Grand Prix start waits before it is asked for again
/// (`room_grand_prix.cpp:645-650`).
const GRAND_PRIX_START_RETRY: Duration = Duration::from_secs(10);

impl DeadlineScheduler {
    /// Freezes the stroke clocks. Refused when already paused or out of pauses, as SuperSS
    /// refuses a pause whose timer is not running (`versus_base.cpp:3098-3106`).
    fn pause_stroke(&mut self, now: Instant) -> bool {
        if self.stroke_paused_at.is_some() || self.stroke_pauses >= MAX_STROKE_PAUSES {
            return false;
        }
        self.stroke_pauses += 1;
        self.stroke_paused_at = Some(now);
        true
    }

    /// Resumes the stroke clocks, shifting both deadlines by the time spent paused. Refused when
    /// not paused (`versus_base.cpp:3074-3078`).
    fn resume_stroke(&mut self, now: Instant) -> bool {
        let Some(paused_at) = self.stroke_paused_at.take() else {
            return false;
        };
        let paused_for = now.saturating_duration_since(paused_at);
        if let Some((at, generation)) = self.stroke_turn {
            self.stroke_turn = Some((at + paused_for, generation));
        }
        if let Some((at, generation)) = self.stroke_game {
            self.stroke_game = Some((at + paused_for, generation));
        }
        true
    }

    fn next(&self) -> Option<ScheduledDeadline> {
        let paused = self.stroke_paused_at.is_some();
        let candidates = [
            self.solo_loading.map(|at| ScheduledDeadline {
                at,
                kind: MatchDeadlineKind::SoloLoading,
            }),
            self.stroke_loading.map(|at| ScheduledDeadline {
                at,
                kind: MatchDeadlineKind::StrokeLoading,
            }),
            // The whole-game cap wins an exact tie with a turn cap.
            self.stroke_game
                .filter(|_| !paused)
                .map(|(at, generation)| ScheduledDeadline {
                    at,
                    kind: MatchDeadlineKind::StrokeGame(generation),
                }),
            self.stroke_turn
                .filter(|_| !paused)
                .map(|(at, generation)| ScheduledDeadline {
                    at,
                    kind: MatchDeadlineKind::StrokeTurn(generation),
                }),
            self.grand_prix.map(|(at, _)| ScheduledDeadline {
                at,
                kind: MatchDeadlineKind::GrandPrixCountdown,
            }),
        ];
        candidates
            .into_iter()
            .flatten()
            .min_by_key(|deadline| deadline.at)
    }

    fn clear_kind(&mut self, kind: MatchDeadlineKind) {
        match kind {
            MatchDeadlineKind::SoloLoading => self.solo_loading = None,
            MatchDeadlineKind::StrokeLoading => self.stroke_loading = None,
            MatchDeadlineKind::StrokeTurn(generation) => {
                if self
                    .stroke_turn
                    .is_some_and(|(_, current)| current == generation)
                {
                    self.stroke_turn = None;
                }
            }
            MatchDeadlineKind::StrokeGame(generation) => {
                if self
                    .stroke_game
                    .is_some_and(|(_, current)| current == generation)
                {
                    self.stroke_game = None;
                }
            }
            // The countdown handler sets its own next notice.
            MatchDeadlineKind::GrandPrixCountdown => {}
        }
    }

    fn clear_solo(&mut self) {
        self.solo_loading = None;
    }
    fn clear_stroke(&mut self) {
        self.stroke_loading = None;
        self.stroke_turn = None;
        self.stroke_game = None;
        self.stroke_paused_at = None;
        self.stroke_pauses = 0;
    }
}

struct RoomState {
    id: RoomId,
    name: RoomName,
    password: Option<PasswordDigest>,
    settings: RoomSettings,
    /// Current GM-selected room weather, if any.
    weather: Option<u8>,
    /// Current GM-selected room wind, if any.
    wind: Option<(u8, u8)>,
    members: Vec<Member>,
    next_join_order: u64,
    solo: SoloMatchState,
    stroke: StrokeMatchState,
    pending_stroke_persistence: Option<PendingStrokePersistence>,
    /// Connection currently owning the queued persistence event, if any.
    stroke_persistence_recipient: Option<PlayerConnectionId>,
    stroke_persistence_event_delivered: bool,
    stroke_persistence_control_delivered: bool,
    /// The durable terminal result retained until every surviving captured member has been
    /// offered it. A coordinator may disconnect after the repository commit but before the room
    /// actor applies the result; replaying that idempotent commit must not duplicate the terminal
    /// wire event for members that already received it.
    stroke_terminal: Option<StrokeTerminal>,
    /// The versus match's shared Treasure Hunter meter.
    stroke_treasure: crate::treasure::SharedTreasure,
    deadlines: DeadlineScheduler,
    /// Player sale shops (issue #14), kept in memory as SuperSS does.
    sale_shops: SaleShops,
    /// The running tournament, each player's card included (issue #24).
    tourney: Option<Tourney>,
}

#[derive(Clone, Copy)]
struct StrokeTerminal {
    result: StrokeMatchResult,
    roster: StrokeSeats<PlayerConnectionId>,
    generation: u64,
    delivered: [bool; MAX_STROKE_PLAYERS],
}

impl RoomState {
    fn new(
        id: RoomId,
        name: RoomName,
        password: Option<RoomPassword>,
        settings: RoomSettings,
        owner: RoomIdentity,
        outbound: impl Into<RoomOutbound>,
        cancellation: CancellationToken,
    ) -> Self {
        let outbound = outbound.into();
        Self {
            id,
            name,
            password: password.as_ref().map(PasswordDigest::new),
            settings,
            weather: None,
            wind: None,
            members: vec![Member {
                identity: owner,
                owner: true,
                ready: false,
                team: 0,
                joined_order: 0,
                outbound,
                cancellation,
            }],
            next_join_order: 1,
            solo: SoloMatchState::new(),
            stroke: StrokeMatchState::new(),
            pending_stroke_persistence: None,
            stroke_persistence_recipient: None,
            stroke_persistence_event_delivered: false,
            stroke_persistence_control_delivered: false,
            stroke_terminal: None,
            stroke_treasure: crate::treasure::SharedTreasure::default(),
            deadlines: DeadlineScheduler::default(),
            sale_shops: SaleShops::default(),
            tourney: None,
        }
    }

    fn deliver(&self, member: &Member, event: RoomEvent) -> bool {
        if member.cancellation.is_cancelled() {
            return false;
        }
        match member.outbound.try_send_ordinary(event) {
            OrdinarySendResult::Sent => true,
            OrdinarySendResult::Backpressured {
                terminal_pending: true,
            } => {
                // A terminal frame already occupies (or is publishing into) the reserved slot.
                // Keep this session alive until its socket ACK clears that generation.
                false
            }
            OrdinarySendResult::Backpressured {
                terminal_pending: false,
            } if self.pending_stroke_persistence.is_some() => {
                // Retain captured members while persistence is pending; terminal delivery may
                // still fail over or wait for the reserved slot.
                false
            }
            OrdinarySendResult::Backpressured {
                terminal_pending: false,
            }
            | OrdinarySendResult::Closed => {
                member.cancellation.cancel();
                false
            }
        }
    }

    fn member_index(&self, connection_id: PlayerConnectionId) -> Option<usize> {
        self.members
            .iter()
            .position(|member| member.identity.connection_id == connection_id)
    }

    fn match_active(&self) -> bool {
        self.solo.is_active() || self.stroke.is_active() || self.tourney.is_some()
    }

    fn summary(&self) -> RoomSummary {
        let owner_nickname = self
            .members
            .iter()
            .find(|member| member.owner)
            .map_or_else(String::new, |member| {
                member.identity.nickname.display().to_owned()
            });
        RoomSummary::new(
            self.id,
            self.name.clone(),
            owner_nickname,
            u8::try_from(self.members.len()).unwrap_or(u8::MAX),
            self.settings.max_members(),
            self.password.is_some(),
            self.settings.profile(),
        )
        .with_in_game(self.match_active())
    }

    fn snapshot(&self) -> RoomSnapshot {
        RoomSnapshot::new(
            self.summary(),
            self.members
                .iter()
                .map(|member| {
                    member
                        .snapshot()
                        .with_sale_shop(self.sale_shops.sign(member.identity.connection_id))
                })
                .collect(),
        )
    }

    /// Applies one sale shop request (issue #14) and tells the whole room what changed.
    fn sale_shop(
        &mut self,
        caller: PlayerConnectionId,
        command: SaleShopCommand,
    ) -> Result<SaleShopReply, RoomError> {
        let index = self.member_index(caller).ok_or(RoomError::NotMember)?;
        let uid = |member: &Member| u32::try_from(member.identity.account_id.get()).unwrap_or(0);
        let actor = ShopActor {
            connection_id: caller,
            uid: uid(&self.members[index]),
            nickname: self.members[index].identity.nickname.display().to_owned(),
        };
        let members: Vec<ShopMember<'_>> = self
            .members
            .iter()
            .map(|member| ShopMember {
                connection_id: member.identity.connection_id,
                uid: uid(member),
                nickname: member.identity.nickname.display(),
            })
            .collect();
        let lounge = self.settings.profile().mode == sale_shop::LOUNGE_MODE;
        let capacity = self.settings.max_members();
        let mut shops = std::mem::take(&mut self.sale_shops);
        let (reply, announcement, notices) =
            shops.apply_with_notices(&actor, command, lounge, capacity, &members);
        drop(members);
        self.sale_shops = shops;
        if let Some(announcement) = announcement {
            for member in &self.members {
                let _delivered = self.deliver(member, RoomEvent::SaleShop(announcement.clone()));
            }
        }
        for (to, notice) in notices {
            if let Some(member) = self
                .member_index(to)
                .and_then(|index| self.members.get(index))
            {
                let _delivered = self.deliver(member, RoomEvent::SaleShopNotice(notice));
            }
        }
        Ok(reply)
    }

    #[cfg(test)]
    fn join(
        &mut self,
        identity: RoomIdentity,
        password: Option<&RoomPassword>,
        outbound: impl Into<RoomOutbound>,
    ) -> Result<RoomSnapshot, RoomError> {
        self.join_with_cancellation(identity, password, outbound, CancellationToken::new())
    }

    fn join_with_cancellation(
        &mut self,
        identity: RoomIdentity,
        password: Option<&RoomPassword>,
        outbound: impl Into<RoomOutbound>,
        cancellation: CancellationToken,
    ) -> Result<RoomSnapshot, RoomError> {
        self.join_inner(identity, password, outbound.into(), cancellation)
    }

    fn join_inner(
        &mut self,
        identity: RoomIdentity,
        password: Option<&RoomPassword>,
        outbound: RoomOutbound,
        cancellation: CancellationToken,
    ) -> Result<RoomSnapshot, RoomError> {
        if self.match_active() {
            return Err(RoomError::MatchActive);
        }
        if self.member_index(identity.connection_id).is_some() {
            return Err(RoomError::AlreadyMember);
        }
        if self.members.len() >= usize::from(self.settings.max_members()) {
            return Err(RoomError::Full);
        }
        if self
            .password
            .as_ref()
            .is_some_and(|digest| !digest.verifies(password))
        {
            return Err(RoomError::InvalidPassword);
        }
        let team = if team_match::is_team_mode(self.settings.profile().mode) {
            let teams: Vec<u8> = self.members.iter().map(|member| member.team).collect();
            team_match::joining_team(&teams).ok_or(RoomError::Full)?
        } else {
            0
        };
        let joined_order = self.next_join_order;
        self.next_join_order = self.next_join_order.saturating_add(1);
        self.members.push(Member {
            identity,
            owner: false,
            ready: false,
            team,
            joined_order,
            outbound,
            cancellation,
        });
        Ok(self.snapshot())
    }

    fn remove(
        &mut self,
        connection_id: PlayerConnectionId,
    ) -> Result<Option<RoomSnapshot>, RoomError> {
        let index = self
            .member_index(connection_id)
            .ok_or(RoomError::NotMember)?;
        let removed_owner = self.members[index].owner;
        self.members.remove(index);
        self.sale_shops.remove_member(connection_id);
        if self.members.is_empty() {
            return Ok(None);
        }
        if removed_owner {
            let next_owner = self
                .members
                .iter()
                .enumerate()
                .min_by_key(|(_, member)| (member.joined_order, member.identity.connection_id))
                .map(|(index, _)| index);
            if let Some(index) = next_owner {
                self.members[index].owner = true;
            }
            // An artifact is the master's own item, paid for with the master's mana at the
            // end of the game (SuperSS-Dev `GAME/game.cpp:1597-1620`). A new master does not
            // inherit it. A Grand Prix room's "artifact" is the event's rule and stays.
            let profile = self.settings.profile();
            if profile.grand_prix.is_none() && profile.artifact_id != 0 {
                self.settings = self.settings.with_profile(pangya_domain::RoomProfile {
                    artifact_id: 0,
                    ..profile
                });
            }
        }
        Ok(Some(self.snapshot()))
    }

    fn update_settings(
        &mut self,
        caller: PlayerConnectionId,
        settings: RoomSettings,
    ) -> Result<RoomSnapshot, RoomError> {
        self.update_room(caller, settings, None, None)
    }

    fn update_room(
        &mut self,
        caller: PlayerConnectionId,
        settings: RoomSettings,
        name: Option<RoomName>,
        password: Option<Option<RoomPassword>>,
    ) -> Result<RoomSnapshot, RoomError> {
        if self.match_active() {
            return Err(RoomError::MatchActive);
        }
        let caller = self.member_index(caller).ok_or(RoomError::NotMember)?;
        if !self.members[caller].owner {
            return Err(RoomError::NotOwner);
        }
        if usize::from(settings.max_members()) < self.members.len() {
            return Err(RoomError::CapacityBelowOccupancy);
        }
        self.settings = settings;
        if let Some(name) = name {
            self.name = name;
        }
        if let Some(password) = password {
            self.password = password.as_ref().map(PasswordDigest::new);
        }
        Ok(self.snapshot())
    }

    fn update_member_projection(
        &mut self,
        caller: PlayerConnectionId,
        card: MemberCard,
        character_id: Option<CharacterId>,
        character_iff_id: Option<u32>,
    ) -> Result<RoomSnapshot, RoomError> {
        let member = self.member_index(caller).ok_or(RoomError::NotMember)?;
        self.members[member].identity.card = card;
        self.members[member].identity.character_id = character_id;
        self.members[member].identity.character_iff_id = character_iff_id;
        Ok(self.snapshot())
    }

    fn change_team(
        &mut self,
        caller: PlayerConnectionId,
        team: u8,
    ) -> Result<RoomSnapshot, RoomError> {
        if self.match_active() {
            return Err(RoomError::MatchActive);
        }
        if team > 1 {
            return Err(RoomError::InvalidTeam);
        }
        let index = self.member_index(caller).ok_or(RoomError::NotMember)?;
        if team_match::is_team_mode(self.settings.profile().mode) {
            let others: Vec<u8> = self
                .members
                .iter()
                .enumerate()
                .filter(|(other, _)| *other != index)
                .map(|(_, member)| member.team)
                .collect();
            if !team_match::may_change_to(&others, team) {
                // A full team leaves the request unanswered, as SuperSS-Dev answers no refusal.
                return Ok(self.snapshot());
            }
        }
        self.members[index].team = team;
        for member in &self.members {
            let _delivered = self.deliver(
                member,
                RoomEvent::TeamChanged {
                    connection_id: caller,
                    team,
                },
            );
        }
        Ok(self.snapshot())
    }

    fn set_ready(
        &mut self,
        caller: PlayerConnectionId,
        ready: bool,
    ) -> Result<RoomSnapshot, RoomError> {
        if self.match_active() {
            return Err(RoomError::MatchActive);
        }
        let caller = self.member_index(caller).ok_or(RoomError::NotMember)?;
        self.members[caller].ready = ready;
        Ok(self.snapshot())
    }

    fn chat(&self, caller: PlayerConnectionId, text: ChatText) -> Result<(), RoomError> {
        if self.match_active() {
            return Err(RoomError::MatchActive);
        }
        let caller = self.member_index(caller).ok_or(RoomError::NotMember)?;
        let event = RoomEvent::Chat {
            from: self.members[caller].snapshot(),
            text,
        };
        for member in &self.members {
            let _delivered = self.deliver(member, event.clone());
        }
        Ok(())
    }

    /// Team chat, before or during a match: only the sender's team hears it, the sender
    /// included (SuperSS-Dev `room::requestChatTeam`, `Game Server/GAME/room.cpp:1571-1641`).
    fn team_chat(&self, caller: PlayerConnectionId, message: Vec<u8>) -> Result<(), RoomError> {
        if !team_match::is_team_mode(self.settings.profile().mode) {
            return Err(RoomError::InvalidTeam);
        }
        let caller = self.member_index(caller).ok_or(RoomError::NotMember)?;
        let team = self.members[caller].team;
        let event = RoomEvent::TeamChat {
            nickname: self.members[caller]
                .identity
                .nickname
                .display()
                .as_bytes()
                .to_vec(),
            message,
        };
        for member in self.members.iter().filter(|member| member.team == team) {
            let _delivered = self.deliver(member, event.clone());
        }
        Ok(())
    }

    fn kick(
        &mut self,
        caller: PlayerConnectionId,
        target: PlayerConnectionId,
    ) -> Result<RoomSnapshot, RoomError> {
        if self.match_active() {
            return Err(RoomError::MatchActive);
        }
        let caller_index = self.member_index(caller).ok_or(RoomError::NotMember)?;
        if !self.members[caller_index].owner {
            return Err(RoomError::NotOwner);
        }
        if caller == target {
            return Err(RoomError::CannotKickSelf);
        }
        let target_index = self.member_index(target).ok_or(RoomError::MemberNotFound)?;
        let owner = self.members[caller_index].snapshot();
        let target = self.members.remove(target_index);
        self.sale_shops.remove_member(target.identity.connection_id);
        let _delivered = self.deliver(&target, RoomEvent::Kicked { by: owner });
        Ok(self.snapshot())
    }

    fn solo_owner(&self, caller: PlayerConnectionId) -> Result<&Member, SoloMatchError> {
        let member = self
            .member_index(caller)
            .and_then(|index| self.members.get(index))
            .ok_or(SoloMatchError::NotMember)?;
        if !member.owner {
            return Err(SoloMatchError::NotOwner);
        }
        Ok(member)
    }

    /// The card `caller` drives: its own in a running tournament, otherwise the room's practice
    /// card, which only the owner of a one-member room drives.
    fn solo_card(
        &mut self,
        caller: PlayerConnectionId,
    ) -> Result<&mut SoloMatchState, SoloMatchError> {
        if self.in_tourney(caller) {
            return self
                .tourney
                .as_mut()
                .and_then(|tourney| tourney.solo_mut(caller))
                .ok_or(SoloMatchError::InvalidPhase);
        }
        self.solo_owner(caller)?;
        Ok(&mut self.solo)
    }

    /// Whether `caller` is still playing a card of the running tournament.
    fn in_tourney(&self, caller: PlayerConnectionId) -> bool {
        self.tourney
            .as_ref()
            .is_some_and(|tourney| tourney.is_playing(caller))
    }

    /// Delivers a solo event to the card's own player.
    fn deliver_solo_to(&self, caller: PlayerConnectionId, event: RoomEvent) {
        if let Some(member) = self
            .member_index(caller)
            .and_then(|index| self.members.get(index))
        {
            let _delivered = self.deliver(member, event);
        }
    }

    fn prepare_solo_start(
        &mut self,
        caller: PlayerConnectionId,
        plan: SoloStartPlan,
    ) -> Result<BeginSoloMatch, SoloMatchError> {
        if self.in_tourney(caller) {
            let index = self.member_index(caller).ok_or(SoloMatchError::NotMember)?;
            if plan.begin().account_id() != self.members[index].identity.account_id {
                return Err(SoloMatchError::AccountMismatch);
            }
            return self.solo_card(caller)?.prepare_start(plan);
        }
        let owner = self.solo_owner(caller)?;
        if self.stroke.is_active() || self.tourney.is_some() {
            return Err(SoloMatchError::InvalidPhase);
        }
        if self.members.len() != 1 {
            return Err(SoloMatchError::NotSolo);
        }
        if plan.begin().account_id() != owner.identity.account_id {
            return Err(SoloMatchError::AccountMismatch);
        }
        self.solo.prepare_start(plan)
    }

    fn confirm_solo_begin(
        &mut self,
        caller: PlayerConnectionId,
        match_id: MatchId,
        result_key: MatchResultKey,
    ) -> Result<(), SoloMatchError> {
        let tourney = self.in_tourney(caller);
        let card = self.solo_card(caller)?;
        card.confirm_begin(match_id, result_key)?;
        let timeout = card.loading_timeout().ok_or(SoloMatchError::InvalidPhase)?;
        let plan = card
            .start_plan()
            .cloned()
            .ok_or(SoloMatchError::InvalidPhase)?;
        // A tournament card has no loading deadline of its own: a player who never loads is
        // settled by its disconnect like any other quitter.
        if !tourney {
            self.deadlines.solo_loading = Some(Instant::now() + timeout);
        }
        self.deliver_solo_to(caller, RoomEvent::SoloStarted(plan));
        self.deliver_solo_to(
            caller,
            RoomEvent::SoloPhase {
                match_id,
                phase: SoloMatchPhase::Loading,
            },
        );
        Ok(())
    }

    fn cancel_solo_begin(
        &mut self,
        caller: PlayerConnectionId,
        match_id: MatchId,
        result_key: MatchResultKey,
    ) -> Result<(), SoloMatchError> {
        self.solo_card(caller)?.cancel_begin(match_id, result_key)
    }

    fn solo_loading_complete(
        &mut self,
        caller: PlayerConnectionId,
        loading: LoadingComplete,
    ) -> Result<MarkSoloInGame, SoloMatchError> {
        let tourney = self.in_tourney(caller);
        let card = self.solo_card(caller)?;
        let begin = card.begin().ok_or(SoloMatchError::InvalidPhase)?;
        let mark = MarkSoloInGame::new(begin.match_id(), begin.result_key(), begin.account_id());
        card.loading_complete(loading.progress())?;
        let phase = card.phase();
        if !tourney {
            self.deadlines.clear_solo();
        }
        self.deliver_solo_to(
            caller,
            RoomEvent::SoloPhase {
                match_id: mark.match_id(),
                phase,
            },
        );
        Ok(mark)
    }

    fn solo_action(
        &mut self,
        caller: PlayerConnectionId,
        action: ShotAction,
    ) -> Result<RelayDisposition, SoloMatchError> {
        let card = self.solo_card(caller)?;
        let match_id = card
            .start_plan()
            .map(|plan| plan.begin().match_id())
            .ok_or(SoloMatchError::InvalidPhase)?;
        let disposition = card.accept_action(action)?;
        let phase = card.phase();
        if disposition == RelayDisposition::Accepted {
            self.deliver_solo_to(
                caller,
                RoomEvent::SoloActionRelay {
                    from: caller,
                    action,
                },
            );
            self.deliver_solo_to(caller, RoomEvent::SoloPhase { match_id, phase });
        }
        Ok(disposition)
    }

    fn solo_result(
        &mut self,
        caller: PlayerConnectionId,
        result: ShotResult,
    ) -> Result<RelayDisposition, SoloMatchError> {
        let card = self.solo_card(caller)?;
        let match_id = card
            .start_plan()
            .map(|plan| plan.begin().match_id())
            .ok_or(SoloMatchError::InvalidPhase)?;
        let disposition = card.accept_result(result)?;
        let phase = card.phase();
        if disposition == RelayDisposition::Accepted {
            self.deliver_solo_to(
                caller,
                RoomEvent::SoloResultRelay {
                    from: caller,
                    result,
                },
            );
            self.deliver_solo_to(caller, RoomEvent::SoloPhase { match_id, phase });
        }
        Ok(disposition)
    }

    fn solo_hole_out(
        &mut self,
        caller: PlayerConnectionId,
    ) -> Result<RelayDisposition, SoloMatchError> {
        let card = self.solo_card(caller)?;
        let match_id = card
            .start_plan()
            .map(|plan| plan.begin().match_id())
            .ok_or(SoloMatchError::InvalidPhase)?;
        let disposition = card.hole_out()?;
        let phase = card.phase();
        if disposition == RelayDisposition::Accepted {
            self.deliver_solo_to(caller, RoomEvent::SoloPhase { match_id, phase });
        }
        Ok(disposition)
    }

    fn prepare_solo_finish(
        &mut self,
        caller: PlayerConnectionId,
    ) -> Result<Option<CommitSoloHole>, SoloMatchError> {
        let tourney = self.in_tourney(caller);
        let card = self.solo_card(caller)?;
        let completed_hole = card.current_hole().unwrap_or(0);
        let commit = card.finish_hole()?;
        let phase = card.phase();
        let progress = card
            .start_plan()
            .map(|plan| plan.begin().config().par_through(completed_hole))
            .zip(card.total_strokes());
        if let Some(commit) = commit {
            self.deliver_solo_to(
                caller,
                RoomEvent::SoloPhase {
                    match_id: commit.match_id(),
                    phase,
                },
            );
            return Ok(Some(commit));
        }
        // SuperSS tells the whole game each finished hole (`0x006d`, `Tourney::changeHole`,
        // `GAME/tourney.cpp:246-255`); the last one is told with the settled card instead.
        if tourney && let Some((par, strokes)) = progress {
            self.broadcast_tourney(TourneyEvent::Progress(RetailTourneyProgress {
                connection_id: u32::try_from(caller.get()).unwrap_or(0),
                hole: completed_hole,
                strokes: u8::try_from(strokes).unwrap_or(u8::MAX),
                score: tourney::score_against_par(strokes, par),
                pang: 0,
                bonus_pang: 0,
                hole_finished: true,
            }));
        }
        Ok(None)
    }

    fn apply_solo_commit(
        &mut self,
        caller: PlayerConnectionId,
        result: SoloMatchResult,
    ) -> Result<SoloMatchResult, SoloMatchError> {
        if self.in_tourney(caller) {
            let card = self.solo_card(caller)?;
            let hole = card
                .start_plan()
                .map_or(0, |plan| plan.begin().config().hole_count());
            let committed = card.apply_commit(result)?;
            self.finish_tourney_card(caller, hole, committed);
            return Ok(committed);
        }
        self.solo_owner(caller)?;
        let committed = self.solo.apply_commit(result)?;
        self.deliver_solo(RoomEvent::SoloCommitted(committed));
        Ok(committed)
    }

    fn abort_solo(
        &mut self,
        caller: PlayerConnectionId,
        reason: MatchAbortReason,
    ) -> Result<Option<AbortMatch>, SoloMatchError> {
        if self.in_tourney(caller) {
            return Ok(self.solo_card(caller)?.abort(reason));
        }
        self.solo_owner(caller)?;
        self.deadlines.clear_solo();
        Ok(self.solo.abort(reason))
    }

    fn acknowledge_solo_abort(
        &mut self,
        caller: PlayerConnectionId,
        abort: AbortMatch,
    ) -> Result<(), SoloMatchError> {
        self.solo_card(caller)?.acknowledge_abort(abort)?;
        self.deliver_solo_to(
            caller,
            RoomEvent::SoloPhase {
                match_id: abort.match_id(),
                phase: SoloMatchPhase::Open,
            },
        );
        Ok(())
    }

    /// Starts a tournament (issue #24): every member is told to begin its own card from the
    /// shared setup. Only the master of an all-ready tournament room may start one.
    fn start_tourney(
        &mut self,
        caller: PlayerConnectionId,
        setup: TourneySetup,
    ) -> Result<TourneyReply, RoomError> {
        let index = self.member_index(caller).ok_or(RoomError::NotMember)?;
        if !self.members[index].owner {
            return Err(RoomError::NotOwner);
        }
        if self.match_active() {
            return Err(RoomError::MatchActive);
        }
        // A scheduled Grand Prix is started by its clock, not by a master waiting on ready
        // players: SuperSS's Grand Prix room is always ready (`room_grand_prix.cpp:85-92`).
        let scheduled = self.deadlines.grand_prix.is_some();
        if !scheduled
            && (self.settings.profile().mode != tourney::TOURNEY_MODE
                || self
                    .members
                    .iter()
                    .any(|member| !member.owner && !member.ready))
        {
            return Ok(TourneyReply::Refused);
        }
        self.deadlines.grand_prix = None;
        self.tourney = Some(Tourney::new(
            self.members
                .iter()
                .map(|member| member.identity.connection_id),
        ));
        self.broadcast_tourney(TourneyEvent::Started(setup));
        Ok(TourneyReply::Started)
    }

    /// Applies one tournament request.
    fn tourney_command(
        &mut self,
        caller: PlayerConnectionId,
        command: TourneyCommand,
    ) -> Result<TourneyReply, RoomError> {
        match command {
            TourneyCommand::Start(setup) => self.start_tourney(caller, setup),
            TourneyCommand::ScheduleGrandPrix(delay) => {
                self.member_index(caller).ok_or(RoomError::NotMember)?;
                Ok(self.schedule_grand_prix(caller, delay, Instant::now()))
            }
            TourneyCommand::ShotSync(sync) => {
                if !self.in_tourney(caller) {
                    return Ok(TourneyReply::Refused);
                }
                // The shooter already answered itself (`0x006e`); SuperSS broadcasts it to the
                // whole game (`GAME/tourney_base.cpp:2122-2137`).
                self.broadcast_tourney_except(caller, TourneyEvent::ShotSync(sync));
                Ok(TourneyReply::Relayed)
            }
            TourneyCommand::ShotEnd(announce) => {
                if !self.in_tourney(caller) {
                    return Ok(TourneyReply::Refused);
                }
                self.broadcast_tourney(TourneyEvent::ShotEnd(announce));
                Ok(TourneyReply::Relayed)
            }
        }
    }

    /// Records a settled tournament card, tells the game, and posts the results once nobody is
    /// still playing.
    fn finish_tourney_card(
        &mut self,
        caller: PlayerConnectionId,
        hole: u8,
        result: SoloMatchResult,
    ) {
        let connection_id = u32::try_from(caller.get()).unwrap_or(0);
        let score = i32::from(result.score());
        let standing = TourneyStanding {
            connection_id,
            score,
            pang: result.pang_reward(),
            experience: result
                .experience_reward()
                .saturating_add(result.card_experience_bonus()),
        };
        let recorded = self
            .tourney
            .as_mut()
            .is_some_and(|tourney| tourney.finish(caller, standing));
        if !recorded {
            return;
        }
        // SuperSS `Tourney::finish_tourney`: the finish notice, the last hole's `0x006d`, then
        // `0x006c` 2 (`GAME/tourney.cpp:265-283`).
        let nickname = self
            .member_index(caller)
            .and_then(|index| self.members.get(index))
            .map(|member| member.identity.nickname.display().to_owned())
            .unwrap_or_default();
        self.broadcast_tourney(TourneyEvent::Progress(RetailTourneyProgress {
            connection_id,
            hole,
            strokes: u8::try_from(result.strokes().get()).unwrap_or(u8::MAX),
            score,
            pang: result.pang_reward(),
            bonus_pang: result.card_pang_bonus(),
            hole_finished: true,
        }));
        self.broadcast_tourney(TourneyEvent::Finished {
            connection_id,
            nickname,
            score,
            pang: result.pang_reward(),
        });
        self.post_tourney_results();
    }

    /// A tournament player left the game: the others are told once, and the results follow when
    /// that player was the last one still playing.
    fn quit_tourney(&mut self, caller: PlayerConnectionId) {
        let quit = self
            .tourney
            .as_mut()
            .is_some_and(|tourney| tourney.quit(caller));
        if quit {
            let nickname = self
                .member_index(caller)
                .and_then(|index| self.members.get(index))
                .map(|member| member.identity.nickname.display().to_owned())
                .unwrap_or_default();
            // SuperSS `Tourney::deletePlayer`: `0x0061` and `0x006c` 3 to the others
            // (`GAME/tourney.cpp:140-152`).
            self.broadcast_tourney_except(
                caller,
                TourneyEvent::Quit {
                    connection_id: u32::try_from(caller.get()).unwrap_or(0),
                    nickname,
                },
            );
        }
        self.post_tourney_results();
    }

    fn post_tourney_results(&mut self) {
        if !self.tourney.as_ref().is_some_and(Tourney::complete) {
            return;
        }
        let Some(tourney) = self.tourney.take() else {
            return;
        };
        let standings = tourney.standings();
        for connection_id in tourney.finishers() {
            self.deliver_solo_to(
                connection_id,
                RoomEvent::Tourney(TourneyEvent::Results(standings.clone())),
            );
        }
    }

    fn broadcast_tourney(&self, event: TourneyEvent) {
        for member in &self.members {
            let _delivered = self.deliver(member, RoomEvent::Tourney(event.clone()));
        }
    }

    fn broadcast_tourney_except(&self, excluded: PlayerConnectionId, event: TourneyEvent) {
        for member in self
            .members
            .iter()
            .filter(|member| member.identity.connection_id != excluded)
        {
            let _delivered = self.deliver(member, RoomEvent::Tourney(event.clone()));
        }
    }

    fn stroke_participant(&self, caller: PlayerConnectionId) -> Result<&Member, StrokeMatchError> {
        let member = self
            .member_index(caller)
            .and_then(|index| self.members.get(index))
            .ok_or(StrokeMatchError::NotMember)?;
        let rostered = self
            .stroke
            .start_plan()
            .is_some_and(|plan| plan.roster().contains(&caller));
        if self.stroke.is_active() && !rostered {
            return Err(StrokeMatchError::NotParticipant);
        }
        Ok(member)
    }

    fn prepare_stroke_start(
        &mut self,
        caller: PlayerConnectionId,
        plan: StrokeStartPlan,
    ) -> Result<BeginStrokeMatch, StrokeMatchError> {
        if self.match_active() {
            return Err(StrokeMatchError::InvalidPhase);
        }
        let caller_index = self
            .member_index(caller)
            .ok_or(StrokeMatchError::NotMember)?;
        if !self.members[caller_index].owner {
            return Err(StrokeMatchError::NotOwner);
        }
        if !(MIN_STROKE_PLAYERS..=MAX_STROKE_PLAYERS).contains(&self.members.len()) {
            return Err(StrokeMatchError::NotExactlyTwo);
        }
        if self.members.iter().any(|member| !member.ready) {
            return Err(StrokeMatchError::NotReady);
        }
        if team_match::is_team_mode(self.settings.profile().mode) {
            let teams: Vec<u8> = self.members.iter().map(|member| member.team).collect();
            if !team_match::may_start(&teams, self.settings.max_members()) {
                return Err(StrokeMatchError::UnbalancedTeams);
            }
        }
        let mut order: Vec<usize> = (0..self.members.len()).collect();
        order.sort_by_key(|index| {
            let member = &self.members[*index];
            (member.joined_order, member.identity.connection_id)
        });
        let roster: Vec<_> = order
            .iter()
            .map(|index| self.members[*index].identity.connection_id)
            .collect();
        let accounts: Vec<_> = order
            .iter()
            .map(|index| self.members[*index].identity.account_id)
            .collect();
        let participants = plan.begin().participants();
        let distinct_accounts = accounts
            .iter()
            .enumerate()
            .all(|(index, account)| !accounts[..index].contains(account));
        if !distinct_accounts
            || plan.roster() != roster.as_slice()
            || participants.len() != accounts.len()
            || participants
                .iter()
                .zip(&accounts)
                .any(|(participant, account)| participant.account_id() != *account)
        {
            return Err(StrokeMatchError::RosterMismatch);
        }
        // A team match must carry the room's own teams, seat for seat.
        let teams: Vec<u8> = order
            .iter()
            .map(|index| self.members[*index].team)
            .collect();
        let team_mode = team_match::is_team_mode(self.settings.profile().mode);
        if (team_mode && plan.teams() != Some(teams.as_slice()))
            || (!team_mode && plan.teams().is_some())
        {
            return Err(StrokeMatchError::RosterMismatch);
        }
        let begin = self.stroke.prepare_start(plan)?;
        self.stroke_treasure = crate::treasure::SharedTreasure::default();
        self.pending_stroke_persistence = None;
        self.stroke_persistence_recipient = None;
        self.stroke_persistence_event_delivered = false;
        self.stroke_persistence_control_delivered = false;
        self.stroke_terminal = None;
        Ok(begin)
    }

    fn confirm_stroke_begin(
        &mut self,
        caller: PlayerConnectionId,
        match_id: MatchId,
        result_key: MatchResultKey,
    ) -> Result<(), StrokeMatchError> {
        self.stroke_participant(caller)?;
        self.stroke.confirm_begin(match_id, result_key)?;
        let plan = self
            .stroke
            .start_plan()
            .cloned()
            .ok_or(StrokeMatchError::InvalidPhase)?;
        self.deadlines.stroke_loading = Some(Instant::now() + plan.loading_timeout());
        self.broadcast_match(RoomEvent::StrokeStarted(plan));
        self.broadcast_match(RoomEvent::StrokePhase {
            match_id,
            phase: self.stroke.phase(),
        });
        Ok(())
    }

    fn cancel_stroke_begin(
        &mut self,
        caller: PlayerConnectionId,
        match_id: MatchId,
        result_key: MatchResultKey,
    ) -> Result<(), StrokeMatchError> {
        self.stroke_participant(caller)?;
        self.stroke.cancel_begin(match_id, result_key)
    }

    fn stroke_loading_complete(
        &mut self,
        caller: PlayerConnectionId,
        loading: StrokeLoadingComplete,
    ) -> Result<StrokeLoadingOutcome, StrokeMatchError> {
        self.stroke_participant(caller)?;
        let outcome = self.stroke.loading_complete(caller, loading.progress())?;
        if matches!(outcome, StrokeLoadingOutcome::PersistenceRequired(_)) {
            self.deadlines.stroke_loading = None;
        }
        if matches!(outcome, StrokeLoadingOutcome::PersistenceRequired(_)) {
            let match_id = self
                .stroke
                .start_plan()
                .map(|plan| plan.begin().match_id())
                .ok_or(StrokeMatchError::InvalidPhase)?;
            self.broadcast_match(RoomEvent::StrokePhase {
                match_id,
                phase: self.stroke.phase(),
            });
        }
        Ok(outcome)
    }

    fn confirm_stroke_in_game(&mut self, mark: MarkStrokeInGame) -> Result<(), StrokeMatchError> {
        self.stroke.confirm_in_game(mark)?;
        let plan = self
            .stroke
            .start_plan()
            .ok_or(StrokeMatchError::InvalidPhase)?;
        let now = Instant::now();
        let turn_generation = self
            .stroke
            .turn_generation()
            .ok_or(StrokeMatchError::Invariant)?;
        let game_generation = self
            .stroke
            .game_generation()
            .ok_or(StrokeMatchError::Invariant)?;
        self.deadlines.stroke_turn = Some((now + plan.turn_timeout(), turn_generation));
        self.deadlines.stroke_game = Some((now + plan.game_timeout(), game_generation));
        self.deadlines.stroke_paused_at = None;
        self.deadlines.stroke_pauses = 0;
        self.broadcast_match(RoomEvent::StrokePhase {
            match_id: mark.match_id(),
            phase: self.stroke.phase(),
        });
        // With three or more players, those who left during the load forfeit before the first
        // turn is announced, so the opening turn names someone who is actually here.
        if !self.stroke.departures_end_match() {
            let _continuing = self.stroke.forfeit_departed()?;
        }
        self.broadcast_match(RoomEvent::StrokeTurn(self.stroke.phase()));
        // Someone left during the load and only one participant remains: the departed forfeit
        // now that the hole is entered, and the survivor settles exactly as for a mid-hole
        // disconnect.
        if let Some(commit) = self.stroke.forfeit_departed()? {
            self.deadlines.clear_stroke();
            let _delivered = self.request_stroke_settlement(commit, None);
            self.broadcast_match(RoomEvent::StrokePhase {
                match_id: commit.match_id(),
                phase: self.stroke.phase(),
            });
        }
        Ok(())
    }

    fn stroke_action(
        &mut self,
        caller: PlayerConnectionId,
        action: StrokeShotAction,
    ) -> Result<RelayDisposition, StrokeMatchError> {
        self.stroke_participant(caller)?;
        let disposition = self.stroke.accept_action(caller, action)?;
        if disposition == RelayDisposition::Accepted {
            self.broadcast_match(RoomEvent::StrokeActionRelay {
                from: caller,
                action,
            });
        }
        Ok(disposition)
    }

    fn stroke_result(
        &mut self,
        caller: PlayerConnectionId,
        result: StrokeShotResult,
    ) -> Result<StrokeRelayOutcome, StrokeMatchError> {
        self.stroke_participant(caller)?;
        let outcome = self.stroke.accept_result(caller, result)?;
        if outcome.disposition() == RelayDisposition::Accepted {
            self.broadcast_match(RoomEvent::StrokeResultRelay {
                from: caller,
                result,
            });
            if let Some(commit) = outcome.settlement() {
                self.deadlines.clear_stroke();
                let _delivered = self.request_stroke_settlement(commit, None);
                self.broadcast_match(RoomEvent::StrokePhase {
                    match_id: commit.match_id(),
                    phase: self.stroke.phase(),
                });
            } else {
                let plan = self
                    .stroke
                    .start_plan()
                    .ok_or(StrokeMatchError::InvalidPhase)?;
                let generation = self
                    .stroke
                    .turn_generation()
                    .ok_or(StrokeMatchError::Invariant)?;
                self.deadlines.stroke_turn =
                    Some((Instant::now() + plan.turn_timeout(), generation));
                if !self.offer_continue_alone() {
                    self.broadcast_match(RoomEvent::StrokeTurn(self.stroke.phase()));
                }
            }
        }
        Ok(outcome)
    }

    /// Sends the continue-alone offer when the match is waiting on one, restarting the turn
    /// deadline that bounds the answer. Returns whether it did.
    fn offer_continue_alone(&mut self) -> bool {
        let StrokeMatchPhase::AwaitContinue { survivor, .. } = self.stroke.phase() else {
            return false;
        };
        if let (Some(plan), Some(generation)) =
            (self.stroke.start_plan(), self.stroke.turn_generation())
        {
            self.deadlines.stroke_turn = Some((Instant::now() + plan.turn_timeout(), generation));
        }
        if let Some(member) = self
            .member_index(survivor)
            .and_then(|index| self.members.get(index))
        {
            let _delivered = self.deliver(member, RoomEvent::StrokeContinueOffer);
        }
        true
    }

    /// Applies the survivor's answer to the continue-alone offer (client `0x0036`).
    fn stroke_continue_answer(
        &mut self,
        caller: PlayerConnectionId,
        play_on: bool,
    ) -> Result<Option<CommitStrokeMatch>, StrokeMatchError> {
        self.stroke_participant(caller)?;
        let Some(commit) = self.stroke.answer_continue_offer(caller, play_on)? else {
            self.announce_stroke_continuation(None, None)?;
            return Ok(None);
        };
        self.deadlines.clear_stroke();
        let _delivered = self.request_stroke_settlement(commit, None);
        self.broadcast_match(RoomEvent::StrokePhase {
            match_id: commit.match_id(),
            phase: self.stroke.phase(),
        });
        Ok(Some(commit))
    }

    fn retail_relay(
        &mut self,
        caller: PlayerConnectionId,
        relay: RetailMatchRelay,
    ) -> Result<(), StrokeMatchError> {
        self.stroke_participant(caller)?;
        if !relay.is_bounded() {
            return Err(StrokeMatchError::Invariant);
        }
        if !matches!(
            self.stroke.phase(),
            StrokeMatchPhase::AwaitAction { .. } | StrokeMatchPhase::AwaitResult { .. }
        ) {
            return Err(StrokeMatchError::InvalidPhase);
        }
        if let RetailMatchRelay::Sync(body) = &relay {
            self.report_stroke_pang(caller, body);
        }
        if let RetailMatchRelay::Pause(pause) = relay {
            let now = Instant::now();
            let accepted = if pause {
                self.deadlines.pause_stroke(now)
            } else {
                self.deadlines.resume_stroke(now)
            };
            if !accepted {
                return Err(StrokeMatchError::InvalidPhase);
            }
        }
        self.broadcast_match(RoomEvent::RetailRelay {
            from: caller,
            relay,
        });
        Ok(())
    }

    /// Takes a participant's own shot sync into their bounded `retail-v1` Pang tally.
    ///
    /// Only the shooter's own sync counts, as SuperSS updates a player's Pang only from their
    /// own sync (`GAME/versus_base.cpp:3296-3313`). A body that does not decode is still
    /// relayed; it just pays nothing.
    fn report_stroke_pang(&mut self, caller: PlayerConnectionId, body: &[u8]) {
        let Ok(sync) = pangya_protocol::decode_packet_payload::<
            pangya_protocol::RetailPracticeShotSyncRequest,
        >(
            body,
            &pangya_protocol::CompatibilityProfile::US_852,
            pangya_protocol::ServiceKind::Game,
        ) else {
            return;
        };
        if u64::from(sync.connection_id) != caller.get() {
            return;
        }
        let sample = crate::reward_tally::ShotPangSample {
            pang: sync.pang,
            bonus_pang: sync.bonus_pang,
            display_state: sync.display_state,
        };
        if let Ok(removed) = self.stroke.report_pang(caller, sample)
            && removed > 0
        {
            tracing::warn!(
                connection = caller.get(),
                reported_pang = sync.pang,
                reported_bonus = sync.bonus_pang,
                removed,
                "client shot-sync Pang clamped"
            );
        }
    }

    /// Publishes one participant's loading progress to the whole match.
    ///
    /// Unlike a shot relay this belongs to the loading phase, which is the only time the
    /// client sends it and the only time anyone is waiting to see it.
    fn retail_load_progress(
        &mut self,
        caller: PlayerConnectionId,
        progress: u8,
    ) -> Result<(), StrokeMatchError> {
        self.stroke_participant(caller)?;
        self.broadcast_match(RoomEvent::RetailLoadProgress {
            from: caller,
            progress,
        });
        Ok(())
    }

    fn stroke_hole_out(
        &mut self,
        caller: PlayerConnectionId,
    ) -> Result<StrokeHoleOutOutcome, StrokeMatchError> {
        self.stroke_participant(caller)?;
        let (active_before, hole_before) = self.stroke_turn_position();
        let outcome = self.stroke.hole_out(caller)?;
        match outcome {
            StrokeHoleOutOutcome::Settlement(commit) => {
                self.deadlines.clear_stroke();
                let _delivered = self.request_stroke_settlement(commit, None);
                self.broadcast_match(RoomEvent::StrokePhase {
                    match_id: commit.match_id(),
                    phase: self.stroke.phase(),
                });
            }
            // A changed turn is announced, as is a changed hole. On a hole transition the
            // opening player is reset to seat one, so the connection ID can remain unchanged
            // even though the client must receive a fresh 0x0053 introduction rather than a
            // stale 0x0063 handover.
            StrokeHoleOutOutcome::Waiting => {
                self.announce_stroke_continuation(active_before, hole_before)?;
            }
            StrokeHoleOutOutcome::Duplicate => {}
        }
        Ok(outcome)
    }

    /// The participant holding the turn and the hole in play, captured before a transition.
    fn stroke_turn_position(&self) -> (Option<PlayerConnectionId>, Option<u8>) {
        let phase = self.stroke.phase();
        let hole = match phase {
            StrokeMatchPhase::AwaitAction { hole, .. }
            | StrokeMatchPhase::AwaitResult { hole, .. } => Some(hole),
            _ => None,
        };
        (active_participant(phase), hole)
    }

    /// Restarts the turn deadline and announces the turn after a transition that left the match
    /// running, when either the turn or the hole changed.
    /// Adds the hole every player just finished to the shared Treasure Hunter meter and shows
    /// it to the match (`0x0132`), as SuperSS's versus `changeHole` does once all have finished
    /// (`GAME/versus.cpp:240`, `GAME/versus_base.cpp:4716-4746`).
    fn publish_stroke_treasure(&mut self) {
        let Some(finished) = self.stroke.take_finished_hole() else {
            return;
        };
        let Some(plan) = self.stroke.match_plan() else {
            return;
        };
        let par = plan
            .par_through(finished.hole)
            .saturating_sub(plan.par_through(finished.hole.saturating_sub(1)));
        for (_, strokes) in &finished.strokes {
            self.stroke_treasure.add_hole(u32::from(*strokes), par);
        }
        self.broadcast_match(RoomEvent::TreasurePoints(self.stroke_treasure.points));
    }

    /// One player's Treasure Hunter bonus joins the versus meter, once per match.
    fn add_treasure_bonus(
        &mut self,
        caller: PlayerConnectionId,
        bonus: crate::treasure::TreasureBonus,
    ) -> Result<(), RoomError> {
        self.member_index(caller).ok_or(RoomError::NotMember)?;
        self.stroke_treasure.contribute(caller, bonus);
        Ok(())
    }

    fn announce_stroke_continuation(
        &mut self,
        active_before: Option<PlayerConnectionId>,
        hole_before: Option<u8>,
    ) -> Result<(), StrokeMatchError> {
        self.publish_stroke_treasure();
        if self.offer_continue_alone() {
            return Ok(());
        }
        let hole_changed = match (hole_before, self.stroke.phase()) {
            (Some(before), StrokeMatchPhase::AwaitAction { hole, .. }) => hole != before,
            _ => false,
        };
        let active_after = active_participant(self.stroke.phase());
        let turn_changed = active_after != active_before;
        // A hole reset is an ordered match event even when seat one already held the
        // previous turn. Keeping this decision explicit prevents callers from collapsing
        // the reset into a same-player 0x0063 handover.
        if turn_changed || hole_changed {
            let plan = self
                .stroke
                .start_plan()
                .ok_or(StrokeMatchError::InvalidPhase)?;
            let generation = self
                .stroke
                .turn_generation()
                .ok_or(StrokeMatchError::Invariant)?;
            self.deadlines.stroke_turn = Some((Instant::now() + plan.turn_timeout(), generation));
            self.broadcast_match(RoomEvent::StrokeTurn(self.stroke.phase()));
        }
        Ok(())
    }

    fn stroke_give_up(
        &mut self,
        caller: PlayerConnectionId,
    ) -> Result<Option<CommitStrokeMatch>, StrokeMatchError> {
        self.stroke_participant(caller)?;
        let (active_before, hole_before) = self.stroke_turn_position();
        let Some(commit) = self.stroke.give_up(caller)? else {
            self.announce_stroke_continuation(active_before, hole_before)?;
            return Ok(None);
        };
        self.deadlines.clear_stroke();
        let _delivered = self.request_stroke_settlement(commit, None);
        self.broadcast_match(RoomEvent::StrokePhase {
            match_id: commit.match_id(),
            phase: self.stroke.phase(),
        });
        Ok(Some(commit))
    }

    async fn apply_stroke_commit(
        &mut self,
        result: StrokeMatchResult,
    ) -> Result<StrokeMatchResult, StrokeMatchError> {
        let (roster, committed, generation, mut delivered) =
            if let Some(terminal) = self.stroke_terminal {
                if terminal.result != result {
                    return Err(StrokeMatchError::IdentityMismatch);
                }
                (
                    terminal.roster,
                    terminal.result,
                    terminal.generation,
                    terminal.delivered,
                )
            } else {
                let roster = self
                    .stroke
                    .roster_seats()
                    .ok_or(StrokeMatchError::InvalidPhase)?;
                let generation = self.stroke.game_generation().unwrap_or(0);
                let committed = self.stroke.apply_commit(result)?;
                (roster, committed, generation, [false; MAX_STROKE_PLAYERS])
            };
        self.pending_stroke_persistence = None;
        self.stroke_persistence_recipient = None;
        self.stroke_persistence_event_delivered = false;
        self.stroke_persistence_control_delivered = false;
        self.deadlines.clear_stroke();
        for (index, connection_id) in roster.iter().copied().enumerate() {
            let Some(member_index) = self.member_index(connection_id) else {
                continue;
            };
            let Some(member) = self.members.get(member_index) else {
                continue;
            };
            // `delivered` records that this session was offered the marker, not that the socket
            // acknowledged the payload. Retry an offered-but-unacknowledged terminal after the
            // marker has drained; an acknowledged generation has no retained payload and is done.
            if delivered[index] && member.outbound.terminal_pending_generation() != Some(generation)
            {
                continue;
            }
            let cancellation = member.cancellation.clone();
            let delivery = TerminalDelivery {
                result: committed,
                generation,
            };
            let accepted = member.outbound.send_terminal(&cancellation, delivery).await;
            if accepted {
                delivered[index] = true;
            }
        }
        self.stroke_terminal = Some(StrokeTerminal {
            result: committed,
            roster,
            generation,
            delivered,
        });
        Ok(committed)
    }

    fn abort_stroke(&mut self, reason: MatchAbortReason) -> Option<AbortStrokeMatch> {
        self.deadlines.clear_stroke();
        if let Some(pending) = self.pending_stroke_persistence {
            match pending {
                PendingStrokePersistence::Abort(abort) => return Some(abort),
                PendingStrokePersistence::Settlement(_) => {
                    self.pending_stroke_persistence = None;
                    self.stroke_persistence_recipient = None;
                    self.stroke_persistence_event_delivered = false;
                    self.stroke_persistence_control_delivered = false;
                }
            }
        }
        let abort = self.stroke.abort(reason);
        if let Some(abort) = abort {
            let _delivered = self.request_stroke_abort(abort, None);
        }
        abort
    }

    fn acknowledge_stroke_abort(
        &mut self,
        abort: AbortStrokeMatch,
    ) -> Result<(), StrokeMatchError> {
        let roster = self
            .stroke
            .roster_seats()
            .ok_or(StrokeMatchError::InvalidPhase)?;
        if self.stroke.pending_abort().is_none() {
            let prepared = self
                .stroke
                .abort(abort.reason())
                .ok_or(StrokeMatchError::InvalidPhase)?;
            if prepared != abort {
                return Err(StrokeMatchError::IdentityMismatch);
            }
        }
        self.stroke.acknowledge_abort(abort)?;
        self.pending_stroke_persistence = None;
        self.stroke_persistence_recipient = None;
        self.stroke_persistence_event_delivered = false;
        self.stroke_persistence_control_delivered = false;
        self.broadcast_connections(&roster, RoomEvent::StrokeAborted(abort));
        Ok(())
    }

    fn request_stroke_settlement(
        &mut self,
        commit: CommitStrokeMatch,
        excluded: Option<PlayerConnectionId>,
    ) -> bool {
        self.publish_stroke_treasure();
        self.request_stroke_persistence(PendingStrokePersistence::Settlement(commit), excluded)
    }

    fn request_stroke_abort(
        &mut self,
        abort: AbortStrokeMatch,
        excluded: Option<PlayerConnectionId>,
    ) -> bool {
        self.request_stroke_persistence(PendingStrokePersistence::Abort(abort), excluded)
    }

    fn request_stroke_persistence(
        &mut self,
        work: PendingStrokePersistence,
        excluded: Option<PlayerConnectionId>,
    ) -> bool {
        if !self.retain_stroke_persistence(work) {
            return false;
        }
        if self.stroke_persistence_event_delivered {
            return true;
        }
        // Persistence authority is exclusive: once priority cleanup claimed the work, no
        // connection may also receive a coordinator request for the same repository operation.
        if self.stroke_persistence_control_delivered {
            return false;
        }

        let mut candidates: Vec<_> = self
            .members
            .iter()
            .enumerate()
            .filter(|(_, member)| {
                Some(member.identity.connection_id) != excluded
                    && !member.cancellation.is_cancelled()
            })
            .map(|(index, _)| index)
            .collect();
        candidates.sort_by_key(|index| {
            let member = &self.members[*index];
            (
                !member.owner,
                member.joined_order,
                member.identity.connection_id,
            )
        });
        for index in candidates {
            let Some(member) = self.members.get(index) else {
                continue;
            };
            // Persistence has its own reserved outbox slot. Sending it as ordinary traffic lets
            // a full relay queue strand the commit forever, which in turn leaves retained terminal
            // payloads with no result to register.
            if member.outbound.try_send_persistence(work.event()) {
                self.stroke_persistence_recipient = Some(member.identity.connection_id);
                self.stroke_persistence_event_delivered = true;
                return true;
            }
        }
        false
    }

    fn retain_stroke_persistence(&mut self, work: PendingStrokePersistence) -> bool {
        match self.pending_stroke_persistence {
            Some(current) => current == work,
            None => {
                self.pending_stroke_persistence = Some(work);
                self.stroke_persistence_recipient = None;
                self.stroke_persistence_event_delivered = false;
                self.stroke_persistence_control_delivered = false;
                true
            }
        }
    }

    fn claim_stroke_persistence(&mut self) -> RoomCloseOutcome {
        // Automatic deadline/give-up work is owned by the one connection that received the
        // coordinator event. Priority cleanup may claim only work that has not been enqueued.
        if self.stroke_persistence_control_delivered || self.stroke_persistence_event_delivered {
            return RoomCloseOutcome::None;
        }
        let Some(work) = self.pending_stroke_persistence else {
            return RoomCloseOutcome::None;
        };
        self.stroke_persistence_control_delivered = true;
        work.outcome(self.id)
    }

    fn disconnect_outcome(
        &mut self,
        caller: PlayerConnectionId,
        solo_reason: MatchAbortReason,
    ) -> RoomCloseOutcome {
        if self.stroke.is_active() {
            if solo_reason == MatchAbortReason::Shutdown {
                if self.stroke_persistence_control_delivered {
                    return RoomCloseOutcome::None;
                }
                self.prepare_priority_stroke_abort(MatchAbortReason::Shutdown);
                return self.claim_stroke_persistence();
            }
            if self.pending_stroke_persistence.is_some() {
                return self.claim_stroke_persistence();
            }
            let nickname = self
                .member_index(caller)
                .and_then(|index| self.members.get(index))
                .map(|member| member.identity.nickname.display().to_owned());
            let (active_before, hole_before) = self.stroke_turn_position();
            let outcome = self.stroke.disconnect(caller);
            // Every reference tells the others who left an in-progress game: pangbox broadcasts
            // `ServerPlayerQuitGame` (`game/room/room.go:965-967`), SuperSS sends `0x0061` and a
            // `0x0040` notice (`GAME/versus.cpp:140-156`), K4T `ShowGameLeave`
            // (`GameTools/PacketCreator.cs:618-627`).
            if let (
                Some(nickname),
                Ok(
                    StrokeDeadlineOutcome::Settlement(_)
                    | StrokeDeadlineOutcome::Forfeited
                    | StrokeDeadlineOutcome::Departed
                    | StrokeDeadlineOutcome::InGameRequired(_),
                ),
            ) = (nickname, &outcome)
            {
                self.broadcast_match_except(
                    caller,
                    RoomEvent::MatchParticipantLeft {
                        from: caller,
                        nickname,
                    },
                );
            }
            match outcome {
                Ok(StrokeDeadlineOutcome::Departed) => RoomCloseOutcome::None,
                Ok(StrokeDeadlineOutcome::Forfeited) => {
                    let _announced = self.announce_stroke_continuation(active_before, hole_before);
                    RoomCloseOutcome::None
                }
                Ok(StrokeDeadlineOutcome::InGameRequired(mark)) => {
                    self.deadlines.stroke_loading = None;
                    self.deliver_to_one_remaining(caller, RoomEvent::StrokeInGameRequested(mark));
                    RoomCloseOutcome::None
                }
                Ok(StrokeDeadlineOutcome::Aborted(abort)) => {
                    self.deadlines.clear_stroke();
                    let _retained =
                        self.retain_stroke_persistence(PendingStrokePersistence::Abort(abort));
                    self.claim_stroke_persistence()
                }
                Ok(StrokeDeadlineOutcome::Settlement(commit)) => {
                    self.deadlines.clear_stroke();
                    let _retained = self
                        .retain_stroke_persistence(PendingStrokePersistence::Settlement(commit));
                    let _claimed = self.claim_stroke_persistence();
                    self.broadcast_match(RoomEvent::StrokePhase {
                        match_id: commit.match_id(),
                        phase: self.stroke.phase(),
                    });
                    _claimed
                }
                Ok(StrokeDeadlineOutcome::Stale) | Err(_) => RoomCloseOutcome::None,
            }
        } else if self.tourney.is_some() {
            // A tournament player who leaves abandons only its own card; the others play on
            // (SuperSS `Tourney::deletePlayer`, `GAME/tourney.cpp:105-177`).
            let abort = self
                .tourney
                .as_mut()
                .and_then(|tourney| tourney.solo_mut(caller))
                .and_then(|card| card.abort(solo_reason));
            self.quit_tourney(caller);
            abort.map_or(RoomCloseOutcome::None, |abort| RoomCloseOutcome::M5Abort {
                room_id: self.id,
                request: abort,
            })
        } else {
            self.mark_aborted(solo_reason)
                .map_or(RoomCloseOutcome::None, |abort| RoomCloseOutcome::M5Abort {
                    room_id: self.id,
                    request: abort,
                })
        }
    }

    fn prepare_priority_stroke_abort(&mut self, reason: MatchAbortReason) {
        self.deadlines.clear_stroke();
        if matches!(
            self.pending_stroke_persistence,
            Some(PendingStrokePersistence::Abort(abort)) if abort.reason() == reason
        ) {
            return;
        }
        self.pending_stroke_persistence = None;
        self.stroke_persistence_recipient = None;
        self.stroke_persistence_event_delivered = false;
        self.stroke_persistence_control_delivered = false;
        if let Some(abort) = self.stroke.prioritize_abort(reason) {
            self.pending_stroke_persistence = Some(PendingStrokePersistence::Abort(abort));
        }
    }

    fn prioritize_and_claim_stroke_abort(
        &mut self,
        reason: MatchAbortReason,
    ) -> Option<AbortStrokeMatch> {
        self.prepare_priority_stroke_abort(reason);
        let Some(PendingStrokePersistence::Abort(abort)) = self.pending_stroke_persistence else {
            return None;
        };
        // Replacement transfers the existing event/control claim to this control caller. Keep the
        // claim marked until durable acknowledgement; concurrent cleanup must never retry it.
        self.stroke_persistence_recipient = None;
        self.stroke_persistence_event_delivered = false;
        self.stroke_persistence_control_delivered = true;
        Some(abort)
    }

    fn shutdown_outcome(&mut self) -> RoomCloseOutcome {
        if self.stroke.is_active() {
            if self.stroke_persistence_control_delivered {
                return RoomCloseOutcome::None;
            }
            self.prepare_priority_stroke_abort(MatchAbortReason::Shutdown);
            self.claim_stroke_persistence()
        } else {
            self.mark_aborted(MatchAbortReason::Shutdown)
                .map_or(RoomCloseOutcome::None, |abort| RoomCloseOutcome::M5Abort {
                    room_id: self.id,
                    request: abort,
                })
        }
    }

    fn handle_deadline(&mut self, kind: MatchDeadlineKind) -> RoomCloseOutcome {
        self.deadlines.clear_kind(kind);
        match kind {
            MatchDeadlineKind::SoloLoading => self
                .mark_aborted(MatchAbortReason::LoadingTimeout)
                .map_or(RoomCloseOutcome::None, |abort| RoomCloseOutcome::M5Abort {
                    room_id: self.id,
                    request: abort,
                }),
            MatchDeadlineKind::StrokeLoading => {
                match self.stroke.deadline_expired(StrokeDeadline::Loading) {
                    Ok(StrokeDeadlineOutcome::Aborted(abort)) => {
                        let _delivered = self.request_stroke_abort(abort, None);
                        RoomCloseOutcome::M6Abort {
                            room_id: self.id,
                            request: abort,
                        }
                    }
                    _ => RoomCloseOutcome::None,
                }
            }
            MatchDeadlineKind::StrokeTurn(generation) => {
                self.handle_stroke_deadline(StrokeDeadline::Turn { generation })
            }
            MatchDeadlineKind::StrokeGame(generation) => {
                self.handle_stroke_deadline(StrokeDeadline::Game { generation })
            }
            MatchDeadlineKind::GrandPrixCountdown => {
                self.grand_prix_countdown(Instant::now());
                RoomCloseOutcome::None
            }
        }
    }

    /// Schedules this Grand Prix room's start `delay` from `now`, announcing the time left to
    /// the room at once. Refused for a room that is not a Grand Prix or is playing. A room
    /// already counting down keeps its start and tells only `caller`, who just joined, the time
    /// left.
    fn schedule_grand_prix(
        &mut self,
        caller: PlayerConnectionId,
        delay: Duration,
        now: Instant,
    ) -> TourneyReply {
        if self.settings.profile().grand_prix.is_none() || self.match_active() {
            return TourneyReply::Refused;
        }
        match self.deadlines.grand_prix {
            None => {
                self.deadlines.grand_prix = Some((now, now + delay));
                self.grand_prix_countdown(now);
            }
            Some((_, start)) => {
                let seconds = u32::try_from(
                    start
                        .saturating_duration_since(now)
                        .as_millis()
                        .div_ceil(1000),
                )
                .unwrap_or(u32::MAX);
                if seconds > 0
                    && let Some(member) = self
                        .member_index(caller)
                        .and_then(|index| self.members.get(index))
                {
                    let _delivered = self.deliver(
                        member,
                        RoomEvent::Tourney(TourneyEvent::GrandPrixCountdown(seconds)),
                    );
                }
            }
        }
        TourneyReply::Scheduled
    }

    /// One step of a scheduled Grand Prix's countdown (`RoomGrandPrix::count_down_to_start`,
    /// `room_grand_prix.cpp:627-742`): tells the room the seconds left and sets the next notice;
    /// once the start is due, hands the start to the master's connection. A start that does not
    /// take is asked for again ten seconds later, as SuperSS retries it.
    fn grand_prix_countdown(&mut self, now: Instant) {
        let Some((_, start)) = self.deadlines.grand_prix else {
            return;
        };
        if self.tourney.is_some() {
            self.deadlines.grand_prix = None;
            return;
        }
        let left = start.saturating_duration_since(now);
        let seconds = u32::try_from(left.as_millis().div_ceil(1000)).unwrap_or(u32::MAX);
        if seconds == 0 {
            if let Some(master) = self.members.iter().find(|member| member.owner) {
                let _delivered =
                    self.deliver(master, RoomEvent::Tourney(TourneyEvent::GrandPrixStartDue));
            }
            self.deadlines.grand_prix = Some((now + GRAND_PRIX_START_RETRY, start));
            return;
        }
        self.broadcast_tourney(TourneyEvent::GrandPrixCountdown(seconds));
        let next = seconds - crate::grand_prix::countdown_step(seconds);
        let at = start
            .checked_sub(Duration::from_secs(u64::from(next)))
            .unwrap_or(now);
        self.deadlines.grand_prix = Some((at.max(now), start));
    }

    fn handle_stroke_deadline(&mut self, deadline: StrokeDeadline) -> RoomCloseOutcome {
        let (active_before, hole_before) = self.stroke_turn_position();
        match self.stroke.deadline_expired(deadline) {
            Ok(StrokeDeadlineOutcome::Forfeited) => {
                // With three or more players a turn timeout forfeits the stalled player and the
                // rest play on. SuperSS drops a stalled versus player's socket
                // (`GAME/versus_base.cpp:908-969`), so the others see the ordinary left-game
                // frames from its disconnect path (`GAME/versus.cpp:140-156`); send those same
                // frames to everyone else here.
                if let Some(timed_out) = active_before
                    && let Some(member) = self
                        .member_index(timed_out)
                        .and_then(|index| self.members.get(index))
                {
                    let nickname = member.identity.nickname.display().to_owned();
                    let _delivered = self.deliver(member, RoomEvent::TurnTimedOut);
                    self.broadcast_match_except(
                        timed_out,
                        RoomEvent::MatchParticipantLeft {
                            from: timed_out,
                            nickname,
                        },
                    );
                }
                let _announced = self.announce_stroke_continuation(active_before, hole_before);
                RoomCloseOutcome::None
            }
            Ok(StrokeDeadlineOutcome::Settlement(commit)) => {
                self.deadlines.clear_stroke();
                let _delivered = self.request_stroke_settlement(commit, None);
                self.broadcast_match(RoomEvent::StrokePhase {
                    match_id: commit.match_id(),
                    phase: self.stroke.phase(),
                });
                RoomCloseOutcome::M6Settlement {
                    room_id: self.id,
                    request: commit,
                }
            }
            Ok(StrokeDeadlineOutcome::Aborted(abort)) => {
                self.deadlines.clear_stroke();
                let _delivered = self.request_stroke_abort(abort, None);
                RoomCloseOutcome::M6Abort {
                    room_id: self.id,
                    request: abort,
                }
            }
            Ok(
                StrokeDeadlineOutcome::Stale
                | StrokeDeadlineOutcome::Departed
                | StrokeDeadlineOutcome::InGameRequired(_),
            )
            | Err(_) => RoomCloseOutcome::None,
        }
    }

    fn mark_aborted(&mut self, reason: MatchAbortReason) -> Option<AbortMatch> {
        self.deadlines.clear_solo();
        let abort = self.solo.abort(reason);
        if let Some(abort) = abort {
            self.deliver_solo(RoomEvent::AbortRequested(abort));
        }
        abort
    }

    fn deliver_solo(&self, event: RoomEvent) {
        if let Some(member) = self.members.first() {
            let _delivered = self.deliver(member, event);
        }
    }

    fn broadcast_match(&self, event: RoomEvent) {
        if let Some(roster) = self.stroke.roster() {
            self.broadcast_connections(roster, event);
        }
    }

    fn broadcast_match_except(&self, excluded: PlayerConnectionId, event: RoomEvent) {
        if let Some(roster) = self.stroke.roster() {
            for connection_id in roster.iter().filter(|id| **id != excluded) {
                if let Some(member) = self
                    .member_index(*connection_id)
                    .and_then(|index| self.members.get(index))
                {
                    let _delivered = self.deliver(member, event.clone());
                }
            }
        }
    }

    fn deliver_to_one_remaining(&self, excluded: PlayerConnectionId, event: RoomEvent) {
        if let Some(roster) = self.stroke.roster()
            && let Some(member) = roster.iter().filter(|id| **id != excluded).find_map(|id| {
                self.member_index(*id)
                    .and_then(|index| self.members.get(index))
            })
        {
            let _delivered = self.deliver(member, event);
        }
    }

    fn broadcast_connections(&self, roster: &[PlayerConnectionId], event: RoomEvent) {
        for connection_id in roster {
            if let Some(index) = self.member_index(*connection_id)
                && let Some(member) = self.members.get(index)
            {
                let _delivered = self.deliver(member, event.clone());
            }
        }
    }

    fn announce_equipment(&self, announce: pangya_protocol::RetailEquipmentAnnounce) {
        for member in &self.members {
            let _delivered = self.deliver(member, RoomEvent::EquipmentAnnounce(announce.clone()));
        }
    }

    fn atmosphere(&mut self, weather: Option<u8>, wind: Option<(u8, u8)>) {
        if weather.is_some() {
            self.weather = weather;
        }
        if wind.is_some() {
            self.wind = wind;
        }
        for member in &self.members {
            let _delivered = self.deliver(member, RoomEvent::Atmosphere { weather, wind });
        }
    }

    fn broadcast_snapshot(&self, snapshot: &RoomSnapshot) {
        for member in &self.members {
            let _delivered = self.deliver(member, RoomEvent::Snapshot(snapshot.clone()));
        }
    }

    fn broadcast_settings_changed(&self, snapshot: &RoomSnapshot) {
        for member in &self.members {
            let _delivered = self.deliver(member, RoomEvent::SettingsChanged(snapshot.clone()));
        }
    }
}

enum RoomCommand {
    Join {
        identity: RoomIdentity,
        password: Option<RoomPassword>,
        outbound: RoomOutbound,
        cancellation: CancellationToken,
        reply: oneshot::Sender<Result<RoomSnapshot, RoomError>>,
    },
    Leave {
        caller: PlayerConnectionId,
        reply: oneshot::Sender<Result<Option<RoomSnapshot>, RoomError>>,
    },
    Settings {
        caller: PlayerConnectionId,
        settings: RoomSettings,
        reply: oneshot::Sender<Result<RoomSnapshot, RoomError>>,
    },
    RoomUpdate {
        caller: PlayerConnectionId,
        settings: RoomSettings,
        name: Option<RoomName>,
        password: Option<Option<RoomPassword>>,
        reply: oneshot::Sender<Result<RoomSnapshot, RoomError>>,
    },
    Ready {
        caller: PlayerConnectionId,
        ready: bool,
        reply: oneshot::Sender<Result<RoomSnapshot, RoomError>>,
    },
    Chat {
        caller: PlayerConnectionId,
        text: ChatText,
        reply: oneshot::Sender<Result<(), RoomError>>,
    },
    TeamChat {
        caller: PlayerConnectionId,
        message: Vec<u8>,
        reply: oneshot::Sender<Result<(), RoomError>>,
    },
    SaleShop {
        caller: PlayerConnectionId,
        command: SaleShopCommand,
        reply: oneshot::Sender<Result<SaleShopReply, RoomError>>,
    },
    Tourney {
        caller: PlayerConnectionId,
        command: TourneyCommand,
        reply: oneshot::Sender<Result<TourneyReply, RoomError>>,
    },
    EquipmentAnnounce {
        announce: pangya_protocol::RetailEquipmentAnnounce,
        reply: oneshot::Sender<Result<(), RoomError>>,
    },
    Atmosphere {
        weather: Option<u8>,
        wind: Option<(u8, u8)>,
        reply: oneshot::Sender<Result<(), RoomError>>,
    },
    TreasureBonus {
        caller: PlayerConnectionId,
        bonus: crate::treasure::TreasureBonus,
        reply: oneshot::Sender<Result<(), RoomError>>,
    },
    UpdateMemberProjection {
        caller: PlayerConnectionId,
        card: MemberCard,
        character_id: Option<CharacterId>,
        character_iff_id: Option<u32>,
        reply: oneshot::Sender<Result<RoomSnapshot, RoomError>>,
    },
    Kick {
        caller: PlayerConnectionId,
        target: PlayerConnectionId,
        reply: oneshot::Sender<Result<RoomSnapshot, RoomError>>,
    },
    Team {
        caller: PlayerConnectionId,
        team: u8,
        reply: oneshot::Sender<Result<RoomSnapshot, RoomError>>,
    },
    State {
        reply: oneshot::Sender<RoomSnapshot>,
    },
    PrepareSoloStart {
        caller: PlayerConnectionId,
        plan: SoloStartPlan,
        reply: oneshot::Sender<Result<BeginSoloMatch, SoloMatchError>>,
    },
    ConfirmSoloBegin {
        caller: PlayerConnectionId,
        match_id: MatchId,
        result_key: MatchResultKey,
        reply: oneshot::Sender<Result<(), SoloMatchError>>,
    },
    CancelSoloBegin {
        caller: PlayerConnectionId,
        match_id: MatchId,
        result_key: MatchResultKey,
        reply: oneshot::Sender<Result<(), SoloMatchError>>,
    },
    SoloLoading {
        caller: PlayerConnectionId,
        loading: LoadingComplete,
        reply: oneshot::Sender<Result<MarkSoloInGame, SoloMatchError>>,
    },
    SoloAction {
        caller: PlayerConnectionId,
        action: ShotAction,
        reply: oneshot::Sender<Result<RelayDisposition, SoloMatchError>>,
    },
    SoloResult {
        caller: PlayerConnectionId,
        result: ShotResult,
        reply: oneshot::Sender<Result<RelayDisposition, SoloMatchError>>,
    },
    SoloHoleOut {
        caller: PlayerConnectionId,
        reply: oneshot::Sender<Result<RelayDisposition, SoloMatchError>>,
    },
    ReportSoloPang {
        caller: PlayerConnectionId,
        sample: crate::reward_tally::ShotPangSample,
        reply: oneshot::Sender<Result<u32, SoloMatchError>>,
    },
    PrepareSoloFinish {
        caller: PlayerConnectionId,
        reply: oneshot::Sender<Result<Option<CommitSoloHole>, SoloMatchError>>,
    },
    ApplySoloCommit {
        caller: PlayerConnectionId,
        result: SoloMatchResult,
        reply: oneshot::Sender<Result<SoloMatchResult, SoloMatchError>>,
    },
    AbortSolo {
        caller: PlayerConnectionId,
        reason: MatchAbortReason,
        reply: oneshot::Sender<Result<Option<AbortMatch>, SoloMatchError>>,
    },
    AcknowledgeSoloAbort {
        caller: PlayerConnectionId,
        abort: AbortMatch,
        reply: oneshot::Sender<Result<(), SoloMatchError>>,
    },
    PrepareStrokeStart {
        caller: PlayerConnectionId,
        plan: StrokeStartPlan,
        reply: oneshot::Sender<Result<BeginStrokeMatch, StrokeMatchError>>,
    },
    ConfirmStrokeBegin {
        caller: PlayerConnectionId,
        match_id: MatchId,
        result_key: MatchResultKey,
        reply: oneshot::Sender<Result<(), StrokeMatchError>>,
    },
    CancelStrokeBegin {
        caller: PlayerConnectionId,
        match_id: MatchId,
        result_key: MatchResultKey,
        reply: oneshot::Sender<Result<(), StrokeMatchError>>,
    },
    StrokeLoading {
        caller: PlayerConnectionId,
        loading: StrokeLoadingComplete,
        reply: oneshot::Sender<Result<StrokeLoadingOutcome, StrokeMatchError>>,
    },
    ConfirmStrokeInGame {
        mark: MarkStrokeInGame,
        reply: oneshot::Sender<Result<(), StrokeMatchError>>,
    },
    StrokeAction {
        caller: PlayerConnectionId,
        action: StrokeShotAction,
        reply: oneshot::Sender<Result<RelayDisposition, StrokeMatchError>>,
    },
    StrokeResult {
        caller: PlayerConnectionId,
        result: StrokeShotResult,
        reply: oneshot::Sender<Result<StrokeRelayOutcome, StrokeMatchError>>,
    },
    StrokeHoleOut {
        caller: PlayerConnectionId,
        reply: oneshot::Sender<Result<StrokeHoleOutOutcome, StrokeMatchError>>,
    },
    RetailRelay {
        caller: PlayerConnectionId,
        relay: RetailMatchRelay,
        reply: oneshot::Sender<Result<(), StrokeMatchError>>,
    },
    RetailLoadProgress {
        caller: PlayerConnectionId,
        progress: u8,
        reply: oneshot::Sender<Result<(), StrokeMatchError>>,
    },
    StrokeHoleInfo {
        caller: PlayerConnectionId,
        tee: BallPosition,
        pin: BallPosition,
        reply: oneshot::Sender<Result<(), StrokeMatchError>>,
    },
    StrokeBallMoved {
        caller: PlayerConnectionId,
        position: BallPosition,
        reply: oneshot::Sender<Result<(), StrokeMatchError>>,
    },
    StrokeContinueAnswer {
        caller: PlayerConnectionId,
        play_on: bool,
        reply: oneshot::Sender<Result<Option<CommitStrokeMatch>, StrokeMatchError>>,
    },
    StrokeGiveUp {
        caller: PlayerConnectionId,
        reply: oneshot::Sender<Result<Option<CommitStrokeMatch>, StrokeMatchError>>,
    },
    ApplyStrokeCommit {
        result: StrokeMatchResult,
        reply: oneshot::Sender<Result<StrokeMatchResult, StrokeMatchError>>,
    },
    PrioritizeStrokeAbort {
        reason: MatchAbortReason,
        reply: oneshot::Sender<Option<AbortStrokeMatch>>,
    },
    AbortStroke {
        reason: MatchAbortReason,
        reply: oneshot::Sender<Option<AbortStrokeMatch>>,
    },
    AcknowledgeStrokeAbort {
        abort: AbortStrokeMatch,
        reply: oneshot::Sender<Result<(), StrokeMatchError>>,
    },
}

/// Persistence work retained by a room closure/control transition.
// A settlement carries the whole roster with each player's retail-v1 evidence. These values
// are built once per match end and stay `Copy` across the room, lobby and connection tasks;
// boxing them would only trade that for an allocation.
#[expect(
    clippy::large_enum_variant,
    reason = "one settlement per match end; kept Copy across actor boundaries"
)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RoomCloseOutcome {
    /// No active persistence work.
    None,
    /// M5 no-reward abort.
    M5Abort {
        /// Authoritative room identity.
        room_id: RoomId,
        /// Exact solo abort request.
        request: AbortMatch,
    },
    /// M6 no-reward aggregate abort.
    M6Abort {
        /// Authoritative room identity.
        room_id: RoomId,
        /// Exact aggregate abort request.
        request: AbortStrokeMatch,
    },
    /// M6 aggregate settlement after an in-game forfeit/deadline.
    M6Settlement {
        /// Authoritative room identity.
        room_id: RoomId,
        /// Exact aggregate settlement request.
        request: CommitStrokeMatch,
    },
}

impl RoomCloseOutcome {
    /// Authoritative room identity when work exists.
    #[must_use]
    pub const fn room_id(self) -> Option<RoomId> {
        match self {
            Self::None => None,
            Self::M5Abort { room_id, .. }
            | Self::M6Abort { room_id, .. }
            | Self::M6Settlement { room_id, .. } => Some(room_id),
        }
    }

    /// Durable match identity when work exists.
    #[must_use]
    pub const fn match_id(self) -> Option<MatchId> {
        match self {
            Self::None => None,
            Self::M5Abort { request, .. } => Some(request.match_id()),
            Self::M6Abort { request, .. } => Some(request.match_id()),
            Self::M6Settlement { request, .. } => Some(request.match_id()),
        }
    }
}

/// Atomic priority-disconnect output used by the lobby registry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RoomDisconnect {
    /// Post-removal room projection, or `None` when no members remain.
    pub snapshot: Option<RoomSnapshot>,
    /// Whether the empty actor must remain alive for claimed, unacknowledged M6 persistence.
    pub retain_for_persistence: bool,
    /// Closed persistence work with room/match authority.
    pub outcome: RoomCloseOutcome,
    /// Compatibility M5 abort projection.
    pub abort: Option<AbortMatch>,
}

enum ControlCommand {
    Disconnect {
        caller: PlayerConnectionId,
        reason: MatchAbortReason,
        reply: oneshot::Sender<Result<RoomDisconnect, RoomError>>,
    },
    Shutdown {
        reply: oneshot::Sender<RoomCloseOutcome>,
    },
}

/// Cloneable command endpoint for one room actor.
#[derive(Clone)]
pub struct RoomHandle {
    id: RoomId,
    normal: mpsc::Sender<RoomCommand>,
    control: mpsc::Sender<ControlCommand>,
    control_timeout: Duration,
    _actor_abort: tokio::task::AbortHandle,
}

impl std::fmt::Debug for RoomHandle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RoomHandle")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl RoomHandle {
    /// Room identifier.
    #[must_use]
    pub const fn id(&self) -> RoomId {
        self.id
    }

    fn send_normal(&self, command: RoomCommand) -> Result<(), RoomError> {
        self.normal.try_send(command).map_err(|error| match error {
            mpsc::error::TrySendError::Full(_) => RoomError::QueueFull,
            mpsc::error::TrySendError::Closed(_) => RoomError::Closed,
        })
    }

    /// Joins using only the authoritative passed identity.
    pub async fn join(
        &self,
        identity: RoomIdentity,
        password: Option<RoomPassword>,
        outbound: impl Into<RoomOutbound>,
    ) -> Result<RoomSnapshot, RoomError> {
        self.join_with_cancellation(
            identity,
            password,
            outbound.into(),
            CancellationToken::new(),
        )
        .await
    }

    pub(crate) async fn join_with_cancellation(
        &self,
        identity: RoomIdentity,
        password: Option<RoomPassword>,
        outbound: impl Into<RoomOutbound>,
        cancellation: CancellationToken,
    ) -> Result<RoomSnapshot, RoomError> {
        self.join_inner(identity, password, outbound.into(), cancellation)
            .await
    }

    pub(crate) async fn join_with_terminal_outbox(
        &self,
        identity: RoomIdentity,
        password: Option<RoomPassword>,
        outbound: RoomOutbound,
        _terminal_outbox: TerminalOutboxSender,
        cancellation: CancellationToken,
    ) -> Result<RoomSnapshot, RoomError> {
        self.join_with_cancellation(identity, password, outbound, cancellation)
            .await
    }

    async fn join_inner(
        &self,
        identity: RoomIdentity,
        password: Option<RoomPassword>,
        outbound: RoomOutbound,
        cancellation: CancellationToken,
    ) -> Result<RoomSnapshot, RoomError> {
        let (reply, receive) = oneshot::channel();
        self.send_normal(RoomCommand::Join {
            identity,
            password,
            outbound,
            cancellation,
            reply,
        })?;
        receive.await.map_err(|_| RoomError::Closed)?
    }

    /// Leaves voluntarily.
    pub async fn leave(
        &self,
        caller: PlayerConnectionId,
    ) -> Result<Option<RoomSnapshot>, RoomError> {
        let (reply, receive) = oneshot::channel();
        self.send_normal(RoomCommand::Leave { caller, reply })?;
        receive.await.map_err(|_| RoomError::Closed)?
    }

    /// Applies owner-only room settings.
    pub async fn update_settings(
        &self,
        caller: PlayerConnectionId,
        settings: RoomSettings,
    ) -> Result<RoomSnapshot, RoomError> {
        let (reply, receive) = oneshot::channel();
        self.send_normal(RoomCommand::Settings {
            caller,
            settings,
            reply,
        })?;
        receive.await.map_err(|_| RoomError::Closed)?
    }

    /// Applies owner-controlled identity and settings in one actor transaction.
    pub async fn update_room(
        &self,
        caller: PlayerConnectionId,
        settings: RoomSettings,
        name: Option<RoomName>,
        password: Option<Option<RoomPassword>>,
    ) -> Result<RoomSnapshot, RoomError> {
        let (reply, receive) = oneshot::channel();
        self.send_normal(RoomCommand::RoomUpdate {
            caller,
            settings,
            name,
            password,
            reply,
        })?;
        receive.await.map_err(|_| RoomError::Closed)?
    }

    /// Changes the authoritative caller's team.
    pub async fn change_team(
        &self,
        caller: PlayerConnectionId,
        team: u8,
    ) -> Result<RoomSnapshot, RoomError> {
        let (reply, receive) = oneshot::channel();
        self.send_normal(RoomCommand::Team {
            caller,
            team,
            reply,
        })?;
        receive.await.map_err(|_| RoomError::Closed)?
    }

    /// Changes the authoritative caller's ready state.
    pub async fn set_ready(
        &self,
        caller: PlayerConnectionId,
        ready: bool,
    ) -> Result<RoomSnapshot, RoomError> {
        let (reply, receive) = oneshot::channel();
        self.send_normal(RoomCommand::Ready {
            caller,
            ready,
            reply,
        })?;
        receive.await.map_err(|_| RoomError::Closed)?
    }

    /// Adds the caller's Treasure Hunter bonus to the room's versus meter.
    pub async fn treasure_bonus(
        &self,
        caller: PlayerConnectionId,
        bonus: crate::treasure::TreasureBonus,
    ) -> Result<(), RoomError> {
        let (reply, receive) = oneshot::channel();
        self.send_normal(RoomCommand::TreasureBonus {
            caller,
            bonus,
            reply,
        })?;
        receive.await.map_err(|_| RoomError::Closed)?
    }

    /// Broadcasts an authoritative GM atmosphere change to all current room members.
    pub async fn atmosphere(
        &self,
        weather: Option<u8>,
        wind: Option<(u8, u8)>,
    ) -> Result<(), RoomError> {
        let (reply, receive) = oneshot::channel();
        self.send_normal(RoomCommand::Atmosphere {
            weather,
            wind,
            reply,
        })?;
        receive.await.map_err(|_| RoomError::Closed)?
    }

    /// Broadcasts a validated retail equipment change to all current room members.
    pub async fn announce_equipment(
        &self,
        announce: pangya_protocol::RetailEquipmentAnnounce,
    ) -> Result<(), RoomError> {
        let (reply, receive) = oneshot::channel();
        self.send_normal(RoomCommand::EquipmentAnnounce { announce, reply })?;
        receive.await.map_err(|_| RoomError::Closed)?
    }

    /// Replaces one member's storage-derived public projection and broadcasts a census.
    pub async fn update_member_projection(
        &self,
        caller: PlayerConnectionId,
        card: MemberCard,
        character_id: Option<CharacterId>,
        character_iff_id: Option<u32>,
    ) -> Result<RoomSnapshot, RoomError> {
        let (reply, receive) = oneshot::channel();
        self.send_normal(RoomCommand::UpdateMemberProjection {
            caller,
            card,
            character_id,
            character_iff_id,
            reply,
        })?;
        receive.await.map_err(|_| RoomError::Closed)?
    }

    /// Applies one tournament request (issue #24).
    pub async fn tourney(
        &self,
        caller: PlayerConnectionId,
        command: TourneyCommand,
    ) -> Result<TourneyReply, RoomError> {
        let (reply, receive) = oneshot::channel();
        self.send_normal(RoomCommand::Tourney {
            caller,
            command,
            reply,
        })?;
        receive.await.map_err(|_| RoomError::Closed)?
    }

    /// Applies one sale shop request (issue #14).
    pub async fn sale_shop(
        &self,
        caller: PlayerConnectionId,
        command: SaleShopCommand,
    ) -> Result<SaleShopReply, RoomError> {
        let (reply, receive) = oneshot::channel();
        self.send_normal(RoomCommand::SaleShop {
            caller,
            command,
            reply,
        })?;
        receive.await.map_err(|_| RoomError::Closed)?
    }

    /// Broadcasts validated chat using the authoritative caller identity.
    pub async fn chat(&self, caller: PlayerConnectionId, text: ChatText) -> Result<(), RoomError> {
        let (reply, receive) = oneshot::channel();
        self.send_normal(RoomCommand::Chat {
            caller,
            text,
            reply,
        })?;
        receive.await.map_err(|_| RoomError::Closed)?
    }

    /// Sends a team chat message to the caller's own team.
    pub async fn team_chat(
        &self,
        caller: PlayerConnectionId,
        message: Vec<u8>,
    ) -> Result<(), RoomError> {
        let (reply, receive) = oneshot::channel();
        self.send_normal(RoomCommand::TeamChat {
            caller,
            message,
            reply,
        })?;
        receive.await.map_err(|_| RoomError::Closed)?
    }

    /// Removes a member when called by the owner.
    pub async fn kick(
        &self,
        caller: PlayerConnectionId,
        target: PlayerConnectionId,
    ) -> Result<RoomSnapshot, RoomError> {
        let (reply, receive) = oneshot::channel();
        self.send_normal(RoomCommand::Kick {
            caller,
            target,
            reply,
        })?;
        receive.await.map_err(|_| RoomError::Closed)?
    }

    /// Returns an immutable point-in-time state projection.
    pub async fn state(&self) -> Result<RoomSnapshot, RoomError> {
        let (reply, receive) = oneshot::channel();
        self.send_normal(RoomCommand::State { reply })?;
        receive.await.map_err(|_| RoomError::Closed)
    }

    fn send_solo(&self, command: RoomCommand) -> Result<(), SoloMatchError> {
        self.send_normal(command).map_err(map_room_to_solo)
    }

    /// Reserves a checked start plan on the normal gameplay queue.
    pub async fn prepare_solo_start(
        &self,
        caller: PlayerConnectionId,
        plan: SoloStartPlan,
    ) -> Result<BeginSoloMatch, SoloMatchError> {
        let (reply, receive) = oneshot::channel();
        self.send_solo(RoomCommand::PrepareSoloStart {
            caller,
            plan,
            reply,
        })?;
        receive.await.map_err(|_| SoloMatchError::Closed)?
    }

    /// Confirms exact begin persistence and starts the actor-owned loading deadline.
    pub async fn confirm_solo_begin(
        &self,
        caller: PlayerConnectionId,
        match_id: MatchId,
        result_key: MatchResultKey,
    ) -> Result<(), SoloMatchError> {
        let (reply, receive) = oneshot::channel();
        self.send_solo(RoomCommand::ConfirmSoloBegin {
            caller,
            match_id,
            result_key,
            reply,
        })?;
        receive.await.map_err(|_| SoloMatchError::Closed)?
    }

    /// Cancels an exact unpersisted reservation after begin persistence failed/cancelled.
    pub async fn cancel_solo_begin(
        &self,
        caller: PlayerConnectionId,
        match_id: MatchId,
        result_key: MatchResultKey,
    ) -> Result<(), SoloMatchError> {
        let (reply, receive) = oneshot::channel();
        self.send_solo(RoomCommand::CancelSoloBegin {
            caller,
            match_id,
            result_key,
            reply,
        })?;
        receive.await.map_err(|_| SoloMatchError::Closed)?
    }

    /// Applies validated canonical loading completion.
    pub async fn solo_loading_complete(
        &self,
        caller: PlayerConnectionId,
        loading: LoadingComplete,
    ) -> Result<MarkSoloInGame, SoloMatchError> {
        let (reply, receive) = oneshot::channel();
        self.send_solo(RoomCommand::SoloLoading {
            caller,
            loading,
            reply,
        })?;
        receive.await.map_err(|_| SoloMatchError::Closed)?
    }

    /// Applies a validated sequenced action.
    pub async fn solo_action(
        &self,
        caller: PlayerConnectionId,
        action: ShotAction,
    ) -> Result<RelayDisposition, SoloMatchError> {
        let (reply, receive) = oneshot::channel();
        self.send_solo(RoomCommand::SoloAction {
            caller,
            action,
            reply,
        })?;
        receive.await.map_err(|_| SoloMatchError::Closed)?
    }

    /// Applies a validated result matching the pending action.
    pub async fn solo_result(
        &self,
        caller: PlayerConnectionId,
        result: ShotResult,
    ) -> Result<RelayDisposition, SoloMatchError> {
        let (reply, receive) = oneshot::channel();
        self.send_solo(RoomCommand::SoloResult {
            caller,
            result,
            reply,
        })?;
        receive.await.map_err(|_| SoloMatchError::Closed)?
    }

    /// Marks the already-counted retail shot as holed.
    pub async fn solo_hole_out(
        &self,
        caller: PlayerConnectionId,
    ) -> Result<RelayDisposition, SoloMatchError> {
        let (reply, receive) = oneshot::channel();
        self.send_solo(RoomCommand::SoloHoleOut { caller, reply })?;
        receive.await.map_err(|_| SoloMatchError::Closed)?
    }

    /// Takes one shot sync's client Pang into the card's bounded tally; returns what the
    /// bounds removed.
    pub async fn report_solo_pang(
        &self,
        caller: PlayerConnectionId,
        sample: crate::reward_tally::ShotPangSample,
    ) -> Result<u32, SoloMatchError> {
        let (reply, receive) = oneshot::channel();
        self.send_solo(RoomCommand::ReportSoloPang {
            caller,
            sample,
            reply,
        })?;
        receive.await.map_err(|_| SoloMatchError::Closed)?
    }

    /// Builds the server-owned commit request after hole completion.
    pub async fn prepare_solo_finish(
        &self,
        caller: PlayerConnectionId,
    ) -> Result<Option<CommitSoloHole>, SoloMatchError> {
        let (reply, receive) = oneshot::channel();
        self.send_solo(RoomCommand::PrepareSoloFinish { caller, reply })?;
        receive.await.map_err(|_| SoloMatchError::Closed)?
    }

    /// Applies an exact trusted repository result and clears the match.
    pub async fn apply_solo_commit(
        &self,
        caller: PlayerConnectionId,
        result: SoloMatchResult,
    ) -> Result<SoloMatchResult, SoloMatchError> {
        let (reply, receive) = oneshot::channel();
        self.send_solo(RoomCommand::ApplySoloCommit {
            caller,
            result,
            reply,
        })?;
        receive.await.map_err(|_| SoloMatchError::Closed)?
    }

    /// Converts an active noncommitted match to a retained no-reward abort.
    pub async fn abort_solo(
        &self,
        caller: PlayerConnectionId,
        reason: MatchAbortReason,
    ) -> Result<Option<AbortMatch>, SoloMatchError> {
        let (reply, receive) = oneshot::channel();
        self.send_solo(RoomCommand::AbortSolo {
            caller,
            reason,
            reply,
        })?;
        receive.await.map_err(|_| SoloMatchError::Closed)?
    }

    /// Clears an exact retained abort after persistence acknowledgement.
    pub async fn acknowledge_solo_abort(
        &self,
        caller: PlayerConnectionId,
        abort: AbortMatch,
    ) -> Result<(), SoloMatchError> {
        let (reply, receive) = oneshot::channel();
        self.send_solo(RoomCommand::AcknowledgeSoloAbort {
            caller,
            abort,
            reply,
        })?;
        receive.await.map_err(|_| SoloMatchError::Closed)?
    }

    fn send_stroke(&self, command: RoomCommand) -> Result<(), StrokeMatchError> {
        self.send_normal(command).map_err(map_room_to_stroke)
    }

    /// Reserves an exact checked two-player stroke plan.
    pub async fn prepare_stroke_start(
        &self,
        caller: PlayerConnectionId,
        plan: StrokeStartPlan,
    ) -> Result<BeginStrokeMatch, StrokeMatchError> {
        let (reply, receive) = oneshot::channel();
        self.send_stroke(RoomCommand::PrepareStrokeStart {
            caller,
            plan,
            reply,
        })?;
        receive.await.map_err(|_| StrokeMatchError::Closed)?
    }

    /// Confirms begin persistence and starts loading deadline.
    pub async fn confirm_stroke_begin(
        &self,
        caller: PlayerConnectionId,
        match_id: MatchId,
        result_key: MatchResultKey,
    ) -> Result<(), StrokeMatchError> {
        let (reply, receive) = oneshot::channel();
        self.send_stroke(RoomCommand::ConfirmStrokeBegin {
            caller,
            match_id,
            result_key,
            reply,
        })?;
        receive.await.map_err(|_| StrokeMatchError::Closed)?
    }

    /// Cancels an exact unpersisted stroke reservation.
    pub async fn cancel_stroke_begin(
        &self,
        caller: PlayerConnectionId,
        match_id: MatchId,
        result_key: MatchResultKey,
    ) -> Result<(), StrokeMatchError> {
        let (reply, receive) = oneshot::channel();
        self.send_stroke(RoomCommand::CancelStrokeBegin {
            caller,
            match_id,
            result_key,
            reply,
        })?;
        receive.await.map_err(|_| StrokeMatchError::Closed)?
    }

    /// Applies one canonical per-member loading completion.
    pub async fn stroke_loading_complete(
        &self,
        caller: PlayerConnectionId,
        loading: StrokeLoadingComplete,
    ) -> Result<StrokeLoadingOutcome, StrokeMatchError> {
        let (reply, receive) = oneshot::channel();
        self.send_stroke(RoomCommand::StrokeLoading {
            caller,
            loading,
            reply,
        })?;
        receive.await.map_err(|_| StrokeMatchError::Closed)?
    }

    /// Applies the durable loading-to-in-game confirmation by room/match authority.
    pub async fn confirm_stroke_in_game(
        &self,
        mark: MarkStrokeInGame,
    ) -> Result<(), StrokeMatchError> {
        let (reply, receive) = oneshot::channel();
        self.send_stroke(RoomCommand::ConfirmStrokeInGame { mark, reply })?;
        receive.await.map_err(|_| StrokeMatchError::Closed)?
    }

    /// Applies one validated stroke action.
    pub async fn stroke_action(
        &self,
        caller: PlayerConnectionId,
        action: StrokeShotAction,
    ) -> Result<RelayDisposition, StrokeMatchError> {
        let (reply, receive) = oneshot::channel();
        self.send_stroke(RoomCommand::StrokeAction {
            caller,
            action,
            reply,
        })?;
        receive.await.map_err(|_| StrokeMatchError::Closed)?
    }

    /// Applies one validated stroke result.
    pub async fn stroke_result(
        &self,
        caller: PlayerConnectionId,
        result: StrokeShotResult,
    ) -> Result<StrokeRelayOutcome, StrokeMatchError> {
        let (reply, receive) = oneshot::channel();
        self.send_stroke(RoomCommand::StrokeResult {
            caller,
            result,
            reply,
        })?;
        receive.await.map_err(|_| StrokeMatchError::Closed)?
    }

    /// Relays one participant's own in-match frame to the captured roster.
    ///
    /// # Errors
    ///
    /// Returns an error when the room is closed, the caller is not a participant, the payload
    /// exceeds [`MAX_RETAIL_RELAY_BYTES`], or no hole is being played.
    pub async fn retail_relay(
        &self,
        caller: PlayerConnectionId,
        relay: RetailMatchRelay,
    ) -> Result<(), StrokeMatchError> {
        let (reply, receive) = oneshot::channel();
        self.send_stroke(RoomCommand::RetailRelay {
            caller,
            relay,
            reply,
        })?;
        receive.await.map_err(|_| StrokeMatchError::Closed)?
    }

    /// Publishes one participant's hole-loading progress to the whole match.
    ///
    /// # Errors
    ///
    /// Returns an error when the room is closed or the caller is not a participant.
    pub async fn retail_load_progress(
        &self,
        caller: PlayerConnectionId,
        progress: u8,
    ) -> Result<(), StrokeMatchError> {
        let (reply, receive) = oneshot::channel();
        self.send_stroke(RoomCommand::RetailLoadProgress {
            caller,
            progress,
            reply,
        })?;
        receive.await.map_err(|_| StrokeMatchError::Closed)?
    }

    /// Records the hole a participant's client loaded: its tee and the pin (`0x001A`).
    ///
    /// # Errors
    ///
    /// Returns [`StrokeMatchError`] when no match is running or the caller is not in it.
    pub async fn stroke_hole_info(
        &self,
        caller: PlayerConnectionId,
        tee: BallPosition,
        pin: BallPosition,
    ) -> Result<(), StrokeMatchError> {
        let (reply, receive) = oneshot::channel();
        self.send_stroke(RoomCommand::StrokeHoleInfo {
            caller,
            tee,
            pin,
            reply,
        })?;
        receive.await.map_err(|_| StrokeMatchError::Closed)?
    }

    /// Records where the caller's ball came to rest.
    ///
    /// # Errors
    ///
    /// Returns [`StrokeMatchError`] when no match is running or the caller is not in it.
    pub async fn stroke_ball_moved(
        &self,
        caller: PlayerConnectionId,
        position: BallPosition,
    ) -> Result<(), StrokeMatchError> {
        let (reply, receive) = oneshot::channel();
        self.send_stroke(RoomCommand::StrokeBallMoved {
            caller,
            position,
            reply,
        })?;
        receive.await.map_err(|_| StrokeMatchError::Closed)?
    }

    /// Records that a participant holed out, and returns automatic settlement once both have.
    ///
    /// # Errors
    ///
    /// Returns an error when the room is closed or the aggregate rejects the completion.
    pub async fn stroke_hole_out(
        &self,
        caller: PlayerConnectionId,
    ) -> Result<StrokeHoleOutOutcome, StrokeMatchError> {
        let (reply, receive) = oneshot::channel();
        self.send_stroke(RoomCommand::StrokeHoleOut { caller, reply })?;
        receive.await.map_err(|_| StrokeMatchError::Closed)?
    }

    /// Answers the continue-alone offer; returns the settlement when the match ends, or `None`
    /// when the survivor plays on.
    pub async fn stroke_continue_answer(
        &self,
        caller: PlayerConnectionId,
        play_on: bool,
    ) -> Result<Option<CommitStrokeMatch>, StrokeMatchError> {
        let (reply, receive) = oneshot::channel();
        self.send_stroke(RoomCommand::StrokeContinueAnswer {
            caller,
            play_on,
            reply,
        })?;
        receive.await.map_err(|_| StrokeMatchError::Closed)?
    }

    /// Applies any participant's give-up and returns automatic settlement, or `None` while
    /// two or more others play on.
    pub async fn stroke_give_up(
        &self,
        caller: PlayerConnectionId,
    ) -> Result<Option<CommitStrokeMatch>, StrokeMatchError> {
        let (reply, receive) = oneshot::channel();
        self.send_stroke(RoomCommand::StrokeGiveUp { caller, reply })?;
        receive.await.map_err(|_| StrokeMatchError::Closed)?
    }

    /// Applies trusted aggregate persistence output without requiring a connection mapping.
    pub async fn apply_stroke_commit(
        &self,
        result: StrokeMatchResult,
    ) -> Result<StrokeMatchResult, StrokeMatchError> {
        let (reply, receive) = oneshot::channel();
        self.send_stroke(RoomCommand::ApplyStrokeCommit { result, reply })?;
        receive.await.map_err(|_| StrokeMatchError::Closed)?
    }

    /// Replaces any unacknowledged aggregate outcome with a priority no-reward abort.
    pub async fn prioritize_stroke_abort(
        &self,
        reason: MatchAbortReason,
    ) -> Result<Option<AbortStrokeMatch>, StrokeMatchError> {
        let (reply, receive) = oneshot::channel();
        self.send_stroke(RoomCommand::PrioritizeStrokeAbort { reason, reply })?;
        receive.await.map_err(|_| StrokeMatchError::Closed)
    }

    /// Converts any active stroke state to an exact no-reward abort.
    pub async fn abort_stroke(
        &self,
        reason: MatchAbortReason,
    ) -> Result<Option<AbortStrokeMatch>, StrokeMatchError> {
        let (reply, receive) = oneshot::channel();
        self.send_stroke(RoomCommand::AbortStroke { reason, reply })?;
        receive.await.map_err(|_| StrokeMatchError::Closed)
    }

    /// Acknowledges an exact stroke abort by room/match authority.
    pub async fn acknowledge_stroke_abort(
        &self,
        abort: AbortStrokeMatch,
    ) -> Result<(), StrokeMatchError> {
        let (reply, receive) = oneshot::channel();
        self.send_stroke(RoomCommand::AcknowledgeStrokeAbort { abort, reply })?;
        receive.await.map_err(|_| StrokeMatchError::Closed)?
    }

    async fn send_control(&self, command: ControlCommand) -> Result<(), RoomError> {
        timeout(self.control_timeout, self.control.send(command))
            .await
            .map_err(|_| RoomError::Timeout)?
            .map_err(|_| RoomError::Closed)
    }

    /// Removes a dropped connection through the priority control queue.
    ///
    /// This compatibility projection discards the abort output. Lobby cleanup uses
    /// [`Self::disconnect_with_abort`] so persistence callers cannot lose it.
    pub async fn disconnect(
        &self,
        caller: PlayerConnectionId,
    ) -> Result<Option<RoomSnapshot>, RoomError> {
        self.disconnect_with_abort(caller, MatchAbortReason::Disconnect)
            .await
            .map(|outcome| outcome.snapshot)
    }

    /// Atomically produces an idempotent abort before removing the dropped member.
    pub async fn disconnect_with_abort(
        &self,
        caller: PlayerConnectionId,
        reason: MatchAbortReason,
    ) -> Result<RoomDisconnect, RoomError> {
        let (reply, receive) = oneshot::channel();
        self.send_control(ControlCommand::Disconnect {
            caller,
            reason,
            reply,
        })
        .await?;
        receive.await.map_err(|_| RoomError::Closed)?
    }

    /// Shuts down through the priority queue with a bounded deadline.
    ///
    /// Returns the retained idempotent abort for any noncommitted match even when member event
    /// delivery is saturated.
    pub async fn shutdown(&self) -> Result<RoomCloseOutcome, RoomError> {
        let (reply, receive) = oneshot::channel();
        self.send_control(ControlCommand::Shutdown { reply })
            .await?;
        receive.await.map_err(|_| RoomError::Closed)
    }

    #[cfg(test)]
    pub(crate) fn abort_actor_for_test(&self) {
        self._actor_abort.abort();
    }
}

fn map_room_to_stroke(error: RoomError) -> StrokeMatchError {
    match error {
        RoomError::NotMember => StrokeMatchError::NotMember,
        RoomError::QueueFull => StrokeMatchError::QueueFull,
        RoomError::Timeout => StrokeMatchError::Timeout,
        _ => StrokeMatchError::Closed,
    }
}

fn map_room_to_solo(error: RoomError) -> SoloMatchError {
    match error {
        RoomError::QueueFull => SoloMatchError::QueueFull,
        RoomError::Timeout => SoloMatchError::Timeout,
        _ => SoloMatchError::Closed,
    }
}

/// Starts one task that solely owns all mutable room state.
pub fn spawn_room(
    id: RoomId,
    name: RoomName,
    password: Option<RoomPassword>,
    settings: RoomSettings,
    owner: RoomIdentity,
    owner_outbound: impl Into<RoomOutbound>,
    limits: RoomActorLimits,
) -> (RoomHandle, RoomSummary) {
    spawn_room_with_events(
        id,
        name,
        password,
        settings,
        owner,
        owner_outbound,
        CancellationToken::new(),
        limits,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_room_with_events(
    id: RoomId,
    name: RoomName,
    password: Option<RoomPassword>,
    settings: RoomSettings,
    owner: RoomIdentity,
    owner_outbound: impl Into<RoomOutbound>,
    owner_cancellation: CancellationToken,
    limits: RoomActorLimits,
    events: Option<mpsc::Sender<RoomActorEvent>>,
) -> (RoomHandle, RoomSummary) {
    let state = RoomState::new(
        id,
        name,
        password,
        settings,
        owner,
        owner_outbound,
        owner_cancellation,
    );
    spawn_room_state(state, limits, events)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_room_with_terminal_outbox(
    id: RoomId,
    name: RoomName,
    password: Option<RoomPassword>,
    settings: RoomSettings,
    owner: RoomIdentity,
    owner_outbound: impl Into<RoomOutbound>,
    _owner_terminal_outbox: TerminalOutboxSender,
    owner_cancellation: CancellationToken,
    limits: RoomActorLimits,
    events: Option<mpsc::Sender<RoomActorEvent>>,
) -> (RoomHandle, RoomSummary) {
    spawn_room_with_events(
        id,
        name,
        password,
        settings,
        owner,
        owner_outbound,
        owner_cancellation,
        limits,
        events,
    )
}

fn spawn_room_state(
    state: RoomState,
    limits: RoomActorLimits,
    events: Option<mpsc::Sender<RoomActorEvent>>,
) -> (RoomHandle, RoomSummary) {
    let id = state.id;
    let summary = state.summary();
    let (normal, normal_rx) = mpsc::channel(limits.normal_capacity.get());
    let (control, control_rx) = mpsc::channel(limits.control_capacity.get());
    let actor = tokio::spawn(run_room(state, normal_rx, control_rx, events.clone()));
    let actor_abort = actor.abort_handle();
    tokio::spawn(async move {
        let _outcome = actor.await;
        if let Some(events) = events {
            let _ignored = events.send(RoomActorEvent::Closed(id)).await;
        }
    });
    let handle = RoomHandle {
        id,
        normal,
        control,
        control_timeout: limits.control_timeout,
        _actor_abort: actor_abort,
    };
    (handle, summary)
}

async fn run_room(
    mut state: RoomState,
    mut normal: mpsc::Receiver<RoomCommand>,
    mut control: mpsc::Receiver<ControlCommand>,
    events: Option<mpsc::Sender<RoomActorEvent>>,
) {
    let mut open = true;
    while open {
        let scheduled = state.deadlines.next();
        let deadline = scheduled.map_or_else(Instant::now, |deadline| deadline.at);
        let sleeper = sleep_until(deadline);
        tokio::pin!(sleeper);
        tokio::select! {
            biased;
            () = &mut sleeper, if scheduled.is_some() => {
                if let Some(deadline) = scheduled {
                    let was_in_game = state.match_active();
                    let _work = state.handle_deadline(deadline.kind);
                    publish_match_state(&state, was_in_game, events.as_ref());
                }
            }
            command = control.recv() => match command {
                Some(ControlCommand::Disconnect { caller, reason, reply }) => {
                    let result = if state.member_index(caller).is_none() {
                        Err(RoomError::NotMember)
                    } else {
                        let outcome = state.disconnect_outcome(caller, reason);
                        // If the disconnected connection owned the queued persistence event,
                        // transfer that exact work to the surviving participant after removal.
                        // The repository operation remains single-shot; only its coordinator
                        // changes.
                        let coordinator_left =
                            state.stroke_persistence_recipient == Some(caller);
                        let abort = match outcome {
                            RoomCloseOutcome::M5Abort { request, .. } => Some(request),
                            _ => None,
                        };
                        state.remove(caller).map(|snapshot| {
                            if coordinator_left
                                && let Some(work) = state.pending_stroke_persistence
                            {
                                state.stroke_persistence_recipient = None;
                                state.stroke_persistence_event_delivered = false;
                                let _ = state.request_stroke_persistence(work, None);
                            }
                            let retain_for_persistence = snapshot.is_none()
                                && state.pending_stroke_persistence.is_some();
                            RoomDisconnect {
                                snapshot,
                                retain_for_persistence,
                                outcome,
                                abort,
                            }
                        })
                    };
                    if let Ok(outcome) = &result {
                        open = outcome.snapshot.is_some() || outcome.retain_for_persistence;
                        after_mutation(&state, outcome.snapshot.as_ref(), events.as_ref());
                    }
                    let _ignored = reply.send(result);
                }
                Some(ControlCommand::Shutdown { reply }) => {
                    let outcome = state.shutdown_outcome();
                    for member in &state.members {
                        let _delivered = state.deliver(member, RoomEvent::Closed);
                    }
                    let _ignored = reply.send(outcome);
                    open = false;
                }
                None => {
                    if normal.is_closed() { open = false; }
                }
            },
            command = normal.recv() => match command {
                Some(command) => {
                    let was_in_game = state.match_active();
                    open = handle_normal(&mut state, command, events.as_ref()).await;
                    publish_match_state(&state, was_in_game, events.as_ref());
                }
                None => {
                    if control.is_closed() { open = false; }
                }
            },
        }
    }
}

async fn handle_normal(
    state: &mut RoomState,
    command: RoomCommand,
    events: Option<&mpsc::Sender<RoomActorEvent>>,
) -> bool {
    match command {
        RoomCommand::Join {
            identity,
            password,
            outbound,
            cancellation,
            reply,
        } => {
            let result =
                state.join_with_cancellation(identity, password.as_ref(), outbound, cancellation);
            if let Ok(snapshot) = &result {
                after_mutation(state, Some(snapshot), events);
            }
            let _ignored = reply.send(result);
            true
        }
        RoomCommand::Leave { caller, reply } => {
            let result = if state.match_active() {
                Err(RoomError::MatchActive)
            } else {
                state.remove(caller)
            };
            let mut open = true;
            if let Ok(snapshot) = &result {
                open = snapshot.is_some();
                after_mutation(state, snapshot.as_ref(), events);
            }
            let _ignored = reply.send(result);
            open
        }
        RoomCommand::Settings {
            caller,
            settings,
            reply,
        } => {
            let result = state.update_settings(caller, settings);
            if let Ok(snapshot) = &result {
                after_mutation(state, Some(snapshot), events);
            }
            let _ignored = reply.send(result);
            true
        }
        RoomCommand::RoomUpdate {
            caller,
            settings,
            name,
            password,
            reply,
        } => {
            let result = state.update_room(caller, settings, name, password);
            if let Ok(snapshot) = &result {
                after_mutation(state, Some(snapshot), events);
                state.broadcast_settings_changed(snapshot);
            }
            let _ignored = reply.send(result);
            true
        }
        RoomCommand::Team {
            caller,
            team,
            reply,
        } => {
            let result = state.change_team(caller, team);
            if let Ok(snapshot) = &result {
                after_mutation(state, Some(snapshot), events);
            }
            let _ignored = reply.send(result);
            true
        }
        RoomCommand::Ready {
            caller,
            ready,
            reply,
        } => {
            let result = state.set_ready(caller, ready);
            if let Ok(snapshot) = &result {
                after_mutation(state, Some(snapshot), events);
            }
            let _ignored = reply.send(result);
            true
        }
        RoomCommand::Chat {
            caller,
            text,
            reply,
        } => {
            let _ignored = reply.send(state.chat(caller, text));
            true
        }
        RoomCommand::TeamChat {
            caller,
            message,
            reply,
        } => {
            let _ignored = reply.send(state.team_chat(caller, message));
            true
        }
        RoomCommand::SaleShop {
            caller,
            command,
            reply,
        } => {
            let result = state.sale_shop(caller, command);
            let _ignored = reply.send(result);
            true
        }
        RoomCommand::Tourney {
            caller,
            command,
            reply,
        } => {
            let result = state.tourney_command(caller, command);
            let _ignored = reply.send(result);
            true
        }
        RoomCommand::EquipmentAnnounce { announce, reply } => {
            state.announce_equipment(announce);
            let _ignored = reply.send(Ok(()));
            true
        }
        RoomCommand::TreasureBonus {
            caller,
            bonus,
            reply,
        } => {
            let _ignored = reply.send(state.add_treasure_bonus(caller, bonus));
            true
        }
        RoomCommand::Atmosphere {
            weather,
            wind,
            reply,
        } => {
            state.atmosphere(weather, wind);
            let _ignored = reply.send(Ok(()));
            true
        }
        RoomCommand::UpdateMemberProjection {
            caller,
            card,
            character_id,
            character_iff_id,
            reply,
        } => {
            let result =
                state.update_member_projection(caller, card, character_id, character_iff_id);
            if let Ok(snapshot) = &result {
                after_mutation(state, Some(snapshot), events);
            }
            let _ignored = reply.send(result);
            true
        }
        RoomCommand::Kick {
            caller,
            target,
            reply,
        } => {
            let result = state.kick(caller, target);
            if let Ok(snapshot) = &result {
                after_mutation(state, Some(snapshot), events);
            }
            let _ignored = reply.send(result);
            true
        }
        RoomCommand::State { reply } => {
            let _ignored = reply.send(state.snapshot());
            true
        }
        RoomCommand::PrepareSoloStart {
            caller,
            plan,
            reply,
        } => {
            let _ignored = reply.send(state.prepare_solo_start(caller, plan));
            true
        }
        RoomCommand::ConfirmSoloBegin {
            caller,
            match_id,
            result_key,
            reply,
        } => {
            let _ignored = reply.send(state.confirm_solo_begin(caller, match_id, result_key));
            true
        }
        RoomCommand::CancelSoloBegin {
            caller,
            match_id,
            result_key,
            reply,
        } => {
            let _ignored = reply.send(state.cancel_solo_begin(caller, match_id, result_key));
            true
        }
        RoomCommand::SoloLoading {
            caller,
            loading,
            reply,
        } => {
            let _ignored = reply.send(state.solo_loading_complete(caller, loading));
            true
        }
        RoomCommand::SoloAction {
            caller,
            action,
            reply,
        } => {
            let _ignored = reply.send(state.solo_action(caller, action));
            true
        }
        RoomCommand::SoloResult {
            caller,
            result,
            reply,
        } => {
            let _ignored = reply.send(state.solo_result(caller, result));
            true
        }
        RoomCommand::SoloHoleOut { caller, reply } => {
            let _ignored = reply.send(state.solo_hole_out(caller));
            true
        }
        RoomCommand::ReportSoloPang {
            caller,
            sample,
            reply,
        } => {
            let _ignored = reply.send(
                state
                    .solo_card(caller)
                    .and_then(|card| card.report_pang(sample)),
            );
            true
        }
        RoomCommand::PrepareSoloFinish { caller, reply } => {
            let _ignored = reply.send(state.prepare_solo_finish(caller));
            true
        }
        RoomCommand::ApplySoloCommit {
            caller,
            result,
            reply,
        } => {
            let _ignored = reply.send(state.apply_solo_commit(caller, result));
            true
        }
        RoomCommand::AbortSolo {
            caller,
            reason,
            reply,
        } => {
            let _ignored = reply.send(state.abort_solo(caller, reason));
            true
        }
        RoomCommand::AcknowledgeSoloAbort {
            caller,
            abort,
            reply,
        } => {
            let _ignored = reply.send(state.acknowledge_solo_abort(caller, abort));
            true
        }
        RoomCommand::PrepareStrokeStart {
            caller,
            plan,
            reply,
        } => {
            let _ignored = reply.send(state.prepare_stroke_start(caller, plan));
            true
        }
        RoomCommand::ConfirmStrokeBegin {
            caller,
            match_id,
            result_key,
            reply,
        } => {
            let _ignored = reply.send(state.confirm_stroke_begin(caller, match_id, result_key));
            true
        }
        RoomCommand::CancelStrokeBegin {
            caller,
            match_id,
            result_key,
            reply,
        } => {
            let _ignored = reply.send(state.cancel_stroke_begin(caller, match_id, result_key));
            true
        }
        RoomCommand::StrokeLoading {
            caller,
            loading,
            reply,
        } => {
            let _ignored = reply.send(state.stroke_loading_complete(caller, loading));
            true
        }
        RoomCommand::ConfirmStrokeInGame { mark, reply } => {
            let _ignored = reply.send(state.confirm_stroke_in_game(mark));
            true
        }
        RoomCommand::StrokeAction {
            caller,
            action,
            reply,
        } => {
            let _ignored = reply.send(state.stroke_action(caller, action));
            true
        }
        RoomCommand::StrokeResult {
            caller,
            result,
            reply,
        } => {
            let _ignored = reply.send(state.stroke_result(caller, result));
            true
        }
        RoomCommand::StrokeHoleOut { caller, reply } => {
            let _ignored = reply.send(state.stroke_hole_out(caller));
            true
        }
        RoomCommand::RetailRelay {
            caller,
            relay,
            reply,
        } => {
            let _ignored = reply.send(state.retail_relay(caller, relay));
            true
        }
        RoomCommand::RetailLoadProgress {
            caller,
            progress,
            reply,
        } => {
            let _ignored = reply.send(state.retail_load_progress(caller, progress));
            true
        }
        RoomCommand::StrokeHoleInfo {
            caller,
            tee,
            pin,
            reply,
        } => {
            let _ignored = reply.send(state.stroke.hole_info(caller, tee, pin));
            true
        }
        RoomCommand::StrokeBallMoved {
            caller,
            position,
            reply,
        } => {
            let _ignored = reply.send(state.stroke.ball_moved(caller, position));
            true
        }
        RoomCommand::StrokeContinueAnswer {
            caller,
            play_on,
            reply,
        } => {
            let _ignored = reply.send(state.stroke_continue_answer(caller, play_on));
            true
        }
        RoomCommand::StrokeGiveUp { caller, reply } => {
            let _ignored = reply.send(state.stroke_give_up(caller));
            true
        }
        RoomCommand::ApplyStrokeCommit { result, reply } => {
            let result = state.apply_stroke_commit(result).await;
            let open = result.is_err() || !state.members.is_empty();
            let _ignored = reply.send(result);
            open
        }
        RoomCommand::PrioritizeStrokeAbort { reason, reply } => {
            let abort = state.prioritize_and_claim_stroke_abort(reason);
            let _ignored = reply.send(abort);
            true
        }
        RoomCommand::AbortStroke { reason, reply } => {
            let _ignored = reply.send(state.abort_stroke(reason));
            true
        }
        RoomCommand::AcknowledgeStrokeAbort { abort, reply } => {
            let result = state.acknowledge_stroke_abort(abort);
            let open = result.is_err() || !state.members.is_empty();
            let _ignored = reply.send(result);
            open
        }
    }
}

/// Tells the lobby the room's summary when a match started or ended, so the room list shows
/// whether it is playing (SuperSS updates the room on start, `room_grand_prix.cpp:574`, `:646`).
fn publish_match_state(
    state: &RoomState,
    was_in_game: bool,
    events: Option<&mpsc::Sender<RoomActorEvent>>,
) {
    if state.match_active() != was_in_game
        && let Some(events) = events
    {
        let _ignored = events.try_send(RoomActorEvent::Summary(state.summary()));
    }
}

fn after_mutation(
    state: &RoomState,
    snapshot: Option<&RoomSnapshot>,
    events: Option<&mpsc::Sender<RoomActorEvent>>,
) {
    if let Some(snapshot) = snapshot {
        state.broadcast_snapshot(snapshot);
        if let Some(events) = events {
            let _ignored = events.try_send(RoomActorEvent::Summary(snapshot.summary().clone()));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use pangya_domain::{
        CatalogFingerprint, CourseId, MatchPlan, MatchSeed, ServerBalances, SoloReward,
        StrokeCount, StrokeParticipant, StrokePlayerResult, StrokeRosterOrder,
        synthetic_stroke_player_reward_v1,
    };
    use pangya_protocol::Lie;
    use proptest::prelude::*;
    use uuid::Uuid;

    use super::*;
    use crate::match_state::deterministic_conditions;

    #[test]
    fn paused_stroke_clocks_never_fire_and_resume_shifted_by_the_pause() {
        let start = Instant::now();
        let mut deadlines = DeadlineScheduler {
            stroke_turn: Some((start + Duration::from_secs(60), 3)),
            stroke_game: Some((start + Duration::from_secs(300), 1)),
            ..DeadlineScheduler::default()
        };
        assert!(deadlines.pause_stroke(start));
        assert!(
            deadlines.next().is_none(),
            "no stroke deadline fires while paused"
        );
        assert!(
            !deadlines.pause_stroke(start),
            "a paused match cannot pause again"
        );
        let resumed = start + Duration::from_secs(45);
        assert!(deadlines.resume_stroke(resumed));
        assert!(
            !deadlines.resume_stroke(resumed),
            "a running match cannot resume"
        );
        let next = deadlines.next().expect("turn deadline is back");
        assert_eq!(next.kind, MatchDeadlineKind::StrokeTurn(3));
        assert_eq!(next.at, start + Duration::from_secs(105));
        assert_eq!(
            deadlines.stroke_game.map(|(at, _)| at),
            Some(start + Duration::from_secs(345))
        );
    }

    #[test]
    fn a_stroke_match_accepts_three_pauses() {
        let now = Instant::now();
        let mut deadlines = DeadlineScheduler::default();
        for _ in 0..MAX_STROKE_PAUSES {
            assert!(deadlines.pause_stroke(now));
            assert!(deadlines.resume_stroke(now));
        }
        assert!(
            !deadlines.pause_stroke(now),
            "SuperSS refuses a fourth pause"
        );
        deadlines.clear_stroke();
        assert!(
            deadlines.pause_stroke(now),
            "a new match starts with no pauses used"
        );
    }

    fn id(value: u64) -> PlayerConnectionId {
        PlayerConnectionId::new(value).unwrap_or_else(|_| unreachable!())
    }

    fn identity(value: u64) -> RoomIdentity {
        RoomIdentity {
            connection_id: id(value),
            account_id: AccountId::new(i64::try_from(value).unwrap_or(1))
                .unwrap_or_else(|_| unreachable!()),
            game_master: false,
            nickname: Nickname::parse(&format!("Player{value}")).unwrap_or_else(|_| unreachable!()),
            character_id: None,
            character_iff_id: None,
            card: pangya_domain::MemberCard::default(),
        }
    }

    fn solo_plan(account_id: AccountId, timeout: Duration, max_strokes: u8) -> SoloStartPlan {
        let seed = MatchSeed::new([0; 32]);
        let (weather, wind) = deterministic_conditions(seed).unwrap_or_else(|_| unreachable!());
        SoloStartPlan::new(
            BeginSoloMatch::new(
                MatchId::new(Uuid::from_u128(101)),
                MatchResultKey::new(Uuid::from_u128(102)),
                account_id,
                MatchPlan::with_holes(CourseId::new(1).unwrap_or_else(|_| unreachable!()), 1, 0, 4)
                    .unwrap_or_else(|_| unreachable!()),
                CatalogFingerprint::new([3; 32]),
                seed,
                weather,
                wind,
            ),
            timeout,
            max_strokes,
        )
        .unwrap_or_else(|_| unreachable!())
    }

    fn stroke_plan(
        first: &RoomIdentity,
        second: &RoomIdentity,
        loading: Duration,
        turn: Duration,
        game: Duration,
        max_strokes: u8,
    ) -> StrokeStartPlan {
        let seed = MatchSeed::new([0; 32]);
        let (weather, wind) = deterministic_conditions(seed).unwrap_or_else(|_| unreachable!());
        let begin = BeginStrokeMatch::new(
            MatchId::new(Uuid::from_u128(201)),
            MatchResultKey::new(Uuid::from_u128(202)),
            [
                StrokeParticipant::new(
                    first.account_id,
                    StrokeRosterOrder::First,
                    MatchResultKey::new(Uuid::from_u128(203)),
                ),
                StrokeParticipant::new(
                    second.account_id,
                    StrokeRosterOrder::Second,
                    MatchResultKey::new(Uuid::from_u128(204)),
                ),
            ],
            MatchPlan::with_holes(CourseId::new(1).unwrap_or_else(|_| unreachable!()), 1, 0, 4)
                .unwrap_or_else(|_| unreachable!()),
            CatalogFingerprint::new([3; 32]),
            seed,
            weather,
            wind,
        )
        .unwrap_or_else(|_| unreachable!());
        StrokeStartPlan::new(
            begin,
            [first.connection_id, second.connection_id],
            loading,
            turn,
            game,
            max_strokes,
        )
        .unwrap_or_else(|_| unreachable!())
    }

    fn multi_hole_stroke_plan(first: &RoomIdentity, second: &RoomIdentity) -> StrokeStartPlan {
        stroke_plan_with_holes(first, second, 2, 3)
    }

    fn stroke_plan_with_holes(
        first: &RoomIdentity,
        second: &RoomIdentity,
        holes: u8,
        max_strokes: u8,
    ) -> StrokeStartPlan {
        let seed = MatchSeed::new([0; 32]);
        let (weather, wind) = deterministic_conditions(seed).unwrap_or_else(|_| unreachable!());
        let begin = BeginStrokeMatch::new(
            MatchId::new(Uuid::from_u128(205)),
            MatchResultKey::new(Uuid::from_u128(206)),
            [
                StrokeParticipant::new(
                    first.account_id,
                    StrokeRosterOrder::First,
                    MatchResultKey::new(Uuid::from_u128(207)),
                ),
                StrokeParticipant::new(
                    second.account_id,
                    StrokeRosterOrder::Second,
                    MatchResultKey::new(Uuid::from_u128(208)),
                ),
            ],
            MatchPlan::with_holes(
                CourseId::new(1).unwrap_or_else(|_| unreachable!()),
                holes,
                0,
                4,
            )
            .unwrap_or_else(|_| unreachable!()),
            CatalogFingerprint::new([3; 32]),
            seed,
            weather,
            wind,
        )
        .unwrap_or_else(|_| unreachable!());
        StrokeStartPlan::new(
            begin,
            [first.connection_id, second.connection_id],
            Duration::from_secs(5),
            Duration::from_secs(5),
            Duration::from_secs(30),
            max_strokes,
        )
        .unwrap_or_else(|_| unreachable!())
    }

    fn persisted_stroke(commit: CommitStrokeMatch) -> StrokeMatchResult {
        let players = [0_usize, 1_usize].map(|index| {
            let input = commit.players()[index];
            let reward = synthetic_stroke_player_reward_v1(commit.config(), input).expect("reward");
            StrokePlayerResult::new(input, reward, ServerBalances::from_persisted(100, 100))
        });
        StrokeMatchResult::new(commit.match_id(), commit.result_key(), players)
    }

    #[tokio::test]
    async fn terminal_pending_delivery_protects_full_queue_until_ack() {
        let first = identity(1);
        let second = identity(2);
        let (outbound, mut events) = RoomOutbound::ordered(1);
        let cancellation = CancellationToken::new();
        let (second_tx, mut second_events) = mpsc::channel(8);
        let mut state = RoomState::new(
            RoomId::new(61).expect("room"),
            RoomName::parse("terminal-pending").expect("name"),
            None,
            RoomSettings::new(2).expect("settings"),
            first.clone(),
            outbound.clone(),
            cancellation.clone(),
        );
        state.join(second.clone(), None, second_tx).expect("join");
        let plan = stroke_plan(
            &first,
            &second,
            Duration::from_secs(5),
            Duration::from_secs(5),
            Duration::from_secs(30),
            3,
        );
        state.set_ready(first.connection_id, true).expect("ready");
        state.set_ready(second.connection_id, true).expect("ready");
        playing_stroke_room(&mut state, &plan);
        while events.try_recv().is_ok() {}
        while second_events.try_recv().is_ok() {}
        // Setup broadcasts may have exercised the tiny queue. Start the post-commit assertion
        // with a live session token, independent of that setup backpressure.
        state.members[0].cancellation = CancellationToken::new();
        let cancellation = state.members[0].cancellation.clone();

        // Post-commit, the reserved queue is full in order: one preceding event and 0x0066.
        assert!(outbound.try_send(RoomEvent::Closed));
        let commit = state
            .stroke
            .give_up(first.connection_id)
            .ok()
            .flatten()
            .expect("settlement");
        let result = persisted_stroke(commit);
        state
            .apply_stroke_commit(result)
            .await
            .expect("apply settlement");
        assert!(outbound.terminal_pending_delivery());
        assert!(!state.deliver(&state.members[0], RoomEvent::Closed));
        assert!(
            !cancellation.is_cancelled(),
            "ordinary backpressure must not cancel before terminal ACK"
        );

        assert_eq!(events.recv().await, Some(RoomEvent::Closed));
        assert_eq!(
            events.recv().await,
            Some(RoomEvent::StrokeCommittedWithGeneration {
                result,
                generation: 1,
            })
        );
        outbound.acknowledge_terminal_delivery(2);
        assert!(outbound.terminal_pending_delivery());
        outbound.acknowledge_terminal_delivery(1);
        assert!(!outbound.terminal_pending_delivery());
    }

    #[tokio::test]
    async fn ordered_outbox_reserves_terminal_slot_and_keeps_sequence() {
        let (outbound, mut events) = RoomOutbound::ordered(2);
        let first = identity(1);
        let second = identity(2);
        let mut state = RoomState::new(
            RoomId::new(60).expect("room"),
            RoomName::parse("ordered-outbox").expect("name"),
            None,
            RoomSettings::new(2).expect("settings"),
            first.clone(),
            outbound.clone(),
            CancellationToken::new(),
        );
        let (second_outbound, mut second_events) = RoomOutbound::ordered(2);
        state
            .join(second.clone(), None, second_outbound)
            .expect("join");
        let plan = stroke_plan(
            &first,
            &second,
            Duration::from_secs(5),
            Duration::from_secs(5),
            Duration::from_secs(30),
            3,
        );
        state.set_ready(first.connection_id, true).expect("ready");
        state.set_ready(second.connection_id, true).expect("ready");
        playing_stroke_room(&mut state, &plan);
        while events.try_recv().is_ok() {}
        while second_events.try_recv().is_ok() {}
        let commit = state
            .stroke
            .give_up(first.connection_id)
            .ok()
            .flatten()
            .expect("settlement");
        let result = persisted_stroke(commit);
        let delivery = TerminalDelivery {
            result,
            generation: 7,
        };
        assert!(outbound.try_send(RoomEvent::Closed));
        assert!(outbound.try_send(RoomEvent::Closed));
        assert!(
            !outbound.try_send(RoomEvent::Closed),
            "ordinary event consumed terminal reserve"
        );
        assert!(
            outbound
                .send_terminal(&CancellationToken::new(), delivery)
                .await
        );
        assert_eq!(events.recv().await, Some(RoomEvent::Closed));
        assert_eq!(events.recv().await, Some(RoomEvent::Closed));
        assert_eq!(
            events.recv().await,
            Some(RoomEvent::StrokeCommittedWithGeneration {
                result,
                generation: 7
            })
        );
        // Consuming the ordered marker is not an ACK. A failed socket write leaves the retained
        // payload eligible for an idempotent retry, while a later socket success clears it.
        outbound.begin_terminal_delivery(7);
        assert!(
            outbound
                .send_terminal(&CancellationToken::new(), delivery)
                .await
        );
        assert_eq!(
            events.recv().await,
            Some(RoomEvent::StrokeCommittedWithGeneration {
                result,
                generation: 7
            })
        );
        outbound.begin_terminal_delivery(7);
        outbound.acknowledge_terminal_delivery(7);
        assert!(!outbound.terminal_pending_delivery());
    }

    fn playing_stroke_room(state: &mut RoomState, plan: &StrokeStartPlan) {
        let roster = plan.roster_seats();
        state
            .prepare_stroke_start(roster[0], plan.clone())
            .expect("prepare stroke");
        state
            .confirm_stroke_begin(
                roster[0],
                plan.begin().match_id(),
                plan.begin().result_key(),
            )
            .expect("confirm stroke");
        let loading = StrokeLoadingComplete::new(100).expect("loading");
        state
            .stroke_loading_complete(roster[0], loading)
            .expect("first load");
        let StrokeLoadingOutcome::PersistenceRequired(mark) = state
            .stroke_loading_complete(roster[1], loading)
            .expect("second load")
        else {
            unreachable!()
        };
        state.confirm_stroke_in_game(mark).expect("in game");
    }

    fn state(
        capacity: u8,
        password: Option<RoomPassword>,
    ) -> (RoomState, mpsc::Receiver<RoomEvent>) {
        let (tx, rx) = mpsc::channel(64);
        (
            RoomState::new(
                RoomId::new(1).unwrap_or_else(|_| unreachable!()),
                RoomName::parse("room").unwrap_or_else(|_| unreachable!()),
                password,
                RoomSettings::new(capacity).unwrap_or_else(|_| unreachable!()),
                identity(1),
                tx,
                CancellationToken::new(),
            ),
            rx,
        )
    }

    #[test]
    fn a_three_way_turn_timeout_drops_the_stalled_player_tells_the_others_and_passes_the_turn() {
        let members = [identity(1), identity(2), identity(3)];
        let (mut state, mut first_events) = state(3, None);
        let (second_tx, mut second_events) = mpsc::channel(64);
        let (third_tx, mut third_events) = mpsc::channel(64);
        assert!(state.join(members[1].clone(), None, second_tx).is_ok());
        assert!(state.join(members[2].clone(), None, third_tx).is_ok());
        for member in &members {
            assert!(state.set_ready(member.connection_id, true).is_ok());
        }
        let seed = MatchSeed::new([0; 32]);
        let (weather, wind) = deterministic_conditions(seed).unwrap_or_else(|_| unreachable!());
        let participants: Vec<_> = members
            .iter()
            .enumerate()
            .map(|(index, member)| {
                StrokeParticipant::new(
                    member.account_id,
                    StrokeRosterOrder::from_index(index).unwrap_or_else(|| unreachable!()),
                    MatchResultKey::new(Uuid::from_u128(300 + index as u128)),
                )
            })
            .collect();
        let begin = BeginStrokeMatch::new(
            MatchId::new(Uuid::from_u128(298)),
            MatchResultKey::new(Uuid::from_u128(299)),
            StrokeSeats::from_slice(&participants).unwrap_or_else(|_| unreachable!()),
            MatchPlan::with_holes(CourseId::new(1).unwrap_or_else(|_| unreachable!()), 1, 0, 4)
                .unwrap_or_else(|_| unreachable!()),
            CatalogFingerprint::new([3; 32]),
            seed,
            weather,
            wind,
        )
        .unwrap_or_else(|_| unreachable!());
        let roster: Vec<_> = members.iter().map(|member| member.connection_id).collect();
        let plan = StrokeStartPlan::new(
            begin,
            StrokeSeats::from_slice(&roster).unwrap_or_else(|_| unreachable!()),
            Duration::from_secs(5),
            Duration::from_secs(5),
            Duration::from_secs(30),
            3,
        )
        .unwrap_or_else(|_| unreachable!());
        state
            .prepare_stroke_start(roster[0], plan.clone())
            .expect("prepare stroke");
        state
            .confirm_stroke_begin(
                roster[0],
                plan.begin().match_id(),
                plan.begin().result_key(),
            )
            .expect("confirm stroke");
        let loading = StrokeLoadingComplete::new(100).expect("loading");
        let mut mark = None;
        for connection_id in &roster {
            if let Ok(StrokeLoadingOutcome::PersistenceRequired(required)) =
                state.stroke_loading_complete(*connection_id, loading)
            {
                mark = Some(required);
            }
        }
        state
            .confirm_stroke_in_game(mark.expect("everyone loaded"))
            .expect("in game");
        while first_events.try_recv().is_ok() {}
        while second_events.try_recv().is_ok() {}
        while third_events.try_recv().is_ok() {}

        let generation = state.stroke.turn_generation().expect("turn generation");
        assert_eq!(
            state.handle_deadline(MatchDeadlineKind::StrokeTurn(generation)),
            RoomCloseOutcome::None,
            "two players remain, so nothing settles"
        );
        let left = |event: &RoomEvent| matches!(event, RoomEvent::MatchParticipantLeft { from, .. } if *from == roster[0]);
        let turn_to_second = |event: &RoomEvent| {
            matches!(
                event,
                RoomEvent::StrokeTurn(StrokeMatchPhase::AwaitAction { active, .. })
                    if *active == roster[1]
            )
        };
        let first: Vec<_> = std::iter::from_fn(|| first_events.try_recv().ok()).collect();
        assert!(
            !first.iter().any(left),
            "the stalled player is not told it left"
        );
        assert!(
            first.contains(&RoomEvent::TurnTimedOut),
            "the stalled player is dropped: {first:?}"
        );
        for (who, events) in [
            (
                "second",
                std::iter::from_fn(|| second_events.try_recv().ok()).collect::<Vec<_>>(),
            ),
            (
                "third",
                std::iter::from_fn(|| third_events.try_recv().ok()).collect::<Vec<_>>(),
            ),
        ] {
            let left_at = events.iter().position(left);
            let turn_at = events.iter().position(turn_to_second);
            assert!(
                matches!((left_at, turn_at), (Some(l), Some(t)) if l < t),
                "{who} is told who left, then the turn passes: {events:?}"
            );
        }
    }

    #[test]
    fn a_leaver_past_hole_three_of_eighteen_gets_the_survivor_the_offer_and_its_answer_plays_on() {
        let first = identity(1);
        let second = identity(2);
        let (mut state, mut events) = state(2, None);
        let (second_tx, _second_events) = mpsc::channel(64);
        assert!(state.join(second.clone(), None, second_tx).is_ok());
        assert!(state.set_ready(first.connection_id, true).is_ok());
        assert!(state.set_ready(second.connection_id, true).is_ok());
        let plan = stroke_plan_with_holes(&first, &second, 18, 30);
        playing_stroke_room(&mut state, &plan);
        for _ in 1..4 {
            for member in [&first, &second] {
                let action = StrokeShotAction::new(1, 1, 10.0, 0.0, 0.0, 0.0)
                    .unwrap_or_else(|_| unreachable!());
                let result = StrokeShotResult::new(1, 0.0, 0.0, 0.0, Lie::Fairway, true)
                    .unwrap_or_else(|_| unreachable!());
                assert!(state.stroke_action(member.connection_id, action).is_ok());
                assert!(state.stroke_result(member.connection_id, result).is_ok());
            }
        }
        while events.try_recv().is_ok() {}

        assert_eq!(
            state.disconnect_outcome(second.connection_id, MatchAbortReason::Disconnect),
            RoomCloseOutcome::None,
            "the match does not settle while the offer is open"
        );
        let received: Vec<_> = std::iter::from_fn(|| events.try_recv().ok()).collect();
        assert!(
            received.contains(&RoomEvent::StrokeContinueOffer),
            "the survivor is offered to play on: {received:?}"
        );
        assert_eq!(
            state.stroke_continue_answer(first.connection_id, true),
            Ok(None)
        );
        let received: Vec<_> = std::iter::from_fn(|| events.try_recv().ok()).collect();
        assert!(
            received.iter().any(|event| matches!(
                event,
                RoomEvent::StrokeTurn(StrokeMatchPhase::AwaitAction { active, hole: 4, .. })
                    if *active == first.connection_id
            )),
            "playing on hands the survivor the turn: {received:?}"
        );
    }

    #[test]
    fn advancing_to_next_hole_broadcasts_a_turn_event_even_when_the_opening_player_is_unchanged() {
        let first = identity(1);
        let second = identity(2);
        let (mut state, mut events) = state(2, None);
        let (second_tx, _second_events) = mpsc::channel(64);
        assert!(state.join(second.clone(), None, second_tx).is_ok());
        assert!(state.set_ready(first.connection_id, true).is_ok());
        assert!(state.set_ready(second.connection_id, true).is_ok());
        let plan = multi_hole_stroke_plan(&first, &second);
        playing_stroke_room(&mut state, &plan);
        while events.try_recv().is_ok() {}

        let action = |sequence| {
            StrokeShotAction::new(sequence, 1, 10.0, 0.0, 0.0, 0.0)
                .unwrap_or_else(|_| unreachable!())
        };
        let result = |sequence| {
            StrokeShotResult::new(sequence, 0.0, 0.0, 0.0, Lie::Fairway, false)
                .unwrap_or_else(|_| unreachable!())
        };
        assert_eq!(
            state.stroke_action(first.connection_id, action(1)),
            Ok(RelayDisposition::Accepted)
        );
        assert_eq!(
            state
                .stroke_result(first.connection_id, result(1))
                .map(|outcome| (outcome.disposition(), outcome.settlement())),
            Ok((RelayDisposition::Accepted, None))
        );
        assert_eq!(
            state.stroke_action(second.connection_id, action(1)),
            Ok(RelayDisposition::Accepted)
        );
        assert_eq!(
            state
                .stroke_result(second.connection_id, result(1))
                .map(|outcome| (outcome.disposition(), outcome.settlement())),
            Ok((RelayDisposition::Accepted, None))
        );
        assert_eq!(
            state.stroke_hole_out(first.connection_id),
            Ok(StrokeHoleOutOutcome::Waiting)
        );
        assert_eq!(
            state.stroke_hole_out(second.connection_id),
            Ok(StrokeHoleOutOutcome::Waiting)
        );

        let turns: Vec<_> =
            std::iter::from_fn(|| events.try_recv().ok())
                .filter_map(|event| match event {
                    RoomEvent::StrokeTurn(StrokeMatchPhase::AwaitAction {
                        hole, active, ..
                    }) if hole == 2 => Some((hole, active)),
                    _ => None,
                })
                .collect();
        assert_eq!(turns, vec![(2, first.connection_id)]);
    }

    #[test]
    fn pure_rejections_do_not_mutate_and_invariants_hold() {
        let password = RoomPassword::parse("secret").ok();
        let (mut state, _rx) = state(2, password);
        let before = state.snapshot();
        let (tx, _rx2) = mpsc::channel(1);
        let wrong = RoomPassword::parse("wrong").ok();
        assert_eq!(
            state.join(identity(2), wrong.as_ref(), tx.clone()),
            Err(RoomError::InvalidPassword)
        );
        assert_eq!(state.snapshot(), before);
        let correct = RoomPassword::parse("secret").ok();
        assert!(
            state
                .join(identity(2), correct.as_ref(), tx.clone())
                .is_ok()
        );
        let full = state.snapshot();
        assert_eq!(
            state.join(identity(3), correct.as_ref(), tx),
            Err(RoomError::Full)
        );
        assert_eq!(state.snapshot(), full);
        assert_eq!(full.members().len(), 2);
        assert_eq!(
            full.members()
                .iter()
                .filter(|member| member.is_owner())
                .count(),
            1
        );
    }

    #[test]
    fn pure_projection_refresh_replaces_character_and_card_atomically() {
        let (mut state, _rx) = state(2, None);
        let fresh_character = CharacterId::new(99).unwrap_or_else(|_| unreachable!());
        let fresh_card = MemberCard {
            club_set_uid: 1234,
            club_set_iff_id: 0x1a00_0001,
            ..MemberCard::default()
        };
        let snapshot = state
            .update_member_projection(
                id(1),
                fresh_card.clone(),
                Some(fresh_character),
                Some(0x0400_0001),
            )
            .expect("projection refresh");
        let member = snapshot.members().first().expect("owner");
        assert_eq!(member.card(), &fresh_card);
        assert_eq!(member.character_id(), Some(fresh_character));
        assert_eq!(member.character_iff_id(), Some(0x0400_0001));
    }

    #[test]
    fn pure_owner_transfer_is_longest_present_and_authz_is_stable() {
        let (mut state, _rx) = state(4, None);
        let (tx, _receiver) = mpsc::channel(8);
        assert!(state.join(identity(3), None, tx.clone()).is_ok());
        assert!(state.join(identity(2), None, tx).is_ok());
        let before = state.snapshot();
        assert_eq!(
            state.update_settings(
                id(3),
                RoomSettings::new(3).unwrap_or_else(|_| unreachable!())
            ),
            Err(RoomError::NotOwner)
        );
        assert_eq!(state.snapshot(), before);
        let snapshot = state
            .remove(id(1))
            .ok()
            .flatten()
            .unwrap_or_else(|| unreachable!());
        let owner = snapshot
            .members()
            .iter()
            .find(|member| member.is_owner())
            .map(MemberSnapshot::connection_id);
        assert_eq!(owner, Some(id(3)));
        assert_eq!(
            snapshot
                .members()
                .iter()
                .map(MemberSnapshot::connection_id)
                .collect::<std::collections::HashSet<_>>()
                .len(),
            snapshot.members().len()
        );
    }

    /// The artifact is the departing master's item and mana (SuperSS-Dev
    /// `GAME/game.cpp:1597-1620`), so the new master does not inherit it.
    #[test]
    fn pure_owner_transfer_clears_the_artifact() {
        let (mut state, _rx) = state(4, None);
        let (tx, _receiver) = mpsc::channel(8);
        assert!(state.join(identity(2), None, tx).is_ok());
        let settings = state.settings.with_profile(pangya_domain::RoomProfile {
            artifact_id: 0x1A00_01A6,
            ..state.settings.profile()
        });
        assert!(state.update_settings(id(1), settings).is_ok());
        let snapshot = state
            .remove(id(1))
            .ok()
            .flatten()
            .unwrap_or_else(|| unreachable!());
        assert_eq!(snapshot.summary().profile().artifact_id, 0);
    }

    #[test]
    fn pure_owner_departure_keeps_a_grand_prix_rule() {
        let (mut state, _rx) = state(4, None);
        let (tx, _receiver) = mpsc::channel(8);
        assert!(state.join(identity(2), None, tx).is_ok());
        let settings = state.settings.with_profile(pangya_domain::RoomProfile {
            artifact_id: 0x1A00_0266,
            grand_prix: Some(pangya_domain::RoomGrandPrix {
                event_type_id: 1,
                link: 0,
                hole_time_ms: 0,
            }),
            ..state.settings.profile()
        });
        state.settings = settings;
        let snapshot = state
            .remove(id(1))
            .ok()
            .flatten()
            .unwrap_or_else(|| unreachable!());
        assert_eq!(snapshot.summary().profile().artifact_id, 0x1A00_0266);
    }

    #[test]
    fn pure_owner_transfer_tie_uses_connection_id() {
        let (mut state, _rx) = state(4, None);
        let (tx, _receiver) = mpsc::channel(8);
        assert!(state.join(identity(3), None, tx.clone()).is_ok());
        assert!(state.join(identity(2), None, tx).is_ok());
        for member in &mut state.members[1..] {
            member.joined_order = 1;
        }
        let snapshot = state
            .remove(id(1))
            .ok()
            .flatten()
            .unwrap_or_else(|| unreachable!());
        let owner = snapshot
            .members()
            .iter()
            .find(|member| member.is_owner())
            .map(MemberSnapshot::connection_id);
        assert_eq!(owner, Some(id(2)));
    }

    proptest! {
        #[test]
        fn pure_command_sequences_preserve_room_invariants(
            operations in proptest::collection::vec((0_u8..5, 1_u8..12), 1..200)
        ) {
            let (mut state, _rx) = state(6, None);
            let (tx, _receiver) = mpsc::channel(256);
            for (operation, raw_connection) in operations {
                let connection = id(u64::from(raw_connection));
                let before = state.snapshot();
                let result = match operation {
                    0 => state.join(identity(u64::from(raw_connection)), None, tx.clone()).map(Some),
                    1 => state.remove(connection),
                    2 => state.set_ready(connection, true).map(Some),
                    3 => state.update_settings(connection, RoomSettings::new(4).unwrap_or_else(|_| unreachable!())).map(Some),
                    _ => state.kick(id(1), connection).map(Some),
                };
                if result.is_err() {
                    prop_assert_eq!(state.snapshot(), before);
                }
                let snapshot = state.snapshot();
                prop_assert!(snapshot.members().len() <= usize::from(snapshot.summary().max_members()));
                let unique: HashSet<_> = snapshot.members().iter().map(MemberSnapshot::connection_id).collect();
                prop_assert_eq!(unique.len(), snapshot.members().len());
                prop_assert_eq!(snapshot.members().iter().filter(|member| member.is_owner()).count(), usize::from(!snapshot.members().is_empty()));
                if snapshot.members().is_empty() {
                    break;
                }
            }
        }
    }

    #[tokio::test]
    async fn normal_queue_saturation_returns_queue_full() {
        let (normal, _normal_rx) = mpsc::channel(1);
        let (control, _control_rx) = mpsc::channel(1);
        let sleeper = tokio::spawn(std::future::pending::<()>());
        let handle = RoomHandle {
            id: RoomId::new(1).unwrap_or_else(|_| unreachable!()),
            normal,
            control,
            control_timeout: Duration::from_millis(10),
            _actor_abort: sleeper.abort_handle(),
        };
        let (first_reply, _first_receive) = oneshot::channel();
        assert!(
            handle
                .send_normal(RoomCommand::State { reply: first_reply })
                .is_ok()
        );
        let (second_reply, _second_receive) = oneshot::channel();
        assert_eq!(
            handle.send_normal(RoomCommand::State {
                reply: second_reply
            }),
            Err(RoomError::QueueFull)
        );
        sleeper.abort();
    }

    #[tokio::test]
    async fn match_rooms_balance_teams_cap_them_at_two_and_keep_team_chat_inside_the_team() {
        let settings = RoomSettings::new(6).unwrap_or_else(|_| unreachable!());
        let settings = settings.with_profile(pangya_domain::RoomProfile {
            mode: team_match::MATCH_MODE,
            ..settings.profile()
        });
        let (owner_tx, mut owner_rx) = mpsc::channel(32);
        let (handle, _) = spawn_room(
            RoomId::new(1).unwrap_or_else(|_| unreachable!()),
            RoomName::parse("match").unwrap_or_else(|_| unreachable!()),
            None,
            settings,
            identity(1),
            owner_tx,
            RoomActorLimits::default(),
        );
        let mut receivers = Vec::new();
        for member in 2..=4 {
            let (tx, rx) = mpsc::channel(32);
            assert!(handle.join(identity(member), None, tx).await.is_ok());
            receivers.push(rx);
        }
        let teams = |snapshot: &RoomSnapshot| -> Vec<u8> {
            snapshot
                .members()
                .iter()
                .map(MemberSnapshot::team)
                .collect()
        };
        let snapshot = handle.state().await.unwrap_or_else(|_| unreachable!());
        assert_eq!(teams(&snapshot), [0, 1, 0, 1]);
        let (extra_tx, _extra_rx) = mpsc::channel(32);
        assert_eq!(
            handle.join(identity(5), None, extra_tx).await.map(|_| ()),
            Err(RoomError::Full)
        );
        // Red already holds two: the move is ignored.
        let snapshot = handle
            .change_team(id(2), 0)
            .await
            .unwrap_or_else(|_| unreachable!());
        assert_eq!(teams(&snapshot), [0, 1, 0, 1]);
        while owner_rx.try_recv().is_ok() {}
        for rx in &mut receivers {
            while rx.try_recv().is_ok() {}
        }
        assert_eq!(handle.team_chat(id(1), b"go red".to_vec()).await, Ok(()));
        let heard = |rx: &mut mpsc::Receiver<RoomEvent>| {
            let mut heard = false;
            while let Ok(event) = rx.try_recv() {
                heard |= matches!(event, RoomEvent::TeamChat { ref message, .. } if message == b"go red");
            }
            heard
        };
        assert!(heard(&mut owner_rx));
        let heard: Vec<bool> = receivers.iter_mut().map(heard).collect();
        assert_eq!(heard, [false, true, false]);
    }

    #[tokio::test]
    async fn team_chat_is_refused_outside_a_match_room() {
        let (owner_tx, _owner_rx) = mpsc::channel(32);
        let (handle, _) = spawn_room(
            RoomId::new(1).unwrap_or_else(|_| unreachable!()),
            RoomName::parse("versus").unwrap_or_else(|_| unreachable!()),
            None,
            RoomSettings::new(2).unwrap_or_else(|_| unreachable!()),
            identity(1),
            owner_tx,
            RoomActorLimits::default(),
        );
        assert_eq!(
            handle.team_chat(id(1), b"hi".to_vec()).await,
            Err(RoomError::InvalidTeam)
        );
    }

    #[tokio::test]
    async fn actor_password_ready_chat_kick_transfer_disconnect_and_shutdown() {
        let (owner_tx, mut owner_rx) = mpsc::channel(32);
        let (handle, _) = spawn_room(
            RoomId::new(1).unwrap_or_else(|_| unreachable!()),
            RoomName::parse("room").unwrap_or_else(|_| unreachable!()),
            RoomPassword::parse("secret").ok(),
            RoomSettings::new(3).unwrap_or_else(|_| unreachable!()),
            identity(1),
            owner_tx,
            RoomActorLimits::default(),
        );
        let (member_tx, mut member_rx) = mpsc::channel(32);
        assert_eq!(
            handle
                .join(
                    identity(2),
                    RoomPassword::parse("wrong").ok(),
                    member_tx.clone()
                )
                .await,
            Err(RoomError::InvalidPassword)
        );
        assert!(
            handle
                .join(identity(2), RoomPassword::parse("secret").ok(), member_tx)
                .await
                .is_ok()
        );
        assert_eq!(
            handle.set_ready(id(2), true).await.map(|snapshot| snapshot
                .members()
                .iter()
                .find(|member| member.connection_id() == id(2))
                .map(MemberSnapshot::is_ready)),
            Ok(Some(true))
        );
        assert_eq!(
            handle
                .update_settings(
                    id(2),
                    RoomSettings::new(3).unwrap_or_else(|_| unreachable!())
                )
                .await,
            Err(RoomError::NotOwner)
        );
        assert!(
            handle
                .chat(
                    id(2),
                    ChatText::parse("hello").unwrap_or_else(|_| unreachable!())
                )
                .await
                .is_ok()
        );
        let mut saw_chat = false;
        while let Ok(event) = owner_rx.try_recv() {
            if matches!(event, RoomEvent::Chat { .. }) {
                saw_chat = true;
            }
        }
        assert!(saw_chat);
        assert_eq!(handle.kick(id(2), id(1)).await, Err(RoomError::NotOwner));
        assert!(handle.leave(id(1)).await.is_ok());
        let state = handle.state().await.unwrap_or_else(|_| unreachable!());
        assert!(state.members()[0].is_owner());
        assert_eq!(state.members()[0].connection_id(), id(2));
        assert_eq!(handle.disconnect(id(2)).await, Ok(None));
        assert_eq!(handle.state().await, Err(RoomError::Closed));
        assert!(member_rx.try_recv().is_ok());
    }

    #[tokio::test]
    async fn solo_requires_authenticated_owner_and_exactly_one_member() {
        let (tx, _rx) = mpsc::channel(32);
        let (handle, _) = spawn_room(
            RoomId::new(9).unwrap_or_else(|_| unreachable!()),
            RoomName::parse("solo-auth").unwrap_or_else(|_| unreachable!()),
            None,
            RoomSettings::new(2).unwrap_or_else(|_| unreachable!()),
            identity(1),
            tx.clone(),
            RoomActorLimits::default(),
        );
        assert!(handle.join(identity(2), None, tx).await.is_ok());
        let plan = solo_plan(identity(1).account_id, Duration::from_secs(1), 3);
        assert_eq!(
            handle.prepare_solo_start(id(2), plan.clone()).await,
            Err(SoloMatchError::NotOwner)
        );
        assert_eq!(
            handle.prepare_solo_start(id(1), plan).await,
            Err(SoloMatchError::NotSolo)
        );
        assert!(handle.shutdown().await.is_ok());
    }

    #[tokio::test]
    async fn active_solo_blocks_room_mutations_and_commit_clears_room() {
        let (tx, _rx) = mpsc::channel(64);
        let (handle, _) = spawn_room(
            RoomId::new(10).unwrap_or_else(|_| unreachable!()),
            RoomName::parse("solo-block").unwrap_or_else(|_| unreachable!()),
            None,
            RoomSettings::new(2).unwrap_or_else(|_| unreachable!()),
            identity(1),
            tx,
            RoomActorLimits::default(),
        );
        let plan = solo_plan(identity(1).account_id, Duration::from_secs(1), 1);
        assert!(handle.prepare_solo_start(id(1), plan.clone()).await.is_ok());
        let (join_tx, _join_rx) = mpsc::channel(8);
        assert_eq!(
            handle.join(identity(2), None, join_tx).await,
            Err(RoomError::MatchActive)
        );
        assert_eq!(
            handle.set_ready(id(1), true).await,
            Err(RoomError::MatchActive)
        );
        assert_eq!(handle.kick(id(1), id(2)).await, Err(RoomError::MatchActive));
        assert_eq!(
            handle
                .update_settings(
                    id(1),
                    RoomSettings::new(3).unwrap_or_else(|_| unreachable!())
                )
                .await,
            Err(RoomError::MatchActive)
        );
        assert_eq!(
            handle
                .chat(
                    id(1),
                    ChatText::parse("blocked").unwrap_or_else(|_| unreachable!())
                )
                .await,
            Err(RoomError::MatchActive)
        );
        assert_eq!(handle.leave(id(1)).await, Err(RoomError::MatchActive));
        assert!(
            handle
                .confirm_solo_begin(id(1), plan.begin().match_id(), plan.begin().result_key())
                .await
                .is_ok()
        );
        assert!(
            handle
                .solo_loading_complete(
                    id(1),
                    LoadingComplete::new(100).unwrap_or_else(|_| unreachable!())
                )
                .await
                .is_ok()
        );
        let action = ShotAction::new(1, 1, 10.0, 0.0, 0.0, 0.0).unwrap_or_else(|_| unreachable!());
        assert_eq!(
            handle.solo_action(id(1), action).await,
            Ok(RelayDisposition::Accepted)
        );
        let result =
            ShotResult::new(1, 0.0, 0.0, 0.0, Lie::Green, true).unwrap_or_else(|_| unreachable!());
        assert_eq!(
            handle.solo_result(id(1), result).await,
            Ok(RelayDisposition::Accepted)
        );
        let commit = handle
            .prepare_solo_finish(id(1))
            .await
            .unwrap_or_else(|_| unreachable!())
            .unwrap_or_else(|| unreachable!());
        let committed = SoloMatchResult::new(
            commit.match_id(),
            commit.result_key(),
            commit.account_id(),
            StrokeCount::new(1).unwrap_or_else(|_| unreachable!()),
            SoloReward::from_persisted(-3, 16, 5),
            ServerBalances::from_persisted(16, 5),
        );
        assert_eq!(
            handle.apply_solo_commit(id(1), committed).await,
            Ok(committed)
        );
        assert!(
            handle
                .chat(
                    id(1),
                    ChatText::parse("open").unwrap_or_else(|_| unreachable!())
                )
                .await
                .is_ok()
        );
        assert!(handle.shutdown().await.is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn loading_deadline_wins_expiry_race_but_predate_disconnect_wins_normal_work() {
        // Build the actor's state and queues before spawning it so the expired timer and queued
        // disconnect are both ready on its first biased select poll.
        let (mut expired_state, _expired_events) = state(2, None);
        let expired_plan = solo_plan(identity(1).account_id, Duration::from_secs(5), 3);
        assert!(
            expired_state
                .prepare_solo_start(id(1), expired_plan.clone())
                .is_ok()
        );
        assert!(
            expired_state
                .confirm_solo_begin(
                    id(1),
                    expired_plan.begin().match_id(),
                    expired_plan.begin().result_key(),
                )
                .is_ok()
        );
        tokio::time::advance(Duration::from_secs(5)).await;
        let (_normal_tx, normal_rx) = mpsc::channel(1);
        let (control_tx, control_rx) = mpsc::channel(1);
        let (reply, receive) = oneshot::channel();
        assert!(
            control_tx
                .try_send(ControlCommand::Disconnect {
                    caller: id(1),
                    reason: MatchAbortReason::Disconnect,
                    reply,
                })
                .is_ok()
        );
        let actor = tokio::spawn(run_room(expired_state, normal_rx, control_rx, None));
        let expired_outcome = receive
            .await
            .unwrap_or_else(|_| unreachable!())
            .unwrap_or_else(|_| unreachable!());
        assert!(actor.await.is_ok());
        let expired_abort = expired_outcome.abort.unwrap_or_else(|| unreachable!());
        assert_eq!(expired_abort.reason(), MatchAbortReason::LoadingTimeout);
        assert_eq!(expired_abort.match_id(), expired_plan.begin().match_id());

        // With an unexpired timer, prequeue both paths and prove control wins over normal.
        let (mut predate_state, _predate_events) = state(2, None);
        let predate_plan = solo_plan(identity(1).account_id, Duration::from_secs(5), 3);
        assert!(
            predate_state
                .prepare_solo_start(id(1), predate_plan.clone())
                .is_ok()
        );
        assert!(
            predate_state
                .confirm_solo_begin(
                    id(1),
                    predate_plan.begin().match_id(),
                    predate_plan.begin().result_key(),
                )
                .is_ok()
        );
        let (normal_tx, normal_rx) = mpsc::channel(1);
        let (state_reply, state_receive) = oneshot::channel();
        assert!(
            normal_tx
                .try_send(RoomCommand::State { reply: state_reply })
                .is_ok()
        );
        let (control_tx, control_rx) = mpsc::channel(1);
        let (disconnect_reply, disconnect_receive) = oneshot::channel();
        assert!(
            control_tx
                .try_send(ControlCommand::Disconnect {
                    caller: id(1),
                    reason: MatchAbortReason::Disconnect,
                    reply: disconnect_reply,
                })
                .is_ok()
        );
        let actor = tokio::spawn(run_room(predate_state, normal_rx, control_rx, None));
        let predate_outcome = disconnect_receive
            .await
            .unwrap_or_else(|_| unreachable!())
            .unwrap_or_else(|_| unreachable!());
        assert!(actor.await.is_ok());
        assert!(state_receive.await.is_err());
        let predate_abort = predate_outcome.abort.unwrap_or_else(|| unreachable!());
        assert_eq!(predate_abort.reason(), MatchAbortReason::Disconnect);
        assert_eq!(predate_abort.match_id(), predate_plan.begin().match_id());
    }

    #[tokio::test(start_paused = true)]
    async fn active_match_shutdown_returns_exact_abort_with_full_events_and_cancels_timer() {
        let cancellation = CancellationToken::new();
        let (tx, _rx) = mpsc::channel(1);
        let (handle, _) = spawn_room_with_events(
            RoomId::new(13).unwrap_or_else(|_| unreachable!()),
            RoomName::parse("solo-shutdown").unwrap_or_else(|_| unreachable!()),
            None,
            RoomSettings::new(2).unwrap_or_else(|_| unreachable!()),
            identity(1),
            tx,
            cancellation.clone(),
            RoomActorLimits::default(),
            None,
        );
        let plan = solo_plan(identity(1).account_id, Duration::from_secs(5), 3);
        assert!(handle.prepare_solo_start(id(1), plan.clone()).await.is_ok());
        assert!(
            handle
                .confirm_solo_begin(id(1), plan.begin().match_id(), plan.begin().result_key())
                .await
                .is_ok()
        );
        assert!(cancellation.is_cancelled());
        let RoomCloseOutcome::M5Abort { request: abort, .. } =
            handle.shutdown().await.unwrap_or_else(|_| unreachable!())
        else {
            unreachable!()
        };
        assert_eq!(
            abort,
            AbortMatch::new(
                plan.begin().match_id(),
                plan.begin().result_key(),
                plan.begin().account_id(),
                MatchAbortReason::Shutdown,
            )
        );
        tokio::time::advance(Duration::from_secs(10)).await;
        assert_eq!(handle.state().await, Err(RoomError::Closed));
    }

    #[test]
    fn stroke_start_is_exact_two_ready_owner_and_mutually_exclusive() {
        let first = identity(1);
        let second = identity(2);
        let plan = stroke_plan(
            &first,
            &second,
            Duration::from_secs(5),
            Duration::from_secs(5),
            Duration::from_secs(30),
            3,
        );
        let (mut state, _owner_rx) = state(3, None);
        assert_eq!(
            state.prepare_stroke_start(first.connection_id, plan.clone()),
            Err(StrokeMatchError::NotExactlyTwo)
        );
        let (second_tx, _second_rx) = mpsc::channel(16);
        assert!(state.join(second.clone(), None, second_tx).is_ok());
        assert_eq!(
            state.prepare_stroke_start(first.connection_id, plan.clone()),
            Err(StrokeMatchError::NotReady)
        );
        assert!(state.set_ready(first.connection_id, true).is_ok());
        assert!(state.set_ready(second.connection_id, true).is_ok());
        assert_eq!(
            state.prepare_stroke_start(second.connection_id, plan.clone()),
            Err(StrokeMatchError::NotOwner)
        );
        assert!(
            state
                .prepare_stroke_start(first.connection_id, plan)
                .is_ok()
        );
        assert_eq!(
            state.set_ready(first.connection_id, false),
            Err(RoomError::MatchActive)
        );
        assert_eq!(
            state.chat(
                first.connection_id,
                ChatText::parse("x").unwrap_or_else(|_| unreachable!())
            ),
            Err(RoomError::MatchActive)
        );
        let solo = solo_plan(first.account_id, Duration::from_secs(5), 3);
        assert_eq!(
            state.prepare_solo_start(first.connection_id, solo),
            Err(SoloMatchError::InvalidPhase)
        );
    }

    #[tokio::test]
    async fn retail_equipment_announce_is_delivered_to_every_room_member() {
        let (owner_tx, mut owner_rx) = mpsc::channel(8);
        let (guest_tx, mut guest_rx) = mpsc::channel(8);
        let owner = identity(1);
        let guest = identity(2);
        let (handle, _) = spawn_room(
            RoomId::new(1).unwrap_or_else(|_| unreachable!()),
            RoomName::parse("equipment").unwrap_or_else(|_| unreachable!()),
            None,
            RoomSettings::new(2).unwrap_or_else(|_| unreachable!()),
            owner,
            owner_tx,
            RoomActorLimits::default(),
        );
        handle
            .join(guest, None, guest_tx)
            .await
            .unwrap_or_else(|_| unreachable!());
        while owner_rx.try_recv().is_ok() {}
        while guest_rx.try_recv().is_ok() {}
        let announce = pangya_protocol::RetailEquipmentAnnounce::Ball {
            connection_id: 1,
            ball_type_id: 7,
        };
        handle
            .announce_equipment(announce.clone())
            .await
            .unwrap_or_else(|_| unreachable!());
        let owner_event = owner_rx.recv().await.unwrap_or_else(|| unreachable!());
        let guest_event = guest_rx.recv().await.unwrap_or_else(|| unreachable!());
        assert_eq!(owner_event, RoomEvent::EquipmentAnnounce(announce.clone()));
        assert_eq!(guest_event, RoomEvent::EquipmentAnnounce(announce));
    }

    #[tokio::test]
    async fn stroke_common_events_broadcast_and_settlement_has_one_owner_coordinator() {
        let first = identity(1);
        let second = identity(2);
        let (owner_tx, mut owner_rx) = mpsc::channel(64);
        let (second_tx, mut second_rx) = mpsc::channel(64);
        let (handle, _) = spawn_room(
            RoomId::new(20).unwrap_or_else(|_| unreachable!()),
            RoomName::parse("stroke").unwrap_or_else(|_| unreachable!()),
            None,
            RoomSettings::new(2).unwrap_or_else(|_| unreachable!()),
            first.clone(),
            owner_tx,
            RoomActorLimits::default(),
        );
        assert!(handle.join(second.clone(), None, second_tx).await.is_ok());
        assert!(handle.set_ready(first.connection_id, true).await.is_ok());
        assert!(handle.set_ready(second.connection_id, true).await.is_ok());
        while owner_rx.try_recv().is_ok() {}
        while second_rx.try_recv().is_ok() {}
        let plan = stroke_plan(
            &first,
            &second,
            Duration::from_secs(5),
            Duration::from_secs(5),
            Duration::from_secs(30),
            3,
        );
        assert!(
            handle
                .prepare_stroke_start(first.connection_id, plan.clone())
                .await
                .is_ok()
        );
        assert!(
            handle
                .confirm_stroke_begin(
                    first.connection_id,
                    plan.begin().match_id(),
                    plan.begin().result_key()
                )
                .await
                .is_ok()
        );
        assert!(matches!(
            owner_rx.recv().await,
            Some(RoomEvent::StrokeStarted(_))
        ));
        assert!(matches!(
            second_rx.recv().await,
            Some(RoomEvent::StrokeStarted(_))
        ));
        assert!(matches!(
            owner_rx.recv().await,
            Some(RoomEvent::StrokePhase { .. })
        ));
        assert!(matches!(
            second_rx.recv().await,
            Some(RoomEvent::StrokePhase { .. })
        ));
        let loading = StrokeLoadingComplete::new(100).unwrap_or_else(|_| unreachable!());
        assert_eq!(
            handle
                .stroke_loading_complete(second.connection_id, loading)
                .await,
            Ok(StrokeLoadingOutcome::Waiting)
        );
        let mark = match handle
            .stroke_loading_complete(first.connection_id, loading)
            .await
        {
            Ok(StrokeLoadingOutcome::PersistenceRequired(mark)) => mark,
            _ => unreachable!(),
        };
        assert!(handle.confirm_stroke_in_game(mark).await.is_ok());
        while owner_rx.try_recv().is_ok() {}
        while second_rx.try_recv().is_ok() {}
        let commit = handle
            .stroke_give_up(first.connection_id)
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| unreachable!());
        let owner_events: Vec<_> = std::iter::from_fn(|| owner_rx.try_recv().ok()).collect();
        let second_events: Vec<_> = std::iter::from_fn(|| second_rx.try_recv().ok()).collect();
        assert!(
            owner_events
                .iter()
                .any(|event| matches!(event, RoomEvent::StrokePhase { .. }))
        );
        assert!(
            second_events
                .iter()
                .any(|event| matches!(event, RoomEvent::StrokePhase { .. }))
        );
        assert_eq!(owner_events.iter().filter(|event| matches!(event, RoomEvent::StrokeSettlementRequested(value) if *value == commit)).count(), 1);
        assert!(
            !second_events
                .iter()
                .any(|event| matches!(event, RoomEvent::StrokeSettlementRequested(_)))
        );
        let results = [0_usize, 1_usize].map(|index| {
            let input = commit.players()[index];
            let reward = synthetic_stroke_player_reward_v1(commit.config(), input)
                .unwrap_or_else(|_| unreachable!());
            StrokePlayerResult::new(input, reward, ServerBalances::from_persisted(100, 100))
        });
        let persisted = StrokeMatchResult::new(commit.match_id(), commit.result_key(), results);
        // The event was accepted by the owner's bounded queue, but the coordinator can
        // disconnect before it performs repository I/O. The room must transfer that exact work
        // to the surviving participant rather than treating the accepted enqueue as durable.
        assert!(
            handle
                .disconnect_with_abort(first.connection_id, MatchAbortReason::Disconnect)
                .await
                .is_ok()
        );
        assert!(matches!(
            second_rx.try_recv(),
            Ok(RoomEvent::StrokeSettlementRequested(value)) if value == commit
        ));
        assert_eq!(handle.apply_stroke_commit(persisted).await, Ok(persisted));
        let terminal_events: Vec<_> = std::iter::from_fn(|| second_rx.try_recv().ok()).collect();
        assert!(
            terminal_events.iter().any(
                |event| matches!(event, RoomEvent::StrokeCommitted(value) if *value == persisted)
            ),
            "terminal events: {terminal_events:?}"
        );
        // A coordinator can also disconnect after the idempotent repository commit and before
        // the room actor applies its result. Replaying that outcome must not emit a second
        // terminal frame to a member that already received it.
        assert_eq!(handle.apply_stroke_commit(persisted).await, Ok(persisted));
        assert!(second_rx.try_recv().is_err());
        assert!(handle.shutdown().await.is_ok());
    }

    #[tokio::test]
    async fn retained_terminal_waits_for_full_output_queues_and_is_emitted_once_per_roster_member()
    {
        let first = identity(1);
        let second = identity(2);
        let plan = stroke_plan(
            &first,
            &second,
            Duration::from_secs(5),
            Duration::from_secs(5),
            Duration::from_secs(30),
            3,
        );
        let owner_cancel = CancellationToken::new();
        let second_cancel = CancellationToken::new();
        let (owner_tx, mut owner_rx) = mpsc::channel(1);
        let (second_tx, mut second_rx) = mpsc::channel(1);
        let mut state = RoomState::new(
            RoomId::new(40).expect("room"),
            RoomName::parse("terminal-backpressure").expect("name"),
            None,
            RoomSettings::new(2).expect("settings"),
            first.clone(),
            owner_tx.clone(),
            owner_cancel.clone(),
        );
        state
            .join_with_cancellation(
                second.clone(),
                None,
                second_tx.clone(),
                second_cancel.clone(),
            )
            .expect("join");
        state.set_ready(first.connection_id, true).expect("ready");
        state.set_ready(second.connection_id, true).expect("ready");
        playing_stroke_room(&mut state, &plan);
        while owner_rx.try_recv().is_ok() {}
        while second_rx.try_recv().is_ok() {}
        // Earlier setup broadcasts intentionally exercised the bounded normal queue. Reset the
        // lifecycle tokens so this test isolates terminal backpressure rather than setup overflow.
        for member in &mut state.members {
            member.cancellation = CancellationToken::new();
        }

        // Simulate a peer that has not yet drained the preceding room traffic. The terminal
        // result must wait for these permits instead of canceling either captured member.
        owner_tx
            .try_send(RoomEvent::Closed)
            .expect("owner queue full");
        second_tx
            .try_send(RoomEvent::Closed)
            .expect("second queue full");
        let commit = state
            .stroke
            .give_up(first.connection_id)
            .ok()
            .flatten()
            .expect("settlement");
        let persisted = persisted_stroke(commit);
        let apply = tokio::spawn(async move { state.apply_stroke_commit(persisted).await });
        // Drain one pre-terminal event from each queue. The retained terminal send either remains
        // pending until this happens or is already queued behind it; both paths preserve order.
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), owner_rx.recv())
                .await
                .expect("owner queue did not drain"),
            Some(RoomEvent::Closed)
        );
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), second_rx.recv())
                .await
                .expect("second queue did not drain"),
            Some(RoomEvent::Closed)
        );
        assert_eq!(apply.await.expect("apply task"), Ok(persisted));
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), owner_rx.recv())
                .await
                .expect("owner terminal did not arrive"),
            Some(RoomEvent::StrokeCommitted(persisted))
        );
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), second_rx.recv())
                .await
                .expect("second terminal did not arrive"),
            Some(RoomEvent::StrokeCommitted(persisted))
        );
    }

    #[tokio::test]
    async fn stroke_persistence_falls_back_and_retains_work_when_all_outbounds_are_full() {
        let first = identity(1);
        let second = identity(2);
        let plan = stroke_plan(
            &first,
            &second,
            Duration::from_secs(5),
            Duration::from_secs(5),
            Duration::from_secs(30),
            3,
        );

        let owner_cancel = CancellationToken::new();
        let second_cancel = CancellationToken::new();
        let (owner_tx, mut owner_rx) = mpsc::channel(32);
        let (second_tx, mut second_rx) = mpsc::channel(32);
        let mut fallback = RoomState::new(
            RoomId::new(30).expect("room"),
            RoomName::parse("fallback").expect("name"),
            None,
            RoomSettings::new(2).expect("settings"),
            first.clone(),
            owner_tx.clone(),
            owner_cancel.clone(),
        );
        fallback
            .join_with_cancellation(second.clone(), None, second_tx, second_cancel.clone())
            .expect("join");
        fallback
            .set_ready(first.connection_id, true)
            .expect("ready");
        fallback
            .set_ready(second.connection_id, true)
            .expect("ready");
        playing_stroke_room(&mut fallback, &plan);
        while owner_rx.try_recv().is_ok() {}
        while second_rx.try_recv().is_ok() {}
        while owner_tx.try_send(RoomEvent::Closed).is_ok() {}
        let commit = fallback
            .stroke_give_up(first.connection_id)
            .ok()
            .flatten()
            .expect("give-up settlement");
        assert!(
            !owner_cancel.is_cancelled(),
            "backpressure must not cancel a captured terminal recipient"
        );
        assert!(!second_cancel.is_cancelled());
        let second_events: Vec<_> = std::iter::from_fn(|| second_rx.try_recv().ok()).collect();
        assert_eq!(
            second_events
                .iter()
                .filter(|event| matches!(event, RoomEvent::StrokeSettlementRequested(value) if *value == commit))
                .count(),
            1,
            "only the next deterministic noncancelled coordinator receives work"
        );

        let owner_cancel = CancellationToken::new();
        let second_cancel = CancellationToken::new();
        let (owner_tx, mut owner_rx) = mpsc::channel(32);
        let (second_tx, mut second_rx) = mpsc::channel(32);
        let mut retained = RoomState::new(
            RoomId::new(31).expect("room"),
            RoomName::parse("retained").expect("name"),
            None,
            RoomSettings::new(2).expect("settings"),
            first.clone(),
            owner_tx.clone(),
            owner_cancel.clone(),
        );
        retained
            .join_with_cancellation(
                second.clone(),
                None,
                second_tx.clone(),
                second_cancel.clone(),
            )
            .expect("join");
        retained
            .set_ready(first.connection_id, true)
            .expect("ready");
        retained
            .set_ready(second.connection_id, true)
            .expect("ready");
        playing_stroke_room(&mut retained, &plan);
        while owner_rx.try_recv().is_ok() {}
        while second_rx.try_recv().is_ok() {}
        while owner_tx.try_send(RoomEvent::Closed).is_ok() {}
        while second_tx.try_send(RoomEvent::Closed).is_ok() {}
        let commit = retained
            .stroke_give_up(first.connection_id)
            .ok()
            .flatten()
            .expect("give-up settlement");
        assert!(!owner_cancel.is_cancelled());
        assert!(!second_cancel.is_cancelled());
        assert!(
            std::iter::from_fn(|| owner_rx.try_recv().ok())
                .chain(std::iter::from_fn(|| second_rx.try_recv().ok()))
                .all(|event| !matches!(event, RoomEvent::StrokeSettlementRequested(_)))
        );
        assert_eq!(
            retained.disconnect_outcome(first.connection_id, MatchAbortReason::Disconnect),
            RoomCloseOutcome::M6Settlement {
                room_id: retained.id,
                request: commit,
            }
        );
        assert_eq!(
            retained.disconnect_outcome(second.connection_id, MatchAbortReason::Disconnect),
            RoomCloseOutcome::None,
            "room authority hands retained work to priority cancellation exactly once"
        );
        let persisted = persisted_stroke(commit);
        assert_eq!(retained.apply_stroke_commit(persisted).await, Ok(persisted));
    }

    #[test]
    fn priority_abort_replacement_transfers_and_retains_the_control_claim() {
        let first = identity(1);
        let second = identity(2);
        let plan = stroke_plan(
            &first,
            &second,
            Duration::from_secs(5),
            Duration::from_secs(5),
            Duration::from_secs(30),
            3,
        );
        let (owner_tx, _owner_rx) = mpsc::channel(32);
        let (second_tx, _second_rx) = mpsc::channel(32);
        let mut state = RoomState::new(
            RoomId::new(32).expect("room"),
            RoomName::parse("claim-transfer").expect("name"),
            None,
            RoomSettings::new(2).expect("settings"),
            first.clone(),
            owner_tx,
            CancellationToken::new(),
        );
        state
            .join_with_cancellation(second.clone(), None, second_tx, CancellationToken::new())
            .expect("join");
        state
            .set_ready(first.connection_id, true)
            .expect("owner ready");
        state
            .set_ready(second.connection_id, true)
            .expect("peer ready");
        playing_stroke_room(&mut state, &plan);

        let RoomCloseOutcome::M6Settlement {
            request: settlement,
            ..
        } = state.disconnect_outcome(first.connection_id, MatchAbortReason::Disconnect)
        else {
            unreachable!()
        };
        assert!(state.stroke_persistence_control_delivered);
        assert_eq!(
            state.disconnect_outcome(second.connection_id, MatchAbortReason::Shutdown),
            RoomCloseOutcome::None,
            "shutdown cleanup cannot steal an existing control claim"
        );
        assert_eq!(
            state.pending_stroke_persistence,
            Some(PendingStrokePersistence::Settlement(settlement))
        );
        assert!(state.stroke_persistence_control_delivered);
        let abort = state
            .prioritize_and_claim_stroke_abort(MatchAbortReason::Shutdown)
            .expect("priority abort");
        assert_eq!(abort.reason(), MatchAbortReason::Shutdown);
        assert_eq!(
            state.pending_stroke_persistence,
            Some(PendingStrokePersistence::Abort(abort))
        );
        assert!(!state.stroke_persistence_event_delivered);
        assert!(state.stroke_persistence_control_delivered);
        assert_eq!(
            state.disconnect_outcome(second.connection_id, MatchAbortReason::Shutdown),
            RoomCloseOutcome::None,
            "the transferred claim is not available to concurrent cleanup"
        );

        assert_eq!(state.acknowledge_stroke_abort(abort), Ok(()));
        assert_eq!(state.pending_stroke_persistence, None);
        assert!(!state.stroke_persistence_event_delivered);
        assert!(!state.stroke_persistence_control_delivered);
        assert_eq!(
            state.acknowledge_stroke_abort(abort),
            Err(StrokeMatchError::InvalidPhase),
            "the exact abort is acknowledged only once"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn stroke_turn_timer_fires_without_action_extension_and_shutdown_converts_to_abort() {
        let first = identity(1);
        let second = identity(2);
        let (owner_tx, mut owner_rx) = mpsc::channel(64);
        let (second_tx, _second_rx) = mpsc::channel(64);
        let (handle, _) = spawn_room(
            RoomId::new(21).unwrap_or_else(|_| unreachable!()),
            RoomName::parse("stroke-timer").unwrap_or_else(|_| unreachable!()),
            None,
            RoomSettings::new(2).unwrap_or_else(|_| unreachable!()),
            first.clone(),
            owner_tx,
            RoomActorLimits::default(),
        );
        assert!(handle.join(second.clone(), None, second_tx).await.is_ok());
        assert!(handle.set_ready(first.connection_id, true).await.is_ok());
        assert!(handle.set_ready(second.connection_id, true).await.is_ok());
        let plan = stroke_plan(
            &first,
            &second,
            Duration::from_secs(4),
            Duration::from_secs(2),
            Duration::from_secs(20),
            3,
        );
        assert!(
            handle
                .prepare_stroke_start(first.connection_id, plan.clone())
                .await
                .is_ok()
        );
        assert!(
            handle
                .confirm_stroke_begin(
                    first.connection_id,
                    plan.begin().match_id(),
                    plan.begin().result_key()
                )
                .await
                .is_ok()
        );
        let loading = StrokeLoadingComplete::new(100).unwrap_or_else(|_| unreachable!());
        assert!(
            handle
                .stroke_loading_complete(first.connection_id, loading)
                .await
                .is_ok()
        );
        let mark = match handle
            .stroke_loading_complete(second.connection_id, loading)
            .await
        {
            Ok(StrokeLoadingOutcome::PersistenceRequired(mark)) => mark,
            _ => unreachable!(),
        };
        assert!(handle.confirm_stroke_in_game(mark).await.is_ok());
        let action =
            StrokeShotAction::new(1, 1, 10.0, 0.0, 0.0, 0.0).unwrap_or_else(|_| unreachable!());
        assert_eq!(
            handle.stroke_action(first.connection_id, action).await,
            Ok(RelayDisposition::Accepted)
        );
        while owner_rx.try_recv().is_ok() {}
        tokio::time::advance(Duration::from_secs(2)).await;
        tokio::task::yield_now().await;
        let commit = std::iter::from_fn(|| owner_rx.try_recv().ok())
            .find_map(|event| match event {
                RoomEvent::StrokeSettlementRequested(commit) => Some(commit),
                _ => None,
            })
            .expect("automatic settlement event");
        let outcome = handle.shutdown().await.unwrap_or_else(|_| unreachable!());
        assert_eq!(
            outcome,
            RoomCloseOutcome::M6Abort {
                room_id: handle.id(),
                request: AbortStrokeMatch::new(
                    commit.match_id(),
                    commit.result_key(),
                    MatchAbortReason::Shutdown,
                ),
            }
        );
    }

    #[tokio::test]
    async fn actor_full_self_kick_and_explicit_shutdown() {
        let (tx, _rx) = mpsc::channel(8);
        let (handle, _) = spawn_room(
            RoomId::new(2).unwrap_or_else(|_| unreachable!()),
            RoomName::parse("room").unwrap_or_else(|_| unreachable!()),
            None,
            RoomSettings::new(2).unwrap_or_else(|_| unreachable!()),
            identity(1),
            tx.clone(),
            RoomActorLimits::default(),
        );
        assert!(handle.join(identity(2), None, tx.clone()).await.is_ok());
        assert_eq!(
            handle.join(identity(3), None, tx).await,
            Err(RoomError::Full)
        );
        assert_eq!(
            handle.kick(id(1), id(1)).await,
            Err(RoomError::CannotKickSelf)
        );
        assert!(handle.shutdown().await.is_ok());
        assert_eq!(handle.state().await, Err(RoomError::Closed));
    }
}
