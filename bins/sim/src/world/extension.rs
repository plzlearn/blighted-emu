// SPDX-License-Identifier: AGPL-3.0-or-later
//! The link to ProjectNP's native client extension ([`nw_extension`]): packets that the mods in
//! the client and the sim exchange beside the game's own messages.
//!
//! The client says hello every few seconds, so a sim that takes a player over learns of its
//! extension without help from the sim before. Requests are answered before that, since a request
//! proves the extension; messages of the sim's own accord wait for a hello, so a game without the
//! extension never gets one. What a client sends is never trusted: sizes and rates are
//! limited here, and each channel checks its own payload.

use nw_bus::ConnectionRef;
use nw_extension::{
    CHANNEL_CONTROL, CHANNEL_ECHO, Kind, MAX_CLIENT_PAYLOAD, MAX_SERVER_PAYLOAD, PROTOCOL, Packet,
};

use super::{MESSAGE_CHANNEL, Outgoing, Player, SimWorld};
use crate::server::METRIC_BAD_MESSAGES;

/// Packets one player may send in [`WINDOW_MS`]; the others are dropped.
const PACKETS_PER_WINDOW: u32 = 40;
const WINDOW_MS: u64 = 1_000;
/// The longest extension version a hello may carry, bytes.
const MAX_VERSION_LEN: usize = 32;

/// Metric: extension packets read.
pub const METRIC_PACKETS: &str = "sim_extension_packets_total";
/// Metric: extension packets dropped by the rate limit.
pub const METRIC_DROPPED: &str = "sim_extension_packets_dropped_total";

/// A player's extension.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Link {
    /// The version its hello gave; `None` until then.
    version: Option<String>,
    window_start_ms: u64,
    in_window: u32,
    /// Packets the sim sent of its own accord.
    sent: u32,
}

impl Link {
    /// Counts a packet at `now_ms`; whether the limit lets it through.
    fn allows(&mut self, now_ms: u64) -> bool {
        if now_ms.saturating_sub(self.window_start_ms) >= WINDOW_MS {
            self.window_start_ms = now_ms;
            self.in_window = 0;
        }
        self.in_window = self.in_window.saturating_add(1);
        self.in_window <= PACKETS_PER_WINDOW
    }
}

impl SimWorld {
    /// Reads an extension packet `body` from the client of `connection`.
    pub fn extension_packet(&mut self, connection: &ConnectionRef, body: &[u8], now_ms: u64) {
        if !self.settings.extension {
            return;
        }
        let Some(&entity) = self.by_connection.get(connection) else {
            return;
        };
        let Some(mut player) = self.world.get_mut::<Player>(entity) else {
            return;
        };
        if !player.extension.allows(now_ms) {
            metrics::counter!(METRIC_DROPPED).increment(1);
            return;
        }
        let packet = match Packet::decode(body, MAX_CLIENT_PAYLOAD) {
            Ok(packet) => packet,
            Err(error) => {
                metrics::counter!(METRIC_BAD_MESSAGES).increment(1);
                tracing::debug!(player = player.number, %error, "extension packet does not read");
                return;
            }
        };
        metrics::counter!(METRIC_PACKETS).increment(1);
        let answer: &[u8] = match (packet.channel, packet.kind) {
            (CHANNEL_CONTROL, Kind::Request) => {
                let version = std::str::from_utf8(packet.payload)
                    .ok()
                    .filter(|text| text.len() <= MAX_VERSION_LEN)
                    .filter(|text| text.chars().all(|c| c.is_ascii_graphic()));
                let Some(version) = version else {
                    metrics::counter!(METRIC_BAD_MESSAGES).increment(1);
                    return;
                };
                if player.extension.version.as_deref() != Some(version) {
                    tracing::info!(player = player.number, version, "client extension");
                    player.extension.version = Some(version.to_owned());
                }
                &[PROTOCOL]
            }
            // No hello needed: after a move to this sim, the next hello may be ten seconds away.
            (CHANNEL_ECHO, Kind::Request) => packet.payload,
            (channel, kind) => {
                tracing::debug!(
                    player = player.number,
                    channel,
                    ?kind,
                    "extension packet not taken"
                );
                return;
            }
        };
        let envelope = Packet {
            kind: Kind::Reply,
            payload: answer,
            ..packet
        }
        .envelope();
        self.combat_messages
            .push(message(connection.clone(), envelope));
    }

    /// Sends the extension of player `number` a packet of the sim's own accord. `false` when the
    /// player has no extension here or the payload is too long.
    pub fn send_to_extension(
        &mut self,
        number: u64,
        channel: u8,
        kind: Kind,
        payload: &[u8],
    ) -> bool {
        if !self.settings.extension || payload.len() > MAX_SERVER_PAYLOAD {
            return false;
        }
        let Some(entity) = self.player_by_number(number) else {
            return false;
        };
        let Some(mut player) = self.world.get_mut::<Player>(entity) else {
            return false;
        };
        if player.extension.version.is_none() {
            return false;
        }
        player.extension.sent = player.extension.sent.wrapping_add(1);
        let sequence = player.extension.sent;
        let connection = player.connection.clone();
        let envelope = Packet {
            channel,
            kind,
            sequence,
            payload,
        }
        .envelope();
        self.combat_messages.push(message(connection, envelope));
        true
    }
}

fn message(connection: ConnectionRef, envelope: Vec<u8>) -> Outgoing {
    Outgoing {
        connection,
        channel: MESSAGE_CHANNEL,
        reliable: true,
        envelopes: vec![envelope],
    }
}

#[cfg(test)]
mod tests {
    use nw_extension::body_of;

    use super::*;
    use crate::server::client_message;
    use crate::world::tests::{NOW, SERVER_TIME, admit_at, connection, world_with_spawns};

    const PLAYER: u64 = 3;
    const X: f32 = 100.0;
    const SCORES: u8 = 7;

    fn world() -> SimWorld {
        let mut world = world_with_spawns(Vec::new());
        world
            .admit(&admit_at(PLAYER, X, true), NOW, SERVER_TIME)
            .expect("admit");
        world.combat_messages.clear();
        world
    }

    fn request(channel: u8, sequence: u32, payload: &[u8]) -> Vec<u8> {
        Packet {
            channel,
            kind: Kind::Request,
            sequence,
            payload,
        }
        .envelope()
    }

    /// Sends `envelope` as the gateway passes it on; returns the packets that go back.
    fn exchange(
        world: &mut SimWorld,
        envelope: &[u8],
        now_ms: u64,
    ) -> Vec<(u8, Kind, u32, Vec<u8>)> {
        client_message(world, &connection(PLAYER), envelope, || now_ms).expect("it reads");
        sent(world)
    }

    fn sent(world: &mut SimWorld) -> Vec<(u8, Kind, u32, Vec<u8>)> {
        std::mem::take(&mut world.combat_messages)
            .iter()
            .flat_map(|out| {
                assert_eq!(out.connection, connection(PLAYER));
                assert!(out.reliable);
                &out.envelopes
            })
            .map(|envelope| {
                let body = body_of(envelope).expect("one of ours");
                let packet = Packet::decode(body, MAX_SERVER_PAYLOAD).expect("packet");
                (
                    packet.channel,
                    packet.kind,
                    packet.sequence,
                    packet.payload.to_vec(),
                )
            })
            .collect()
    }

    #[test]
    fn a_hello_opens_the_link_and_echoes_need_none() {
        let mut world = world();
        assert!(!world.send_to_extension(PLAYER, SCORES, Kind::State, b"x"));
        assert_eq!(
            exchange(&mut world, &request(CHANNEL_ECHO, 1, b"early"), NOW),
            [(CHANNEL_ECHO, Kind::Reply, 1, b"early".to_vec())],
            "a request needs no hello: it may come right after a move"
        );
        assert!(
            !world.send_to_extension(PLAYER, SCORES, Kind::State, b"x"),
            "the sim's own messages wait for one"
        );
        assert_eq!(
            exchange(&mut world, &request(CHANNEL_CONTROL, 2, b"0.2.0"), NOW),
            [(CHANNEL_CONTROL, Kind::Reply, 2, vec![PROTOCOL])]
        );
        assert_eq!(
            exchange(&mut world, &request(CHANNEL_ECHO, 3, b"hi"), NOW),
            [(CHANNEL_ECHO, Kind::Reply, 3, b"hi".to_vec())]
        );
        assert!(world.send_to_extension(PLAYER, SCORES, Kind::State, b"x"));
        assert_eq!(sent(&mut world), [(SCORES, Kind::State, 1, b"x".to_vec())]);
        assert!(!world.send_to_extension(
            PLAYER,
            SCORES,
            Kind::State,
            &vec![0; MAX_SERVER_PAYLOAD + 1]
        ));
    }

    #[test]
    fn hostile_packets_get_no_answer() {
        let mut world = world();
        let mut old = request(CHANNEL_CONTROL, 1, b"0.2.0");
        old[nw_extension::ENVELOPE_HEAD_LEN] = PROTOCOL + 1;
        for (index, bad) in [
            old,
            request(CHANNEL_CONTROL, 1, &[b'x'; MAX_VERSION_LEN + 1]),
            request(CHANNEL_CONTROL, 1, b"two words"),
            request(CHANNEL_CONTROL, 1, &[0xFF]),
            request(CHANNEL_ECHO, 1, &vec![0; MAX_CLIENT_PAYLOAD + 1]),
            request(200, 1, b""),
        ]
        .iter()
        .enumerate()
        {
            assert_eq!(exchange(&mut world, bad, NOW), [], "packet {index}");
        }
    }

    #[test]
    fn a_flood_is_cut_off_until_the_next_second() {
        let mut world = world();
        exchange(&mut world, &request(CHANNEL_CONTROL, 0, b"1"), NOW);
        let answered = (0..200)
            .filter(|n| !exchange(&mut world, &request(CHANNEL_ECHO, *n, b""), NOW).is_empty())
            .count();
        assert_eq!(answered, PACKETS_PER_WINDOW as usize - 1);
        assert_eq!(
            exchange(&mut world, &request(CHANNEL_ECHO, 1, b""), NOW + WINDOW_MS).len(),
            1
        );
    }

    #[test]
    fn the_switch_turns_it_off() {
        let mut world = world();
        world.settings.extension = false;
        assert_eq!(
            exchange(&mut world, &request(CHANNEL_CONTROL, 1, b"0.2.0"), NOW),
            []
        );
        assert!(!world.send_to_extension(PLAYER, SCORES, Kind::State, b"x"));
    }

    #[test]
    fn the_games_envelope_codec_reads_the_same_layout() {
        let bytes = request(CHANNEL_ECHO, 1, b"hi");
        let envelope = nw_reflect::Envelope::decode(&bytes).expect("envelope");
        assert_eq!(
            envelope.type_id,
            nw_reflect::TypeId::InlineUuid(nw_extension::PACKET_UUID)
        );
        assert_eq!(Some(&envelope.body[..]), body_of(&bytes));
        assert_eq!(envelope.encode().expect("encode"), bytes);
    }
}
