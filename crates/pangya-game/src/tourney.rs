//! Tournament rooms (issue #24).
//!
//! In a tournament every player plays the whole card at once and on their own: nobody waits for
//! a turn, and a player who finishes waits only for the results. SuperSS builds the mode as one
//! per-player hole loop (`Server Lib/Game Server/GAME/tourney_base.cpp`) under a room-wide
//! barrier that ranks the field once nobody is still playing (`GAME/tourney.cpp:265-319`,
//! `:569-597`).
//!
//! Here each player's card is its own durable solo match, driven by the same aggregate and wire
//! flow as Practice, so a card is begun, marked in game, committed or aborted exactly like a
//! practice card. The room keeps one [`SoloMatchState`] per player in a [`Tourney`] and adds
//! what Practice lacks: the shot, hole and finish broadcasts the other players follow, and the
//! results once the last card is settled.

use pangya_domain::{MatchPlan, MatchSeed, PlayerConnectionId};
use pangya_protocol::{RetailPracticeShotSync, RetailShotEndAnnounce, RetailTourneyProgress};

use crate::match_state::SoloMatchState;

/// Room mode of a tournament room (`RetailRoomType::Tournament`).
pub const TOURNEY_MODE: u8 = pangya_protocol::RetailRoomType::Tournament as u8;

/// What every player's card shares: the course plan and the seed its weather and wind come
/// from. Each player begins its own match from it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TourneySetup {
    /// Course, hole count, hole order and par.
    pub course: MatchPlan,
    /// Seed shared by every card.
    pub seed: MatchSeed,
}

/// A request a tournament player makes of its room.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TourneyCommand {
    /// The room master starts the tournament.
    Start(TourneySetup),
    /// This player's shot sync, for the others (`0x006e`).
    ShotSync(RetailPracticeShotSync),
    /// Where this player's shot came to rest, for everyone (`0x01f7`).
    ShotEnd(RetailShotEndAnnounce),
    /// Start this scheduled Grand Prix room's tournament after the delay, counting down to it
    /// (`RoomGrandPrix::RoomGrandPrix`, `room_grand_prix.cpp:40-64`). A room already counting
    /// down keeps its start.
    ScheduleGrandPrix(std::time::Duration),
}

/// The room's answer to a [`TourneyCommand`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TourneyReply {
    /// Every member was told to begin its card.
    Started,
    /// The frame went to the other players.
    Relayed,
    /// The Grand Prix start is scheduled.
    Scheduled,
    /// Not a tournament room, not everyone is ready, or the caller is not playing a card.
    Refused,
}

/// One line of the final standings.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TourneyStanding {
    /// The player.
    pub connection_id: u32,
    /// Score against par.
    pub score: i32,
    /// Pang earned.
    pub pang: u64,
    /// Experience earned.
    pub experience: u64,
}

/// What a tournament player hears from its room.
#[derive(Clone, Debug, PartialEq)]
pub enum TourneyEvent {
    /// Begin this connection's own card from the shared setup.
    Started(TourneySetup),
    /// Another player's shot sync.
    ShotSync(RetailPracticeShotSync),
    /// A player's shot came to rest.
    ShotEnd(RetailShotEndAnnounce),
    /// A player's card after a hole.
    Progress(RetailTourneyProgress),
    /// A player finished the card.
    Finished {
        /// The player.
        connection_id: u32,
        /// Its nickname.
        nickname: String,
        /// Final score against par.
        score: i32,
        /// Pang earned.
        pang: u64,
    },
    /// A player left before finishing.
    Quit {
        /// The player.
        connection_id: u32,
        /// Its nickname.
        nickname: String,
    },
    /// Nobody is still playing: the ranked field.
    Results(Vec<TourneyStanding>),
    /// Seconds until the room's scheduled Grand Prix starts.
    GrandPrixCountdown(u32),
    /// The scheduled Grand Prix is due: the room master's connection starts it.
    GrandPrixStartDue,
}

enum Outcome {
    Finished(TourneyStanding),
    Quit,
}

struct Player {
    connection_id: PlayerConnectionId,
    solo: SoloMatchState,
    outcome: Option<Outcome>,
}

/// The players of a running tournament and each one's own card.
pub(crate) struct Tourney {
    players: Vec<Player>,
}

impl Tourney {
    /// Starts a tournament for these members, each with an open card.
    pub(crate) fn new(members: impl IntoIterator<Item = PlayerConnectionId>) -> Self {
        Self {
            players: members
                .into_iter()
                .map(|connection_id| Player {
                    connection_id,
                    solo: SoloMatchState::new(),
                    outcome: None,
                })
                .collect(),
        }
    }

    fn player(&self, caller: PlayerConnectionId) -> Option<&Player> {
        self.players
            .iter()
            .find(|player| player.connection_id == caller)
    }

    fn player_mut(&mut self, caller: PlayerConnectionId) -> Option<&mut Player> {
        self.players
            .iter_mut()
            .find(|player| player.connection_id == caller)
    }

    /// Whether `caller` is still playing its card.
    pub(crate) fn is_playing(&self, caller: PlayerConnectionId) -> bool {
        self.player(caller)
            .is_some_and(|player| player.outcome.is_none())
    }

    /// The card of a player still playing.
    pub(crate) fn solo_mut(&mut self, caller: PlayerConnectionId) -> Option<&mut SoloMatchState> {
        self.player_mut(caller)
            .filter(|player| player.outcome.is_none())
            .map(|player| &mut player.solo)
    }

    /// Records a settled card; `false` when `caller` was not playing.
    pub(crate) fn finish(&mut self, caller: PlayerConnectionId, standing: TourneyStanding) -> bool {
        match self.player_mut(caller) {
            Some(player) if player.outcome.is_none() => {
                player.outcome = Some(Outcome::Finished(standing));
                true
            }
            _ => false,
        }
    }

    /// Records that `caller` left; `true` only when it was still playing, so the others are told
    /// once. A player who already finished keeps its standing, as SuperSS ranks every player
    /// that did not quit (`GAME/game.cpp:2425-2434`).
    pub(crate) fn quit(&mut self, caller: PlayerConnectionId) -> bool {
        match self.player_mut(caller) {
            Some(player) if player.outcome.is_none() => {
                player.outcome = Some(Outcome::Quit);
                true
            }
            _ => false,
        }
    }

    /// Whether nobody is still playing (SuperSS `AllCompleteGameAndClear`,
    /// `GAME/tourney.cpp:317`).
    pub(crate) fn complete(&self) -> bool {
        self.players.iter().all(|player| player.outcome.is_some())
    }

    /// The field ranked by score, lower first, then by Pang, higher first (SuperSS
    /// `Game::sort_player_rank`, `GAME/game.cpp:3334-3340`). Players who left are not ranked.
    pub(crate) fn standings(&self) -> Vec<TourneyStanding> {
        let mut standings: Vec<TourneyStanding> = self
            .players
            .iter()
            .filter_map(|player| match player.outcome {
                Some(Outcome::Finished(standing)) => Some(standing),
                _ => None,
            })
            .collect();
        standings.sort_by(|left, right| {
            left.score
                .cmp(&right.score)
                .then(right.pang.cmp(&left.pang))
        });
        standings
    }

    /// Connections of players who finished, who are the ones told the results.
    pub(crate) fn finishers(&self) -> impl Iterator<Item = PlayerConnectionId> + '_ {
        self.players
            .iter()
            .filter(|player| matches!(player.outcome, Some(Outcome::Finished(_))))
            .map(|player| player.connection_id)
    }
}

/// Score against par of `strokes` strokes over holes whose pars sum to `par`
/// ([`pangya_domain::MatchPlan::par_through`]).
pub(crate) fn score_against_par(strokes: u16, par: u32) -> i32 {
    i32::from(strokes) - i32::try_from(par).unwrap_or(i32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn connection(id: u64) -> PlayerConnectionId {
        PlayerConnectionId::new(id).expect("connection")
    }

    fn standing(connection_id: u32, score: i32, pang: u64) -> TourneyStanding {
        TourneyStanding {
            connection_id,
            score,
            pang,
            experience: 0,
        }
    }

    #[test]
    fn standings_rank_by_score_then_more_pang() {
        let mut tourney = Tourney::new([connection(1), connection(2), connection(3)]);
        assert!(tourney.finish(connection(1), standing(1, 2, 50)));
        assert!(tourney.finish(connection(2), standing(2, -1, 10)));
        assert!(!tourney.complete());
        assert!(tourney.finish(connection(3), standing(3, 2, 80)));
        assert!(tourney.complete());
        let order: Vec<u32> = tourney
            .standings()
            .iter()
            .map(|line| line.connection_id)
            .collect();
        assert_eq!(order, [2, 3, 1]);
    }

    #[test]
    fn a_quitter_completes_the_field_but_is_not_ranked() {
        let mut tourney = Tourney::new([connection(1), connection(2)]);
        assert!(tourney.finish(connection(1), standing(1, 0, 0)));
        assert!(tourney.quit(connection(2)));
        assert!(!tourney.quit(connection(2)), "told once");
        assert!(
            !tourney.quit(connection(1)),
            "a finisher keeps its standing"
        );
        assert!(tourney.complete());
        assert_eq!(tourney.standings().len(), 1);
        assert_eq!(tourney.finishers().collect::<Vec<_>>(), [connection(1)]);
    }

    #[test]
    fn a_settled_card_is_no_longer_playable() {
        let mut tourney = Tourney::new([connection(1)]);
        assert!(tourney.solo_mut(connection(1)).is_some());
        assert!(tourney.finish(connection(1), standing(1, 0, 0)));
        assert!(tourney.solo_mut(connection(1)).is_none());
        assert!(!tourney.finish(connection(1), standing(1, 0, 0)));
    }

    #[test]
    fn score_is_strokes_against_par_so_far() {
        assert_eq!(score_against_par(7, 8), -1);
        assert_eq!(score_against_par(14, 12), 2);
    }
}
