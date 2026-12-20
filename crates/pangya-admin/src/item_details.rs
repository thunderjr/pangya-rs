//! What one equippable item adds: its stats, the upgrade and card slots it opens, and its drive
//! bonus, read from the client's own tables with the same `pangya-data` readers the loadout
//! totals use (`equipment_stats`, `Catalog::part_card_slots`, `Catalog::club_set`).
//!
//! Every field is `null` when the loaded table cannot say, never a guessed zero.

use pangya_data::{Catalog, CatalogKind, StatArray};
use pangya_domain::{ItemTypeId, PartCardSlotOverride};
use serde::Serialize;

/// Character, caddie and NPC card slot counts.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub(crate) struct CardSlotCounts {
    pub character: u16,
    pub caddie: u16,
    pub npc: u16,
}

impl From<pangya_data::PartCardSlots> for CardSlotCounts {
    fn from(slots: pangya_data::PartCardSlots) -> Self {
        Self {
            character: slots.character,
            caddie: slots.caddie,
            npc: slots.npc,
        }
    }
}

impl From<&PartCardSlotOverride> for CardSlotCounts {
    fn from(entry: &PartCardSlotOverride) -> Self {
        Self {
            character: u16::from(entry.character),
            caddie: u16::from(entry.caddie),
            npc: u16::from(entry.npc),
        }
    }
}

#[derive(Debug, Default, PartialEq, Serialize)]
pub(crate) struct ItemDetails {
    /// Power, control, accuracy, spin, curve the item adds (`c[5]`); a club set's base stats.
    #[serde(skip_serializing_if = "Option::is_none")]
    stats: Option<StatArray>,
    /// Upgrade slots the item opens per stat; a club set's slot ceilings.
    #[serde(skip_serializing_if = "Option::is_none")]
    stat_slots: Option<StatArray>,
    /// Card slots a part opens while worn, as the loaded client table says.
    #[serde(skip_serializing_if = "Option::is_none")]
    card_slots: Option<CardSlotCounts>,
    /// An operator override of those counts (`/card-slots`), which reaches the game with the
    /// next client data publish.
    #[serde(skip_serializing_if = "Option::is_none")]
    card_slots_override: Option<CardSlotCounts>,
    /// Yards added to the drive (rings, mascots).
    #[serde(skip_serializing_if = "Option::is_none")]
    drive: Option<u16>,
    /// Whether a ring's drive bonus applies only with its switch on (`Ability.iff`).
    #[serde(skip_serializing_if = "Option::is_none")]
    drive_switched: Option<bool>,
    /// A club set's upgrade room per stat: `slots - base`.
    #[serde(skip_serializing_if = "Option::is_none")]
    upgrade_room: Option<StatArray>,
}

impl ItemDetails {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// The details of one catalog row, or `None` for a family that adds nothing to a loadout.
pub(crate) fn item_details(
    catalog: &Catalog,
    kind: CatalogKind,
    type_id: ItemTypeId,
    overrides: &[PartCardSlotOverride],
) -> Option<ItemDetails> {
    let mut details = ItemDetails::default();
    match kind {
        CatalogKind::Character => details.stats = catalog.character_base_stats(type_id),
        CatalogKind::CharacterPart => {
            details.stats = catalog.part_stats(type_id);
            details.stat_slots = catalog.part_stat_slots(type_id);
            details.card_slots = catalog.part_card_slots(type_id).map(CardSlotCounts::from);
            details.card_slots_override = overrides
                .iter()
                .find(|entry| entry.item_type_id == type_id)
                .map(CardSlotCounts::from);
        }
        CatalogKind::AuxPart => {
            if let Some(ring) = catalog.aux_part_stats(type_id) {
                details.stats = Some(ring.stats);
                details.stat_slots = Some(ring.slots);
                details.drive = Some(ring.power_drive);
            }
            if catalog.has_abilities() {
                details.drive_switched = Some(
                    catalog
                        .item_ability(type_id)
                        .is_some_and(|ability| ability.drive_is_switched()),
                );
            }
        }
        CatalogKind::Caddie => details.stats = catalog.caddie_stats(type_id),
        CatalogKind::Mascot => {
            if let Some(mascot) = catalog.mascot_stats(type_id) {
                details.stats = Some(mascot.stats);
                details.drive = Some(mascot.power_drive);
            }
        }
        CatalogKind::ClubSet => {
            if let Some(club) = catalog.club_set(type_id) {
                details.stats = Some(club.base);
                details.stat_slots = Some(club.slots);
                details.upgrade_room = Some(std::array::from_fn(|stat| club.upgrade_room(stat)));
            }
        }
        CatalogKind::Card => {
            details.stat_slots = catalog.card_stats(type_id).map(|card| card.slots)
        }
        _ => return None,
    }
    (!details.is_empty()).then_some(details)
}
