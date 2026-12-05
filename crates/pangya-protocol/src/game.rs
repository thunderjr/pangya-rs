#![allow(missing_docs)]

use crate::{
    CompatibilityProfile, DecodePacket, EncodePacket, PacketDecodeError, PacketEncodeError,
    PacketReader, PacketWriter, UnknownBytes,
};
use zeroize::Zeroizing;

use std::fmt;

/// Maximum handover bearer bytes accepted by the synthetic GameService auth packet.
pub const MAX_GAME_HANDOVER_BYTES: usize = 128;
/// Maximum inventory records in one synthetic bootstrap segment.
pub const GAME_INVENTORY_SEGMENT_ITEMS: usize = 50;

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

fn require_end(reader: &mut PacketReader<'_>) -> Result<(), PacketDecodeError> {
    if reader.remaining() == 0 {
        Ok(())
    } else {
        Err(reader.invalid("synthetic packet has trailing bytes"))
    }
}

/// Builds the four-byte synthetic M3 GameService hello.
///
/// Only the behavioral property that the negotiated key is the final byte is treated as
/// locally attested. The preceding bytes and complete layout remain synthetic.
///
/// # Errors
/// Rejects transport keys outside `0x00..=0x0f`.
pub fn synthetic_game_hello(key: u8) -> Result<[u8; 4], PacketEncodeError> {
    if key > 0x0f {
        return Err(PacketEncodeError::Limit {
            field: "transport key",
            actual: usize::from(key),
            maximum: 15,
        });
    }
    Ok([0, 0, 0, key])
}

/// Builds the nine-byte U.S. 852 retail GameService hello.
///
/// Unlike the synthetic four-byte hello this is the layout a real client parses: eight
/// source-observed constant bytes followed by the negotiated transport key. A real U.S. 852
/// client that receives the shorter synthetic hello instead reads the following frame at the
/// wrong offset and drops the connection, which it reports on its server list as
/// "Server is full".
///
/// # Provenance
///
/// Constants adapted from `pangbox/server` (`game/server/auth.go`, `game/packet/server.go`
/// `ConnectMessage`), ISC licensed. The hello is written unframed, exactly these bytes.
///
/// # Errors
/// Rejects transport keys outside `0x00..=0x0f`.
pub fn us852_game_hello(key: u8) -> Result<[u8; 9], PacketEncodeError> {
    if key > 0x0f {
        return Err(PacketEncodeError::Limit {
            field: "transport key",
            actual: usize::from(key),
            maximum: 15,
        });
    }
    Ok([0x00, 0x06, 0x00, 0x00, 0x3f, 0x00, 0x01, 0x01, key])
}

/// Synthetic minimal GameService auth packet, client opcode `0x0002`.
#[derive(Clone, Eq, PartialEq)]
pub struct GameAuth {
    /// Untrusted claimed account ID; authoritative identity comes only from handover consume.
    pub claimed_account_id: u64,
    /// Secret login-to-game bearer.
    pub handover: Zeroizing<Vec<u8>>,
}

impl std::fmt::Debug for GameAuth {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("GameAuth")
            .field("claimed_account_id", &self.claimed_account_id)
            .field("handover", &"<redacted>")
            .finish()
    }
}

impl DecodePacket for GameAuth {
    const OPCODE: u16 = 0x0002;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let claimed_account_id = reader.u64_le()?;
        let handover = Zeroizing::new(reader.pstring(MAX_GAME_HANDOVER_BYTES)?.to_vec());
        require_end(reader)?;
        Ok(Self {
            claimed_account_id,
            handover,
        })
    }
}

/// Synthetic minimal channel selection packet, client opcode `0x0004`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SelectChannel {
    /// Locally configured synthetic channel ID.
    pub channel_id: u32,
}

impl DecodePacket for SelectChannel {
    const OPCODE: u16 = 0x0004;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let channel_id = reader.u32_le()?;
        require_end(reader)?;
        Ok(Self { channel_id })
    }
}

/// U.S. 852 retail sub-server (channel) selection, client opcode `0x0004`.
///
/// # Provenance
///
/// Layout from the vendored PacketDoc `gameservice/client/0004.ksy`: a single `u1` sub-server ID,
/// where the synthetic [`SelectChannel`] carries a `u32`. A real client sends the one-byte form.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailSelectChannel {
    /// Sub-server identifier from the advertised channel list.
    pub sub_server_id: u8,
}

impl DecodePacket for RetailSelectChannel {
    const OPCODE: u16 = 0x0004;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let sub_server_id = reader.u8()?;
        require_end(reader)?;
        Ok(Self { sub_server_id })
    }
}

/// U.S. 852 retail sub-server connect response, server opcode `0x004e`.
///
/// # Provenance
///
/// Layout from the vendored PacketDoc `gameservice/server/004e.ksy`: a single `u1`, documented as
/// only ever witnessed as `0x01`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailChannelJoined;

impl EncodePacket for RetailChannelJoined {
    const OPCODE: u16 = 0x004e;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u8(0x01);
        Ok(())
    }
}

/// Empty U.S. 852 retail server-list request, client opcode `0x0043`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailServerListRequest;

impl DecodePacket for RetailServerListRequest {
    const OPCODE: u16 = 0x0043;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        require_end(reader)?;
        Ok(Self)
    }
}

/// A server advertised by retail GameService `0x009f`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailServerEntry {
    pub name: Vec<u8>,
    pub id: u32,
    pub user_max: u32,
    pub user_count: u32,
    pub ip: Vec<u8>,
    pub port: u16,
    pub unknown_c: UnknownBytes<2>,
    pub flags: UnknownBytes<2>,
    pub unknown_d: UnknownBytes<14>,
    pub icon: u16,
}

/// A sub-server advertised by retail GameService `0x009f`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailSubServerEntry {
    pub name: Vec<u8>,
    pub unknown_a: UnknownBytes<47>,
    pub id: u8,
    pub unknown_b: UnknownBytes<8>,
}

/// U.S. 852 GameService server and sub-server list, server opcode `0x009f`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailServerList {
    pub servers: Vec<RetailServerEntry>,
    pub sub_servers: Vec<RetailSubServerEntry>,
}

impl EncodePacket for RetailServerList {
    const OPCODE: u16 = 0x009f;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        if self.servers.len() > 255 || self.sub_servers.len() > 255 {
            return Err(PacketEncodeError::Limit {
                field: "server list count",
                actual: self.servers.len().max(self.sub_servers.len()),
                maximum: 255,
            });
        }
        writer.u8(self.servers.len() as u8);
        for server in &self.servers {
            writer.fixed_nul(&server.name, 40)?;
            writer.u32_le(server.id);
            writer.u32_le(server.user_max);
            writer.u32_le(server.user_count);
            writer.fixed_nul(&server.ip, 18)?;
            writer.u16_le(server.port);
            writer.bytes(&server.unknown_c.0);
            writer.bytes(&server.flags.0);
            writer.bytes(&server.unknown_d.0);
            writer.u16_le(server.icon);
        }
        writer.u8(self.sub_servers.len() as u8);
        for server in &self.sub_servers {
            writer.fixed_nul(&server.name, 21)?;
            writer.bytes(&server.unknown_a.0);
            writer.u8(server.id);
            writer.bytes(&server.unknown_b.0);
        }
        Ok(())
    }
}

/// Retail client `0x0083` channel transition request used while already in a session.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailSubServerConnect {
    pub sub_server_id: u8,
}

impl DecodePacket for RetailSubServerConnect {
    const OPCODE: u16 = 0x0083;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let sub_server_id = reader.u8()?;
        require_end(reader)?;
        Ok(Self { sub_server_id })
    }
}

/// Retail client `0x0119` request for a destination-server session key.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailNewSessionKeyRequest {
    pub server_id: u32,
}

impl DecodePacket for RetailNewSessionKeyRequest {
    const OPCODE: u16 = 0x0119;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let server_id = reader.u32_le()?;
        require_end(reader)?;
        Ok(Self { server_id })
    }
}

/// Retail GameService `0x01d4` response. The bearer is redacted in diagnostics and zeroized on drop.
#[derive(Clone, Eq, PartialEq)]
pub struct RetailNewSessionKey {
    pub unknown: UnknownBytes<4>,
    pub session_key: Zeroizing<Vec<u8>>,
}

impl fmt::Debug for RetailNewSessionKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RetailNewSessionKey")
            .field("unknown", &self.unknown)
            .field("session_key", &"<redacted>")
            .finish()
    }
}

impl EncodePacket for RetailNewSessionKey {
    const OPCODE: u16 = 0x01d4;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.bytes(&self.unknown.0);
        writer.pstring(&self.session_key, MAX_GAME_HANDOVER_BYTES)
    }
}

/// Empty retail client request for server time, opcode `0x005c`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailServerTimeRequest;

impl DecodePacket for RetailServerTimeRequest {
    const OPCODE: u16 = 0x005c;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        require_end(reader)?;
        Ok(Self)
    }
}

/// Retail server-time response (`0x00ba`) to client request `0x005c`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailServerTime {
    pub year: u16,
    pub month: u16,
    pub weekday: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
    pub second: u16,
    pub millisecond: u16,
}

impl EncodePacket for RetailServerTime {
    const OPCODE: u16 = 0x00ba;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        for value in [
            self.year,
            self.month,
            self.weekday,
            self.day,
            self.hour,
            self.minute,
            self.second,
            self.millisecond,
        ] {
            writer.u16_le(value);
        }
        Ok(())
    }
}

/// U.S. 852 retail login-bonus claim request, client opcode `0x016f`.
pub const RETAIL_LOGIN_BONUS_CLAIM_OPCODE: u16 = 0x016f;

/// U.S. 852 retail login-bonus claim request, client opcode `0x016f`.
///
/// # Provenance
///
/// Layout from the vendored PacketDoc `gameservice/client/016f.ksy`: no payload. The client sends
/// this only after `0x0248` advertises an unclaimed reward.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailLoginBonusClaimRequest;

impl DecodePacket for RetailLoginBonusClaimRequest {
    const OPCODE: u16 = RETAIL_LOGIN_BONUS_CLAIM_OPCODE;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        require_end(reader)?;
        Ok(Self)
    }
}

/// U.S. 852 retail login-bonus status request, client opcode `0x016e`.
///
/// # Provenance
///
/// Layout from the vendored PacketDoc `gameservice/client/016e.ksy`: no payload. Documented as
/// always following the sub-server connect, which is where a real client sends it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailLoginBonusRequest;

impl DecodePacket for RetailLoginBonusRequest {
    const OPCODE: u16 = 0x016e;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        require_end(reader)?;
        Ok(Self)
    }
}

/// U.S. 852 retail login-bonus status response, server opcode `0x0248`.
///
/// # Provenance
///
/// Layout from the vendored PacketDoc `gameservice/server/0248.ksy`: four opaque bytes, a
/// collected flag, current item and quantity, then a flag-selected 12-byte union. The
/// uncollected branch is eight opaque bytes plus the current calendar day; the collected branch
/// is the next item, quantity, and calendar day.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetailLoginBonusStatus {
    /// The current day's reward is available to claim.
    Uncollected {
        /// PacketDoc's unclassified prefix.
        unknown_a: [u8; 4],
        /// Current catalog item.
        current_item_id: u32,
        /// Current item quantity.
        current_item_quantity: u32,
        /// PacketDoc's unclassified current-branch padding.
        padding_a: [u8; 8],
        /// One-based calendar day for this reward.
        current_bonus_day: u32,
    },
    /// The current day's reward has been claimed; show the next reward preview.
    Collected {
        /// PacketDoc's unclassified prefix.
        unknown_a: [u8; 4],
        /// Current catalog item.
        current_item_id: u32,
        /// Current item quantity.
        current_item_quantity: u32,
        /// Next catalog item.
        future_item_id: u32,
        /// Next item quantity.
        future_item_quantity: u32,
        /// One-based calendar day for the next reward.
        future_bonus_day: u32,
    },
}

impl DecodePacket for RetailLoginBonusStatus {
    const OPCODE: u16 = 0x0248;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let unknown_a = reader.array()?;
        let collected = reader.u8()?;
        let current_item_id = reader.u32_le()?;
        let current_item_quantity = reader.u32_le()?;
        let status = match collected {
            0 => Self::Uncollected {
                unknown_a,
                current_item_id,
                current_item_quantity,
                padding_a: reader.array()?,
                current_bonus_day: reader.u32_le()?,
            },
            1 => Self::Collected {
                unknown_a,
                current_item_id,
                current_item_quantity,
                future_item_id: reader.u32_le()?,
                future_item_quantity: reader.u32_le()?,
                future_bonus_day: reader.u32_le()?,
            },
            _ => return Err(reader.invalid("login bonus collected flag must be 0 or 1")),
        };
        require_end(reader)?;
        Ok(status)
    }
}

impl EncodePacket for RetailLoginBonusStatus {
    const OPCODE: u16 = 0x0248;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        match self {
            Self::Uncollected {
                unknown_a,
                current_item_id,
                current_item_quantity,
                padding_a,
                current_bonus_day,
            } => {
                writer.bytes(unknown_a);
                writer.u8(0);
                writer.u32_le(*current_item_id);
                writer.u32_le(*current_item_quantity);
                writer.bytes(padding_a);
                writer.u32_le(*current_bonus_day);
            }
            Self::Collected {
                unknown_a,
                current_item_id,
                current_item_quantity,
                future_item_id,
                future_item_quantity,
                future_bonus_day,
            } => {
                writer.bytes(unknown_a);
                writer.u8(1);
                writer.u32_le(*current_item_id);
                writer.u32_le(*current_item_quantity);
                writer.u32_le(*future_item_id);
                writer.u32_le(*future_item_quantity);
                writer.u32_le(*future_bonus_day);
            }
        }
        Ok(())
    }
}

/// U.S. 852 retail login-bonus claim response, server opcode `0x0249`.
///
/// # Provenance
///
/// Layout from the vendored PacketDoc `gameservice/server/0249.ksy`: five opaque bytes followed
/// by current and future item/quantity pairs and the current calendar day.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailLoginBonusClaimResponse {
    /// PacketDoc's unclassified prefix.
    pub unknown_a: [u8; 5],
    /// Claimed catalog item.
    pub current_item_id: u32,
    /// Claimed quantity.
    pub current_item_quantity: u32,
    /// Next catalog item preview.
    pub future_item_id: u32,
    /// Next item quantity preview.
    pub future_item_quantity: u32,
    /// One-based calendar day just claimed.
    pub current_bonus_day: u32,
}

impl DecodePacket for RetailLoginBonusClaimResponse {
    const OPCODE: u16 = 0x0249;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let response = Self {
            unknown_a: reader.array()?,
            current_item_id: reader.u32_le()?,
            current_item_quantity: reader.u32_le()?,
            future_item_id: reader.u32_le()?,
            future_item_quantity: reader.u32_le()?,
            current_bonus_day: reader.u32_le()?,
        };
        require_end(reader)?;
        Ok(response)
    }
}

impl EncodePacket for RetailLoginBonusClaimResponse {
    const OPCODE: u16 = 0x0249;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.bytes(&self.unknown_a);
        writer.u32_le(self.current_item_id);
        writer.u32_le(self.current_item_quantity);
        writer.u32_le(self.future_item_id);
        writer.u32_le(self.future_item_quantity);
        writer.u32_le(self.current_bonus_day);
        Ok(())
    }
}

/// U.S. 852 item grant status update, server opcode `0x0216`.
///
/// # Provenance
///
/// This is the PacketDoc `status_change_02_items_achievements_quests` form: one item change
/// inside the otherwise generic user-status update. The final 25 bytes remain explicitly opaque.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailLoginBonusItemGrant {
    /// UTC Unix time truncated to the wire's four-byte field.
    pub status_date_unix_time: u32,
    /// Catalog item id.
    pub item_id: u32,
    /// Inventory row id used as the status slot.
    pub inventory_slot: u32,
    /// Quantity before the grant.
    pub quantity_old: u32,
    /// Quantity after the grant.
    pub quantity_new: u32,
}

impl EncodePacket for RetailLoginBonusItemGrant {
    const OPCODE: u16 = 0x0216;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.status_date_unix_time);
        writer.u32_le(1);
        writer.u8(0x02);
        writer.u32_le(self.item_id);
        writer.u32_le(self.inventory_slot);
        writer.u32_le(0);
        writer.u32_le(self.quantity_old);
        writer.u32_le(self.quantity_new);
        writer.u32_le(self.quantity_new.saturating_sub(self.quantity_old));
        writer.bytes(&[0; 25]);
        Ok(())
    }
}

/// U.S. 852 retail post-channel-join notice, server opcode `0x01f6`.
///
/// # Provenance
///
/// Four zero bytes, from `pangbox/server` (`game/server/conn.go`, the `ClientJoinChannel` case),
/// ISC licensed, which sends it immediately after the sub-server connect response. Its meaning is
/// not established, so the bytes are carried verbatim rather than modelled.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailChannelJoinNotice;

impl EncodePacket for RetailChannelJoinNotice {
    const OPCODE: u16 = 0x01f6;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.bytes(&[0; 4]);
        Ok(())
    }
}

/// Session-level client opcodes a real U.S. 852 client sends that this server accepts and answers
/// with nothing.
///
/// These are documented in `pangbox/server` (`game/packet/client.go`) and handled there with an
/// empty case — the client neither expects nor waits for a reply. Accepting them explicitly keeps
/// the shipped `unknown_opcode_policy` meaningful: genuinely unrecognized opcodes still hit it,
/// rather than the whole lobby depending on a permissive policy.
///
/// Room and match opcodes are deliberately absent. Those have real state handlers, and silently
/// accepting one would hide a gap in them instead of surfacing it.
pub const RETAIL_ACCEPTED_SESSION_OPCODES: &[u16] = &[
    0x0007, // online status of another user
    0x0018, // typing indicator (decoded by GameService)
    0x0032, // idle status
    0x0033, // client-side exception report
    0x0038, // nickname change (safe refusal until economy is wired)
    0x003a, // report player chat (safe refusal)
    0x004f, // chat block state
    0x0054, // team chat
    0x0055, // whisper accept state (decoded by GameService)
    0x0066, // ticker notice
    0x0067, // ticker cookie check
    // 0x0065 is deliberately inert: PacketDoc says item_id, while SuperSS/K4T 852 sources
    // disagree with f32 velocity. No economy mutation or guessed 0x00c7 body is safe yet.
    0x0065, 0x0069, // chat macro set (decoded and persisted by GameService)
    0x0088, // unclassified / keep-alive reply collision
    0x008b, // messenger list request
    0x00a1, // enter web-link request; no safe response layout
    0x00a2, // leave web-link request; no safe response layout
    0x00f4, // keep-alive in the alternate 852 reference
    0x00c1, // unclassified
    0x00eb, // lounge enter request
    0x00fb, // web-key authentication; no safe response layout
    0x00fe, // documented by US852_SOCIAL as client-safe no-reply refusal
    0x0047, // rank-server address request; rank service is intentionally absent
    // Club Workshop Event: `luismk--Pangya-Server-Community` names these client opcodes
    // (`Server/GameServer/PangyaEnums/PacketGame.cs:816-818`) and registers no handler; no
    // reference defines a body or reply. Accepted so a client that sends one stays connected.
    0x0173, 0x0174, 0x0175,
];

/// U.S. 852 GameService request for the MessageService endpoint, client opcode `0x008b`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailMessageServerListRequest;
impl DecodePacket for RetailMessageServerListRequest {
    const OPCODE: u16 = 0x008b;
    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        require_end(reader)?;
        Ok(Self)
    }
}

/// U.S. 852 GameService MessageService endpoint response, server opcode `0x00fc`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailMessageServerList {
    /// Advertised message endpoints.
    pub servers: Vec<crate::MessageServerEntry>,
}
impl EncodePacket for RetailMessageServerList {
    const OPCODE: u16 = 0x00fc;
    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        if self.servers.len() > 255 {
            return Err(PacketEncodeError::Limit {
                field: "message server count",
                actual: self.servers.len(),
                maximum: 255,
            });
        }
        writer.u8(self.servers.len() as u8);
        for server in &self.servers {
            writer.fixed_nul(&server.name, 40)?;
            writer.u32_le(server.id);
            writer.u32_le(server.max_users);
            writer.u32_le(server.num_users);
            writer.fixed_nul(&server.ip_address, 18)?;
            writer.u16_le(server.port);
            writer.bytes(&server.unknown2.0);
            writer.bytes(&server.flags.0);
            writer.bytes(&server.unknown3.0);
            writer.u16_le(server.char_icon);
        }
        Ok(())
    }
}

/// Returns whether `opcode` is a session-level opcode this server accepts without replying.
#[must_use]
pub fn is_retail_accepted_session_opcode(opcode: u16) -> bool {
    RETAIL_ACCEPTED_SESSION_OPCODES.contains(&opcode)
}

/// Session opcodes for which this implementation deliberately keeps the authenticated client
/// alive but performs no state mutation. They are explicit refusals, not an accidental dispatch
/// fall-through, because the available references do not establish a safe response layout.
pub const RETAIL_EXPLICIT_SOCIAL_REFUSALS: &[u16] = &[
    0x0032, // AFK/idle state
    0x0038, // nickname change
    0x003a, // player report
    0x0054, // team chat
    0x0066, // ticker notice
    0x0067, // ticker cookie
    0x00a1, // enter web-link request; no safe response layout
    0x00a2, // leave web-link request; no safe response layout
    0x00c1, // conflicting web-cookie/my-room request
    0x00fb, // web-key authentication; no safe response layout
    0x00fe, // unclassified / documented safe refusal
    0x0047, // rank service is out of scope; refuse without inventing an address
];

/// Returns whether an opcode is handled as a client-safe, explicit social refusal.
#[must_use]
pub fn is_retail_explicit_social_refusal(opcode: u16) -> bool {
    RETAIL_EXPLICIT_SOCIAL_REFUSALS.contains(&opcode)
}

/// In-match client opcodes a real U.S. 852 client sends that are never refused by the
/// unknown-opcode policy, which would drop the connection mid-hole.
///
/// These are the cosmetic half of a hole. In a stroke match GameService decodes aim (`0x0013`),
/// power shot (`0x0015`), club (`0x0016`), item use (`0x0017`), comet relief (`0x0019`) and pause
/// (`0x0030`) and relays them to every participant (see `us852_match_relay.rs`), and validates
/// the meter input (`0x0014`) and the aiming-arrow sequence (`0x0042`), which no reference
/// answers. In Practice comet relief is answered to the player alone. The rest are accepted
/// without a reply because no reference answers them. None of them changes a stroke, a turn,
/// or a score.
///
/// The authoritative half — start, load, shot commit, shot sync, turn end, hole finish — is
/// deliberately absent: those have real handlers.
pub const RETAIL_ACCEPTED_MATCH_OPCODES: &[u16] = &[
    0x0006, // game end; after a settled stroke match it is recorded and answered with 0x0045
    0x000b, // channel equipment sync sent immediately after a Practice start
    0x000c, // the equipment this player is taking into the hole
    0x0013, // aim rotation
    0x0014, // power meter input
    0x0015, // power level
    0x0016, // club change
    0x0017, // item use
    0x0019, // comet relief drop
    0x001a, // the client's own hole info: par, tee and pin
    0x0022, // acknowledgement of the active-player announcement
    0x0030, // pause
    0x0037, // last player leaving the room
    0x0042, // aiming arrow
    // Equipment effect activations (issue #25, `us852_effects.rs`): handled in a stroke match,
    // accepted without a reply anywhere else.
    0x00e5, // cut-in animation; not answered until `CutinInfomation.iff` is parsed
    0x0138, // wing
    0x015c, // paws
    0x015d, // ring
    0x0171, // earcuff
    0x0180, // glove
    0x0181, // ring set terrain effect
    0x0196, 0x0197, 0x0198, 0x0199, // Japan-only ring effects
];

/// Returns whether `opcode` is an in-match opcode this server accepts without replying.
#[must_use]
pub fn is_retail_accepted_match_opcode(opcode: u16) -> bool {
    RETAIL_ACCEPTED_MATCH_OPCODES.contains(&opcode)
}

/// U.S. 852 retail first-shot acknowledgement, server opcode `0x0090`.
///
/// The client announces it is ready for the first shot of a hole and waits to be told to go.
/// The reply carries nothing; it is the fact of it that the client reads.
///
/// # Provenance
///
/// Opcode, empty body, and its use as the direct answer to client `0x0034` from
/// `pangbox/server` (`game/packet/server.go` `ServerPlayerFirstShotReady`,
/// `game/server/conn.go` `ClientFirstShotReady`), ISC licensed.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RetailFirstShotReady;

impl EncodePacket for RetailFirstShotReady {
    const OPCODE: u16 = 0x0090;

    fn encode(
        &self,
        _writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile.require_us852()?;
        Ok(())
    }
}

/// The client opcode [`RetailFirstShotReady`] answers.
pub const RETAIL_C2S_FIRST_SHOT_READY: u16 = 0x0034;

/// Recent-player slots in a [`RetailPlayerHistory`].
pub const RETAIL_RECENT_PLAYERS: usize = 5;
/// Bytes in one recent-player record: unknown `u32`, two 22-byte names, account `u32`.
pub const RETAIL_RECENT_PLAYER_BYTES: usize = 52;

/// Client-reported exception, client opcode `0x0033`.
///
/// The client sends this when its own error handler fires, carrying the message it would
/// otherwise only write to its crash log. It is the one channel through which a closed-source
/// client explains itself, so the server logs it rather than discarding it.
///
/// # Provenance
///
/// `pangbox/server` (`game/packet/client.go`, `0x0033: &ClientException{}`, whose body is a
/// single filler byte followed by a `PString` message) and `Acrisio-Filho/SuperSS-Dev`
/// (`Server Lib/Game Server/PACKET/packet_func_sv.cpp` `packet_func::packet033`, which routes
/// it to `requestExceptionClientMessage`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailClientException {
    /// The message, as the client wrote it.
    pub message: Vec<u8>,
}

/// Longest client exception message accepted.
pub const MAX_CLIENT_EXCEPTION_BYTES: usize = 512;

impl DecodePacket for RetailClientException {
    const OPCODE: u16 = 0x0033;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        let _empty = reader.u8()?;
        let message = reader.pstring(MAX_CLIENT_EXCEPTION_BYTES)?.to_vec();
        // Both primary references define only the filler byte and one PString. Their tails are
        // unspecified, so reject any bytes after the declared message rather than guessing an
        // extension that could hide a second frame or malformed data.
        require_end(reader)?;
        Ok(Self { message })
    }
}

impl RetailClientException {
    /// Renders the message for a log line: printable ASCII only, and bounded.
    ///
    /// The client controls every byte here, so it is sanitised rather than trusted. Control
    /// characters would let it forge log structure, and an unbounded string would let it
    /// flood the log.
    #[must_use]
    pub fn sanitized(&self) -> String {
        self.message
            .iter()
            .take(256)
            .map(|&byte| {
                if (0x20..0x7f).contains(&byte) {
                    char::from(byte)
                } else {
                    '.'
                }
            })
            .collect()
    }
}

/// U.S. 852 retail recent-player history request, client opcode `0x009c`.
///
/// # Provenance
///
/// No payload. Opcode and empty body from `pangbox/server` (`game/packet/client.go`
/// `ClientRequestPlayerHistory`), ISC licensed; the vendored PacketDoc `gameservice/client/009c.ksy`
/// documents the same empty request. A real client sends it right after entering a channel.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailPlayerHistoryRequest;

impl DecodePacket for RetailPlayerHistoryRequest {
    const OPCODE: u16 = 0x009c;

    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        check_decode_profile(profile, reader)?;
        require_end(reader)?;
        Ok(Self)
    }
}

/// U.S. 852 retail recent-player history, server opcode `0x010e`.
///
/// Five fixed slots, all zeroed: this server keeps no recent-opponent history, and an empty list is
/// the honest answer rather than inventing players.
///
/// # Provenance
///
/// Record shape from `pangbox/server` (`game/packet/server.go` `ServerPlayerHistory`, `RecentPlayer`),
/// ISC licensed, which sends the same zero-valued response. The vendored PacketDoc
/// `gameservice/server/010e.ksy` describes the identical 260 bytes as one record plus padding.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RetailPlayerHistory;

impl EncodePacket for RetailPlayerHistory {
    const OPCODE: u16 = 0x010e;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.bytes(&[0; RETAIL_RECENT_PLAYERS * RETAIL_RECENT_PLAYER_BYTES]);
        Ok(())
    }
}

/// One populated retail recent-player slot. PacketDoc orders this as unknown, two fixed names,
/// then account id; the two names are retained separately because the reference labels are
/// unresolved, and this implementation repeats the authoritative nickname.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailRecentPlayerSlot {
    pub account_id: u32,
    pub nickname: Vec<u8>,
    pub secondary_name: Vec<u8>,
    pub unknown: u32,
}

/// Retail recent-player history with bounded fixed slots, server opcode `0x010e`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RetailPlayerHistoryEntries {
    pub entries: Vec<RetailRecentPlayerSlot>,
}

impl EncodePacket for RetailPlayerHistoryEntries {
    const OPCODE: u16 = 0x010e;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        if self.entries.len() > RETAIL_RECENT_PLAYERS {
            return Err(PacketEncodeError::Limit {
                field: "recent players",
                actual: self.entries.len(),
                maximum: RETAIL_RECENT_PLAYERS,
            });
        }
        for entry in &self.entries {
            // PacketDoc's 010e record is unknown, nickname, secondary nickname, user id.
            writer.u32_le(entry.unknown);
            writer.fixed_nul(&entry.nickname, 22)?;
            writer.fixed_nul(&entry.secondary_name, 22)?;
            writer.u32_le(entry.account_id);
        }
        writer.bytes(&vec![
            0;
            (RETAIL_RECENT_PLAYERS - self.entries.len())
                * RETAIL_RECENT_PLAYER_BYTES
        ]);
        Ok(())
    }
}

/// Synthetic minimal player/profile bootstrap, server opcode `0x0070`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PlayerInfo {
    /// Authoritative account ID.
    pub account_id: u64,
    /// Persisted nickname bytes.
    pub nickname: Vec<u8>,
    /// Pang balance.
    pub pang: u64,
    /// Point balance.
    pub points: u64,
    /// Experience balance.
    pub experience: u64,
}

impl EncodePacket for PlayerInfo {
    const OPCODE: u16 = 0x0070;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u64_le(self.account_id);
        writer.pstring(&self.nickname, 64)?;
        writer.u64_le(self.pang);
        writer.u64_le(self.points);
        writer.u64_le(self.experience);
        Ok(())
    }
}

/// One synthetic character bootstrap record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CharacterBootstrap {
    /// Durable character ID.
    pub id: u64,
    /// Catalog type ID.
    pub type_id: u32,
}

/// Synthetic character list, server opcode `0x0072`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CharacterInfo {
    /// Bounded owned characters.
    pub characters: Vec<CharacterBootstrap>,
}

impl EncodePacket for CharacterInfo {
    const OPCODE: u16 = 0x0072;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.count_u16(self.characters.len(), 64)?;
        for character in &self.characters {
            writer.u64_le(character.id);
            writer.u32_le(character.type_id);
        }
        Ok(())
    }
}

/// One synthetic inventory bootstrap record.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct InventoryBootstrap {
    /// Durable inventory ID.
    pub id: u64,
    /// Catalog type ID.
    pub type_id: u32,
    /// Positive quantity.
    pub quantity: u32,
}

/// One segmented synthetic inventory packet, server opcode `0x0073`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InventorySegment {
    /// Zero-based segment index.
    pub segment_index: u16,
    /// Total segment count.
    pub segment_count: u16,
    /// At most 50 inventory records.
    pub items: Vec<InventoryBootstrap>,
}

impl EncodePacket for InventorySegment {
    const OPCODE: u16 = 0x0073;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        if self.segment_count == 0 || self.segment_index >= self.segment_count {
            return Err(PacketEncodeError::Limit {
                field: "inventory segment",
                actual: usize::from(self.segment_index),
                maximum: usize::from(self.segment_count.saturating_sub(1)),
            });
        }
        writer.u16_le(self.segment_index);
        writer.u16_le(self.segment_count);
        writer.count_u16(self.items.len(), GAME_INVENTORY_SEGMENT_ITEMS)?;
        for item in &self.items {
            writer.u64_le(item.id);
            writer.u32_le(item.type_id);
            writer.u32_le(item.quantity);
        }
        Ok(())
    }
}

/// Synthetic equipment selection, server opcode `0x004d`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct EquipmentInfo {
    /// Selected character ID.
    pub character_id: u64,
    /// Equipped club inventory ID, or zero.
    pub club_item_id: u64,
    /// Equipped ball inventory ID, or zero.
    pub ball_item_id: u64,
    /// Optimistic equipment version.
    pub version: u32,
}

impl EncodePacket for EquipmentInfo {
    const OPCODE: u16 = 0x004d;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u64_le(self.character_id);
        writer.u64_le(self.club_item_id);
        writer.u64_le(self.ball_item_id);
        writer.u32_le(self.version);
        Ok(())
    }
}

/// Synthetic channel entry acknowledgement, server opcode `0x004e`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChannelJoined {
    /// Entered synthetic channel ID.
    pub channel_id: u32,
}

impl EncodePacket for ChannelJoined {
    const OPCODE: u16 = 0x004e;

    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        check_encode_profile(profile)?;
        writer.u32_le(self.channel_id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_hello_key_is_final_byte_and_range_checked() {
        let hello = synthetic_game_hello(9).expect("hello");
        assert_eq!(hello.last(), Some(&9));
        assert!(synthetic_game_hello(16).is_err());
    }

    /// The retail hello's exact bytes and length are a compatibility surface: a real client that
    /// gets the shorter synthetic one reads the next frame at the wrong offset and disconnects.
    #[test]
    fn retail_game_hello_is_nine_source_observed_bytes_ending_in_the_key() {
        for key in 0..=0x0f_u8 {
            let hello = us852_game_hello(key).expect("hello");
            assert_eq!(
                hello,
                [0x00, 0x06, 0x00, 0x00, 0x3f, 0x00, 0x01, 0x01, key],
                "key {key}"
            );
        }
        assert_eq!(us852_game_hello(0).expect("hello").len(), 9);
        assert_ne!(
            us852_game_hello(0).expect("retail").len(),
            synthetic_game_hello(0).expect("synthetic").len(),
            "the two hellos must stay distinguishable by length"
        );
        assert!(us852_game_hello(0x10).is_err());
    }

    #[test]
    fn retail_login_bonus_status_preserves_both_reference_union_layouts() {
        let uncollected = RetailLoginBonusStatus::Uncollected {
            unknown_a: [1, 2, 3, 4],
            current_item_id: 0x1122_3344,
            current_item_quantity: 7,
            padding_a: [5; 8],
            current_bonus_day: 9,
        };
        let mut writer = PacketWriter::new();
        uncollected
            .encode(&mut writer, &CompatibilityProfile::US_852)
            .expect("encode");
        let bytes = writer.into_inner();
        assert_eq!(bytes.len(), 25);
        assert_eq!(bytes[4], 0);
        let decoded = RetailLoginBonusStatus::decode(
            &mut PacketReader::new(
                &bytes,
                crate::Direction::ServerToClient,
                crate::ServiceKind::Game,
                Some(0x0248),
            ),
            &CompatibilityProfile::US_852,
        )
        .expect("decode");
        assert_eq!(decoded, uncollected);

        let collected = RetailLoginBonusStatus::Collected {
            unknown_a: [0; 4],
            current_item_id: 1,
            current_item_quantity: 2,
            future_item_id: 3,
            future_item_quantity: 4,
            future_bonus_day: 5,
        };
        let mut writer = PacketWriter::new();
        collected
            .encode(&mut writer, &CompatibilityProfile::US_852)
            .expect("encode");
        let bytes = writer.into_inner();
        assert_eq!(bytes[4], 1);
        assert_eq!(
            RetailLoginBonusStatus::decode(
                &mut PacketReader::new(
                    &bytes,
                    crate::Direction::ServerToClient,
                    crate::ServiceKind::Game,
                    Some(0x0248),
                ),
                &CompatibilityProfile::US_852,
            )
            .expect("decode"),
            collected
        );
    }

    #[test]
    fn retail_login_bonus_claim_response_is_exact_25_byte_layout() {
        let response = RetailLoginBonusClaimResponse {
            unknown_a: [9; 5],
            current_item_id: 1,
            current_item_quantity: 2,
            future_item_id: 3,
            future_item_quantity: 4,
            current_bonus_day: 5,
        };
        let mut writer = PacketWriter::new();
        response
            .encode(&mut writer, &CompatibilityProfile::US_852)
            .expect("encode");
        let bytes = writer.into_inner();
        assert_eq!(bytes.len(), 5 + 4 * 5);
        assert_eq!(
            RetailLoginBonusClaimResponse::decode(
                &mut PacketReader::new(
                    &bytes,
                    crate::Direction::ServerToClient,
                    crate::ServiceKind::Game,
                    Some(0x0249),
                ),
                &CompatibilityProfile::US_852,
            )
            .expect("decode"),
            response
        );
    }

    /// An empty history is five zeroed slots, not an empty packet: the client reads a fixed
    /// number of fixed-width records.
    /// The allowlist exists so the unknown-opcode policy still means something. If a room or
    /// match opcode ever lands in it, a genuine gap in those handlers would be silently accepted.
    #[test]
    fn explicit_social_refusals_are_not_unknown_opcodes() {
        for opcode in RETAIL_EXPLICIT_SOCIAL_REFUSALS {
            assert!(is_retail_explicit_social_refusal(*opcode));
            assert!(is_retail_accepted_session_opcode(*opcode));
        }
    }

    #[test]
    fn accepted_session_opcodes_exclude_room_and_match_opcodes() {
        for opcode in RETAIL_ACCEPTED_SESSION_OPCODES {
            assert!(is_retail_accepted_session_opcode(*opcode));
        }
        for room_or_match in [
            0x0008_u16, 0x0009, 0x000a, 0x000d, 0x000f, 0x0011, 0x0012, 0x0031,
        ] {
            assert!(
                !is_retail_accepted_session_opcode(room_or_match),
                "{room_or_match:#06x} has a state handler and must not be silently accepted"
            );
        }
        assert!(!is_retail_accepted_session_opcode(GameAuth::OPCODE));
        assert!(!is_retail_accepted_session_opcode(SelectChannel::OPCODE));
    }

    #[test]
    fn retail_player_history_is_five_empty_slots() {
        let mut writer = PacketWriter::new();
        RetailPlayerHistory
            .encode(&mut writer, &CompatibilityProfile::US_852)
            .expect("encode");
        let bytes = writer.into_inner();
        assert_eq!(bytes.len(), 260);
        assert_eq!(
            bytes.len(),
            RETAIL_RECENT_PLAYERS * RETAIL_RECENT_PLAYER_BYTES
        );
        assert!(bytes.iter().all(|byte| *byte == 0));
    }

    #[test]
    fn retail_login_bonus_request_has_no_payload() {
        let mut reader = PacketReader::new(
            &[],
            crate::Direction::ClientToServer,
            crate::ServiceKind::Game,
            Some(RetailLoginBonusRequest::OPCODE),
        );
        assert!(
            RetailLoginBonusRequest::decode(&mut reader, &CompatibilityProfile::US_852).is_ok()
        );
        let mut trailing = PacketReader::new(
            &[0],
            crate::Direction::ClientToServer,
            crate::ServiceKind::Game,
            Some(RetailLoginBonusRequest::OPCODE),
        );
        assert!(
            RetailLoginBonusRequest::decode(&mut trailing, &CompatibilityProfile::US_852).is_err()
        );
    }

    #[test]
    fn inventory_segment_enforces_fifty_item_cap() {
        let packet = InventorySegment {
            segment_index: 0,
            segment_count: 1,
            items: vec![
                InventoryBootstrap {
                    id: 1,
                    type_id: 2,
                    quantity: 3,
                };
                51
            ],
        };
        let mut writer = PacketWriter::new();
        assert!(
            packet
                .encode(&mut writer, &CompatibilityProfile::US_852)
                .is_err()
        );
    }
}
