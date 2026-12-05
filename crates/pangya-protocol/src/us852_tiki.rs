//! U.S. 852 legacy Tiki shop (issue #20): the point shop the client opens with `0x0126`.
//!
//! SuperSS-Dev is the only implementation (`Game Server/GAME/channel.cpp:14899-15340`, "Tiki Shop
//! antigo"). Each reply starts with a `u32` status, zero on success.

use crate::{
    CompatibilityProfile, DecodePacket, EncodePacket, PacketDecodeError, PacketEncodeError,
    PacketReader, PacketWriter,
};

/// Client `0x0126`, empty: open the legacy Tiki shop (`channel.cpp:14899`).
pub const RETAIL_LEGACY_TIKI_OPEN: u16 = 0x0126;
/// Client `0x0127`, empty: ask for the Tiki point balance (`channel.cpp:14941`).
pub const RETAIL_LEGACY_TIKI_POINTS: u16 = 0x0127;
/// Most lines one trade may carry; the count is one byte on the wire.
pub const MAX_LEGACY_TIKI_LINES: usize = 32;
/// SuperSS-Dev's default refusal status for every legacy Tiki reply (`channel.cpp:14934`).
pub const LEGACY_TIKI_REFUSED: u32 = 1;

fn lines<T>(
    reader: &mut PacketReader<'_>,
    mut line: impl FnMut(&mut PacketReader<'_>) -> Result<T, PacketDecodeError>,
) -> Result<Vec<T>, PacketDecodeError> {
    let count = usize::from(reader.u8()?);
    if count == 0 || count > MAX_LEGACY_TIKI_LINES {
        return Err(reader.invalid("legacy Tiki trade line count out of range"));
    }
    let lines = (0..count)
        .map(|_| line(reader))
        .collect::<Result<Vec<_>, _>>()?;
    if reader.remaining() != 0 {
        return Err(reader.invalid("legacy Tiki trade has trailing bytes"));
    }
    Ok(lines)
}

/// One line of a `0x0128` hand-in: `typeid:u32, id:i32, qntd:i32, value_tp:u32`
/// (`channel.cpp:14990-14996`). `value_tp` is the client's claim and is ignored.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailTikiHandInLine {
    /// Catalog id.
    pub type_id: u32,
    /// Inventory id.
    pub item_id: u32,
    /// Lots handed in.
    pub lots: u32,
    /// The client's Tiki point figure.
    pub claimed_points: u32,
}

/// Client `0x0128`: hand items in for Tiki points.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailTikiHandIn {
    /// Lines.
    pub lines: Vec<RetailTikiHandInLine>,
}

impl DecodePacket for RetailTikiHandIn {
    const OPCODE: u16 = 0x0128;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        profile
            .require_us852()
            .map_err(|error| reader.invalid(error.to_string()))?;
        let lines = lines(reader, |reader| {
            Ok(RetailTikiHandInLine {
                type_id: reader.u32_le()?,
                item_id: reader.u32_le()?,
                lots: reader.u32_le()?,
                claimed_points: reader.u32_le()?,
            })
        })?;
        Ok(Self { lines })
    }
}

/// One line of a `0x0129` purchase: `typeid:u32, qntd:i32, tp:u32` (`channel.cpp:15172-15178`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailTikiBuyLine {
    /// Catalog id of the `PointShop.iff` offer.
    pub type_id: u32,
    /// Lots bought.
    pub lots: u32,
    /// The client's Tiki point figure.
    pub claimed_points: u32,
}

/// Client `0x0129`: spend Tiki points on `PointShop.iff` offers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailTikiBuy {
    /// Lines.
    pub lines: Vec<RetailTikiBuyLine>,
}

impl DecodePacket for RetailTikiBuy {
    const OPCODE: u16 = 0x0129;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        profile
            .require_us852()
            .map_err(|error| reader.invalid(error.to_string()))?;
        let lines = lines(reader, |reader| {
            Ok(RetailTikiBuyLine {
                type_id: reader.u32_le()?,
                lots: reader.u32_le()?,
                claimed_points: reader.u32_le()?,
            })
        })?;
        Ok(Self { lines })
    }
}

macro_rules! tiki_reply {
    ($(#[$doc:meta])* $name:ident, $opcode:expr, $with_points:expr) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub struct $name {
            /// Zero, or the refusal status.
            pub status: u32,
            /// The Tiki point balance; not sent with a refusal.
            pub points: u32,
        }

        impl EncodePacket for $name {
            const OPCODE: u16 = $opcode;

            fn encode(
                &self,
                writer: &mut PacketWriter,
                profile: &CompatibilityProfile,
            ) -> Result<(), PacketEncodeError> {
                profile.require_us852()?;
                writer.u32_le(self.status);
                if $with_points && self.status == 0 {
                    writer.u32_le(self.points);
                }
                Ok(())
            }
        }
    };
}

tiki_reply!(
    /// Server `0x01E7`: the legacy Tiki shop opened (`channel.cpp:14920-14924`).
    RetailLegacyTikiOpened,
    0x01E7,
    false
);
tiki_reply!(
    /// Server `0x01E8`: the Tiki point balance (`channel.cpp:14962-14967`).
    RetailLegacyTikiPoints,
    0x01E8,
    true
);
tiki_reply!(
    /// Server `0x01E9`: items handed in, with the new balance (`channel.cpp:15140-15145`).
    RetailLegacyTikiHandedIn,
    0x01E9,
    true
);
tiki_reply!(
    /// Server `0x01EA`: points spent, with the new balance (`channel.cpp:15327-15332`).
    RetailLegacyTikiBought,
    0x01EA,
    true
);

/// SuperSS-Dev's default `0x0274` refusal (`channel.cpp:8777`).
pub const TIKI_RECYCLE_REFUSED: u32 = 0x0520_0900;

/// One row of a `0x018D` recycle: `typeid:u32, id:i32, qntd:u32` (`channel.cpp:8534-8540`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailTikiRecycleLine {
    /// Catalog id.
    pub type_id: u32,
    /// Inventory id.
    pub item_id: u32,
    /// Units recycled.
    pub quantity: u32,
}

/// Client `0x018D`: recycle items at the Tiki shop for mileage (`channel.cpp:8527`): a `u32`
/// count, then the rows.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailTikiRecycle {
    /// Rows.
    pub lines: Vec<RetailTikiRecycleLine>,
}

impl DecodePacket for RetailTikiRecycle {
    const OPCODE: u16 = 0x018D;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        profile
            .require_us852()
            .map_err(|error| reader.invalid(error.to_string()))?;
        let count = usize::try_from(reader.u32_le()?).unwrap_or(usize::MAX);
        if count == 0 || count > MAX_LEGACY_TIKI_LINES {
            return Err(reader.invalid("Tiki recycle line count out of range"));
        }
        let lines = (0..count)
            .map(|_| {
                Ok(RetailTikiRecycleLine {
                    type_id: reader.u32_le()?,
                    item_id: reader.u32_le()?,
                    quantity: reader.u32_le()?,
                })
            })
            .collect::<Result<Vec<_>, PacketDecodeError>>()?;
        if reader.remaining() != 0 {
            return Err(reader.invalid("Tiki recycle has trailing bytes"));
        }
        Ok(Self { lines })
    }
}

/// Server `0x0274`: the mileage a recycle earned and its bonus (`channel.cpp:8762-8768`), or the
/// refusal code alone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetailTikiRecycled {
    /// `0:u32, mileage:u32, bonus:u32`.
    Recycled {
        /// Mileage from the items.
        mileage: u32,
        /// Bonus mileage.
        bonus: u32,
    },
    /// Refusal code.
    Refused(u32),
}

impl EncodePacket for RetailTikiRecycled {
    const OPCODE: u16 = 0x0274;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        match self {
            Self::Recycled { mileage, bonus } => {
                writer.u32_le(0);
                writer.u32_le(*mileage);
                writer.u32_le(*bonus);
            }
            Self::Refused(code) => writer.u32_le(*code),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Direction, ServiceKind, encode_packet_payload};

    #[test]
    fn trades_decode_their_lines() {
        let mut body = vec![1];
        for value in [0x0800_0800_u32, 9, 2, 2] {
            body.extend_from_slice(&value.to_le_bytes());
        }
        let mut reader = PacketReader::new(
            &body,
            Direction::ClientToServer,
            ServiceKind::Game,
            Some(0x0128),
        );
        assert_eq!(
            RetailTikiHandIn::decode(&mut reader, &CompatibilityProfile::US_852)
                .expect("hand-in")
                .lines,
            vec![RetailTikiHandInLine {
                type_id: 0x0800_0800,
                item_id: 9,
                lots: 2,
                claimed_points: 2
            }]
        );
        let mut reader = PacketReader::new(
            &[0],
            Direction::ClientToServer,
            ServiceKind::Game,
            Some(0x0129),
        );
        assert!(RetailTikiBuy::decode(&mut reader, &CompatibilityProfile::US_852).is_err());
    }

    #[test]
    fn replies_carry_the_balance_only_on_success() {
        let profile = CompatibilityProfile::US_852;
        let ok = encode_packet_payload(
            &RetailLegacyTikiBought {
                status: 0,
                points: 7,
            },
            &profile,
        )
        .expect("ok");
        assert_eq!(
            ok.to_vec(),
            [0_u32.to_le_bytes(), 7_u32.to_le_bytes()].concat()
        );
        let refused = encode_packet_payload(
            &RetailLegacyTikiBought {
                status: LEGACY_TIKI_REFUSED,
                points: 7,
            },
            &profile,
        )
        .expect("refused");
        assert_eq!(refused.to_vec(), 1_u32.to_le_bytes());
    }
}
