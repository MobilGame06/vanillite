//! Worlds lent to plugin callbacks of the global owner (`enable`, global tasks): between ticks
//! no world ticks, so the server thread may borrow every world. In parallel mode each world
//! thread hands its world over and waits until it gets it back.

use std::sync::Arc;
use std::sync::mpsc::{self, Sender};

use vanillite_abi::{Status, status};
use vanillite_plugin_host::{GlobalWorlds, WorldAccess, WorldCreator};

use super::{Server, ServerMsg, WorldMsg, Worlds};
use crate::global::Global;
use crate::plugins::PluginWorld;
use crate::world::{ServerWorld, WorldId};

/// A world a world thread lent to the server thread. The thread waits until this is dropped.
pub(super) struct LentWorld {
    world: *mut ServerWorld,
    id: WorldId,
    /// Dropped with the value: wakes the waiting world thread.
    _back: Sender<()>,
}

// SAFETY: the world thread that owns the world does not touch it until the value is dropped
// (it waits for `_back` to close), so the world is used by one thread at a time; `ServerWorld`
// itself moves between threads (it is moved to its thread when that starts).
unsafe impl Send for LentWorld {}

/// Lends `world` until the server thread drops the [`LentWorld`] sent through `reply`. Runs on
/// the world's thread between its messages.
pub(super) fn lend(world: &mut ServerWorld, reply: Sender<LentWorld>, idle: impl FnOnce()) {
    let (back, wait) = mpsc::channel::<()>();
    let lent = LentWorld {
        id: world.id(),
        world: std::ptr::from_mut(world),
        _back: back,
    };
    let sent = reply.send(lent).is_ok();
    // The server counts replies until every sender is gone.
    drop(reply);
    if sent {
        idle();
        // Returns once the server dropped the lent world (the sender closed).
        let _ = wait.recv();
    }
}

/// The worlds of a server for one batch of global callbacks.
pub(crate) struct LentWorlds<'a> {
    server: &'a mut Server,
    global: Arc<Global>,
    /// Parallel mode: the worlds the threads lent, by world index.
    lent: Vec<Option<LentWorld>>,
    lent_all: bool,
}

impl<'a> LentWorlds<'a> {
    pub(crate) fn new(server: &'a mut Server) -> LentWorlds<'a> {
        let global = Arc::clone(&server.global);
        LentWorlds {
            server,
            global,
            lent: Vec::new(),
            lent_all: false,
        }
    }

    /// Asks the threads of `ids` (all when `None`) for their worlds and waits for them.
    fn borrow_threads(&mut self, only: Option<WorldId>) {
        let Worlds::Parallel(threads) = &self.server.worlds else {
            return;
        };
        let (reply, replies) = mpsc::channel();
        for (index, thread) in threads.iter().enumerate() {
            let Some(thread) = thread else {
                continue;
            };
            if only.is_some_and(|id| id.index() != index) {
                continue;
            }
            let _ = thread.sender.send(WorldMsg::Lend(reply.clone()));
        }
        drop(reply);
        // Ends when every thread replied or dropped its message (a stopped thread).
        for lent in replies {
            let index = lent.id.index();
            if self.lent.len() <= index {
                self.lent.resize_with(index + 1, || None);
            }
            if let Some(slot) = self.lent.get_mut(index) {
                *slot = Some(lent);
            }
        }
    }

    /// Opens an extra world now; its WORLD_LOAD event waits for the next global phase (the
    /// plugin that opens it is in a call).
    fn open_now(&mut self, creator: &WorldCreator<'_>, create: bool) -> Result<u32, Status> {
        let spec = crate::worlds::WorldSpec::from_creator(creator)?;
        let key = crate::worlds::dimension_key(&spec.name).map_err(|_| status::INVALID_ARGUMENT)?;
        if !create {
            let dir = &self.server.dir;
            let folder = crate::worlds::world_folder(
                dir,
                &self.server.config.properties.level_name,
                &spec.name,
                &key,
            );
            let saved = crate::worlds::saved_world(&folder.path, &key, spec.environment)
                .map_err(|_| status::INVALID_ARGUMENT)?;
            if saved.is_none() {
                return Err(status::NOT_FOUND);
            }
        }
        let was_loaded = self
            .global
            .dimensions
            .world(&key)
            .is_some_and(|w| self.global.dimensions.is_loaded(w));
        let id = self
            .server
            .open_world_unannounced(&spec, create)
            .map_err(|e| {
                log::error!("Cannot load the world {}: {e}", spec.name);
                status::ERROR
            })?;
        if !was_loaded {
            let _ = self
                .server
                .sender
                .send(ServerMsg::Global(Box::new(move |server| {
                    server.announce_world(id);
                })));
            if self.lent_all {
                self.borrow_threads(Some(id));
            }
        }
        Ok(u32::from(id.0))
    }
}

impl LentWorlds<'_> {
    /// The overworld and the levels of the other worlds by world index (`None` at the
    /// overworld's), once the threads lent them ([`GlobalWorlds::lend`]); `None` in sequential
    /// mode or without an overworld.
    pub(super) fn overworld_and_others(
        &mut self,
    ) -> Option<(&mut ServerWorld, crate::commands::OtherLevels<'_>)> {
        let mut worlds = self.lent.iter_mut().map(|slot| {
            // SAFETY: each lent world is a different world whose thread waits while it is lent
            // (see `LentWorld`); the references live no longer than this borrow of `self`.
            slot.as_mut().map(|lent| unsafe { &mut *lent.world })
        });
        let overworld = worlds.next().flatten()?;
        let others = std::iter::once(None)
            .chain(worlds.map(|w| w.map(ServerWorld::level_mut)))
            .collect();
        Some((overworld, others))
    }
}

impl GlobalWorlds for LentWorlds<'_> {
    fn lend(&mut self) {
        if !self.lent_all {
            self.lent_all = true;
            self.borrow_threads(None);
        }
    }

    fn with_world(
        &mut self,
        world: u32,
        f: &mut dyn FnMut(&mut dyn WorldAccess) -> Status,
    ) -> Status {
        let Ok(index) = usize::try_from(world) else {
            return status::NOT_FOUND;
        };
        let world = match &mut self.server.worlds {
            Worlds::Sequential(worlds) => worlds.get_mut(index).and_then(Option::as_mut),
            Worlds::Parallel(_) => match self.lent.get_mut(index).and_then(Option::as_mut) {
                // SAFETY: the world's thread waits while the world is lent (see `LentWorld`),
                // and `self` holds it no longer than this borrow.
                Some(lent) => Some(unsafe { &mut *lent.world }),
                None => None,
            },
        };
        match world {
            Some(world) => f(&mut PluginWorld(world, &self.global)),
            None => status::NOT_FOUND,
        }
    }

    fn open_world(&mut self, creator: &WorldCreator<'_>, create: bool) -> Result<u32, Status> {
        self.open_now(creator, create)
    }
}
