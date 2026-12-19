//! Stat and power fields of the equipment tables, read for a player's loadout totals.
//!
//! Each reader accepts only record widths whose layout was measured against the shipped U.S.
//! tables; any other width (or a synthetic catalog) reads as `None`, never as guessed bytes.
//! Field order follows SuperSS-Dev's `IFF::` structs (`Projeto IOCP/TYPE/data_iff.h`), shifted
//! for the 168-byte PAK record base. The anchors are checked against the real tables in
//! `tests/real_client_tables.rs`.

use pangya_domain::{CHARACTER_STAT_COUNT, ItemTypeId};

use super::{
    CLIENT_CARD_EFFECT_OFFSET, CLIENT_MANIFEST_VERSION, CLIENT_PAK_PART_RECORD_BYTES,
    CLIENT_PAK_PART_STAT_SLOTS_OFFSET, CLIENT_PART_RECORD_BYTES, CLIENT_PART_STAT_SLOTS_OFFSET,
    CLIENT_TYPE_ID_OFFSET, Catalog, CatalogKind, CatalogRecord, record_width,
};

/// Stats in wire order: power, control, accuracy, spin, curve.
pub type StatArray = [u16; CHARACTER_STAT_COUNT];

/// PAK `Character.iff` width: `IFF::Character` after the 168-byte base (`data_iff.h:719-729`).
pub const CLIENT_PAK_CHARACTER_RECORD_BYTES: usize = 396;
/// PAK `Character.iff`: `c[5]` (`u16`) after `mpet[40]` and `textura[3][40]`. Nuri reads
/// `9, 11, 6, 2, 2`.
pub const CLIENT_PAK_CHARACTER_STATS_OFFSET: usize = 0x148;
/// `Part.iff`: `c[5]` (`u16`) sits right before `slot[5]` in both generations (`data_iff.h:359-361`).
const PART_STATS_BEFORE_SLOTS: usize = 2 * CHARACTER_STAT_COUNT;
/// PAK `AuxPart.iff` width: `IFF::AuxPart` after the 168-byte base (`data_iff.h:550-583`).
pub const CLIENT_PAK_AUX_PART_RECORD_BYTES: usize = 204;
/// PAK `AuxPart.iff`: `c[5]` (`u8`) after `cc[5]` (`u16`).
pub const CLIENT_PAK_AUX_PART_STATS_OFFSET: usize = 0xb2;
/// PAK `AuxPart.iff`: `slot[5]` (`u8`).
pub const CLIENT_PAK_AUX_PART_SLOTS_OFFSET: usize = 0xb7;
/// PAK `AuxPart.iff`: `efeito.power_drive` (`u16`), the first of six effect words. The Crimson
/// Ring (`0x70010080`) reads 4, which its description gives as "drive 4y further".
pub const CLIENT_PAK_AUX_PART_POWER_DRIVE_OFFSET: usize = 0xbc;
/// PAK `Caddie.iff`: `c[5]` (`u16`) after `valor_mensal` and `mpet[40]` (`data_iff.h:620-626`).
/// Ancient Pippin reads `2, 0, 0, 0, 0`.
pub const CLIENT_PAK_CADDIE_STATS_OFFSET: usize = 0xd4;
/// PAK `Mascot.iff` width. Four bytes wider than SuperSS's `IFF::Mascot` (`data_iff.h:521-548`):
/// the U.S. table stores the five prices as `u16`.
pub const CLIENT_PAK_MASCOT_RECORD_BYTES: usize = 284;
/// PAK `Mascot.iff`: `c[5]` (`u8`) after the ten price bytes. Ember and the SD mascots of Hana,
/// Cecilia and Spika, whose descriptions say "+1 to all your stats", read `1, 1, 1, 1, 1`.
pub const CLIENT_PAK_MASCOT_STATS_OFFSET: usize = 0x102;
/// PAK `Mascot.iff`: drive bonus in yards, one byte right after `c[5]`. Wikky (P) and (R), whose
/// descriptions say "increases your Drive by 2 yards", read 2 and no other mascot field does.
/// The following effect words are then `u16`-aligned: Cocoa's Pang bonus (120) at `0x10c`,
/// Puff's experience bonus (120) at `0x10e`, Billy's extra item slot (1) at `0x110`, matching
/// their descriptions.
pub const CLIENT_PAK_MASCOT_POWER_DRIVE_OFFSET: usize = 0x107;
/// PAK `Card.iff` width: `IFF::Card` after the 168-byte base, with `flag1`/`flag2`
/// (`data_iff.h:680-705`).
pub const CLIENT_PAK_CARD_RECORD_BYTES: usize = 360;
/// U.S. base `Card.iff` width.
const CLIENT_US_CARD_RECORD_BYTES: usize = super::CLIENT_CARD_RECORD_BYTES;
/// Card `c[5]` (`u16`) sits ten bytes before the effect in both generations.
const CARD_STATS_BEFORE_EFFECT: usize = 2 * CHARACTER_STAT_COUNT;
/// PAK `Card.iff`: effect type and amount. Pippin (N) reads `2, 1`, Lolo (SC) `5, 8`.
pub const CLIENT_PAK_CARD_EFFECT_OFFSET: usize = 0xdc;

/// A ring's stats, stat slots and drive bonus.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AuxPartStats {
    /// Direct stat bonus.
    pub stats: StatArray,
    /// Upgrade slots it opens.
    pub slots: StatArray,
    /// Yards of drive it adds (SuperSS `efeito.power_drive`), subject to its ability.
    pub power_drive: u16,
}

/// A mascot's stats and drive bonus.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MascotStats {
    /// Direct stat bonus.
    pub stats: StatArray,
    /// Yards of drive it adds.
    pub power_drive: u16,
}

/// A card's stat slots and effect, as the power derivation needs them.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CardStats {
    /// Upgrade slots a character card opens (SuperSS `card->c[stat]`).
    pub slots: StatArray,
    /// Effect type.
    pub effect: u16,
    /// Effect amount.
    pub amount: u16,
}

/// Reads one field of a record by its full-record offset.
fn bytes_at(record: &CatalogRecord, offset: usize, len: usize) -> Option<&[u8]> {
    let start = offset.checked_sub(CLIENT_TYPE_ID_OFFSET + 4)?;
    record.opaque.get(start..start.checked_add(len)?)
}

fn u16_at(record: &CatalogRecord, offset: usize) -> Option<u16> {
    let bytes = bytes_at(record, offset, 2)?;
    Some(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn words(record: &CatalogRecord, offset: usize) -> Option<StatArray> {
    let mut out = [0; CHARACTER_STAT_COUNT];
    for (index, value) in out.iter_mut().enumerate() {
        *value = u16_at(record, offset + 2 * index)?;
    }
    Some(out)
}

fn bytes5(record: &CatalogRecord, offset: usize) -> Option<StatArray> {
    let bytes = bytes_at(record, offset, CHARACTER_STAT_COUNT)?;
    let mut out = [0; CHARACTER_STAT_COUNT];
    for (value, byte) in out.iter_mut().zip(bytes) {
        *value = u16::from(*byte);
    }
    Some(out)
}

impl Catalog {
    /// A client-table record of `kind` and exactly `width` bytes.
    fn measured(
        &self,
        kind: CatalogKind,
        type_id: ItemTypeId,
        width: usize,
    ) -> Option<&CatalogRecord> {
        if self.0.manifest_version != CLIENT_MANIFEST_VERSION {
            return None;
        }
        self.record(kind, type_id)
            .filter(|record| record_width(record) == width)
    }

    /// A character's base stats (SuperSS `Character::c[5]`).
    #[must_use]
    pub fn character_base_stats(&self, type_id: ItemTypeId) -> Option<StatArray> {
        let record = self.measured(
            CatalogKind::Character,
            type_id,
            CLIENT_PAK_CHARACTER_RECORD_BYTES,
        )?;
        words(record, CLIENT_PAK_CHARACTER_STATS_OFFSET)
    }

    /// A worn part's direct stat bonus (SuperSS `Part::c[5]`), in either `Part.iff` generation.
    #[must_use]
    pub fn part_stats(&self, type_id: ItemTypeId) -> Option<StatArray> {
        if self.0.manifest_version != CLIENT_MANIFEST_VERSION {
            return None;
        }
        let record = self.record(CatalogKind::CharacterPart, type_id)?;
        let slots = match record_width(record) {
            CLIENT_PART_RECORD_BYTES => CLIENT_PART_STAT_SLOTS_OFFSET,
            CLIENT_PAK_PART_RECORD_BYTES => CLIENT_PAK_PART_STAT_SLOTS_OFFSET,
            _ => return None,
        };
        words(record, slots - PART_STATS_BEFORE_SLOTS)
    }

    /// A ring's stats, slots and drive bonus.
    #[must_use]
    pub fn aux_part_stats(&self, type_id: ItemTypeId) -> Option<AuxPartStats> {
        aux_part_stats(self.measured(
            CatalogKind::AuxPart,
            type_id,
            CLIENT_PAK_AUX_PART_RECORD_BYTES,
        )?)
    }

    /// A caddie's stats (SuperSS `Caddie::c[5]`).
    #[must_use]
    pub fn caddie_stats(&self, type_id: ItemTypeId) -> Option<StatArray> {
        let record = self.measured(
            CatalogKind::Caddie,
            type_id,
            super::CLIENT_PAK_CADDIE_RECORD_BYTES,
        )?;
        words(record, CLIENT_PAK_CADDIE_STATS_OFFSET)
    }

    /// A mascot's stats and drive bonus.
    #[must_use]
    pub fn mascot_stats(&self, type_id: ItemTypeId) -> Option<MascotStats> {
        mascot_stats(self.measured(CatalogKind::Mascot, type_id, CLIENT_PAK_MASCOT_RECORD_BYTES)?)
    }

    /// A card's stat slots and effect, in either `Card.iff` generation.
    #[must_use]
    pub fn card_stats(&self, type_id: ItemTypeId) -> Option<CardStats> {
        if self.0.manifest_version != CLIENT_MANIFEST_VERSION {
            return None;
        }
        card_stats(self.record(CatalogKind::Card, type_id)?)
    }
}

fn aux_part_stats(record: &CatalogRecord) -> Option<AuxPartStats> {
    Some(AuxPartStats {
        stats: bytes5(record, CLIENT_PAK_AUX_PART_STATS_OFFSET)?,
        slots: bytes5(record, CLIENT_PAK_AUX_PART_SLOTS_OFFSET)?,
        power_drive: u16_at(record, CLIENT_PAK_AUX_PART_POWER_DRIVE_OFFSET)?,
    })
}

fn mascot_stats(record: &CatalogRecord) -> Option<MascotStats> {
    Some(MascotStats {
        stats: bytes5(record, CLIENT_PAK_MASCOT_STATS_OFFSET)?,
        power_drive: u16::from(
            *bytes_at(record, CLIENT_PAK_MASCOT_POWER_DRIVE_OFFSET, 1)?.first()?,
        ),
    })
}

fn card_stats(record: &CatalogRecord) -> Option<CardStats> {
    let effect = match record_width(record) {
        CLIENT_US_CARD_RECORD_BYTES => CLIENT_CARD_EFFECT_OFFSET,
        CLIENT_PAK_CARD_RECORD_BYTES => CLIENT_PAK_CARD_EFFECT_OFFSET,
        _ => return None,
    };
    Some(CardStats {
        slots: words(record, effect - CARD_STATS_BEFORE_EFFECT)?,
        effect: u16_at(record, effect)?,
        amount: u16_at(record, effect + 2)?,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    /// A client record of `width` bytes with the given `(offset, bytes)` written in.
    fn record(width: usize, fields: &[(usize, &[u8])]) -> CatalogRecord {
        let mut row = vec![0_u8; width];
        for (offset, bytes) in fields {
            row[*offset..*offset + bytes.len()].copy_from_slice(bytes);
        }
        CatalogRecord {
            type_id: ItemTypeId::new(1),
            opaque: Arc::from(&row[CLIENT_TYPE_ID_OFFSET + 4..]),
            local_course_par: None,
            definition: None,
            character_part_slot: None,
            name: None,
            icon: None,
            mailable: false,
        }
    }

    fn le(words: &[u16]) -> Vec<u8> {
        words.iter().flat_map(|word| word.to_le_bytes()).collect()
    }

    #[test]
    fn a_ring_reads_stats_slots_and_drive() {
        let row = record(
            CLIENT_PAK_AUX_PART_RECORD_BYTES,
            &[
                (CLIENT_PAK_AUX_PART_STATS_OFFSET, &[1, 0, 2, 0, 0]),
                (CLIENT_PAK_AUX_PART_SLOTS_OFFSET, &[0, 1, 0, 0, 1]),
                (CLIENT_PAK_AUX_PART_POWER_DRIVE_OFFSET, &4_u16.to_le_bytes()),
            ],
        );
        assert_eq!(
            aux_part_stats(&row),
            Some(AuxPartStats {
                stats: [1, 0, 2, 0, 0],
                slots: [0, 1, 0, 0, 1],
                power_drive: 4
            })
        );
    }

    #[test]
    fn a_mascot_drive_bonus_is_the_byte_after_its_stats() {
        let row = record(
            CLIENT_PAK_MASCOT_RECORD_BYTES,
            &[
                (CLIENT_PAK_MASCOT_STATS_OFFSET, &[1, 1, 1, 1, 1]),
                (CLIENT_PAK_MASCOT_POWER_DRIVE_OFFSET, &[2]),
                // The Pang bonus word right after must not leak into the drive.
                (0x10c, &120_u16.to_le_bytes()),
            ],
        );
        assert_eq!(
            mascot_stats(&row),
            Some(MascotStats {
                stats: [1; 5],
                power_drive: 2
            })
        );
    }

    #[test]
    fn a_card_reads_in_both_table_generations() {
        for (width, effect) in [
            (CLIENT_US_CARD_RECORD_BYTES, CLIENT_CARD_EFFECT_OFFSET),
            (CLIENT_PAK_CARD_RECORD_BYTES, CLIENT_PAK_CARD_EFFECT_OFFSET),
        ] {
            let row = record(
                width,
                &[
                    (effect - CARD_STATS_BEFORE_EFFECT, &le(&[0, 2, 0, 1, 0])),
                    (effect, &le(&[5, 8])),
                ],
            );
            assert_eq!(
                card_stats(&row),
                Some(CardStats {
                    slots: [0, 2, 0, 1, 0],
                    effect: 5,
                    amount: 8
                }),
                "{width}"
            );
        }
    }

    #[test]
    fn an_unmeasured_card_width_reads_nothing() {
        assert_eq!(card_stats(&record(340, &[])), None);
    }
}
