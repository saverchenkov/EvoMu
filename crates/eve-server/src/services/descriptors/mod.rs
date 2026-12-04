//! Per-service-family RPC and slash-command descriptors (`#1681`).
//!
//! Each family submodule exports a self-contained [`RpcFamilyDescriptor`] and
//! [`SlashFamilyDescriptor`] aligned with the `#1679` layer boundaries so both
//! 6-crate and 10-crate splits concatenate these exact descriptors at start-up
//! without central registration tables inside `router/`.

#![forbid(unsafe_code)]

pub mod economy;
pub mod foundation;
pub mod meta;
pub mod pve;
pub mod quasar;
pub mod social;
pub mod space;
pub mod structures;

use crate::router::rpc_registry::{CompiledRpcModule, RpcFamilyDescriptor};
use crate::router::slash_registry::{SlashCommandEntry, SlashFamilyDescriptor};

/// All compiled per-family RPC descriptors in layer order (`#1681`).
pub const ALL_RPC_FAMILY_DESCRIPTORS: &[RpcFamilyDescriptor] = &[
    foundation::RPC_DESCRIPTOR,
    quasar::RPC_DESCRIPTOR,
    meta::RPC_DESCRIPTOR,
    pve::RPC_DESCRIPTOR,
    structures::RPC_DESCRIPTOR,
    space::RPC_DESCRIPTOR,
    economy::RPC_DESCRIPTOR,
    social::RPC_DESCRIPTOR,
];

/// All compiled per-family slash-command descriptors in layer order (`#1681`).
pub const ALL_SLASH_FAMILY_DESCRIPTORS: &[SlashFamilyDescriptor] = &[
    foundation::SLASH_DESCRIPTOR,
    quasar::SLASH_DESCRIPTOR,
    meta::SLASH_DESCRIPTOR,
    pve::SLASH_DESCRIPTOR,
    structures::SLASH_DESCRIPTOR,
    space::SLASH_DESCRIPTOR,
    economy::SLASH_DESCRIPTOR,
    social::SLASH_DESCRIPTOR,
];

const fn count_rpc_modules(descriptors: &[RpcFamilyDescriptor]) -> usize {
    let mut i = 0;
    let mut total = 0;
    while i < descriptors.len() {
        total += descriptors[i].modules.len();
        i += 1;
    }
    total
}

const TOTAL_COMPILED_RPC_MODULES: usize = count_rpc_modules(ALL_RPC_FAMILY_DESCRIPTORS);

const fn flatten_rpc_modules() -> [CompiledRpcModule; TOTAL_COMPILED_RPC_MODULES] {
    let mut out = [CompiledRpcModule {
        file: "",
        rpcs: &[],
    }; TOTAL_COMPILED_RPC_MODULES];
    let mut d = 0;
    let mut k = 0;
    while d < ALL_RPC_FAMILY_DESCRIPTORS.len() {
        let modules = ALL_RPC_FAMILY_DESCRIPTORS[d].modules;
        let mut m = 0;
        while m < modules.len() {
            out[k] = modules[m];
            k += 1;
            m += 1;
        }
        d += 1;
    }
    assert!(k == TOTAL_COMPILED_RPC_MODULES);
    out
}

const FLATTENED_COMPILED_RPC_MODULES: [CompiledRpcModule; TOTAL_COMPILED_RPC_MODULES] =
    flatten_rpc_modules();

/// Flat slice of all compiled RPC modules concatenated from [`ALL_RPC_FAMILY_DESCRIPTORS`].
pub const ALL_COMPILED_RPC_MODULES: &[CompiledRpcModule] = &FLATTENED_COMPILED_RPC_MODULES;

const fn count_slash_commands(descriptors: &[SlashFamilyDescriptor]) -> usize {
    let mut i = 0;
    let mut total = 0;
    while i < descriptors.len() {
        total += descriptors[i].commands.len();
        i += 1;
    }
    total
}

const TOTAL_SLASH_COMMANDS: usize = count_slash_commands(ALL_SLASH_FAMILY_DESCRIPTORS);

const fn str_lt(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    let min_len = if ab.len() < bb.len() { ab.len() } else { bb.len() };
    let mut i = 0;
    while i < min_len {
        if ab[i] != bb[i] {
            return ab[i] < bb[i];
        }
        i += 1;
    }
    ab.len() < bb.len()
}

const fn str_eq_ascii_icase(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut i = 0;
    while i < ab.len() {
        if ab[i].to_ascii_lowercase() != bb[i].to_ascii_lowercase() {
            return false;
        }
        i += 1;
    }
    true
}

const fn flatten_and_sort_slash_commands() -> [SlashCommandEntry; TOTAL_SLASH_COMMANDS] {
    let seed = ALL_SLASH_FAMILY_DESCRIPTORS[0].commands[0];
    let mut out = [seed; TOTAL_SLASH_COMMANDS];
    let mut d = 0;
    let mut k = 0;
    while d < ALL_SLASH_FAMILY_DESCRIPTORS.len() {
        let cmds = ALL_SLASH_FAMILY_DESCRIPTORS[d].commands;
        let mut c = 0;
        while c < cmds.len() {
            out[k] = cmds[c];
            k += 1;
            c += 1;
        }
        d += 1;
    }
    assert!(k == TOTAL_SLASH_COMMANDS);

    // Deterministic insertion sort by canonical `name` so advertised remote slash commands
    // preserve exact alphabetical order regardless of family descriptor order.
    let mut i = 1;
    while i < out.len() {
        let key = out[i];
        let mut j = i;
        while j > 0 && str_lt(key.name, out[j - 1].name) {
            out[j] = out[j - 1];
            j -= 1;
        }
        out[j] = key;
        i += 1;
    }

    let mut check = 1;
    while check < out.len() {
        assert!(
            !str_eq_ascii_icase(out[check - 1].name, out[check].name),
            "duplicate canonical slash command name across family descriptors"
        );
        check += 1;
    }
    out
}

const FLATTENED_SLASH_COMMANDS: [SlashCommandEntry; TOTAL_SLASH_COMMANDS] =
    flatten_and_sort_slash_commands();

/// Flat, alphabetically sorted slice of all slash commands concatenated from
/// [`ALL_SLASH_FAMILY_DESCRIPTORS`].
pub const ALL_SLASH_COMMAND_ENTRIES: &[SlashCommandEntry] = &FLATTENED_SLASH_COMMANDS;
