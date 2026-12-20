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

/// What the client reported about its own shot once it came to rest (`0x012F`, sent in
/// tournament-style games and Practice): its gauge, club, and the power figures the client
/// itself computed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LiveShotEnd {
    /// Gauge fraction, 1.0 at full power.
    pub gauge_fraction: f32,
    /// Club, in the client's own order.
    pub club: u8,
    /// Launch power at full gauge, world units per second.
    pub power_factor: f32,
    /// Gauge range for the club and power shot, yards.
    pub power_club: f32,
    /// Launch power after gauge, special shot and terrain.
    pub power_factor_shot: f32,
    /// Special shot bits.
    pub special_shot: u32,
    /// Ball click, each from -1 to 1.
    pub spin: f32,
    /// Ball click, each from -1 to 1.
    pub curve: f32,
}

/// Most items one shot records; the client's active-item bar holds ten, but a shot takes at
/// most one of each effect, and four covers every observed combination.
pub const LIVE_SHOT_MAX_ITEMS: usize = 4;

/// The consumables a player used (`0x0017`, accepted and debited) before one shot, in use order.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct LiveShotItems {
    ids: [u32; LIVE_SHOT_MAX_ITEMS],
    len: u8,
}

impl LiveShotItems {
    /// Records one item; a use past [`LIVE_SHOT_MAX_ITEMS`] is dropped.
    pub fn push(&mut self, type_id: u32) {
        if let Some(slot) = self.ids.get_mut(usize::from(self.len)) {
            *slot = type_id;
            self.len += 1;
        }
    }

    /// The items, in use order.
    #[must_use]
    pub fn as_slice(&self) -> &[u32] {
        &self.ids[..usize::from(self.len)]
    }
}

/// The player's last shot, assembled from the client's own reports as they arrive: the committed
/// shot (`0x0012`), its sync (`0x001B`) and, where the client sends it, its end data
/// (`0x012F`). Every field is `None` until the frame that carries it arrives.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LiveShot {
    /// Club, as an index into SuperSS's club table (1W first, then 2W, 3W, 2I-9I, PW, SW, PT).
    pub club_index: Option<u8>,
    /// Gauge fraction from the committed shot.
    pub gauge_fraction: Option<f32>,
    /// Ball click for spin, from -1 to 1.
    pub spin: Option<f32>,
    /// Ball click for curve, from -1 to 1.
    pub curve: Option<f32>,
    /// Aim, radians.
    pub aim: Option<f32>,
    /// Special shot bits from the committed shot.
    pub special_shot: Option<u32>,
    /// Power shots spent: 0, 1 or 2, from the sync.
    pub power_shots: Option<u8>,
    /// The client's end data, when it sends it.
    pub end: Option<LiveShotEnd>,
    /// Items used for this shot, moved off the hole when the shot is committed. `None` only for
    /// a shot assembled without a commit.
    pub items: Option<LiveShotItems>,
    /// Where the ball lay when the shot was committed.
    pub start: Option<LivePoint>,
    /// Where the shot's own sync (`0x001B`) left the ball.
    pub rest: Option<LivePoint>,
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
    /// The player's last shot, kept across holes until the next one.
    pub last_shot: Option<LiveShot>,
    /// Items used since the last shot, waiting for the next commit.
    pending_items: LiveShotItems,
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
            last_shot: None,
            pending_items: LiveShotItems::default(),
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
            let last_shot = hole.last_shot;
            *hole = LiveHole {
                room_id,
                match_id,
                course,
                hole_index: Some(hole_index),
                weather: Some(weather),
                wind: Some(wind),
                last_shot,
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
            if let Some(shot) = hole.last_shot.as_mut() {
                shot.rest = Some(ball);
            }
        });
    }

    /// Records a consumable a player used (`0x0017`, accepted) for its next shot, for a player
    /// already on the board.
    pub fn item_used(&self, account: AccountId, now: SystemTime, type_id: u32) {
        self.update_existing(account, now, |hole| hole.pending_items.push(type_id));
    }

    /// Starts a player's last shot from its committed shot (`0x0012`), for a player already on
    /// the board. The items used since the previous shot move into it, and the ball's current
    /// lie becomes its start.
    pub fn shot_committed(&self, account: AccountId, now: SystemTime, shot: LiveShot) {
        self.update_existing(account, now, |hole| {
            hole.last_shot = Some(LiveShot {
                items: Some(std::mem::take(&mut hole.pending_items)),
                start: hole.ball,
                ..shot
            });
        });
    }

    /// Adds the power shots the sync (`0x001B`) reports to the last shot.
    pub fn shot_synced(&self, account: AccountId, now: SystemTime, power_shots: u8) {
        self.update_existing(account, now, |hole| {
            hole.last_shot
                .get_or_insert_with(LiveShot::default)
                .power_shots = Some(power_shots);
        });
    }

    /// Adds the client's end data (`0x012F`) to the last shot.
    pub fn shot_ended(&self, account: AccountId, now: SystemTime, end: LiveShotEnd) {
        self.update_existing(account, now, |hole| {
            hole.last_shot.get_or_insert_with(LiveShot::default).end = Some(end);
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
    fn a_shot_is_assembled_from_its_frames_and_kept_across_holes() {
        let board = LiveBoard::default();
        let account = AccountId::new(8).expect("account");
        let now = SystemTime::UNIX_EPOCH;
        // Nothing is recorded for a player who is not on the board.
        board.shot_committed(account, now, LiveShot::default());
        assert_eq!(board.get(account), None);
        board.begin_match(account, now, None, None, Some(1));
        board.shot_committed(
            account,
            now,
            LiveShot {
                club_index: Some(0),
                gauge_fraction: Some(0.9),
                ..LiveShot::default()
            },
        );
        board.shot_synced(account, now, 1);
        let end = LiveShotEnd {
            gauge_fraction: 0.9,
            club: 0,
            power_factor: 325.0,
            power_club: 288.0,
            power_factor_shot: 300.0,
            special_shot: 0,
            spin: 0.3,
            curve: 0.0,
        };
        board.shot_ended(account, now, end);
        board.start_hole(
            account,
            now,
            None,
            None,
            Some(1),
            1,
            LiveWeather::Clear,
            LiveWind {
                strength: 0,
                heading: 0,
            },
        );
        let shot = board
            .get(account)
            .and_then(|hole| hole.last_shot)
            .expect("shot");
        assert_eq!(
            (shot.club_index, shot.power_shots, shot.end),
            (Some(0), Some(1), Some(end))
        );
    }

    #[test]
    fn an_item_used_before_a_commit_is_recorded_on_that_shot_only() {
        let board = LiveBoard::default();
        let account = AccountId::new(9).expect("account");
        let now = SystemTime::UNIX_EPOCH;
        // A player not on the board records nothing.
        board.item_used(account, now, 0x1800_0027);
        assert_eq!(board.get(account), None);
        board.begin_match(account, now, None, None, Some(1));
        let tee = LivePoint {
            x: 1.0,
            y: Some(2.0),
            z: 3.0,
        };
        board.update(account, now, |hole| hole.ball = Some(tee));
        board.item_used(account, now, 0x1800_0027);
        board.shot_committed(account, now, LiveShot::default());
        let rest = LivePoint {
            x: 10.0,
            y: Some(0.0),
            z: 200.0,
        };
        board.ball_moved(account, now, rest, Some(2));
        let shot = board
            .get(account)
            .and_then(|hole| hole.last_shot)
            .expect("shot");
        assert_eq!(shot.items.expect("items").as_slice(), &[0x1800_0027]);
        assert_eq!((shot.start, shot.rest), (Some(tee), Some(rest)));

        board.shot_committed(account, now, LiveShot::default());
        let next = board
            .get(account)
            .and_then(|hole| hole.last_shot)
            .expect("next shot");
        assert_eq!(next.items.expect("items").as_slice(), &[] as &[u32]);
        assert_eq!(next.start, Some(rest));
    }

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
