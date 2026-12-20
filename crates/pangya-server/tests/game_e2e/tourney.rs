//! Tournament rooms (issue #24) end-to-end tests.

use super::*;

const SHOT_END_LOCATION: [u8; 87] = [0x5a; 87];

struct Player {
    stream: TcpStream,
    key: u8,
    id: u32,
    account: AccountId,
}

/// A tournament service whose only course is course 7's first hole.
fn tourney_service(pool: &PgPool) -> Arc<GameService<PgRepository>> {
    tourney_service_with(pool, false, None)
}

fn tourney_service_with(
    pool: &PgPool,
    allow_solo_tourney: bool,
    retail_rewards: Option<pangya_game::RetailRewardConfig>,
) -> Arc<GameService<PgRepository>> {
    let catalog = economy_catalog();
    let course = catalog
        .course_plan(CourseId::new(7).expect("course ID"), 1, 0)
        .expect("one-hole course");
    Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            catalog.clone(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 400,
                    outbound_room_event_capacity: 256,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: Some(SoloRuntimeConfig {
                    course,
                    catalog_fingerprint: catalog.fingerprint(),
                    loading_timeout: Duration::from_secs(30),
                    commit_timeout: Duration::from_secs(5),
                    max_strokes: 10,
                    startup_recovery_limit: IncompleteMatchAbortLimit::new(100)
                        .expect("recovery limit"),
                    shot_packets_per_window: 80,
                }),
                stroke_two: None,
                economy: None,
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards,
                allow_solo_tourney,
                // The players are three hours behind UTC, as the homelab's are.
                client_utc_offset_minutes: -180,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("tournament service"),
    )
}

/// Creates a one-hole tournament room (mode `0x04`) for `players.len()` members, seats every
/// player, readies the guests and has the host press Start. Every card is then loaded.
async fn start_tourney(players: &mut [Player]) {
    let capacity = u8::try_from(players.len()).expect("capacity");
    let mut create = pangya_protocol::PacketWriter::default();
    create.u8(0);
    create.u32_le(30_000);
    create.u32_le(600_000);
    create.u8(capacity);
    create.u8(0x04);
    create.u8(1);
    create.u8(6);
    create.bytes(&[0; 5]);
    create.pstring(b"Cup", 64).expect("room name");
    create.pstring(b"", 64).expect("room password");
    let host = &mut players[0];
    send_packet(&mut host.stream, host.key, 3, 0x0008, &create.into_inner()).await;
    let (opcode, joined) = receive_packet(&mut host.stream, host.key).await;
    assert_eq!(opcode, 0x0049, "room created");
    let room_number =
        u16::from_le_bytes([joined[2 + 64 + 5 + 17 + 3], joined[2 + 64 + 5 + 17 + 4]]);
    for guest in players.iter_mut().skip(1) {
        let mut join = pangya_protocol::PacketWriter::default();
        join.u16_le(room_number);
        join.pstring(b"", 64).expect("join password");
        send_packet(&mut guest.stream, guest.key, 3, 0x0009, &join.into_inner()).await;
        let _ = drain_available(&mut guest.stream, guest.key, Duration::from_millis(500)).await;
        send_packet(&mut guest.stream, guest.key, 4, 0x000d, &[0]).await;
    }
    for player in players.iter_mut() {
        let _ = drain_available(&mut player.stream, player.key, Duration::from_millis(600)).await;
    }
    let host = &mut players[0];
    send_packet(&mut host.stream, host.key, 4, 0x000e, &0_u32.to_le_bytes()).await;
    // Every member begins its own card: each one is opened, then introduced to the course once
    // it sends its equipment.
    for player in players.iter_mut() {
        open_tourney_card(player).await;
        let opcodes = receive_opcodes_with(&mut player.stream, player.key, &[0x0076, 0x0052]).await;
        assert!(
            opcodes.contains(&0x0076) && opcodes.contains(&0x0052),
            "card {} introduced: {opcodes:04x?}",
            player.id
        );
    }
    for player in players.iter_mut() {
        send_packet(&mut player.stream, player.key, 5, 0x0011, &[]).await;
        // Weather, wind, the tournament's elapsed time (`0x008d`, SuperSS `sendRemainTime`),
        // then the shooter and the rate tables.
        let intro = receive_opcodes(&mut player.stream, player.key, 4).await;
        assert_eq!(
            intro,
            [0x009e, 0x005b, 0x008d, 0x0053],
            "each card's own hole intro"
        );
    }
}

/// Plays the one hole in one shot and returns what the shooter was sent after its finish: at
/// least `expected` frames, plus any that followed them.
async fn play_hole(player: &mut Player, expected: usize) -> Vec<u16> {
    let mut shot = vec![0, 0];
    shot.extend_from_slice(&[1; 77]);
    // No shot relay (`0x0055`) in a tournament: the next frame is the sync's answer.
    send_packet(&mut player.stream, player.key, 6, 0x0012, &shot).await;
    let mut sync = pangya_protocol::PacketWriter::default();
    sync.u32_le(player.id);
    sync.f32_le(1.0);
    sync.f32_le(0.0);
    sync.f32_le(1.0);
    sync.bytes(&[2, 0, 0]);
    sync.u32_le(1);
    sync.u32_le(1);
    sync.u32_le(0);
    sync.u32_le(0);
    sync.u16_le(10);
    sync.u8(0);
    send_packet(
        &mut player.stream,
        player.key,
        7,
        0x001b,
        &sync.into_inner(),
    )
    .await;
    let (opcode, own_sync) = receive_packet(&mut player.stream, player.key).await;
    assert_eq!(
        (opcode, &own_sync[..4]),
        (0x006e, &player.id.to_le_bytes()[..])
    );
    send_packet(
        &mut player.stream,
        player.key,
        8,
        0x012f,
        &SHOT_END_LOCATION,
    )
    .await;
    let (opcode, shot_end) = receive_packet(&mut player.stream, player.key).await;
    assert_eq!(opcode, 0x01f7, "the shooter hears its own shot end too");
    assert_eq!(
        &shot_end[..5],
        &[&player.id.to_le_bytes()[..], &[1]].concat()[..]
    );
    assert_eq!(&shot_end[5..], &SHOT_END_LOCATION);
    // The shot ends with `0x00cc` alone: a tournament has no turns, and a `0x0063` here sends
    // the client round a new turn it ends at once, counting strokes without a swing.
    send_packet(&mut player.stream, player.key, 9, 0x001c, &[]).await;
    assert_eq!(
        receive_packet(&mut player.stream, player.key).await.0,
        0x00cc
    );
    send_packet(&mut player.stream, player.key, 10, 0x0031, &[]).await;
    let frames = receive_opcodes(&mut player.stream, player.key, expected).await;
    assert!(
        !frames.contains(&0x0063) && !frames.contains(&0x0055),
        "no turn hand-back or shot relay: {frames:04x?}"
    );
    frames
}

async fn join_players(pool: &PgPool, address: std::net::SocketAddr, names: &[&str]) -> Vec<Player> {
    let mut players = Vec::new();
    for name in names {
        let account = create_account(pool, name, 1, 0x1000_0000).await;
        let (stream, key, id) =
            connect_retail_social_client(pool, address, account.account.id, name).await;
        players.push(Player {
            stream,
            key,
            id,
            account: account.account.id,
        });
    }
    players
}

/// Issue #24: in a tournament room the master's Start begins a card for every member at once,
/// and each plays it on its own. The others follow each shot (`0x006e`, `0x01f7`) and each
/// finish (`0x006d`, `0x0040`, `0x006c`); once nobody is still playing every finisher gets its
/// winnings (`0x00ce`), placard (`0x0079`) and balance (`0x00c8`), and the end-of-game `0x0006`
/// is answered with `0x0045`. Both cards are settled, once each.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_tournament_plays_every_card_at_once_and_ranks_the_field(pool: PgPool) {
    let (address, shutdown, task) = start_service(tourney_service(&pool)).await;
    let mut players = join_players(&pool, address, &["CupHost", "CupGuest"]).await;
    start_tourney(&mut players).await;

    // The host finishes first: the guest follows its shot and its finish, then waits.
    let host_frames = play_hole(&mut players[0], 5).await;
    assert_eq!(
        host_frames,
        [0x0132, 0x0065, 0x006d, 0x0040, 0x006c],
        "the host's card is settled and announced, and it waits for the field"
    );
    let host_id = players[0].id;
    let guest = &mut players[1];
    let seen = receive_frames(&mut guest.stream, guest.key, 5).await;
    let opcodes: Vec<u16> = seen.iter().map(|(opcode, _)| *opcode).collect();
    assert_eq!(opcodes, [0x006e, 0x01f7, 0x006d, 0x0040, 0x006c]);
    assert!(
        seen.iter()
            .all(|(_, body)| body[..4] == host_id.to_le_bytes() || body[0] == 16)
    );
    assert_eq!(
        seen[4].1,
        [&host_id.to_le_bytes()[..], &[2]].concat(),
        "finished"
    );

    // The guest finishes last, which closes the tournament for both.
    let guest_frames = play_hole(&mut players[1], 9).await;
    assert_eq!(
        guest_frames[..5],
        [0x0132, 0x0065, 0x006d, 0x0040, 0x006c],
        "{guest_frames:04x?}"
    );
    // The treasure draw (`0x0133`) follows the placard: the guest's meter opened a box.
    assert_eq!(
        guest_frames[5..9],
        [0x00ce, 0x0079, 0x0133, 0x00c8],
        "{guest_frames:04x?}"
    );
    let host = &mut players[0];
    let seen = receive_frames(&mut host.stream, host.key, 8).await;
    let opcodes: Vec<u16> = seen.iter().map(|(opcode, _)| *opcode).collect();
    assert_eq!(
        opcodes[..8],
        [
            0x006e, 0x01f7, 0x006d, 0x0040, 0x006c, 0x00ce, 0x0079, 0x0133
        ]
    );
    assert_eq!(seen[5].1, [0, 0, 0], "no item winnings");
    let placard = &seen[6].1;
    assert_eq!(placard.len(), 130);
    assert!(
        u32::from_le_bytes(placard[..4].try_into().expect("experience")) > 0,
        "the placard carries the card's experience"
    );
    assert_eq!(placard[9], 2, "no winning team");

    let settled: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM match_players WHERE account_id = ANY($1) AND strokes = 1",
    )
    .bind([players[0].account.get(), players[1].account.get()])
    .fetch_one(&pool)
    .await
    .expect("settled cards");
    assert_eq!(settled, 2, "each card settled once");

    // Back in the room: the end-of-game report is answered with the player's statistics.
    for player in &mut players {
        send_packet(&mut player.stream, player.key, 11, 0x0006, &[0; 239]).await;
        assert_eq!(
            receive_packet(&mut player.stream, player.key).await.0,
            0x0045
        );
    }

    drop(players);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// Issue #24: a player who leaves a tournament abandons only its own card. The others are told
/// (`0x0061`, `0x006c` 3) and play on; the results rank only the players who finished, and the
/// leaver keeps its session.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_tournament_plays_on_without_a_player_who_leaves(pool: PgPool) {
    let (address, shutdown, task) = start_service(tourney_service(&pool)).await;
    let mut players = join_players(&pool, address, &["CupStays", "CupLeaves"]).await;
    start_tourney(&mut players).await;

    let leaver_id = players[1].id;
    let leaver = &mut players[1];
    send_packet(&mut leaver.stream, leaver.key, 6, 0x000f, &[]).await;
    let left = receive_opcodes(&mut leaver.stream, leaver.key, 1).await;
    assert_eq!(
        left.first(),
        Some(&0x004c),
        "the leaver returns to the lobby: {left:04x?}"
    );

    let stays = &mut players[0];
    let told = receive_frames_with(&mut stays.stream, stays.key, &[0x0061, 0x006c]).await;
    let quit: Vec<_> = told
        .iter()
        .filter(|(opcode, _)| matches!(opcode, 0x0061 | 0x006c))
        .cloned()
        .collect();
    assert_eq!(
        quit,
        [
            (0x0061, leaver_id.to_le_bytes().to_vec()),
            (0x006c, [&leaver_id.to_le_bytes()[..], &[3]].concat()),
        ]
    );

    let frames = play_hole(&mut players[0], 9).await;
    assert_eq!(
        frames[..9],
        [
            0x0132, 0x0065, 0x006d, 0x0040, 0x006c, 0x00ce, 0x0079, 0x0133, 0x00c8
        ],
        "{frames:04x?}"
    );

    let aborted: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM match_players mp JOIN matches m ON m.id = mp.match_id \
         WHERE mp.account_id = $1 AND m.status = 'aborted'",
    )
    .bind(players[1].account.get())
    .fetch_one(&pool)
    .await
    .expect("aborted card");
    assert_eq!(aborted, 1, "the leaver's card is aborted, not paid");

    drop(players);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// Creates a one-hole tournament room for its master alone.
/// Receives a tournament card's opening frames (trophy, the start pair and the Pang rate,
/// and none of the game data), then answers with the equipment the client takes into the
/// hole, which is what releases the game data (SuperSS `room::startGame`).
async fn open_tourney_card(player: &mut Player) -> Vec<u16> {
    let opening = receive_opcodes_with(&mut player.stream, player.key, &[0x0077]).await;
    assert!(
        [0x0097, 0x0230, 0x0231, 0x0077]
            .iter()
            .all(|opcode| opening.contains(opcode)),
        "the tournament opens: {opening:04x?}"
    );
    assert!(
        !opening.contains(&0x0076) && !opening.contains(&0x0052),
        "the game data waits for the client's equipment: {opening:04x?}"
    );
    let mut equipment = vec![7_u8];
    equipment.extend_from_slice(&[0; 16]);
    send_packet(&mut player.stream, player.key, 4, 0x000c, &equipment).await;
    opening
}

async fn create_solo_room(player: &mut Player) {
    let mut create = pangya_protocol::PacketWriter::default();
    create.u8(0);
    create.u32_le(30_000);
    create.u32_le(600_000);
    create.u8(1);
    create.u8(0x04);
    create.u8(1);
    create.u8(6);
    create.bytes(&[0; 5]);
    create.pstring(b"Solo Cup", 64).expect("room name");
    create.pstring(b"", 64).expect("room password");
    send_packet(
        &mut player.stream,
        player.key,
        3,
        0x0008,
        &create.into_inner(),
    )
    .await;
    assert_eq!(
        receive_packet(&mut player.stream, player.key).await.0,
        0x0049,
        "room created"
    );
    let _ = drain_available(&mut player.stream, player.key, Duration::from_millis(600)).await;
}

/// Room chat `0x0003`: four zero bytes, the sender's nickname, then the message.
async fn send_room_chat(player: &mut Player, nickname: &[u8], message: &[u8]) {
    let mut chat = pangya_protocol::PacketWriter::default();
    chat.bytes(&[0; 4]);
    chat.pstring(nickname, 64).expect("nickname");
    chat.pstring(message, 255).expect("message");
    send_packet(
        &mut player.stream,
        player.key,
        4,
        0x0003,
        &chat.into_inner(),
    )
    .await;
}

/// The retail client keeps Start disabled for a tournament master alone in the room. With
/// `allow_solo_tourney`, the room chat `!start` begins the tournament for that one player: it
/// plays, settles first of one under `retail-v1` with a field of one, and gets the results.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_tournament_starts_alone_from_room_chat(pool: PgPool) {
    let (address, shutdown, task) = start_service(tourney_service_with(
        &pool,
        true,
        Some(pangya_game::RetailRewardConfig::default()),
    ))
    .await;
    let mut players = join_players(&pool, address, &["SoloCup"]).await;
    let player = &mut players[0];
    create_solo_room(player).await;
    send_room_chat(player, b"NSoloCup", b"!start").await;
    let opening = open_tourney_card(player).await;
    assert!(
        !opening.contains(&0x0040),
        "the command is not echoed as chat"
    );
    let frames = receive_frames_until(&mut player.stream, player.key, |frames| {
        frames.iter().any(|(opcode, _)| *opcode == 0x0052)
    })
    .await;
    let opcodes: Vec<u16> = frames.iter().map(|(opcode, _)| *opcode).collect();
    // The plan carries the room's trophy (family 44, the level in fifths) and the room's
    // own game clock with no per-shot timer.
    let plan = frames
        .iter()
        .find(|(opcode, _)| *opcode == 0x0052)
        .map(|(_, body)| body.clone())
        .unwrap_or_default();
    let trophy = u32::from_le_bytes(plan[4..8].try_into().unwrap_or_default());
    assert_eq!(trophy >> 26, 44, "a tournament trophy: {trophy:#x}");
    assert_eq!(&plan[8..12], &[0, 0, 0, 0], "no per-shot timer");
    assert!(
        !opcodes.contains(&0x0048),
        "no census update at a tournament start: {opcodes:04x?}"
    );
    // The game-start frame names a tournament (type 4, then 1 and the start time), not a
    // versus roster, or the client stays on the room's standings screen.
    let start = frames
        .iter()
        .find(|(opcode, _)| *opcode == 0x0076)
        .map(|(_, body)| body.clone())
        .unwrap_or_default();
    assert_eq!(start.len(), 21, "a bare start time: {start:02x?}");
    // The start is stamped on the players' clock, not UTC (SuperSS `GetLocalTime`): a
    // tournament client measures its game time against its own.
    let hour = u16::from_le_bytes([start[13], start[14]]);
    let local_hour = ((std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs()
        / 3600
        + 24
        - 3)
        % 24) as u16;
    assert!(
        hour == local_hour || hour == (local_hour + 1) % 24,
        "start hour {hour} on the players' clock ({local_hour}): {start:02x?}"
    );
    assert_eq!(
        &start[..5],
        &[0x04, 1, 0, 0, 0],
        "a tournament start: {start:02x?}"
    );
    assert!(
        opcodes.contains(&0x0076) && opcodes.contains(&0x0052),
        "the card is introduced: {opcodes:04x?}"
    );
    // As SuperSS and luismk do, the hole's report (`0x001a`) is answered with its weather,
    // wind and the elapsed time, and the load's end (`0x0011`) with the start alone: no
    // versus rate tables.
    let mut hole_info = vec![1_u8];
    hole_info.extend_from_slice(&[0; 8]);
    hole_info.push(4);
    for axis in [10.0_f32, 20.0, 110.0, 220.0] {
        hole_info.extend_from_slice(&axis.to_le_bytes());
    }
    send_packet(&mut player.stream, player.key, 5, 0x001a, &hole_info).await;
    let told = drain_available(&mut player.stream, player.key, Duration::from_millis(1200)).await;
    assert_eq!(told, [0x009e, 0x005b, 0x008d], "the hole's conditions");
    send_packet(&mut player.stream, player.key, 6, 0x0011, &[]).await;
    let intro = drain_available(&mut player.stream, player.key, Duration::from_millis(1200)).await;
    assert_eq!(intro, [0x0053], "the hole starts");

    let frames = play_hole(player, 9).await;
    assert_eq!(
        frames[..5],
        [0x0132, 0x0065, 0x006d, 0x0040, 0x006c],
        "{frames:04x?}"
    );
    // Alone, the player is also the last to finish: the results follow at once.
    assert!(
        frames.contains(&0x00ce) && frames.contains(&0x0079) && frames.contains(&0x00c8),
        "winnings, placard and balance: {frames:04x?}"
    );

    let (mode, players_in_field, place, paid_experience): (String, i16, i16, i64) = sqlx::query_as(
        "SELECT reward_mode, players, place, paid_experience FROM match_player_rewards \
         WHERE account_id = $1",
    )
    .bind(players[0].account.get())
    .fetch_one(&pool)
    .await
    .expect("reward record");
    // One player, one hole, a plain course: (int)(1 x 1 x 1.0) = 1.
    assert_eq!(
        (mode.as_str(), players_in_field, place, paid_experience),
        ("tourney", 1, 0, 1)
    );

    let player = &mut players[0];
    send_packet(&mut player.stream, player.key, 11, 0x0006, &[0; 239]).await;
    assert_eq!(
        receive_packet(&mut player.stream, player.key).await.0,
        0x0045
    );

    drop(players);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// Without `allow_solo_tourney`, `!start` is ordinary room chat and starts nothing.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_solo_tournament_start_is_off_by_default(pool: PgPool) {
    let (address, shutdown, task) = start_service(tourney_service(&pool)).await;
    let mut players = join_players(&pool, address, &["NoSoloCup"]).await;
    let player = &mut players[0];
    create_solo_room(player).await;
    send_room_chat(player, b"NNoSoloCup", b"!start").await;
    let opcodes =
        drain_available(&mut player.stream, player.key, Duration::from_millis(1200)).await;
    assert!(!opcodes.contains(&0x0076), "nothing starts: {opcodes:04x?}");

    drop(players);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_tournament_seats_a_bot_for_the_lone_master(pool: PgPool) {
    let (address, shutdown, task) = start_service(tourney_service_with(
        &pool,
        true,
        Some(pangya_game::RetailRewardConfig::default()),
    ))
    .await;
    let mut players = join_players(&pool, address, &["BotCup"]).await;
    let player = &mut players[0];
    create_solo_room(player).await;
    send_room_chat(player, b"NBotCup", b"!bot").await;
    // SuperSS's visual bot (`room::addBotVisual`): one census list of short records, the
    // player and the bot, and no chat echo.
    let frames = receive_frames_until(&mut player.stream, player.key, |frames| {
        frames.iter().any(|(opcode, _)| *opcode == 0x0048)
    })
    .await;
    assert!(
        !frames.iter().any(|(opcode, _)| *opcode == 0x0040),
        "the command is not echoed as chat"
    );
    let census = frames
        .iter()
        .find(|(opcode, _)| *opcode == 0x0048)
        .map(|(_, body)| body.clone())
        .unwrap_or_default();
    assert_eq!(census.len(), 1 + 2 + 1 + 2 * 341 + 1, "two short records");
    assert_eq!(&census[..4], &[0, 0xff, 0xff, 2]);
    let bot = &census[4 + 341..4 + 2 * 341];
    assert_eq!(&bot[4..9], b"\\1Bot", "the bot's nickname");
    // With the bot seated, the client's own Start button (`0x000e`) starts the tournament.
    send_packet(
        &mut player.stream,
        player.key,
        4,
        0x000e,
        &0_u32.to_le_bytes(),
    )
    .await;
    open_tourney_card(player).await;
    let opcodes = receive_opcodes_with(&mut player.stream, player.key, &[0x0076, 0x0052]).await;
    assert!(
        opcodes.contains(&0x0076) && opcodes.contains(&0x0052),
        "the card is introduced: {opcodes:04x?}"
    );

    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}
