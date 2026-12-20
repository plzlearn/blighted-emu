// SPDX-License-Identifier: AGPL-3.0-or-later
//! The message channel through the game's own buffer pool, buffers and send queue, on objects
//! laid out here: `PROJECTNP_GAME_EXE="...\Bin64\NewWorld.exe" cargo test --test game_net --
//! --ignored`

#![allow(unsafe_code)]

mod common;

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::{call, link_runtime, map_game, new_lua, text};
use nw_extension::{CHANNEL_CONTROL, CHANNEL_ECHO, Kind, MAX_SERVER_PAYLOAD, PROTOCOL, Packet};
use projectnp_native::lua::{self, Api, GLOBALS};
use projectnp_native::net::{self, ReadBuffer};
use projectnp_native::{attach, host};
use windows_sys::Win32::System::Memory::{PAGE_EXECUTE_READWRITE, VirtualProtect};

const CONNECTION: usize = 0x859_1F58;
const TRANSPORT: usize = 0x858_D7F8;
const BUFFER: usize = 0x858_41B0;
const SERIALIZER: usize = 0x859_2088;
/// The table of the serializer: writes the checksum and the length in front of a message.
const WRITE_HEADER: usize = 0x18 / 8;
/// Room in each buffer, so the game's allocator, which never started, is not needed.
const ROOM: usize = 64 * 1024;

static SENDS: AtomicUsize = AtomicUsize::new(0);
static PASSED_ON: AtomicUsize = AtomicUsize::new(0);
static RECYCLED: AtomicUsize = AtomicUsize::new(0);
static LAST: Mutex<(usize, usize)> = Mutex::new((0, 0));

unsafe extern "system-unwind" fn original_send(
    connection: usize,
    message: usize,
    _: usize,
    _: usize,
    _: usize,
    _: usize,
) -> usize {
    SENDS.fetch_add(1, Ordering::Relaxed);
    *LAST.lock().unwrap() = (connection, message);
    77
}
unsafe extern "system-unwind" fn original_receive(
    _: usize,
    _: *const u32,
    _: usize,
    _: *mut ReadBuffer,
) -> usize {
    PASSED_ON.fetch_add(1, Ordering::Relaxed);
    0
}
/// The two functions of the game's function objects: copy or free, and call.
unsafe extern "system" fn manage(_: usize, _: usize, _: u32) -> usize {
    0
}
/// Takes a buffer back. The memory is the test's, so a weak reference more keeps the game from
/// freeing it.
unsafe extern "system" fn recycle(_: usize, buffer: usize) -> usize {
    unsafe { *((buffer - 0x50 + 0xC) as *mut u32) += 1 };
    RECYCLED.fetch_add(1, Ordering::Relaxed);
    0
}

/// The game's clock needs a thread the game set up, so here it always says 1.
unsafe fn stop_clock(base: usize) {
    /// `mov eax, 1; ret`
    const ONE: [u8; 6] = [0xB8, 1, 0, 0, 0, 0xC3];
    let clock = (base + 0x616_3BB0) as *mut u8;
    let mut old = 0;
    unsafe {
        VirtualProtect(clock.cast(), ONE.len(), PAGE_EXECUTE_READWRITE, &mut old);
        clock.copy_from_nonoverlapping(ONE.as_ptr(), ONE.len());
        VirtualProtect(clock.cast(), ONE.len(), old, &mut old);
    }
}

fn put(words: &mut [usize], at: usize, value: usize) {
    words[at / 8] = value;
}

/// The objects of a connection, as far as the game's functions read them.
struct World {
    base: usize,
    connection: Vec<usize>,
    transport: Vec<usize>,
    hub: Vec<usize>,
    _sender: Vec<usize>,
    _pool: Vec<usize>,
    _queue: Vec<usize>,
    recycler: [usize; 2],
    buffers: Vec<(Vec<usize>, Vec<u8>)>,
}

impl World {
    fn new(base: usize) -> Box<Self> {
        let mut pool = vec![0_usize; 64];
        let mut queue = vec![0_usize; 4 * 64];
        let mut hub = vec![0_usize; 0x500 / 8];
        // The queue of messages to send. Its lock is free as zeros.
        put(&mut hub, 0x190, queue.as_mut_ptr() as usize);
        put(&mut hub, 0x198, queue.as_mut_ptr() as usize);
        put(&mut hub, 0x1A0, queue.as_ptr_range().end as usize);
        // The pool of buffers. Its lock is free as zeros.
        put(&mut hub, 0x3D0 + 0x18, pool.as_mut_ptr() as usize);
        put(&mut hub, 0x3D0 + 0x20, pool.as_mut_ptr() as usize);
        let mut transport = vec![0_usize; 0x340 / 8];
        put(&mut transport, 0, base + TRANSPORT);
        put(&mut transport, 0x2F8, hub.as_ptr() as usize);
        put(&mut transport, 0x300, 0xABCD);
        let mut sender = vec![0_usize; 0x168 / 8];
        put(&mut sender, 0x60, transport.as_ptr() as usize);
        let mut connection = vec![0_usize; 0x800 / 8];
        put(&mut connection, 0, base + CONNECTION);
        put(&mut connection, 0x118, sender.as_ptr() as usize);
        Box::new(Self {
            base,
            connection,
            transport,
            hub,
            _sender: sender,
            _pool: pool,
            _queue: queue,
            recycler: [manage as *const () as usize, recycle as *const () as usize],
            buffers: Vec::new(),
        })
    }

    /// Puts an empty buffer into the pool.
    fn add_buffer(&mut self) {
        let mut holder = vec![0_usize; 0xD8 / 8];
        let mut data = vec![0xEE_u8; ROOM];
        put(&mut holder, 0x50, self.base + BUFFER);
        put(&mut holder, 0x58, data.as_mut_ptr() as usize);
        put(&mut holder, 0x68, ROOM);
        put(&mut holder, 0x98, self.recycler.as_ptr() as usize);
        let end = self.hub[(0x3D0 + 0x20) / 8];
        unsafe { (end as *mut usize).write(holder.as_ptr() as usize) };
        self.hub[(0x3D0 + 0x20) / 8] = end + 8;
        self.buffers.push((holder, data));
    }

    /// The bytes the game's queue holds now, with whether each goes reliably; empties it.
    unsafe fn queued(&mut self) -> Vec<(Vec<u8>, u32)> {
        let (begin, end) = (self.hub[0x190 / 8], self.hub[0x198 / 8]);
        self.hub[0x198 / 8] = begin;
        (begin..end)
            .step_by(32)
            .map(|at| unsafe {
                let item = std::slice::from_raw_parts(at as *const usize, 4);
                assert_eq!(item[0], 0xABCD, "the transport's target");
                let buffer = std::slice::from_raw_parts(item[1] as *const usize, 8);
                let count = item[2] as *const u32;
                assert_eq!(count.add(2).read(), 1, "the queue holds the one reference");
                let bytes = std::slice::from_raw_parts(buffer[1] as *const u8, buffer[2]);
                (bytes.to_vec(), item[3] as u32)
            })
            .collect()
    }

    /// The game sends a message of its own: calls the hooked function.
    unsafe fn game_sends(&self) {
        static TURN: AtomicUsize = AtomicUsize::new(0);
        let site =
            [host::SEND, host::SEND_TO, host::SEND_ON][TURN.fetch_add(1, Ordering::Relaxed) % 3];
        let before = SENDS.load(Ordering::Relaxed);
        let connection = self.connection.as_ptr() as usize;
        unsafe {
            let send: unsafe extern "system-unwind" fn(usize, usize, usize, usize) -> usize =
                std::mem::transmute(host::address(self.base, site));
            assert_eq!(send(connection, 0x1234, 5, 6), 77);
        }
        assert_eq!(SENDS.load(Ordering::Relaxed), before + 1);
        assert_eq!(*LAST.lock().unwrap(), (connection, 0x1234));
    }

    /// The server's `envelope` arrives; whether the game got it.
    unsafe fn arrives(&self, envelope: &[u8]) -> bool {
        let before = PASSED_ON.load(Ordering::Relaxed);
        let size = envelope.len() as u32;
        let range = envelope.as_ptr_range();
        let mut buffer = ReadBuffer {
            begin: range.start,
            end: range.end,
            cursor: range.start,
        };
        unsafe {
            let receive: unsafe extern "system-unwind" fn(
                usize,
                *const u32,
                usize,
                *mut ReadBuffer,
            ) -> usize = std::mem::transmute(host::address(self.base, host::RECEIVE));
            receive(self.connection.as_ptr() as usize, &size, 0, &mut buffer);
        }
        let passed = PASSED_ON.load(Ordering::Relaxed) > before;
        assert_eq!(
            buffer.cursor,
            if passed { range.start } else { range.end },
            "ours is read to its end, others are left alone"
        );
        passed
    }
}

/// The packet in a client message, after its frame is checked against [`nw_extension`].
fn packet(frame: &[u8]) -> (u8, u32, Vec<u8>) {
    let envelope = &frame[24..];
    assert_eq!(frame, nw_extension::client_frame(envelope));
    let body = nw_extension::body_of(envelope).expect("ours");
    let packet = Packet::decode(body, usize::MAX).expect("packet");
    assert_eq!(packet.kind, Kind::Request);
    (packet.channel, packet.sequence, packet.payload.to_vec())
}

fn from_server(channel: u8, kind: Kind, sequence: u32, payload: &[u8]) -> Vec<u8> {
    Packet {
        channel,
        kind,
        sequence,
        payload,
    }
    .envelope()
}

#[test]
#[ignore = "needs the game program"]
fn packets_go_through_the_games_own_queue() {
    unsafe {
        let base = map_game();
        link_runtime(base);
        stop_clock(base);
        attach(base).expect("the hooks go in");
        projectnp_native::soak::LOOK_FOR_FILE.store(false, Ordering::Relaxed);
        for slot in &net::ORIGINAL_SENDS {
            slot.store(original_send as *const () as usize, Ordering::Release);
        }
        net::ORIGINAL_RECEIVE.store(original_receive as *const () as usize, Ordering::Release);
        let mut world = World::new(base);
        for _ in 0..5 {
            world.add_buffer();
        }

        // Before the registration nothing of ours goes out.
        world.game_sends();
        assert!(world.queued().is_empty());
        assert!(!net::connected() && !net::send(CHANNEL_ECHO, b"early"));

        // Then a hello does, once.
        world.connection[0x601 / 8] |= 1 << 8;
        world.game_sends();
        world.game_sends();
        let sent = world.queued();
        assert_eq!(sent.len(), 1);
        let (channel, sequence, payload) = packet(&sent[0].0);
        assert_eq!((channel, sent[0].1), (CHANNEL_CONTROL, 1), "reliable");
        assert_eq!(payload, env!("CARGO_PKG_VERSION").as_bytes());

        // The game's own code writes the same frame around the envelope.
        {
            let mut data = vec![0_u8; ROOM];
            data[8 + 16..][..sent[0].0.len() - 24].copy_from_slice(&sent[0].0[24..]);
            let length = sent[0].0.len();
            let buffer = [
                base + BUFFER,
                data.as_mut_ptr() as usize,
                length,
                ROOM,
                0,
                length,
            ];
            let serializer = [base + SERIALIZER, 0, 0];
            let write: unsafe extern "system" fn(*const usize, usize, u32, *const usize) =
                std::mem::transmute(*((base + SERIALIZER) as *const usize).add(WRITE_HEADER));
            write(serializer.as_ptr(), 0, (length - 8) as u32, buffer.as_ptr());
            assert_eq!(data[..length], sent[0].0, "the game's checksum and length");
        }

        // The answer opens the link; a wrong one does not.
        assert!(!world.arrives(&from_server(
            CHANNEL_CONTROL,
            Kind::Reply,
            sequence + 9,
            &[1]
        )));
        assert!(!net::connected());
        let welcome = from_server(CHANNEL_CONTROL, Kind::Reply, sequence, &[PROTOCOL]);
        assert!(!world.arrives(&welcome), "the game never sees it");
        assert!(net::connected());

        // The mods' side, through the game's own Lua.
        let l = new_lua(base);
        let api = Api::new(base);
        lua::register(l);
        assert_eq!(call(api, l, c"Connected", None), 0);
        assert_eq!(text(api, l), "1");
        api.get_field(l, GLOBALS, c"ProjectNP".as_ptr());
        api.get_field(l, -1, c"Send".as_ptr());
        api.push_integer(l, CHANNEL_ECHO as isize);
        api.push_string(l, "hi\0there");
        assert_eq!(api.pcall(l, 2, 1, 0), 0);
        assert_eq!(text(api, l), "1");
        assert!(
            world.queued().is_empty(),
            "it waits for the game's next send"
        );
        world.game_sends();
        let sent = world.queued();
        assert_eq!(sent.len(), 1);
        let (channel, echo, payload) = packet(&sent[0].0);
        assert_eq!((channel, &payload[..]), (CHANNEL_ECHO, &b"hi\0there"[..]));
        assert!(!world.arrives(&from_server(CHANNEL_ECHO, Kind::Reply, echo, &payload)));
        assert!(!world.arrives(&from_server(9, Kind::State, 1, b"state")));
        let receive = |after: isize| {
            api.get_field(l, GLOBALS, c"ProjectNP".as_ptr());
            api.get_field(l, -1, c"Receive".as_ptr());
            api.push_integer(l, CHANNEL_ECHO as isize);
            api.push_integer(l, after);
            assert_eq!(api.pcall(l, 2, 2, 0), 0);
            (api.to_integer(l, -2), api.type_of(l, -1))
        };
        assert_eq!(receive(0), (1, 4));
        assert_eq!(text(api, l), "hi\0there");
        assert_eq!(receive(1), (0, 0), "nothing after it: two nils");
        assert_eq!(net::receive(9, 0), Some((2, b"state".to_vec())));

        // What is not ours goes on to the game, also when it is cut short.
        assert!(world.arrives(&[0, 1, 0x85, 1, 2, 3]));
        assert!(world.arrives(&welcome[..18]));
        assert!(world.arrives(&[]));
        // Ours but broken: dropped, and the game never sees it.
        assert!(!world.arrives(&welcome[..21]));
        assert!(!world.arrives(&from_server(
            9,
            Kind::Event,
            2,
            &vec![0; MAX_SERVER_PAYLOAD + 1]
        )));

        // Limits of the sending side.
        assert!(!net::send(CHANNEL_CONTROL, b""));
        assert!(!net::send(
            CHANNEL_ECHO,
            &[0; nw_extension::MAX_CLIENT_PAYLOAD + 1]
        ));
        let queued = (0..1000)
            .filter(|_| net::send(CHANNEL_ECHO, b"flood"))
            .count();
        assert_eq!(queued, 64);

        // A closed transport does not take the buffer: ours goes back to the pool, once.
        world.transport[0x300 / 8] = 0;
        world.add_buffer();
        world.add_buffer();
        let before = RECYCLED.load(Ordering::Relaxed);
        world.game_sends();
        assert!(world.queued().is_empty());
        assert_eq!(RECYCLED.load(Ordering::Relaxed) - before, 4);
        let returned = world
            .buffers
            .iter()
            .filter(|(holder, _)| holder[1] == 1 << 32)
            .count();
        assert_eq!(
            returned, 4,
            "no strong reference, and only the test's weak one"
        );

        // Another kind of connection: off, and the game goes on.
        world.connection[0] = 0x1000;
        world.game_sends();
        world.connection[0] = base + CONNECTION;
        world.transport[0x300 / 8] = 0xABCD;
        world.game_sends();
        assert!(world.queued().is_empty(), "off for good");
    }
}
