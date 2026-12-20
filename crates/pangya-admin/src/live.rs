//! A player's current hole, read-only, for the desktop shot calculator's live import.
//!
//! The shape follows the calculator's proposal (`pangya-calculator/docs/RESEARCH.md` section
//! 8.6). Every field the server has not been told is `null`, never guessed: pin height, the
//! terrain under the ball and the last shot are not known server-side yet. The figures come
//! from the game's in-memory [`pangya_domain::LiveBoard`]; nothing is read from the database.

use axum::{
    Json,
    extract::{Path, State},
};
use pangya_domain::{AccountId, LiveHole, LivePoint, LiveShot, LiveWeather};
use serde::Serialize;

use crate::{AdminError, AdminState, Reader};

/// Course units to yards, as the calculator derives `distance_y` (RESEARCH.md section 8.4).
const YARDS_PER_UNIT: f64 = 0.3125;

#[derive(Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub(crate) enum LiveBody {
    /// The player is not in a match.
    Idle { in_match: bool },
    /// The player's current hole.
    Playing(Box<LiveHoleBody>),
}

#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct LiveHoleBody {
    in_match: bool,
    updated_at: String,
    room_id: Option<u32>,
    /// The match's UUID; the server has no integer match id.
    match_id: Option<String>,
    /// The course's zero-based ordinal, as the client numbers courses.
    course_id: Option<u8>,
    /// The course's own hole number.
    hole: Option<u8>,
    /// Zero-based position of the hole in the card.
    hole_index: Option<u8>,
    par: Option<u8>,
    weather: Option<&'static str>,
    wind: Option<WindBody>,
    tee: Option<GroundBody>,
    pin: Option<GroundBody>,
    ball: Option<BallBody>,
    stroke: u16,
    derived: DerivedBody,
    /// Absent until the player's first shot of the match.
    #[serde(skip_serializing_if = "Option::is_none")]
    last_shot: Option<LastShotBody>,
}

/// The player's last shot as its client reported it.
#[derive(Debug, PartialEq, Serialize)]
struct LastShotBody {
    /// `1W` … `SW`, `PT`; `null` for an index outside the club table.
    club: Option<&'static str>,
    /// The club index the client sent (SuperSS club table order).
    club_index: Option<u8>,
    /// Gauge fraction, 1.0 at full power: the end data's when present, else the committed
    /// shot's `(bar - 360) / 140`.
    pct: Option<f64>,
    /// Spin and curve as the calculator enters them: the ball click times 30.
    spin: Option<f64>,
    curve: Option<f64>,
    /// `dunk`, `tomahawk`, `spike` or `cobra`.
    special: Option<&'static str>,
    /// Power shots spent: 0, 1 or 2.
    power_shot: Option<u8>,
    /// Aim, radians.
    aim_rad: Option<f64>,
    /// The client's own gauge range for this club and power shot, yards. Only where the client
    /// sends its end data (tournament-style games and Practice).
    range_y: Option<f64>,
    /// The client's own launch power at full gauge, world units per second. Same condition.
    power_factor: Option<f64>,
    /// Launch power after gauge, special shot and terrain. Same condition.
    power_factor_shot: Option<f64>,
    /// Consumables used for this shot (`0x0017`), in use order; `[]` when none were.
    item_type_ids: Option<Vec<u32>>,
    /// Where the ball lay when the shot was committed.
    start: Option<PointBody>,
    /// Where the shot's own sync left the ball.
    rest: Option<PointBody>,
}

#[derive(Debug, PartialEq, Serialize)]
struct WindBody {
    /// Metres as the client shows them: the wire's zero-based strength plus one.
    strength_m: u16,
    heading_255: u8,
    heading_deg: f64,
}

#[derive(Debug, PartialEq, Serialize)]
struct GroundBody {
    x: f32,
    z: f32,
}

#[derive(Debug, PartialEq, Serialize)]
struct BallBody {
    x: f32,
    y: Option<f32>,
    z: f32,
    state: Option<&'static str>,
}

#[derive(Debug, PartialEq, Serialize)]
struct PointBody {
    x: f32,
    y: Option<f32>,
    z: f32,
}

const fn point(point: LivePoint) -> PointBody {
    PointBody {
        x: point.x,
        y: point.y,
        z: point.z,
    }
}

#[derive(Debug, PartialEq, Serialize)]
struct DerivedBody {
    distance_y: Option<f64>,
    wind_angle_deg: Option<f64>,
    height_m: Option<f64>,
    terrain_pct: Option<f64>,
}

const fn weather_text(weather: LiveWeather) -> &'static str {
    match weather {
        LiveWeather::Clear => "clear",
        LiveWeather::Cloudy => "cloudy",
        LiveWeather::Rain => "rain",
    }
}

/// The lie, as SuperSS's `ShotSyncData::SHOT_STATE` names it (`TYPE/game_type.hpp:233-238`).
const fn lie_text(lie: u8) -> Option<&'static str> {
    match lie {
        2 => Some("playable"),
        3 => Some("out_of_bounds"),
        4 => Some("in_hole"),
        5 => Some("unplayable"),
        _ => None,
    }
}

fn round(value: f64, places: i32) -> f64 {
    let scale = 10_f64.powi(places);
    (value * scale).round() / scale
}

/// Distance to the pin in yards and the wind's angle relative to the line to the pin, as the
/// calculator derives them (RESEARCH.md section 8.4, after SuperSS
/// `Game::getGameShotValueToSmartCalculator`, `GAME/game.cpp:2727-2850`).
fn derived(hole: &LiveHole) -> DerivedBody {
    let line = hole.ball.zip(hole.pin).map(|(ball, pin)| {
        (
            f64::from(pin.x) - f64::from(ball.x),
            f64::from(pin.z) - f64::from(ball.z),
        )
    });
    let distance_y = line.map(|(dx, dz)| round(dx.hypot(dz) * YARDS_PER_UNIT, 3));
    let wind_angle_deg = line.zip(hole.wind).map(|((dx, dz), wind)| {
        let to_pin = -dx.atan2(dz).to_degrees();
        let wind = f64::from(wind.heading) * 360.0 / 255.0;
        round((wind - to_pin).rem_euclid(360.0), 3)
    });
    DerivedBody {
        distance_y,
        wind_angle_deg,
        height_m: None,
        terrain_pct: None,
    }
}

/// SuperSS's club table order (`Game Server/UTIL/club_info3d.cpp:23-43`): the index the
/// committed shot carries (`GAME/coin_cube_location_update_system.cpp:370`).
const CLUB_LABELS: [&str; 15] = [
    "1W", "2W", "3W", "2I", "3I", "4I", "5I", "6I", "7I", "8I", "9I", "PW", "SW", "PT", "PT",
];

/// `uSpecialShot` (`Game Server/TYPE/game_type.hpp:121-132`): tomahawk, cobra and spike are the
/// fifth to seventh bits.
const fn special_text(bits: u32) -> &'static str {
    if bits & (1 << 4) != 0 {
        "tomahawk"
    } else if bits & (1 << 5) != 0 {
        "cobra"
    } else if bits & (1 << 6) != 0 {
        "spike"
    } else {
        "dunk"
    }
}

fn last_shot(shot: LiveShot) -> LastShotBody {
    let end = shot.end;
    let ui = |click: f32| round(f64::from(click) * 30.0, 2);
    LastShotBody {
        club: shot
            .club_index
            .and_then(|index| CLUB_LABELS.get(usize::from(index)).copied()),
        club_index: shot.club_index,
        pct: end
            .map(|end| end.gauge_fraction)
            .or(shot.gauge_fraction)
            .map(|pct| round(f64::from(pct), 4)),
        spin: end.map(|end| end.spin).or(shot.spin).map(ui),
        curve: end.map(|end| end.curve).or(shot.curve).map(ui),
        special: shot
            .special_shot
            .or(end.map(|end| end.special_shot))
            .map(special_text),
        power_shot: shot.power_shots,
        aim_rad: shot.aim.map(|aim| round(f64::from(aim), 5)),
        range_y: end.map(|end| round(f64::from(end.power_club), 2)),
        power_factor: end.map(|end| round(f64::from(end.power_factor), 3)),
        power_factor_shot: end.map(|end| round(f64::from(end.power_factor_shot), 3)),
        item_type_ids: shot.items.map(|items| items.as_slice().to_vec()),
        start: shot.start.map(point),
        rest: shot.rest.map(point),
    }
}

const fn ground(point: LivePoint) -> GroundBody {
    GroundBody {
        x: point.x,
        z: point.z,
    }
}

pub(crate) fn body(hole: Option<LiveHole>) -> LiveBody {
    let Some(hole) = hole else {
        return LiveBody::Idle { in_match: false };
    };
    LiveBody::Playing(Box::new(LiveHoleBody {
        in_match: true,
        updated_at: chrono::DateTime::<chrono::Utc>::from(hole.updated_at)
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        room_id: hole.room_id,
        match_id: hole.match_id.map(|id| id.to_string()),
        course_id: hole.course,
        hole: hole.hole,
        hole_index: hole.hole_index,
        par: hole.par,
        weather: hole.weather.map(weather_text),
        wind: hole.wind.map(|wind| WindBody {
            strength_m: u16::from(wind.strength) + 1,
            heading_255: wind.heading,
            heading_deg: round(f64::from(wind.heading) * 360.0 / 255.0, 1),
        }),
        tee: hole.tee.map(ground),
        pin: hole.pin.map(ground),
        ball: hole.ball.map(|ball| BallBody {
            x: ball.x,
            y: ball.y,
            z: ball.z,
            state: hole.lie.and_then(lie_text),
        }),
        stroke: hole.stroke,
        derived: derived(&hole),
        last_shot: hole.last_shot.map(last_shot),
    }))
}

/// `GET /accounts/{id}/live`
pub(crate) async fn live(
    State(state): State<AdminState>,
    _reader: Reader,
    Path(id): Path<i64>,
) -> Result<Json<LiveBody>, AdminError> {
    let account = AccountId::new(id).map_err(|_| AdminError::BadRequest("invalid_account_id"))?;
    Ok(Json(body(
        state
            .live_board
            .as_ref()
            .and_then(|board| board.get(account)),
    )))
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use pangya_domain::{LiveBoard, LiveWind};

    use super::*;

    #[test]
    fn an_idle_player_is_reported_as_not_in_a_match() {
        assert_eq!(
            serde_json::to_value(body(None)).expect("json"),
            serde_json::json!({ "in_match": false })
        );
    }

    #[test]
    fn a_hole_reports_what_is_known_and_null_for_the_rest() {
        let board = LiveBoard::default();
        let account = AccountId::new(7).expect("account");
        let now = SystemTime::UNIX_EPOCH;
        board.begin_match(account, now, Some(3), None, Some(2));
        let point = |x, z| LivePoint { x, y: None, z };
        board.hole_info(account, now, 7, 4, point(0.0, 0.0), point(30.0, 40.0));
        board.start_hole(
            account,
            now,
            Some(3),
            None,
            Some(2),
            6,
            LiveWeather::Clear,
            LiveWind {
                strength: 4,
                heading: 0,
            },
        );
        let json = serde_json::to_value(body(board.get(account))).expect("json");
        assert_eq!(json["in_match"], true);
        assert_eq!(json["updated_at"], "1970-01-01T00:00:00Z");
        assert_eq!(
            (
                &json["course_id"],
                &json["hole"],
                &json["hole_index"],
                &json["par"]
            ),
            (
                &serde_json::json!(2),
                &serde_json::json!(7),
                &serde_json::json!(6),
                &serde_json::json!(4)
            )
        );
        assert_eq!(
            json["wind"],
            serde_json::json!({ "strength_m": 5, "heading_255": 0, "heading_deg": 0.0 })
        );
        assert_eq!(json["pin"], serde_json::json!({ "x": 30.0, "z": 40.0 }));
        assert_eq!(
            json["ball"],
            serde_json::json!({ "x": 0.0, "y": null, "z": 0.0, "state": null })
        );
        // 50 units is 15.625 yards; the pin bears -36.87 degrees, so a north wind is 36.87 off
        // it. Both go out to three decimals, which the calculator asked for.
        assert_eq!(
            json["derived"],
            serde_json::json!({
                "distance_y": 15.625,
                "wind_angle_deg": 36.87,
                "height_m": null,
                "terrain_pct": null
            })
        );
        assert_eq!(json["match_id"], serde_json::Value::Null);
        assert!(json.get("last_shot").is_none());
    }

    #[test]
    fn the_last_shot_merges_the_commit_the_sync_and_the_end_data() {
        let board = LiveBoard::default();
        let account = AccountId::new(9).expect("account");
        let now = SystemTime::UNIX_EPOCH;
        board.begin_match(account, now, None, None, Some(0));
        board.shot_committed(
            account,
            now,
            LiveShot {
                club_index: Some(0),
                gauge_fraction: Some(0.93),
                spin: Some(0.3),
                curve: Some(-0.1),
                aim: Some(0.0123),
                special_shot: Some(1 << 4),
                ..LiveShot::default()
            },
        );
        board.shot_synced(account, now, 1);
        let json = serde_json::to_value(body(board.get(account))).expect("json");
        assert_eq!(
            json["last_shot"],
            serde_json::json!({
                "club": "1W", "club_index": 0, "pct": 0.93, "spin": 9.0, "curve": -3.0,
                "special": "tomahawk", "power_shot": 1, "aim_rad": 0.0123,
                "range_y": null, "power_factor": null, "power_factor_shot": null,
                "item_type_ids": [], "start": null, "rest": null
            })
        );
        board.shot_ended(
            account,
            now,
            pangya_domain::LiveShotEnd {
                gauge_fraction: 0.94,
                club: 0,
                power_factor: 325.27,
                power_club: 288.0,
                power_factor_shot: 410.5,
                special_shot: 1 << 4,
                spin: 0.3,
                curve: -0.1,
            },
        );
        let json = serde_json::to_value(body(board.get(account))).expect("json");
        assert_eq!(json["last_shot"]["pct"], 0.94);
        assert_eq!(json["last_shot"]["range_y"], 288.0);
        assert_eq!(json["last_shot"]["power_factor"], 325.27);
    }

    #[test]
    fn the_last_shot_lists_the_power_potion_used_for_it() {
        let board = LiveBoard::default();
        let account = AccountId::new(10).expect("account");
        let now = SystemTime::UNIX_EPOCH;
        board.begin_match(account, now, None, None, Some(0));
        board.item_used(account, now, 0x1800_0027);
        board.shot_committed(account, now, LiveShot::default());
        let json = serde_json::to_value(body(board.get(account))).expect("json");
        assert_eq!(
            json["last_shot"]["item_type_ids"],
            serde_json::json!([402_653_223])
        );
        board.shot_committed(account, now, LiveShot::default());
        let json = serde_json::to_value(body(board.get(account))).expect("json");
        assert_eq!(json["last_shot"]["item_type_ids"], serde_json::json!([]));
    }
}
