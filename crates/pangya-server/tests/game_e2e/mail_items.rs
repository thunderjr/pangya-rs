//! Mail letters with item attachments (issue #69) end-to-end tests.

use super::*;

const MAILABLE: u32 = 0x1800_0000;
const NOT_MAILABLE: u32 = 0x1800_0001;
/// SuperSS's `0x0213` refusal (`GAME/channel.cpp:13944-13958`).
const LETTER_REFUSED: u32 = 0x0550_0300;

/// A client-schema catalog with one consumable the client marks mailable (shop flag
/// `0x22`: listed and `can_send_mail_and_personal_shop`) and one it does not (`0x20`).
fn mail_catalog() -> Catalog {
    let base = std::env::temp_dir().join(format!("pangya-e2e-mail-items-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).expect("temp");
    let record = |type_id: u32, size: usize| {
        let mut record = vec![0_u8; size];
        record[0..4].copy_from_slice(&1_u32.to_le_bytes());
        record[4..8].copy_from_slice(&type_id.to_le_bytes());
        record
    };
    let mut manifest = String::from("manifest_version = 3\n\n");
    manifest += &stat_client_table(
        &base,
        "character.bin",
        "character",
        16,
        &[record(0x0400_0000, 16)],
    );
    manifest += &stat_client_table(
        &base,
        "club_set.bin",
        "club_set",
        16,
        &[record(0x1000_0000, 16)],
    );
    manifest += &stat_client_table(&base, "ball.bin", "ball", 16, &[record(0x1400_0000, 16)]);
    let consumable = |type_id: u32, flag: u8| {
        let mut row = record(type_id, 208);
        row[pangya_data::CLIENT_PRICE_OFFSET..pangya_data::CLIENT_PRICE_OFFSET + 4]
            .copy_from_slice(&100_u32.to_le_bytes());
        row[pangya_data::CLIENT_SHOP_FLAG_OFFSET] = flag;
        row
    };
    manifest += &stat_client_table(
        &base,
        "item.bin",
        "consumable",
        208,
        &[
            consumable(
                MAILABLE,
                pangya_data::CLIENT_SHOP_LISTED_BIT | pangya_data::CLIENT_SHOP_MAILABLE_BIT,
            ),
            consumable(NOT_MAILABLE, pangya_data::CLIENT_SHOP_LISTED_BIT),
        ],
    );
    std::fs::write(base.join("manifest.toml"), manifest).expect("manifest");
    let catalog =
        Catalog::load(&base, std::path::Path::new("manifest.toml")).expect("mail catalog");
    std::fs::remove_dir_all(&base).expect("cleanup");
    catalog
}

/// A `0x0145` letter carrying `items` as (inventory id, type id, units).
fn letter(sender: u32, recipient: u32, pang_cost: u64, items: &[(u32, u32, u32)]) -> Vec<u8> {
    let mut letter = pangya_protocol::PacketWriter::default();
    letter.u32_le(sender);
    letter.u32_le(recipient);
    letter.pstring(b"NItemFriend", 64).expect("name");
    letter.u16_le(0);
    letter.pstring(b"take this", 512).expect("body");
    letter.u64_le(pang_cost);
    letter.u8(u8::try_from(items.len()).expect("count"));
    for &(inventory_id, type_id, quantity) in items {
        letter.u32_le(inventory_id);
        letter.u32_le(type_id);
        letter.u8(0);
        letter.u32_le(quantity);
        letter.bytes(&[0; 55 - 13]);
    }
    letter.into_inner()
}

async fn stack(pool: &PgPool, id: i64) -> Option<i64> {
    sqlx::query_scalar("SELECT quantity::bigint FROM inventory_items WHERE id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await
        .expect("stack")
}

/// Issue #69: a letter attaching two units of a mailable consumable costs 600 Pang; the sender
/// sees the `0x0216` delta, `0x00c8 {400, 600}` and `0x0213 {0}`, the stack loses two units, and
/// the recipient claims them. Items the client does not mark mailable, a cost that does not
/// match, and more units than the sender owns are refused with `0x0213` and change nothing.
#[sqlx::test(migrator = "MIGRATOR")]
async fn game_retail_letter_attaches_owned_mailable_items(pool: PgPool) {
    let sender = create_account(&pool, "ItemSender", 0, 0x1000_0000).await;
    let friend = create_account(&pool, "ItemFriend", 0, 0x1000_0000).await;
    sqlx::query("UPDATE profiles SET pang = 1000 WHERE account_id = $1")
        .bind(sender.account.id.get())
        .execute(&pool)
        .await
        .expect("fund");
    let owned = |type_id: u32, key: &'static str| {
        let pool = pool.clone();
        let account = sender.account.id.get();
        async move {
            sqlx::query_scalar::<_, i64>(
                "INSERT INTO inventory_items \
                 (account_id, item_type_id, starter_key, quantity, inventory_class) \
                 VALUES ($1, $2, $3, 5, 'consumable') RETURNING id",
            )
            .bind(account)
            .bind(i64::from(type_id))
            .bind(key)
            .fetch_one(&pool)
            .await
            .expect("stack")
        }
    };
    let mailable = owned(MAILABLE, "e2e.mail.mailable").await;
    let blocked = owned(NOT_MAILABLE, "e2e.mail.blocked").await;
    let sender_uid = u32::try_from(sender.account.id.get()).expect("sender uid");
    let friend_uid = u32::try_from(friend.account.id.get()).expect("friend uid");
    let mailable_slot = u32::try_from(mailable).expect("slot");
    let blocked_slot = u32::try_from(blocked).expect("slot");

    let service = Arc::new(
        GameService::new(
            Arc::new(PgRepository::new(pool.clone())),
            mail_catalog(),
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
        .expect("mail service"),
    );
    let (address, shutdown, task) = start_service(service).await;
    let (mut from, from_key, _) =
        connect_retail_social_client(&pool, address, sender.account.id, "ItemSender").await;
    let (mut to, to_key, _) =
        connect_retail_social_client(&pool, address, friend.account.id, "ItemFriend").await;
    let refused = (0x0213, LETTER_REFUSED.to_le_bytes().to_vec());

    // Not mailable, a cost without the item fee, and more units than owned: all refused.
    let mut sequence = 2;
    for body in [
        letter(
            sender_uid,
            friend_uid,
            600,
            &[(blocked_slot, NOT_MAILABLE, 1)],
        ),
        letter(sender_uid, friend_uid, 100, &[(mailable_slot, MAILABLE, 1)]),
        letter(sender_uid, friend_uid, 600, &[(mailable_slot, MAILABLE, 9)]),
    ] {
        send_packet(&mut from, from_key, sequence, 0x0145, &body).await;
        sequence += 1;
        assert_eq!(receive_packet(&mut from, from_key).await, refused);
    }
    assert_eq!(stack(&pool, mailable).await, Some(5));
    assert_eq!(stack(&pool, blocked).await, Some(5));

    // Two units of the mailable stack.
    let body = letter(sender_uid, friend_uid, 600, &[(mailable_slot, MAILABLE, 2)]);
    send_packet(&mut from, from_key, sequence, 0x0145, &body).await;
    let (opcode, delta) = receive_packet(&mut from, from_key).await;
    assert_eq!(opcode, 0x0216);
    assert_eq!(&delta[4..8], &1_u32.to_le_bytes(), "one delta row");
    assert_eq!(&delta[9..13], &MAILABLE.to_le_bytes());
    assert_eq!(&delta[13..17], &mailable_slot.to_le_bytes());
    let mut spent = 400_u64.to_le_bytes().to_vec();
    spent.extend_from_slice(&600_u64.to_le_bytes());
    assert_eq!(receive_packet(&mut from, from_key).await, (0x00c8, spent));
    assert_eq!(
        receive_packet(&mut from, from_key).await,
        (0x0213, vec![0; 4])
    );
    assert_eq!(stack(&pool, mailable).await, Some(3));

    // The recipient is pushed the mail and claims the two units.
    let (opcode, unread) = receive_packet(&mut to, to_key).await;
    assert_eq!(opcode, 0x0210);
    let mail_id = i32::from_le_bytes(unread[8..12].try_into().expect("mail id"));
    send_packet(&mut to, to_key, 2, 0x0146, &mail_id.to_le_bytes()).await;
    let (opcode, claimed) = receive_packet(&mut to, to_key).await;
    assert_eq!(opcode, 0x0216);
    assert_eq!(&claimed[4..8], &1_u32.to_le_bytes());
    assert_eq!(receive_packet(&mut to, to_key).await, (0x0214, vec![0; 4]));
    let received: i64 = sqlx::query_scalar(
        "SELECT quantity::bigint FROM inventory_items WHERE account_id = $1 AND item_type_id = $2",
    )
    .bind(friend.account.id.get())
    .bind(i64::from(MAILABLE))
    .fetch_one(&pool)
    .await
    .expect("claimed stack");
    assert_eq!(received, 2);

    drop(from);
    drop(to);
    shutdown.cancel();
    assert!(task.await.expect("join").is_ok());
}
