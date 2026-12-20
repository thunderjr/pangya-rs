#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)
)]

//! Immutable, bounded synthetic IFF catalog loading for the local M3 GameService slice.
//!
//! U.S. 852 record layouts and sizes remain unattested. M3 validates only an explicit
//! eight-byte synthetic header and the first little-endian `u32` type identifier of
//! each manifest-sized record; every remaining record byte stays opaque.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read as _,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

use cap_std::{ambient_authority, fs::Dir};
use pangya_domain::{
    CHARACTER_STAT_COUNT, CatalogFingerprint, CharacterStat, CourseId, HairDye, InventoryClass,
    InventoryDurability, ItemCompatibility, ItemDefinition, ItemDurability, ItemKind, ItemSale,
    ItemStacking, ItemTypeId, MatchPlan, PlayerSnapshot, StarterGrant,
};
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use thiserror::Error;
use unicode_normalization::is_nfc;

mod equipment_stats;
pub use equipment_stats::{
    ABILITY_SWITCH_TWO_EFFECT, AuxPartStats, CLIENT_ABILITY_RECORD_BYTES,
    CLIENT_PAK_AUX_PART_RECORD_BYTES, CLIENT_PAK_CARD_EFFECT_OFFSET, CLIENT_PAK_CARD_RECORD_BYTES,
    CLIENT_PAK_CHARACTER_RECORD_BYTES, CLIENT_PAK_MASCOT_RECORD_BYTES, CardStats, ItemAbility,
    MascotStats, StatArray,
};

/// Original M3-M6 manifest schema version (kept byte/fingerprint compatible).
pub const MANIFEST_VERSION: u32 = 1;
/// Exact typed synthetic M7 manifest schema version.
pub const M7_MANIFEST_VERSION: u32 = 2;
/// Real U.S. client catalog schema version.
///
/// Records carry a small-valued word at offset 0 and the type ID at offset 4, and family
/// identity comes from the type ID's high byte rather than the header's binding value.
/// Measured against the acquired client; see `docs/data/US_CLIENT_IFF_STRUCTURE.md`.
pub const CLIENT_MANIFEST_VERSION: u32 = 3;
/// Byte offset of the type ID inside a real client record.
pub const CLIENT_TYPE_ID_OFFSET: usize = 4;
/// Offset of the Pang price in a real client item record.
///
/// Every client table this server reads shares the item header `pangbox/server`
/// (`pangya/iff/item.go`) documents: a four-byte active flag and id, a 40-byte name, a rank byte,
/// a 40-byte icon, then price. Verified against the acquired client by reading known shop rows
/// back out — "Air Knight Utility Set" at 10000 and "Candy Club Set" at 7500 match what the
/// client's own shop displays.
/// Byte offset of a real client record's fixed-width display name.
///
/// Every family shares one 0x90-byte record base — `enabled:u32 @0x00`, `iffId:u32 @0x04`,
/// `name:[40] @0x08`, `minLevel @0x30`, `icon:[40] @0x31`, `price:u32 @0x5c`,
/// `shopFlag @0x68` — confirmed independently by two references:
/// `hsreina--pangya-server/src/Iff/IffManager.IffEntry.pas` (`TIffbase`) and
/// `pangbox--server/pangya/iff/item.go`, the latter already this project's cited source for
/// the price and shop-flag offsets.
pub const CLIENT_NAME_OFFSET: usize = 0x08;
/// Fixed width of that name field.
pub const CLIENT_NAME_BYTES: usize = 40;
/// Byte offset of a real client record's icon base name.
///
/// Same shared base, one byte past `minLevel`. The value is a bare stem with no directory and
/// no extension — `club01_01`, `ball_01`, `item0_00` — which the client resolves against its own
/// mounted texture tree. This server never resolves it: it is read so an operator surface can
/// pair a row with the artwork the client would draw, and nothing on the wire derives from it.
pub const CLIENT_ICON_OFFSET: usize = 0x31;
/// Fixed width of that icon field.
pub const CLIENT_ICON_BYTES: usize = 40;
/// Byte offset of a real client record's Pang price.
pub const CLIENT_PRICE_OFFSET: usize = 0x5c;
/// Offset of the shop availability flag, immediately after price/discount/condition.
///
/// Followed by a separate currency byte at `0x69` (`MoneyFlag`) and a time-limit byte at `0x6a`
/// — see `opensource-references/pangbox--server/pangya/iff/item.go`. This byte is therefore a
/// set of shop flags on its own; it does **not** carry a currency nibble, and reading one out of
/// it is the mistake that once made two thirds of the shop invisible.
pub const CLIENT_SHOP_FLAG_OFFSET: usize = 0x68;
/// Bit of a client record's shop flag (`0x68`) marking a cash row, priced in Cookies
/// (SuperSS-Dev `IFF::ShopDados::FlagShop::is_cash`, `Projeto IOCP/TYPE/data_iff.h:65`).
///
/// Measured on the pristine U.S. 851 tables: among listed rows, those with this bit carry the
/// cash shop's prices (`Caddie.iff` median 6,600 against 80,000 without it; `Mascot.iff`
/// carries it on every listed row), so it is the currency, not `0x69`.
pub const CLIENT_SHOP_CASH_BIT: u8 = 0x01;
/// Offset of a client record's banner byte: bit 0 New, bit 1 Hot (SuperSS-Dev
/// `IFF::ShopDados::FlagShop::stIconShop`). The pristine U.S. tables hold only 0, 1 and 2 here.
pub const CLIENT_SHOP_BANNER_OFFSET: usize = 0x69;
/// The shop-flag bit that decides whether the client's shop UI lists a row.
///
/// Measured across the pristine U.S. 851 tables: a row with this bit set is never priced at
/// [`CLIENT_UNAVAILABLE_PRICE`], and a row without it almost always is — Part.iff 2,036 set / 0
/// sentinels against 5,289 clear / 4,365 sentinels, with the same split in Ball, ClubSet and
/// Item.
pub const CLIENT_SHOP_LISTED_BIT: u8 = 0x20;
/// Smallest client record this server can price.
pub const CLIENT_PRICED_RECORD_BYTES: usize = CLIENT_SHOP_FLAG_OFFSET + 2;
/// Price the client tables use to mark a row that is not really for sale.
///
/// Rows carrying it never have [`CLIENT_SHOP_LISTED_BIT`] set, so it is a belt-and-braces check
/// rather than the primary signal.
pub const CLIENT_UNAVAILABLE_PRICE: u32 = 10_000_000;
/// Stack ceiling applied to client consumables.
///
/// No client record carries a per-item stack limit. The reference server keeps a consumable's
/// count in `WarehouseItem::c[0]`, a signed 16-bit field (SuperSS-Dev
/// `Game Server/TYPE/pangya_game_st.h:1219`, `STDA_C_ITEM_QNTD` at `:1886`), and never caps it
/// lower, so the stack is bounded by that width. The retail shop sells 200- and 300-unit packs
/// (Auto Caliper, Time Booster), which any smaller ceiling would refuse outright.
pub const CLIENT_CONSUMABLE_MAX_STACK: u32 = i16::MAX as u32;
/// Record width of a real client `Item.iff` row: the 168-byte shared base, `tipo_item`,
/// `mpet[40]`, `c[5]` and `point` (SuperSS-Dev `Projeto IOCP/TYPE/data_iff.h:182-190`).
pub const CLIENT_ITEM_RECORD_BYTES: usize = 224;
/// Byte offset of an `Item.iff` record's `c[0]`: the units one shop purchase delivers.
///
/// SuperSS-Dev `item_manager::initItemFromBuyItem` (`Game Server/GAME/item_manager.cpp:340-360`)
/// treats it as the pack size: a client asking for exactly `c[0]` units is buying one pack and is
/// charged one price. In the U.S. 851 table Auto Caliper (`0x1a000040`) carries 200 and Time
/// Booster (`0x1a000011`) 300; ordinary consumables carry 1 or 10.
pub const CLIENT_ITEM_PACK_QUANTITY_OFFSET: usize = 212;
/// Byte offset of a real client `Part.iff` record's `slot[5]` stat-slot array.
///
/// Five little-endian `u16`, one per stat in power, control, accuracy, spin, curve order, each
/// the number of upgrade slots the part opens for that stat. Two references order the fields
/// identically — `c[5]` (direct stat bonus), then `slot[5]`, then `equippable_with[40]`, then
/// `sub_part[2]` — SuperSS-Dev `Projeto IOCP/TYPE/data_iff.h:359-362` and K4T `IffPartData`
/// (`C0..C4`, `Slot1..Slot5`). Anchored against the acquired U.S. 851 table, whose 524-byte
/// records carry `Part.iff` type ids in `sub_part` at `0x1f8`; counting back forty bytes of
/// `equippable_with` and ten of `slot` lands here, and every value in both arrays is a small
/// count (at most 10), never a type id or text.
///
/// This is the offset in the 524-byte records of the older U.S. base tables, whose shared record
/// base is 152 bytes. The tables the live client loads from the newest PAK use a 168-byte base
/// (K4T `IffManager/General/IFFCommon.cs`) and 544-byte records: see
/// [`CLIENT_PAK_PART_STAT_SLOTS_OFFSET`]. The width of the loaded table selects which applies.
pub const CLIENT_PART_STAT_SLOTS_OFFSET: usize = 0x1c6;
/// Distance from a `Part.iff` record's `slot[5]` array to its three card-slot counts:
/// `slot[5]` (10 bytes), `equippable_with[40]` and `sub_part[2]` (8 bytes) lie between them
/// (SuperSS-Dev `Projeto IOCP/TYPE/data_iff.h:361-366`). That puts them at `0x200` in the 524-byte
/// base table and `0x210` in the 544-byte PAK table.
pub const CLIENT_PART_CARD_SLOTS_AFTER_STAT_SLOTS: usize = 10 + 40 + 8;

/// Card slots one part opens while worn (`Part.iff` `character_slot`, `flag_caddie_card_slot`,
/// `npc_slot`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PartCardSlots {
    /// Character card slots.
    pub character: u16,
    /// Caddie card slots; non-zero opens the third caddie slot (slot 7).
    pub caddie: u16,
    /// NPC card slots.
    pub npc: u16,
}

/// The one card slot a worn part has to open: the third caddie slot (SuperSS
/// `isEquipedPartSlotThirdCaddieCardSlot`, `Projeto IOCP/TYPE/pangya_st.h:638-648`, checked at
/// `GAME/channel.cpp:7783`). Every other slot is always open. No reference server reads the
/// character and NPC counts, so they open nothing here either.
pub const THIRD_CADDIE_CARD_SLOT: u8 = 7;

impl PartCardSlots {
    /// Whether card slot `slot` (1-12) is open while parts summing to `self` are worn.
    #[must_use]
    pub const fn opens(self, slot: u8) -> bool {
        slot != THIRD_CADDIE_CARD_SLOT || self.caddie > 0
    }

    /// Adds one more worn part's counts.
    #[must_use]
    pub const fn plus(self, other: Self) -> Self {
        Self {
            character: self.character.saturating_add(other.character),
            caddie: self.caddie.saturating_add(other.caddie),
            npc: self.npc.saturating_add(other.npc),
        }
    }
}

/// Record width of the older base `Part.iff`.
pub const CLIENT_PART_RECORD_BYTES: usize = 524;
/// Byte offset of `slot[5]` in the PAK `Part.iff`'s 544-byte records.
///
/// Exactly SuperSS-Dev's `IFF::Part` after a 168-byte base: `mpet[40]`, `type_item`,
/// `position_mask`, `hide_mask`, `texture[3][40]`, `texture_org[3][40]`, `c[5]` at `0x1cc`, then
/// `slot[5]` here (`data_iff.h:271-361`). Anchored on the U.S. PAK table: "Skull Rider (N)"
/// (`0x0800081a`) opens one spin and one curve slot at `0x1dc`/`0x1de`, the same values the base
/// table carries 16 bytes earlier.
pub const CLIENT_PAK_PART_STAT_SLOTS_OFFSET: usize = 0x1d6;
/// Record width of the PAK `Part.iff`.
pub const CLIENT_PAK_PART_RECORD_BYTES: usize = 544;
/// Byte offset of the `u64` Pang price in a real client `Enchant.iff` record.
///
/// The record is `active:u32`, `typeid:u32`, `pang:u64` (SuperSS-Dev
/// `Projeto IOCP/TYPE/data_iff.h:880-885`); the U.S. 851 table's 16-byte records match, and its
/// first power row prices 2,100 Pang, the base K4T hardcodes for power
/// (`Py_Game/Client/Inventory/Data/PlayerCharacterData.cs:104`).
pub const CLIENT_ENCHANT_PANG_OFFSET: usize = 0x08;
/// Byte offset of a real client `QuestItem.iff` record's difficulty (`type`).
///
/// SuperSS-Dev's `IFF::QuestItem` (`Projeto IOCP/TYPE/data_iff.h:225-243`) follows the shared base
/// with `ulUnknown`, `type`, then `quest { qntd, _typeid[] }`, then the reward. The U.S. 851
/// table's 196-byte records carry exactly that order after a 152-byte base: zero at `0x98`, a
/// difficulty of 1 or 2 at `0x9c`, a quantity of 1 at `0xa0`, and `QuestStuff.iff` type ids
/// (`0x748…`) from `0xa4`. The U.S. record has room for five objective ids, not SuperSS-Dev's
/// ten, and names its reward as one `QuestStuff.iff` bundle row (`0x740…`) at `0xb8`.
pub const CLIENT_QUEST_TYPE_OFFSET: usize = 0x9c;
/// Byte offset of a `QuestItem.iff` record's objective count.
pub const CLIENT_QUEST_OBJECTIVE_COUNT_OFFSET: usize = 0xa0;
/// Byte offset of a `QuestItem.iff` record's objective (`QuestStuff.iff`) type ids.
pub const CLIENT_QUEST_OBJECTIVES_OFFSET: usize = 0xa4;
/// Objective slots in a U.S. `QuestItem.iff` record.
pub const CLIENT_QUEST_OBJECTIVE_SLOTS: usize = 5;
/// Byte offset of a `QuestItem.iff` record's reward bundle (`QuestStuff.iff`) type id.
pub const CLIENT_QUEST_REWARD_OFFSET: usize = 0xb8;
/// Record width of the older base `QuestItem.iff` described above.
pub const CLIENT_QUEST_RECORD_BYTES: usize = 196;
/// Record width of the PAK `QuestItem.iff`: exactly SuperSS-Dev's `IFF::QuestItem` after a 168-byte
/// base — `ulUnknown`, `type` at `0xac`, `quest { qntd at 0xb0, _typeid[10] at 0xb4 }`, then
/// `reward { _typeid[2] at 0xdc, qntd[2] at 0xe4, time[2] at 0xec }`, `ulUnknown2`
/// (`data_iff.h:225-243`). Its rewards are items, not a bundle row: "Score -5 or Better"
/// (`0x78000004`) pays fifty `0x1a000011` directly.
pub const CLIENT_PAK_QUEST_RECORD_BYTES: usize = 248;
/// PAK `QuestItem.iff`: difficulty.
pub const CLIENT_PAK_QUEST_TYPE_OFFSET: usize = 0xac;
/// PAK `QuestItem.iff`: objective count.
pub const CLIENT_PAK_QUEST_OBJECTIVE_COUNT_OFFSET: usize = 0xb0;
/// PAK `QuestItem.iff`: objective ids.
pub const CLIENT_PAK_QUEST_OBJECTIVES_OFFSET: usize = 0xb4;
/// PAK `QuestItem.iff`: objective slots.
pub const CLIENT_PAK_QUEST_OBJECTIVE_SLOTS: usize = 10;
/// PAK `QuestItem.iff`: reward item ids, followed by their quantities.
pub const CLIENT_PAK_QUEST_REWARDS_OFFSET: usize = 0xdc;
/// PAK `QuestItem.iff`: reward slots.
pub const CLIENT_PAK_QUEST_REWARD_SLOTS: usize = 2;
/// Byte offset of a `QuestStuff.iff` record's `counter_item._typeid[5]`.
///
/// SuperSS-Dev `IFF::QuestStuff` (`data_iff.h:206-222`) is the base then
/// `counter_item { _typeid[5], qntd[5] }`. The U.S. 851 table's 192-byte records end there: an
/// objective row names `CounterItem.iff` ids (`0x6c4…`) and targets, a reward bundle row names
/// the granted items and quantities in the same two arrays.
pub const CLIENT_QUEST_STUFF_ENTRIES_OFFSET: usize = 0x98;
/// Record width of the older base `QuestStuff.iff`.
pub const CLIENT_QUEST_STUFF_RECORD_BYTES: usize = 192;
/// Record width of the PAK `QuestStuff.iff`: SuperSS-Dev's `IFF::QuestStuff` after a 168-byte base,
/// `counter_item { _typeid[5], qntd[5] }` at [`CLIENT_PAK_QUEST_STUFF_ENTRIES_OFFSET`] then
/// `reward_item { _typeid[3], qntd[3], time[3] }` (`data_iff.h:206-222`).
pub const CLIENT_PAK_QUEST_STUFF_RECORD_BYTES: usize = 244;
/// PAK `QuestStuff.iff`: `counter_item._typeid[5]`.
pub const CLIENT_PAK_QUEST_STUFF_ENTRIES_OFFSET: usize = 0xa8;
/// Entry slots in a `QuestStuff.iff` record.
pub const CLIENT_QUEST_STUFF_SLOTS: usize = 5;

/// Record width of `CadieMagicBox.iff`: SuperSS-Dev's `IFF::CadieMagicBox`
/// (`Projeto IOCP/TYPE/data_iff.h:644-666`) — `seq`, `active`, `setor`, `character`, `level`,
/// one unknown word, `item_receive { typeid, qntd }`, `item_trade { typeid[4], qntd[4] }`,
/// `box_random_id`, `name[40]`, then the start and end `SYSTEMTIME`s.
pub const CLIENT_MAGIC_BOX_RECORD_BYTES: usize = 140;
/// Record width of `CadieMagicBoxRandom.iff`: `id, typeid, qntd, rate` (`data_iff.h:668-677`).
pub const CLIENT_MAGIC_BOX_DRAW_RECORD_BYTES: usize = 16;
/// Ingredient slots in a Magic Box recipe.
pub const MAGIC_BOX_INGREDIENT_SLOTS: usize = 4;

/// One Cadie's Magic Box recipe.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MagicBoxRecipe {
    /// One-based recipe number; the client asks for it zero-based.
    pub sequence: u32,
    /// Offered at all.
    pub active: bool,
    /// Minimum player level.
    pub level: u32,
    /// Item and quantity one exchange gives, when the recipe is not random.
    pub receive: (u32, u32),
    /// Ingredients as `(catalog id, quantity)`, zero ids unused, in slot order.
    pub ingredients: [(u32, u32); MAGIC_BOX_INGREDIENT_SLOTS],
    /// Draw table id, zero for a fixed recipe.
    pub random_box: u32,
    /// Offered from, as Unix seconds, when the recipe is time-limited.
    pub available_from: Option<i64>,
    /// Offered until, as Unix seconds, when the recipe is time-limited.
    pub available_until: Option<i64>,
}

impl MagicBoxRecipe {
    /// Whether the recipe is offered at `unix_seconds` (SuperSS-Dev `betweenTimeSystem`,
    /// `channel.cpp:7029-7031`).
    #[must_use]
    pub fn available_at(&self, unix_seconds: i64) -> bool {
        self.available_from.is_none_or(|from| unix_seconds >= from)
            && self
                .available_until
                .is_none_or(|until| unix_seconds <= until)
    }
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's `days_from_civil`).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// A Windows `SYSTEMTIME` at `offset` as Unix seconds; `None` for the all-zero "no date".
fn system_time_at(record: &[u8], offset: usize) -> Option<i64> {
    let field = |index: usize| -> Option<i64> {
        let at = offset + 2 * index;
        Some(i64::from(u16::from_le_bytes(
            record.get(at..at + 2)?.try_into().ok()?,
        )))
    };
    let year = field(0)?;
    if year == 0 {
        return None;
    }
    let (month, day) = (field(1)?, field(3)?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let seconds = field(4)? * 3600 + field(5)? * 60 + field(6)?;
    Some(days_from_civil(year, month, day) * 86_400 + seconds)
}

/// Record width of the PAK `Caddie.iff`: SuperSS-Dev's `IFF::Caddie` after a 168-byte base,
/// `valor_mensal` first (`Projeto IOCP/TYPE/data_iff.h:620-626`).
pub const CLIENT_PAK_CADDIE_RECORD_BYTES: usize = 224;
/// PAK `Caddie.iff`: the monthly fee in pang (`valor_mensal`), zero for a permanent caddie.
pub const CLIENT_PAK_CADDIE_MONTHLY_FEE_OFFSET: usize = 0xa8;

/// One daily quest definition read from `QuestItem.iff`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct QuestDefinition {
    /// Quest catalog id.
    pub type_id: ItemTypeId,
    /// Difficulty, `1` easy and `2` medium in the U.S. table (SuperSS-Dev also knows `3` hard).
    pub difficulty: u32,
    /// Objective (`QuestStuff.iff`) catalog ids, in record order.
    pub objectives: Vec<ItemTypeId>,
    /// Reward items as `(catalog id, quantity)`: read directly from a PAK record, or through the
    /// `QuestStuff.iff` bundle row an older base record names.
    pub rewards: Vec<(u32, u32)>,
}

/// Record width of the PAK `Achievement.iff`: SuperSS-Dev's `IFF::Achievement` after a 168-byte
/// base — `typeid_quest_index` at `0xa8`, `achievement_tipo`, `quest_name[10][129]`, `s_unknown`,
/// then `quest_typeid[10]` at [`CLIENT_ACHIEVEMENT_OBJECTIVES_OFFSET`] and `l_unknown`
/// (`data_iff.h:193-203`).
pub const CLIENT_ACHIEVEMENT_RECORD_BYTES: usize = 1512;
/// PAK `Achievement.iff`: the objective whose counter the others share (`typeid_quest_index`).
pub const CLIENT_ACHIEVEMENT_BASE_OBJECTIVE_OFFSET: usize = 0xa8;
/// PAK `Achievement.iff`: objective (`QuestStuff.iff`) ids.
pub const CLIENT_ACHIEVEMENT_OBJECTIVES_OFFSET: usize = 0x5bc;
/// PAK `Achievement.iff`: objective slots.
pub const CLIENT_ACHIEVEMENT_OBJECTIVE_SLOTS: usize = 10;

/// Record width of the PAK `Course.iff`: SuperSS-Dev's `IFF::Course` after a 168-byte base —
/// `mpet[40]`, `gbin[40]`, `star`, `xml[43]`, `rate_pang`, `seq[40]`, two `BonusPangScore`
/// blocks, then `par_score_hole { par_hole[18], min_score_hole[18], max_score_hole[18] }`
/// (`Projeto IOCP/TYPE/data_iff.h`, `struct Course`).
pub const CLIENT_PAK_COURSE_RECORD_BYTES: usize = 440;
/// PAK `Course.iff`: `par_score_hole.par_hole[18]`.
pub const CLIENT_PAK_COURSE_HOLE_PARS_OFFSET: usize = 384;
/// PAK `Course.iff`: the `star` byte, difficulty stars in its low nibble.
pub const CLIENT_PAK_COURSE_STAR_OFFSET: usize = 248;
/// PAK `Course.iff`: `rate_pang`, a little-endian `f32` after the 43-byte `xml`.
pub const CLIENT_PAK_COURSE_PANG_RATE_OFFSET: usize = 292;
/// `iff::COURSE` type ids are `0x28000000` plus the zero-based wire course ordinal.
const COURSE_TYPE_ID_BASE: u32 = 0x2800_0000;

/// Record width of the PAK `SetItem.iff`: SuperSS-Dev's `IFF::SetItem` after a 168-byte base,
/// `packege { qntd, item_typeid[10], item_qntd[10] }` then `c[5]` and `point`
/// (`Projeto IOCP/TYPE/data_iff.h`, `struct SetItem`).
pub const CLIENT_PAK_SET_ITEM_RECORD_BYTES: usize = 244;
/// PAK `SetItem.iff`: `packege.item_typeid[10]`, followed by `item_qntd[10]` as `u16`s.
pub const CLIENT_PAK_SET_ITEM_CONTENTS_OFFSET: usize = 0xac;
/// Content slots in a set.
pub const SET_ITEM_CONTENT_SLOTS: usize = 10;

/// Record width of the PAK `ClubSet.iff`: SuperSS-Dev's `IFF::ClubSet` after a 168-byte base —
/// `club[4]`, `c[5]`, `slot[5]`, then `WorkShop { tipo, rank_s_stat, total_recovery, rate,
/// tipo_rank_s, flag_transformar }`, `ulUnknown` and `text_pangya`
/// (`Projeto IOCP/TYPE/data_iff.h`, `struct ClubSet`).
pub const CLIENT_PAK_CLUB_SET_RECORD_BYTES: usize = 236;
/// PAK `ClubSet.iff`: base stats `c[5]`, followed by the stat ceilings `slot[5]`.
pub const CLIENT_PAK_CLUB_SET_STATS_OFFSET: usize = 0xb8;
/// PAK `ClubSet.iff`: the `WorkShop` block.
pub const CLIENT_PAK_CLUB_SET_WORKSHOP_OFFSET: usize = 0xcc;

/// One club set's stats and workshop settings from `ClubSet.iff`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClubSetDefinition {
    /// Club set catalog id.
    pub type_id: ItemTypeId,
    /// Stats the set comes with, in wire stat order.
    pub base: [u16; CHARACTER_STAT_COUNT],
    /// Highest each stat can reach by upgrading.
    pub slots: [u16; CHARACTER_STAT_COUNT],
    /// Workshop type: `-1` takes neither level-ups nor rank-ups.
    pub workshop_type: i32,
    /// Recovery points a new set starts with.
    pub recovery_points: u32,
    /// Mastery earned per hole played.
    pub mastery_rate: f32,
    /// The stat a rank S rank-up raises as a bonus (`work_shop.rank_s_stat`).
    pub rank_s_stat: u32,
    /// Which `ClubSetWorkShopRankUpExp.iff` row prices its rank-ups (`work_shop.tipo_rank_s`).
    pub rank_exp_type: u32,
    /// Whether a rank-up may offer a transform into a special set (`work_shop.flag_transformar`,
    /// non-zero as SuperSS-Dev reads it).
    pub transformable: bool,
    /// The logo number shown on a pangya; special sets share their base set's, which is how
    /// SuperSS-Dev groups a transform family (`text_pangya`, `iff.cpp:1445-1466`).
    pub pangya_logo: u32,
}

impl ClubSetDefinition {
    /// Upgrades a stat can take on top of the base, before workshop gains
    /// (`slot[stat] - c[stat]`, `channel.cpp:8441`).
    #[must_use]
    pub fn upgrade_room(&self, stat: usize) -> u16 {
        self.slots[stat].saturating_sub(self.base[stat])
    }
}

/// Record width of `PointShop.iff`: `active, typeid, point, quantity, flag` (SuperSS-Dev
/// `IFF::PointShop`, `Projeto IOCP/TYPE/data_iff.h:1484-1491`).
pub const CLIENT_POINT_SHOP_RECORD_BYTES: usize = 20;
/// Offset of a client record's Tiki shop block, right after the shop block: `items_per_points:u32,
/// points_per_items:u32, mileage:u16, bonus_prob:u16, bonus[2]:u16, kind:u32, tiki_pang:u32`
/// (SuperSS-Dev `IFF::TikiShopDados`, `data_iff.h:118-132`).
pub const CLIENT_TIKI_OFFSET: usize = 0x6c;

/// Record width of `GrandPrixData.iff` (SuperSS-Dev `IFF::GrandPrixData`,
/// `Projeto IOCP/TYPE/data_iff.h:1070-1133`, packed).
pub const CLIENT_GRAND_PRIX_DATA_RECORD_BYTES: usize = 816;
/// Record width of `GrandPrixConditionEquip.iff`: `active, typeid, item_typeid, info[512],
/// unknown` (`data_iff.h:1054-1061`).
pub const CLIENT_GRAND_PRIX_CONDITION_RECORD_BYTES: usize = 528;
/// Record width of `GrandPrixRankReward.iff` (`data_iff.h:1136-1148`).
pub const CLIENT_GRAND_PRIX_RANK_REWARD_RECORD_BYTES: usize = 76;
/// Record width of `GrandPrixSpecialHole.iff` (`data_iff.h:1151-1158`).
pub const CLIENT_GRAND_PRIX_SPECIAL_HOLE_RECORD_BYTES: usize = 20;
/// Record width of `GrandPrixAIOptionalData.sff` (`data_iff.h:1029-1051`).
pub const CLIENT_GRAND_PRIX_AI_RECORD_BYTES: usize = 604;

/// A wall-clock hour and minute from a Grand Prix row's `SYSTEMTIME`; SuperSS compares only
/// these two (`channel.cpp:4378-4395` zeroes the date before comparing).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct GrandPrixClock {
    /// Hour, 0-23.
    pub hour: u16,
    /// Minute, 0-59.
    pub minute: u16,
}

impl GrandPrixClock {
    /// Whether the row left this time unset (SuperSS `isEmpty`).
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.hour == 0 && self.minute == 0
    }
}

/// One Grand Prix event from `GrandPrixData.iff` (SuperSS-Dev `IFF::GrandPrixData`).
///
/// The type id packs the event's family: bits 24-25 are 3 for a limited event and 0 for a
/// regular one, and bits 19-23 are its tab (0 Rookie, 1 Beginner, 2 Junior, 3 Senior;
/// `iff.cpp:564-578`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GrandPrixEvent {
    /// The event's type id.
    pub type_id: u32,
    /// Links the event to its rank rewards, special holes, equipment condition and clear record.
    pub link: u32,
    /// Server event bit that must be active; zero for always.
    pub event_type: u32,
    /// Seconds per hole, zero for no limit.
    pub hole_seconds: u16,
    /// Display name.
    pub name: Box<str>,
    /// Ticket item and how many entry takes, zero quantity for none.
    pub ticket: (u32, u32),
    /// Natural wind.
    pub natural_wind: bool,
    /// Short game.
    pub short_game: bool,
    /// The rule (artifact) applied to the room.
    pub rule: u32,
    /// Course ordinal.
    pub course: u8,
    /// Hole progression.
    pub hole_mode: u8,
    /// Holes played.
    pub hole_count: u8,
    /// Player level window, zero maximum for none.
    pub level: (u8, u8),
    /// Average-score window, zero maximum for none.
    pub average_score: (u32, u32),
    /// AI scores relative to par: best, middle and worst.
    pub bot_scores: (i32, i32, i32),
    /// AI class the field is drawn from.
    pub class: u32,
    /// Rewards every finisher gets: type id, quantity, days (zero for permanent).
    pub rewards: Vec<(u32, u32, u32)>,
    /// When the room opens.
    pub open: GrandPrixClock,
    /// When play starts.
    pub start: GrandPrixClock,
    /// The event that must be cleared first, when `locked`.
    pub requires_clear: u32,
    /// Whether `requires_clear` gates entry.
    pub locked: bool,
}

impl GrandPrixEvent {
    /// Bits 19-23 of the type id: 0 Rookie, 1 Beginner, 2 Junior, 3 Senior.
    #[must_use]
    pub const fn tab(&self) -> u32 {
        (self.type_id & 0x00ff_ffff) >> 19
    }

    /// A regular event, as opposed to a limited one (bits 24-25).
    #[must_use]
    pub const fn is_regular(&self) -> bool {
        (self.type_id & 0x0300_0000) >> 24 == 0
    }

    /// A Rookie-tab regular event: played as a private instance the player starts at will,
    /// rather than a scheduled room (`room_grand_prix.cpp:40-44`, `:378-386`).
    #[must_use]
    pub const fn is_rookie_instance(&self) -> bool {
        self.tab() == 0 && self.is_regular()
    }
}

/// What one finishing rank of a Grand Prix earns (`GrandPrixRankReward.iff`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GrandPrixRankReward {
    /// The rank, 1 for first.
    pub rank: u32,
    /// Items and quantities.
    pub items: Vec<(u32, u32)>,
    /// Trophy item.
    pub trophy: u32,
}

/// One legacy Tiki shop offer from `PointShop.iff`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PointShopOffer {
    /// The item offered.
    pub type_id: u32,
    /// Tiki points one lot costs.
    pub points: u32,
    /// Units one lot grants.
    pub quantity: u32,
}

/// A client record's active Tiki block (SuperSS-Dev `IFF::TikiShopDados`, `data_iff.h:118-132`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TikiBlock {
    /// Units one legacy exchange takes (zero in the table reads as one).
    pub items_per_lot: u32,
    /// Tiki points one legacy exchange gives (zero in the table reads as one).
    pub points_per_lot: u32,
    /// Mileage one unit recycles into.
    pub mileage: u32,
    /// Chance weight of a mileage bonus.
    pub bonus_prob: u32,
    /// Smallest bonus.
    pub bonus_min: u32,
    /// Largest bonus.
    pub bonus_max: u32,
    /// 1 Pang item, 2 Cookie item, 3 rare item.
    pub kind: u32,
    /// Pang one recycled line costs.
    pub tiki_pang: u32,
}

/// What handing an item in at the legacy Tiki shop is worth, from its record's Tiki block.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TikiExchange {
    /// Units one exchange takes (zero in the table reads as one).
    pub items_per_lot: u32,
    /// Tiki points one exchange gives (zero in the table reads as one).
    pub points_per_lot: u32,
}

/// Record width of `CharacterMastery.iff`: `active, typeid, seq, stats, level, condition[5],
/// quantity[5]` (SuperSS-Dev `IFF::CharacterMastery`, `Projeto IOCP/TYPE/data_iff.h:733-745`).
pub const CLIENT_CHARACTER_MASTERY_RECORD_BYTES: usize = 60;

/// One step of a character's mastery: the slot `seq` unlocks once the player is at `level`
/// and hands in what `conditions` asks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CharacterMasteryStep {
    /// The mastery the step reaches, from 1.
    pub seq: u32,
    /// Stat points the step grants.
    pub stats: u32,
    /// Player level it needs.
    pub level: u32,
    /// Item or `QuestStuff.iff` ids and quantities; zero ids are unused.
    pub conditions: [(u32, u32); 5],
}

/// Record width of `CutinInfomation.iff`: `active, typeid, rare_typeid, rarity, condition,
/// sector, character, img[4] { sprite[40], kind:u32 }, duration` (SuperSS-Dev
/// `IFF::CutinInfomation`, `Projeto IOCP/TYPE/data_iff.h:850-877`).
pub const CLIENT_CUT_IN_RECORD_BYTES: usize = 208;
/// Images one cut-in layers.
pub const CUT_IN_IMAGES: usize = 4;
/// Width of one cut-in image's sprite name.
pub const CUT_IN_SPRITE_BYTES: usize = 40;

/// One cut-in animation from `CutinInfomation.iff`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CutInDefinition {
    /// The cut-in's catalog id, shared with its `Skin.iff` row.
    pub type_id: u32,
    /// Which shots show it: bit 0 a power shot, bit 1 a double power shot.
    pub condition: u32,
    /// Where on screen.
    pub sector: u32,
    /// The character it belongs to, by index.
    pub character: u32,
    /// Each layer's sprite name (NUL-padded, as stored) and animation.
    pub images: [([u8; CUT_IN_SPRITE_BYTES], u32); CUT_IN_IMAGES],
    /// How long it stays.
    pub duration: u32,
}

/// Record width of `LevelUpPrizeItem.iff`: `active:u8, name[33], level:u16, typeid[2]:u32,
/// qntd[2]:u32, time[2]:u32, description[132]` (SuperSS-Dev `IFF::LevelUpPrizeItem`,
/// `Projeto IOCP/TYPE/data_iff.h:1455-1470`).
pub const CLIENT_LEVEL_UP_PRIZE_RECORD_BYTES: usize = 192;

/// One item mailed for reaching a level.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LevelUpPrize {
    /// Catalog type id.
    pub type_id: u32,
    /// Quantity.
    pub quantity: u32,
    /// The table's duration field for a timed item; zero when it is permanent.
    pub time: u32,
}

/// Record width of `TimeLimitItem.iff`: `active:u32, typeid:u32, name[40], icon[40], type:u32,
/// percent:u32, time:u32` (SuperSS-Dev `IFF::TimeLimitItem`, `Projeto IOCP/TYPE/data_iff.h:
/// 1652-1661`); the U.S. table holds six such rows.
pub const CLIENT_TIME_LIMIT_ITEM_RECORD_BYTES: usize = 100;

/// One item buff an item starts when used (`0x00D8`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TimeLimitItem {
    /// Buff type: 1 experience %, 2 and 3 experience and Pang %, 4 experience +100 %, 5 Pang
    /// +100 % (SuperSS `ItemBuff::eTYPE`).
    pub kind: u32,
    /// Percentage, for the types that read one.
    pub percent: u32,
    /// Minutes the buff lasts.
    pub minutes: u32,
}

/// Record width of `ClubSetWorkShopLevelUpLimit.iff`: `tipo, rank, c[5]:u16, option:u16`.
pub const CLIENT_CLUB_WORKSHOP_LIMIT_RECORD_BYTES: usize = 20;
/// Record width of `ClubSetWorkShopLevelUpProb.iff`: `tipo, c[5]:u32`.
pub const CLIENT_CLUB_WORKSHOP_PROB_RECORD_BYTES: usize = 24;
/// Record width of `ClubSetWorkShopRankUpExp.iff`: `tipo, rank[6]:u32`.
pub const CLIENT_CLUB_WORKSHOP_RANK_EXP_RECORD_BYTES: usize = 28;

/// One achievement definition read from `Achievement.iff`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AchievementDefinition {
    /// Achievement catalog id.
    pub type_id: ItemTypeId,
    /// Objective whose counter accumulates for every level, when the achievement has one.
    pub base_objective: Option<ItemTypeId>,
    /// Objective (`QuestStuff.iff`) ids, in record order.
    pub objectives: Vec<ItemTypeId>,
}

/// Reads a little-endian `u32` at a full-record offset from a client record's opaque tail.
fn record_word(record: &CatalogRecord, offset: usize) -> Option<u32> {
    let start = offset.checked_sub(CLIENT_TYPE_ID_OFFSET + 4)?;
    let bytes: [u8; 4] = record
        .opaque
        .get(start..start.checked_add(4)?)?
        .try_into()
        .ok()?;
    Some(u32::from_le_bytes(bytes))
}

/// One byte of a client record, by its full-record offset.
fn record_byte(record: &CatalogRecord, offset: usize) -> Option<u8> {
    record
        .opaque
        .get(offset.checked_sub(CLIENT_TYPE_ID_OFFSET + 4)?)
        .copied()
}

/// `iff::CHARACTER << 26`, the type-id base of `Character.iff` rows.
const CHARACTER_TYPE_BASE: u32 = 0x0400_0000;

/// Full width of a client record, as the manifest declared it.
fn record_width(record: &CatalogRecord) -> usize {
    record.opaque.len() + CLIENT_TYPE_ID_OFFSET + 4
}

/// `iff::ENCHANT`, the item group whose type ids key `Enchant.iff` rows.
const ENCHANT_ITEM_GROUP: u32 = 0x0d;
/// Hard catalog stack bound independent of operator input.
pub const MAX_CATALOG_STACK: u32 = 10_000;
/// Maximum manifest bytes read from an operator mount.
pub const MAX_MANIFEST_BYTES: usize = 64 * 1024;
/// Maximum bytes read from one synthetic IFF file.
pub const MAX_IFF_BYTES: usize = 64 * 1024 * 1024;
/// Maximum manifest entries. The authored catalog ships 24 tables; the bound leaves room for the
/// tables the remaining subsystems need.
pub const MAX_MANIFEST_FILES: usize = 48;
/// Maximum synthetic record size.
pub const MAX_RECORD_SIZE: usize = 64 * 1024;
/// Synthetic IFF header byte length: `count:u16`, `binding:u16`, `version:u32`.
pub const IFF_HEADER_BYTES: usize = 8;

/// Minimum catalog families required by local synthetic M3.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[serde(rename_all = "snake_case")]
pub enum CatalogKind {
    /// Character records.
    Character,
    /// Club-set inventory records.
    ClubSet,
    /// Ball inventory records.
    Ball,
    /// Stackable consumable records (required by v2).
    Consumable,
    /// Character-compatible part records (required by v2).
    CharacterPart,
    /// Optional locally generated course records with local par metadata.
    Course,
    // ── families added when the shop was widened past the original six ──
    //
    // Every one of these is a table the client already ships and already lists in its shop; the
    // server simply never parsed them, so three of the client's six shop tabs had no catalog
    // behind them and every purchase from them was refused. They share the same 0x90-byte record
    // base as the original families, which is why they need no new parsing — only naming.
    /// Caddie records, the client's Caddie tab.
    Caddie,
    /// Caddie-equippable item records.
    CaddieItem,
    /// Mascot records, the client's Mascot tab.
    Mascot,
    /// Card records, the client's Card Holic tab.
    Card,
    /// My-room furniture records, part of the Decoration tab.
    Furniture,
    /// Character skin records, part of the Decoration tab.
    Skin,
    /// Hair-style records.
    HairStyle,
    /// Bundled clothing-set records.
    SetItem,
    /// Character stat upgrade price rows (`Enchant.iff`).
    ///
    /// Not an item family: each row prices one stat level, keyed by a type id that encodes the
    /// stat and the level being upgraded from. Optional; without it every stat upgrade is
    /// refused because no price can be read.
    Enchant,
    /// Daily quest definitions (`QuestItem.iff`). Not an item family; optional.
    QuestItem,
    /// Quest objectives and reward bundles (`QuestStuff.iff`). Not an item family; optional.
    QuestStuff,
    /// Achievement definitions (`Achievement.iff`). Not an item family; optional.
    Achievement,
    /// Cadie's Magic Box recipes (`CadieMagicBox.iff`). Not an item family and not keyed by a
    /// type id: rows are kept in table order. Optional; without it every exchange is refused.
    CaddieMagicBox,
    /// The weighted draws a random Magic Box recipe chooses from (`CadieMagicBoxRandom.iff`),
    /// kept in table order. Optional.
    CaddieMagicBoxRandom,
    /// Club workshop stat ceilings per workshop type and rank
    /// (`ClubSetWorkShopLevelUpLimit.iff`). Rows have no type id; kept by position.
    ClubWorkshopLevelLimit,
    /// Club workshop stat weights per workshop type (`ClubSetWorkShopLevelUpProb.iff`). Kept
    /// by position.
    ClubWorkshopLevelProb,
    /// Club workshop rank-up mastery thresholds (`ClubSetWorkShopRankUpExp.iff`). Kept by
    /// position.
    ClubWorkshopRankExp,
    /// Cut-in animations (`CutinInfomation.iff`). Its type ids are the cut-in skins' own, so the
    /// table is kept by position rather than in the type-id space `Skin.iff` already owns.
    CutInInformation,
    /// Character mastery slot steps (`CharacterMastery.iff`): several rows per character, so
    /// kept by position.
    CharacterMastery,
    /// Legacy Tiki shop offers (`PointShop.iff`): what Tiki points buy. Its type ids are the
    /// offered items' own, so it is kept by position.
    PointShop,
    /// Rings and other aux parts (`AuxPart.iff`), worn in a character's five aux slots.
    AuxPart,
    /// Grand Prix events (`GrandPrixData.iff`, issue #16): course, entry rules and rewards of
    /// each event. Kept by position like every server-only table.
    GrandPrixData,
    /// Items a Grand Prix requires the player to wear (`GrandPrixConditionEquip.iff`).
    GrandPrixConditionEquip,
    /// Grand Prix rewards and trophies by finishing rank (`GrandPrixRankReward.iff`).
    GrandPrixRankReward,
    /// Fixed hole sequences of special Grand Prix cards (`GrandPrixSpecialHole.iff`).
    GrandPrixSpecialHole,
    /// The AI golfers who fill a Grand Prix field (`GrandPrixAIOptionalData.sff`).
    GrandPrixAiOptionalData,
    /// The items mailed for reaching each level (`LevelUpPrizeItem.iff`, issue #125). Keyed by
    /// level, not by type id, so kept by position.
    LevelUpPrize,
    /// Ring and part ability rows (`Ability.iff`): which effects an item adds when worn, such as
    /// a ring whose drive bonus only applies while its switch effect is set to yards. Its rows
    /// start with the item's type id rather than the shared record header, so it is kept by
    /// position. Optional; without it a ring's drive bonus cannot be resolved.
    Ability,
    /// The buffs usable items start (`TimeLimitItem.iff`, issue #26). Not an item family; kept
    /// by position and searched by type id.
    TimeLimitItem,
}

/// One manifest file's check: its path, kind, and record count or first error.
pub type CatalogFileCheck = (PathBuf, CatalogKind, Result<usize, CatalogError>);

/// One versioned manifest entry.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ManifestFile {
    /// Canonical relative filename below the configured IFF directory.
    pub filename: PathBuf,
    /// Lowercase SHA-256 hex of the complete file.
    pub sha256: String,
    /// Catalog family.
    pub kind: CatalogKind,
    /// Expected synthetic header record count.
    pub count: u16,
    /// Expected synthetic header binding value.
    pub binding: u16,
    /// Expected synthetic header version value.
    pub version: u32,
    /// Exact byte width of each record, including its four-byte type ID.
    pub record_size: usize,
}

/// Versioned operator manifest.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct CatalogManifest {
    /// Manifest schema version.
    pub manifest_version: u32,
    /// Explicit file declarations.
    pub files: Vec<ManifestFile>,
}

/// One minimally parsed catalog record.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CatalogRecord {
    /// First four record bytes interpreted as little-endian type ID.
    pub type_id: ItemTypeId,
    /// Remaining unattested v1 record bytes. Exact v2 records always leave this empty.
    pub opaque: Arc<[u8]>,
    local_course_par: Option<u8>,
    definition: Option<ItemDefinition>,
    character_part_slot: Option<u8>,
    name: Option<Box<str>>,
    icon: Option<Box<str>>,
    /// The client lets this item go by mail and into a sale shop.
    mailable: bool,
}

/// The shop fields of a real client row, as the client will draw them (`IFF::ShopDados` and
/// `IFF::DateDados`, SuperSS-Dev `Projeto IOCP/TYPE/data_iff.h:46-137`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClientShopRow {
    /// Price, in the row's currency.
    pub price: u32,
    /// Shop flag (`0x68`).
    pub flag: u8,
    /// Banner byte (`0x69`).
    pub banner: u8,
    /// The date window, when `active_date` is set and both ends are valid dates (read as UTC).
    pub window: Option<(SystemTime, SystemTime)>,
}

impl ClientShopRow {
    /// Whether the client's shop lists the row and it is not priced at the unavailable sentinel.
    #[must_use]
    pub const fn listed(self) -> bool {
        self.flag & CLIENT_SHOP_LISTED_BIT != 0 && self.price != CLIENT_UNAVAILABLE_PRICE
    }

    /// Whether the row is drawn and charged in Cookies.
    #[must_use]
    pub const fn cookie(self) -> bool {
        self.flag & CLIENT_SHOP_CASH_BIT != 0
    }

    /// The New banner.
    #[must_use]
    pub const fn is_new(self) -> bool {
        self.banner & 0x01 != 0
    }

    /// The Hot banner.
    #[must_use]
    pub const fn is_hot(self) -> bool {
        self.banner & 0x02 != 0
    }
}

/// Offset of a client record's `active_date` word; the start and end `SYSTEMTIME`s follow.
const CLIENT_DATE_OFFSET: usize = 0x84;

/// A Windows `SYSTEMTIME` (year, month, day of week, day, hour, minute, second, milliseconds)
/// as a UTC instant, or `None` for an unset or impossible date.
fn systemtime(bytes: &[u8]) -> Option<SystemTime> {
    let word = |index: usize| -> Option<i64> {
        let at = index * 2;
        Some(i64::from(u16::from_le_bytes([
            *bytes.get(at)?,
            *bytes.get(at + 1)?,
        ])))
    };
    let (year, month, day) = (word(0)?, word(1)?, word(3)?);
    let (hour, minute, second) = (word(4)?, word(5)?, word(6)?);
    if year < 1970
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    // Days from the civil date (Howard Hinnant's algorithm, proleptic Gregorian).
    let shifted = if month <= 2 { year - 1 } else { year };
    let era = shifted.div_euclid(400);
    let year_of_era = shifted - era * 400;
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    let seconds = days * 86_400 + hour * 3_600 + minute * 60 + second;
    Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(u64::try_from(seconds).ok()?))
}

impl CatalogRecord {
    /// The row's shop fields as the client's own table carries them, for a real client row wide
    /// enough to hold them; `None` for the synthetic schemas.
    #[must_use]
    pub fn client_shop(&self) -> Option<ClientShopRow> {
        // `opaque` starts right after the type id.
        let base = CLIENT_TYPE_ID_OFFSET + 4;
        let at = |offset: usize| offset.checked_sub(base);
        let bytes = &*self.opaque;
        let price = bytes.get(at(CLIENT_PRICE_OFFSET)?..at(CLIENT_PRICE_OFFSET)? + 4)?;
        let flag = *bytes.get(at(CLIENT_SHOP_FLAG_OFFSET)?)?;
        let banner = *bytes.get(at(CLIENT_SHOP_BANNER_OFFSET)?)?;
        let window = bytes
            .get(at(CLIENT_DATE_OFFSET)?..at(CLIENT_DATE_OFFSET)? + 36)
            .filter(|date| u32::from_le_bytes([date[0], date[1], date[2], date[3]]) != 0)
            .and_then(|date| Some((systemtime(&date[4..20])?, systemtime(&date[20..36])?)));
        Some(ClientShopRow {
            price: u32::from_le_bytes(price.try_into().ok()?),
            flag,
            banner,
            window,
        })
    }

    /// Whether the client lets this item go by mail or into a sale shop; always `false` for
    /// the synthetic schemas, which carry no shop flag.
    #[must_use]
    pub const fn mailable(&self) -> bool {
        self.mailable
    }

    /// Returns the explicit local par only for a generated Course record.
    #[must_use]
    pub const fn local_course_par(&self) -> Option<u8> {
        self.local_course_par
    }

    /// Returns the client's own display name, when the record carries one.
    ///
    /// Present only for real client tables: the synthetic schemas have no name field, and a
    /// record narrower than the shared base yields `None` rather than a guess. Nothing on the
    /// wire is derived from this — it exists so an operator surface can show an item as
    /// something other than a bare hexadecimal type id.
    #[must_use]
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// Returns the client's own icon base name, when the record carries one.
    ///
    /// A bare stem — `club01_01` — with no directory and no extension, exactly as the table
    /// stores it. Resolving it to a file is the caller's problem and deliberately so: the
    /// artwork lives in the client's mounted PAK tree, which this server does not read.
    #[must_use]
    pub fn icon(&self) -> Option<&str> {
        self.icon.as_deref()
    }

    /// Returns the exact immutable v2 economy definition, if this is an item family.
    #[must_use]
    pub const fn definition(&self) -> Option<&ItemDefinition> {
        self.definition.as_ref()
    }

    /// Returns the closed generated character-part slot (`0..=7`) when applicable.
    #[must_use]
    pub const fn character_part_slot(&self) -> Option<u8> {
        self.character_part_slot
    }
}

/// U.S. `Card.iff` record width.
pub const CLIENT_CARD_RECORD_BYTES: usize = 336;
/// Rarity byte in a U.S. `Card.iff` record.
pub const CLIENT_CARD_RARITY_OFFSET: usize = 0x98;
/// Book volume (`u16`) in a U.S. `Card.iff` record.
pub const CLIENT_CARD_VOLUME_OFFSET: usize = 330;
/// Effect type (`u16`) in a U.S. `Card.iff` record, followed by its amount (`u16`): SuperSS
/// `Card::Efeito` after `tipo`, `mpet[41]` and `c[5]` (`Projeto IOCP/TYPE/data_iff.h`).
pub const CLIENT_CARD_EFFECT_OFFSET: usize = 204;
/// Minutes a timed special card lasts (`u16`) in a U.S. `Card.iff` record: SuperSS
/// `Card::tempo`, just before the volume.
pub const CLIENT_CARD_MINUTES_OFFSET: usize = 328;
/// Rarity byte in a PAK `Card.iff` record (issue #162): the same field order after the PAK's
/// 168-byte base, 16 bytes later than the U.S. table. Lolo (SC) (`0x7c400013`) reads 3.
pub const CLIENT_PAK_CARD_RARITY_OFFSET: usize = CLIENT_CARD_RARITY_OFFSET + 16;
/// Book volume (`u16`) in a PAK `Card.iff` record. Lolo (SC) reads 4.
pub const CLIENT_PAK_CARD_VOLUME_OFFSET: usize = CLIENT_CARD_VOLUME_OFFSET + 16;
/// Minutes a timed special card lasts (`u16`) in a PAK `Card.iff` record. Cocoa's Sweetness
/// (`0x7c800003`) reads 120.
pub const CLIENT_PAK_CARD_MINUTES_OFFSET: usize = CLIENT_CARD_MINUTES_OFFSET + 16;

/// Where one `Card.iff` generation keeps the fields the server reads.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CardLayout {
    rarity: usize,
    volume: usize,
    /// Effect type; its amount follows, and `c[5]` ends right before it.
    effect: usize,
    minutes: usize,
}

/// The layout of a `Card.iff` record of `width` bytes: the U.S. base table's 336-byte records
/// or the PAK's 360-byte ones, which add 16 bytes of base and SuperSS's trailing `flag1`/`flag2`
/// (`Projeto IOCP/TYPE/data_iff.h:680-705`). Any other width is unmeasured.
const fn card_layout(width: usize) -> Option<CardLayout> {
    match width {
        CLIENT_CARD_RECORD_BYTES => Some(CardLayout {
            rarity: CLIENT_CARD_RARITY_OFFSET,
            volume: CLIENT_CARD_VOLUME_OFFSET,
            effect: CLIENT_CARD_EFFECT_OFFSET,
            minutes: CLIENT_CARD_MINUTES_OFFSET,
        }),
        CLIENT_PAK_CARD_RECORD_BYTES => Some(CardLayout {
            rarity: CLIENT_PAK_CARD_RARITY_OFFSET,
            volume: CLIENT_PAK_CARD_VOLUME_OFFSET,
            effect: CLIENT_PAK_CARD_EFFECT_OFFSET,
            minutes: CLIENT_PAK_CARD_MINUTES_OFFSET,
        }),
        _ => None,
    }
}

/// What a card is, from the six bits under its group (SuperSS `Card::CARD_SUB_TYPE`,
/// `Projeto IOCP/TYPE/data_iff.h:682-689`).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum CardKind {
    /// Character card.
    Character,
    /// Caddie card.
    Caddie,
    /// Special (timed or instant effect) card.
    Special,
    /// Card pack or ticket.
    Pack,
    /// Card box.
    BoxPack,
    /// NPC card.
    Npc,
}

impl CardKind {
    /// Decodes the kind from a card type id, `(id & !0xFC00_0000) >> 22`.
    #[must_use]
    pub const fn from_type_id(type_id: ItemTypeId) -> Option<Self> {
        match (type_id.get() & !0xfc00_0000) >> 22 {
            0 => Some(Self::Character),
            1 => Some(Self::Caddie),
            2 => Some(Self::Special),
            3 => Some(Self::Pack),
            4 => Some(Self::BoxPack),
            5 => Some(Self::Npc),
            _ => None,
        }
    }

    /// Whether a pack can yield this kind.
    #[must_use]
    pub const fn is_drawable(self) -> bool {
        !matches!(self, Self::Pack | Self::BoxPack)
    }
}

/// Card rarity (SuperSS `CARD_TYPE`, `Game Server/TYPE/card_type.hpp:19-24`).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub enum CardRarity {
    /// Normal.
    Normal,
    /// Rare.
    Rare,
    /// Super rare.
    SuperRare,
    /// Secret.
    Secret,
}

/// One card's catalog facts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CardInfo {
    /// Kind, from the type id.
    pub kind: CardKind,
    /// Rarity.
    pub rarity: CardRarity,
    /// Book (pack volume) the card belongs to; 0 for packs and tickets.
    pub volume: u16,
    /// Effect type, numbered as SuperSS's `requestUseCardSpecial` switch for special cards
    /// (`GAME/channel.cpp:13125-13227`) and its settlement code for NPC and caddie cards.
    pub effect: u16,
    /// Effect amount: a percentage, a stat step or a flat value, depending on the effect.
    pub effect_amount: u16,
    /// Minutes a timed special card lasts once used; zero for the rest.
    pub minutes: u16,
}

fn card_info(type_id: ItemTypeId, record: &CatalogRecord) -> Option<CardInfo> {
    let layout = card_layout(record_width(record))?;
    let base = CLIENT_TYPE_ID_OFFSET + 4;
    let rarity = match *record.opaque.get(layout.rarity - base)? {
        0 => CardRarity::Normal,
        1 => CardRarity::Rare,
        2 => CardRarity::SuperRare,
        3 => CardRarity::Secret,
        _ => return None,
    };
    let word = |offset: usize| -> Option<u16> {
        let bytes = record.opaque.get(offset - base..offset - base + 2)?;
        Some(u16::from_le_bytes([bytes[0], bytes[1]]))
    };
    Some(CardInfo {
        kind: CardKind::from_type_id(type_id)?,
        rarity,
        volume: word(layout.volume)?,
        effect: word(layout.effect)?,
        effect_amount: word(layout.effect + 2)?,
        minutes: word(layout.minutes)?,
    })
}

#[derive(Debug)]
struct CatalogInner {
    records: BTreeMap<CatalogKind, BTreeMap<u32, CatalogRecord>>,
    offers: Arc<[ItemDefinition]>,
    fingerprint: CatalogFingerprint,
    manifest_version: u32,
}

/// Immutable validated catalog shared across GameService connections.
#[derive(Clone, Debug)]
pub struct Catalog(Arc<CatalogInner>);

impl Catalog {
    /// Loads a manifest and all declared files from an operator-controlled directory.
    ///
    /// # Errors
    /// Rejects path escapes, symlink escapes, non-regular files, size/arithmetic/header/hash
    /// mismatches, trailing bytes, missing required kinds, and duplicate kinds/type IDs.
    pub fn load(directory: &Path, manifest: &Path) -> Result<Self, CatalogError> {
        Self::load_with_pricing(directory, manifest, CatalogPricing::Client)
    }

    /// Loads a catalog and applies an operator pricing policy to it.
    ///
    /// # Errors
    /// Applies the same file and catalog validation as [`Self::load`].
    pub fn load_with_pricing(
        directory: &Path,
        manifest: &Path,
        pricing: CatalogPricing,
    ) -> Result<Self, CatalogError> {
        validate_relative(manifest)?;
        let root = Dir::open_ambient_dir(directory, ambient_authority())
            .map_err(|_| CatalogError::Path)?;
        let manifest_bytes = read_bounded_regular(&root, manifest, MAX_MANIFEST_BYTES)?;
        let manifest_text =
            std::str::from_utf8(&manifest_bytes).map_err(|_| CatalogError::Manifest)?;
        let parsed: CatalogManifest =
            toml::from_str(manifest_text).map_err(|_| CatalogError::Manifest)?;
        let catalog = Self::load_manifest_from_dir(&root, parsed)?;
        Ok(catalog.repriced(pricing))
    }

    /// Checks each manifest file on its own: read, digest and parse, returning per file its
    /// kind and record count or the first error. Cross-file rules (duplicate kinds and type
    /// ids, required kinds) are left to [`Self::load`]; this names *which* file is bad.
    ///
    /// # Errors
    /// Returns an error only when the manifest itself cannot be read or is invalid.
    pub fn check_files(
        directory: &Path,
        manifest: &Path,
    ) -> Result<Vec<CatalogFileCheck>, CatalogError> {
        validate_relative(manifest)?;
        let root = Dir::open_ambient_dir(directory, ambient_authority())
            .map_err(|_| CatalogError::Path)?;
        let manifest_bytes = read_bounded_regular(&root, manifest, MAX_MANIFEST_BYTES)?;
        let manifest_text =
            std::str::from_utf8(&manifest_bytes).map_err(|_| CatalogError::Manifest)?;
        let parsed: CatalogManifest =
            toml::from_str(manifest_text).map_err(|_| CatalogError::Manifest)?;
        Ok(parsed
            .files
            .iter()
            .map(|entry| {
                let result = validate_manifest_entry(entry)
                    .and_then(|()| read_bounded_regular(&root, &entry.filename, MAX_IFF_BYTES))
                    .and_then(|bytes| {
                        if sha256_hex(&bytes) == entry.sha256 {
                            Ok(bytes)
                        } else {
                            Err(CatalogError::Digest)
                        }
                    })
                    .and_then(|bytes| {
                        parse_iff_bytes_for_schema(parsed.manifest_version, entry, &bytes)
                    })
                    .map(|records| records.len());
                (entry.filename.clone(), entry.kind, result)
            })
            .collect())
    }

    /// Returns this catalog with an operator pricing policy applied.
    ///
    /// Repricing deliberately cannot make an unsold item sellable: it rewrites the amount on
    /// rows the client already sells and leaves everything else alone.
    #[must_use]
    pub fn repriced(self, pricing: CatalogPricing) -> Self {
        let CatalogPricing::FlatPang(price) = pricing else {
            return self;
        };
        let reprice = |definition: &ItemDefinition| {
            let mut updated = *definition;
            if matches!(definition.sale, ItemSale::Pang(_)) {
                updated.sale = ItemSale::Pang(price);
            }
            updated
        };
        let inner = &*self.0;
        let records = inner
            .records
            .iter()
            .map(|(kind, table)| {
                let table = table
                    .iter()
                    .map(|(id, record)| {
                        let mut record = record.clone();
                        record.definition = record.definition.as_ref().map(reprice);
                        (*id, record)
                    })
                    .collect();
                (*kind, table)
            })
            .collect();
        let offers = inner.offers.iter().map(reprice).collect::<Vec<_>>();
        Self(Arc::new(CatalogInner {
            records,
            offers: Arc::from(offers),
            fingerprint: inner.fingerprint,
            manifest_version: inner.manifest_version,
        }))
    }

    /// Loads already parsed manifest metadata below one opened directory capability.
    ///
    /// # Errors
    /// Applies the same file and catalog validation as [`Self::load`].
    pub fn load_manifest(root: &Path, manifest: CatalogManifest) -> Result<Self, CatalogError> {
        let root =
            Dir::open_ambient_dir(root, ambient_authority()).map_err(|_| CatalogError::Path)?;
        Self::load_manifest_from_dir(&root, manifest)
    }

    fn load_manifest_from_dir(root: &Dir, manifest: CatalogManifest) -> Result<Self, CatalogError> {
        if !matches!(
            manifest.manifest_version,
            MANIFEST_VERSION | M7_MANIFEST_VERSION | CLIENT_MANIFEST_VERSION
        ) || manifest.files.is_empty()
            || manifest.files.len() > MAX_MANIFEST_FILES
        {
            return Err(CatalogError::Manifest);
        }
        for entry in &manifest.files {
            validate_manifest_entry(entry)?;
        }
        let fingerprint = canonical_fingerprint(&manifest)?;
        let mut records = BTreeMap::new();
        let mut type_ids = BTreeSet::new();
        for entry in &manifest.files {
            if records.contains_key(&entry.kind) {
                return Err(CatalogError::DuplicateKind);
            }
            let bytes = read_bounded_regular(root, &entry.filename, MAX_IFF_BYTES)?;
            if sha256_hex(&bytes) != entry.sha256 {
                return Err(CatalogError::Digest);
            }
            let parsed = parse_iff_bytes_for_schema(manifest.manifest_version, entry, &bytes)?;
            // Magic Box rows are keyed by table position, not by a type id, so they take no part
            // in catalog-wide type id uniqueness.
            if !entry.kind.is_positional()
                && parsed.keys().any(|type_id| !type_ids.insert(*type_id))
            {
                return Err(CatalogError::DuplicateTypeId);
            }
            records.insert(entry.kind, parsed);
        }
        let required: &[CatalogKind] = if manifest.manifest_version == CLIENT_MANIFEST_VERSION {
            &[
                CatalogKind::Character,
                CatalogKind::ClubSet,
                CatalogKind::Ball,
            ]
        } else if manifest.manifest_version == M7_MANIFEST_VERSION {
            &[
                CatalogKind::Character,
                CatalogKind::ClubSet,
                CatalogKind::Ball,
                CatalogKind::Consumable,
                CatalogKind::CharacterPart,
            ]
        } else {
            &[
                CatalogKind::Character,
                CatalogKind::ClubSet,
                CatalogKind::Ball,
            ]
        };
        if required.iter().any(|kind| !records.contains_key(kind)) {
            return Err(CatalogError::MissingKind);
        }
        if manifest.manifest_version == M7_MANIFEST_VERSION {
            validate_v2_cross_references(&records)?;
        }
        let mut sold = records
            .values()
            .flat_map(BTreeMap::values)
            .filter_map(|record| record.definition)
            .filter(|definition| matches!(definition.sale, ItemSale::Pang(_)))
            .collect::<Vec<_>>();
        sold.sort_by_key(|definition| definition.type_id);
        let offers: Arc<[ItemDefinition]> = sold.into();
        Ok(Self(Arc::new(CatalogInner {
            records,
            offers,
            fingerprint,
            manifest_version: manifest.manifest_version,
        })))
    }

    /// Returns the stable SHA-256 of canonical declared manifest metadata.
    #[must_use]
    pub fn fingerprint(&self) -> CatalogFingerprint {
        self.0.fingerprint
    }

    /// Returns the validated manifest schema version.
    #[must_use]
    pub fn manifest_version(&self) -> u32 {
        self.0.manifest_version
    }

    /// Returns sold Pang offers in deterministic global type-ID order.
    #[must_use]
    pub fn shop_offers(&self) -> &[ItemDefinition] {
        &self.0.offers
    }

    /// Looks up a sold Pang offer by globally unique type ID.
    #[must_use]
    pub fn shop_offer(&self, type_id: ItemTypeId) -> Option<&ItemDefinition> {
        self.0
            .offers
            .binary_search_by_key(&type_id, |definition| definition.type_id)
            .ok()
            .map(|index| &self.0.offers[index])
    }

    /// Looks up one record in any family, sold or not.
    ///
    /// The operator catalog browser needs rows the shop does not sell — that is precisely the
    /// set an overlay might make sellable — so this is deliberately wider than
    /// [`Self::shop_offer`].
    #[must_use]
    pub fn find_record(&self, type_id: ItemTypeId) -> Option<(CatalogKind, &CatalogRecord)> {
        self.0
            .records
            .iter()
            .filter(|(kind, _)| !kind.is_positional())
            .find_map(|(kind, table)| table.get(&type_id.get()).map(|record| (*kind, record)))
    }

    /// Iterates every loaded record, family by family, in deterministic type-ID order.
    pub fn records(&self) -> impl Iterator<Item = (CatalogKind, &CatalogRecord)> {
        self.0
            .records
            .iter()
            .filter(|(kind, _)| !kind.is_positional())
            .flat_map(|(kind, table)| table.values().map(move |record| (*kind, record)))
    }

    /// Returns how many records each family contributed.
    #[must_use]
    pub fn table_counts(&self) -> Vec<(CatalogKind, usize)> {
        self.0
            .records
            .iter()
            .map(|(kind, table)| (*kind, table.len()))
            .collect()
    }

    /// Looks up any exact v2 item definition, including a not-sold item.
    #[must_use]
    pub fn item_definition(&self, type_id: ItemTypeId) -> Option<&ItemDefinition> {
        self.0
            .records
            .values()
            .find_map(|records| records.get(&type_id.get())?.definition())
    }

    /// Whether the client lets this item go by mail or into a sale shop (shop-flag bit 1,
    /// not withdrawn by bit 4).
    #[must_use]
    pub fn is_mailable(&self, type_id: ItemTypeId) -> bool {
        self.0
            .records
            .values()
            .find_map(|records| records.get(&type_id.get()))
            .is_some_and(CatalogRecord::mailable)
    }

    /// Units one shop pack of a consumable delivers (`Item.iff` `c[0]`), or `1` when the item is
    /// sold by the unit, is not a client consumable, or the record cannot carry the field.
    #[must_use]
    pub fn retail_pack_quantity(&self, type_id: ItemTypeId) -> u32 {
        self.record(CatalogKind::Consumable, type_id)
            .filter(|record| record_width(record) == CLIENT_ITEM_RECORD_BYTES)
            .and_then(|record| {
                let start = CLIENT_ITEM_PACK_QUANTITY_OFFSET - (CLIENT_TYPE_ID_OFFSET + 4);
                let bytes: [u8; 2] = record.opaque.get(start..start + 2)?.try_into().ok()?;
                u32::try_from(i16::from_le_bytes(bytes)).ok()
            })
            .map_or(1, |units| units.max(1))
    }

    /// Returns the stat upgrade slots one worn part opens, in wire stat order.
    ///
    /// Only real client tables carry the array; a synthetic catalog, a part absent from the
    /// catalog, or a record too narrow to hold it opens no slots rather than a guessed count.
    #[must_use]
    pub fn part_stat_slots(&self, type_id: ItemTypeId) -> Option<[u16; CHARACTER_STAT_COUNT]> {
        if self.0.manifest_version != CLIENT_MANIFEST_VERSION {
            return None;
        }
        let record = self.record(CatalogKind::CharacterPart, type_id)?;
        // The two client generations put the array at different offsets; any other width is a
        // layout nobody has measured, so it opens no slots rather than reading guessed bytes.
        let offset = match record_width(record) {
            CLIENT_PART_RECORD_BYTES => CLIENT_PART_STAT_SLOTS_OFFSET,
            CLIENT_PAK_PART_RECORD_BYTES => CLIENT_PAK_PART_STAT_SLOTS_OFFSET,
            _ => return None,
        };
        let start = offset.checked_sub(CLIENT_TYPE_ID_OFFSET + 4)?;
        let bytes = record
            .opaque
            .get(start..start.checked_add(2 * CHARACTER_STAT_COUNT)?)?;
        let mut slots = [0_u16; CHARACTER_STAT_COUNT];
        for (index, slot) in slots.iter_mut().enumerate() {
            *slot = u16::from_le_bytes([*bytes.get(2 * index)?, *bytes.get(2 * index + 1)?]);
        }
        Some(slots)
    }

    /// The card slots one worn part opens: character, caddie and NPC, in that order.
    ///
    /// SuperSS-Dev `IFF::Part` follows `sub_part[2]` with `character_slot`,
    /// `flag_caddie_card_slot` ("third caddie card slot") and `npc_slot`, three `u16`
    /// (`Projeto IOCP/TYPE/data_iff.h:364-366`; luismk's JP `Part.cs:49-53` names them bonus
    /// character, caddie and NPC slots). They sit [`CLIENT_PART_CARD_SLOTS_AFTER_STAT_SLOTS`]
    /// bytes after the stat-slot array in both client generations. Measured on the U.S. PAK
    /// table: 180 "(N)" ear and headset parts open a caddie slot, and only Snow Black Hair Skirt
    /// (Arin) `0x081840e7` (2, 1, 1), Snow Black Fur Hat (Arin) `0x0818e06e` and Cutie Twintail
    /// (HR) `0x0831c801` (1, 0, 0) open character or NPC slots. An operator can author any part's
    /// counts (`card_slots` in the shop catalog, `scripts/author-client-iff.py`), and both halves
    /// read them from the same table. `None` for a synthetic catalog, an unknown part or an
    /// unmeasured width.
    #[must_use]
    pub fn part_card_slots(&self, type_id: ItemTypeId) -> Option<PartCardSlots> {
        if self.0.manifest_version != CLIENT_MANIFEST_VERSION {
            return None;
        }
        let record = self.record(CatalogKind::CharacterPart, type_id)?;
        let stat_slots = match record_width(record) {
            CLIENT_PART_RECORD_BYTES => CLIENT_PART_STAT_SLOTS_OFFSET,
            CLIENT_PAK_PART_RECORD_BYTES => CLIENT_PAK_PART_STAT_SLOTS_OFFSET,
            _ => return None,
        };
        let start = (stat_slots + CLIENT_PART_CARD_SLOTS_AFTER_STAT_SLOTS)
            .checked_sub(CLIENT_TYPE_ID_OFFSET + 4)?;
        let bytes = record.opaque.get(start..start.checked_add(6)?)?;
        let word = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
        Some(PartCardSlots {
            character: word(0),
            caddie: word(2),
            npc: word(4),
        })
    }

    /// Card slots a character's worn parts open, summed per kind. Each item is a part's catalog
    /// id and its owned row id; a part counts only as an owned row, as SuperSS's
    /// `parts_id[i] != 0` test requires (`Projeto IOCP/TYPE/pangya_st.h:642-645`).
    #[must_use]
    pub fn worn_card_slots(&self, parts: impl IntoIterator<Item = (u32, u32)>) -> PartCardSlots {
        parts
            .into_iter()
            .filter(|(type_id, uid)| *type_id != 0 && *uid != 0)
            .filter_map(|(type_id, _)| self.part_card_slots(ItemTypeId::new(type_id)))
            .fold(PartCardSlots::default(), PartCardSlots::plus)
    }

    /// Pang one rental of a part costs, for seven days; `None` when the part is not rentable.
    ///
    /// `valor_rental` is the second-to-last `u32` of a `Part.iff` record in both client
    /// generations: SuperSS-Dev `IFF::Part` ends `valor_rental, ul_unknown3`
    /// (`Projeto IOCP/TYPE/data_iff.h:368-369`), K4T `RentPang, Un4` (`Data/Part.cs:46-47`).
    /// Measured on the U.S. tables: offset 516 of 524 and 536 of 544; "Blue Cowboy Hat"
    /// (`0x08000802`) rents for 15,400 in both.
    #[must_use]
    pub fn part_rental_price(&self, type_id: ItemTypeId) -> Option<u32> {
        if self.0.manifest_version != CLIENT_MANIFEST_VERSION {
            return None;
        }
        let record = self.record(CatalogKind::CharacterPart, type_id)?;
        let width = record_width(record);
        if !matches!(
            width,
            CLIENT_PART_RECORD_BYTES | CLIENT_PAK_PART_RECORD_BYTES
        ) {
            return None;
        }
        let price = le_u32(&record.opaque, width - 8 - (CLIENT_TYPE_ID_OFFSET + 4)).ok()?;
        (price > 0).then_some(price)
    }

    /// Days an item lasts when its shop row is timed: the `time_shop` bytes after the shop
    /// flags, `active` at `0x6a` and `dia` at `0x6b` (SuperSS-Dev `IFF::ShopDados`,
    /// `Projeto IOCP/TYPE/data_iff.h`; read for a Magic Box draw at `GAME/channel.cpp:7122-7140`).
    /// Measured on the U.S. PAK: the random-box part `0x08010032` lasts 10 days. `None` for an
    /// item that is not timed.
    #[must_use]
    pub fn shop_time_days(&self, type_id: ItemTypeId) -> Option<u8> {
        let record = self
            .0
            .records
            .values()
            .find_map(|records| records.get(&type_id.get()))?;
        let base = CLIENT_TYPE_ID_OFFSET + 4;
        let active = *record.opaque.get(0x6a - base)?;
        let days = *record.opaque.get(0x6b - base)?;
        (active != 0 && days > 0).then_some(days)
    }

    /// A caddie part's prices for 1, 7, 15 and 30 days (`CaddieItem.iff` `price[0..4]`).
    ///
    /// SuperSS-Dev `IFF::CaddieItem` ends `price[5]:u16, unit_power_guage_start:u16`
    /// (`Projeto IOCP/TYPE/data_iff.h:629-641`) and prices a purchase of 1, 7, 15 or 30 days with
    /// the first four (`GAME/item_manager.cpp:493-526`). Measured on the U.S. tables (244- and
    /// 260-byte records): "Scribble Papel" (`0x20002001`) is 250, 750, 0 and 2,000.
    #[must_use]
    pub fn caddie_part_prices(&self, type_id: ItemTypeId) -> Option<[u16; 4]> {
        if self.0.manifest_version != CLIENT_MANIFEST_VERSION {
            return None;
        }
        let record = self.record(CatalogKind::CaddieItem, type_id)?;
        let width = record_width(record);
        let start = width.checked_sub(12 + CLIENT_TYPE_ID_OFFSET + 4)?;
        let bytes = record.opaque.get(start..start + 8)?;
        let mut prices = [0_u16; 4];
        for (index, price) in prices.iter_mut().enumerate() {
            *price = u16::from_le_bytes([bytes[2 * index], bytes[2 * index + 1]]);
        }
        Some(prices)
    }

    /// Returns what kind of card `type_id` is, its rarity and the book it belongs to.
    ///
    /// Both `Card.iff` generations are read (issue #162): the U.S. base table's 336-byte records
    /// and the 360-byte records of the PAK tables the server deploys. In the U.S. table the
    /// rarity byte sits right after the 152-byte shared base and the book volume 330 bytes in,
    /// matching SuperSS-Dev's field order for `Card` (`Projeto IOCP/TYPE/data_iff.h:680-705`)
    /// once its wider Japanese base and trailing flags are accounted for; the PAK keeps the same
    /// order after a 168-byte base and adds the flags. Any other width reads as no card.
    /// The kind comes from the type id itself (`UTIL/iff.cpp:515-517`).
    #[must_use]
    pub fn card(&self, type_id: ItemTypeId) -> Option<CardInfo> {
        if self.0.manifest_version != CLIENT_MANIFEST_VERSION {
            return None;
        }
        let record = self.record(CatalogKind::Card, type_id)?;
        card_info(type_id, record)
    }

    /// Every card in the catalog that can be drawn from a pack: the playable kinds, never packs.
    pub fn drawable_cards(&self) -> impl Iterator<Item = (ItemTypeId, CardInfo)> + '_ {
        let table = if self.0.manifest_version == CLIENT_MANIFEST_VERSION {
            self.0.records.get(&CatalogKind::Card)
        } else {
            None
        };
        table.into_iter().flat_map(|records| {
            records.values().filter_map(|record| {
                let info = card_info(record.type_id, record)?;
                info.kind.is_drawable().then_some((record.type_id, info))
            })
        })
    }

    /// Returns the Pang price of raising `stat` from `level` to `level + 1`.
    ///
    /// The row key is `(iff::ENCHANT << 26 | stat << 20) + level`, exactly as SuperSS-Dev builds
    /// it (`Game Server/GAME/channel.cpp:7343`). `None` — no `Enchant.iff` loaded, or no row for
    /// this level — means the level cannot be bought, which is also the client table's own
    /// ceiling for that stat.
    #[must_use]
    pub fn enchant_pang_cost(&self, stat: CharacterStat, level: u8) -> Option<u64> {
        let stat = u32::try_from(stat.index()).ok()?;
        let type_id = ((ENCHANT_ITEM_GROUP << 26) | (stat << 20)) + u32::from(level);
        let record = self.record(CatalogKind::Enchant, ItemTypeId::new(type_id))?;
        let start = CLIENT_ENCHANT_PANG_OFFSET.checked_sub(CLIENT_TYPE_ID_OFFSET + 4)?;
        let bytes: [u8; 8] = record.opaque.get(start..start + 8)?.try_into().ok()?;
        Some(u64::from_le_bytes(bytes))
    }

    /// Reads one club set's stats and workshop settings from the PAK `ClubSet.iff`. `None` for a
    /// row that is absent or of another width.
    #[must_use]
    pub fn club_set(&self, type_id: ItemTypeId) -> Option<ClubSetDefinition> {
        let record = self.record(CatalogKind::ClubSet, type_id)?;
        if record_width(record) != CLIENT_PAK_CLUB_SET_RECORD_BYTES {
            return None;
        }
        let start = CLIENT_TYPE_ID_OFFSET + 4;
        let half = |offset: usize| -> Option<u16> {
            let at = offset.checked_sub(start)?;
            Some(u16::from_le_bytes(
                record.opaque.get(at..at + 2)?.try_into().ok()?,
            ))
        };
        let mut base = [0; CHARACTER_STAT_COUNT];
        let mut slots = [0; CHARACTER_STAT_COUNT];
        for stat in 0..CHARACTER_STAT_COUNT {
            base[stat] = half(CLIENT_PAK_CLUB_SET_STATS_OFFSET + 2 * stat)?;
            slots[stat] =
                half(CLIENT_PAK_CLUB_SET_STATS_OFFSET + 2 * (CHARACTER_STAT_COUNT + stat))?;
        }
        let workshop = CLIENT_PAK_CLUB_SET_WORKSHOP_OFFSET;
        Some(ClubSetDefinition {
            type_id,
            base,
            slots,
            workshop_type: i32::from_le_bytes(record_word(record, workshop)?.to_le_bytes()),
            recovery_points: record_word(record, workshop + 8)?,
            mastery_rate: f32::from_bits(record_word(record, workshop + 12)?),
            rank_s_stat: record_word(record, workshop + 4)?,
            rank_exp_type: record_word(record, workshop + 16)?,
            transformable: record_word(record, workshop + 20)? != 0,
            pangya_logo: record_word(record, workshop + 28)?,
        })
    }

    /// The club sets sharing `type_id`'s pangya logo and workshop type, the family a transform
    /// picks its rank's member from (SuperSS-Dev `iff::findClubSetOriginal`, `iff.cpp:1445-1466`;
    /// the workshop-type filter is this server's, see [`ClubSetDefinition::pangya_logo`]).
    #[must_use]
    pub fn club_set_family(&self, type_id: ItemTypeId) -> Vec<ClubSetDefinition> {
        let Some(base) = self.club_set(type_id) else {
            return Vec::new();
        };
        self.0
            .records
            .get(&CatalogKind::ClubSet)
            .into_iter()
            .flat_map(|table| table.keys())
            .filter_map(|id| self.club_set(ItemTypeId::new(*id)))
            .filter(|club| {
                club.pangya_logo == base.pangya_logo && club.workshop_type == base.workshop_type
            })
            .collect()
    }

    fn positional_rows(&self, kind: CatalogKind, width: usize) -> impl Iterator<Item = &[u8]> {
        self.0
            .records
            .get(&kind)
            .into_iter()
            .flat_map(BTreeMap::values)
            .map(|record| -> &[u8] { &record.opaque })
            .filter(move |row| row.len() == width)
    }

    /// The workshop stat ceilings for a workshop type at a rank, from
    /// `ClubSetWorkShopLevelUpLimit.iff` (SuperSS-Dev `IFF::ClubSetWorkShopLevelUpLimit`).
    #[must_use]
    pub fn club_workshop_level_limit(
        &self,
        workshop_type: u32,
        rank: u32,
    ) -> Option<[u16; CHARACTER_STAT_COUNT]> {
        self.positional_rows(
            CatalogKind::ClubWorkshopLevelLimit,
            CLIENT_CLUB_WORKSHOP_LIMIT_RECORD_BYTES,
        )
        .find(|row| le_u32(row, 0).ok() == Some(workshop_type) && le_u32(row, 4).ok() == Some(rank))
        .map(|row| {
            std::array::from_fn(|stat| u16::from_le_bytes([row[8 + 2 * stat], row[9 + 2 * stat]]))
        })
    }

    /// The workshop stat weights for a workshop type, from `ClubSetWorkShopLevelUpProb.iff`.
    #[must_use]
    pub fn club_workshop_level_weights(
        &self,
        workshop_type: u32,
    ) -> Option<[u32; CHARACTER_STAT_COUNT]> {
        self.positional_rows(
            CatalogKind::ClubWorkshopLevelProb,
            CLIENT_CLUB_WORKSHOP_PROB_RECORD_BYTES,
        )
        .find(|row| le_u32(row, 0).ok() == Some(workshop_type))
        .and_then(|row| {
            let mut weights = [0; CHARACTER_STAT_COUNT];
            for (stat, weight) in weights.iter_mut().enumerate() {
                *weight = le_u32(row, 4 + 4 * stat).ok()?;
            }
            Some(weights)
        })
    }

    /// The active Grand Prix event `type_id`, from `GrandPrixData.iff`
    /// (SuperSS `findGrandPrixData` and its `active` check, `channel.cpp:4371-4376`).
    #[must_use]
    pub fn grand_prix_event(&self, type_id: u32) -> Option<GrandPrixEvent> {
        let row = self
            .positional_rows(
                CatalogKind::GrandPrixData,
                CLIENT_GRAND_PRIX_DATA_RECORD_BYTES,
            )
            .find(|row| le_u32(row, 4).ok() == Some(type_id) && le_u32(row, 0).ok() != Some(0))?;
        let word = |offset: usize| le_u32(row, offset).ok();
        let half = |offset: usize| Some(u16::from_le_bytes([row[offset], row[offset + 1]]));
        let signed = |offset: usize| word(offset).map(|value| value.cast_signed());
        let clock = |offset: usize| {
            Some(GrandPrixClock {
                hour: half(offset + 8)?,
                minute: half(offset + 10)?,
            })
        };
        let rewards = (0..5)
            .filter_map(|index| {
                let type_id = word(180 + 4 * index)?;
                (type_id != 0).then_some((type_id, word(200 + 4 * index)?, word(220 + 4 * index)?))
            })
            .collect();
        Some(GrandPrixEvent {
            type_id,
            link: word(8)?,
            event_type: word(12)?,
            hole_seconds: half(16)?,
            name: client_text(row, 18, 64).unwrap_or_default(),
            ticket: (word(84)?, word(88)?),
            natural_wind: row[133] != 0,
            short_game: row[134] != 0,
            rule: word(136)?,
            course: u8::try_from(word(140)?).ok()?,
            hole_mode: u8::try_from(word(144)?).ok()?,
            hole_count: row[148],
            level: (row[149], row[150]),
            average_score: (word(152)?, word(156)?),
            bot_scores: (signed(160)?, signed(164)?, signed(168)?),
            class: word(172)?,
            rewards,
            open: clock(240)?,
            start: clock(256)?,
            requires_clear: word(292)?,
            locked: word(296)? != 0,
        })
    }

    /// The items a Grand Prix requires the player to wear, any one of which admits them
    /// (`GrandPrixConditionEquip.iff` rows whose type id is the event's link;
    /// `channel.cpp:4410-4422`). Empty when the event has no condition.
    #[must_use]
    pub fn grand_prix_required_equipment(&self, link: u32) -> Vec<u32> {
        self.positional_rows(
            CatalogKind::GrandPrixConditionEquip,
            CLIENT_GRAND_PRIX_CONDITION_RECORD_BYTES,
        )
        .filter(|row| le_u32(row, 0).ok() != Some(0) && le_u32(row, 4).ok() == Some(link))
        .filter_map(|row| le_u32(row, 8).ok())
        .collect()
    }

    /// The buff `type_id` starts when used (`TimeLimitItem.iff`). SuperSS reads the row whatever
    /// its `active` field holds (`GAME/channel.cpp:13363-13367`); every U.S. row is zero there.
    #[must_use]
    pub fn time_limit_item(&self, type_id: ItemTypeId) -> Option<TimeLimitItem> {
        let row = self
            .positional_rows(
                CatalogKind::TimeLimitItem,
                CLIENT_TIME_LIMIT_ITEM_RECORD_BYTES,
            )
            .find(|row| le_u32(row, 4).ok() == Some(type_id.get()))?;
        Some(TimeLimitItem {
            kind: le_u32(row, 88).ok()?,
            percent: le_u32(row, 92).ok()?,
            minutes: le_u32(row, 96).ok()?,
        })
    }

    /// The items mailed for reaching `level` (`LevelUpPrizeItem.iff`): the non-zero entries of
    /// the level's active row, in table order. SuperSS-Dev mails them from `player::addExp`
    /// (`SESSION/player.cpp:128-176`). Empty when the level has no row or no prize.
    #[must_use]
    pub fn level_up_prizes(&self, level: u16) -> Vec<LevelUpPrize> {
        let Some(row) = self
            .positional_rows(
                CatalogKind::LevelUpPrize,
                CLIENT_LEVEL_UP_PRIZE_RECORD_BYTES,
            )
            .find(|row| {
                row.first().is_some_and(|active| *active != 0)
                    && row.get(34..36) == Some(level.to_le_bytes().as_slice())
            })
        else {
            return Vec::new();
        };
        (0..2)
            .filter_map(|slot| {
                Some(LevelUpPrize {
                    type_id: le_u32(row, 36 + 4 * slot).ok()?,
                    quantity: le_u32(row, 44 + 4 * slot).ok()?,
                    time: le_u32(row, 52 + 4 * slot).ok()?,
                })
            })
            .filter(|prize| prize.type_id != 0 && prize.quantity != 0)
            .collect()
    }

    /// Every active AI golfer as `(id, class)`, in table order
    /// (`GrandPrixAIOptionalData.sff`; SuperSS `IFF::GrandPrixAIOptionalData`,
    /// `data_iff.h:1029-1051`).
    #[must_use]
    pub fn grand_prix_golfers(&self) -> Vec<(u32, u32)> {
        self.positional_rows(
            CatalogKind::GrandPrixAiOptionalData,
            CLIENT_GRAND_PRIX_AI_RECORD_BYTES,
        )
        .filter(|row| le_u32(row, 0).ok() != Some(0))
        .filter_map(|row| Some((le_u32(row, 4).ok()?, le_u32(row, 52).ok()?)))
        .collect()
    }

    /// The rank rewards of the Grand Prix linked as `link`, best rank first
    /// (`GrandPrixRankReward.iff`; SuperSS sorts them by rank and indexes them by finishing
    /// position, `grand_prix.cpp:55-61`).
    #[must_use]
    pub fn grand_prix_rank_rewards(&self, link: u32) -> Vec<GrandPrixRankReward> {
        let mut rewards: Vec<GrandPrixRankReward> = self
            .positional_rows(
                CatalogKind::GrandPrixRankReward,
                CLIENT_GRAND_PRIX_RANK_REWARD_RECORD_BYTES,
            )
            .filter(|row| le_u32(row, 0).ok() != Some(0) && le_u32(row, 4).ok() == Some(link))
            .filter_map(|row| {
                let items = (0..5)
                    .filter_map(|index| {
                        let type_id = le_u32(row, 12 + 4 * index).ok()?;
                        (type_id != 0).then_some((type_id, le_u32(row, 32 + 4 * index).ok()?))
                    })
                    .collect();
                Some(GrandPrixRankReward {
                    rank: le_u32(row, 8).ok()?,
                    items,
                    trophy: le_u32(row, 72).ok()?,
                })
            })
            .collect();
        rewards.sort_by_key(|reward| reward.rank);
        rewards
    }

    /// The legacy Tiki shop offer for `type_id`, if `PointShop.iff` lists one.
    #[must_use]
    pub fn point_shop_offer(&self, type_id: u32) -> Option<PointShopOffer> {
        self.positional_rows(CatalogKind::PointShop, CLIENT_POINT_SHOP_RECORD_BYTES)
            .find(|row| le_u32(row, 4).ok() == Some(type_id))
            .and_then(|row| {
                Some(PointShopOffer {
                    type_id,
                    points: le_u32(row, 8).ok()?,
                    quantity: le_u32(row, 12).ok()?,
                })
            })
            .filter(|offer| offer.points > 0 && offer.quantity > 0)
    }

    /// What `type_id` is worth at the legacy Tiki shop, or `None` when its record's Tiki block
    /// is not active: a kind of 1 to 3 with a mileage and a Tiki pang price (SuperSS-Dev
    /// `TikiShopDados::isActived`, `data_iff.h:122-124`; per-lot counts as
    /// `getNumberItensPerTikiShopPts`, `channel.cpp:15009-15021`).
    #[must_use]
    pub fn tiki_exchange(&self, type_id: ItemTypeId) -> Option<TikiExchange> {
        self.tiki_block(type_id).map(|block| TikiExchange {
            items_per_lot: block.items_per_lot,
            points_per_lot: block.points_per_lot,
        })
    }

    /// `type_id`'s Tiki block, or `None` when it is not active (see [`Self::tiki_exchange`]).
    #[must_use]
    pub fn tiki_block(&self, type_id: ItemTypeId) -> Option<TikiBlock> {
        let (_, record) = self.find_record(type_id)?;
        let word = |offset: usize| record_word(record, offset);
        let half = |offset: usize| -> Option<u32> {
            let at = offset.checked_sub(CLIENT_TYPE_ID_OFFSET + 4)?;
            Some(u32::from(u16::from_le_bytes(
                record.opaque.get(at..at + 2)?.try_into().ok()?,
            )))
        };
        let kind = word(CLIENT_TIKI_OFFSET + 16)?;
        let tiki_pang = word(CLIENT_TIKI_OFFSET + 20)?;
        let mileage = half(CLIENT_TIKI_OFFSET + 8)?;
        if !(1..=3).contains(&kind) || tiki_pang == 0 || mileage == 0 {
            return None;
        }
        Some(TikiBlock {
            items_per_lot: word(CLIENT_TIKI_OFFSET)?.max(1),
            points_per_lot: word(CLIENT_TIKI_OFFSET + 4)?.max(1),
            mileage,
            bonus_prob: half(CLIENT_TIKI_OFFSET + 10)?,
            bonus_min: half(CLIENT_TIKI_OFFSET + 12)?,
            bonus_max: half(CLIENT_TIKI_OFFSET + 14)?,
            kind,
            tiki_pang,
        })
    }

    /// A character's mastery steps in table order (SuperSS-Dev `iff::findCharacterMastery`,
    /// `Projeto IOCP/UTIL/iff.cpp:1068-1070`).
    #[must_use]
    pub fn character_mastery(&self, character_type_id: u32) -> Vec<CharacterMasteryStep> {
        self.positional_rows(
            CatalogKind::CharacterMastery,
            CLIENT_CHARACTER_MASTERY_RECORD_BYTES,
        )
        .filter(|row| le_u32(row, 4).ok() == Some(character_type_id))
        .filter_map(|row| {
            let word = |at: usize| le_u32(row, at).ok();
            let mut conditions = [(0, 0); 5];
            for (index, condition) in conditions.iter_mut().enumerate() {
                *condition = (word(20 + 4 * index)?, word(40 + 4 * index)?);
            }
            Some(CharacterMasteryStep {
                seq: word(8)?,
                stats: word(12)?,
                level: word(16)?,
                conditions,
            })
        })
        .collect()
    }

    /// The cut-in whose catalog id is `type_id`.
    #[must_use]
    pub fn cut_in(&self, type_id: u32) -> Option<CutInDefinition> {
        let row = self
            .positional_rows(CatalogKind::CutInInformation, CLIENT_CUT_IN_RECORD_BYTES)
            .find(|row| le_u32(row, 4).ok() == Some(type_id))?;
        let word = |at: usize| le_u32(row, at).ok();
        let mut images = [([0; CUT_IN_SPRITE_BYTES], 0); CUT_IN_IMAGES];
        for (index, image) in images.iter_mut().enumerate() {
            let at = 28 + index * (CUT_IN_SPRITE_BYTES + 4);
            image
                .0
                .copy_from_slice(row.get(at..at + CUT_IN_SPRITE_BYTES)?);
            image.1 = word(at + CUT_IN_SPRITE_BYTES)?;
        }
        Some(CutInDefinition {
            type_id,
            condition: word(16)?,
            sector: word(20)?,
            character: word(24)?,
            images,
            duration: word(204)?,
        })
    }

    /// The mastery each rank-up of a workshop type needs, F through A, from
    /// `ClubSetWorkShopRankUpExp.iff`.
    #[must_use]
    pub fn club_workshop_rank_exp(&self, workshop_type: u32) -> Option<[u32; 6]> {
        self.positional_rows(
            CatalogKind::ClubWorkshopRankExp,
            CLIENT_CLUB_WORKSHOP_RANK_EXP_RECORD_BYTES,
        )
        .find(|row| le_u32(row, 0).ok() == Some(workshop_type))
        .and_then(|row| {
            let mut ranks = [0; 6];
            for (rank, value) in ranks.iter_mut().enumerate() {
                *value = le_u32(row, 4 + 4 * rank).ok()?;
            }
            Some(ranks)
        })
    }

    /// Reads one quest definition from `QuestItem.iff`, in whichever layout the loaded table has.
    #[must_use]
    pub fn quest(&self, type_id: ItemTypeId) -> Option<QuestDefinition> {
        let record = self.record(CatalogKind::QuestItem, type_id)?;
        let word = |offset: usize| record_word(record, offset);
        let (difficulty_at, count_at, objectives_at, slots) = match record_width(record) {
            CLIENT_QUEST_RECORD_BYTES => (
                CLIENT_QUEST_TYPE_OFFSET,
                CLIENT_QUEST_OBJECTIVE_COUNT_OFFSET,
                CLIENT_QUEST_OBJECTIVES_OFFSET,
                CLIENT_QUEST_OBJECTIVE_SLOTS,
            ),
            CLIENT_PAK_QUEST_RECORD_BYTES => (
                CLIENT_PAK_QUEST_TYPE_OFFSET,
                CLIENT_PAK_QUEST_OBJECTIVE_COUNT_OFFSET,
                CLIENT_PAK_QUEST_OBJECTIVES_OFFSET,
                CLIENT_PAK_QUEST_OBJECTIVE_SLOTS,
            ),
            _ => return None,
        };
        let count = usize::try_from(word(count_at)?).ok()?;
        let mut objectives = Vec::new();
        for slot in 0..count.min(slots) {
            let id = word(objectives_at + 4 * slot)?;
            if id != 0 {
                objectives.push(ItemTypeId::new(id));
            }
        }
        let rewards = if record_width(record) == CLIENT_PAK_QUEST_RECORD_BYTES {
            let mut rewards = Vec::new();
            for slot in 0..CLIENT_PAK_QUEST_REWARD_SLOTS {
                let id = word(CLIENT_PAK_QUEST_REWARDS_OFFSET + 4 * slot)?;
                let quantity = word(
                    CLIENT_PAK_QUEST_REWARDS_OFFSET + 4 * (CLIENT_PAK_QUEST_REWARD_SLOTS + slot),
                )?;
                if id != 0 {
                    rewards.push((id, quantity));
                }
            }
            rewards
        } else {
            match word(CLIENT_QUEST_REWARD_OFFSET)? {
                0 => Vec::new(),
                bundle => self.quest_stuff(ItemTypeId::new(bundle))?,
            }
        };
        Some(QuestDefinition {
            type_id,
            difficulty: word(difficulty_at)?,
            objectives,
            rewards,
        })
    }

    /// Per-hole par of a course, indexed by hole number minus one, from the PAK `Course.iff`.
    ///
    /// SuperSS-Dev scores every hole against this table (`Game Server/GAME/hole.cpp:243-247`).
    /// `course` is the zero-based wire ordinal. A course whose row is absent, has another width
    /// or carries no pars (the table's placeholder rows) yields `None`.
    #[must_use]
    pub fn course_hole_pars(&self, course: u8) -> Option<[u8; 18]> {
        let record = self.record(
            CatalogKind::Course,
            ItemTypeId::new(COURSE_TYPE_ID_BASE | u32::from(course)),
        )?;
        if record_width(record) != CLIENT_PAK_COURSE_RECORD_BYTES {
            return None;
        }
        let start = CLIENT_PAK_COURSE_HOLE_PARS_OFFSET.checked_sub(CLIENT_TYPE_ID_OFFSET + 4)?;
        let pars: [u8; 18] = record.opaque.get(start..start + 18)?.try_into().ok()?;
        pars.iter()
            .all(|par| (1..=10).contains(par))
            .then_some(pars)
    }

    /// What a course contributes to match rewards: its difficulty stars and Pang rate from the
    /// PAK `Course.iff`, and its reference clear bonus.
    ///
    /// SuperSS-Dev reads the stars as `star.star_num` (`Game Server/UTIL/map.cpp:93`) and the
    /// Pang rate as `rate_pang` (`GAME/game.cpp:1256-1259`). `course` is the zero-based wire
    /// ordinal. A course whose row is absent or of another width pays as a plain course.
    #[must_use]
    pub fn course_reward(&self, course: u8) -> pangya_domain::RetailCourseReward {
        let plain = pangya_domain::RetailCourseReward::plain(course);
        let Some(record) = self.record(
            CatalogKind::Course,
            ItemTypeId::new(COURSE_TYPE_ID_BASE | u32::from(course)),
        ) else {
            return plain;
        };
        if record_width(record) != CLIENT_PAK_COURSE_RECORD_BYTES {
            return plain;
        }
        let base = CLIENT_TYPE_ID_OFFSET + 4;
        let star = CLIENT_PAK_COURSE_STAR_OFFSET
            .checked_sub(base)
            .and_then(|at| record.opaque.get(at).copied());
        let rate = CLIENT_PAK_COURSE_PANG_RATE_OFFSET
            .checked_sub(base)
            .and_then(|at| record.opaque.get(at..at + 4))
            .and_then(|bytes| bytes.try_into().ok())
            .map(f32::from_le_bytes);
        pangya_domain::RetailCourseReward::new(
            star.map_or(0, |star| star & 0x0f),
            rate.filter(|rate| rate.is_finite()).unwrap_or(1.0),
            plain.clear_bonus,
        )
    }

    /// The contents of a set as `(catalog id, quantity)`, in slot order, from the PAK
    /// `SetItem.iff` (SuperSS-Dev `item_manager::getItemOfSetItem`,
    /// `Game Server/GAME/item_manager.cpp`). A zero quantity is the table's "one of it". `None`
    /// for a row that is absent or of another width.
    #[must_use]
    pub fn set_item_contents(&self, type_id: ItemTypeId) -> Option<Vec<(u32, u32)>> {
        let record = self.record(CatalogKind::SetItem, type_id)?;
        if record_width(record) != CLIENT_PAK_SET_ITEM_RECORD_BYTES {
            return None;
        }
        let start = CLIENT_PAK_SET_ITEM_CONTENTS_OFFSET.checked_sub(CLIENT_TYPE_ID_OFFSET + 4)?;
        let row: &[u8] = &record.opaque;
        let mut contents = Vec::new();
        for slot in 0..SET_ITEM_CONTENT_SLOTS {
            let at = start + 4 * slot;
            let id = u32::from_le_bytes(row.get(at..at + 4)?.try_into().ok()?);
            let at = start + 4 * SET_ITEM_CONTENT_SLOTS + 2 * slot;
            let quantity = u16::from_le_bytes(row.get(at..at + 2)?.try_into().ok()?);
            if id != 0 {
                contents.push((id, u32::from(quantity)));
            }
        }
        Some(contents)
    }

    /// Every achievement with at least one objective, in catalog order.
    ///
    /// SuperSS-Dev creates one achievement per `Achievement.iff` row for every player
    /// (`Game Server/UTIL/mgr_achievement.cpp:125-131`). Only the PAK record width is known; any
    /// other width yields no achievements rather than guessed objectives.
    #[must_use]
    pub fn achievements(&self) -> Vec<AchievementDefinition> {
        self.0
            .records
            .get(&CatalogKind::Achievement)
            .into_iter()
            .flat_map(BTreeMap::values)
            .filter(|record| record_width(record) == CLIENT_ACHIEVEMENT_RECORD_BYTES)
            .filter_map(|record| {
                let mut objectives = Vec::new();
                for slot in 0..CLIENT_ACHIEVEMENT_OBJECTIVE_SLOTS {
                    let id = record_word(record, CLIENT_ACHIEVEMENT_OBJECTIVES_OFFSET + 4 * slot)?;
                    if id != 0 {
                        objectives.push(ItemTypeId::new(id));
                    }
                }
                let base = record_word(record, CLIENT_ACHIEVEMENT_BASE_OBJECTIVE_OFFSET)?;
                (!objectives.is_empty()).then(|| AchievementDefinition {
                    type_id: record.type_id,
                    base_objective: (base != 0).then(|| ItemTypeId::new(base)),
                    objectives,
                })
            })
            .collect()
    }

    /// The Magic Box recipe the client names by its zero-based index. SuperSS-Dev looks the row
    /// up by position and requires its `seq` to be the index plus one
    /// (`Game Server/GAME/channel.cpp:6995-7008`).
    #[must_use]
    pub fn magic_box_recipe(&self, index: u16) -> Option<MagicBoxRecipe> {
        let record = self
            .0
            .records
            .get(&CatalogKind::CaddieMagicBox)?
            .get(&u32::from(index))?;
        let row: &[u8] = &record.opaque;
        if row.len() != CLIENT_MAGIC_BOX_RECORD_BYTES {
            return None;
        }
        let word = |offset: usize| le_u32(row, offset).ok();
        let sequence = word(0)?;
        if sequence != u32::from(index) + 1 {
            return None;
        }
        let mut ingredients = [(0, 0); MAGIC_BOX_INGREDIENT_SLOTS];
        for (slot, ingredient) in ingredients.iter_mut().enumerate() {
            *ingredient = (word(32 + 4 * slot)?, word(48 + 4 * slot)?);
        }
        Some(MagicBoxRecipe {
            sequence,
            active: word(4)? != 0,
            level: word(16)?,
            receive: (word(24)?, word(28)?),
            ingredients,
            random_box: word(64)?,
            available_from: system_time_at(row, 108),
            available_until: system_time_at(row, 124),
        })
    }

    /// The weighted draws of one random Magic Box recipe as `(catalog id, quantity, rate)`, in
    /// table order (`CadieMagicBoxRandom.iff`; `channel.cpp:7077-7096`).
    #[must_use]
    pub fn magic_box_draws(&self, box_id: u32) -> Vec<(u32, u32, u32)> {
        self.0
            .records
            .get(&CatalogKind::CaddieMagicBoxRandom)
            .into_iter()
            .flat_map(BTreeMap::values)
            .filter(|record| record.opaque.len() == CLIENT_MAGIC_BOX_DRAW_RECORD_BYTES)
            .filter_map(|record| {
                let row: &[u8] = &record.opaque;
                let word = |offset: usize| le_u32(row, offset).ok();
                (word(0)? == box_id).then_some((word(4)?, word(8)?, word(12)?))
            })
            .filter(|(type_id, quantity, rate)| *type_id != 0 && *quantity > 0 && *rate > 0)
            .collect()
    }

    /// What buying a `HairStyle.iff` row does: the colour index and the character it applies
    /// to, the last four bytes of the row (`cor:u8, character:u8, u16`; SuperSS-Dev
    /// `IFF::HairStyle`, `Projeto IOCP/TYPE/data_iff.h:910-915`). Both the PAK (172-byte) and
    /// the older (156-byte) layouts end that way.
    #[must_use]
    pub fn hair_dye(&self, type_id: ItemTypeId) -> Option<HairDye> {
        let record = self.record(CatalogKind::HairStyle, type_id)?;
        let width = record_width(record);
        if width < CLIENT_PRICED_RECORD_BYTES + 4 {
            return None;
        }
        let colour = record_byte(record, width - 4)?;
        let character = record_byte(record, width - 3)?;
        Some(HairDye {
            character_type_id: ItemTypeId::new(CHARACTER_TYPE_BASE | u32::from(character)),
            colour,
        })
    }

    /// Every caddie with a monthly fee, by catalog id (`Caddie.iff` `valor_mensal`).
    ///
    /// SuperSS-Dev employs such a caddie by the month (`Game Server/GAME/item_manager.cpp:477-488`).
    /// Only the PAK record width is known; any other width yields no fees, so its caddies are
    /// permanent rather than charged a guessed amount.
    #[must_use]
    pub fn caddie_monthly_fees(&self) -> BTreeMap<u32, u32> {
        self.0
            .records
            .get(&CatalogKind::Caddie)
            .into_iter()
            .flat_map(BTreeMap::values)
            .filter(|record| record_width(record) == CLIENT_PAK_CADDIE_RECORD_BYTES)
            .filter_map(|record| {
                let fee = record_word(record, CLIENT_PAK_CADDIE_MONTHLY_FEE_OFFSET)?;
                (fee > 0).then_some((record.type_id.get(), fee))
            })
            .collect()
    }

    /// Every daily quest the server may offer, in catalog order.
    ///
    /// SuperSS-Dev offers rows whose type id's third byte is below `0x40`
    /// (`Game Server/UTIL/mgr_daily_quest.cpp:659`): `0x784…` rows are the "complete N daily
    /// quests" meta quests, not daily quests.
    #[must_use]
    pub fn daily_quests(&self) -> Vec<QuestDefinition> {
        self.0
            .records
            .get(&CatalogKind::QuestItem)
            .into_iter()
            .flat_map(BTreeMap::keys)
            .filter(|type_id| ((*type_id & 0x00ff_ffff) >> 16) < 0x40)
            .filter_map(|type_id| self.quest(ItemTypeId::new(*type_id)))
            .filter(|quest| !quest.objectives.is_empty())
            .collect()
    }

    /// Reads the non-empty `(catalog id, quantity)` entries of one `QuestStuff.iff` row: the
    /// counter and target of an objective, or the items of a reward bundle.
    #[must_use]
    pub fn quest_stuff(&self, type_id: ItemTypeId) -> Option<Vec<(u32, u32)>> {
        let record = self.record(CatalogKind::QuestStuff, type_id)?;
        let start = match record_width(record) {
            CLIENT_QUEST_STUFF_RECORD_BYTES => CLIENT_QUEST_STUFF_ENTRIES_OFFSET,
            CLIENT_PAK_QUEST_STUFF_RECORD_BYTES => CLIENT_PAK_QUEST_STUFF_ENTRIES_OFFSET,
            _ => return None,
        };
        let mut entries = Vec::new();
        for slot in 0..CLIENT_QUEST_STUFF_SLOTS {
            let id = record_word(record, start + 4 * slot)?;
            let quantity = record_word(record, start + 4 * (CLIENT_QUEST_STUFF_SLOTS + slot))?;
            if id != 0 {
                entries.push((id, quantity));
            }
        }
        Some(entries)
    }

    /// Checks a generated character-part compatibility edge.
    #[must_use]
    pub fn part_is_compatible(
        &self,
        part_type_id: ItemTypeId,
        character_type_id: ItemTypeId,
    ) -> bool {
        self.item_definition(part_type_id)
            .is_some_and(|definition| {
                matches!(
                    definition.compatibility,
                    ItemCompatibility::Character(expected) if expected == character_type_id
                )
            })
    }

    /// Returns whether a type ID exists in one declared family.
    #[must_use]
    pub fn contains(&self, kind: CatalogKind, type_id: ItemTypeId) -> bool {
        self.0
            .records
            .get(&kind)
            .is_some_and(|records| records.contains_key(&type_id.get()))
    }

    /// Returns an immutable minimally parsed record.
    #[must_use]
    pub fn record(&self, kind: CatalogKind, type_id: ItemTypeId) -> Option<&CatalogRecord> {
        self.0.records.get(&kind)?.get(&type_id.get())
    }

    /// Returns a checked course configuration from the optional Course family.
    ///
    /// Only the generated schemas carry a par byte. A real client catalog has none, so this
    /// rejects it rather than inventing one; use [`Self::declared_course_plan`] there.
    ///
    /// # Errors
    /// Rejects a missing course, a zero/out-of-range course ID, or invalid generated par.
    pub fn course_plan(
        &self,
        course_id: CourseId,
        hole_count: u8,
        hole_mode: u8,
    ) -> Result<MatchPlan, CatalogError> {
        let record = self
            .record(CatalogKind::Course, ItemTypeId::new(course_id.get()))
            .ok_or(CatalogError::Binding)?;
        let par = record.local_course_par().ok_or(CatalogError::Structure)?;
        MatchPlan::with_holes(course_id, hole_count, hole_mode, par)
            .map_err(|_| CatalogError::Structure)
    }

    /// Returns a checked course configuration whose par the operator declared.
    ///
    /// The real U.S. client's `Course.iff` record is a presentation row: identifier, display
    /// and Korean names, map directory, short name, a length-prefixed property XML filename,
    /// and one float. Per-hole par is not in it — it lives in the course's own data inside the
    /// PAK series. So the catalog can prove a course *exists* but cannot supply its par, and
    /// par has to come from configuration. The catalog check is still what makes the value
    /// meaningful: a par declared for a course the client does not have is rejected here
    /// rather than surfacing later as a match against a course that cannot load.
    ///
    /// # Errors
    /// Rejects a course absent from the Course family, or a par outside the domain's range.
    pub fn declared_course_plan(
        &self,
        course_id: CourseId,
        hole_count: u8,
        hole_mode: u8,
        par: u8,
    ) -> Result<MatchPlan, CatalogError> {
        if !self.contains(CatalogKind::Course, ItemTypeId::new(course_id.get())) {
            return Err(CatalogError::Binding);
        }
        MatchPlan::with_holes(course_id, hole_count, hole_mode, par)
            .map_err(|_| CatalogError::Structure)
    }

    /// Cross-checks configured starter IDs against the minimum catalog.
    ///
    /// # Errors
    /// Requires the character in Character, every item in ClubSet or Ball, and explicitly
    /// equipped stable keys in their corresponding family.
    pub fn validate_starter(&self, starter: &StarterGrant) -> Result<(), CatalogError> {
        if !self.contains(CatalogKind::Character, starter.character.item_type_id) {
            return Err(CatalogError::Binding);
        }
        for item in &starter.items {
            if !self.contains(CatalogKind::ClubSet, item.item_type_id)
                && !self.contains(CatalogKind::Ball, item.item_type_id)
            {
                return Err(CatalogError::Binding);
            }
        }
        if let Some(key) = &starter.equipped_club_key {
            let item = starter
                .items
                .iter()
                .find(|item| &item.key == key)
                .ok_or(CatalogError::Binding)?;
            if !self.contains(CatalogKind::ClubSet, item.item_type_id) {
                return Err(CatalogError::Binding);
            }
        }
        if let Some(key) = &starter.equipped_ball_key {
            let item = starter
                .items
                .iter()
                .find(|item| &item.key == key)
                .ok_or(CatalogError::Binding)?;
            if !self.contains(CatalogKind::Ball, item.item_type_id) {
                return Err(CatalogError::Binding);
            }
        }
        Ok(())
    }

    /// Cross-checks a coherent player snapshot before any bootstrap packet is emitted.
    ///
    /// # Errors
    /// Rejects character or equipped/inventory type IDs absent from the minimum catalog.
    pub fn validate_snapshot(&self, snapshot: &PlayerSnapshot) -> Result<(), CatalogError> {
        if snapshot
            .characters
            .iter()
            .any(|character| !self.contains(CatalogKind::Character, character.item_type_id))
        {
            return Err(CatalogError::Binding);
        }
        for item in &snapshot.inventory {
            let is_club = self.contains(CatalogKind::ClubSet, item.item_type_id);
            let is_ball = self.contains(CatalogKind::Ball, item.item_type_id);
            let is_consumable = self.contains(CatalogKind::Consumable, item.item_type_id);
            let is_part = self.contains(CatalogKind::CharacterPart, item.item_type_id);
            // Any catalog item may be owned: a caddie, mascot, card, furniture, skin or set item
            // bought from the widened shop families is as legitimate as a club. Only an id the
            // catalog does not know at all is a binding fault. Without this, buying one of those
            // made the buyer's next login fail with "catalog validation failed".
            if !is_club
                && !is_ball
                && !is_consumable
                && !is_part
                && self.item_definition(item.item_type_id).is_none()
            {
                return Err(CatalogError::Binding);
            }
            if snapshot.equipment.club_item_id == Some(item.id) && !is_club {
                return Err(CatalogError::Binding);
            }
            if snapshot.equipment.ball_item_id == Some(item.id) && !is_ball {
                return Err(CatalogError::Binding);
            }
            if self.0.manifest_version == M7_MANIFEST_VERSION {
                let definition = self
                    .item_definition(item.item_type_id)
                    .ok_or(CatalogError::Binding)?;
                let expected_class = inventory_class(definition.kind);
                if item.class != InventoryClass::Legacy && item.class != expected_class {
                    return Err(CatalogError::Binding);
                }
                match (definition.durability, item.durability) {
                    (ItemDurability::Nondurable, InventoryDurability::Nondurable)
                    | (ItemDurability::Durable { .. }, InventoryDurability::Durable(_)) => {}
                    _ => return Err(CatalogError::Binding),
                }
            }
        }
        Ok(())
    }
}

/// Redacted catalog loading/validation failure.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum CatalogError {
    /// A path was noncanonical, escaped the root, or was not a regular file/directory.
    #[error("catalog path is invalid")]
    Path,
    /// Manifest syntax, version, size, or entry bounds were invalid.
    #[error("catalog manifest is invalid")]
    Manifest,
    /// File digest did not match its manifest declaration.
    #[error("catalog digest does not match")]
    Digest,
    /// Synthetic header/length/arithmetic/trailing-byte validation failed.
    #[error("synthetic IFF structure is invalid")]
    Structure,
    /// A required catalog family was absent.
    #[error("required catalog kind is missing")]
    MissingKind,
    /// A catalog family appeared more than once.
    #[error("catalog kind is duplicated")]
    DuplicateKind,
    /// A type ID appeared more than once anywhere across the required families.
    #[error("catalog type identifier is duplicated")]
    DuplicateTypeId,
    /// Exact v2 sale/price/stack/durability/slot metadata is invalid.
    #[error("catalog item semantics are invalid")]
    Semantics,
    /// A v2 character-part reference does not bind to Character.
    #[error("catalog cross-reference is invalid")]
    CrossReference,
    /// Starter/snapshot type IDs did not bind to the required catalog family.
    #[error("catalog binding is invalid")]
    Binding,
}

/// Parses one bounded synthetic IFF byte slice according to one manifest entry.
///
/// # Errors
/// Rejects zero counts, header mismatches, invalid record widths, checked arithmetic
/// failure, exact-length mismatch/trailing bytes, and duplicate type IDs.
pub fn parse_iff_bytes(
    entry: &ManifestFile,
    bytes: &[u8],
) -> Result<BTreeMap<u32, CatalogRecord>, CatalogError> {
    validate_manifest_entry(entry)?;
    if bytes.len() > MAX_IFF_BYTES || bytes.len() < IFF_HEADER_BYTES {
        return Err(CatalogError::Structure);
    }
    let count = u16::from_le_bytes([bytes[0], bytes[1]]);
    let binding = u16::from_le_bytes([bytes[2], bytes[3]]);
    let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    if count == 0 || count != entry.count || binding != entry.binding || version != entry.version {
        return Err(CatalogError::Structure);
    }
    let records_bytes = usize::from(count)
        .checked_mul(entry.record_size)
        .ok_or(CatalogError::Structure)?;
    let expected = IFF_HEADER_BYTES
        .checked_add(records_bytes)
        .ok_or(CatalogError::Structure)?;
    if bytes.len() != expected {
        return Err(CatalogError::Structure);
    }
    let mut records = BTreeMap::new();
    for record in bytes[IFF_HEADER_BYTES..].chunks_exact(entry.record_size) {
        let type_id = u32::from_le_bytes([record[0], record[1], record[2], record[3]]);
        let (local_course_par, opaque) = if entry.kind == CatalogKind::Course {
            let course_id = CourseId::new(type_id).map_err(|_| CatalogError::Structure)?;
            let par = *record.get(4).ok_or(CatalogError::Structure)?;
            MatchPlan::with_holes(course_id, 1, 0, par).map_err(|_| CatalogError::Structure)?;
            (Some(par), &record[5..])
        } else {
            (None, &record[4..])
        };
        let value = CatalogRecord {
            type_id: ItemTypeId::new(type_id),
            opaque: Arc::from(opaque),
            local_course_par,
            definition: None,
            character_part_slot: None,
            // The synthetic schemas carry no name or icon field.
            name: None,
            icon: None,
            mailable: false,
        };
        if records.insert(type_id, value).is_some() {
            return Err(CatalogError::DuplicateTypeId);
        }
    }
    Ok(records)
}

/// Builds an economy definition from one real client record.
///
/// Only identity, sellability and price are taken from the table. Durability and part
/// compatibility have not been located in these records, so they are stated conservatively
/// rather than guessed: nothing is durable and every part is compatible with any character.
/// Courses are not items and yield no definition; a character yields a unique one, sold into
/// the `characters` table rather than inventory.
fn client_definition(
    kind: CatalogKind,
    type_id: ItemTypeId,
    record: &[u8],
) -> Result<Option<ItemDefinition>, CatalogError> {
    let item_kind = match kind {
        // A character is sold in the client's shop like any item (Character.iff carries the
        // same price and listed bit); buying one creates a `characters` row, not inventory.
        CatalogKind::Character => ItemKind::Character,
        CatalogKind::Course
        | CatalogKind::Enchant
        | CatalogKind::QuestItem
        | CatalogKind::QuestStuff
        | CatalogKind::Achievement
        | CatalogKind::CaddieMagicBox
        | CatalogKind::CaddieMagicBoxRandom
        | CatalogKind::ClubWorkshopLevelLimit
        | CatalogKind::ClubWorkshopLevelProb
        | CatalogKind::ClubWorkshopRankExp
        | CatalogKind::CutInInformation
        | CatalogKind::CharacterMastery
        | CatalogKind::PointShop
        | CatalogKind::GrandPrixData
        | CatalogKind::GrandPrixConditionEquip
        | CatalogKind::GrandPrixRankReward
        | CatalogKind::GrandPrixSpecialHole
        | CatalogKind::GrandPrixAiOptionalData
        | CatalogKind::LevelUpPrize
        | CatalogKind::Ability
        | CatalogKind::TimeLimitItem => return Ok(None),
        CatalogKind::ClubSet => ItemKind::ClubSet,
        CatalogKind::Ball => ItemKind::Ball,
        CatalogKind::Consumable => ItemKind::Consumable,
        CatalogKind::CharacterPart => ItemKind::CharacterPart,
        CatalogKind::Caddie => ItemKind::Caddie,
        CatalogKind::CaddieItem => ItemKind::CaddieItem,
        CatalogKind::Mascot => ItemKind::Mascot,
        CatalogKind::Card => ItemKind::Card,
        CatalogKind::Furniture => ItemKind::Furniture,
        CatalogKind::Skin => ItemKind::Skin,
        CatalogKind::HairStyle => ItemKind::HairStyle,
        CatalogKind::SetItem => ItemKind::SetItem,
        CatalogKind::AuxPart => ItemKind::AuxPart,
    };
    // A table narrower than the priced header carries no price to read. That is not a
    // structural fault — identity still parses and the rest of the catalog stays usable — so
    // such a record simply yields no economy definition.
    if record.len() < CLIENT_PRICED_RECORD_BYTES {
        return Ok(None);
    }
    let price = u64::from(le_u32(record, CLIENT_PRICE_OFFSET)?);
    let shop_flag = record[CLIENT_SHOP_FLAG_OFFSET];
    // The same bit the client's shop UI tests, so the two halves cannot disagree about what is
    // on sale. Treating any non-zero flag as sellable is what let the server offer 9,235 items
    // while the client drew 2,402 of them: the missing 6,624 were priced, purchasable by the
    // protocol, and invisible on screen, with nothing anywhere reporting the gap.
    let listed = shop_flag & CLIENT_SHOP_LISTED_BIT != 0;
    // A listed row priced zero is free: the client's shop draws it at no cost, so refusing it
    // would only make the purchase fail with nothing on screen explaining why.
    let sale = if !listed || price == u64::from(CLIENT_UNAVAILABLE_PRICE) {
        ItemSale::NotSold
    } else if shop_flag & CLIENT_SHOP_CASH_BIT != 0 {
        // A cash row: the client draws and charges it in Cookies.
        ItemSale::Cookie(price)
    } else {
        ItemSale::Pang(price)
    };
    let stacking = if matches!(item_kind, ItemKind::Consumable) {
        ItemStacking::Stackable {
            max_stack: CLIENT_CONSUMABLE_MAX_STACK,
        }
    } else {
        ItemStacking::Unique
    };
    Ok(Some(ItemDefinition {
        type_id,
        kind: item_kind,
        sale,
        stacking,
        durability: ItemDurability::Nondurable,
        compatibility: ItemCompatibility::Any,
    }))
}

/// Bit 1 of the shop flag: the item may be mailed or sold in a sale shop (SuperSS
/// `can_send_mail_and_personal_shop`, `Projeto IOCP/TYPE/data_iff.h:68-75`). Bit 4
/// (`block_mail_and_personal_shop`) withdraws it.
pub const CLIENT_SHOP_MAILABLE_BIT: u8 = 0x02;
/// Bit 4 of the shop flag: mail and sale shops refused.
pub const CLIENT_SHOP_MAIL_BLOCKED_BIT: u8 = 0x10;

fn client_mailable(record: &[u8]) -> bool {
    record.get(CLIENT_SHOP_FLAG_OFFSET).is_some_and(|flag| {
        flag & CLIENT_SHOP_MAILABLE_BIT != 0 && flag & CLIENT_SHOP_MAIL_BLOCKED_BIT == 0
    })
}

/// Reads a real client record's fixed-width display name.
///
/// Returns `None` for a record too narrow to carry one, and for a name that is empty after
/// trimming. Bytes are taken up to the first NUL, and decoded lossily: the U.S. tables are
/// ASCII, but a byte outside it must not cost the whole catalog its load — the name is
/// cosmetic, and every gameplay decision is made from the type id.
fn client_name(record: &[u8]) -> Option<Box<str>> {
    client_text(record, CLIENT_NAME_OFFSET, CLIENT_NAME_BYTES)
}

/// Reads a real client record's icon base name.
///
/// Shares [`client_text`] with the display name because the two fields have identical shape.
/// Roughly a tenth of rows carry an empty icon — decorative parts and unreleased rows — and
/// those yield `None` rather than an empty string, so a caller cannot build a path from nothing.
fn client_icon(record: &[u8]) -> Option<Box<str>> {
    client_text(record, CLIENT_ICON_OFFSET, CLIENT_ICON_BYTES)
}

/// Reads one fixed-width NUL-terminated field from a real client record.
///
/// Returns `None` for a record too narrow to carry the field, and for a value that is empty
/// after trimming. Bytes are taken up to the first NUL, and decoded lossily: the U.S. tables are
/// ASCII, but a byte outside it must not cost the whole catalog its load — these fields are
/// cosmetic, and every gameplay decision is made from the type id.
fn client_text(record: &[u8], offset: usize, width: usize) -> Option<Box<str>> {
    let end = offset.checked_add(width)?;
    let field = record.get(offset..end)?;
    let bytes = field.split(|byte| *byte == 0).next().unwrap_or(field);
    let text = String::from_utf8_lossy(bytes);
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.into())
}

/// How an operator wants the loaded catalog priced.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CatalogPricing {
    /// Prices are whatever the client's own tables say.
    #[default]
    Client,
    /// Every item the client sells is repriced to this many Pang.
    ///
    /// An operator aid for local testing, so the whole shop is reachable without grinding a
    /// balance. It only reprices rows the client already marks as for sale: it never makes an
    /// unavailable item purchasable, so the shop the player sees stays the shop the client
    /// renders.
    FlatPang(u64),
}

impl CatalogKind {
    /// Whether rows are kept by table position rather than by type id: the Magic Box tables,
    /// whose rows carry no type id. Such rows are never items.
    #[must_use]
    pub const fn is_positional(self) -> bool {
        matches!(
            self,
            Self::CaddieMagicBox
                | Self::CaddieMagicBoxRandom
                | Self::ClubWorkshopLevelLimit
                | Self::ClubWorkshopLevelProb
                | Self::ClubWorkshopRankExp
                | Self::CutInInformation
                | Self::CharacterMastery
                | Self::PointShop
                | Self::GrandPrixData
                | Self::GrandPrixConditionEquip
                | Self::GrandPrixRankReward
                | Self::GrandPrixSpecialHole
                | Self::GrandPrixAiOptionalData
                | Self::LevelUpPrize
                | Self::Ability
                | Self::TimeLimitItem
        )
    }

    /// The client table this family is authored from, when the family is authorable at all.
    ///
    /// `scripts/author-client-iff.py` names its tables by filename and this server names them
    /// by kind, so one of the two has to hold the mapping or an operator-driven publish would
    /// re-encode it a third time. It lives here because the catalog is what both halves agree
    /// about.
    ///
    /// `None` marks a family that is parsed but must never be authored into a shop document:
    /// [`Character`](Self::Character) because an owned character is a `characters` row rather
    /// than inventory (see `docs/SPEC_SHOP_COVERAGE.md` SHOP-001), and [`Course`](Self::Course)
    /// because a course is not an item at all.
    #[must_use]
    pub const fn authorable_client_table(self) -> Option<&'static str> {
        match self {
            Self::Character
            | Self::Course
            | Self::Enchant
            | Self::QuestItem
            | Self::QuestStuff
            | Self::Achievement
            | Self::CaddieMagicBox
            | Self::CaddieMagicBoxRandom
            | Self::ClubWorkshopLevelLimit
            | Self::ClubWorkshopLevelProb
            | Self::ClubWorkshopRankExp
            | Self::CutInInformation
            | Self::CharacterMastery
            | Self::PointShop
            | Self::GrandPrixData
            | Self::GrandPrixConditionEquip
            | Self::GrandPrixRankReward
            | Self::GrandPrixSpecialHole
            | Self::GrandPrixAiOptionalData
            | Self::LevelUpPrize
            | Self::Ability
            | Self::TimeLimitItem => None,
            Self::ClubSet => Some("ClubSet.iff"),
            Self::Ball => Some("Ball.iff"),
            Self::Consumable => Some("Item.iff"),
            Self::CharacterPart => Some("Part.iff"),
            Self::Caddie => Some("Caddie.iff"),
            Self::CaddieItem => Some("CaddieItem.iff"),
            Self::Mascot => Some("Mascot.iff"),
            Self::Card => Some("Card.iff"),
            Self::Furniture => Some("Furniture.iff"),
            Self::Skin => Some("Skin.iff"),
            Self::HairStyle => Some("HairStyle.iff"),
            Self::SetItem => Some("SetItem.iff"),
            Self::AuxPart => Some("AuxPart.iff"),
        }
    }
}

/// Family tags accepted for a real client table, as the high byte of each type ID.
///
/// A single client table may legitimately span more than one tag, so this is a set rather
/// than a single value. Measured from the acquired client.
const fn client_family_tags(kind: CatalogKind) -> &'static [u8] {
    match kind {
        CatalogKind::Character => &[0x04],
        CatalogKind::CharacterPart => &[0x08],
        CatalogKind::ClubSet => &[0x10],
        CatalogKind::Ball => &[0x14],
        // The client's Item table spans several tags. Measured against the tables the client
        // actually loads (extracted from the newest PAK): 0x18, 0x1a and 0x1b all appear, the
        // last only on rows added after the revision this was first measured from.
        CatalogKind::Consumable => &[0x18, 0x1a, 0x1b],
        CatalogKind::Course => &[0x28],
        // Measured from the acquired client the same way the six above were. `AddonPart.iff` is
        // deliberately absent: its rows carry tags 0x04 and 0x08, the same space Character and
        // CharacterPart occupy, so admitting it would make `find_record` ambiguous for three
        // shop rows. Not worth an ambiguous type-id space.
        CatalogKind::Caddie => &[0x1c],
        CatalogKind::CaddieItem => &[0x20, 0x22, 0x23],
        CatalogKind::SetItem => &[0x24, 0x25],
        CatalogKind::AuxPart => &[0x70],
        // `iff::ENCHANT` (`0x0d`) shifted into the top six bits, as SuperSS-Dev builds the key
        // (`Game Server/GAME/channel.cpp:7343`); every row of the U.S. 851 table carries it.
        CatalogKind::Enchant => &[0x34],
        // `iff::QUEST_ITEM` (`0x1e`) and `iff::QUEST_STUFF` (`0x1d`) shifted into the top six
        // bits; measured across every row of the U.S. 851 tables.
        CatalogKind::QuestItem => &[0x78],
        CatalogKind::QuestStuff => &[0x74],
        // `iff::ACHIEVEMENT` (`0x13`) shifted into the top six bits, as pangbox's known-good
        // `0x4c80002d` group id and every row of the U.S. PAK table show.
        // Measured from the PAK table: 114 rows tagged 0x4c and 86 tagged 0x4d.
        CatalogKind::Achievement => &[0x4c, 0x4d],
        // Not type-id keyed; `parse_client_iff` reads them as plain rows.
        CatalogKind::CaddieMagicBox
        | CatalogKind::CaddieMagicBoxRandom
        | CatalogKind::ClubWorkshopLevelLimit
        | CatalogKind::ClubWorkshopLevelProb
        | CatalogKind::ClubWorkshopRankExp
        | CatalogKind::CutInInformation
        | CatalogKind::CharacterMastery
        | CatalogKind::PointShop
        | CatalogKind::GrandPrixData
        | CatalogKind::GrandPrixConditionEquip
        | CatalogKind::GrandPrixRankReward
        | CatalogKind::GrandPrixSpecialHole
        | CatalogKind::GrandPrixAiOptionalData
        | CatalogKind::LevelUpPrize
        | CatalogKind::Ability
        | CatalogKind::TimeLimitItem => &[],
        CatalogKind::Skin => &[0x38, 0x39],
        CatalogKind::HairStyle => &[0x3c, 0x3e],
        CatalogKind::Mascot => &[0x40],
        CatalogKind::Furniture => &[0x48],
        CatalogKind::Card => &[0x7c, 0x7d],
    }
}

/// Parses one real U.S. client IFF table.
///
/// Differs from the synthetic schemas in three measured ways: the type ID lives at offset
/// four rather than zero, the header's binding value carries no family meaning, and record
/// width is whatever the header arithmetic yields rather than a fixed per-family constant.
///
/// # Errors
/// Rejects a table whose header, length arithmetic, digest, family tags, or type IDs are
/// inconsistent.
pub fn parse_client_iff_bytes(
    entry: &ManifestFile,
    bytes: &[u8],
) -> Result<BTreeMap<u32, CatalogRecord>, CatalogError> {
    validate_manifest_entry(entry)?;
    if bytes.len() > MAX_IFF_BYTES || bytes.len() < IFF_HEADER_BYTES {
        return Err(CatalogError::Structure);
    }
    let count = u16::from_le_bytes([bytes[0], bytes[1]]);
    let binding = u16::from_le_bytes([bytes[2], bytes[3]]);
    let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    // Binding is validated against the operator's manifest for change detection only; it
    // is deliberately not used to derive family identity.
    if count == 0 || count != entry.count || binding != entry.binding || version != entry.version {
        return Err(CatalogError::Structure);
    }
    if entry.record_size < CLIENT_TYPE_ID_OFFSET + 4 {
        return Err(CatalogError::Manifest);
    }
    let records_bytes = usize::from(count)
        .checked_mul(entry.record_size)
        .ok_or(CatalogError::Structure)?;
    let expected = IFF_HEADER_BYTES
        .checked_add(records_bytes)
        .ok_or(CatalogError::Structure)?;
    if bytes.len() != expected {
        return Err(CatalogError::Structure);
    }
    let tags = client_family_tags(entry.kind);
    let mut records = BTreeMap::new();
    if entry.kind.is_positional() {
        // These rows have no type id: a recipe begins with its sequence number, a draw with
        // its box id, a workshop row with its workshop type, all of which repeat. Each row is
        // kept whole under its table position.
        for (index, record) in bytes[IFF_HEADER_BYTES..]
            .chunks_exact(entry.record_size)
            .enumerate()
        {
            let index = u32::try_from(index).map_err(|_| CatalogError::Structure)?;
            records.insert(
                index,
                CatalogRecord {
                    type_id: ItemTypeId::new(index),
                    opaque: Arc::from(record),
                    local_course_par: None,
                    definition: None,
                    character_part_slot: None,
                    name: None,
                    icon: None,
                    mailable: false,
                },
            );
        }
        return Ok(records);
    }
    for record in bytes[IFF_HEADER_BYTES..].chunks_exact(entry.record_size) {
        // A zero at offset zero marks an inactive row. Real tables carry them throughout,
        // and their type IDs are sentinels that do not respect family tagging, so they are
        // skipped rather than rejected. Measured across every client table: skipping these
        // leaves every remaining record correctly tagged.
        if le_u32(record, 0)? == 0 {
            continue;
        }
        let type_id = le_u32(record, CLIENT_TYPE_ID_OFFSET)?;
        if type_id == 0 {
            return Err(CatalogError::Structure);
        }
        let tag = u8::try_from(type_id >> 24).map_err(|_| CatalogError::Structure)?;
        if !tags.contains(&tag) {
            return Err(CatalogError::Structure);
        }
        let value = CatalogRecord {
            type_id: ItemTypeId::new(type_id),
            opaque: Arc::from(&record[CLIENT_TYPE_ID_OFFSET + 4..]),
            local_course_par: None,
            definition: client_definition(entry.kind, ItemTypeId::new(type_id), record)?,
            character_part_slot: None,
            name: client_name(record),
            icon: client_icon(record),
            mailable: client_mailable(record),
        };
        if records.insert(type_id, value).is_some() {
            return Err(CatalogError::DuplicateTypeId);
        }
    }
    if records.is_empty() {
        return Err(CatalogError::Structure);
    }
    Ok(records)
}

fn parse_iff_bytes_for_schema(
    manifest_version: u32,
    entry: &ManifestFile,
    bytes: &[u8],
) -> Result<BTreeMap<u32, CatalogRecord>, CatalogError> {
    if manifest_version == MANIFEST_VERSION {
        if matches!(
            entry.kind,
            CatalogKind::Consumable | CatalogKind::CharacterPart
        ) {
            return Err(CatalogError::Manifest);
        }
        return parse_iff_bytes(entry, bytes);
    }
    if manifest_version == CLIENT_MANIFEST_VERSION {
        return parse_client_iff_bytes(entry, bytes);
    }
    if manifest_version != M7_MANIFEST_VERSION {
        return Err(CatalogError::Manifest);
    }
    let exact_size = match entry.kind {
        CatalogKind::Character => 4,
        CatalogKind::ClubSet => 21,
        CatalogKind::Ball => 13,
        CatalogKind::Consumable => 17,
        CatalogKind::CharacterPart => 18,
        CatalogKind::Course => 5,
        // The widened families exist only in real client tables. The synthetic v2 schemas were
        // authored before them and define no record layout, so declaring one here is a manifest
        // error rather than something to invent a size for.
        CatalogKind::Caddie
        | CatalogKind::CaddieItem
        | CatalogKind::Mascot
        | CatalogKind::Card
        | CatalogKind::Furniture
        | CatalogKind::Skin
        | CatalogKind::HairStyle
        | CatalogKind::SetItem
        | CatalogKind::Enchant
        | CatalogKind::QuestItem
        | CatalogKind::QuestStuff
        | CatalogKind::Achievement
        | CatalogKind::CaddieMagicBox
        | CatalogKind::CaddieMagicBoxRandom
        | CatalogKind::ClubWorkshopLevelLimit
        | CatalogKind::ClubWorkshopLevelProb
        | CatalogKind::ClubWorkshopRankExp
        | CatalogKind::CutInInformation
        | CatalogKind::CharacterMastery
        | CatalogKind::PointShop
        | CatalogKind::AuxPart
        | CatalogKind::GrandPrixData
        | CatalogKind::GrandPrixConditionEquip
        | CatalogKind::GrandPrixRankReward
        | CatalogKind::GrandPrixSpecialHole
        | CatalogKind::GrandPrixAiOptionalData
        | CatalogKind::LevelUpPrize
        | CatalogKind::Ability
        | CatalogKind::TimeLimitItem => return Err(CatalogError::Manifest),
    };
    if entry.record_size != exact_size {
        return Err(CatalogError::Manifest);
    }
    // Reuse all bounded header/count/length/global-in-file checks, then replace the
    // intentionally minimal v1 interpretation with exact v2 semantics.
    let minimally_parsed = parse_iff_bytes(entry, bytes)?;
    let mut parsed = BTreeMap::new();
    for record_bytes in bytes[IFF_HEADER_BYTES..].chunks_exact(entry.record_size) {
        let type_id = le_u32(record_bytes, 0)?;
        let minimal = minimally_parsed
            .get(&type_id)
            .ok_or(CatalogError::Structure)?;
        if type_id == 0 {
            return Err(CatalogError::Semantics);
        }
        let (definition, slot) = parse_v2_definition(entry.kind, record_bytes)?;
        let record = CatalogRecord {
            type_id: minimal.type_id,
            opaque: Arc::from([]),
            local_course_par: minimal.local_course_par,
            definition,
            character_part_slot: slot,
            // The synthetic v2 schemas carry neither field.
            name: None,
            icon: None,
            mailable: false,
        };
        parsed.insert(record.type_id.get(), record);
    }
    Ok(parsed)
}

fn parse_v2_definition(
    kind: CatalogKind,
    record: &[u8],
) -> Result<(Option<ItemDefinition>, Option<u8>), CatalogError> {
    let type_id = ItemTypeId::new(le_u32(record, 0)?);
    let unique = ItemStacking::Unique;
    let any = ItemCompatibility::Any;
    let make = |kind, sale, stacking, durability, compatibility| {
        Some(ItemDefinition {
            type_id,
            kind,
            sale,
            stacking,
            durability,
            compatibility,
        })
    };
    let output = match kind {
        CatalogKind::Character | CatalogKind::Course => (None, None),
        // Unreachable in practice: `parse_v2_definition` is only called for a v2 manifest, and
        // the size check above already refused these. Stated rather than left to a catch-all so
        // adding a family cannot silently acquire synthetic semantics it has no schema for.
        CatalogKind::Caddie
        | CatalogKind::CaddieItem
        | CatalogKind::Mascot
        | CatalogKind::Card
        | CatalogKind::Furniture
        | CatalogKind::Skin
        | CatalogKind::HairStyle
        | CatalogKind::SetItem
        | CatalogKind::Enchant
        | CatalogKind::QuestItem
        | CatalogKind::QuestStuff
        | CatalogKind::Achievement
        | CatalogKind::CaddieMagicBox
        | CatalogKind::CaddieMagicBoxRandom
        | CatalogKind::ClubWorkshopLevelLimit
        | CatalogKind::ClubWorkshopLevelProb
        | CatalogKind::ClubWorkshopRankExp
        | CatalogKind::CutInInformation
        | CatalogKind::CharacterMastery
        | CatalogKind::PointShop
        | CatalogKind::AuxPart
        | CatalogKind::GrandPrixData
        | CatalogKind::GrandPrixConditionEquip
        | CatalogKind::GrandPrixRankReward
        | CatalogKind::GrandPrixSpecialHole
        | CatalogKind::GrandPrixAiOptionalData
        | CatalogKind::LevelUpPrize
        | CatalogKind::Ability
        | CatalogKind::TimeLimitItem => return Err(CatalogError::Manifest),
        CatalogKind::ClubSet => {
            let sale = parse_sale(record[4], le_u64(record, 5)?)?;
            let max = le_u32(record, 13)?;
            let repair_pang_per_point = le_u32(record, 17)?;
            let durability = match (max, repair_pang_per_point) {
                (0, 0) => ItemDurability::Nondurable,
                (1.., 1..) => ItemDurability::Durable {
                    max,
                    repair_pang_per_point,
                },
                _ => return Err(CatalogError::Semantics),
            };
            (make(ItemKind::ClubSet, sale, unique, durability, any), None)
        }
        CatalogKind::Ball => (
            make(
                ItemKind::Ball,
                parse_sale(record[4], le_u64(record, 5)?)?,
                unique,
                ItemDurability::Nondurable,
                any,
            ),
            None,
        ),
        CatalogKind::Consumable => {
            let max_stack = le_u32(record, 13)?;
            if !(1..=MAX_CATALOG_STACK).contains(&max_stack) {
                return Err(CatalogError::Semantics);
            }
            (
                make(
                    ItemKind::Consumable,
                    parse_sale(record[4], le_u64(record, 5)?)?,
                    ItemStacking::Stackable { max_stack },
                    ItemDurability::Nondurable,
                    any,
                ),
                None,
            )
        }
        CatalogKind::CharacterPart => {
            let compatible = ItemTypeId::new(le_u32(record, 4)?);
            let slot = record[8];
            if slot > 7 || compatible.get() == 0 {
                return Err(CatalogError::Semantics);
            }
            (
                make(
                    ItemKind::CharacterPart,
                    parse_sale(record[9], le_u64(record, 10)?)?,
                    unique,
                    ItemDurability::Nondurable,
                    ItemCompatibility::Character(compatible),
                ),
                Some(slot),
            )
        }
    };
    Ok(output)
}

fn parse_sale(tag: u8, pang_price: u64) -> Result<ItemSale, CatalogError> {
    match tag {
        0 if pang_price == 0 => Ok(ItemSale::NotSold),
        1 if (1..=i64::MAX as u64).contains(&pang_price) => Ok(ItemSale::Pang(pang_price)),
        _ => Err(CatalogError::Semantics),
    }
}

fn le_u32(bytes: &[u8], offset: usize) -> Result<u32, CatalogError> {
    let value = bytes
        .get(offset..offset + 4)
        .ok_or(CatalogError::Structure)?
        .try_into()
        .map_err(|_| CatalogError::Structure)?;
    Ok(u32::from_le_bytes(value))
}

fn le_u64(bytes: &[u8], offset: usize) -> Result<u64, CatalogError> {
    let value = bytes
        .get(offset..offset + 8)
        .ok_or(CatalogError::Structure)?
        .try_into()
        .map_err(|_| CatalogError::Structure)?;
    Ok(u64::from_le_bytes(value))
}

fn validate_v2_cross_references(
    records: &BTreeMap<CatalogKind, BTreeMap<u32, CatalogRecord>>,
) -> Result<(), CatalogError> {
    let characters = records
        .get(&CatalogKind::Character)
        .ok_or(CatalogError::MissingKind)?;
    if records
        .get(&CatalogKind::CharacterPart)
        .ok_or(CatalogError::MissingKind)?
        .values()
        .any(|record| {
            !matches!(
                record.definition.map(|definition| definition.compatibility),
                Some(ItemCompatibility::Character(character))
                    if characters.contains_key(&character.get())
            )
        })
    {
        return Err(CatalogError::CrossReference);
    }
    Ok(())
}

const fn inventory_class(kind: ItemKind) -> InventoryClass {
    match kind {
        ItemKind::Character => InventoryClass::Legacy,
        ItemKind::ClubSet => InventoryClass::ClubSet,
        ItemKind::Ball => InventoryClass::Ball,
        ItemKind::Consumable => InventoryClass::Consumable,
        ItemKind::CharacterPart => InventoryClass::CharacterPart,
        ItemKind::Caddie => InventoryClass::Caddie,
        ItemKind::CaddieItem => InventoryClass::CaddieItem,
        ItemKind::Mascot => InventoryClass::Mascot,
        ItemKind::Card => InventoryClass::Card,
        ItemKind::Furniture => InventoryClass::Furniture,
        ItemKind::Skin => InventoryClass::Skin,
        ItemKind::HairStyle => InventoryClass::HairStyle,
        ItemKind::SetItem => InventoryClass::SetItem,
        ItemKind::AuxPart => InventoryClass::AuxPart,
    }
}

fn validate_manifest_entry(entry: &ManifestFile) -> Result<(), CatalogError> {
    let minimum_record_size = if entry.kind == CatalogKind::Course {
        5
    } else {
        4
    };
    if entry.count == 0
        || !(minimum_record_size..=MAX_RECORD_SIZE).contains(&entry.record_size)
        || entry.sha256.len() != 64
        || !entry
            .sha256
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(CatalogError::Manifest);
    }
    validate_relative(&entry.filename)
}

fn canonical_fingerprint(manifest: &CatalogManifest) -> Result<CatalogFingerprint, CatalogError> {
    let mut declarations = manifest
        .files
        .iter()
        .cloned()
        .map(|entry| {
            let kind = catalog_kind_tag(entry.kind);
            let filename = canonical_utf8_filename(&entry.filename)?;
            Ok((kind, filename, entry))
        })
        .collect::<Result<Vec<_>, CatalogError>>()?;
    declarations.sort_by(|left, right| {
        left.0
            .cmp(&right.0)
            .then_with(|| left.1.as_bytes().cmp(right.1.as_bytes()))
    });

    let mut hasher = Sha256::new();
    hash_fingerprint_field(&mut hasher, b"pangya-rs-catalog-fingerprint-v2")?;
    hash_fingerprint_field(&mut hasher, &manifest.manifest_version.to_be_bytes())?;
    let count = u32::try_from(declarations.len()).map_err(|_| CatalogError::Manifest)?;
    hash_fingerprint_field(&mut hasher, &count.to_be_bytes())?;
    for (kind, filename, entry) in declarations {
        hash_fingerprint_field(&mut hasher, &[kind])?;
        hash_fingerprint_field(&mut hasher, filename.as_bytes())?;
        hash_fingerprint_field(&mut hasher, entry.sha256.as_bytes())?;
        hash_fingerprint_field(&mut hasher, &entry.count.to_be_bytes())?;
        hash_fingerprint_field(&mut hasher, &entry.binding.to_be_bytes())?;
        hash_fingerprint_field(&mut hasher, &entry.version.to_be_bytes())?;
        let record_size = u64::try_from(entry.record_size).map_err(|_| CatalogError::Manifest)?;
        hash_fingerprint_field(&mut hasher, &record_size.to_be_bytes())?;
    }
    Ok(CatalogFingerprint::new(hasher.finalize().into()))
}

fn hash_fingerprint_field(hasher: &mut Sha256, field: &[u8]) -> Result<(), CatalogError> {
    let length = u64::try_from(field.len()).map_err(|_| CatalogError::Manifest)?;
    hasher.update(length.to_be_bytes());
    hasher.update(field);
    Ok(())
}

const fn catalog_kind_tag(kind: CatalogKind) -> u8 {
    match kind {
        CatalogKind::Character => 1,
        CatalogKind::ClubSet => 2,
        CatalogKind::Ball => 3,
        CatalogKind::Course => 4,
        CatalogKind::Consumable => 5,
        CatalogKind::CharacterPart => 6,
        // Appended, never renumbered. These tags feed `canonical_fingerprint`, so changing an
        // existing one would invalidate every historical `matches.catalog_sha256` and
        // `economy_operations.catalog_sha256` row. A manifest that declares one of these new
        // families legitimately fingerprints differently — it is a different catalog — but a
        // manifest that does not is byte-identical to before.
        CatalogKind::Caddie => 7,
        CatalogKind::CaddieItem => 8,
        CatalogKind::Mascot => 9,
        CatalogKind::Card => 10,
        CatalogKind::Furniture => 11,
        CatalogKind::Skin => 12,
        CatalogKind::HairStyle => 13,
        CatalogKind::SetItem => 14,
        CatalogKind::Enchant => 15,
        CatalogKind::QuestItem => 16,
        CatalogKind::QuestStuff => 17,
        CatalogKind::Achievement => 18,
        CatalogKind::CaddieMagicBox => 19,
        CatalogKind::CaddieMagicBoxRandom => 20,
        CatalogKind::ClubWorkshopLevelLimit => 21,
        CatalogKind::ClubWorkshopLevelProb => 22,
        CatalogKind::ClubWorkshopRankExp => 23,
        CatalogKind::CutInInformation => 24,
        CatalogKind::CharacterMastery => 25,
        CatalogKind::PointShop => 26,
        CatalogKind::AuxPart => 27,
        CatalogKind::GrandPrixData => 28,
        CatalogKind::GrandPrixConditionEquip => 29,
        CatalogKind::GrandPrixRankReward => 30,
        CatalogKind::GrandPrixSpecialHole => 31,
        CatalogKind::GrandPrixAiOptionalData => 32,
        CatalogKind::LevelUpPrize => 33,
        CatalogKind::Ability => 34,
        CatalogKind::TimeLimitItem => 35,
    }
}

fn canonical_utf8_filename(path: &Path) -> Result<String, CatalogError> {
    let filename = path.to_str().ok_or(CatalogError::Path)?;
    if filename.is_empty()
        || filename.len() > 240
        || path.is_absolute()
        || filename.contains('\\')
        || filename.chars().any(char::is_control)
        || !is_nfc(filename)
    {
        return Err(CatalogError::Path);
    }
    let mut canonical = String::with_capacity(filename.len());
    for component in path.components() {
        let Component::Normal(component) = component else {
            return Err(CatalogError::Path);
        };
        let component = component.to_str().ok_or(CatalogError::Path)?;
        if !canonical.is_empty() {
            canonical.push('/');
        }
        canonical.push_str(component);
    }
    if canonical != filename {
        return Err(CatalogError::Path);
    }
    Ok(canonical)
}

fn validate_relative(path: &Path) -> Result<(), CatalogError> {
    canonical_utf8_filename(path).map(drop)
}

fn read_bounded_regular(
    root: &Dir,
    relative: &Path,
    maximum: usize,
) -> Result<Vec<u8>, CatalogError> {
    validate_relative(relative)?;
    let file = root.open(relative).map_err(|_| CatalogError::Path)?;
    if !file.metadata().map_err(|_| CatalogError::Path)?.is_file() {
        return Err(CatalogError::Path);
    }
    let sentinel = u64::try_from(maximum)
        .ok()
        .and_then(|value| value.checked_add(1))
        .ok_or(CatalogError::Manifest)?;
    let mut bytes = Vec::with_capacity(maximum.min(64 * 1024));
    file.take(sentinel)
        .read_to_end(&mut bytes)
        .map_err(|_| CatalogError::Path)?;
    if bytes.len() > maximum {
        return Err(CatalogError::Manifest);
    }
    Ok(bytes)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut output = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(output, "{byte:02x}");
    }
    output
}

/// Marker retained for the crate-boundary test.
#[must_use]
pub const fn crate_boundary() -> &'static str {
    "data"
}

#[cfg(test)]
mod tests {
    /// The console renders authoring documents from this mapping and
    /// `scripts/author-client-iff.py` parses them by filename, so a name that disagrees produces
    /// a document the script refuses — or worse, one that authors the wrong table.
    ///
    /// Pinned by value rather than by count so a rename cannot pass by staying the same size.
    #[test]
    fn authorable_tables_match_the_authoring_script() {
        use super::CatalogKind::*;
        // Every table in `SERVER_TABLE_KINDS` except Character and Course, which the script
        // parses for the server manifest but which are never shop rows.
        let expected = [
            (ClubSet, Some("ClubSet.iff")),
            (Ball, Some("Ball.iff")),
            (Consumable, Some("Item.iff")),
            (CharacterPart, Some("Part.iff")),
            (Caddie, Some("Caddie.iff")),
            (CaddieItem, Some("CaddieItem.iff")),
            (Mascot, Some("Mascot.iff")),
            (Card, Some("Card.iff")),
            (Furniture, Some("Furniture.iff")),
            (Skin, Some("Skin.iff")),
            (HairStyle, Some("HairStyle.iff")),
            (SetItem, Some("SetItem.iff")),
            (AuxPart, Some("AuxPart.iff")),
            // An owned character is a `characters` row, not inventory (SHOP-001), and a course
            // is not an item at all. Authoring either would produce rows nothing can sell.
            (Character, None),
            (Course, None),
        ];
        for (kind, table) in expected {
            assert_eq!(kind.authorable_client_table(), table, "{kind:?}");
        }
    }

    /// The client tables are the only source of item identity and price, so a regression here
    /// silently empties the shop. This builds a record with the measured header layout and
    /// checks both that a sellable row is priced and that the two "not really for sale" markers
    /// are honoured.
    #[test]
    fn a_client_row_reports_its_shop_fields_and_window() {
        let mut row = [0_u8; 0xA8];
        row[0] = 1;
        row[CLIENT_TYPE_ID_OFFSET..CLIENT_TYPE_ID_OFFSET + 4]
            .copy_from_slice(&0x1000_0001_u32.to_le_bytes());
        row[CLIENT_PRICE_OFFSET..CLIENT_PRICE_OFFSET + 4].copy_from_slice(&300_u32.to_le_bytes());
        row[CLIENT_SHOP_FLAG_OFFSET] = 0x21;
        row[CLIENT_SHOP_BANNER_OFFSET] = 0x02;
        row[CLIENT_DATE_OFFSET] = 1;
        for (offset, words) in [
            (CLIENT_DATE_OFFSET + 4, [2015_u16, 10, 3, 7, 0, 0, 0, 0]),
            (CLIENT_DATE_OFFSET + 20, [2015, 10, 2, 20, 23, 59, 59, 0]),
        ] {
            for (index, word) in words.iter().enumerate() {
                row[offset + index * 2..offset + index * 2 + 2]
                    .copy_from_slice(&word.to_le_bytes());
            }
        }
        let record = CatalogRecord {
            type_id: ItemTypeId::new(0x1000_0001),
            opaque: Arc::from(&row[CLIENT_TYPE_ID_OFFSET + 4..]),
            local_course_par: None,
            definition: None,
            character_part_slot: None,
            name: None,
            icon: None,
            mailable: false,
        };
        let shop = record.client_shop().expect("a client row");
        assert!(shop.listed() && shop.cookie() && shop.is_hot() && !shop.is_new());
        assert_eq!(shop.price, 300);
        // 2015-10-07T00:00:00Z and 2015-10-20T23:59:59Z.
        assert_eq!(
            shop.window,
            Some((
                SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_444_176_000),
                SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_445_385_599),
            ))
        );
    }

    #[test]
    fn client_records_yield_priced_definitions() {
        let mut record = vec![0_u8; CLIENT_PRICED_RECORD_BYTES + 2];
        record[0] = 1;
        record[CLIENT_TYPE_ID_OFFSET..CLIENT_TYPE_ID_OFFSET + 4]
            .copy_from_slice(&0x1000_0001_u32.to_le_bytes());
        record[CLIENT_PRICE_OFFSET..CLIENT_PRICE_OFFSET + 4]
            .copy_from_slice(&6000_u32.to_le_bytes());
        record[CLIENT_SHOP_FLAG_OFFSET] = 0x20;
        let definition =
            client_definition(CatalogKind::ClubSet, ItemTypeId::new(0x1000_0001), &record)
                .expect("parses")
                .expect("club sets are items");
        assert_eq!(definition.sale, ItemSale::Pang(6000));
        assert_eq!(definition.kind, ItemKind::ClubSet);

        // The cash bit makes the same row a Cookie row: a real client drew a `0x21` Ball row as
        // Points and the same row authored to `0x20` as Pang
        // (`docs/evidence/REAL_CLIENT_SHOP_2026-08-09.md:40-42`).
        let mut cash = record.clone();
        cash[CLIENT_SHOP_FLAG_OFFSET] = 0x21;
        assert_eq!(
            client_definition(CatalogKind::ClubSet, ItemTypeId::new(1), &cash)
                .expect("parses")
                .expect("definition")
                .sale,
            ItemSale::Cookie(6000)
        );

        // A zero shop flag means the client does not offer it, whatever the price says.
        let mut unsold = record.clone();
        unsold[CLIENT_SHOP_FLAG_OFFSET] = 0;
        assert_eq!(
            client_definition(CatalogKind::ClubSet, ItemTypeId::new(1), &unsold)
                .expect("parses")
                .expect("definition")
                .sale,
            ItemSale::NotSold
        );

        // The sentinel price marks an unavailable row even if a flag survived.
        let mut sentinel = record.clone();
        sentinel[CLIENT_PRICE_OFFSET..CLIENT_PRICE_OFFSET + 4]
            .copy_from_slice(&CLIENT_UNAVAILABLE_PRICE.to_le_bytes());
        assert_eq!(
            client_definition(CatalogKind::ClubSet, ItemTypeId::new(1), &sentinel)
                .expect("parses")
                .expect("definition")
                .sale,
            ItemSale::NotSold
        );

        // A course is not an item; a character is sold like one, as a unique row.
        assert!(
            client_definition(CatalogKind::Course, ItemTypeId::new(1), &record)
                .expect("parses")
                .is_none()
        );
        let character = client_definition(CatalogKind::Character, ItemTypeId::new(1), &record)
            .expect("parses")
            .expect("a character definition");
        assert_eq!(
            (character.kind, character.stacking),
            (ItemKind::Character, ItemStacking::Unique)
        );
    }

    use std::{env, fs, time::SystemTime};

    use proptest::prelude::*;

    use super::*;

    fn entry(count: u16, record_size: usize) -> ManifestFile {
        ManifestFile {
            filename: PathBuf::from("synthetic.bin"),
            sha256: "0".repeat(64),
            kind: CatalogKind::Character,
            count,
            binding: 7,
            version: 1,
            record_size,
        }
    }

    fn iff(ids: &[u32], record_size: usize) -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&u16::try_from(ids.len()).expect("count").to_le_bytes());
        bytes.extend_from_slice(&7_u16.to_le_bytes());
        bytes.extend_from_slice(&1_u32.to_le_bytes());
        for id in ids {
            bytes.extend_from_slice(&id.to_le_bytes());
            bytes.resize(bytes.len() + record_size - 4, 0xa5);
        }
        bytes
    }

    #[test]
    fn minimally_parses_type_id_and_preserves_opaque_bytes() {
        let parsed = parse_iff_bytes(&entry(2, 8), &iff(&[11, 22], 8)).expect("catalog");
        assert_eq!(parsed[&11].type_id, ItemTypeId::new(11));
        assert_eq!(parsed[&22].opaque.as_ref(), [0xa5; 4]);
        assert_eq!(parsed[&22].local_course_par(), None);
    }

    #[test]
    fn course_par_is_explicit_and_checked() {
        let mut course_entry = entry(1, 5);
        course_entry.kind = CatalogKind::Course;
        let mut bytes = iff(&[7], 5);
        bytes[12] = 3;
        let parsed = parse_iff_bytes(&course_entry, &bytes).expect("course");
        assert_eq!(parsed[&7].local_course_par(), Some(3));
        bytes[12] = 0;
        assert_eq!(
            parse_iff_bytes(&course_entry, &bytes),
            Err(CatalogError::Structure)
        );
    }

    #[test]
    fn rejects_duplicate_ids_header_mismatch_and_trailing_bytes() {
        assert_eq!(
            parse_iff_bytes(&entry(2, 8), &iff(&[1, 1], 8)),
            Err(CatalogError::DuplicateTypeId)
        );
        assert_eq!(
            parse_iff_bytes(&entry(1, 8), &iff(&[1, 2], 8)),
            Err(CatalogError::Structure)
        );
        let mut trailing = iff(&[1], 8);
        trailing.push(0);
        assert_eq!(
            parse_iff_bytes(&entry(1, 8), &trailing),
            Err(CatalogError::Structure)
        );
    }

    #[test]
    fn v2_semantics_are_closed_bounded_and_exact() {
        fn declaration(kind: CatalogKind, size: usize) -> ManifestFile {
            let mut value = entry(1, size);
            value.kind = kind;
            value.version = 2;
            value
        }
        fn bytes(record: &[u8]) -> Vec<u8> {
            let mut value = Vec::new();
            value.extend_from_slice(&1_u16.to_le_bytes());
            value.extend_from_slice(&7_u16.to_le_bytes());
            value.extend_from_slice(&2_u32.to_le_bytes());
            value.extend_from_slice(record);
            value
        }

        let mut club = Vec::new();
        club.extend_from_slice(&1_u32.to_le_bytes());
        club.push(1);
        club.extend_from_slice(&50_u64.to_le_bytes());
        club.extend_from_slice(&100_u32.to_le_bytes());
        club.extend_from_slice(&3_u32.to_le_bytes());
        assert!(
            parse_iff_bytes_for_schema(
                M7_MANIFEST_VERSION,
                &declaration(CatalogKind::ClubSet, 21),
                &bytes(&club)
            )
            .is_ok()
        );
        for (offset, replacement) in [(4, 2_u8), (4, 0_u8)] {
            let mut invalid = club.clone();
            invalid[offset] = replacement;
            assert_eq!(
                parse_iff_bytes_for_schema(
                    M7_MANIFEST_VERSION,
                    &declaration(CatalogKind::ClubSet, 21),
                    &bytes(&invalid)
                ),
                Err(CatalogError::Semantics)
            );
        }
        let mut invalid_durability = club.clone();
        invalid_durability[13..17].copy_from_slice(&0_u32.to_le_bytes());
        assert_eq!(
            parse_iff_bytes_for_schema(
                M7_MANIFEST_VERSION,
                &declaration(CatalogKind::ClubSet, 21),
                &bytes(&invalid_durability)
            ),
            Err(CatalogError::Semantics)
        );
        let mut consumable = Vec::new();
        consumable.extend_from_slice(&2_u32.to_le_bytes());
        consumable.push(1);
        consumable.extend_from_slice(&1_u64.to_le_bytes());
        consumable.extend_from_slice(&(MAX_CATALOG_STACK + 1).to_le_bytes());
        assert_eq!(
            parse_iff_bytes_for_schema(
                M7_MANIFEST_VERSION,
                &declaration(CatalogKind::Consumable, 17),
                &bytes(&consumable)
            ),
            Err(CatalogError::Semantics)
        );
        assert_eq!(
            parse_iff_bytes_for_schema(
                M7_MANIFEST_VERSION,
                &declaration(CatalogKind::Ball, 14),
                &bytes(&[0; 14])
            ),
            Err(CatalogError::Manifest)
        );
    }

    #[test]
    fn v2_character_part_cross_reference_is_closed() {
        let character = CatalogRecord {
            type_id: ItemTypeId::new(10),
            opaque: Arc::from([]),
            local_course_par: None,
            definition: None,
            character_part_slot: None,
            name: None,
            icon: None,
            mailable: false,
        };
        let part = CatalogRecord {
            type_id: ItemTypeId::new(20),
            opaque: Arc::from([]),
            local_course_par: None,
            definition: Some(ItemDefinition {
                type_id: ItemTypeId::new(20),
                kind: ItemKind::CharacterPart,
                sale: ItemSale::NotSold,
                stacking: ItemStacking::Unique,
                durability: ItemDurability::Nondurable,
                compatibility: ItemCompatibility::Character(ItemTypeId::new(11)),
            }),
            character_part_slot: Some(0),
            name: None,
            icon: None,
            mailable: false,
        };
        let records = BTreeMap::from([
            (CatalogKind::Character, BTreeMap::from([(10, character)])),
            (CatalogKind::CharacterPart, BTreeMap::from([(20, part)])),
        ]);
        assert_eq!(
            validate_v2_cross_references(&records),
            Err(CatalogError::CrossReference)
        );
    }

    #[test]
    fn catalog_fingerprint_is_invariant_to_manifest_declaration_order() {
        let mut character = entry(1, 8);
        character.filename = PathBuf::from("Character.bin");
        let mut ball = entry(2, 12);
        ball.filename = PathBuf::from("Ball.bin");
        ball.kind = CatalogKind::Ball;
        ball.sha256 = "a".repeat(64);
        let ordered = CatalogManifest {
            manifest_version: MANIFEST_VERSION,
            files: vec![character.clone(), ball.clone()],
        };
        let reordered = CatalogManifest {
            manifest_version: MANIFEST_VERSION,
            files: vec![ball, character],
        };
        assert_eq!(
            canonical_fingerprint(&ordered),
            canonical_fingerprint(&reordered)
        );
    }

    #[test]
    fn catalog_filenames_are_canonical_utf8_with_security_boundaries() {
        assert_eq!(
            canonical_utf8_filename(Path::new("nested/Coursé.bin")),
            Ok("nested/Coursé.bin".to_owned())
        );
        for invalid in [
            "",
            "/absolute.bin",
            "../escape.bin",
            "nested/../escape.bin",
            "nested//duplicate-separator.bin",
            "nested\\platform-ambiguous.bin",
            "control\n.bin",
            "Cafe\u{301}.bin",
        ] {
            assert_eq!(
                canonical_utf8_filename(Path::new(invalid)),
                Err(CatalogError::Path),
                "accepted noncanonical filename {invalid:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn catalog_filenames_reject_non_utf8() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt as _;

        let filename = PathBuf::from(OsString::from_vec(vec![b'f', 0x80, b'.', b'b']));
        assert_eq!(canonical_utf8_filename(&filename), Err(CatalogError::Path));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_parent_components_and_symlink_escapes() {
        use std::os::unix::fs::symlink;

        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let base = env::temp_dir().join(format!("pangya-data-{}-{unique}", std::process::id()));
        let root = base.join("root");
        fs::create_dir_all(&root).expect("root");
        fs::write(base.join("outside.bin"), iff(&[1], 8)).expect("outside");
        symlink(base.join("outside.bin"), root.join("escape.bin")).expect("symlink");
        let capability =
            Dir::open_ambient_dir(&root, ambient_authority()).expect("root capability");
        assert_eq!(
            read_bounded_regular(&capability, Path::new("../outside.bin"), MAX_IFF_BYTES),
            Err(CatalogError::Path)
        );
        assert_eq!(
            read_bounded_regular(
                &capability,
                Path::new("nested/../outside.bin"),
                MAX_IFF_BYTES
            ),
            Err(CatalogError::Path)
        );
        assert_eq!(
            read_bounded_regular(&capability, Path::new("escape.bin"), MAX_IFF_BYTES),
            Err(CatalogError::Path)
        );
        fs::remove_dir_all(base).expect("cleanup");
    }

    proptest! {
        #[test]
        fn arbitrary_iff_bytes_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..4096), count in any::<u16>(), size in 0usize..70000) {
            let _ = parse_iff_bytes(&entry(count, size), &bytes);
        }

        #[test]
        fn arbitrary_v2_records_never_panic(
            bytes in proptest::collection::vec(any::<u8>(), 0..4096),
            count in any::<u16>(),
            kind in prop_oneof![
                Just(CatalogKind::Character),
                Just(CatalogKind::ClubSet),
                Just(CatalogKind::Ball),
                Just(CatalogKind::Consumable),
                Just(CatalogKind::CharacterPart),
                Just(CatalogKind::Course),
            ],
        ) {
            let size = match kind {
                CatalogKind::Character => 4,
                CatalogKind::ClubSet => 21,
                CatalogKind::Ball => 13,
                CatalogKind::Consumable => 17,
                CatalogKind::CharacterPart => 18,
                CatalogKind::Course => 5,
                // The proptest strategy above only generates the six synthetic families; the
                // widened ones have no v2 schema, which the parser refuses by design.
                other => unreachable!("strategy does not generate {other:?}"),
            };
            let mut declaration = entry(count, size);
            declaration.kind = kind;
            declaration.version = 2;
            let _ = parse_iff_bytes_for_schema(M7_MANIFEST_VERSION, &declaration, &bytes);
        }
    }
}

#[cfg(test)]
mod name_tests {
    use super::*;

    /// The shared 0x90-byte record base, with a name at 0x08 and a price at 0x5c.
    fn priced_record(name: &[u8]) -> Vec<u8> {
        let mut record = vec![0_u8; 0x90];
        record[0] = 1; // active
        record[CLIENT_TYPE_ID_OFFSET..CLIENT_TYPE_ID_OFFSET + 4]
            .copy_from_slice(&0x1000_0061_u32.to_le_bytes());
        record[CLIENT_NAME_OFFSET..CLIENT_NAME_OFFSET + name.len()].copy_from_slice(name);
        record[CLIENT_PRICE_OFFSET..CLIENT_PRICE_OFFSET + 4]
            .copy_from_slice(&1234_u32.to_le_bytes());
        record[CLIENT_SHOP_FLAG_OFFSET] = 0x22;
        record
    }

    /// Issue #69: bit 1 marks an item mailable and bit 4 withdraws it, whatever bit 5 says.
    #[test]
    fn mailable_needs_bit_one_without_bit_four() {
        let flagged = |flag: u8| {
            let mut record = priced_record(b"Item");
            record[CLIENT_SHOP_FLAG_OFFSET] = flag;
            client_mailable(&record)
        };
        assert_eq!(
            [flagged(0x22), flagged(0x02), flagged(0x20), flagged(0x32)],
            [true, true, false, false]
        );
    }

    #[test]
    fn a_name_is_read_up_to_its_first_nul_and_trimmed() {
        let record = priced_record(b"Papel Training Club Set\0trailing garbage");
        assert_eq!(
            client_name(&record).as_deref(),
            Some("Papel Training Club Set")
        );
    }

    #[test]
    fn an_empty_or_blank_name_is_absent_rather_than_an_empty_string() {
        assert_eq!(client_name(&priced_record(b"")), None);
        assert_eq!(client_name(&priced_record(b"    ")), None);
    }

    #[test]
    fn a_record_too_narrow_to_hold_a_name_yields_none_rather_than_panicking() {
        // Real tables include families narrower than the priced base; they must still load.
        assert_eq!(client_name(&[0_u8; 8]), None);
        assert_eq!(client_name(&[]), None);
    }

    #[test]
    fn a_non_ascii_byte_is_decoded_lossily_rather_than_failing_the_load() {
        // A name is cosmetic. Losing the whole catalog over one unexpected byte would take
        // the server down for something no gameplay decision depends on.
        let mut name = b"Caf\xE9 Set".to_vec();
        name.resize(CLIENT_NAME_BYTES, 0);
        let parsed = client_name(&priced_record(&name)).expect("a lossy name is still a name");
        assert!(parsed.starts_with("Caf"), "got {parsed:?}");
    }

    #[test]
    fn an_icon_is_read_from_its_own_offset_and_does_not_disturb_the_name() {
        // The two fields are 0x29 bytes apart and share a decoder, so the risk is reading one
        // through the other's offset — which would still return a plausible-looking string.
        let mut record = priced_record(b"Papel Training Club Set");
        record[CLIENT_ICON_OFFSET..CLIENT_ICON_OFFSET + 9].copy_from_slice(b"club01_01");
        assert_eq!(client_icon(&record).as_deref(), Some("club01_01"));
        assert_eq!(
            client_name(&record).as_deref(),
            Some("Papel Training Club Set")
        );
    }

    #[test]
    fn an_absent_icon_is_none_rather_than_an_empty_string() {
        // Roughly a tenth of real rows carry no icon. A caller must not be handed "" and build
        // a path out of it.
        assert_eq!(client_icon(&priced_record(b"Named")), None);
        // Narrower than 0x31 + 40: the same families that carry no name carry no icon.
        assert_eq!(client_icon(&[0_u8; 0x40]), None);
        assert_eq!(client_icon(&[]), None);
    }
}
