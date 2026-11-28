//! The entity type tags that ticking code tests, compiled from the data packs into one bit set
//! per entity type (rebuilt with the game data on `/reload`). Without data packs [`has`] gives
//! `None` and the callers use their built-in lists of Vanilla's tags.

use std::collections::HashMap;

use vanillite_data::entity::EntityTypeId;

/// The tag bits.
pub mod bit {
    pub const CAN_BREATHE_UNDER_WATER: u32 = 1;
    pub const FALL_DAMAGE_IMMUNE: u32 = 1 << 1;
    pub const BURN_IN_DAYLIGHT: u32 = 1 << 2;
    pub const FREEZE_IMMUNE_ENTITY_TYPES: u32 = 1 << 3;
    pub const FREEZE_HURTS_EXTRA_TYPES: u32 = 1 << 4;
    pub const CAN_FLOAT_WHILE_RIDDEN: u32 = 1 << 5;
    pub const POWDER_SNOW_WALKABLE_MOBS: u32 = 1 << 6;
    pub const NON_CONTROLLING_RIDER: u32 = 1 << 7;
    pub const WITHER_FRIENDS: u32 = 1 << 8;
    pub const NOT_SCARY_FOR_PUFFERFISH: u32 = 1 << 9;
    pub const RAIDERS: u32 = 1 << 10;
    pub const CANDIDATE_FOR_IRON_GOLEM_GIFT: u32 = 1 << 12;
    pub const ACCEPTS_IRON_GOLEM_GIFT: u32 = 1 << 13;
    pub const ILLAGER_FRIENDS: u32 = 1 << 14;
}

/// The tags of the bits.
const NAMES: &[(&str, u32)] = &[
    (
        "minecraft:can_breathe_under_water",
        bit::CAN_BREATHE_UNDER_WATER,
    ),
    ("minecraft:fall_damage_immune", bit::FALL_DAMAGE_IMMUNE),
    ("minecraft:burn_in_daylight", bit::BURN_IN_DAYLIGHT),
    (
        "minecraft:freeze_immune_entity_types",
        bit::FREEZE_IMMUNE_ENTITY_TYPES,
    ),
    (
        "minecraft:freeze_hurts_extra_types",
        bit::FREEZE_HURTS_EXTRA_TYPES,
    ),
    (
        "minecraft:can_float_while_ridden",
        bit::CAN_FLOAT_WHILE_RIDDEN,
    ),
    (
        "minecraft:powder_snow_walkable_mobs",
        bit::POWDER_SNOW_WALKABLE_MOBS,
    ),
    (
        "minecraft:non_controlling_rider",
        bit::NON_CONTROLLING_RIDER,
    ),
    ("minecraft:wither_friends", bit::WITHER_FRIENDS),
    (
        "minecraft:not_scary_for_pufferfish",
        bit::NOT_SCARY_FOR_PUFFERFISH,
    ),
    ("minecraft:raiders", bit::RAIDERS),
    (
        "minecraft:candidate_for_iron_golem_gift",
        bit::CANDIDATE_FOR_IRON_GOLEM_GIFT,
    ),
    (
        "minecraft:accepts_iron_golem_gift",
        bit::ACCEPTS_IRON_GOLEM_GIFT,
    ),
    ("minecraft:illager_friends", bit::ILLAGER_FRIENDS),
];

/// The tag bits of every entity type, by entity type id (empty without data packs).
#[derive(Clone, Debug, Default)]
pub struct EntityTagBits(Box<[u32]>);

impl EntityTagBits {
    /// Compiles the `minecraft:entity_type` tags (tag id → entity type ids).
    pub fn from_tags(tags: Option<&HashMap<String, Vec<u32>>>) -> EntityTagBits {
        let Some(tags) = tags.filter(|t| !t.is_empty()) else {
            return EntityTagBits::default();
        };
        let mut bits = vec![0u32; vanillite_data::registry::ENTITY_TYPE.len()];
        for &(name, b) in NAMES {
            for &id in tags.get(name).into_iter().flatten() {
                if let Some(v) = usize::try_from(id).ok().and_then(|i| bits.get_mut(i)) {
                    *v |= b;
                }
            }
        }
        EntityTagBits(bits.into_boxed_slice())
    }

    /// Whether `kind` has tag `bit`; `None` without data.
    #[inline]
    pub fn has(&self, kind: EntityTypeId, bit: u32) -> Option<bool> {
        if self.0.is_empty() {
            return None;
        }
        Some(
            self.0
                .get(usize::from(kind.0))
                .is_some_and(|v| v & bit != 0),
        )
    }
}

/// Whether entity type `kind` is in tag `bit` of the installed data; `None` without data packs.
#[inline]
pub fn has(kind: EntityTypeId, bit: u32) -> Option<bool> {
    crate::player::play::with_game_data(|d| d?.entity_tag_bits.has(kind, bit))
}

/// Whether item `item` is in item tag `tag` of the installed data; `None` without data packs.
pub fn item_in_tag(item: u16, tag: &str) -> Option<bool> {
    crate::player::play::with_game_data(|d| {
        let d = d.filter(|d| !d.item_tags.is_empty())?;
        Some(d.item_in_tag(item, tag))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use vanillite_data::entity::ids;

    #[test]
    fn data_pack_tags_compile_to_bits() {
        assert_eq!(
            EntityTagBits::default().has(ids::COW, bit::BURN_IN_DAYLIGHT),
            None
        );
        let tags = HashMap::from([(
            "minecraft:burn_in_daylight".to_owned(),
            vec![u32::from(ids::COW.0)],
        )]);
        let bits = EntityTagBits::from_tags(Some(&tags));
        assert_eq!(bits.has(ids::COW, bit::BURN_IN_DAYLIGHT), Some(true));
        assert_eq!(bits.has(ids::ZOMBIE, bit::BURN_IN_DAYLIGHT), Some(false));
        assert_eq!(bits.has(ids::COW, bit::FALL_DAMAGE_IMMUNE), Some(false));
    }
}
