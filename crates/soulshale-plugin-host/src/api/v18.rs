//! The host functions added with ABI 1.8: extra worlds (create, load, unload, list) and moving
//! players between worlds from any thread.

use vanillite_abi::{self as abi, Status, status};

use super::{arg, ctx, done, guard, valid_pos, with, write, write_str};
use crate::{Location, WorldCreator};

macro_rules! server {
    ($inner:expr) => {
        match $inner.server() {
            Some(server) => server,
            None => return status::WRONG_PHASE,
        }
    };
}

/// The world a [`abi::WorldCreate`] describes; `None` when it is invalid.
fn creator<'a>(spec: *const abi::WorldCreate) -> Option<WorldCreator<'a>> {
    // SAFETY: the plugin passes a valid record or null, valid for the call.
    let spec = unsafe { spec.as_ref() }?;
    if (spec.size as usize) < size_of::<abi::WorldCreate>()
        || spec.environment > abi::environment::THE_END
    {
        return None;
    }
    let (Ok(name), Ok(generator)) = (arg(spec.name), arg(spec.generator)) else {
        return None;
    };
    Some(WorldCreator {
        name,
        environment: spec.environment,
        generator,
        seed: (spec.flags & abi::world_create_flag::SEED != 0).then_some(spec.seed),
        structures: spec.flags & abi::world_create_flag::NO_STRUCTURES == 0,
    })
}

pub(crate) unsafe extern "C" fn world_create(
    id: abi::PluginId,
    spec: *const abi::WorldCreate,
    out: *mut u32,
) -> Status {
    with(id, |inner, _| {
        let Some(creator) = creator(spec) else {
            return status::INVALID_ARGUMENT;
        };
        match server!(inner).create_world(&creator) {
            Ok(world) => write(out, world),
            Err(s) => s,
        }
    })
}

/// ABI 1.17: `world_create` / `world_load` that opens the world at once in a context of the
/// global owner.
pub(crate) unsafe extern "C" fn world_open(
    raw: *mut abi::Context,
    spec: *const abi::WorldCreate,
    out: *mut u32,
) -> Status {
    guard(|| {
        // SAFETY: the plugin passes the context of the running callback.
        let Some(mut ctx) = (unsafe { ctx(raw) }) else {
            return status::INVALID_ARGUMENT;
        };
        let Some(creator) = creator(spec) else {
            return status::INVALID_ARGUMENT;
        };
        // SAFETY: checked by `creator`.
        let create = unsafe { (*spec).flags } & abi::world_create_flag::EXISTING == 0;
        let opened = match ctx.worlds.as_deref_mut() {
            Some(worlds) => worlds.open_world(&creator, create),
            None => {
                let Some((inner, _)) = crate::Inner::resolve(ctx.plugin.abi_id) else {
                    return status::INVALID_ARGUMENT;
                };
                let server = server!(inner);
                if create {
                    server.create_world(&creator)
                } else {
                    server.load_world(creator.name)
                }
            }
        };
        match opened {
            Ok(world) => write(out, world),
            Err(s) => s,
        }
    })
}

pub(crate) unsafe extern "C" fn world_load(
    id: abi::PluginId,
    name: abi::Str,
    out: *mut u32,
) -> Status {
    with(id, |inner, _| {
        let Ok(name) = arg(name) else {
            return status::INVALID_ARGUMENT;
        };
        match server!(inner).load_world(name) {
            Ok(world) => write(out, world),
            Err(s) => s,
        }
    })
}

pub(crate) unsafe extern "C" fn world_unload(id: abi::PluginId, world: u32, save: u32) -> Status {
    with(id, |inner, _| {
        done(server!(inner).unload_world(world, save != 0))
    })
}

pub(crate) unsafe extern "C" fn world_count(id: abi::PluginId, out: *mut u32) -> Status {
    with(id, |inner, _| write(out, server!(inner).world_count()))
}

pub(crate) unsafe extern "C" fn world_info(
    id: abi::PluginId,
    world: u32,
    out: *mut abi::WorldDetails,
    folder: *mut abi::StrBuf,
) -> Status {
    with(id, |inner, _| {
        let Some(info) = server!(inner).world_info(world) else {
            return status::NOT_FOUND;
        };
        let written = write(
            out,
            abi::WorldDetails {
                size: abi::size_of::<abi::WorldDetails>(),
                environment: info.environment,
                flags: info.flags,
                seed: info.seed,
            },
        );
        if written != status::OK || folder.is_null() {
            return written;
        }
        write_str(folder, &info.folder)
    })
}

pub(crate) unsafe extern "C" fn player_move(
    id: abi::PluginId,
    player: abi::Uuid,
    to: *const abi::Location,
) -> Status {
    with(id, |inner, _| {
        // SAFETY: the plugin passes a valid record or null.
        let Some(to) = (unsafe { to.as_ref() }) else {
            return status::INVALID_ARGUMENT;
        };
        let pos = [to.pos.x, to.pos.y, to.pos.z];
        if !valid_pos(pos) || !to.yaw.is_finite() || !to.pitch.is_finite() {
            return status::INVALID_ARGUMENT;
        }
        done(server!(inner).move_player(
            player.to_u128(),
            Location {
                world: to.world,
                pos,
                yaw: to.yaw,
                pitch: to.pitch,
            },
        ))
    })
}
