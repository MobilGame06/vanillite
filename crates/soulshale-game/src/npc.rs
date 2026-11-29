//! Plugin NPCs (`npc_spawn`): mobs a plugin controls, and player NPCs, which are mannequins
//! that clients see as players (a tab list entry with the NPC's game profile, then the player
//! entity) and which have no connection.
//!
//! An NPC is never saved with its chunk (the plugin spawns it again) and never despawns. Its
//! Vanilla goals, target selection and kind-specific AI run only with [`Npc::ai`]; its
//! navigation, move, look and jump controls always run, so the plugin moves it with Soulshale's
//! pathfinding and physics. Worlds without NPCs keep an empty map and pay nothing.

use soulshale_protocol::packets::play::clientbound::{
    PlayerInfoEntry, PlayerInfoUpdate, info_action,
};
use soulshale_protocol::types::{GameProfile as WireProfile, Property, Uuid};
use soulshale_world::entity::EntityId;

use crate::entities::Entities;
use crate::player::GameProfile;

/// The NPC state of an entity ([`Entities::npc`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Npc {
    /// Whether its Vanilla goals, target selection and kind-specific AI run.
    pub ai: bool,
    /// A player NPC: its game profile and tab list entry.
    pub player: Option<Box<NpcPlayer>>,
}

/// What clients see of a player NPC besides its entity.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NpcPlayer {
    /// Name (at most 16 characters) and properties (`textures`: the skin).
    pub profile: GameProfile,
    /// Whether the tab list shows it.
    pub listed: bool,
}

impl Entities {
    /// The NPC state of an entity; `None` for every entity that is no NPC.
    #[inline]
    pub fn npc(&self, id: EntityId) -> Option<&Npc> {
        if self.npcs.is_empty() {
            return None;
        }
        self.npcs.get(&id)
    }

    /// The NPC state of an entity, mutably.
    pub fn npc_mut(&mut self, id: EntityId) -> Option<&mut Npc> {
        if self.npcs.is_empty() {
            return None;
        }
        self.npcs.get_mut(&id)
    }

    /// Whether an NPC's Vanilla AI is off (its goals and target selection do not run).
    #[inline]
    pub fn npc_without_ai(&self, id: EntityId) -> bool {
        self.npc(id).is_some_and(|n| !n.ai)
    }

    /// The player NPC data of an entity that clients see as a player.
    pub fn npc_player(&self, id: EntityId) -> Option<&NpcPlayer> {
        self.npc(id)?.player.as_deref()
    }

    /// Whether player NPCs were removed since [`Entities::take_npcs_gone`].
    #[inline]
    pub fn has_npcs_gone(&self) -> bool {
        !self.npcs_gone.is_empty()
    }

    /// The UUIDs of the player NPCs removed since the last call: clients drop their tab list
    /// entries ([`player_info_remove`](crate::player::join::player_info_remove)).
    pub fn take_npcs_gone(&mut self) -> Vec<u128> {
        std::mem::take(&mut self.npcs_gone)
    }
}

/// The `player_info_update` that adds a player NPC to its viewers' player infos (before the
/// player entity, which clients only create for a known profile).
pub fn info_update(uuid: u128, npc: &NpcPlayer) -> PlayerInfoUpdate {
    PlayerInfoUpdate {
        actions: info_action::ADD_PLAYER | info_action::UPDATE_LISTED,
        entries: vec![PlayerInfoEntry {
            id: Uuid(uuid),
            profile: Some(WireProfile {
                id: Uuid(uuid),
                name: npc.profile.name.clone(),
                properties: npc
                    .profile
                    .properties
                    .iter()
                    .map(|p| Property {
                        name: p.name.clone(),
                        value: p.value.clone(),
                        signature: p.signature.clone(),
                    })
                    .collect(),
            }),
            listed: npc.listed,
            ..PlayerInfoEntry::default()
        }],
    }
}
