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
                retail_rewards: None,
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
    // Every member begins its own card: each one is introduced to the course.
    for player in players.iter_mut() {
        let opcodes =
            drain_available(&mut player.stream, player.key, Duration::from_millis(1500)).await;
        assert!(
            opcodes.contains(&0x0076) && opcodes.contains(&0x0052),
            "card {} introduced: {opcodes:04x?}",
            player.id
        );
    }
    for player in players.iter_mut() {
        send_packet(&mut player.stream, player.key, 5, 0x0011, &[]).await;
        let intro =
            drain_available(&mut player.stream, player.key, Duration::from_millis(1200)).await;
        assert_eq!(
            intro,
            [0x009e, 0x005b, 0x0053, 0x0115, 0x0115, 0x0115],
            "each card's own hole intro"
        );
    }
}

/// Plays the one hole in one shot and returns what the shooter was sent.
async fn play_hole(player: &mut Player) -> Vec<u16> {
    let mut shot = vec![0, 0];
    shot.extend_from_slice(&[1; 77]);
    send_packet(&mut player.stream, player.key, 6, 0x0012, &shot).await;
    assert_eq!(
        receive_packet(&mut player.stream, player.key).await.0,
        0x0055
    );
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
    send_packet(&mut player.stream, player.key, 9, 0x001c, &[]).await;
    assert_eq!(
        receive_packet(&mut player.stream, player.key).await.0,
        0x00cc
    );
    assert_eq!(
        receive_packet(&mut player.stream, player.key).await.0,
        0x0063
    );
    send_packet(&mut player.stream, player.key, 10, 0x0031, &[]).await;
    drain_available(&mut player.stream, player.key, Duration::from_millis(1500)).await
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
    let host_frames = play_hole(&mut players[0]).await;
    assert_eq!(
        host_frames,
        [0x0132, 0x0065, 0x006d, 0x0040, 0x006c],
        "the host's card is settled and announced, and it waits for the field"
    );
    let host_id = players[0].id;
    let guest = &mut players[1];
    let seen = drain_frames(&mut guest.stream, guest.key, Duration::from_millis(1200)).await;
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
    let guest_frames = play_hole(&mut players[1]).await;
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
    let seen = drain_frames(&mut host.stream, host.key, Duration::from_millis(1200)).await;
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
    let left = drain_available(&mut leaver.stream, leaver.key, Duration::from_millis(1200)).await;
    assert_eq!(
        left.first(),
        Some(&0x004c),
        "the leaver returns to the lobby: {left:04x?}"
    );

    let stays = &mut players[0];
    let told = drain_frames(&mut stays.stream, stays.key, Duration::from_millis(1200)).await;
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

    let frames = play_hole(&mut players[0]).await;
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

/// A Grand Prix service on [`grand_prix_catalog`] whose clock reads `seconds` into the day.
fn scheduled_grand_prix_service(
    pool: &PgPool,
    seconds: u64,
    schedule: pangya_game::GrandPrixSchedule,
) -> Arc<GameService<PgRepository>> {
    let catalog = grand_prix_catalog();
    let course = catalog
        .declared_course_plan(CourseId::new(0x2800_0007).expect("course"), 1, 0, 3)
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
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("Grand Prix service")
        .with_clock(FixedGameClock(
            SystemTime::UNIX_EPOCH + Duration::from_secs(86_400 * 20 + seconds),
        ))
        .with_grand_prix_schedule(schedule),
    )
}

async fn give_grand_prix_tickets(pool: &PgPool, account: AccountId) {
    sqlx::query(
        "INSERT INTO inventory_items \
         (account_id, item_type_id, starter_key, quantity, inventory_class) \
         VALUES ($1, $2, 'e2e.gp.ticket', 2, 'consumable')",
    )
    .bind(account.get())
    .bind(i64::from(GP_TICKET))
    .execute(pool)
    .await
    .expect("tickets");
}

fn le_words(values: &[u32]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|value| value.to_le_bytes())
        .collect()
}

/// Issue #16: a scheduled Grand Prix takes entrants only from its open time to its start
/// (`0x0253 {0x0670000C}`) and only while its event type is on (`0x0253 {0x0670000B}`)
/// (`channel.cpp:4378-4395`, `:4460-4465`).
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_scheduled_grand_prix_admits_only_inside_its_window(pool: PgPool) {
    for (seconds, schedule, refusal) in [
        // 09:59, a minute before it opens.
        (
            9 * 3_600 + 59 * 60,
            pangya_game::GrandPrixSchedule::default(),
            0x0670_000c,
        ),
        // 10:11, a minute after it started.
        (
            10 * 3_600 + 11 * 60,
            pangya_game::GrandPrixSchedule::default(),
            0x0670_000c,
        ),
        // 10:05 with event type 1 off.
        (
            10 * 3_600 + 5 * 60,
            pangya_game::GrandPrixSchedule {
                event_types: 0,
                utc_offset_minutes: 0,
            },
            0x0670_000b,
        ),
        // 07:05 UTC is 10:05 three hours east.
        (
            7 * 3_600 + 5 * 60,
            pangya_game::GrandPrixSchedule {
                event_types: 1,
                utc_offset_minutes: 180,
            },
            0,
        ),
    ] {
        let service = scheduled_grand_prix_service(&pool, seconds, schedule);
        let (address, shutdown, task) = start_service(service).await;
        let name = format!("GpW{seconds}");
        let mut players = join_players(&pool, address, &[name.as_str()]).await;
        let player = &mut players[0];
        give_grand_prix_tickets(&pool, player.account).await;
        send_packet(
            &mut player.stream,
            player.key,
            3,
            0x0179,
            &GP_SCHEDULED.to_le_bytes(),
        )
        .await;
        let (opcode, body) = receive_packet(&mut player.stream, player.key).await;
        if refusal == 0 {
            assert_eq!(opcode, 0x0049, "admitted inside the window");
        } else {
            assert_eq!((opcode, body), (0x0253, le_words(&[refusal])));
        }
        drop(players);
        shutdown.cancel();
        assert!(task.await.expect("join").is_ok());
    }
}

/// Issue #16: a scheduled Grand Prix seats every entrant in one 30-seat room, counts down to
/// its start (`0x0040` subtype 11) and starts on its own, with no Start pressed: each player's
/// card spends its ticket, the shared AI field is the same for both, and once both have
/// finished each is ranked among the golfers and the other player and paid its place
/// (`0x0258`, `0x0216`, `0x025A`) (`room_grand_prix.cpp:35-745`, `grand_prix.cpp:1548-1583`).
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_scheduled_grand_prix_starts_on_its_clock_and_ranks_its_players(pool: PgPool) {
    // 10:09:57, three seconds before the start.
    let service = scheduled_grand_prix_service(
        &pool,
        10 * 3_600 + 9 * 60 + 57,
        pangya_game::GrandPrixSchedule::default(),
    );
    let (address, shutdown, task) = start_service(service).await;
    let mut players = join_players(&pool, address, &["GpEarly", "GpLate"]).await;
    for player in &players {
        give_grand_prix_tickets(&pool, player.account).await;
    }

    // The first entrant opens the event's room and hears the time left at once.
    let first = &mut players[0];
    send_packet(
        &mut first.stream,
        first.key,
        3,
        0x0179,
        &GP_SCHEDULED.to_le_bytes(),
    )
    .await;
    let (opcode, room) = receive_packet(&mut first.stream, first.key).await;
    assert_eq!(opcode, 0x0049, "Grand Prix room opened");
    assert_eq!(
        room[room.len() - 16..],
        le_words(&[1, GP_SCHEDULED, GP_SCHEDULED, 0]),
        "the room carries its event"
    );
    let opened = drain_frames(&mut first.stream, first.key, Duration::from_millis(400)).await;
    assert_eq!(opened[0].0, 0x0048, "census");
    assert_eq!(
        opened[1],
        (
            0x0040,
            [&[11_u8, 0, 0, 0, 0][..], &3_u32.to_le_bytes()].concat()
        ),
        "three seconds to the start"
    );

    // The second joins the same room rather than opening another.
    let second = &mut players[1];
    send_packet(
        &mut second.stream,
        second.key,
        3,
        0x0179,
        &GP_SCHEDULED.to_le_bytes(),
    )
    .await;
    let (opcode, _) = receive_packet(&mut second.stream, second.key).await;
    assert_eq!(opcode, 0x0049, "joined the event's room");

    // Nobody presses Start: the clock does. Each card spends its ticket and is told the field.
    let mut fields = Vec::new();
    for player in &mut players {
        let mut frames = drain_frames_until_seen(
            &mut player.stream,
            player.key,
            Duration::from_secs(6),
            |seen| seen.iter().any(|(opcode, _)| *opcode == 0x0052),
        )
        .await;
        frames
            .extend(drain_frames(&mut player.stream, player.key, Duration::from_millis(400)).await);
        let opcodes: Vec<u16> = frames.iter().map(|(opcode, _)| *opcode).collect();
        assert!(
            opcodes.contains(&0x0216) && opcodes.contains(&0x0052),
            "card {} started: {opcodes:04x?}",
            player.id
        );
        let (_, field) = frames
            .iter()
            .find(|(opcode, _)| *opcode == 0x0256)
            .expect("AI field");
        fields.push(field.clone());
    }
    assert_eq!(fields[0], fields[1], "one field for the room");
    // The Grand Prix lobby now lists the event's room as playing: the record's "waiting" byte,
    // after the count, kind, marker and 64-byte name and the public flag, is clear.
    let mut watchers = join_players(&pool, address, &["GpWatch"]).await;
    let watcher = &mut watchers[0];
    send_packet(&mut watcher.stream, watcher.key, 3, 0x0176, &[]).await;
    let (opcode, rooms) = receive_packet(&mut watcher.stream, watcher.key).await;
    assert_eq!(opcode, 0x0047);
    assert_eq!((rooms[0], rooms[4 + 64 + 1]), (1, 0), "one room, in game");
    drop(watchers);
    for player in &players {
        let tickets: i64 = sqlx::query_scalar(
            "SELECT quantity FROM inventory_items WHERE account_id = $1 AND item_type_id = $2",
        )
        .bind(player.account.get())
        .bind(i64::from(GP_TICKET))
        .fetch_one(&pool)
        .await
        .expect("tickets");
        assert_eq!(tickets, 1, "one ticket spent");
    }
    for player in &mut players {
        send_packet(&mut player.stream, player.key, 5, 0x0011, &[]).await;
        let intro =
            drain_available(&mut player.stream, player.key, Duration::from_millis(1200)).await;
        assert!(intro.contains(&0x0053), "hole introduced: {intro:04x?}");
    }

    // Both play the hole; the results come once the second has finished.
    let _ = play_hole(&mut players[0]).await;
    let late = &mut players[1];
    let _ = drain_available(&mut late.stream, late.key, Duration::from_millis(600)).await;
    let last = play_hole(&mut players[1]).await;
    let early = &mut players[0];
    let first_results =
        drain_available(&mut early.stream, early.key, Duration::from_millis(1500)).await;
    for frames in [&first_results, &last] {
        let finish: Vec<u16> = frames
            .iter()
            .copied()
            .filter(|opcode| matches!(opcode, 0x0079 | 0x0258 | 0x025a))
            .collect();
        assert_eq!(finish, [0x0079, 0x0258, 0x025a], "{frames:04x?}");
    }
    let clears: Vec<(i64, i32)> = sqlx::query_as(
        "SELECT account_id, best_position FROM grand_prix_clears WHERE event_link = $1 \
         ORDER BY best_position",
    )
    .bind(i64::from(GP_SCHEDULED))
    .fetch_all(&pool)
    .await
    .expect("clears");
    assert_eq!(clears.len(), 2, "both players' places recorded");
    assert_ne!(clears[0].1, clears[1].1, "two players never share a place");

    drop(players);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}
