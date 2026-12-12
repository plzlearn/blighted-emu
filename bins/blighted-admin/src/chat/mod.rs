// SPDX-License-Identifier: AGPL-3.0-or-later
//! The world chat feed of the Server page: the public chat lines players send, read from the
//! sims' social input on the bus (the calls the social service gets). Only the public channels
//! are kept: area, area announce, global, faction, war, recruitment, help, trading, lobby and
//! emote. Group, raid, company and system lines and whispers are dropped as they are read and
//! never kept or sent on. The lines stay in memory only, the newest [`MAX_LINES`].

pub mod api;
pub mod bus;

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use nw_bus::social::{LeaveReason, SocialBatch, SocialInput};
use nw_messages::social::SocialCall;
use nw_messages::social::chat::{ChatCall, ChatChannel};
use serde::Serialize;
use tokio::sync::watch;
use uuid::Uuid;

/// Lines kept in memory.
pub const MAX_LINES: usize = 2_000;
/// Time between two looks for new lines of a stream.
pub const STREAM_INTERVAL: Duration = Duration::from_millis(500);

/// The page's name of a public channel; `None` for every other channel.
pub fn public_channel(channel: ChatChannel) -> Option<&'static str> {
    match channel {
        ChatChannel::Area => Some("area"),
        ChatChannel::AreaAnnounce => Some("area_announce"),
        ChatChannel::Global => Some("global"),
        ChatChannel::Faction => Some("faction"),
        ChatChannel::War => Some("war"),
        ChatChannel::Recruitment => Some("recruitment"),
        ChatChannel::Help => Some("help"),
        ChatChannel::Trading => Some("trading"),
        ChatChannel::Lobby => Some("lobby"),
        ChatChannel::Emote => Some("emote"),
        ChatChannel::Guild
        | ChatChannel::GuildOfficer
        | ChatChannel::GuildAnnounce
        | ChatChannel::Group
        | ChatChannel::GroupAnnounce
        | ChatChannel::Raid
        | ChatChannel::RaidAnnounce
        | ChatChannel::Whisper
        | ChatChannel::System
        | ChatChannel::GroupAlert
        | ChatChannel::GameMode => None,
    }
}

/// One public chat line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ChatLine {
    /// Its number in this run of the site, from 1; a stream sends the lines after a number.
    pub id: u64,
    /// Unix milliseconds when the site read it.
    pub at_ms: u64,
    /// The channel ([`public_channel`]).
    pub channel: &'static str,
    /// The sender's character.
    pub character: Uuid,
    /// The sender's name, when the site saw the character join or change.
    pub name: Option<String>,
    /// The sim that has the sender.
    pub sim: String,
    /// The line.
    pub text: String,
}

/// The kept lines and the names of the online characters.
#[derive(Debug, Default)]
pub struct ChatLog {
    lines: VecDeque<ChatLine>,
    names: HashMap<Uuid, String>,
    next_id: u64,
}

impl ChatLog {
    /// Reads one batch of a sim's social input at `now_ms`.
    pub fn batch(&mut self, batch: SocialBatch, now_ms: u64) {
        for input in batch.inputs {
            match input {
                SocialInput::Joined(player) | SocialInput::Updated(player) => {
                    self.names.insert(player.character, player.name);
                }
                SocialInput::Left {
                    character,
                    reason: LeaveReason::Logout,
                } => {
                    self.names.remove(&character);
                }
                SocialInput::Call {
                    character,
                    type_index,
                    body,
                } => {
                    if let Some((channel, text)) = public_line(type_index, &body) {
                        self.push(channel, character, batch.sim.to_string(), text, now_ms);
                    }
                }
                _ => {}
            }
        }
    }

    fn push(
        &mut self,
        channel: &'static str,
        character: Uuid,
        sim: String,
        text: String,
        now_ms: u64,
    ) {
        self.next_id += 1;
        if self.lines.len() == MAX_LINES {
            self.lines.pop_front();
        }
        self.lines.push_back(ChatLine {
            id: self.next_id,
            at_ms: now_ms,
            channel,
            character,
            name: self.names.get(&character).cloned(),
            sim,
            text,
        });
    }

    /// The kept lines after line `after` (0 for all) on `channel` (every public one when
    /// `None`), oldest first; at most `limit`, the newest of them.
    pub fn lines(&self, after: u64, channel: Option<&str>, limit: usize) -> Vec<ChatLine> {
        let matching: Vec<&ChatLine> = self
            .lines
            .iter()
            .filter(|line| line.id > after)
            .filter(|line| channel.is_none_or(|channel| line.channel == channel))
            .collect();
        matching[matching.len().saturating_sub(limit)..]
            .iter()
            .map(|line| (*line).clone())
            .collect()
    }
}

/// The channel name and text of a social call when it is a chat line on a public channel.
pub fn public_line(type_index: u64, body: &[u8]) -> Option<(&'static str, String)> {
    let Ok((_, SocialCall::Chat(ChatCall::Send { channel, body, .. }))) =
        SocialCall::decode(type_index, body)?
    else {
        return None;
    };
    let channel = public_channel(ChatChannel::from_wire(channel)?)?;
    Some((channel, body))
}

/// The chat log, shared by the bus reader and the routes.
pub type SharedChat = Arc<Mutex<ChatLog>>;

/// The log; a reader that panicked does not lock the others out.
pub fn lock(chat: &SharedChat) -> MutexGuard<'_, ChatLog> {
    chat.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the chat routes need.
#[derive(Debug, Clone)]
pub struct Chat {
    log: SharedChat,
    interval: Duration,
    closing: watch::Receiver<bool>,
}

impl Chat {
    /// Routes over `log` whose streams look for new lines every `interval` and end when
    /// `closing` turns `true`.
    pub fn new(log: SharedChat, interval: Duration, closing: watch::Receiver<bool>) -> Self {
        Self {
            log,
            interval,
            closing,
        }
    }

    /// The shared log.
    pub fn log(&self) -> &SharedChat {
        &self.log
    }
}

/// Starts the bus reader of the world `world` at `nats_url` on the current runtime.
pub fn start(nats_url: &str, world: Uuid, closing: watch::Receiver<bool>) -> Chat {
    let log = SharedChat::default();
    tokio::spawn(bus::run(nats_url.to_owned(), world, log.clone()));
    Chat::new(log, STREAM_INTERVAL, closing)
}

#[cfg(test)]
pub(crate) mod tests {
    use nw_bus::BusId;
    use nw_bus::social::SocialPlayer;
    use nw_messages::facet::FacetHeader;
    use nw_messages::social::chat::SEND_CHAT_MESSAGE_TYPE_INDEX;
    use nw_messages::social::groups::{GroupCall, LEAVE_GROUP_TYPE_INDEX, LEAVE_VALUE};
    use nw_messages::social::{CHAT_COMPONENT, GROUPS_COMPONENT};

    use super::*;

    const ENTITY: u64 = 17;
    pub(crate) const SIM: &str = "sim-1";

    pub(crate) fn character(number: u128) -> Uuid {
        Uuid::from_u128(number)
    }

    /// The social call of a chat line `text` on `channel`, as a client sends it.
    pub(crate) fn say(number: u128, channel: ChatChannel, text: &str) -> SocialInput {
        let recipient_name = if channel == ChatChannel::Whisper {
            "Friend".to_owned()
        } else {
            String::new()
        };
        let body = ChatCall::Send {
            channel: channel.wire(),
            body: text.to_owned(),
            recipient_name,
            links: Vec::new(),
        }
        .encode(FacetHeader::of(CHAT_COMPONENT, ENTITY))
        .expect("encode");
        SocialInput::Call {
            character: character(number),
            type_index: SEND_CHAT_MESSAGE_TYPE_INDEX,
            body,
        }
    }

    /// A player `name` joining the sim.
    pub(crate) fn joined(number: u128, name: &str) -> SocialInput {
        SocialInput::Joined(SocialPlayer {
            character: character(number),
            name: name.to_owned(),
            level: 0,
            icon: [0; nw_bus::social::ICON_LEN],
            pronoun: 0,
            sim: BusId::try_from(SIM.to_owned()).expect("id"),
            level_name: "lv".to_owned(),
            territories: Vec::new(),
            faction: 0,
            position: [0.0, 0.0],
            instanced: false,
        })
    }

    pub(crate) fn batch(inputs: Vec<SocialInput>) -> SocialBatch {
        SocialBatch {
            sim: BusId::try_from(SIM.to_owned()).expect("id"),
            inputs,
        }
    }

    #[test]
    fn public_lines_are_kept_with_the_senders_name() {
        let mut log = ChatLog::default();
        log.batch(
            batch(vec![
                joined(1, "Ada"),
                say(1, ChatChannel::Area, "hello area"),
                say(2, ChatChannel::Trading, "selling iron"),
            ]),
            50,
        );
        let lines = log.lines(0, None, MAX_LINES);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].channel, "area");
        assert_eq!(lines[0].name.as_deref(), Some("Ada"));
        assert_eq!(lines[0].text, "hello area");
        assert_eq!(lines[0].sim, SIM);
        assert_eq!(lines[0].at_ms, 50);
        assert_eq!(lines[1].name, None, "a name the site never saw");
        assert_eq!(lines[1].character, character(2));
    }

    #[test]
    fn whispers_group_raid_company_and_system_lines_are_dropped() {
        let mut log = ChatLog::default();
        let private = [
            ChatChannel::Whisper,
            ChatChannel::Group,
            ChatChannel::GroupAnnounce,
            ChatChannel::Raid,
            ChatChannel::RaidAnnounce,
            ChatChannel::Guild,
            ChatChannel::GuildOfficer,
            ChatChannel::GuildAnnounce,
            ChatChannel::System,
            ChatChannel::GroupAlert,
            ChatChannel::GameMode,
        ];
        log.batch(
            batch(
                private
                    .iter()
                    .map(|channel| say(1, *channel, "secret"))
                    .collect(),
            ),
            1,
        );
        assert!(log.lines(0, None, MAX_LINES).is_empty());
        log.batch(batch(vec![say(1, ChatChannel::Global, "open")]), 2);
        let lines = log.lines(0, None, MAX_LINES);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "open");
        assert_eq!(lines[0].id, 1, "a dropped line takes no number");
    }

    #[test]
    fn other_social_calls_and_bad_bodies_are_no_lines() {
        let mut log = ChatLog::default();
        let body = GroupCall::Leave { value: LEAVE_VALUE }
            .encode(FacetHeader::of(GROUPS_COMPONENT, ENTITY))
            .expect("encode");
        log.batch(
            batch(vec![
                SocialInput::Call {
                    character: character(1),
                    type_index: LEAVE_GROUP_TYPE_INDEX,
                    body,
                },
                SocialInput::Call {
                    character: character(1),
                    type_index: SEND_CHAT_MESSAGE_TYPE_INDEX,
                    body: vec![1, 2, 3],
                },
            ]),
            1,
        );
        assert!(log.lines(0, None, MAX_LINES).is_empty());
    }

    #[test]
    fn every_channel_is_either_public_or_dropped_as_the_plan_says() {
        let public: Vec<&str> = (0..=20)
            .filter_map(ChatChannel::from_wire)
            .filter_map(public_channel)
            .collect();
        assert_eq!(
            public,
            [
                "area",
                "area_announce",
                "global",
                "emote",
                "war",
                "recruitment",
                "help",
                "faction",
                "trading",
                "lobby"
            ]
        );
    }

    #[test]
    fn the_log_keeps_the_newest_lines_and_filters_by_channel_and_number() {
        let mut log = ChatLog::default();
        for index in 0..(MAX_LINES + 5) {
            let channel = if index % 2 == 0 {
                ChatChannel::Area
            } else {
                ChatChannel::Help
            };
            log.batch(batch(vec![say(1, channel, &index.to_string())]), 1);
        }
        let all = log.lines(0, None, usize::MAX);
        assert_eq!(all.len(), MAX_LINES);
        assert_eq!(all[0].text, "5");
        let last_id = all[MAX_LINES - 1].id;
        assert!(log.lines(last_id, None, MAX_LINES).is_empty());
        let help = log.lines(last_id - 4, Some("help"), MAX_LINES);
        assert_eq!(help.len(), 2);
        assert!(help.iter().all(|line| line.channel == "help"));
        assert_eq!(log.lines(0, None, 3).len(), 3);
        assert_eq!(log.lines(0, None, 3)[2].id, last_id, "the newest of them");
    }

    #[test]
    fn a_logout_forgets_the_name_and_a_handoff_keeps_it() {
        let mut log = ChatLog::default();
        log.batch(
            batch(vec![
                joined(1, "Ada"),
                SocialInput::Left {
                    character: character(1),
                    reason: LeaveReason::Handoff,
                },
                say(1, ChatChannel::Area, "still here"),
                SocialInput::Left {
                    character: character(1),
                    reason: LeaveReason::Logout,
                },
                say(1, ChatChannel::Area, "gone"),
            ]),
            1,
        );
        let lines = log.lines(0, None, MAX_LINES);
        assert_eq!(lines[0].name.as_deref(), Some("Ada"));
        assert_eq!(lines[1].name, None);
    }
}
