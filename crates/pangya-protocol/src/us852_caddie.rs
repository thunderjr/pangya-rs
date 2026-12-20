//! Reference-derived U.S. 852 caddie lifecycle packets (issue #19).
//!
//! PacketDoc documents neither request; the layouts are SuperSS-Dev's
//! (`Game Server/GAME/channel.cpp:5675-5830`): client `0x0039` pays a caddie's monthly fee and
//! is answered by `0x0093`; client `0x006B` sets the "tell me before the holiday" flag and has no
//! reply. K4T names `0x006B` `PLAYER_REQUEST_CADDIE_RENEW`
//! (`Src/Py_Game/Py_Game/Defines/PangyaEnums.cs:746`).
//!
//! Cadie's Magic Box is PacketDoc's (`client/0158.ksy`, `server/022f.ksy`) with SuperSS-Dev's
//! field meanings (`channel.cpp:6960-7240`).

use crate::{
    CompatibilityProfile, DecodePacket, EncodePacket, PacketDecodeError, PacketEncodeError,
    PacketReader, PacketWriter,
};

fn check_decode_profile(
    profile: &CompatibilityProfile,
    reader: &PacketReader<'_>,
) -> Result<(), PacketDecodeError> {
    profile
        .require_us852()
        .map_err(|error| reader.invalid(error.to_string()))
}

/// Client `0x0039`: pay a caddie's monthly fee so it returns from (or never takes) its holiday.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailCaddieHolidayPay {
    /// Caddie inventory id.
    pub caddie_id: u32,
}

impl DecodePacket for RetailCaddieHolidayPay {
    const OPCODE: u16 = 0x0039;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let caddie_id = reader.u32_le()?;
        if reader.remaining() != 0 {
            return Err(reader.invalid("caddie holiday payment has trailing bytes"));
        }
        Ok(Self { caddie_id })
    }
}

/// Client `0x006B`: turn the caddie's holiday notice on or off.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailCaddieHolidayNotice {
    /// Caddie inventory id.
    pub caddie_id: u32,
    /// Notice wanted.
    pub notice: bool,
}

impl DecodePacket for RetailCaddieHolidayNotice {
    const OPCODE: u16 = 0x006B;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let caddie_id = reader.u32_le()?;
        let notice = reader.u8()? != 0;
        if reader.remaining() != 0 {
            return Err(reader.invalid("caddie holiday notice has trailing bytes"));
        }
        Ok(Self { caddie_id, notice })
    }
}

/// Server `0x0093`, the fee payment result: `2:u8, caddie id:u32, pang:u64` when paid, `1:u8`
/// when refused (`channel.cpp:5761-5776`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetailCaddieHolidayPaid {
    /// Paid; the caddie is employed for another thirty days.
    Paid {
        /// Caddie inventory id.
        caddie_id: u32,
        /// Pang balance after the fee.
        pang: u64,
    },
    /// Nothing changed.
    Refused,
}

impl EncodePacket for RetailCaddieHolidayPaid {
    const OPCODE: u16 = 0x0093;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        match self {
            Self::Paid { caddie_id, pang } => {
                writer.u8(2);
                writer.u32_le(*caddie_id);
                writer.u64_le(*pang);
            }
            Self::Refused => writer.u8(1),
        }
        Ok(())
    }
}

/// Most ingredients a Magic Box recipe takes (`channel.cpp:6984-6986`).
pub const MAX_RETAIL_MAGIC_BOX_INGREDIENTS: usize = 4;

/// One Magic Box ingredient the client names.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailMagicBoxIngredient {
    /// Catalog id.
    pub type_id: u32,
    /// Inventory id.
    pub inventory_id: u32,
}

/// Client `0x0158`: run a Cadie's Magic Box recipe `exchanges` times.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailMagicBoxExchange {
    /// Zero-based recipe index.
    pub recipe: u16,
    /// Times to run it.
    pub exchanges: u32,
    /// Ingredients in recipe slot order.
    pub ingredients: Vec<RetailMagicBoxIngredient>,
}

impl DecodePacket for RetailMagicBoxExchange {
    const OPCODE: u16 = 0x0158;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let recipe = reader.u16_le()?;
        let exchanges = reader.u32_le()?;
        let count = usize::from(reader.u8()?);
        if count > MAX_RETAIL_MAGIC_BOX_INGREDIENTS {
            return Err(reader.invalid("too many magic box ingredients"));
        }
        let ingredients = (0..count)
            .map(|_| {
                Ok(RetailMagicBoxIngredient {
                    type_id: reader.u32_le()?,
                    inventory_id: reader.u32_le()?,
                })
            })
            .collect::<Result<Vec<_>, PacketDecodeError>>()?;
        if reader.remaining() != 0 {
            return Err(reader.invalid("magic box request has trailing bytes"));
        }
        Ok(Self {
            recipe,
            exchanges,
            ingredients,
        })
    }
}

/// SuperSS-Dev's Magic Box refusal for a failure outside its channel checks, sent whole
/// (`channel.cpp:7255`).
pub const RETAIL_MAGIC_BOX_FAILED: u32 = 5_200_450;

// SuperSS-Dev's Magic Box refusals from its channel checks. Each is raised as
// `STDA_MAKE_ERROR(CHANNEL, n, 0x52004xx)` and sent as `STDA_SYSTEM_ERROR_DECODE`, which keeps
// the low 16 bits (`Projeto IOCP/UTIL/exception.h:17-19`; `channel.cpp:7253-7255`).
/// More than four ingredients (`channel.cpp:6993-6995`).
pub const RETAIL_MAGIC_BOX_TOO_MANY: u32 = 23_107;
/// No such recipe (`channel.cpp:7004-7006`).
pub const RETAIL_MAGIC_BOX_NO_RECIPE: u32 = 23_108;
/// The recipe is inactive (`channel.cpp:7013-7015`).
pub const RETAIL_MAGIC_BOX_INACTIVE: u32 = 23_109;
/// An ingredient is not the recipe's (`channel.cpp:7017-7020`).
pub const RETAIL_MAGIC_BOX_WRONG_INGREDIENT: u32 = 23_110;
/// The player is below the recipe's level (`channel.cpp:7022-7024`).
pub const RETAIL_MAGIC_BOX_LEVEL: u32 = 23_111;
/// Outside the recipe's date window (`channel.cpp:7026-7028`).
pub const RETAIL_MAGIC_BOX_OUT_OF_DATE: u32 = 23_112;
/// The random box has nothing to draw (`channel.cpp:7087-7088`).
pub const RETAIL_MAGIC_BOX_EMPTY_BOX: u32 = 23_113;
/// An ingredient is missing, short, or cannot be given up (`channel.cpp:7038-7040`).
pub const RETAIL_MAGIC_BOX_INGREDIENTS: u32 = 23_114;
/// The result cannot stack and is already owned (`channel.cpp:7030-7032`).
pub const RETAIL_MAGIC_BOX_ALREADY_OWNED: u32 = 23_115;
/// The result could not be added (`channel.cpp:7181-7183`).
pub const RETAIL_MAGIC_BOX_ADD_FAILED: u32 = 23_117;
/// The drawn item is not in the client tables (`channel.cpp:7116-7117`).
pub const RETAIL_MAGIC_BOX_UNKNOWN_RESULT: u32 = 23_120;
/// A set result opens to nothing (`channel.cpp:7169-7170`).
pub const RETAIL_MAGIC_BOX_EMPTY_SET: u32 = 98;

/// Server `0x022F`, the Magic Box result. Success is `0:u32, recipe:u32, 1:u32, typeid, id,
/// quantity added, quantity after, flag:u32`; a refusal is the error code alone
/// (`channel.cpp:7212-7237`; PacketDoc `server/022f.ksy`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetailMagicBoxResult {
    /// The item granted.
    Exchanged {
        /// Zero-based recipe index, as the client sent it.
        recipe: u16,
        /// Granted catalog id.
        type_id: u32,
        /// Granted inventory id.
        inventory_id: u32,
        /// Quantity added.
        quantity: u32,
        /// Quantity of that row afterwards, or a timed item's end as Unix seconds.
        quantity_after: u32,
        /// The item's `flag_time`: `2` for a timed item (`channel.cpp:7226-7238`).
        flag_time: u32,
    },
    /// Nothing changed.
    Refused(u32),
}

impl EncodePacket for RetailMagicBoxResult {
    const OPCODE: u16 = 0x022F;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        match self {
            Self::Exchanged {
                recipe,
                type_id,
                inventory_id,
                quantity,
                quantity_after,
                flag_time,
            } => {
                writer.u32_le(0);
                writer.u32_le(u32::from(*recipe));
                writer.u32_le(1);
                writer.u32_le(*type_id);
                writer.u32_le(*inventory_id);
                writer.u32_le(*quantity);
                writer.u32_le(*quantity_after);
                writer.u32_le(*flag_time);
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

    fn reader(payload: &[u8], opcode: u16) -> PacketReader<'_> {
        PacketReader::new(
            payload,
            Direction::ClientToServer,
            ServiceKind::Game,
            Some(opcode),
        )
    }

    #[test]
    fn holiday_payment_reads_the_caddie_id() {
        let request = RetailCaddieHolidayPay::decode(
            &mut reader(&7_u32.to_le_bytes(), 0x0039),
            &CompatibilityProfile::US_852,
        )
        .expect("decodes");
        assert_eq!(request.caddie_id, 7);
    }

    #[test]
    fn holiday_notice_reads_the_id_and_flag() {
        let request = RetailCaddieHolidayNotice::decode(
            &mut reader(&[9, 0, 0, 0, 1], 0x006B),
            &CompatibilityProfile::US_852,
        )
        .expect("decodes");
        assert_eq!((request.caddie_id, request.notice), (9, true));
        assert!(
            RetailCaddieHolidayNotice::decode(
                &mut reader(&[9, 0, 0, 0], 0x006B),
                &CompatibilityProfile::US_852
            )
            .is_err()
        );
    }

    #[test]
    fn payment_result_matches_the_reference_layout() {
        let paid = encode_packet_payload(
            &RetailCaddieHolidayPaid::Paid {
                caddie_id: 7,
                pang: 1000,
            },
            &CompatibilityProfile::US_852,
        )
        .expect("encodes")
        .to_vec();
        let mut expected = vec![2, 7, 0, 0, 0];
        expected.extend_from_slice(&1000_u64.to_le_bytes());
        assert_eq!(paid, expected);
        let refused = encode_packet_payload(
            &RetailCaddieHolidayPaid::Refused,
            &CompatibilityProfile::US_852,
        )
        .expect("encodes")
        .to_vec();
        assert_eq!(refused, vec![1]);
    }

    #[test]
    fn magic_box_request_reads_recipe_count_and_ingredients() {
        let mut payload = vec![4, 0, 2, 0, 0, 0, 2];
        for value in [0x1800_000e_u32, 11, 0x1800_0000, 12] {
            payload.extend_from_slice(&value.to_le_bytes());
        }
        let request = RetailMagicBoxExchange::decode(
            &mut reader(&payload, 0x0158),
            &CompatibilityProfile::US_852,
        )
        .expect("decodes");
        assert_eq!((request.recipe, request.exchanges), (4, 2));
        assert_eq!(
            request.ingredients,
            vec![
                RetailMagicBoxIngredient {
                    type_id: 0x1800_000e,
                    inventory_id: 11
                },
                RetailMagicBoxIngredient {
                    type_id: 0x1800_0000,
                    inventory_id: 12
                },
            ]
        );
        let mut five = vec![0, 0, 1, 0, 0, 0, 5];
        five.extend_from_slice(&[0; 40]);
        assert!(
            RetailMagicBoxExchange::decode(
                &mut reader(&five, 0x0158),
                &CompatibilityProfile::US_852
            )
            .is_err()
        );
    }

    #[test]
    fn magic_box_result_matches_the_documented_layout() {
        let body = encode_packet_payload(
            &RetailMagicBoxResult::Exchanged {
                flag_time: 0,
                recipe: 4,
                type_id: 0x0800_0832,
                inventory_id: 99,
                quantity: 1,
                quantity_after: 1,
            },
            &CompatibilityProfile::US_852,
        )
        .expect("encodes")
        .to_vec();
        let words: Vec<u8> = [0_u32, 4, 1, 0x0800_0832, 99, 1, 1, 0]
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect();
        assert_eq!(body, words);
        let refused = encode_packet_payload(
            &RetailMagicBoxResult::Refused(RETAIL_MAGIC_BOX_FAILED),
            &CompatibilityProfile::US_852,
        )
        .expect("encodes")
        .to_vec();
        assert_eq!(refused, RETAIL_MAGIC_BOX_FAILED.to_le_bytes().to_vec());
    }
}
