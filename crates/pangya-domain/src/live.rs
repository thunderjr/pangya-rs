//! What each player's current hole looks like right now: the in-memory board a game connection
//! writes as it plays and a read-only operator endpoint reads (the desktop shot calculator's
//! live import).
//!
//! Nothing here is durable. A player has an entry from the first hole of a match until the
//! match ends or the connection closes. Every field the server has not been told is `None`
//! rather than a guess.

use std::{
    collections::HashMap,
    sync::{Arc, PoisonError, RwLock},
    time::SystemTime,
};

use uuid::Uuid;

use crate::AccountId;

/// Weather for the hole.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LiveWeather {
    /// Fine.
    Clear,
    /// Overcast.
    Cloudy,
    /// Raining.
    Rain,
}

/// The hole's wind as the client is told it (`0x005B`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LiveWind {
    /// Zero-based strength: the client shows `strength + 1` metres.
    pub strength: u8,
    /// Heading in 255ths of a turn.
    pub heading: u8,
}

/// A point in course coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LivePoint {
    /// East-west axis.
    pub x: f32,
    /// Height, when known.
    pub y: Option<f32>,
    /// North-south axis.
    pub z: f32,
}

/// One player's current hole.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LiveHole {
    /// When the entry last changed.
    pub updated_at: SystemTime,
    /// The room the match is played in.
    pub room_id: Option<u32>,
    /// The match.
    pub match_id: Option<Uuid>,
    /// The course, as the client's zero-based ordinal.
    pub course: Option<u8>,
    /// The course's own hole number, from the client's hole information (`0x001A`).
    pub hole: Option<u8>,
    /// Zero-based position of the hole in the card.
    pub hole_index: Option<u8>,
    /// Par, from the client's hole information.
    pub par: Option<u8>,
    /// Weather.
    pub weather: Option<LiveWeather>,
    /// Wind.
    pub wind: Option<LiveWind>,
    /// Tee position (no height: the client sends `x, z`).
    pub tee: Option<LivePoint>,
    /// Pin position (no height).
    pub pin: Option<LivePoint>,
    /// Where the player's ball lies.
    pub ball: Option<LivePoint>,
    /// The ball's lie: 2 playable, 3 out of bounds, 4 in the hole, 5 unplayable.
    pub lie: Option<u8>,
    /// Shots this player has reported on the hole.
    pub stroke: u16,
    /// Hole information arrived since the last hole start: the client sends it while it loads,
    /// ahead of the hole's introduction, so the next start keeps it.
    info_pending: bool,
}

impl LiveHole {
    fn empty(now: SystemTime) -> Self {
        Self {
            updated_at: now,
            room_id: None,
            match_id: None,
            course: None,
            hole: None,
            hole_index: None,
            par: None,
            weather: None,
            wind: None,
            tee: None,
            pin: None,
            ball: None,
            lie: None,
            stroke: 0,
            info_pending: false,
        }
    }
}

/// The shared board: one entry per player in a match. Cheap to clone; every clone is the same
/// board.
#[derive(Clone, Debug, Default)]
pub struct LiveBoard {
    holes: Arc<RwLock<HashMap<AccountId, LiveHole>>>,
}

impl LiveBoard {
    /// Changes `account`'s entry, creating an empty one first if there is none.
    pub fn update(&self, account: AccountId, now: SystemTime, change: impl FnOnce(&mut LiveHole)) {
        let mut holes = self.holes.write().unwrap_or_else(PoisonError::into_inner);
        let entry = holes.entry(account).or_insert_with(|| LiveHole::empty(now));
        change(entry);
        entry.updated_at = now;
    }

    /// Starts a new hole for `account`: the match, course, card position, weather and wind,
    /// with nothing yet known about the hole itself.
    #[allow(clippy::too_many_arguments)]
    pub fn start_hole(
        &self,
        account: AccountId,
        now: SystemTime,
        room_id: Option<u32>,
        match_id: Option<Uuid>,
        course: Option<u8>,
        hole_index: u8,
        weather: LiveWeather,
        wind: LiveWind,
    ) {
        self.update(account, now, |hole| {
            let kept = hole.info_pending.then_some(*hole);
            *hole = LiveHole {
                room_id,
                match_id,
                course,
                hole_index: Some(hole_index),
                weather: Some(weather),
                wind: Some(wind),
                ..LiveHole::empty(now)
            };
            if let Some(kept) = kept {
                hole.hole = kept.hole;
                hole.par = kept.par;
                hole.tee = kept.tee;
                hole.pin = kept.pin;
                hole.ball = kept.ball;
            }
        });
    }

    /// Records the hole a player's client loaded (`0x001A`), for a player already on the board: its number, par, tee and pin, with
    /// the ball on the tee.
    pub fn hole_info(
        &self,
        account: AccountId,
        now: SystemTime,
        hole_number: u8,
        par: u8,
        tee: LivePoint,
        pin: LivePoint,
    ) {
        self.update_existing(account, now, |hole| {
            hole.hole = Some(hole_number);
            hole.par = Some(par);
            hole.tee = Some(tee);
            hole.pin = Some(pin);
            hole.ball = Some(tee);
            hole.lie = None;
            hole.stroke = 0;
            hole.info_pending = true;
        });
    }

    /// Records where a player's own shot left the ball, and counts the shot, for a player already
    /// on the board.
    pub fn ball_moved(
        &self,
        account: AccountId,
        now: SystemTime,
        ball: LivePoint,
        lie: Option<u8>,
    ) {
        self.update(account, now, |hole| {
            hole.ball = Some(ball);
            hole.lie = lie;
            hole.stroke = hole.stroke.saturating_add(1);
        });
    }

    /// Changes `account`'s entry only if it has one.
    fn update_existing(
        &self,
        account: AccountId,
        now: SystemTime,
        change: impl FnOnce(&mut LiveHole),
    ) {
        let mut holes = self.holes.write().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = holes.get_mut(&account) {
            change(entry);
            entry.updated_at = now;
        }
    }

    /// Opens `account`'s entry as its match starts, before the first hole is introduced.
    pub fn begin_match(
        &self,
        account: AccountId,
        now: SystemTime,
        room_id: Option<u32>,
        match_id: Option<Uuid>,
        course: Option<u8>,
    ) {
        self.update(account, now, |hole| {
            *hole = LiveHole {
                room_id,
                match_id,
                course,
                ..LiveHole::empty(now)
            };
        });
    }

    /// `account`'s current hole, if it is in a match.
    #[must_use]
    pub fn get(&self, account: AccountId) -> Option<LiveHole> {
        self.holes
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&account)
            .copied()
    }

    /// Forgets `account`'s entry: its match ended or it left.
    pub fn clear(&self, account: AccountId) {
        self.holes
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&account);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hole_starts_fresh_and_keeps_what_it_is_told() {
        let board = LiveBoard::default();
        let account = AccountId::new(7).expect("account");
        let now = SystemTime::UNIX_EPOCH;
        assert_eq!(board.get(account), None);
        board.start_hole(
            account,
            now,
            Some(3),
            None,
            Some(2),
            0,
            LiveWeather::Clear,
            LiveWind {
                strength: 4,
                heading: 181,
            },
        );
        board.update(account, now, |hole| {
            hole.pin = Some(LivePoint {
                x: 1.0,
                y: None,
                z: 2.0,
            });
            hole.stroke = 2;
        });
        let hole = board.get(account).expect("entry");
        assert_eq!(
            (hole.room_id, hole.course, hole.stroke),
            (Some(3), Some(2), 2)
        );
        // The next hole forgets the last one's pin and strokes.
        board.start_hole(
            account,
            now,
            Some(3),
            None,
            Some(2),
            1,
            LiveWeather::Rain,
            LiveWind {
                strength: 0,
                heading: 0,
            },
        );
        let hole = board.get(account).expect("entry");
        assert_eq!((hole.pin, hole.stroke, hole.hole_index), (None, 0, Some(1)));
        // Hole information sent during the load survives the hole's introduction.
        let tee = LivePoint {
            x: 0.0,
            y: None,
            z: 0.0,
        };
        board.hole_info(account, now, 5, 3, tee, tee);
        board.start_hole(
            account,
            now,
            Some(3),
            None,
            Some(2),
            2,
            LiveWeather::Clear,
            LiveWind {
                strength: 1,
                heading: 2,
            },
        );
        let hole = board.get(account).expect("entry");
        assert_eq!(
            (hole.hole, hole.par, hole.hole_index),
            (Some(5), Some(3), Some(2))
        );
        board.ball_moved(account, now, tee, Some(2));
        assert_eq!(board.get(account).map(|hole| hole.stroke), Some(1));
        board.clear(account);
        assert_eq!(board.get(account), None);
    }
}
