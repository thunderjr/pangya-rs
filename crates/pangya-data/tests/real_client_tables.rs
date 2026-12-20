//! Loads the real client tables a shop publish ships, so a layout or tag assumption that only
//! synthetic fixtures satisfy fails here instead of on the server.
//!
//! The tables are extracted at test time from the authored client archive (a ZIP of `.iff`
//! tables) named by `PANGYA_CLIENT_IFF_ARCHIVE`, or `local-data/custom-shop/console/pangya_gb.iff`
//! below the workspace. Client data is never committed: when the archive is absent the test
//! reports that and passes.

use std::{
    fs,
    io::Read as _,
    path::{Path, PathBuf},
};

use pangya_data::Catalog;
use sha2::{Digest as _, Sha256};

/// The tables `scripts/author-client-iff.py` ships, with their manifest kinds.
const SHIPPED_TABLES: &[(&str, &str)] = &[
    ("Character.iff", "character"),
    ("ClubSet.iff", "club_set"),
    ("Ball.iff", "ball"),
    ("Item.iff", "consumable"),
    ("Part.iff", "character_part"),
    ("Course.iff", "course"),
    ("Caddie.iff", "caddie"),
    ("CaddieItem.iff", "caddie_item"),
    ("Mascot.iff", "mascot"),
    ("Card.iff", "card"),
    ("Furniture.iff", "furniture"),
    ("Skin.iff", "skin"),
    ("HairStyle.iff", "hair_style"),
    ("SetItem.iff", "set_item"),
    ("Enchant.iff", "enchant"),
    ("QuestItem.iff", "quest_item"),
    ("QuestStuff.iff", "quest_stuff"),
    ("Achievement.iff", "achievement"),
    ("CadieMagicBox.iff", "caddie_magic_box"),
    ("CadieMagicBoxRandom.iff", "caddie_magic_box_random"),
    (
        "ClubSetWorkShopLevelUpLimit.iff",
        "club_workshop_level_limit",
    ),
    ("ClubSetWorkShopLevelUpProb.iff", "club_workshop_level_prob"),
    ("ClubSetWorkShopRankUpExp.iff", "club_workshop_rank_exp"),
    ("CutinInfomation.iff", "cut_in_information"),
    ("CharacterMastery.iff", "character_mastery"),
    ("PointShop.iff", "point_shop"),
    ("AuxPart.iff", "aux_part"),
    ("Ability.iff", "ability"),
    ("GrandPrixData.iff", "grand_prix_data"),
    ("GrandPrixConditionEquip.iff", "grand_prix_condition_equip"),
    ("GrandPrixRankReward.iff", "grand_prix_rank_reward"),
    ("GrandPrixSpecialHole.iff", "grand_prix_special_hole"),
    ("GrandPrixAIOptionalData.sff", "grand_prix_ai_optional_data"),
    ("LevelUpPrizeItem.iff", "level_up_prize"),
    ("TimeLimitItem.iff", "time_limit_item"),
];

fn archive_path() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("PANGYA_CLIENT_IFF_ARCHIVE") {
        return Some(PathBuf::from(path));
    }
    let default = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../local-data/custom-shop/console/pangya_gb.iff");
    default.is_file().then_some(default)
}

fn u16_at(bytes: &[u8], at: usize) -> usize {
    usize::from(u16::from_le_bytes([bytes[at], bytes[at + 1]]))
}

fn u32_at(bytes: &[u8], at: usize) -> usize {
    usize::try_from(u32::from_le_bytes(
        bytes[at..at + 4].try_into().expect("four bytes"),
    ))
    .expect("fits")
}

/// Reads one member of a ZIP archive (stored or deflated) by name.
fn zip_member(archive: &[u8], name: &str) -> Option<Vec<u8>> {
    let end = (0..archive.len().saturating_sub(21))
        .rev()
        .find(|&at| archive[at..at + 4] == [0x50, 0x4b, 0x05, 0x06])?;
    let entries = u16_at(archive, end + 10);
    let mut at = u32_at(archive, end + 16);
    for _ in 0..entries {
        assert_eq!(
            archive[at..at + 4],
            [0x50, 0x4b, 0x01, 0x02],
            "central directory"
        );
        let method = u16_at(archive, at + 10);
        let compressed = u32_at(archive, at + 20);
        let name_len = u16_at(archive, at + 28);
        let extra_len = u16_at(archive, at + 30);
        let comment_len = u16_at(archive, at + 32);
        let local = u32_at(archive, at + 42);
        let member = &archive[at + 46..at + 46 + name_len];
        at += 46 + name_len + extra_len + comment_len;
        if member != name.as_bytes() {
            continue;
        }
        let data = local + 30 + u16_at(archive, local + 26) + u16_at(archive, local + 28);
        let raw = &archive[data..data + compressed];
        return Some(match method {
            0 => raw.to_vec(),
            8 => {
                let mut out = Vec::new();
                flate2::read::DeflateDecoder::new(raw)
                    .read_to_end(&mut out)
                    .expect("inflate");
                out
            }
            other => panic!("unsupported zip method {other}"),
        });
    }
    None
}

#[test]
fn the_shipped_client_tables_load() {
    let Some(archive_path) = archive_path() else {
        eprintln!("no client archive; set PANGYA_CLIENT_IFF_ARCHIVE to run this check");
        return;
    };
    let archive = fs::read(&archive_path).expect("archive");
    let base = std::env::temp_dir().join(format!("pangya-real-tables-{}", std::process::id()));
    let _ = fs::remove_dir_all(&base);
    fs::create_dir_all(&base).expect("temp");
    let mut manifest = String::from("manifest_version = 3\n\n");
    for (filename, kind) in SHIPPED_TABLES {
        let bytes = zip_member(&archive, filename).unwrap_or_else(|| panic!("{filename} missing"));
        let count = u16_at(&bytes, 0);
        // The U.S. PAK ships `TimeLimitItem.iff` empty; the publish leaves an empty optional
        // table out of the manifest (`OPTIONAL_SERVER_TABLES` in `author-client-iff.py`).
        if count == 0 && *filename == "TimeLimitItem.iff" {
            continue;
        }
        let binding = u16_at(&bytes, 2);
        let version = u32_at(&bytes, 4);
        let record_size = (bytes.len() - 8) / count;
        let digest: String = Sha256::digest(&bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        fs::write(base.join(filename), &bytes).expect("table");
        manifest += &format!(
            "[[files]]\nfilename = \"{filename}\"\nsha256 = \"{digest}\"\nkind = \"{kind}\"\n\
             count = {count}\nbinding = {binding}\nversion = {version}\n\
             record_size = {record_size}\n\n"
        );
    }
    fs::write(base.join("manifest.toml"), manifest).expect("manifest");
    let failures: Vec<_> = Catalog::check_files(&base, Path::new("manifest.toml"))
        .expect("manifest")
        .into_iter()
        .filter_map(|(file, kind, result)| result.err().map(|error| (file, kind, error)))
        .collect();
    assert!(failures.is_empty(), "tables that fail: {failures:?}");
    let catalog = Catalog::load(&base, Path::new("manifest.toml")).expect("the shipped set loads");
    // The PAK holds 200 achievements tracking 1,532 objectives.
    let achievements = catalog.achievements();
    assert_eq!(achievements.len(), 200);
    assert_eq!(
        achievements
            .iter()
            .map(|achievement| achievement.objectives.len())
            .sum::<usize>(),
        1532
    );
    assert!(!catalog.daily_quests().is_empty());
    // ClubSet.iff at the PAK's 236-byte width: Air Knight's stats, ceilings and workshop.
    let air_knight = catalog
        .club_set(pangya_domain::ItemTypeId::new(0x1000_0000))
        .expect("Air Knight");
    assert_eq!(air_knight.base, [6, 6, 4, 3, 3]);
    assert_eq!(air_knight.slots, [8, 9, 8, 3, 3]);
    assert_eq!(air_knight.workshop_type, -1);
    assert_eq!(air_knight.mastery_rate, 1.5);
    let second = catalog
        .club_set(pangya_domain::ItemTypeId::new(0x1000_0001))
        .expect("Air Knight 2");
    assert_eq!(second.workshop_type, 0);
    assert_eq!((second.rank_exp_type, second.transformable), (0, true));
    // SY Afterburner: a rank S bonus on spin, priced by rank-up row 2.
    let afterburner = catalog
        .club_set(pangya_domain::ItemTypeId::new(0x1000_0005))
        .expect("SY Afterburner");
    assert_eq!((afterburner.rank_s_stat, afterburner.rank_exp_type), (3, 2));
    // Equipment stats for loadout totals, anchored on rows whose descriptions state them.
    let id = pangya_domain::ItemTypeId::new;
    assert_eq!(
        catalog.character_base_stats(id(0x0400_0000)),
        Some([9, 11, 6, 2, 2])
    );
    assert_eq!(catalog.part_stats(id(0x0800_6007)), Some([1, 0, 0, 0, 0]));
    assert_eq!(catalog.caddie_stats(id(0x1c00_0001)), Some([2, 0, 0, 0, 0]));
    // Power Ring: +1 power; The Eon Ring: a slot in every stat; Crimson Ring: "drive 4y further".
    let ring = |type_id| catalog.aux_part_stats(id(type_id)).expect("ring");
    assert_eq!(ring(0x7000_0000).stats, [1, 0, 0, 0, 0]);
    assert_eq!(ring(0x7001_0082).slots, [1, 1, 1, 1, 1]);
    assert_eq!(ring(0x7001_0080).power_drive, 4);
    // Ember: "+1 to all your stats"; Wikky (P): "increases your Drive by 2 yards".
    let mascot = |type_id| catalog.mascot_stats(id(type_id)).expect("mascot");
    assert_eq!(
        mascot(0x4000_001e),
        pangya_data::MascotStats {
            stats: [1; 5],
            power_drive: 0
        }
    );
    assert_eq!(
        mascot(0x4000_0014),
        pangya_data::MascotStats {
            stats: [0; 5],
            power_drive: 2
        }
    );
    // Pippin (N): +1 yard; Lolo (SC): +8 yards on a power shot; Nuri (SC): two control and one
    // spin slot.
    let card = |type_id| catalog.card_stats(id(type_id)).expect("card");
    assert_eq!((card(0x7c40_0004).effect, card(0x7c40_0004).amount), (2, 1));
    assert_eq!((card(0x7c40_0013).effect, card(0x7c40_0013).amount), (5, 8));
    assert_eq!(card(0x7c00_0002).slots, [0, 2, 0, 1, 0]);
    // Ability.iff: the diamond rings' drive bonus is one side of a switch; the Hybrid Ring's
    // +2 yards sits beside a power-gauge ability and is not switched.
    assert!(catalog.has_abilities());
    let switched = |type_id| {
        catalog
            .item_ability(id(type_id))
            .is_some_and(|ability| ability.drive_is_switched())
    };
    assert!(switched(0x7021_0000) && switched(0x7021_0001) && switched(0x7021_0005));
    assert!(!switched(0x7001_0010));
    assert_eq!(
        catalog
            .item_ability(id(0x7001_0084))
            .expect("Link EX")
            .types,
        [9, 13, 13]
    );
    assert_eq!(
        catalog.item_ability(id(0x7001_0080)),
        None,
        "the Crimson Ring has none"
    );
    // Retail consumable packs: Auto Caliper sells 200 units and Time Booster 300 at one price
    // (`Item.iff` `c[0]`), and no listed pack outgrows the consumable stack.
    assert_eq!(catalog.retail_pack_quantity(id(0x1a00_0040)), 200);
    assert_eq!(catalog.retail_pack_quantity(id(0x1a00_0011)), 300);
    assert_eq!(catalog.retail_pack_quantity(id(0x1a00_020f)), 1);
    let oversized: Vec<_> = catalog
        .records()
        .filter(|(kind, record)| {
            *kind == pangya_data::CatalogKind::Consumable
                && record
                    .client_shop()
                    .is_some_and(pangya_data::ClientShopRow::listed)
                && catalog.retail_pack_quantity(record.type_id)
                    > pangya_data::CLIENT_CONSUMABLE_MAX_STACK
        })
        .map(|(_, record)| record.type_id)
        .collect();
    assert!(oversized.is_empty(), "packs above the stack: {oversized:?}");
    // Part.iff card slots (`character_slot`, `flag_caddie_card_slot`, `npc_slot`).
    let slots = |type_id| catalog.part_card_slots(id(type_id)).expect("part");
    assert_eq!(
        slots(0x0818_40e7),
        pangya_data::PartCardSlots {
            character: 2,
            caddie: 1,
            npc: 1
        },
        "Snow Black Hair Skirt (Arin)"
    );
    assert_eq!(slots(0x0802_2806).caddie, 1, "Blue Star Headset (N)");
    assert_eq!(slots(0x0800_6007), pangya_data::PartCardSlots::default());
    // Issue #162: the shipped 360-byte Card.iff reads through `card()`. Lolo (SC) is a secret
    // caddie card in book 4; Cocoa's Sweetness runs 120 minutes; packs are never drawable.
    let lolo = catalog.card(id(0x7c40_0013)).expect("Lolo (SC)");
    assert_eq!(
        (lolo.rarity, lolo.volume, lolo.effect, lolo.effect_amount),
        (pangya_data::CardRarity::Secret, 4, 5, 8)
    );
    assert_eq!(
        catalog
            .card(id(0x7c80_0003))
            .expect("Cocoa's Sweetness")
            .minutes,
        120
    );
    assert!(catalog.drawable_cards().count() > 100);
    // Wingtross Evo-Knight's family: five sets, one per rank from slots adding to 35 to 55.
    let family = catalog.club_set_family(pangya_domain::ItemTypeId::new(0x1000_005d));
    assert_eq!(
        family
            .iter()
            .map(|club| club.type_id.get())
            .collect::<Vec<_>>(),
        vec![
            0x1000_005d,
            0x1000_0062,
            0x1000_0065,
            0x1000_0068,
            0x1000_006b
        ]
    );
    // The club workshop tables, positional at 20, 24 and 28 bytes.
    assert_eq!(
        catalog.club_workshop_level_limit(0, 0),
        Some([14, 12, 12, 5, 5])
    );
    assert_eq!(
        catalog.club_workshop_level_weights(0),
        Some([500, 200, 800, 500, 600])
    );
    assert_eq!(
        catalog.club_workshop_rank_exp(3),
        Some([0, 1200, 5300, 17600, 35000, 90000])
    );
    // The owner's first session bought Max and the Winter Coat Set: both must be sold, and
    // every content of the set must be a catalog item.
    let max = catalog
        .shop_offer(pangya_domain::ItemTypeId::new(0x0400_0004))
        .expect("Max is on sale");
    assert_eq!(max.pang_price(), Some(10_000));
    let set = pangya_domain::ItemTypeId::new(0x2440_0016);
    assert!(catalog.shop_offer(set).is_some(), "the set is on sale");
    let contents = catalog.set_item_contents(set).expect("set contents");
    assert_eq!(contents.len(), 5);
    assert!(contents.iter().all(|(type_id, _)| {
        catalog
            .item_definition(pangya_domain::ItemTypeId::new(*type_id))
            .is_some()
    }));
    // 1,248 Magic Box recipes numbered 1..=1248, and the random ones draw from their box.
    let last = catalog.magic_box_recipe(1247).expect("last recipe");
    assert_eq!(last.sequence, 1248);
    assert_eq!(catalog.magic_box_recipe(1248), None);
    let random = (0..1248)
        .filter_map(|index| catalog.magic_box_recipe(index))
        .find(|recipe| recipe.random_box != 0)
        .expect("a random recipe");
    assert!(!catalog.magic_box_draws(random.random_box).is_empty());
    // The legacy Tiki shop: five of 0x1800002C for three points; a Cowboy Hat hands in one for
    // one point; a priced shop item with no Tiki block is worth nothing.
    assert_eq!(
        catalog.point_shop_offer(0x1800_002c),
        Some(pangya_data::PointShopOffer {
            type_id: 0x1800_002c,
            points: 3,
            quantity: 5
        })
    );
    assert_eq!(
        catalog.tiki_exchange(pangya_domain::ItemTypeId::new(0x0800_0800)),
        Some(pangya_data::TikiExchange {
            items_per_lot: 1,
            points_per_lot: 1
        })
    );
    // Blue Cowboy Hat recycles into 3,000 mileage, a 1,500-3,000 bonus at weight 100, for 200
    // pang, as a Cookie item.
    assert_eq!(
        catalog.tiki_block(pangya_domain::ItemTypeId::new(0x0800_0802)),
        Some(pangya_data::TikiBlock {
            items_per_lot: 1,
            points_per_lot: 3,
            mileage: 3_000,
            bonus_prob: 100,
            bonus_min: 1_500,
            bonus_max: 3_000,
            kind: 2,
            tiki_pang: 200,
        })
    );
    assert_eq!(
        catalog.tiki_exchange(pangya_domain::ItemTypeId::new(0x1c00_001b)),
        None,
        "caddies carry no Tiki block"
    );
    // Nuri's mastery: ten steps, the first needing two of item 0x1A0002A6, the second one more
    // a QuestStuff objective, the third level 11.
    let mastery = catalog.character_mastery(0x0400_0000);
    assert_eq!(mastery.len(), 10);
    assert_eq!(
        (mastery[0].seq, mastery[0].conditions[0]),
        (1, (0x1a00_02a6, 2))
    );
    assert_eq!(mastery[1].conditions[1], (0x7480_0330, 1));
    assert_eq!((mastery[2].seq, mastery[2].level), (3, 11));
    // Power Cut In (N): Nuri's power-shot cut-in, three layers, six frames.
    let cut_in = catalog.cut_in(0x3940_0000).expect("Power Cut In (N)");
    assert_eq!(
        (
            cut_in.condition,
            cut_in.sector,
            cut_in.character,
            cut_in.duration
        ),
        (1, 1, 0, 6)
    );
    assert!(cut_in.images[0].0.starts_with(b"Layer_Nuri01.PNG\0"));
    assert!(
        catalog.cut_in(0x3940_0000).is_some()
            && catalog
                .shop_offer(pangya_domain::ItemTypeId::new(0x3940_0000))
                .is_none_or(|offer| offer.kind == pangya_domain::ItemKind::Skin),
        "the cut-in table does not take the skin's type id"
    );
    // The rows a real session failed to buy: a caddie, a mascot and a hair dye are all on sale,
    // and Rising Phoenix Dye (M) recolours Max (character 4) to colour 3.
    for (type_id, kind) in [
        (0x1c00_001b, pangya_domain::ItemKind::Caddie),
        (0x4000_001f, pangya_domain::ItemKind::Mascot),
        (0x3e00_001c, pangya_domain::ItemKind::HairStyle),
    ] {
        // On sale in the client's shop, in whichever currency its row carries: an archive
        // authored before the currency bit was written keeps the retail Cookie rows.
        let offer = catalog
            .item_definition(pangya_domain::ItemTypeId::new(type_id))
            .filter(|definition| definition.price().is_some())
            .unwrap_or_else(|| panic!("{type_id:#x} is on sale"));
        assert_eq!(offer.kind, kind);
    }
    // Rings (issue #25): Power Ring is an aux part, and like every U.S. ring it ships at the
    // "not sold" sentinel until an operator lists it.
    // Grand Prix (issue #16): the first Rookie event is a three-hole instance on Blue Lagoon
    // with a one-ticket entry, and the second needs the first cleared.
    let rookie = catalog
        .grand_prix_event(0x100)
        .expect("first Rookie Grand Prix");
    assert_eq!(&*rookie.name, "Control Practice Tournament");
    assert!(rookie.is_rookie_instance());
    assert_eq!(
        (rookie.course, rookie.hole_count, rookie.ticket),
        (0, 3, (0x1a00_0264, 1))
    );
    assert!(!rookie.locked);
    let second = catalog
        .grand_prix_event(0x200)
        .expect("second Rookie Grand Prix");
    assert!(second.locked && second.requires_clear == rookie.link);
    let scheduled = catalog
        .grand_prix_event(0x0008_1901)
        .expect("a scheduled Beginner event");
    assert_eq!(scheduled.tab(), 1);
    assert!(!scheduled.is_rookie_instance());
    assert_eq!(scheduled.start.minute, 10);
    // Its field: 990 AI golfers in nine classes, and three rank rewards on a Beginner event.
    // Level-up prizes (#125): 71 rows, levels 0-70; level 0 has none.
    assert!(catalog.level_up_prizes(0).is_empty());
    assert_eq!(
        catalog.level_up_prizes(1),
        [
            pangya_data::LevelUpPrize {
                type_id: 0x1800_0008,
                quantity: 10,
                time: 0
            },
            pangya_data::LevelUpPrize {
                type_id: 0x1800_0007,
                quantity: 10,
                time: 0
            },
        ]
    );
    assert_eq!(catalog.level_up_prizes(13)[0].time, 4);
    // A Magic Box random-box part lasts ten days; a plain part is not timed.
    assert_eq!(
        catalog.shop_time_days(pangya_domain::ItemTypeId::new(0x0801_0032)),
        Some(10)
    );
    assert_eq!(
        catalog.shop_time_days(pangya_domain::ItemTypeId::new(0x0800_081a)),
        None
    );
    // Item buffs (#26): the Sweet Yam adds 5 % experience for two hours, the Golden one 50 %,
    // when the archive carries the buff rows (the stock PAK's table is empty).
    if let Some(sweet) = catalog.time_limit_item(pangya_domain::ItemTypeId::new(0x1a00_00b3)) {
        assert_eq!(
            sweet,
            pangya_data::TimeLimitItem {
                kind: 1,
                percent: 5,
                minutes: 120
            }
        );
        assert_eq!(
            catalog
                .time_limit_item(pangya_domain::ItemTypeId::new(0x1a00_00b4))
                .map(|row| row.percent),
            Some(50)
        );
    }
    // Caddie parts (#19): prices for 1, 7, 15 and 30 days.
    assert_eq!(
        catalog.caddie_part_prices(pangya_domain::ItemTypeId::new(0x2000_2001)),
        Some([250, 750, 0, 2_000])
    );
    // Rentals (#26): a part's seven-day rental price, zero for one that cannot be rented.
    assert_eq!(
        catalog.part_rental_price(pangya_domain::ItemTypeId::new(0x0800_0802)),
        Some(15_400)
    );
    assert_eq!(
        catalog.part_rental_price(pangya_domain::ItemTypeId::new(0x0800_081a)),
        None
    );
    assert_eq!(catalog.level_up_prizes(70)[0].quantity, 1_000_000);
    let golfers = catalog.grand_prix_golfers();
    assert_eq!(golfers.len(), 990);
    assert_eq!(golfers.iter().filter(|(_, class)| *class == 1).count(), 110);
    let ranks = catalog.grand_prix_rank_rewards(0x0008_0100);
    assert_eq!(
        ranks.iter().map(|reward| reward.rank).collect::<Vec<_>>(),
        [1, 2, 3]
    );
    assert_eq!(ranks[0].items, [(0x1a00_0010, 400), (0x1a00_0273, 1)]);
    assert_eq!(ranks[0].trophy, 0x2f01_0101);
    let power_ring = catalog
        .item_definition(pangya_domain::ItemTypeId::new(0x7000_0000))
        .expect("Power Ring is cataloged");
    assert_eq!(power_ring.kind, pangya_domain::ItemKind::AuxPart);
    assert_eq!(power_ring.stacking, pangya_domain::ItemStacking::Unique);
    assert_eq!(power_ring.sale, pangya_domain::ItemSale::NotSold);
    assert_eq!(
        catalog.hair_dye(pangya_domain::ItemTypeId::new(0x3e00_001c)),
        Some(pangya_domain::HairDye {
            character_type_id: pangya_domain::ItemTypeId::new(0x0400_0004),
            colour: 3,
        })
    );
    fs::remove_dir_all(base).expect("cleanup");
}
