//! The chunk of a holder, live or cold (#298): a loaded chunk that does not tick is packed
//! ([`ColdPacking`]) after it has been cold for a while and unpacked on the next access.
//!
//! A read through `&self` ([`Slot::as_ref`]) unpacks into a copy that lives until the next
//! tick ([`Slot::settle`] makes it the live chunk again); a write ([`Slot::as_mut`]) unpacks
//! in place. Both log the chunk ([`ThawLog`]), so the runtime packs it again later. What the
//! runtime reads about the chunk to schedule it ([`Slot::status`]) or to store its entities,
//! POI and block entities ([`Slot::meta`], [`Slot::meta_mut`]) never unpacks it.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use vanillite_base::ChunkPos;
use vanillite_chunk::{ChunkStatus, ColdPacking, ProtoChunk};

/// The chunks unpacked since the runtime last looked.
#[derive(Clone, Debug, Default)]
pub(super) struct ThawLog(Arc<Mutex<Vec<ChunkPos>>>);

impl ThawLog {
    fn push(&self, pos: ChunkPos) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(pos);
    }

    /// Moves the logged chunks into `out`.
    pub(super) fn take(&self, out: &mut Vec<ChunkPos>) {
        out.append(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner));
    }
}

/// A packed chunk.
#[derive(Debug)]
pub(super) struct Cold {
    /// The chunk without its packed parts ([`vanillite_chunk::Chunk::strip_cold`]): everything
    /// but `chunk` is as it was.
    shell: ProtoChunk,
    packing: ColdPacking,
    /// The unpacked copy a read made, until [`Slot::settle`].
    thawed: OnceLock<Arc<ProtoChunk>>,
    log: ThawLog,
}

impl Cold {
    fn unpack(&self) -> ProtoChunk {
        let mut chunk = self.shell.clone();
        chunk.chunk.restore_cold(&self.packing);
        chunk
    }

    #[cold]
    #[inline(never)]
    fn read(&self) -> &Arc<ProtoChunk> {
        self.thawed.get_or_init(|| {
            self.log.push(self.shell.pos);
            Arc::new(self.unpack())
        })
    }
}

/// The chunk of a holder.
#[derive(Debug, Default)]
pub(super) enum Slot {
    /// Not loaded yet.
    #[default]
    Empty,
    Live(Arc<ProtoChunk>),
    Cold(Box<Cold>),
}

impl Slot {
    /// The chunk; a cold one is unpacked into a copy until the next [`Slot::settle`].
    #[inline]
    pub(super) fn as_ref(&self) -> Option<&Arc<ProtoChunk>> {
        match self {
            Slot::Live(chunk) => Some(chunk),
            Slot::Empty => None,
            Slot::Cold(cold) => Some(cold.read()),
        }
    }

    /// The chunk for writing; a cold one becomes live.
    #[inline]
    pub(super) fn as_mut(&mut self) -> Option<&mut Arc<ProtoChunk>> {
        if let Slot::Cold(_) = self {
            self.thaw();
        }
        match self {
            Slot::Live(chunk) => Some(chunk),
            _ => None,
        }
    }

    /// The chunk if it is live (or was read since it was packed): no unpacking.
    #[inline]
    pub(super) fn live(&self) -> Option<&Arc<ProtoChunk>> {
        match self {
            Slot::Live(chunk) => Some(chunk),
            Slot::Empty => None,
            Slot::Cold(cold) => cold.thawed.get(),
        }
    }

    /// [`Slot::as_ref`] as `&ProtoChunk`.
    #[inline]
    pub(super) fn as_deref(&self) -> Option<&ProtoChunk> {
        self.as_ref().map(|chunk| &**chunk)
    }

    /// Takes the chunk out (a cold one unpacked).
    pub(super) fn take(&mut self) -> Option<Arc<ProtoChunk>> {
        self.thaw();
        match std::mem::take(self) {
            Slot::Live(chunk) => Some(chunk),
            _ => None,
        }
    }

    #[inline]
    pub(super) fn is_some(&self) -> bool {
        !matches!(self, Slot::Empty)
    }

    #[inline]
    pub(super) fn is_none(&self) -> bool {
        matches!(self, Slot::Empty)
    }

    /// Whether the chunk is packed.
    #[inline]
    pub(super) fn is_cold(&self) -> bool {
        matches!(self, Slot::Cold(_))
    }

    /// The generation status, without unpacking.
    #[inline]
    pub(super) fn status(&self) -> Option<ChunkStatus> {
        match self {
            Slot::Live(chunk) => Some(chunk.status),
            Slot::Empty => None,
            Slot::Cold(cold) => Some(cold.shell.status),
        }
    }

    /// The chunk for reading anything but its blocks, light and heightmaps (its biomes too),
    /// without unpacking.
    #[inline]
    pub(super) fn meta(&self) -> Option<&ProtoChunk> {
        match self {
            Slot::Live(chunk) => Some(chunk),
            Slot::Empty => None,
            Slot::Cold(cold) => Some(cold.thawed.get().map_or(&cold.shell, |c| &**c)),
        }
    }

    /// The chunk for changing anything but its `chunk`, without unpacking.
    pub(super) fn meta_mut(&mut self) -> Option<&mut ProtoChunk> {
        self.settle();
        match self {
            Slot::Live(chunk) => Some(Arc::make_mut(chunk)),
            Slot::Empty => None,
            Slot::Cold(cold) => Some(&mut cold.shell),
        }
    }

    /// Heap bytes of the chunk (packed: what it takes packed).
    pub(super) fn heap_bytes(&self) -> usize {
        match self {
            Slot::Live(chunk) => size_of::<ProtoChunk>() + chunk.chunk.heap_bytes(),
            Slot::Empty => 0,
            Slot::Cold(cold) => {
                size_of::<Cold>()
                    + cold.shell.chunk.heap_bytes()
                    + cold.packing.heap_bytes()
                    + cold
                        .thawed
                        .get()
                        .map_or(0, |c| size_of::<ProtoChunk>() + c.chunk.heap_bytes())
            }
        }
    }

    /// Unpacks a cold chunk in place.
    fn thaw(&mut self) {
        if !self.is_cold() {
            return;
        }
        let Slot::Cold(cold) = std::mem::take(self) else {
            unreachable!()
        };
        let Cold {
            mut shell,
            packing,
            thawed,
            log,
        } = *cold;
        log.push(shell.pos);
        let chunk = thawed.into_inner().unwrap_or_else(|| {
            shell.chunk.restore_cold(&packing);
            Arc::new(shell)
        });
        *self = Slot::Live(chunk);
    }

    /// A cold chunk that was read since it was packed becomes live (the copy the read made);
    /// returns whether it did.
    pub(super) fn settle(&mut self) -> bool {
        if let Slot::Cold(cold) = self
            && let Some(chunk) = cold.thawed.take()
        {
            *self = Slot::Live(chunk);
            return true;
        }
        false
    }

    /// Packs the live chunk with `packing` (made from this chunk as it is,
    /// [`vanillite_chunk::Chunk::pack_cold`]) when nothing else holds it; returns whether it
    /// did. `chunk` is the chunk the packing was made from, which must still be the live one.
    pub(super) fn freeze(
        &mut self,
        chunk: Arc<ProtoChunk>,
        packing: ColdPacking,
        log: &ThawLog,
    ) -> bool {
        if !matches!(self, Slot::Live(live) if Arc::ptr_eq(live, &chunk)) {
            return false;
        }
        drop(chunk);
        let Slot::Live(live) = std::mem::take(self) else {
            unreachable!()
        };
        let mut shell = match Arc::try_unwrap(live) {
            Ok(shell) => shell,
            Err(live) => {
                // A job or a snapshot still holds it.
                *self = Slot::Live(live);
                return false;
            }
        };
        shell.chunk.strip_cold(&packing);
        *self = Slot::Cold(Box::new(Cold {
            shell,
            packing,
            thawed: OnceLock::new(),
            log: log.clone(),
        }));
        true
    }
}

impl From<Option<Arc<ProtoChunk>>> for Slot {
    fn from(chunk: Option<Arc<ProtoChunk>>) -> Self {
        chunk.map_or(Slot::Empty, Slot::Live)
    }
}
