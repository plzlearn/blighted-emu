// SPDX-License-Identifier: AGPL-3.0-or-later
//! Runs the library against the real game program, mapped into this process but never started.
//!
//! `PROJECTNP_GAME_EXE="...\Bin64\NewWorld.exe" cargo test -- --ignored`

#![allow(unsafe_code)]

mod common;

use std::sync::atomic::Ordering;

use common::{call, link_runtime, map_game, new_lua, text};
use projectnp_native::lua::Api;
use projectnp_native::{attach, frame, host, lua};
use windows_sys::Win32::System::LibraryLoader::{DONT_RESOLVE_DLL_REFERENCES, LoadLibraryExW};

#[test]
#[ignore = "needs the game program"]
fn the_table_works_in_the_games_own_lua() {
    unsafe {
        let base = map_game();
        println!("mapped at {base:#x}");

        link_runtime(base);
        println!("linked");
        attach(base).expect("the build check passes and the hooks go in");
        for site in [
            host::MAIN_LOOP,
            host::SCRIPT_CONTEXT,
            host::SCRIPT_CONTEXT_END,
        ] {
            assert_eq!(
                *(host::address(base, site) as *const u8),
                0xE9,
                "{}",
                site.name
            );
        }
        assert_eq!(
            host::check(base, host::image_size(base)),
            Err("main loop"),
            "a hooked module is refused"
        );

        println!("hooked");
        let l = new_lua(base);
        println!("state {l:?}");
        let api = Api::new(base);
        lua::register(l);

        println!("registered");
        assert_eq!(call(api, l, c"Version", None), 0);
        assert_eq!(text(api, l), env!("CARGO_PKG_VERSION"));

        frame::FRAMES.store(1234, Ordering::Relaxed);
        assert_eq!(call(api, l, c"Frames", None), 0);
        assert_eq!(text(api, l), "1234");

        assert_eq!(call(api, l, c"Log", Some("hello")), 0);
        assert_eq!(
            call(api, l, c"Log", None),
            0,
            "a missing argument is ignored"
        );
        assert_eq!(lua::check_table(l), Ok(()));
        for _ in 0..1000 {
            lua::check_table(l).expect("repeated checks leave the stack as it was");
        }
        // No connection yet: nothing goes out or comes in, whatever the arguments are.
        for (name, results) in [(c"Connected", "0"), (c"Send", "0")] {
            assert_eq!(call(api, l, name, None), 0);
            assert_eq!(text(api, l), results);
        }
        assert_eq!(call(api, l, c"Receive", Some("text")), 0);
        // Calling a missing function is a Lua error that the game's pcall catches.
        assert_ne!(call(api, l, c"Missing", None), 0);
        assert!(text(api, l).contains("attempt to call"));
        // Many calls: the registered functions leave the stack as they found it.
        for _ in 0..1000 {
            lua::register(l);
        }
    }
}

/// Runs the loader stub the installer wrote into a patched copy:
/// `PROJECTNP_PATCHED_EXE="...\BlightedNewWorld.exe"`. The stub loads the library from this test
/// program's folder, where cargo puts it, and then runs the call it replaced.
#[test]
#[ignore = "needs a patched game program"]
fn the_stub_loads_the_library() {
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleA;
    let exe = std::env::var("PROJECTNP_PATCHED_EXE").expect("PROJECTNP_PATCHED_EXE");
    let wide: Vec<u16> = exe.encode_utf16().chain([0]).collect();
    let library = c"projectnp_native.dll".as_ptr().cast();
    unsafe {
        let module = LoadLibraryExW(
            wide.as_ptr(),
            std::ptr::null_mut(),
            DONT_RESOLVE_DLL_REFERENCES,
        );
        assert!(!module.is_null(), "{}", std::io::Error::last_os_error());
        let base = module as usize;
        link_runtime(base);
        assert!(GetModuleHandleA(library).is_null(), "not loaded yet");
        let pe = ((base + 0x3C) as *const u32).read() as usize;
        let entry = base + ((base + pe + 24 + 16) as *const u32).read() as usize;
        let to = ((entry + 5) as *const i32).read_unaligned();
        let stub: unsafe extern "system" fn() =
            std::mem::transmute((entry + 9).wrapping_add_signed(to as isize));
        stub();
        assert!(
            !GetModuleHandleA(library).is_null(),
            "the stub loaded the library"
        );
    }
}
