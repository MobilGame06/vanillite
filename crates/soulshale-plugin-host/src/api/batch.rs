//! The batch block functions of ABI 1.26: whole chunk sections read and written as palette
//! and indices, on the world's owner, from its callbacks at once or queued from plugin threads.

use std::panic::{self, AssertUnwindSafe};
use std::sync::mpsc;

use soulshale_abi::{self as abi, Status, status};
use soulshale_nbt::Tag;

use super::{guard, with_owned, write_sink};
use crate::{ChunkRead, ChunkWrite, Inner, SectionRead, SectionWrite, SendPtr, WorldAccess};

/// Blocks of a section.
const VOLUME: usize = 4096;
/// Biome cells of a section.
const BIOMES: usize = 64;
/// The most sections one call covers (a world is at most 4064 blocks high).
const MAX_SECTIONS: u32 = 254;
/// The most block entity NBT bytes a write takes.
const MAX_BLOCK_ENTITY_BYTES: usize = 1 << 26;
/// The list of block entities in the NBT of a read or write.
const BLOCK_ENTITIES: &str = "block_entities";

/// `chunk_read` (ABI 1.26).
pub(crate) unsafe extern "C" fn chunk_read(
    id: abi::PluginId,
    raw: *mut abi::Context,
    world: u32,
    data: *mut abi::ChunkData,
) -> Status {
    guard(|| {
        // SAFETY: the plugin passes a valid record or null, valid for the call.
        let Some(sink) = (unsafe { header(data) }).map(|d| d.block_entities_out) else {
            return status::INVALID_ARGUMENT;
        };
        let data = SendPtr(data.cast());
        let (s, bytes) = run(id, raw, world, move |w| {
            let data = data;
            // SAFETY: checked by `header`; the calling thread waits until this returns.
            read(w, unsafe { &mut *data.0.cast::<abi::ChunkData>() })
        });
        match bytes {
            Some(bytes) if s == status::OK && !sink.is_null() => write_sink(sink, &bytes),
            _ => s,
        }
    })
}

/// `chunk_write` (ABI 1.26).
pub(crate) unsafe extern "C" fn chunk_write(
    id: abi::PluginId,
    raw: *mut abi::Context,
    world: u32,
    data: *mut abi::ChunkData,
) -> Status {
    guard(|| {
        // SAFETY: as in `chunk_read`.
        if unsafe { header(data) }.is_none() {
            return status::INVALID_ARGUMENT;
        }
        let data = SendPtr(data.cast());
        run(id, raw, world, move |w| {
            let data = data;
            // SAFETY: as in `chunk_read`.
            (
                write(w, unsafe { &mut *data.0.cast::<abi::ChunkData>() }),
                None,
            )
        })
        .0
    })
}

/// The record behind `data` if its header is valid.
///
/// # Safety
///
/// `data` must be null or point to a record the plugin keeps valid for the call.
unsafe fn header<'a>(data: *mut abi::ChunkData) -> Option<&'a mut abi::ChunkData> {
    // SAFETY: guaranteed by the caller.
    let data = unsafe { data.as_mut() }?;
    let stride = data.section_stride as usize;
    let valid = data.size as usize >= size_of::<abi::ChunkData>()
        && stride >= size_of::<abi::ChunkSection>()
        && stride.is_multiple_of(align_of::<abi::ChunkSection>())
        && data.section_count <= MAX_SECTIONS
        && (data.section_count == 0 || !data.sections.is_null())
        && data.flags & !(abi::batch_flag::LOAD | abi::batch_flag::UPDATE) == 0;
    valid.then_some(data)
}

/// Runs `f` on the world's owner: at once with a context that owns the world, else queued
/// from a thread outside plugin callbacks, waiting for it.
fn run(
    id: abi::PluginId,
    raw: *mut abi::Context,
    world: u32,
    f: impl FnOnce(&mut dyn WorldAccess) -> (Status, Option<Vec<u8>>) + Send + 'static,
) -> (Status, Option<Vec<u8>>) {
    let Some((inner, _plugin)) = Inner::resolve(id) else {
        return (status::INVALID_ARGUMENT, None);
    };
    if !raw.is_null() {
        let mut out = (status::ERROR, None);
        let s = with_owned(raw, world, |w| {
            out = f(w);
            status::OK
        });
        return if s == status::OK { out } else { (s, None) };
    }
    // Waiting inside a callback could deadlock: its thread may own a world or a plugin's lock
    // the target world's owner needs.
    if crate::crash::in_plugin_call() {
        return (status::WRONG_OWNER, None);
    }
    let Some(server) = inner.server() else {
        return (status::WRONG_PHASE, None);
    };
    let (tx, rx) = mpsc::sync_channel(1);
    let task = Box::new(move |w: &mut dyn WorldAccess| {
        let result = panic::catch_unwind(AssertUnwindSafe(|| f(w))).unwrap_or_else(|_| {
            log::error!("A batch block call panicked on the world's owner; it failed");
            (status::ERROR, None)
        });
        let _ = tx.send(result);
    });
    if !server.run_on_world(world, task) {
        return (status::NOT_FOUND, None);
    }
    // The task holds the sender: it answers, or it is dropped unrun (the world unloaded).
    rx.recv().unwrap_or((status::NOT_FOUND, None))
}

/// The section records of `data`.
fn sections(data: &mut abi::ChunkData) -> impl Iterator<Item = &mut abi::ChunkSection> {
    let (base, stride) = (data.sections.cast::<u8>(), data.section_stride as usize);
    (0..data.section_count as usize).map(move |i| {
        // SAFETY: checked by `header`: `section_count` records of `stride` bytes, aligned.
        unsafe { &mut *base.add(i * stride).cast::<abi::ChunkSection>() }
    })
}

fn read(w: &mut dyn WorldAccess, data: &mut abi::ChunkData) -> (Status, Option<Vec<u8>>) {
    let mut read = ChunkRead {
        x: data.x,
        z: data.z,
        load: data.flags & abi::batch_flag::LOAD != 0,
        sections: Vec::with_capacity(data.section_count as usize),
        block_entities: (!data.block_entities_out.is_null()).then(Vec::new),
    };
    let mut records = Vec::with_capacity(data.section_count as usize);
    for section in sections(data) {
        if section.palette.is_null() || section.indices.is_null() {
            return (status::INVALID_ARGUMENT, None);
        }
        // SAFETY: the plugin provides room for 4096 states and indices and 64 biomes.
        let (palette, indices, biomes) = unsafe {
            (
                std::slice::from_raw_parts_mut(section.palette, VOLUME),
                std::slice::from_raw_parts_mut(section.indices, VOLUME),
                (!section.biomes.is_null())
                    .then(|| std::slice::from_raw_parts_mut(section.biomes, BIOMES)),
            )
        };
        read.sections.push(SectionRead {
            y: section.y,
            palette,
            palette_len: 0,
            indices,
            biomes,
        });
        records.push(std::ptr::from_mut(section));
    }
    if let Err(s) = w.read_chunk(&mut read) {
        return (s, None);
    }
    for (record, section) in records.into_iter().zip(&read.sections) {
        // SAFETY: the records above; their slices are no longer used.
        unsafe { (*record).palette_len = section.palette_len };
    }
    let Some(list) = read.block_entities else {
        return (status::OK, None);
    };
    let mut root = soulshale_nbt::Compound::new();
    root.insert(
        BLOCK_ENTITIES,
        Tag::List(soulshale_nbt::List(
            list.into_iter().map(Tag::Compound).collect(),
        )),
    );
    let mut out = Vec::new();
    match soulshale_nbt::write::write_named("", &root, &mut out) {
        Ok(()) => (status::OK, Some(out)),
        Err(_) => (status::ERROR, None),
    }
}

fn write(w: &mut dyn WorldAccess, data: &mut abi::ChunkData) -> Status {
    let mut write = ChunkWrite {
        x: data.x,
        z: data.z,
        load: data.flags & abi::batch_flag::LOAD != 0,
        update: data.flags & abi::batch_flag::UPDATE != 0,
        sections: Vec::with_capacity(data.section_count as usize),
        block_entities: Vec::new(),
    };
    for section in sections(data) {
        let len = section.palette_len as usize;
        if len > VOLUME || (len > 0 && section.palette.is_null()) {
            return status::INVALID_ARGUMENT;
        }
        // SAFETY: the plugin passes `palette_len` states, 4096 indices and 64 biomes.
        let (palette, indices, biomes) = unsafe {
            (
                if len == 0 {
                    &[][..]
                } else {
                    std::slice::from_raw_parts(section.palette, len)
                },
                (!section.indices.is_null())
                    .then(|| std::slice::from_raw_parts(section.indices, VOLUME)),
                (!section.biomes.is_null())
                    .then(|| std::slice::from_raw_parts(section.biomes, BIOMES)),
            )
        };
        if indices.is_some_and(|i| i.iter().any(|&i| usize::from(i) >= len)) {
            return status::INVALID_ARGUMENT;
        }
        write.sections.push(SectionWrite {
            y: section.y,
            palette,
            indices,
            biomes,
        });
    }
    let bytes = data.block_entities_in;
    if bytes.len > MAX_BLOCK_ENTITY_BYTES || (bytes.len > 0 && bytes.ptr.is_null()) {
        return status::INVALID_ARGUMENT;
    }
    if bytes.len > 0 {
        // SAFETY: the plugin passes `len` readable bytes, valid for the call.
        let mut input = unsafe { std::slice::from_raw_parts(bytes.ptr, bytes.len) };
        let mut budget = soulshale_nbt::Budget::file();
        let Ok(mut root) = soulshale_nbt::read::read_named(&mut input, &mut budget) else {
            return status::INVALID_ARGUMENT;
        };
        match root.remove(BLOCK_ENTITIES) {
            Some(Tag::List(list)) => {
                for tag in list.0 {
                    let Tag::Compound(c) = tag else {
                        return status::INVALID_ARGUMENT;
                    };
                    write.block_entities.push(c);
                }
            }
            None => {}
            Some(_) => return status::INVALID_ARGUMENT,
        }
    }
    match w.write_chunk(&write) {
        Ok(changed) => {
            data.changed = changed;
            status::OK
        }
        Err(s) => s,
    }
}
