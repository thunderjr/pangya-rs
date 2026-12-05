//! U.S. 852 Papel Shuffle (the Dolfini "Black Papel" machine) and Big Papel.
//!
//! The play requests carry no body. Each answer is SuperSS-Dev's: `0x0216` with the items
//! changed, `0x00FB` with the remaining plays, then `0x021B` (normal) or `0x026C` (Big) listing
//! the balls drawn (`Server Lib/Game Server/GAME/channel.cpp:15721-16120`). pangbox names the
//! same two result frames `ServerBlackPapelWinnings`/`ServerBigPapelWinnings` with an identical
//! body (`game/packet/server.go:993-1027`), and K4T writes `0x021B` the same way for the U.S.
//! client (`Py_Game/Functions/MiniGames/PapelCoreSystem.cs:82-166`).

use crate::{
    CompatibilityProfile, DecodePacket, EncodePacket, PacketDecodeError, PacketEncodeError,
    PacketReader, PacketWriter,
};

fn check_encode_profile(profile: &CompatibilityProfile) -> Result<(), PacketEncodeError> {
    profile.require_us852().map_err(Into::into)
}

fn decode_empty(
    reader: &mut PacketReader<'_>,
    profile: &CompatibilityProfile,
) -> Result<(), PacketDecodeError> {
    profile
        .require_us852()
        .map_err(|error| reader.invalid(error.to_string()))?;
    if reader.remaining() != 0 {
        return Err(reader.invalid("papel play has a body"));
    }
    Ok(())
}

/// Play Papel Shuffle once, client opcode `0x014B` (pangbox `ClientBlackPapelPlay`,
/// `game/packet/client.go:88,558`). No body.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailPapelPlay;

impl DecodePacket for RetailPapelPlay {
    const OPCODE: u16 = 0x014b;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        decode_empty(reader, profile).map(|()| Self)
    }
}

/// Play Big Papel once, client opcode `0x0186` (pangbox `ClientBigPapelPlay`,
/// `game/packet/client.go:95,566`). No body.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailBigPapelPlay;

impl DecodePacket for RetailBigPapelPlay {
    const OPCODE: u16 = 0x0186;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        decode_empty(reader, profile).map(|()| Self)
    }
}

/// One ball drawn.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailPapelBall {
    /// 0 blue, 1 green, 2 red (SuperSS `PAPEL_SHOP_BALL_COLOR`, `TYPE/papel_shop_type.hpp:26-30`).
    pub color: u32,
    /// Catalog id of the prize.
    pub item_type_id: u32,
    /// Inventory row the prize landed in; the client needs it or adds the item twice (SuperSS
    /// comment at `GAME/channel.cpp:15900`).
    pub inventory_id: u32,
    /// Units won.
    pub quantity: u32,
    /// 0 common, 1 cookie, 2 rare (SuperSS `PAPEL_SHOP_TYPE`, `TYPE/papel_shop_type.hpp:20-24`).
    pub rarity: u32,
}

/// The body both result frames share: status 0, the coupon's inventory id (0 when Pang paid),
/// the balls, then the Pang and cookie balances.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailPapelDraw {
    /// Inventory id of the coupon used, or 0.
    pub coupon_inventory_id: u32,
    /// Balls in draw order.
    pub balls: Vec<RetailPapelBall>,
    /// Pang afterwards.
    pub pang: u64,
    /// Cookies afterwards.
    pub cookies: u64,
}

impl RetailPapelDraw {
    fn encode_body(&self, writer: &mut PacketWriter) -> Result<(), PacketEncodeError> {
        let count = u32::try_from(self.balls.len()).map_err(|_| PacketEncodeError::Limit {
            field: "papel balls",
            actual: self.balls.len(),
            maximum: u32::MAX as usize,
        })?;
        writer.u32_le(0);
        writer.u32_le(self.coupon_inventory_id);
        writer.u32_le(count);
        for ball in &self.balls {
            writer.u32_le(ball.color);
            writer.u32_le(ball.item_type_id);
            writer.u32_le(ball.inventory_id);
            writer.u32_le(ball.quantity);
            writer.u32_le(ball.rarity);
        }
        writer.u64_le(self.pang);
        writer.u64_le(self.cookies);
        Ok(())
    }
}

/// Papel Shuffle result, server opcode `0x021B`: a draw, or a refusal code alone (SuperSS
/// `GAME/channel.cpp:15908-15913`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RetailPapelPlayed {
    /// The balls drawn.
    Drawn(RetailPapelDraw),
    /// Nothing changed.
    Failed(u32),
}

/// Big Papel result, server opcode `0x026C`, laid out as `0x021B` (SuperSS
/// `GAME/channel.cpp:16083-16113`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RetailBigPapelPlayed {
    /// The balls drawn.
    Drawn(RetailPapelDraw),
    /// Nothing changed.
    Failed(u32),
}

impl EncodePacket for RetailPapelPlayed {
    const OPCODE: u16 = 0x021b;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        match self {
            Self::Drawn(draw) => draw.encode_body(writer),
            Self::Failed(status) => {
                writer.u32_le(*status);
                Ok(())
            }
        }
    }
}

impl EncodePacket for RetailBigPapelPlayed {
    const OPCODE: u16 = 0x026c;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        match self {
            Self::Drawn(draw) => draw.encode_body(writer),
            Self::Failed(status) => {
                writer.u32_le(*status);
                Ok(())
            }
        }
    }
}

/// Remaining Papel plays, server opcode `0x00FB`.
///
/// Without a daily limit SuperSS sends `-1` and the flag `-3` (`GAME/channel.cpp:15889-15897`);
/// pangbox's canned Big Papel answer reads the first field as remaining turns
/// (`game/server/conn.go:540-545`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailPapelUnlimited;

impl EncodePacket for RetailPapelUnlimited {
    const OPCODE: u16 = 0x00fb;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(u32::MAX);
        writer.u32_le((-3_i32).cast_unsigned());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(packet: &impl EncodePacket) -> Vec<u8> {
        let mut writer = PacketWriter::default();
        packet
            .encode(&mut writer, &CompatibilityProfile::US_852)
            .expect("encode");
        writer.into_inner()
    }

    #[test]
    fn a_draw_lists_twenty_byte_balls_between_the_header_and_the_balances() {
        let draw = RetailPapelDraw {
            coupon_inventory_id: 9,
            balls: vec![RetailPapelBall {
                color: 2,
                item_type_id: 0x1800_000b,
                inventory_id: 40,
                quantity: 3,
                rarity: 1,
            }],
            pang: 100,
            cookies: 7,
        };
        let body = encode(&RetailPapelPlayed::Drawn(draw.clone()));
        assert_eq!(body.len(), 12 + 20 + 16);
        assert_eq!(&body[4..8], &9_u32.to_le_bytes());
        assert_eq!(&body[8..12], &1_u32.to_le_bytes());
        assert_eq!(&body[16..20], &0x1800_000b_u32.to_le_bytes());
        assert_eq!(&body[32..40], &100_u64.to_le_bytes());
        assert_eq!(encode(&RetailBigPapelPlayed::Drawn(draw)), body);
        assert_eq!(
            encode(&RetailPapelPlayed::Failed(0x0102)),
            0x0102_u32.to_le_bytes()
        );
        assert_eq!(
            encode(&RetailPapelUnlimited),
            [0xff, 0xff, 0xff, 0xff, 0xfd, 0xff, 0xff, 0xff]
        );
    }
}
