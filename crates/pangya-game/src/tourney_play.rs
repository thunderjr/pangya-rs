//! The connection side of tournament rooms (issue #24): starting the tournament, beginning this
//! player's own card, and putting the room's tournament events on the wire.
//!
//! A tournament card is played exactly like a practice card (`handle_retail_match_command`'s
//! solo arms); this module adds what only a tournament has. See [`crate::tourney`].

use super::*;
use crate::tourney::{TourneyCommand, TourneyEvent, TourneyReply, TourneySetup};
use pangya_protocol::{
    RETAIL_TOURNEY_MEDALS, RETAIL_TOURNEY_NO_TEAM, RetailPlayerQuitGame, RetailShotEndAnnounce,
    RetailShotEndLocation, RetailTourneyFinishNotice, RetailTourneyOutcome, RetailTourneyPlacard,
    RetailTourneyPlayerState, RetailTourneyWinnings,
};

/// The visual bot's character, Nuri (SuperSS `room::addBotVisual`, `GAME/room.cpp:6127`).
const TOURNEY_BOT_CHARACTER: u32 = 0x0400_0000;

/// This connection's card in a running tournament, from the start until the results.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct TourneyCard {
    /// The settled card, kept until the results: the Pang balance after it and its
    /// achievement inputs.
    pub(crate) settled: Option<(u64, PendingAchievements)>,
    /// When this player's tournament began, for the elapsed time `0x008d` reports.
    pub(crate) started_at: Option<std::time::Instant>,
}

impl TourneyCard {
    /// Milliseconds since this card began, as SuperSS's `sendRemainTime` reports them.
    pub(crate) fn elapsed_ms(&self) -> u32 {
        self.started_at
            .map(|at| u32::try_from(at.elapsed().as_millis()).unwrap_or(u32::MAX))
            .unwrap_or(0)
    }
}

impl<R> GameService<R>
where
    R: HandoverRepository + PlayerRepository + MatchRepository + EconomyRepository + 'static,
{
    /// The master's `0x000e` in a tournament room: every member begins its own card.
    ///
    /// SuperSS starts a `Tourney` for the whole room at once (`GAME/room.cpp:3728`) and lets
    /// each player load and play on its own (`GAME/tourney_base.cpp:242-276`). Here the room
    /// hands every member the shared course and seed, and each member's connection begins its
    /// own durable card from them ([`Self::begin_tourney_card`]).
    /// Starts the caller's tournament room when the caller is its master and only member, as
    /// the room chat command `!start` asks. Returns whether it was such a room; a start the
    /// room refuses still counts, so the command is never echoed as chat.
    pub(crate) async fn start_solo_tourney(
        &self,
        identity: &RoomIdentity,
    ) -> Result<bool, GameRuntimeError> {
        let Ok(LobbyRouteResult::Snapshot(snapshot)) = self
            .lobby
            .route(identity.connection_id, LobbyRoomCommand::GetState)
            .await
        else {
            return Ok(false);
        };
        let profile = snapshot.summary().profile();
        let alone_master = matches!(
            snapshot.members(),
            [member] if member.connection_id() == identity.connection_id && member.is_owner()
        );
        if profile.mode != tourney::TOURNEY_MODE || !alone_master {
            tracing::info!(
                account = identity.account_id.get(),
                room_mode = profile.mode,
                tourney_mode = tourney::TOURNEY_MODE,
                alone_master,
                "!start ignored: not a tournament room with its master alone"
            );
            return Ok(false);
        }
        tracing::info!(
            account = identity.account_id.get(),
            "tournament started alone from room chat"
        );
        self.start_retail_tourney(identity, profile).await?;
        Ok(true)
    }

    /// Seats SuperSS's visual bot beside a tournament room's lone master
    /// (`room::addBotVisual`, `GAME/room.cpp:6091-6146`). The client will not play a
    /// tournament it is alone in: SuperSS seats this bot for a player who starts one alone,
    /// even when the server starts the room itself (`GAME/room_bot_gm_event.cpp:203-205`,
    /// "cria um Bot para o player poder jogar"). The bot is only a census record: the
    /// player's own oid and uid, seat 0, ready, Nuri (`0x04000000`). Returns whether it was
    /// such a room.
    pub(crate) async fn show_tourney_bot(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        identity: &RoomIdentity,
    ) -> Result<bool, GameRuntimeError> {
        let Ok(LobbyRouteResult::Snapshot(snapshot)) = self
            .lobby
            .route(identity.connection_id, LobbyRoomCommand::GetState)
            .await
        else {
            return Ok(false);
        };
        let [member] = snapshot.members() else {
            return Ok(false);
        };
        if snapshot.summary().profile().mode != tourney::TOURNEY_MODE
            || member.connection_id() != identity.connection_id
            || !member.is_owner()
        {
            return Ok(false);
        }
        let own = retail_room_player(1, member);
        let bot = RetailRoomPlayer {
            nickname: b"\\1Bot".to_vec(),
            slot: 0,
            character_iff_id: TOURNEY_BOT_CHARACTER,
            flags: RoomPlayerFlags::new(false, true),
            sale_shop: None,
            ..own.clone()
        };
        tracing::info!(
            account = identity.account_id.get(),
            "tournament bot seated beside the lone master"
        );
        self.send(framed, &RetailRoomCensus::ListIdentities(vec![own, bot]))
            .await?;
        Ok(true)
    }

    pub(crate) async fn start_retail_tourney(
        &self,
        identity: &RoomIdentity,
        profile: pangya_domain::RoomProfile,
    ) -> Result<GameState, GameRuntimeError> {
        if self.config.solo_practice.is_none() {
            return Ok(GameState::InRoom);
        }
        let course = self.retail_match_plan(profile)?;
        let mut seed_bytes = [0_u8; 32];
        OsRng.fill_bytes(&mut seed_bytes);
        let setup = TourneySetup {
            course,
            seed: MatchSeed::new(seed_bytes),
        };
        match self
            .lobby
            .route(
                identity.connection_id,
                LobbyRoomCommand::Tourney(TourneyCommand::Start(setup)),
            )
            .await
        {
            Ok(LobbyRouteResult::Tourney(TourneyReply::Started)) => {
                // The tournament costs its course one treasure point (SuperSS
                // `Tourney::Tourney`, `GAME/tourney.cpp:61-65`).
                let ordinal = course.course_id().get().saturating_sub(1);
                if let Ok(ordinal) = u8::try_from(ordinal)
                    && let Err(error) = self.repository.spend_course_treasure_point(ordinal).await
                {
                    tracing::debug!(?error, "course treasure point not spent");
                }
            }
            other => tracing::debug!(?other, "retail tournament start refused"),
        }
        Ok(GameState::InRoom)
    }

    /// Begins this connection's own card of a tournament the master started.
    pub(crate) async fn begin_tourney_card(
        &self,
        identity: &RoomIdentity,
        setup: TourneySetup,
        match_context: &mut ConnectionMatchContext,
        shutdown: &CancellationToken,
        idle_deadline: Instant,
    ) -> Result<RoomEventEffect, GameRuntimeError> {
        let solo = self
            .config
            .solo_practice
            .ok_or(GameRuntimeError::InvalidConfig)?;
        let (weather, wind) =
            deterministic_conditions(setup.seed).map_err(|_| GameRuntimeError::InvalidConfig)?;
        let begin = BeginSoloMatch::new(
            MatchId::new(uuid::Uuid::new_v4()),
            MatchResultKey::new(uuid::Uuid::new_v4()),
            identity.account_id,
            setup.course,
            solo.catalog_fingerprint,
            setup.seed,
            weather,
            wind,
        );
        let plan = SoloStartPlan::new(begin, solo.loading_timeout, solo.max_strokes)
            .map_err(|_| GameRuntimeError::InvalidConfig)?;
        // A tournament's experience scales with its field (`GAME/tourney.cpp:530`).
        let (field, artifact_id) = match self
            .lobby
            .route(identity.connection_id, LobbyRoomCommand::GetState)
            .await
        {
            Ok(LobbyRouteResult::Snapshot(snapshot)) => (
                u8::try_from(snapshot.members().len()).unwrap_or(u8::MAX),
                snapshot.summary().profile().artifact_id,
            ),
            _ => (1, 0),
        };
        let plan = match self.retail_reward_terms(
            pangya_domain::RetailRewardMode::Tourney,
            setup.course,
            setup.course.hole_mode() == 3,
            field,
            artifact_id,
        ) {
            Some((context, config)) => plan.with_retail(context, config),
            None => plan,
        };
        let begin = match self
            .lobby
            .route_solo(identity.connection_id, LobbySoloCommand::PrepareStart(plan))
            .await
        {
            Ok(LobbySoloRouteResult::Begin(begin)) => begin,
            other => {
                tracing::debug!(?other, "retail tournament card refused");
                return Ok(RoomEventEffect::Remain);
            }
        };
        match_context.tourney = Some(TourneyCard {
            started_at: Some(std::time::Instant::now()),
            ..TourneyCard::default()
        });
        // The room answers the confirmed begin with `SoloStarted`, which introduces the course
        // exactly as it does for a practice card.
        self.persist_and_confirm_begin(identity.connection_id, begin, shutdown, idle_deadline)
            .await?;
        Ok(RoomEventEffect::Remain)
    }

    /// Relays this player's shot sync to the rest of the tournament.
    pub(crate) async fn relay_tourney_shot_sync(
        &self,
        connection_id: PlayerConnectionId,
        sync: RetailPracticeShotSync,
    ) {
        if let Err(error) = self
            .lobby
            .route(
                connection_id,
                LobbyRoomCommand::Tourney(TourneyCommand::ShotSync(sync)),
            )
            .await
        {
            tracing::debug!(?error, "tournament shot sync not relayed");
        }
    }

    /// Client `0x012f`: where this player's shot came to rest. In a tournament it is told to the
    /// whole game as `0x01f7` (SuperSS `TourneyBase::requestShotEndData`,
    /// `GAME/tourney_base.cpp:478-509`); anywhere else it is accepted without a reply.
    pub(crate) async fn handle_retail_shot_end_location(
        &self,
        identity: &RoomIdentity,
        match_context: &ConnectionMatchContext,
        payload: &[u8],
    ) -> Result<(), GameRuntimeError> {
        let connection_id = identity.connection_id;
        let decoded = decode_packet_payload::<RetailShotEndLocation>(
            payload,
            &CompatibilityProfile::US_852,
            ServiceKind::Game,
        );
        // The operator's live view keeps what the client computed for its own shot, in any mode
        // the client sends it. Read-only: nothing here changes how the frame is handled.
        if let Some(fields) = decoded
            .as_ref()
            .ok()
            .and_then(RetailShotEndLocation::fields)
        {
            self.live_board.shot_ended(
                identity.account_id,
                self.clock.now(),
                pangya_domain::LiveShotEnd {
                    gauge_fraction: fields.gauge_fraction,
                    club: fields.club,
                    power_factor: fields.power_factor,
                    power_club: fields.power_club,
                    power_factor_shot: fields.power_factor_shot,
                    special_shot: fields.special_shot,
                    spin: fields.ball_point[1],
                    curve: fields.ball_point[0],
                },
            );
        }
        if match_context.tourney.is_none() {
            return Ok(());
        }
        let location = decoded.map_err(|_| GameRuntimeError::Protocol)?;
        let announce = RetailShotEndAnnounce {
            connection_id: u32::try_from(connection_id.get()).unwrap_or(0),
            hole: match_context.solo_hole,
            data: location.data,
        };
        if let Err(error) = self
            .lobby
            .route(
                connection_id,
                LobbyRoomCommand::Tourney(TourneyCommand::ShotEnd(announce)),
            )
            .await
        {
            tracing::debug!(?error, "tournament shot end not relayed");
        }
        Ok(())
    }

    /// Puts one tournament event on the wire.
    pub(crate) async fn send_tourney_event(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        connection_id: PlayerConnectionId,
        match_context: &mut ConnectionMatchContext,
        event: TourneyEvent,
    ) -> Result<RoomEventEffect, GameRuntimeError> {
        match event {
            // Consumed by the connection loop, which owns the persistence deadlines.
            TourneyEvent::Started(_) => {}
            TourneyEvent::ShotSync(sync) => self.send(framed, &sync).await?,
            TourneyEvent::ShotEnd(announce) => self.send(framed, &announce).await?,
            TourneyEvent::Progress(progress) => self.send(framed, &progress).await?,
            TourneyEvent::Finished {
                connection_id,
                nickname,
                score,
                pang,
            } => {
                self.send(
                    framed,
                    &RetailTourneyFinishNotice {
                        nickname: nickname.into_bytes(),
                        score,
                        pang,
                        assist: false,
                    },
                )
                .await?;
                self.send(
                    framed,
                    &RetailTourneyPlayerState {
                        connection_id,
                        outcome: RetailTourneyOutcome::Finished,
                    },
                )
                .await?;
            }
            TourneyEvent::Quit { connection_id, .. } => {
                // SuperSS `Tourney::deletePlayer`: `0x0061`, then `0x006c` 3
                // (`GAME/tourney.cpp:140-152`).
                self.send(framed, &RetailPlayerQuitGame { connection_id })
                    .await?;
                self.send(
                    framed,
                    &RetailTourneyPlayerState {
                        connection_id,
                        outcome: RetailTourneyOutcome::Quit,
                    },
                )
                .await?;
            }
            TourneyEvent::Results(standings) => {
                return self
                    .send_tourney_results(framed, match_context, connection_id, &standings)
                    .await;
            }
        }
        Ok(RoomEventEffect::Remain)
    }

    /// Closes this player's tournament once nobody is still playing.
    ///
    /// SuperSS sends each finisher its item winnings (`0x00ce`) and its placard (`0x0079`)
    /// (`GAME/tourney.cpp:1171-1200`), and the client builds the results screen from those and
    /// the `0x006d` history; the versus standings (`0x0066`) are not part of a tournament
    /// (`docs/protocol/US852_TOURNAMENT_MODE.md` §3.5). The Pang balance follows as SuperSS's
    /// `0x00c8` (`GAME/tourney.cpp:1284-1359`). Trophies and medals are not awarded yet, so
    /// their fields are empty; the treasure draw (`0x0133`) follows the placard.
    async fn send_tourney_results(
        &self,
        framed: &mut Framed<TcpStream, FrameCodec>,
        match_context: &mut ConnectionMatchContext,
        own: PlayerConnectionId,
        standings: &[crate::tourney::TourneyStanding],
    ) -> Result<RoomEventEffect, GameRuntimeError> {
        // The bot leaves with the card: the room's real roster goes back (SuperSS
        // `room.cpp:6028-6045`).
        if std::mem::take(&mut match_context.tourney_bot)
            && let Ok(LobbyRouteResult::Snapshot(snapshot)) =
                self.lobby.route(own, LobbyRoomCommand::GetState).await
        {
            self.send(framed, &retail_census_from_snapshot(&snapshot))
                .await?;
        }
        let Some((pang_balance, pending)) =
            match_context.tourney.take().and_then(|card| card.settled)
        else {
            return Ok(RoomEventEffect::EnterRoom);
        };
        let own = u32::try_from(own.get()).unwrap_or(0);
        let experience = standings
            .iter()
            .find(|line| line.connection_id == own)
            .map_or(0, |line| line.experience);
        self.send(framed, &RetailTourneyWinnings::default()).await?;
        self.send(
            framed,
            &RetailTourneyPlacard {
                experience: u32::try_from(experience).unwrap_or(u32::MAX),
                trophy: 0,
                trophy_won: 0,
                winning_team: RETAIL_TOURNEY_NO_TEAM,
                medals: [(-1, 0); RETAIL_TOURNEY_MEDALS],
                medal_totals: [0; 6],
            },
        )
        .await?;
        // Each player draws from its own meter (`GAME/tourney_base.cpp:2099-2116`) and sees
        // only its own items, after the placard (`GAME/tourney.cpp:1190-1199`).
        if let Some((match_id, seed)) = match_context.treasure_match.take() {
            let account_id = pending.account_id;
            let salt = u64::try_from(account_id.get()).unwrap_or(0);
            let drawn = self
                .draw_retail_treasure(
                    seed,
                    salt,
                    match_context.treasure.points,
                    pending.tally.course,
                )
                .await;
            let user_id = u32::try_from(account_id.get()).unwrap_or(0);
            if !drawn.is_empty() {
                self.send(
                    framed,
                    &pangya_protocol::RetailTreasureDraw {
                        items: drawn
                            .iter()
                            .map(
                                |(definition, quantity)| pangya_protocol::RetailTreasureDrawn {
                                    user_id,
                                    item_type_id: definition.type_id.get(),
                                    quantity: u16::try_from(*quantity).unwrap_or(u16::MAX),
                                },
                            )
                            .collect(),
                    },
                )
                .await?;
            }
            match_context.treasure_winnings = Some(
                self.grant_retail_treasure(match_id, account_id, drawn)
                    .await,
            );
        }
        self.send(
            framed,
            &RetailPangSpent {
                remaining: pang_balance,
                spent: 0,
            },
        )
        .await?;
        self.settle_match_achievements(
            framed,
            pending.account_id,
            &pending.tally,
            pending.outcome,
            None,
        )
        .await?;
        // The client's end-of-game `0x0006` is answered as Practice answers it.
        match_context.practice_report_due = true;
        Ok(RoomEventEffect::EnterRoom)
    }
}
