// SPDX-License-Identifier: AGPL-3.0-or-later
//! The message channel to the sim, beside the game's own messages on the same connection.
//!
//! Sending happens inside the game's own send calls (it has three, and sends dozens of messages a
//! second on them): only then is the connection certain to be
//! alive, so no address of it is ever kept. A buffer of the connection takes the finished bytes
//! of our message, so none of the game's message classes is involved. Receiving takes our
//! messages out before the game decodes them; that may be on another thread, so it only copies.
//!
//! The extension says hello every [`HELLO_EVERY`]. The answer times the round trip, and a sim
//! that took the player over learns of the extension the same way.

use std::collections::VecDeque;
use std::panic::catch_unwind;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use nw_extension::{
    CHANNEL_CONTROL, CHANNEL_ECHO, ENVELOPE_HEAD_LEN, Kind, MAX_CLIENT_PAYLOAD, MAX_SERVER_PAYLOAD,
    PACKET_UUID, Packet, body_of, client_frame,
};

use crate::log;
use crate::soak::Soak;

/// The game's own functions that send a message on a connection: [`on_send`], [`on_send_to`] and
/// [`on_send_on`] replace them, in this order.
pub static ORIGINAL_SENDS: [AtomicUsize; 3] = [const { AtomicUsize::new(0) }; 3];
/// The game's own function that takes a received message of a connection.
pub static ORIGINAL_RECEIVE: AtomicUsize = AtomicUsize::new(0);
/// The game module's base.
pub static BASE: AtomicUsize = AtomicUsize::new(0);
/// Set when something was not as expected: the channel then stays silent until the game ends.
static OFF: AtomicBool = AtomicBool::new(false);

/// Time between two hellos, and how long after an answer the link counts as up.
pub const HELLO_EVERY: Duration = Duration::from_secs(10);
const LINK_HOLDS: Duration = Duration::from_secs(25);
/// Hellos without any answer since the game began, and the time between two after that: a server
/// that does not know the extension may close the connection for each.
const MOST_UNANSWERED: u32 = 3;
const HELLO_SELDOM: Duration = Duration::from_secs(300);
/// Time between two report lines while the link is up.
const REPORT_EVERY: Duration = Duration::from_secs(60);
/// Messages kept for the mods, and bytes of them; the oldest go first.
const MOST_KEPT: usize = 512;
const MOST_KEPT_BYTES: usize = 4 * 1024 * 1024;
/// Messages that wait for the next send of the game.
const MOST_WAITING: usize = 64;
/// Messages sent with one send of the game, so a backlog makes no burst.
const MOST_AT_ONCE: usize = 4;

/// Tables of functions (offsets from the base) that tell what an object is.
mod table {
    /// The client's connection to the server.
    pub const CONNECTION: usize = 0x859_1F58;
    /// Its transport connection.
    pub const TRANSPORT: usize = 0x858_D7F8;
    /// A buffer that bytes are written to.
    pub const BUFFER: usize = 0x858_41B0;
}
/// Fields and function slots of those objects.
mod place {
    /// Connection: what serializes and sends.
    pub const SENDER: usize = 0x118;
    /// Connection: a byte, 1 once the server accepted the registration.
    pub const REGISTERED: usize = 0x601;
    /// Sender: the transport connection.
    pub const TRANSPORT: usize = 0x60;
    /// Transport: `(self, *mut [buffer, count])` gives an empty buffer with one reference.
    pub const TAKE_BUFFER: usize = 0x38;
    /// Transport: `(self, *mut [buffer, count], reliable)` queues it under a lock and takes the
    /// reference, or leaves it when the transport is closed.
    pub const SEND: usize = 0x40;
    /// Buffer: `(self, *const u8, length)`.
    pub const WRITE: usize = 0x40;
    /// The buffer's count: strong and weak references, and what runs at the last of each.
    pub const STRONG: usize = 0x8;
    pub const WEAK: usize = 0xC;
    pub const END_STRONG: usize = 0x8;
    pub const END_WEAK: usize = 0x10;
}

/// A message of the sim, kept for the mods.
struct Message {
    /// Counts all kept messages since the game's start, from 1.
    number: u64,
    channel: u8,
    payload: Vec<u8>,
}

struct State {
    waiting: VecDeque<Vec<u8>>,
    kept: VecDeque<Message>,
    kept_bytes: usize,
    last_number: u64,
    sequence: u32,
    /// The last hello: its sequence and time.
    hello: Option<(u32, Instant)>,
    welcome: Option<Instant>,
    /// Hellos since the game began, until the first answer.
    unanswered: u32,
    up: bool,
    round_trip: Duration,
    reported: Option<Instant>,
    /// The running test of the channel ([`crate::soak`]).
    soak: Option<Soak>,
    /// Counts for the report line.
    sent: u64,
    received: u64,
    lost: u64,
}

static STATE: Mutex<State> = Mutex::new(State::new());

impl State {
    const fn new() -> Self {
        Self {
            waiting: VecDeque::new(),
            kept: VecDeque::new(),
            kept_bytes: 0,
            last_number: 0,
            sequence: 0,
            hello: None,
            welcome: None,
            unanswered: 0,
            up: false,
            round_trip: Duration::ZERO,
            reported: None,
            soak: None,
            sent: 0,
            received: 0,
            lost: 0,
        }
    }

    fn next_sequence(&mut self) -> u32 {
        self.sequence = self.sequence.wrapping_add(1);
        self.sequence
    }

    /// What to send now, at most [`MOST_AT_ONCE`] frames.
    fn due(&mut self, now: Instant) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        let every = if self.welcome.is_none() && self.unanswered >= MOST_UNANSWERED {
            HELLO_SELDOM
        } else {
            HELLO_EVERY
        };
        if self
            .hello
            .is_none_or(|(_, at)| now.duration_since(at) >= every)
        {
            self.unanswered += 1;
            if self.welcome.is_none() && self.unanswered == MOST_UNANSWERED {
                log::line("net: no answer so far, asking seldom from now on");
            }
            let sequence = self.next_sequence();
            self.hello = Some((sequence, now));
            out.push(frame(
                CHANNEL_CONTROL,
                sequence,
                env!("CARGO_PKG_VERSION").as_bytes(),
            ));
        }
        self.check_link(now);
        if self.up {
            if let Some(payload) = self.soak.as_mut().and_then(|soak| soak.due(now)) {
                let sequence = self.next_sequence();
                out.push(frame(CHANNEL_ECHO, sequence, &payload));
            }
            while out.len() < MOST_AT_ONCE
                && let Some(next) = self.waiting.pop_front()
            {
                out.push(next);
            }
        }
        self.sent += out.len() as u64;
        out
    }

    fn check_link(&mut self, now: Instant) {
        let holds = self
            .welcome
            .is_some_and(|at| now.duration_since(at) < LINK_HOLDS);
        if self.up && !holds {
            self.up = false;
            self.lost += self.waiting.len() as u64;
            self.waiting.clear();
            log::line("net: the server no longer answers");
        }
    }

    fn take(&mut self, packet: &Packet<'_>, now: Instant) {
        self.received += 1;
        if packet.channel == CHANNEL_CONTROL {
            if packet.kind == Kind::Reply
                && let Some((sequence, at)) = self.hello
                && sequence == packet.sequence
            {
                self.round_trip = now.duration_since(at);
                self.welcome = Some(now);
                let first = !self.up;
                self.up = true;
                if first && self.soak.is_none() && Soak::wanted() {
                    log::line("net test: begins");
                    self.soak = Some(Soak::default());
                }
                if first
                    || self
                        .reported
                        .is_none_or(|at| now.duration_since(at) >= REPORT_EVERY)
                {
                    self.reported = Some(now);
                    log::line(&format!(
                        "net: {}, round trip {} ms, {} sent, {} received, {} lost",
                        if first { "link is up" } else { "link holds" },
                        self.round_trip.as_millis(),
                        self.sent,
                        self.received,
                        self.lost
                    ));
                }
            }
            return;
        }
        if packet.channel == CHANNEL_ECHO
            && let Some(report) = self
                .soak
                .as_mut()
                .and_then(|soak| soak.take(packet.payload))
        {
            if let Some(report) = report {
                log::line(&report);
            }
            return;
        }
        self.last_number += 1;
        self.kept_bytes += packet.payload.len();
        self.kept.push_back(Message {
            number: self.last_number,
            channel: packet.channel,
            payload: packet.payload.to_vec(),
        });
        while self.kept.len() > MOST_KEPT || self.kept_bytes > MOST_KEPT_BYTES {
            let Some(old) = self.kept.pop_front() else {
                break;
            };
            self.kept_bytes -= old.payload.len();
        }
    }
}

fn frame(channel: u8, sequence: u32, payload: &[u8]) -> Vec<u8> {
    client_frame(
        &Packet {
            channel,
            kind: Kind::Request,
            sequence,
            payload,
        }
        .envelope(),
    )
}

/// Whether the sim answers.
pub fn connected() -> bool {
    STATE.lock().is_ok_and(|mut state| {
        state.check_link(Instant::now());
        state.up
    })
}

/// Queues a request for the sim; `false` when the link is down, the queue is full, the payload
/// is too long or the channel is the extension's own.
pub fn send(channel: u8, payload: &[u8]) -> bool {
    if channel == CHANNEL_CONTROL || payload.len() > MAX_CLIENT_PAYLOAD || !connected() {
        return false;
    }
    let Ok(mut state) = STATE.lock() else {
        return false;
    };
    if state.waiting.len() >= MOST_WAITING {
        return false;
    }
    let sequence = state.next_sequence();
    state.waiting.push_back(frame(channel, sequence, payload));
    true
}

/// The oldest kept message of `channel` after message `after`, with its number. Reading takes
/// nothing away: each UI canvas has its own Lua and keeps its own place.
pub fn receive(channel: u8, after: u64) -> Option<(u64, Vec<u8>)> {
    let state = STATE.lock().ok()?;
    state
        .kept
        .iter()
        .find(|message| message.channel == channel && message.number > after)
        .map(|message| (message.number, message.payload.clone()))
}

fn fail(what: &str) {
    if !OFF.swap(true, Ordering::AcqRel) {
        log::line(&format!("net: off: {what}"));
    }
}

unsafe fn word(at: usize) -> usize {
    // SAFETY: the caller names a field of a live object of the game.
    unsafe { (at as *const usize).read() }
}

type Send = unsafe extern "system-unwind" fn(usize, usize, usize, usize, usize, usize) -> usize;

/// Runs in place of a send function of the game: first sends what waits here, then runs it.
/// The three take the connection first; six arguments pass on all that any of them reads.
macro_rules! send_hook {
    ($($(#[$doc:meta])* $name:ident = $index:literal;)*) => {$(
        $(#[$doc])*
        ///
        /// # Safety
        ///
        /// Only the game calls it, after [`ORIGINAL_SENDS`] and [`BASE`] are set.
        pub unsafe extern "system-unwind" fn $name(
            connection: usize,
            b: usize,
            c: usize,
            d: usize,
            e: usize,
            f: usize,
        ) -> usize {
            // SAFETY: the game is about to use the connection, so it is alive.
            let _ = catch_unwind(|| unsafe { flush(connection) });
            // SAFETY: the slot holds the trampoline of the function this one replaces.
            unsafe {
                let original: Send =
                    std::mem::transmute(ORIGINAL_SENDS[$index].load(Ordering::Acquire));
                original(connection, b, c, d, e, f)
            }
        }
    )*};
}

send_hook! {
    /// For [`host::SEND`](crate::host::SEND).
    on_send = 0;
    /// For [`host::SEND_TO`](crate::host::SEND_TO).
    on_send_to = 1;
    /// For [`host::SEND_ON`](crate::host::SEND_ON).
    on_send_on = 2;
}

unsafe fn flush(connection: usize) {
    if OFF.load(Ordering::Acquire) {
        return;
    }
    let base = BASE.load(Ordering::Acquire);
    // SAFETY: the connection is alive, and each object is used only after its table of functions
    // said what it is.
    unsafe {
        if word(connection) != base + table::CONNECTION {
            return fail("another kind of connection");
        }
        if ((connection + place::REGISTERED) as *const u8).read() != 1 {
            return;
        }
        let sender = word(connection + place::SENDER);
        if sender == 0 {
            return;
        }
        let transport = word(sender + place::TRANSPORT);
        if transport == 0 {
            return;
        }
        if word(transport) != base + table::TRANSPORT {
            return fail("another kind of transport");
        }
        // The lock is free again before the game's code runs.
        let due = match STATE.try_lock() {
            Ok(mut state) => state.due(Instant::now()),
            Err(_) => return,
        };
        for frame in due {
            if !transmit(base, transport, &frame) {
                return;
            }
        }
    }
}

/// Sends `frame` reliably on `transport`.
unsafe fn transmit(base: usize, transport: usize, frame: &[u8]) -> bool {
    type Take = unsafe extern "system-unwind" fn(usize, *mut [usize; 2]) -> usize;
    type Write = unsafe extern "system-unwind" fn(usize, *const u8, usize) -> usize;
    type Queue = unsafe extern "system-unwind" fn(usize, *mut [usize; 2], u8) -> usize;
    // SAFETY: the same calls in the same order as the game's own send function.
    unsafe {
        let functions = word(transport);
        let mut buffer = [0_usize; 2];
        let take: Take = std::mem::transmute(word(functions + place::TAKE_BUFFER));
        take(transport, &mut buffer);
        if buffer[0] == 0 {
            fail("no buffer");
            return false;
        }
        let known = word(buffer[0]) == base + table::BUFFER;
        if known {
            let write: Write = std::mem::transmute(word(word(buffer[0]) + place::WRITE));
            write(buffer[0], frame.as_ptr(), frame.len());
            let queue: Queue = std::mem::transmute(word(functions + place::SEND));
            queue(transport, &mut buffer, 1);
        } else {
            fail("another kind of buffer");
        }
        release(buffer[1]);
        known
    }
}

/// Gives up one reference of the count at `count`, if there is still one.
unsafe fn release(count: usize) {
    use std::sync::atomic::AtomicI32;
    type End = unsafe extern "system-unwind" fn(usize) -> usize;
    if count == 0 {
        return;
    }
    // SAFETY: the reference is ours, so the count is alive until its last weak one goes.
    unsafe {
        let last = |field: usize| {
            (*((count + field) as *const AtomicI32)).fetch_sub(1, Ordering::AcqRel) == 1
        };
        let end = |slot: usize| {
            let function: End = std::mem::transmute(word(word(count) + slot));
            function(count)
        };
        if last(place::STRONG) {
            end(place::END_STRONG);
            if last(place::WEAK) {
                end(place::END_WEAK);
            }
        }
    }
}

/// The game's view of received bytes.
#[repr(C)]
#[derive(Debug)]
pub struct ReadBuffer {
    /// The first byte.
    pub begin: *const u8,
    /// After the last byte.
    pub end: *const u8,
    /// The next byte to read.
    pub cursor: *const u8,
}

type Receive = unsafe extern "system-unwind" fn(usize, *const u32, usize, *mut ReadBuffer) -> usize;

/// Runs in place of the game's receive function: takes our messages, and passes on all others.
///
/// # Safety
///
/// Only the game calls it, after [`ORIGINAL_RECEIVE`] is set.
pub unsafe extern "system-unwind" fn on_receive(
    connection: usize,
    size: *const u32,
    c: usize,
    buffer: *mut ReadBuffer,
) -> usize {
    // SAFETY: the arguments are those the game's own function reads.
    let ours = catch_unwind(|| unsafe { take(size, buffer) }).unwrap_or(false);
    if ours {
        return 0;
    }
    // SAFETY: ORIGINAL_RECEIVE is the trampoline of the function this one replaces.
    unsafe {
        let original: Receive = std::mem::transmute(ORIGINAL_RECEIVE.load(Ordering::Acquire));
        original(connection, size, c, buffer)
    }
}

/// Whether the message in `buffer` is one of ours, which is then read to its end and kept.
unsafe fn take(size: *const u32, buffer: *mut ReadBuffer) -> bool {
    // SAFETY: as the game's own function reads them.
    let (bytes, buffer) = unsafe {
        let (length, buffer) = (size.read() as usize, &mut *buffer);
        let left = (buffer.end as usize).saturating_sub(buffer.cursor as usize);
        let length = length.min(left);
        if length < ENVELOPE_HEAD_LEN {
            return false;
        }
        (std::slice::from_raw_parts(buffer.cursor, length), buffer)
    };
    // Most messages of the game end here: their third byte is no 0.
    if bytes[2] != 0 || bytes[3] != PACKET_UUID[0] {
        return false;
    }
    let Some(body) = body_of(bytes) else {
        return false;
    };
    buffer.cursor = bytes.as_ptr_range().end;
    match Packet::decode(body, MAX_SERVER_PAYLOAD) {
        Ok(packet) => {
            if let Ok(mut state) = STATE.lock() {
                state.take(&packet, Instant::now());
            }
        }
        Err(error) => log::line(&format!("net: a packet does not read: {error}")),
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Seconds at which a hello goes out in the first `seconds`, asked every second; the server
    /// answers those from `answers_from` on.
    fn hellos(seconds: u64, answers_from: Option<u64>) -> Vec<u64> {
        crate::soak::LOOK_FOR_FILE.store(false, Ordering::Relaxed);
        let (mut state, start) = (State::new(), Instant::now());
        (0..seconds)
            .filter(|second| {
                let now = start + Duration::from_secs(*second);
                let sent = !state.due(now).is_empty();
                if sent && answers_from.is_some_and(|from| *second >= from) {
                    let (sequence, _) = state.hello.expect("sent");
                    let welcome = Packet {
                        channel: CHANNEL_CONTROL,
                        kind: Kind::Reply,
                        sequence,
                        payload: &[1],
                    };
                    state.take(&welcome, now);
                    assert!(state.up);
                }
                sent
            })
            .collect()
    }

    #[test]
    fn a_server_that_never_answers_is_asked_seldom() {
        assert_eq!(hellos(700, None), [0, 10, 20, 320, 620]);
        assert_eq!(hellos(45, Some(10)), [0, 10, 20, 30, 40]);
    }

    #[test]
    fn the_link_goes_down_without_answers_and_old_messages_go_first() {
        let (mut state, start) = (State::new(), Instant::now());
        state.up = true;
        state.welcome = Some(start);
        state.waiting.push_back(vec![1]);
        state.check_link(start + LINK_HOLDS);
        assert!(!state.up && state.waiting.is_empty());
        for _ in 0..MOST_KEPT + 5 {
            let packet = Packet {
                channel: 9,
                kind: Kind::Event,
                sequence: 0,
                payload: b"ab",
            };
            state.take(&packet, start);
        }
        assert_eq!(state.kept.len(), MOST_KEPT);
        assert_eq!(state.kept_bytes, 2 * MOST_KEPT);
        assert_eq!(state.kept.front().map(|message| message.number), Some(6));
    }
}
