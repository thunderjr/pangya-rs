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
use pangya_domain::{AccountId, LiveHole, LivePoint, LiveWeather};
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
}
