// SPDX-License-Identifier: AGPL-3.0-or-later
//! The packets between ProjectNP's native client extension and the sim. Both sides use this
//! crate, so it has no dependencies.
//!
//! A packet is the body of a normal game envelope whose type is [`PACKET_UUID`] instead of a
//! number of the game's type list. The gateway passes it on like any other message. A game
//! without the extension does not know the type and logs it, so the sim sends packets only to a
//! client that said hello.
//!
//! Body: `[version][channel][kind][u32 LE sequence][payload]`.

/// The type of the one envelope that carries every packet.
pub const PACKET_UUID: [u8; 16] = [
    0x3B, 0x74, 0x39, 0xEA, 0xA7, 0xF6, 0x40, 0x9E, 0x9D, 0x6D, 0x87, 0x52, 0x05, 0x09, 0x67, 0x97,
];
/// The bytes of an envelope before the packet: no flags, the presence byte, type index 0 (a UUID
/// follows), the UUID.
pub const ENVELOPE_HEAD_LEN: usize = 3 + PACKET_UUID.len();
/// The version of this layout. A packet of another version is refused.
pub const PROTOCOL: u8 = 1;
/// Bytes before the payload.
pub const HEAD_LEN: usize = 7;
/// The longest payload a client may send, and the longest the sim sends.
pub const MAX_CLIENT_PAYLOAD: usize = 4 * 1024;
/// See [`MAX_CLIENT_PAYLOAD`].
pub const MAX_SERVER_PAYLOAD: usize = 32 * 1024;

/// The channel of the extension itself: hello and welcome.
pub const CHANNEL_CONTROL: u8 = 0;
/// The sim answers a request on this channel with the same payload.
pub const CHANNEL_ECHO: u8 = 1;
/// The lines of ProjectNP's client mods that went as hidden chat before: a request carries one
/// `!<word> ...` line, and the sim's `[Word] ...` lines come back as events.
pub const CHANNEL_LINES: u8 = 2;
/// The sim's live state: [`Kind::State`] packets whose payload is `<topic>\n<value>`
/// ([`state_payload`]), sent when a topic's value changes and to an extension that has just
/// said hello. The client keeps them for the mods.
pub const CHANNEL_STATE: u8 = 3;

/// The payload of a [`CHANNEL_STATE`] packet: `topic` (no line break in it), a line break, then
/// `value`.
#[must_use]
pub fn state_payload(topic: &str, value: &str) -> Vec<u8> {
    let mut payload = Vec::with_capacity(topic.len() + 1 + value.len());
    payload.extend_from_slice(topic.as_bytes());
    payload.push(b'\n');
    payload.extend_from_slice(value.as_bytes());
    payload
}

/// What a packet is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    /// A client asks or tells something. On the control channel: hello, its payload the
    /// extension's version.
    Request = 1,
    /// The sim's answer, with the sequence of the request. To a hello: welcome.
    Reply = 2,
    /// The sim's whole state of something, which replaces what the client had.
    State = 3,
    /// Something that happened.
    Event = 4,
}

impl Kind {
    const fn read(byte: u8) -> Option<Self> {
        Some(match byte {
            1 => Self::Request,
            2 => Self::Reply,
            3 => Self::State,
            4 => Self::Event,
            _ => return None,
        })
    }
}

/// Why bytes are no packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PacketError {
    /// Shorter than [`HEAD_LEN`].
    Short,
    /// Another [`PROTOCOL`].
    Version(u8),
    /// No known [`Kind`].
    Kind(u8),
    /// The payload is longer than the side that sent it may send.
    Long(usize),
}

impl std::fmt::Display for PacketError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Short => write!(f, "too short"),
            Self::Version(version) => write!(f, "protocol {version}, not {PROTOCOL}"),
            Self::Kind(kind) => write!(f, "unknown kind {kind}"),
            Self::Long(length) => write!(f, "payload of {length} bytes is too long"),
        }
    }
}

impl std::error::Error for PacketError {}

/// One packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Packet<'a> {
    /// Which module it belongs to.
    pub channel: u8,
    /// What it is.
    pub kind: Kind,
    /// The sender's count of its packets, or the number of the request a reply answers.
    pub sequence: u32,
    /// The module's own bytes.
    pub payload: &'a [u8],
}

impl<'a> Packet<'a> {
    /// The packet as an envelope's body.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(HEAD_LEN + self.payload.len());
        self.write(&mut out);
        out
    }

    /// The whole envelope, as the game's own message framing carries it.
    pub fn envelope(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(ENVELOPE_HEAD_LEN + HEAD_LEN + self.payload.len());
        out.extend_from_slice(&[0, 1, 0]);
        out.extend_from_slice(&PACKET_UUID);
        self.write(&mut out);
        out
    }

    fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&[PROTOCOL, self.channel, self.kind as u8]);
        out.extend_from_slice(&self.sequence.to_le_bytes());
        out.extend_from_slice(self.payload);
    }

    /// Reads an envelope's body whose payload may have `most` bytes.
    ///
    /// # Errors
    ///
    /// Returns [`PacketError`] when it is no packet of this protocol.
    pub fn decode(body: &'a [u8], most: usize) -> Result<Self, PacketError> {
        let Some((&[version, channel, kind, s0, s1, s2, s3], payload)) =
            body.split_first_chunk::<HEAD_LEN>()
        else {
            return Err(PacketError::Short);
        };
        if version != PROTOCOL {
            return Err(PacketError::Version(version));
        }
        let kind = Kind::read(kind).ok_or(PacketError::Kind(kind))?;
        if payload.len() > most {
            return Err(PacketError::Long(payload.len()));
        }
        Ok(Self {
            channel,
            kind,
            sequence: u32::from_le_bytes([s0, s1, s2, s3]),
            payload,
        })
    }
}

/// `envelope` as the client frames a message for the connection: `[CRC-32 BE][length BE][16 zero
/// bytes][envelope]`, the CRC and the length over what follows them (`nw_reflect::framing`).
pub fn client_frame(envelope: &[u8]) -> Vec<u8> {
    const SESSION: [u8; 16] = [0; 16];
    let length = SESSION.len() + envelope.len();
    let mut out = Vec::with_capacity(8 + length);
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&(length as u32).to_be_bytes());
    out.extend_from_slice(&SESSION);
    out.extend_from_slice(envelope);
    let crc = crc32(&out[8..]);
    out[..4].copy_from_slice(&crc.to_be_bytes());
    out
}

/// The usual CRC-32 (zlib). Packets are small, so no table.
fn crc32(bytes: &[u8]) -> u32 {
    const POLYNOMIAL: u32 = 0xEDB8_8320;
    !bytes.iter().fold(u32::MAX, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |crc, _| {
            (crc >> 1) ^ (POLYNOMIAL & (crc & 1).wrapping_neg())
        })
    })
}

/// The packet bytes of `envelope` when it is one of ours, else `None`.
pub fn body_of(envelope: &[u8]) -> Option<&[u8]> {
    envelope
        .strip_prefix(&[0, 1, 0])?
        .strip_prefix(&PACKET_UUID)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PACKET: Packet<'_> = Packet {
        channel: 9,
        kind: Kind::State,
        sequence: 0x0102_0304,
        payload: b"hi",
    };

    #[test]
    fn a_packet_reads_back() {
        let body = PACKET.encode();
        assert_eq!(body, [1, 9, 3, 4, 3, 2, 1, b'h', b'i']);
        assert_eq!(Packet::decode(&body, 2), Ok(PACKET));
        assert_eq!(body_of(&PACKET.envelope()), Some(&body[..]));
    }

    #[test]
    fn the_checksum_is_the_usual_one() {
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
    }

    #[test]
    fn bad_bytes_are_refused() {
        let good = PACKET.encode();
        for length in 0..HEAD_LEN {
            assert_eq!(Packet::decode(&good[..length], 9), Err(PacketError::Short));
        }
        let changed = |at: usize, to: u8| {
            let mut bytes = good.clone();
            bytes[at] = to;
            bytes
        };
        assert_eq!(
            Packet::decode(&changed(0, 2), 9),
            Err(PacketError::Version(2))
        );
        assert_eq!(Packet::decode(&changed(2, 0), 9), Err(PacketError::Kind(0)));
        assert_eq!(Packet::decode(&good, 1), Err(PacketError::Long(2)));
        assert_eq!(body_of(&good), None);
        assert_eq!(body_of(&PACKET.envelope()[..10]), None);
    }
}
