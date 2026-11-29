//! Cold chunks (#298): the block and light data of a loaded chunk that does not tick, packed
//! into one compressed block and unpacked when it is read again.
//!
//! Only the parts that own heap data are packed: the blocks of sections that are not a single
//! value (container and summary as they are, read back without checks) and light layers with
//! a full array. Everything else (uniform sections, biomes, heightmaps) stays in the chunk,
//! which keeps its shape while packed: its biomes can still be read.

use std::cell::RefCell;
use std::sync::Arc;

use crate::chunk::Chunk;
use crate::container::ContainerData;
use crate::light::{LightNibbles, NIBBLE_BYTES};
use crate::section::Section;

/// How cold chunks are compressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColdCodec {
    /// LZ4: fastest to pack and unpack.
    Lz4,
    /// zstd level 1: smaller, a little slower.
    Zstd,
}

/// The packed parts of a cold chunk ([`Chunk::pack_cold`]).
pub struct ColdPacking {
    codec: ColdCodec,
    /// Bytes before compression.
    raw_len: u32,
    bytes: Box<[u8]>,
    /// Indices of the packed sections, ascending.
    sections: Box<[u8]>,
    /// Indices of the packed light layers, ascending: sky layers first, then block layers
    /// from `layers` on.
    layers: Box<[u16]>,
}

impl std::fmt::Debug for ColdPacking {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ColdPacking")
            .field("codec", &self.codec)
            .field("raw_len", &self.raw_len)
            .field("packed_len", &self.bytes.len())
            .finish_non_exhaustive()
    }
}

impl ColdPacking {
    /// Heap bytes of the packing.
    pub fn heap_bytes(&self) -> usize {
        self.bytes.len() + self.sections.len() + self.layers.len() * 2
    }

    /// Bytes of the compressed data.
    pub fn packed_len(&self) -> usize {
        self.bytes.len()
    }

    /// Bytes the packed parts take unpacked (their wire form).
    pub fn raw_len(&self) -> usize {
        self.raw_len as usize
    }
}

thread_local! {
    static ZSTD_PACK: RefCell<Option<zstd::bulk::Compressor<'static>>> = const { RefCell::new(None) };
    static ZSTD_UNPACK: RefCell<Option<zstd::bulk::Decompressor<'static>>> =
        const { RefCell::new(None) };
}

fn compress(codec: ColdCodec, raw: &[u8]) -> Box<[u8]> {
    match codec {
        ColdCodec::Lz4 => lz4_flex::block::compress(raw).into_boxed_slice(),
        ColdCodec::Zstd => ZSTD_PACK.with_borrow_mut(|context| {
            let context = match context {
                Some(context) => context,
                None => context.insert(zstd::bulk::Compressor::new(1).expect("zstd context")),
            };
            context
                .compress(raw)
                .expect("zstd compression of a cold chunk")
                .into_boxed_slice()
        }),
    }
}

fn decompress(packing: &ColdPacking) -> Vec<u8> {
    let len = packing.raw_len as usize;
    match packing.codec {
        ColdCodec::Lz4 => {
            lz4_flex::block::decompress(&packing.bytes, len).expect("lz4 data of a cold chunk")
        }
        ColdCodec::Zstd => ZSTD_UNPACK.with_borrow_mut(|context| {
            let context = match context {
                Some(context) => context,
                None => context.insert(zstd::bulk::Decompressor::new().expect("zstd context")),
            };
            context
                .decompress(&packing.bytes, len)
                .expect("zstd data of a cold chunk")
        }),
    }
}

/// Appends a container: form (0 single, 1 indirect, 2 direct), bits, palette length and
/// palette (little-endian `u16`), then the packed words as they are.
fn write_container<S: crate::container::Strategy>(
    container: &crate::container::PalettedContainer<S>,
    out: &mut Vec<u8>,
) {
    match container.data() {
        ContainerData::Single(value) => {
            out.extend_from_slice(&[0, 0]);
            out.extend_from_slice(&value.to_le_bytes());
        }
        ContainerData::Indirect {
            bits,
            palette,
            data,
        } => {
            out.extend_from_slice(&[1, *bits]);
            out.extend_from_slice(&(palette.len() as u16).to_le_bytes());
            for value in palette {
                out.extend_from_slice(&value.to_le_bytes());
            }
            out.extend_from_slice(&(data.len() as u16).to_le_bytes());
            out.extend_from_slice(data.as_flattened());
        }
        ContainerData::Direct { bits, data } => {
            out.extend_from_slice(&[2, *bits]);
            out.extend_from_slice(&(data.len() as u16).to_le_bytes());
            out.extend_from_slice(data.as_flattened());
        }
    }
}

/// Bytes [`write_container`] appends.
fn container_len<S: crate::container::Strategy>(
    container: &crate::container::PalettedContainer<S>,
) -> usize {
    match container.data() {
        ContainerData::Single(_) => 4,
        ContainerData::Indirect { palette, data, .. } => 6 + palette.len() * 2 + data.len() * 8,
        ContainerData::Direct { data, .. } => 4 + data.len() * 8,
    }
}

fn take<'a>(input: &mut &'a [u8], n: usize) -> &'a [u8] {
    let (head, rest) = input.split_at(n);
    *input = rest;
    head
}

fn take_u16(input: &mut &[u8]) -> u16 {
    u16::from_le_bytes([take(input, 1)[0], take(input, 1)[0]])
}

fn take_words(input: &mut &[u8]) -> Box<[crate::bits::Word]> {
    let len = usize::from(take_u16(input));
    let (words, _) = take(input, len * 8).as_chunks::<8>();
    words.into()
}

/// Reads what [`write_container`] wrote.
fn read_container<S: crate::container::Strategy>(
    input: &mut &[u8],
) -> crate::container::PalettedContainer<S> {
    let head = take(input, 2);
    let (form, bits) = (head[0], head[1]);
    let data = match form {
        0 => ContainerData::Single(take_u16(input)),
        1 => {
            let len = usize::from(take_u16(input));
            let palette = (0..len).map(|_| take_u16(input)).collect();
            ContainerData::Indirect {
                bits,
                palette,
                data: take_words(input),
            }
        }
        _ => ContainerData::Direct {
            bits,
            data: take_words(input),
        },
    };
    crate::container::PalettedContainer::from_trusted(data)
}

/// Bytes of a section's summary.
const SUMMARY_LEN: usize = 12;

fn write_section(section: &Section, out: &mut Vec<u8>) {
    let s = section.summary();
    for count in [
        s.non_air,
        s.fluids,
        s.ticking_blocks,
        s.ticking_fluids,
        s.special_collision,
        s.conductors,
    ] {
        out.extend_from_slice(&count.to_le_bytes());
    }
    write_container(section.blocks(), out);
}

fn section_len(section: &Section) -> usize {
    SUMMARY_LEN + container_len(section.blocks())
}

fn read_section(
    input: &mut &[u8],
    biomes: crate::container::PalettedContainer<crate::Biomes>,
) -> Section {
    let summary = crate::section::SectionSummary {
        non_air: take_u16(input),
        fluids: take_u16(input),
        ticking_blocks: take_u16(input),
        ticking_fluids: take_u16(input),
        special_collision: take_u16(input),
        conductors: take_u16(input),
    };
    let blocks = read_container(input);
    Section::from_trusted(blocks, biomes, summary)
}

/// Whether a section's blocks own heap data worth packing.
fn packs(section: &Section) -> bool {
    !matches!(section.blocks().data(), ContainerData::Single(_))
}

impl Chunk {
    /// Packs the sections and light layers that own heap data; `None` for a dense chunk or
    /// when there is too little to gain. The chunk is not changed: [`Chunk::strip_cold`]
    /// drops the packed parts, [`Chunk::restore_cold`] brings them back.
    pub fn pack_cold(&self, codec: ColdCodec) -> Option<ColdPacking> {
        /// Below this many bytes of heap data packing is not worth an unpack later.
        const MIN_RAW: usize = 4096;
        if self.is_dense() {
            return None;
        }
        let sections = self.sections();
        let light = self.light();
        let layers = light.sky().len();
        let section_indices: Vec<u8> = (0..sections.len())
            .filter(|&i| packs(&sections[i]))
            .map(|i| i as u8)
            .collect();
        let layer_indices: Vec<u16> = light
            .sky()
            .iter()
            .chain(light.block())
            .enumerate()
            .filter(|(_, layer)| matches!(layer, LightNibbles::Data(_)))
            .map(|(i, _)| i as u16)
            .collect();
        let raw_len = section_indices
            .iter()
            .map(|&i| section_len(&sections[usize::from(i)]))
            .sum::<usize>()
            + layer_indices.len() * NIBBLE_BYTES;
        if raw_len < MIN_RAW {
            return None;
        }
        let mut raw = Vec::with_capacity(raw_len);
        for &i in &section_indices {
            write_section(&sections[usize::from(i)], &mut raw);
        }
        for &i in &layer_indices {
            let i = usize::from(i);
            let layer = if i < layers {
                &light.sky()[i]
            } else {
                &light.block()[i - layers]
            };
            if let LightNibbles::Data(data) = layer {
                raw.extend_from_slice(&data[..]);
            }
        }
        debug_assert_eq!(raw.len(), raw_len);
        Some(ColdPacking {
            codec,
            raw_len: raw_len as u32,
            bytes: compress(codec, &raw),
            sections: section_indices.into_boxed_slice(),
            layers: layer_indices.into_boxed_slice(),
        })
    }

    /// Drops the parts `packing` holds ([`Chunk::pack_cold`] of this chunk as it is): the
    /// packed sections keep only their biomes, the packed light layers become absent. Until
    /// [`Chunk::restore_cold`] only the biomes may be read.
    pub fn strip_cold(&mut self, packing: &ColdPacking) {
        for &i in &packing.sections {
            let section = &mut self.sections_mut()[usize::from(i)];
            *section = Arc::new(Section::from_trusted(
                crate::container::PalettedContainer::new(0),
                section.biomes().clone(),
                crate::section::SectionSummary::default(),
            ));
        }
        let layers = self.light().sky().len();
        for &i in &packing.layers {
            let i = usize::from(i);
            let light = self.light_mut();
            let layer = if i < layers {
                &mut light.sky_mut()[i]
            } else {
                &mut light.block_mut()[i - layers]
            };
            *layer = LightNibbles::Absent;
        }
    }

    /// Puts the parts of `packing` back into a chunk stripped by [`Chunk::strip_cold`].
    pub fn restore_cold(&mut self, packing: &ColdPacking) {
        let raw = decompress(packing);
        let mut input = raw.as_slice();
        for &i in &packing.sections {
            let section = &mut self.sections_mut()[usize::from(i)];
            *section = Arc::new(read_section(&mut input, section.biomes().clone()));
        }
        let layers = self.light().sky().len();
        for &i in &packing.layers {
            let (data, rest) = input.split_at(NIBBLE_BYTES);
            input = rest;
            let data: Arc<[u8; NIBBLE_BYTES]> =
                Arc::new(data.try_into().expect("light layer of a cold chunk"));
            let i = usize::from(i);
            let light = self.light_mut();
            let layer = if i < layers {
                &mut light.sky_mut()[i]
            } else {
                &mut light.block_mut()[i - layers]
            };
            *layer = LightNibbles::Data(data);
        }
        debug_assert!(input.is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{self, AIR, STONE, WATER};

    #[test]
    fn packs_and_restores() {
        test_support::install();
        let mut chunk = Chunk::new(-64, 384, 1, AIR);
        for x in 0..16 {
            for z in 0..16 {
                chunk.set_block(x, -64 + (x * z) as i32 % 20, z, STONE);
                chunk.set_block(x, 10, z, if (x + z) % 3 == 0 { WATER } else { STONE });
            }
        }
        chunk.section_mut(3).biomes_mut().set_at(1, 2, 3, 7);
        chunk.light_mut().sky_mut()[4].set(1, 2, 3, 9);
        chunk.light_mut().block_mut()[6].set(3, 2, 1, 5);
        let before = chunk.clone();
        for codec in [ColdCodec::Lz4, ColdCodec::Zstd] {
            let packing = chunk.pack_cold(codec).expect("enough to pack");
            assert!(packing.packed_len() < packing.raw_len());
            chunk.strip_cold(&packing);
            assert_ne!(chunk, before);
            chunk.restore_cold(&packing);
            assert_eq!(chunk, before);
        }
    }

    #[test]
    fn small_chunks_stay() {
        test_support::install();
        let chunk = Chunk::new(-64, 384, 1, AIR);
        assert!(chunk.pack_cold(ColdCodec::Lz4).is_none());
    }
}
