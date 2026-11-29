//! Loading dynamic registries and tags from data pack directories.

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;
use serde_json::value::RawValue;
use vanillite_data::dynamic_registries::{DIMENSION, WORLD};
use vanillite_data::registry::Registry;

use crate::{Error, io_err};

/// One registry entry: its id and its JSON, kept as validated raw text until it is used.
#[derive(Debug)]
pub struct Entry {
    pub id: String,
    pub json: Box<RawValue>,
    /// Whether it comes from a pack the client knows (`RegistrationInfo.knownPackInfo`), so
    /// its contents need not be sent to clients that have that pack.
    pub known: bool,
}

/// A pack opened for loading (`Pack.open`): its directory, then the directories of its
/// active overlays (later ones override earlier ones), and its known pack id when clients
/// ship it (`minecraft:<id>`).
#[derive(Clone, Debug)]
pub struct OpenedPack {
    pub layers: Vec<PathBuf>,
    pub known_pack: Option<String>,
}

/// A data-driven registry; the index of an entry is its protocol id.
#[derive(Debug)]
pub struct DynamicRegistry {
    pub name: &'static str,
    entries: Vec<Entry>,
    index: HashMap<String, usize>,
}

impl DynamicRegistry {
    /// Entries in protocol id order (Vanilla's identifier order: path, then namespace).
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn get(&self, id: &str) -> Option<&Entry> {
        self.index.get(id).and_then(|&i| self.entries.get(i))
    }

    /// Protocol id of `id`.
    pub fn id_of(&self, id: &str) -> Option<usize> {
        self.index.get(id).copied()
    }
}

/// Registry name → tag id → resolved entry ids.
pub type Tags = BTreeMap<String, BTreeMap<String, Vec<String>>>;

/// Everything loaded from a set of data packs.
#[derive(Debug)]
pub struct LoadedPacks {
    /// Loaded once at start; `/reload` keeps them, like Vanilla.
    registries: Arc<Vec<DynamicRegistry>>,
    /// Registry name → tag id → resolved entry ids; shared with the game's copy
    /// ([`LoadedPacks::all_tags`]).
    tags: Arc<Tags>,
    /// Problems that Vanilla logs and skips (for example tags with missing references).
    pub warnings: Vec<String>,
    /// The pack directories in load order (each contains `data/`), for resources that are read
    /// on demand instead of at load time, such as structure templates.
    roots: Vec<PathBuf>,
    /// The packs in load order.
    packs: Vec<OpenedPack>,
}

impl LoadedPacks {
    /// The dynamic registry `name` (e.g. `minecraft:worldgen/biome`).
    pub fn registry(&self, name: &str) -> Option<&DynamicRegistry> {
        self.registries.iter().find(|r| r.name == name)
    }

    /// All loaded dynamic registries, in Vanilla's load order.
    pub fn registries(&self) -> &[DynamicRegistry] {
        self.registries.as_slice()
    }

    /// Tags of a registry: tag id → resolved entry ids.
    pub fn tags(&self, registry: &str) -> Option<&BTreeMap<String, Vec<String>>> {
        self.tags.get(registry)
    }

    /// The pack directories in load order (later packs override earlier ones). Resources that
    /// are not loaded up front (structure templates `data/<ns>/structure/**.nbt`) are looked up
    /// here, last pack first, like Vanilla's resource manager.
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// The packs in load order.
    pub fn packs(&self) -> &[OpenedPack] {
        &self.packs
    }

    /// The known packs among the loaded packs, in load order (`select_known_packs`).
    pub fn known_packs(&self) -> Vec<&str> {
        let mut out: Vec<&str> = Vec::new();
        for id in self.packs.iter().filter_map(|p| p.known_pack.as_deref()) {
            if !out.contains(&id) {
                out.push(id);
            }
        }
        out
    }

    /// The tags of `packs` for the registries loaded here (`/reload`: Vanilla's
    /// `TagLoader.loadTagsForExistingRegistries`; the dynamic registries stay as they are).
    pub fn reload(&self, packs: &[OpenedPack]) -> Result<LoadedPacks, Error> {
        with_tags(Arc::clone(&self.registries), packs)
    }

    /// The tags of all registries that have tags, shared (not copied).
    pub fn all_tags(&self) -> Arc<Tags> {
        Arc::clone(&self.tags)
    }

    /// All registries that have tags.
    pub fn tagged_registries(&self) -> impl Iterator<Item = &str> {
        self.tags.keys().map(String::as_str)
    }

    /// Protocol ids of the entries of a tag, for the client's tag packets.
    pub fn tag_ids(&self, registry: &str, tag: &str) -> Result<Vec<u32>, Error> {
        let entries = self
            .tags
            .get(registry)
            .and_then(|t| t.get(tag))
            .ok_or_else(|| Error::Unknown(format!("unknown tag #{tag} of {registry}")))?;
        entries
            .iter()
            .map(|e| {
                self.entry_id(registry, e)
                    .and_then(|i| u32::try_from(i).ok())
                    .ok_or_else(|| Error::Unknown(format!("{registry}: unknown entry {e}")))
            })
            .collect()
    }

    fn entry_id(&self, registry: &str, entry: &str) -> Option<usize> {
        match Registry::by_name(registry) {
            Some(r) => r.id(entry).map(usize::from),
            None => self.registry(registry)?.id_of(entry),
        }
    }
}

/// Loads the dynamic registries of a world and the tags of all registries from `packs`, each a
/// directory that contains `data/`. Later packs override earlier ones, as in Vanilla. The first
/// pack is taken as the Vanilla pack (known pack `minecraft:core`).
pub fn load(packs: &[&Path]) -> Result<LoadedPacks, Error> {
    let opened: Vec<OpenedPack> = packs
        .iter()
        .enumerate()
        .map(|(i, p)| OpenedPack {
            layers: vec![p.to_path_buf()],
            known_pack: (i == 0).then(|| "core".to_owned()),
        })
        .collect();
    load_opened(&opened)
}

/// Loads the dynamic registries of a world and the tags of all registries from opened packs in
/// load order.
pub fn load_opened(packs: &[OpenedPack]) -> Result<LoadedPacks, Error> {
    let names: Vec<&'static str> = WORLD.iter().chain(DIMENSION.iter()).copied().collect();
    // Thousands of small files: the registries are read on all cores (#325).
    let registries = par_map(&names, |&name| load_registry(packs, name))
        .into_iter()
        .collect::<Result<Vec<_>, Error>>()?;
    with_tags(Arc::new(registries), packs)
}

/// The registry `name` from the files of `packs` (later packs override earlier ones).
fn load_registry(packs: &[OpenedPack], name: &'static str) -> Result<DynamicRegistry, Error> {
    let mut files: BTreeMap<String, (PathBuf, bool)> = BTreeMap::new();
    let dir = elements_dir(name);
    for pack in packs {
        if let Some(filter) = pack_filter(pack) {
            filter.retain(&mut files, &dir, ".json");
        }
        let mut found = BTreeMap::new();
        for layer in &pack.layers {
            list_entries(layer, &dir, &mut found)?;
        }
        let known = pack.known_pack.is_some();
        files.extend(found.into_iter().map(|(id, path)| (id, (path, known))));
    }
    let mut files: Vec<(String, (PathBuf, bool))> = files.into_iter().collect();
    files.sort_by(|a, b| identifier_cmp(&a.0, &b.0));
    let mut entries = Vec::with_capacity(files.len());
    let mut index = HashMap::with_capacity(files.len());
    for (id, (path, known)) in files {
        let text = std::fs::read_to_string(&path).map_err(io_err(&path))?;
        // Kept without the files' indentation (about 40 % of their size, #403); a broken file
        // reports the position in its original text.
        let json = match RawValue::from_string(compact_json(&text)) {
            Ok(json) => json,
            Err(_) => RawValue::from_string(text).map_err(|e| Error::Json(path.clone(), e))?,
        };
        index.insert(id.clone(), entries.len());
        entries.push(Entry { id, json, known });
    }
    Ok(DynamicRegistry {
        name,
        entries,
        index,
    })
}

/// `text` without the whitespace next to a structural character or string quote. Two other
/// tokens never merge, so the text parses (or fails) exactly as before, to the same value.
fn compact_json(text: &str) -> String {
    let bytes = text.as_bytes();
    let structural = |b: u8| matches!(b, b'{' | b'}' | b'[' | b']' | b',' | b':' | b'"');
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        match b {
            b'"' => {
                // Copies the string with its escapes unchanged.
                let start = i;
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
                i = (i + 1).min(bytes.len());
                out.extend_from_slice(&bytes[start..i]);
            }
            b' ' | b'\t' | b'\n' | b'\r' => {
                let start = i;
                while i < bytes.len() && matches!(bytes[i], b' ' | b'\t' | b'\n' | b'\r') {
                    i += 1;
                }
                let before = out.last().copied();
                let after = bytes.get(i).copied();
                if !(before.is_none_or(structural) || after.is_none_or(structural)) {
                    out.extend_from_slice(&bytes[start..i]);
                }
            }
            _ => {
                out.push(b);
                i += 1;
            }
        }
    }
    // Only ASCII whitespace outside strings was removed.
    String::from_utf8(out).unwrap_or_else(|_| text.to_owned())
}

/// `f` of every item, in their order, run on up to one thread per core (inline on one core).
fn par_map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
    let threads = std::thread::available_parallelism()
        .map_or(1, std::num::NonZeroUsize::get)
        .min(items.len())
        .min(16);
    if threads <= 1 {
        return items.iter().map(f).collect();
    }
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<R>>> = Mutex::new(items.iter().map(|_| None).collect());
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, AtomicOrdering::Relaxed);
                    let Some(item) = items.get(i) else { break };
                    let result = f(item);
                    results
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)[i] = Some(result);
                }
            });
        }
    });
    results
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .into_iter()
        .map(|r| r.expect("every item was mapped"))
        .collect()
}

/// `registries` with the tags of all registries from `packs`.
fn with_tags(
    registries: Arc<Vec<DynamicRegistry>>,
    packs: &[OpenedPack],
) -> Result<LoadedPacks, Error> {
    let mut all_tags = Tags::new();
    let mut loaded = LoadedPacks {
        registries,
        tags: Arc::default(),
        warnings: Vec::new(),
        roots: packs
            .iter()
            .flat_map(|p| p.layers.iter().cloned())
            .collect(),
        packs: packs.to_vec(),
    };
    let tagged: Vec<&'static str> = vanillite_data::registry::ALL
        .iter()
        .map(|r| r.name)
        .chain(WORLD.iter().copied())
        .collect();
    let read = par_map(&tagged, |&registry| {
        let mut warnings = Vec::new();
        read_tags(packs, registry, &mut warnings).map(|raw| (raw, warnings))
    });
    for (registry, read) in tagged.into_iter().zip(read) {
        let (raw, warnings) = read?;
        loaded.warnings.extend(warnings);
        if raw.is_empty() {
            continue;
        }
        let resolved = resolve_tags(&raw, |e| loaded.entry_id(registry, e).is_some());
        let mut tags = BTreeMap::new();
        for (tag, result) in resolved {
            match result {
                Ok(entries) => {
                    tags.insert(tag, entries);
                }
                Err(missing) => loaded.warnings.push(format!(
                    "couldn't load tag {tag} of {registry}: missing references {missing:?}"
                )),
            }
        }
        all_tags.insert(registry.to_owned(), tags);
    }
    loaded.tags = Arc::new(all_tags);
    Ok(loaded)
}

/// The `pack.mcmeta` filter of a pack (in its own directory, not in an overlay).
fn pack_filter(pack: &OpenedPack) -> Option<crate::filter::PackFilter> {
    crate::filter::PackFilter::of(pack.layers.first()?)
}

/// The tags of a registry whose entries are loaded elsewhere (the reloadable `loot_table`,
/// `predicate` and `item_modifier`), from the pack directories `roots` in load order:
/// tag id → entry ids. `exists` tells which entries exist; a tag with missing required
/// references is left out, with a warning in the second list.
pub fn load_tags_of(
    roots: &[PathBuf],
    registry: &str,
    exists: impl Fn(&str) -> bool,
) -> (BTreeMap<String, Vec<String>>, Vec<String>) {
    let packs: Vec<OpenedPack> = roots
        .iter()
        .map(|r| OpenedPack {
            layers: vec![r.clone()],
            known_pack: None,
        })
        .collect();
    let mut warnings = Vec::new();
    let raw = match read_tags(&packs, registry, &mut warnings) {
        Ok(raw) => raw,
        Err(e) => {
            warnings.push(format!("couldn't read the tags of {registry}: {e}"));
            return (BTreeMap::new(), warnings);
        }
    };
    let mut tags = BTreeMap::new();
    for (tag, result) in resolve_tags(&raw, exists) {
        match result {
            Ok(entries) => {
                tags.insert(tag, entries);
            }
            Err(missing) => warnings.push(format!(
                "couldn't load tag {tag} of {registry}: missing references {missing:?}"
            )),
        }
    }
    (tags, warnings)
}

/// Vanilla's `Identifier` order: path first, then namespace.
fn identifier_cmp(a: &str, b: &str) -> Ordering {
    let split = |s: &str| -> (String, String) {
        match s.split_once(':') {
            Some((ns, path)) => (path.to_owned(), ns.to_owned()),
            None => (s.to_owned(), "minecraft".to_owned()),
        }
    };
    split(a).cmp(&split(b))
}

/// `minecraft:worldgen/biome` → `worldgen/biome`; other namespaces keep theirs as a prefix.
fn elements_dir(registry: &str) -> String {
    match registry.split_once(':') {
        Some(("minecraft", path)) => path.to_owned(),
        Some((ns, path)) => format!("{ns}/{path}"),
        None => registry.to_owned(),
    }
}

fn normalize_id(id: &str) -> String {
    if id.contains(':') {
        id.to_owned()
    } else {
        format!("minecraft:{id}")
    }
}

/// Collects `data/<ns>/<dir>/**/*.json` of a pack as `ns:relative/path` → file.
fn list_entries(pack: &Path, dir: &str, out: &mut BTreeMap<String, PathBuf>) -> Result<(), Error> {
    let data = pack.join("data");
    let Ok(namespaces) = std::fs::read_dir(&data) else {
        return Ok(());
    };
    for ns in namespaces {
        let ns = ns.map_err(io_err(&data))?;
        let Some(ns_name) = ns.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let base = ns.path().join(dir);
        if base.is_dir() {
            walk(&base, &base, &ns_name, out)?;
        }
    }
    Ok(())
}

fn walk(
    base: &Path,
    dir: &Path,
    ns: &str,
    out: &mut BTreeMap<String, PathBuf>,
) -> Result<(), Error> {
    for entry in std::fs::read_dir(dir).map_err(io_err(dir))? {
        let path = entry.map_err(io_err(dir))?.path();
        if path.is_dir() {
            walk(base, &path, ns, out)?;
        } else if path.extension().is_some_and(|e| e == "json") {
            let Ok(rel) = path
                .with_extension("")
                .strip_prefix(base)
                .map(Path::to_path_buf)
            else {
                continue;
            };
            let parts: Vec<&str> = rel.iter().filter_map(|p| p.to_str()).collect();
            out.insert(format!("{ns}:{}", parts.join("/")), path);
        }
    }
    Ok(())
}

/// A tag value: an entry or `#tag`, and whether it must exist.
type TagValue = (String, bool);

/// Tag files of all packs merged in pack order (`replace` drops earlier values); within a pack
/// the top overlay's file wins. Unreadable files are skipped with a warning (`TagLoader.load`).
fn read_tags(
    packs: &[OpenedPack],
    registry: &str,
    warnings: &mut Vec<String>,
) -> Result<BTreeMap<String, Vec<TagValue>>, Error> {
    let dir = format!("tags/{}", elements_dir(registry));
    let mut tags: BTreeMap<String, Vec<TagValue>> = BTreeMap::new();
    for pack in packs {
        // The tag files of lower packs the filter hides do not add their values.
        if let Some(filter) = pack_filter(pack) {
            filter.retain(&mut tags, &dir, ".json");
        }
        let mut files = BTreeMap::new();
        for layer in &pack.layers {
            list_entries(layer, &dir, &mut files)?;
        }
        for (tag, path) in files {
            let json = std::fs::read_to_string(&path)
                .map_err(|e| e.to_string())
                .and_then(|t| serde_json::from_str::<Value>(&t).map_err(|e| e.to_string()));
            let json = match json {
                Ok(json) => json,
                Err(e) => {
                    warnings.push(format!(
                        "couldn't read tag list {tag} from {}: {e}",
                        path.display()
                    ));
                    continue;
                }
            };
            let values = tags.entry(tag).or_default();
            if json["replace"].as_bool() == Some(true) {
                values.clear();
            }
            for v in json["values"].as_array().into_iter().flatten() {
                let (id, required) = match v {
                    Value::String(s) => (s.as_str(), true),
                    other => (
                        other["id"].as_str().unwrap_or_default(),
                        other["required"].as_bool().unwrap_or(true),
                    ),
                };
                let id = match id.strip_prefix('#') {
                    Some(t) => format!("#{}", normalize_id(t)),
                    None => normalize_id(id),
                };
                values.push((id, required));
            }
        }
    }
    Ok(tags)
}

/// Resolves nested tags. A tag with missing required references (or a cycle) fails with the
/// list of what is missing, like Vanilla's tag loader.
fn resolve_tags(
    raw: &BTreeMap<String, Vec<TagValue>>,
    exists: impl Fn(&str) -> bool,
) -> BTreeMap<String, Result<Vec<String>, Vec<String>>> {
    fn visit(
        tag: &str,
        raw: &BTreeMap<String, Vec<TagValue>>,
        exists: &dyn Fn(&str) -> bool,
        done: &mut BTreeMap<String, Result<Vec<String>, Vec<String>>>,
        stack: &mut Vec<String>,
    ) {
        if done.contains_key(tag) {
            return;
        }
        if stack.iter().any(|t| t == tag) {
            done.insert(tag.to_owned(), Err(vec![format!("#{tag} (cycle)")]));
            return;
        }
        stack.push(tag.to_owned());
        let mut entries: Vec<String> = Vec::new();
        let mut missing = Vec::new();
        for (value, required) in raw.get(tag).into_iter().flatten() {
            if let Some(inner) = value.strip_prefix('#') {
                if raw.contains_key(inner) {
                    visit(inner, raw, exists, done, stack);
                }
                match done.get(inner) {
                    Some(Ok(list)) => {
                        for e in list {
                            if !entries.contains(e) {
                                entries.push(e.clone());
                            }
                        }
                    }
                    _ if *required => missing.push(value.clone()),
                    _ => {}
                }
            } else if exists(value) {
                if !entries.contains(value) {
                    entries.push(value.clone());
                }
            } else if *required {
                missing.push(value.clone());
            }
        }
        stack.pop();
        let result = if missing.is_empty() {
            Ok(entries)
        } else {
            Err(missing)
        };
        done.entry(tag.to_owned()).or_insert(result);
    }

    let mut done = BTreeMap::new();
    for tag in raw.keys() {
        visit(tag, raw, &exists, &mut done, &mut Vec::new());
    }
    done
}
