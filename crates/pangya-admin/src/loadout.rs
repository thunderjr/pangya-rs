//! A player's equipped loadout and the power totals a shot calculator needs, read-only.
//!
//! The shape is the one the desktop shot calculator expects (`pangya-calculator` RESEARCH.md
//! section 8.6). The totals follow SuperSS-Dev's `PlayerInfo::getSlotPower` and
//! `PlayerInfo::getExtraPower` (`Server Lib/Game Server/TYPE/player_info.cpp:1036-1260`) and
//! the slot ceilings of `getCharacterMaxSlot` / `getClubSetMaxSlot` (`:1262-1356`).
//!
//! Nothing is guessed. A term the server cannot read yet is named in `derived.missing`, the
//! totals it feeds are `null`, and `derived.complete` is `false`.
//!
//! Rings: a ring's drive bonus (`AuxPart.iff` `power_drive`) counts in `extra_power.aux`,
//! except for a ring whose `Ability.iff` row makes the bonus one side of a switch the player
//! flips shot by shot (`SWITCH_TWO_EFFECT` at rate 0); that bonus is reported apart in
//! `extra_power.aux_conditional` because it applies only to shots taken with the switch on
//! yards (`player_info.cpp:1062-1076`, `GAME/game.cpp:2791-2799`).
//!
//! This departs from SuperSS-Dev in one case: for a ring with any *other* ability, SuperSS adds
//! nothing but set-effect power (`player_info.cpp:1077-1112`), which drops the bonus of, for
//! example, the Hybrid Ring, whose U.S. description reads "adds +2 yards to your drive" next
//! to a power-gauge ability. The bonus is counted here as the item describes it. The set-effect
//! power SuperSS adds (`SetEffectTable::effect_add_power`) does not exist in the U.S. client:
//! its 56-byte `SetEffectTable.iff` rows end with the items' `active` flags, and the two sets
//! that name rings only add pixel effects, so sets contribute no yards.
//!
//! Without `Ability.iff` in the catalog, an equipped ring cannot be resolved and reports
//! `aux_part_abilities` as missing.

use axum::{
    Json,
    extract::{Path, State},
};
use pangya_data::{CardKind, Catalog, StatArray};
use pangya_domain::{
    AccountId, CHARACTER_STAT_COUNT, CharacterId, EconomyRepository, ItemTypeId, PlayerRepository,
};
use serde::Serialize;

use crate::{AdminError, AdminState, Reader};

/// The repository surface the loadout reads: player state and active special cards.
pub trait LoadoutRepository: PlayerRepository + EconomyRepository {}

impl<T: PlayerRepository + EconomyRepository> LoadoutRepository for T {}

const POWER: usize = 0;
const SPIN: usize = 3;
const CURVE: usize = 4;
/// Character card slots 1-4 sit first in [`pangya_domain::CharacterProgress::cards`], caddie
/// cards in 5-8.
const CHARACTER_CARDS: std::ops::Range<usize> = 0..4;
const CADDIE_CARDS: std::ops::Range<usize> = 4..8;

/// Card effects the totals use (SuperSS `getExtraPower` / `getSlotPower`).
const CHARACTER_CARD_MINUS_DRIVE: u16 = 1;
const CADDIE_CARD_DRIVE: u16 = 2;
const CADDIE_CARD_POWER_SHOT: u16 = 5;
const SPECIAL_CARD_POWER_SLOT: u16 = 5;
const SPECIAL_CARD_DRIVE: u16 = 27;

#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct LoadoutBody {
    account_id: i64,
    level: u8,
    character: Option<CharacterBody>,
    club_set: Option<ClubSetBody>,
    caddie: Option<CaddieBody>,
    mascot: Option<TypeIdBody>,
    ball_type_id: Option<u32>,
    derived: DerivedBody,
}

#[derive(Debug, PartialEq, Serialize)]
struct CharacterBody {
    id: i64,
    type_id: u32,
    stats: [u8; CHARACTER_STAT_COUNT],
    mastery: u32,
    part_type_ids: Vec<u32>,
    aux_part_type_ids: Vec<u32>,
    card_type_ids: Vec<u32>,
}

#[derive(Debug, PartialEq, Serialize)]
struct ClubSetBody {
    inventory_id: i64,
    type_id: u32,
    /// Catalog base stats; `null` when the club set's row cannot be read.
    base: Option<StatArray>,
    upgrades: [u8; CHARACTER_STAT_COUNT],
    workshop_stats: [i16; CHARACTER_STAT_COUNT],
}

#[derive(Debug, PartialEq, Serialize)]
struct CaddieBody {
    type_id: u32,
    /// Not tracked by the server.
    level: Option<u32>,
}

#[derive(Debug, PartialEq, Serialize)]
struct TypeIdBody {
    type_id: u32,
}

#[derive(Debug, Default, PartialEq, Serialize)]
pub(crate) struct DerivedBody {
    complete: bool,
    missing: Vec<&'static str>,
    power_slot: Option<i64>,
    spin_slot: Option<i64>,
    curve_slot: Option<i64>,
    extra_power: ExtraPowerBody,
    /// Each club's full-gauge yards with no, one and two power shots (`crate::ranges`), from
    /// `power_slot` and the extra power. `null` when either is unknown. A ring whose bonus needs
    /// its switch (`aux_conditional`) is left out.
    club_ranges: Option<Vec<crate::ranges::ClubRange>>,
}

#[derive(Debug, Default, PartialEq, Serialize)]
struct ExtraPowerBody {
    aux: Option<i64>,
    /// Drive bonus of rings that apply it only while their switch effect is on yards.
    aux_conditional: Option<i64>,
    mascot: Option<i64>,
    card: Option<i64>,
    ps_card: Option<i64>,
}

/// The equipped character as the totals need it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CharacterInputs {
    pub type_id: u32,
    /// Upgrade points (`pcl[5]`).
    pub upgrades: [u8; CHARACTER_STAT_COUNT],
    pub mastery: u32,
    pub cards: [u32; pangya_domain::CHARACTER_CARD_SLOTS],
    pub part_type_ids: [u32; 24],
    pub part_uids: [u32; 24],
    pub aux_type_ids: [u32; 5],
}

/// The equipped club set as the totals need it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ClubInputs {
    pub type_id: u32,
    pub upgrades: [u8; CHARACTER_STAT_COUNT],
    pub workshop: [i16; CHARACTER_STAT_COUNT],
}

/// Everything the totals read about one player.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LoadoutInputs {
    pub level: u8,
    pub character: Option<CharacterInputs>,
    pub club: Option<ClubInputs>,
    pub caddie: Option<u32>,
    pub mascot: Option<u32>,
    /// `(effect, amount)` of each running special card; `None` when they could not be read.
    pub special_cards: Option<Vec<(u16, u16)>>,
}

/// Collects missing terms in first-seen order.
#[derive(Default)]
struct Missing(Vec<&'static str>);

impl Missing {
    fn add(&mut self, term: &'static str) {
        if !self.0.contains(&term) {
            self.0.push(term);
        }
    }
    fn any(&self, terms: &[&str]) -> bool {
        self.0.iter().any(|term| terms.contains(term))
    }
}

fn add(total: &mut [i64; CHARACTER_STAT_COUNT], stats: StatArray) {
    for (sum, value) in total.iter_mut().zip(stats) {
        *sum += i64::from(value);
    }
}

/// Derives the totals from what is equipped. Pure, so it can be checked without storage.
#[expect(
    clippy::too_many_lines,
    reason = "one pass over SuperSS's two functions, kept in their order"
)]
pub(crate) fn derive(catalog: Option<&Catalog>, inputs: &LoadoutInputs) -> DerivedBody {
    let mut missing = Missing::default();
    let Some(catalog) = catalog else {
        missing.add("catalog");
        return DerivedBody {
            missing: missing.0,
            ..DerivedBody::default()
        };
    };
    let id = ItemTypeId::new;
    // Direct stats from everything worn (getSlotPower's sum before the capped upgrades).
    let mut slots = [0_i64; CHARACTER_STAT_COUNT];
    let mut extra = ExtraPowerBody {
        aux: Some(0),
        aux_conditional: Some(0),
        mascot: Some(0),
        card: Some(0),
        ps_card: Some(0),
    };

    if let Some(caddie) = inputs.caddie {
        match catalog.caddie_stats(id(caddie)) {
            Some(stats) => add(&mut slots, stats),
            None => missing.add("caddie_stats"),
        }
    }
    if let Some(mascot) = inputs.mascot {
        match catalog.mascot_stats(id(mascot)) {
            Some(stats) => {
                add(&mut slots, stats.stats);
                extra.mascot = Some(i64::from(stats.power_drive));
            }
            None => {
                missing.add("mascot_stats");
                extra.mascot = None;
            }
        }
    }

    match &inputs.character {
        None => missing.add("character"),
        Some(character) => {
            match catalog.character_base_stats(id(character.type_id)) {
                Some(stats) => add(&mut slots, stats),
                None => missing.add("character_base"),
            }
            // Ceiling on the bought upgrades: worn parts' and rings' slots, character cards'
            // slots, the level's power slots and unlocked mastery rows (getCharacterMaxSlot).
            let mut ceiling = [0_i64; CHARACTER_STAT_COUNT];
            for (type_id, uid) in character.part_type_ids.iter().zip(&character.part_uids) {
                if *type_id == 0 {
                    continue;
                }
                match catalog.part_stats(id(*type_id)) {
                    Some(stats) => add(&mut slots, stats),
                    None => missing.add("part_stats"),
                }
                // A part opens slots only as an owned row (`parts_id[i] != 0`).
                if *uid != 0
                    && let Some(part_slots) = catalog.part_stat_slots(id(*type_id))
                {
                    add(&mut ceiling, part_slots);
                }
            }
            for ring in character.aux_type_ids.iter().filter(|ring| **ring != 0) {
                let Some(stats) = catalog.aux_part_stats(id(*ring)) else {
                    missing.add("aux_part_stats");
                    extra.aux = None;
                    extra.aux_conditional = None;
                    continue;
                };
                add(&mut slots, stats.stats);
                add(&mut ceiling, stats.slots);
                if !catalog.has_abilities() {
                    missing.add("aux_part_abilities");
                    extra.aux = None;
                    extra.aux_conditional = None;
                    continue;
                }
                let drive = i64::from(stats.power_drive);
                let switched = catalog
                    .item_ability(id(*ring))
                    .is_some_and(|ability| ability.drive_is_switched());
                let total = if switched {
                    &mut extra.aux_conditional
                } else {
                    &mut extra.aux
                };
                *total = total.map(|sum| sum + drive);
            }
            for (slot, card) in character.cards.iter().enumerate() {
                if *card == 0 {
                    continue;
                }
                let Some(stats) = catalog.card_stats(id(*card)) else {
                    missing.add("card_effects");
                    extra.card = None;
                    extra.ps_card = None;
                    continue;
                };
                let kind = CardKind::from_type_id(id(*card));
                if CHARACTER_CARDS.contains(&slot) {
                    add(&mut ceiling, stats.slots);
                    if kind == Some(CardKind::Character)
                        && stats.effect == CHARACTER_CARD_MINUS_DRIVE
                    {
                        extra.card = extra.card.map(|sum| sum - i64::from(stats.amount));
                    }
                } else if CADDIE_CARDS.contains(&slot) && kind == Some(CardKind::Caddie) {
                    match stats.effect {
                        CADDIE_CARD_DRIVE => {
                            extra.card = extra.card.map(|sum| sum + i64::from(stats.amount));
                        }
                        CADDIE_CARD_POWER_SHOT => {
                            extra.ps_card = extra.ps_card.map(|sum| sum + i64::from(stats.amount));
                        }
                        _ => {}
                    }
                }
            }
            ceiling[POWER] += i64::from(inputs.level.saturating_sub(1) / 5);
            let steps = catalog.character_mastery(character.type_id);
            let mastery = usize::try_from(character.mastery).unwrap_or(usize::MAX);
            // SuperSS reports "no ceiling" (-1) when the mastery rows are absent or fewer than
            // the character's mastery, and then counts the upgrades uncapped.
            let capped = !steps.is_empty() && mastery <= steps.len();
            for step in steps.iter().take(mastery) {
                if let Some(stat) = usize::try_from(step.stats)
                    .ok()
                    .and_then(|stat| stat.checked_sub(1))
                    .filter(|stat| *stat < CHARACTER_STAT_COUNT)
                {
                    ceiling[stat] += 1;
                }
            }
            for stat in 0..CHARACTER_STAT_COUNT {
                let bought = i64::from(character.upgrades[stat]);
                slots[stat] += if capped {
                    bought.min(ceiling[stat])
                } else {
                    bought
                };
            }
        }
    }

    match &inputs.special_cards {
        None => {
            missing.add("special_cards");
            extra.card = None;
        }
        Some(cards) => {
            for (effect, amount) in cards {
                match *effect {
                    SPECIAL_CARD_POWER_SLOT => slots[POWER] += i64::from(*amount),
                    SPECIAL_CARD_DRIVE => {
                        extra.card = extra.card.map(|sum| sum + i64::from(*amount));
                    }
                    _ => {}
                }
            }
        }
    }

    if let Some(club) = inputs.club {
        match catalog.club_set(id(club.type_id)) {
            Some(definition) => {
                for (stat, total) in slots.iter_mut().enumerate() {
                    let base = i64::from(definition.base[stat]);
                    let ceiling =
                        i64::from(definition.slots[stat]) - base + i64::from(club.workshop[stat]);
                    *total += base + i64::from(club.upgrades[stat]).min(ceiling);
                }
            }
            None => missing.add("club_set_stats"),
        }
    }

    let slots_known = !missing.any(&[
        "character",
        "character_base",
        "part_stats",
        "aux_part_stats",
        "caddie_stats",
        "mascot_stats",
        "card_effects",
        "club_set_stats",
    ]);
    let power_known = slots_known && !missing.any(&["special_cards"]);
    let club_ranges = match (
        power_known,
        extra.aux,
        extra.mascot,
        extra.card,
        extra.ps_card,
    ) {
        (true, Some(aux), Some(mascot), Some(card), Some(ps_card)) => Some(
            crate::ranges::club_ranges(slots[POWER], aux + mascot + card, ps_card),
        ),
        _ => None,
    };
    DerivedBody {
        complete: missing.0.is_empty(),
        missing: missing.0,
        club_ranges,
        power_slot: power_known.then_some(slots[POWER]),
        spin_slot: slots_known.then_some(slots[SPIN]),
        curve_slot: slots_known.then_some(slots[CURVE]),
        extra_power: extra,
    }
}

fn character_body(id: CharacterId, inputs: &CharacterInputs) -> CharacterBody {
    CharacterBody {
        id: id.get(),
        type_id: inputs.type_id,
        stats: inputs.upgrades,
        mastery: inputs.mastery,
        part_type_ids: inputs.part_type_ids.to_vec(),
        aux_part_type_ids: inputs.aux_type_ids.to_vec(),
        card_type_ids: inputs.cards.to_vec(),
    }
}

/// `GET /accounts/{id}/loadout`
pub(crate) async fn loadout(
    State(state): State<AdminState>,
    _reader: Reader,
    Path(id): Path<i64>,
) -> Result<Json<LoadoutBody>, AdminError> {
    let account = AccountId::new(id).map_err(|_| AdminError::BadRequest("invalid_account_id"))?;
    let players = state
        .players
        .as_ref()
        .ok_or(AdminError::Conflict("game_disabled"))?;
    let snapshot = players.load_player_snapshot(account).await?;
    let retail = players.load_retail_equipment(account).await?;
    let clubs = players.load_club_sets(account).await?;
    let special_cards = players
        .active_special_cards(account)
        .await
        .ok()
        .map(|cards| {
            cards
                .iter()
                .map(|card| (card.effect, card.amount))
                .collect::<Vec<_>>()
        });

    let equipment = &snapshot.equipment;
    let item_type = |item: Option<pangya_domain::InventoryItemId>| {
        let item = item?;
        snapshot
            .inventory
            .iter()
            .find(|row| row.id == item)
            .map(|row| (item, row.item_type_id.get()))
    };

    let character = match snapshot
        .characters
        .iter()
        .find(|character| character.id == equipment.character_id)
    {
        Some(character) => {
            let (part_type_ids, part_uids) =
                players.load_character_parts(account, character.id).await?;
            let aux_type_ids = players
                .load_character_aux_parts(account, character.id)
                .await?;
            Some((
                character.id,
                CharacterInputs {
                    type_id: character.item_type_id.get(),
                    upgrades: character.progress.stats,
                    mastery: character.progress.mastery,
                    cards: character.progress.cards,
                    part_type_ids,
                    part_uids,
                    aux_type_ids,
                },
            ))
        }
        None => None,
    };
    let club = item_type(equipment.club_item_id).map(|(item, type_id)| {
        let progress = clubs
            .iter()
            .find(|club| club.inventory_id == item.get())
            .copied()
            .unwrap_or_default();
        (
            item,
            ClubInputs {
                type_id,
                upgrades: progress.stats,
                workshop: progress.workshop.stats,
            },
        )
    });

    let inputs = LoadoutInputs {
        level: snapshot.profile.level().level,
        character: character.as_ref().map(|(_, inputs)| inputs.clone()),
        club: club.map(|(_, inputs)| inputs),
        caddie: retail.caddie.map(|(_, type_id)| type_id),
        mascot: retail.mascot.map(|(_, type_id)| type_id),
        special_cards,
    };
    let catalog = state.catalog.as_ref();
    Ok(Json(LoadoutBody {
        account_id: account.get(),
        level: inputs.level,
        character: character
            .as_ref()
            .map(|(id, inputs)| character_body(*id, inputs)),
        club_set: club.map(|(item, inputs)| ClubSetBody {
            inventory_id: item.get(),
            type_id: inputs.type_id,
            base: catalog
                .and_then(|catalog| catalog.club_set(ItemTypeId::new(inputs.type_id)))
                .map(|definition| definition.base),
            upgrades: inputs.upgrades,
            workshop_stats: inputs.workshop,
        }),
        caddie: inputs.caddie.map(|type_id| CaddieBody {
            type_id,
            level: None,
        }),
        mascot: inputs.mascot.map(|type_id| TypeIdBody { type_id }),
        ball_type_id: item_type(equipment.ball_item_id).map(|(_, type_id)| type_id),
        derived: derive(catalog, &inputs),
    }))
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use sha2::{Digest as _, Sha256};

    use super::*;

    const NURI: u32 = 0x0400_0000;
    const AIR_KNIGHT: u32 = 0x1000_0000;
    const TEE: u32 = 0x0800_6007;
    const POWER_RING: u32 = 0x7000_0000;
    const DIAMOND_RING: u32 = 0x7021_0000;
    const PIPPIN_CADDIE: u32 = 0x1c00_0001;
    const EMBER: u32 = 0x4000_001e;
    const NURI_CARD: u32 = 0x7c00_0002;
    const PIPPIN_CARD: u32 = 0x7c40_0004;
    const LOLO_CARD: u32 = 0x7c40_0013;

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

    /// PAK-width tables holding one row of each family, at the offsets `pangya-data` reads.
    fn catalog() -> Catalog {
        catalog_with(true)
    }

    /// [`catalog`], with or without `Ability.iff`.
    fn catalog_with(abilities: bool) -> Catalog {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let unique = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let base =
            std::env::temp_dir().join(format!("pangya-loadout-{}-{unique}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).expect("temp");
        let mut manifest = String::from("manifest_version = 3\n\n");
        manifest += &table(
            &base,
            "Character.iff",
            "character",
            396,
            &[row(NURI, 396, &[(0x148, le(&[9, 11, 6, 2, 2]))])],
        );
        // Air Knight: base power 6, ceiling 8.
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
        manifest += &table(&base, "Ball.iff", "ball", 16, &[row(0x1400_0000, 16, &[])]);
        // A tee: +1 power, opens two power slots.
        manifest += &table(
            &base,
            "Part.iff",
            "character_part",
            544,
            &[row(
                TEE,
                544,
                &[(0x1cc, le(&[1, 0, 0, 0, 0, 2, 0, 0, 0, 0]))],
            )],
        );
        // A ring with +1 power and an unconditional 4-yard bonus, and one whose 10 yards are
        // one side of a switch (as the U.S. diamond rings are).
        manifest += &table(
            &base,
            "AuxPart.iff",
            "aux_part",
            204,
            &[
                row(
                    POWER_RING,
                    204,
                    &[(0xb2, vec![1, 0, 0, 0, 0]), (0xbc, le(&[4]))],
                ),
                row(DIAMOND_RING, 204, &[(0xbc, le(&[10]))]),
            ],
        );
        if abilities {
            let mut switch = vec![0_u8; 80];
            switch[0..4].copy_from_slice(&DIAMOND_RING.to_le_bytes());
            switch[16..20].copy_from_slice(&11_u32.to_le_bytes());
            manifest += &table(&base, "Ability.iff", "ability", 80, &[switch]);
        }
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
                card(LOLO_CARD, &[0; 5], &[5, 4]),
            ],
        );
        // Nuri's first mastery step opens a power slot, the second a control slot.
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

    fn inputs() -> LoadoutInputs {
        let mut part_type_ids = [0; 24];
        let mut part_uids = [0; 24];
        part_type_ids[0] = TEE;
        part_uids[0] = 77;
        let mut cards = [0; pangya_domain::CHARACTER_CARD_SLOTS];
        cards[0] = NURI_CARD;
        cards[4] = PIPPIN_CARD;
        cards[5] = LOLO_CARD;
        LoadoutInputs {
            // Level 11: (11 - 1) / 5 = 2 power slots.
            level: 11,
            character: Some(CharacterInputs {
                type_id: NURI,
                upgrades: [3, 0, 0, 0, 0],
                mastery: 1,
                cards,
                part_type_ids,
                part_uids,
                aux_type_ids: [0; 5],
            }),
            club: Some(ClubInputs {
                type_id: AIR_KNIGHT,
                upgrades: [3, 0, 0, 0, 0],
                workshop: [0; 5],
            }),
            caddie: Some(PIPPIN_CADDIE),
            mascot: Some(EMBER),
            special_cards: Some(vec![(SPECIAL_CARD_POWER_SLOT, 1), (SPECIAL_CARD_DRIVE, 2)]),
        }
    }

    #[test]
    fn a_full_loadout_without_rings_is_complete() {
        let derived = derive(Some(&catalog()), &inputs());
        assert_eq!(derived.missing, Vec::<&str>::new());
        assert!(derived.complete);
        // caddie 2 + mascot 1 + Nuri 9 + tee 1 + upgrades 3 (ceiling 2 tee + 2 level + 1
        // mastery = 5) + special card 1 + Air Knight 6 + club upgrades 2 (ceiling 8 - 6).
        assert_eq!(derived.power_slot, Some(25));
        // mascot 1 + Nuri 2 + Air Knight 3; no curve upgrades.
        assert_eq!(derived.curve_slot, Some(1 + 2 + 3));
        assert_eq!(
            derived.extra_power,
            ExtraPowerBody {
                aux: Some(0),
                aux_conditional: Some(0),
                mascot: Some(2),
                // Nuri card -1, Pippin +3, special drive card +2.
                card: Some(4),
                ps_card: Some(4),
            }
        );
    }

    #[test]
    fn the_totals_carry_each_clubs_yards() {
        let derived = derive(Some(&catalog()), &inputs());
        let ranges = derived.club_ranges.expect("ranges");
        // Power slot 25: 1W is 230 + 2 * (25 - 15) + mascot 2 + cards 4, and 4 more yards only
        // with a power shot.
        assert_eq!(
            serde_json::to_value(&ranges[0]).expect("json"),
            serde_json::json!({
                "club": "1W", "no_power_shot": 256, "one_power_shot": 270, "two_power_shot": 280
            })
        );
    }

    #[test]
    fn unknown_power_has_no_yards() {
        let mut inputs = inputs();
        inputs.special_cards = None;
        assert_eq!(derive(Some(&catalog()), &inputs).club_ranges, None);
    }

    #[test]
    fn character_upgrades_are_capped_by_open_slots() {
        let mut inputs = inputs();
        if let Some(character) = inputs.character.as_mut() {
            character.upgrades[POWER] = 9;
        }
        assert_eq!(
            derive(Some(&catalog()), &inputs).power_slot,
            Some(25 - 3 + 5)
        );
    }

    fn with_rings(rings: &[u32]) -> LoadoutInputs {
        let mut inputs = inputs();
        if let Some(character) = inputs.character.as_mut() {
            character.aux_type_ids[..rings.len()].copy_from_slice(rings);
        }
        inputs
    }

    #[test]
    fn rings_split_their_drive_bonus_by_ability() {
        let derived = derive(Some(&catalog()), &with_rings(&[POWER_RING, DIAMOND_RING]));
        assert!(derived.complete, "{:?}", derived.missing);
        // The Power Ring's +1 power.
        assert_eq!(derived.power_slot, Some(26));
        assert_eq!(
            (derived.extra_power.aux, derived.extra_power.aux_conditional),
            (Some(4), Some(10))
        );
    }

    #[test]
    fn without_ability_rows_a_ring_bonus_is_unknown() {
        let derived = derive(Some(&catalog_with(false)), &with_rings(&[POWER_RING]));
        assert!(!derived.complete);
        assert_eq!(derived.missing, vec!["aux_part_abilities"]);
        assert_eq!(derived.power_slot, Some(26));
        assert_eq!(
            (derived.extra_power.aux, derived.extra_power.aux_conditional),
            (None, None)
        );
        assert_eq!(derived.extra_power.mascot, Some(2));
    }

    #[test]
    fn without_rings_the_ability_table_is_not_needed() {
        assert!(derive(Some(&catalog_with(false)), &inputs()).complete);
    }

    #[test]
    fn an_unreadable_row_nulls_the_totals_it_feeds() {
        let mut inputs = inputs();
        inputs.mascot = Some(0x4000_0099);
        let derived = derive(Some(&catalog()), &inputs);
        assert_eq!(derived.missing, vec!["mascot_stats"]);
        assert_eq!(
            (derived.power_slot, derived.extra_power.mascot),
            (None, None)
        );
        assert_eq!(derived.extra_power.card, Some(4));
    }

    #[test]
    fn unreadable_special_cards_leave_power_and_card_unknown() {
        let mut inputs = inputs();
        inputs.special_cards = None;
        let derived = derive(Some(&catalog()), &inputs);
        assert_eq!(derived.missing, vec!["special_cards"]);
        assert_eq!(derived.power_slot, None);
        // mascot 1 + Nuri 2 + Air Knight 3.
        assert_eq!(derived.spin_slot, Some(1 + 2 + 3));
        assert_eq!(derived.extra_power.card, None);
    }

    #[test]
    fn without_a_catalog_nothing_is_derived() {
        let derived = derive(None, &inputs());
        assert_eq!(
            serde_json::to_value(&derived).expect("json"),
            serde_json::json!({
                "complete": false,
                "missing": ["catalog"],
                "power_slot": null,
                "spin_slot": null,
                "curve_slot": null,
                "extra_power": {
                    "aux": null, "aux_conditional": null, "mascot": null, "card": null,
                    "ps_card": null
                },
                "club_ranges": null
            })
        );
    }
}
