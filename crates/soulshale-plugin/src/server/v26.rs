//! Batch block functions added with ABI 1.26: whole sections of a chunk read and written as
//! palette and indices (world editors), with biomes and block entities.

use soulshale_abi::{self as abi, Status};

use super::{Ctx, Server, collect_with};
use crate::types::{Error, World};

/// One 16×16×16 section of a chunk: block states as a palette with 4096 indices, and the 64
/// biomes. Since ABI 1.26.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChunkSection {
    /// Section Y (block Y >> 4).
    pub y: i32,
    /// Numeric block state ids; in writes [`crate::NO_BLOCK`] keeps the block that is there.
    pub palette: Vec<u32>,
    /// 4096 indices into `palette` at `(y * 16 + z) * 16 + x`; empty in a write that changes
    /// only biomes.
    pub indices: Vec<u16>,
    /// 64 numeric biome ids (the order of the `minecraft:worldgen/biome` registry) at
    /// `(y * 4 + z) * 4 + x`; empty to skip them. In writes [`crate::NO_BLOCK`] keeps one.
    pub biomes: Vec<u32>,
}

/// What a batch read reads besides the blocks, and how a batch write writes. Since ABI 1.26.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Batch {
    /// Load (or generate) the chunk first when it is not loaded.
    pub load: bool,
    /// Reads: the biomes too.
    pub biomes: bool,
    /// Reads: the block entities too (binary NBT, see [`ChunkSnapshot::block_entities`]).
    pub block_entities: bool,
    /// Writes: Vanilla's updates for every changed block; without it a world editor's fast
    /// mode (no neighbour or shape updates, no `onPlace`, no drops).
    pub update: bool,
}

/// A chunk's sections as a batch read returns them. Since ABI 1.26.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChunkSnapshot {
    /// The sections asked for, in that order.
    pub sections: Vec<ChunkSection>,
    /// The block entities when asked for: binary NBT, an uncompressed compound with an empty
    /// name holding the list `block_entities` of compounds with `x`, `y`, `z` and `id`.
    pub block_entities: Option<Vec<u8>>,
}

fn flags(batch: Batch) -> u32 {
    let mut flags = 0;
    if batch.load {
        flags |= abi::batch_flag::LOAD;
    }
    if batch.update {
        flags |= abi::batch_flag::UPDATE;
    }
    flags
}

fn record(x: i32, z: i32, batch: Batch, sections: &mut [abi::ChunkSection]) -> abi::ChunkData {
    abi::ChunkData {
        size: abi::size_of::<abi::ChunkData>(),
        x,
        z,
        flags: flags(batch),
        sections: sections.as_mut_ptr(),
        section_count: u32::try_from(sections.len()).unwrap_or(u32::MAX),
        section_stride: abi::size_of::<abi::ChunkSection>(),
        block_entities_out: std::ptr::null(),
        block_entities_in: abi::Bytes::new(&[]),
        changed: 0,
    }
}

fn read(
    call: impl FnOnce(*mut abi::ChunkData) -> Status,
    x: i32,
    z: i32,
    ys: &[i32],
    batch: Batch,
) -> Result<ChunkSnapshot, Error> {
    let mut sections: Vec<ChunkSection> = ys
        .iter()
        .map(|&y| ChunkSection {
            y,
            palette: vec![0; 4096],
            indices: vec![0; 4096],
            biomes: if batch.biomes {
                vec![0; 64]
            } else {
                Vec::new()
            },
        })
        .collect();
    let mut records: Vec<abi::ChunkSection> = sections
        .iter_mut()
        .map(|s| abi::ChunkSection {
            y: s.y,
            palette_len: 0,
            palette: s.palette.as_mut_ptr(),
            indices: s.indices.as_mut_ptr(),
            biomes: if s.biomes.is_empty() {
                std::ptr::null_mut()
            } else {
                s.biomes.as_mut_ptr()
            },
        })
        .collect();
    let mut data = record(x, z, batch, &mut records);
    let block_entities = if batch.block_entities {
        let bytes = collect_with(|sink| {
            data.block_entities_out = sink;
            call(&mut data)
        })?;
        Some(bytes)
    } else {
        Error::check(call(&mut data))?;
        None
    };
    for (section, record) in sections.iter_mut().zip(&records) {
        section.palette.truncate(record.palette_len as usize);
    }
    Ok(ChunkSnapshot {
        sections,
        block_entities,
    })
}

fn write(
    call: impl FnOnce(*mut abi::ChunkData) -> Status,
    x: i32,
    z: i32,
    sections: &[ChunkSection],
    block_entities: &[u8],
    batch: Batch,
) -> Result<u32, Error> {
    if sections.iter().any(|s| {
        !(s.indices.is_empty() || s.indices.len() == 4096)
            || !(s.biomes.is_empty() || s.biomes.len() == 64)
    }) {
        return Err(Error::InvalidArgument);
    }
    // The host only reads through these pointers.
    let mut records: Vec<abi::ChunkSection> = sections
        .iter()
        .map(|s| abi::ChunkSection {
            y: s.y,
            palette_len: u32::try_from(s.palette.len()).unwrap_or(u32::MAX),
            palette: s.palette.as_ptr().cast_mut(),
            indices: if s.indices.is_empty() {
                std::ptr::null_mut()
            } else {
                s.indices.as_ptr().cast_mut()
            },
            biomes: if s.biomes.is_empty() {
                std::ptr::null_mut()
            } else {
                s.biomes.as_ptr().cast_mut()
            },
        })
        .collect();
    let mut data = record(x, z, batch, &mut records);
    data.block_entities_in = abi::Bytes::new(block_entities);
    Error::check(call(&mut data))?;
    Ok(data.changed)
}

impl Server {
    /// Reads sections `ys` of chunk `x`, `z` from a thread of the plugin (not from a
    /// callback): queued to the world's owner and run between its ticks; this call waits.
    pub fn read_chunk(
        &self,
        world: World,
        x: i32,
        z: i32,
        ys: &[i32],
        batch: Batch,
    ) -> Result<ChunkSnapshot, Error> {
        let (api, id) = (self.api(), self.host().id);
        // SAFETY: valid host function; the record and its buffers live for the call.
        read(
            |d| unsafe { (api.chunk_read)(id, std::ptr::null_mut(), world.0, d) },
            x,
            z,
            ys,
            batch,
        )
    }

    /// Writes whole sections of chunk `x`, `z` (and block entity data in the binary form of
    /// [`ChunkSnapshot::block_entities`] with absolute `x`, `y`, `z`; empty for none) from a
    /// thread of the plugin, as
    /// [`Server::read_chunk`]. Light and heightmaps follow; players get each changed section
    /// once. Returns how many blocks changed.
    pub fn write_chunk(
        &self,
        world: World,
        x: i32,
        z: i32,
        sections: &[ChunkSection],
        block_entities: &[u8],
        batch: Batch,
    ) -> Result<u32, Error> {
        let (api, id) = (self.api(), self.host().id);
        // SAFETY: as in `read_chunk`.
        write(
            |d| unsafe { (api.chunk_write)(id, std::ptr::null_mut(), world.0, d) },
            x,
            z,
            sections,
            block_entities,
            batch,
        )
    }
}

impl Ctx<'_> {
    /// [`Server::read_chunk`] on the owner of the world, at once.
    pub fn read_chunk(
        &mut self,
        world: World,
        x: i32,
        z: i32,
        ys: &[i32],
        batch: Batch,
    ) -> Result<ChunkSnapshot, Error> {
        let (api, id, raw) = (self.api(), self.server().host().id, self.raw);
        // SAFETY: valid host function and context of this call; the record lives for the call.
        read(
            |d| unsafe { (api.chunk_read)(id, raw, world.0, d) },
            x,
            z,
            ys,
            batch,
        )
    }

    /// [`Server::write_chunk`] on the owner of the world, at once.
    pub fn write_chunk(
        &mut self,
        world: World,
        x: i32,
        z: i32,
        sections: &[ChunkSection],
        block_entities: &[u8],
        batch: Batch,
    ) -> Result<u32, Error> {
        let (api, id, raw) = (self.api(), self.server().host().id, self.raw);
        // SAFETY: as in `read_chunk`.
        write(
            |d| unsafe { (api.chunk_write)(id, raw, world.0, d) },
            x,
            z,
            sections,
            block_entities,
            batch,
        )
    }
}
