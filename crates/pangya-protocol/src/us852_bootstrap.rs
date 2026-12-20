//! Reference-derived U.S. 852 retail GameService bootstrap packets.
//!
//! Every layout here is derived from the vendored `pangbox--packetdoc` definitions and
//! corroborated against a GB.852-targeting reference server's observable protocol
//! behavior. **None has been accepted by a real client.** These types supersede the
//! synthetic `0x7f**` families for the bootstrap path; see
//! `docs/protocol/US852_RETAIL_BOOTSTRAP.md` for the full contract and its provenance.

use crate::{
    CompatibilityProfile, DecodePacket, EncodePacket, PacketDecodeError, PacketEncodeError,
    PacketReader, PacketWriter,
};
use zeroize::Zeroizing;

/// Retail server version string the client requires in the handover reply.
pub const US852_SERVER_VERSION: &[u8] = b"852.00";
/// Maximum bytes accepted for any bootstrap PString field.
pub const MAX_BOOTSTRAP_STRING_BYTES: usize = 128;
/// Entries per chunk of a rostered container packet.
pub const IFF_CONTAINER_CHUNK_ENTRIES: usize = 50;
/// Equipped item slots carried by the retail equipment block.
pub const EQUIPPED_ITEM_SLOTS: usize = 10;
/// Trailing zeroed equipment slots after the equipped item ids.
///
/// Fifteen, not eleven, so the block totals 116 bytes and matches `UserEquip`
/// (`Acrisio-Filho/SuperSS-Dev`, `Server Lib/Game Server/TYPE/pangya_game_st.h`), whose
/// `skin_id[6]`, `skin_typeid[6]`, `mascot_id` and `poster[2]` come to sixty bytes after the
/// four equipped ids and the ten item slots. Getting this width wrong moved every block after
/// it sixteen bytes early, which left the client reading a player's character block from the
/// middle of itself and building no model for them.
/// Maximum channels the retail server channel list may advertise.
pub const MAX_SERVER_CHANNELS: usize = 255;
/// Fixed byte width of a retail channel name.
pub const CHANNEL_NAME_BYTES: usize = 64;

/// Client-visible handover rejection codes.
///
/// These are the client's own reactions, so they are the primary diagnostic during
/// client bring-up: a wrong code sends the player somewhere confusing rather than
/// showing a useful message.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u16)]
pub enum HandoverRejection {
    /// Returns the client to LoginService to reconnect.
    ReconnectLoginServer = 1,
    /// Client reports it cannot reach LoginService.
    CannotConnectLoginServer = 3,
    /// Permanent account block.
    IdPermanentlyBlocked = 5,
    /// Temporary account block.
    IdBlocked = 7,
    /// Client and server disagree on protocol version.
    ServerVersionMismatch = 11,
    /// Server admits only allowlisted users.
    NonWhitelistedUser = 14,
    /// Region-blocked.
    GeoBlocked = 16,
    /// Account moved to another service.
    AccountTransferred = 19,
}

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

/// Retail GameService authentication, client opcode `0x0002`.
///
/// The client sends this immediately after LoginService hands it over. Identity is only
/// ever established by consuming the handover; every field here is untrusted input.
#[derive(Clone, Eq, PartialEq)]
pub struct RetailGameAuth {
    /// Claimed username; not authoritative.
    pub username: Vec<u8>,
    /// Claimed numeric user id; not authoritative.
    pub user_id: u32,
    /// Secret login-to-game bearer.
    pub login_key: Zeroizing<Vec<u8>>,
    /// Client-reported version string, expected to match [`US852_SERVER_VERSION`].
    pub client_version: Vec<u8>,
    /// Secret session bearer.
    pub session_key: Zeroizing<Vec<u8>>,
}

impl std::fmt::Debug for RetailGameAuth {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RetailGameAuth")
            .field("user_id", &self.user_id)
            .field("login_key", &"<redacted>")
            .field("session_key", &"<redacted>")
            .finish_non_exhaustive()
    }
}

impl DecodePacket for RetailGameAuth {
    const OPCODE: u16 = 0x0002;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let username = reader.pstring(MAX_BOOTSTRAP_STRING_BYTES)?.to_vec();
        let user_id = reader.u32_le()?;
        let _padding = reader.array::<4>()?;
        let _unknown = reader.array::<2>()?;
        let login_key = Zeroizing::new(reader.pstring(MAX_BOOTSTRAP_STRING_BYTES)?.to_vec());
        let client_version = reader.pstring(MAX_BOOTSTRAP_STRING_BYTES)?.to_vec();
        let _unknown_c = reader.u32_le()?;
        let _unknown_d = reader.u32_le()?;
        let session_key = Zeroizing::new(reader.pstring(MAX_BOOTSTRAP_STRING_BYTES)?.to_vec());
        // Retail clients append further unread bytes here; the reference server ignores
        // them, so trailing content is tolerated rather than treated as malformed.
        Ok(Self {
            username,
            user_id,
            login_key,
            client_version,
            session_key,
        })
    }
}

impl EncodePacket for RetailGameAuth {
    const OPCODE: u16 = 0x0002;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.pstring(&self.username, MAX_BOOTSTRAP_STRING_BYTES)?;
        writer.u32_le(self.user_id);
        writer.bytes(&[0; 4]);
        writer.bytes(&[0; 2]);
        writer.pstring(&self.login_key, MAX_BOOTSTRAP_STRING_BYTES)?;
        writer.pstring(&self.client_version, MAX_BOOTSTRAP_STRING_BYTES)?;
        writer.u32_le(0);
        writer.u32_le(0);
        writer.pstring(&self.session_key, MAX_BOOTSTRAP_STRING_BYTES)?;
        Ok(())
    }
}

/// Short-form handover control replies, server opcode `0x0044`.
///
/// The full success reply is a separate, much larger packet; these are the control
/// frames the client consumes while the server loads player state.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HandoverControl {
    /// Loading progress, `0..=15`.
    Progress(u8),
    /// Authentication accepted.
    Ok,
    /// Authentication refused with a client-visible reason.
    Rejected(HandoverRejection),
}

impl HandoverControl {
    /// Highest progress step the client accepts.
    pub const MAX_PROGRESS: u8 = 15;

    /// Builds a bounded progress update.
    ///
    /// # Errors
    /// Rejects a step above [`Self::MAX_PROGRESS`].
    pub const fn progress(value: u8) -> Result<Self, PacketEncodeError> {
        if value > Self::MAX_PROGRESS {
            return Err(PacketEncodeError::Limit {
                field: "handover progress",
                actual: value as usize,
                maximum: Self::MAX_PROGRESS as usize,
            });
        }
        Ok(Self::Progress(value))
    }
}

impl EncodePacket for HandoverControl {
    const OPCODE: u16 = 0x0044;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        match self {
            Self::Progress(value) => {
                if *value > Self::MAX_PROGRESS {
                    return Err(PacketEncodeError::Limit {
                        field: "handover progress",
                        actual: usize::from(*value),
                        maximum: usize::from(Self::MAX_PROGRESS),
                    });
                }
                writer.u8(0xd2);
                writer.u8(*value);
            }
            Self::Ok => {
                writer.u16_le(0x00d3);
                writer.u8(0);
            }
            Self::Rejected(reason) => writer.u16_le(*reason as u16),
        }
        Ok(())
    }
}

/// One retail equipment block.
///
/// Emitted standalone as server opcode `0x0072` and again inside the full handover
/// reply, so it is modelled once and encoded in both places.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailEquipment {
    /// Equipped caddie inventory id.
    pub caddie_uid: u32,
    /// Equipped character inventory id.
    pub character_uid: u32,
    /// Equipped club-set inventory id.
    pub club_set_uid: u32,
    /// Equipped ball catalog id.
    pub comet_iff_id: u32,
    /// Equipped consumable catalog ids.
    pub item_iff_ids: [u32; EQUIPPED_ITEM_SLOTS],
    /// Proven inventory slots for portrait decoration and cut-in fields.
    pub decoration_slots: [u32; 6],
    /// Proven catalog ids for portrait decoration and cut-in fields.
    pub decoration_iff_ids: [u32; 6],
    /// Equipped mascot's inventory id, `0` for none: SuperSS-Dev `UserEquip::mascot_id`
    /// (`Game Server/TYPE/pangya_game_st.h:1013`). Sending `0` for an equipped mascot makes the
    /// client echo `0x0020` `Mascot(0)` back, which takes it off.
    pub mascot_uid: u32,
    /// Opaque furniture fields retained as zero because no durable projection exists.
    pub furniture_ids: [u32; 2],
}

impl RetailEquipment {
    fn encode_body(&self, writer: &mut PacketWriter) {
        writer.u32_le(self.caddie_uid);
        writer.u32_le(self.character_uid);
        writer.u32_le(self.club_set_uid);
        writer.u32_le(self.comet_iff_id);
        for id in self.item_iff_ids {
            writer.u32_le(id);
        }
        for id in self.decoration_slots {
            writer.u32_le(id);
        }
        for id in self.decoration_iff_ids {
            writer.u32_le(id);
        }
        writer.u32_le(self.mascot_uid);
        for id in self.furniture_ids {
            writer.u32_le(id);
        }
    }
}

impl EncodePacket for RetailEquipment {
    const OPCODE: u16 = 0x0072;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        self.encode_body(writer);
        Ok(())
    }
}

/// Exact wire width of one packed `MascotInfo`.
pub const RETAIL_MASCOT_INFO_BYTES: usize = 62;

/// One owned mascot as SuperSS-Dev's packed `MascotInfo` (`Game Server/TYPE/pangya_game_st.h:1171`):
/// id, catalog id, level, experience, a thirty-byte message, a type (`1` for a timed mascot), the
/// end date as `SYSTEMTIME`, and a flag. All zero is the "no mascot" record.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RetailMascotInfo {
    /// Inventory id; the client addresses the mascot by this in `0x0020` `Mascot`.
    pub uid: u32,
    /// Catalog id from `Mascot.iff`.
    pub iff_id: u32,
    /// Message shown over the mascot, at most thirty bytes.
    pub message: Vec<u8>,
    /// End of a timed mascot, Unix seconds; `None` for a permanent one.
    pub ends_at: Option<i64>,
}

impl RetailMascotInfo {
    pub(crate) fn encode_body(&self, writer: &mut PacketWriter) -> Result<(), PacketEncodeError> {
        writer.u32_le(self.uid);
        writer.u32_le(self.iff_id);
        writer.u8(0); // level
        writer.u32_le(0); // experience
        writer.fixed_nul(&self.message, 30)?;
        match self.ends_at {
            Some(ends_at) => {
                writer.u16_le(1);
                writer.bytes(&packed_system_time(ends_at, 0));
            }
            None => {
                writer.u16_le(0);
                writer.bytes(&[0; 16]);
            }
        }
        writer.u8(0); // flag
        Ok(())
    }
}

/// The player's owned mascots, server opcode `0x00e1`: a `u8` count and that many packed
/// `MascotInfo` records. SuperSS-Dev sends it at login between the warehouse (`0x0073`) and the
/// equipment (`0x0072`) (`GAME/login_task.cpp:129-140`, `pacote0E1`), and keeps mascots out of
/// the warehouse list: this is the client's only mascot inventory.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RetailMascotList {
    /// Owned mascots, at most 255.
    pub mascots: Vec<RetailMascotInfo>,
}

impl EncodePacket for RetailMascotList {
    const OPCODE: u16 = 0x00e1;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        let count = u8::try_from(self.mascots.len()).map_err(|_| PacketEncodeError::Limit {
            field: "mascots",
            actual: self.mascots.len(),
            maximum: usize::from(u8::MAX),
        })?;
        writer.u8(count);
        for mascot in &self.mascots {
            mascot.encode_body(writer)?;
        }
        Ok(())
    }
}

/// One advertised in-server channel.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailChannel {
    /// Display name, zero-padded to [`CHANNEL_NAME_BYTES`].
    pub name: Vec<u8>,
    /// Maximum concurrent players.
    pub capacity: u16,
    /// Current occupancy.
    pub player_count: u16,
    /// Channel identifier.
    pub id: u16,
    /// Packed entry-restriction flags.
    pub restrictions: u16,
}

/// Retail channel list, server opcode `0x004d`.
///
/// This is the packet the current synthetic build mislabels as equipment selection.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServerChannelList {
    /// Advertised channels.
    pub channels: Vec<RetailChannel>,
}

impl EncodePacket for ServerChannelList {
    const OPCODE: u16 = 0x004d;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        let count = u8::try_from(self.channels.len()).map_err(|_| PacketEncodeError::Limit {
            field: "server channels",
            actual: self.channels.len(),
            maximum: MAX_SERVER_CHANNELS,
        })?;
        writer.u8(count);
        for channel in &self.channels {
            writer.fixed_nul(&channel.name, CHANNEL_NAME_BYTES)?;
            writer.u16_le(channel.capacity);
            writer.u16_le(channel.player_count);
            writer.u16_le(channel.id);
            writer.u16_le(channel.restrictions);
            writer.bytes(&[0; 5]);
        }
        Ok(())
    }
}

/// Which rostered container a chunk belongs to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u16)]
pub enum IffContainerKind {
    /// Owned characters. Mislabelled as a profile blob by the synthetic build.
    CharacterRoster = 0x0070,
    /// Owned caddies. Absent from the synthetic build entirely.
    CaddieRoster = 0x0071,
    /// Owned inventory items.
    Inventory = 0x0073,
}

/// Header of one chunk of a rostered container.
///
/// The client reassembles chunks using `total_entries`, so every chunk of a container
/// must repeat the same total while carrying only its own slice.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IffContainerChunk {
    /// Container this chunk belongs to.
    pub kind: IffContainerKind,
    /// Entry count across every chunk of this container.
    pub total_entries: u16,
    /// Opaque pre-encoded entry bodies carried by this chunk.
    pub entries: Vec<Vec<u8>>,
}

impl IffContainerChunk {
    /// Splits pre-encoded entries into wire-sized chunks.
    ///
    /// An empty container still yields exactly one chunk, because the client waits for a
    /// container packet rather than inferring emptiness from silence.
    ///
    /// # Errors
    /// Rejects a container with more entries than the wire count can express.
    pub fn split(
        kind: IffContainerKind,
        entries: Vec<Vec<u8>>,
    ) -> Result<Vec<Self>, PacketEncodeError> {
        Self::split_bounded(kind, entries, IFF_CONTAINER_CHUNK_ENTRIES)
    }

    /// Splits pre-encoded entries into chunks of at most `chunk_entries` each.
    ///
    /// For containers whose entries are wide enough that the default entry count would make a
    /// chunk far larger than the reference servers ever send.
    ///
    /// # Errors
    /// Rejects a container with more entries than the wire count can express, and a zero
    /// chunk size.
    pub fn split_bounded(
        kind: IffContainerKind,
        entries: Vec<Vec<u8>>,
        chunk_entries: usize,
    ) -> Result<Vec<Self>, PacketEncodeError> {
        if chunk_entries == 0 {
            return Err(PacketEncodeError::Invalid {
                field: "container chunk size",
            });
        }
        let total_entries = u16::try_from(entries.len()).map_err(|_| PacketEncodeError::Limit {
            field: "container entries",
            actual: entries.len(),
            maximum: usize::from(u16::MAX),
        })?;
        if entries.is_empty() {
            return Ok(vec![Self {
                kind,
                total_entries: 0,
                entries: Vec::new(),
            }]);
        }
        Ok(entries
            .chunks(chunk_entries)
            .map(|chunk| Self {
                kind,
                total_entries,
                entries: chunk.to_vec(),
            })
            .collect())
    }

    /// Returns the opcode this chunk must be framed with.
    #[must_use]
    pub const fn opcode(&self) -> u16 {
        self.kind as u16
    }

    /// Encodes this chunk's body.
    ///
    /// The opcode is carried by [`Self::opcode`] rather than a const, because one type
    /// serves three container opcodes.
    ///
    /// # Errors
    /// Rejects a chunk carrying more entries than the wire count can express.
    pub fn encode_body(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        let chunk_entries =
            u16::try_from(self.entries.len()).map_err(|_| PacketEncodeError::Limit {
                field: "chunk entries",
                actual: self.entries.len(),
                maximum: usize::from(u16::MAX),
            })?;
        writer.u16_le(self.total_entries);
        writer.u16_le(chunk_entries);
        for entry in &self.entries {
            writer.bytes(entry);
        }
        Ok(())
    }
}

/// Exact width of one U.S. 852 `0x0073` inventory row.
pub const RETAIL_INVENTORY_ENTRY_BYTES: usize = 196;

/// Retail presentation class in an inventory row.
///
/// # Provenance
///
/// `opensource-references/pangbox--packetdoc/src/packets/gameservice/server/0073.ksy:30-59`
/// documents the full row and observes class `1` for clubs/comets and class `5` for consumables.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum RetailInventoryClass {
    /// Character parts and miscellaneous unique items.
    Miscellaneous = 0,
    /// Club sets and comets.
    Equipment = 1,
    /// Stackable active/passive items.
    Consumable = 5,
}

/// One owned inventory row carried by server opcode `0x0073`.
///
/// The retail client strides 196 bytes per row. Sending only id/type/quantity makes it read the
/// next row 184 bytes early, so bought equipment never appears correctly in My Room.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailInventoryItem {
    /// Durable owner-local inventory id.
    pub item_id: u32,
    /// Catalog type id.
    pub item_type_id: u32,
    /// Owned quantity (`1` for one unique row).
    pub quantity: u32,
    /// Client presentation class.
    pub class: RetailInventoryClass,
    /// A club set's stats and workshop state; `None` for every other item.
    pub club: Option<RetailClubSetState>,
    /// A timed item's flag and window, Unix seconds `(flag, start, end)`: [`RETAIL_RENTAL_FLAG`]
    /// for a rented part, [`RETAIL_TIMED_FLAG`] for an item that runs out; `None` for an owned
    /// item.
    pub rental: Option<(u8, i64, i64)>,
}

/// A club set's progression as the inventory entry carries it: the bought stat levels in
/// `c[5]`, where other items keep their quantity, and the `ClubsetWorkshop` block at the end of
/// the entry (SuperSS-Dev `struct WarehouseItem`, `Game Server/TYPE/pangya_game_st.h`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailClubSetState {
    /// Bought stat levels, power through curve.
    pub stats: [u16; 5],
    /// Workshop flag.
    pub workshop_flag: i16,
    /// Workshop stat points.
    pub workshop_stats: [i16; 5],
    /// Mastery points.
    pub mastery: i32,
    /// Recovery points.
    pub recovery: i32,
    /// Workshop level.
    pub level: i32,
    /// Workshop rank.
    pub rank: i32,
}

/// SuperSS's inventory flag for a part rented by the day (`GAME/item_manager.cpp:259-266`).
pub const RETAIL_RENTAL_FLAG: u8 = 0x60;
/// SuperSS's inventory flag for an item that runs out by the day and is then gone, such as a
/// Magic Box random-box part (`GAME/item_manager.cpp:266-276`).
pub const RETAIL_TIMED_FLAG: u8 = 0x20;

/// Hours left in a rental ending at `end` (Unix seconds), counted from now; zero once over.
fn rental_hours_left(end: i64) -> u32 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        });
    u32::try_from(end.saturating_sub(now).max(0) / 3600).unwrap_or(u32::MAX)
}

impl RetailInventoryItem {
    /// Encodes the exact entry body embedded in [`IffContainerKind::Inventory`].
    pub fn encode_body(&self, writer: &mut PacketWriter) {
        let start = writer.as_slice().len();
        writer.u32_le(self.item_id);
        writer.u32_le(self.item_type_id);
        // `ano`: a rental's hours left (SuperSS `WarehouseItem`, `pangya_game_st.h:1209-1286`).
        writer.u32_le(self.rental.map_or(0, |(_, _, end)| rental_hours_left(end)));
        if let Some(club) = self.club {
            for stat in club.stats {
                writer.u16_le(stat);
            }
            writer.u8(0);
        } else {
            writer.u32_le(self.quantity);
            writer.bytes(&[0; 7]);
        }
        // A rented part carries SuperSS's day-rental flag `0x60` and its window as `i64` Unix
        // times (`item_manager.cpp:1812-1921`; K4T `PlayerItemData.cs:604-621`).
        match self.rental {
            Some((flag, start, end)) => {
                writer.u8(flag);
                writer.u64_le(u64::try_from(start).unwrap_or(0));
                writer.u64_le(u64::try_from(end).unwrap_or(0));
            }
            None => {
                writer.u8(self.class as u8);
                writer.u64_le(0); // rental start
                writer.u64_le(0); // rental end
            }
        }
        writer.u8(2);
        // UCC (79 bytes) and card slots (48), then the club set workshop block (28).
        writer.bytes(&[0; 127]);
        let club = self.club.unwrap_or_default();
        writer.u16_le(u16::from_le_bytes(club.workshop_flag.to_le_bytes()));
        for stat in club.workshop_stats {
            writer.u16_le(u16::from_le_bytes(stat.to_le_bytes()));
        }
        for value in [club.mastery, club.recovery, club.level, club.rank] {
            writer.u32_le(u32::from_le_bytes(value.to_le_bytes()));
        }
        debug_assert_eq!(
            writer.as_slice().len() - start,
            RETAIL_INVENTORY_ENTRY_BYTES
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ServiceKind, decode_packet_payload, encode_packet_payload};

    fn profile() -> CompatibilityProfile {
        CompatibilityProfile::US_852
    }

    #[test]
    fn retail_auth_round_trips_and_redacts_secrets() {
        let auth = RetailGameAuth {
            username: b"player".to_vec(),
            user_id: 4242,
            login_key: Zeroizing::new(b"login-secret".to_vec()),
            client_version: US852_SERVER_VERSION.to_vec(),
            session_key: Zeroizing::new(b"session-secret".to_vec()),
        };
        let payload = encode_packet_payload(&auth, &profile()).expect("encode");
        let decoded =
            decode_packet_payload::<RetailGameAuth>(&payload, &profile(), ServiceKind::Game)
                .expect("decode");
        assert_eq!(decoded, auth);
        let debug = format!("{decoded:?}");
        assert!(!debug.contains("login-secret"));
        assert!(!debug.contains("session-secret"));
    }

    #[test]
    fn retail_auth_tolerates_trailing_client_bytes() {
        let auth = RetailGameAuth {
            username: b"player".to_vec(),
            user_id: 1,
            login_key: Zeroizing::new(b"k".to_vec()),
            client_version: US852_SERVER_VERSION.to_vec(),
            session_key: Zeroizing::new(b"s".to_vec()),
        };
        let mut payload = encode_packet_payload(&auth, &profile()).expect("encode");
        payload.extend_from_slice(&[0xaa; 12]);
        let decoded =
            decode_packet_payload::<RetailGameAuth>(&payload, &profile(), ServiceKind::Game)
                .expect("decode");
        assert_eq!(decoded.user_id, 1);
    }

    #[test]
    fn handover_control_forms_are_exact() {
        let progress =
            encode_packet_payload(&HandoverControl::Progress(7), &profile()).expect("progress");
        assert_eq!(progress.as_slice(), &[0xd2, 7]);
        let ok = encode_packet_payload(&HandoverControl::Ok, &profile()).expect("ok");
        assert_eq!(ok.as_slice(), &[0xd3, 0x00, 0]);
        let rejected = encode_packet_payload(
            &HandoverControl::Rejected(HandoverRejection::ServerVersionMismatch),
            &profile(),
        )
        .expect("rejected");
        assert_eq!(rejected.as_slice(), &[11, 0]);
    }

    #[test]
    fn handover_progress_is_bounded() {
        assert!(HandoverControl::progress(15).is_ok());
        assert!(HandoverControl::progress(16).is_err());
        assert!(encode_packet_payload(&HandoverControl::Progress(200), &profile()).is_err());
    }

    #[test]
    fn equipment_block_is_fixed_width() {
        let equipment = RetailEquipment {
            caddie_uid: 1,
            character_uid: 2,
            club_set_uid: 3,
            comet_iff_id: 0x1400_0000,
            item_iff_ids: [0; EQUIPPED_ITEM_SLOTS],
            decoration_slots: [0; 6],
            decoration_iff_ids: [0; 6],
            mascot_uid: 0,
            furniture_ids: [0; 2],
        };
        let payload = encode_packet_payload(&equipment, &profile()).expect("encode");
        // Four ids, ten item slots, fifteen cosmetic slots, all u32: 116 bytes, the width of
        // the reference `UserEquip`. Every block after this one in a player record is placed
        // by it, so the total is worth pinning.
        assert_eq!(payload.len(), (4 + EQUIPPED_ITEM_SLOTS + 15) * 4);
        assert_eq!(payload.len(), 116);
        assert_eq!(&payload[12..16], &0x1400_0000_u32.to_le_bytes());
    }

    #[test]
    fn equipment_carries_the_mascot_and_the_mascot_list_packs_62_byte_records() {
        let equipment = RetailEquipment {
            caddie_uid: 0,
            character_uid: 2,
            club_set_uid: 3,
            comet_iff_id: 0,
            item_iff_ids: [0; EQUIPPED_ITEM_SLOTS],
            decoration_slots: [0; 6],
            decoration_iff_ids: [0; 6],
            mascot_uid: 77,
            furniture_ids: [0; 2],
        };
        let payload = encode_packet_payload(&equipment, &profile()).expect("encode");
        // `UserEquip`: four ids, ten items, six skin ids, six skin types, then `mascot_id`.
        assert_eq!(&payload[104..108], &77_u32.to_le_bytes());

        let list = RetailMascotList {
            mascots: vec![
                RetailMascotInfo {
                    uid: 77,
                    iff_id: 0x4000_0001,
                    message: b"hi".to_vec(),
                    ends_at: None,
                },
                RetailMascotInfo {
                    uid: 78,
                    iff_id: 0x4000_0002,
                    message: Vec::new(),
                    ends_at: Some(0),
                },
            ],
        };
        let payload = encode_packet_payload(&list, &profile()).expect("encode list");
        assert_eq!(payload.len(), 1 + 2 * RETAIL_MASCOT_INFO_BYTES);
        assert_eq!(payload[0], 2);
        assert_eq!(&payload[1..5], &77_u32.to_le_bytes());
        assert_eq!(&payload[5..9], &0x4000_0001_u32.to_le_bytes());
        assert_eq!(&payload[14..16], b"hi");
        assert_eq!(
            &payload[1 + 43..1 + 45],
            &[0, 0],
            "a permanent mascot is type 0"
        );
        let second = 1 + RETAIL_MASCOT_INFO_BYTES;
        assert_eq!(&payload[second..second + 4], &78_u32.to_le_bytes());
        assert_eq!(
            &payload[second + 43..second + 45],
            &[1, 0],
            "a timed mascot is type 1"
        );
        assert_eq!(&payload[second + 45..second + 47], &1970_u16.to_le_bytes());
    }

    #[test]
    fn channel_list_pads_names_and_bounds_count() {
        let list = ServerChannelList {
            channels: vec![RetailChannel {
                name: b"Lolo".to_vec(),
                capacity: 200,
                player_count: 3,
                id: 1,
                restrictions: 0,
            }],
        };
        let payload = encode_packet_payload(&list, &profile()).expect("encode");
        assert_eq!(payload.len(), 1 + CHANNEL_NAME_BYTES + 2 + 2 + 2 + 2 + 5);
        assert_eq!(payload[0], 1);
        assert_eq!(&payload[1..5], b"Lolo");
        assert!(payload[5..1 + CHANNEL_NAME_BYTES].iter().all(|b| *b == 0));
    }

    #[test]
    fn container_splits_at_fifty_and_repeats_the_total() {
        let entries = (0..120_u32).map(|i| i.to_le_bytes().to_vec()).collect();
        let chunks = IffContainerChunk::split(IffContainerKind::Inventory, entries).expect("split");
        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0].entries.len(), 50);
        assert_eq!(chunks[2].entries.len(), 20);
        for chunk in &chunks {
            assert_eq!(chunk.total_entries, 120);
            assert_eq!(chunk.opcode(), 0x0073);
        }
    }

    #[test]
    fn retail_inventory_row_matches_packetdoc_stride_and_offsets() {
        let item = RetailInventoryItem {
            rental: None,
            item_id: 0x1122_3344,
            item_type_id: 0x1400_00c9,
            quantity: 1,
            class: RetailInventoryClass::Equipment,
            club: None,
        };
        let mut writer = PacketWriter::default();
        item.encode_body(&mut writer);
        let bytes = writer.into_inner();
        assert_eq!(bytes.len(), RETAIL_INVENTORY_ENTRY_BYTES);
        assert_eq!(&bytes[0..4], &0x1122_3344_u32.to_le_bytes());
        assert_eq!(&bytes[4..8], &0x1400_00c9_u32.to_le_bytes());
        assert_eq!(&bytes[12..16], &1_u32.to_le_bytes());
        assert_eq!(bytes[23], RetailInventoryClass::Equipment as u8);
        assert_eq!(bytes[40], 2);
        assert!(bytes[41..].iter().all(|value| *value == 0));
    }

    #[test]
    fn club_set_row_carries_stats_in_c_and_the_workshop_block_last() {
        let item = RetailInventoryItem {
            rental: None,
            item_id: 7,
            item_type_id: 0x1000_0001,
            quantity: 1,
            class: RetailInventoryClass::Equipment,
            club: Some(RetailClubSetState {
                stats: [1, 2, 0, 0, 3],
                workshop_flag: 1,
                workshop_stats: [0, 1, 0, 0, 0],
                mastery: 900,
                recovery: 3,
                level: 2,
                rank: 1,
            }),
        };
        let mut writer = PacketWriter::default();
        item.encode_body(&mut writer);
        let bytes = writer.into_inner();
        assert_eq!(bytes.len(), RETAIL_INVENTORY_ENTRY_BYTES);
        assert_eq!(&bytes[12..22], &[1, 0, 2, 0, 0, 0, 0, 0, 3, 0]);
        assert_eq!(bytes[23], RetailInventoryClass::Equipment as u8);
        let workshop = RETAIL_INVENTORY_ENTRY_BYTES - 28;
        assert_eq!(&bytes[workshop..workshop + 2], &[1, 0]);
        assert_eq!(
            &bytes[workshop + 2..workshop + 12],
            &[0, 0, 1, 0, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(&bytes[workshop + 12..workshop + 16], &900_u32.to_le_bytes());
        assert_eq!(&bytes[workshop + 24..], &1_u32.to_le_bytes());
    }

    #[test]
    fn empty_container_still_emits_one_chunk() {
        let chunks =
            IffContainerChunk::split(IffContainerKind::CaddieRoster, Vec::new()).expect("split");
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].total_entries, 0);
        assert_eq!(chunks[0].opcode(), 0x0071);
    }

    fn sample_reply() -> HandoverReply {
        HandoverReply {
            server_name: b"pangya-rs".to_vec(),
            player: sample_player_data(),
            server_time: [0; 16],
            disabled_features: HandoverReply::DEFAULT_DISABLED_FEATURES,
        }
    }

    fn sample_player_data() -> RetailPlayerData {
        RetailPlayerData {
            identity: RetailPlayerIdentity {
                username: b"player".to_vec(),
                nickname: b"Nick".to_vec(),
                connection_id: 7,
                user_id: 42,
            },
            statistics: RetailPlayerStatistics::default(),
            equipment: RetailEquipment {
                caddie_uid: 0,
                character_uid: 1,
                club_set_uid: 2,
                comet_iff_id: 0x1400_0000,
                item_iff_ids: [0; EQUIPPED_ITEM_SLOTS],
                decoration_slots: [0; 6],
                decoration_iff_ids: [0; 6],
                mascot_uid: 0,
                furniture_ids: [0; 2],
            },
            character: RetailCharacter {
                iff_id: 0x0400_0000,
                uid: 1,
                hair_color: 0,
                part_iff_ids: [0; CHARACTER_PARTS],
                part_uids: [0; CHARACTER_PARTS],
                aux_parts: [0; crate::CHARACTER_AUX_PARTS],
                stats: [0; CHARACTER_STATS],
                mastery: 0,
                cards: [0; crate::CHARACTER_CARDS],
            },
            caddie: RetailCaddie::default(),
            mascot: RetailMascotInfo::default(),
            club_set_iff_id: 0x1000_0000,
        }
    }

    /// The record the client reads is identical in the lobby and in a match roster, so the
    /// roster entry is exactly the reply's player block plus its room number, time and card
    /// count. The lobby reply writes `0xffff` in that leading field because the player is in
    /// no room; a roster entry writes the room the match is in.
    #[test]
    fn a_match_roster_entry_carries_the_same_player_record_as_the_lobby() {
        let reply = encode_packet_payload(&sample_reply(), &profile()).expect("reply");
        let roster = encode_packet_payload(
            &crate::RetailMatchStart::Roster(vec![crate::RetailMatchPlayer {
                slot: 1,
                player: sample_player_data(),
                start_time: [0; 16],
            }]),
            &profile(),
        )
        .expect("roster");
        // Subtype and count, then the seat, then the record.
        assert_eq!(roster[0], 0x00);
        assert_eq!(roster[1], 1);
        assert_eq!(u16::from_le_bytes([roster[2], roster[3]]), 1);
        // In the reply the record follows the subtype, both pstrings and the room id.
        let record = 1 + 2 + 6 + 2 + 9 + 2;
        let width = roster.len() - 4 - 16 - 1;
        assert_eq!(roster[4..4 + width], reply[record..record + width]);
    }

    #[test]
    fn player_data_width_matches_the_reference_roster_stride() {
        let mut writer = PacketWriter::default();
        sample_player_data()
            .encode_body(&mut writer)
            .expect("player data");
        // The client strides 0x2f84 bytes from the entry's leading seat through PlayerData:
        // two bytes of seat plus this 0x2f82-byte record. Start time and card count follow.
        assert_eq!(writer.as_slice().len(), 0x2f82);
    }

    #[test]
    fn statistics_block_is_exactly_the_reference_width() {
        let mut writer = PacketWriter::default();
        RetailPlayerStatistics::default().encode_data(&mut writer);
        assert_eq!(writer.as_slice().len(), PLAYER_STATISTICS_BYTES);
    }

    #[test]
    fn course_statistics_block_is_forty_three_bytes() {
        let mut writer = PacketWriter::default();
        RetailCourseStatistics { course: 3 }.encode_body(&mut writer);
        assert_eq!(writer.as_slice().len(), 43);
        assert_eq!(writer.as_slice()[0], 3);
    }

    #[test]
    fn character_block_is_five_hundred_thirteen_bytes() {
        let mut writer = PacketWriter::default();
        sample_reply().player.character.encode_body(&mut writer);
        assert_eq!(writer.as_slice().len(), 513);
    }

    #[test]
    fn caddie_roster_entry_follows_caddie_info() {
        let entry = RetailCaddie {
            uid: 0x11,
            iff_id: 0x1c00_0010,
            parts_iff_id: 0,
            level: 2,
            experience: 300,
            rent_flag: 2,
            days_left: 29,
            parts_days_left: 0,
            purchased: true,
            holiday_notice: true,
        }
        .roster_entry();
        let mut expected = Vec::new();
        expected.extend_from_slice(&0x11_u32.to_le_bytes());
        expected.extend_from_slice(&0x1c00_0010_u32.to_le_bytes());
        expected.extend_from_slice(&0_u32.to_le_bytes());
        expected.push(2);
        expected.extend_from_slice(&300_u32.to_le_bytes());
        expected.push(2);
        expected.extend_from_slice(&29_u16.to_le_bytes());
        expected.extend_from_slice(&0_u16.to_le_bytes());
        expected.push(1);
        expected.extend_from_slice(&1_u16.to_le_bytes());
        assert_eq!(entry, expected);
    }

    #[test]
    fn caddie_block_is_twenty_five_bytes() {
        let mut writer = PacketWriter::default();
        RetailCaddie::default().encode_body(&mut writer);
        assert_eq!(writer.as_slice().len(), 25);
    }

    #[test]
    fn handover_reply_announces_852_and_carries_the_full_history_block() {
        let payload = encode_packet_payload(&sample_reply(), &profile()).expect("encode");
        // Subtype byte, then the version PString the client checks. PStrings carry a
        // little-endian u16 length, so the text itself starts at offset 3.
        assert_eq!(payload[0], 0x00);
        assert_eq!(
            u16::from_le_bytes([payload[1], payload[2]]),
            US852_SERVER_VERSION.len() as u16
        );
        assert_eq!(
            &payload[3..3 + US852_SERVER_VERSION.len()],
            US852_SERVER_VERSION
        );
        // The 12x21 history block dominates the packet; a reply that omits it would be
        // more than ten kilobytes short and would strand the client on its loading screen.
        assert!(payload.len() > HISTORY_SEASONS * HISTORY_COURSES * 43);
    }

    #[test]
    fn container_chunk_body_is_exact() {
        let chunks =
            IffContainerChunk::split(IffContainerKind::CharacterRoster, vec![vec![1, 2, 3, 4]])
                .expect("split");
        let mut writer = PacketWriter::default();
        chunks[0]
            .encode_body(&mut writer, &profile())
            .expect("encode");
        assert_eq!(writer.as_slice(), &[1, 0, 1, 0, 1, 2, 3, 4]);
        assert_eq!(chunks[0].opcode(), 0x0070);
    }

    /// A zeroed block is what this replaces, and month zero is the tell: no date has one.
    #[test]
    fn a_packed_system_time_names_a_real_date() {
        // 2026-08-10 00:07:04.250 UTC, a Monday.
        let packed = packed_system_time(1_786_320_424, 250);
        let field = |index: usize| u16::from_le_bytes([packed[index * 2], packed[index * 2 + 1]]);
        assert_eq!(field(0), 2026);
        assert_eq!(field(1), 8);
        assert_eq!(field(2), 1);
        assert_eq!(field(3), 10);
        assert_eq!(field(4), 0);
        assert_eq!(field(5), 7);
        assert_eq!(field(6), 4);
        assert_eq!(field(7), 250);
        assert_eq!(packed_system_time(0, 0)[0..2], 1970_u16.to_le_bytes());
    }
}

/// Exact wire width of the retail player-statistics block.
pub const PLAYER_STATISTICS_BYTES: usize = 239;
/// Exact wire width of the retail trophy block.
pub const PLAYER_TROPHIES_BYTES: usize = 78;
/// Seasons carried by the historical statistics block.
pub const HISTORY_SEASONS: usize = 12;
/// Courses carried per season by the historical statistics block.
pub const HISTORY_COURSES: usize = 21;
/// Character part slots.
pub const CHARACTER_PARTS: usize = 24;
/// Character auxiliary part slots.
pub const CHARACTER_AUX_PARTS: usize = 5;
/// Character stat slots: power, control, accuracy, spin, curve.
pub const CHARACTER_STATS: usize = 5;
/// Character card slots.
pub const CHARACTER_CARDS: usize = 12;
/// Exact wire width of the retail equipped-character block.
pub const CHARACTER_BLOCK_BYTES: usize = 513;
/// Fixed guild-info tail width.
const GUILD_INFO_BYTES: usize = 277;

/// A distance in yards carried as its IEEE-754 bit pattern, so statistics records stay `Eq`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailYards(u32);

impl RetailYards {
    /// Wraps a distance; written to the wire bit for bit.
    #[must_use]
    pub const fn new(yards: f32) -> Self {
        Self(yards.to_bits())
    }

    /// The distance.
    #[must_use]
    pub const fn get(self) -> f32 {
        f32::from_bits(self.0)
    }
}

/// Retail cumulative player statistics.
///
/// The client renders several of these directly, so the named fields are the ones worth
/// getting right; every remaining byte in the block is deliberately zero.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailPlayerStatistics {
    /// Lifetime shots.
    pub total_shots: u32,
    /// Lifetime putts.
    pub total_putts: u32,
    /// Lifetime play time in seconds.
    pub play_time_seconds: u32,
    /// Lifetime time spent on shots in seconds.
    pub shot_time_seconds: u32,
    /// Longest drive ever.
    pub longest_drive: RetailYards,
    /// Lifetime Pangya-timed shots.
    pub pangya_shots: u32,
    /// Lifetime shot timeouts.
    pub timeouts: u32,
    /// Lifetime out-of-bounds shots.
    pub out_of_bounds: u32,
    /// Lifetime ball travel in yards.
    pub total_distance: u32,
    /// Lifetime holes.
    pub total_holes: u32,
    /// Lifetime holes left unfinished.
    pub unfinished_holes: u32,
    /// Lifetime hole-in-ones.
    pub hole_in_ones: u32,
    /// Lifetime bunker shots; the block's only `u2`.
    pub bunkers: u16,
    /// Lifetime fairways hit.
    pub fairways: u32,
    /// Lifetime albatrosses.
    pub albatrosses: u32,
    /// Lifetime holes finished with a putt.
    pub putt_ins: u32,
    /// Longest holed putt ever.
    pub longest_putt: RetailYards,
    /// Longest chip-in ever.
    pub longest_chip_in: RetailYards,
    /// Accumulated experience.
    pub experience: u32,
    /// Current level.
    pub level: u8,
    /// Sum of final scores; under par is negative.
    pub total_score: i32,
    /// Completed games, used by the client's quit-rate display.
    pub games_played: u32,
    /// Abandoned games, the other half of the quit rate.
    pub games_quit: u32,
    /// Current pang balance.
    pub pang: u64,
}

impl RetailPlayerStatistics {
    /// Encodes the packetdoc user-statistic body for profile fan-out packets.
    pub fn encode_data(&self, writer: &mut PacketWriter) {
        let start = writer.as_slice().len();
        writer.u32_le(self.total_shots);
        writer.u32_le(self.total_putts);
        writer.u32_le(self.play_time_seconds);
        writer.u32_le(self.shot_time_seconds);
        writer.f32_le(self.longest_drive.get());
        writer.u32_le(self.pangya_shots);
        writer.u32_le(self.timeouts);
        writer.u32_le(self.out_of_bounds);
        writer.u32_le(self.total_distance);
        writer.u32_le(self.total_holes);
        writer.u32_le(self.unfinished_holes);
        writer.u32_le(self.hole_in_ones);
        writer.u16_le(self.bunkers);
        writer.u32_le(self.fairways);
        writer.u32_le(self.albatrosses);
        writer.u32_le(0); // `mad_conduta`, never sent filled (SuperSS `pangya_game_st.h:730`)
        writer.u32_le(self.putt_ins);
        writer.f32_le(self.longest_putt.get());
        writer.f32_le(self.longest_chip_in.get());
        writer.u32_le(self.experience);
        writer.u8(self.level);
        writer.u64_le(self.pang);
        writer.u32_le(self.total_score as u32);
        writer.bytes(&[0; 5]);
        writer.u8(0);
        for _ in 0..6 {
            writer.u64_le(0);
        }
        writer.u32_le(self.games_played);
        writer.u32_le(0); // team holes
        writer.u32_le(0); // team wins
        writer.u32_le(0); // team games
        for _ in 0..5 {
            writer.u32_le(0); // ladder point/hole/win/lose/draw
        }
        writer.u32_le(0); // combo current streak
        writer.u32_le(0); // combo best streak
        writer.u32_le(self.games_quit);
        writer.u32_le(0); // Pang won in battle
        for _ in 0..5 {
            writer.u32_le(0);
        }
        writer.bytes(&[0; 10]);
        writer.u32_le(0);
        writer.bytes(&[0; 8]);
        debug_assert_eq!(writer.as_slice().len() - start, PLAYER_STATISTICS_BYTES);
    }
}

/// Course-record slots the statistics frame always carries.
pub const STATISTICS_COURSE_SLOTS: usize = 12;

/// Player statistics, server opcode `0x0045`.
///
/// Sent to each player as part of starting a hole, between the roster and the match plan. The
/// client answers `0x000E` expecting it: without it the per-player record it builds the hole
/// from is never completed.
///
/// The twelve course slots are the "no record" form. Each is one signed byte, and `-1` means
/// the slot is empty, so the whole tail is `0xff` twelve times and no record bodies follow.
///
/// # Provenance
///
/// `pangbox/packetdoc` (`gameservice/server/0045.ksy`: `user_statistic_data`, then
/// `user_statistic_data_ext`, then twelve `course_stat_slot`s whose body is present only when
/// the leading `s1` is not `-1`; documented there as a response to "GameService Client 0x000E
/// Game Start"), and `Acrisio-Filho/SuperSS-Dev`
/// (`Server Lib/Game Server/GAME/game.cpp` `Game::sendUpdateInfoAndMapStatistics`, which for
/// its `-1` option writes `UserInfo`, `TrofelInfo`, then `addInt64(-1)` and `addInt32(-1)` —
/// the same twelve `0xff` bytes).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailPlayerStatisticsReport {
    /// The statistics themselves.
    pub statistics: RetailPlayerStatistics,
}

impl EncodePacket for RetailPlayerStatisticsReport {
    const OPCODE: u16 = 0x0045;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        self.statistics.encode_data(writer);
        // The trophy block, written the same way the handover record writes it.
        writer.u16_le(1);
        writer.bytes(&[0; PLAYER_TROPHIES_BYTES - 4]);
        writer.u16_le(1);
        writer.bytes(&[0xff; STATISTICS_COURSE_SLOTS]);
        Ok(())
    }
}

/// Pang balance update, server opcode `0x0095`.
///
/// The lobby header reads its pang from this, not from the bootstrap statistics block, so an
/// account funded out of band shows zero until this is sent.
///
/// # Provenance
///
/// Type discriminant `273` selecting a `u4` status and a `u8` amount, from `pangbox/server`
/// (`game/packet/server.go` `ServerMoneyUpdate`, `UpdatePangBalanceData`), ISC licensed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailPangBalance {
    /// Current pang balance.
    pub pang: u64,
}

impl EncodePacket for RetailPangBalance {
    const OPCODE: u16 = 0x0095;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u16_le(273);
        writer.u32_le(0);
        let pang =
            u32::try_from(self.pang).map_err(|_| PacketEncodeError::Invalid { field: "pang" })?;
        writer.u32_le(pang);
        writer.u32_le(0);
        Ok(())
    }
}

/// Level-up notice, server opcode `0x010F`: the client shows its level-up message.
///
/// # Provenance
///
/// `u32` status (zero), `u8` levels gained, `u8` new level: SuperSS-Dev `player::addExp`
/// (`Server Lib/Game Server/SESSION/player.cpp:182-190`). K4T `GPlayer.SendLevelUp`
/// (`Src/Py_Game/Py_Game/Client/GPlayerPackets.cs:394-410`) writes the same shape but puts the
/// new level in both bytes; SuperSS's count is used.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailLevelUp {
    /// Levels gained at once, at least one.
    pub gained: u8,
    /// The level reached.
    pub level: u8,
}

impl EncodePacket for RetailLevelUp {
    const OPCODE: u16 = 0x010f;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(0);
        writer.u8(self.gained);
        writer.u8(self.level);
        Ok(())
    }
}

/// Point ("cookie") balance, server opcode `0x0096`.
///
/// # Provenance
///
/// A single `u8`, from `pangbox/server` (`game/packet/server.go` `ServerPointsBalance`), ISC
/// licensed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailPointBalance {
    /// Current point balance.
    pub points: u64,
}

impl EncodePacket for RetailPointBalance {
    const OPCODE: u16 = 0x0096;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u64_le(self.points);
        Ok(())
    }
}

/// Retail per-course historical statistics.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailCourseStatistics {
    /// Course ordinal within the fixed 21-course table.
    pub course: u8,
}

impl RetailCourseStatistics {
    fn encode_body(&self, writer: &mut PacketWriter) {
        writer.u8(self.course);
        for _ in 0..6 {
            writer.u32_le(0); // strokes, putts, holes, fairway, hole-in-ones, unknown
        }
        writer.u32_le(0); // total score
        writer.u8(0); // best score
        writer.u64_le(0); // best Pang earned
        writer.u32_le(0); // character used for the best score
        writer.u8(0);
    }
}

/// Retail equipped-character block.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailCharacter {
    /// Catalog id.
    pub iff_id: u32,
    /// Inventory id.
    pub uid: u32,
    /// Selected hair colour.
    pub hair_color: u32,
    /// Catalog ids of fitted parts.
    pub part_iff_ids: [u32; CHARACTER_PARTS],
    /// Inventory ids of fitted parts.
    pub part_uids: [u32; CHARACTER_PARTS],
    /// Catalog ids of the rings in the five aux slots (`AuxPart.iff`), zero for an empty slot.
    /// The block carries no owned-row id for these (SuperSS-Dev `Projeto IOCP/TYPE/pangya_st.h:409`).
    pub aux_parts: [u32; CHARACTER_AUX_PARTS],
    /// Stat points: power, control, accuracy, spin, curve.
    pub stats: [u8; CHARACTER_STATS],
    /// Accumulated character mastery.
    pub mastery: u32,
    /// Card catalog id in each card slot 1–12 (block offset 465: character, caddie, then NPC
    /// cards; SuperSS-Dev `Projeto IOCP/TYPE/pangya_st.h:390-416`).
    pub cards: [u32; CHARACTER_CARDS],
}

/// Character blocks per `0x0070` roster chunk.
///
/// SuperSS-Dev splits the roster once `count * sizeof(CharacterInfo)` reaches
/// `MAX_BUFFER_PACKET - 100` (`Game Server/PACKET/packet_func_sv.cpp:5006`, `packet.h:25`, 10,000
/// bytes): nineteen 513-byte blocks is the most that fits.
pub const CHARACTER_ROSTER_CHUNK_ENTRIES: usize = 19;

impl RetailCharacter {
    /// Encodes this block alone, as one entry of the `0x0070` character roster container.
    ///
    /// PacketDoc `gameservice/server/0070.ksy` makes every roster entry a whole
    /// `user_character_data` block, which is also what SuperSS-Dev writes
    /// (`packet_func_sv.cpp:5011-5012`).
    #[must_use]
    pub fn roster_entry(&self) -> Vec<u8> {
        let mut writer = PacketWriter::default();
        self.encode_body(&mut writer);
        writer.into_inner()
    }

    pub(crate) fn encode_body(&self, writer: &mut PacketWriter) {
        let start = writer.as_slice().len();
        writer.u32_le(self.iff_id);
        writer.u32_le(self.uid);
        writer.u32_le(self.hair_color);
        for id in self.part_iff_ids {
            writer.u32_le(id);
        }
        for id in self.part_uids {
            writer.u32_le(id);
        }
        writer.bytes(&[0; 216]);
        for id in self.aux_parts {
            writer.u32_le(id);
        }
        writer.u32_le(0); // cut-in catalog id
        writer.bytes(&[0; 12]);
        for stat in self.stats {
            writer.u8(stat);
        }
        writer.u32_le(self.mastery);
        for card in self.cards {
            writer.u32_le(card);
        }
        debug_assert_eq!(writer.as_slice().len() - start, CHARACTER_BLOCK_BYTES);
    }
}

/// One caddie, SuperSS-Dev's 25-byte `CaddieInfo` (`Game Server/TYPE/pangya_game_st.h:1068-1085`)
/// and PacketDoc's `common/user_caddie_data.ksy`: id, typeid, parts typeid, level, experience,
/// rent flag, days left, parts days left, purchase flag, holiday notice. It is both a `0x0071`
/// roster entry and the handover's equipped-caddie block. A zeroed value encodes "no caddie".
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailCaddie {
    /// Inventory id.
    pub uid: u32,
    /// Catalog id.
    pub iff_id: u32,
    /// Equipped caddie part (`CaddieItem.iff`), zero for none.
    pub parts_iff_id: u32,
    /// Current level.
    pub level: u8,
    /// Accumulated experience.
    pub experience: u32,
    /// `1` a permanent caddie, `2` one whose monthly fee keeps it from its holiday
    /// (`item_manager.cpp:1011-1016`); zero for no caddie.
    pub rent_flag: u8,
    /// Whole days until the holiday, at least one while any time is left, zero once it began
    /// (`CaddieInfoEx::updateEndDate`, `pangya_game_st.h:1116-1125`).
    pub days_left: u16,
    /// Time left on the worn part. SuperSS-Dev counts it in hours, at least one while any time
    /// remains (`CaddieInfoEx::updatePartsEndDate`, `pangya_game_st.h:1095-1115`); K4T calls it
    /// days. The name is kept from that earlier reading.
    pub parts_days_left: u16,
    /// Bought rather than granted.
    pub purchased: bool,
    /// The player asked to be told before the holiday begins (client `0x006B`).
    pub holiday_notice: bool,
}

impl RetailCaddie {
    /// The 25-byte block, as a `0x0071` roster entry.
    #[must_use]
    pub fn roster_entry(&self) -> Vec<u8> {
        let mut writer = PacketWriter::default();
        self.encode_body(&mut writer);
        writer.into_inner()
    }

    fn encode_body(&self, writer: &mut PacketWriter) {
        writer.u32_le(self.uid);
        writer.u32_le(self.iff_id);
        writer.u32_le(self.parts_iff_id);
        writer.u8(self.level);
        writer.u32_le(self.experience);
        writer.u8(self.rent_flag);
        writer.u16_le(self.days_left);
        writer.u16_le(self.parts_days_left);
        writer.u8(u8::from(self.purchased));
        writer.u16_le(u16::from(self.holiday_notice));
    }
}

/// Identity fields the client shows in the lobby.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailPlayerIdentity {
    /// Authentication name.
    pub username: Vec<u8>,
    /// Display nickname.
    pub nickname: Vec<u8>,
    /// Per-connection identifier.
    pub connection_id: u32,
    /// Durable numeric account identifier.
    pub user_id: u32,
}

impl RetailPlayerIdentity {
    fn encode_body(&self, writer: &mut PacketWriter) -> Result<(), PacketEncodeError> {
        writer.fixed_nul(&self.username, 22)?;
        writer.fixed_nul(&self.nickname, 22)?;
        writer.fixed_nul(&[], 17)?; // guild name
        writer.fixed_nul(&[], 24)?; // guild image
        writer.u32_le(self.connection_id);
        writer.bytes(&[0; 12]);
        writer.u32_le(0);
        writer.u32_le(0);
        writer.u16_le(0);
        writer.bytes(&[0; 6]);
        writer.bytes(&[0; 16]);
        writer.fixed_nul(&[], 128)?; // global id
        writer.u32_le(self.user_id);
        Ok(())
    }
}

/// One player, whole.
///
/// The client reads this same record in two places: the handover reply that admits it to the
/// lobby, and the match roster that opens a versus hole. Upstream reuses one structure for
/// both (`pangbox/server` `pangya/player.go` `PlayerData`, carried by `PlayerMainData` in
/// `game/packet/server.go` and by `GamePlayer` in the same file), so this does too — a match
/// roster that describes players any less completely than the lobby does is one the client
/// cannot build its models from.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailPlayerData {
    /// Identity fields.
    pub identity: RetailPlayerIdentity,
    /// Cumulative statistics.
    pub statistics: RetailPlayerStatistics,
    /// Equipment selections.
    pub equipment: RetailEquipment,
    /// Equipped character.
    pub character: RetailCharacter,
    /// Equipped caddie.
    pub caddie: RetailCaddie,
    /// Equipped mascot, all zero for none (SuperSS-Dev `principal`, `packet_func_sv.cpp:6237`).
    pub mascot: RetailMascotInfo,
    /// Catalog id of the equipped club set.
    ///
    /// The client resolves the club models from this, not from the inventory id beside it. A
    /// zero here leaves it without a club set to draw from and it dies building the hole.
    pub club_set_iff_id: u32,
}

impl RetailPlayerData {
    pub(crate) fn encode_body(&self, writer: &mut PacketWriter) -> Result<(), PacketEncodeError> {
        self.identity.encode_body(writer)?;
        self.statistics.encode_data(writer);
        // Trophies: amateur 6..1 then pro 1..7, each gold/silver/bronze.
        writer.u16_le(1);
        writer.bytes(&[0; PLAYER_TROPHIES_BYTES - 4]);
        writer.u16_le(1);
        self.equipment.encode_body(writer);
        for _ in 0..HISTORY_SEASONS {
            for course in 0..HISTORY_COURSES {
                RetailCourseStatistics {
                    course: u8::try_from(course).unwrap_or(0),
                }
                .encode_body(writer);
            }
        }
        self.character.encode_body(writer);
        self.caddie.encode_body(writer);
        // `ClubSetInfo`: inventory id, catalog id, five stat slots, five enchant slots
        // (`Acrisio-Filho/SuperSS-Dev`, `Server Lib/Game Server/TYPE/pangya_game_st.h`).
        //
        // With the equipment block at its correct 116 bytes this lands the catalog id on entry
        // offset `0x2f2e`, which is where the client takes its hole-load lookup key from —
        // measured, by stamping every zero word of a roster entry with its own offset and
        // reading back the word the client keys on.
        writer.u32_le(self.equipment.club_set_uid);
        writer.u32_le(self.club_set_iff_id);
        for _ in 0..10 {
            writer.u16_le(0);
        }
        // `MascotInfo`, sixty-two bytes: id, catalog id, level, experience, a thirty-byte
        // message, a type, `SYSTEMTIME`, and a flag. All three independent references carry
        // the sixteen-byte time: `pangbox/server`'s `PlayerMascotData`, PacketDoc 0x0076's
        // 62-byte `user_entry_unknown_e`, and SuperSS-Dev's packed `MascotInfo`. Omitting it
        // makes the first player look plausible but starts every later roster entry sixteen
        // bytes early, so the client never constructs the second player's model.
        self.mascot.encode_body(writer)?;
        Ok(())
    }
}

/// Full retail handover reply, server opcode `0x0044` subtype `0x00`.
///
/// This is the packet that releases the client from its loading screen into the lobby.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HandoverReply {
    /// Server display name.
    pub server_name: Vec<u8>,
    /// The player being admitted.
    pub player: RetailPlayerData,
    /// Packed server time.
    pub server_time: [u8; 16],
    /// Feature-disable flags; `1 << 18` is the known-good baseline.
    pub disabled_features: u64,
}

impl HandoverReply {
    /// Feature-flag value the reference server uses.
    pub const DEFAULT_DISABLED_FEATURES: u64 = 1 << 18;
}

impl EncodePacket for HandoverReply {
    const OPCODE: u16 = 0x0044;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u8(0x00); // full-reply subtype
        writer.pstring(US852_SERVER_VERSION, MAX_BOOTSTRAP_STRING_BYTES)?;
        writer.pstring(&self.server_name, MAX_BOOTSTRAP_STRING_BYTES)?;
        // The room this player is in, ahead of the record itself: 0xffff means "none". It is
        // not part of the player record, which is why the match roster does not repeat it.
        writer.u16_le(0xffff);
        self.player.encode_body(writer)?;
        writer.bytes(&self.server_time);
        writer.u16_le(0);
        for _ in 0..3 {
            writer.u16_le(0); // papel shop
        }
        writer.u32_le(0);
        writer.u64_le(self.disabled_features);
        writer.u32_le(0); // login count
        writer.u32_le(0); // server flags
        writer.bytes(&[0; GUILD_INFO_BYTES]);
        Ok(())
    }
}

/// Packs a wall-clock instant into the sixteen-byte `SYSTEMTIME` the client reads.
///
/// Eight little-endian `u16` fields: year, month, day of week, day, hour, minute, second,
/// millisecond. A zeroed block is not a valid time — month zero and day zero name no date —
/// so anything the client converts back into a date from one gets nothing.
///
/// # Provenance
///
/// From `pangbox/server` (`pangya/systemtime.go`), ISC licensed.
#[must_use]
pub fn packed_system_time(unix_seconds: i64, millisecond: u16) -> [u8; 16] {
    let days = unix_seconds.div_euclid(86_400);
    let seconds_of_day = unix_seconds.rem_euclid(86_400);
    // 1970-01-01 was a Thursday, and day zero of the week is Sunday.
    let day_of_week = u16::try_from((days + 4).rem_euclid(7)).unwrap_or(0);
    let (year, month, day) = civil_from_days(days);
    let mut packed = [0_u8; 16];
    let fields = [
        year,
        month,
        day_of_week,
        day,
        u16::try_from(seconds_of_day / 3_600).unwrap_or(0),
        u16::try_from((seconds_of_day / 60) % 60).unwrap_or(0),
        u16::try_from(seconds_of_day % 60).unwrap_or(0),
        millisecond,
    ];
    for (slot, field) in packed.as_chunks_mut::<2>().0.iter_mut().zip(fields) {
        *slot = field.to_le_bytes();
    }
    packed
}

/// Converts a count of days since the Unix epoch into a civil year, month and day.
///
/// Howard Hinnant's `civil_from_days`, shifted to an era beginning on 0000-03-01 so that the
/// leap day falls at the end of a year and needs no special case.
fn civil_from_days(days: i64) -> (u16, u16, u16) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let day_of_era = shifted.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (
        u16::try_from(year).unwrap_or(0),
        u16::try_from(month).unwrap_or(0),
        u16::try_from(day).unwrap_or(0),
    )
}
