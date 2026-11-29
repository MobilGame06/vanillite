//! [`Ctx`] functions added with ABI 1.27: plugin NPCs (mobs and player NPCs a plugin
//! controls), straight movement and melee attacks of mobs.

use soulshale_abi as abi;

use super::Ctx;
use crate::types::{Error, Uuid, Vec3, World};

/// An NPC to spawn ([`Ctx::spawn_npc`]). Since ABI 1.27.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Npc {
    /// `minecraft:player` for a player NPC, else a living entity's type.
    pub kind: String,
    /// Where it spawns.
    pub pos: Vec3,
    /// Yaw (also of head and body) and pitch in degrees.
    pub yaw: f32,
    pub pitch: f32,
    /// Its UUID; `None` for a random one.
    pub uuid: Option<Uuid>,
    /// A player NPC's profile name (1 to 16 characters).
    pub name: String,
    /// A player NPC's profile properties as JSON (`[{"name", "value", "signature"}]`).
    pub properties: String,
    /// Whether a player NPC is in the tab list.
    pub listed: bool,
    /// Whether the NPC's Vanilla AI runs (goals, target selection).
    pub ai: bool,
}

impl Ctx<'_> {
    /// Spawns an NPC in the owned world: a mob, or a player NPC that clients see as a player.
    /// It is never saved and never despawns; [`Ctx::navigate`], [`Ctx::move_to`], the entity
    /// properties ([`abi::entity_prop::YAW`], [`abi::entity_prop::NPC_AI`], ...) and
    /// [`Ctx::attack`] control it. Since ABI 1.27.
    pub fn spawn_npc(&mut self, world: World, npc: &Npc) -> Result<Uuid, Error> {
        let flags = if npc.listed { abi::npc_flag::LISTED } else { 0 }
            | if npc.ai { abi::npc_flag::AI } else { 0 };
        let spec = abi::NpcSpec {
            size: abi::size_of::<abi::NpcSpec>(),
            entity_type: abi::Str::new(&npc.kind),
            pos: npc.pos.to_abi(),
            yaw: npc.yaw,
            pitch: npc.pitch,
            uuid: npc.uuid.map_or(abi::Uuid::NIL, Uuid::to_abi),
            name: abi::Str::new(&npc.name),
            properties: abi::Str::new(&npc.properties),
            flags,
        };
        let mut out = abi::Uuid::NIL;
        // SAFETY: valid host function, context of this call, record and output.
        Error::check(unsafe { (self.api().npc_spawn)(self.raw, world.0, &spec, &mut out) })?;
        Ok(Uuid::from_abi(out))
    }

    /// Changes a player NPC's profile (name, properties as JSON); its viewers see it again.
    /// Since ABI 1.27.
    pub fn set_npc_profile(
        &mut self,
        world: World,
        npc: Uuid,
        name: &str,
        properties: &str,
    ) -> Result<(), Error> {
        // SAFETY: valid host function, context of this call and strings.
        Error::check(unsafe {
            (self.api().npc_set_profile)(
                self.raw,
                world.0,
                npc.to_abi(),
                abi::Str::new(name),
                abi::Str::new(properties),
            )
        })
    }

    /// Lets a mob walk straight towards a point for its next AI tick (speed modifier 1
    /// normal), without pathfinding. Since ABI 1.27.
    pub fn move_to(&mut self, world: World, mob: Uuid, to: Vec3, speed: f64) -> Result<(), Error> {
        // SAFETY: valid host function and context of this call.
        Error::check(unsafe {
            (self.api().mob_move_to)(self.raw, world.0, mob.to_abi(), to.to_abi(), speed)
        })
    }

    /// A mob's melee attack on an entity, with the swing of its arm; whether it hit. Since
    /// ABI 1.27.
    pub fn attack(&mut self, world: World, mob: Uuid, target: Uuid) -> Result<bool, Error> {
        let mut hit = 0u32;
        // SAFETY: valid host function, context of this call and output.
        Error::check(unsafe {
            (self.api().entity_attack)(self.raw, world.0, mob.to_abi(), target.to_abi(), &mut hit)
        })?;
        Ok(hit != 0)
    }
}
