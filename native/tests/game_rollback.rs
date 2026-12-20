// SPDX-License-Identifier: AGPL-3.0-or-later
//! The rollback hook around the game's own comparison function, on objects laid out here:
//! `PROJECTNP_GAME_EXE="...\Bin64\NewWorld.exe" cargo test --test game_rollback -- --ignored`

use std::sync::atomic::{AtomicU32, Ordering};

use projectnp_native::{attach, host};
use windows_sys::Win32::System::LibraryLoader::{DONT_RESOLVE_DLL_REFERENCES, LoadLibraryExW};

/// The game's table of functions for a state.
const STATE_TABLE: usize = 0x80F_F208;
/// `return the address of the position`, a function of that table.
const POSITION_SLOT: usize = 0x20 / 8;

static ASKED: AtomicU32 = AtomicU32::new(0);

unsafe extern "system" fn name(_: usize) -> *const i8 {
    c"TestComponent".as_ptr()
}

unsafe extern "system" fn differs(_: usize) -> u8 {
    ASKED.fetch_add(1, Ordering::Relaxed);
    1
}

fn put(bytes: &mut [u64], at: usize, value: u64) {
    bytes[at / 8] = value;
}

#[test]
#[ignore = "needs the game program"]
fn the_hook_runs_around_the_games_comparison() {
    let exe = std::env::var("PROJECTNP_GAME_EXE").expect("PROJECTNP_GAME_EXE");
    let wide: Vec<u16> = exe.encode_utf16().chain([0]).collect();
    unsafe {
        let module = LoadLibraryExW(
            wide.as_ptr(),
            std::ptr::null_mut(),
            DONT_RESOLVE_DLL_REFERENCES,
        );
        assert!(!module.is_null(), "{}", std::io::Error::last_os_error());
        let base = module as usize;
        attach(base).expect("the hooks go in");

        let mut table = [0_u64; 20];
        table[1] = name as *const () as u64;
        table[0x60 / 8] = differs as *const () as u64;
        let component = [table.as_ptr() as u64];
        let list = [component.as_ptr() as u64];
        let mut owner = vec![0_u64; 0x1000 / 8];
        put(&mut owner, 0xCF0, list.as_ptr() as u64);
        put(&mut owner, 0xCF8, list.as_ptr() as u64 + 8);
        let mut client = vec![0_u64; 0x1800 / 8];
        put(&mut client, 8, owner.as_ptr() as u64);

        let state = |flags: u64, script_flags: u64| {
            let mut bytes = vec![0_u64; 0x6B0 / 8];
            put(&mut bytes, 0, (base + STATE_TABLE) as u64);
            put(&mut bytes, 0x450, flags);
            put(&mut bytes, 0x610, script_flags << 16);
            bytes
        };
        let compare: unsafe extern "system" fn(usize, usize, usize) -> usize =
            std::mem::transmute(host::address(base, host::STATES_DIFFER));
        assert_eq!(
            *(host::address(base, host::STATES_DIFFER) as *const u8),
            0xE9
        );
        assert_eq!(*(host::address(base, host::OWN_STATE) as *const u8), 0xE9);
        assert_eq!(
            *(host::address(base, host::ROLLBACK_SWITCH) as *const u8),
            0xE9
        );
        let run = |ours: &[u64], server: &[u64]| {
            compare(
                client.as_ptr() as usize,
                ours.as_ptr() as usize,
                server.as_ptr() as usize,
            ) & 0xFF
        };
        // Bit 13 of the flags differs: the game says so at once.
        assert_eq!(run(&state(0x2000, 0), &state(0, 0)), 1);
        // The server's state says "compare" (bit 1), ours "never roll back" (bit 3).
        assert_eq!(run(&state(0, 8), &state(0, 2)), 0);
        assert_eq!(ASKED.load(Ordering::Relaxed), 2);

        let ours = state(0, 0);
        let at = ours.as_ptr() as usize;
        let position: unsafe extern "system" fn(usize) -> usize =
            std::mem::transmute(*((base + STATE_TABLE) as *const usize).add(POSITION_SLOT));
        assert_eq!(position(at) - at, 0x460, "where the position is");
    }
}
