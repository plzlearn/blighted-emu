// SPDX-License-Identifier: AGPL-3.0-or-later
//! The game this library runs in: its addresses and the check that it is the build they belong to.
//!
//! Every address is an offset from the module's base (build 25810808, preferred base
//! `0x140000000`). Nothing is hooked or called unless the first bytes of every place match.

/// The only program the library acts in. The official `NewWorld.exe` is never touched.
pub const HOST_EXE: &str = "BlightedNewWorld.exe";
/// The game build the offsets belong to.
pub const BUILD: &str = "25810808";

/// A function of the game.
#[derive(Debug, Clone, Copy)]
pub struct Site {
    /// Its name in the log.
    pub name: &'static str,
    /// Its offset from the module's base.
    pub offset: usize,
    /// Its first bytes.
    pub head: &'static [u8],
}

macro_rules! sites {
    ($($(#[$doc:meta])* $id:ident = $name:literal, $offset:literal, $head:literal;)*) => {
        $($(#[$doc])* pub const $id: Site = Site { name: $name, offset: $offset, head: $head };)*
        /// Every place the library uses.
        pub const SITES: &[Site] = &[$($id),*];
    };
}

sites! {
    /// The function the game marks `MT: MainLoop`.
    MAIN_LOOP = "main loop", 0x646_e540,
        b"\x40\x56\x57\x48\x83\xec\x28\x48\x89\x6c\x24\x50\x48\x8b\xf1\x4c\x89\x74\x24\x20";
    /// The constructor of the engine's script context, which creates the Lua state.
    SCRIPT_CONTEXT = "script context", 0x12f_e4d0,
        b"\x48\x89\x5c\x24\x18\x48\x89\x4c\x24\x08\x55\x56\x57\x41\x54\x41\x55\x41\x56\x41\x57";
    /// The deleting destructor of the script context (the first function of its table).
    SCRIPT_CONTEXT_END = "script context end", 0x137_21a0,
        b"\x48\x89\x5c\x24\x08\x48\x89\x6c\x24\x18\x48\x89\x74\x24\x20\x57\x48\x83\xec\x30\x8b\xda\x48\x8b\xf1";
    /// Takes one state of the own character from the server and counts the rollbacks.
    OWN_STATE = "own state", 0x486_e790,
        b"\x48\x89\x4c\x24\x08\x55\x53\x56\x57\x41\x54\x41\x55\x41\x56\x41\x57\x48\x8b\xec\x48\x83\xec\x58";
    /// Whether the predicted and the server's state differ. Only [`OWN_STATE`] calls it.
    STATES_DIFFER = "states differ", 0x485_c910,
        b"\x48\x89\x5c\x24\x08\x48\x89\x6c\x24\x10\x48\x89\x74\x24\x18\x57\x41\x56\x41\x57\x48\x83\xec\x70";
    /// Turns the comparison and the rollbacks of the own character on or off.
    ROLLBACK_SWITCH = "rollback switch", 0x484_9750,
        b"\x48\x89\x5c\x24\x08\x48\x89\x74\x24\x18\x57\x48\x83\xec\x40\x0f\xb6\xf2\x48\x8b\xd9\x48\x83\xc1\xa0";
    /// Sends one message on the client's connection to the server (its table, slot `0x30`).
    SEND = "send", 0x6b7_1d30,
        b"\x48\x89\x54\x24\x10\x53\x56\x57\x48\x81\xec\x20\x01\x00\x00\x48\x8b\xf2\x48\x8b\x99\x18\x01";
    /// Sends one message to a target on that connection (slot `0x38`).
    SEND_TO = "send to", 0x6b7_1730,
        b"\x48\x89\x5c\x24\x10\x4c\x89\x44\x24\x18\x55\x56\x57\x41\x56\x41\x57\x48\x81\xec\x30\x01\x00\x00";
    /// Sends one message on that connection, reliably or not (slot `0xf0`).
    SEND_ON = "send on", 0x6b7_1910,
        b"\x48\x89\x5c\x24\x10\x4c\x89\x44\x24\x18\x55\x56\x57\x41\x54\x41\x55\x41\x56\x41\x57\x48\x8d\x6c";
    /// Takes one received message of that connection.
    RECEIVE = "receive", 0x6b7_01b0,
        b"\x48\x89\x5c\x24\x10\x48\x89\x74\x24\x18\x48\x89\x7c\x24\x20\x55\x41\x54\x41\x55\x41\x56\x41\x57";
    /// `lua_createtable`.
    LUA_CREATETABLE = "lua_createtable", 0x795_53f0,
        b"\x48\x89\x5c\x24\x08\x48\x89\x6c\x24\x10\x48\x89\x74\x24\x18\x57\x48\x83\xec\x20\x4c\x8b\x49\x20\x41\x8b\xf0\x8b\xea";
    /// `lua_getfield`.
    LUA_GETFIELD = "lua_getfield", 0x795_56d0,
        b"\x48\x89\x5c\x24\x08\x57\x48\x83\xec\x30\x4d\x8b\xd0\x48\x8b\xd9\xe8\xab\xfa\xff\xff";
    /// `lua_pcall`.
    LUA_PCALL = "lua_pcall", 0x795_5ba0,
        b"\x48\x89\x5c\x24\x08\x57\x48\x83\xec\x40\x41\x8b\xf8\x44\x8b\xda\x48\x8b\xd9\x45\x85\xc9";
    /// `lua_pushcclosure`.
    LUA_PUSHCCLOSURE = "lua_pushcclosure", 0x795_5c50,
        b"\x48\x89\x5c\x24\x08\x48\x89\x74\x24\x10\x57\x48\x83\xec\x20\x4c\x8b\x49\x20\x48\x8b\xf2\x49\x63\xf8";
    /// `lua_pushinteger`. Lua numbers are doubles in this build.
    LUA_PUSHINTEGER = "lua_pushinteger", 0x795_5d70,
        b"\x48\x8b\x41\x10\x0f\x57\xc0\xf2\x48\x0f\x2a\xc2\xc7\x40\x08\x03\x00\x00\x00";
    /// `lua_pushlstring`.
    LUA_PUSHLSTRING = "lua_pushlstring", 0x795_5db0,
        b"\x48\x89\x5c\x24\x08\x48\x89\x6c\x24\x10\x48\x89\x74\x24\x18\x57\x48\x83\xec\x20\x4c\x8b\x49\x20\x49\x8b\xf0\x48\x8b\xea";
    /// `lua_rawget`.
    LUA_RAWGET = "lua_rawget", 0x795_6000,
        b"\x40\x53\x48\x83\xec\x20\x48\x8b\xd9\xe8\x82\xf1\xff\xff\x48\x8b\x53\x10\x48\x83\xea\x10";
    /// `lua_rawset`.
    LUA_RAWSET = "lua_rawset", 0x795_6080,
        b"\x48\x89\x5c\x24\x08\x48\x89\x74\x24\x10\x57\x48\x83\xec\x20\x48\x8b\xf9\xe8\xf9\xf0\xff\xff";
    /// `lua_tolstring`.
    LUA_TOLSTRING = "lua_tolstring", 0x795_6690,
        b"\x48\x89\x5c\x24\x08\x48\x89\x74\x24\x10\x57\x48\x83\xec\x20\x49\x8b\xd8\x8b\xf2";
    /// `lua_tointeger`. Anything but a number gives 0.
    LUA_TOINTEGER = "lua_tointeger", 0x795_6660,
        b"\x48\x83\xec\x38\xe8\x27\xeb\xff\xff\x83\x78\x08\x03\x74\x17\x48\x8d\x54\x24\x20\x48\x8b\xc8";
    /// `lua_type`.
    LUA_TYPE = "lua_type", 0x795_6840,
        b"\x48\x83\xec\x28\xe8\x47\xe9\xff\xff\x48\x8d\x0d\x40\xac\xc7\x01";
}

/// Where the script context keeps its `lua_State*`.
pub const SCRIPT_CONTEXT_STATE: usize = 0x300;

/// The address of `site` in the module at `base`.
pub fn address(base: usize, site: Site) -> usize {
    base + site.offset
}

/// Checks every site of the module at `base`, which is `image_size` bytes long in memory.
///
/// # Errors
///
/// The name of the first site whose bytes differ.
///
/// # Safety
///
/// `base` must be a mapped module of at least `image_size` bytes whose code can be read.
pub unsafe fn check(base: usize, image_size: usize) -> Result<(), &'static str> {
    for site in SITES {
        if site.offset + site.head.len() > image_size {
            return Err(site.name);
        }
        // SAFETY: the range was just checked to lie in the module.
        let found = unsafe {
            std::slice::from_raw_parts((base + site.offset) as *const u8, site.head.len())
        };
        if found != site.head {
            return Err(site.name);
        }
    }
    Ok(())
}

/// `SizeOfImage` of the module at `base`.
///
/// # Safety
///
/// `base` must be a mapped PE module.
pub unsafe fn image_size(base: usize) -> usize {
    const PE_OFFSET_FIELD: usize = 0x3C;
    const SIZE_OF_IMAGE_FIELD: usize = 24 + 56;
    // SAFETY: the headers of a mapped module are readable.
    unsafe {
        let pe = base + ((base + PE_OFFSET_FIELD) as *const u32).read_unaligned() as usize;
        ((pe + SIZE_OF_IMAGE_FIELD) as *const u32).read_unaligned() as usize
    }
}
