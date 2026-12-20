//! Generated, non-proprietary synthetic catalog golden and failure coverage.

use std::{fs, path::Path};

use pangya_data::{Catalog, CatalogError, CatalogKind};
use pangya_domain::{
    CourseId, ItemCompatibility, ItemDurability, ItemKind, ItemSale, ItemStacking, ItemTypeId,
    StarterCharacter, StarterGrant, StarterItem, StarterKey,
};
use sha2::{Digest as _, Sha256};

fn fixtures() -> &'static Path {
    Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/synthetic-catalog"
    ))
}

fn m7_fixtures() -> &'static Path {
    Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/synthetic-catalog-v2"
    ))
}

fn key(value: &str) -> StarterKey {
    StarterKey::parse(value).expect("key")
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[test]
fn generated_golden_catalog_loads_and_cross_checks_starter() {
    let catalog = Catalog::load(fixtures(), Path::new("manifest.toml")).expect("catalog");
    assert!(catalog.contains(CatalogKind::Character, ItemTypeId::new(0x0400_0000)));
    assert_eq!(
        catalog
            .record(CatalogKind::ClubSet, ItemTypeId::new(0x1000_0000))
            .expect("club")
            .opaque
            .as_ref(),
        b"CLUB"
    );
    let course = catalog
        .course_plan(CourseId::new(7).expect("course ID"), 1, 0)
        .expect("generated course");
    assert_eq!(
        (
            course.course_id().get(),
            course.hole_count(),
            course.hole_mode(),
            course.par()
        ),
        (7, 1, 0, 3)
    );
    let full_card = catalog
        .course_plan(CourseId::new(7).expect("course ID"), 18, 3)
        .expect("full-card course");
    assert_eq!((full_card.hole_count(), full_card.hole_mode()), (18, 3));
    assert_eq!(
        catalog.fingerprint().as_bytes(),
        &[
            0xb3, 0x19, 0x59, 0x5c, 0x4a, 0x00, 0x5d, 0xdf, 0x11, 0x4a, 0x5c, 0xe2, 0x22, 0xee,
            0x7c, 0xa0, 0xee, 0x54, 0x37, 0x6c, 0xec, 0x55, 0xa5, 0xe0, 0xe6, 0x20, 0xd9, 0x37,
            0x3f, 0xf1, 0xb0, 0xd6,
        ]
    );
    let starter = StarterGrant {
        character: StarterCharacter {
            key: key("character"),
            item_type_id: ItemTypeId::new(0x0400_0000),
        },
        items: vec![
            StarterItem {
                key: key("club"),
                item_type_id: ItemTypeId::new(0x1000_0000),
                quantity: 1,
            },
            StarterItem {
                key: key("ball"),
                item_type_id: ItemTypeId::new(0x1800_0000),
                quantity: 1,
            },
        ],
        equipped_club_key: Some(key("club")),
        equipped_ball_key: Some(key("ball")),
    };
    catalog.validate_starter(&starter).expect("starter");
}

#[test]
fn generated_v2_catalog_exposes_exact_sorted_economy_semantics() {
    let catalog = Catalog::load(m7_fixtures(), Path::new("manifest.toml")).expect("v2 catalog");
    assert_eq!(catalog.manifest_version(), 2);
    let offer_ids = catalog
        .shop_offers()
        .iter()
        .map(|offer| offer.type_id.get())
        .collect::<Vec<_>>();
    assert_eq!(
        offer_ids,
        vec![0x0800_0001, 0x1000_0001, 0x1800_0001, 0x1a00_0001]
    );
    let club = catalog
        .shop_offer(ItemTypeId::new(0x1000_0001))
        .expect("sold club");
    assert_eq!(club.kind, ItemKind::ClubSet);
    assert_eq!(club.sale, ItemSale::Pang(500));
    assert_eq!(club.stacking, ItemStacking::Unique);
    assert_eq!(
        club.durability,
        ItemDurability::Durable {
            max: 100,
            repair_pang_per_point: 3
        }
    );
    let consumable = catalog
        .shop_offer(ItemTypeId::new(0x1a00_0001))
        .expect("sold consumable");
    assert_eq!(
        consumable.stacking,
        ItemStacking::Stackable { max_stack: 99 }
    );
    let part = catalog
        .item_definition(ItemTypeId::new(0x0800_0001))
        .expect("part");
    assert_eq!(
        part.compatibility,
        ItemCompatibility::Character(ItemTypeId::new(0x0400_0000))
    );
    assert!(catalog.part_is_compatible(ItemTypeId::new(0x0800_0001), ItemTypeId::new(0x0400_0000)));
    assert!(catalog.shop_offer(ItemTypeId::new(0x1a00_0002)).is_none());
    assert_eq!(
        catalog
            .item_definition(ItemTypeId::new(0x1a00_0002))
            .expect("not sold")
            .sale,
        ItemSale::NotSold
    );
}

#[test]
fn original_m3_families_remain_valid_without_optional_course() {
    let base = std::env::temp_dir().join(format!("pangya-catalog-m3-only-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).expect("temp");
    for name in ["character.bin", "club_set.bin", "ball.bin"] {
        fs::copy(fixtures().join(name), base.join(name)).expect("copy");
    }
    let manifest = fs::read_to_string(fixtures().join("manifest.toml")).expect("manifest");
    let course_start = manifest
        .rfind("[[files]]\nfilename = \"Course.bin\"")
        .expect("course declaration");
    fs::write(base.join("manifest.toml"), &manifest[..course_start]).expect("M3 manifest");
    let catalog = Catalog::load(&base, Path::new("manifest.toml")).expect("M3-only catalog");
    assert!(catalog.contains(CatalogKind::Ball, ItemTypeId::new(0x1800_0000)));
    assert!(!catalog.contains(CatalogKind::Course, ItemTypeId::new(7)));
    fs::remove_dir_all(base).expect("cleanup");
}

#[test]
fn cross_family_duplicate_type_id_is_rejected_globally() {
    let base = std::env::temp_dir().join(format!(
        "pangya-catalog-cross-family-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).expect("temp");
    for name in ["character.bin", "club_set.bin", "ball.bin", "Course.bin"] {
        fs::copy(fixtures().join(name), base.join(name)).expect("copy");
    }
    let mut ball = fs::read(base.join("ball.bin")).expect("ball");
    ball[8..12].copy_from_slice(&0x1000_0000_u32.to_le_bytes());
    fs::write(base.join("ball.bin"), &ball).expect("duplicate ball");
    let manifest = fs::read_to_string(fixtures().join("manifest.toml"))
        .expect("manifest")
        .replace(
            "7f270c607407c9fecedefa12ae5c69408a41badfd82c989d4cbc67ab4765045e",
            &sha256_hex(&ball),
        );
    fs::write(base.join("manifest.toml"), manifest).expect("manifest");
    assert_eq!(
        Catalog::load(&base, Path::new("manifest.toml")).expect_err("duplicate type ID"),
        CatalogError::DuplicateTypeId
    );
    fs::remove_dir_all(base).expect("cleanup");
}

#[test]
fn digest_and_duplicate_kind_errors_are_redacted_and_typed() {
    let base = std::env::temp_dir().join(format!("pangya-catalog-errors-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).expect("temp");
    for name in ["character.bin", "club_set.bin", "ball.bin", "Course.bin"] {
        fs::copy(fixtures().join(name), base.join(name)).expect("copy");
    }
    let manifest = fs::read_to_string(fixtures().join("manifest.toml")).expect("manifest");
    fs::write(
        base.join("manifest.toml"),
        manifest.replace("8e634d84", "00000000"),
    )
    .expect("bad digest");
    assert_eq!(
        Catalog::load(&base, Path::new("manifest.toml")).expect_err("digest"),
        CatalogError::Digest
    );
    fs::write(
        base.join("manifest.toml"),
        fs::read_to_string(fixtures().join("manifest.toml"))
            .expect("manifest")
            .replace("kind = \"club_set\"", "kind = \"character\""),
    )
    .expect("duplicate kind");
    assert_eq!(
        Catalog::load(&base, Path::new("manifest.toml")).expect_err("kind"),
        CatalogError::DuplicateKind
    );
    fs::remove_dir_all(base).expect("cleanup");
}

/// Loads the generated fixture that mirrors the real client's record schema.
fn client_schema_catalog() -> Catalog {
    let root =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/synthetic-client-v3");
    Catalog::load(&root, std::path::Path::new("manifest.toml")).expect("client-schema catalog")
}

#[test]
fn client_schema_reads_type_ids_at_record_offset_four() {
    let catalog = client_schema_catalog();
    assert_eq!(
        catalog.manifest_version(),
        pangya_data::CLIENT_MANIFEST_VERSION
    );
    // A synthetic-schema loader would read the activity word at offset zero as the type
    // ID and find 1 everywhere; these ids only appear if offset four is used.
    for (kind, type_id) in [
        (CatalogKind::Character, 0x0400_0000),
        (CatalogKind::Character, 0x0400_0001),
        (CatalogKind::ClubSet, 0x1000_0000),
        (CatalogKind::Ball, 0x1400_0000),
        (CatalogKind::Consumable, 0x1800_0000),
        (CatalogKind::Consumable, 0x1a00_0001),
        (CatalogKind::CharacterPart, 0x0800_0400),
        (CatalogKind::Course, 0x2800_0000),
    ] {
        assert!(
            catalog.contains(kind, ItemTypeId::new(type_id)),
            "missing {kind:?} 0x{type_id:08x}"
        );
    }
    assert!(!catalog.contains(CatalogKind::Character, ItemTypeId::new(1)));
}

#[test]
fn client_schema_skips_rows_flagged_inactive_at_offset_zero() {
    let catalog = client_schema_catalog();
    // The generated tables carry 0x17ffffff sentinels whose family tag matches no
    // declared family. They load only because the zero activity word excludes them.
    assert!(!catalog.contains(CatalogKind::ClubSet, ItemTypeId::new(0x17ff_ffff)));
    assert!(!catalog.contains(CatalogKind::Consumable, ItemTypeId::new(0x17ff_ffff)));
}

#[test]
fn client_schema_rejects_a_record_whose_family_tag_is_wrong() {
    let root =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/synthetic-client-v3");
    let mut bytes = std::fs::read(root.join("ball.bin")).expect("ball");
    // Retag the single active ball record as a character; the tag check must reject it.
    bytes[8 + 4..8 + 8].copy_from_slice(&0x0400_0000_u32.to_le_bytes());
    let entry = pangya_data::ManifestFile {
        filename: "ball.bin".into(),
        sha256: "0".repeat(64),
        kind: CatalogKind::Ball,
        count: 1,
        binding: 0,
        version: 13,
        record_size: 16,
    };
    assert!(pangya_data::parse_client_iff_bytes(&entry, &bytes).is_err());
}

/// Writes one header-plus-records client table and returns its manifest block.
fn client_table(
    base: &Path,
    filename: &str,
    kind: &str,
    record_size: usize,
    records: &[Vec<u8>],
) -> String {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&u16::try_from(records.len()).expect("count").to_le_bytes());
    bytes.extend_from_slice(&0_u16.to_le_bytes());
    bytes.extend_from_slice(&13_u32.to_le_bytes());
    for record in records {
        assert_eq!(record.len(), record_size);
        bytes.extend_from_slice(record);
    }
    fs::write(base.join(filename), &bytes).expect("table");
    format!(
        "[[files]]\nfilename = \"{filename}\"\nsha256 = \"{}\"\nkind = \"{kind}\"\ncount = {}\nbinding = 0\nversion = 13\nrecord_size = {record_size}\n\n",
        sha256_hex(&bytes),
        records.len()
    )
}

fn client_record(type_id: u32, size: usize) -> Vec<u8> {
    let mut record = vec![0_u8; size];
    record[0..4].copy_from_slice(&1_u32.to_le_bytes());
    record[4..8].copy_from_slice(&type_id.to_le_bytes());
    record
}

/// A client-schema catalog with `Part.iff`-width parts and an `Enchant.iff` table.
fn character_stat_catalog(name: &str) -> (std::path::PathBuf, Catalog) {
    let base = std::env::temp_dir().join(format!("pangya-catalog-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).expect("temp");
    let mut manifest = String::from("manifest_version = 3\n\n");
    manifest += &client_table(
        &base,
        "character.bin",
        "character",
        16,
        &[client_record(0x0400_0000, 16)],
    );
    manifest += &client_table(
        &base,
        "club_set.bin",
        "club_set",
        16,
        &[client_record(0x1000_0000, 16)],
    );
    manifest += &client_table(
        &base,
        "ball.bin",
        "ball",
        16,
        &[client_record(0x1400_0000, 16)],
    );
    let mut slotted = client_record(0x0800_0001, 524);
    for (index, value) in [2_u16, 0, 1, 0, 3].into_iter().enumerate() {
        let offset = pangya_data::CLIENT_PART_STAT_SLOTS_OFFSET + 2 * index;
        slotted[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }
    // Card slots: character, caddie, NPC, after `slot[5]`, `equippable_with[40]`, `sub_part[2]`.
    let cards = pangya_data::CLIENT_PART_STAT_SLOTS_OFFSET
        + pangya_data::CLIENT_PART_CARD_SLOTS_AFTER_STAT_SLOTS;
    assert_eq!(cards, 0x200);
    for (index, value) in [2_u16, 1, 3].into_iter().enumerate() {
        slotted[cards + 2 * index..cards + 2 * index + 2].copy_from_slice(&value.to_le_bytes());
    }
    // The direct-bonus array `c[5]` sits immediately before the slot array and must not leak
    // into the slot count.
    let bonus = pangya_data::CLIENT_PART_STAT_SLOTS_OFFSET - 10;
    slotted[bonus..bonus + 10].copy_from_slice(&[9; 10]);
    manifest += &client_table(
        &base,
        "part.bin",
        "character_part",
        524,
        &[slotted, client_record(0x0800_0002, 524)],
    );
    let enchant = |type_id: u32, pang: u64| {
        let mut record = client_record(type_id, 16);
        record[8..16].copy_from_slice(&pang.to_le_bytes());
        record
    };
    manifest += &client_table(
        &base,
        "enchant.bin",
        "enchant",
        16,
        &[
            enchant(0x3400_0000, 2_100),
            enchant(0x3400_0001, 4_200),
            enchant(0x3410_0000, 1_700),
        ],
    );
    fs::write(base.join("manifest.toml"), manifest).expect("manifest");
    let catalog = Catalog::load(&base, Path::new("manifest.toml")).expect("stat catalog");
    (base, catalog)
}

#[test]
fn part_stat_slots_read_the_slot_array_not_the_bonus_array() {
    let (base, catalog) = character_stat_catalog("part-slots");
    assert_eq!(
        catalog.part_stat_slots(ItemTypeId::new(0x0800_0001)),
        Some([2, 0, 1, 0, 3])
    );
    assert_eq!(
        catalog.part_stat_slots(ItemTypeId::new(0x0800_0002)),
        Some([0; 5])
    );
    assert_eq!(catalog.part_stat_slots(ItemTypeId::new(0x0800_0003)), None);
    fs::remove_dir_all(base).expect("cleanup");
}

#[test]
fn part_card_slots_read_character_caddie_and_npc_counts() {
    let (base, catalog) = character_stat_catalog("part-card-slots");
    assert_eq!(
        catalog.part_card_slots(ItemTypeId::new(0x0800_0001)),
        Some(pangya_data::PartCardSlots {
            character: 2,
            caddie: 1,
            npc: 3
        })
    );
    assert_eq!(
        catalog.part_card_slots(ItemTypeId::new(0x0800_0002)),
        Some(pangya_data::PartCardSlots::default())
    );
    assert_eq!(catalog.part_card_slots(ItemTypeId::new(0x0800_0003)), None);
    fs::remove_dir_all(base).expect("cleanup");
}

#[test]
fn enchant_cost_is_keyed_by_stat_and_current_level() {
    use pangya_domain::CharacterStat;
    let (base, catalog) = character_stat_catalog("enchant");
    assert_eq!(
        catalog.enchant_pang_cost(CharacterStat::Power, 0),
        Some(2_100)
    );
    assert_eq!(
        catalog.enchant_pang_cost(CharacterStat::Power, 1),
        Some(4_200)
    );
    assert_eq!(
        catalog.enchant_pang_cost(CharacterStat::Control, 0),
        Some(1_700)
    );
    // No row is the table's own ceiling for that stat and level.
    assert_eq!(catalog.enchant_pang_cost(CharacterStat::Power, 2), None);
    assert_eq!(catalog.enchant_pang_cost(CharacterStat::Spin, 0), None);
    fs::remove_dir_all(base).expect("cleanup");
}

#[test]
fn a_catalog_without_enchant_prices_no_upgrade() {
    assert_eq!(
        client_schema_catalog().enchant_pang_cost(pangya_domain::CharacterStat::Power, 0),
        None
    );
}

/// Issue #74: the tables the live client loads from the newest PAK are wider than the older base
/// tables. Both generations must read the same values from their own offsets.
#[test]
fn pak_width_part_and_quest_tables_read_their_own_layout() {
    let base = std::env::temp_dir().join(format!("pangya-catalog-pak-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).expect("temp");
    let word = |record: &mut Vec<u8>, offset: usize, value: u32| {
        record[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    };
    let mut manifest = String::from("manifest_version = 3\n\n");
    manifest += &client_table(
        &base,
        "character.bin",
        "character",
        16,
        &[client_record(0x0400_0000, 16)],
    );
    manifest += &client_table(
        &base,
        "club_set.bin",
        "club_set",
        16,
        &[client_record(0x1000_0000, 16)],
    );
    manifest += &client_table(
        &base,
        "ball.bin",
        "ball",
        16,
        &[client_record(0x1400_0000, 16)],
    );
    let mut part = client_record(0x0800_081a, pangya_data::CLIENT_PAK_PART_RECORD_BYTES);
    for (index, value) in [0_u16, 0, 0, 1, 1].into_iter().enumerate() {
        let offset = pangya_data::CLIENT_PAK_PART_STAT_SLOTS_OFFSET + 2 * index;
        part[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }
    // The older table's slot offset holds part of `c[5]` in this layout; it must not be read.
    let stale = pangya_data::CLIENT_PART_STAT_SLOTS_OFFSET;
    part[stale..stale + 10].copy_from_slice(&[7; 10]);
    manifest += &client_table(
        &base,
        "part.bin",
        "character_part",
        pangya_data::CLIENT_PAK_PART_RECORD_BYTES,
        &[part],
    );
    let mut quest = client_record(0x7800_0004, pangya_data::CLIENT_PAK_QUEST_RECORD_BYTES);
    word(&mut quest, pangya_data::CLIENT_PAK_QUEST_TYPE_OFFSET, 3);
    word(
        &mut quest,
        pangya_data::CLIENT_PAK_QUEST_OBJECTIVE_COUNT_OFFSET,
        1,
    );
    word(
        &mut quest,
        pangya_data::CLIENT_PAK_QUEST_OBJECTIVES_OFFSET,
        0x7480_0001,
    );
    word(
        &mut quest,
        pangya_data::CLIENT_PAK_QUEST_REWARDS_OFFSET,
        0x1a00_0011,
    );
    word(
        &mut quest,
        pangya_data::CLIENT_PAK_QUEST_REWARDS_OFFSET + 8,
        50,
    );
    manifest += &client_table(
        &base,
        "quest_item.bin",
        "quest_item",
        pangya_data::CLIENT_PAK_QUEST_RECORD_BYTES,
        &[quest],
    );
    let mut stuff = client_record(
        0x7480_0001,
        pangya_data::CLIENT_PAK_QUEST_STUFF_RECORD_BYTES,
    );
    word(
        &mut stuff,
        pangya_data::CLIENT_PAK_QUEST_STUFF_ENTRIES_OFFSET,
        0x6c40_0004,
    );
    word(
        &mut stuff,
        pangya_data::CLIENT_PAK_QUEST_STUFF_ENTRIES_OFFSET + 20,
        1,
    );
    manifest += &client_table(
        &base,
        "quest_stuff.bin",
        "quest_stuff",
        pangya_data::CLIENT_PAK_QUEST_STUFF_RECORD_BYTES,
        &[stuff],
    );
    fs::write(base.join("manifest.toml"), manifest).expect("manifest");
    let catalog = Catalog::load(&base, Path::new("manifest.toml")).expect("pak catalog");
    assert_eq!(
        catalog.part_stat_slots(ItemTypeId::new(0x0800_081a)),
        Some([0, 0, 0, 1, 1])
    );
    let quest = catalog.quest(ItemTypeId::new(0x7800_0004)).expect("quest");
    assert_eq!(quest.difficulty, 3);
    assert_eq!(quest.objectives, vec![ItemTypeId::new(0x7480_0001)]);
    assert_eq!(quest.rewards, vec![(0x1a00_0011, 50)]);
    assert_eq!(
        catalog.quest_stuff(ItemTypeId::new(0x7480_0001)),
        Some(vec![(0x6c40_0004, 1)])
    );
    assert_eq!(catalog.daily_quests().len(), 1);
    fs::remove_dir_all(base).expect("cleanup");
}

#[test]
fn pak_achievement_and_course_tables_read_their_own_layout() {
    let base = std::env::temp_dir().join(format!("pangya-catalog-ach-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).expect("temp");
    let word = |record: &mut Vec<u8>, offset: usize, value: u32| {
        record[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    };
    let mut manifest = String::from("manifest_version = 3\n\n");
    for (filename, kind, type_id) in [
        ("character.bin", "character", 0x0400_0000),
        ("club_set.bin", "club_set", 0x1000_0000),
        ("ball.bin", "ball", 0x1400_0000),
    ] {
        manifest += &client_table(&base, filename, kind, 16, &[client_record(type_id, 16)]);
    }
    // Shaped like the PAK's first row: nine objectives listed highest first, the last of them
    // the base whose counter the others accumulate into.
    let mut achievement = client_record(0x4c00_0001, pangya_data::CLIENT_ACHIEVEMENT_RECORD_BYTES);
    word(
        &mut achievement,
        pangya_data::CLIENT_ACHIEVEMENT_BASE_OBJECTIVE_OFFSET,
        0x7480_02bc,
    );
    for (slot, objective) in (0x7480_02bc..=0x7480_02c4_u32).rev().enumerate() {
        word(
            &mut achievement,
            pangya_data::CLIENT_ACHIEVEMENT_OBJECTIVES_OFFSET + 4 * slot,
            objective,
        );
    }
    let mut unbased = client_record(0x4c00_0002, pangya_data::CLIENT_ACHIEVEMENT_RECORD_BYTES);
    word(
        &mut unbased,
        pangya_data::CLIENT_ACHIEVEMENT_OBJECTIVES_OFFSET,
        0x7480_0300,
    );
    let empty = client_record(0x4c00_0003, pangya_data::CLIENT_ACHIEVEMENT_RECORD_BYTES);
    manifest += &client_table(
        &base,
        "achievement.bin",
        "achievement",
        pangya_data::CLIENT_ACHIEVEMENT_RECORD_BYTES,
        &[achievement, unbased, empty],
    );
    let mut course = client_record(0x2800_0002, pangya_data::CLIENT_PAK_COURSE_RECORD_BYTES);
    let pars = [4, 3, 4, 4, 5, 4, 3, 4, 5, 4, 5, 4, 3, 4, 4, 3, 5, 4];
    let at = pangya_data::CLIENT_PAK_COURSE_HOLE_PARS_OFFSET;
    course[at..at + 18].copy_from_slice(&pars);
    // Three stars with a difficulty flag in the high nibble, and a 1.1 Pang rate.
    course[pangya_data::CLIENT_PAK_COURSE_STAR_OFFSET] = 0x23;
    let at = pangya_data::CLIENT_PAK_COURSE_PANG_RATE_OFFSET;
    course[at..at + 4].copy_from_slice(&1.1_f32.to_le_bytes());
    let placeholder = client_record(0x2800_0011, pangya_data::CLIENT_PAK_COURSE_RECORD_BYTES);
    manifest += &client_table(
        &base,
        "course.bin",
        "course",
        pangya_data::CLIENT_PAK_COURSE_RECORD_BYTES,
        &[course, placeholder],
    );
    fs::write(base.join("manifest.toml"), manifest).expect("manifest");
    let catalog = Catalog::load(&base, Path::new("manifest.toml")).expect("pak catalog");
    let achievements = catalog.achievements();
    assert_eq!(achievements.len(), 2, "an objective-less row is skipped");
    assert_eq!(achievements[0].type_id, ItemTypeId::new(0x4c00_0001));
    assert_eq!(
        achievements[0].base_objective,
        Some(ItemTypeId::new(0x7480_02bc))
    );
    assert_eq!(
        achievements[0].objectives.first(),
        Some(&ItemTypeId::new(0x7480_02c4))
    );
    assert_eq!(achievements[0].objectives.len(), 9);
    assert_eq!(achievements[1].base_objective, None);
    assert_eq!(catalog.course_hole_pars(2), Some(pars));
    assert_eq!(catalog.course_hole_pars(0x11), None, "placeholder row");
    assert_eq!(catalog.course_hole_pars(5), None, "absent row");
    let reward = catalog.course_reward(2);
    assert_eq!(reward.star_num, 3, "low nibble only");
    assert!((reward.pang_rate() - 1.1).abs() < f32::EPSILON);
    assert_eq!(reward.clear_bonus, 55, "Sepia Wind");
    assert_eq!(
        catalog.course_reward(5),
        pangya_domain::RetailCourseReward::plain(5),
        "absent row"
    );
    fs::remove_dir_all(base).expect("cleanup");
}

#[test]
fn pak_caddie_table_names_monthly_fees() {
    let base = std::env::temp_dir().join(format!("pangya-catalog-caddie-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).expect("temp");
    let mut manifest = String::from("manifest_version = 3\n\n");
    for (filename, kind, type_id) in [
        ("character.bin", "character", 0x0400_0000),
        ("club_set.bin", "club_set", 0x1000_0000),
        ("ball.bin", "ball", 0x1400_0000),
    ] {
        manifest += &client_table(&base, filename, kind, 16, &[client_record(type_id, 16)]);
    }
    let width = pangya_data::CLIENT_PAK_CADDIE_RECORD_BYTES;
    let at = pangya_data::CLIENT_PAK_CADDIE_MONTHLY_FEE_OFFSET;
    let mut pippin = client_record(0x1c00_0010, width);
    pippin[at..at + 4].copy_from_slice(&30_000_u32.to_le_bytes());
    let papel = client_record(0x1c00_0000, width);
    manifest += &client_table(&base, "caddie.bin", "caddie", width, &[papel, pippin]);
    fs::write(base.join("manifest.toml"), manifest).expect("manifest");
    let catalog = Catalog::load(&base, Path::new("manifest.toml")).expect("caddie catalog");
    assert_eq!(
        catalog.caddie_monthly_fees(),
        std::collections::BTreeMap::from([(0x1c00_0010, 30_000)]),
        "a permanent caddie has no fee"
    );
    fs::remove_dir_all(base).expect("cleanup");
}

/// Cadie's Magic Box tables are rows without type ids, read at their real widths (140 and 16).
#[test]
fn magic_box_tables_read_recipes_by_index_and_draws_by_box() {
    let base = std::env::temp_dir().join(format!("pangya-catalog-magic-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).expect("temp");
    let mut manifest = String::from("manifest_version = 3\n\n");
    for (filename, kind, type_id) in [
        ("character.bin", "character", 0x0400_0000),
        ("club_set.bin", "club_set", 0x1000_0000),
        ("ball.bin", "ball", 0x1400_0000),
    ] {
        manifest += &client_table(&base, filename, kind, 16, &[client_record(type_id, 16)]);
    }
    let words = |values: &[(usize, u32)], size: usize| {
        let mut row = vec![0_u8; size];
        for &(offset, value) in values {
            row[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
        }
        row
    };
    let width = pangya_data::CLIENT_MAGIC_BOX_RECORD_BYTES;
    // Shaped like the PAK's first row: two 0x18 items and two parts make one part.
    let fixed = words(
        &[
            (0, 1),
            (4, 1),
            (24, 0x4000_0014),
            (28, 1),
            (32, 0x4000_0016),
            (36, 0x1800_000e),
            (48, 1),
            (52, 2),
        ],
        width,
    );
    let mut dated = words(
        &[(0, 2), (4, 1), (24, 0x1a00_00c2), (28, 1), (64, 0)],
        width,
    );
    // 2014-08-21 08:00 to 2016-06-07 23:59 as SYSTEMTIMEs.
    for (offset, fields) in [
        (108, [2014_u16, 8, 0, 21, 8, 0, 0, 0]),
        (124, [2016, 6, 0, 7, 23, 59, 0, 0]),
    ] {
        for (index, field) in fields.into_iter().enumerate() {
            dated[offset + 2 * index..offset + 2 * index + 2].copy_from_slice(&field.to_le_bytes());
        }
    }
    let random = words(
        &[(0, 3), (4, 1), (32, 0x1a00_00f0), (48, 5), (64, 2)],
        width,
    );
    manifest += &client_table(
        &base,
        "magic_box.bin",
        "caddie_magic_box",
        width,
        &[fixed, dated, random],
    );
    let draws = [
        (2, 0x0800_0001, 1, 10),
        (4, 0x0800_0002, 1, 99),
        (2, 0x0800_0003, 2, 30),
    ]
    .map(|(id, type_id, quantity, rate)| {
        words(&[(0, id), (4, type_id), (8, quantity), (12, rate)], 16)
    });
    manifest += &client_table(
        &base,
        "magic_box_random.bin",
        "caddie_magic_box_random",
        pangya_data::CLIENT_MAGIC_BOX_DRAW_RECORD_BYTES,
        &draws,
    );
    fs::write(base.join("manifest.toml"), manifest).expect("manifest");
    let catalog = Catalog::load(&base, Path::new("manifest.toml")).expect("magic box catalog");
    let recipe = catalog.magic_box_recipe(0).expect("first recipe");
    assert_eq!(recipe.sequence, 1);
    assert_eq!(recipe.receive, (0x4000_0014, 1));
    assert_eq!(
        recipe.ingredients,
        [(0x4000_0016, 1), (0x1800_000e, 2), (0, 0), (0, 0)]
    );
    assert!(
        recipe.available_at(0),
        "an undated recipe is always offered"
    );
    let dated = catalog.magic_box_recipe(1).expect("dated recipe");
    assert_eq!(dated.available_from, Some(1_408_608_000));
    assert!(!dated.available_at(1_800_000_000), "the window has closed");
    assert!(dated.available_at(1_450_000_000));
    assert_eq!(catalog.magic_box_recipe(2).expect("random").random_box, 2);
    assert_eq!(catalog.magic_box_recipe(3), None);
    assert_eq!(
        catalog.magic_box_draws(2),
        vec![(0x0800_0001, 1, 10), (0x0800_0003, 2, 30)]
    );
    fs::remove_dir_all(base).expect("cleanup");
}

#[test]
fn level_up_prizes_are_read_by_level_and_skip_empty_slots() {
    let base = std::env::temp_dir().join(format!("pangya-catalog-level-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).expect("temp");
    let mut manifest = String::from("manifest_version = 3\n\n");
    for (filename, kind, type_id) in [
        ("character.bin", "character", 0x0400_0000),
        ("club_set.bin", "club_set", 0x1000_0000),
        ("ball.bin", "ball", 0x1400_0000),
    ] {
        manifest += &client_table(&base, filename, kind, 16, &[client_record(type_id, 16)]);
    }
    let width = pangya_data::CLIENT_LEVEL_UP_PRIZE_RECORD_BYTES;
    // `active:u8, name[33], level:u16, typeid[2], qntd[2], time[2], description[132]`.
    let row = |active: u8, level: u16, prizes: [(u32, u32, u32); 2]| {
        let mut row = vec![0_u8; width];
        row[0] = active;
        row[34..36].copy_from_slice(&level.to_le_bytes());
        for (slot, (type_id, quantity, time)) in prizes.into_iter().enumerate() {
            row[36 + 4 * slot..40 + 4 * slot].copy_from_slice(&type_id.to_le_bytes());
            row[44 + 4 * slot..48 + 4 * slot].copy_from_slice(&quantity.to_le_bytes());
            row[52 + 4 * slot..56 + 4 * slot].copy_from_slice(&time.to_le_bytes());
        }
        row
    };
    manifest += &client_table(
        &base,
        "level_up_prize.bin",
        "level_up_prize",
        width,
        &[
            row(1, 0, [(0, 0, 0), (0, 0, 0)]),
            row(1, 1, [(0x1800_0008, 10, 0), (0x1800_0007, 10, 0)]),
            row(1, 3, [(0x1a00_0011, 60, 0), (0, 0, 0)]),
            row(1, 13, [(0x4000_0003, 1, 4), (0x1400_0001, 18, 0)]),
            row(0, 14, [(0x1a00_0010, 500, 0), (0, 0, 0)]),
        ],
    );
    fs::write(base.join("manifest.toml"), manifest).expect("manifest");
    let catalog = Catalog::load(&base, Path::new("manifest.toml")).expect("level-up catalog");
    let prize = |type_id, quantity, time| pangya_data::LevelUpPrize {
        type_id,
        quantity,
        time,
    };
    assert!(catalog.level_up_prizes(0).is_empty());
    assert_eq!(
        catalog.level_up_prizes(1),
        [prize(0x1800_0008, 10, 0), prize(0x1800_0007, 10, 0)]
    );
    assert_eq!(catalog.level_up_prizes(3), [prize(0x1a00_0011, 60, 0)]);
    assert_eq!(catalog.level_up_prizes(13)[0], prize(0x4000_0003, 1, 4));
    assert!(catalog.level_up_prizes(14).is_empty(), "inactive row");
    assert!(catalog.level_up_prizes(2).is_empty(), "absent level");
    fs::remove_dir_all(&base).expect("cleanup");
}

/// Issue #162: both `Card.iff` generations read the same card. The PAK tables the server deploys
/// use 360-byte records whose fields sit 16 bytes later than in the U.S. base table's 336-byte
/// ones; reading only the latter made every card lookup fail on a deployed catalog.
#[test]
fn cards_read_in_both_card_table_generations() {
    use pangya_data::{CardKind, CardRarity};
    let layouts = [
        (
            "us",
            pangya_data::CLIENT_CARD_RECORD_BYTES,
            pangya_data::CLIENT_CARD_RARITY_OFFSET,
            pangya_data::CLIENT_CARD_VOLUME_OFFSET,
            pangya_data::CLIENT_CARD_EFFECT_OFFSET,
            pangya_data::CLIENT_CARD_MINUTES_OFFSET,
        ),
        (
            "pak",
            pangya_data::CLIENT_PAK_CARD_RECORD_BYTES,
            pangya_data::CLIENT_PAK_CARD_RARITY_OFFSET,
            pangya_data::CLIENT_PAK_CARD_VOLUME_OFFSET,
            pangya_data::CLIENT_PAK_CARD_EFFECT_OFFSET,
            pangya_data::CLIENT_PAK_CARD_MINUTES_OFFSET,
        ),
    ];
    for (tag, width, rarity, volume, effect, minutes) in layouts {
        let base =
            std::env::temp_dir().join(format!("pangya-catalog-cards-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).expect("temp");
        let card = |type_id: u32, fields: &[(usize, &[u8])]| {
            let mut row = client_record(type_id, width);
            for (at, bytes) in fields {
                row[*at..*at + bytes.len()].copy_from_slice(bytes);
            }
            row
        };
        let mut manifest = String::from("manifest_version = 3\n\n");
        manifest += &client_table(
            &base,
            "character.bin",
            "character",
            16,
            &[client_record(0x0400_0000, 16)],
        );
        manifest += &client_table(
            &base,
            "club_set.bin",
            "club_set",
            16,
            &[client_record(0x1000_0000, 16)],
        );
        manifest += &client_table(
            &base,
            "ball.bin",
            "ball",
            16,
            &[client_record(0x1400_0000, 16)],
        );
        let rows = [
            // Lolo (SC): a secret-rarity caddie card in book 4, +8 yards on a power shot.
            card(
                0x7c40_0013,
                &[
                    (rarity, &[3]),
                    (volume, &4_u16.to_le_bytes()),
                    (effect, &[5, 0, 8, 0]),
                ],
            ),
            // Cocoa's Sweetness: a special card that runs for 120 minutes.
            card(
                0x7c80_0003,
                &[(effect, &[2, 0, 10, 0]), (minutes, &120_u16.to_le_bytes())],
            ),
            // A card pack: never drawable.
            card(0x7cc0_0000, &[]),
        ];
        manifest += &client_table(&base, "card.bin", "card", width, &rows);
        fs::write(base.join("manifest.toml"), manifest).expect("manifest");
        let catalog = Catalog::load(&base, Path::new("manifest.toml")).expect("card catalog");
        let lolo = catalog.card(ItemTypeId::new(0x7c40_0013)).expect(tag);
        assert_eq!(
            (
                lolo.kind,
                lolo.rarity,
                lolo.volume,
                lolo.effect,
                lolo.effect_amount
            ),
            (CardKind::Caddie, CardRarity::Secret, 4, 5, 8),
            "{tag}"
        );
        let cocoa = catalog.card(ItemTypeId::new(0x7c80_0003)).expect(tag);
        assert_eq!(
            (cocoa.kind, cocoa.minutes),
            (CardKind::Special, 120),
            "{tag}"
        );
        let drawable: Vec<_> = catalog.drawable_cards().map(|(id, _)| id.get()).collect();
        assert_eq!(drawable, [0x7c40_0013, 0x7c80_0003], "{tag}");
        fs::remove_dir_all(&base).expect("cleanup");
    }
}
