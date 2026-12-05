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
