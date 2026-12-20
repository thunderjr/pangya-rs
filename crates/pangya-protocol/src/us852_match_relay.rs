//! U.S. 852 in-match player actions and the announcements relayed to every match participant.
//!
//! Each client frame is decoded to the exact PacketDoc body before it is relayed; nothing is
//! forwarded opaque. Every reference sends the announcement to all participants, the sender
//! included: pangbox `Room.broadcast` (`pangbox--server/game/room/room.go:112-121`, used by the
//! handlers at `:580-605`) and SuperSS `packet_func::game_broadcast(*this, p, 1)`
//! (`Game Server/GAME/versus_base.cpp:1759-1975`).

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

fn check_encode_profile(profile: &CompatibilityProfile) -> Result<(), PacketEncodeError> {
    profile.require_us852().map_err(Into::into)
}

fn require_end(reader: &PacketReader<'_>) -> Result<(), PacketDecodeError> {
    if reader.remaining() == 0 {
        Ok(())
    } else {
        Err(reader.invalid("in-match action has trailing bytes"))
    }
}

/// Client aim rotation, opcode `0x0013`.
///
/// # Provenance
///
/// One `f4`: `pangbox--packetdoc/src/packets/gameservice/client/0013.ksy:22-25`; relayed as
/// [`crate::RetailAimRotate`] (`0x0056`). SuperSS `VersusBase::requestChangeMira`
/// (`versus_base.cpp:1759-1789`) reads one float and broadcasts it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RetailAimRotateRequest {
    /// New bearing, increasing counter-clockwise.
    pub rotation: f32,
}

impl DecodePacket for RetailAimRotateRequest {
    const OPCODE: u16 = 0x0013;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let rotation = reader.f32_le()?;
        require_end(reader)?;
        if !rotation.is_finite() {
            return Err(reader.invalid("aim rotation is not finite"));
        }
        Ok(Self { rotation })
    }
}

/// Client power-meter input, opcode `0x0014`.
///
/// # Provenance
///
/// `u1` sequence then `f4` meter value: `pangbox--packetdoc/src/packets/gameservice/client/0014.ksy:12-41`.
/// PacketDoc states "There is no response"; pangbox leaves it unhandled
/// (`game/server/conn.go:315-316`). The issue #1 U.S. 852 capture shows five-byte bodies with
/// sequences `1, 2, 3` (`0` on an aborted meter) and the client proceeding with no reply. SuperSS
/// records it as bar state (`versus_base.cpp:1791-1858`). It is therefore validated and consumed,
/// never relayed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RetailShotMeterInput {
    /// `0` cancelled, `1` started, `2` strength set, `3` accuracy set.
    pub sequence: u8,
    /// Meter position.
    pub value: f32,
}

impl DecodePacket for RetailShotMeterInput {
    const OPCODE: u16 = 0x0014;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let sequence = reader.u8()?;
        let value = reader.f32_le()?;
        require_end(reader)?;
        if sequence > 3 || !value.is_finite() {
            return Err(reader.invalid("meter input outside the documented enum"));
        }
        Ok(Self { sequence, value })
    }
}

/// Client power-shot selection, opcode `0x0015`.
///
/// # Provenance
///
/// One `u1` in `0..=2`: `pangbox--packetdoc/src/packets/gameservice/client/0015.ksy:21-31`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailShotPowerRequest {
    /// `0` normal, `1` power, `2` double power.
    pub level: u8,
}

impl DecodePacket for RetailShotPowerRequest {
    const OPCODE: u16 = 0x0015;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let level = reader.u8()?;
        require_end(reader)?;
        if level > 2 {
            return Err(reader.invalid("power level outside the documented enum"));
        }
        Ok(Self { level })
    }
}

/// Power-shot announcement, server opcode `0x0058`.
///
/// # Provenance
///
/// `u4` connection id, `u1` level: `pangbox--packetdoc/src/packets/gameservice/server/0058.ksy:19-25`,
/// pangbox `ServerRoomShotPowerAnnounce` (`game/packet/server.go:552-556`), SuperSS
/// `requestActivePowerShot` (`versus_base.cpp:1860-1885`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailShotPowerAnnounce {
    /// Who selected the level.
    pub connection_id: u32,
    /// `0` normal, `1` power, `2` double power.
    pub level: u8,
}

impl EncodePacket for RetailShotPowerAnnounce {
    const OPCODE: u16 = 0x0058;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.connection_id);
        writer.u8(self.level);
        Ok(())
    }
}

/// Highest club index: the putter (`0x0d`).
pub const RETAIL_MAX_CLUB_INDEX: u8 = 0x0d;

/// Client club change, opcode `0x0016`.
///
/// # Provenance
///
/// One `u1` club enum `0x00..=0x0d`: `pangbox--packetdoc/src/packets/gameservice/client/0016.ksy:21-42`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailClubChangeRequest {
    /// New active club.
    pub club: u8,
}

impl DecodePacket for RetailClubChangeRequest {
    const OPCODE: u16 = 0x0016;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let club = reader.u8()?;
        require_end(reader)?;
        if club > RETAIL_MAX_CLUB_INDEX {
            return Err(reader.invalid("club outside the documented enum"));
        }
        Ok(Self { club })
    }
}

/// Club change announcement, server opcode `0x0059`.
///
/// # Provenance
///
/// `u4` connection id, `u1` club: `pangbox--packetdoc/src/packets/gameservice/server/0059.ksy:19-43`,
/// pangbox `ServerRoomClubChangeAnnounce` (`game/packet/server.go:558-562`), SuperSS
/// `requestChangeClub` (`versus_base.cpp:1887-1912`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailClubChangeAnnounce {
    /// Who changed club.
    pub connection_id: u32,
    /// New active club.
    pub club: u8,
}

impl EncodePacket for RetailClubChangeAnnounce {
    const OPCODE: u16 = 0x0059;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.connection_id);
        writer.u8(self.club);
        Ok(())
    }
}

/// Client in-match consumable use, opcode `0x0017`.
///
/// # Provenance
///
/// One `u4` `Item.iff` type id: `pangbox--packetdoc/src/packets/gameservice/client/0017.ksy:21-24`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailItemUseRequest {
    /// Consumable type id.
    pub item_type_id: u32,
}

impl DecodePacket for RetailItemUseRequest {
    const OPCODE: u16 = 0x0017;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let item_type_id = reader.u32_le()?;
        require_end(reader)?;
        if item_type_id == 0 {
            return Err(reader.invalid("item use names no item"));
        }
        Ok(Self { item_type_id })
    }
}

/// Consumable use announcement, server opcode `0x005a`.
///
/// # Provenance
///
/// `u4` item id, `u4` unknown, `u4` connection id:
/// `pangbox--packetdoc/src/packets/gameservice/server/005a.ksy:19-27` and pangbox
/// `ServerRoomItemUseAnnounce` (`game/packet/server.go:564-569`). SuperSS fills the middle word
/// with a per-use random value it names the item's failure seed
/// (`versus_base.cpp:1966-1972`); pangbox leaves it zero.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailItemUseAnnounce {
    /// Consumable type id.
    pub item_type_id: u32,
    /// SuperSS's failure seed.
    pub seed: u32,
    /// Who used the item.
    pub connection_id: u32,
}

impl EncodePacket for RetailItemUseAnnounce {
    const OPCODE: u16 = 0x005a;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.item_type_id);
        writer.u32_le(self.seed);
        writer.u32_le(self.connection_id);
        Ok(())
    }
}

/// Client pause toggle, opcode `0x0030`.
///
/// # Provenance
///
/// PacketDoc has no definition. One `u8`, `1` pause and `0` resume: SuperSS
/// `VersusBase::requestUnOrPause` (`versus_base.cpp:3064-3130`) and hsreina
/// `TGame.HandlePlayerPauseGame` (`hsreina--pangya-server/src/Server/Game/Game.pas:1355-1375`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailPauseRequest {
    /// `true` to pause, `false` to resume.
    pub pause: bool,
}

impl DecodePacket for RetailPauseRequest {
    const OPCODE: u16 = 0x0030;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let value = reader.u8()?;
        require_end(reader)?;
        match value {
            0 => Ok(Self { pause: false }),
            1 => Ok(Self { pause: true }),
            _ => Err(reader.invalid("pause flag outside 0/1")),
        }
    }
}

/// Pause announcement, server opcode `0x008b`.
///
/// # Provenance
///
/// `u4` connection id, `u1` flag: SuperSS (`versus_base.cpp:3085-3089`, `:3111-3115`) and hsreina
/// (`Game.pas:1366-1371`) agree.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailPauseAnnounce {
    /// Who paused or resumed.
    pub connection_id: u32,
    /// `true` paused, `false` resumed.
    pub pause: bool,
}

impl EncodePacket for RetailPauseAnnounce {
    const OPCODE: u16 = 0x008b;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.connection_id);
        writer.u8(u8::from(self.pause));
        Ok(())
    }
}

/// Client comet relief ("drop ball"), opcode `0x0019`: where the ball is placed, three `f4`.
///
/// # Provenance
///
/// `pangbox--packetdoc/src/packets/gameservice/client/0019.ksy:12-27`; SuperSS
/// `VersusBase::requestMoveBall` reads the same three floats (`Game Server/GAME/versus_base.cpp:
/// 2007-2035`), as do pangbox (`game/packet/client.go:254-257`) and K4T (`Data/Point3D.cs:9-11`).
/// No reference checks or spends an item for it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RetailCometReliefRequest {
    /// Where the ball goes.
    pub position: [f32; 3],
}

impl DecodePacket for RetailCometReliefRequest {
    const OPCODE: u16 = 0x0019;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let position = [reader.f32_le()?, reader.f32_le()?, reader.f32_le()?];
        require_end(reader)?;
        if !position.iter().all(|axis| axis.is_finite()) {
            return Err(reader.invalid("comet relief position is not finite"));
        }
        Ok(Self { position })
    }
}

/// Comet relief announcement, server opcode `0x0060`: the three coordinates and nothing else.
///
/// # Provenance
///
/// PacketDoc `server/0060.ksy:12-24` (three `f4`); SuperSS writes exactly those to everyone in a
/// versus game (`versus_base.cpp:2028-2033`) and K4T the same (`GameTools/PacketCreator.cs:
/// 586-597`). pangbox alone puts a connection id first (`game/packet/server.go:585-589`); the
/// two references that implement the whole versus flow agree on twelve bytes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RetailCometReliefAnnounce {
    /// Where the ball goes.
    pub position: [f32; 3],
}

impl EncodePacket for RetailCometReliefAnnounce {
    const OPCODE: u16 = 0x0060;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        for axis in self.position {
            writer.f32_le(axis);
        }
        Ok(())
    }
}

/// Most arrows one `0x0042` may carry; the count is a `u8`.
const MAX_SHOT_ARROWS: usize = u8::MAX as usize;

/// Client aiming-arrow sequence, opcode `0x0042`: `u8` count (at least one), then that many `u32`
/// arrow bit sets (bit 0 up, 1 down, 2 left, 3 right, 4 power spin or curve).
///
/// # Provenance
///
/// SuperSS `requestInitShotArrowSeq` (`Game Server/GAME/versus_base.cpp:1557-1588`,
/// `tourney_base.cpp:439-470`) reads this, logs it and answers nothing; pangbox leaves it a TODO
/// (`game/packet/client.go:367-370`, `game/server/conn.go:317-318`) and PacketDoc has no file. No
/// reference relays it, so it is validated and consumed.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailShotArrowSequence {
    /// Arrow bit sets in order.
    pub arrows: Vec<u32>,
}

impl DecodePacket for RetailShotArrowSequence {
    const OPCODE: u16 = 0x0042;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let count = usize::from(reader.u8()?);
        if count == 0 || count > MAX_SHOT_ARROWS {
            return Err(reader.invalid("shot arrow count out of range"));
        }
        let mut arrows = Vec::with_capacity(count);
        for _ in 0..count {
            arrows.push(reader.u32_le()?);
        }
        require_end(reader)?;
        Ok(Self { arrows })
    }
}

/// Offer to play on alone, server opcode `0x0092`: no body. SuperSS sends it to the one player
/// left in an eighteen-hole versus once the others have gone past the third hole
/// (`Game Server/GAME/versus_base.cpp:3452-3462`, `:657-681`, `:853-883`); pangbox defines the
/// same empty frame as `ServerOpponentQuit` (`game/packet/server.go:704-706`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailContinueAloneOffer;

impl EncodePacket for RetailContinueAloneOffer {
    const OPCODE: u16 = 0x0092;

    fn encode(
        &self,
        _writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)
    }
}

/// Answer to the offer, client opcode `0x0036`: `u8` `0` to end the match, `1` to play on
/// (SuperSS `room::requestReplyContinueVersus`, `Game Server/GAME/room.cpp:4295-4330`). SuperSS
/// ignores any other value; here it does not decode.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailContinueAloneAnswer {
    /// Whether to play on alone.
    pub play_on: bool,
}

impl DecodePacket for RetailContinueAloneAnswer {
    const OPCODE: u16 = 0x0036;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let play_on = match reader.u8()? {
            0 => false,
            1 => true,
            _ => return Err(reader.invalid("continue-alone answer is neither 0 nor 1")),
        };
        require_end(reader)?;
        Ok(Self { play_on })
    }
}

/// A participant left the game in progress, server opcode `0x0061`.
///
/// # Provenance
///
/// One `u32` connection id. pangbox `ServerPlayerQuitGame` (`game/packet/server.go:591-594`),
/// broadcast when a player is removed while the room is in game (`game/room/room.go:965-967`);
/// SuperSS `Versus::deletePlayer` (`Game Server/GAME/versus.cpp:140-145`); K4T
/// `PacketCreator.ShowGameLeave` option 1 (`GameTools/PacketCreator.cs:622-627`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailPlayerQuitGame {
    /// Who left.
    pub connection_id: u32,
}

impl EncodePacket for RetailPlayerQuitGame {
    const OPCODE: u16 = 0x0061;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.connection_id);
        Ok(())
    }
}

/// "Player left" system notice, server opcode `0x0040` subtype `2`.
///
/// # Provenance
///
/// SuperSS sends it right after `0x0061` (`Game Server/GAME/versus.cpp:147-156`): `u8 2`, the
/// player's nickname as a pstring, and an empty pstring, the client supplying the text itself.
/// PacketDoc documents other `0x0040` subtypes only (`server/0040.ksy`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailPlayerLeftNotice {
    /// The departed player's nickname.
    pub nickname: Vec<u8>,
}

impl EncodePacket for RetailPlayerLeftNotice {
    const OPCODE: u16 = 0x0040;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u8(2);
        writer.pstring(&self.nickname, 64)?;
        writer.u16_le(0);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hole_info_reads_tee_and_pin() {
        let mut body = vec![12_u8];
        body.extend_from_slice(&7_u32.to_le_bytes());
        body.extend_from_slice(&0_u32.to_le_bytes());
        body.push(4);
        for value in [1.5_f32, -2.0, 100.25, 300.5] {
            body.extend_from_slice(&value.to_le_bytes());
        }
        let info = decode_packet_payload::<RetailHoleInfo>(
            &body,
            &CompatibilityProfile::US_852,
            ServiceKind::Game,
        )
        .expect("hole info");
        assert_eq!(
            info,
            RetailHoleInfo {
                hole: 12,
                par: 4,
                tee: [1.5, -2.0],
                pin: [100.25, 300.5],
            }
        );
        body.pop();
        assert!(
            decode_packet_payload::<RetailHoleInfo>(
                &body,
                &CompatibilityProfile::US_852,
                ServiceKind::Game
            )
            .is_err()
        );
    }

    /// A 62-byte `ShotData` body as SuperSS lays it out: 1W, gauge bar at 490, spin click 0.3,
    /// curve click -0.1, aim 0.05, Tomahawk.
    fn shot_data() -> Vec<u8> {
        let mut body = Vec::new();
        for value in [490.0_f32, 140.0, -0.1, 0.3] {
            body.extend_from_slice(&value.to_le_bytes());
        }
        body.push(1);
        body.extend_from_slice(&(1_u32 << 4).to_le_bytes());
        body.extend_from_slice(&7_u32.to_le_bytes());
        body.extend_from_slice(&0.05_f32.to_le_bytes());
        body.extend_from_slice(&3_u32.to_le_bytes());
        body.extend_from_slice(&360.0_f32.to_le_bytes());
        body.push(0);
        body.extend_from_slice(&[0; 24]);
        assert_eq!(body.len(), 62);
        body
    }

    #[test]
    fn a_shot_commit_reads_superss_shot_data_after_its_subtype() {
        let mut payload = 0_u16.to_le_bytes().to_vec();
        payload.extend(shot_data());
        let commit =
            decode_packet_payload::<RetailShotCommit>(&payload, &PROFILE, ServiceKind::Game)
                .expect("commit");
        assert_eq!(
            (commit.subtype, commit.club, commit.special_shot),
            (0, 0, 1 << 4)
        );
        assert!((commit.gauge_fraction() - (130.0 / 140.0)).abs() < 1e-6);
        assert_eq!(commit.ball_effect, [-0.1, 0.3]);
        assert_eq!(commit.aim, 0.05);
        // Subtype 1 carries nine more bytes before the same body; they are skipped.
        let mut payload = 1_u16.to_le_bytes().to_vec();
        payload.extend([0xee; 9]);
        payload.extend(shot_data());
        let commit =
            decode_packet_payload::<RetailShotCommit>(&payload, &PROFILE, ServiceKind::Game)
                .expect("commit");
        assert_eq!((commit.subtype, commit.strength_bar), (1, 490.0));
        let mut payload = 2_u16.to_le_bytes().to_vec();
        payload.extend(shot_data());
        assert!(
            decode_packet_payload::<RetailShotCommit>(&payload, &PROFILE, ServiceKind::Game)
                .is_err()
        );
    }

    #[test]
    fn a_shot_sync_reads_the_power_shot_and_special_shot_bits() {
        let mut body = 9_u32.to_le_bytes().to_vec();
        for value in [10.0_f32, 1.0, 20.0] {
            body.extend_from_slice(&value.to_le_bytes());
        }
        body.extend_from_slice(&[2, 0, 0]);
        body.extend_from_slice(&[0; 8]);
        body.extend_from_slice(&0_u32.to_le_bytes());
        // Spike, double power shot, wood.
        body.extend_from_slice(&((1_u32 << 2) | (1 << 13) | (1 << 20)).to_le_bytes());
        body.extend_from_slice(&[0; 3]);
        let sync =
            decode_packet_payload::<RetailShotSyncReport>(&body, &PROFILE, ServiceKind::Game)
                .expect("sync");
        let flags = sync.shot_flags.expect("flags");
        assert_eq!((flags.power_shots(), flags.special()), (2, Some("spike")));
        assert_eq!(
            decode_packet_payload::<RetailShotSyncReport>(&body[..31], &PROFILE, ServiceKind::Game)
                .expect("short sync")
                .shot_flags,
            None
        );
    }

    #[test]
    fn shot_sync_reads_the_shared_prefix_and_ignores_the_tail() {
        let mut body = 9_u32.to_le_bytes().to_vec();
        for value in [10.0_f32, 1.0, 20.0] {
            body.extend_from_slice(&value.to_le_bytes());
        }
        body.extend_from_slice(&[4, 0, 0]);
        body.extend_from_slice(&120_u32.to_le_bytes());
        body.extend_from_slice(&30_u32.to_le_bytes());
        body.extend_from_slice(&(1_u32 << 8).to_le_bytes());
        body.extend_from_slice(&[0xaa; 23]);
        let sync = decode_packet_payload::<RetailShotSyncReport>(
            &body,
            &CompatibilityProfile::US_852,
            ServiceKind::Game,
        )
        .expect("sync");
        assert_eq!(sync.connection_id, 9);
        assert_eq!(sync.position, [10.0, 1.0, 20.0]);
        assert_eq!(
            (sync.state, sync.pang, sync.bonus_pang, sync.holed),
            (4, 120, 30, true)
        );
        body[4..8].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(
            decode_packet_payload::<RetailShotSyncReport>(
                &body,
                &CompatibilityProfile::US_852,
                ServiceKind::Game
            )
            .is_err()
        );
        assert!(
            decode_packet_payload::<RetailShotSyncReport>(
                &body[..20],
                &CompatibilityProfile::US_852,
                ServiceKind::Game
            )
            .is_err()
        );
    }
    use crate::{ServiceKind, decode_packet_payload, encode_packet_payload};

    const PROFILE: CompatibilityProfile = CompatibilityProfile::US_852;

    #[test]
    fn comet_relief_is_three_floats_each_way() {
        let mut body = Vec::new();
        for axis in [1.5_f32, -2.0, 30.25] {
            body.extend_from_slice(&axis.to_le_bytes());
        }
        let request =
            decode_packet_payload::<RetailCometReliefRequest>(&body, &PROFILE, ServiceKind::Game)
                .expect("decode");
        assert_eq!(request.position, [1.5, -2.0, 30.25]);
        let announce = encode_packet_payload(
            &RetailCometReliefAnnounce {
                position: request.position,
            },
            &PROFILE,
        )
        .expect("encode");
        assert_eq!(announce.as_slice(), body.as_slice());
        let mut nan = body.clone();
        nan[..4].copy_from_slice(&f32::NAN.to_le_bytes());
        assert!(
            decode_packet_payload::<RetailCometReliefRequest>(&nan, &PROFILE, ServiceKind::Game)
                .is_err()
        );
        assert!(
            decode_packet_payload::<RetailCometReliefRequest>(
                &body[..8],
                &PROFILE,
                ServiceKind::Game
            )
            .is_err()
        );
    }

    #[test]
    fn the_continue_alone_answer_is_one_byte_zero_or_one() {
        let decode = |body: &[u8]| {
            decode_packet_payload::<RetailContinueAloneAnswer>(body, &PROFILE, ServiceKind::Game)
        };
        assert!(decode(&[1]).expect("play on").play_on);
        assert!(!decode(&[0]).expect("end").play_on);
        assert!(decode(&[2]).is_err());
        assert!(decode(&[]).is_err());
        assert!(
            encode_packet_payload(&RetailContinueAloneOffer, &PROFILE)
                .expect("offer")
                .is_empty()
        );
    }

    #[test]
    fn an_arrow_sequence_is_a_count_then_that_many_words() {
        let mut body = vec![2_u8];
        body.extend_from_slice(&0b1_0001_u32.to_le_bytes());
        body.extend_from_slice(&0b1000_u32.to_le_bytes());
        assert_eq!(
            decode_packet_payload::<RetailShotArrowSequence>(&body, &PROFILE, ServiceKind::Game)
                .expect("decode")
                .arrows,
            [0b1_0001, 0b1000]
        );
        assert!(
            decode_packet_payload::<RetailShotArrowSequence>(&[0], &PROFILE, ServiceKind::Game)
                .is_err()
        );
        assert!(
            decode_packet_payload::<RetailShotArrowSequence>(
                &body[..5],
                &PROFILE,
                ServiceKind::Game
            )
            .is_err()
        );
    }
}

/// Client hole information, opcode `0x001a`: the hole the client loaded, its par, and where its
/// tee and pin are, as `x, z` pairs.
///
/// # Provenance
///
/// SuperSS `stInitHole` (`Game Server/GAME/match.cpp:271-279`, read by
/// `requestInitHole`): `u8 numero, u32 option, u32 unknown, u8 par, tee{f4 x, f4 z},
/// pin{f4 x, f4 z}`; pangbox's `ClientHoleInfo` has the same 26 bytes
/// (`game/packet/client.go:259-267`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RetailHoleInfo {
    /// Course hole number the client loaded.
    pub hole: u8,
    /// The hole's par as the client has it.
    pub par: u8,
    /// Tee position, `x, z`.
    pub tee: [f32; 2],
    /// Pin position, `x, z`.
    pub pin: [f32; 2],
}

impl DecodePacket for RetailHoleInfo {
    const OPCODE: u16 = 0x001a;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let hole = reader.u8()?;
        let _option = reader.u32_le()?;
        let _unknown = reader.u32_le()?;
        let par = reader.u8()?;
        let tee = [reader.f32_le()?, reader.f32_le()?];
        let pin = [reader.f32_le()?, reader.f32_le()?];
        require_end(reader)?;
        if !tee.iter().chain(&pin).all(|axis| axis.is_finite()) {
            return Err(reader.invalid("hole info position is not finite"));
        }
        Ok(Self {
            hole,
            par,
            tee,
            pin,
        })
    }
}

/// The shot sync's "ball is in the hole" display bit (`acerto_hole`, the ninth bit).
const SHOT_SYNC_HOLED_BIT: u32 = 1 << 8;

/// Where a shot came to rest, ball state, client opcode `0x001b`.
///
/// Only the leading fields both references agree on are read: the shooter's connection id,
/// the ball's `x, y, z`, the lie state, two flag bytes, the shot's Pang and bonus Pang, and the
/// display bits whose ninth bit says the ball was holed. The tail differs between references and
/// is ignored here; the frame is still relayed whole.
///
/// SuperSS XORs the body with the room's 16-byte key before reading it (`Game Server/GAME/
/// game.cpp:2644-2650`). This server announces an all-zero key in the room record
/// (`us852_room.rs`, `RetailRoom::encode_body`), so the body arrives in the clear.
///
/// # Provenance
///
/// SuperSS `ShotSyncData` (`Game Server/TYPE/game_type.hpp:222-262`, `:264-296`): `u32 oid,
/// f4 x, y, z, u8 state, u8 bunker_flag, u8 unknown, u32 pang, u32 bonus_pang, u32 display`.
/// pangbox `ShotSyncData` (`game/model/room.go:165-172`) has the same prefix.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RetailShotSyncReport {
    /// The shooter's connection id, as the client names it.
    pub connection_id: u32,
    /// Where the ball rests.
    pub position: [f32; 3],
    /// Lie state: 2 playable, 3 out of bounds, 4 in the hole, 5 unplayable
    /// (SuperSS `ShotSyncData::SHOT_STATE`, `game_type.hpp:233-238`).
    pub state: u8,
    /// Pang the shot earned.
    pub pang: u32,
    /// Bonus Pang the shot earned.
    pub bonus_pang: u32,
    /// Whether the ball went into the hole.
    pub holed: bool,
    /// The shot's own flags (SuperSS `ShotSyncData::state_shot.shot`, `game_type.hpp:300-327`):
    /// special shot, spin and curve arrows, power shot and double power shot, club group.
    /// pangbox's `Unknown2[11]` (`game/model/room.go:165-172`) covers the same display, shot,
    /// time and penalty fields. `None` when the frame ends before it.
    pub shot_flags: Option<RetailShotFlags>,
}

/// Bits of the shot sync's shot flags (SuperSS `ShotSyncData::stStateShot::uShotState`,
/// `Game Server/TYPE/game_type.hpp:300-327`, low bit first).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailShotFlags(pub u32);

impl RetailShotFlags {
    const TOMAHAWK: u32 = 1 << 1;
    const SPIKE: u32 = 1 << 2;
    const COBRA: u32 = 1 << 3;
    const POWER_SHOT: u32 = 1 << 12;
    const DOUBLE_POWER_SHOT: u32 = 1 << 13;

    /// Power shots spent on the shot: 0, 1 or 2. SuperSS reads exactly these two bits to pick
    /// the power shot it simulates a shot with (`GAME/coin_cube_location_update_system.cpp:386-387`).
    #[must_use]
    pub const fn power_shots(self) -> u8 {
        if self.0 & Self::DOUBLE_POWER_SHOT != 0 {
            2
        } else if self.0 & Self::POWER_SHOT != 0 {
            1
        } else {
            0
        }
    }

    /// The special shot, if one was played: `tomahawk`, `spike` or `cobra`.
    #[must_use]
    pub const fn special(self) -> Option<&'static str> {
        if self.0 & Self::TOMAHAWK != 0 {
            Some("tomahawk")
        } else if self.0 & Self::SPIKE != 0 {
            Some("spike")
        } else if self.0 & Self::COBRA != 0 {
            Some("cobra")
        } else {
            None
        }
    }
}

/// A committed shot, client opcode `0x0012`, read for the operator's live view. The game still
/// relays the frame unchanged (`RetailShotCommitRelay`) and trusts nothing in it.
///
/// After the two-byte subtype, and the nine bytes subtype 1 adds, the body is SuperSS
/// `ShotData` (`Game Server/TYPE/game_type.hpp:146-196`): `f32 bar_point[2]`,
/// `f32 ball_effect[2]`, `u8 acerto_pangya_flag`, `u32 special_shot`, `u32 time_hole_sync`,
/// `f32 mira`, `u32 time_shot`, `f32 bar_point1`, `u8 club`, then fields not read here. A real
/// U.S. 852 normal shot carried exactly that 62-byte body after its subtype
/// (`docs/evidence/REAL_CLIENT_PRACTICE_2026-08-09.md`). The references disagree on what
/// subtype 1's nine bytes are (PacketDoc `client/0012.ksy`: a putt; SuperSS
/// `TourneyBase::requestInitShot`, `GAME/tourney_base.cpp:377-383`: a power-shot block), so they
/// are skipped, not interpreted.
///
/// SuperSS turns these fields into a simulated shot in every mode
/// (`GAME/coin_cube_location_update_system.cpp:366-394`): the club indexes its club table, the
/// gauge fraction is `(bar_point[0] - 360) / 140`, spin is `ball_effect[1]` and curve
/// `ball_effect[0]`, and `mira` is the aim.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RetailShotCommit {
    /// Shot subtype: 0 for a normal shot.
    pub subtype: u16,
    /// Where the power bar stopped (`bar_point[0]`).
    pub strength_bar: f32,
    /// Where the impact bar stopped (`bar_point[1]`).
    pub impact_bar: f32,
    /// Ball click: `[0]` curve, `[1]` spin, each from -1 to 1.
    pub ball_effect: [f32; 2],
    /// Special shot bits (SuperSS `uSpecialShot`, `game_type.hpp:121-132`): spin front, spin
    /// back, curve left, curve right, tomahawk, cobra, spike, low bit first.
    pub special_shot: u32,
    /// Aim, radians (`mira`).
    pub aim: f32,
    /// Club, as an index into SuperSS's club table (`UTIL/club_info3d.cpp:23-43`).
    pub club: u8,
}

impl RetailShotCommit {
    /// The gauge fraction the shot was hit at, 1.0 at full power.
    #[must_use]
    pub fn gauge_fraction(&self) -> f32 {
        (self.strength_bar - 360.0) / 140.0
    }
}

impl DecodePacket for RetailShotCommit {
    const OPCODE: u16 = 0x0012;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let subtype = reader.u16_le()?;
        match subtype {
            0 => {}
            1 => {
                let _prefix = reader.array::<9>()?;
            }
            _ => return Err(reader.invalid("unknown shot subtype")),
        }
        let strength_bar = reader.f32_le()?;
        let impact_bar = reader.f32_le()?;
        let ball_effect = [reader.f32_le()?, reader.f32_le()?];
        let _pangya = reader.u8()?;
        let special_shot = reader.u32_le()?;
        let _time_hole_sync = reader.u32_le()?;
        let aim = reader.f32_le()?;
        let _time_shot = reader.u32_le()?;
        let _bar_point_start = reader.f32_le()?;
        let club = reader.u8()?;
        let _tail = reader.unknown_tail();
        if ![
            strength_bar,
            impact_bar,
            ball_effect[0],
            ball_effect[1],
            aim,
        ]
        .iter()
        .all(|value| value.is_finite())
        {
            return Err(reader.invalid("shot commit value is not finite"));
        }
        Ok(Self {
            subtype,
            strength_bar,
            impact_bar,
            ball_effect,
            special_shot,
            aim,
            club,
        })
    }
}

impl DecodePacket for RetailShotSyncReport {
    const OPCODE: u16 = 0x001b;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let connection_id = reader.u32_le()?;
        let position = [reader.f32_le()?, reader.f32_le()?, reader.f32_le()?];
        let state = reader.u8()?;
        let _bunker = reader.u8()?;
        let _unknown = reader.u8()?;
        let pang = reader.u32_le()?;
        let bonus_pang = reader.u32_le()?;
        let display = reader.u32_le()?;
        let shot_flags = if reader.remaining() >= 4 {
            Some(RetailShotFlags(reader.u32_le()?))
        } else {
            None
        };
        let _tail = reader.unknown_tail();
        if !position.iter().all(|axis| axis.is_finite()) {
            return Err(reader.invalid("shot sync position is not finite"));
        }
        Ok(Self {
            connection_id,
            position,
            state,
            pang,
            bonus_pang,
            holed: display & SHOT_SYNC_HOLED_BIT != 0,
            shot_flags,
        })
    }
}
