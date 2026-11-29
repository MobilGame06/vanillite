//! The `filter` section of `pack.mcmeta` (`ResourceFilterSection`): a pack hides the
//! resources of the packs below it whose namespace and path match its block list
//! (`MultiPackResourceManager`, `FallbackResourceManager.push(pack, filter)`).
//!
//! Loaders go through the packs in load order and, before they add the files of a pack, drop
//! what they collected from the packs below that its filter hides ([`PackFilter::retain`]).
//! The patterns are Java regular expressions tested with `find` (`Pattern.asPredicate`); the
//! Rust `regex` syntax covers the common ones (no look-around or back-references).

use std::collections::BTreeMap;
use std::path::Path;

/// One entry of the block list (`IdentifierPattern`): a namespace and a path pattern, each
/// matching anything when absent.
#[derive(Debug, Clone)]
struct Pattern {
    namespace: Option<regex::Regex>,
    path: Option<regex::Regex>,
}

/// The block list of a pack.
#[derive(Debug, Clone)]
pub struct PackFilter {
    block: Vec<Pattern>,
}

impl PackFilter {
    /// The filter of the pack in `dir` (its `pack.mcmeta`), if it has one. A section that
    /// does not parse is logged and ignored (`getPackFilterSection`).
    pub fn of(dir: &Path) -> Option<PackFilter> {
        let path = dir.join("pack.mcmeta");
        let text = std::fs::read_to_string(&path).ok()?;
        let json: serde_json::Value = serde_json::from_str(&text).ok()?;
        let section = json.get("filter")?;
        match Self::parse(section) {
            Ok(filter) => Some(filter),
            Err(e) => {
                log::error!(
                    "Failed to get filter section from pack {}: {e}",
                    dir.display()
                );
                None
            }
        }
    }

    /// `ResourceFilterSection.CODEC`: `{"block": [{"namespace": regex, "path": regex}]}`.
    pub fn parse(section: &serde_json::Value) -> Result<PackFilter, String> {
        let list = section
            .get("block")
            .and_then(serde_json::Value::as_array)
            .ok_or("missing `block` list")?;
        let pattern = |e: &serde_json::Value, key: &str| -> Result<Option<regex::Regex>, String> {
            e.get(key)
                .map(|v| {
                    let text = v
                        .as_str()
                        .ok_or_else(|| format!("`{key}` is not a string"))?;
                    regex::Regex::new(text).map_err(|e| format!("bad pattern {text}: {e}"))
                })
                .transpose()
        };
        let block = list
            .iter()
            .map(|e| {
                Ok(Pattern {
                    namespace: pattern(e, "namespace")?,
                    path: pattern(e, "path")?,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        Ok(PackFilter { block })
    }

    /// `isNamespaceFiltered`.
    fn namespace_filtered(&self, namespace: &str) -> bool {
        self.block
            .iter()
            .any(|p| p.namespace.as_ref().is_none_or(|r| r.is_match(namespace)))
    }

    /// `isPathFiltered`.
    fn path_filtered(&self, path: &str) -> bool {
        self.block
            .iter()
            .any(|p| p.path.as_ref().is_none_or(|r| r.is_match(path)))
    }

    /// Whether the resource `namespace:path` (e.g. `minecraft` and
    /// `loot_table/blocks/stone.json`) of a lower pack is hidden.
    pub fn hides(&self, namespace: &str, path: &str) -> bool {
        self.namespace_filtered(namespace) && self.path_filtered(path)
    }

    /// Drops the hidden entries of files collected from lower packs, keyed `ns:relative`
    /// below the directory `dir` (e.g. `loot_table`) with the extension `ext` (`.json`).
    pub fn retain<V>(&self, files: &mut BTreeMap<String, V>, dir: &str, ext: &str) {
        files.retain(|id, _| {
            let (ns, rel) = id.split_once(':').unwrap_or(("minecraft", id));
            !self.hides(ns, &format!("{dir}/{rel}{ext}"))
        });
    }
}
