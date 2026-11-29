//! The `minecraft:block_transformer` registry (`BlockTransformer`): what a tool with a
//! `block_transformer` component (axes, shovels, hoes) turns a clicked block into, read from
//! the data packs.

use std::collections::HashMap;

use serde_json::Value;
use soulshale_base::Direction;

use crate::enchant::world::StateProvider;

/// `SoundEvents.EMPTY`, the sound of a transform without one.
const EMPTY_SOUND: &str = "minecraft:intentionally_empty";

/// One `BlockTransformData`.
#[derive(Clone, Debug, PartialEq)]
pub struct TransformData {
    pub provider: StateProvider,
    pub sound: String,
    /// `TransformParticle`'s level event (0: none).
    pub particle: i32,
    pub disallowed_faces: Vec<Direction>,
    pub loot: Option<String>,
    /// `DropStrategy.CLICKED_FACE` (else `FROM_MIDDLE`).
    pub drop_from_face: bool,
    pub update_from_neighbors: bool,
    /// `TransformType.COPPER_CHEST` (else `SINGLE_BLOCK`).
    pub copper_chest: bool,
    pub consume_on_use: bool,
    pub item_damage_per_use: i32,
}

/// The parsed registry in registry id order: each transformer's id and its transforms (an
/// invalid entry has none).
#[derive(Clone, Debug, Default)]
pub struct BlockTransformers {
    pub entries: Vec<(String, Vec<TransformData>)>,
    by_name: HashMap<String, usize>,
}

fn direction(name: &str) -> Option<Direction> {
    Some(match name {
        "down" => Direction::Down,
        "up" => Direction::Up,
        "north" => Direction::North,
        "south" => Direction::South,
        "west" => Direction::West,
        "east" => Direction::East,
        _ => return None,
    })
}

/// Replaces the `Holder<BlockStateProvider>` references (strings where a provider stands) by
/// the entries of `minecraft:worldgen/block_state_provider`.
fn inline_providers(v: &mut Value, resolve: &dyn Fn(&str) -> Option<Value>, depth: u32) {
    if depth > 64 {
        return;
    }
    match v {
        Value::Object(o) => {
            for (k, child) in o.iter_mut() {
                if matches!(k.as_str(), "block_state_provider" | "then" | "fallback")
                    && let Some(id) = child.as_str()
                    && let Some(resolved) = resolve(id)
                {
                    *child = resolved;
                }
                inline_providers(child, resolve, depth + 1);
            }
        }
        Value::Array(a) => {
            for child in a {
                inline_providers(child, resolve, depth + 1);
            }
        }
        _ => {}
    }
}

impl TransformData {
    /// Parses `BlockTransformData.CODEC`; `None` when a required part is missing or invalid.
    pub fn parse(v: &Value) -> Option<TransformData> {
        let o = v.as_object()?;
        let flag = |k: &str, default: bool| o.get(k).map_or(Some(default), Value::as_bool);
        let provider = StateProvider::parse(o.get("block_state_provider")?);
        let sound = match o.get("sound") {
            None => EMPTY_SOUND.to_owned(),
            Some(Value::String(s)) => s.clone(),
            Some(s) => s.get("sound_id")?.as_str()?.to_owned(),
        };
        let particle = match o.get("particle").map(Value::as_str) {
            None => 0,
            Some(Some("none")) => 0,
            Some(Some("scrape")) => 3005,
            Some(Some("wax_on")) => 3003,
            Some(Some("wax_off")) => 3004,
            Some(_) => return None,
        };
        let disallowed_faces = match o.get("disallowed_faces") {
            None => Vec::new(),
            Some(f) => f
                .as_array()?
                .iter()
                .map(|d| direction(d.as_str()?))
                .collect::<Option<Vec<_>>>()?,
        };
        let drop_from_face = match o.get("drop_strategy").map(Value::as_str) {
            None | Some(Some("from_middle")) => false,
            Some(Some("clicked_face")) => true,
            Some(_) => return None,
        };
        let copper_chest = match o.get("transform_type").map(Value::as_str) {
            None | Some(Some("single_block")) => false,
            Some(Some("copper_chest")) => true,
            Some(_) => return None,
        };
        let item_damage_per_use = match o.get("item_damage_per_use") {
            None => 0,
            Some(n) => i32::try_from(n.as_i64()?).ok().filter(|n| *n >= 0)?,
        };
        Some(TransformData {
            provider,
            sound,
            particle,
            disallowed_faces,
            loot: match o.get("loot") {
                None => None,
                Some(l) => Some(l.as_str()?.to_owned()),
            },
            drop_from_face,
            update_from_neighbors: flag("update_from_neighbors", true)?,
            copper_chest,
            consume_on_use: flag("consume_on_use", true)?,
            item_damage_per_use,
        })
    }
}

impl BlockTransformers {
    /// Parses the registry entries (`id`, JSON); `resolve` gives the JSON of a
    /// `minecraft:worldgen/block_state_provider` entry. An invalid entry keeps its id without
    /// transforms, with a warning (Vanilla refuses the data pack).
    pub fn parse<'a>(
        entries: impl IntoIterator<Item = (&'a str, Value)>,
        resolve: &dyn Fn(&str) -> Option<Value>,
    ) -> BlockTransformers {
        let mut out = BlockTransformers::default();
        for (id, mut json) in entries {
            inline_providers(&mut json, resolve, 0);
            let parsed = json
                .as_array()
                .filter(|a| (1..=200).contains(&a.len()))
                .and_then(|a| {
                    a.iter()
                        .map(TransformData::parse)
                        .collect::<Option<Vec<_>>>()
                });
            if parsed.is_none() {
                log::warn!("invalid block transformer {id}");
            }
            out.by_name.insert(id.to_owned(), out.entries.len());
            out.entries
                .push((id.to_owned(), parsed.unwrap_or_default()));
        }
        out
    }

    /// The transforms of a transformer id.
    pub fn get(&self, id: &str) -> Option<&[TransformData]> {
        self.by_name.get(id).and_then(|&i| self.by_id(i))
    }

    /// The transforms of a transformer by registry id.
    pub fn by_id(&self, id: usize) -> Option<&[TransformData]> {
        self.entries.get(id).map(|(_, t)| t.as_slice())
    }

    /// The registry id of a transformer.
    pub fn id_of(&self, name: &str) -> Option<usize> {
        self.by_name.get(name).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_defaults_and_references() {
        let json = serde_json::json!([{
            "block_state_provider": "minecraft:ref",
            "disallowed_faces": ["down"],
            "particle": "wax_on",
            "transform_type": "copper_chest",
            "drop_strategy": "clicked_face",
            "loot": "minecraft:till/rooted_dirt"
        }]);
        let resolve = |id: &str| {
            (id == "minecraft:ref").then(|| {
                serde_json::json!({"type": "minecraft:simple",
                    "state": {"Name": "minecraft:dirt"}})
            })
        };
        let t = BlockTransformers::parse([("minecraft:test", json)], &resolve);
        let d = &t.get("minecraft:test").expect("parsed")[0];
        assert_eq!(d.sound, EMPTY_SOUND);
        assert_eq!(d.particle, 3003);
        assert_eq!(d.disallowed_faces, vec![Direction::Down]);
        assert!(d.copper_chest && d.drop_from_face && d.consume_on_use);
        assert!(d.update_from_neighbors);
        assert_eq!(d.item_damage_per_use, 0);
        assert_eq!(d.loot.as_deref(), Some("minecraft:till/rooted_dirt"));
        let bad = BlockTransformers::parse(
            [("minecraft:bad", serde_json::json!([{"particle": "x"}]))],
            &resolve,
        );
        assert!(
            bad.get("minecraft:bad")
                .is_some_and(<[TransformData]>::is_empty)
        );
        assert_eq!(t.id_of("minecraft:test"), Some(0));
    }
}
