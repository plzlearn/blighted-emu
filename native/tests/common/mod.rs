// SPDX-License-Identifier: AGPL-3.0-or-later
//! The real game program, mapped into the test process but never started.

#![allow(unsafe_code, dead_code)]

use std::ffi::{c_int, c_void};

use projectnp_native::lua::{Api, GLOBALS, State};
use windows_sys::Win32::System::LibraryLoader::{
    DONT_RESOLVE_DLL_REFERENCES, GetProcAddress, LoadLibraryA, LoadLibraryExW,
};
use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};

/// Maps the program that `PROJECTNP_GAME_EXE` names; returns its base.
pub unsafe fn map_game() -> usize {
    let exe = std::env::var("PROJECTNP_GAME_EXE").expect("PROJECTNP_GAME_EXE");
    let wide: Vec<u16> = exe.encode_utf16().chain([0]).collect();
    unsafe {
        let module = LoadLibraryExW(
            wide.as_ptr(),
            std::ptr::null_mut(),
            DONT_RESOLVE_DLL_REFERENCES,
        );
        assert!(!module.is_null(), "{}", std::io::Error::last_os_error());
        module as usize
    }
}

const LUA_NEWSTATE: usize = 0x795_4F20;

unsafe extern "C" {
    fn realloc(block: *mut c_void, size: usize) -> *mut c_void;
    fn free(block: *mut c_void);
}

unsafe extern "C" fn allocate(
    _: *mut c_void,
    block: *mut c_void,
    _: usize,
    new: usize,
) -> *mut c_void {
    unsafe {
        if new == 0 {
            free(block);
            std::ptr::null_mut()
        } else {
            realloc(block, new)
        }
    }
}

type Allocate = unsafe extern "C" fn(*mut c_void, *mut c_void, usize, usize) -> *mut c_void;
type NewState = unsafe extern "C" fn(Allocate, *mut c_void) -> State;

pub unsafe fn text(api: Api, l: State) -> String {
    let mut length = 0;
    unsafe {
        let bytes = api.to_string(l, -1, &mut length);
        assert!(
            !bytes.is_null(),
            "a string is on top, type {}",
            api.type_of(l, -1)
        );
        String::from_utf8_lossy(std::slice::from_raw_parts(bytes, length)).into_owned()
    }
}

pub unsafe fn call(api: Api, l: State, name: &std::ffi::CStr, argument: Option<&str>) -> c_int {
    unsafe {
        api.get_field(l, GLOBALS, c"ProjectNP".as_ptr());
        api.get_field(l, -1, name.as_ptr());
        if let Some(argument) = argument {
            api.push_string(l, argument);
        }
        api.pcall(l, c_int::from(argument.is_some()), 1, 0)
    }
}

/// Fills in the module's imports from the C runtime and the kernel: a program mapped as a library gets
/// none, and Lua's error handling needs some. No code of the module runs.
pub unsafe fn link_runtime(base: usize) {
    unsafe {
        let word = |at: usize| ((base + at) as *const u32).read_unaligned() as usize;
        let pe = word(0x3C);
        let mut descriptor = word(pe + 24 + 112 + 8);
        while word(descriptor + 12) != 0 {
            let name = (base + word(descriptor + 12)) as *const u8;
            let text = std::ffi::CStr::from_ptr(name.cast())
                .to_string_lossy()
                .to_lowercase();
            if ["vcruntime", "api-ms-win-crt", "kernel32", "msvcp", "ws2_32"]
                .iter()
                .any(|p| text.starts_with(p))
            {
                let library = LoadLibraryA(name);
                assert!(!library.is_null(), "{text}");
                let (names, slots) = (word(descriptor), base + word(descriptor + 16));
                for index in 0.. {
                    let import = ((base + names + 8 * index) as *const u64).read();
                    if import == 0 {
                        break;
                    }
                    // By number, or by name.
                    let wanted = if import >> 63 != 0 {
                        import as usize & 0xFFFF
                    } else {
                        base + import as usize + 2
                    };
                    let found = GetProcAddress(library, wanted as *const u8);
                    let slot = (slots + 8 * index) as *mut usize;
                    let mut old = 0;
                    VirtualProtect(slot.cast(), 8, PAGE_READWRITE, &mut old);
                    slot.write(found.map_or(0, |f| f as usize));
                    VirtualProtect(slot.cast(), 8, old, &mut old);
                }
            }
            descriptor += 20;
        }
    }
}

/// A new Lua state of the game's own Lua.
pub unsafe fn new_lua(base: usize) -> State {
    unsafe {
        let new_state: NewState = std::mem::transmute(base + LUA_NEWSTATE);
        let l = new_state(allocate, std::ptr::null_mut());
        assert!(!l.is_null());
        l
    }
}
