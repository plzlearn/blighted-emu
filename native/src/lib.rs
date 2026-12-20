// SPDX-License-Identifier: AGPL-3.0-or-later
//! ProjectNP's native client extension: a library the patched game copy loads at its start.
//!
//! First proof: it checks the game build, counts main loop calls and adds the Lua table
//! `ProjectNP`. If anything does not match, it changes nothing and the game runs as without it.

pub mod frame;
pub mod hook;
pub mod host;
pub mod log;
pub mod lua;
pub mod net;
pub mod rollback;
pub mod soak;

use std::ffi::c_void;
use std::panic::catch_unwind;
use std::sync::atomic::Ordering;

use windows_sys::Win32::Foundation::{HINSTANCE, TRUE};
use windows_sys::Win32::System::LibraryLoader::{DisableThreadLibraryCalls, GetModuleHandleW};
use windows_sys::Win32::System::SystemServices::{DLL_PROCESS_ATTACH, DLL_PROCESS_DETACH};
use windows_sys::core::BOOL;

/// Whole instructions at the start of the main loop function: two pushes and the stack frame.
const MAIN_LOOP_STOLEN: usize = 7;
/// Whole instructions at the start of the constructor: two saves to the stack.
const SCRIPT_CONTEXT_STOLEN: usize = 10;

/// Whole instructions at the start of its destructor: two saves to the stack.
const SCRIPT_CONTEXT_END_STOLEN: usize = 10;
/// One whole instruction at the start of the functions of [`rollback`]: a save to the stack.
const ROLLBACK_STOLEN: usize = 5;
/// One whole instruction at the start of the functions of [`net`]: a save to the stack.
const NET_STOLEN: usize = 5;

/// Checks the game module at `base` and hooks it.
///
/// # Errors
///
/// Why nothing was changed.
///
/// # Safety
///
/// `base` must be a mapped PE module whose code no other thread runs yet.
pub unsafe fn attach(base: usize) -> Result<(), String> {
    // SAFETY: as the caller promises; the code is changed only after the check.
    unsafe {
        let size = host::image_size(base);
        host::check(base, size)
            .map_err(|site| format!("this is not build {}: {site} differs", host::BUILD))?;
        let hooks = hook::prepare(
            base + size,
            &[
                (
                    host::address(base, host::MAIN_LOOP),
                    MAIN_LOOP_STOLEN,
                    frame::on_main_loop as *const () as usize,
                ),
                (
                    host::address(base, host::SCRIPT_CONTEXT),
                    SCRIPT_CONTEXT_STOLEN,
                    lua::on_script_context as *const () as usize,
                ),
                (
                    host::address(base, host::SCRIPT_CONTEXT_END),
                    SCRIPT_CONTEXT_END_STOLEN,
                    lua::on_script_context_end as *const () as usize,
                ),
                (
                    host::address(base, host::OWN_STATE),
                    ROLLBACK_STOLEN,
                    rollback::on_own_state as *const () as usize,
                ),
                (
                    host::address(base, host::STATES_DIFFER),
                    ROLLBACK_STOLEN,
                    rollback::on_states_differ as *const () as usize,
                ),
                (
                    host::address(base, host::ROLLBACK_SWITCH),
                    ROLLBACK_STOLEN,
                    rollback::on_allow as *const () as usize,
                ),
                (
                    host::address(base, host::SEND),
                    NET_STOLEN,
                    net::on_send as *const () as usize,
                ),
                (
                    host::address(base, host::SEND_TO),
                    NET_STOLEN,
                    net::on_send_to as *const () as usize,
                ),
                (
                    host::address(base, host::SEND_ON),
                    NET_STOLEN,
                    net::on_send_on as *const () as usize,
                ),
                (
                    host::address(base, host::RECEIVE),
                    NET_STOLEN,
                    net::on_receive as *const () as usize,
                ),
            ],
        )?;
        lua::BASE.store(base, Ordering::Release);
        frame::ORIGINAL.store(hooks[0].original, Ordering::Release);
        lua::ORIGINAL.store(hooks[1].original, Ordering::Release);
        lua::ORIGINAL_END.store(hooks[2].original, Ordering::Release);
        rollback::ORIGINAL_OWN_STATE.store(hooks[3].original, Ordering::Release);
        rollback::ORIGINAL_STATES_DIFFER.store(hooks[4].original, Ordering::Release);
        rollback::ORIGINAL_ALLOW.store(hooks[5].original, Ordering::Release);
        net::BASE.store(base, Ordering::Release);
        for (slot, hook) in net::ORIGINAL_SENDS.iter().zip(&hooks[6..9]) {
            slot.store(hook.original, Ordering::Release);
        }
        net::ORIGINAL_RECEIVE.store(hooks[9].original, Ordering::Release);
        hook::install(&hooks)?;
    }
    Ok(())
}

fn start() {
    let exe = std::env::current_exe().unwrap_or_default();
    let name = exe.file_name().unwrap_or_default().to_string_lossy();
    if !name.eq_ignore_ascii_case(host::HOST_EXE) {
        return;
    }
    log::start();
    log::line(&format!(
        "projectnp-native {} for build {}",
        env!("CARGO_PKG_VERSION"),
        host::BUILD
    ));
    // SAFETY: the stub loads us at the entry point of the game, before any of its code ran.
    let result = unsafe { attach(GetModuleHandleW(std::ptr::null()) as usize) };
    match result {
        Ok(()) => log::line("build checked, hooks in place"),
        Err(error) => log::line(&format!("off: {error}; the game was not changed")),
    }
}

/// Called by Windows when the library is loaded and when the game ends.
///
/// # Safety
///
/// Only Windows calls it.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllMain(module: HINSTANCE, reason: u32, _: *mut c_void) -> BOOL {
    let _ = catch_unwind(|| match reason {
        DLL_PROCESS_ATTACH => {
            // SAFETY: `module` is this library.
            unsafe { DisableThreadLibraryCalls(module) };
            start();
        }
        DLL_PROCESS_DETACH => log::line(&format!(
            "the game ends after {} main loop calls",
            frame::FRAMES.load(Ordering::Relaxed)
        )),
        _ => {}
    });
    TRUE
}
