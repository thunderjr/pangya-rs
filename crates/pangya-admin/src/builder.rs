//! The operator character builder: one account's character, parts, rings, cards, club set,
//! caddie, mascot and ball, edited as a set.
//!
//! Every write goes through a path the game already trusts. Selecting the character, club and
//! ball is the in-game equip (`EconomyRepository::equip`); parts, rings, caddie and mascot are
//! the in-game retail equipment update; grants are the admin inventory grant. Only the three
//! settings the game has no "set outright" path for (stat levels and mastery, card slots, club
//! upgrades and workshop points) are new, and they write the same tables under the same
//! constraints (`AdminRepository::set_character_progress`, `set_character_cards`,
//! `set_club_progress`).
//!
//! *A connected player is refused, not queued.* The game keeps the player's equipment in the
//! session and writes it back as they play, so an edit made underneath would be lost or would
//! fight the client. The operator is told to have the player log out first (`player_online`).
//!
//! *Writes carry the equipment version the operator read*, as the inventory endpoints do. A
//! stale version is refused before anything is written.
//!
//! *Nothing is half-validated.* Every catalog and ownership check runs before the first write,
//! so a refused request changes nothing. Grants the request asked for are audited on their own
//! (`inventory.item.grant`, `inventory.character.grant`), then the edit itself.

use std::collections::{BTreeMap, BTreeSet};

use axum::{
    Json,
    extract::{Path, State},
};
use pangya_data::{CardKind, Catalog};
use pangya_domain::{
    AccountId, AdminCardSlotsUpdate, AdminCharacterProgressUpdate, AdminClubProgressUpdate,
    AdminItemGrant, CHARACTER_CARD_SLOTS, CHARACTER_STAT_COUNT, Character, CharacterId,
    EconomyError, EconomyItemSelector, EconomyOperationId, EquipmentChange, InventoryDurability,
    InventoryItem, InventoryItemId, ItemCompatibility, ItemDurability, ItemKind, ItemTypeId,
    PlayerSnapshot, RetailEquipmentChange,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    AdminError, AdminState, LoadoutRepository, Operator, audit,
    inventory::{account_id, class_for, class_text},
    loadout::{CharacterInputs, ClubInputs, DerivedBody, LoadoutInputs, derive},
};

/// Worn part slots on one character.
const PART_SLOTS: usize = 24;
/// Ring slots on one character.
const RING_SLOTS: usize = 5;
/// Base slots plus workshop points stop ranking at 60 (`ClubsetWorkshop::calcRank`,
/// SuperSS-Dev `TYPE/pangya_game_st.h:1252-1259`), so a set is kept below it.
const WORKSHOP_TOTAL_LIMIT: i32 = 60;

impl From<EconomyError> for AdminError {
    fn from(error: EconomyError) -> Self {
        match error {
            EconomyError::NotOwned => Self::Conflict("not_owned"),
            EconomyError::Incompatible => Self::Conflict("incompatible"),
            EconomyError::Expired => Self::Conflict("item_expired"),
            EconomyError::Depleted => Self::Conflict("item_depleted"),
            EconomyError::VersionConflict => Self::Conflict("version_conflict"),
            EconomyError::AccountInactive => Self::Conflict("account_inactive"),
            _ => Self::Storage,
        }
    }
}

/// The game-side dependencies every builder route needs.
struct Game<'a> {
    players: &'a dyn LoadoutRepository,
    catalog: &'a Catalog,
}

fn game(state: &AdminState) -> Result<Game<'_>, AdminError> {
    match (&state.players, &state.presence, &state.catalog) {
        (Some(players), Some(_), Some(catalog)) => Ok(Game {
            players: players.as_ref(),
            catalog,
        }),
        _ => Err(AdminError::Conflict("game_disabled")),
    }
}

fn online(state: &AdminState, account: AccountId) -> bool {
    // With no game service nobody can be connected to it.
    state
        .presence
        .as_ref()
        .is_some_and(|presence| presence(account))
}

/// Refuses a connected player before anything is read for a write.
fn refuse_online(state: &AdminState, account: AccountId) -> Result<(), AdminError> {
    if online(state, account) {
        return Err(AdminError::Conflict("player_online"));
    }
    Ok(())
}

fn refuse_stale(snapshot: &PlayerSnapshot, expected: u32) -> Result<(), AdminError> {
    if snapshot.equipment.version != expected {
        return Err(AdminError::Conflict("version_conflict"));
    }
    Ok(())
}

fn operation() -> EconomyOperationId {
    EconomyOperationId::new(uuid::Uuid::new_v4())
}

fn wire_id(item: InventoryItemId) -> Result<u32, AdminError> {
    u32::try_from(item.get()).map_err(|_| AdminError::Storage)
}

fn hex(type_id: u32) -> String {
    format!("0x{type_id:08x}")
}

fn usable(item: &InventoryItem) -> bool {
    item.expires_at
        .is_none_or(|expiry| expiry > std::time::SystemTime::now())
}

/// The catalog definition of `type_id`, refused unless it is of `kind`.
fn definition_of(
    catalog: &Catalog,
    type_id: u32,
    kind: ItemKind,
    refusal: &'static str,
) -> Result<pangya_domain::ItemDefinition, AdminError> {
    catalog
        .item_definition(ItemTypeId::new(type_id))
        .filter(|definition| definition.kind == kind)
        .copied()
        .ok_or(AdminError::BadRequest(refusal))
}

/// The slot a part is worn in and the character it fits, from its type id (SuperSS-Dev
/// `iff::getItemCharPartNumber` and `getItemCharIdentify`, `Projeto IOCP/UTIL/iff.cpp:523-529`).
const fn part_slot(type_id: u32) -> usize {
    ((type_id & 0x0003_FF00) >> 13) as usize
}

const fn part_character(type_id: u32) -> u32 {
    (type_id & 0x03FF_0000) >> 18
}

/// Whether a card of `kind` goes in card slot `slot` (1-12): character cards in 1-4, caddie
/// cards in 5-8, NPC cards in 9-12 (SuperSS-Dev `GAME/channel.cpp:7778-7847`).
const fn card_fits(kind: CardKind, slot: usize) -> bool {
    matches!(
        (kind, slot),
        (CardKind::Character, 1..=4) | (CardKind::Caddie, 5..=8) | (CardKind::Npc, 9..=12)
    )
}

/// Grants one unit of `type_id` and audits it.
async fn grant(
    state: &AdminState,
    actor: AccountId,
    account: AccountId,
    definition: pangya_domain::ItemDefinition,
) -> Result<InventoryItem, AdminError> {
    let class = class_for(definition.kind).ok_or(AdminError::Conflict("use_character_endpoint"))?;
    let durability = match definition.durability {
        ItemDurability::Durable { max, .. } => Some(max),
        ItemDurability::Nondurable => None,
    };
    let item = state
        .repository
        .grant_item(AdminItemGrant {
            account_id: account,
            item_type_id: definition.type_id,
            class,
            quantity: 1,
            durability,
        })
        .await?;
    audit(
        state,
        actor,
        "inventory.item.grant",
        Some(account),
        &json!({
            "type_id": hex(definition.type_id.get()),
            "quantity": item.quantity,
            "inventory_id": item.id.get(),
            "via": "builder",
        }),
    )
    .await?;
    Ok(item)
}

/// Grants a character and audits it.
async fn grant_character(
    state: &AdminState,
    actor: AccountId,
    account: AccountId,
    type_id: u32,
) -> Result<Character, AdminError> {
    let character = state
        .repository
        .grant_character(account, ItemTypeId::new(type_id))
        .await?;
    audit(
        state,
        actor,
        "inventory.character.grant",
        Some(account),
        &json!({
            "type_id": hex(type_id),
            "character_id": character.id.get(),
            "via": "builder",
        }),
    )
    .await?;
    Ok(character)
}

// ---------------------------------------------------------------------------------------------
// Read
// ---------------------------------------------------------------------------------------------

#[derive(Serialize)]
pub(crate) struct BuilderBody {
    account_id: i64,
    /// Connected to the game right now; every write is refused while this is true.
    online: bool,
    /// The equipment version every equipment write must carry.
    version: u32,
    level: u8,
    equipped: EquippedBody,
    characters: Vec<CharacterBody>,
    club_sets: Vec<ClubBody>,
    inventory: Vec<OwnedBody>,
}

#[derive(Serialize)]
struct EquippedBody {
    character_id: i64,
    club_item_id: Option<i64>,
    ball_item_id: Option<i64>,
    caddie_item_id: Option<i64>,
    mascot_item_id: Option<i64>,
}

#[derive(Serialize)]
struct CharacterBody {
    id: i64,
    type_id: u32,
    stats: [u8; CHARACTER_STAT_COUNT],
    mastery: u32,
    /// Mastery rows the catalog has for this character; mastery cannot exceed it.
    max_mastery: u32,
    hair_color: u8,
    /// Worn part catalog ids by slot, zero for the character's default.
    parts: [u32; PART_SLOTS],
    rings: [u32; RING_SLOTS],
    /// Card catalog ids in slots 1-12.
    cards: [u32; CHARACTER_CARD_SLOTS],
    /// Whether each of slots 1-12 takes a card with these parts worn, and which parts open it.
    card_slots: Vec<CardSlotState>,
}

/// One card slot as the game sees it with a given set of worn parts.
#[derive(Debug, PartialEq, Serialize)]
pub(crate) struct CardSlotState {
    slot: u8,
    /// `character` (1-4), `caddie` (5-8) or `npc` (9-12).
    kind: &'static str,
    /// Whether the game lets a card in. Only slot 7 can be closed: it needs a worn part whose
    /// `Part.iff` caddie count is non-zero.
    open: bool,
    /// Worn parts that open this slot.
    opened_by: Vec<u32>,
    /// In game this slot takes a card only with the Club Patcher (SuperSS
    /// `GAME/channel.cpp:7778-7847`); the builder does not need one.
    needs_patcher: bool,
}

/// The twelve card slots with these parts worn, by the rule the game applies
/// (`PartCardSlots::opens`). Each part is `(catalog id, owned row id)`.
pub(crate) fn card_slot_states(catalog: &Catalog, parts: &[(u32, u32)]) -> Vec<CardSlotState> {
    let worn = catalog.worn_card_slots(parts.iter().copied());
    let caddie_openers: Vec<u32> = parts
        .iter()
        .filter(|(type_id, uid)| *type_id != 0 && *uid != 0)
        .filter(|(type_id, _)| {
            catalog
                .part_card_slots(ItemTypeId::new(*type_id))
                .is_some_and(|slots| slots.caddie > 0)
        })
        .map(|(type_id, _)| *type_id)
        .collect();
    (1..=12_u8)
        .map(|slot| CardSlotState {
            slot,
            kind: match slot {
                1..=4 => "character",
                5..=8 => "caddie",
                _ => "npc",
            },
            open: worn.opens(slot),
            opened_by: if slot == pangya_data::THIRD_CADDIE_CARD_SLOT {
                caddie_openers.clone()
            } else {
                Vec::new()
            },
            needs_patcher: matches!(slot, 4 | 8),
        })
        .collect()
}

#[derive(Serialize)]
struct ClubBody {
    inventory_id: i64,
    type_id: u32,
    upgrades: [u8; CHARACTER_STAT_COUNT],
    /// Highest upgrade per stat at the current workshop points; `null` when the catalog has no
    /// row for the set.
    upgrade_limits: Option<[i32; CHARACTER_STAT_COUNT]>,
    /// Whether the set takes workshop points at all.
    workshop_enabled: bool,
    /// The set's slot ceiling per stat (`ClubSet.iff` `slot[5]`); with the workshop points they
    /// make the total that ranks the set. `null` when the catalog has no row for the set.
    slots: Option<[u16; CHARACTER_STAT_COUNT]>,
    /// Highest total of `slots` plus workshop points a set may hold.
    workshop_total_max: i32,
    workshop_stats: [i16; CHARACTER_STAT_COUNT],
    workshop_level: i32,
    workshop_rank: i32,
}

#[derive(Serialize)]
struct OwnedBody {
    id: i64,
    type_id: u32,
    quantity: u32,
    class: &'static str,
    durability: Option<u32>,
    expired: bool,
}

/// Highest upgrade per stat: the set's room plus its workshop points (SuperSS-Dev
/// `channel::requestClubSetStatsUpdate`, `GAME/channel.cpp:8441`).
fn upgrade_limits(
    definition: &pangya_data::ClubSetDefinition,
    workshop: [i16; CHARACTER_STAT_COUNT],
) -> [i32; CHARACTER_STAT_COUNT] {
    std::array::from_fn(|stat| i32::from(definition.upgrade_room(stat)) + i32::from(workshop[stat]))
}

async fn builder_body(state: &AdminState, account: AccountId) -> Result<BuilderBody, AdminError> {
    let Game { players, catalog } = game(state)?;
    let snapshot = players.load_player_snapshot(account).await?;
    let retail = players.load_retail_equipment(account).await?;
    let clubs = players.load_club_sets(account).await?;
    let mut characters = Vec::with_capacity(snapshot.characters.len());
    for character in &snapshot.characters {
        let (parts, part_uids) = players.load_character_parts(account, character.id).await?;
        let worn: Vec<(u32, u32)> = parts.into_iter().zip(part_uids).collect();
        let rings = players
            .load_character_aux_parts(account, character.id)
            .await?;
        let type_id = character.item_type_id.get();
        characters.push(CharacterBody {
            id: character.id.get(),
            type_id,
            stats: character.progress.stats,
            mastery: character.progress.mastery,
            max_mastery: u32::try_from(catalog.character_mastery(type_id).len())
                .unwrap_or(u32::MAX),
            hair_color: character.progress.hair_color,
            parts,
            rings,
            cards: character.progress.cards,
            card_slots: card_slot_states(catalog, &worn),
        });
    }
    let club_sets = snapshot
        .inventory
        .iter()
        .filter_map(|item| {
            let progress = clubs
                .iter()
                .find(|club| club.inventory_id == item.id.get())?;
            let definition = catalog.club_set(item.item_type_id);
            // Pre-M7 rows are all `legacy`, so a starter ball has a progress row too.
            if definition.is_none() && item.class != pangya_domain::InventoryClass::ClubSet {
                return None;
            }
            Some(ClubBody {
                inventory_id: item.id.get(),
                type_id: item.item_type_id.get(),
                upgrades: progress.stats,
                upgrade_limits: definition
                    .as_ref()
                    .map(|definition| upgrade_limits(definition, progress.workshop.stats)),
                workshop_enabled: definition
                    .is_some_and(|definition| definition.workshop_type >= 0),
                slots: definition.as_ref().map(|definition| definition.slots),
                workshop_total_max: WORKSHOP_TOTAL_LIMIT - 1,
                workshop_stats: progress.workshop.stats,
                workshop_level: progress.workshop.level,
                workshop_rank: progress.workshop.rank,
            })
        })
        .collect();
    let inventory = snapshot
        .inventory
        .iter()
        .map(|item| OwnedBody {
            id: item.id.get(),
            type_id: item.item_type_id.get(),
            quantity: item.quantity,
            class: class_text(item.class),
            durability: match item.durability {
                InventoryDurability::Durable(value) => Some(value),
                InventoryDurability::Nondurable => None,
            },
            expired: !usable(item),
        })
        .collect();
    Ok(BuilderBody {
        account_id: account.get(),
        online: online(state, account),
        version: snapshot.equipment.version,
        level: snapshot.profile.level().level,
        equipped: EquippedBody {
            character_id: snapshot.equipment.character_id.get(),
            club_item_id: snapshot.equipment.club_item_id.map(InventoryItemId::get),
            ball_item_id: snapshot.equipment.ball_item_id.map(InventoryItemId::get),
            caddie_item_id: retail.caddie.map(|(item, _)| item.get()),
            mascot_item_id: retail.mascot.map(|(item, _)| item.get()),
        },
        characters,
        club_sets,
        inventory,
    })
}

/// `GET /accounts/{id}/builder`
pub(crate) async fn read(
    State(state): State<AdminState>,
    _operator: Operator,
    Path(id): Path<i64>,
) -> Result<Json<BuilderBody>, AdminError> {
    Ok(Json(builder_body(&state, account_id(id)?).await?))
}

// ---------------------------------------------------------------------------------------------
// Equipment: character, club set, ball, caddie, mascot
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(crate) struct EquipmentBody {
    expected_version: u32,
    character_type_id: u32,
    club_type_id: Option<u32>,
    ball_type_id: Option<u32>,
    caddie_type_id: Option<u32>,
    mascot_type_id: Option<u32>,
    /// Grant what the account does not hold instead of refusing.
    #[serde(default)]
    grant_missing: bool,
}

/// One requested item: owned already, or to be granted.
enum Pick {
    Owned(InventoryItemId),
    Grant(pangya_domain::ItemDefinition),
}

/// Resolves a requested item to an owned usable row: the one equipped now when it is of the
/// requested type, else the oldest.
fn pick(
    snapshot: &PlayerSnapshot,
    definition: pangya_domain::ItemDefinition,
    current: Option<InventoryItemId>,
) -> Pick {
    let type_id = definition.type_id;
    let owned = |item: &&InventoryItem| item.item_type_id == type_id && usable(item);
    if let Some(current) = current
        && snapshot
            .inventory
            .iter()
            .filter(owned)
            .any(|item| item.id == current)
    {
        return Pick::Owned(current);
    }
    snapshot
        .inventory
        .iter()
        .find(owned)
        .map_or(Pick::Grant(definition), |item| Pick::Owned(item.id))
}

/// The owned row a pick names, granting it first when it is missing.
async fn take(
    state: &AdminState,
    actor: AccountId,
    account: AccountId,
    pick: Option<Pick>,
    granted: &mut Vec<String>,
) -> Result<Option<InventoryItemId>, AdminError> {
    Ok(match pick {
        None => None,
        Some(Pick::Owned(item)) => Some(item),
        Some(Pick::Grant(definition)) => {
            granted.push(hex(definition.type_id.get()));
            Some(grant(state, actor, account, definition).await?.id)
        }
    })
}

/// `PUT /accounts/{id}/builder/equipment`
pub(crate) async fn set_equipment(
    State(state): State<AdminState>,
    Operator(session): Operator,
    Path(id): Path<i64>,
    Json(body): Json<EquipmentBody>,
) -> Result<Json<BuilderBody>, AdminError> {
    let account = account_id(id)?;
    let Game { players, catalog } = game(&state)?;
    refuse_online(&state, account)?;
    let snapshot = players.load_player_snapshot(account).await?;
    refuse_stale(&snapshot, body.expected_version)?;

    if !catalog.contains(
        pangya_data::CatalogKind::Character,
        ItemTypeId::new(body.character_type_id),
    ) {
        return Err(AdminError::BadRequest("not_a_character"));
    }
    let retail = players.load_retail_equipment(account).await?;
    let resolve = |type_id: Option<u32>,
                   kind: ItemKind,
                   refusal: &'static str,
                   current: Option<InventoryItemId>|
     -> Result<Option<Pick>, AdminError> {
        type_id
            .map(|type_id| {
                definition_of(catalog, type_id, kind, refusal)
                    .map(|definition| pick(&snapshot, definition, current))
            })
            .transpose()
    };
    let club = resolve(
        body.club_type_id,
        ItemKind::ClubSet,
        "not_a_club_set",
        snapshot.equipment.club_item_id,
    )?;
    let ball = resolve(
        body.ball_type_id,
        ItemKind::Ball,
        "not_a_ball",
        snapshot.equipment.ball_item_id,
    )?;
    let caddie = resolve(
        body.caddie_type_id,
        ItemKind::Caddie,
        "not_a_caddie",
        retail.caddie.map(|(item, _)| item),
    )?;
    let mascot = resolve(
        body.mascot_type_id,
        ItemKind::Mascot,
        "not_a_mascot",
        retail.mascot.map(|(item, _)| item),
    )?;
    let character = snapshot
        .characters
        .iter()
        .find(|character| character.item_type_id.get() == body.character_type_id)
        .map(|character| character.id);
    let missing = character.is_none()
        || [&club, &ball, &caddie, &mascot]
            .into_iter()
            .any(|pick| matches!(pick, Some(Pick::Grant(_))));
    if missing && !body.grant_missing {
        return Err(AdminError::Conflict("not_owned"));
    }

    // Validated; from here on everything writes.
    let actor = session.account_id;
    let mut granted = Vec::new();
    let character_id = match character {
        Some(id) => id,
        None => {
            granted.push(hex(body.character_type_id));
            grant_character(&state, actor, account, body.character_type_id)
                .await?
                .id
        }
    };
    let club = take(&state, actor, account, club, &mut granted).await?;
    let ball = take(&state, actor, account, ball, &mut granted).await?;
    let caddie = take(&state, actor, account, caddie, &mut granted).await?;
    let mascot = take(&state, actor, account, mascot, &mut granted).await?;

    let mut version = body.expected_version;
    if character_id != snapshot.equipment.character_id
        || club != snapshot.equipment.club_item_id
        || ball != snapshot.equipment.ball_item_id
    {
        let selector = |item: Option<InventoryItemId>, type_id: Option<u32>| {
            item.zip(type_id).and_then(|(item, type_id)| {
                catalog
                    .item_definition(ItemTypeId::new(type_id))
                    .map(|definition| EconomyItemSelector {
                        inventory_id: item,
                        definition: *definition,
                    })
            })
        };
        let (committed, _) = players
            .equip(EquipmentChange {
                account_id: account,
                operation_id: operation(),
                catalog: catalog.fingerprint(),
                expected_version: version,
                character_id,
                character_type_id: ItemTypeId::new(body.character_type_id),
                club: selector(club, body.club_type_id),
                ball: selector(ball, body.ball_type_id),
            })
            .await?
            .into_parts();
        version = committed.version;
    }
    for (change, current, wanted) in [
        (
            RetailEquipmentChange::Caddie as fn(u32) -> RetailEquipmentChange,
            retail.caddie.map(|(item, _)| item),
            caddie,
        ),
        (
            RetailEquipmentChange::Mascot,
            retail.mascot.map(|(item, _)| item),
            mascot,
        ),
    ] {
        if current == wanted {
            continue;
        }
        let item = wanted.map(wire_id).transpose()?.unwrap_or(0);
        players
            .update_retail_equipment(account, operation(), version, change(item))
            .await?;
        version += 1;
    }

    audit(
        &state,
        actor,
        "builder.equipment.set",
        Some(account),
        &json!({
            "character_id": character_id.get(),
            "character_type_id": hex(body.character_type_id),
            "club_type_id": body.club_type_id.map(hex),
            "ball_type_id": body.ball_type_id.map(hex),
            "caddie_type_id": body.caddie_type_id.map(hex),
            "mascot_type_id": body.mascot_type_id.map(hex),
            "granted": granted,
            "version_after": version,
        }),
    )
    .await?;
    Ok(Json(builder_body(&state, account).await?))
}

// ---------------------------------------------------------------------------------------------
// One character: stats, mastery, parts, rings, cards
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(crate) struct CharacterBuild {
    expected_version: u32,
    stats: [u8; CHARACTER_STAT_COUNT],
    mastery: u32,
    /// Part catalog ids to wear, in any order; each goes to its own slot. Slots not named wear
    /// the character's default.
    #[serde(default)]
    parts: Vec<u32>,
    /// Ring catalog ids, at most five.
    #[serde(default)]
    rings: Vec<u32>,
    /// Card catalog ids in slots 1-12, zero for empty.
    cards: [u32; CHARACTER_CARD_SLOTS],
    #[serde(default)]
    grant_missing: bool,
}

/// The validated parts layout: catalog id per slot, plus the definitions of the ones placed.
fn layout_parts(
    catalog: &Catalog,
    character_type: u32,
    parts: &[u32],
) -> Result<([u32; PART_SLOTS], Vec<pangya_domain::ItemDefinition>), AdminError> {
    let mut slots = [0_u32; PART_SLOTS];
    let mut definitions = Vec::with_capacity(parts.len());
    for &type_id in parts {
        let definition = definition_of(catalog, type_id, ItemKind::CharacterPart, "not_a_part")?;
        let fits = part_character(type_id) == character_type & 0xFF
            && match definition.compatibility {
                ItemCompatibility::Any => true,
                ItemCompatibility::Character(character) => character.get() == character_type,
            };
        if !fits {
            return Err(AdminError::BadRequest("part_for_another_character"));
        }
        let slot = part_slot(type_id);
        let Some(entry) = slots.get_mut(slot) else {
            return Err(AdminError::BadRequest("part_slot_out_of_range"));
        };
        if *entry != 0 {
            return Err(AdminError::BadRequest("part_slot_taken"));
        }
        *entry = type_id;
        definitions.push(definition);
    }
    Ok((slots, definitions))
}

fn layout_rings(
    catalog: &Catalog,
    rings: &[u32],
) -> Result<([u32; RING_SLOTS], Vec<pangya_domain::ItemDefinition>), AdminError> {
    if rings.len() > RING_SLOTS {
        return Err(AdminError::BadRequest("too_many_rings"));
    }
    let mut slots = [0_u32; RING_SLOTS];
    let mut definitions = Vec::with_capacity(rings.len());
    let mut seen = BTreeSet::new();
    for (slot, &type_id) in slots.iter_mut().zip(rings) {
        let definition = definition_of(catalog, type_id, ItemKind::AuxPart, "not_a_ring")?;
        // Ownership of a ring is "holds a row of this type", so wearing one twice needs one.
        if !seen.insert(type_id) {
            return Err(AdminError::BadRequest("ring_repeated"));
        }
        *slot = type_id;
        definitions.push(definition);
    }
    Ok((slots, definitions))
}

fn check_cards(catalog: &Catalog, cards: &[u32; CHARACTER_CARD_SLOTS]) -> Result<(), AdminError> {
    for (index, &type_id) in cards.iter().enumerate() {
        if type_id == 0 {
            continue;
        }
        let fits = catalog
            .card(ItemTypeId::new(type_id))
            .is_some_and(|card| card_fits(card.kind, index + 1));
        if !fits {
            return Err(AdminError::BadRequest("card_does_not_fit_slot"));
        }
    }
    Ok(())
}

/// Whether the account holds enough of each newly slotted card, counting the cards that come
/// back out of slots in the same change.
fn cards_owned(
    snapshot: &PlayerSnapshot,
    current: &[u32; CHARACTER_CARD_SLOTS],
    wanted: &[u32; CHARACTER_CARD_SLOTS],
) -> bool {
    let mut balance: BTreeMap<u32, i64> = BTreeMap::new();
    for (before, after) in current.iter().zip(wanted) {
        if before == after {
            continue;
        }
        if *before != 0 {
            *balance.entry(*before).or_default() += 1;
        }
        if *after != 0 {
            *balance.entry(*after).or_default() -= 1;
        }
    }
    balance.into_iter().all(|(type_id, change)| {
        let held: i64 = snapshot
            .inventory
            .iter()
            .filter(|item| {
                item.item_type_id.get() == type_id
                    && matches!(item.class, pangya_domain::InventoryClass::Card)
            })
            .map(|item| i64::from(item.quantity))
            .sum();
        held + change >= 0
    })
}

/// `PUT /accounts/{id}/builder/characters/{character_id}`
#[expect(
    clippy::too_many_lines,
    reason = "validate everything, then write in one readable sequence"
)]
pub(crate) async fn set_character(
    State(state): State<AdminState>,
    Operator(session): Operator,
    Path((id, character_id)): Path<(i64, i64)>,
    Json(body): Json<CharacterBuild>,
) -> Result<Json<BuilderBody>, AdminError> {
    let account = account_id(id)?;
    let character_id = CharacterId::new(character_id)
        .map_err(|_| AdminError::BadRequest("invalid_character_id"))?;
    let Game { players, catalog } = game(&state)?;
    refuse_online(&state, account)?;
    let snapshot = players.load_player_snapshot(account).await?;
    refuse_stale(&snapshot, body.expected_version)?;
    let character = snapshot
        .characters
        .iter()
        .find(|character| character.id == character_id)
        .ok_or(AdminError::NotFound)?;
    let character_type = character.item_type_id.get();

    let max_mastery = catalog.character_mastery(character_type).len();
    if usize::try_from(body.mastery).map_or(true, |mastery| mastery > max_mastery) {
        return Err(AdminError::BadRequest("mastery_out_of_range"));
    }
    let (part_types, part_definitions) = layout_parts(catalog, character_type, &body.parts)?;
    let (rings, ring_definitions) = layout_rings(catalog, &body.rings)?;
    check_cards(catalog, &body.cards)?;

    let (current_types, current_uids) = players.load_character_parts(account, character_id).await?;
    let current_rings = players
        .load_character_aux_parts(account, character_id)
        .await?;
    // A part already worn in its slot keeps its row; anything else takes the oldest owned row.
    let mut part_uids = [0_u32; PART_SLOTS];
    let mut part_grants = Vec::new();
    for definition in &part_definitions {
        let type_id = definition.type_id.get();
        let slot = part_slot(type_id);
        if current_types[slot] == type_id && current_uids[slot] != 0 {
            part_uids[slot] = current_uids[slot];
            continue;
        }
        match pick(&snapshot, *definition, None) {
            Pick::Owned(item) => part_uids[slot] = wire_id(item)?,
            Pick::Grant(definition) => part_grants.push((slot, definition)),
        }
    }
    // A card newly placed in a closed slot is refused, as the game refuses it. One already there
    // stays: the game does not take a card out when the part that opened its slot comes off.
    let worn = catalog.worn_card_slots(part_types.iter().map(|type_id| (*type_id, 1)));
    for (index, card) in body.cards.iter().enumerate() {
        let slot = u8::try_from(index + 1).unwrap_or(u8::MAX);
        if *card != 0 && *card != character.progress.cards[index] && !worn.opens(slot) {
            return Err(AdminError::BadRequest("card_slot_locked"));
        }
    }
    let ring_grants: Vec<_> = ring_definitions
        .into_iter()
        .filter(|definition| matches!(pick(&snapshot, *definition, None), Pick::Grant(_)))
        .collect();
    let cards_short = !cards_owned(&snapshot, &character.progress.cards, &body.cards);
    if (!part_grants.is_empty() || !ring_grants.is_empty() || cards_short) && !body.grant_missing {
        return Err(AdminError::Conflict("not_owned"));
    }

    // Validated; from here on everything writes.
    let actor = session.account_id;
    let mut granted = Vec::new();
    for (slot, definition) in part_grants {
        granted.push(hex(definition.type_id.get()));
        part_uids[slot] = wire_id(grant(&state, actor, account, definition).await?.id)?;
    }
    for definition in ring_grants {
        granted.push(hex(definition.type_id.get()));
        grant(&state, actor, account, definition).await?;
    }

    if character.progress.stats != body.stats || character.progress.mastery != body.mastery {
        state
            .repository
            .set_character_progress(AdminCharacterProgressUpdate {
                account_id: account,
                character_id,
                stats: body.stats,
                mastery: body.mastery,
            })
            .await?;
    }
    let mut version = body.expected_version;
    if current_types != part_types || current_uids != part_uids || current_rings != rings {
        players
            .update_retail_equipment(
                account,
                operation(),
                version,
                RetailEquipmentChange::CharacterParts {
                    character_id,
                    type_ids: part_types,
                    inventory_ids: part_uids,
                    hair_color: character.progress.hair_color,
                    aux_type_ids: rings,
                },
            )
            .await?;
        version += 1;
    }
    let mut cards = json!(null);
    if character.progress.cards != body.cards {
        let result = state
            .repository
            .set_character_cards(AdminCardSlotsUpdate {
                account_id: account,
                character_id,
                cards: body.cards,
                grant_missing: body.grant_missing,
            })
            .await?;
        cards = json!({
            "granted": result.granted.iter().copied().map(hex).collect::<Vec<_>>(),
            "returned": result.returned.iter().copied().map(hex).collect::<Vec<_>>(),
        });
    }

    audit(
        &state,
        actor,
        "builder.character.set",
        Some(account),
        &json!({
            "character_id": character_id.get(),
            "character_type_id": hex(character_type),
            "stats": body.stats,
            "mastery": body.mastery,
            "parts": part_types.iter().copied().filter(|id| *id != 0).map(hex).collect::<Vec<_>>(),
            "rings": rings.iter().copied().filter(|id| *id != 0).map(hex).collect::<Vec<_>>(),
            "cards": body.cards.iter().copied().map(hex).collect::<Vec<_>>(),
            "granted": granted,
            "card_moves": cards,
            "version_after": version,
        }),
    )
    .await?;
    Ok(Json(builder_body(&state, account).await?))
}

// ---------------------------------------------------------------------------------------------
// One club set: upgrades and workshop points
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(crate) struct ClubBuild {
    upgrades: [u8; CHARACTER_STAT_COUNT],
    workshop_stats: [i16; CHARACTER_STAT_COUNT],
}

/// Checks a club set's requested upgrades and workshop points against its catalog row.
fn check_club(
    definition: &pangya_data::ClubSetDefinition,
    upgrades: [u8; CHARACTER_STAT_COUNT],
    workshop: [i16; CHARACTER_STAT_COUNT],
) -> Result<(), AdminError> {
    let any_workshop = workshop.iter().any(|points| *points != 0);
    if any_workshop {
        if definition.workshop_type < 0 {
            return Err(AdminError::BadRequest("no_workshop"));
        }
        let total: i32 = definition
            .slots
            .iter()
            .zip(workshop)
            .map(|(slot, points)| i32::from(*slot) + i32::from(points))
            .sum();
        if workshop.iter().any(|points| *points < 0) || total >= WORKSHOP_TOTAL_LIMIT {
            return Err(AdminError::BadRequest("workshop_out_of_range"));
        }
    }
    let limits = upgrade_limits(definition, workshop);
    if upgrades
        .iter()
        .zip(limits)
        .any(|(level, limit)| i32::from(*level) > limit)
    {
        return Err(AdminError::BadRequest("upgrade_out_of_range"));
    }
    Ok(())
}

/// `PUT /accounts/{id}/builder/clubs/{inventory_id}`
pub(crate) async fn set_club(
    State(state): State<AdminState>,
    Operator(session): Operator,
    Path((id, inventory_id)): Path<(i64, i64)>,
    Json(body): Json<ClubBuild>,
) -> Result<Json<BuilderBody>, AdminError> {
    let account = account_id(id)?;
    let inventory_id = InventoryItemId::new(inventory_id)
        .map_err(|_| AdminError::BadRequest("invalid_item_id"))?;
    let Game { players, catalog } = game(&state)?;
    refuse_online(&state, account)?;
    let snapshot = players.load_player_snapshot(account).await?;
    let item = snapshot
        .inventory
        .iter()
        .find(|item| item.id == inventory_id)
        .ok_or(AdminError::NotFound)?;
    let definition = catalog
        .club_set(item.item_type_id)
        .ok_or(AdminError::BadRequest("not_a_club_set"))?;
    check_club(&definition, body.upgrades, body.workshop_stats)?;
    let progress = state
        .repository
        .set_club_progress(AdminClubProgressUpdate {
            account_id: account,
            inventory_id,
            stats: body.upgrades,
            workshop_stats: body.workshop_stats,
        })
        .await?;
    audit(
        &state,
        session.account_id,
        "builder.club.set",
        Some(account),
        &json!({
            "inventory_id": inventory_id.get(),
            "type_id": hex(item.item_type_id.get()),
            "upgrades": progress.stats,
            "workshop_stats": progress.workshop.stats,
        }),
    )
    .await?;
    Ok(Json(builder_body(&state, account).await?))
}

// ---------------------------------------------------------------------------------------------
// Preview: the loadout totals of an unsaved build
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(crate) struct PreviewBody {
    character_type_id: Option<u32>,
    #[serde(default)]
    stats: [u8; CHARACTER_STAT_COUNT],
    #[serde(default)]
    mastery: u32,
    #[serde(default)]
    parts: Vec<u32>,
    #[serde(default)]
    rings: Vec<u32>,
    #[serde(default)]
    cards: [u32; CHARACTER_CARD_SLOTS],
    club_type_id: Option<u32>,
    #[serde(default)]
    club_upgrades: [u8; CHARACTER_STAT_COUNT],
    #[serde(default)]
    club_workshop_stats: [i16; CHARACTER_STAT_COUNT],
    caddie_type_id: Option<u32>,
    mascot_type_id: Option<u32>,
}

/// `POST /accounts/{id}/builder/preview`
///
/// The same totals `GET /accounts/{id}/loadout` reports, for a build that is not saved yet.
/// The account's level and running special cards are read; everything else comes from the
/// request. Writes nothing.
pub(crate) async fn preview(
    State(state): State<AdminState>,
    _operator: Operator,
    Path(id): Path<i64>,
    Json(body): Json<PreviewBody>,
) -> Result<Json<PreviewResult>, AdminError> {
    let account = account_id(id)?;
    let Game { players, catalog } = game(&state)?;
    let snapshot = players.load_player_snapshot(account).await?;
    let special_cards = players
        .active_special_cards(account)
        .await
        .ok()
        .map(|cards| {
            cards
                .iter()
                .map(|card| (card.effect, card.amount))
                .collect()
        });
    let character = match body.character_type_id {
        None => None,
        Some(type_id) => {
            let (part_type_ids, _) = layout_parts(catalog, type_id, &body.parts)?;
            let (aux_type_ids, _) = layout_rings(catalog, &body.rings)?;
            Some(CharacterInputs {
                type_id,
                upgrades: body.stats,
                mastery: body.mastery,
                cards: body.cards,
                // A part placed in the build is owned once saved, so it opens its slots.
                part_uids: part_type_ids.map(|type_id| u32::from(type_id != 0)),
                part_type_ids,
                aux_type_ids,
            })
        }
    };
    let inputs = LoadoutInputs {
        level: snapshot.profile.level().level,
        character,
        club: body.club_type_id.map(|type_id| ClubInputs {
            type_id,
            upgrades: body.club_upgrades,
            workshop: body.club_workshop_stats,
        }),
        caddie: body.caddie_type_id,
        mascot: body.mascot_type_id,
        special_cards,
    };
    let card_slots = inputs.character.as_ref().map(|character| {
        let worn: Vec<(u32, u32)> = character
            .part_type_ids
            .iter()
            .copied()
            .zip(character.part_uids)
            .collect();
        card_slot_states(catalog, &worn)
    });
    Ok(Json(PreviewResult {
        derived: derive(Some(catalog), &inputs),
        card_slots,
    }))
}

/// The preview: the loadout totals, and the card slots the draft's parts leave open.
#[derive(Serialize)]
pub(crate) struct PreviewResult {
    #[serde(flatten)]
    derived: DerivedBody,
    #[serde(skip_serializing_if = "Option::is_none")]
    card_slots: Option<Vec<CardSlotState>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_part_type_id_names_its_slot_and_character() {
        // A tee for character 0 in slot 3 (`0x6000 >> 13`).
        assert_eq!(part_slot(0x0800_6007), 3);
        assert_eq!(part_character(0x0800_6007), 0);
        // The same layout for character 2.
        assert_eq!(part_character(0x0808_2000), 2);
        assert_eq!(part_slot(0x0808_2000), 1);
    }

    #[test]
    fn cards_go_only_to_their_own_slots() {
        assert!(card_fits(CardKind::Character, 1));
        assert!(card_fits(CardKind::Character, 4));
        assert!(!card_fits(CardKind::Character, 5));
        assert!(card_fits(CardKind::Caddie, 8));
        assert!(!card_fits(CardKind::Caddie, 9));
        assert!(card_fits(CardKind::Npc, 12));
        assert!(!card_fits(CardKind::Special, 1));
    }

    fn club(workshop_type: i32) -> pangya_data::ClubSetDefinition {
        pangya_data::ClubSetDefinition {
            type_id: ItemTypeId::new(0x1000_0000),
            base: [6, 6, 4, 3, 3],
            slots: [8, 9, 8, 3, 3],
            workshop_type,
            recovery_points: 0,
            mastery_rate: 0.0,
            rank_s_stat: 0,
            rank_exp_type: 0,
            transformable: false,
            pangya_logo: 0,
        }
    }

    #[test]
    fn club_upgrades_stop_at_the_room_plus_workshop_points() {
        let air_knight = club(0);
        assert_eq!(check_club(&air_knight, [2, 3, 4, 0, 0], [0; 5]), Ok(()));
        assert_eq!(
            check_club(&air_knight, [3, 0, 0, 0, 0], [0; 5]),
            Err(AdminError::BadRequest("upgrade_out_of_range"))
        );
        // One workshop point in power makes room for a third upgrade.
        assert_eq!(
            check_club(&air_knight, [3, 0, 0, 0, 0], [1, 0, 0, 0, 0]),
            Ok(())
        );
    }

    #[test]
    fn workshop_points_need_a_workshop_and_stay_ranked() {
        assert_eq!(
            check_club(&club(-1), [0; 5], [1, 0, 0, 0, 0]),
            Err(AdminError::BadRequest("no_workshop"))
        );
        // Slots add up to 31; 28 more points reach 59, the last ranked total.
        assert_eq!(check_club(&club(0), [0; 5], [10, 10, 8, 0, 0]), Ok(()));
        assert_eq!(
            check_club(&club(0), [0; 5], [10, 10, 9, 0, 0]),
            Err(AdminError::BadRequest("workshop_out_of_range"))
        );
        assert_eq!(
            check_club(&club(0), [0; 5], [-1, 0, 0, 0, 0]),
            Err(AdminError::BadRequest("workshop_out_of_range"))
        );
    }
}
