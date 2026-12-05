//! U.S. 852 in-match equipment effect activations (issue #25).
//!
//! SuperSS-Dev is the only reference that implements these (`Game Server/GAME/versus_base.cpp`,
//! `VersusBase::requestActive*`). Each validated activation is broadcast to every participant,
//! the sender included (`packet_func::game_broadcast(*this, p, 1)`); a refusal goes to the sender
//! alone. The announcements name the player by account uid (`_session.m_pi.uid`), not by
//! connection id as the shot relays do.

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

fn require_end(reader: &PacketReader<'_>) -> Result<(), PacketDecodeError> {
    if reader.remaining() == 0 {
        Ok(())
    } else {
        Err(reader.invalid("effect activation has trailing bytes"))
    }
}

/// Client `0x015C`, empty: the paws effect of an animal ring or paws part fired
/// (`versus_base.cpp:2787-2808`; K4T `PLAYER_REQUEST_ANIMALHAND_EFFECT` relays it the same way).
pub const RETAIL_PAWS_ACTIVATE: u16 = 0x015C;
/// Client `0x015D`: a ring effect (`versus_base.cpp:2323-2393`).
pub const RETAIL_RING_ACTIVATE: u16 = 0x015D;
/// Client `0x0181`: a two-ring set's terrain effect (`versus_base.cpp:2395-2549`).
pub const RETAIL_RING_SET_ACTIVATE: u16 = 0x0181;
/// Japan-only ring effects (`versus_base.cpp:2551-2740`; `game_server.cpp:490-493`): Paws
/// Rainbow, Power Gauge, Miracle Sign and Paws Ring Set. The U.S. client is not known to send
/// them; they are accepted without a reply.
pub const RETAIL_JP_RING_ACTIVATIONS: [u16; 4] = [0x0196, 0x0197, 0x0198, 0x0199];

/// SuperSS-Dev's refusal codes (`versus_base.cpp:2389`, `:2545`, `:2867`, `:2970`).
pub mod effect_refusal {
    /// `0x0237`: a ring.
    pub const RING: u32 = 0x0033_0000;
    /// `0x0266`: a ring set.
    pub const RING_SET: u32 = 0x0034_0000;
    /// `0x0265`: a glove.
    pub const GLOVE: u32 = 0x0037_0000;
    /// `0x024C`: an earcuff.
    pub const EARCUFF: u32 = 0x0038_0000;
}

/// Client `0x0138`: a wing part's effect fired; one `u32` type id (`versus_base.cpp:2742-2785`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailWingActivate {
    /// The wing's catalog id.
    pub type_id: u32,
}

impl DecodePacket for RetailWingActivate {
    const OPCODE: u16 = 0x0138;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let type_id = reader.u32_le()?;
        require_end(reader)?;
        Ok(Self { type_id })
    }
}

/// Client `0x0180`: a glove (part) or ring (aux part) effect fired; one `u32` type id
/// (`versus_base.cpp:2810-2871`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailGloveActivate {
    /// The glove's catalog id.
    pub type_id: u32,
}

impl DecodePacket for RetailGloveActivate {
    const OPCODE: u16 = 0x0180;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let type_id = reader.u32_le()?;
        require_end(reader)?;
        Ok(Self { type_id })
    }
}

/// Client `0x0171`: an earcuff (part) or dragon mascot turned the wind
/// (`versus_base.cpp:2873-2975`: `typeid:u32, angle:u8, x_point_angle:f32`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RetailEarcuffActivate {
    /// The earcuff's or mascot's catalog id.
    pub type_id: u32,
    /// Which way: back (angel) or front (devil).
    pub angle: u8,
    /// The new wind angle.
    pub x_point_angle: f32,
}

impl DecodePacket for RetailEarcuffActivate {
    const OPCODE: u16 = 0x0171;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let type_id = reader.u32_le()?;
        let angle = reader.u8()?;
        let x_point_angle = reader.f32_le()?;
        require_end(reader)?;
        if !x_point_angle.is_finite() {
            return Err(reader.invalid("earcuff angle is not finite"));
        }
        Ok(Self {
            type_id,
            angle,
            x_point_angle,
        })
    }
}

/// Server `0x0203`: a player's wing fired (`versus_base.cpp:2770-2776`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailWingActivated {
    /// The player's account uid.
    pub uid: u32,
    /// The wing's catalog id.
    pub type_id: u32,
}

impl EncodePacket for RetailWingActivated {
    const OPCODE: u16 = 0x0203;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        writer.u32_le(self.uid);
        writer.u32_le(self.type_id);
        Ok(())
    }
}

/// Server `0x0236`: a player's paws fired (`versus_base.cpp:2798-2802`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailPawsActivated {
    /// The player's account uid.
    pub uid: u32,
}

impl EncodePacket for RetailPawsActivated {
    const OPCODE: u16 = 0x0236;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        writer.u32_le(self.uid);
        Ok(())
    }
}

/// Server `0x0265`: a glove fired (`versus_base.cpp:2850-2858`), or the sender's refusal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetailGloveActivated {
    /// `0:u32, typeid:u32, uid:u32`.
    Activated {
        /// The glove's catalog id.
        type_id: u32,
        /// The player's account uid.
        uid: u32,
    },
    /// Error code alone.
    Refused(u32),
}

impl EncodePacket for RetailGloveActivated {
    const OPCODE: u16 = 0x0265;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        match self {
            Self::Activated { type_id, uid } => {
                writer.u32_le(0);
                writer.u32_le(*type_id);
                writer.u32_le(*uid);
            }
            Self::Refused(code) => writer.u32_le(*code),
        }
        Ok(())
    }
}

/// Server `0x024C`: the wind turned by an earcuff (`versus_base.cpp:2954-2966`), or the sender's
/// refusal.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RetailEarcuffActivated {
    /// `0:u32, typeid:u32, uid:u32, angle:u8, x_point_angle:f32`.
    Activated {
        /// The earcuff's or mascot's catalog id.
        type_id: u32,
        /// The player's account uid.
        uid: u32,
        /// Which way.
        angle: u8,
        /// The new wind angle.
        x_point_angle: f32,
    },
    /// Error code alone.
    Refused(u32),
}

impl EncodePacket for RetailEarcuffActivated {
    const OPCODE: u16 = 0x024C;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        match self {
            Self::Activated {
                type_id,
                uid,
                angle,
                x_point_angle,
            } => {
                writer.u32_le(0);
                writer.u32_le(*type_id);
                writer.u32_le(*uid);
                writer.u8(*angle);
                writer.f32_le(*x_point_angle);
            }
            Self::Refused(code) => writer.u32_le(*code),
        }
        Ok(())
    }
}

/// Client `0x015D`: a worn ring's effect fired (`versus_base.cpp:2323-2393`): `typeid:u32,
/// effect_value:u32, effect:u8`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailRingActivate {
    /// The ring's catalog id.
    pub type_id: u32,
    /// The effect's value; read and not relayed, as in SuperSS.
    pub effect_value: u32,
    /// Which effect.
    pub effect: u8,
}

impl DecodePacket for RetailRingActivate {
    const OPCODE: u16 = RETAIL_RING_ACTIVATE;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let type_id = reader.u32_le()?;
        let effect_value = reader.u32_le()?;
        let effect = reader.u8()?;
        require_end(reader)?;
        Ok(Self {
            type_id,
            effect_value,
            effect,
        })
    }
}

/// Client `0x0181`: a terrain effect from a ring, a two-ring set, a part or a mascot
/// (`versus_base.cpp:2395-2549`): `effect:u32, ring[2]:u32, option:u32`. The two ids are equal
/// when one item fires it alone.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailRingSetActivate {
    /// Which effect (`IFF::Ability::eEFFECT_TYPE`).
    pub effect: u32,
    /// The two items' catalog ids.
    pub rings: [u32; 2],
    /// Effect option, relayed as sent.
    pub option: u32,
}

impl DecodePacket for RetailRingSetActivate {
    const OPCODE: u16 = RETAIL_RING_SET_ACTIVATE;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let effect = reader.u32_le()?;
        let rings = [reader.u32_le()?, reader.u32_le()?];
        let option = reader.u32_le()?;
        require_end(reader)?;
        Ok(Self {
            effect,
            rings,
            option,
        })
    }
}

/// Server `0x0237`: a ring fired (`versus_base.cpp:2370-2378`), or the sender's refusal
/// (`:2385-2391`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetailRingActivated {
    /// `0:u32, uid:u32, typeid:u32, effect:u8`.
    Activated {
        /// The player's account uid.
        uid: u32,
        /// The ring's catalog id.
        type_id: u32,
        /// Which effect.
        effect: u8,
    },
    /// Error code alone.
    Refused(u32),
}

impl EncodePacket for RetailRingActivated {
    const OPCODE: u16 = 0x0237;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        match self {
            Self::Activated {
                uid,
                type_id,
                effect,
            } => {
                writer.u32_le(0);
                writer.u32_le(*uid);
                writer.u32_le(*type_id);
                writer.u8(*effect);
            }
            Self::Refused(code) => writer.u32_le(*code),
        }
        Ok(())
    }
}

/// Server `0x0266`: a terrain effect fired (`versus_base.cpp:2528-2535`), or the sender's
/// refusal (`:2541-2547`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetailRingSetActivated {
    /// `0:u32`, the client's 16-byte body echoed, then `uid:u32`.
    Activated {
        /// Which effect.
        effect: u32,
        /// The two items' catalog ids.
        rings: [u32; 2],
        /// Effect option.
        option: u32,
        /// The player's account uid.
        uid: u32,
    },
    /// Error code alone.
    Refused(u32),
}

impl EncodePacket for RetailRingSetActivated {
    const OPCODE: u16 = 0x0266;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        match self {
            Self::Activated {
                effect,
                rings,
                option,
                uid,
            } => {
                writer.u32_le(0);
                writer.u32_le(*effect);
                writer.u32_le(rings[0]);
                writer.u32_le(rings[1]);
                writer.u32_le(*option);
                writer.u32_le(*uid);
            }
            Self::Refused(code) => writer.u32_le(*code),
        }
        Ok(())
    }
}

/// Client `0x00E5`: a cut-in animation (`versus_base.cpp:2183-2321`): `uid:u32, condition:u32,
/// option:u16, typeid:u32, active:u8`. `typeid` is the player's character when `active` is 1
/// (a cut-in it wears), or the cut-in itself when `active` is 0.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailCutInActivate {
    /// The player's account uid.
    pub uid: u32,
    /// The shot condition that fired it.
    pub condition: u32,
    /// Unused option.
    pub option: u16,
    /// A character or cut-in catalog id.
    pub type_id: u32,
    /// `1` when `type_id` is the character.
    pub active: u8,
}

impl DecodePacket for RetailCutInActivate {
    const OPCODE: u16 = 0x00E5;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let uid = reader.u32_le()?;
        let condition = reader.u32_le()?;
        let option = reader.u16_le()?;
        let type_id = reader.u32_le()?;
        let active = reader.u8()?;
        require_end(reader)?;
        Ok(Self {
            uid,
            condition,
            option,
            type_id,
            active,
        })
    }
}

/// Server `0x018D`: the cut-in to play (`versus_base.cpp:2276-2297`), or the sender's refusal
/// (`:2312-2318`: `0:u8, 1:u16`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RetailCutInActivated {
    /// `1:u8, typeid, sector, condition, img_kind[4], duration` as `u32`, then `sprite[4]` of
    /// 40 bytes.
    Activated {
        /// Cut-in catalog id.
        type_id: u32,
        /// Screen sector.
        sector: u32,
        /// Shot condition.
        condition: u32,
        /// Each layer's animation.
        image_kinds: [u32; 4],
        /// Duration.
        duration: u32,
        /// Each layer's sprite name, NUL-padded.
        sprites: [[u8; 40]; 4],
    },
    /// Refused.
    Refused,
}

impl EncodePacket for RetailCutInActivated {
    const OPCODE: u16 = 0x018D;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        match self {
            Self::Activated {
                type_id,
                sector,
                condition,
                image_kinds,
                duration,
                sprites,
            } => {
                writer.u8(1);
                writer.u32_le(*type_id);
                writer.u32_le(*sector);
                writer.u32_le(*condition);
                for kind in image_kinds {
                    writer.u32_le(*kind);
                }
                writer.u32_le(*duration);
                for sprite in sprites {
                    writer.bytes(sprite);
                }
            }
            Self::Refused => {
                writer.u8(0);
                writer.u16_le(1);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Direction, ServiceKind, encode_packet_payload};

    fn decode<T: DecodePacket>(payload: &[u8]) -> Result<T, PacketDecodeError> {
        let mut reader = PacketReader::new(
            payload,
            Direction::ClientToServer,
            ServiceKind::Game,
            Some(T::OPCODE),
        );
        T::decode(&mut reader, &CompatibilityProfile::US_852)
    }

    #[test]
    fn activations_decode_their_bodies() {
        assert_eq!(
            decode::<RetailWingActivate>(&0x0800_1234_u32.to_le_bytes()).expect("wing"),
            RetailWingActivate {
                type_id: 0x0800_1234
            }
        );
        let mut earcuff = 0x0800_5678_u32.to_le_bytes().to_vec();
        earcuff.push(1);
        earcuff.extend_from_slice(&1.5_f32.to_le_bytes());
        assert_eq!(
            decode::<RetailEarcuffActivate>(&earcuff).expect("earcuff"),
            RetailEarcuffActivate {
                type_id: 0x0800_5678,
                angle: 1,
                x_point_angle: 1.5
            }
        );
        assert!(
            decode::<RetailGloveActivate>(&[0; 5]).is_err(),
            "trailing byte"
        );
    }

    #[test]
    fn announcements_encode_their_bodies() {
        let profile = CompatibilityProfile::US_852;
        let bytes = |payload: zeroize::Zeroizing<Vec<u8>>| payload.to_vec();
        assert_eq!(
            bytes(
                encode_packet_payload(&RetailWingActivated { uid: 7, type_id: 9 }, &profile)
                    .expect("wing")
            ),
            [7_u32.to_le_bytes(), 9_u32.to_le_bytes()].concat()
        );
        let earcuff = bytes(
            encode_packet_payload(
                &RetailEarcuffActivated::Activated {
                    type_id: 9,
                    uid: 7,
                    angle: 1,
                    x_point_angle: 0.5,
                },
                &profile,
            )
            .expect("earcuff"),
        );
        assert_eq!(earcuff.len(), 4 + 4 + 4 + 1 + 4);
        assert_eq!(
            bytes(
                encode_packet_payload(
                    &RetailRingActivated::Refused(effect_refusal::RING),
                    &profile
                )
                .expect("ring")
            ),
            0x0033_0000_u32.to_le_bytes()
        );
        assert_eq!(
            bytes(
                encode_packet_payload(
                    &RetailRingActivated::Activated {
                        uid: 7,
                        type_id: 0x7000_0000,
                        effect: 3,
                    },
                    &profile
                )
                .expect("ring")
            ),
            [
                &0_u32.to_le_bytes()[..],
                &7_u32.to_le_bytes(),
                &0x7000_0000_u32.to_le_bytes(),
                &[3],
            ]
            .concat()
        );
        let ring_set = bytes(
            encode_packet_payload(
                &RetailRingSetActivated::Activated {
                    effect: 2,
                    rings: [0x7000_0000, 0x7000_0001],
                    option: 5,
                    uid: 7,
                },
                &profile,
            )
            .expect("ring set"),
        );
        assert_eq!(ring_set.len(), 4 + 16 + 4);
        assert_eq!(ring_set[20..], 7_u32.to_le_bytes());
    }

    #[test]
    fn ring_activations_decode_their_bodies() {
        let mut ring = 0x7000_0000_u32.to_le_bytes().to_vec();
        ring.extend_from_slice(&120_u32.to_le_bytes());
        ring.push(4);
        assert_eq!(
            decode::<RetailRingActivate>(&ring).expect("ring"),
            RetailRingActivate {
                type_id: 0x7000_0000,
                effect_value: 120,
                effect: 4
            }
        );
        let set: Vec<u8> = [2_u32, 0x7000_0000, 0x7000_0001, 5]
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect();
        assert_eq!(
            decode::<RetailRingSetActivate>(&set).expect("ring set"),
            RetailRingSetActivate {
                effect: 2,
                rings: [0x7000_0000, 0x7000_0001],
                option: 5
            }
        );
        assert!(
            decode::<RetailRingSetActivate>(&set[..12]).is_err(),
            "short body"
        );
    }

    #[test]
    fn a_cut_in_reads_fifteen_bytes_and_answers_its_layers() {
        let mut body = 7_u32.to_le_bytes().to_vec();
        body.extend_from_slice(&1_u32.to_le_bytes());
        body.extend_from_slice(&0_u16.to_le_bytes());
        body.extend_from_slice(&0x3940_0000_u32.to_le_bytes());
        body.push(0);
        assert_eq!(
            decode::<RetailCutInActivate>(&body).expect("cut-in"),
            RetailCutInActivate {
                uid: 7,
                condition: 1,
                option: 0,
                type_id: 0x3940_0000,
                active: 0
            }
        );
        let reply = encode_packet_payload(
            &RetailCutInActivated::Activated {
                type_id: 0x3940_0000,
                sector: 1,
                condition: 1,
                image_kinds: [0; 4],
                duration: 6,
                sprites: [[0; 40]; 4],
            },
            &CompatibilityProfile::US_852,
        )
        .expect("reply");
        assert_eq!(reply.len(), 1 + 4 * 8 + 4 * 40);
        let refused = encode_packet_payload(
            &RetailCutInActivated::Refused,
            &CompatibilityProfile::US_852,
        )
        .expect("refusal");
        assert_eq!(refused.to_vec(), vec![0, 1, 0]);
    }
}
