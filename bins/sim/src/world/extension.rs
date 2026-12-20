// SPDX-License-Identifier: AGPL-3.0-or-later
//! The link to ProjectNP's native client extension ([`nw_extension`]): packets that the mods in
//! the client and the sim exchange beside the game's own messages.
//!
//! The client says hello every few seconds, so a sim that takes a player over learns of its
//! extension without help from the sim before. Requests are answered before that, since a request
//! proves the extension; messages of the sim's own accord wait for a hello, so a game without the
//! extension never gets one. What a client sends is never trusted: sizes and rates are
//! limited here, and each channel checks its own payload.
//!
//! **Mod lines** ([`CHANNEL_LINES`]): a client mod's `!<word> ...` line, which went as hidden chat
//! before (`client-patches/shared/hidden-channel.lua`), may come as a request instead. It is taken
//! as that chat line would be ([`SimWorld::mod_line`]: the mods' words only, never a game
//! master's command), and from then on the sim's `[Word] ...` lines of that mod go back to the
//! player as events on the channel instead of group alerts; a line of the same mod by chat turns
//! that back. A sim that takes the player over sends by chat until the mod's next line here.

use bevy_ecs::entity::Entity;
use nw_bus::ConnectionRef;
use nw_extension::{
    CHANNEL_CONTROL, CHANNEL_ECHO, CHANNEL_LINES, Kind, MAX_CLIENT_PAYLOAD, MAX_SERVER_PAYLOAD,
    PROTOCOL, Packet,
};

use super::gm_chat::GM_COMMAND_PREFIX;
use super::{MESSAGE_CHANNEL, Outgoing, Player, SimWorld};
use crate::server::METRIC_BAD_MESSAGES;

/// Packets one player may send in [`WINDOW_MS`]; the others are dropped.
const PACKETS_PER_WINDOW: u32 = 40;
const WINDOW_MS: u64 = 1_000;
/// The longest extension version a hello may carry, bytes.
const MAX_VERSION_LEN: usize = 32;
/// The most mods whose answers go on the channel, and the longest word of one.
const MAX_DIRECT: usize = 16;
const MAX_WORD_LEN: usize = 32;

/// Metric: extension packets read.
pub const METRIC_PACKETS: &str = "sim_extension_packets_total";
/// Metric: extension packets dropped by the rate limit.
pub const METRIC_DROPPED: &str = "sim_extension_packets_dropped_total";
/// Metric: mod lines taken, by mod (`word`) and by the way they came (`path`: `channel` or
/// `chat`).
pub const METRIC_MOD_LINES: &str = "sim_mod_lines_total";
/// Metric: answer lines of the mods sent, by mod (`word`) and way (`path`).
pub const METRIC_MOD_ANSWERS: &str = "sim_mod_answers_total";
/// The `path` label of [`METRIC_MOD_LINES`] and [`METRIC_MOD_ANSWERS`].
pub(super) const PATH_CHANNEL: &str = "channel";
pub(super) const PATH_CHAT: &str = "chat";

/// A player's extension.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Link {
    /// The version its hello gave; `None` until then.
    version: Option<String>,
    window_start_ms: u64,
    in_window: u32,
    /// Packets the sim sent of its own accord.
    sent: u32,
    /// The words (lower case) of the mods whose last line came on [`CHANNEL_LINES`]: their
    /// answers go there.
    direct: Vec<String>,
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

/// The word of mod line `line` (`!word ...`), in lower case; `None` for no such line.
fn command_word(line: &str) -> Option<String> {
    let rest = line.trim_start().strip_prefix(GM_COMMAND_PREFIX)?;
    let word = rest.split_whitespace().next()?;
    (word.len() <= MAX_WORD_LEN && word.chars().all(|c| c.is_ascii_alphanumeric()))
        .then(|| word.to_ascii_lowercase())
}

/// Counts mod line `line`, taken from `path`. Only lines that [`SimWorld::mod_line`] took are
/// counted, so the words are the mods' own few.
pub(super) fn count_mod_line(line: &str, path: &'static str) {
    if let Some(word) = command_word(line) {
        metrics::counter!(METRIC_MOD_LINES, "word" => word, "path" => path).increment(1);
    }
}

/// Counts answer line `line` (`[Word] ...`, of the sim's own words), sent on `path`.
pub(super) fn count_mod_answer(line: &str, path: &'static str) {
    if let Some(word) = answer_word(line) {
        metrics::counter!(METRIC_MOD_ANSWERS, "word" => word, "path" => path).increment(1);
    }
}

/// The word of answer line `line` (`[Word] ...`), in lower case.
fn answer_word(line: &str) -> Option<String> {
    let (word, _) = line.strip_prefix('[')?.split_once(']')?;
    (word.len() <= MAX_WORD_LEN && word.chars().all(|c| c.is_ascii_alphanumeric()))
        .then(|| word.to_ascii_lowercase())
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
            (CHANNEL_LINES, Kind::Request) => {
                let number = player.number;
                self.extension_line(entity, connection, number, packet.payload);
                return;
            }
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

    /// Mod line `payload` of player `entity` on [`CHANNEL_LINES`].
    fn extension_line(
        &mut self,
        entity: Entity,
        connection: &ConnectionRef,
        number: u64,
        payload: &[u8],
    ) {
        let Some((line, word)) = std::str::from_utf8(payload)
            .ok()
            .and_then(|line| Some((line, command_word(line)?)))
        else {
            metrics::counter!(METRIC_BAD_MESSAGES).increment(1);
            return;
        };
        // Set first: the answer may go at once.
        let fresh = self.set_direct(entity, &word, true);
        if self.mod_line(entity, connection, line).is_some() {
            count_mod_line(line, PATH_CHANNEL);
        } else {
            if fresh {
                self.set_direct(entity, &word, false);
            }
            tracing::debug!(player = number, word, "extension line is no mod line");
        }
    }

    /// Whether the answers of mod `word` of player `entity` go on the channel; `true` when
    /// this added it.
    fn set_direct(&mut self, entity: Entity, word: &str, on: bool) -> bool {
        let Some(mut player) = self.world.get_mut::<Player>(entity) else {
            return false;
        };
        let direct = &mut player.extension.direct;
        let at = direct.iter().position(|known| known == word);
        match (on, at) {
            (true, None) if direct.len() < MAX_DIRECT => {
                direct.push(word.to_owned());
                true
            }
            (false, Some(at)) => {
                direct.swap_remove(at);
                false
            }
            _ => false,
        }
    }

    /// Mod line `line` of player `entity` came by chat: that mod's answers go back by chat.
    pub(super) fn lines_by_chat(&mut self, entity: Entity, line: &str) {
        if let Some(word) = command_word(line) {
            self.set_direct(entity, &word, false);
        }
    }

    /// Sends answer line `line` (`[Word] ...`) to the client of `connection` on the channel,
    /// when that mod's last line came there; `false` when it goes by chat.
    pub(super) fn answer_direct(&mut self, connection: &ConnectionRef, line: &str) -> bool {
        if !self.settings.extension || line.len() > MAX_SERVER_PAYLOAD {
            return false;
        }
        let Some(word) = answer_word(line) else {
            return false;
        };
        let Some(&entity) = self.by_connection.get(connection) else {
            return false;
        };
        let Some(mut player) = self.world.get_mut::<Player>(entity) else {
            return false;
        };
        if !player.extension.direct.contains(&word) {
            return false;
        }
        player.extension.sent = player.extension.sent.wrapping_add(1);
        let envelope = Packet {
            channel: CHANNEL_LINES,
            kind: Kind::Event,
            sequence: player.extension.sent,
            payload: line.as_bytes(),
        }
        .envelope();
        self.combat_messages
            .push(message(connection.clone(), envelope));
        true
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
            // Chat answers go out here too: only ours count.
            .filter_map(|envelope| body_of(envelope))
            .map(|body| {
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
    fn mod_lines_on_the_channel_are_answered_there_until_the_mod_uses_chat() {
        let mut world = world();
        let sent_line = |world: &mut SimWorld, line: &str| {
            exchange(world, &request(CHANNEL_LINES, 1, line.as_bytes()), NOW)
        };
        let answers = sent_line(&mut world, "!marker");
        assert_eq!(answers.len(), 1, "{answers:?}");
        let (channel, kind, _, line) = &answers[0];
        assert_eq!((*channel, *kind), (CHANNEL_LINES, Kind::Event));
        assert!(
            line.starts_with(b"[Marker] "),
            "{}",
            String::from_utf8_lossy(line)
        );
        // Another mod's answers still go by chat.
        world.answer_hidden(&connection(PLAYER), "[Preset] 1 x".to_owned());
        assert_eq!(sent(&mut world), []);
        world.answer_hidden(&connection(PLAYER), "[Marker] 2 x".to_owned());
        assert_eq!(sent(&mut world).len(), 1);
        let entity = world.player_by_number(PLAYER).expect("player");
        world.lines_by_chat(entity, "!Marker 2");
        world.answer_hidden(&connection(PLAYER), "[Marker] 3 x".to_owned());
        assert_eq!(sent(&mut world), [], "by chat again");
    }

    #[test]
    fn the_channel_takes_only_mod_lines() {
        let mut world = world();
        for line in ["hello", "!", "!god", "!kick someone", "! marker"] {
            assert_eq!(
                exchange(&mut world, &request(CHANNEL_LINES, 1, line.as_bytes()), NOW),
                [],
                "{line}"
            );
        }
        let entity = world.player_by_number(PLAYER).expect("player");
        let player = world.world.get::<Player>(entity).expect("player");
        assert!(player.extension.direct.is_empty());
        assert_eq!(
            command_word("  !LiveShop list 5"),
            Some("liveshop".to_owned())
        );
        assert_eq!(
            answer_word("[LiveShop] 4 list"),
            Some("liveshop".to_owned())
        );
        assert_eq!(answer_word("LiveShop] 4"), None);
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
