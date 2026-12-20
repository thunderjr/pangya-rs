//! The operator character builder against real PostgreSQL: each route's authentication, its
//! audit row, the refusal of a connected player, and that what it writes reads back.

use std::{
    fs,
    net::SocketAddr,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime},
};

use pangya_admin::{ADMIN_PREFIX, AdminApiConfig, AdminState, Presence, SESSION_COOKIE};
use pangya_data::Catalog;
use pangya_domain::{
    AccountId, AccountRepository, AccountRole, AdminPage, AdminRepository, CredentialHash,
    ItemTypeId, NewAccount, Nickname, SourceAddressPrefix, StarterCharacter, StarterGrant,
    StarterKey, Username,
};
use pangya_login::{BoundedCredentialExecutor, CredentialPolicy};
use pangya_storage::{MIGRATOR, PgRepository};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use sqlx::PgPool;
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{TcpListener, TcpStream},
};

const NURI: u32 = 0x0400_0000;
const HANA: u32 = 0x0400_0001;
const AIR_KNIGHT: u32 = 0x1000_0000;
const BALL: u32 = 0x1400_0000;
/// Nuri's tee (slot 3) and a second part for her (slot 2).
const TEE: u32 = 0x0800_6007;
const GLOVE: u32 = 0x0800_4001;
/// A part for another character.
const FOREIGN_PART: u32 = 0x0804_6000;
const POWER_RING: u32 = 0x7000_0000;
const PIPPIN_CADDIE: u32 = 0x1c00_0001;
const EMBER: u32 = 0x4000_001e;
const NURI_CARD: u32 = 0x7c00_0002;
const PIPPIN_CARD: u32 = 0x7c40_0004;

fn row(type_id: u32, width: usize, fields: &[(usize, Vec<u8>)]) -> Vec<u8> {
    let mut row = vec![0_u8; width];
    row[0..4].copy_from_slice(&1_u32.to_le_bytes());
    row[4..8].copy_from_slice(&type_id.to_le_bytes());
    for (offset, bytes) in fields {
        row[*offset..*offset + bytes.len()].copy_from_slice(bytes);
    }
    row
}

fn le(words: &[u16]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}

fn table(base: &Path, filename: &str, kind: &str, width: usize, rows: &[Vec<u8>]) -> String {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&u16::try_from(rows.len()).expect("count").to_le_bytes());
    bytes.extend_from_slice(&0_u16.to_le_bytes());
    bytes.extend_from_slice(&13_u32.to_le_bytes());
    for row in rows {
        bytes.extend_from_slice(row);
    }
    fs::write(base.join(filename), &bytes).expect("table");
    let digest: String = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!(
        "[[files]]\nfilename = \"{filename}\"\nsha256 = \"{digest}\"\nkind = \"{kind}\"\n\
         count = {}\nbinding = 0\nversion = 13\nrecord_size = {width}\n\n",
        rows.len()
    )
}

/// PAK-width client tables, one or two rows of each family the builder edits, at the offsets
/// `pangya-data` reads (the same layout `pangya-admin`'s loadout tests use).
fn catalog() -> Catalog {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let unique = NEXT.fetch_add(1, Ordering::Relaxed);
    let base = std::env::temp_dir().join(format!("pangya-builder-{}-{unique}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).expect("temp");
    let mut manifest = String::from("manifest_version = 3\n\n");
    manifest += &table(
        &base,
        "Character.iff",
        "character",
        396,
        &[
            row(NURI, 396, &[(0x148, le(&[9, 11, 6, 2, 2]))]),
            row(HANA, 396, &[]),
        ],
    );
    // Air Knight: base power 6, ceiling 8, so two power upgrades.
    manifest += &table(
        &base,
        "ClubSet.iff",
        "club_set",
        236,
        &[row(
            AIR_KNIGHT,
            236,
            &[(0xb8, le(&[6, 6, 4, 3, 3, 8, 9, 8, 3, 3]))],
        )],
    );
    // Wide enough to carry the shop block a definition is read from.
    manifest += &table(&base, "Ball.iff", "ball", 196, &[row(BALL, 196, &[])]);
    manifest += &table(
        &base,
        "Part.iff",
        "character_part",
        544,
        &[
            // Retail: one caddie card slot (`flag_caddie_card_slot` at 0x212).
            row(
                TEE,
                544,
                &[
                    (0x1cc, le(&[1, 0, 0, 0, 0, 2, 0, 0, 0, 0])),
                    (0x210, le(&[0, 1, 0])),
                ],
            ),
            row(GLOVE, 544, &[]),
            row(FOREIGN_PART, 544, &[]),
        ],
    );
    manifest += &table(
        &base,
        "AuxPart.iff",
        "aux_part",
        204,
        &[row(
            POWER_RING,
            204,
            &[(0xb2, vec![1, 0, 0, 0, 0]), (0xbc, le(&[4]))],
        )],
    );
    manifest += &table(
        &base,
        "Caddie.iff",
        "caddie",
        224,
        &[row(PIPPIN_CADDIE, 224, &[(0xd4, le(&[2, 0, 0, 0, 0]))])],
    );
    manifest += &table(
        &base,
        "Mascot.iff",
        "mascot",
        284,
        &[row(EMBER, 284, &[(0x102, vec![1, 1, 1, 1, 1, 2])])],
    );
    let card = |type_id, slots: &[u16], effect: &[u16]| {
        row(type_id, 360, &[(0xd2, le(slots)), (0xdc, le(effect))])
    };
    manifest += &table(
        &base,
        "Card.iff",
        "card",
        360,
        &[
            card(NURI_CARD, &[0, 2, 0, 1, 0], &[1, 1]),
            card(PIPPIN_CARD, &[0; 5], &[2, 3]),
        ],
    );
    // Nuri has two mastery steps.
    let step = |seq: u32, stat: u32| {
        let mut bytes = vec![0_u8; 60];
        for (at, value) in [(0, 1), (4, NURI), (8, seq), (12, stat)] {
            bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        bytes
    };
    manifest += &table(
        &base,
        "CharacterMastery.iff",
        "character_mastery",
        60,
        &[step(1, 1), step(2, 2)],
    );
    fs::write(base.join("manifest.toml"), manifest).expect("manifest");
    Catalog::load(&base, Path::new("manifest.toml")).expect("catalog")
}

fn new_account(username: &str) -> NewAccount {
    NewAccount {
        username: Username::parse(username).expect("username"),
        credential_hash: CredentialHash::new("synthetic-builder-only".to_owned()),
        nickname: Some(Nickname::parse(&format!("N{username}")).expect("nickname")),
        starter: StarterGrant {
            character: StarterCharacter {
                key: StarterKey::parse("starter_character").expect("starter key"),
                item_type_id: ItemTypeId::new(NURI),
            },
            items: Vec::new(),
            equipped_club_key: None,
            equipped_ball_key: None,
        },
    }
}

struct Harness {
    address: SocketAddr,
    cookie: String,
    player: AccountId,
    online: Arc<AtomicBool>,
    repository: Arc<PgRepository>,
}

async fn harness(pool: PgPool) -> Harness {
    let repository = Arc::new(PgRepository::new(pool));
    let operator = repository
        .create_account(new_account("operator"))
        .await
        .expect("operator")
        .account
        .id;
    repository
        .set_account_role(operator, AccountRole::Admin, SystemTime::now())
        .await
        .expect("admin role");
    let player = repository
        .create_account(new_account("player"))
        .await
        .expect("player")
        .account
        .id;
    let generated = pangya_admin::session::generate(
        operator,
        SourceAddressPrefix::from_ip(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)),
        SystemTime::now(),
        Duration::from_secs(3600),
    )
    .expect("session");
    repository
        .issue_admin_session(generated.record)
        .await
        .expect("session issued");
    let cookie = format!("{SESSION_COOKIE}={}", generated.token.expose_secret());

    let executor = BoundedCredentialExecutor::new(
        Arc::new(CredentialPolicy::new().expect("policy")),
        1,
        Duration::from_secs(1),
        Duration::from_secs(1),
    )
    .expect("executor");
    let online = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&online);
    let presence: Presence =
        Arc::new(move |account| account == player && flag.load(Ordering::SeqCst));
    let state = AdminState::new(
        Arc::clone(&repository) as Arc<dyn pangya_admin::AdminSurface>,
        Arc::new(executor),
        Some(catalog()),
        None,
        None,
        None,
        AdminApiConfig {
            session_lifetime: Duration::from_secs(3600),
            logins_per_window: 10,
            rate_window: Duration::from_secs(60),
            reader_token: None,
        },
    )
    .with_players(Arc::clone(&repository) as Arc<dyn pangya_admin::LoadoutRepository>)
    .with_presence(presence);
    let app = axum::Router::new().nest(ADMIN_PREFIX, pangya_admin::router(state));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(async move { axum::serve(listener, app).await });
    Harness {
        address,
        cookie,
        player,
        online,
        repository,
    }
}

impl Harness {
    async fn send(&self, method: &str, path: &str, body: Option<Value>) -> (u16, Value) {
        send(self.address, method, path, Some(&self.cookie), body).await
    }

    async fn builder(&self) -> Value {
        let (status, body) = self
            .send(
                "GET",
                &format!("/accounts/{}/builder", self.player.get()),
                None,
            )
            .await;
        assert_eq!(status, 200, "{body}");
        body
    }

    /// Audit actions recorded against the player, oldest first.
    async fn audited(&self) -> Vec<(String, Value)> {
        let mut rows: Vec<_> = self
            .repository
            .list_admin_audit(AdminPage::new(200, 0).expect("page"))
            .await
            .expect("audit")
            .into_iter()
            .filter(|row| row.target_account_id == Some(self.player))
            .map(|row| {
                (
                    row.action,
                    serde_json::from_str(&row.detail).expect("detail json"),
                )
            })
            .collect();
        rows.reverse();
        rows
    }
}

/// Sends one request and returns its status code and JSON body (`null` when empty).
async fn send(
    address: SocketAddr,
    method: &str,
    path: &str,
    cookie: Option<&str>,
    body: Option<Value>,
) -> (u16, Value) {
    let mut stream = TcpStream::connect(address).await.expect("connect");
    let body = body.map(|body| body.to_string()).unwrap_or_default();
    let cookie = cookie.map_or_else(String::new, |value| format!("Cookie: {value}\r\n"));
    let request = format!(
        "{method} {ADMIN_PREFIX}{path} HTTP/1.1\r\nHost: test\r\n{cookie}\
         Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut response = String::new();
    stream.read_to_string(&mut response).await.expect("read");
    let status = response
        .split(' ')
        .nth(1)
        .and_then(|code| code.parse().ok())
        .expect("status");
    let body = response.split_once("\r\n\r\n").map_or("", |(_, body)| body);
    let body = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(body).unwrap_or_else(|_| Value::String(body.to_owned()))
    };
    (status, body)
}

fn character_id(builder: &Value) -> i64 {
    builder["characters"][0]["id"]
        .as_i64()
        .expect("character id")
}

fn version(builder: &Value) -> u64 {
    builder["version"].as_u64().expect("version")
}

fn cards(slots: &[(usize, u32)]) -> Vec<u32> {
    let mut cards = vec![0; 12];
    for (slot, card) in slots {
        cards[slot - 1] = *card;
    }
    cards
}

fn held(builder: &Value, type_id: u32) -> u64 {
    builder["inventory"]
        .as_array()
        .expect("inventory")
        .iter()
        .filter(|item| item["type_id"] == type_id)
        .map(|item| item["quantity"].as_u64().expect("quantity"))
        .sum()
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn every_builder_route_needs_a_session(pool: PgPool) {
    let harness = harness(pool).await;
    let id = harness.player.get();
    for (method, path) in [
        ("GET", format!("/accounts/{id}/builder")),
        ("POST", format!("/accounts/{id}/builder/preview")),
        ("PUT", format!("/accounts/{id}/builder/equipment")),
        ("PUT", format!("/accounts/{id}/builder/characters/1")),
        ("PUT", format!("/accounts/{id}/builder/clubs/1")),
        ("GET", "/card-slots".to_owned()),
        ("GET", format!("/card-slots/{TEE}")),
        ("PUT", format!("/card-slots/{TEE}")),
        ("DELETE", format!("/card-slots/{TEE}")),
        ("PUT", format!("/accounts/{id}/equipment")),
    ] {
        let (status, _) = send(harness.address, method, &path, None, Some(json!({}))).await;
        assert_eq!(status, 401, "{method} {path}");
        let (status, _) = send(
            harness.address,
            method,
            &path,
            Some("pangya_admin_session=forged"),
            Some(json!({})),
        )
        .await;
        assert_eq!(status, 401, "{method} {path} with a forged cookie");
    }
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn equipment_grants_what_is_missing_and_equips_it(pool: PgPool) {
    let harness = harness(pool).await;
    let id = harness.player.get();
    let before = harness.builder().await;
    assert_eq!(before["online"], false);
    let request = |grant: bool, version: u64| {
        json!({
            "expected_version": version,
            "character_type_id": NURI,
            "club_type_id": AIR_KNIGHT,
            "ball_type_id": BALL,
            "caddie_type_id": PIPPIN_CADDIE,
            "mascot_type_id": EMBER,
            "grant_missing": grant,
        })
    };
    let path = format!("/accounts/{id}/builder/equipment");

    let (status, body) = harness
        .send("PUT", &path, Some(request(false, version(&before))))
        .await;
    assert_eq!((status, &body["error"]), (409, &json!("not_owned")));
    assert!(
        harness.audited().await.is_empty(),
        "a refusal writes nothing"
    );

    let (status, body) = harness
        .send("PUT", &path, Some(request(true, version(&before) + 1)))
        .await;
    assert_eq!((status, &body["error"]), (409, &json!("version_conflict")));

    let (status, after) = harness
        .send("PUT", &path, Some(request(true, version(&before))))
        .await;
    assert_eq!(status, 200, "{after}");
    let item_of = |type_id: u32| {
        after["inventory"]
            .as_array()
            .expect("inventory")
            .iter()
            .find(|item| item["type_id"] == type_id)
            .map(|item| item["id"].clone())
            .expect("granted")
    };
    assert_eq!(after["equipped"]["club_item_id"], item_of(AIR_KNIGHT));
    assert_eq!(after["equipped"]["ball_item_id"], item_of(BALL));
    assert_eq!(after["equipped"]["caddie_item_id"], item_of(PIPPIN_CADDIE));
    assert_eq!(after["equipped"]["mascot_item_id"], item_of(EMBER));
    // Equip, caddie and mascot each moved the version once.
    assert_eq!(version(&after), version(&before) + 3);

    let audited = harness.audited().await;
    let actions: Vec<_> = audited.iter().map(|(action, _)| action.as_str()).collect();
    assert_eq!(
        actions,
        [
            "inventory.item.grant",
            "inventory.item.grant",
            "inventory.item.grant",
            "inventory.item.grant",
            "builder.equipment.set"
        ]
    );
    let (_, detail) = audited.last().expect("builder row");
    assert_eq!(detail["granted"].as_array().map(Vec::len), Some(4));
    assert_eq!(detail["version_after"], json!(version(&after)));

    // The same request again owns everything and changes nothing but the audit log.
    let (status, again) = harness
        .send("PUT", &path, Some(request(false, version(&after))))
        .await;
    assert_eq!(status, 200, "{again}");
    assert_eq!(version(&again), version(&after));
    assert_eq!(held(&again, AIR_KNIGHT), 1);

    // The loadout the calculator reads sees the same equipment.
    let (status, loadout) = harness
        .send("GET", &format!("/accounts/{id}/loadout"), None)
        .await;
    assert_eq!(status, 200, "{loadout}");
    assert_eq!(loadout["club_set"]["type_id"], AIR_KNIGHT);
    assert_eq!(loadout["caddie"]["type_id"], PIPPIN_CADDIE);
    assert_eq!(loadout["mascot"]["type_id"], EMBER);
    assert_eq!(loadout["ball_type_id"], BALL);
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn a_connected_player_is_refused_and_nothing_is_written(pool: PgPool) {
    let harness = harness(pool).await;
    let id = harness.player.get();
    let before = harness.builder().await;
    let character = character_id(&before);
    harness.online.store(true, Ordering::SeqCst);
    assert_eq!(harness.builder().await["online"], true);
    for (path, body) in [
        (
            format!("/accounts/{id}/builder/equipment"),
            json!({"expected_version": version(&before), "character_type_id": NURI,
                   "grant_missing": true}),
        ),
        (
            format!("/accounts/{id}/builder/characters/{character}"),
            json!({"expected_version": version(&before), "stats": [1, 0, 0, 0, 0],
                   "mastery": 0, "cards": cards(&[])}),
        ),
        (
            format!("/accounts/{id}/builder/clubs/1"),
            json!({"upgrades": [0, 0, 0, 0, 0], "workshop_stats": [0, 0, 0, 0, 0]}),
        ),
    ] {
        let (status, body) = harness.send("PUT", &path, Some(body)).await;
        assert_eq!(
            (status, &body["error"]),
            (409, &json!("player_online")),
            "{path}"
        );
    }
    assert!(harness.audited().await.is_empty());
    assert_eq!(harness.builder().await["characters"], before["characters"]);
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn a_character_build_sets_stats_parts_rings_and_cards(pool: PgPool) {
    let harness = harness(pool).await;
    let id = harness.player.get();
    let before = harness.builder().await;
    let character = character_id(&before);
    assert_eq!(before["characters"][0]["max_mastery"], 2);
    let path = format!("/accounts/{id}/builder/characters/{character}");
    let build = |version: u64, mastery: u32, cards: Vec<u32>, grant: bool| {
        json!({
            "expected_version": version,
            "stats": [3, 1, 0, 0, 0],
            "mastery": mastery,
            "parts": [TEE, GLOVE],
            "rings": [POWER_RING],
            "cards": cards,
            "grant_missing": grant,
        })
    };
    let wanted = cards(&[(1, NURI_CARD), (5, PIPPIN_CARD)]);

    // Refusals, each before anything is written.
    let (status, body) = harness
        .send(
            "PUT",
            &path,
            Some(build(version(&before), 3, wanted.clone(), true)),
        )
        .await;
    assert_eq!(
        (status, &body["error"]),
        (400, &json!("mastery_out_of_range"))
    );
    let (status, body) = harness
        .send(
            "PUT",
            &path,
            Some(build(version(&before), 1, cards(&[(5, NURI_CARD)]), true)),
        )
        .await;
    assert_eq!(
        (status, &body["error"]),
        (400, &json!("card_does_not_fit_slot"))
    );
    let mut foreign = build(version(&before), 1, wanted.clone(), true);
    foreign["parts"] = json!([FOREIGN_PART]);
    let (status, body) = harness.send("PUT", &path, Some(foreign)).await;
    assert_eq!(
        (status, &body["error"]),
        (400, &json!("part_for_another_character"))
    );
    let (status, body) = harness
        .send(
            "PUT",
            &path,
            Some(build(version(&before), 1, wanted.clone(), false)),
        )
        .await;
    assert_eq!((status, &body["error"]), (409, &json!("not_owned")));
    assert!(harness.audited().await.is_empty());

    let (status, after) = harness
        .send(
            "PUT",
            &path,
            Some(build(version(&before), 1, wanted.clone(), true)),
        )
        .await;
    assert_eq!(status, 200, "{after}");
    let saved = &after["characters"][0];
    assert_eq!(saved["stats"], json!([3, 1, 0, 0, 0]));
    assert_eq!(saved["mastery"], 1);
    assert_eq!(saved["parts"][3], TEE);
    assert_eq!(saved["parts"][2], GLOVE);
    assert_eq!(saved["rings"], json!([POWER_RING, 0, 0, 0, 0]));
    assert_eq!(saved["cards"], json!(wanted));
    // Parts and rings are granted and kept; slotted cards leave the inventory.
    assert_eq!(held(&after, TEE), 1);
    assert_eq!(held(&after, POWER_RING), 1);
    assert_eq!(held(&after, NURI_CARD), 0);
    assert_eq!(version(&after), version(&before) + 1);

    let audited = harness.audited().await;
    let (action, detail) = audited.last().expect("builder row");
    assert_eq!(action, "builder.character.set");
    assert_eq!(detail["character_id"], character);
    assert_eq!(detail["mastery"], 1);
    assert_eq!(
        detail["card_moves"]["granted"],
        json!([format!("0x{NURI_CARD:08x}"), format!("0x{PIPPIN_CARD:08x}")])
    );
    assert_eq!(
        audited
            .iter()
            .filter(|(action, _)| action == "inventory.item.grant")
            .count(),
        3,
        "two parts and a ring"
    );

    // Moving the character card out returns it to the inventory; nothing is granted.
    let (status, moved) = harness
        .send(
            "PUT",
            &path,
            Some(build(version(&after), 1, cards(&[(5, PIPPIN_CARD)]), false)),
        )
        .await;
    assert_eq!(status, 200, "{moved}");
    assert_eq!(held(&moved, NURI_CARD), 1);
    assert_eq!(moved["characters"][0]["cards"][0], 0);
    // Nothing about the parts changed, so the version did not move.
    assert_eq!(version(&moved), version(&after));
    let (_, detail) = harness.audited().await.pop().expect("row");
    assert_eq!(
        detail["card_moves"]["returned"],
        json!([format!("0x{NURI_CARD:08x}")])
    );

    // And back in from the inventory, without a grant.
    let (status, back) = harness
        .send("PUT", &path, Some(build(version(&moved), 1, wanted, false)))
        .await;
    assert_eq!(status, 200, "{back}");
    assert_eq!(held(&back, NURI_CARD), 0);

    // The loadout reads what was saved.
    let (status, loadout) = harness
        .send("GET", &format!("/accounts/{id}/loadout"), None)
        .await;
    assert_eq!(status, 200, "{loadout}");
    assert_eq!(loadout["character"]["stats"], json!([3, 1, 0, 0, 0]));
    assert_eq!(loadout["character"]["aux_part_type_ids"][0], POWER_RING);
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn a_club_build_is_bounded_by_its_catalog_row(pool: PgPool) {
    let harness = harness(pool).await;
    let id = harness.player.get();
    let before = harness.builder().await;
    let (status, equipped) = harness
        .send(
            "PUT",
            &format!("/accounts/{id}/builder/equipment"),
            Some(json!({
                "expected_version": version(&before),
                "character_type_id": NURI,
                "club_type_id": AIR_KNIGHT,
                "grant_missing": true,
            })),
        )
        .await;
    assert_eq!(status, 200, "{equipped}");
    let club = &equipped["club_sets"][0];
    assert_eq!(club["upgrade_limits"], json!([2, 3, 4, 0, 0]));
    // The workshop budget: slots add up to 31, so 28 points fit below 60.
    assert_eq!(club["slots"], json!([8, 9, 8, 3, 3]));
    assert_eq!(club["workshop_total_max"], 59);
    let path = format!(
        "/accounts/{id}/builder/clubs/{}",
        club["inventory_id"].as_i64().expect("club id")
    );

    let (status, body) = harness
        .send(
            "PUT",
            &path,
            Some(json!({"upgrades": [3, 0, 0, 0, 0], "workshop_stats": [0, 0, 0, 0, 0]})),
        )
        .await;
    assert_eq!(
        (status, &body["error"]),
        (400, &json!("upgrade_out_of_range"))
    );

    let (status, after) = harness
        .send(
            "PUT",
            &path,
            Some(json!({"upgrades": [3, 1, 0, 0, 0], "workshop_stats": [1, 0, 0, 0, 0]})),
        )
        .await;
    assert_eq!(status, 200, "{after}");
    assert_eq!(after["club_sets"][0]["upgrades"], json!([3, 1, 0, 0, 0]));
    assert_eq!(
        after["club_sets"][0]["workshop_stats"],
        json!([1, 0, 0, 0, 0])
    );
    let (action, detail) = harness.audited().await.pop().expect("row");
    assert_eq!(action, "builder.club.set");
    assert_eq!(detail["upgrades"], json!([3, 1, 0, 0, 0]));

    let (status, loadout) = harness
        .send("GET", &format!("/accounts/{id}/loadout"), None)
        .await;
    assert_eq!(status, 200);
    assert_eq!(loadout["club_set"]["upgrades"], json!([3, 1, 0, 0, 0]));

    // Another account's row is not this account's to edit.
    let (status, _) = harness
        .send(
            "PUT",
            &format!("/accounts/{id}/builder/clubs/999999"),
            Some(json!({"upgrades": [0, 0, 0, 0, 0], "workshop_stats": [0, 0, 0, 0, 0]})),
        )
        .await;
    assert_eq!(status, 404);
}

#[sqlx::test(migrator = "MIGRATOR")]
async fn a_preview_derives_an_unsaved_build_and_writes_nothing(pool: PgPool) {
    let harness = harness(pool).await;
    let id = harness.player.get();
    let before = harness.builder().await;
    let (status, derived) = harness
        .send(
            "POST",
            &format!("/accounts/{id}/builder/preview"),
            Some(json!({
                "character_type_id": NURI,
                "stats": [3, 0, 0, 0, 0],
                "mastery": 1,
                "parts": [TEE],
                "cards": cards(&[(1, NURI_CARD), (5, PIPPIN_CARD)]),
                "club_type_id": AIR_KNIGHT,
                "club_upgrades": [3, 0, 0, 0, 0],
                "caddie_type_id": PIPPIN_CADDIE,
                "mascot_type_id": EMBER,
            })),
        )
        .await;
    assert_eq!(status, 200, "{derived}");
    // caddie 2 + mascot 1 + Nuri 9 + tee 1 + upgrades 3 (ceiling 2 tee + 1 mastery)
    // + Air Knight 6 + club upgrades 2 (ceiling 8 - 6).
    assert_eq!(derived["power_slot"], 24);
    assert_eq!(derived["extra_power"]["mascot"], 2);
    // Nuri card -1, Pippin +3.
    assert_eq!(derived["extra_power"]["card"], 2);
    // 1W: 230 + 2 * (24 - 15) + mascot 2 + cards 2; a power shot adds 10, two add 20.
    assert_eq!(
        derived["club_ranges"][0],
        json!({"club": "1W", "no_power_shot": 252, "one_power_shot": 262, "two_power_shot": 272})
    );
    assert!(harness.audited().await.is_empty());
    assert_eq!(harness.builder().await["characters"], before["characters"]);
}

/// Card slots an operator authors into a part: stored, audited, and rendered into the shop
/// document the client data publish authors from.
#[sqlx::test(migrator = "MIGRATOR")]
async fn card_slot_overrides_are_audited_and_published(pool: PgPool) {
    let harness = harness(pool).await;
    let path = format!("/card-slots/{TEE}");
    let shop_audit = || async {
        harness
            .repository
            .list_admin_audit(AdminPage::new(200, 0).expect("page"))
            .await
            .expect("audit")
            .into_iter()
            .filter(|row| row.action.starts_with("shop.card_slots"))
            .map(|row| {
                (
                    row.action,
                    serde_json::from_str::<Value>(&row.detail).expect("detail"),
                )
            })
            .collect::<Vec<_>>()
    };

    let (status, read) = harness.send("GET", &path, None).await;
    assert_eq!(status, 200, "{read}");
    assert_eq!(
        read["retail"],
        json!({"character": 0, "caddie": 1, "npc": 0})
    );
    assert_eq!(read["override"], Value::Null);

    let (status, body) = harness
        .send(
            "PUT",
            &path,
            Some(json!({"character": 5, "caddie": 0, "npc": 0})),
        )
        .await;
    assert_eq!(
        (status, &body["error"]),
        (400, &json!("card_slots_out_of_range"))
    );
    let (status, body) = harness
        .send(
            "PUT",
            &format!("/card-slots/{BALL}"),
            Some(json!({"character": 1, "caddie": 0, "npc": 0})),
        )
        .await;
    assert_eq!((status, &body["error"]), (400, &json!("not_a_part")));
    assert!(shop_audit().await.is_empty(), "a refusal writes nothing");

    let (status, saved) = harness
        .send(
            "PUT",
            &path,
            Some(json!({"character": 2, "caddie": 1, "npc": 1})),
        )
        .await;
    assert_eq!(status, 200, "{saved}");
    assert_eq!(
        saved["override"],
        json!({"character": 2, "caddie": 1, "npc": 1})
    );
    let audited = shop_audit().await;
    assert_eq!(audited.len(), 1);
    assert_eq!(audited[0].0, "shop.card_slots.set");
    assert_eq!(audited[0].1["type_id"], json!(format!("0x{TEE:08x}")));
    assert_eq!(audited[0].1["before"], Value::Null);

    let (status, list) = harness.send("GET", "/card-slots", None).await;
    assert_eq!(status, 200);
    assert_eq!(list.as_array().map(Vec::len), Some(1));
    assert_eq!(list[0]["retail"]["caddie"], 1);

    // The document the publish worker authors from carries it.
    let (status, document) = harness
        .send("GET", "/shop/publish/document?download=true", None)
        .await;
    assert_eq!(status, 200);
    assert_eq!(
        document["card_slots"],
        json!([{"type_id": format!("0x{TEE:08x}"), "character": 2, "caddie": 1, "npc": 1}])
    );
    let (status, publish) = harness.send("GET", "/shop/publish", None).await;
    assert_eq!(status, 200, "{publish}");
    assert_eq!(publish["card_slot_count"], 1);
    assert_eq!(publish["client_behind"], true);

    let (status, _) = harness.send("DELETE", &path, None).await;
    assert_eq!(status, 204);
    let (status, _) = harness.send("DELETE", &path, None).await;
    assert_eq!(status, 404);
    let audited = shop_audit().await;
    assert_eq!(
        audited
            .iter()
            .map(|(action, _)| action.as_str())
            .collect::<Vec<_>>(),
        ["shop.card_slots.clear", "shop.card_slots.set"]
    );
    let (_, document) = harness
        .send("GET", "/shop/publish/document?download=true", None)
        .await;
    assert!(document.get("card_slots").is_none(), "{document}");
}

/// #191: the inventory tab's equipment write goes through the in-game equip, so the profile's
/// selected character moves with the equipment set.
#[sqlx::test(migrator = "MIGRATOR")]
async fn the_equipment_endpoint_moves_the_selected_character(pool: PgPool) {
    let harness = harness(pool).await;
    let id = harness.player.get();
    let (status, hana) = harness
        .send(
            "POST",
            &format!("/accounts/{id}/characters"),
            Some(json!({"type_id": HANA})),
        )
        .await;
    assert_eq!(status, 200, "{hana}");
    let (status, club) = harness
        .send(
            "POST",
            &format!("/accounts/{id}/inventory"),
            Some(json!({"type_id": AIR_KNIGHT})),
        )
        .await;
    assert_eq!(status, 200, "{club}");
    let before = harness.builder().await;
    let path = format!("/accounts/{id}/equipment");
    let request = |version: u64| {
        json!({
            "character_id": hana["id"],
            "club_item_id": club["id"],
            "ball_item_id": null,
            "expected_version": version,
        })
    };

    let (status, body) = harness
        .send("PUT", &path, Some(request(version(&before) + 1)))
        .await;
    assert_eq!((status, &body["error"]), (409, &json!("version_conflict")));

    let (status, body) = harness
        .send("PUT", &path, Some(request(version(&before))))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["version"], json!(version(&before) + 1));
    let (status, detail) = harness.send("GET", &format!("/accounts/{id}"), None).await;
    assert_eq!(status, 200, "{detail}");
    assert_eq!(detail["selected_character_id"], hana["id"]);
    assert_eq!(
        harness.builder().await["equipped"]["character_id"],
        hana["id"]
    );
    let (action, detail) = harness.audited().await.pop().expect("row");
    assert_eq!(action, "inventory.equipment.set");
    assert_eq!(detail["character_id"], hana["id"]);

    // An equipped club cannot be deleted from under the equipment set.
    let (status, body) = harness
        .send(
            "DELETE",
            &format!("/accounts/{id}/inventory/{}", club["id"]),
            None,
        )
        .await;
    assert_eq!((status, &body["error"]), (409, &json!("item_equipped")));

    // Another account's row is not owned.
    let (status, body) = harness
        .send(
            "PUT",
            &path,
            Some(json!({"character_id": hana["id"], "club_item_id": 999_999,
                        "ball_item_id": null, "expected_version": version(&before) + 1})),
        )
        .await;
    assert_eq!((status, &body["error"]), (409, &json!("not_owned")));
}

/// The third caddie slot opens only with a worn part that opens it, as the game decides it; the
/// builder, its preview and its save all apply that rule.
#[sqlx::test(migrator = "MIGRATOR")]
async fn slot_seven_opens_only_with_a_part_that_opens_it(pool: PgPool) {
    let harness = harness(pool).await;
    let id = harness.player.get();
    let before = harness.builder().await;
    let character = character_id(&before);
    let slot =
        |builder: &Value, slot: usize| builder["characters"][0]["card_slots"][slot - 1].clone();
    assert_eq!(slot(&before, 7)["open"], false);
    assert_eq!(slot(&before, 5)["open"], true);
    assert_eq!(slot(&before, 8)["needs_patcher"], true);

    let path = format!("/accounts/{id}/builder/characters/{character}");
    let build = |parts: Value, version: u64| {
        json!({
            "expected_version": version,
            "stats": [0, 0, 0, 0, 0],
            "mastery": 0,
            "parts": parts,
            "cards": cards(&[(7, PIPPIN_CARD)]),
            "grant_missing": true,
        })
    };
    let (status, body) = harness
        .send("PUT", &path, Some(build(json!([GLOVE]), version(&before))))
        .await;
    assert_eq!((status, &body["error"]), (400, &json!("card_slot_locked")));

    // The preview shows the slot open as soon as the draft wears the tee.
    let preview = |parts: Value| json!({"character_type_id": NURI, "parts": parts, "cards": cards(&[(7, PIPPIN_CARD)])});
    let (status, closed) = harness
        .send(
            "POST",
            &format!("/accounts/{id}/builder/preview"),
            Some(preview(json!([GLOVE]))),
        )
        .await;
    assert_eq!(status, 200, "{closed}");
    assert_eq!(closed["card_slots"][6]["open"], false);
    let (_, open) = harness
        .send(
            "POST",
            &format!("/accounts/{id}/builder/preview"),
            Some(preview(json!([TEE]))),
        )
        .await;
    assert_eq!(open["card_slots"][6]["open"], true);
    assert_eq!(open["card_slots"][6]["opened_by"], json!([TEE]));
    assert!(
        open["power_slot"].is_number(),
        "the totals are still there: {open}"
    );

    let (status, saved) = harness
        .send("PUT", &path, Some(build(json!([TEE]), version(&before))))
        .await;
    assert_eq!(status, 200, "{saved}");
    assert_eq!(slot(&saved, 7)["open"], true);
    assert_eq!(slot(&saved, 7)["opened_by"], json!([TEE]));
    assert_eq!(saved["characters"][0]["cards"][6], PIPPIN_CARD);

    // Taking the tee off closes the slot but leaves the card, as the game does.
    let mut keep = build(json!([GLOVE]), version(&saved));
    keep["cards"] = json!(cards(&[(7, PIPPIN_CARD)]));
    let (status, kept) = harness.send("PUT", &path, Some(keep)).await;
    assert_eq!(status, 200, "{kept}");
    assert_eq!(slot(&kept, 7)["open"], false);
    assert_eq!(kept["characters"][0]["cards"][6], PIPPIN_CARD);
}

/// Catalog rows carry what each item adds, from the same readers as the loadout totals.
#[sqlx::test(migrator = "MIGRATOR")]
async fn catalog_rows_carry_item_stats_and_slots(pool: PgPool) {
    let harness = harness(pool).await;
    let ids = [TEE, AIR_KNIGHT, EMBER, POWER_RING, PIPPIN_CADDIE, BALL]
        .map(|id| id.to_string())
        .join(",");
    let (status, rows) = harness
        .send("GET", &format!("/catalog?ids={ids}"), None)
        .await;
    assert_eq!(status, 200, "{rows}");
    let details = |type_id: u32| {
        rows.as_array()
            .expect("rows")
            .iter()
            .find(|row| row["type_id"] == type_id)
            .map(|row| row["details"].clone())
            .expect("row")
    };
    assert_eq!(
        details(TEE),
        json!({"stats": [1, 0, 0, 0, 0], "stat_slots": [2, 0, 0, 0, 0],
               "card_slots": {"character": 0, "caddie": 1, "npc": 0}})
    );
    assert_eq!(
        details(AIR_KNIGHT),
        json!({"stats": [6, 6, 4, 3, 3], "stat_slots": [8, 9, 8, 3, 3],
               "upgrade_room": [2, 3, 4, 0, 0]})
    );
    assert_eq!(details(EMBER)["drive"], 2);
    assert_eq!(details(POWER_RING)["drive"], 4);
    assert_eq!(details(POWER_RING)["stats"], json!([1, 0, 0, 0, 0]));
    assert_eq!(details(PIPPIN_CADDIE)["stats"], json!([2, 0, 0, 0, 0]));
    // A ball adds nothing to the totals, so it carries no details.
    assert_eq!(details(BALL), Value::Null);

    // A pending card slot override shows next to the table's own counts.
    let (status, _) = harness
        .send(
            "PUT",
            &format!("/card-slots/{TEE}"),
            Some(json!({"character": 1, "caddie": 1, "npc": 0})),
        )
        .await;
    assert_eq!(status, 200);
    let (_, rows) = harness
        .send("GET", &format!("/catalog?ids={TEE}"), None)
        .await;
    assert_eq!(
        rows[0]["details"]["card_slots_override"],
        json!({"character": 1, "caddie": 1, "npc": 0})
    );
    assert_eq!(rows[0]["details"]["card_slots"]["character"], 0);
}
