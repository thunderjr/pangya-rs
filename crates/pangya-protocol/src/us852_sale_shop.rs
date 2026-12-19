//! U.S. 852 player sale shops (the lounge "street shops"): open, stock, rename, browse, close.
//!
//! SuperSS-Dev is the only complete reference (dispatch `Server Lib/Game Server/Game Server/
//! game_server.cpp:366-375`, handlers `GAME/personal_shop_manager.cpp`, `GAME/personal_shop.cpp`).
//! K4T, written for the U.S. client, reads and writes the same layouts
//! (`Py_Game/Game/Modes/ModeChatRoom.cs`, `GameTools/PacketCreator.cs:669-760`), as does hsreina
//! (`src/Server/Game/Game.pas:1189-1517`). PacketDoc documents client `0x0077`/`0x0078`/`0x007D`
//! and server `0x00E6`/`0x00E7`/`0x00EC`/`0x00ED`. Every reply opens with `u32 1` on success or
//! carries a refusal code alone.

use crate::{
    CompatibilityProfile, DecodePacket, EncodePacket, PacketDecodeError, PacketEncodeError,
    PacketReader, PacketWriter,
};

/// Items one shop may hold (SuperSS `personal_shop_manager.cpp:536`; PacketDoc
/// `server/00e6.ksy:44-46` numbers them `0x00`–`0x05`).
pub const SALE_SHOP_MAX_ITEMS: usize = 6;
/// Width of one shop item: a `u32` slot then SuperSS's 168-byte `TradeItem`
/// (`TYPE/pangya_game_st.h:1316-1355`; hsreina asserts `0xAC`, `DataChecker.pas:40-46`).
pub const SALE_SHOP_ITEM_BYTES: usize = 172;
/// Longest shop name: the room record keeps it in `char[64]` (SuperSS
/// `pangya_game_st.h:2259-2264`).
pub const SALE_SHOP_NAME_MAX: usize = 63;

fn check_encode_profile(profile: &CompatibilityProfile) -> Result<(), PacketEncodeError> {
    profile.require_us852().map_err(Into::into)
}

fn check_decode_profile(
    profile: &CompatibilityProfile,
    reader: &PacketReader<'_>,
) -> Result<(), PacketDecodeError> {
    profile
        .require_us852()
        .map_err(|error| reader.invalid(error.to_string()))
}

fn finish(reader: &PacketReader<'_>) -> Result<(), PacketDecodeError> {
    if reader.remaining() == 0 {
        Ok(())
    } else {
        Err(reader.invalid("trailing bytes"))
    }
}

macro_rules! empty_request {
    ($(#[$meta:meta])* $name:ident = $opcode:literal) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
        pub struct $name;

        impl DecodePacket for $name {
            const OPCODE: u16 = $opcode;

            fn decode(
                reader: &mut PacketReader<'_>,
                profile: &CompatibilityProfile,
            ) -> Result<Self, PacketDecodeError> {
                check_decode_profile(profile, reader)?;
                finish(reader)?;
                Ok(Self)
            }
        }
    };
}

macro_rules! owner_request {
    ($(#[$meta:meta])* $name:ident = $opcode:literal) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub struct $name {
            /// The shop owner's account uid.
            pub owner_uid: u32,
        }

        impl DecodePacket for $name {
            const OPCODE: u16 = $opcode;

            fn decode(
                reader: &mut PacketReader<'_>,
                profile: &CompatibilityProfile,
            ) -> Result<Self, PacketDecodeError> {
                check_decode_profile(profile, reader)?;
                let owner_uid = reader.u32_le()?;
                finish(reader)?;
                Ok(Self { owner_uid })
            }
        }
    };
}

empty_request!(
    /// Finish editing without restocking, client opcode `0x0074` (SuperSS
    /// `room.cpp:3345-3359`).
    RetailSaleShopCancelEdit = 0x0074
);
empty_request!(
    /// Close one's shop, client opcode `0x0075` (SuperSS `personal_shop_manager.cpp:422-453`).
    RetailSaleShopClose = 0x0075
);
empty_request!(
    /// Open one's shop for editing, client opcode `0x0076` (SuperSS
    /// `personal_shop_manager.cpp:289-366`).
    RetailSaleShopOpenEdit = 0x0076
);
owner_request!(
    /// Start browsing a shop, client opcode `0x0077` (PacketDoc `client/0077.ksy:24-27`).
    RetailSaleShopView = 0x0077
);
owner_request!(
    /// Stop browsing a shop, client opcode `0x0078` (PacketDoc `client/0078.ksy:22-25`).
    RetailSaleShopLeave = 0x0078
);
empty_request!(
    /// How many visits one's shop has had, client opcode `0x007A` (SuperSS
    /// `personal_shop_manager.cpp:636-657`).
    RetailSaleShopVisitsRequest = 0x007a
);
empty_request!(
    /// What one's shop has earned, client opcode `0x007B` (SuperSS
    /// `personal_shop_manager.cpp:671-692`).
    RetailSaleShopEarningsRequest = 0x007b
);

/// Rename one's shop, client opcode `0x0079`: one `u16`-length string (SuperSS `room.cpp:3297`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailSaleShopRename {
    /// The new name, as sent.
    pub name: Vec<u8>,
}

impl DecodePacket for RetailSaleShopRename {
    const OPCODE: u16 = 0x0079;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let name = reader.pstring(SALE_SHOP_NAME_MAX)?.to_vec();
        finish(reader)?;
        Ok(Self { name })
    }
}

/// One item on sale: its slot, catalog id, the seller's inventory id, units and unit price,
/// then 148 bytes this server leaves zero (SuperSS `PersonalShopItem`; the price is a `u64` at
/// offset 19, which K4T and hsreina read as its low `u32`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailSaleShopItem {
    /// Slot in the shop.
    pub slot: u32,
    /// Catalog id.
    pub item_type_id: u32,
    /// The seller's inventory id.
    pub inventory_id: u32,
    /// Units on sale.
    pub quantity: u32,
    /// Pang per unit.
    pub price: u64,
}

impl RetailSaleShopItem {
    /// Encodes the 172-byte record.
    pub fn encode_body(self, writer: &mut PacketWriter) {
        writer.u32_le(self.slot);
        writer.u32_le(self.item_type_id);
        writer.u32_le(self.inventory_id);
        writer.u32_le(self.quantity);
        writer.bytes(&[0; 3]);
        writer.u64_le(self.price);
        writer.bytes(&[0; SALE_SHOP_ITEM_BYTES - 27]);
    }

    fn decode_body(reader: &mut PacketReader<'_>) -> Result<Self, PacketDecodeError> {
        let slot = reader.u32_le()?;
        let item_type_id = reader.u32_le()?;
        let inventory_id = reader.u32_le()?;
        let quantity = reader.u32_le()?;
        reader.array::<3>()?;
        let price = reader.u64_le()?;
        reader.array::<{ SALE_SHOP_ITEM_BYTES - 27 }>()?;
        Ok(Self {
            slot,
            item_type_id,
            inventory_id,
            quantity,
            price,
        })
    }
}

/// Stock one's shop and open it, client opcode `0x007C`: `u32` count then the items (SuperSS
/// `personal_shop_manager.cpp:534-556`). More than six is a protocol error.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailSaleShopStock {
    /// Items in slot order.
    pub items: Vec<RetailSaleShopItem>,
}

impl DecodePacket for RetailSaleShopStock {
    const OPCODE: u16 = 0x007c;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let count = reader.u32_le()? as usize;
        if count > SALE_SHOP_MAX_ITEMS {
            return Err(reader.invalid("too many sale shop items"));
        }
        let mut items = Vec::with_capacity(count);
        for _ in 0..count {
            items.push(RetailSaleShopItem::decode_body(reader)?);
        }
        finish(reader)?;
        Ok(Self { items })
    }
}

fn encode_items(
    writer: &mut PacketWriter,
    items: &[RetailSaleShopItem],
) -> Result<(), PacketEncodeError> {
    let count = u32::try_from(items.len()).map_err(|_| PacketEncodeError::Limit {
        field: "sale shop items",
        actual: items.len(),
        maximum: SALE_SHOP_MAX_ITEMS,
    })?;
    writer.u32_le(count);
    for item in items {
        item.encode_body(writer);
    }
    Ok(())
}

/// A reply that is `u32 1` then a body, or a refusal code alone.
macro_rules! status_reply {
    ($(#[$meta:meta])* $name:ident($body:ty) = $opcode:literal, |$self_:ident, $writer:ident| $encode:block) => {
        $(#[$meta])*
        #[derive(Clone, Debug, Eq, PartialEq)]
        pub enum $name {
            /// Done.
            Done($body),
            /// Refused with this code.
            Failed(u32),
        }

        impl EncodePacket for $name {
            const OPCODE: u16 = $opcode;

            fn encode(
                &self,
                $writer: &mut PacketWriter,
                profile: &CompatibilityProfile,
            ) -> Result<(), PacketEncodeError> {
                check_encode_profile(profile)?;
                match self {
                    Self::Done($self_) => {
                        $writer.u32_le(1);
                        $encode
                    }
                    Self::Failed(status) => {
                        $writer.u32_le(*status);
                        Ok(())
                    }
                }
            }
        }
    };
}

/// Who a broadcast names: nickname and account uid.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailSaleShopOwner {
    /// Owner nickname.
    pub nickname: Vec<u8>,
    /// Owner account uid.
    pub uid: u32,
}

status_reply!(
    /// Editing finished, server opcode `0x00E3`, to the whole room: `u32 1; pstr nickname`
    /// (SuperSS `personal_shop_manager.cpp:399-416`).
    RetailSaleShopEditCancelled(Vec<u8>) = 0x00e3,
    |nickname, writer| { writer.pstring(nickname, SALE_SHOP_NAME_MAX * 2).map(|_| ()) }
);

status_reply!(
    /// Shop closed, server opcode `0x00E4`, to the whole room: `u32 1; pstr nickname; u32 uid`
    /// (SuperSS `personal_shop_manager.cpp:445-450`; K4T `PacketCreator.cs:693-703`).
    RetailSaleShopClosed(RetailSaleShopOwner) = 0x00e4,
    |owner, writer| {
        writer.pstring(&owner.nickname, SALE_SHOP_NAME_MAX * 2)?;
        writer.u32_le(owner.uid);
        Ok(())
    }
);

status_reply!(
    /// Shop opened for editing, server opcode `0x00E5`, to the whole room:
    /// `u32 1; pstr nickname; u32 uid` (SuperSS `personal_shop_manager.cpp:358-376`).
    RetailSaleShopEditOpened(RetailSaleShopOwner) = 0x00e5,
    |owner, writer| {
        writer.pstring(&owner.nickname, SALE_SHOP_NAME_MAX * 2)?;
        writer.u32_le(owner.uid);
        Ok(())
    }
);

/// A shop as a visitor sees it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailSaleShopContents {
    /// Owner nickname, written in 22 bytes.
    pub owner_nickname: Vec<u8>,
    /// Shop name.
    pub name: Vec<u8>,
    /// Owner account uid.
    pub owner_uid: u32,
    /// Items on sale.
    pub items: Vec<RetailSaleShopItem>,
}

status_reply!(
    /// A shop's contents, server opcode `0x00E6`, to the visitor: `u32 1; char nick[22];
    /// pstr name; u32 uid; u32 count; items` (SuperSS `personal_shop_manager.cpp:736-748`; K4T
    /// `PacketCreator.cs:705-717`; hsreina `Game.pas:1299-1309`). PacketDoc
    /// `server/00e6.ksy:19-27` puts a second `u32` before the nickname, which none of the three
    /// servers write.
    RetailSaleShopViewed(RetailSaleShopContents) = 0x00e6,
    |shop, writer| {
        writer.fixed_nul(&shop.owner_nickname, 22)?;
        writer.pstring(&shop.name, SALE_SHOP_NAME_MAX)?;
        writer.u32_le(shop.owner_uid);
        encode_items(writer, &shop.items)
    }
);

status_reply!(
    /// Stopped browsing, server opcode `0x00E7`: `u32 1` (PacketDoc `server/00e7.ksy:17-20`).
    RetailSaleShopLeft(()) = 0x00e7,
    |_unit, writer| { Ok(()) }
);

/// A shop's new name, as the room hears it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailSaleShopName {
    /// New shop name.
    pub name: Vec<u8>,
    /// Owner account uid.
    pub owner_uid: u32,
    /// Owner nickname.
    pub owner_nickname: Vec<u8>,
}

status_reply!(
    /// Shop renamed, server opcode `0x00E8`, to the whole room: `u32 1; pstr name; u32 uid;
    /// pstr nickname` (SuperSS `personal_shop_manager.cpp:498-506`; K4T `PacketCreator.cs:669-679`).
    RetailSaleShopRenamed(RetailSaleShopName) = 0x00e8,
    |shop, writer| {
        writer.pstring(&shop.name, SALE_SHOP_NAME_MAX)?;
        writer.u32_le(shop.owner_uid);
        writer.pstring(&shop.owner_nickname, SALE_SHOP_NAME_MAX * 2)?;
        Ok(())
    }
);

status_reply!(
    /// Visits since the shop opened, server opcode `0x00E9`: `u32 1; u32 count` (SuperSS
    /// `personal_shop_manager.cpp:648-657`).
    RetailSaleShopVisits(u32) = 0x00e9,
    |count, writer| {
        writer.u32_le(*count);
        Ok(())
    }
);

status_reply!(
    /// Pang the shop has earned, server opcode `0x00EA`: `u32 1; u64 pang` (SuperSS
    /// `personal_shop_manager.cpp:683-692`).
    RetailSaleShopEarnings(u64) = 0x00ea,
    |pang, writer| {
        writer.u64_le(*pang);
        Ok(())
    }
);

/// What a stocked shop holds, as its owner sees it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailSaleShopStockList {
    /// Owner nickname, written in 22 bytes.
    pub owner_nickname: Vec<u8>,
    /// Owner account uid.
    pub owner_uid: u32,
    /// Items on sale.
    pub items: Vec<RetailSaleShopItem>,
}

status_reply!(
    /// Shop stocked and open, server opcode `0x00EB`, to the owner: `u32 1; char nick[22];
    /// u32 uid; u32 count; items` (SuperSS `personal_shop_manager.cpp:564-574`; K4T
    /// `PacketCreator.cs:720-734`).
    RetailSaleShopStocked(RetailSaleShopStockList) = 0x00eb,
    |stock, writer| {
        writer.fixed_nul(&stock.owner_nickname, 22)?;
        writer.u32_le(stock.owner_uid);
        encode_items(writer, &stock.items)
    }
);

/// Buy from a shop, client opcode `0x007D`: the owner's account uid, then the item as the
/// visitor saw it with the units wanted (SuperSS `personal_shop_manager.cpp:608-612`; K4T
/// `ModeChatRoom.cs:75-80`; hsreina `Game.pas:1189-1192`). PacketDoc `client/007d.ksy` is one
/// byte longer, which no server reads.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailSaleShopBuy {
    /// The shop owner's account uid.
    pub owner_uid: u32,
    /// The item and units wanted.
    pub item: RetailSaleShopItem,
}

impl DecodePacket for RetailSaleShopBuy {
    const OPCODE: u16 = 0x007d;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let owner_uid = reader.u32_le()?;
        let item = RetailSaleShopItem::decode_body(reader)?;
        finish(reader)?;
        Ok(Self { owner_uid, item })
    }
}

/// One side of a sale as its inventory sees it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailSaleShopTransferBody {
    /// `true` the item left this inventory (the seller), `false` it arrived (the buyer).
    pub removed: bool,
    /// The seller's Pang credited, or the buyer's balance afterwards.
    pub pang: u64,
    /// The shop item, with the units that changed hands.
    pub item: RetailSaleShopItem,
    /// `1` for an item-family consumable, `3` for anything else (SuperSS
    /// `personal_shop.cpp:500-585`).
    pub kind: u8,
    /// The inventory row, with the units that changed hands.
    pub row: crate::RetailInventoryItem,
}

status_reply!(
    /// A sale, server opcode `0x00EC`, to the seller and to the buyer: `u32 1; u8 removed;
    /// u64 pang; item; u8 kind; 196-byte inventory row` (SuperSS `personal_shop.cpp:500-585`;
    /// PacketDoc `server/00ec.ksy`), or a refusal code alone to the buyer.
    RetailSaleShopTransfer(RetailSaleShopTransferBody) = 0x00ec,
    |sale, writer| {
        writer.u8(u8::from(sale.removed));
        writer.u64_le(sale.pang);
        sale.item.encode_body(writer);
        writer.u8(sale.kind);
        sale.row.encode_body(writer);
        Ok(())
    }
);

/// A shop's stock changed, server opcode `0x00ED`, to its owner and every visitor:
/// `pstr owner nick; u32 owner uid; item; u32 status` with status `1` still open, `3` sold out
/// (SuperSS `personal_shop.cpp:589-644`; PacketDoc `server/00ed.ksy`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailSaleShopSold {
    /// Owner nickname.
    pub owner_nickname: Vec<u8>,
    /// Owner account uid.
    pub owner_uid: u32,
    /// The item sold, with the units sold.
    pub item: RetailSaleShopItem,
    /// Whether anything is left.
    pub sold_out: bool,
}

impl EncodePacket for RetailSaleShopSold {
    const OPCODE: u16 = 0x00ed;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.pstring(&self.owner_nickname, SALE_SHOP_NAME_MAX * 2)?;
        writer.u32_le(self.owner_uid);
        self.item.encode_body(writer);
        writer.u32_le(if self.sold_out { 3 } else { 1 });
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ServiceKind, decode_packet_payload, encode_packet_payload};

    const PROFILE: CompatibilityProfile = CompatibilityProfile::US_852;

    fn encode(packet: &impl EncodePacket) -> Vec<u8> {
        encode_packet_payload(packet, &PROFILE)
            .expect("encode")
            .to_vec()
    }

    #[test]
    fn a_stock_request_carries_up_to_six_172_byte_items() {
        let item = RetailSaleShopItem {
            slot: 0,
            item_type_id: 0x0800_0001,
            inventory_id: 42,
            quantity: 1,
            price: 5_000,
        };
        let mut body = 1_u32.to_le_bytes().to_vec();
        let mut writer = PacketWriter::default();
        item.encode_body(&mut writer);
        let record = writer.into_inner();
        assert_eq!(record.len(), SALE_SHOP_ITEM_BYTES);
        assert_eq!(&record[19..27], &5_000_u64.to_le_bytes());
        body.extend_from_slice(&record);
        let stock =
            decode_packet_payload::<RetailSaleShopStock>(&body, &PROFILE, ServiceKind::Game)
                .expect("stock");
        assert_eq!(stock.items, vec![item]);
        let mut seven = 7_u32.to_le_bytes().to_vec();
        for _ in 0..7 {
            seven.extend_from_slice(&record);
        }
        assert!(
            decode_packet_payload::<RetailSaleShopStock>(&seven, &PROFILE, ServiceKind::Game)
                .is_err()
        );
    }

    #[test]
    fn a_purchase_carries_the_owner_and_one_item_and_each_side_hears_its_row() {
        let item = RetailSaleShopItem {
            slot: 1,
            item_type_id: 0x1a00_0001,
            inventory_id: 9,
            quantity: 2,
            price: 300,
        };
        let mut body = 77_u32.to_le_bytes().to_vec();
        let mut writer = PacketWriter::default();
        item.encode_body(&mut writer);
        body.extend_from_slice(&writer.into_inner());
        assert_eq!(
            decode_packet_payload::<RetailSaleShopBuy>(&body, &PROFILE, ServiceKind::Game)
                .expect("buy"),
            RetailSaleShopBuy {
                owner_uid: 77,
                item
            }
        );
        let transfer = encode(&RetailSaleShopTransfer::Done(RetailSaleShopTransferBody {
            removed: true,
            pang: 570,
            item,
            kind: 1,
            row: crate::RetailInventoryItem {
                item_id: 9,
                item_type_id: 0x1a00_0001,
                quantity: 2,
                class: crate::RetailInventoryClass::Consumable,
                club: None,
                rental: None,
            },
        }));
        assert_eq!(transfer.len(), 4 + 1 + 8 + 172 + 1 + 196);
        assert_eq!(transfer[4], 1);
        let sold = encode(&RetailSaleShopSold {
            owner_nickname: b"Seller".to_vec(),
            owner_uid: 77,
            item,
            sold_out: true,
        });
        assert_eq!(sold.len(), 2 + 6 + 4 + 172 + 4);
        assert_eq!(&sold[sold.len() - 4..], &3_u32.to_le_bytes());
    }

    #[test]
    fn replies_open_with_one_or_carry_a_code_alone() {
        let owner = RetailSaleShopOwner {
            nickname: b"Seller".to_vec(),
            uid: 9,
        };
        let opened = encode(&RetailSaleShopEditOpened::Done(owner));
        assert_eq!(&opened[..4], &1_u32.to_le_bytes());
        assert_eq!(&opened[4..6], &6_u16.to_le_bytes());
        assert_eq!(&opened[12..16], &9_u32.to_le_bytes());
        assert_eq!(
            encode(&RetailSaleShopEditOpened::Failed(0x78e9)),
            0x78e9_u32.to_le_bytes()
        );
        let viewed = encode(&RetailSaleShopViewed::Done(RetailSaleShopContents {
            owner_nickname: b"Seller".to_vec(),
            name: b"Shop".to_vec(),
            owner_uid: 9,
            items: Vec::new(),
        }));
        assert_eq!(viewed.len(), 4 + 22 + 2 + 4 + 4 + 4);
        assert_eq!(encode(&RetailSaleShopLeft::Done(())), 1_u32.to_le_bytes());
        assert_eq!(encode(&RetailSaleShopVisits::Done(3)).len(), 8);
        assert_eq!(encode(&RetailSaleShopEarnings::Done(3)).len(), 12);
    }
}
