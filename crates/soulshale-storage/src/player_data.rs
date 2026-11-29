//! Player data files: `<world>/players/data/<uuid>.dat` (26.x layout), gzip-compressed named NBT in Vanilla's
//! layout, so worlds stay interchangeable with Vanilla.
//!
//! The server writes what it keeps of a player from its live state; fields it does not handle
//! are kept from the existing file when it is saved again.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use soulshale_base::hash::{FxHashMap, FxHashSet};
use soulshale_nbt::{Compound, List, Tag};

use crate::files;
use crate::writer::FileWriter;

/// The persisted state of one player.
#[derive(Clone, Debug, PartialEq)]
pub struct PlayerData {
    /// `Pos`.
    pub pos: [f64; 3],
    /// `Rotation`: yaw, pitch.
    pub rotation: [f32; 2],
    /// `OnGround`.
    pub on_ground: bool,
    /// `Dimension`, e.g. `minecraft:overworld`.
    pub dimension: String,
    /// `playerGameType`.
    pub game_mode: i32,
    /// Fields of the file this server does not handle yet.
    pub other: Compound,
}

impl Default for PlayerData {
    fn default() -> Self {
        PlayerData {
            pos: [0.0; 3],
            rotation: [0.0; 2],
            on_ground: false,
            dimension: "minecraft:overworld".to_owned(),
            game_mode: 0,
            other: Compound::new(),
        }
    }
}

/// The JSON files Vanilla keeps per player next to the data files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JsonFile {
    /// `players/stats/<uuid>.json` (`ServerStatsCounter`).
    Stats,
    /// `players/advancements/<uuid>.json` (`PlayerAdvancements`).
    Advancements,
}

impl JsonFile {
    fn dir(self) -> &'static str {
        match self {
            JsonFile::Stats => "stats",
            JsonFile::Advancements => "advancements",
        }
    }
}

/// Player data files of one world. With a [`FileWriter`], [`update`](Self::update) writes in
/// the background; a load of a player with queued writes waits for them.
#[derive(Clone, Debug)]
pub struct PlayerDataStore {
    dir: PathBuf,
    writer: Option<FileWriter>,
    /// Queued writes per player.
    pending: Arc<Mutex<FxHashMap<u128, u32>>>,
    /// Players whose join has read or is about to read their data ([`joining`](Self::joining)):
    /// [`merge_offline`](Self::merge_offline) refuses them.
    joining: Arc<Mutex<FxHashSet<u128>>>,
}

/// Marks a player as joining until dropped ([`PlayerDataStore::joining`]).
#[derive(Debug)]
pub struct Joining {
    set: Arc<Mutex<FxHashSet<u128>>>,
    uuid: u128,
}

impl Drop for Joining {
    fn drop(&mut self) {
        self.set
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.uuid);
    }
}

impl PlayerDataStore {
    /// The store in `<level_dir>/players/data`; writes run on the calling thread.
    pub fn new(level_dir: &Path) -> PlayerDataStore {
        PlayerDataStore {
            dir: level_dir.join("players").join("data"),
            writer: None,
            pending: Arc::default(),
            joining: Arc::default(),
        }
    }

    /// Writes through `writer` from now on.
    #[must_use]
    pub fn with_writer(mut self, writer: FileWriter) -> PlayerDataStore {
        self.writer = Some(writer);
        self
    }

    fn path(&self, uuid: u128) -> PathBuf {
        self.dir.join(format!("{}.dat", uuid_string(uuid)))
    }

    /// Loads a player's data (from `<uuid>.dat_old` if `<uuid>.dat` is missing or damaged,
    /// like Vanilla). `Ok(None)` if the player has none; a damaged file is an error.
    pub fn load(&self, uuid: u128) -> io::Result<Option<PlayerData>> {
        let queued = self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(&uuid);
        if queued && let Some(writer) = &self.writer {
            writer.flush();
        }
        Ok(files::read_gzip_nbt_or_old(&self.path(uuid))?.map(PlayerData::from_nbt))
    }

    /// Saves a player's data like Vanilla: atomically, the previous file kept as
    /// `<uuid>.dat_old`.
    pub fn save(&self, uuid: u128, data: &PlayerData) -> io::Result<()> {
        files::write_gzip_nbt(&self.path(uuid), &data.to_nbt(), true)
    }

    /// Changes a player's file: reads it (keeping the fields this server does not handle),
    /// applies `change` and writes it, in the background when the store has a writer.
    pub fn update(&self, uuid: u128, change: impl FnOnce(&mut PlayerData) + Send + 'static) {
        let Some(writer) = &self.writer else {
            self.apply(uuid, change);
            return;
        };
        *self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(uuid)
            .or_default() += 1;
        let store = PlayerDataStore {
            writer: None,
            ..self.clone()
        };
        writer.submit(move || {
            store.apply(uuid, change);
            let mut pending = store.pending.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(n) = pending.get_mut(&uuid) {
                *n -= 1;
                if *n == 0 {
                    pending.remove(&uuid);
                }
            }
        });
    }

    /// A player's data as its file holds it, in the current format (upgraded like
    /// [`load`](Self::load)); `Ok(None)` if the player has none.
    pub fn load_nbt(&self, uuid: u128) -> io::Result<Option<Compound>> {
        Ok(self.load(uuid)?.map(|data| data.to_nbt()))
    }

    /// Marks a player as joining while the guard lives: from before its data is read until it
    /// is online, so [`merge_offline`](Self::merge_offline) cannot write data the join no
    /// longer reads.
    pub fn joining(&self, uuid: u128) -> Joining {
        self.joining
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(uuid);
        Joining {
            set: Arc::clone(&self.joining),
            uuid,
        }
    }

    /// Changes the data of an offline player (an editor of offline inventories): the
    /// top-level keys of `root` (in the current format) replace those of the file, the
    /// others stay. Queued like [`update`](Self::update). Refused (`false`) while the player
    /// joins or `online()` says it is online: then its live state is the truth.
    pub fn merge_offline(
        &self,
        uuid: u128,
        mut root: Compound,
        online: impl FnOnce() -> bool,
    ) -> bool {
        let joining = self.joining.lock().unwrap_or_else(PoisonError::into_inner);
        if joining.contains(&uuid) || online() {
            return false;
        }
        // What is written is in the current format whatever the caller says.
        root.remove("DataVersion");
        self.update(uuid, move |data| {
            let mut merged = data.to_nbt();
            for (key, tag) in root.iter() {
                merged.insert(key, tag.clone());
            }
            *data = PlayerData::from_nbt(merged);
        });
        drop(joining);
        true
    }

    fn json_path(&self, kind: JsonFile, uuid: u128) -> PathBuf {
        let players = self.dir.parent().unwrap_or(&self.dir);
        players
            .join(kind.dir())
            .join(format!("{}.json", uuid_string(uuid)))
    }

    /// Reads a player's JSON file, after its queued writes; `Ok(None)` if it has none.
    pub fn load_json(&self, kind: JsonFile, uuid: u128) -> io::Result<Option<String>> {
        let queued = self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains_key(&uuid);
        if queued && let Some(writer) = &self.writer {
            writer.flush();
        }
        let path = self.json_path(kind, uuid);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        // The game starts a damaged file anew and saves over it: keep a copy first.
        if serde_json::from_slice::<serde_json::Value>(&bytes).is_err() {
            files::keep_damaged(&path, &bytes);
        }
        String::from_utf8(bytes)
            .map(Some)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
    }

    /// Writes a player's JSON file, in the background when the store has a writer.
    pub fn save_json(&self, kind: JsonFile, uuid: u128, text: String) {
        let path = self.json_path(kind, uuid);
        let write = move || {
            if let Err(e) = files::write_atomic(&path, text.as_bytes(), false) {
                log::error!("Couldn't save {}: {e}", path.display());
            }
        };
        let Some(writer) = &self.writer else {
            write();
            return;
        };
        *self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(uuid)
            .or_default() += 1;
        let pending = Arc::clone(&self.pending);
        writer.submit(move || {
            write();
            let mut pending = pending.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(n) = pending.get_mut(&uuid) {
                *n -= 1;
                if *n == 0 {
                    pending.remove(&uuid);
                }
            }
        });
    }

    fn apply(&self, uuid: u128, change: impl FnOnce(&mut PlayerData)) {
        let path = self.path(uuid);
        let mut data = match files::read_gzip_nbt_or_old(&path) {
            Ok(root) => root.map(PlayerData::from_nbt).unwrap_or_default(),
            Err(e) => {
                log::error!(
                    "Player data {} is damaged, writing it anew: {e}",
                    path.display()
                );
                PlayerData::default()
            }
        };
        change(&mut data);
        if let Err(e) = self.save(uuid, &data) {
            log::error!("Failed to save player data {}: {e}", path.display());
        }
    }
}

/// UUID in Java's `UUID.toString()` form.
pub fn uuid_string(v: u128) -> String {
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        v >> 96,
        (v >> 80) & 0xffff,
        (v >> 64) & 0xffff,
        (v >> 48) & 0xffff,
        v & 0xffff_ffff_ffff
    )
}

fn number(tag: Option<&Tag>) -> Option<f64> {
    match tag? {
        Tag::Double(v) => Some(*v),
        Tag::Float(v) => Some(f64::from(*v)),
        _ => None,
    }
}

impl PlayerData {
    fn from_nbt(mut root: Compound) -> PlayerData {
        if crate::datafix::is_old(crate::datafix::data_version(&root)) {
            crate::datafix::upgrade_player(&mut root);
        }
        let list = |root: &mut Compound, name: &str| match root.remove(name) {
            Some(Tag::List(List(items))) => items,
            _ => Vec::new(),
        };
        let pos_list = list(&mut root, "Pos");
        let mut pos = [0.0; 3];
        for (slot, tag) in pos.iter_mut().zip(&pos_list) {
            *slot = number(Some(tag)).filter(|v| v.is_finite()).unwrap_or(0.0);
        }
        let rot_list = list(&mut root, "Rotation");
        let mut rotation = [0.0f32; 2];
        for (slot, tag) in rotation.iter_mut().zip(&rot_list) {
            *slot = match tag {
                Tag::Float(v) if v.is_finite() => *v,
                _ => 0.0,
            };
        }
        let on_ground = root
            .remove("OnGround")
            .and_then(|t| t.as_i64())
            .is_some_and(|v| v != 0);
        let dimension = root
            .remove("Dimension")
            .and_then(|t| t.as_str().map(str::to_owned))
            .unwrap_or_else(|| "minecraft:overworld".to_owned());
        let game_mode = root
            .remove("playerGameType")
            .and_then(|t| t.as_i64())
            .and_then(|v| i32::try_from(v).ok())
            .unwrap_or(-1);
        PlayerData {
            pos,
            rotation,
            on_ground,
            dimension,
            game_mode,
            other: root,
        }
    }

    fn to_nbt(&self) -> Compound {
        let mut root = self.other.clone();
        // `NbtUtils.addCurrentDataVersion`: what the server writes is in the current format.
        root.insert("DataVersion", soulshale_data::version::DATA_VERSION);
        root.insert(
            "Pos",
            List(self.pos.iter().map(|&v| Tag::Double(v)).collect()),
        );
        root.insert(
            "Rotation",
            List(self.rotation.iter().map(|&v| Tag::Float(v)).collect()),
        );
        root.insert("OnGround", self.on_ground);
        root.insert("Dimension", self.dimension.as_str());
        root.insert("playerGameType", self.game_mode);
        root
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn json_files_next_to_the_data() {
        let dir = std::env::temp_dir().join(format!("soulshale-players-{}", std::process::id()));
        let store = PlayerDataStore::new(&dir).with_writer(FileWriter::start().unwrap());
        assert_eq!(store.load_json(JsonFile::Stats, 7).unwrap(), None);
        store.save_json(JsonFile::Stats, 7, "{}".to_owned());
        assert_eq!(
            store.load_json(JsonFile::Stats, 7).unwrap().as_deref(),
            Some("{}")
        );
        store.save_json(JsonFile::Advancements, 7, "[]".to_owned());
        assert_eq!(
            store
                .load_json(JsonFile::Advancements, 7)
                .unwrap()
                .as_deref(),
            Some("[]")
        );
        let file = dir
            .join("players/advancements")
            .join(format!("{}.json", uuid_string(7)));
        assert!(file.is_file());
        std::fs::remove_dir_all(&dir).ok();
    }
}
