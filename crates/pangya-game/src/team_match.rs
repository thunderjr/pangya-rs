//! Team match rooms: SuperSS-Dev `RoomInfo::TIPO::MATCH`, two teams (Red 0, Blue 1) of at
//! most two players each, so 1v1 or 2v2 (`Game Server/GAME/room.cpp:5497-5526`, `:3566-3591`).
//!
//! These are the room-phase rules: which team a joining player is put on, how many a team
//! holds, and when the owner may start.

/// The Match room type on the wire (`Game Server/TYPE/pangya_game_st.h:2362`).
pub(crate) const MATCH_MODE: u8 = pangya_protocol::RetailRoomType::Match as u8;

/// Red team.
pub(crate) const RED: u8 = 0;
/// Blue team.
pub(crate) const BLUE: u8 = 1;

/// Players a team holds (`room.cpp:5502-5508`).
pub(crate) const TEAM_CAPACITY: usize = 2;

/// SuperSS-Dev's `0x0253` code for a refused start (`room.cpp:3566-3591`, `:3777-3781`).
pub(crate) const START_REFUSED: u32 = 0x0590_0202;

/// Whether a room of this mode plays as two teams.
pub(crate) const fn is_team_mode(mode: u8) -> bool {
    mode == MATCH_MODE
}

fn count(teams: &[u8], team: u8) -> usize {
    teams.iter().filter(|member| **member == team).count()
}

/// The team a player joins, given the current members' teams in join order, or `None` when
/// both teams are full.
///
/// A full team sends the joiner to the other; otherwise the joiner takes the opposite of the
/// previous joiner, which alternates the teams (`room.cpp:5497-5526`).
pub(crate) fn joining_team(teams: &[u8]) -> Option<u8> {
    let red = count(teams, RED);
    let blue = count(teams, BLUE);
    if red >= TEAM_CAPACITY && blue >= TEAM_CAPACITY {
        return None;
    }
    if red >= TEAM_CAPACITY {
        return Some(BLUE);
    }
    if blue >= TEAM_CAPACITY {
        return Some(RED);
    }
    Some(match teams.last() {
        Some(&RED) => BLUE,
        _ => RED,
    })
}

/// Whether a member may move to `team`. SuperSS-Dev's `room::requestChangeTeam` does not check
/// capacity (`room.cpp:3487-3533`), which lets a third player onto a team that the start rules
/// then refuse; this keeps a team at [`TEAM_CAPACITY`] instead.
pub(crate) fn may_change_to(teams_of_others: &[u8], team: u8) -> bool {
    count(teams_of_others, team) < TEAM_CAPACITY
}

/// Whether a Match room may start with these members' teams (`room.cpp:3566-3591`): an even
/// number of players, one or two on each side and both sides equal, and a full room of four
/// when the room was opened for four.
pub(crate) fn may_start(teams: &[u8], max_members: u8) -> bool {
    let red = count(teams, RED);
    let blue = count(teams, BLUE);
    red + blue == teams.len()
        && red == blue
        && (1..=TEAM_CAPACITY).contains(&red)
        && (max_members < 4 || teams.len() == 4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joiners_alternate_until_a_team_is_full() {
        assert_eq!(joining_team(&[]), Some(RED));
        assert_eq!(joining_team(&[RED]), Some(BLUE));
        assert_eq!(joining_team(&[RED, BLUE]), Some(RED));
        assert_eq!(joining_team(&[RED, BLUE, RED]), Some(BLUE));
        assert_eq!(joining_team(&[RED, RED]), Some(BLUE));
        assert_eq!(joining_team(&[BLUE, BLUE, RED]), Some(RED));
        assert_eq!(joining_team(&[RED, BLUE, RED, BLUE]), None);
    }

    #[test]
    fn a_team_holds_two() {
        assert!(may_change_to(&[RED, BLUE], BLUE));
        assert!(!may_change_to(&[RED, BLUE, BLUE], BLUE));
    }

    #[test]
    fn a_match_starts_one_against_one_or_two_against_two() {
        assert!(may_start(&[RED, BLUE], 2));
        assert!(may_start(&[BLUE, RED, RED, BLUE], 4));
        assert!(!may_start(&[RED], 2));
        assert!(!may_start(&[RED, RED], 2));
        assert!(!may_start(&[RED, BLUE, RED], 4));
        assert!(!may_start(&[RED, RED, RED, BLUE], 4));
        // A room opened for four waits for all four.
        assert!(!may_start(&[RED, BLUE], 4));
    }
}
