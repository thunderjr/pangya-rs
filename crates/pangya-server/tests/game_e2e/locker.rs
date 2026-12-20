//! Locker (issue #6) end-to-end tests, kept out of the shared file so parallel work on other
//! issues does not collide at its end.

use super::*;

/// A `u16`-length string, as the locker's password fields are sent.
fn locker_string(text: &[u8]) -> Vec<u8> {
    let mut bytes = u16::try_from(text.len())
        .expect("len")
        .to_le_bytes()
        .to_vec();
    bytes.extend_from_slice(text);
    bytes
}

/// A locker Pang move body: direction then amount.
fn locker_pang_move(direction: u8, amount: u64) -> Vec<u8> {
    let mut body = vec![direction];
    body.extend_from_slice(&amount.to_le_bytes());
    body
}

/// Issue #6: the locker reports whether a password is set (`0x0170` 2/76); a password is
/// created once (`0x00D0` → `0x0176`) and unlocks this connection; Pang moves need the unlock,
/// commit with the wallet in one step and answer `0x0171`, `0x00C8`, `0x0172`; a replayed frame
/// moves nothing twice; the wrong password, too little Pang and an unknown direction get
/// SuperSS's codes; the password and entry mode change only with the right password. Nothing
/// disconnects.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_locker_password_lifecycle_and_pang_moves(pool: PgPool) {
    let owner = create_account(&pool, "LockerPlayer", 0, 0x1000_0000).await;
    let account = owner.account.id;
    sqlx::query("UPDATE profiles SET pang = 1000 WHERE account_id = $1")
        .bind(account.get())
        .execute(&pool)
        .await
        .expect("pang");
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            papel_catalog(),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("locker service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut stream, key, _) =
        connect_retail_with_roster(&pool, address, account, "LockerPlayer").await;
    let status = |code: u32| code.to_le_bytes().to_vec();
    let balances = |pool: PgPool| async move {
        let pang: i64 = sqlx::query_scalar("SELECT pang FROM profiles WHERE account_id = $1")
            .bind(account.get())
            .fetch_one(&pool)
            .await
            .expect("wallet");
        let locker: Option<i64> =
            sqlx::query_scalar("SELECT pang FROM lockers WHERE account_id = $1")
                .bind(account.get())
                .fetch_optional(&pool)
                .await
                .expect("locker");
        (pang, locker.unwrap_or(0))
    };

    send_packet(&mut stream, key, 3, 0x00d3, &[]).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0170, vec![0, 0, 0, 0, 2, 0, 0, 0])
    );
    // Locked: nothing moves.
    send_packet(&mut stream, key, 4, 0x00d4, &locker_pang_move(1, 300)).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0171, status(5_100_350))
    );

    send_packet(&mut stream, key, 5, 0x00d0, &locker_string(b"")).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0176, status(0xd245))
    );
    send_packet(&mut stream, key, 6, 0x00d0, &locker_string(b"12345")).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0176, status(0xd246))
    );
    send_packet(&mut stream, key, 7, 0x00d0, &locker_string(b"1234")).await;
    assert_eq!(receive_packet(&mut stream, key).await, (0x0176, status(0)));
    let stored: Vec<u8> =
        sqlx::query_scalar("SELECT password_hash FROM lockers WHERE account_id = $1")
            .bind(account.get())
            .fetch_one(&pool)
            .await
            .expect("hash");
    assert_eq!(stored.len(), 32, "stored hashed, not as typed");
    // A second create cannot overwrite it.
    send_packet(&mut stream, key, 8, 0x00d0, &locker_string(b"9999")).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0176, status(5_100_100))
    );
    send_packet(&mut stream, key, 9, 0x00d3, &[]).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0170, vec![0, 0, 0, 0, 76, 0, 0, 0])
    );

    // Deposit 300, then the same frame again: the same answer, nothing moved twice.
    let mut wallet = 700_u64.to_le_bytes().to_vec();
    wallet.extend_from_slice(&300_u64.to_le_bytes());
    for _ in 0..2 {
        send_packet(&mut stream, key, 10, 0x00d4, &locker_pang_move(1, 300)).await;
        assert_eq!(receive_packet(&mut stream, key).await, (0x0171, status(0)));
        assert_eq!(
            receive_packet(&mut stream, key).await,
            (0x00c8, wallet.clone())
        );
        assert_eq!(
            receive_packet(&mut stream, key).await,
            (0x0172, 300_u64.to_le_bytes().to_vec())
        );
        assert_eq!(balances(pool.clone()).await, (700, 300));
    }

    send_packet(&mut stream, key, 11, 0x00d4, &locker_pang_move(1, 5_000)).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0171, status(0xd340))
    );
    send_packet(&mut stream, key, 12, 0x00d4, &locker_pang_move(0, 400)).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0171, status(0xd341))
    );
    send_packet(&mut stream, key, 13, 0x00d4, &locker_pang_move(2, 1)).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0171, status(0xd33f))
    );
    send_packet(&mut stream, key, 14, 0x00d4, &locker_pang_move(0, 100)).await;
    assert_eq!(receive_packet(&mut stream, key).await, (0x0171, status(0)));
    assert_eq!(receive_packet(&mut stream, key).await.0, 0x00c8);
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0172, 200_u64.to_le_bytes().to_vec())
    );
    assert_eq!(balances(pool.clone()).await, (800, 200));
    send_packet(&mut stream, key, 15, 0x00d5, &[]).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x0172, 200_u64.to_le_bytes().to_vec())
    );
    let mut page = 0_u32.to_le_bytes().to_vec();
    page.extend_from_slice(&1_u16.to_le_bytes());
    send_packet(&mut stream, key, 16, 0x00cd, &page).await;
    assert_eq!(receive_packet(&mut stream, key).await, (0x016d, vec![0; 5]));

    // Unlock, change and entry mode all need the right password.
    send_packet(&mut stream, key, 17, 0x00cc, &locker_string(b"0000")).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x016c, status(0x75))
    );
    send_packet(&mut stream, key, 18, 0x00cc, &locker_string(b"1234")).await;
    assert_eq!(receive_packet(&mut stream, key).await, (0x016c, status(0)));
    let mut change = locker_string(b"0000");
    change.extend_from_slice(&locker_string(b"4321"));
    send_packet(&mut stream, key, 19, 0x00d1, &change).await;
    assert_eq!(receive_packet(&mut stream, key).await, (0x0174, status(1)));
    let mut change = locker_string(b"1234");
    change.extend_from_slice(&locker_string(b"4321"));
    send_packet(&mut stream, key, 20, 0x00d1, &change).await;
    assert_eq!(receive_packet(&mut stream, key).await, (0x0174, status(0)));
    let mut mode = vec![1_u8];
    mode.extend_from_slice(&locker_string(b"1234"));
    send_packet(&mut stream, key, 21, 0x00d2, &mode).await;
    assert_eq!(receive_packet(&mut stream, key).await, (0x0173, status(1)));
    let mut mode = vec![1_u8];
    mode.extend_from_slice(&locker_string(b"4321"));
    send_packet(&mut stream, key, 22, 0x00d2, &mode).await;
    assert_eq!(receive_packet(&mut stream, key).await, (0x0173, status(0)));
    let entry_mode: i16 =
        sqlx::query_scalar("SELECT entry_mode FROM lockers WHERE account_id = $1")
            .bind(account.get())
            .fetch_one(&pool)
            .await
            .expect("mode");
    assert_eq!(entry_mode, 1);

    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// One `u8`-counted locker item list, as `0x00CE`/`0x00CF` send it: locker index, catalog id,
/// inventory id, quantity, then 156 zero bytes.
fn locker_items_body(items: &[(u64, u32, u32)]) -> Vec<u8> {
    let mut body = vec![u8::try_from(items.len()).expect("count")];
    for (index, type_id, inventory_id) in items {
        body.extend_from_slice(&index.to_le_bytes());
        body.extend_from_slice(&type_id.to_le_bytes());
        body.extend_from_slice(&inventory_id.to_le_bytes());
        body.extend_from_slice(&1_u32.to_le_bytes());
        body.extend_from_slice(&[0; 156]);
    }
    body
}

/// Issue #6: once unlocked, a character part goes into the locker (`0x0139`, `0x00EC` stored,
/// `0x016E`) and leaves the inventory; it lists on its page (`0x016D`); it comes back under the
/// same inventory id (`0x00EC` returned, `0x016F`). Worn parts, other kinds, items not owned
/// and items not stored get SuperSS's codes, and a replayed frame moves nothing twice.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_locker_items_move_in_and_out_once(pool: PgPool) {
    let owner = create_account(&pool, "LockerItems", 0, 0x1000_0000).await;
    let account = owner.account.id;
    let part = |pool: PgPool, key: &'static str| async move {
        sqlx::query_scalar::<_, i64>(
            "INSERT INTO inventory_items (account_id, item_type_id, starter_key, quantity, inventory_class) \
             VALUES ($1, $2, $3, 1, 'character_part') RETURNING id",
        )
        .bind(account.get())
        .bind(i64::from(STAT_PART))
        .bind(key)
        .fetch_one(&pool)
        .await
        .expect("part")
    };
    let loose = part(pool.clone(), "e2e.locker.loose").await;
    let worn = part(pool.clone(), "e2e.locker.worn").await;
    sqlx::query(
        "INSERT INTO character_part_slots (account_id, character_id, slot_index, inventory_item_id, item_type_id) \
         VALUES ($1, $2, 0, $3, $4)",
    )
    .bind(account.get())
    .bind(owner.character.id.get())
    .bind(worn)
    .bind(i64::from(STAT_PART))
    .execute(&pool)
    .await
    .expect("worn part");
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            character_stat_catalog("locker"),
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 200,
                    ..GameRuntimeLimits::default()
                },
                solo_practice: None,
                stroke_two: None,
                economy: Some(default_economy()),
                login_bonus: None,
                retail_bootstrap: true,
                retail_rewards: None,
                allow_solo_tourney: false,
                client_utc_offset_minutes: 0,
            },
            Arc::new(M2Metrics::default()),
        )
        .expect("locker service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut stream, key, _) =
        connect_retail_with_roster(&pool, address, account, "LockerItems").await;
    let status = |code: u32| code.to_le_bytes().to_vec();
    let word =
        |body: &[u8], at: usize| u32::from_le_bytes(body[at..at + 4].try_into().expect("u32"));
    let in_inventory = |pool: PgPool, id: i64| async move {
        sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM inventory_items WHERE id = $1)")
            .bind(id)
            .fetch_one(&pool)
            .await
            .expect("inventory")
    };
    let page_one = {
        let mut page = 0_u32.to_le_bytes().to_vec();
        page.extend_from_slice(&1_u16.to_le_bytes());
        page
    };
    let loose_wire = u32::try_from(loose).expect("id");

    // Locked: refused with SuperSS's fallback.
    send_packet(
        &mut stream,
        key,
        3,
        0x00ce,
        &locker_items_body(&[(0, STAT_PART, loose_wire)]),
    )
    .await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x016e, status(5_100_400))
    );
    send_packet(&mut stream, key, 4, 0x00d0, &locker_string(b"1234")).await;
    assert_eq!(receive_packet(&mut stream, key).await, (0x0176, status(0)));
    send_packet(&mut stream, key, 5, 0x00cd, &page_one).await;
    assert_eq!(receive_packet(&mut stream, key).await, (0x016d, vec![0; 5]));

    let worn_wire = u32::try_from(worn).expect("id");
    send_packet(
        &mut stream,
        key,
        6,
        0x00ce,
        &locker_items_body(&[(0, STAT_PART, worn_wire)]),
    )
    .await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x016e, status(0xd372))
    );
    send_packet(
        &mut stream,
        key,
        7,
        0x00ce,
        &locker_items_body(&[(0, 0x1800_0000, 1)]),
    )
    .await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x016e, status(109))
    );

    // Store the loose part, then replay the frame.
    let deposit = locker_items_body(&[(0, STAT_PART, loose_wire)]);
    for _ in 0..2 {
        send_packet(&mut stream, key, 8, 0x00ce, &deposit).await;
        assert_eq!(receive_packet(&mut stream, key).await, (0x0139, vec![0, 0]));
        let (opcode, change) = receive_packet(&mut stream, key).await;
        assert_eq!(
            (opcode, change.len(), word(&change, 0), change[4]),
            (0x00ec, 17 + 168, 1, 1)
        );
        let (opcode, stored) = receive_packet(&mut stream, key).await;
        assert_eq!((opcode, stored.len(), word(&stored, 0)), (0x016e, 180, 0));
        assert_eq!(
            (word(&stored, 12), word(&stored, 16)),
            (STAT_PART, loose_wire)
        );
        assert!(!in_inventory(pool.clone(), loose).await);
    }
    send_packet(&mut stream, key, 9, 0x00ce, &deposit).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x016e, status(0xd373))
    );

    send_packet(&mut stream, key, 10, 0x00cd, &page_one).await;
    let (opcode, page) = receive_packet(&mut stream, key).await;
    assert_eq!((opcode, page.len()), (0x016d, 5 + 176));
    assert_eq!(
        (&page[..5], word(&page, 13), word(&page, 17)),
        (&[1, 0, 1, 0, 1][..], STAT_PART, loose_wire)
    );
    let index = u64::from_le_bytes(page[5..13].try_into().expect("index"));

    // Take it out: the same inventory id comes back.
    let withdraw = locker_items_body(&[(index, STAT_PART, loose_wire)]);
    send_packet(&mut stream, key, 11, 0x00cf, &withdraw).await;
    let (opcode, change) = receive_packet(&mut stream, key).await;
    assert_eq!(
        (opcode, change.len(), word(&change, 0), change[4]),
        (0x00ec, 17 + 168 + 1 + 196, 1, 0)
    );
    assert_eq!(word(&change, 17 + 168 + 1), loose_wire, "inventory row id");
    let (opcode, taken) = receive_packet(&mut stream, key).await;
    assert_eq!((opcode, taken.len(), word(&taken, 0)), (0x016f, 180, 0));
    assert!(in_inventory(pool.clone(), loose).await);
    send_packet(&mut stream, key, 12, 0x00cf, &withdraw).await;
    assert_eq!(
        receive_packet(&mut stream, key).await,
        (0x016f, status(0xd3a3))
    );
    send_packet(&mut stream, key, 13, 0x00cd, &page_one).await;
    assert_eq!(receive_packet(&mut stream, key).await, (0x016d, vec![0; 5]));

    drop(stream);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}
