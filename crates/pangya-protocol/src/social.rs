//! U.S. 852 lobby/social packet contracts derived from PacketDoc and K4T.
#![allow(missing_docs)]

use crate::{
    CompatibilityProfile, DecodePacket, EncodePacket, PacketDecodeError, PacketEncodeError,
    PacketReader, PacketWriter,
};

const MAX_TEXT: usize = 128;
const MAX_NAME: usize = 64;
const MAX_ACTION: usize = 512;

fn profile_decode(
    profile: &CompatibilityProfile,
    reader: &PacketReader<'_>,
) -> Result<(), PacketDecodeError> {
    profile
        .require_us852()
        .map_err(|error| reader.invalid(error.to_string()))
}
fn profile_encode(profile: &CompatibilityProfile) -> Result<(), PacketEncodeError> {
    profile.require_us852().map_err(Into::into)
}
fn end(reader: &PacketReader<'_>) -> Result<(), PacketDecodeError> {
    if reader.remaining() == 0 {
        Ok(())
    } else {
        Err(reader.invalid("social packet has trailing bytes"))
    }
}
fn pstring(
    reader: &mut PacketReader<'_>,
    maximum: usize,
    field: &'static str,
) -> Result<Vec<u8>, PacketDecodeError> {
    let bytes = reader.pstring(maximum)?;
    if bytes.contains(&0) {
        return Err(reader.invalid(format!("{field} contains NUL")));
    }
    Ok(bytes.to_vec())
}
fn write_string(
    writer: &mut PacketWriter,
    bytes: &[u8],
    maximum: usize,
    field: &'static str,
) -> Result<(), PacketEncodeError> {
    if bytes.contains(&0) {
        return Err(PacketEncodeError::Invalid { field });
    }
    writer.pstring(bytes, maximum)
}

/// Retail lobby/room chat request, client opcode `0x0003`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GameChat {
    pub nickname: Vec<u8>,
    pub message: Vec<u8>,
}
impl GameChat {
    pub fn new(nickname: Vec<u8>, message: Vec<u8>) -> Self {
        Self { nickname, message }
    }
}
impl DecodePacket for GameChat {
    const OPCODE: u16 = 0x0003;
    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        profile_decode(profile, reader)?;
        // PacketDoc (`gameservice/client/0003.ksy`) puts four padding bytes before the two
        // strings; SuperSS `game_server::requestChat` reads the strings straight away and
        // tolerates NUL-terminated and trailing bytes. A real client's chat must never be
        // refused for its framing, so both layouts are accepted.
        let body = reader.unknown_tail();
        let parse = |at: usize| -> Option<(Vec<u8>, Vec<u8>, bool)> {
            let mut offset = at;
            let mut field = |maximum: usize| -> Option<Vec<u8>> {
                let length = usize::from(u16::from_le_bytes(
                    body.get(offset..offset + 2)?.try_into().ok()?,
                ));
                if length > maximum {
                    return None;
                }
                let raw = body.get(offset + 2..offset + 2 + length)?;
                offset += 2 + length;
                let text = raw.split(|byte| *byte == 0).next().unwrap_or_default();
                Some(text.to_vec())
            };
            let nickname = field(MAX_NAME)?;
            let message = field(MAX_TEXT)?;
            let exact = body[offset..].iter().all(|byte| *byte == 0);
            (!nickname.is_empty()).then_some((nickname, message, exact))
        };
        // Prefer the layout that accounts for the whole body; otherwise take whichever parses.
        let candidates = [parse(4), parse(0)];
        let (nickname, message, _) = candidates
            .iter()
            .flatten()
            .find(|(_, _, exact)| *exact)
            .or_else(|| candidates.iter().flatten().next())
            .cloned()
            .ok_or_else(|| reader.invalid("chat body has no nickname and message".to_owned()))?;
        Ok(Self { nickname, message })
    }
}
impl EncodePacket for GameChat {
    const OPCODE: u16 = 0x0003;
    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile_encode(profile)?;
        writer.bytes(&[0; 4]);
        write_string(writer, &self.nickname, MAX_NAME, "nickname")?;
        write_string(writer, &self.message, MAX_TEXT, "message")
    }
}
/// Retail global chat response, server opcode `0x0040`, subtype `0x00`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GameChatResponse {
    pub nickname: Vec<u8>,
    pub message: Vec<u8>,
}
impl EncodePacket for GameChatResponse {
    const OPCODE: u16 = 0x0040;
    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile_encode(profile)?;
        writer.u8(0);
        write_string(writer, &self.nickname, MAX_NAME, "nickname")?;
        write_string(writer, &self.message, MAX_TEXT, "message")
    }
}
/// Retail whisper request, client opcode `0x002A`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Whisper {
    pub nickname: Vec<u8>,
    pub message: Vec<u8>,
}
impl Whisper {
    pub fn new(nickname: Vec<u8>, message: Vec<u8>) -> Self {
        Self { nickname, message }
    }
}
impl DecodePacket for Whisper {
    const OPCODE: u16 = 0x002a;
    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        profile_decode(profile, reader)?;
        let nickname = pstring(reader, MAX_NAME, "nickname")?;
        let message = pstring(reader, MAX_TEXT, "message")?;
        end(reader)?;
        Ok(Self { nickname, message })
    }
}
impl EncodePacket for Whisper {
    const OPCODE: u16 = 0x002a;
    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile_encode(profile)?;
        write_string(writer, &self.nickname, MAX_NAME, "nickname")?;
        write_string(writer, &self.message, MAX_TEXT, "message")
    }
}
/// Retail whisper response, server opcode `0x0084`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WhisperResponse {
    pub status: u8,
    pub nickname: Vec<u8>,
    pub message: Vec<u8>,
}
impl EncodePacket for WhisperResponse {
    const OPCODE: u16 = 0x0084;
    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile_encode(profile)?;
        // 0/1 are delivery/result statuses; 4 (blocked) and 5 (offline) are
        // documented refusal statuses and are still valid response packets. The
        // retail client stays in the lobby after either response.
        if !matches!(self.status, 0 | 1 | 4 | 5) {
            return Err(PacketEncodeError::Invalid {
                field: "whisper status",
            });
        }
        writer.u8(self.status);
        write_string(writer, &self.nickname, MAX_NAME, "nickname")?;
        write_string(writer, &self.message, MAX_TEXT, "message")
    }
}
/// Retail whisper refusal response, server opcode `0x0040`.
///
/// SuperSS emits refusal statuses 4 (target blocks whispers) and 5 (target is offline) on the
/// message-data opcode with only the target pstring; successful delivery uses `0x0084`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WhisperRefusalResponse {
    pub status: u8,
    pub nickname: Vec<u8>,
}
impl EncodePacket for WhisperRefusalResponse {
    const OPCODE: u16 = 0x0040;
    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile_encode(profile)?;
        if !matches!(self.status, 4 | 5) {
            return Err(PacketEncodeError::Invalid {
                field: "whisper refusal status",
            });
        }
        writer.u8(self.status);
        write_string(writer, &self.nickname, MAX_NAME, "nickname")
    }
}

/// Retail typing indicator, client opcode `0x0018`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TypingIndicator {
    pub typing: bool,
}
impl DecodePacket for TypingIndicator {
    const OPCODE: u16 = 0x0018;
    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        profile_decode(profile, reader)?;
        let value = reader.i16_le()?;
        end(reader)?;
        match value {
            1 => Ok(Self { typing: true }),
            -1 => Ok(Self { typing: false }),
            _ => Err(reader.invalid("typing indicator is not 1 or -1")),
        }
    }
}
impl EncodePacket for TypingIndicator {
    const OPCODE: u16 = 0x0018;
    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile_encode(profile)?;
        writer.i16_le(if self.typing { 1 } else { -1 });
        Ok(())
    }
}
/// Retail typing response, server opcode `0x005D`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TypingIndicatorResponse {
    pub connection_id: u32,
    pub typing: bool,
}
impl EncodePacket for TypingIndicatorResponse {
    const OPCODE: u16 = 0x005d;
    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile_encode(profile)?;
        writer.u32_le(self.connection_id);
        writer.i16_le(if self.typing { 1 } else { -1 });
        Ok(())
    }
}
/// Retail lounge action request, client opcode `0x0063`. Payload is retained opaque so all
/// K4T action subtypes (rotation, appear, posture, move, animation, effects) relay exactly.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LoungeAction {
    pub action_type: u8,
    pub action_payload: Vec<u8>,
}
impl LoungeAction {
    pub fn emote(value: Vec<u8>) -> Self {
        Self {
            action_type: 7,
            action_payload: value,
        }
    }
}
impl DecodePacket for LoungeAction {
    const OPCODE: u16 = 0x0063;
    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        profile_decode(profile, reader)?;
        let action_type = reader.u8()?;
        if reader.remaining() > MAX_ACTION {
            return Err(reader.invalid("lounge action exceeds bound"));
        }
        let action_payload = reader.unknown_tail().to_vec();
        Ok(Self {
            action_type,
            action_payload,
        })
    }
}
impl EncodePacket for LoungeAction {
    const OPCODE: u16 = 0x0063;
    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile_encode(profile)?;
        if self.action_payload.len() > MAX_ACTION {
            return Err(PacketEncodeError::Limit {
                field: "lounge action",
                actual: self.action_payload.len(),
                maximum: MAX_ACTION,
            });
        }
        writer.u8(self.action_type);
        writer.bytes(&self.action_payload);
        Ok(())
    }
}
/// Retail lounge action announcement, server opcode `0x00C4`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LoungeActionResponse {
    pub connection_id: u32,
    pub action: LoungeAction,
}
impl LoungeActionResponse {
    pub fn new(connection_id: u32, payload: Vec<u8>) -> Self {
        let action_type = payload.first().copied().unwrap_or(0);
        Self {
            connection_id,
            action: LoungeAction {
                action_type,
                action_payload: payload.get(1..).unwrap_or_default().to_vec(),
            },
        }
    }
}
impl DecodePacket for LoungeActionResponse {
    const OPCODE: u16 = 0x00c4;
    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        profile_decode(profile, reader)?;
        let connection_id = reader.u32_le()?;
        let action_type = reader.u8()?;
        if reader.remaining() > MAX_ACTION {
            return Err(reader.invalid("lounge action exceeds bound"));
        }
        let action_payload = reader.unknown_tail().to_vec();
        Ok(Self {
            connection_id,
            action: LoungeAction {
                action_type,
                action_payload,
            },
        })
    }
}
impl EncodePacket for LoungeActionResponse {
    const OPCODE: u16 = 0x00c4;
    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile_encode(profile)?;
        writer.u32_le(self.connection_id);
        writer.u8(self.action.action_type);
        writer.bytes(&self.action.action_payload);
        Ok(())
    }
}
/// Retail chat macro update, client opcode `0x0069`; nine fixed 64-byte slots.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MacroUpdate {
    pub values: [Vec<u8>; 9],
}
impl MacroUpdate {
    pub fn new(values: [Vec<u8>; 9]) -> Self {
        Self { values }
    }
}
impl DecodePacket for MacroUpdate {
    const OPCODE: u16 = 0x0069;
    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        profile_decode(profile, reader)?;
        let values: [Result<Vec<u8>, PacketDecodeError>; 9] =
            std::array::from_fn(|_| reader.fixed_nul(64).map(<[u8]>::to_vec));
        let values: [Vec<u8>; 9] = values
            .into_iter()
            .collect::<Result<Vec<_>, _>>()?
            .try_into()
            .map_err(|_| reader.invalid("macro count"))?;
        end(reader)?;
        Ok(Self { values })
    }
}
impl EncodePacket for MacroUpdate {
    const OPCODE: u16 = 0x0069;
    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile_encode(profile)?;
        for value in &self.values {
            writer.fixed_nul(value, 64)?;
        }
        Ok(())
    }
}
/// Retail user-status request, client opcode `0x0007`.
///
/// The US client sends it from the gift dialog to check the recipient (K4T
/// `PLAYER_CHECK_USER_FOR_GIFT`, `K4T--Py_Source_US/Src/Py_Game/Py_Game/Client/GPlayer.cs:350-353`).
/// The leading byte is `1` for a friend-list pick and `0` for a typed name; K4T accepts both and
/// answers "not found" for any other value (`Functions/MailBoxCoreSystem.cs:311-361`), and SuperSS
/// only logs a non-zero value (`Game Server/PACKET/packet_func_sv.cpp:222-227`). Neither treats it
/// as malformed, so neither does this decoder.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UserStatusRequest {
    pub unknown: u8,
    pub username: Vec<u8>,
}
impl UserStatusRequest {
    /// Whether the discriminator is one K4T resolves (`0` typed name, `1` friend pick).
    #[must_use]
    pub const fn is_lookup(&self) -> bool {
        matches!(self.unknown, 0 | 1)
    }
}
impl DecodePacket for UserStatusRequest {
    const OPCODE: u16 = 0x0007;
    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        profile_decode(profile, reader)?;
        let unknown = reader.u8()?;
        let username = pstring(reader, MAX_NAME, "username")?;
        end(reader)?;
        Ok(Self { unknown, username })
    }
}

/// Width of the login-name field in a found `0x00A1` reply.
pub const USER_STATUS_USERNAME_BYTES: usize = 22;
/// Width of the nickname field in a found `0x00A1` reply.
pub const USER_STATUS_NICKNAME_BYTES: usize = 22;
/// Width of the `<login>@NT` field in a found `0x00A1` reply.
pub const USER_STATUS_NT_ID_BYTES: usize = 19;

/// Retail user-status response, server opcode `0x00A1`.
///
/// # Provenance
///
/// `NotFound` is the single byte `2` (K4T `MailBoxCoreSystem.cs:313-361`; PacketDoc
/// `pangbox--packetdoc/src/packets/gameservice/server/00a1.ksy:17-20`). `Found` is K4T
/// `PacketCreator.ShowUserGift` (`K4T--Py_Source_US/Src/Py_Game/Py_Game/GameTools/PacketCreator.cs:48-62`):
/// `u8 0`, `i32` uid, login name (22), nickname (22), 93 zero bytes, `<login>@NT` (19),
/// 109 zero bytes, `i32` uid. SuperSS sends the same `u8 0` + uid prefix followed by its JP
/// `MemberInfo` (`Game Server/PACKET/packet_func_sv.cpp:296-304`); the US layout is K4T's.
/// Strings are NUL padded and truncated to leave a terminator, which K4T's `WriteStr` does not
/// guard (`PangyaAPI/PangyaPacket/ClientPacket.cs:269-284`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum UserStatusResponse {
    /// No such user.
    NotFound,
    /// The user exists and may receive a gift.
    Found {
        /// Recipient account id.
        user_id: u32,
        /// Login name.
        username: Vec<u8>,
        /// Nickname.
        nickname: Vec<u8>,
    },
}
fn fixed_truncated(
    writer: &mut PacketWriter,
    value: &[u8],
    width: usize,
) -> Result<(), PacketEncodeError> {
    let end = value
        .iter()
        .position(|byte| *byte == 0)
        .unwrap_or(value.len())
        .min(width.saturating_sub(1));
    writer.fixed_nul(&value[..end], width)
}
impl EncodePacket for UserStatusResponse {
    const OPCODE: u16 = 0x00a1;
    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile_encode(profile)?;
        match self {
            Self::NotFound => writer.u8(2),
            Self::Found {
                user_id,
                username,
                nickname,
            } => {
                writer.u8(0);
                writer.u32_le(*user_id);
                fixed_truncated(writer, username, USER_STATUS_USERNAME_BYTES)?;
                fixed_truncated(writer, nickname, USER_STATUS_NICKNAME_BYTES)?;
                writer.bytes(&[0; 93]);
                let mut nt_id = username.clone();
                nt_id.extend_from_slice(b"@NT");
                fixed_truncated(writer, &nt_id, USER_STATUS_NT_ID_BYTES)?;
                writer.bytes(&[0; 109]);
                writer.u32_le(*user_id);
            }
        }
        Ok(())
    }
}

/// Retail offline-note request, client opcode `0x003C`.
///
/// PacketDoc identifies this as a 10-Pang operation. The final byte is retained because its
/// meaning is not established; it is nevertheless part of the exact request layout.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NoteSend {
    pub subtype: u16,
    pub user_id: u32,
    pub message: Vec<u8>,
    pub unknown: u8,
}
impl DecodePacket for NoteSend {
    const OPCODE: u16 = 0x003c;
    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        profile_decode(profile, reader)?;
        let subtype = reader.u16_le()?;
        let user_id = reader.u32_le()?;
        let message = pstring(reader, MAX_TEXT, "note message")?;
        let unknown = reader.u8()?;
        end(reader)?;
        Ok(Self {
            subtype,
            user_id,
            message,
            unknown,
        })
    }
}
impl EncodePacket for NoteSend {
    const OPCODE: u16 = 0x003c;
    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile_encode(profile)?;
        writer.u16_le(self.subtype);
        writer.u32_le(self.user_id);
        write_string(writer, &self.message, MAX_TEXT, "note message")?;
        writer.u8(self.unknown);
        Ok(())
    }
}

/// Retail request for the message-server list, client opcode `0x008B`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MessageServerListRequest;
impl DecodePacket for MessageServerListRequest {
    const OPCODE: u16 = 0x008b;
    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        profile_decode(profile, reader)?;
        end(reader)?;
        Ok(Self)
    }
}

/// Retail message-server list response, server opcode `0x00FC`.
///
/// The deployment has no message server, so the truthful response is the exact zero-count form.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MessageServerList;
impl EncodePacket for MessageServerList {
    const OPCODE: u16 = 0x00fc;
    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile_encode(profile)?;
        writer.u8(0);
        Ok(())
    }
}

/// Retail lounge-enter request, client opcode `0x00EB`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LoungeEnterRequest {
    pub connection_id: u32,
}
impl DecodePacket for LoungeEnterRequest {
    const OPCODE: u16 = 0x00eb;
    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        profile_decode(profile, reader)?;
        let connection_id = reader.u32_le()?;
        end(reader)?;
        Ok(Self { connection_id })
    }
}
/// Retail lounge-enter response, server opcode `0x0196`; packetdoc documents five `1.0` values.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LoungeEnterResponse {
    pub connection_id: u32,
}
impl EncodePacket for LoungeEnterResponse {
    const OPCODE: u16 = 0x0196;
    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile_encode(profile)?;
        writer.u32_le(self.connection_id);
        for _ in 0..5 {
            writer.f32_le(1.0);
        }
        Ok(())
    }
}
/// Retail user information request, client opcode `0x002F`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UserInfoRequest {
    pub user_id: u32,
    pub request_type: u8,
}
impl DecodePacket for UserInfoRequest {
    const OPCODE: u16 = 0x002f;
    fn decode(
        reader: &mut PacketReader<'_>,
        profile: &CompatibilityProfile,
    ) -> Result<Self, PacketDecodeError> {
        profile_decode(profile, reader)?;
        let user_id = reader.u32_le()?;
        let request_type = reader.u8()?;
        if !matches!(request_type, 0 | 5) {
            return Err(reader.invalid("user info request type"));
        }
        end(reader)?;
        Ok(Self {
            user_id,
            request_type,
        })
    }
}
impl EncodePacket for UserInfoRequest {
    const OPCODE: u16 = 0x002f;
    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile_encode(profile)?;
        if !matches!(self.request_type, 0 | 5) {
            return Err(PacketEncodeError::Invalid {
                field: "user info request type",
            });
        }
        writer.u32_le(self.user_id);
        writer.u8(self.request_type);
        Ok(())
    }
}
/// Retail user-name fan-out response, server opcode `0x0157`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UserNameInfoResponse {
    pub request_type: u8,
    pub user_id: u32,
    pub username: Vec<u8>,
    pub nickname: Vec<u8>,
}
impl EncodePacket for UserNameInfoResponse {
    const OPCODE: u16 = 0x0157;
    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile_encode(profile)?;
        if !matches!(self.request_type, 0 | 5) {
            return Err(PacketEncodeError::Invalid {
                field: "user info request type",
            });
        }
        writer.u8(self.request_type);
        writer.u32_le(self.user_id);
        writer.u16_le(0xffff);
        writer.fixed_nul(&self.username, 22)?;
        writer.fixed_nul(&self.nickname, 22)?;
        writer.fixed_nul(&[], 21)?;
        writer.fixed_nul(&[], 24)?;
        writer.u32_le(0);
        writer.bytes(&[0; 12]);
        writer.u32_le(0);
        writer.bytes(&[0; 4]);
        writer.u16_le(0);
        writer.bytes(&[0xff; 6]);
        writer.bytes(&[0; 16]);
        writer.fixed_nul(&[], 128)?;
        writer.u32_le(self.user_id);
        writer.bytes(&[0; 4]);
        Ok(())
    }
}
/// Retail statistics fan-out response, server opcode `0x0158`.
///
/// PacketDoc is authoritative for this response: `u8 request_type`, `u32 user_id`, then the
/// common 239-byte `user_statistic_data` body, including its five literal `0x7f` bytes. SuperSS's
/// conflicting projection uses a different Pang width and is not used here.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UserStatisticsInfoResponse {
    pub request_type: u8,
    pub user_id: u32,
    /// Experience within the current level.
    pub experience: u32,
    /// Player level, the record's rank byte (`common/user_statistic_data.ksy:74-77`).
    pub level: u8,
    pub pang: u64,
}
impl EncodePacket for UserStatisticsInfoResponse {
    const OPCODE: u16 = 0x0158;
    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile_encode(profile)?;
        if !matches!(self.request_type, 0 | 5) {
            return Err(PacketEncodeError::Invalid {
                field: "user info request type",
            });
        }
        writer.u8(self.request_type);
        writer.u32_le(self.user_id);
        // PacketDoc `common/user_statistic_data.ksy` puts XP at offset 74 and Pang at 79.
        // Its five-byte `unknown_user_statistic_data_y` field is literally 0x7f, unlike the
        // broader SuperSS projection. Pang is a u32 on this response.
        let mut body = [0_u8; crate::PLAYER_STATISTICS_BYTES];
        body[74..78].copy_from_slice(&self.experience.to_le_bytes());
        body[78] = self.level;
        let pang =
            u32::try_from(self.pang).map_err(|_| PacketEncodeError::Invalid { field: "pang" })?;
        body[79..83].copy_from_slice(&pang.to_le_bytes());
        body[91..96].fill(0x7f);
        writer.bytes(&body);
        Ok(())
    }
}
/// Retail equipment fan-out response, server opcode `0x0156`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UserEquipmentInfoResponse {
    pub request_type: u8,
    pub user_id: u32,
    pub character_uid: u32,
    pub comet_iff_id: u32,
}
impl EncodePacket for UserEquipmentInfoResponse {
    const OPCODE: u16 = 0x0156;
    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile_encode(profile)?;
        if !matches!(self.request_type, 0 | 5) {
            return Err(PacketEncodeError::Invalid {
                field: "user info request type",
            });
        }
        writer.u8(self.request_type);
        writer.u32_le(self.user_id);
        for index in 0..29 {
            writer.u32_le(match index {
                1 => self.character_uid,
                3 => self.comet_iff_id,
                _ => 0,
            });
        }
        Ok(())
    }
}
/// Retail character fan-out response, server opcode `0x015E`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UserCharacterInfoResponse {
    pub user_id: u32,
    pub character_iff_id: u32,
    pub character_uid: u32,
    /// Durable stat levels of the inspected character.
    pub stats: [u8; crate::CHARACTER_STATS],
    /// Durable mastery of the inspected character.
    pub mastery: u32,
}
impl EncodePacket for UserCharacterInfoResponse {
    const OPCODE: u16 = 0x015e;
    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile_encode(profile)?;
        writer.u32_le(self.user_id);
        crate::RetailCharacter {
            iff_id: self.character_iff_id,
            uid: self.character_uid,
            hair_color: 0,
            part_iff_ids: [0; crate::CHARACTER_PARTS],
            part_uids: [0; crate::CHARACTER_PARTS],
            aux_parts: [0; crate::CHARACTER_AUX_PARTS],
            stats: self.stats,
            mastery: self.mastery,
            cards: [0; crate::CHARACTER_CARDS],
        }
        .encode_body(writer);
        Ok(())
    }
}
/// Retail user guild fan-out response, server opcode `0x015D`.
///
/// PacketDoc defines this response without a request-type byte. Its fixed guild body is emitted
/// with the documented neutral values (including the observed `-1` field and fixed 16-byte tail).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UserGuildInfoResponse {
    pub user_id: u32,
}
impl EncodePacket for UserGuildInfoResponse {
    const OPCODE: u16 = 0x015d;
    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile_encode(profile)?;
        writer.u32_le(self.user_id);
        writer.u32_le(0);
        writer.fixed_nul(&[], 21)?;
        writer.u32_le(0);
        writer.u32_le(0);
        writer.u32_le(0);
        writer.fixed_nul(&[], 12)?;
        writer.bytes(&[0; 206]);
        writer.u32_le(u32::MAX);
        writer.bytes(&[0; 22]);
        writer.bytes(&[
            0xc3, 0x41, 0x02, 0xf8, 0x28, 0x3a, 0x02, 0x78, 0x23, 0x09, 0x09, 0x60, 0xf1, 0x01,
            0x0b, 0xd0,
        ]);
        Ok(())
    }
}

/// Retail course-record fan-out response, server opcode `0x015C`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UserCourseRecordsInfoResponse {
    pub request_type: u8,
    pub user_id: u32,
}
impl EncodePacket for UserCourseRecordsInfoResponse {
    const OPCODE: u16 = 0x015c;
    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile_encode(profile)?;
        if !matches!(self.request_type, 0 | 5 | 0x0a | 0x0b | 0x33 | 0x34) {
            return Err(PacketEncodeError::Invalid {
                field: "course record request type",
            });
        }
        writer.u8(self.request_type);
        writer.u32_le(self.user_id);
        // PacketDoc's two counted arrays are empty until durable course records are modelled.
        writer.u32_le(0);
        writer.u32_le(0);
        Ok(())
    }
}

/// Retail user-related response, server opcode `0x015B`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UserRelatedInfoResponse {
    pub request_type: u8,
    pub user_id: u32,
}
impl EncodePacket for UserRelatedInfoResponse {
    const OPCODE: u16 = 0x015b;
    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile_encode(profile)?;
        if !matches!(self.request_type, 0 | 5) {
            return Err(PacketEncodeError::Invalid {
                field: "user info request type",
            });
        }
        writer.u8(self.request_type);
        writer.u32_le(self.user_id);
        writer.u16_le(0);
        Ok(())
    }
}

/// Retail special-trophy response, server opcode `0x015A`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UserSpecialTrophiesInfoResponse {
    pub request_type: u8,
    pub user_id: u32,
}
impl EncodePacket for UserSpecialTrophiesInfoResponse {
    const OPCODE: u16 = 0x015a;
    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile_encode(profile)?;
        if !matches!(self.request_type, 0 | 5) {
            return Err(PacketEncodeError::Invalid {
                field: "user info request type",
            });
        }
        writer.u8(self.request_type);
        writer.u32_le(self.user_id);
        writer.u16_le(0);
        Ok(())
    }
}

/// Retail standard-trophy response, server opcode `0x0159`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UserTrophiesInfoResponse {
    pub request_type: u8,
    pub user_id: u32,
}
impl EncodePacket for UserTrophiesInfoResponse {
    const OPCODE: u16 = 0x0159;
    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile_encode(profile)?;
        if !matches!(self.request_type, 0 | 5) {
            return Err(PacketEncodeError::Invalid {
                field: "user info request type",
            });
        }
        writer.u8(self.request_type);
        writer.u32_le(self.user_id);
        writer.bytes(&[0; 13 * 6]);
        Ok(())
    }
}

/// Retail Grand Prix trophy response, server opcode `0x0257`: `season:u8, uid:u32,
/// count:u16`, then the trophies (SuperSS `pacote257`, `packet_func_sv.cpp:6117-6133`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UserGrandPrixTrophiesInfoResponse {
    pub request_type: u8,
    pub user_id: u32,
    /// The player's trophies for the season asked about.
    pub trophies: Vec<crate::RetailGrandPrixTrophy>,
}
impl EncodePacket for UserGrandPrixTrophiesInfoResponse {
    const OPCODE: u16 = 0x0257;
    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile_encode(profile)?;
        if !matches!(self.request_type, 0 | 5) {
            return Err(PacketEncodeError::Invalid {
                field: "user info request type",
            });
        }
        let count = crate::us852_grand_prix::grand_prix_trophy_count(&self.trophies)?;
        writer.u8(self.request_type);
        writer.u32_le(self.user_id);
        writer.u16_le(
            u16::try_from(count).map_err(|_| PacketEncodeError::Invalid {
                field: "Grand Prix trophies",
            })?,
        );
        for trophy in &self.trophies {
            trophy.encode(writer);
        }
        Ok(())
    }
}

/// Retail user information acknowledgement, server opcode `0x0089`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UserInfoResponse {
    pub status: u32,
    pub request_type: u8,
    pub user_id: u32,
}
impl EncodePacket for UserInfoResponse {
    const OPCODE: u16 = 0x0089;
    fn encode(
        &self,
        writer: &mut PacketWriter,
        profile: &CompatibilityProfile,
    ) -> Result<(), PacketEncodeError> {
        profile_encode(profile)?;
        if !matches!(self.status, 1 | 2) || !matches!(self.request_type, 0 | 5) {
            return Err(PacketEncodeError::Invalid {
                field: "user info response",
            });
        }
        writer.u32_le(self.status);
        writer.u8(self.request_type);
        writer.u32_le(self.user_id);
        Ok(())
    }
}

#[cfg(test)]
mod game_chat_layout_tests {
    use super::*;
    use crate::{CompatibilityProfile, DecodePacket, PacketReader, ServiceKind};

    fn body(prefix: &[u8], nick: &[u8], message: &[u8], tail: &[u8]) -> Vec<u8> {
        let mut out = prefix.to_vec();
        out.extend_from_slice(&u16::try_from(nick.len()).unwrap_or(0).to_le_bytes());
        out.extend_from_slice(nick);
        out.extend_from_slice(&u16::try_from(message.len()).unwrap_or(0).to_le_bytes());
        out.extend_from_slice(message);
        out.extend_from_slice(tail);
        out
    }

    fn decode(bytes: &[u8]) -> Option<GameChat> {
        let mut reader = PacketReader::new(
            bytes,
            crate::Direction::ClientToServer,
            ServiceKind::Game,
            Some(0x0003),
        );
        GameChat::decode(&mut reader, &CompatibilityProfile::US_852).ok()
    }

    #[test]
    fn chat_accepts_padding_no_padding_nul_and_tail() {
        for bytes in [
            body(&[0; 4], b"thunderjr", b"!start", &[]),
            body(&[], b"thunderjr", b"!start", &[]),
            body(&[0; 4], b"thunderjr", b"!start\0", &[]),
            body(&[0; 4], b"thunderjr\0", b"!start", &[0, 0]),
        ] {
            let chat = decode(&bytes).expect("decodes");
            assert_eq!(
                (chat.nickname.as_slice(), chat.message.as_slice()),
                (&b"thunderjr"[..], &b"!start"[..])
            );
        }
        assert!(decode(&[0xff]).is_none());
    }
}
