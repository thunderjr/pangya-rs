//! Player sale shop (issue #14) end-to-end tests.

use super::*;

/// One 172-byte shop item: slot, catalog id, inventory id, units, three zero bytes, `u64` unit
/// price, then zeros.
fn shop_item(type_id: u32, inventory_id: u32, quantity: u32, price: u64) -> Vec<u8> {
    let mut item = 0_u32.to_le_bytes().to_vec();
    item.extend_from_slice(&type_id.to_le_bytes());
    item.extend_from_slice(&inventory_id.to_le_bytes());
    item.extend_from_slice(&quantity.to_le_bytes());
    item.extend_from_slice(&[0; 3]);
    item.extend_from_slice(&price.to_le_bytes());
    item.extend_from_slice(&[0; 145]);
    item
}

/// Issue #14: in a lounge a player opens a shop for editing (`0x00E5` to the room), renames it
/// (`0x00E8` to the room) and stocks an owned item (`0x00EB` to the owner); another player
/// browses it (`0x00E6`) and stops (`0x00E7`); the owner reads its visits (`0x00E9`) and
/// earnings (`0x00EA`) and closes it (`0x00E4` to the room), after which it cannot be browsed.
/// Stock the seller does not own is refused. Nothing disconnects.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_sale_shop_opens_stocks_is_browsed_and_closes(pool: PgPool) {
    let catalog = economy_catalog();
    let seller = create_account(&pool, "ShopSeller", 1, 0x1000_0000).await;
    let visitor = create_account(&pool, "ShopVisitor", 1, 0x1000_0000).await;
    let stock_id: i64 = sqlx::query_scalar(
        "INSERT INTO inventory_items (account_id, item_type_id, starter_key, quantity, inventory_class) \
         VALUES ($1, 0x1a000001, 'e2e.shop.stock', 3, 'consumable') RETURNING id",
    )
    .bind(seller.account.id.get())
    .fetch_one(&pool)
    .await
    .expect("stock");
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            catalog,
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 400,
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
        .expect("sale shop service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut host, host_key, _) =
        connect_retail_social_client(&pool, address, seller.account.id, "ShopSeller").await;
    let (mut guest, guest_key, _) =
        connect_retail_social_client(&pool, address, visitor.account.id, "ShopVisitor").await;
    let seller_uid = u32::try_from(seller.account.id.get()).expect("uid");
    let one = 1_u32.to_le_bytes();

    // A lounge (mode 0x02) for ten.
    let mut create = pangya_protocol::PacketWriter::default();
    create.u8(0);
    create.u32_le(30_000);
    create.u32_le(600_000);
    create.u8(10);
    create.u8(0x02);
    create.u8(1);
    create.u8(0);
    create.bytes(&[0; 5]);
    create.pstring(b"Lounge", 64).expect("room name");
    create.pstring(b"", 64).expect("room password");
    send_packet(&mut host, host_key, 3, 0x0008, &create.into_inner()).await;
    let (opcode, joined) = receive_packet(&mut host, host_key).await;
    assert_eq!(opcode, 0x0049);
    let room_number =
        u16::from_le_bytes([joined[2 + 64 + 5 + 17 + 3], joined[2 + 64 + 5 + 17 + 4]]);
    let _ = drain_available(&mut host, host_key, Duration::from_millis(600)).await;
    let mut join = pangya_protocol::PacketWriter::default();
    join.u16_le(room_number);
    join.pstring(b"", 64).expect("join password");
    send_packet(&mut guest, guest_key, 3, 0x0009, &join.into_inner()).await;
    let _ = drain_available(&mut guest, guest_key, Duration::from_millis(600)).await;
    let _ = drain_available(&mut host, host_key, Duration::from_millis(600)).await;

    // Open for editing: both hear it.
    send_packet(&mut host, host_key, 4, 0x0076, &[]).await;
    for (stream, key) in [(&mut host, host_key), (&mut guest, guest_key)] {
        let frames = receive_frames(stream, key, 1).await;
        let (opcode, body) = &frames[0];
        assert_eq!((*opcode, &body[..4]), (0x00e5, &one[..]));
        assert_eq!(&body[body.len() - 4..], &seller_uid.to_le_bytes());
    }
    // Rename: both hear it.
    let mut name = 5_u16.to_le_bytes().to_vec();
    name.extend_from_slice(b"Deals");
    send_packet(&mut host, host_key, 5, 0x0079, &name).await;
    for (stream, key) in [(&mut host, host_key), (&mut guest, guest_key)] {
        let frames = receive_frames(stream, key, 1).await;
        assert_eq!(frames[0].0, 0x00e8);
        assert_eq!(&frames[0].1[4..11], &name[..]);
    }
    let stock_wire = u32::try_from(stock_id).expect("id");
    // Stock it with more than the seller owns: refused with SuperSS's fallback.
    let mut over = 1_u32.to_le_bytes().to_vec();
    over.extend_from_slice(&shop_item(0x1a00_0001, stock_wire, 9, 300));
    send_packet(&mut host, host_key, 6, 0x007c, &over).await;
    assert_eq!(
        receive_packet(&mut host, host_key).await,
        (0x00eb, 5_200_250_u32.to_le_bytes().to_vec())
    );
    let mut stock = 1_u32.to_le_bytes().to_vec();
    stock.extend_from_slice(&shop_item(0x1a00_0001, stock_wire, 2, 300));
    send_packet(&mut host, host_key, 7, 0x007c, &stock).await;
    let (opcode, stocked) = receive_packet(&mut host, host_key).await;
    assert_eq!((opcode, &stocked[..4]), (0x00eb, &one[..]));
    assert_eq!(stocked.len(), 4 + 22 + 4 + 4 + 172);
    assert!(
        drain_frames(&mut guest, guest_key, Duration::from_millis(400))
            .await
            .is_empty(),
        "stocking answers the owner alone"
    );

    // Browse, as the visitor.
    send_packet(&mut guest, guest_key, 4, 0x0077, &seller_uid.to_le_bytes()).await;
    let (opcode, viewed) = receive_packet(&mut guest, guest_key).await;
    assert_eq!((opcode, &viewed[..4]), (0x00e6, &one[..]));
    assert_eq!(&viewed[26..28], &5_u16.to_le_bytes(), "shop name length");
    assert_eq!(viewed.len(), 4 + 22 + 2 + 5 + 4 + 4 + 172);
    send_packet(&mut host, host_key, 8, 0x007a, &[]).await;
    let mut visits = one.to_vec();
    visits.extend_from_slice(&1_u32.to_le_bytes());
    assert_eq!(receive_packet(&mut host, host_key).await, (0x00e9, visits));
    send_packet(&mut guest, guest_key, 5, 0x0078, &seller_uid.to_le_bytes()).await;
    assert_eq!(
        receive_packet(&mut guest, guest_key).await,
        (0x00e7, one.to_vec())
    );
    send_packet(&mut host, host_key, 9, 0x007b, &[]).await;
    let mut earned = one.to_vec();
    earned.extend_from_slice(&0_u64.to_le_bytes());
    assert_eq!(receive_packet(&mut host, host_key).await, (0x00ea, earned));

    // Close: both hear it, and the shop is gone.
    send_packet(&mut host, host_key, 10, 0x0075, &[]).await;
    for (stream, key) in [(&mut host, host_key), (&mut guest, guest_key)] {
        let frames = receive_frames(stream, key, 1).await;
        assert_eq!((frames[0].0, &frames[0].1[..4]), (0x00e4, &one[..]));
    }
    send_packet(&mut guest, guest_key, 6, 0x0077, &seller_uid.to_le_bytes()).await;
    assert_eq!(
        receive_packet(&mut guest, guest_key).await,
        (0x00e6, (5_200_452_u32 & 0xffff).to_le_bytes().to_vec())
    );

    drop(guest);
    drop(host);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}

/// Issue #14: a visitor buys one of two listed units. The buyer pays 300 Pang and gets the item
/// (`0x00EC`, added); the seller gets 285 Pang (300 less SuperSS's 5 percent) and loses the unit
/// (`0x00EC`, removed); both hear the stock change (`0x00ED`). A replayed frame sells nothing
/// twice, a buyer without the Pang is refused, and the earnings count the sale.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_sale_shop_purchase_moves_pang_and_item_once(pool: PgPool) {
    let catalog = economy_catalog();
    let seller = create_account(&pool, "ShopOwner", 1, 0x1000_0000).await;
    let buyer = create_account(&pool, "ShopBuyer", 1, 0x1000_0000).await;
    for (account, pang) in [(&seller, 0_i64), (&buyer, 1_000)] {
        sqlx::query("UPDATE profiles SET pang = $2 WHERE account_id = $1")
            .bind(account.account.id.get())
            .bind(pang)
            .execute(&pool)
            .await
            .expect("pang");
    }
    let stock_id: i64 = sqlx::query_scalar(
        "INSERT INTO inventory_items (account_id, item_type_id, starter_key, quantity, inventory_class) \
         VALUES ($1, 0x1a000001, 'e2e.shop.sale', 3, 'consumable') RETURNING id",
    )
    .bind(seller.account.id.get())
    .fetch_one(&pool)
    .await
    .expect("stock");
    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            catalog,
            GameRuntimeConfig {
                channel_id: 1,
                advertised_channel_ids: vec![1],
                unknown_opcode_policy: UnknownOpcodePolicy::Disconnect,
                limits: GameRuntimeLimits {
                    packets_per_window: 400,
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
        .expect("sale shop service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut host, host_key, _) =
        connect_retail_social_client(&pool, address, seller.account.id, "ShopOwner").await;
    let (mut guest, guest_key, _) =
        connect_retail_social_client(&pool, address, buyer.account.id, "ShopBuyer").await;
    let seller_uid = u32::try_from(seller.account.id.get()).expect("uid");
    let stock_wire = u32::try_from(stock_id).expect("id");
    let balances = |pool: PgPool| async move {
        let pang = |id: i64| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, i64>("SELECT pang FROM profiles WHERE account_id = $1")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .expect("pang")
            }
        };
        let units = |id: i64| {
            let pool = pool.clone();
            async move {
                sqlx::query_scalar::<_, i64>(
                    "SELECT COALESCE(sum(quantity), 0)::bigint FROM inventory_items \
                     WHERE account_id = $1 AND item_type_id = 436207617",
                )
                .bind(id)
                .fetch_one(&pool)
                .await
                .expect("units")
            }
        };
        (
            pang(seller.account.id.get()).await,
            units(seller.account.id.get()).await,
            pang(buyer.account.id.get()).await,
            units(buyer.account.id.get()).await,
        )
    };

    let mut create = pangya_protocol::PacketWriter::default();
    create.u8(0);
    create.u32_le(30_000);
    create.u32_le(600_000);
    create.u8(10);
    create.u8(0x02);
    create.u8(1);
    create.u8(0);
    create.bytes(&[0; 5]);
    create.pstring(b"Market", 64).expect("room name");
    create.pstring(b"", 64).expect("room password");
    send_packet(&mut host, host_key, 3, 0x0008, &create.into_inner()).await;
    let (_, joined) = receive_packet(&mut host, host_key).await;
    let room_number =
        u16::from_le_bytes([joined[2 + 64 + 5 + 17 + 3], joined[2 + 64 + 5 + 17 + 4]]);
    let _ = drain_available(&mut host, host_key, Duration::from_millis(600)).await;
    let mut join = pangya_protocol::PacketWriter::default();
    join.u16_le(room_number);
    join.pstring(b"", 64).expect("join password");
    send_packet(&mut guest, guest_key, 3, 0x0009, &join.into_inner()).await;
    let _ = drain_available(&mut guest, guest_key, Duration::from_millis(600)).await;
    let _ = drain_available(&mut host, host_key, Duration::from_millis(600)).await;
    send_packet(&mut host, host_key, 4, 0x0076, &[]).await;
    let mut stock = 1_u32.to_le_bytes().to_vec();
    stock.extend_from_slice(&shop_item(0x1a00_0001, stock_wire, 2, 300));
    send_packet(&mut host, host_key, 5, 0x007c, &stock).await;
    let _ = drain_available(&mut host, host_key, Duration::from_millis(700)).await;
    let _ = drain_available(&mut guest, guest_key, Duration::from_millis(700)).await;
    send_packet(&mut guest, guest_key, 4, 0x0077, &seller_uid.to_le_bytes()).await;
    assert_eq!(receive_packet(&mut guest, guest_key).await.0, 0x00e6);

    let mut buy = seller_uid.to_le_bytes().to_vec();
    buy.extend_from_slice(&shop_item(0x1a00_0001, stock_wire, 1, 300));
    send_packet(&mut guest, guest_key, 5, 0x007d, &buy).await;
    let guest_frames = receive_frames_with(&mut guest, guest_key, &[0x00ec, 0x00ed]).await;
    let host_frames = receive_frames_with(&mut host, host_key, &[0x00ec, 0x00ed]).await;
    let bought = guest_frames
        .iter()
        .find(|(opcode, _)| *opcode == 0x00ec)
        .expect("buyer's 0x00EC");
    assert_eq!((&bought.1[..4], bought.1[4]), (&1_u32.to_le_bytes()[..], 0));
    assert_eq!(&bought.1[5..13], &700_u64.to_le_bytes(), "buyer's balance");
    let paid = host_frames
        .iter()
        .find(|(opcode, _)| *opcode == 0x00ec)
        .expect("seller's 0x00EC");
    assert_eq!(paid.1[4], 1, "removed");
    assert_eq!(&paid.1[5..13], &285_u64.to_le_bytes(), "seller's credit");
    for frames in [&guest_frames, &host_frames] {
        let sold = frames
            .iter()
            .find(|(opcode, _)| *opcode == 0x00ed)
            .expect("0x00ED");
        assert_eq!(
            &sold.1[sold.1.len() - 4..],
            &1_u32.to_le_bytes(),
            "still open"
        );
    }
    assert_eq!(balances(pool.clone()).await, (285, 2, 700, 1));

    // The same frame again: the buyer hears it again, nothing moves twice.
    send_packet(&mut guest, guest_key, 5, 0x007d, &buy).await;
    let again = receive_frames_with(&mut guest, guest_key, &[0x00ec]).await;
    assert_eq!(
        again.iter().filter(|(opcode, _)| *opcode == 0x00ec).count(),
        1
    );
    assert_eq!(balances(pool.clone()).await, (285, 2, 700, 1));
    let _ = drain_frames(&mut host, host_key, Duration::from_millis(300)).await;

    // Without the Pang: refused with SuperSS's fallback, the unit stays listed.
    sqlx::query("UPDATE profiles SET pang = 10 WHERE account_id = $1")
        .bind(buyer.account.id.get())
        .execute(&pool)
        .await
        .expect("pang");
    send_packet(&mut guest, guest_key, 6, 0x007d, &buy).await;
    assert_eq!(
        receive_packet(&mut guest, guest_key).await,
        (0x00ec, 5_200_550_u32.to_le_bytes().to_vec())
    );
    send_packet(&mut host, host_key, 6, 0x007b, &[]).await;
    let mut earned = 1_u32.to_le_bytes().to_vec();
    earned.extend_from_slice(&285_u64.to_le_bytes());
    assert_eq!(receive_packet(&mut host, host_key).await, (0x00ea, earned));

    drop(guest);
    drop(host);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}
