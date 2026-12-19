//! Pure deterministic state for one stroke match of two to four players.
//!
//! The room actor owns this aggregate. It has no clock, I/O, repository, mutex, or
//! client-authoritative scoring/reward state.

use std::{cmp::Ordering, time::Duration};

use pangya_domain::{
    AbortStrokeMatch, AccountId, BeginStrokeMatch, CommitStrokeMatch, MarkStrokeInGame,
    MatchAbortReason, MatchId, MatchResultKey, PlayerConnectionId,
    StrokeCompletion as DomainCompletion, StrokeMatchResult, StrokePlace, StrokePlayerCommit,
    StrokeSeats,
};
use pangya_protocol::{StrokeShotAction, StrokeShotResult};

use crate::reward_tally::{PangTally, RetailRewardConfig, ShotPangSample};
use thiserror::Error;

use crate::match_state::{
    LOADING_TIMEOUT_HARD_CAP, MAX_SOLO_STROKES, RelayDisposition, deterministic_conditions,
};

/// Turn and whole-game durations may not reserve an actor beyond this hard cap.
pub const STROKE_GAME_TIMEOUT_HARD_CAP: Duration = Duration::from_secs(3_600);
/// The generated stroke protocol shares the authoritative thirty-stroke hard cap.
pub const MAX_STROKE_STROKES: u8 = MAX_SOLO_STROKES;

/// Immutable checked plan captured before begin persistence.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StrokeStartPlan {
    begin: BeginStrokeMatch,
    roster: StrokeSeats<PlayerConnectionId>,
    loading_timeout: Duration,
    turn_timeout: Duration,
    game_timeout: Duration,
    max_strokes: u8,
    /// Whether a participant leaving during the load lets the others play on (retail) rather
    /// than aborting the match (the synthetic M6 contract).
    loading_departure_continues: bool,
    /// Each roster seat's team in a team match (Red 0, Blue 1); `None` for individual play.
    teams: Option<StrokeSeats<u8>>,
    retail: Option<(pangya_domain::RetailRewardContext, RetailRewardConfig)>,
}

impl StrokeStartPlan {
    /// Validates deterministic conditions, exact distinct runtime roster, and duration/stroke caps.
    ///
    /// # Errors
    /// Returns [`StrokeMatchError::InvalidPlan`] for any invalid bound or identity drift.
    pub fn new(
        begin: BeginStrokeMatch,
        roster: impl Into<StrokeSeats<PlayerConnectionId>>,
        loading_timeout: Duration,
        turn_timeout: Duration,
        game_timeout: Duration,
        max_strokes: u8,
    ) -> Result<Self, StrokeMatchError> {
        let roster = roster.into();
        let duration_valid = |duration: Duration, cap: Duration| {
            !duration.is_zero()
                && duration <= cap
                && duration.as_millis() != 0
                && duration.as_millis() <= u128::from(u32::MAX)
        };
        let expected = deterministic_conditions(begin.seed())
            .map_err(|_| StrokeMatchError::DeterministicConditionsInvariant)?;
        let distinct = roster
            .iter()
            .enumerate()
            .all(|(index, id)| !roster[..index].contains(id));
        if !distinct
            || roster.len() != begin.participants().len()
            || !duration_valid(loading_timeout, LOADING_TIMEOUT_HARD_CAP)
            || !duration_valid(turn_timeout, STROKE_GAME_TIMEOUT_HARD_CAP)
            || !duration_valid(game_timeout, STROKE_GAME_TIMEOUT_HARD_CAP)
            || !(1..=MAX_STROKE_STROKES).contains(&max_strokes)
            || expected != (begin.weather(), begin.wind())
        {
            return Err(StrokeMatchError::InvalidPlan);
        }
        Ok(Self {
            begin,
            roster,
            loading_timeout,
            turn_timeout,
            game_timeout,
            max_strokes,
            loading_departure_continues: false,
            teams: None,
            retail: None,
        })
    }

    /// Plays the match as two teams sharing a ball each (SuperSS-Dev `Match`), one team per
    /// roster seat, Red `0` or Blue `1`.
    ///
    /// # Errors
    /// Returns [`StrokeMatchError::UnbalancedTeams`] unless there is one entry per seat and the
    /// two teams have the same one or two players.
    pub fn with_teams(mut self, teams: &[u8]) -> Result<Self, StrokeMatchError> {
        let red = teams.iter().filter(|team| **team == 0).count();
        let blue = teams.iter().filter(|team| **team == 1).count();
        if teams.len() != self.roster.len() || red + blue != teams.len() || red != blue || red > 2 {
            return Err(StrokeMatchError::UnbalancedTeams);
        }
        self.teams =
            Some(StrokeSeats::from_slice(teams).map_err(|_| StrokeMatchError::UnbalancedTeams)?);
        Ok(self)
    }

    /// Each roster seat's team, in a team match.
    #[must_use]
    pub fn teams(&self) -> Option<&[u8]> {
        self.teams.as_ref().map(StrokeSeats::as_slice)
    }

    /// The same plan settled under `retail-v1`: the begin request records the formula, and
    /// each player's shot-sync Pang is bounded by `config`.
    #[must_use]
    pub fn with_retail(
        mut self,
        context: pangya_domain::RetailRewardContext,
        config: RetailRewardConfig,
    ) -> Self {
        self.begin = self
            .begin
            .with_reward_formula(pangya_domain::RewardFormula::RetailV1);
        self.retail = Some((context, config));
        self
    }

    /// The `retail-v1` terms, when the match settles under them.
    #[must_use]
    pub const fn retail(&self) -> Option<(pangya_domain::RetailRewardContext, RetailRewardConfig)> {
        self.retail
    }

    /// Lets the remaining participants play on when someone leaves during the load, as the
    /// retail references do; the departed player forfeits once the hole is entered.
    #[must_use]
    pub const fn with_loading_departure_continuing(mut self) -> Self {
        self.loading_departure_continues = true;
        self
    }

    /// Immutable repository begin request.
    #[must_use]
    pub const fn begin(&self) -> &BeginStrokeMatch {
        &self.begin
    }
    /// Captured connection roster in stable room join order.
    #[must_use]
    pub fn roster(&self) -> &[PlayerConnectionId] {
        self.roster.as_slice()
    }

    /// Captured roster as a copyable value.
    #[must_use]
    pub const fn roster_seats(&self) -> StrokeSeats<PlayerConnectionId> {
        self.roster
    }
    /// Loading barrier timeout.
    #[must_use]
    pub const fn loading_timeout(&self) -> Duration {
        self.loading_timeout
    }
    /// Per-turn timeout.
    #[must_use]
    pub const fn turn_timeout(&self) -> Duration {
        self.turn_timeout
    }
    /// Whole-game timeout.
    #[must_use]
    pub const fn game_timeout(&self) -> Duration {
        self.game_timeout
    }
    /// Authoritative per-player stroke cap.
    #[must_use]
    pub const fn max_strokes(&self) -> u8 {
        self.max_strokes
    }
}

/// Pure completion projection used before persistence DTO construction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StrokeCompletion {
    /// Ball was holed.
    Holed,
    /// Authoritative stroke cap was reached.
    StrokeCap,
    /// Participant forfeited.
    Forfeit(ForfeitReason),
    /// Opponent forfeited; no score or course record is fabricated.
    WinnerByForfeit,
}

/// Closed in-game forfeit reasons.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ForfeitReason {
    /// Voluntary give-up.
    GiveUp,
    /// Participant disconnected.
    Disconnect,
    /// Active turn expired.
    TurnTimeout,
    /// Whole game expired while unfinished.
    GameTimeout,
}

/// Public aggregate phase projection.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StrokeMatchPhase {
    /// No active or retained aborted match.
    Open,
    /// Begin persistence is outstanding.
    Starting,
    /// Per-player load barrier.
    Loading {
        /// Roster-ordered completion flags.
        loaded: StrokeSeats<bool>,
    },
    /// Both loaded; durable in-game transition is outstanding.
    LoadingPersistencePending,
    /// Awaiting a new action from the active participant.
    AwaitAction {
        /// Active captured connection.
        active: PlayerConnectionId,
        /// One-based hole currently in progress.
        hole: u8,
        /// Global one-based turn number.
        turn: u32,
        /// Active player's required sequence.
        sequence: u32,
    },
    /// Awaiting the result matching the active participant's accepted action.
    AwaitResult {
        /// Active captured connection.
        active: PlayerConnectionId,
        /// One-based hole currently in progress.
        hole: u8,
        /// Global one-based turn number.
        turn: u32,
        /// Sequence of the pending action.
        sequence: u32,
    },
    /// Every other participant left an eighteen-hole match past its third hole; the one left is
    /// asked whether to play on alone (SuperSS `VersusBase::checkNextStepGame`,
    /// `Game Server/GAME/versus_base.cpp:3441-3472`).
    AwaitContinue {
        /// The participant still playing.
        survivor: PlayerConnectionId,
        /// One-based hole currently in progress.
        hole: u8,
    },
    /// Automatic aggregate commit is pending.
    ResultsPending,
    /// Exact no-reward abort is retained until acknowledgement.
    Aborted,
}

/// Actor-owned deadline identity. Generations make stale sleepers harmless.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StrokeDeadline {
    /// Global loading barrier deadline.
    Loading,
    /// Current turn deadline.
    Turn {
        /// Generation captured when the turn started.
        generation: u64,
    },
    /// Whole-game deadline.
    Game {
        /// Generation captured when durable in-game state was confirmed.
        generation: u64,
    },
}

/// Result of a pure deadline transition.
// A settlement carries the whole roster with each player's retail-v1 evidence. These values
// are built once per match end and stay `Copy` across the room, lobby and connection tasks;
// boxing them would only trade that for an allocation.
#[expect(
    clippy::large_enum_variant,
    reason = "one settlement per match end; kept Copy across actor boundaries"
)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StrokeDeadlineOutcome {
    /// Deadline was stale and did not mutate state.
    Stale,
    /// Loading was aborted without reward.
    Aborted(AbortStrokeMatch),
    /// In-game completion automatically prepared settlement.
    Settlement(CommitStrokeMatch),
    /// A participant forfeited and two or more others play on. The turn (or hole) may have
    /// moved, so a fresh turn deadline and announcement are due.
    Forfeited,
    /// A participant left while the hole was loading. The match continues for the others and
    /// the departed player forfeits as soon as the hole is entered.
    Departed,
    /// As [`Self::Departed`], and the departure completed the loading barrier: the durable
    /// in-game transition must now be persisted by a remaining participant.
    InGameRequired(MarkStrokeInGame),
}

/// Loading barrier result.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StrokeLoadingOutcome {
    /// This member loaded; others remain outstanding.
    Waiting,
    /// Everyone loaded and the exact durable transition must be persisted.
    PersistenceRequired(MarkStrokeInGame),
    /// Exact repeat of a member's load completion.
    Duplicate,
}

/// Result of a participant announcing that their ball is in the hole.
#[expect(
    clippy::large_enum_variant,
    reason = "four-seat stroke settlements are plain Copy values moved once per transition"
)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StrokeHoleOutOutcome {
    /// The caller finished; another participant is still playing.
    Waiting,
    /// The caller had already finished this hole.
    Duplicate,
    /// Every participant is terminal and settlement is prepared.
    Settlement(CommitStrokeMatch),
}

/// Accepted relay and optional automatic terminal settlement.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StrokeRelayOutcome {
    disposition: RelayDisposition,
    settlement: Option<CommitStrokeMatch>,
}

impl StrokeRelayOutcome {
    /// Whether the payload was new or an exact replay.
    #[must_use]
    pub const fn disposition(self) -> RelayDisposition {
        self.disposition
    }
    /// Automatic terminal settlement, if this result ended the match.
    #[must_use]
    pub const fn settlement(self) -> Option<CommitStrokeMatch> {
        self.settlement
    }
}

/// Stable pure aggregate rejection.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum StrokeMatchError {
    /// Fixed deterministic reductions no longer satisfy domain bounds.
    #[error("deterministic stroke conditions violate domain invariants")]
    DeterministicConditionsInvariant,
    /// Plan violates duration, roster, condition, or stroke bounds.
    #[error("stroke match start plan is invalid")]
    InvalidPlan,
    /// Command is invalid in this phase.
    #[error("stroke match command is invalid in this phase")]
    InvalidPhase,
    /// Match/result identity drifted.
    #[error("stroke match identity does not match")]
    IdentityMismatch,
    /// Caller is not in the captured roster.
    #[error("stroke command caller is not a participant")]
    NotParticipant,
    /// Caller is not the active participant.
    #[error("stroke command caller does not own the turn")]
    InvalidTurn,
    /// Sequence is stale, skipped, or mismatches the pending action.
    #[error("stroke shot sequence is invalid")]
    InvalidSequence,
    /// Repeated sequence carries different content.
    #[error("stroke shot replay conflicts with accepted content")]
    ConflictingReplay,
    /// Loading progress is not canonical.
    #[error("stroke loading progress must be exactly 100")]
    InvalidProgress,
    /// Checked turn/stroke/settlement construction failed.
    #[error("stroke match invariant failed")]
    Invariant,
    /// Caller is not an authenticated room member.
    #[error("stroke command caller is not a room member")]
    NotMember,
    /// Caller is not owner.
    #[error("stroke start requires room owner")]
    NotOwner,
    /// Start requires two to four members.
    #[error("stroke match requires two to four members")]
    NotExactlyTwo,
    /// Every member must be ready.
    #[error("stroke match requires every member ready")]
    NotReady,
    /// A team match needs one or two players on each side, the same on both.
    #[error("team match teams are unbalanced")]
    UnbalancedTeams,
    /// Account identities must be distinct and match the plan roster.
    #[error("stroke match roster does not match room authority")]
    RosterMismatch,
    /// Bounded command queue full.
    #[error("stroke match command queue is full")]
    QueueFull,
    /// Owning room closed.
    #[error("stroke match room is closed")]
    Closed,
    /// Bounded command deadline elapsed.
    #[error("stroke match command timed out")]
    Timeout,
}

#[derive(Clone, Debug, PartialEq)]
struct PlayerState {
    connection_id: PlayerConnectionId,
    account_id: AccountId,
    sequence: u32,
    strokes: u16,
    completion: Option<StrokeCompletion>,
    last_action: Option<StrokeShotAction>,
    last_result: Option<StrokeShotResult>,
    /// Left the match before the hole was entered; forfeits when it is.
    departed: bool,
    /// Forfeited after finishing the last hole: still a quit, but the card's score stands.
    finished_card: bool,
    /// Where this player's ball lies on the current hole, as the client last reported it.
    ball: Option<BallPosition>,
    /// Strokes on the current hole; in a team match, the team's.
    hole_strokes: u16,
    /// The lie the client last reported for that ball.
    lie: Option<u8>,
    /// The player's bounded shot-sync Pang.
    pang: PangTally,
}

/// A ball or pin position in course coordinates, as the client reports it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BallPosition {
    /// East-west axis.
    pub x: f32,
    /// Height.
    pub y: f32,
    /// North-south axis.
    pub z: f32,
}

impl BallPosition {
    /// Ground distance to another position, ignoring height, as SuperSS's `Location::diffXZ`
    /// measures a ball against the pin (`Game Server/TYPE/pangya_game_st.h:1912-1918`).
    #[must_use]
    pub fn ground_distance(self, other: Self) -> f32 {
        (self.x - other.x).hypot(self.z - other.z)
    }

    const fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }
}

#[expect(
    clippy::large_enum_variant,
    reason = "the retained settlement is a plain value held once per match"
)]
#[derive(Clone, Debug, PartialEq)]
enum ActivePhase {
    Starting,
    Loading(StrokeSeats<bool>),
    LoadingPersistencePending,
    AwaitAction,
    AwaitResult(StrokeShotAction),
    /// Waiting for the sole survivor's answer to the continue-alone offer.
    AwaitContinue,
    ResultsPending(CommitStrokeMatch),
}

#[derive(Clone, Debug, PartialEq)]
struct ActiveMatch {
    plan: StrokeStartPlan,
    /// One-based hole currently being played.
    current_hole: u8,
    players: Vec<PlayerState>,
    phase: ActivePhase,
    active: usize,
    turn: u32,
    turn_generation: u64,
    game_generation: u64,
    /// The continue-alone offer is due once the survivor's shot in flight lands.
    continue_offer_due: bool,
    /// The current hole as the clients describe it (`0x001A`).
    hole_info: Option<HoleInfo>,
    /// Holes won by Red and Blue in a team match.
    team_points: [u8; 2],
    /// The team that won the previous hole, which has the honour on a tie.
    last_hole_winner: Option<u8>,
    /// The hole every player just finished, until the room takes it.
    finished_hole: Option<FinishedHole>,
}

/// A team match's standing: holes won by each team and, once it is over, the winner.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TeamScore {
    /// Holes won by Red (`[0]`) and Blue (`[1]`).
    pub points: [u8; 2],
    /// Red `0`, Blue `1`, or `2` for a draw, as SuperSS's `m_team_win` encodes it
    /// (`Match::requestCalculeTeamWin`, `Game Server/GAME/match.cpp:1170-1183`).
    pub winner: u8,
}

/// One hole as the client describes it when it loads (`0x001A`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HoleInfo {
    /// The course's own hole number.
    pub course_hole: u8,
    /// Par as the client has it.
    pub par: u8,
    /// Tee position (height zero: the frame carries only `x, z`).
    pub tee: BallPosition,
    /// Pin position (height zero).
    pub pin: BallPosition,
}

/// One player's ball on the current hole.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlayerBall {
    /// The player.
    pub connection_id: PlayerConnectionId,
    /// Where the ball lies, once reported.
    pub ball: Option<BallPosition>,
    /// The last reported lie: 2 playable, 3 out of bounds, 4 in the hole, 5 unplayable
    /// (SuperSS `ShotSyncData::SHOT_STATE`, `Game Server/TYPE/game_type.hpp:233-238`).
    pub lie: Option<u8>,
    /// Ground distance from the ball to the pin, when both are known.
    pub distance_to_pin: Option<f32>,
}

/// A read-only view of the hole being played: the pin and every player's ball. Kept for turn
/// order by distance, and shaped so a later admin or shot-calculator reader can expose it as is.
#[derive(Clone, Debug, PartialEq)]
pub struct HoleSnapshot {
    /// One-based position of this hole in the card.
    pub hole: u8,
    /// The hole as the clients described it, once one has.
    pub info: Option<HoleInfo>,
    /// Every participant's ball, in roster order.
    pub players: Vec<PlayerBall>,
}

/// A hole every contending player finished: who played it and in how many strokes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FinishedHole {
    /// One-based hole of the card.
    pub hole: u8,
    /// Each player who holed out or reached the stroke cap on it, with that hole's strokes.
    pub strokes: Vec<(PlayerConnectionId, u16)>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PendingAbort {
    request: AbortStrokeMatch,
    roster: StrokeSeats<PlayerConnectionId>,
}

/// Pure stroke aggregate for two to four players.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StrokeMatchState {
    active: Option<ActiveMatch>,
    pending_abort: Option<PendingAbort>,
}

impl StrokeMatchState {
    /// Constructs open state.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            active: None,
            pending_abort: None,
        }
    }

    /// Stable public phase.
    #[must_use]
    pub fn phase(&self) -> StrokeMatchPhase {
        if self.pending_abort.is_some() {
            return StrokeMatchPhase::Aborted;
        }
        self.active
            .as_ref()
            .map_or(StrokeMatchPhase::Open, |active| {
                let player = &active.players[active.active];
                match active.phase {
                    ActivePhase::Starting => StrokeMatchPhase::Starting,
                    ActivePhase::Loading(loaded) => StrokeMatchPhase::Loading { loaded },
                    ActivePhase::LoadingPersistencePending => {
                        StrokeMatchPhase::LoadingPersistencePending
                    }
                    ActivePhase::AwaitAction => StrokeMatchPhase::AwaitAction {
                        active: player.connection_id,
                        hole: active.current_hole,
                        turn: active.turn,
                        sequence: player.sequence,
                    },
                    ActivePhase::AwaitResult(action) => StrokeMatchPhase::AwaitResult {
                        active: player.connection_id,
                        hole: active.current_hole,
                        turn: active.turn,
                        sequence: action.sequence(),
                    },
                    ActivePhase::AwaitContinue => StrokeMatchPhase::AwaitContinue {
                        survivor: player.connection_id,
                        hole: active.current_hole,
                    },
                    ActivePhase::ResultsPending(_) => StrokeMatchPhase::ResultsPending,
                }
            })
    }

    /// Whether room mutations must remain blocked.
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active.is_some() || self.pending_abort.is_some()
    }

    /// Checked plan while active.
    #[must_use]
    pub fn start_plan(&self) -> Option<&StrokeStartPlan> {
        self.active.as_ref().map(|active| &active.plan)
    }

    /// Captured connection roster while active or awaiting abort acknowledgement.
    #[must_use]
    pub fn roster(&self) -> Option<&[PlayerConnectionId]> {
        self.active
            .as_ref()
            .map(|active| active.plan.roster())
            .or_else(|| {
                self.pending_abort
                    .as_ref()
                    .map(|pending| pending.roster.as_slice())
            })
    }

    /// Captured roster as a copyable value, while active or awaiting abort acknowledgement.
    #[must_use]
    pub fn roster_seats(&self) -> Option<StrokeSeats<PlayerConnectionId>> {
        self.active
            .as_ref()
            .map(|active| active.plan.roster_seats())
            .or_else(|| self.pending_abort.as_ref().map(|pending| pending.roster))
    }

    /// Whether forfeiting everyone who left during the load ends the match, because at most one
    /// participant remains. Only meaningful at the start of the first hole.
    #[must_use]
    pub fn departures_end_match(&self) -> bool {
        self.active.as_ref().is_some_and(|active| {
            active.players.iter().any(|player| player.departed)
                && active
                    .players
                    .iter()
                    .filter(|player| !player.departed)
                    .count()
                    <= 1
        })
    }

    /// Current turn generation, only in an in-game turn phase.
    #[must_use]
    pub fn turn_generation(&self) -> Option<u64> {
        self.active.as_ref().and_then(|active| {
            matches!(
                active.phase,
                ActivePhase::AwaitAction | ActivePhase::AwaitResult(_) | ActivePhase::AwaitContinue
            )
            .then_some(active.turn_generation)
        })
    }

    /// Current game generation after durable in-game confirmation.
    #[must_use]
    pub fn game_generation(&self) -> Option<u64> {
        self.active.as_ref().and_then(|active| {
            matches!(
                active.phase,
                ActivePhase::AwaitAction
                    | ActivePhase::AwaitResult(_)
                    | ActivePhase::ResultsPending(_)
            )
            .then_some(active.game_generation)
        })
    }

    /// Reserves an immutable plan.
    pub fn prepare_start(
        &mut self,
        plan: StrokeStartPlan,
    ) -> Result<BeginStrokeMatch, StrokeMatchError> {
        if self.is_active() {
            return Err(StrokeMatchError::InvalidPhase);
        }
        let begin = plan.begin().clone();
        let players = begin
            .participants()
            .iter()
            .zip(plan.roster())
            .map(|(participant, connection_id)| PlayerState {
                connection_id: *connection_id,
                account_id: participant.account_id(),
                sequence: 1,
                strokes: 0,
                completion: None,
                last_action: None,
                last_result: None,
                departed: false,
                finished_card: false,
                ball: None,
                hole_strokes: 0,
                lie: None,
                pang: PangTally::default(),
            })
            .collect();
        self.active = Some(ActiveMatch {
            players,
            current_hole: 1,
            plan,
            phase: ActivePhase::Starting,
            active: 0,
            turn: 1,
            turn_generation: 0,
            game_generation: 0,
            continue_offer_due: false,
            hole_info: None,
            team_points: [0, 0],
            last_hole_winner: None,
            finished_hole: None,
        });
        Ok(begin)
    }

    /// Confirms exact begin persistence and opens the loading barrier.
    pub fn confirm_begin(
        &mut self,
        match_id: MatchId,
        result_key: MatchResultKey,
    ) -> Result<(), StrokeMatchError> {
        let active = self.active.as_mut().ok_or(StrokeMatchError::InvalidPhase)?;
        if active.phase != ActivePhase::Starting {
            return Err(StrokeMatchError::InvalidPhase);
        }
        verify_ids(active, match_id, result_key)?;
        active.phase = ActivePhase::Loading(
            StrokeSeats::from_slice(&vec![false; active.players.len()])
                .map_err(|_| StrokeMatchError::Invariant)?,
        );
        Ok(())
    }

    /// Cancels only an exact unpersisted reservation.
    pub fn cancel_begin(
        &mut self,
        match_id: MatchId,
        result_key: MatchResultKey,
    ) -> Result<(), StrokeMatchError> {
        let active = self.active.as_ref().ok_or(StrokeMatchError::InvalidPhase)?;
        if active.phase != ActivePhase::Starting {
            return Err(StrokeMatchError::InvalidPhase);
        }
        verify_ids(active, match_id, result_key)?;
        self.active = None;
        Ok(())
    }

    /// Marks one participant loaded. Both orders are equivalent and exact repeats are idempotent.
    pub fn loading_complete(
        &mut self,
        caller: PlayerConnectionId,
        progress: u8,
    ) -> Result<StrokeLoadingOutcome, StrokeMatchError> {
        if progress != 100 {
            return Err(StrokeMatchError::InvalidProgress);
        }
        let active = self.active.as_mut().ok_or(StrokeMatchError::InvalidPhase)?;
        let index = player_index(active, caller)?;
        let ActivePhase::Loading(mut loaded) = active.phase else {
            return if active.phase == ActivePhase::LoadingPersistencePending {
                Ok(StrokeLoadingOutcome::Duplicate)
            } else {
                Err(StrokeMatchError::InvalidPhase)
            };
        };
        if loaded[index] {
            return Ok(StrokeLoadingOutcome::Duplicate);
        }
        loaded = mark_loaded(loaded, index)?;
        if loaded.iter().all(|flag| *flag) {
            let begin = active.plan.begin();
            let mark = MarkStrokeInGame::new(begin.match_id(), begin.result_key());
            active.phase = ActivePhase::LoadingPersistencePending;
            Ok(StrokeLoadingOutcome::PersistenceRequired(mark))
        } else {
            active.phase = ActivePhase::Loading(loaded);
            Ok(StrokeLoadingOutcome::Waiting)
        }
    }

    /// Confirms the exact durable in-game transition and starts turn/game generation one.
    pub fn confirm_in_game(&mut self, mark: MarkStrokeInGame) -> Result<(), StrokeMatchError> {
        let active = self.active.as_mut().ok_or(StrokeMatchError::InvalidPhase)?;
        if active.phase != ActivePhase::LoadingPersistencePending {
            return Err(StrokeMatchError::InvalidPhase);
        }
        verify_ids(active, mark.match_id(), mark.result_key())?;
        active.turn_generation = 1;
        active.game_generation = 1;
        active.phase = ActivePhase::AwaitAction;
        if let Some(shooter) = team_shooter(active) {
            active.active = shooter;
        }
        Ok(())
    }

    /// Forfeits every participant who left during the load, once the hole has been entered.
    ///
    /// Returns the settlement to persist, or `None` while the match continues for the others
    /// (including when nobody left).
    pub fn forfeit_departed(&mut self) -> Result<Option<CommitStrokeMatch>, StrokeMatchError> {
        let Some(active) = self.active.as_ref() else {
            return Ok(None);
        };
        if !active.players.iter().any(|player| player.departed) {
            return Ok(None);
        }
        if !matches!(
            active.phase,
            ActivePhase::AwaitAction | ActivePhase::AwaitResult(_)
        ) {
            return Err(StrokeMatchError::InvalidPhase);
        }
        let departed: Vec<_> = active
            .players
            .iter()
            .filter(|player| player.departed && !is_forfeited(player))
            .map(|player| player.connection_id)
            .collect();
        for connection_id in departed {
            if let Some(commit) = self.forfeit(connection_id, ForfeitReason::Disconnect)? {
                return Ok(Some(commit));
            }
        }
        Ok(None)
    }

    /// Accepts only the active player's expected action, with exact replay recognition even later.
    pub fn accept_action(
        &mut self,
        caller: PlayerConnectionId,
        action: StrokeShotAction,
    ) -> Result<RelayDisposition, StrokeMatchError> {
        let active = self.active.as_mut().ok_or(StrokeMatchError::InvalidPhase)?;
        let index = player_index(active, caller)?;
        let player = &active.players[index];
        if player
            .last_action
            .is_some_and(|previous| previous.sequence() == action.sequence())
        {
            return if player
                .last_action
                .is_some_and(|previous| same_action(previous, action))
            {
                Ok(RelayDisposition::Duplicate)
            } else {
                Err(StrokeMatchError::ConflictingReplay)
            };
        }
        if active.phase != ActivePhase::AwaitAction {
            return Err(StrokeMatchError::InvalidPhase);
        }
        if index != active.active {
            return Err(StrokeMatchError::InvalidTurn);
        }
        if action.sequence() != player.sequence {
            return Err(StrokeMatchError::InvalidSequence);
        }
        active.players[index].last_action = Some(action);
        active.phase = ActivePhase::AwaitResult(action);
        Ok(RelayDisposition::Accepted)
    }

    /// Accepts one matching result, advances authoritative strokes/turn, and automatically
    /// prepares settlement once both participants are terminal.
    pub fn accept_result(
        &mut self,
        caller: PlayerConnectionId,
        result: StrokeShotResult,
    ) -> Result<StrokeRelayOutcome, StrokeMatchError> {
        let active = self.active.as_mut().ok_or(StrokeMatchError::InvalidPhase)?;
        let index = player_index(active, caller)?;
        let player = &active.players[index];
        if player
            .last_result
            .is_some_and(|previous| previous.sequence() == result.sequence())
        {
            return if player
                .last_result
                .is_some_and(|previous| same_result(previous, result))
            {
                Ok(StrokeRelayOutcome {
                    disposition: RelayDisposition::Duplicate,
                    settlement: None,
                })
            } else {
                Err(StrokeMatchError::ConflictingReplay)
            };
        }
        let ActivePhase::AwaitResult(action) = active.phase else {
            return Err(StrokeMatchError::InvalidPhase);
        };
        if index != active.active {
            return Err(StrokeMatchError::InvalidTurn);
        }
        if result.sequence() != action.sequence() {
            return Err(StrokeMatchError::InvalidSequence);
        }
        let next_strokes = active.players[index]
            .strokes
            .checked_add(1)
            .filter(|strokes| *strokes <= u16::from(active.plan.max_strokes))
            .ok_or(StrokeMatchError::Invariant)?;
        let next_sequence = active.players[index]
            .sequence
            .checked_add(1)
            .ok_or(StrokeMatchError::Invariant)?;
        let next_turn = active
            .turn
            .checked_add(1)
            .ok_or(StrokeMatchError::Invariant)?;
        let next_generation = active
            .turn_generation
            .checked_add(1)
            .ok_or(StrokeMatchError::Invariant)?;
        active.players[index].last_result = Some(result);
        active.players[index].sequence = next_sequence;
        let completion = if result.holed() {
            Some(StrokeCompletion::Holed)
        } else if next_strokes == u16::from(active.plan.max_strokes) {
            Some(StrokeCompletion::StrokeCap)
        } else {
            None
        };
        // A team shares one ball: the stroke, and the hole it finishes, are the whole team's
        // (SuperSS `Match::startTime` adds each stroke to the team, `match.cpp:651-684`).
        for member in sharing_ball(active, index) {
            let player = &mut active.players[member];
            player.strokes = next_strokes;
            player.hole_strokes = player.hole_strokes.saturating_add(1);
            if completion.is_some() {
                player.completion = completion;
            }
        }
        active.turn = next_turn;
        conclude_team_hole(active);
        if active
            .players
            .iter()
            .all(|player| player.completion.is_some())
        {
            if more_holes(active) {
                start_next_hole(active)?;
                active.turn_generation = next_generation;
                active.phase = ActivePhase::AwaitAction;
                return Ok(StrokeRelayOutcome {
                    disposition: RelayDisposition::Accepted,
                    settlement: None,
                });
            }
            record_finished_hole(active);
            let commit = build_commit(active)?;
            active.phase = ActivePhase::ResultsPending(commit);
            return Ok(StrokeRelayOutcome {
                disposition: RelayDisposition::Accepted,
                settlement: Some(commit),
            });
        }
        active.active = next_shooter(active, index);
        active.turn_generation = next_generation;
        active.phase = ActivePhase::AwaitAction;
        if active.continue_offer_due {
            let survivor = active.active;
            open_continue_offer(active, survivor)?;
        }
        Ok(StrokeRelayOutcome {
            disposition: RelayDisposition::Accepted,
            settlement: None,
        })
    }

    /// Answers the continue-alone offer (client `0x0036`): play on alone, or end the match now
    /// as the winner by forfeit (SuperSS `room::requestReplyContinueVersus`,
    /// `Game Server/GAME/room.cpp:4295-4330`).
    ///
    /// Returns the settlement when the match ends, or `None` when it plays on.
    ///
    /// # Errors
    ///
    /// Returns [`StrokeMatchError::InvalidPhase`] when no offer is open and
    /// [`StrokeMatchError::InvalidTurn`] when the caller is not the survivor.
    pub fn answer_continue_offer(
        &mut self,
        caller: PlayerConnectionId,
        play_on: bool,
    ) -> Result<Option<CommitStrokeMatch>, StrokeMatchError> {
        let active = self.active.as_mut().ok_or(StrokeMatchError::InvalidPhase)?;
        if active.phase != ActivePhase::AwaitContinue {
            return Err(StrokeMatchError::InvalidPhase);
        }
        let index = player_index(active, caller)?;
        if index != active.active {
            return Err(StrokeMatchError::InvalidTurn);
        }
        if !play_on {
            return settle_for_survivor(active, index).map(Some);
        }
        let next_generation = active
            .turn_generation
            .checked_add(1)
            .ok_or(StrokeMatchError::Invariant)?;
        if active.players[index].completion.is_some() {
            // The survivor had already finished this hole: on to the next one, or the end.
            if more_holes(active) {
                start_next_hole(active)?;
            } else {
                record_finished_hole(active);
                let commit = build_commit(active)?;
                active.phase = ActivePhase::ResultsPending(commit);
                return Ok(Some(commit));
            }
        } else {
            active.turn = active
                .turn
                .checked_add(1)
                .ok_or(StrokeMatchError::Invariant)?;
        }
        active.turn_generation = next_generation;
        active.phase = ActivePhase::AwaitAction;
        Ok(None)
    }

    /// Takes the hole every contending player has just finished, once.
    pub fn take_finished_hole(&mut self) -> Option<FinishedHole> {
        self.active.as_mut()?.finished_hole.take()
    }

    /// The match plan, while a match is held.
    #[must_use]
    pub fn match_plan(&self) -> Option<pangya_domain::MatchPlan> {
        self.active
            .as_ref()
            .map(|active| active.plan.begin().config())
    }

    /// Records the hole a participant's client loaded (`0x001A`): the pin, and the caller's ball
    /// on the tee. SuperSS keeps both from this frame (`VersusBase::requestInitHole` and, for a
    /// team, `Match::requestInitHole`, `Game Server/GAME/match.cpp:266-334`).
    ///
    /// # Errors
    ///
    /// Returns an error when there is no match, the caller is not a participant, or a position
    /// is not finite.
    pub fn hole_info(
        &mut self,
        caller: PlayerConnectionId,
        info: HoleInfo,
    ) -> Result<(), StrokeMatchError> {
        let active = self.active.as_mut().ok_or(StrokeMatchError::InvalidPhase)?;
        let index = player_index(active, caller)?;
        if !info.tee.is_finite() || !info.pin.is_finite() {
            return Err(StrokeMatchError::InvalidProgress);
        }
        active.hole_info = Some(info);
        active.players[index].ball = Some(info.tee);
        active.players[index].lie = None;
        Ok(())
    }

    /// Records where the caller's ball came to rest (`0x001B` shot sync, or a `0x0019` relief
    /// drop). Only the shooter's own report moves its ball: SuperSS ignores a sync another
    /// client sends about someone else (`Match::requestTranslateSyncShotData`,
    /// `Game Server/GAME/match.cpp:745-770`).
    ///
    /// # Errors
    ///
    /// Returns an error when there is no match, the caller is not a participant, or the position
    /// is not finite.
    pub fn ball_moved(
        &mut self,
        caller: PlayerConnectionId,
        position: BallPosition,
        lie: Option<u8>,
    ) -> Result<(), StrokeMatchError> {
        let active = self.active.as_mut().ok_or(StrokeMatchError::InvalidPhase)?;
        let index = player_index(active, caller)?;
        if !position.is_finite() {
            return Err(StrokeMatchError::InvalidProgress);
        }
        // A team's ball is the team's (`Match` keeps one location per team, `match.cpp:766-773`).
        for member in sharing_ball(active, index) {
            active.players[member].ball = Some(position);
            active.players[member].lie = lie;
        }
        Ok(())
    }

    /// The current hole's pin, once a client has reported it.
    #[must_use]
    pub fn pin(&self) -> Option<BallPosition> {
        self.active
            .as_ref()
            .and_then(|active| active.hole_info)
            .map(|info| info.pin)
    }

    /// A team match's standing, while one is active: holes won and, by points, who leads.
    #[must_use]
    pub fn team_score(&self) -> Option<TeamScore> {
        let active = self.active.as_ref()?;
        active.plan.teams?;
        let [red, blue] = active.team_points;
        Some(TeamScore {
            points: active.team_points,
            winner: match red.cmp(&blue) {
                Ordering::Greater => 0,
                Ordering::Less => 1,
                Ordering::Equal => 2,
            },
        })
    }

    /// The hole being played and every player's ball, while a match is active.
    #[must_use]
    pub fn hole_snapshot(&self) -> Option<HoleSnapshot> {
        let active = self.active.as_ref()?;
        let pin = active.hole_info.map(|info| info.pin);
        Some(HoleSnapshot {
            hole: active.current_hole,
            info: active.hole_info,
            players: active
                .players
                .iter()
                .map(|player| PlayerBall {
                    connection_id: player.connection_id,
                    ball: player.ball,
                    lie: player.lie,
                    distance_to_pin: player
                        .ball
                        .zip(pin)
                        .map(|(ball, pin)| ball.ground_distance(pin)),
                })
                .collect(),
        })
    }

    /// Where a participant's ball lies on the current hole, once reported.
    #[must_use]
    pub fn ball(&self, connection_id: PlayerConnectionId) -> Option<BallPosition> {
        let active = self.active.as_ref()?;
        let index = player_index(active, connection_id).ok()?;
        active.players[index].ball
    }

    /// A participant's ground distance to the pin, when both are known.
    #[must_use]
    pub fn distance_to_pin(&self, connection_id: PlayerConnectionId) -> Option<f32> {
        Some(self.ball(connection_id)?.ground_distance(self.pin()?))
    }

    /// Takes one of `caller`'s own shot syncs into their bounded Pang tally, returning what the
    /// bounds removed. A match not settled under `retail-v1` keeps no tally.
    ///
    /// In a team match the ball and its Pang are the team's: SuperSS writes each shot sync's
    /// figures to the team and pays every member the team's (`Match::requestShotSync` and
    /// `Match::requestUpdateTeamPang`, `Game Server/GAME/match.cpp:775-781, 1185-1197`), so the
    /// report goes to every teammate's tally alike.
    pub fn report_pang(
        &mut self,
        caller: PlayerConnectionId,
        sample: ShotPangSample,
    ) -> Result<u32, StrokeMatchError> {
        let active = self.active.as_mut().ok_or(StrokeMatchError::InvalidPhase)?;
        let index = player_index(active, caller)?;
        let Some((_, config)) = active.plan.retail() else {
            return Ok(0);
        };
        let hole_count = active.plan.begin().config().hole_count();
        let removed = active.players[index]
            .pang
            .report(sample, config, hole_count);
        if let Some(teams) = active.plan.teams {
            let team = teams[index];
            for seat in 0..active.players.len() {
                if seat != index && teams[seat] == team {
                    active.players[seat].pang.report(sample, config, hole_count);
                }
            }
        }
        Ok(removed)
    }

    /// Records that a participant's ball is in the hole, without charging a stroke.
    ///
    /// A retail client plays the holing shot through the ordinary action/result pair and only
    /// *then* announces that the hole is over, so counting the announcement as a stroke would
    /// score every hole one over. The announcement is therefore a completion, not a shot.
    ///
    /// # Errors
    ///
    /// Returns an error when the caller is not a participant, when a shot of theirs is still
    /// outstanding, or when no hole is being played.
    pub fn hole_out(
        &mut self,
        caller: PlayerConnectionId,
    ) -> Result<StrokeHoleOutOutcome, StrokeMatchError> {
        let active = self.active.as_mut().ok_or(StrokeMatchError::InvalidPhase)?;
        let index = player_index(active, caller)?;
        // In `AwaitResult` the caller's own shot has not landed yet, so nothing can have holed.
        if active.phase != ActivePhase::AwaitAction {
            return Err(StrokeMatchError::InvalidPhase);
        }
        if active.players[index].completion.is_some() {
            return Ok(StrokeHoleOutOutcome::Duplicate);
        }
        if active.players[index].strokes == 0
            || (active.plan.teams.is_some() && active.players[index].hole_strokes == 0)
        {
            return Err(StrokeMatchError::InvalidPhase);
        }
        for member in sharing_ball(active, index) {
            active.players[member].completion = Some(StrokeCompletion::Holed);
        }
        conclude_team_hole(active);
        if active
            .players
            .iter()
            .all(|player| player.completion.is_some())
        {
            if more_holes(active) {
                start_next_hole(active)?;
                active.turn_generation = active
                    .turn_generation
                    .checked_add(1)
                    .ok_or(StrokeMatchError::Invariant)?;
                return Ok(StrokeHoleOutOutcome::Waiting);
            }
            record_finished_hole(active);
            let commit = build_commit(active)?;
            active.phase = ActivePhase::ResultsPending(commit);
            return Ok(StrokeHoleOutOutcome::Settlement(commit));
        }
        if active.players[active.active].completion.is_some() {
            let next_turn = active
                .turn
                .checked_add(1)
                .ok_or(StrokeMatchError::Invariant)?;
            let next_generation = active
                .turn_generation
                .checked_add(1)
                .ok_or(StrokeMatchError::Invariant)?;
            active.active = next_shooter(active, index);
            active.turn = next_turn;
            active.turn_generation = next_generation;
        }
        Ok(StrokeHoleOutOutcome::Waiting)
    }

    /// Voluntary participant forfeit.
    ///
    /// Returns the settlement when the forfeit ends the match (a sole remaining contender who
    /// had not finished becomes winner-by-forfeit), or `None` while two or more play on.
    pub fn give_up(
        &mut self,
        caller: PlayerConnectionId,
    ) -> Result<Option<CommitStrokeMatch>, StrokeMatchError> {
        self.forfeit(caller, ForfeitReason::GiveUp)
    }

    /// Disconnects a captured participant. Loading aborts; in-game disconnect settles a forfeit.
    pub fn disconnect(
        &mut self,
        caller: PlayerConnectionId,
    ) -> Result<StrokeDeadlineOutcome, StrokeMatchError> {
        if let Some(pending) = self.pending_abort {
            if !pending.roster.contains(&caller) {
                return Err(StrokeMatchError::NotParticipant);
            }
            return Ok(StrokeDeadlineOutcome::Aborted(pending.request));
        }
        let active = self.active.as_ref().ok_or(StrokeMatchError::InvalidPhase)?;
        let _index = player_index(active, caller)?;
        match active.phase {
            // References keep a versus game running for whoever remains when a player leaves
            // during the load: SuperSS removes the player without ending the game
            // (`Game Server/GAME/versus.cpp:98-215`) and pangbox only drops them from the roster
            // (`game/room/room.go:952-968`). Aborting here instead stranded the survivor on the
            // loading screen with no frame telling it the match had ended.
            ActivePhase::Loading(mut loaded) if active.plan.loading_departure_continues => {
                let index = player_index(active, caller)?;
                let others_remain = active
                    .players
                    .iter()
                    .enumerate()
                    .any(|(other, player)| other != index && !player.departed);
                if !others_remain {
                    let abort = self
                        .abort(MatchAbortReason::Disconnect)
                        .ok_or(StrokeMatchError::Invariant)?;
                    return Ok(StrokeDeadlineOutcome::Aborted(abort));
                }
                let active = self.active.as_mut().ok_or(StrokeMatchError::Invariant)?;
                active.players[index].departed = true;
                loaded = mark_loaded(loaded, index)?;
                if loaded.iter().all(|flag| *flag) {
                    let begin = active.plan.begin();
                    let mark = MarkStrokeInGame::new(begin.match_id(), begin.result_key());
                    active.phase = ActivePhase::LoadingPersistencePending;
                    Ok(StrokeDeadlineOutcome::InGameRequired(mark))
                } else {
                    active.phase = ActivePhase::Loading(loaded);
                    Ok(StrokeDeadlineOutcome::Departed)
                }
            }
            ActivePhase::Starting
            | ActivePhase::Loading(_)
            | ActivePhase::LoadingPersistencePending => {
                let abort = self
                    .abort(MatchAbortReason::Disconnect)
                    .ok_or(StrokeMatchError::Invariant)?;
                Ok(StrokeDeadlineOutcome::Aborted(abort))
            }
            ActivePhase::AwaitAction | ActivePhase::AwaitResult(_) => self
                .forfeit(caller, ForfeitReason::Disconnect)
                .map(forfeit_outcome),
            // The survivor left without answering: nobody is left to play on.
            ActivePhase::AwaitContinue => {
                let active = self.active.as_mut().ok_or(StrokeMatchError::Invariant)?;
                let index = player_index(active, caller)?;
                if active.players[index].completion.is_none() {
                    active.players[index].completion =
                        Some(StrokeCompletion::Forfeit(ForfeitReason::Disconnect));
                }
                let commit = build_commit(active)?;
                active.phase = ActivePhase::ResultsPending(commit);
                Ok(StrokeDeadlineOutcome::Settlement(commit))
            }
            ActivePhase::ResultsPending(commit) => Ok(StrokeDeadlineOutcome::Settlement(commit)),
        }
    }

    /// Applies an actor timer only when its phase and generation are current.
    pub fn deadline_expired(
        &mut self,
        deadline: StrokeDeadline,
    ) -> Result<StrokeDeadlineOutcome, StrokeMatchError> {
        let Some(active) = self.active.as_ref() else {
            return Ok(StrokeDeadlineOutcome::Stale);
        };
        match deadline {
            StrokeDeadline::Loading => {
                if !matches!(active.phase, ActivePhase::Loading(_)) {
                    return Ok(StrokeDeadlineOutcome::Stale);
                }
                let abort = self
                    .abort(MatchAbortReason::LoadingTimeout)
                    .ok_or(StrokeMatchError::Invariant)?;
                Ok(StrokeDeadlineOutcome::Aborted(abort))
            }
            StrokeDeadline::Turn { generation } => {
                if generation == active.turn_generation
                    && active.phase == ActivePhase::AwaitContinue
                {
                    // An unanswered offer ends the match, as declining it would.
                    let active = self.active.as_mut().ok_or(StrokeMatchError::Invariant)?;
                    let survivor = active.active;
                    return settle_for_survivor(active, survivor)
                        .map(StrokeDeadlineOutcome::Settlement);
                }
                if generation != active.turn_generation
                    || !matches!(
                        active.phase,
                        ActivePhase::AwaitAction | ActivePhase::AwaitResult(_)
                    )
                {
                    return Ok(StrokeDeadlineOutcome::Stale);
                }
                let caller = active.players[active.active].connection_id;
                self.forfeit(caller, ForfeitReason::TurnTimeout)
                    .map(forfeit_outcome)
            }
            StrokeDeadline::Game { generation } => {
                if generation != active.game_generation
                    || !matches!(
                        active.phase,
                        ActivePhase::AwaitAction
                            | ActivePhase::AwaitResult(_)
                            | ActivePhase::AwaitContinue
                    )
                {
                    return Ok(StrokeDeadlineOutcome::Stale);
                }
                let active = self.active.as_mut().ok_or(StrokeMatchError::Invariant)?;
                for player in &mut active.players {
                    if player.completion.is_none() {
                        player.completion =
                            Some(StrokeCompletion::Forfeit(ForfeitReason::GameTimeout));
                    }
                }
                let commit = build_commit(active)?;
                active.phase = ActivePhase::ResultsPending(commit);
                Ok(StrokeDeadlineOutcome::Settlement(commit))
            }
        }
    }

    /// Returns the automatically retained settlement in terminal state.
    pub fn prepare_settlement(&self) -> Result<CommitStrokeMatch, StrokeMatchError> {
        let active = self.active.as_ref().ok_or(StrokeMatchError::InvalidPhase)?;
        if let ActivePhase::ResultsPending(commit) = active.phase {
            Ok(commit)
        } else {
            Err(StrokeMatchError::InvalidPhase)
        }
    }

    /// Applies only an exact trusted aggregate result and clears to open. A matching committed
    /// result wins an abort race.
    pub fn apply_commit(
        &mut self,
        result: StrokeMatchResult,
    ) -> Result<StrokeMatchResult, StrokeMatchError> {
        if let Some(pending) = self.pending_abort {
            let abort = pending.request;
            if result.match_id() != abort.match_id() || result.result_key() != abort.result_key() {
                return Err(StrokeMatchError::IdentityMismatch);
            }
            self.pending_abort = None;
            return Ok(result);
        }
        let active = self.active.as_ref().ok_or(StrokeMatchError::InvalidPhase)?;
        let ActivePhase::ResultsPending(commit) = active.phase else {
            return Err(StrokeMatchError::InvalidPhase);
        };
        if result.match_id() != commit.match_id()
            || result.result_key() != commit.result_key()
            || result.players().len() != commit.players().len()
        {
            return Err(StrokeMatchError::IdentityMismatch);
        }
        for (actual, expected) in result.players().iter().zip(commit.players()) {
            if actual.participant() != expected.participant()
                || actual.strokes() != expected.strokes()
                || actual.place() != expected.place()
                || actual.completion() != expected.completion()
            {
                return Err(StrokeMatchError::IdentityMismatch);
            }
        }
        self.active = None;
        Ok(result)
    }

    /// Moves any noncommitted state into an exact retained no-reward abort.
    pub fn abort(&mut self, reason: MatchAbortReason) -> Option<AbortStrokeMatch> {
        if let Some(pending) = self.pending_abort {
            return Some(pending.request);
        }
        let active = self.active.take()?;
        let begin = active.plan.begin();
        let abort = AbortStrokeMatch::new(begin.match_id(), begin.result_key(), reason);
        self.pending_abort = Some(PendingAbort {
            request: abort,
            roster: active.plan.roster_seats(),
        });
        Some(abort)
    }

    /// Replaces any noncommitted or pending terminal outcome with a higher-priority abort.
    ///
    /// Service shutdown uses this to ensure a concurrent disconnect/timeout cannot settle rewards.
    pub fn prioritize_abort(&mut self, reason: MatchAbortReason) -> Option<AbortStrokeMatch> {
        if let Some(pending) = self.pending_abort.as_mut() {
            let request = AbortStrokeMatch::new(
                pending.request.match_id(),
                pending.request.result_key(),
                reason,
            );
            pending.request = request;
            return Some(request);
        }
        self.abort(reason)
    }

    /// Retained exact abort.
    #[must_use]
    pub const fn pending_abort(&self) -> Option<AbortStrokeMatch> {
        match self.pending_abort {
            Some(pending) => Some(pending.request),
            None => None,
        }
    }

    /// Clears only the exact acknowledged abort.
    pub fn acknowledge_abort(
        &mut self,
        acknowledged: AbortStrokeMatch,
    ) -> Result<(), StrokeMatchError> {
        match self.pending_abort {
            Some(expected) if expected.request == acknowledged => {
                self.pending_abort = None;
                Ok(())
            }
            Some(_) => Err(StrokeMatchError::IdentityMismatch),
            None => Err(StrokeMatchError::InvalidPhase),
        }
    }

    /// Forfeits one participant.
    ///
    /// With one contender left the match settles at once, as it always has for two players: the
    /// survivor becomes winner-by-forfeit unless they already finished the hole. With more left
    /// it plays on. SuperSS keeps a versus game running while players remain
    /// (`Game Server/GAME/versus.cpp:98-215`); pangbox only drops the leaver from the roster
    /// (`game/room/room.go:952-968`).
    fn forfeit(
        &mut self,
        caller: PlayerConnectionId,
        reason: ForfeitReason,
    ) -> Result<Option<CommitStrokeMatch>, StrokeMatchError> {
        let active = self.active.as_mut().ok_or(StrokeMatchError::InvalidPhase)?;
        if !matches!(
            active.phase,
            ActivePhase::AwaitAction | ActivePhase::AwaitResult(_)
        ) {
            return Err(StrokeMatchError::InvalidPhase);
        }
        let loser = player_index(active, caller)?;
        if is_forfeited(&active.players[loser]) {
            return Err(StrokeMatchError::InvalidPhase);
        }
        // Leaving while the others still play the last hole is a quit, as SuperSS-Dev counts it
        // (`Game Server/GAME/versus.cpp:98-160`), but the finished card's score is kept
        // (`GAME/game.cpp:1310-1330`).
        active.players[loser].finished_card = active.players[loser].completion.is_some()
            && active.current_hole == active.plan.begin().config().hole_count();
        active.players[loser].completion = Some(StrokeCompletion::Forfeit(reason));
        let contenders: Vec<usize> = (0..active.players.len())
            .filter(|index| !is_forfeited(&active.players[*index]))
            .collect();
        // Any departure ends a team match for everyone (SuperSS `Match::deletePlayer` finishes
        // the game, `Game Server/GAME/match.cpp:115-258`); the others are settled as they stand.
        // Before both teams have teed off there is no card to settle: SuperSS sends everyone
        // back to the room instead (`match.cpp:1730-1754`), which a forfeit cannot express, so
        // the match plays on with the leaver's teammate until it can be settled.
        if active.plan.teams.is_some()
            && contenders.len() > 1
            && contenders
                .iter()
                .all(|index| active.players[*index].strokes > 0)
        {
            for index in contenders {
                let player = &mut active.players[index];
                if !matches!(player.completion, Some(StrokeCompletion::Forfeit(_))) {
                    player.completion = Some(StrokeCompletion::StrokeCap);
                }
            }
            let commit = build_commit(active)?;
            active.phase = ActivePhase::ResultsPending(commit);
            return Ok(Some(commit));
        }
        if let [survivor] = contenders.as_slice() {
            let survivor = *survivor;
            if active.plan.teams.is_none() && offers_continue_alone(active, reason) {
                if matches!(active.phase, ActivePhase::AwaitResult(_)) && survivor == active.active
                {
                    // The survivor's shot is in flight; SuperSS asks once it lands
                    // (`versus_base.cpp:853-883`).
                    active.continue_offer_due = true;
                } else {
                    open_continue_offer(active, survivor)?;
                }
                return Ok(None);
            }
            return settle_for_survivor(active, survivor).map(Some);
        }
        let next_generation = active
            .turn_generation
            .checked_add(1)
            .ok_or(StrokeMatchError::Invariant)?;
        if active
            .players
            .iter()
            .all(|player| player.completion.is_some())
        {
            if more_holes(active) {
                start_next_hole(active)?;
                active.turn_generation = next_generation;
                active.phase = ActivePhase::AwaitAction;
                return Ok(None);
            }
            record_finished_hole(active);
            let commit = build_commit(active)?;
            active.phase = ActivePhase::ResultsPending(commit);
            return Ok(Some(commit));
        }
        if loser == active.active {
            active.turn = active
                .turn
                .checked_add(1)
                .ok_or(StrokeMatchError::Invariant)?;
            active.active = next_unfinished(active, loser);
            active.turn_generation = next_generation;
            active.phase = ActivePhase::AwaitAction;
        }
        Ok(None)
    }
}

const fn forfeit_outcome(commit: Option<CommitStrokeMatch>) -> StrokeDeadlineOutcome {
    match commit {
        Some(commit) => StrokeDeadlineOutcome::Settlement(commit),
        None => StrokeDeadlineOutcome::Forfeited,
    }
}

const fn is_forfeited(player: &PlayerState) -> bool {
    matches!(player.completion, Some(StrokeCompletion::Forfeit(_)))
}

fn mark_loaded(
    loaded: StrokeSeats<bool>,
    index: usize,
) -> Result<StrokeSeats<bool>, StrokeMatchError> {
    let mut flags = loaded.to_vec();
    *flags.get_mut(index).ok_or(StrokeMatchError::Invariant)? = true;
    StrokeSeats::from_slice(&flags).map_err(|_| StrokeMatchError::Invariant)
}

/// Whether a forfeit that leaves one contender offers that player to play on alone instead of
/// settling: SuperSS does so in an eighteen-hole versus once the leaver is past its third hole
/// (`seq >= 4`, `Game Server/GAME/versus_base.cpp:3441-3472`); any shorter match, or an earlier
/// departure, ends at once (`:3474-3534`). A whole-game timeout never offers.
fn offers_continue_alone(active: &ActiveMatch, reason: ForfeitReason) -> bool {
    reason != ForfeitReason::GameTimeout
        && active.plan.begin().config().hole_count() == 18
        && active.current_hole >= 4
}

/// Hands the turn to the survivor and waits for its answer to the offer.
fn open_continue_offer(active: &mut ActiveMatch, survivor: usize) -> Result<(), StrokeMatchError> {
    active.continue_offer_due = false;
    active.active = survivor;
    active.turn_generation = active
        .turn_generation
        .checked_add(1)
        .ok_or(StrokeMatchError::Invariant)?;
    active.phase = ActivePhase::AwaitContinue;
    Ok(())
}

/// Ends the match for its sole contender: winner by forfeit unless it already finished the hole.
fn settle_for_survivor(
    active: &mut ActiveMatch,
    survivor: usize,
) -> Result<CommitStrokeMatch, StrokeMatchError> {
    active.continue_offer_due = false;
    if active.players[survivor].completion.is_none() {
        active.players[survivor].completion = Some(StrokeCompletion::WinnerByForfeit);
    }
    let commit = build_commit(active)?;
    active.phase = ActivePhase::ResultsPending(commit);
    Ok(commit)
}

/// Keeps the hole every contending player just finished for the room.
fn record_finished_hole(active: &mut ActiveMatch) {
    let strokes = active
        .players
        .iter()
        .filter(|player| {
            matches!(
                player.completion,
                Some(StrokeCompletion::Holed | StrokeCompletion::StrokeCap)
            )
        })
        .map(|player| (player.connection_id, player.hole_strokes))
        .collect();
    active.finished_hole = Some(FinishedHole {
        hole: active.current_hole,
        strokes,
    });
}

/// Opens the next hole for everyone still contending; a forfeit lasts the whole match.
fn start_next_hole(active: &mut ActiveMatch) -> Result<(), StrokeMatchError> {
    record_finished_hole(active);
    active.current_hole = active
        .current_hole
        .checked_add(1)
        .ok_or(StrokeMatchError::Invariant)?;
    for player in active
        .players
        .iter_mut()
        .filter(|player| !is_forfeited(player))
    {
        player.completion = None;
        player.sequence = 1;
        player.last_action = None;
        player.last_result = None;
        player.hole_strokes = 0;
    }
    // The next hole's tee and pin arrive with its hole information.
    active.hole_info = None;
    for player in &mut active.players {
        player.ball = None;
        player.lie = None;
    }
    active.active = active
        .players
        .iter()
        .position(|player| player.completion.is_none())
        .ok_or(StrokeMatchError::Invariant)?;
    if active.plan.teams.is_some() {
        active.active = team_shooter(active).ok_or(StrokeMatchError::Invariant)?;
    }
    Ok(())
}

fn player_index(
    active: &ActiveMatch,
    caller: PlayerConnectionId,
) -> Result<usize, StrokeMatchError> {
    active
        .players
        .iter()
        .position(|player| player.connection_id == caller)
        .ok_or(StrokeMatchError::NotParticipant)
}

/// Whether another hole follows the one just finished: not after the last, nor once a team match
/// is decided.
fn more_holes(active: &ActiveMatch) -> bool {
    active.current_hole < active.plan.begin().config().hole_count() && !team_match_decided(active)
}

/// Holes left to play after the current one.
fn holes_left(active: &ActiveMatch) -> u8 {
    active
        .plan
        .begin()
        .config()
        .hole_count()
        .saturating_sub(active.current_hole)
}

/// A team match is decided once one team leads by more holes than are left
/// (`Match::changeHole`, `Game Server/GAME/match.cpp:378-435`).
fn team_match_decided(active: &ActiveMatch) -> bool {
    let [red, blue] = active.team_points;
    active.plan.teams.is_some() && red.abs_diff(blue) > holes_left(active)
}

/// The team's seats that are still playing (not forfeited).
fn team_seats(active: &ActiveMatch, team: u8) -> Vec<usize> {
    let Some(teams) = active.plan.teams else {
        return Vec::new();
    };
    (0..active.players.len())
        .filter(|seat| teams[*seat] == team && !is_forfeited(&active.players[*seat]))
        .collect()
}

/// Ends a team-match hole once it is decided, and awards its point.
///
/// The hole ends when both teams are done, or when a team has holed and the other cannot beat
/// it: it has already played as many strokes, or it is one stroke behind and the holing team's
/// lead in holes is larger than the holes left (`Match::changeTurn`,
/// `Game Server/GAME/match.cpp:1492-1503`). A team that has not finished concedes the hole.
///
/// The hole goes to the team that holed in fewer strokes, or to the only team that holed when it
/// took no more strokes than the other; otherwise it is halved (`Match::requestFinishTeamHole`,
/// `match.cpp:1224-1267`). SuperSS also halves a hole both teams holed in different stroke
/// counts, because its test requires the other team never to have holed; that would let the
/// team with more strokes take a half, so the fewer strokes win here instead.
fn conclude_team_hole(active: &mut ActiveMatch) {
    if active.plan.teams.is_none() {
        return;
    }
    let state = |team: u8| -> Option<(bool, bool, u16)> {
        let seats = team_seats(active, team);
        let first = *seats.first()?;
        let player = &active.players[first];
        Some((
            player.completion.is_some(),
            player.completion == Some(StrokeCompletion::Holed),
            player.hole_strokes,
        ))
    };
    let (Some((red_done, red_holed, red_strokes)), Some((blue_done, blue_holed, blue_strokes))) =
        (state(0), state(1))
    else {
        return;
    };
    let lead = |team: usize| active.team_points[team].saturating_sub(active.team_points[1 - team]);
    let left = holes_left(active);
    let red_concedes = blue_holed
        && !red_done
        && (blue_strokes <= red_strokes || (blue_strokes == red_strokes + 1 && lead(1) > left));
    let blue_concedes = red_holed
        && !blue_done
        && (red_strokes <= blue_strokes || (red_strokes == blue_strokes + 1 && lead(0) > left));
    if !((red_done && blue_done) || red_concedes || blue_concedes) {
        return;
    }
    let winner = match (red_holed, blue_holed) {
        (true, true) => match red_strokes.cmp(&blue_strokes) {
            Ordering::Less => Some(0),
            Ordering::Greater => Some(1),
            Ordering::Equal => None,
        },
        (true, false) if red_strokes <= blue_strokes => Some(0),
        (false, true) if blue_strokes <= red_strokes => Some(1),
        _ => None,
    };
    if let Some(team) = winner {
        active.team_points[usize::from(team)] =
            active.team_points[usize::from(team)].saturating_add(1);
    }
    active.last_hole_winner = winner;
    for player in &mut active.players {
        if player.completion.is_none() {
            player.completion = Some(StrokeCompletion::StrokeCap);
        }
    }
}

/// The seats that share `index`'s ball: its whole team in a team match, itself otherwise.
fn sharing_ball(active: &ActiveMatch, index: usize) -> Vec<usize> {
    match active.plan.teams {
        Some(teams) => (0..active.players.len())
            .filter(|seat| {
                *seat == index
                    || (teams[*seat] == teams[index] && !is_forfeited(&active.players[*seat]))
            })
            .collect(),
        None => vec![index],
    }
}

/// Who shoots after `previous`: the next unfinished player in individual play, the team rule
/// in a team match.
fn next_shooter(active: &ActiveMatch, previous: usize) -> usize {
    if active.plan.teams.is_some() {
        team_shooter(active).unwrap_or(previous)
    } else {
        next_unfinished(active, previous)
    }
}

/// The shooter in a team match, or `None` once both teams have finished the hole.
///
/// The team that plays is chosen as SuperSS's `Match::sort_team_turn` orders them
/// (`Game Server/GAME/match.cpp:1839-1866`): a team still on the tee first, then the team whose
/// ball is farther from the pin, then the one with fewer strokes, then Red. Within the team the
/// players alternate, starting with a different one on each hole: player
/// `(hole - 1 + strokes) % size` in room order (`Team::requestCalculePlayerTurn`,
/// `GAME/team.cpp:366-374`, where every stroke advances `player_start_hole`, `match.cpp:664`).
///
/// SuperSS also breaks ties by the previous hole's winner, points and Pang; those come with
/// team scoring.
fn team_shooter(active: &ActiveMatch) -> Option<usize> {
    let teams = active.plan.teams?;
    // A player who left is skipped; the teammate plays the team's ball on.
    let members = |team: u8| -> Vec<usize> {
        (0..active.players.len())
            .filter(|seat| teams[*seat] == team && !is_forfeited(&active.players[*seat]))
            .collect()
    };
    let distance = |seat: usize| -> Option<f32> {
        Some(
            active.players[seat]
                .ball?
                .ground_distance(active.hole_info?.pin),
        )
    };
    let mut playing: Vec<(u8, Vec<usize>)> = [0_u8, 1]
        .into_iter()
        .map(|team| (team, members(team)))
        .filter(|(_, seats)| {
            seats
                .first()
                .is_some_and(|seat| active.players[*seat].completion.is_none())
        })
        .collect();
    playing.sort_by(|(left_team, left), (right_team, right)| {
        let (left_seat, right_seat) = (left[0], right[0]);
        let left_strokes = active.players[left_seat].hole_strokes;
        let right_strokes = active.players[right_seat].hole_strokes;
        (left_strokes != 0)
            .cmp(&(right_strokes != 0))
            .then_with(|| {
                // Farther first; an unreported ball compares equal.
                match (distance(left_seat), distance(right_seat)) {
                    (Some(left), Some(right)) => right.total_cmp(&left),
                    _ => Ordering::Equal,
                }
            })
            .then_with(|| left_strokes.cmp(&right_strokes))
            .then_with(|| {
                // The previous hole's winner has the honour, then the team ahead.
                let won = |team: u8| active.last_hole_winner == Some(team);
                won(*right_team).cmp(&won(*left_team))
            })
            .then_with(|| {
                active.team_points[usize::from(*right_team)]
                    .cmp(&active.team_points[usize::from(*left_team)])
            })
            .then_with(|| left_team.cmp(right_team))
    });
    let (_, seats) = playing.first()?;
    let hole_index = usize::from(active.current_hole.saturating_sub(1));
    let strokes = usize::from(active.players[seats[0]].hole_strokes);
    seats.get((hole_index + strokes) % seats.len()).copied()
}

/// The next unfinished player after `previous` in roster order, wrapping; for two players this
/// alternates exactly as before.
fn next_unfinished(active: &ActiveMatch, previous: usize) -> usize {
    let count = active.players.len();
    (1..=count)
        .map(|offset| (previous + offset) % count)
        .find(|index| active.players[*index].completion.is_none())
        .unwrap_or(previous)
}

fn verify_ids(
    active: &ActiveMatch,
    match_id: MatchId,
    result_key: MatchResultKey,
) -> Result<(), StrokeMatchError> {
    let begin = active.plan.begin();
    if begin.match_id() == match_id && begin.result_key() == result_key {
        Ok(())
    } else {
        Err(StrokeMatchError::IdentityMismatch)
    }
}

fn completion_order(completion: StrokeCompletion) -> u8 {
    match completion {
        StrokeCompletion::Holed => 0,
        StrokeCompletion::StrokeCap => 1,
        StrokeCompletion::WinnerByForfeit => 2,
        // Running out of game time is not walking away: with three or more players a direct
        // forfeit can precede a game timeout, and it must still rank last.
        StrokeCompletion::Forfeit(ForfeitReason::GameTimeout) => 3,
        StrokeCompletion::Forfeit(_) => 4,
    }
}

/// A seat's team rank in a team match: the team with more holes won places first. Zero for
/// individual play and for both teams of a draw.
fn team_rank(active: &ActiveMatch, seat: usize) -> u8 {
    let Some(teams) = active.plan.teams else {
        return 0;
    };
    let own = active.team_points[usize::from(teams[seat])];
    let other = active.team_points[usize::from(1 - teams[seat])];
    u8::from(own < other)
}

fn compare_players(left: (usize, &PlayerState), right: (usize, &PlayerState)) -> Ordering {
    let left_completion = left
        .1
        .completion
        .unwrap_or(StrokeCompletion::Forfeit(ForfeitReason::GameTimeout));
    let right_completion = right
        .1
        .completion
        .unwrap_or(StrokeCompletion::Forfeit(ForfeitReason::GameTimeout));
    completion_order(left_completion)
        .cmp(&completion_order(right_completion))
        .then_with(|| left.1.strokes.cmp(&right.1.strokes))
        .then_with(|| left.0.cmp(&right.0))
}

fn domain_completion(completion: StrokeCompletion) -> DomainCompletion {
    match completion {
        StrokeCompletion::Holed => DomainCompletion::Holed,
        StrokeCompletion::StrokeCap => DomainCompletion::StrokeCap,
        StrokeCompletion::WinnerByForfeit => DomainCompletion::WinnerByForfeit,
        StrokeCompletion::Forfeit(ForfeitReason::GiveUp) => DomainCompletion::GiveUp,
        StrokeCompletion::Forfeit(ForfeitReason::Disconnect) => DomainCompletion::Disconnect,
        StrokeCompletion::Forfeit(ForfeitReason::TurnTimeout) => DomainCompletion::TurnTimeout,
        StrokeCompletion::Forfeit(ForfeitReason::GameTimeout) => DomainCompletion::GameTimeout,
    }
}

fn build_commit(active: &ActiveMatch) -> Result<CommitStrokeMatch, StrokeMatchError> {
    let mut ranking: Vec<usize> = (0..active.players.len()).collect();
    // A player who walked away always ranks below every finisher (the storage pairing rule);
    // among the rest a team match ranks the winning team first.
    let walked = |seat: usize| is_forfeited(&active.players[seat]);
    ranking.sort_by(|left, right| {
        walked(*left)
            .cmp(&walked(*right))
            .then_with(|| team_rank(active, *left).cmp(&team_rank(active, *right)))
            .then_with(|| {
                compare_players(
                    (*left, &active.players[*left]),
                    (*right, &active.players[*right]),
                )
            })
    });
    let participants = active.plan.begin().participants();
    let players = (0..active.players.len())
        .map(|index| {
            let completion = active.players[index]
                .completion
                .ok_or(StrokeMatchError::Invariant)?;
            // A team card is a team's, not a player's round: it never sets a course record, so
            // a holed team card settles as a played-out card.
            let completion = if active.plan.teams.is_some() && completion == StrokeCompletion::Holed
            {
                StrokeCompletion::StrokeCap
            } else {
                completion
            };
            let rank = ranking
                .iter()
                .position(|ranked| *ranked == index)
                .ok_or(StrokeMatchError::Invariant)?;
            let player = StrokePlayerCommit::new(
                participants[index],
                active.players[index].strokes,
                StrokePlace::from_rank(rank).ok_or(StrokeMatchError::Invariant)?,
                domain_completion(completion),
            )
            .map_err(|_| StrokeMatchError::Invariant)?;
            if active.players[index].finished_card {
                player
                    .with_finished_card()
                    .map_err(|_| StrokeMatchError::Invariant)
            } else {
                Ok(player)
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    let players = StrokeSeats::from_slice(&players).map_err(|_| StrokeMatchError::Invariant)?;
    let begin = active.plan.begin();
    let commit = CommitStrokeMatch::new(
        begin.match_id(),
        begin.result_key(),
        begin.config(),
        players,
    )
    .map_err(|_| StrokeMatchError::Invariant)?;
    let Some((context, _)) = active.plan.retail() else {
        return Ok(commit);
    };
    let mut evidence =
        [pangya_domain::RetailRewardEvidence::default(); pangya_domain::MAX_STROKE_PLAYERS];
    for (slot, player) in evidence.iter_mut().zip(&active.players) {
        // Everyone plays the same hole; a player who left is paid nothing regardless.
        *slot = player.pang.evidence(active.current_hole);
    }
    if let Some(teams) = active.plan.teams {
        // A team match pays the clear bonus to both teams when it ends on the course, decided
        // or played out (`Match::changeHole`, `Game Server/GAME/match.cpp:399-426`); a
        // departure ends it from `Match::deletePlayer` without one. A departure before both
        // teams teed off lets the match play on here, and it still pays no clear bonus.
        let cleared = !active.players.iter().any(is_forfeited);
        let [red, blue] = active.team_points;
        let winner = match red.cmp(&blue) {
            Ordering::Greater => Some(0),
            Ordering::Less => Some(1),
            Ordering::Equal => None,
        };
        for (seat, slot) in evidence.iter_mut().enumerate().take(active.players.len()) {
            slot.cleared = cleared;
            // A draw loses for nobody (`Match::requestFinishExpGame`, `match.cpp:1140-1141`).
            slot.team_lost = winner.is_some_and(|winner| teams[seat] != winner);
        }
    }
    Ok(commit.with_retail(pangya_domain::RetailStrokeTerms { context, evidence }))
}

fn same_action(left: StrokeShotAction, right: StrokeShotAction) -> bool {
    left.sequence() == right.sequence()
        && left.club() == right.club()
        && left.power().to_bits() == right.power().to_bits()
        && left.angle().to_bits() == right.angle().to_bits()
        && left.spin().to_bits() == right.spin().to_bits()
        && left.curve().to_bits() == right.curve().to_bits()
}

fn same_result(left: StrokeShotResult, right: StrokeShotResult) -> bool {
    left.sequence() == right.sequence()
        && left.x().to_bits() == right.x().to_bits()
        && left.y().to_bits() == right.y().to_bits()
        && left.z().to_bits() == right.z().to_bits()
        && left.lie() == right.lie()
        && left.holed() == right.holed()
}

#[cfg(test)]
mod tests {
    use pangya_domain::{
        AccountId, CatalogFingerprint, CourseId, MatchPlan, MatchSeed, ServerBalances,
        StrokeParticipant, StrokePlayerResult, StrokeRosterOrder, StrokeSeats,
        synthetic_stroke_player_reward_v1, synthetic_stroke_reward_v1,
    };
    use pangya_protocol::Lie;
    use proptest::prelude::*;
    use uuid::Uuid;

    use super::*;

    fn connection(value: u64) -> PlayerConnectionId {
        PlayerConnectionId::new(value).unwrap_or_else(|_| unreachable!())
    }

    fn plan(max_strokes: u8) -> StrokeStartPlan {
        plan_with_holes(max_strokes, 1)
    }

    fn plan_with_holes(max_strokes: u8, hole_count: u8) -> StrokeStartPlan {
        let seed = MatchSeed::new([0; 32]);
        let (weather, wind) = deterministic_conditions(seed).unwrap_or_else(|_| unreachable!());
        let participants = [
            StrokeParticipant::new(
                AccountId::new(11).unwrap_or_else(|_| unreachable!()),
                StrokeRosterOrder::First,
                MatchResultKey::new(Uuid::from_u128(3)),
            ),
            StrokeParticipant::new(
                AccountId::new(22).unwrap_or_else(|_| unreachable!()),
                StrokeRosterOrder::Second,
                MatchResultKey::new(Uuid::from_u128(4)),
            ),
        ];
        let begin = BeginStrokeMatch::new(
            MatchId::new(Uuid::from_u128(1)),
            MatchResultKey::new(Uuid::from_u128(2)),
            participants,
            MatchPlan::with_holes(
                CourseId::new(1).unwrap_or_else(|_| unreachable!()),
                hole_count,
                0,
                4,
            )
            .unwrap_or_else(|_| unreachable!()),
            CatalogFingerprint::new([7; 32]),
            seed,
            weather,
            wind,
        )
        .unwrap_or_else(|_| unreachable!());
        StrokeStartPlan::new(
            begin,
            [connection(1), connection(2)],
            Duration::from_secs(5),
            Duration::from_secs(6),
            Duration::from_secs(30),
            max_strokes,
        )
        .unwrap_or_else(|_| unreachable!())
    }

    fn action(sequence: u32, power: f32) -> StrokeShotAction {
        StrokeShotAction::new(sequence, 1, power, 0.0, 0.0, 0.0).unwrap_or_else(|_| unreachable!())
    }

    fn result(sequence: u32, x: f32, holed: bool) -> StrokeShotResult {
        StrokeShotResult::new(sequence, x, 0.0, 0.0, Lie::Fairway, holed)
            .unwrap_or_else(|_| unreachable!())
    }

    fn persisted(commit: CommitStrokeMatch) -> StrokeMatchResult {
        let players = [0_usize, 1_usize].map(|index| {
            let input = commit.players()[index];
            let reward = synthetic_stroke_player_reward_v1(commit.config(), input)
                .unwrap_or_else(|_| unreachable!());
            StrokePlayerResult::new(input, reward, ServerBalances::from_persisted(100, 100))
        });
        StrokeMatchResult::new(commit.match_id(), commit.result_key(), players)
    }

    fn loading(state: &mut StrokeMatchState, plan: &StrokeStartPlan) {
        assert!(state.prepare_start(plan.clone()).is_ok());
        assert!(
            state
                .confirm_begin(plan.begin().match_id(), plan.begin().result_key())
                .is_ok()
        );
    }

    fn playing(state: &mut StrokeMatchState, plan: &StrokeStartPlan, reverse: bool) {
        loading(state, plan);
        let roster = plan.roster();
        let order = if reverse {
            [roster[1], roster[0]]
        } else {
            [roster[0], roster[1]]
        };
        assert_eq!(
            state.loading_complete(order[0], 100),
            Ok(StrokeLoadingOutcome::Waiting)
        );
        let mark = match state.loading_complete(order[1], 100) {
            Ok(StrokeLoadingOutcome::PersistenceRequired(mark)) => mark,
            _ => unreachable!(),
        };
        assert!(state.confirm_in_game(mark).is_ok());
    }

    fn plan_for(players: usize, hole_count: u8) -> StrokeStartPlan {
        let seed = MatchSeed::new([0; 32]);
        let (weather, wind) = deterministic_conditions(seed).unwrap_or_else(|_| unreachable!());
        let participants: Vec<_> = (0..players)
            .map(|index| {
                StrokeParticipant::new(
                    AccountId::new(11 * (i64::try_from(index).unwrap_or(0) + 1))
                        .unwrap_or_else(|_| unreachable!()),
                    StrokeRosterOrder::from_index(index).unwrap_or_else(|| unreachable!()),
                    MatchResultKey::new(Uuid::from_u128(3 + index as u128)),
                )
            })
            .collect();
        let begin = BeginStrokeMatch::new(
            MatchId::new(Uuid::from_u128(1)),
            MatchResultKey::new(Uuid::from_u128(2)),
            StrokeSeats::from_slice(&participants).unwrap_or_else(|_| unreachable!()),
            MatchPlan::with_holes(
                CourseId::new(1).unwrap_or_else(|_| unreachable!()),
                hole_count,
                0,
                4,
            )
            .unwrap_or_else(|_| unreachable!()),
            CatalogFingerprint::new([7; 32]),
            seed,
            weather,
            wind,
        )
        .unwrap_or_else(|_| unreachable!());
        let roster: Vec<_> = (1..=players as u64).map(connection).collect();
        StrokeStartPlan::new(
            begin,
            StrokeSeats::from_slice(&roster).unwrap_or_else(|_| unreachable!()),
            Duration::from_secs(5),
            Duration::from_secs(6),
            Duration::from_secs(30),
            10,
        )
        .unwrap_or_else(|_| unreachable!())
    }

    fn playing_all(state: &mut StrokeMatchState, plan: &StrokeStartPlan) {
        loading(state, plan);
        let roster = plan.roster().to_vec();
        let (last, rest) = roster.split_last().unwrap_or_else(|| unreachable!());
        for connection_id in rest {
            assert_eq!(
                state.loading_complete(*connection_id, 100),
                Ok(StrokeLoadingOutcome::Waiting)
            );
        }
        let mark = match state.loading_complete(*last, 100) {
            Ok(StrokeLoadingOutcome::PersistenceRequired(mark)) => mark,
            other => unreachable!("{other:?}"),
        };
        assert!(state.confirm_in_game(mark).is_ok());
    }

    fn shoot(
        state: &mut StrokeMatchState,
        caller: u64,
        sequence: u32,
        holed: bool,
    ) -> Option<CommitStrokeMatch> {
        assert_eq!(
            state.accept_action(connection(caller), action(sequence, 1.0)),
            Ok(RelayDisposition::Accepted)
        );
        state
            .accept_result(connection(caller), result(sequence, 0.0, holed))
            .unwrap_or_else(|error| unreachable!("{error:?}"))
            .settlement()
    }

    fn finish_shot(
        state: &mut StrokeMatchState,
        caller: u64,
        sequence: u32,
    ) -> Option<CommitStrokeMatch> {
        state
            .accept_result(connection(caller), result(sequence, 0.0, false))
            .unwrap_or_else(|error| unreachable!("{error:?}"))
            .settlement()
    }

    fn active_player(state: &StrokeMatchState) -> Option<PlayerConnectionId> {
        match state.phase() {
            StrokeMatchPhase::AwaitAction { active, .. } => Some(active),
            _ => None,
        }
    }

    /// A two-player eighteen-hole match with three holes played, waiting on player one at the
    /// fourth.
    fn at_hole_four() -> StrokeMatchState {
        let plan = plan_with_holes(30, 18);
        let mut state = StrokeMatchState::new();
        playing(&mut state, &plan, false);
        for _ in 1..4 {
            assert_eq!(shoot(&mut state, 1, 1, true), None);
            assert_eq!(shoot(&mut state, 2, 1, true), None);
        }
        assert!(matches!(
            state.phase(),
            StrokeMatchPhase::AwaitAction { hole: 4, active, .. } if active == connection(1)
        ));
        state
    }

    #[test]
    fn a_departure_past_the_third_of_eighteen_holes_lets_the_survivor_play_on_alone() {
        let mut state = at_hole_four();
        assert_eq!(
            state.disconnect(connection(2)),
            Ok(StrokeDeadlineOutcome::Forfeited)
        );
        assert!(matches!(
            state.phase(),
            StrokeMatchPhase::AwaitContinue { survivor, hole: 4 } if survivor == connection(1)
        ));
        assert_eq!(
            state.answer_continue_offer(connection(2), true),
            Err(StrokeMatchError::InvalidTurn)
        );
        assert_eq!(state.answer_continue_offer(connection(1), true), Ok(None));
        assert_eq!(active_player(&state), Some(connection(1)));
        for hole in 4..=18 {
            let settled = shoot(&mut state, 1, 1, true);
            if hole < 18 {
                assert_eq!(settled, None, "hole {hole}");
                assert_eq!(active_player(&state), Some(connection(1)));
            } else {
                let commit = settled.unwrap_or_else(|| unreachable!());
                assert_eq!(commit.players()[0].strokes(), 18);
                assert_eq!(commit.players()[0].completion(), DomainCompletion::Holed);
                assert_eq!(
                    commit.players()[1].completion(),
                    DomainCompletion::Disconnect
                );
            }
        }
    }

    #[test]
    fn declining_or_ignoring_the_offer_ends_the_match_for_the_survivor() {
        let mut state = at_hole_four();
        assert_eq!(state.give_up(connection(2)), Ok(None));
        let commit = state
            .answer_continue_offer(connection(1), false)
            .unwrap_or_else(|error| unreachable!("{error:?}"))
            .unwrap_or_else(|| unreachable!());
        assert_eq!(
            commit.players()[0].completion(),
            DomainCompletion::WinnerByForfeit
        );
        assert_eq!(state.phase(), StrokeMatchPhase::ResultsPending);

        let mut state = at_hole_four();
        assert_eq!(
            state.disconnect(connection(2)),
            Ok(StrokeDeadlineOutcome::Forfeited)
        );
        let generation = state.turn_generation().unwrap_or_else(|| unreachable!());
        assert!(matches!(
            state.deadline_expired(StrokeDeadline::Turn { generation }),
            Ok(StrokeDeadlineOutcome::Settlement(_))
        ));
    }

    #[test]
    fn the_offer_waits_for_the_survivors_shot_in_flight() {
        let mut state = at_hole_four();
        assert_eq!(
            state.accept_action(connection(1), action(1, 1.0)),
            Ok(RelayDisposition::Accepted)
        );
        assert_eq!(
            state.disconnect(connection(2)),
            Ok(StrokeDeadlineOutcome::Forfeited)
        );
        assert!(matches!(
            state.phase(),
            StrokeMatchPhase::AwaitResult { .. }
        ));
        assert!(
            state
                .accept_result(connection(1), result(1, 0.0, false))
                .is_ok_and(|outcome| outcome.settlement().is_none())
        );
        assert!(matches!(
            state.phase(),
            StrokeMatchPhase::AwaitContinue { survivor, .. } if survivor == connection(1)
        ));
    }

    #[test]
    fn a_departure_before_the_fourth_hole_or_in_a_short_match_settles_at_once() {
        let plan = plan_with_holes(30, 18);
        let mut state = StrokeMatchState::new();
        playing(&mut state, &plan, false);
        assert!(matches!(
            state.disconnect(connection(2)),
            Ok(StrokeDeadlineOutcome::Settlement(_))
        ));

        let plan = plan_with_holes(30, 9);
        let mut state = StrokeMatchState::new();
        playing(&mut state, &plan, false);
        for _ in 1..6 {
            assert_eq!(shoot(&mut state, 1, 1, true), None);
            assert_eq!(shoot(&mut state, 2, 1, true), None);
        }
        assert!(matches!(
            state.disconnect(connection(2)),
            Ok(StrokeDeadlineOutcome::Settlement(_))
        ));
    }

    #[test]
    fn teams_share_a_ball_the_farther_team_plays_and_teammates_alternate() {
        // Seats 1 and 3 are Red, 2 and 4 Blue.
        let plan = plan_for(4, 2)
            .with_teams(&[0, 1, 0, 1])
            .unwrap_or_else(|_| unreachable!());
        let mut state = StrokeMatchState::new();
        playing_all(&mut state, &plan);
        let at = |z: f32| BallPosition { x: 0.0, y: 0.0, z };
        for seat in 1..=4 {
            assert_eq!(
                state.hole_info(
                    connection(seat),
                    HoleInfo {
                        course_hole: 1,
                        par: 4,
                        tee: at(0.0),
                        pin: at(300.0),
                    }
                ),
                Ok(())
            );
        }
        // Red tees off first, with its first player on hole 1.
        assert_eq!(active_player(&state), Some(connection(1)));
        // The client's sync (`0x001B`) lands before its shot-end barrier (`0x001C`).
        assert_eq!(
            state.accept_action(connection(1), action(1, 1.0)),
            Ok(RelayDisposition::Accepted)
        );
        assert_eq!(state.ball_moved(connection(1), at(200.0), Some(2)), Ok(()));
        assert_eq!(finish_shot(&mut state, 1, 1), None);
        // Blue has not teed off yet.
        assert_eq!(active_player(&state), Some(connection(2)));
        assert_eq!(
            state.accept_action(connection(2), action(1, 1.0)),
            Ok(RelayDisposition::Accepted)
        );
        assert_eq!(state.ball_moved(connection(2), at(250.0), Some(2)), Ok(()));
        assert_eq!(finish_shot(&mut state, 2, 1), None);
        // Red's ball is 100 away against Blue's 50: Red again, its other player.
        assert_eq!(active_player(&state), Some(connection(3)));
        assert_eq!(shoot(&mut state, 3, 1, false), None);
        assert_eq!(
            state.hole_out(connection(3)),
            Ok(StrokeHoleOutOutcome::Waiting)
        );
        // Red holed in two; Blue, on one, plays on with its other player.
        assert_eq!(active_player(&state), Some(connection(4)));
        // Blue's second stroke misses: it cannot beat Red's two any more, so it concedes and the
        // hole goes to Red.
        assert_eq!(shoot(&mut state, 4, 1, false), None);
        assert_eq!(
            state.team_score(),
            Some(TeamScore {
                points: [1, 0],
                winner: 0
            })
        );
        // Hole 2: Red, the last winner, first again, now starting with its second player.
        assert!(matches!(
            state.phase(),
            StrokeMatchPhase::AwaitAction { hole: 2, .. }
        ));
        assert_eq!(active_player(&state), Some(connection(3)));
        assert_eq!(
            state.accept_action(connection(1), action(1, 1.0)),
            Err(StrokeMatchError::InvalidTurn)
        );
        assert_eq!(
            state.hole_out(connection(2)),
            Err(StrokeMatchError::InvalidPhase),
            "no team holes out before its first stroke"
        );
        assert_eq!(shoot(&mut state, 3, 1, false), None);
        // Red holes in one on the last hole, a hole up: Blue, on none, could at best halve it,
        // which no longer matters, so the match ends there (`match.cpp:1496-1503`).
        let commit = match state.hole_out(connection(1)) {
            Ok(StrokeHoleOutOutcome::Settlement(commit)) => commit,
            other => unreachable!("{other:?}"),
        };
        // Every player carries the team's strokes (Red 2 + 1, Blue 2); Red places first, and no
        // team card counts as a holed round.
        let standings: Vec<_> = commit
            .players()
            .iter()
            .map(|player| (player.strokes(), player.place(), player.completion()))
            .collect();
        assert_eq!(
            standings,
            [
                (3, StrokePlace::First, DomainCompletion::StrokeCap),
                (2, StrokePlace::Third, DomainCompletion::StrokeCap),
                (3, StrokePlace::Second, DomainCompletion::StrokeCap),
                (2, StrokePlace::Fourth, DomainCompletion::StrokeCap),
            ]
        );
        // The hole itself is halved: Red holed in more strokes than Blue had played
        // (`match.cpp:1240-1247`), so the match ends 1-0 to Red.
        assert_eq!(
            state.team_score(),
            Some(TeamScore {
                points: [1, 0],
                winner: 0
            })
        );
    }

    #[test]
    fn a_team_two_holes_up_with_one_left_wins_early() {
        let plan = plan_for(2, 3)
            .with_teams(&[0, 1])
            .unwrap_or_else(|_| unreachable!());
        let mut state = StrokeMatchState::new();
        playing_all(&mut state, &plan);
        // Holes 1 and 2: Red tees off and holes in one; Blue's miss concedes each.
        for hole in 1..=2_u32 {
            assert_eq!(active_player(&state), Some(connection(1)));
            assert_eq!(shoot(&mut state, 1, 1, false), None);
            assert_eq!(
                state.hole_out(connection(1)),
                Ok(StrokeHoleOutOutcome::Waiting)
            );
            assert_eq!(active_player(&state), Some(connection(2)));
            let commit = shoot(&mut state, 2, 1, false);
            if hole == 2 {
                // Two up with one hole left: Blue cannot catch up, so the match ends.
                let commit = commit.unwrap_or_else(|| unreachable!());
                let places: Vec<_> = commit
                    .players()
                    .iter()
                    .map(|player| player.place())
                    .collect();
                assert_eq!(places, [StrokePlace::First, StrokePlace::Second]);
            } else {
                assert_eq!(commit, None);
            }
        }
        assert_eq!(
            state.team_score(),
            Some(TeamScore {
                points: [2, 0],
                winner: 0
            })
        );
    }

    #[test]
    fn any_departure_ends_a_two_against_two_match() {
        let plan = plan_for(4, 2)
            .with_teams(&[0, 1, 0, 1])
            .unwrap_or_else(|_| unreachable!());
        let mut state = StrokeMatchState::new();
        playing_all(&mut state, &plan);
        // Before both teams tee off the match cannot be settled and plays on.
        assert_eq!(
            state.give_up(connection(3)),
            Ok(None),
            "Red's other player plays on"
        );
        assert_eq!(shoot(&mut state, 1, 1, false), None);
        assert_eq!(shoot(&mut state, 2, 1, false), None);
        let commit = match state.disconnect(connection(4)) {
            Ok(StrokeDeadlineOutcome::Settlement(commit)) => commit,
            other => unreachable!("{other:?}"),
        };
        let completions: Vec<_> = commit
            .players()
            .iter()
            .map(|player| player.completion())
            .collect();
        assert_eq!(
            completions,
            [
                DomainCompletion::StrokeCap,
                DomainCompletion::StrokeCap,
                DomainCompletion::GiveUp,
                DomainCompletion::Disconnect
            ]
        );
        let places: Vec<_> = commit
            .players()
            .iter()
            .map(|player| player.place())
            .collect();
        assert!(places[2] > places[0] && places[3] > places[1]);
    }

    fn match_context() -> pangya_domain::RetailRewardContext {
        pangya_domain::RetailRewardContext {
            mode: pangya_domain::RetailRewardMode::Match { lost: false },
            course: pangya_domain::RetailCourseReward::plain(0),
            shuffle: false,
            rates: pangya_domain::RetailRewardRates::default(),
            card_field: 1,
        }
    }

    /// A team match decided on the course pays both teams the clear bonus and marks only the
    /// losing team's seats as lost (`GAME/match.cpp:399-426, 1128-1166`).
    #[test]
    fn a_decided_team_match_settles_the_losers_seats_as_lost_and_both_as_cleared() {
        let plan = plan_for(2, 3)
            .with_teams(&[0, 1])
            .unwrap_or_else(|_| unreachable!())
            .with_retail(match_context(), RetailRewardConfig::default());
        let mut state = StrokeMatchState::new();
        playing_all(&mut state, &plan);
        let mut settled = None;
        for _ in 1..=2 {
            assert_eq!(shoot(&mut state, 1, 1, false), None);
            assert_eq!(
                state.hole_out(connection(1)),
                Ok(StrokeHoleOutOutcome::Waiting)
            );
            settled = shoot(&mut state, 2, 1, false);
        }
        let commit = settled.unwrap_or_else(|| unreachable!("decided after two holes"));
        let terms = commit.retail().unwrap_or_else(|| unreachable!());
        assert_eq!(terms.context, match_context());
        assert_eq!(
            terms.evidence[..2]
                .iter()
                .map(|evidence| (evidence.team_lost, evidence.cleared))
                .collect::<Vec<_>>(),
            [(false, true), (true, true)]
        );
    }

    /// The team ball's Pang is the team's: a shot sync from one member is every member's, and
    /// a departure settles without a clear bonus.
    #[test]
    fn a_team_shares_its_pang_and_a_departure_pays_no_clear_bonus() {
        let plan = plan_for(4, 2)
            .with_teams(&[0, 1, 0, 1])
            .unwrap_or_else(|_| unreachable!())
            .with_retail(match_context(), RetailRewardConfig::default());
        let mut state = StrokeMatchState::new();
        playing_all(&mut state, &plan);
        let sample = ShotPangSample {
            pang: 120,
            bonus_pang: 10,
            display_state: pangya_protocol::SHOT_DISPLAY_CLEAR_BONUS,
        };
        assert_eq!(state.report_pang(connection(1), sample), Ok(0));
        assert_eq!(shoot(&mut state, 1, 1, false), None);
        assert_eq!(shoot(&mut state, 2, 1, false), None);
        let commit = match state.disconnect(connection(4)) {
            Ok(StrokeDeadlineOutcome::Settlement(commit)) => commit,
            other => unreachable!("{other:?}"),
        };
        let terms = commit.retail().unwrap_or_else(|| unreachable!());
        let pang: Vec<_> = terms.evidence[..4]
            .iter()
            .map(|evidence| (evidence.client_pang, evidence.client_bonus_pang))
            .collect();
        assert_eq!(pang, [(120, 10), (0, 0), (120, 10), (0, 0)]);
        assert!(terms.evidence.iter().all(|evidence| !evidence.cleared));
        // Level on points: nobody lost.
        assert!(terms.evidence.iter().all(|evidence| !evidence.team_lost));
    }

    #[test]
    fn team_plans_need_balanced_sides() {
        assert_eq!(
            plan_for(2, 1).with_teams(&[0, 0]).map(|_| ()),
            Err(StrokeMatchError::UnbalancedTeams)
        );
        assert_eq!(
            plan_for(4, 1).with_teams(&[0, 1, 0]).map(|_| ()),
            Err(StrokeMatchError::UnbalancedTeams)
        );
        assert!(plan_for(2, 1).with_teams(&[1, 0]).is_ok());
    }

    #[test]
    fn balls_and_the_pin_are_tracked_per_hole() {
        let plan = plan_for(2, 2);
        let mut state = StrokeMatchState::new();
        let at = |x: f32, z: f32| BallPosition { x, y: 0.0, z };
        let info = |tee: BallPosition| HoleInfo {
            course_hole: 3,
            par: 4,
            tee,
            pin: at(0.0, 300.0),
        };
        assert_eq!(
            state.hole_info(connection(1), info(at(0.0, 0.0))),
            Err(StrokeMatchError::InvalidPhase)
        );
        playing_all(&mut state, &plan);
        assert_eq!(state.hole_info(connection(1), info(at(0.0, 0.0))), Ok(()));
        assert_eq!(state.hole_info(connection(2), info(at(1.0, 0.0))), Ok(()));
        assert_eq!(state.distance_to_pin(connection(1)), Some(300.0));
        assert_eq!(
            state.ball_moved(
                connection(1),
                BallPosition {
                    x: 30.0,
                    y: 5.0,
                    z: 260.0
                },
                Some(2)
            ),
            Ok(())
        );
        assert_eq!(state.distance_to_pin(connection(1)), Some(50.0));
        let snapshot = state.hole_snapshot().unwrap_or_else(|| unreachable!());
        assert_eq!(snapshot.hole, 1);
        assert_eq!(
            snapshot.info.map(|info| (info.course_hole, info.par)),
            Some((3, 4))
        );
        assert_eq!(
            snapshot.players[0],
            PlayerBall {
                connection_id: connection(1),
                ball: Some(BallPosition {
                    x: 30.0,
                    y: 5.0,
                    z: 260.0
                }),
                lie: Some(2),
                distance_to_pin: Some(50.0),
            }
        );
        assert_eq!(
            snapshot.players[1].distance_to_pin,
            Some(300.0_f32.hypot(1.0))
        );
        assert_eq!(
            state.ball_moved(connection(9), at(0.0, 0.0), None),
            Err(StrokeMatchError::NotParticipant)
        );
        assert_eq!(
            state.ball_moved(
                connection(2),
                BallPosition {
                    x: f32::NAN,
                    y: 0.0,
                    z: 0.0
                },
                None
            ),
            Err(StrokeMatchError::InvalidProgress)
        );
        // Finishing the hole clears both until the next hole's information arrives.
        assert_eq!(shoot(&mut state, 1, 1, true), None);
        assert_eq!(shoot(&mut state, 2, 1, true), None);
        assert_eq!(state.pin(), None);
        assert_eq!(state.ball(connection(1)), None);
        assert_eq!(
            state
                .hole_snapshot()
                .map(|snapshot| (snapshot.hole, snapshot.info)),
            Some((2, None))
        );
        assert_eq!(state.distance_to_pin(connection(2)), None);
    }

    #[test]
    fn four_players_take_turns_in_roster_order_and_rank_by_strokes() {
        let plan = plan_for(4, 1);
        let mut state = StrokeMatchState::new();
        playing_all(&mut state, &plan);
        for caller in 1..=4 {
            assert_eq!(active_player(&state), Some(connection(caller)));
            assert_eq!(shoot(&mut state, caller, 1, caller == 3), None);
        }
        // Player three holed in one and drops out of the rotation.
        for caller in [1, 2, 4] {
            assert_eq!(active_player(&state), Some(connection(caller)));
            assert_eq!(shoot(&mut state, caller, 2, caller != 1), None);
        }
        assert_eq!(active_player(&state), Some(connection(1)));
        let commit = shoot(&mut state, 1, 3, true).unwrap_or_else(|| unreachable!());
        let places: Vec<_> = commit
            .players()
            .iter()
            .map(|player| player.place())
            .collect();
        assert_eq!(
            places,
            [
                StrokePlace::Fourth,
                StrokePlace::Second,
                StrokePlace::First,
                StrokePlace::Third
            ]
        );
    }

    #[test]
    fn a_forfeit_with_two_or_more_left_passes_the_turn_and_the_match_plays_on() {
        let plan = plan_for(4, 1);
        let mut state = StrokeMatchState::new();
        playing_all(&mut state, &plan);
        assert_eq!(state.give_up(connection(1)), Ok(None));
        assert_eq!(active_player(&state), Some(connection(2)));
        assert_eq!(
            state.disconnect(connection(3)),
            Ok(StrokeDeadlineOutcome::Forfeited)
        );
        // Three forfeited out of turn: two still hold the turn and cannot forfeit twice.
        assert_eq!(active_player(&state), Some(connection(2)));
        assert_eq!(
            state.give_up(connection(3)),
            Err(StrokeMatchError::InvalidPhase)
        );
        assert_eq!(shoot(&mut state, 2, 1, false), None);
        assert_eq!(active_player(&state), Some(connection(4)));
        let commit = state
            .give_up(connection(4))
            .ok()
            .flatten()
            .unwrap_or_else(|| unreachable!());
        let standings: Vec<_> = commit
            .players()
            .iter()
            .map(|player| (player.place(), player.completion()))
            .collect();
        assert_eq!(
            standings,
            [
                (StrokePlace::Second, DomainCompletion::GiveUp),
                (StrokePlace::First, DomainCompletion::WinnerByForfeit),
                (StrokePlace::Third, DomainCompletion::Disconnect),
                (StrokePlace::Fourth, DomainCompletion::GiveUp),
            ]
        );
    }

    #[test]
    fn a_forfeit_after_the_others_finished_settles_without_a_winner_by_forfeit() {
        let plan = plan_for(3, 1);
        let mut state = StrokeMatchState::new();
        playing_all(&mut state, &plan);
        assert_eq!(shoot(&mut state, 1, 1, true), None);
        assert_eq!(shoot(&mut state, 2, 1, true), None);
        let commit = match state.disconnect(connection(3)) {
            Ok(StrokeDeadlineOutcome::Settlement(commit)) => commit,
            other => unreachable!("{other:?}"),
        };
        let completions: Vec<_> = commit
            .players()
            .iter()
            .map(|player| player.completion())
            .collect();
        assert_eq!(
            completions,
            [
                DomainCompletion::Holed,
                DomainCompletion::Holed,
                DomainCompletion::Disconnect
            ]
        );
        assert_eq!(commit.players()[2].place(), StrokePlace::Third);
    }

    #[test]
    fn leaving_after_finishing_the_last_hole_is_a_quit_that_keeps_the_score() {
        let plan = plan_for(3, 2);
        let mut state = StrokeMatchState::new();
        playing_all(&mut state, &plan);
        for caller in 1..=3 {
            assert_eq!(shoot(&mut state, caller, 1, true), None);
        }
        // Hole 2: player 1 holes out, then leaves while the others still play it.
        assert_eq!(shoot(&mut state, 1, 1, true), None);
        assert_eq!(
            state.disconnect(connection(1)),
            Ok(StrokeDeadlineOutcome::Forfeited)
        );
        assert_eq!(shoot(&mut state, 2, 1, true), None);
        let commit = shoot(&mut state, 3, 1, true).unwrap_or_else(|| unreachable!());
        let quitter = commit.players()[0];
        assert_eq!(quitter.completion(), DomainCompletion::Disconnect);
        assert!(quitter.finished_card());
        assert_eq!(quitter.place(), StrokePlace::Third);
        let reward = synthetic_stroke_player_reward_v1(commit.config(), quitter)
            .unwrap_or_else(|_| unreachable!());
        assert_eq!(
            (reward.score(), reward.pang(), reward.experience()),
            (Some(2 - 8), 0, 0)
        );
        assert!(!commit.players()[1].finished_card());
    }

    #[test]
    fn leaving_after_finishing_an_earlier_hole_loses_the_score() {
        let plan = plan_for(3, 2);
        let mut state = StrokeMatchState::new();
        playing_all(&mut state, &plan);
        assert_eq!(shoot(&mut state, 1, 1, true), None);
        assert_eq!(
            state.disconnect(connection(1)),
            Ok(StrokeDeadlineOutcome::Forfeited)
        );
        assert_eq!(shoot(&mut state, 2, 1, true), None);
        assert_eq!(shoot(&mut state, 3, 1, true), None);
        assert_eq!(shoot(&mut state, 2, 1, true), None);
        let commit = shoot(&mut state, 3, 1, true).unwrap_or_else(|| unreachable!());
        assert!(!commit.players()[0].finished_card());
        let reward = synthetic_stroke_player_reward_v1(commit.config(), commit.players()[0])
            .unwrap_or_else(|_| unreachable!());
        assert_eq!(reward.score(), None);
    }

    #[test]
    fn a_forfeit_lasts_the_whole_course_and_the_next_hole_skips_the_forfeiter() {
        let plan = plan_for(3, 2);
        let mut state = StrokeMatchState::new();
        playing_all(&mut state, &plan);
        assert_eq!(state.give_up(connection(1)), Ok(None));
        assert_eq!(shoot(&mut state, 2, 1, true), None);
        assert_eq!(shoot(&mut state, 3, 1, true), None);
        assert!(matches!(
            state.phase(),
            StrokeMatchPhase::AwaitAction { active, hole: 2, sequence: 1, .. } if active == connection(2)
        ));
        assert_eq!(shoot(&mut state, 2, 1, true), None);
        let commit = shoot(&mut state, 3, 1, false);
        assert_eq!(commit, None);
        let commit = shoot(&mut state, 3, 2, true).unwrap_or_else(|| unreachable!());
        let standings: Vec<_> = commit
            .players()
            .iter()
            .map(|player| (player.place(), player.strokes(), player.completion()))
            .collect();
        assert_eq!(
            standings,
            [
                (StrokePlace::Third, 0, DomainCompletion::GiveUp),
                (StrokePlace::First, 2, DomainCompletion::Holed),
                (StrokePlace::Second, 3, DomainCompletion::Holed),
            ]
        );
    }

    #[test]
    fn a_direct_forfeit_ranks_below_a_game_timeout() {
        let plan = plan_for(3, 1);
        let mut state = StrokeMatchState::new();
        playing_all(&mut state, &plan);
        assert_eq!(shoot(&mut state, 1, 1, false), None);
        assert_eq!(state.give_up(connection(2)), Ok(None));
        let generation = state.game_generation().unwrap_or_else(|| unreachable!());
        let commit = match state.deadline_expired(StrokeDeadline::Game { generation }) {
            Ok(StrokeDeadlineOutcome::Settlement(commit)) => commit,
            other => unreachable!("{other:?}"),
        };
        let standings: Vec<_> = commit
            .players()
            .iter()
            .map(|player| (player.place(), player.completion()))
            .collect();
        assert_eq!(
            standings,
            [
                (StrokePlace::Second, DomainCompletion::GameTimeout),
                (StrokePlace::Third, DomainCompletion::GiveUp),
                (StrokePlace::First, DomainCompletion::GameTimeout),
            ]
        );
    }

    #[test]
    fn three_way_loading_departure_forfeits_before_the_first_turn() {
        let plan = plan_for(3, 1).with_loading_departure_continuing();
        let mut state = StrokeMatchState::new();
        loading(&mut state, &plan);
        assert_eq!(
            state.disconnect(connection(1)),
            Ok(StrokeDeadlineOutcome::Departed)
        );
        assert!(!state.departures_end_match());
        assert_eq!(
            state.loading_complete(connection(2), 100),
            Ok(StrokeLoadingOutcome::Waiting)
        );
        let mark = match state.loading_complete(connection(3), 100) {
            Ok(StrokeLoadingOutcome::PersistenceRequired(mark)) => mark,
            other => unreachable!("{other:?}"),
        };
        assert!(state.confirm_in_game(mark).is_ok());
        assert_eq!(state.forfeit_departed(), Ok(None));
        assert_eq!(active_player(&state), Some(connection(2)));
    }

    #[test]
    fn full_course_advances_both_players_and_settles_once() {
        let plan = plan_with_holes(30, 18);
        let mut state = StrokeMatchState::new();
        playing(&mut state, &plan, false);
        for hole in 1..=18 {
            assert!(matches!(
                state.phase(),
                StrokeMatchPhase::AwaitAction { sequence: 1, .. }
            ));
            assert_eq!(
                state.accept_action(connection(1), action(1, 1.0)),
                Ok(RelayDisposition::Accepted)
            );
            let first = state.accept_result(connection(1), result(1, 0.0, true));
            assert_eq!(first.as_ref().map(|outcome| outcome.settlement()), Ok(None));
            assert_eq!(
                state.accept_action(connection(2), action(1, 1.0)),
                Ok(RelayDisposition::Accepted)
            );
            let second = state.accept_result(connection(2), result(1, 0.0, true));
            if hole < 18 {
                assert_eq!(
                    second.as_ref().map(|outcome| outcome.settlement()),
                    Ok(None)
                );
                assert!(
                    matches!(state.phase(), StrokeMatchPhase::AwaitAction { active, sequence: 1, .. } if active == connection(1))
                );
            } else {
                let commit = second
                    .unwrap_or_else(|_| unreachable!())
                    .settlement()
                    .unwrap_or_else(|| unreachable!());
                assert_eq!(commit.players()[0].strokes(), 18);
                assert_eq!(commit.players()[1].strokes(), 18);
                assert_eq!(state.phase(), StrokeMatchPhase::ResultsPending);
                assert_eq!(state.prepare_settlement(), Ok(commit));
            }
        }
    }

    /// A retail client plays the holing shot through the ordinary action/result pair and only
    /// then announces the hole is over. Charging that announcement as a stroke would score every
    /// hole one over, so it is a completion and nothing else.
    #[test]
    fn holing_out_completes_without_charging_a_stroke() {
        let plan = plan(10);
        let mut state = StrokeMatchState::new();
        playing(&mut state, &plan, false);
        let roster = plan.roster_seats();
        assert_eq!(
            state.accept_action(roster[0], action(1, 1.0)),
            Ok(RelayDisposition::Accepted)
        );
        assert_eq!(
            state
                .accept_result(roster[0], result(1, 1.0, false))
                .map(|outcome| outcome.disposition()),
            Ok(RelayDisposition::Accepted)
        );
        // The turn moved on, so the announcement arrives from the participant who is not active.
        assert_eq!(
            state.phase(),
            StrokeMatchPhase::AwaitAction {
                active: roster[1],
                hole: 1,
                turn: 2,
                sequence: 1,
            }
        );
        assert_eq!(state.hole_out(roster[0]), Ok(StrokeHoleOutOutcome::Waiting));
        assert_eq!(
            state.hole_out(roster[0]),
            Ok(StrokeHoleOutOutcome::Duplicate),
            "a repeated announcement changes nothing"
        );
        // The other participant keeps playing, and keeps the turn once the first is finished.
        assert_eq!(
            state.accept_action(roster[1], action(1, 1.0)),
            Ok(RelayDisposition::Accepted)
        );
        assert_eq!(
            state
                .accept_result(roster[1], result(1, 1.0, false))
                .map(|outcome| outcome.disposition()),
            Ok(RelayDisposition::Accepted)
        );
        assert_eq!(
            state.phase(),
            StrokeMatchPhase::AwaitAction {
                active: roster[1],
                hole: 1,
                turn: 3,
                sequence: 2,
            }
        );
        let commit = match state.hole_out(roster[1]) {
            Ok(StrokeHoleOutOutcome::Settlement(commit)) => commit,
            other => unreachable!("both finished settles the hole: {other:?}"),
        };
        // One shot each: exactly one stroke each, and both holed.
        for index in 0..2 {
            assert_eq!(commit.players()[index].strokes(), 1);
            assert_eq!(
                commit.players()[index].completion(),
                DomainCompletion::Holed
            );
        } // The finished hole is kept once for the room's Treasure Hunter meter.
        assert_eq!(
            state.take_finished_hole(),
            Some(FinishedHole {
                hole: 1,
                strokes: vec![(roster[0], 1), (roster[1], 1)],
            })
        );
        assert_eq!(state.take_finished_hole(), None);
    }

    /// A `retail-v1` settlement carries each player's own bounded Pang, and only their own:
    /// another participant's report for the same seat is not theirs to make.
    #[test]
    fn retail_settlement_carries_each_players_bounded_pang() {
        let context = pangya_domain::RetailRewardContext {
            mode: pangya_domain::RetailRewardMode::Versus,
            course: pangya_domain::RetailCourseReward::plain(0),
            shuffle: false,
            rates: pangya_domain::RetailRewardRates::default(),
            card_field: 1,
        };
        let plan = plan(10).with_retail(context, RetailRewardConfig::default());
        assert_eq!(
            plan.begin().reward_formula(),
            pangya_domain::RewardFormula::RetailV1
        );
        let mut state = StrokeMatchState::new();
        playing(&mut state, &plan, false);
        let roster = plan.roster_seats();
        let sample = |pang| ShotPangSample {
            pang,
            bonus_pang: 0,
            display_state: pangya_protocol::SHOT_DISPLAY_HOLED,
        };
        assert_eq!(state.report_pang(roster[0], sample(250)), Ok(0));
        assert_eq!(state.report_pang(roster[1], sample(6000)), Ok(4500));
        for (index, connection) in [roster[0], roster[1]].into_iter().enumerate() {
            assert_eq!(
                state.accept_action(connection, action(1, 1.0)),
                Ok(RelayDisposition::Accepted)
            );
            assert!(
                state
                    .accept_result(connection, result(1, 1.0, false))
                    .is_ok()
            );
            if index == 0 {
                assert_eq!(
                    state.hole_out(connection),
                    Ok(StrokeHoleOutOutcome::Waiting)
                );
            }
        }
        let commit = match state.hole_out(roster[1]) {
            Ok(StrokeHoleOutOutcome::Settlement(commit)) => commit,
            other => unreachable!("both finished settles the hole: {other:?}"),
        };
        let terms = commit.retail().copied().unwrap_or_else(|| unreachable!());
        assert_eq!(terms.context, context);
        assert_eq!(
            (
                terms.evidence[0].client_pang,
                terms.evidence[0].pang_clamped
            ),
            (250, 0)
        );
        // One hole: 1 500 at most, after the 4 000 step.
        assert_eq!(
            (
                terms.evidence[1].client_pang,
                terms.evidence[1].pang_clamped
            ),
            (1500, 4500)
        );
        assert_eq!(terms.evidence[0].holes_reached, 1);
    }

    /// The hole cannot be over before it has been played, and it cannot be over while the
    /// caller's own shot is still outstanding.
    #[test]
    fn holing_out_is_refused_before_a_stroke_and_mid_shot() {
        let plan = plan(10);
        let mut state = StrokeMatchState::new();
        playing(&mut state, &plan, false);
        let roster = plan.roster_seats();
        assert_eq!(
            state.hole_out(roster[0]),
            Err(StrokeMatchError::InvalidPhase)
        );
        assert_eq!(
            state.hole_out(connection(9)),
            Err(StrokeMatchError::NotParticipant)
        );
        assert_eq!(
            state.accept_action(roster[0], action(1, 1.0)),
            Ok(RelayDisposition::Accepted)
        );
        assert_eq!(
            state.hole_out(roster[0]),
            Err(StrokeMatchError::InvalidPhase),
            "the shot has not landed yet"
        );
    }

    /// Finishing while holding the turn must hand it to the participant still playing, or the
    /// hole would wait on somebody who has nothing left to do.
    #[test]
    fn holing_out_in_turn_hands_the_turn_over() {
        let plan = plan(10);
        let mut state = StrokeMatchState::new();
        playing(&mut state, &plan, false);
        let roster = plan.roster_seats();
        // Both play one shot, which returns the turn to the first participant.
        for index in [0_usize, 1_usize] {
            assert_eq!(
                state.accept_action(roster[index], action(1, 1.0)),
                Ok(RelayDisposition::Accepted)
            );
            assert_eq!(
                state
                    .accept_result(roster[index], result(1, 1.0, false))
                    .map(|outcome| outcome.disposition()),
                Ok(RelayDisposition::Accepted)
            );
        }
        assert_eq!(
            state.phase(),
            StrokeMatchPhase::AwaitAction {
                active: roster[0],
                hole: 1,
                turn: 3,
                sequence: 2,
            }
        );
        assert_eq!(state.hole_out(roster[0]), Ok(StrokeHoleOutOutcome::Waiting));
        assert_eq!(
            state.phase(),
            StrokeMatchPhase::AwaitAction {
                active: roster[1],
                hole: 1,
                turn: 4,
                sequence: 2,
            }
        );
        assert_eq!(state.turn_generation(), Some(4));
    }

    #[test]
    fn both_loading_orders_produce_identical_playing_state() {
        let plan = plan(3);
        let mut left = StrokeMatchState::new();
        let mut right = StrokeMatchState::new();
        playing(&mut left, &plan, false);
        playing(&mut right, &plan, true);
        assert_eq!(left, right);
        assert_eq!(
            left.phase(),
            StrokeMatchPhase::AwaitAction {
                active: connection(1),
                hole: 1,
                turn: 1,
                sequence: 1,
            }
        );
        assert_eq!(left.turn_generation(), Some(1));
        assert_eq!(left.game_generation(), Some(1));
    }

    #[test]
    fn completed_loading_replays_are_exact_noops_before_and_during_persistence() {
        let plan = plan(3);
        let mut state = StrokeMatchState::new();
        loading(&mut state, &plan);
        assert_eq!(
            state.loading_complete(connection(1), 100),
            Ok(StrokeLoadingOutcome::Waiting)
        );
        let once_loaded = state.clone();
        assert_eq!(
            state.loading_complete(connection(1), 100),
            Ok(StrokeLoadingOutcome::Duplicate)
        );
        assert_eq!(state, once_loaded);
        assert!(matches!(
            state.loading_complete(connection(2), 100),
            Ok(StrokeLoadingOutcome::PersistenceRequired(_))
        ));
        for caller in [connection(1), connection(2)] {
            let pending = state.clone();
            assert_eq!(
                state.loading_complete(caller, 100),
                Ok(StrokeLoadingOutcome::Duplicate)
            );
            assert_eq!(state, pending);
            assert_eq!(
                state.loading_complete(caller, 99),
                Err(StrokeMatchError::InvalidProgress)
            );
            assert_eq!(state, pending);
        }
    }

    #[test]
    fn turns_alternate_and_exact_duplicates_survive_advancement() {
        let plan = plan(3);
        let mut state = StrokeMatchState::new();
        playing(&mut state, &plan, false);
        let first_action = action(1, 10.0);
        let first_result = result(1, 1.0, false);
        assert_eq!(
            state.accept_action(connection(2), first_action),
            Err(StrokeMatchError::InvalidTurn)
        );
        assert_eq!(
            state.accept_action(connection(1), first_action),
            Ok(RelayDisposition::Accepted)
        );
        assert_eq!(
            state
                .accept_result(connection(1), first_result)
                .map(StrokeRelayOutcome::disposition),
            Ok(RelayDisposition::Accepted)
        );
        let advanced = state.clone();
        assert_eq!(
            state.accept_action(connection(1), first_action),
            Ok(RelayDisposition::Duplicate)
        );
        assert_eq!(
            state
                .accept_result(connection(1), first_result)
                .map(StrokeRelayOutcome::disposition),
            Ok(RelayDisposition::Duplicate)
        );
        assert_eq!(state, advanced);
        assert_eq!(
            state.accept_action(connection(1), action(1, 11.0)),
            Err(StrokeMatchError::ConflictingReplay)
        );
        assert_eq!(state, advanced);
        assert_eq!(
            state.accept_result(connection(1), result(1, 2.0, false)),
            Err(StrokeMatchError::ConflictingReplay)
        );
        assert_eq!(state, advanced);
        assert_eq!(
            state.phase(),
            StrokeMatchPhase::AwaitAction {
                active: connection(2),
                hole: 1,
                turn: 2,
                sequence: 1,
            }
        );
    }

    #[test]
    fn one_finished_player_is_skipped_and_final_result_auto_prepares_unique_standings() {
        let plan = plan(3);
        let mut state = StrokeMatchState::new();
        playing(&mut state, &plan, false);
        assert!(state.accept_action(connection(1), action(1, 1.0)).is_ok());
        assert!(
            state
                .accept_result(connection(1), result(1, 0.0, true))
                .is_ok()
        );
        assert!(state.accept_action(connection(2), action(1, 1.0)).is_ok());
        let terminal = state
            .accept_result(connection(2), result(1, 0.0, false))
            .unwrap_or_else(|_| unreachable!());
        assert!(terminal.settlement().is_none());
        assert_eq!(
            state.phase(),
            StrokeMatchPhase::AwaitAction {
                active: connection(2),
                hole: 1,
                turn: 3,
                sequence: 2,
            }
        );
        assert!(state.accept_action(connection(2), action(2, 1.0)).is_ok());
        assert!(
            state
                .accept_result(connection(2), result(2, 0.0, false))
                .is_ok()
        );
        assert!(state.accept_action(connection(2), action(3, 1.0)).is_ok());
        let terminal = state
            .accept_result(connection(2), result(3, 0.0, false))
            .unwrap_or_else(|_| unreachable!());
        let commit = terminal.settlement().unwrap_or_else(|| unreachable!());
        assert_eq!(state.prepare_settlement(), Ok(commit));
        assert_eq!(commit.players()[0].place(), StrokePlace::First);
        assert_eq!(commit.players()[1].place(), StrokePlace::Second);
        assert_eq!(commit.players()[0].completion(), DomainCompletion::Holed);
        assert_eq!(
            commit.players()[1].completion(),
            DomainCompletion::StrokeCap
        );
    }

    #[test]
    fn initial_turn_giveup_makes_other_truthful_winner_with_zero_strokes() {
        let plan = plan(3);
        let mut state = StrokeMatchState::new();
        playing(&mut state, &plan, false);
        let commit = state
            .give_up(connection(1))
            .ok()
            .flatten()
            .unwrap_or_else(|| unreachable!());
        assert_eq!(commit.players()[0].place(), StrokePlace::Second);
        assert_eq!(commit.players()[0].completion(), DomainCompletion::GiveUp);
        assert_eq!(commit.players()[0].strokes(), 0);
        assert_eq!(commit.players()[1].place(), StrokePlace::First);
        assert_eq!(
            commit.players()[1].completion(),
            DomainCompletion::WinnerByForfeit
        );
        assert_eq!(commit.players()[1].strokes(), 0);
    }

    #[test]
    fn nonactive_participant_may_give_up_and_disconnect_settles_in_game() {
        let plan = plan(3);
        let mut state = StrokeMatchState::new();
        playing(&mut state, &plan, false);
        assert!(state.accept_action(connection(1), action(1, 1.0)).is_ok());
        assert!(
            state
                .accept_result(connection(1), result(1, 0.0, false))
                .is_ok()
        );
        let commit = state
            .give_up(connection(1))
            .ok()
            .flatten()
            .expect("nonactive give-up");
        assert_eq!(commit.players()[0].completion(), DomainCompletion::GiveUp);
        assert_eq!(commit.players()[0].place(), StrokePlace::Second);
        assert_eq!(
            commit.players()[1].completion(),
            DomainCompletion::WinnerByForfeit
        );

        let mut disconnected = StrokeMatchState::new();
        playing(&mut disconnected, &plan, false);
        let StrokeDeadlineOutcome::Settlement(commit) = disconnected
            .disconnect(connection(2))
            .expect("in-game disconnect")
        else {
            unreachable!()
        };
        assert_eq!(
            commit.players()[0].completion(),
            DomainCompletion::WinnerByForfeit
        );
        assert_eq!(
            commit.players()[1].completion(),
            DomainCompletion::Disconnect
        );
    }

    #[test]
    fn lower_strokes_win_and_roster_order_breaks_exact_ties() {
        let plan = plan(4);
        let mut lower = StrokeMatchState::new();
        playing(&mut lower, &plan, false);
        assert!(lower.accept_action(connection(1), action(1, 1.0)).is_ok());
        assert!(
            lower
                .accept_result(connection(1), result(1, 0.0, false))
                .is_ok()
        );
        assert!(lower.accept_action(connection(2), action(1, 1.0)).is_ok());
        assert!(
            lower
                .accept_result(connection(2), result(1, 0.0, true))
                .is_ok()
        );
        assert!(lower.accept_action(connection(1), action(2, 1.0)).is_ok());
        let commit = lower
            .accept_result(connection(1), result(2, 0.0, true))
            .expect("terminal result")
            .settlement()
            .expect("settlement");
        assert_eq!(commit.players()[0].place(), StrokePlace::Second);
        assert_eq!(commit.players()[1].place(), StrokePlace::First);

        let mut tied = StrokeMatchState::new();
        playing(&mut tied, &plan, false);
        for caller in [connection(1), connection(2)] {
            assert!(tied.accept_action(caller, action(1, 1.0)).is_ok());
            let outcome = tied
                .accept_result(caller, result(1, 0.0, true))
                .expect("result");
            if caller == connection(2) {
                let commit = outcome.settlement().expect("tie settlement");
                assert_eq!(commit.players()[0].place(), StrokePlace::First);
                assert_eq!(commit.players()[1].place(), StrokePlace::Second);
            }
        }
    }

    #[test]
    fn game_timeout_preserves_completed_participant_without_fabricating_winner() {
        let plan = plan(3);
        let mut state = StrokeMatchState::new();
        playing(&mut state, &plan, false);
        assert!(state.accept_action(connection(1), action(1, 1.0)).is_ok());
        assert!(
            state
                .accept_result(connection(1), result(1, 0.0, true))
                .is_ok()
        );
        let StrokeDeadlineOutcome::Settlement(commit) = state
            .deadline_expired(StrokeDeadline::Game { generation: 1 })
            .expect("game timeout")
        else {
            unreachable!()
        };
        assert_eq!(commit.players()[0].completion(), DomainCompletion::Holed);
        assert_eq!(
            commit.players()[1].completion(),
            DomainCompletion::GameTimeout
        );
        assert!(
            commit
                .players()
                .iter()
                .all(|player| player.completion() != DomainCompletion::WinnerByForfeit)
        );
    }

    #[test]
    fn commit_drift_rejects_without_mutation_and_commit_wins_abort_race() {
        let plan = plan(3);
        let mut state = StrokeMatchState::new();
        playing(&mut state, &plan, false);
        let commit = state
            .give_up(connection(1))
            .ok()
            .flatten()
            .expect("settlement");
        let persisted = persisted(commit);
        let expected_player = commit.players()[0];
        let drifted_input = StrokePlayerCommit::new(
            expected_player.participant(),
            expected_player.strokes() + 1,
            expected_player.place(),
            expected_player.completion(),
        )
        .expect("drifted input");
        let drifted_players = [
            StrokePlayerResult::new(
                drifted_input,
                synthetic_stroke_reward_v1(
                    commit.config(),
                    drifted_input.strokes(),
                    drifted_input.completion(),
                )
                .expect("reward"),
                ServerBalances::from_persisted(100, 100),
            ),
            persisted.players()[1],
        ];
        let drifted =
            StrokeMatchResult::new(commit.match_id(), commit.result_key(), drifted_players);
        let pending = state.clone();
        assert_eq!(
            state.apply_commit(drifted),
            Err(StrokeMatchError::IdentityMismatch)
        );
        assert_eq!(state, pending);
        let abort = state
            .abort(MatchAbortReason::PersistenceFailure)
            .expect("abort");
        assert_eq!(state.pending_abort(), Some(abort));
        assert_eq!(state.apply_commit(persisted), Ok(persisted));
        assert_eq!(state.phase(), StrokeMatchPhase::Open);
    }

    #[test]
    fn stale_deadlines_are_exact_noops_and_current_deadlines_are_terminal() {
        let plan = plan(3);
        let mut state = StrokeMatchState::new();
        playing(&mut state, &plan, false);
        let before = state.clone();
        assert_eq!(
            state.deadline_expired(StrokeDeadline::Turn { generation: 0 }),
            Ok(StrokeDeadlineOutcome::Stale)
        );
        assert_eq!(state, before);
        let outcome = state
            .deadline_expired(StrokeDeadline::Turn { generation: 1 })
            .unwrap_or_else(|_| unreachable!());
        let StrokeDeadlineOutcome::Settlement(commit) = outcome else {
            unreachable!()
        };
        assert_eq!(
            commit.players()[0].completion(),
            DomainCompletion::TurnTimeout
        );
        assert_eq!(
            commit.players()[1].completion(),
            DomainCompletion::WinnerByForfeit
        );

        let mut game = StrokeMatchState::new();
        playing(&mut game, &plan, false);
        let outcome = game
            .deadline_expired(StrokeDeadline::Game { generation: 1 })
            .unwrap_or_else(|_| unreachable!());
        let StrokeDeadlineOutcome::Settlement(commit) = outcome else {
            unreachable!()
        };
        assert_eq!(commit.players()[0].place(), StrokePlace::First);
        assert_eq!(commit.players()[1].place(), StrokePlace::Second);
        assert!(
            commit
                .players()
                .iter()
                .all(|player| player.completion() == DomainCompletion::GameTimeout)
        );
    }

    #[test]
    fn synthetic_loading_disconnect_still_aborts() {
        let plan = plan(3);
        let mut state = StrokeMatchState::new();
        loading(&mut state, &plan);
        assert!(matches!(
            state.disconnect(connection(2)),
            Ok(StrokeDeadlineOutcome::Aborted(_))
        ));
    }

    #[test]
    fn loading_timeout_retains_exact_abort() {
        let plan = plan(3);
        let mut state = StrokeMatchState::new();
        loading(&mut state, &plan);
        let outcome = state
            .deadline_expired(StrokeDeadline::Loading)
            .unwrap_or_else(|_| unreachable!());
        let StrokeDeadlineOutcome::Aborted(abort) = outcome else {
            unreachable!()
        };
        assert_eq!(state.pending_abort(), Some(abort));
        assert_eq!(state.abort(MatchAbortReason::Shutdown), Some(abort));
        assert!(state.acknowledge_abort(abort).is_ok());
        assert_eq!(state.phase(), StrokeMatchPhase::Open);
    }

    #[test]
    fn loading_departure_forfeits_once_the_survivor_enters_the_hole() {
        let plan = plan(3).with_loading_departure_continuing();
        let mut state = StrokeMatchState::new();
        loading(&mut state, &plan);
        assert_eq!(
            state.disconnect(connection(2)),
            Ok(StrokeDeadlineOutcome::Departed)
        );
        let mark = match state.loading_complete(connection(1), 100) {
            Ok(StrokeLoadingOutcome::PersistenceRequired(mark)) => mark,
            other => unreachable!("{other:?}"),
        };
        assert!(state.confirm_in_game(mark).is_ok());
        let commit = state
            .forfeit_departed()
            .unwrap_or_else(|_| unreachable!())
            .unwrap_or_else(|| unreachable!());
        assert_eq!(commit.players()[0].place(), StrokePlace::First);
        assert_eq!(
            commit.players()[1].completion(),
            DomainCompletion::Disconnect
        );
        assert_eq!(
            state.forfeit_departed(),
            Err(StrokeMatchError::InvalidPhase)
        );
    }

    #[test]
    fn departure_that_completes_the_barrier_requires_in_game_persistence() {
        let plan = plan(3).with_loading_departure_continuing();
        let mut state = StrokeMatchState::new();
        loading(&mut state, &plan);
        assert_eq!(
            state.loading_complete(connection(1), 100),
            Ok(StrokeLoadingOutcome::Waiting)
        );
        let StrokeDeadlineOutcome::InGameRequired(mark) = state
            .disconnect(connection(2))
            .unwrap_or_else(|_| unreachable!())
        else {
            unreachable!()
        };
        assert!(state.confirm_in_game(mark).is_ok());
        assert!(matches!(state.forfeit_departed(), Ok(Some(_))));
    }

    #[test]
    fn the_last_loading_participant_to_leave_aborts() {
        let plan = plan(3).with_loading_departure_continuing();
        let mut state = StrokeMatchState::new();
        loading(&mut state, &plan);
        assert_eq!(
            state.disconnect(connection(2)),
            Ok(StrokeDeadlineOutcome::Departed)
        );
        assert!(matches!(
            state.disconnect(connection(1)),
            Ok(StrokeDeadlineOutcome::Aborted(_))
        ));
    }

    type Rejection = Box<dyn Fn(&mut StrokeMatchState) -> Result<(), StrokeMatchError>>;

    #[test]
    fn every_public_rejection_class_preserves_clone_equality() {
        let plan = plan(3);
        let mut starting = StrokeMatchState::new();
        starting.prepare_start(plan.clone()).expect("starting");
        let mut loading_state = StrokeMatchState::new();
        loading(&mut loading_state, &plan);
        let mut persistence_pending = loading_state.clone();
        persistence_pending
            .loading_complete(connection(1), 100)
            .expect("first load");
        persistence_pending
            .loading_complete(connection(2), 100)
            .expect("second load");
        let mut awaiting_action = StrokeMatchState::new();
        playing(&mut awaiting_action, &plan, false);
        let mut awaiting_result = awaiting_action.clone();
        awaiting_result
            .accept_action(connection(1), action(1, 1.0))
            .expect("action");
        let mut results_pending = awaiting_action.clone();
        let commit = results_pending
            .give_up(connection(1))
            .ok()
            .flatten()
            .expect("commit");
        let persisted = persisted(commit);
        let wrong_result = StrokeMatchResult::new(
            MatchId::new(Uuid::from_u128(999)),
            commit.result_key(),
            *persisted.players(),
        );
        let mut aborted = loading_state.clone();
        let abort = aborted.abort(MatchAbortReason::Disconnect).expect("abort");
        let wrong_abort = AbortStrokeMatch::new(
            abort.match_id(),
            MatchResultKey::new(Uuid::from_u128(998)),
            abort.reason(),
        );

        let mut cases: Vec<(&str, StrokeMatchState, StrokeMatchError, Rejection)> = vec![
            (
                "prepare start phase",
                starting.clone(),
                StrokeMatchError::InvalidPhase,
                Box::new({
                    let plan = plan.clone();
                    move |state| state.prepare_start(plan.clone()).map(drop)
                }),
            ),
            (
                "confirm begin identity",
                starting.clone(),
                StrokeMatchError::IdentityMismatch,
                Box::new(|state| {
                    state.confirm_begin(
                        MatchId::new(Uuid::from_u128(900)),
                        MatchResultKey::new(Uuid::from_u128(901)),
                    )
                }),
            ),
            (
                "cancel begin identity",
                starting,
                StrokeMatchError::IdentityMismatch,
                Box::new(|state| {
                    state.cancel_begin(
                        MatchId::new(Uuid::from_u128(900)),
                        MatchResultKey::new(Uuid::from_u128(901)),
                    )
                }),
            ),
            (
                "cancel begin phase",
                loading_state.clone(),
                StrokeMatchError::InvalidPhase,
                Box::new(move |state| {
                    state.cancel_begin(plan.begin().match_id(), plan.begin().result_key())
                }),
            ),
            (
                "loading progress",
                loading_state.clone(),
                StrokeMatchError::InvalidProgress,
                Box::new(|state| state.loading_complete(connection(1), 99).map(drop)),
            ),
            (
                "loading participant",
                loading_state.clone(),
                StrokeMatchError::NotParticipant,
                Box::new(|state| state.loading_complete(connection(3), 100).map(drop)),
            ),
            (
                "confirm in-game identity",
                persistence_pending,
                StrokeMatchError::IdentityMismatch,
                Box::new(|state| {
                    state.confirm_in_game(MarkStrokeInGame::new(
                        MatchId::new(Uuid::from_u128(900)),
                        MatchResultKey::new(Uuid::from_u128(901)),
                    ))
                }),
            ),
            (
                "action phase",
                loading_state.clone(),
                StrokeMatchError::InvalidPhase,
                Box::new(|state| state.accept_action(connection(1), action(1, 1.0)).map(drop)),
            ),
            (
                "action participant",
                awaiting_action.clone(),
                StrokeMatchError::NotParticipant,
                Box::new(|state| state.accept_action(connection(3), action(1, 1.0)).map(drop)),
            ),
            (
                "action turn",
                awaiting_action.clone(),
                StrokeMatchError::InvalidTurn,
                Box::new(|state| state.accept_action(connection(2), action(1, 1.0)).map(drop)),
            ),
            (
                "action sequence",
                awaiting_action.clone(),
                StrokeMatchError::InvalidSequence,
                Box::new(|state| state.accept_action(connection(1), action(2, 1.0)).map(drop)),
            ),
            (
                "result phase",
                awaiting_action.clone(),
                StrokeMatchError::InvalidPhase,
                Box::new(|state| {
                    state
                        .accept_result(connection(1), result(1, 0.0, false))
                        .map(drop)
                }),
            ),
            (
                "result participant",
                awaiting_result.clone(),
                StrokeMatchError::NotParticipant,
                Box::new(|state| {
                    state
                        .accept_result(connection(3), result(1, 0.0, false))
                        .map(drop)
                }),
            ),
            (
                "result turn",
                awaiting_result.clone(),
                StrokeMatchError::InvalidTurn,
                Box::new(|state| {
                    state
                        .accept_result(connection(2), result(1, 0.0, false))
                        .map(drop)
                }),
            ),
            (
                "result sequence",
                awaiting_result,
                StrokeMatchError::InvalidSequence,
                Box::new(|state| {
                    state
                        .accept_result(connection(1), result(2, 0.0, false))
                        .map(drop)
                }),
            ),
            (
                "give-up phase",
                loading_state.clone(),
                StrokeMatchError::InvalidPhase,
                Box::new(|state| state.give_up(connection(1)).map(drop)),
            ),
            (
                "give-up participant",
                awaiting_action.clone(),
                StrokeMatchError::NotParticipant,
                Box::new(|state| state.give_up(connection(3)).map(drop)),
            ),
            (
                "disconnect participant",
                awaiting_action,
                StrokeMatchError::NotParticipant,
                Box::new(|state| state.disconnect(connection(3)).map(drop)),
            ),
            (
                "settlement phase",
                loading_state.clone(),
                StrokeMatchError::InvalidPhase,
                Box::new(|state| state.prepare_settlement().map(drop)),
            ),
            (
                "commit identity",
                results_pending,
                StrokeMatchError::IdentityMismatch,
                Box::new(move |state| state.apply_commit(wrong_result).map(drop)),
            ),
            (
                "abort acknowledgement identity",
                aborted.clone(),
                StrokeMatchError::IdentityMismatch,
                Box::new(move |state| state.acknowledge_abort(wrong_abort)),
            ),
            (
                "abort acknowledgement phase",
                StrokeMatchState::new(),
                StrokeMatchError::InvalidPhase,
                Box::new(move |state| state.acknowledge_abort(abort)),
            ),
        ];
        for (name, mut state, expected, reject) in cases.drain(..) {
            let before = state.clone();
            assert_eq!(reject(&mut state), Err(expected), "{name}");
            assert_eq!(state, before, "{name}");
        }
    }

    proptest! {
        #[test]
        fn random_valid_command_streams_preserve_invariants_and_determinism(
            reverse_loading in any::<bool>(),
            operations in proptest::collection::vec(any::<u8>(), 1..100),
        ) {
            let plan = plan(8);
            let mut left = StrokeMatchState::new();
            let mut right = StrokeMatchState::new();
            playing(&mut left, &plan, reverse_loading);
            playing(&mut right, &plan, reverse_loading);
            for operation in operations {
                let apply = |state: &mut StrokeMatchState| -> Result<(), StrokeMatchError> {
                    match state.phase() {
                        StrokeMatchPhase::AwaitAction { active, sequence, .. } => {
                            if operation % 17 == 0 {
                                let caller = if operation & 1 == 0 {
                                    active
                                } else if active == connection(1) {
                                    connection(2)
                                } else {
                                    connection(1)
                                };
                                state.give_up(caller).map(drop)
                            } else {
                                state.accept_action(
                                    active,
                                    action(sequence, f32::from(operation % 100)),
                                ).map(drop)
                            }
                        }
                        StrokeMatchPhase::AwaitResult { active, sequence, .. } => state
                            .accept_result(
                                active,
                                result(sequence, f32::from(operation), operation % 11 == 0),
                            )
                            .map(drop),
                        StrokeMatchPhase::ResultsPending => state.prepare_settlement().map(drop),
                        _ => Ok(()),
                    }
                };
                let left_result = apply(&mut left);
                let right_result = apply(&mut right);
                prop_assert_eq!(left_result, right_result);
                prop_assert_eq!(&left, &right);
                prop_assert_eq!(left.roster(), Some(plan.roster()));
                match left.phase() {
                    StrokeMatchPhase::AwaitAction { turn, sequence, active, .. } => {
                        prop_assert!(turn > 0);
                        prop_assert!(sequence > 0);
                        prop_assert!(plan.roster().contains(&active));
                        prop_assert!(left.turn_generation().is_some());
                        prop_assert_eq!(left.game_generation(), Some(1));
                    }
                    StrokeMatchPhase::AwaitResult { turn, sequence, active, .. } => {
                        prop_assert!(turn > 0);
                        prop_assert!(sequence > 0);
                        prop_assert!(plan.roster().contains(&active));
                        prop_assert!(left.turn_generation().is_some());
                        prop_assert_eq!(left.game_generation(), Some(1));
                    }
                    StrokeMatchPhase::ResultsPending => {
                        let commit = left.prepare_settlement().expect("retained settlement");
                        prop_assert_ne!(commit.players()[0].place(), commit.players()[1].place());
                    }
                    _ => prop_assert!(false, "valid stream entered an impossible phase"),
                }
            }
        }
    }
}
