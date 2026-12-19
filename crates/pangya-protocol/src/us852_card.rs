//! U.S. 852 Card Holic: the card inventory sent at login and card pack opening.
//!
//! Layouts come from PacketDoc first (`pangbox--packetdoc/src/packets/gameservice/`); where
//! PacketDoc leaves bytes unnamed, SuperSS-Dev's packed `CardInfo` and `CardEquipInfo`
//! (`Server Lib/Game Server/TYPE/pangya_game_st.h:1371-1412`) name them, and both agree byte for
//! byte with what K4T writes for the U.S. client (`Py_Game/Data/PlayerCardData.cs:41-53`).

use crate::{
    CompatibilityProfile, DecodePacket, EncodePacket, PacketDecodeError, PacketEncodeError,
    PacketReader, PacketWriter,
};

fn check_encode_profile(profile: &CompatibilityProfile) -> Result<(), PacketEncodeError> {
    profile.require_us852().map_err(Into::into)
}

/// Most entries one `u16`-counted card list can carry.
pub const MAX_RETAIL_CARD_ENTRIES: usize = u16::MAX as usize;

/// One owned card stack.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailCard {
    /// Inventory id of the stack.
    pub inventory_id: u32,
    /// Catalog id, from `Card.iff`.
    pub card_type_id: u32,
    /// Units held after the change being reported.
    pub quantity: u32,
}

impl RetailCard {
    /// The 58-byte `CardInfo` record: id, type id, `slot`/`efeito`/`efeito_qntd` (all zero for an
    /// owned stack), quantity, the two `SYSTEMTIME`s (zero), `type = 1`, `use_yn = 0`.
    fn encode_info(self, writer: &mut PacketWriter) {
        writer.u32_le(self.inventory_id);
        writer.u32_le(self.card_type_id);
        writer.bytes(&[0; 12]);
        writer.u32_le(self.quantity);
        writer.bytes(&[0; 32]);
        writer.u8(1);
        writer.u8(0);
    }
}

/// Card Holic inventory, server opcode `0x0138`.
///
/// # Provenance
///
/// PacketDoc `server/0138.ksy`: four zero bytes, `u16` count, then per card `u32` inventory id,
/// `u32` card id, 12 zero bytes, `u32` quantity, 32 zero bytes and `u16` 1. SuperSS `pacote138`
/// (`PACKET/packet_func_sv.cpp:5413-5428`) writes the same as a `u32` option and `CardInfo`
/// records. Both send it during login, after the lobby list (`GAME/login_task.cpp:164-171`,
/// K4T `Functions/LoginCoreSystem.cs:183-189`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailCardInventory {
    /// Every owned card stack.
    pub cards: Vec<RetailCard>,
}

impl EncodePacket for RetailCardInventory {
    const OPCODE: u16 = 0x0138;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        let count = u16::try_from(self.cards.len()).map_err(|_| PacketEncodeError::Limit {
            field: "card inventory",
            actual: self.cards.len(),
            maximum: MAX_RETAIL_CARD_ENTRIES,
        })?;
        writer.u32_le(0);
        writer.u16_le(count);
        for card in &self.cards {
            card.encode_info(writer);
        }
        Ok(())
    }
}

/// Empty marker between the card inventory and the equipped cards, server opcode `0x0136`.
///
/// # Provenance
///
/// SuperSS `pacote136` writes the opcode alone (`PACKET/packet_func_sv.cpp:5390-5395`); K4T sends
/// the same two bytes (`Functions/LoginCoreSystem.cs:185`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailCardMarker;

impl EncodePacket for RetailCardMarker {
    const OPCODE: u16 = 0x0136;

    fn encode(
        &self,
        _writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)
    }
}

/// One card in a character's card slot.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailEquippedCard {
    /// Catalog id of the character wearing it.
    pub character_type_id: u32,
    /// Inventory id of that character.
    pub character_id: u32,
    /// Card catalog id.
    pub card_type_id: u32,
    /// Slot 1–12; zero for a special card.
    pub slot: u32,
    /// Card kind number: 0 character, 1 caddie, 2 special, 5 NPC.
    pub kind: u32,
    /// Effect type and amount; zero for a slotted card, as the official server sends them.
    pub effect: (u32, u32),
    /// When a special card's effect started and runs out, Unix seconds; `None` for a slotted
    /// card, which writes both `SYSTEMTIME`s as zero.
    pub window: Option<(i64, i64)>,
}

/// Equipped and timed cards, server opcode `0x0137`.
///
/// # Provenance
///
/// SuperSS `pacote137` (`PACKET/packet_func_sv.cpp:5397-5411`): `u16` count, then one 65-byte
/// `CardEquipInfo` each (`TYPE/pangya_game_st.h:1388-1403`): id, card type id, the wearing
/// character's type id and id, effect type and amount, slot, two `SYSTEMTIME`s, kind (`i32`) and
/// `use_yn`. The id is written as zero, as the official server does (SuperSS comment at
/// `GAME/channel.cpp:7858`, K4T `Data/PlayerCardEquip.cs:48-81`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RetailEquippedCards {
    /// Every card in a character slot.
    pub cards: Vec<RetailEquippedCard>,
}

impl EncodePacket for RetailEquippedCards {
    const OPCODE: u16 = 0x0137;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        let count = u16::try_from(self.cards.len()).map_err(|_| PacketEncodeError::Limit {
            field: "equipped cards",
            actual: self.cards.len(),
            maximum: MAX_RETAIL_CARD_ENTRIES,
        })?;
        writer.u16_le(count);
        for card in &self.cards {
            writer.u32_le(0);
            writer.u32_le(card.card_type_id);
            writer.u32_le(card.character_type_id);
            writer.u32_le(card.character_id);
            writer.u32_le(card.effect.0);
            writer.u32_le(card.effect.1);
            writer.u32_le(card.slot);
            match card.window {
                Some((started, expires)) => {
                    writer.bytes(&crate::packed_system_time(started, 0));
                    writer.bytes(&crate::packed_system_time(expires, 0));
                }
                None => writer.bytes(&[0; 32]),
            }
            writer.u32_le(card.kind);
            writer.u8(1);
        }
        Ok(())
    }
}

/// A card slot request: client `0x018A` (equip), `0x018B` (equip with the Club Patcher) and
/// `0x018C` (remove) all carry these five `u32`s.
///
/// # Provenance
///
/// SuperSS reads character type id, character id, card (or remover) type id, its inventory id,
/// then the slot (`GAME/channel.cpp:7708-7715`, `:7944-7951`, `:8187-8194`); K4T reads the same
/// 20 bytes (`Functions/CardCoreSystem.cs:62-271`). PacketDoc `client/018a.ksy` has the same
/// widths with tentative names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailCardSlotRequest {
    /// Character catalog id.
    pub character_type_id: u32,
    /// Character inventory id.
    pub character_id: u32,
    /// Card catalog id, or the remover's for `0x018C`.
    pub item_type_id: u32,
    /// Its inventory id.
    pub item_id: u32,
    /// Card slot 1–12.
    pub slot: u32,
}

impl RetailCardSlotRequest {
    fn decode_body(reader: &mut PacketReader<'_>) -> Result<Self, PacketDecodeError> {
        let request = Self {
            character_type_id: reader.u32_le()?,
            character_id: reader.u32_le()?,
            item_type_id: reader.u32_le()?,
            item_id: reader.u32_le()?,
            slot: reader.u32_le()?,
        };
        if reader.remaining() != 0 {
            return Err(reader.invalid("card slot request has trailing bytes"));
        }
        Ok(request)
    }
}

/// Equip a card into a Club Patcher slot, client opcode `0x018B`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailCardPatcherEquip(pub RetailCardSlotRequest);

impl DecodePacket for RetailCardPatcherEquip {
    const OPCODE: u16 = 0x018b;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        profile
            .require_us852()
            .map_err(|error| reader.invalid(error.to_string()))?;
        RetailCardSlotRequest::decode_body(reader).map(Self)
    }
}

/// Remove a card from a character slot, client opcode `0x018C`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailCardRemove(pub RetailCardSlotRequest);

impl DecodePacket for RetailCardRemove {
    const OPCODE: u16 = 0x018c;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        profile
            .require_us852()
            .map_err(|error| reader.invalid(error.to_string()))?;
        RetailCardSlotRequest::decode_body(reader).map(Self)
    }
}

/// Result of `0x018B`, server opcode `0x0272`: status, then the card catalog id.
///
/// SuperSS sends `u32 0, u32 card` on success and the status alone on failure
/// (`GAME/channel.cpp:8152-8174`); like this server's `0x0271`, the card id is always written.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailCardPatcherEquipResult {
    /// Zero, or a refusal code.
    pub status: u32,
    /// Card catalog id.
    pub card_type_id: u32,
}

impl EncodePacket for RetailCardPatcherEquipResult {
    const OPCODE: u16 = 0x0272;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.status);
        writer.u32_le(self.card_type_id);
        Ok(())
    }
}

/// Result of `0x018C`, server opcode `0x0273`: status, then the removed card's catalog id
/// (SuperSS `GAME/channel.cpp:8380-8395`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailCardRemoveResult {
    /// Zero, or a refusal code.
    pub status: u32,
    /// Card catalog id.
    pub card_type_id: u32,
}

impl EncodePacket for RetailCardRemoveResult {
    const OPCODE: u16 = 0x0273;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.status);
        writer.u32_le(self.card_type_id);
        Ok(())
    }
}

/// One inventory row a card slot change touched.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailCardItemChange {
    /// Catalog id.
    pub item_type_id: u32,
    /// Inventory id.
    pub inventory_id: u32,
    /// Units before.
    pub quantity_before: u32,
    /// Units after.
    pub quantity_after: u32,
}

impl RetailCardItemChange {
    /// One 50-byte type-2 item: type id, id, time flag, before, after, signed change, 25 zero
    /// bytes (the empty UCC block SuperSS's `pacote216` writes, `packet_func_sv.cpp:5761-5799`).
    fn encode(self, writer: &mut PacketWriter) {
        writer.u8(0x02);
        writer.u32_le(self.item_type_id);
        writer.u32_le(self.inventory_id);
        writer.u32_le(0);
        writer.u32_le(self.quantity_before);
        writer.u32_le(self.quantity_after);
        let change = i64::from(self.quantity_after) - i64::from(self.quantity_before);
        writer.u32_le(i32::try_from(change).unwrap_or(0).cast_unsigned());
        writer.bytes(&[0; 25]);
    }
}

/// Inventory status update for a card exchange, server opcode `0x0216`: `u32` Unix time, `u32`
/// count, then the 50-byte items — the three cards given up, then the new one (SuperSS
/// `GAME/channel.cpp:13007-13022`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailCardItemsUpdate {
    /// UTC Unix time.
    pub unix_time: u32,
    /// Inventory rows changed.
    pub items: Vec<RetailCardItemChange>,
}

impl EncodePacket for RetailCardItemsUpdate {
    const OPCODE: u16 = 0x0216;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.unix_time);
        writer.u32_le(u32::try_from(self.items.len()).unwrap_or(u32::MAX));
        for item in &self.items {
            item.encode(writer);
        }
        Ok(())
    }
}

/// Use a special card, client opcode `0x00BD`: the card's catalog id.
///
/// # Provenance
///
/// SuperSS `channel::requestUseCardSpecial` reads one `u32` (`GAME/channel.cpp:13063`); K4T
/// `CardSystem.PlayerCardSpecial` reads the same (`Functions/CardCoreSystem.cs:370-379`).
/// PacketDoc has no entry for it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailSpecialCardUse {
    /// Card catalog id.
    pub card_type_id: u32,
}

impl DecodePacket for RetailSpecialCardUse {
    const OPCODE: u16 = 0x00bd;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        profile
            .require_us852()
            .map_err(|error| reader.invalid(error.to_string()))?;
        let card_type_id = reader.u32_le()?;
        if reader.remaining() != 0 {
            return Err(reader.invalid("special card use has trailing bytes"));
        }
        Ok(Self { card_type_id })
    }
}

/// SuperSS's refusal when the card id is zero (`GAME/channel.cpp:13073`).
pub const RETAIL_SPECIAL_CARD_ZERO: u32 = 0x0550_0351;
/// SuperSS's refusal when the player has no such card (`GAME/channel.cpp:13079-13083`).
pub const RETAIL_SPECIAL_CARD_NOT_OWNED: u32 = 0x0550_0352;
/// SuperSS's refusal when the server's `Card.iff` has no such card (`GAME/channel.cpp:13089`).
pub const RETAIL_SPECIAL_CARD_UNKNOWN: u32 = 0x0550_0353;
/// SuperSS's refusal when the card is not a special card (`GAME/channel.cpp:13093`).
pub const RETAIL_SPECIAL_CARD_NOT_SPECIAL: u32 = 0x0550_0354;
/// SuperSS's refusal for an effect it does not know (`GAME/channel.cpp:13286-13289`).
pub const RETAIL_SPECIAL_CARD_UNKNOWN_EFFECT: u32 = 0x0550_0355;
/// SuperSS's generic refusal (`GAME/channel.cpp:13317-13320`).
pub const RETAIL_SPECIAL_CARD_FAILED: u32 = 0x0550_0350;

/// Result of using a special card, server opcode `0x0160`.
///
/// # Provenance
///
/// SuperSS (`GAME/channel.cpp:13295-13309`): `u32` status, then on success the used
/// `CardEquipInfo` head: card id, card type id, the wearing character's type id and id and the
/// slot (all zero for a special card), `u32 1`, the two `SYSTEMTIME`s and two zero bytes; a
/// refusal is the status alone. K4T writes the same 62 bytes
/// (`Functions/CardCoreSystem.cs:413-421`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetailSpecialCardUseResult {
    /// The card was used.
    Used {
        /// Inventory id of the card row used.
        inventory_id: u32,
        /// Card catalog id.
        card_type_id: u32,
        /// When the timed effect started and runs out, Unix seconds; `None` for a card that
        /// paid out at once, whose dates SuperSS leaves zero.
        window: Option<(i64, i64)>,
    },
    /// Refused with this status.
    Refused(u32),
}

impl EncodePacket for RetailSpecialCardUseResult {
    const OPCODE: u16 = 0x0160;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        match *self {
            Self::Used {
                inventory_id,
                card_type_id,
                window,
            } => {
                writer.u32_le(0);
                writer.u32_le(inventory_id);
                writer.u32_le(card_type_id);
                writer.u32_le(0);
                writer.u32_le(0);
                writer.u32_le(0);
                writer.u32_le(1);
                match window {
                    Some((started, expires)) => {
                        writer.bytes(&crate::packed_system_time(started, 0));
                        writer.bytes(&crate::packed_system_time(expires, 0));
                    }
                    None => writer.bytes(&[0; 32]),
                }
                writer.u16_le(0);
            }
            Self::Refused(status) => writer.u32_le(status),
        }
        Ok(())
    }
}

/// The player's level and experience, server opcode `0x01D9`.
///
/// # Provenance
///
/// SuperSS `player::addExp` sends it after experience from outside a match: `u32` level, `u32`
/// experience (`SESSION/player.cpp:192-198`); K4T `SendExp` writes the same
/// (`Client/GPlayerPackets.cs:375-385`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailExperienceUpdate {
    /// Level.
    pub level: u32,
    /// Experience.
    pub experience: u32,
}

impl EncodePacket for RetailExperienceUpdate {
    const OPCODE: u16 = 0x01d9;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.level);
        writer.u32_le(self.experience);
        Ok(())
    }
}

/// Lolo card exchange, client opcode `0x0155`: three cards and the fee become one card.
///
/// # Provenance
///
/// PacketDoc `client/0155.ksy`: `u32` Pang cost, four zero bytes, three `u32` card ids.
/// SuperSS reads the same bytes as its `LoloCardCompose` (`u64 pang`, `u32 _typeid[3]`;
/// `TYPE/card_type.hpp:62-66`, `GAME/channel.cpp:12870`), so the fee is read as a `u64`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailCardExchange {
    /// Fee the client computed.
    pub pang: u64,
    /// Catalog ids of the three cards given up.
    pub cards: [u32; 3],
}

impl DecodePacket for RetailCardExchange {
    const OPCODE: u16 = 0x0155;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        profile
            .require_us852()
            .map_err(|error| reader.invalid(error.to_string()))?;
        let pang = reader.u64_le()?;
        let cards = [reader.u32_le()?, reader.u32_le()?, reader.u32_le()?];
        if reader.remaining() != 0 {
            return Err(reader.invalid("card exchange has trailing bytes"));
        }
        Ok(Self { pang, cards })
    }
}

/// Rarity of the exchanged card, server opcode `0x0229`.
///
/// PacketDoc `server/0229.ksy` names four bytes "All 0x00?"; SuperSS writes the result card's
/// rarity there (`GAME/channel.cpp:13025-13029`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailCardExchangeRarity {
    /// 0 normal, 1 rare, 2 super rare, 3 secret.
    pub rarity: u32,
}

impl EncodePacket for RetailCardExchangeRarity {
    const OPCODE: u16 = 0x0229;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.rarity);
        Ok(())
    }
}

/// Card exchange result, server opcode `0x022A`.
///
/// PacketDoc `server/022a.ksy`: four zero bytes, then the new card's id. SuperSS sends that on
/// success and the status alone on failure (`GAME/channel.cpp:13031-13050`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetailCardExchangeResult {
    /// The new card.
    Exchanged {
        /// Its catalog id.
        card_type_id: u32,
    },
    /// Nothing changed.
    Failed {
        /// Refusal code.
        status: u32,
    },
}

impl EncodePacket for RetailCardExchangeResult {
    const OPCODE: u16 = 0x022a;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        match *self {
            Self::Exchanged { card_type_id } => {
                writer.u32_le(0);
                writer.u32_le(card_type_id);
            }
            Self::Failed { status } => writer.u32_le(status),
        }
        Ok(())
    }
}

/// Status update for a card slot change, server opcode `0x0216`.
///
/// # Provenance
///
/// SuperSS `requestCharacterCardEquip`/`…Remove` (`GAME/channel.cpp:7871-7907`, `:8334-8377`):
/// `u32` Unix time, `u32` count, then 50-byte items — `u8` type, `u32` type id, `u32` id, `u32`
/// time flag, `u32` before, `u32` after, `i32` change, ten `c[5]` bytes and ten zero bytes, `u32`
/// price, `u8` IFF type. Inventory rows are type 2; the slot itself is a type-`0xCB` item whose
/// type id and id are the character's, whose price field carries the card catalog id (zero when
/// removed), and whose IFF-type byte is the slot. K4T writes the same 0xCB item
/// (`Data/PlayerTransactionData.cs:45-115`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailCardSlotUpdate {
    /// UTC Unix time.
    pub unix_time: u32,
    /// Inventory rows changed, in the order SuperSS lists them.
    pub items: Vec<RetailCardItemChange>,
    /// Character catalog id.
    pub character_type_id: u32,
    /// Character inventory id.
    pub character_id: u32,
    /// Card now in the slot, zero when it was emptied.
    pub card_type_id: u32,
    /// Slot 1–12.
    pub slot: u8,
}

impl EncodePacket for RetailCardSlotUpdate {
    const OPCODE: u16 = 0x0216;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.unix_time);
        writer.u32_le(u32::try_from(self.items.len() + 1).unwrap_or(u32::MAX));
        for item in &self.items {
            item.encode(writer);
        }
        writer.u8(0xcb);
        writer.u32_le(self.character_type_id);
        writer.u32_le(self.character_id);
        writer.bytes(&[0; 36]);
        writer.u32_le(self.card_type_id);
        writer.u8(self.slot);
        Ok(())
    }
}

/// Open a card pack, client opcode `0x00CA`.
///
/// # Provenance
///
/// PacketDoc `client/00ca.ksy`: `u32` pack item id, then an id PacketDoc guesses is an inventory
/// id. SuperSS reads exactly that pair as type id and card inventory id
/// (`GAME/channel.cpp:12661-12662`), as does K4T (`Functions/CardCoreSystem.cs:273-283`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailCardPackOpen {
    /// Catalog id of the pack.
    pub pack_type_id: u32,
    /// Inventory id of the pack stack.
    pub pack_inventory_id: u32,
}

impl DecodePacket for RetailCardPackOpen {
    const OPCODE: u16 = 0x00ca;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        profile
            .require_us852()
            .map_err(|error| reader.invalid(error.to_string()))?;
        let pack_type_id = reader.u32_le()?;
        let pack_inventory_id = reader.u32_le()?;
        if reader.remaining() != 0 {
            return Err(reader.invalid("card pack open has trailing bytes"));
        }
        Ok(Self {
            pack_type_id,
            pack_inventory_id,
        })
    }
}

/// Card pack opening result, server opcode `0x0154`.
///
/// # Provenance
///
/// PacketDoc `server/0154.ksy` covers one card: four bytes, the pack's inventory and item ids,
/// 51 bytes, a card's two ids, 54 bytes. SuperSS fills those spans (`GAME/channel.cpp:12797-12820`):
/// `u32 0`, then one `CardInfo`-shaped record per entry — the pack first, then one per drawn card
/// — where the pack's record ends in a `u8` card count and each card's in `u32 1`; the 51 and 54
/// bytes are exactly that record tail. A failure is `u32 1` alone (`:12837-12843`), the one code
/// the comment there says the client accepts. K4T writes the same (`CardCoreSystem.cs:332-366`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RetailCardPackOpened {
    /// The pack was opened.
    Opened {
        /// The pack stack after one was used; its quantity is the reference's constant 1.
        pack: RetailCard,
        /// Each drawn card's stack after the draw, in draw order.
        cards: Vec<RetailCard>,
    },
    /// Nothing changed.
    Failed,
}

impl EncodePacket for RetailCardPackOpened {
    const OPCODE: u16 = 0x0154;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        match self {
            Self::Failed => writer.u32_le(1),
            Self::Opened { pack, cards } => {
                let count = u8::try_from(cards.len()).map_err(|_| PacketEncodeError::Limit {
                    field: "drawn cards",
                    actual: cards.len(),
                    maximum: usize::from(u8::MAX),
                })?;
                writer.u32_le(0);
                // SuperSS writes 1, not the remaining quantity, for the pack record.
                RetailCard {
                    quantity: 1,
                    ..*pack
                }
                .encode_info(writer);
                writer.u8(count);
                for card in cards {
                    card.encode_info(writer);
                    writer.u32_le(1);
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ServiceKind, decode_packet_payload};

    fn encode(packet: &impl EncodePacket) -> Vec<u8> {
        let mut writer = PacketWriter::default();
        packet
            .encode(&mut writer, &CompatibilityProfile::US_852)
            .expect("encode");
        writer.into_inner()
    }

    #[test]
    fn inventory_entries_are_packetdoc_sized_and_placed() {
        let body = encode(&RetailCardInventory {
            cards: vec![RetailCard {
                inventory_id: 9,
                card_type_id: 0x7c00_0001,
                quantity: 3,
            }],
        });
        assert_eq!(body.len(), 4 + 2 + 58);
        assert_eq!(&body[..6], &[0, 0, 0, 0, 1, 0]);
        assert_eq!(&body[6..10], &9_u32.to_le_bytes());
        assert_eq!(&body[10..14], &0x7c00_0001_u32.to_le_bytes());
        assert_eq!(&body[26..30], &3_u32.to_le_bytes());
        assert_eq!(&body[62..64], &[1, 0], "PacketDoc's trailing u16 1");
    }

    #[test]
    fn an_opened_pack_matches_packetdoc_for_one_card_and_extends_per_card() {
        let pack = RetailCard {
            inventory_id: 40,
            card_type_id: 0x7cc0_0000,
            quantity: 0,
        };
        let card = |id| RetailCard {
            inventory_id: id,
            card_type_id: 0x7c00_0000 + id,
            quantity: 2,
        };
        let one = encode(&RetailCardPackOpened::Opened {
            pack,
            cards: vec![card(5)],
        });
        // PacketDoc: 4, pack ids 8, 51, card ids 8, 54.
        assert_eq!(one.len(), 4 + 8 + 51 + 8 + 54);
        assert_eq!(&one[4..8], &40_u32.to_le_bytes());
        assert_eq!(&one[8..12], &0x7cc0_0000_u32.to_le_bytes());
        assert_eq!(one[4 + 58], 1, "card count after the pack record");
        assert_eq!(&one[63..67], &5_u32.to_le_bytes());
        assert_eq!(&one[67..71], &0x7c00_0005_u32.to_le_bytes());
        let three = encode(&RetailCardPackOpened::Opened {
            pack,
            cards: vec![card(5), card(6), card(7)],
        });
        assert_eq!(three.len(), 4 + 59 + 3 * 62);
        assert_eq!(encode(&RetailCardPackOpened::Failed), 1_u32.to_le_bytes());
    }

    #[test]
    fn open_requests_are_exactly_two_ids() {
        let mut payload = 0x7cc0_0000_u32.to_le_bytes().to_vec();
        payload.extend_from_slice(&12_u32.to_le_bytes());
        let request: RetailCardPackOpen =
            decode_packet_payload(&payload, &CompatibilityProfile::US_852, ServiceKind::Game)
                .expect("decode");
        assert_eq!(
            request,
            RetailCardPackOpen {
                pack_type_id: 0x7cc0_0000,
                pack_inventory_id: 12,
            }
        );
        payload.push(0);
        assert!(
            decode_packet_payload::<RetailCardPackOpen>(
                &payload,
                &CompatibilityProfile::US_852,
                ServiceKind::Game
            )
            .is_err()
        );
    }

    #[test]
    fn special_card_use_reads_one_card_id() {
        let request = decode_packet_payload::<RetailSpecialCardUse>(
            &0x7c80_0003_u32.to_le_bytes(),
            &CompatibilityProfile::US_852,
            ServiceKind::Game,
        )
        .expect("decode");
        assert_eq!(request.card_type_id, 0x7c80_0003);
        assert!(
            decode_packet_payload::<RetailSpecialCardUse>(
                &[0; 5],
                &CompatibilityProfile::US_852,
                ServiceKind::Game,
            )
            .is_err()
        );
    }

    #[test]
    fn special_card_result_is_62_bytes_used_and_4_refused() {
        let used = encode(&RetailSpecialCardUseResult::Used {
            inventory_id: 9,
            card_type_id: 0x7c80_0003,
            window: Some((1_700_000_000, 1_700_007_200)),
        });
        assert_eq!(used.len(), 62);
        assert_eq!(&used[4..8], &9_u32.to_le_bytes());
        assert_eq!(&used[24..28], &1_u32.to_le_bytes());
        assert_eq!(&used[28..44], &crate::packed_system_time(1_700_000_000, 0));
        assert_eq!(&used[44..60], &crate::packed_system_time(1_700_007_200, 0));
        assert_eq!(
            encode(&RetailSpecialCardUseResult::Refused(
                RETAIL_SPECIAL_CARD_NOT_OWNED
            )),
            RETAIL_SPECIAL_CARD_NOT_OWNED.to_le_bytes()
        );
    }

    #[test]
    fn running_special_card_lists_its_effect_and_dates() {
        let listed = encode(&RetailEquippedCards {
            cards: vec![RetailEquippedCard {
                character_type_id: 0,
                character_id: 0,
                card_type_id: 0x7c80_0003,
                slot: 0,
                kind: 2,
                effect: (2, 10),
                window: Some((1_700_000_000, 1_700_007_200)),
            }],
        });
        assert_eq!(listed.len(), 2 + 65);
        let entry = &listed[2..];
        assert_eq!(&entry[16..24], &[2, 0, 0, 0, 10, 0, 0, 0]);
        assert_eq!(&entry[28..44], &crate::packed_system_time(1_700_000_000, 0));
        assert_eq!(&entry[60..64], &2_u32.to_le_bytes());
    }
}
