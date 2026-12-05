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
/// Client `0x00E5`: a cut-in animation (`versus_base.cpp:2183-2321`). Not answered yet: the
/// reply needs `CutinInfomation.iff`, which the catalog does not parse.
pub const RETAIL_CUT_IN_ACTIVATE: u16 = 0x00E5;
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

/// Server `0x0237`: a ring's refusal (`versus_base.cpp:2385-2391`). Rings are aux parts, which
/// this server neither sells nor equips, so no ring activation can be valid yet.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailRingRefused;

impl EncodePacket for RetailRingRefused {
    const OPCODE: u16 = 0x0237;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        writer.u32_le(effect_refusal::RING);
        Ok(())
    }
}

/// Server `0x0266`: a ring set's refusal (`versus_base.cpp:2541-2547`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailRingSetRefused;

impl EncodePacket for RetailRingSetRefused {
    const OPCODE: u16 = 0x0266;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        writer.u32_le(effect_refusal::RING_SET);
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
            bytes(encode_packet_payload(&RetailRingRefused, &profile).expect("ring")),
            0x0033_0000_u32.to_le_bytes()
        );
    }
}
