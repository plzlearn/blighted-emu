// SPDX-License-Identifier: AGPL-3.0-or-later
//! Detours at the start of a game function.
//!
//! The first bytes of the function become a jump to our function. The bytes it replaces run in a
//! trampoline, which then continues in the function, so ours can still call the original. Only
//! whole instructions that do not name an address relative to themselves may be replaced; the
//! caller gives their length.

use std::ffi::c_void;
use std::ptr::null;

use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE, PAGE_READWRITE,
    VirtualAlloc, VirtualProtect,
};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// `jmp rel32`.
const NEAR_JUMP_LEN: usize = 5;
/// `jmp [rip+0]` and the address after it.
const FAR_JUMP_LEN: usize = 14;
/// Room for one hook: the jump to our function, then the trampoline.
const SLOT: usize = 64;
/// Step and reach of the search for free memory near the game's code (a `rel32` reaches 2 GB).
const SEARCH_STEP: usize = 0x1_0000;
const SEARCH_REACH: usize = 0x7000_0000;

/// A hook that is ready but not written into the game yet.
#[derive(Debug)]
pub struct Hook {
    target: usize,
    stolen: usize,
    jump: Vec<u8>,
    /// Call this for the original function.
    pub original: usize,
}

fn far_jump(to: usize) -> [u8; FAR_JUMP_LEN] {
    let mut code = [0xFF, 0x25, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    code[6..].copy_from_slice(&(to as u64).to_le_bytes());
    code
}

/// Memory within reach of a `rel32` from the module ending at `module_end`.
fn allocate_near(module_end: usize) -> Option<usize> {
    let first = module_end.next_multiple_of(SEARCH_STEP);
    (first..first + SEARCH_REACH)
        .step_by(SEARCH_STEP)
        .find_map(|at| {
            // SAFETY: asks for new memory only; a taken address just fails.
            let got = unsafe {
                VirtualAlloc(
                    at as *const c_void,
                    SEARCH_STEP,
                    MEM_COMMIT | MEM_RESERVE,
                    PAGE_READWRITE,
                )
            };
            (!got.is_null()).then_some(got as usize)
        })
}

/// Prepares hooks for `(target, stolen bytes, our function)` without changing the game.
///
/// # Errors
///
/// What could not be done.
///
/// # Safety
///
/// Each target must be a function of the module that ends at `module_end`, and its first `stolen`
/// bytes must be whole instructions that can run at another address.
pub unsafe fn prepare(
    module_end: usize,
    wanted: &[(usize, usize, usize)],
) -> Result<Vec<Hook>, &'static str> {
    let page = allocate_near(module_end).ok_or("no free memory near the game")?;
    let mut hooks = Vec::new();
    for (index, &(target, stolen, ours)) in wanted.iter().enumerate() {
        if stolen < NEAR_JUMP_LEN || FAR_JUMP_LEN + stolen + FAR_JUMP_LEN > SLOT {
            return Err("a hook has the wrong length");
        }
        let relay = page + index * SLOT;
        let original = relay + FAR_JUMP_LEN;
        let mut slot = far_jump(ours).to_vec();
        // SAFETY: the caller vouches for the target; the page is ours and big enough.
        unsafe {
            slot.extend_from_slice(std::slice::from_raw_parts(target as *const u8, stolen));
            slot.extend_from_slice(&far_jump(target + stolen));
            std::ptr::copy_nonoverlapping(slot.as_ptr(), relay as *mut u8, slot.len());
        }
        let distance = i32::try_from(relay as i64 - (target + NEAR_JUMP_LEN) as i64)
            .map_err(|_| "the hook memory is too far away")?;
        let mut jump = vec![0xE9];
        jump.extend_from_slice(&distance.to_le_bytes());
        jump.resize(stolen, 0x90);
        hooks.push(Hook {
            target,
            stolen,
            jump,
            original,
        });
    }
    let mut old = 0;
    // SAFETY: the page is ours.
    if unsafe {
        VirtualProtect(
            page as *const c_void,
            SEARCH_STEP,
            PAGE_EXECUTE_READ,
            &mut old,
        )
    } == 0
    {
        return Err("the hook memory cannot be made executable");
    }
    Ok(hooks)
}

/// Writes `bytes` over the code at `target`.
unsafe fn write_code(target: usize, bytes: &[u8]) -> bool {
    let mut old = 0;
    // SAFETY: the caller names code of the game; the protection is put back.
    unsafe {
        if VirtualProtect(
            target as *const c_void,
            bytes.len(),
            PAGE_EXECUTE_READWRITE,
            &mut old,
        ) == 0
        {
            return false;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), target as *mut u8, bytes.len());
        VirtualProtect(target as *const c_void, bytes.len(), old, &mut old);
        FlushInstructionCache(GetCurrentProcess(), null(), 0);
    }
    true
}

/// Writes every hook into the game, or none: when one fails, those before it are taken out.
///
/// # Errors
///
/// When the game's code cannot be written.
///
/// # Safety
///
/// No other thread may run the targets meanwhile, and whatever our functions use must be set.
pub unsafe fn install(hooks: &[Hook]) -> Result<(), &'static str> {
    for (index, hook) in hooks.iter().enumerate() {
        // SAFETY: as the caller promises.
        if unsafe { write_code(hook.target, &hook.jump) } {
            continue;
        }
        for done in &hooks[..index] {
            // SAFETY: the trampoline starts with the replaced bytes.
            unsafe {
                let before = std::slice::from_raw_parts(done.original as *const u8, done.stolen);
                write_code(done.target, before);
            }
        }
        return Err("the game's code cannot be written");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "system" fn ours(a: usize) -> usize {
        // SAFETY: set before the hook goes in.
        unsafe {
            let original: unsafe extern "system" fn(usize) -> usize =
                std::mem::transmute(ORIGINAL.load(Ordering::Relaxed));
            original(a) * 10
        }
    }

    /// `push rsi; push rdi; sub rsp,28h; lea rax,[rcx+1]; add rsp,28h; pop rdi; pop rsi; ret`: the
    /// same first bytes as the game's main loop.
    const CODE: [u8; 18] = [
        0x40, 0x56, 0x57, 0x48, 0x83, 0xEC, 0x28, 0x48, 0x8D, 0x41, 0x01, 0x48, 0x83, 0xC4, 0x28,
        0x5F, 0x5E, 0xC3,
    ];

    #[test]
    fn a_hook_runs_ours_and_the_original() {
        let at =
            allocate_near(a_hook_runs_ours_and_the_original as *const () as usize).expect("memory");
        let mut old = 0;
        // SAFETY: the page is ours; the code in it is complete.
        unsafe {
            std::ptr::copy_nonoverlapping(CODE.as_ptr(), at as *mut u8, CODE.len());
            VirtualProtect(
                at as *const c_void,
                SEARCH_STEP,
                PAGE_EXECUTE_READ,
                &mut old,
            );
            let function: unsafe extern "system" fn(usize) -> usize = std::mem::transmute(at);
            assert_eq!(function(4), 5);
            let hooks = prepare(at + SEARCH_STEP, &[(at, 7, ours as *const () as usize)])
                .expect("prepared");
            assert_eq!(function(4), 5, "preparing changes nothing");
            ORIGINAL.store(hooks[0].original, Ordering::Relaxed);
            install(&hooks).expect("installed");
            assert_eq!(function(4), 50);
        }
    }
}
