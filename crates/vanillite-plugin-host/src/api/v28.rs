//! The host functions added with ABI 1.28 for anti-cheat plugins: collision queries with the
//! server's own physics, a player's movement state, client facts, and transactions (a `ping`
//! the client answers, with its round trip).

use vanillite_abi::{self as abi, Status, status};

use super::{on_world, with, write, write_str};
use crate::packets::Transactions;

/// A box as `[min x, min y, min z, max x, max y, max z]` if it is finite, ordered and at most
/// [`abi::query_limits::MAX_EXTENT`] long on every side.
fn area(b: abi::Aabb) -> Option<[f64; 6]> {
    let a = [b.min.x, b.min.y, b.min.z, b.max.x, b.max.y, b.max.z];
    let max = f64::from(abi::query_limits::MAX_EXTENT);
    let valid = a.iter().all(|v| v.is_finite() && v.abs() < 3.0e7)
        && (0..3).all(|i| a[i] <= a[i + 3] && a[i + 3] - a[i] <= max);
    valid.then_some(a)
}

fn aabb(b: [f64; 6]) -> abi::Aabb {
    abi::Aabb {
        min: abi::Vec3 {
            x: b[0],
            y: b[1],
            z: b[2],
        },
        max: abi::Vec3 {
            x: b[3],
            y: b[4],
            z: b[5],
        },
    }
}

fn border(flags: u32) -> Option<bool> {
    (flags & !abi::collide_flag::BORDER == 0).then_some(flags & abi::collide_flag::BORDER != 0)
}

/// `collision_boxes` (ABI 1.28).
pub(crate) unsafe extern "C" fn collision_boxes(
    raw: *mut abi::Context,
    world: u32,
    query: abi::Aabb,
    flags: u32,
    out: *mut abi::Aabb,
    cap: usize,
    count: *mut usize,
) -> Status {
    on_world(raw, world, |w| {
        let (Some(query), Some(border)) = (area(query), border(flags)) else {
            return status::INVALID_ARGUMENT;
        };
        if count.is_null() || (out.is_null() && cap > 0) {
            return status::INVALID_ARGUMENT;
        }
        let mut boxes = Vec::new();
        if let Err(s) = w.collision_boxes(query, border, &mut boxes) {
            return s;
        }
        for (i, b) in boxes.iter().take(cap).enumerate() {
            // SAFETY: the plugin passes room for `cap` records.
            unsafe { out.add(i).write(aabb(*b)) };
        }
        write(count, boxes.len())
    })
}

/// `box_check` (ABI 1.28).
pub(crate) unsafe extern "C" fn box_check(
    raw: *mut abi::Context,
    world: u32,
    query: abi::Aabb,
    flags: u32,
    out: *mut u32,
) -> Status {
    on_world(raw, world, |w| {
        let (Some(query), Some(border)) = (area(query), border(flags)) else {
            return status::INVALID_ARGUMENT;
        };
        match w.box_check(query, border) {
            Ok(hit) => write(out, hit),
            Err(s) => s,
        }
    })
}

/// `collide_move` (ABI 1.28).
pub(crate) unsafe extern "C" fn collide_move(
    raw: *mut abi::Context,
    world: u32,
    query: *const abi::MoveQuery,
    out: *mut abi::MoveResult,
) -> Status {
    on_world(raw, world, |w| {
        // SAFETY: the plugin passes a valid record or null.
        let Some(q) = (unsafe { query.as_ref() }) else {
            return status::INVALID_ARGUMENT;
        };
        let max = f64::from(abi::query_limits::MAX_EXTENT);
        let movement = [q.movement.x, q.movement.y, q.movement.z];
        if (q.size as usize) < size_of::<abi::MoveQuery>()
            || q.flags & !abi::move_flag::ON_GROUND != 0
            || !movement.iter().all(|v| v.is_finite() && v.abs() <= max)
            || !(q.step_height.is_finite() && (0.0..=10.0).contains(&q.step_height))
        {
            return status::INVALID_ARGUMENT;
        }
        let Some(bounds) = area(q.bounds) else {
            return status::INVALID_ARGUMENT;
        };
        let on_ground = q.flags & abi::move_flag::ON_GROUND != 0;
        match w.collide_move(bounds, movement, q.step_height, on_ground) {
            Ok(([x, y, z], flags)) => write(
                out,
                abi::MoveResult {
                    size: abi::size_of::<abi::MoveResult>(),
                    flags,
                    movement: abi::Vec3 { x, y, z },
                },
            ),
            Err(s) => s,
        }
    })
}

/// `player_state` (ABI 1.28).
pub(crate) unsafe extern "C" fn player_state(
    raw: *mut abi::Context,
    world: u32,
    player: abi::Uuid,
    out: *mut abi::PlayerState,
) -> Status {
    on_world(raw, world, |w| match w.player_state(player.to_u128()) {
        Ok(state) => write(
            out,
            abi::PlayerState {
                size: abi::size_of::<abi::PlayerState>(),
                ..state
            },
        ),
        Err(s) => s,
    })
}

/// `client_info` (ABI 1.28).
pub(crate) unsafe extern "C" fn client_info(
    id: abi::PluginId,
    player: abi::Uuid,
    out: *mut abi::ClientInfo,
    version: *mut abi::StrBuf,
    brand: *mut abi::StrBuf,
) -> Status {
    with(id, |inner, _| {
        let Some(server) = inner.server() else {
            return status::WRONG_PHASE;
        };
        let Some(facts) = server.client_info(player.to_u128()) else {
            return status::NOT_FOUND;
        };
        for (buf, text) in [(version, &facts.version), (brand, &facts.brand)] {
            if !buf.is_null() {
                let s = write_str(buf, text);
                if s != status::OK {
                    return s;
                }
            }
        }
        write(
            out,
            abi::ClientInfo {
                size: abi::size_of::<abi::ClientInfo>(),
                edition: facts.edition,
                protocol: facts.protocol,
                flags: facts.flags,
                input_mode: facts.input_mode,
                device_os: facts.device_os,
            },
        )
    })
}

/// `transaction_subscribe` (ABI 1.28).
pub(crate) unsafe extern "C" fn transaction_subscribe(
    id: abi::PluginId,
    spec: *const abi::TransactionSpec,
    out: *mut u64,
) -> Status {
    // SAFETY: the plugin passes a valid spec or null.
    let Some(spec) = (unsafe { spec.as_ref() }) else {
        return status::INVALID_ARGUMENT;
    };
    let result = if (spec.size as usize) < size_of::<abi::TransactionSpec>() || out.is_null() {
        status::INVALID_ARGUMENT
    } else {
        with(id, |inner, plugin| {
            match inner.packets.add_transactions(plugin, spec) {
                Ok(handle) => write(out, handle),
                Err(s) => s,
            }
        })
    };
    if result != status::OK
        && let Some(drop) = spec.drop
    {
        // SAFETY: the plugin's drop function for its own user data, which no handler took.
        unsafe { drop(spec.user) };
    }
    result
}

/// `transaction_unsubscribe` (ABI 1.28).
pub(crate) unsafe extern "C" fn transaction_unsubscribe(id: abi::PluginId, handle: u64) -> Status {
    with(id, |inner, plugin| {
        inner
            .packets
            .remove_transactions(plugin.local, Some(handle))
    })
}

/// `transaction_send` (ABI 1.28).
pub(crate) unsafe extern "C" fn transaction_send(
    id: abi::PluginId,
    player: abi::Uuid,
    out: *mut i32,
) -> Status {
    with(id, |inner, plugin| {
        if out.is_null() {
            return status::INVALID_ARGUMENT;
        }
        let Some(server) = inner.server() else {
            return status::WRONG_PHASE;
        };
        let player = player.to_u128();
        let transactions = &inner.packets.transactions;
        let Some(tx) = transactions.open(plugin.local, player) else {
            return status::WRONG_PHASE;
        };
        if !server.send_packet(player, Transactions::body(tx), false) {
            transactions.cancel(player, tx);
            return status::NOT_FOUND;
        }
        write(out, tx)
    })
}
