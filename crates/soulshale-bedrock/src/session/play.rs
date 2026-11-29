//! Gameplay translation: block breaking and placing, entities with their data and equipment,
//! health, hunger, experience, effects, death and respawn, dimension and server changes, time,
//! weather, sounds, titles and boss bars.

use std::sync::Arc;

use rustc_hash::FxHashMap;
use soulshale_protocol::codec::{Decode, Reader as JReader};
use soulshale_protocol::item::ItemStack;
use soulshale_protocol::packets::play::clientbound::{self as pcb, GameMode};
use soulshale_protocol::packets::play::serverbound::{self as psb, DigAction, Hand};
use soulshale_protocol::types::BlockPos;

use super::{EYE, Entity, Kind, Session, f3, rid, uid};
use crate::data::{Blocks, WATERLOGGED};
use crate::entity::{self, shared};
use crate::num::{angle_deg, f32_of};
use crate::packets::{
    self as bp, Transaction, action, actor_event, id, level_event, meta, move_mode,
};

/// Runtime ids of boss bar actors start here (far above Java entity ids).
const BOSS_BASE: i64 = 0x7f00_0000;

fn java_pos(p: [i32; 3]) -> BlockPos {
    BlockPos {
        x: p[0],
        y: p[1],
        z: p[2],
    }
}

fn block_center(p: BlockPos) -> [f32; 3] {
    [p.x, p.y, p.z].map(|v| f32_of(f64::from(v) + 0.5))
}

/// Bedrock runtime id of a Java block state (without the water layer).
fn bedrock_block(blocks: &Blocks, state: i32) -> u32 {
    let e = blocks.entry(u32::try_from(state).unwrap_or(0));
    u32::from(e & !WATERLOGGED)
}

/// Blocks from the player at which a waypoint known only by its direction is placed.
const WAYPOINT_FAR: f64 = 1000.0;

impl Session {
    /// Bedrock runtime id of a Java entity id (the own player keeps the id of its first join).
    pub(super) fn actor(&self, java: i32) -> u64 {
        match &self.world {
            Some(w) if java == w.java_id => rid(w.entity_id),
            _ => rid(java),
        }
    }

    fn own_runtime(&self) -> u64 {
        self.world.as_ref().map_or(0, |w| rid(w.entity_id))
    }

    pub(super) fn next_sequence(&mut self) -> i32 {
        let Some(w) = &mut self.world else {
            return 0;
        };
        w.sequence = w.sequence.wrapping_add(1).max(1);
        w.sequence
    }

    pub(super) fn dig(&mut self, action: DigAction, pos: [i32; 3], face: i32) {
        let sequence = self.next_sequence();
        self.java_send(&psb::PlayerActionPacket {
            action,
            pos: java_pos(pos),
            direction: u8::try_from(face.clamp(0, 5)).unwrap_or(0),
            sequence,
        });
    }

    // ---- Bedrock -> Java ----------------------------------------------------------------

    /// Server authoritative block breaking (`player_auth_input` block actions).
    pub(super) fn block_actions(&mut self, actions: &[bp::BlockAction]) {
        let creative = self
            .world
            .as_ref()
            .is_some_and(|w| w.game_mode == GameMode::Creative);
        for a in actions {
            let breaking = self.world.as_ref().and_then(|w| w.breaking);
            let frame = self
                .world
                .as_ref()
                .and_then(|w| w.frames.get(&a.pos).copied());
            match a.action {
                // Hitting a frame block hits the Java item frame.
                action::START_BREAK if frame.is_some() => self.attack(frame.unwrap_or(0)),
                // Hitting a lectern with a book takes the book on Bedrock: the Java lectern
                // menu's take button (`LecternMenu` button 3) once the menu opens.
                action::START_BREAK
                    if self.world.as_ref().is_some_and(|w| {
                        w.lecterns.contains(&a.pos) && w.game_mode != GameMode::Adventure
                    }) =>
                {
                    self.taking_book = true;
                    let sequence = self.next_sequence();
                    self.java_send(&psb::UseItemOn {
                        hand: Hand::MainHand,
                        pos: java_pos(a.pos),
                        face: 0,
                        cursor_x: 0.0,
                        cursor_y: 0.0,
                        cursor_z: 0.0,
                        inside: false,
                        world_border_hit: false,
                        sequence,
                    });
                }
                action::START_BREAK => {
                    if let Some(w) = &mut self.world {
                        w.breaking = Some(a.pos);
                    }
                    self.dig(DigAction::StartDestroyBlock, a.pos, a.face);
                }
                action::CONTINUE_DESTROY_BLOCK | action::CRACK_BREAK => {
                    if breaking != Some(a.pos) && !creative {
                        if let Some(old) = breaking {
                            self.dig(DigAction::AbortDestroyBlock, old, a.face);
                        }
                        if let Some(w) = &mut self.world {
                            w.breaking = Some(a.pos);
                        }
                        self.dig(DigAction::StartDestroyBlock, a.pos, a.face);
                    }
                }
                action::ABORT_BREAK => {
                    if let Some(w) = &mut self.world {
                        w.breaking = None;
                    }
                    if !creative {
                        self.dig(DigAction::AbortDestroyBlock, a.pos, a.face);
                    }
                }
                action::PREDICT_DESTROY_BLOCK => {
                    if let Some(w) = &mut self.world {
                        w.breaking = None;
                    }
                    if creative {
                        // Creative breaks on the start already; only a new block needs one.
                        if breaking != Some(a.pos) {
                            self.dig(DigAction::StartDestroyBlock, a.pos, a.face);
                        }
                    } else {
                        self.dig(DigAction::StopDestroyBlock, a.pos, a.face);
                    }
                }
                _ => {}
            }
        }
    }

    /// An item use: placing, using an item, breaking (legacy) or hitting an entity.
    pub(super) fn transaction(&mut self, t: Transaction) {
        match t {
            Transaction::UseItem {
                action,
                pos,
                face,
                hotbar,
                click,
            } => {
                if let Ok(h) = u8::try_from(hotbar) {
                    self.select_hotbar(h);
                }
                let (yaw, pitch) = self.world.as_ref().map_or((0.0, 0.0), |w| (w.yaw, w.pitch));
                let frame = self
                    .world
                    .as_ref()
                    .and_then(|w| w.frames.get(&pos).copied());
                match action {
                    // A frame block is the Java item frame entity.
                    0 if frame.is_some() => {
                        let sneaking = self.world.as_ref().is_some_and(|w| w.sneaking);
                        self.java_send(&psb::Interact {
                            entity_id: frame.unwrap_or(0),
                            hand: Hand::MainHand,
                            location: soulshale_protocol::types::LpVec3::default(),
                            using_secondary_action: sneaking,
                        });
                    }
                    2 if frame.is_some() => self.attack(frame.unwrap_or(0)),
                    0 if (0..6).contains(&face) => {
                        self.interacted = true;
                        self.note_use(super::container::Used::Block(pos));
                        let sequence = self.next_sequence();
                        let click = click.map(|c| c.clamp(0.0, 1.0));
                        self.java_send(&psb::UseItemOn {
                            hand: Hand::MainHand,
                            pos: java_pos(pos),
                            face,
                            cursor_x: click[0],
                            cursor_y: click[1],
                            cursor_z: click[2],
                            inside: false,
                            world_border_hit: false,
                            sequence,
                        });
                        self.offhand_after_block_use(sequence, pos, face, click);
                    }
                    0 | 1 => {
                        self.interacted = true;
                        let sequence = self.next_sequence();
                        self.java_send(&psb::UseItem {
                            hand: Hand::MainHand,
                            sequence,
                            y_rot: yaw,
                            x_rot: pitch,
                        });
                        self.offhand_after_use(yaw, pitch);
                    }
                    2 => {
                        let creative = self
                            .world
                            .as_ref()
                            .is_some_and(|w| w.game_mode == GameMode::Creative);
                        if creative {
                            self.dig(DigAction::StartDestroyBlock, pos, face);
                        }
                    }
                    _ => {}
                }
            }
            Transaction::UseItemOnEntity {
                target,
                action,
                hotbar,
            } => {
                if let Ok(h) = u8::try_from(hotbar) {
                    self.select_hotbar(h);
                }
                let Some(java) = self.java_entity(target) else {
                    return;
                };
                if action == 0 {
                    self.interacted = true;
                    self.note_use(super::container::Used::Entity(java));
                    // Use on the entity: mount, trade, feed, leash, ...
                    let sneaking = self.world.as_ref().is_some_and(|w| w.sneaking);
                    self.java_send(&psb::Interact {
                        entity_id: java,
                        hand: Hand::MainHand,
                        location: soulshale_protocol::types::LpVec3::default(),
                        using_secondary_action: sneaking,
                    });
                } else if action == 1 {
                    self.attack(java);
                }
            }
            // Action 1 (consume) only says the client finished eating or drinking: the Java
            // server finishes on its own, and a release would cancel it.
            Transaction::Release { action: 0 } => {
                self.dig(DigAction::ReleaseUseItem, [0; 3], 0);
            }
            Transaction::Release { .. } => {}
            Transaction::Other => {}
        }
    }

    /// `attack` (Java 26.3): the target's entity id.
    fn attack(&mut self, java: i32) {
        if self.try_stab() {
            return;
        }
        self.reset_attack_strength();
        let mut body = Vec::with_capacity(8);
        soulshale_protocol::codec::write_varint(
            &mut body,
            soulshale_protocol::ids::play::serverbound::ATTACK,
        );
        soulshale_protocol::codec::write_varint(&mut body, java);
        self.java_send_raw(body);
    }

    /// The Java entity id of a Bedrock runtime id.
    fn java_entity(&self, runtime: u64) -> Option<i32> {
        let w = self.world.as_ref()?;
        let java = i32::from_ne_bytes(u32::try_from(runtime.checked_sub(1)?).ok()?.to_ne_bytes());
        w.entities.contains_key(&java).then_some(java)
    }

    /// `interact`: opening the inventory needs the server's answer.
    pub(super) fn interact(&mut self, body: &[u8]) -> crate::io::Result<()> {
        let (kind, _target) = bp::read_interact(body)?;
        if kind == 3 {
            self.leave_vehicle();
        }
        if kind == 6 {
            let Some(w) = &self.world else {
                return Ok(());
            };
            // Riding a mount with an inventory: the Java client asks the server to open it.
            let mount = w.vehicle.and_then(|v| w.entities.get(&v)).is_some_and(|e| {
                super::container::has_inventory_screen(java_type_name(e.java_type))
            });
            if mount {
                let entity_id = w.java_id;
                self.java_send(&psb::PlayerCommand {
                    entity_id,
                    action: psb::PlayerAction::OpenInventory,
                    data: 0,
                });
                return Ok(());
            }
            let pos = [w.pos[0], w.pos[1], w.pos[2]].map(crate::num::floor_i32);
            let own = uid(w.entity_id);
            self.send(id::CONTAINER_OPEN, &bp::container_open(0, -1, pos, own));
            self.inventory_open = true;
        }
        Ok(())
    }

    /// `container_close` from the client.
    pub(super) fn container_close(&mut self, body: &[u8]) -> crate::io::Result<()> {
        let window = bp::read_container_close(body)?;
        if window != 0 && self.client_closed(window) {
            return Ok(());
        }
        if window == 0 {
            self.inventory_open = false;
            self.java_send(&psb::ContainerClose { container_id: 0 });
        }
        self.send(id::CONTAINER_CLOSE, &bp::container_close(window, -1, false));
        Ok(())
    }

    /// `player_action`: respawn and the legacy actions.
    pub(super) fn player_action(&mut self, body: &[u8]) -> crate::io::Result<()> {
        let (act, _pos, _face) = bp::read_player_action(body)?;
        if act == action::RESPAWN {
            self.request_respawn();
        }
        if act == action::DIMENSION_CHANGE_DONE {
            // The client sometimes stays in the loading screen without a second spawn status.
            self.send(id::PLAY_STATUS, &bp::play_status(bp::status::PLAYER_SPAWN));
        }
        if act == action::STOP_SLEEPING
            && let Some(w) = &self.world
        {
            // The "Leave bed" button.
            let entity_id = w.java_id;
            self.java_send(&psb::PlayerCommand {
                entity_id,
                action: psb::PlayerAction::StopSleeping,
                data: 0,
            });
        }
        Ok(())
    }

    /// The arm swing of the tick: a Java `punch` for attack and mining swings (and swings at
    /// nothing); the Java server shows the swings of uses and drops itself.
    pub(super) fn flush_swing(&mut self, missed: bool) {
        let swing = std::mem::take(&mut self.swing_pending) || missed;
        if swing && !std::mem::take(&mut self.interacted) {
            // A spear stabs at whatever is in front of it.
            if missed {
                self.try_stab();
            }
            self.java_send(&psb::Punch);
            self.reset_attack_strength();
        }
        self.interacted = false;
    }

    /// Whether the own player holds a shield in `hand`.
    fn own_shield(&self, hand: Hand) -> bool {
        let slot = match hand {
            Hand::MainHand => 36 + usize::from(self.inv.selected),
            Hand::OffHand => 45,
        };
        self.inv
            .slots
            .get(slot)
            .is_some_and(|s| s.stack.item == soulshale_data::item::ids::SHIELD.0)
    }

    /// Bedrock raises a shield while sneaking: the Java use of the shield, released when the
    /// player stops sneaking.
    pub(super) fn shield_on_sneak(&mut self, sneaking: bool) {
        let Some(w) = &self.world else {
            return;
        };
        if sneaking {
            if w.blocking.is_some() || w.game_mode == GameMode::Spectator {
                return;
            }
            let Some(hand) = [Hand::MainHand, Hand::OffHand]
                .into_iter()
                .find(|&h| self.own_shield(h))
            else {
                return;
            };
            let (yaw, pitch) = (w.yaw, w.pitch);
            if let Some(w) = &mut self.world {
                w.blocking = Some(hand);
            }
            let sequence = self.next_sequence();
            self.java_send(&psb::UseItem {
                hand,
                sequence,
                y_rot: yaw,
                x_rot: pitch,
            });
        } else if let Some(w) = &mut self.world
            && w.blocking.take().is_some()
        {
            self.dig(DigAction::ReleaseUseItem, [0; 3], 0);
        }
    }

    /// `respawn` from the client (state 2: ready, after the death screen).
    pub(super) fn bedrock_respawn(&mut self, body: &[u8]) -> crate::io::Result<()> {
        if bp::read_respawn_state(body)? == 2 {
            self.request_respawn();
        }
        Ok(())
    }

    fn request_respawn(&mut self) {
        let Some(w) = &self.world else {
            return;
        };
        if !w.dead {
            return;
        }
        let eye = [w.pos[0], w.pos[1] + EYE, w.pos[2]];
        let own = rid(w.entity_id);
        self.send(id::RESPAWN, &bp::respawn(f3(eye), 1, own));
        self.java_send(&psb::ClientCommand {
            action: psb::ClientCommandAction::PerformRespawn,
        });
    }

    /// `block_pick_request`.
    pub(super) fn pick_block(&mut self, body: &[u8]) -> crate::io::Result<()> {
        let pos = bp::read_block_pick(body)?;
        self.java_send(&psb::PickItemFromBlock {
            pos: java_pos(pos),
            include_data: false,
        });
        Ok(())
    }

    // ---- Java -> Bedrock: blocks --------------------------------------------------------

    pub(super) fn java_section_update(&mut self, s: &pcb::SectionBlocksUpdate) {
        let section = s.section;
        let sx = i32::try_from(section.wrapping_shr(42)).unwrap_or(0);
        let sy = i32::try_from(section.wrapping_shl(44).wrapping_shr(44)).unwrap_or(0);
        let sz = i32::try_from(section.wrapping_shl(22).wrapping_shr(42)).unwrap_or(0);
        for &v in &s.changes {
            let state = u32::try_from(v.wrapping_shr(12)).unwrap_or(0);
            let local = i32::try_from(v & 0xfff).unwrap_or(0);
            let pos = [
                sx.wrapping_mul(16).wrapping_add(local.wrapping_shr(8) & 15),
                sy.wrapping_mul(16).wrapping_add(local & 15),
                sz.wrapping_mul(16).wrapping_add(local.wrapping_shr(4) & 15),
            ];
            self.block_update(pos, state);
        }
    }

    pub(super) fn java_block_destruction(&mut self, d: &pcb::BlockDestruction) {
        let pos = block_center(d.pos);
        if d.progress <= 9 {
            let known = self
                .world
                .as_mut()
                .is_some_and(|w| w.cracking.insert(d.id, d.progress).is_some());
            if !known {
                // Bedrock animates on its own: about one second for a full crack.
                self.send(
                    id::LEVEL_EVENT,
                    &bp::level_event(level_event::START_BLOCK_CRACKING, pos, 65_535 / 20),
                );
            }
        } else {
            if let Some(w) = &mut self.world {
                w.cracking.remove(&d.id);
            }
            self.send(
                id::LEVEL_EVENT,
                &bp::level_event(level_event::STOP_BLOCK_CRACKING, pos, 0),
            );
        }
    }

    pub(super) fn java_level_event(&mut self, e: &pcb::LevelEvent) {
        // 2001: a block was destroyed (particles and sound of the state in `data`).
        if e.event == 2001 {
            let block = bedrock_block(self.version.palette.blocks(), e.data);
            let pos = block_center(e.pos);
            self.send(
                id::LEVEL_EVENT,
                &bp::level_event(
                    level_event::PARTICLES_DESTROY_BLOCK,
                    pos,
                    i32::try_from(block).unwrap_or(0),
                ),
            );
            self.send(
                id::LEVEL_SOUND_EVENT,
                &bp::level_sound_event("break", pos, i32::try_from(block).unwrap_or(0)),
            );
        }
        // 1010/1011: a jukebox starts or stops its song (Bedrock's `record.<song>` sounds).
        if e.event == 1010 {
            use soulshale_protocol::components_nbt::RegistryNames;
            let Some(song) = usize::try_from(e.data).ok().and_then(|i| {
                soulshale_protocol::item::InstalledRegistries
                    .entry_name("minecraft:jukebox_song", i)
            }) else {
                return;
            };
            let name = format!("record.{}", song.strip_prefix("minecraft:").unwrap_or(song));
            let pos = block_center(e.pos);
            self.send(
                id::PLAY_SOUND,
                &bp::play_sound(&name, pos, 4.0, 1.0, self.version),
            );
            if self.records.len() < 64 {
                self.records.insert([e.pos.x, e.pos.y, e.pos.z], name);
            }
        } else if e.event == 1011
            && let Some(name) = self.records.remove(&[e.pos.x, e.pos.y, e.pos.z])
        {
            self.send(id::STOP_SOUND, &bp::stop_sound(&name, false));
        }
    }

    /// `sound` with a direct sound event (`/playsound`), which the packet set does not decode.
    pub(super) fn java_sound_direct(&mut self, body: &[u8]) -> bool {
        use soulshale_protocol::ids::play::clientbound as ids;
        let mut r = JReader::new(body);
        if r.varint().ok() != Some(ids::SOUND) {
            return false;
        }
        let Ok(s) = pcb::SoundDirect::decode(&mut r) else {
            return false;
        };
        if let Some(name) = crate::data::sound_name(s.sound.as_str()) {
            let pos = [s.x, s.y, s.z].map(|v| f32_of(f64::from(v) / 8.0));
            self.send(
                id::PLAY_SOUND,
                &bp::play_sound(name, pos, s.volume, s.pitch, self.version),
            );
        }
        true
    }

    pub(super) fn java_sound(&mut self, s: &pcb::Sound) {
        let Some(name) = u16::try_from(s.sound.0)
            .ok()
            .and_then(|i| {
                soulshale_data::registry::Registry::by_name("minecraft:sound_event")?.name(i)
            })
            .and_then(crate::data::sound_name)
        else {
            return;
        };
        let pos = [s.x, s.y, s.z].map(|v| f32_of(f64::from(v) / 8.0));
        self.send(
            id::PLAY_SOUND,
            &bp::play_sound(name, pos, s.volume, s.pitch, self.version),
        );
    }

    // ---- Java -> Bedrock: entities ------------------------------------------------------

    pub(super) fn add_entity(&mut self, e: &pcb::AddEntity) {
        let Some(w) = &mut self.world else {
            return;
        };
        let pos = [e.position.x, e.position.y, e.position.z];
        let mut entity = Entity {
            pos,
            yaw: angle_deg(e.y_rot),
            pitch: angle_deg(e.x_rot),
            head_yaw: angle_deg(e.y_head_rot),
            kind: Kind::Actor,
            java_type: u16::try_from(e.entity_type).unwrap_or(u16::MAX),
            ..Entity::default()
        };
        let kind = u16::try_from(e.entity_type)
            .ok()
            .filter(|&k| usize::from(k) < soulshale_data::entity::ENTITY_TYPES.len())
            .map(soulshale_data::entity::EntityTypeId);
        if kind == Some(soulshale_data::entity::ids::PLAYER) {
            let name = w.names.get(&e.uuid.0).cloned().unwrap_or_default();
            entity.kind = Kind::Player;
            entity.uuid = e.uuid.0;
            let name = self.team_name(&name).unwrap_or(name);
            let Some(w) = &mut self.world else {
                return;
            };
            let mode = super::bedrock_game_mode(w.game_mode);
            w.entities.insert(e.entity_id, entity.clone());
            let eye = [pos[0], pos[1] + EYE, pos[2]];
            let body = bp::add_player(
                &bp::AddPlayer {
                    uuid: e.uuid.0,
                    name: &name,
                    entity_id: uid(e.entity_id),
                    pos: f3(eye),
                    pitch: entity.pitch,
                    yaw: entity.yaw,
                    head_yaw: entity.head_yaw,
                    game_mode: if mode == 6 { 0 } else { mode },
                    sneaking: false,
                    skull: false,
                },
                self.version,
            );
            self.send(id::ADD_PLAYER, &body);
            self.below_name_of(e.entity_id);
            return;
        }
        let Some(java_name) = kind.map(|k| k.name()) else {
            return;
        };
        if java_name == "minecraft:item" {
            // The item arrives with the entity data.
            entity.kind = Kind::PendingItem;
            w.entities.insert(e.entity_id, entity);
            return;
        }
        let block = pos.map(crate::num::floor_i32);
        match java_name {
            // Nothing on Bedrock shows them.
            "minecraft:marker"
            | "minecraft:block_display"
            | "minecraft:item_display"
            | "minecraft:cushion" => {
                entity.kind = Kind::Hidden;
                w.entities.insert(e.entity_id, entity);
                return;
            }
            "minecraft:painting" => {
                // `add_painting` needs the variant from the entity data.
                entity.kind = Kind::PendingPainting;
                entity.block = block;
                entity.direction = u8::try_from(e.data.clamp(0, 5)).unwrap_or(3);
                w.entities.insert(e.entity_id, entity);
                return;
            }
            "minecraft:item_frame" | "minecraft:glow_item_frame" => {
                entity.kind = Kind::Frame;
                entity.block = block;
                entity.direction = u8::try_from(e.data.clamp(0, 5)).unwrap_or(0);
                let glow = java_name == "minecraft:glow_item_frame";
                let direction = entity.direction;
                w.frames.insert(block, e.entity_id);
                w.entities.insert(e.entity_id, entity);
                let rid = self.version.palette.frame_block(glow, false, direction);
                self.send(id::UPDATE_BLOCK, &bp::update_block(block, rid, 0));
                return;
            }
            "minecraft:mannequin" => {
                // A player model: a nameless list entry for the skin, then the player.
                entity.kind = Kind::Player;
                w.entities.insert(e.entity_id, entity.clone());
                let skin = std::sync::Arc::clone(&self.shared.plain);
                let entry = bp::ListEntry {
                    uuid: e.uuid.0,
                    entity_id: uid(e.entity_id),
                    name: "",
                    xuid: "",
                    skin: &skin,
                };
                self.send(
                    id::PLAYER_LIST,
                    &bp::player_list_add(&[entry], self.version),
                );
                let body = bp::add_player(
                    &bp::AddPlayer {
                        uuid: e.uuid.0,
                        name: "",
                        entity_id: uid(e.entity_id),
                        pos: f3([pos[0], pos[1] + EYE, pos[2]]),
                        pitch: entity.pitch,
                        yaw: entity.yaw,
                        head_yaw: entity.head_yaw,
                        game_mode: 0,
                        sneaking: false,
                        skull: false,
                    },
                    self.version,
                );
                self.send(id::ADD_PLAYER, &body);
                self.send(id::PLAYER_LIST, &bp::player_list_remove(&[e.uuid.0]));
                return;
            }
            _ => {}
        }
        // Text displays show as the name of an invisible armor stand, interactions as its
        // hit box.
        let marker_stand = matches!(
            java_name,
            "minecraft:text_display" | "minecraft:interaction"
        );
        let name = if marker_stand {
            Some("minecraft:armor_stand".to_owned())
        } else {
            entity::bedrock_identifier(java_name, &self.shared.entity_types)
        };
        let Some(name) = name else {
            return;
        };
        w.entities.insert(e.entity_id, entity.clone());
        let v = e.movement.0;
        let mut m = bp::Metadata::default().long(meta::FLAGS, base_flags(0, false));
        match java_name {
            "minecraft:falling_block" => {
                let block = bedrock_block(self.version.palette.blocks(), e.data);
                m = m.int(meta::VARIANT, i32::try_from(block).unwrap_or(0));
            }
            // The owner draws the fishing line.
            "minecraft:fishing_bobber" => {
                let owner = i64::try_from(self.actor(e.data)).unwrap_or(-1);
                m = m.long(meta::OWNER, owner);
            }
            "minecraft:tnt" => {
                m = bp::Metadata::default()
                    .long(
                        meta::FLAGS,
                        base_flags(0, false) | 1i64.wrapping_shl(meta::FLAG_IGNITED),
                    )
                    .int(meta::FUSE, 80);
            }
            "minecraft:text_display" | "minecraft:interaction" => {
                let flags = (base_flags(0, false) | 1i64.wrapping_shl(meta::FLAG_INVISIBLE))
                    & !1i64.wrapping_shl(meta::FLAG_HAS_GRAVITY);
                let size = if java_name == "minecraft:interaction" {
                    1.0
                } else {
                    0.0
                };
                m = bp::Metadata::default()
                    .long(meta::FLAGS, flags)
                    .float(meta::WIDTH, size)
                    .float(meta::HEIGHT, size);
            }
            _ => {}
        }
        let body = bp::add_actor(
            self.version,
            uid(e.entity_id),
            &name,
            f3(pos),
            f3([v.x, v.y, v.z]),
            entity.pitch,
            entity.yaw,
            entity.head_yaw,
            &m.float(meta::SCALE, 1.0),
        );
        self.send(id::ADD_ACTOR, &body);
    }

    pub(super) fn remove_entities(&mut self, ids: &[i32]) {
        for &e in ids {
            if self
                .world
                .as_ref()
                .is_some_and(|w| w.passengers.contains_key(&e))
            {
                self.java_passengers(e, Vec::new());
            }
            self.combat_entity_removed(e);
            let removed = self.world.as_mut().and_then(|w| w.entities.remove(&e));
            if let Some(frame) = removed.as_ref().filter(|r| r.kind == Kind::Frame) {
                // The frame block goes back to air (frames hang in air).
                if let Some(w) = &mut self.world {
                    w.frames.remove(&frame.block);
                }
                let air = bedrock_block(self.version.palette.blocks(), 0);
                self.send(id::UPDATE_BLOCK, &bp::update_block(frame.block, air, 0));
            }
            let known = removed.is_some_and(|r| {
                !matches!(
                    r.kind,
                    Kind::PendingItem | Kind::PendingPainting | Kind::Frame | Kind::Hidden
                )
            });
            if known {
                self.send(id::REMOVE_ACTOR, &bp::remove_actor(uid(e)));
            }
        }
    }

    pub(super) fn java_entity_data(&mut self, d: &pcb::SetEntityData) {
        let own = self
            .world
            .as_ref()
            .is_some_and(|w| w.java_id == d.entity_id);
        let Some(e) = self
            .world
            .as_ref()
            .and_then(|w| {
                w.entities
                    .get(&d.entity_id)
                    .or_else(|| own.then_some(&w.me))
            })
            .cloned()
        else {
            return;
        };
        let java_name = if e.kind == Kind::Player {
            "minecraft:player"
        } else {
            java_type_name(e.java_type)
        };
        let tnt = java_name == "minecraft:tnt";
        let data = entity::read_data(&d.items.0, java_name);
        let runtime = self.actor(d.entity_id);
        if e.kind == Kind::PendingItem {
            let Some(item) = data.item.filter(|i| !i.is_empty()) else {
                return;
            };
            if let Some(w) = &mut self.world
                && let Some(ent) = w.entities.get_mut(&d.entity_id)
            {
                ent.kind = Kind::Item;
            }
            let mut stack = Vec::new();
            self.version
                .palette
                .items()
                .write_instance(&mut stack, &item, 0, &self.enchantments);
            let body = bp::add_item_actor(uid(d.entity_id), &stack, f3(e.pos), [0.0; 3]);
            self.send(id::ADD_ITEM_ACTOR, &body);
            return;
        }
        if e.kind == Kind::Hidden {
            return;
        }
        if e.kind == Kind::PendingPainting {
            let Some(variant) = data.painting else {
                return;
            };
            use soulshale_protocol::components_nbt::RegistryNames;
            let java = soulshale_protocol::item::InstalledRegistries
                .entry_name(
                    "minecraft:painting_variant",
                    usize::try_from(variant).unwrap_or(0),
                )
                .unwrap_or("minecraft:kebab");
            let (w, h) = painting_size(java);
            let pos = painting_center(e.block, e.direction, w, h);
            if let Some(world) = &mut self.world
                && let Some(ent) = world.entities.get_mut(&d.entity_id)
            {
                ent.kind = Kind::Painting;
            }
            let direction = match e.direction {
                3 => 0,
                4 => 1,
                2 => 2,
                _ => 3,
            };
            let title = entity::painting_title(java);
            self.send(
                id::ADD_PAINTING,
                &bp::add_painting(uid(d.entity_id), pos, direction, &title),
            );
            return;
        }
        if e.kind == Kind::Frame {
            if let Some(item) = &data.frame_item {
                let glow = java_name == "minecraft:glow_item_frame";
                let map = item.item == soulshale_data::item::ids::FILLED_MAP.0;
                let rid = self.version.palette.frame_block(glow, map, e.direction);
                self.send(id::UPDATE_BLOCK, &bp::update_block(e.block, rid, 0));
            }
            return;
        }
        if matches!(
            java_name,
            "minecraft:text_display" | "minecraft:interaction" | "minecraft:armor_stand"
        ) {
            let mut m = bp::Metadata::default();
            let mut any = false;
            if let Some(t) = &data.text {
                m = m.string(meta::NAME, t).byte(meta::ALWAYS_SHOW_NAME, 1);
                any = true;
            }
            if let (Some(w), Some(h)) = (data.width, data.height) {
                m = m.float(meta::WIDTH, w).float(meta::HEIGHT, h);
                any = true;
            }
            if let Some(f) = data.stand_flags {
                // Small stands at half size, markers without a hit box.
                let scale = if f & 1 != 0 { 0.5 } else { 1.0 };
                m = m.float(meta::SCALE, scale);
                if f & 16 != 0 {
                    m = m.float(meta::WIDTH, 0.0).float(meta::HEIGHT, 0.0);
                }
                any = true;
            }
            if any {
                self.send(id::SET_ACTOR_DATA, &bp::set_actor_data(runtime, &m));
            }
        }
        let mut next = e.clone();
        if let Some(f) = data.flags {
            next.flags = f;
        }
        if let Some(n) = data.custom_name {
            next.name = n;
        }
        if let Some(b) = data.baby {
            next.baby = b;
        }
        if let Some(w) = data.wool {
            next.wool = w;
        }
        if let Some(p) = data.pose {
            next.pose = p;
        }
        if let Some(b) = data.sleeping_pos {
            next.bed = b;
        }
        if let Some(target) = data.attached {
            self.rocket_attached(d.entity_id, target);
        }
        if let Some(h) = data.health {
            self.mount_health(d.entity_id, h);
        }
        let player = e.kind == Kind::Player;
        if player {
            for (side, left) in [(0, true), (1, false)] {
                if let Some(Some(v)) = data.shoulders.get(side) {
                    self.shoulder_parrot(d.entity_id, left, *v);
                }
            }
        }
        if player && let Some(u) = data.living_flags {
            next.using = u;
        }
        let bed_changed = next.bed != e.bed;
        let changed = next.flags != e.flags
            || next.name != e.name
            || next.baby != e.baby
            || next.wool != e.wool
            || next.pose != e.pose
            || next.using != e.using
            || bed_changed;
        if let Some(w) = &mut self.world {
            if let Some(ent) = w.entities.get_mut(&d.entity_id) {
                *ent = next.clone();
            } else if own {
                w.me = next.clone();
            }
        }
        if !changed
            && data.fuse.is_none()
            && data.effect_color.is_none()
            && data.villager.is_none()
            && data.frozen.is_none()
        {
            return;
        }
        let mut fl = actor_flags(&next, player, tnt);
        let mut fl2 = 0i64;
        if next.pose == entity::POSE_SLEEPING {
            fl2 |= 1i64.wrapping_shl(meta::FLAG2_SLEEPING);
        }
        // Java crawls in the swimming pose without the swimming flag.
        if next.pose == entity::POSE_SWIMMING && next.flags & shared::SWIMMING == 0 {
            fl2 |= 1i64.wrapping_shl(meta::FLAG2_CRAWLING);
        }
        // A riptide spin attack of another player.
        if player && !own && next.using & 4 != 0 {
            fl |= 1i64.wrapping_shl(meta::FLAG_DAMAGE_NEARBY_MOBS);
        }
        if own && self.combat.weightless {
            fl &= !1i64.wrapping_shl(meta::FLAG_HAS_GRAVITY);
        }
        // The Java client caps the frozen overlay at 140 ticks.
        let frozen = data
            .frozen
            .map(|t| f32_of(f64::from(t.clamp(0, 140)) / 140.0));
        if !own && frozen.is_some_and(|f| f >= 1.0) {
            fl |= 1i64.wrapping_shl(meta::FLAG_SHAKING);
        }
        if next.using & 1 != 0 {
            let hand = if next.using & 2 != 0 {
                Hand::OffHand
            } else {
                Hand::MainHand
            };
            if self.holds_shield(d.entity_id, own, hand) {
                fl2 |= 1i64.wrapping_shl(meta::FLAG2_BLOCKING);
            } else {
                fl |= 1i64.wrapping_shl(meta::FLAG_USING_ITEM);
            }
        }
        let mut m = bp::Metadata::default()
            .long(meta::FLAGS, fl)
            .long(meta::FLAGS_TWO, fl2);
        if bed_changed {
            // The bed position is what makes Bedrock show a sleeping entity (and the own
            // player's sleep screen with its "Leave bed" button).
            m = m.block_pos(meta::BED_POSITION, next.bed.unwrap_or_default());
            if player {
                let sleep = if next.bed.is_some() {
                    meta::PLAYER_FLAG_SLEEP
                } else {
                    0
                };
                m = m.byte(meta::PLAYER_FLAGS, sleep);
            }
        }
        if let Some(f) = frozen {
            m = m.float(meta::FREEZING_EFFECT_STRENGTH, f);
        }
        if own && let Some(a) = data.absorption {
            self.own_attribute("minecraft:absorption", a.clamp(0.0, 1024.0), 0.0);
        }
        if own {
            // The own player: only the flags Bedrock shows to itself, and its new box.
            self.send(id::SET_ACTOR_DATA, &bp::set_actor_data(runtime, &m));
            if next.pose != e.pose {
                self.send_own_box();
            }
            return;
        }
        let villager = data.villager.map(entity::villager_variants);
        if let Some((profession, _)) = villager {
            m = m.int(meta::VARIANT, profession);
        }
        if java_name == "minecraft:sheep" {
            m = m.byte(meta::COLOR, next.wool & 0x0f);
        }
        if !player && let Some(n) = &next.name {
            m = m.string(meta::NAME, n);
        }
        if !player && let Some(v) = data.name_visible {
            m = m.byte(meta::ALWAYS_SHOW_NAME, u8::from(v));
        }
        if let Some(c) = data.effect_color {
            m = m.int(meta::EFFECT_COLOR, c);
        }
        if let Some((_, region)) = villager {
            m = m.int(meta::MARK_VARIANT, region);
        }
        if let Some(fuse) = data.fuse {
            m = m.int(meta::FUSE, fuse);
        }
        self.send(id::SET_ACTOR_DATA, &bp::set_actor_data(runtime, &m));
    }

    /// One attribute of the own player (maximum 1024).
    pub(super) fn own_attribute(&mut self, name: &'static str, value: f32, default: f32) {
        let own = self.own_runtime();
        let attribute = bp::Attribute {
            name,
            min: 0.0,
            max: 1024f32.max(value),
            value,
            default,
        };
        self.send(
            id::UPDATE_ATTRIBUTES,
            &bp::update_attributes(own, &[attribute]),
        );
    }

    /// Whether a player (`own`: the own one) holds a shield in `hand`.
    fn holds_shield(&self, java: i32, own: bool, hand: Hand) -> bool {
        if own {
            return self.own_shield(hand);
        }
        let i = usize::from(hand == Hand::OffHand);
        self.equipment
            .get(&java)
            .and_then(|e| e.get(i))
            .is_some_and(|s| s.item == soulshale_data::item::ids::SHIELD.0)
    }

    /// The Bedrock flags of a known entity.
    pub(super) fn actor_flags_of(&self, java: i32) -> Option<i64> {
        let e = self.world.as_ref()?.entities.get(&java)?;
        let tnt = java_type_name(e.java_type) == "minecraft:tnt";
        Some(actor_flags(e, e.kind == Kind::Player, tnt))
    }

    /// `set_entity_link`: a lead between an entity and its holder (`0`: none).
    pub(super) fn java_entity_link(&mut self, leashed: i32, holder: i32) {
        let Some(e) = self
            .world
            .as_mut()
            .and_then(|w| w.entities.get_mut(&leashed))
        else {
            return;
        };
        e.leashed = holder != 0;
        let holder_runtime = if holder == 0 {
            -1
        } else {
            i64::try_from(self.actor(holder)).unwrap_or(-1)
        };
        let Some(flags) = self.actor_flags_of(leashed) else {
            return;
        };
        let m = bp::Metadata::default()
            .long(meta::FLAGS, flags)
            .long(meta::LEASH_HOLDER, holder_runtime);
        let runtime = self.actor(leashed);
        self.send(id::SET_ACTOR_DATA, &bp::set_actor_data(runtime, &m));
    }

    /// `player_rotation`: turns the own player (absolute or relative).
    pub(super) fn java_player_rotation(&mut self, p: &pcb::PlayerRotation) {
        let Some(w) = &mut self.world else {
            return;
        };
        w.yaw = if p.relative_y {
            w.yaw + p.y_rot
        } else {
            p.y_rot
        };
        w.pitch = if p.relative_x {
            w.pitch + p.x_rot
        } else {
            p.x_rot
        };
        let pos = w.pos;
        self.send_own_position(pos);
    }

    /// Sends the flags of a known entity again (after a change outside its entity data).
    pub(super) fn send_actor_flags(&mut self, java: i32) {
        let Some(e) = self
            .world
            .as_ref()
            .and_then(|w| w.entities.get(&java))
            .filter(|e| matches!(e.kind, Kind::Actor | Kind::Player))
            .cloned()
        else {
            return;
        };
        let tnt = java_type_name(e.java_type) == "minecraft:tnt";
        let m =
            bp::Metadata::default().long(meta::FLAGS, actor_flags(&e, e.kind == Kind::Player, tnt));
        let runtime = self.actor(java);
        self.send(id::SET_ACTOR_DATA, &bp::set_actor_data(runtime, &m));
    }

    pub(super) fn java_equipment(&mut self, e: &pcb::SetEquipment) {
        if self
            .world
            .as_ref()
            .is_some_and(|w| w.java_id == e.entity_id)
        {
            return;
        }
        if !self
            .world
            .as_ref()
            .is_some_and(|w| w.entities.contains_key(&e.entity_id))
        {
            return;
        }
        // 7: the saddle slot (Bedrock shows it as a flag).
        if let Some((_, saddle)) = e.slots.iter().rev().find(|(slot, _)| *slot == 7) {
            let saddled = !saddle.is_empty();
            let changed = self
                .world
                .as_mut()
                .and_then(|w| w.entities.get_mut(&e.entity_id))
                .is_some_and(|ent| std::mem::replace(&mut ent.saddled, saddled) != saddled);
            if changed {
                self.send_actor_flags(e.entity_id);
            }
        }
        let runtime = self.actor(e.entity_id);
        let items = self.version.palette.items();
        let eq = self.equipment.entry(e.entity_id).or_default();
        for (slot, stack) in &e.slots {
            if let Some(s) = eq.get_mut(usize::from(*slot)) {
                *s = stack.clone();
            }
        }
        let eq = eq.clone();
        let enchantments = self.enchantments.clone();
        let one = |s: &ItemStack| {
            let mut out = Vec::new();
            items.write_instance(&mut out, s, 0, &enchantments);
            out
        };
        let empty = ItemStack::EMPTY;
        let get = |i: usize| eq.get(i).unwrap_or(&empty);
        self.send(
            id::MOB_EQUIPMENT,
            &bp::mob_equipment(runtime, &one(get(0)), 0, 0),
        );
        self.send(
            id::MOB_EQUIPMENT,
            &bp::mob_equipment(runtime, &one(get(1)), 1, 119),
        );
        let mut armour = Vec::new();
        for i in [5usize, 4, 3, 2, 6] {
            armour.extend_from_slice(&one(get(i)));
        }
        self.send(
            id::MOB_ARMOUR_EQUIPMENT,
            &bp::mob_armour_equipment(runtime, &armour),
        );
    }

    pub(super) fn java_motion(&mut self, m: &pcb::SetEntityMotion) {
        let known = self.world.as_ref().is_some_and(|w| {
            w.java_id == m.entity_id
                || w.entities
                    .get(&m.entity_id)
                    .is_some_and(|e| e.kind != Kind::PendingItem)
        });
        if known {
            let v = m.movement.0;
            let runtime = self.actor(m.entity_id);
            self.send(
                id::SET_ACTOR_MOTION,
                &bp::set_actor_motion(runtime, f3([v.x, v.y, v.z])),
            );
        }
    }

    pub(super) fn java_take_item(&mut self, t: &pcb::TakeItemEntity) {
        let known = self.world.as_ref().is_some_and(|w| {
            w.entities
                .get(&t.item_id)
                .is_some_and(|e| e.kind == Kind::Item)
        });
        if known {
            let (item, taker) = (self.actor(t.item_id), self.actor(t.player_id));
            self.send(id::TAKE_ITEM_ACTOR, &bp::take_item_actor(item, taker));
        }
    }

    pub(super) fn java_swing(&mut self, s: &pcb::SwingAnimation) {
        let runtime = self.actor(s.entity_id);
        if self
            .world
            .as_ref()
            .is_some_and(|w| w.java_id != s.entity_id)
        {
            self.send(id::ANIMATE, &bp::animate(1, runtime, self.version));
        }
    }

    pub(super) fn java_hurt(&mut self, entity_id: i32) {
        let runtime = self.actor(entity_id);
        self.send(
            id::ACTOR_EVENT,
            &bp::actor_event(runtime, actor_event::HURT, 0),
        );
    }

    pub(super) fn java_entity_event(&mut self, e: &pcb::EntityEvent) {
        let runtime = self.actor(e.entity_id);
        let own = self
            .world
            .as_ref()
            .is_some_and(|w| w.java_id == e.entity_id);
        let java_name = self
            .world
            .as_ref()
            .and_then(|w| w.entities.get(&e.entity_id))
            .map_or("", |x| java_type_name(x.java_type));
        // 22/23: reduced debug info on/off (`/gamerule reducedDebugInfo`): no coordinates.
        if own && matches!(e.event, 22 | 23) {
            let reduced = e.event == 22;
            if let Some(w) = &mut self.world {
                w.reduced_debug = reduced;
            }
            self.send(
                id::GAME_RULES_CHANGED,
                &bp::game_rule_changed("showcoordinates", !reduced),
            );
            return;
        }
        // `EntityEvent` ids of 26.3.
        let event = match e.event {
            3 => actor_event::DEATH,
            // Attacks of iron golems, evoker fangs, wardens, ravagers, hoglins and zoglins.
            4 if matches!(
                java_name,
                "minecraft:iron_golem"
                    | "minecraft:evoker_fangs"
                    | "minecraft:warden"
                    | "minecraft:ravager"
                    | "minecraft:hoglin"
                    | "minecraft:zoglin"
            ) =>
            {
                actor_event::START_ATTACKING
            }
            9 => actor_event::USE_ITEM,
            46 => {
                // Teleport particles (chorus fruit, endermen, shulkers).
                if let Some(pos) = self.entity_pos(e.entity_id) {
                    let at = f3([pos[0], pos[1] + 1.0, pos[2]]);
                    self.send(
                        id::LEVEL_EVENT,
                        &bp::level_event(level_event::PARTICLES_TELEPORT, at, 0),
                    );
                }
                return;
            }
            58 if java_name == "minecraft:goat" => actor_event::START_ATTACKING,
            59 if java_name == "minecraft:goat" => actor_event::STOP_ATTACKING,
            60 => {
                // The poof of a dying or converting mob.
                if let (Some(pos), Some(name)) = (
                    self.entity_pos(e.entity_id),
                    crate::data::particle_name("minecraft:poof"),
                ) {
                    let dimension = self.dimension();
                    let at = f3([pos[0], pos[1] + 0.5, pos[2]]);
                    self.send(
                        id::SPAWN_PARTICLE_EFFECT,
                        &bp::spawn_particle_effect(dimension, at, name),
                    );
                }
                return;
            }
            6 => actor_event::TAME_FAILED,
            7 => actor_event::TAME_SUCCEEDED,
            8 => actor_event::SHAKE_WETNESS,
            10 if java_name == "minecraft:sheep" => actor_event::EAT_GRASS,
            // Villager mating and animals in love.
            12 | 18 => actor_event::LOVE_PARTICLES,
            13 => actor_event::VILLAGER_ANGRY,
            14 => actor_event::VILLAGER_HAPPY,
            15 => actor_event::WITCH_HAT_MAGIC,
            17 => actor_event::FIREWORK_EXPLODE,
            29 | 30 => {
                // Shield block and shield break: the Java client plays the sound.
                let sound = if e.event == 29 {
                    "item.shield.block"
                } else {
                    "random.break"
                };
                self.entity_sound(e.entity_id, sound);
                return;
            }
            35 => {
                self.totem(e.entity_id, runtime, own);
                return;
            }
            // Equipment breaks (main hand ... feet, body): the Java client plays the sound.
            47..=52 | 65 => {
                self.entity_sound(e.entity_id, "random.break");
                return;
            }
            _ => return,
        };
        self.send(id::ACTOR_EVENT, &bp::actor_event(runtime, event, 0));
    }

    /// The position of a known entity or the own player.
    fn entity_pos(&self, java: i32) -> Option<[f64; 3]> {
        let w = self.world.as_ref()?;
        if w.java_id == java {
            Some(w.pos)
        } else {
            w.entities.get(&java).map(|e| e.pos)
        }
    }

    /// A sound at an entity (or the own player).
    fn entity_sound(&mut self, java: i32, sound: &str) {
        let Some(w) = &self.world else {
            return;
        };
        let pos = if w.java_id == java {
            w.pos
        } else if let Some(e) = w.entities.get(&java) {
            e.pos
        } else {
            return;
        };
        self.send(
            id::PLAY_SOUND,
            &bp::play_sound(sound, f3(pos), 1.0, 1.0, self.version),
        );
    }

    /// A totem of undying saves an entity. Bedrock animates it only with the totem in the
    /// own player's hand, which Java already took: it is shown in the off hand for the event.
    fn totem(&mut self, java: i32, runtime: u64, own: bool) {
        self.entity_sound(java, "random.totem");
        if own {
            let totem = super::inventory::Slot {
                stack: ItemStack::new(soulshale_data::item::ids::TOTEM_OF_UNDYING.0, 1),
                net: 0,
            };
            let item = self.instance(&totem);
            self.send(
                id::INVENTORY_CONTENT,
                &bp::inventory_content(bp::window::OFFHAND, 1, &item),
            );
        }
        self.send(
            id::ACTOR_EVENT,
            &bp::actor_event(runtime, actor_event::TALISMAN_ACTIVATE, 0),
        );
        if own {
            let offhand = self
                .inv
                .slots
                .get(45)
                .map(|s| self.instance(s))
                .unwrap_or_default();
            self.send(
                id::INVENTORY_CONTENT,
                &bp::inventory_content(bp::window::OFFHAND, 1, &offhand),
            );
        }
    }

    /// Java `animate`: waking up and critical hits.
    fn java_animate(&mut self, r: &mut JReader<'_>) {
        let (Ok(entity), Ok(action)) = (r.varint(), r.u8()) else {
            return;
        };
        let action = match action {
            0 => bp::animate::WAKE_UP,
            1 => bp::animate::CRITICAL_HIT,
            2 => bp::animate::MAGIC_CRITICAL_HIT,
            _ => return,
        };
        let runtime = self.actor(entity);
        self.send(id::ANIMATE, &bp::animate(action, runtime, self.version));
    }

    // ---- Java -> Bedrock: the own player ------------------------------------------------

    pub(super) fn java_health(&mut self, h: &pcb::SetHealth) {
        let own = self.own_runtime();
        let health = h.health.clamp(0.0, 1024.0);
        let food = f32_of(f64::from(h.food.clamp(0, 20)));
        let attributes = [
            bp::Attribute {
                name: "minecraft:health",
                min: 0.0,
                max: self
                    .world
                    .as_ref()
                    .map_or(20.0, |w| w.max_health)
                    .max(health.ceil()),
                value: health.ceil(),
                default: 20.0,
            },
            bp::Attribute {
                name: "minecraft:player.hunger",
                min: 0.0,
                max: 20.0,
                value: food,
                default: 20.0,
            },
            bp::Attribute {
                name: "minecraft:player.saturation",
                min: 0.0,
                max: 20.0,
                value: h.saturation.clamp(0.0, 20.0),
                default: 5.0,
            },
        ];
        self.send(
            id::UPDATE_ATTRIBUTES,
            &bp::update_attributes(own, &attributes),
        );
        let Some(w) = &mut self.world else {
            return;
        };
        if health <= 0.0 && !w.dead {
            w.dead = true;
            // The death screen; its button sends `respawn` (state 2).
            self.send(id::RESPAWN, &bp::respawn([0.0; 3], 0, own));
        } else if health > 0.0 {
            w.dead = false;
        }
    }

    pub(super) fn java_combat_kill(&mut self, k: &pcb::PlayerCombatKill) {
        if self
            .world
            .as_ref()
            .is_some_and(|w| w.java_id == k.player_id)
        {
            let text = self.text(&k.message);
            self.send(id::DEATH_INFO, &bp::death_info(&text));
        }
    }

    pub(super) fn java_experience(&mut self, x: &pcb::SetExperience) {
        let own = self.own_runtime();
        let attributes = [
            bp::Attribute {
                name: "minecraft:player.level",
                min: 0.0,
                max: 24_791.0,
                value: f32_of(f64::from(x.level.max(0))),
                default: 0.0,
            },
            bp::Attribute {
                name: "minecraft:player.experience",
                min: 0.0,
                max: 1.0,
                value: x.progress.clamp(0.0, 1.0),
                default: 0.0,
            },
        ];
        self.send(
            id::UPDATE_ATTRIBUTES,
            &bp::update_attributes(own, &attributes),
        );
    }

    pub(super) fn java_time(&mut self, t: &pcb::SetTime) {
        let Some(index) = self
            .world_clocks
            .iter()
            .position(|c| c == "minecraft:overworld")
            .and_then(|i| i32::try_from(i).ok())
        else {
            return;
        };
        let Some(clock) = t.clocks.iter().find(|c| c.clock == index) else {
            return;
        };
        let ticks = i32::try_from(clock.total_ticks.rem_euclid(1 << 30)).unwrap_or(0);
        self.send(id::SET_TIME, &bp::set_time(ticks));
        if let Some(w) = &mut self.world {
            w.day_clock = clock.rate > 0.0;
        }
        self.sync_daylight();
    }

    /// `ticking_state`: `/tick freeze` stops the Java level, also its daylight cycle, which
    /// Bedrock runs itself between `set_time`s. Entities stand still on their own (the server
    /// stops moving them); Bedrock cannot change the client's tick rate (`/tick rate`).
    pub(super) fn java_ticking_state(&mut self, frozen: bool) {
        if let Some(w) = &mut self.world {
            w.frozen = frozen;
        }
        self.sync_daylight();
    }

    /// `waypoint`: an entry of the Java locator bar as a Bedrock locator bar waypoint. Java
    /// sends a block position near, a chunk further and only a direction far away (placed far
    /// in that direction here). The waypoint is named by the Java source (entity UUID or name).
    pub(super) fn java_waypoint(&mut self, wp: &pcb::Waypoint) {
        use soulshale_protocol::packets::play::clientbound::{WaypointOperation, WaypointTarget};
        let Some(w) = &self.world else {
            return;
        };
        let handle = match &wp.id {
            Ok(uuid) => uuid.0,
            Err(name) => soulshale_protocol::types::Uuid::from_name_bytes(name.as_bytes()).0,
        };
        let player = w.pos;
        let at = match wp.target {
            WaypointTarget::Empty => None,
            WaypointTarget::Position { x, y, z } => {
                Some([f64::from(x) + 0.5, f64::from(y) + 0.5, f64::from(z) + 0.5])
            }
            WaypointTarget::Chunk { x, z } => Some([
                f64::from(x) * 16.0 + 8.0,
                player[1],
                f64::from(z) * 16.0 + 8.0,
            ]),
            // The angle of the direction in the x-z plane (`atan2(dz, dx)`).
            WaypointTarget::Azimuth(a) => {
                let a = f64::from(a);
                Some([
                    player[0] + a.cos() * WAYPOINT_FAR,
                    player[1],
                    player[2] + a.sin() * WAYPOINT_FAR,
                ])
            }
        };
        let action = match (wp.operation, at) {
            (WaypointOperation::Untrack, _) | (_, None) => bp::waypoint::REMOVE,
            (WaypointOperation::Track, Some(_)) => bp::waypoint::ADD,
            (WaypointOperation::Update, Some(_)) => bp::waypoint::UPDATE,
        };
        let colour = wp
            .color
            .map(|rgb| rgb | i32::from_be_bytes([0xff, 0, 0, 0]));
        let dimension = i32::from(self.dimension());
        let body = bp::locator_bar(handle, action, at.map(|p| (f3(p), dimension)), colour);
        self.send(id::LOCATOR_BAR, &body);
    }

    /// `dodaylightcycle` from the overworld clock and the freeze.
    fn sync_daylight(&mut self) {
        let Some(w) = &mut self.world else {
            return;
        };
        let running = w.day_clock && !w.frozen;
        if w.daylight != Some(running) {
            w.daylight = Some(running);
            self.send(
                id::GAME_RULES_CHANGED,
                &bp::game_rule_changed("dodaylightcycle", running),
            );
        }
    }

    /// Weather and game mode (`game_event`).
    pub(super) fn java_game_event(&mut self, e: &pcb::GameEvent) {
        use soulshale_protocol::packets::play::clientbound::GameEvent as E;
        let pos = [0.0f32; 3];
        let level = |v: f32| crate::num::f32_to_i32(v.clamp(0.0, 1.0) * 65_535.0);
        match e.event {
            E::CHANGE_GAME_MODE => {
                let mode = match crate::num::f32_to_u8(e.param) {
                    1 => GameMode::Creative,
                    2 => GameMode::Adventure,
                    3 => GameMode::Spectator,
                    _ => GameMode::Survival,
                };
                if let Some(w) = &mut self.world {
                    w.game_mode = mode;
                }
                self.send(
                    id::SET_PLAYER_GAME_TYPE,
                    &bp::set_player_game_type(super::bedrock_game_mode(mode)),
                );
                self.send_abilities();
            }
            1 => self.send(
                id::LEVEL_EVENT,
                &bp::level_event(level_event::START_RAIN, pos, 65_535),
            ),
            2 => {
                self.send(
                    id::LEVEL_EVENT,
                    &bp::level_event(level_event::STOP_RAIN, pos, 0),
                );
                self.send(
                    id::LEVEL_EVENT,
                    &bp::level_event(level_event::STOP_THUNDER, pos, 0),
                );
            }
            7 => {
                let (event, data) = if e.param > 0.0 {
                    (level_event::START_RAIN, level(e.param))
                } else {
                    (level_event::STOP_RAIN, 0)
                };
                self.send(id::LEVEL_EVENT, &bp::level_event(event, pos, data));
            }
            8 => {
                let (event, data) = if e.param > 0.0 {
                    (level_event::START_THUNDER, level(e.param))
                } else {
                    (level_event::STOP_THUNDER, 0)
                };
                self.send(id::LEVEL_EVENT, &bp::level_event(event, pos, data));
            }
            // `NO_RESPAWN_BLOCK_AVAILABLE`: the Java client shows the message itself.
            0 => {
                let c = soulshale_protocol::text::Component::translatable(
                    "block.minecraft.spawn.not_valid",
                    Vec::new(),
                );
                let line = self.text(&c);
                self.send(id::TEXT, &bp::text_raw(&line));
            }
            E::WIN_GAME => self.java_win_game(),
            // `PLAY_ARROW_HIT_SOUND`: the ding of an arrow hitting another player.
            6 => self.own_sound("minecraft:entity.arrow.hit_player", 0.18, 0.45),
            // `GUARDIAN_ELDER_EFFECT`: the elder guardian's curse in front of the camera.
            10 => {
                let own = self.own_runtime();
                self.send(
                    id::ACTOR_EVENT,
                    &bp::actor_event(own, actor_event::ELDER_GUARDIAN_CURSE, 0),
                );
            }
            // `IMMEDIATE_RESPAWN` (1: no death screen).
            11 => self.send(
                id::GAME_RULES_CHANGED,
                &bp::game_rule_changed("doimmediaterespawn", e.param > 0.5),
            ),
            _ => {}
        }
    }

    /// A Java sound event at the own player.
    fn own_sound(&mut self, java: &str, volume: f32, pitch: f32) {
        let Some(name) = crate::data::sound_name(java) else {
            return;
        };
        let Some(w) = &self.world else {
            return;
        };
        let at = f3(w.pos);
        self.send(
            id::PLAY_SOUND,
            &bp::play_sound(name, at, volume, pitch, self.version),
        );
    }

    /// `game_event` `WIN_GAME`: the end credits, after which the Java client asks to respawn.
    /// The 26.3 server sends it only while the credits are unseen, always with 0.
    fn java_win_game(&mut self) {
        let own = self.own_runtime();
        self.send(id::SHOW_CREDITS, &bp::show_credits(own, 0));
    }

    /// `position_tracking_db_client_request`: where a lodestone compass of the inventory points.
    pub(super) fn tracking_request(&mut self, body: &[u8]) -> crate::io::Result<()> {
        let Some(handle) = bp::read_tracking_request(body)? else {
            return Ok(());
        };
        let target = self
            .inv
            .slots
            .iter()
            .chain(std::iter::once(&self.inv.cursor))
            .filter_map(|s| crate::items::lodestone_target(&s.stack))
            .find(|&(dim, pos)| crate::items::tracking_handle(dim, pos) == handle);
        self.send(
            id::POSITION_TRACKING_DB_BROADCAST,
            &bp::tracking_broadcast(handle, target),
        );
        Ok(())
    }

    /// `show_credits` from the client: status 1 when the credits ended or were skipped.
    pub(super) fn credits_done(&mut self, body: &[u8]) -> crate::io::Result<()> {
        if bp::read_show_credits(body)? == 1 {
            self.java_send(&psb::ClientCommand {
                action: psb::ClientCommandAction::PerformRespawn,
            });
        }
        Ok(())
    }

    pub(super) fn java_spawn_position(&mut self, s: &pcb::SetDefaultSpawnPosition) {
        let Some(w) = &self.world else {
            return;
        };
        let p = s.pos.pos;
        let dim = w.layout.dimension;
        self.send(
            id::SET_SPAWN_POSITION,
            &bp::set_spawn_position([p.x, p.y, p.z], dim),
        );
    }

    /// `respawn`: after death, or a new dimension.
    pub(super) fn java_respawn(&mut self, r: &pcb::Respawn) {
        let dim_type = usize::try_from(r.spawn.dimension_type)
            .ok()
            .and_then(|i| self.dimension_types.get(i))
            .cloned()
            .unwrap_or_else(|| r.spawn.dimension.as_str().to_owned());
        let layout = super::layout_for(r.spawn.dimension.as_str(), &dim_type);
        self.reset_world(layout, r.spawn.game_mode, false);
        // Bedrock sends no `set_local_player_as_initialized` again: without this the server
        // ignores moves and inputs until its load timeout after a respawn.
        self.java_send(&psb::PlayerLoaded);
    }

    /// A new world on the Java side (respawn, dimension change or a server switch through a
    /// proxy): forget the entities, switch the Bedrock dimension when the position is known.
    pub(super) fn reset_world(
        &mut self,
        layout: crate::chunk::Layout,
        mode: GameMode,
        switch: bool,
    ) {
        self.clear_heads();
        self.pistons.clear();
        self.combat_world_reset();
        let Some(w) = &mut self.world else {
            return;
        };
        let ids: Vec<i32> = w
            .entities
            .iter()
            .filter(|(_, e)| e.kind != Kind::PendingItem)
            .map(|(&id, _)| id)
            .collect();
        w.entities.clear();
        w.lecterns.clear();
        w.cracking.clear();
        w.passengers.clear();
        w.vehicle = None;
        w.predicted_vehicle = None;
        w.merchant = None;
        let bosses: Vec<i64> = w.bosses.drain().map(|(_, b)| b.0).collect();
        let changed = w.layout.dimension != layout.dimension || switch;
        if changed {
            w.pending_dimension = Some((
                layout.dimension,
                switch && w.layout.dimension == layout.dimension,
            ));
        }
        w.layout = layout;
        let mode_changed = w.game_mode != mode;
        w.game_mode = mode;
        if w.dead || w.me.pose == entity::POSE_DYING {
            // The new Java player stands; Java does not send the default pose.
            w.me.pose = 0;
        }
        w.dead = false;
        w.breaking = None;
        self.equipment.clear();
        for e in ids {
            self.send(id::REMOVE_ACTOR, &bp::remove_actor(uid(e)));
        }
        for b in bosses {
            self.send(
                id::BOSS_EVENT,
                &bp::boss_event(b, 2, "", 0.0, 0, self.version),
            );
            self.send(id::REMOVE_ACTOR, &bp::remove_actor(b));
        }
        if mode_changed {
            self.send(
                id::SET_PLAYER_GAME_TYPE,
                &bp::set_player_game_type(super::bedrock_game_mode(mode)),
            );
            self.send_abilities();
        }
        self.send_own_box();
    }

    /// The dimension switch of [`Self::reset_world`], once the new position is known.
    pub(super) fn finish_dimension_change(&mut self, target: [f64; 3]) {
        let Some(w) = &mut self.world else {
            return;
        };
        let Some((dim, same)) = w.pending_dimension.take() else {
            return;
        };
        let eye = f3([target[0], target[1] + EYE, target[2]]);
        let own = self.own_runtime();
        let dims = if same {
            // Bedrock drops its chunks only on a dimension change: pass through another one.
            [Some(if dim == 0 { 1 } else { 0 }), Some(dim)]
        } else {
            [Some(dim), None]
        };
        for d in dims.into_iter().flatten() {
            self.send(id::CHANGE_DIMENSION, &bp::change_dimension(d, eye, false));
            // Since 1.19.50 the server acks the change; without it the client keeps the
            // loading screen up until its own timeout (the player stands in the portal).
            self.send(
                id::PLAYER_ACTION,
                &bp::player_action(own, action::DIMENSION_CHANGE_DONE),
            );
        }
        self.send(id::PLAY_STATUS, &bp::play_status(bp::status::PLAYER_SPAWN));
        self.send_own_box();
    }

    // ---- Java -> Bedrock: packets without a typed decoder -------------------------------

    /// Titles, boss bars and effects.
    pub(super) fn java_other(&mut self, packet: i32, body: &[u8]) {
        use soulshale_protocol::ids::play::clientbound as ids;
        let mut r = JReader::new(body);
        if r.varint().is_err() {
            return;
        }
        let language = std::sync::Arc::clone(&self.shared.config.language);
        let text = |r: &mut JReader<'_>| {
            entity::component(r)
                .map(|c| crate::text::render(&c, &language))
                .ok()
        };
        if matches!(
            packet,
            ids::OPEN_SCREEN | ids::MOUNT_SCREEN_OPEN | ids::OPEN_SIGN_EDITOR | ids::SHOW_DIALOG
        ) {
            self.offhand_consumed();
        }
        match packet {
            ids::SET_TITLE_TEXT => {
                self.server_title();
                if let Some(t) = text(&mut r) {
                    self.send(id::SET_TITLE, &bp::set_title(2, &t, [0; 3]));
                }
            }
            ids::SET_SUBTITLE_TEXT => {
                self.server_title();
                if let Some(t) = text(&mut r) {
                    self.send(id::SET_TITLE, &bp::set_title(3, &t, [0; 3]));
                }
            }
            ids::SET_ACTION_BAR_TEXT => {
                if let Some(t) = text(&mut r) {
                    self.send(id::SET_TITLE, &bp::set_title(4, &t, [0; 3]));
                }
            }
            ids::SET_TITLES_ANIMATION => {
                if let (Ok(a), Ok(b), Ok(c)) = (r.i32(), r.i32(), r.i32()) {
                    self.server_title_times(Some([a, b, c]));
                    self.send(id::SET_TITLE, &bp::set_title(5, "", [a, b, c]));
                }
            }
            ids::CLEAR_TITLES => {
                let reset = r.u8().is_ok_and(|v| v != 0);
                if reset {
                    self.server_title_times(None);
                }
                self.send(id::SET_TITLE, &bp::set_title(i32::from(reset), "", [0; 3]));
            }
            ids::BOSS_EVENT => self.java_boss(&mut r),
            ids::ANIMATE => self.java_animate(&mut r),
            ids::SET_PASSENGERS => {
                if let Ok(p) = pcb::SetPassengers::decode(&mut r) {
                    self.java_passengers(p.vehicle, p.passengers.0);
                }
            }
            ids::MOVE_VEHICLE => {
                if let Ok(m) = pcb::MoveVehicleBack::decode(&mut r) {
                    self.java_move_vehicle(&m);
                }
            }
            ids::LEVEL_PARTICLES => {
                if let Ok(p) = pcb::LevelParticles::decode(&mut r) {
                    self.java_particles(&p);
                }
            }
            ids::RESOURCE_PACK_PUSH => {
                if let Ok(p) = pcb::ResourcePackPush::decode(&mut r) {
                    use soulshale_protocol::packets::common::ResourcePackAction as A;
                    for action in [A::Accepted, A::SuccessfullyLoaded] {
                        self.java_send(&psb::ResourcePack { id: p.id, action });
                    }
                }
            }
            ids::EXPLODE => self.java_explode(&mut r),
            ids::SOUND_ENTITY => self.java_entity_sound(&mut r),
            ids::OPEN_SCREEN => self.java_open_screen(&mut r),
            ids::MOUNT_SCREEN_OPEN => {
                if let Ok(m) = pcb::MountScreenOpen::decode(&mut r) {
                    self.java_mount_screen(m.container_id, m.inventory_columns, m.entity_id);
                }
            }
            ids::SET_ENTITY_LINK => {
                if let Ok(l) = pcb::SetEntityLink::decode(&mut r) {
                    self.java_entity_link(l.source_id, l.dest_id);
                }
            }
            ids::PLAYER_ROTATION => {
                if let Ok(p) = pcb::PlayerRotation::decode(&mut r) {
                    self.java_player_rotation(&p);
                }
            }
            ids::SET_PLAYER_TEAM => {
                if let Ok(t) = pcb::SetPlayerTeam::decode(&mut r) {
                    self.java_team(t);
                }
            }
            ids::MERCHANT_OFFERS => self.java_merchant_offers(&mut r),
            ids::CONTAINER_CLOSE => {
                if let Ok(container) = r.varint() {
                    self.java_container_closed(container);
                    self.java_menu_closed(container);
                }
            }
            ids::CONTAINER_SET_DATA => self.java_container_data(&mut r),
            ids::SET_OBJECTIVE | ids::SET_DISPLAY_OBJECTIVE | ids::SET_SCORE | ids::RESET_SCORE => {
                self.java_scoreboard(packet, &mut r);
            }
            ids::TELEPORT_ENTITY => self.java_teleport_entity(&mut r),
            ids::BLOCK_ENTITY_DATA => self.java_block_entity(&mut r),
            ids::OPEN_SIGN_EDITOR => {
                if let Ok(o) = pcb::OpenSignEditor::decode(&mut r) {
                    let pos = [o.pos.x, o.pos.y, o.pos.z];
                    self.editing_sign = Some((pos, o.front));
                    self.send(id::OPEN_SIGN, &bp::open_sign(pos, o.front));
                }
            }
            ids::UPDATE_ATTRIBUTES => self.java_attributes(&mut r),
            ids::BLOCK_EVENT => self.java_block_event(&mut r),
            ids::UPDATE_RECIPES => {
                if let Some(list) = crate::recipes::read_stonecutter(&mut r) {
                    let items = self.version.palette.items();
                    let body = self.recipes.set_stonecutter(items, list);
                    self.send(id::CRAFTING_DATA, &body);
                }
            }
            ids::TICKING_STATE => {
                if let Ok(t) = pcb::TickingState::decode(&mut r) {
                    self.java_ticking_state(t.is_frozen);
                }
            }
            // `/tick step`: Bedrock cannot step a frozen level on the client; the server moves
            // the entities of the steps.
            ids::TICKING_STEP => {}
            ids::STOP_SOUND => self.java_stop_sound(&mut r),
            ids::TRANSFER => self.java_transfer(&mut r),
            ids::INITIALIZE_BORDER
            | ids::SET_BORDER_CENTER
            | ids::SET_BORDER_LERP_SIZE
            | ids::SET_BORDER_SIZE
            | ids::SET_BORDER_WARNING_DISTANCE => self.java_border(packet, &mut r),
            ids::SHOW_DIALOG => {
                if let Ok(d) = pcb::ShowDialog::decode(&mut r) {
                    self.java_show_dialog(d.dialog);
                }
            }
            ids::CLEAR_DIALOG => self.clear_dialog(),
            ids::SET_CAMERA => {
                if let Ok(c) = r.varint() {
                    self.java_set_camera(c);
                }
            }
            ids::UPDATE_TAGS => {
                if let Ok(t) = pcb::UpdateTags::decode(&mut r) {
                    self.java_tags(&t);
                }
            }
            // Bedrock cannot take back a chat message; it keeps the biomes a chunk came with
            // (`/fillbiome` shows after the chunk is sent again).
            ids::DELETE_CHAT | ids::CHUNKS_BIOMES => {}
            ids::SERVER_LINKS => {
                if let Ok(l) = pcb::ServerLinks::decode(&mut r) {
                    self.java_server_links(&l.links);
                }
            }
            // Bedrock has no header or footer in its player list.
            ids::TAB_LIST => {}
            ids::RECIPE_BOOK_ADD => {
                if let Ok(book) = pcb::RecipeBookAdd::decode(&mut r) {
                    let items = self.version.palette.items();
                    if let Some(body) = self.recipes.add(items, &book.entries, book.replace) {
                        self.send(id::CRAFTING_DATA, &body);
                    }
                }
            }
            _ => {}
        }
    }

    /// `update_mob_effect` (`Some((amplifier, duration, flags))`) or `remove_mob_effect`.
    pub(super) fn java_mob_effect(
        &mut self,
        entity: i32,
        effect: i32,
        update: Option<(i32, i32, u8)>,
    ) {
        let Some(bedrock) = u16::try_from(effect)
            .ok()
            .and_then(|e| {
                soulshale_data::registry::Registry::by_name("minecraft:mob_effect")?.name(e)
            })
            .and_then(entity::effect_id)
        else {
            return;
        };
        let own = self.world.as_ref().is_some_and(|w| w.java_id == entity);
        if own
            && soulshale_data::registry::Registry::by_name("minecraft:mob_effect")
                .and_then(|r| r.id("minecraft:jump_boost"))
                .is_some_and(|j| i32::from(j) == effect)
            && self.own_jump_boost(update.map(|(a, d, _)| (a, d)))
        {
            // Shown together with a raised `jump_strength`.
            return;
        }
        let runtime = self.actor(entity);
        let body = match update {
            None => bp::mob_effect(runtime, 3, bedrock, 0, false, 0),
            Some((amplifier, duration, flags)) => {
                bp::mob_effect(runtime, 1, bedrock, amplifier, flags & 2 != 0, duration)
            }
        };
        self.send(id::MOB_EFFECT, &body);
    }

    /// The Bedrock dimension the player is in.
    fn dimension(&self) -> u8 {
        self.world
            .as_ref()
            .and_then(|w| u8::try_from(w.layout.dimension).ok())
            .unwrap_or(0)
    }

    /// `level_particles`: vanilla Bedrock particle effects, at most 8 per packet spread over the
    /// packet's distribution box.
    fn java_particles(&mut self, p: &pcb::LevelParticles) {
        let Some(name) = u16::try_from(p.particle.kind)
            .ok()
            .and_then(|k| soulshale_data::registry::PARTICLE_TYPE.name(k))
            .and_then(crate::data::particle_name)
        else {
            return;
        };
        let dimension = self.dimension();
        let n = p.count.clamp(1, 8);
        let dist = [p.x_dist, p.y_dist, p.z_dist].map(|d| d.clamp(0.0, 16.0));
        let mut seed = u32::try_from((p.x.to_bits() ^ p.z.to_bits()) & 0xffff_ffff).unwrap_or(0);
        for i in 0..n {
            let mut pos = [p.x, p.y, p.z].map(f32_of);
            if p.count > 0 && i > 0 {
                for (v, d) in pos.iter_mut().zip(dist) {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    let unit = f32_of(f64::from(seed >> 8) / f64::from(1u32 << 24)) * 2.0 - 1.0;
                    *v += unit * d;
                }
            }
            self.send(
                id::SPAWN_PARTICLE_EFFECT,
                &bp::spawn_particle_effect(dimension, pos, name),
            );
        }
    }

    /// `explode`: the explosion's particle and sound, and the knockback of the own player.
    fn java_explode(&mut self, r: &mut JReader<'_>) {
        let (Ok(x), Ok(y), Ok(z), Ok(_radius), Ok(_blocks)) =
            (r.f64(), r.f64(), r.f64(), r.f32(), r.i32())
        else {
            return;
        };
        let knockback = match r.u8() {
            Ok(0) => None,
            Ok(_) => match (r.f64(), r.f64(), r.f64()) {
                (Ok(a), Ok(b), Ok(c)) => Some([a, b, c]),
                _ => return,
            },
            Err(_) => return,
        };
        let pos = [x, y, z].map(f32_of);
        if let Ok(p) = soulshale_protocol::packets::play::clientbound::Particle::decode(r)
            && let Some(name) = u16::try_from(p.kind)
                .ok()
                .and_then(|k| soulshale_data::registry::PARTICLE_TYPE.name(k))
                .and_then(crate::data::particle_name)
        {
            let dimension = self.dimension();
            self.send(
                id::SPAWN_PARTICLE_EFFECT,
                &bp::spawn_particle_effect(dimension, pos, name),
            );
        }
        self.send(
            id::LEVEL_SOUND_EVENT,
            &bp::level_sound_event("explode", pos, -1),
        );
        if let Some(k) = knockback
            && let Some(w) = &self.world
        {
            // Java adds the knockback to the player's movement (wind charge jumps).
            let own = rid(w.entity_id);
            let m = self.combat.motion;
            let [mx, my, mz] = m;
            let v = [mx + f32_of(k[0]), my + f32_of(k[1]), mz + f32_of(k[2])];
            self.send(id::SET_ACTOR_MOTION, &bp::set_actor_motion(own, v));
        }
    }

    /// `sound_entity`: a sound at an entity.
    fn java_entity_sound(&mut self, r: &mut JReader<'_>) {
        let (Ok(sound), Ok(_source), Ok(entity), Ok(volume), Ok(pitch)) = (
            pcb::SoundEvent::decode(r),
            r.varint(),
            r.varint(),
            r.f32(),
            r.f32(),
        ) else {
            return;
        };
        let Some(pos) = self.world.as_ref().and_then(|w| {
            if entity == w.java_id {
                Some(w.pos)
            } else {
                w.entities.get(&entity).map(|e| e.pos)
            }
        }) else {
            return;
        };
        let Some(name) = u16::try_from(sound.0)
            .ok()
            .and_then(|i| {
                soulshale_data::registry::Registry::by_name("minecraft:sound_event")?.name(i)
            })
            .and_then(crate::data::sound_name)
        else {
            return;
        };
        self.send(
            id::PLAY_SOUND,
            &bp::play_sound(name, f3(pos), volume, pitch, self.version),
        );
    }

    fn java_boss(&mut self, r: &mut JReader<'_>) {
        let language = std::sync::Arc::clone(&self.shared.config.language);
        let (Ok(uuid), Ok(op)) = (r.u128(), r.varint()) else {
            return;
        };
        let Some(w) = &mut self.world else {
            return;
        };
        match op {
            0 => {
                let Ok(title) = entity::component(r).map(|c| crate::text::render(&c, &language))
                else {
                    return;
                };
                let (Ok(health), Ok(colour)) = (r.f32(), r.varint()) else {
                    return;
                };
                if w.bosses.len() >= 16 && !w.bosses.contains_key(&uuid) {
                    return;
                }
                w.next_boss = w.next_boss.wrapping_add(1);
                let entity = BOSS_BASE.saturating_add(i64::from(w.next_boss & 0xffff));
                // Java white (6) is Bedrock white (7); 6 is Bedrock's rebecca purple.
                let colour = match colour.clamp(0, 6) {
                    6 => 7,
                    c => u8::try_from(c).unwrap_or(0),
                };
                w.bosses
                    .insert(uuid, (entity, title.clone(), health, colour));
                // An invisible, tiny actor carries the bar (Bedrock shows bars of actors).
                let below = [w.pos[0], w.pos[1] - 10.0, w.pos[2]];
                let m = bp::Metadata::default()
                    .long(meta::FLAGS, 1i64.wrapping_shl(meta::FLAG_INVISIBLE))
                    .float(meta::SCALE, 0.0)
                    .float(meta::WIDTH, 0.0)
                    .float(meta::HEIGHT, 0.0);
                let body = bp::add_actor(
                    self.version,
                    entity,
                    "minecraft:creeper",
                    f3(below),
                    [0.0; 3],
                    0.0,
                    0.0,
                    0.0,
                    &m,
                );
                self.send(id::ADD_ACTOR, &body);
                self.send(
                    id::BOSS_EVENT,
                    &bp::boss_event(entity, 0, &title, health, colour, self.version),
                );
            }
            1 => {
                if let Some((entity, ..)) = w.bosses.remove(&uuid) {
                    self.send(
                        id::BOSS_EVENT,
                        &bp::boss_event(entity, 2, "", 0.0, 0, self.version),
                    );
                    self.send(id::REMOVE_ACTOR, &bp::remove_actor(entity));
                }
            }
            2 | 3 => {
                let Some(b) = w.bosses.get_mut(&uuid) else {
                    return;
                };
                let event = if op == 2 {
                    let Ok(h) = r.f32() else {
                        return;
                    };
                    b.2 = h;
                    4
                } else {
                    let Ok(t) = entity::component(r).map(|c| crate::text::render(&c, &language))
                    else {
                        return;
                    };
                    b.1 = t;
                    5
                };
                let (entity, title, health, colour) = b.clone();
                self.send(
                    id::BOSS_EVENT,
                    &bp::boss_event(entity, event, &title, health, colour, self.version),
                );
            }
            _ => {}
        }
    }

    // ---- Skins ------------------------------------------------------------------------

    /// Loads the Java skin of a listed player in the background (once per texture).
    pub(super) fn fetch_java_skin(
        &mut self,
        uuid: u128,
        properties: &[soulshale_protocol::types::Property],
    ) {
        let Some((url, slim)) = crate::skin::java_texture(properties) else {
            return;
        };
        self.fetch_skin(uuid, url, slim);
    }

    /// Loads a Java skin in the background (once per texture) for `uuid`.
    pub(super) fn fetch_skin(&mut self, uuid: u128, url: String, slim: bool) {
        let cached = self.shared.java_skins.lock().ok().and_then(|mut cache| {
            if let Some(s) = cache.get(&url) {
                return Some(s.clone());
            }
            if cache.len() >= 4096 {
                cache.clear();
            }
            cache.insert(url.clone(), None);
            None
        });
        let tx = self.events_tx.clone();
        match cached {
            Some(Some(skin)) => {
                let _ = tx.try_send(super::Event::Skin(uuid, skin));
            }
            // Being loaded for another player: this one keeps the plain skin.
            Some(None) => {}
            None => {
                let shared = Arc::clone(&self.shared);
                tokio::task::spawn_blocking(move || {
                    let skin = crate::skin::fetch_java(&url, slim).map(Arc::new);
                    if let Ok(mut cache) = shared.java_skins.lock() {
                        match &skin {
                            Some(s) => {
                                cache.insert(url, Some(Arc::clone(s)));
                            }
                            None => {
                                cache.remove(&url);
                            }
                        }
                    }
                    if let Some(skin) = skin {
                        let _ = tx.try_send(super::Event::Skin(uuid, skin));
                    }
                });
            }
        }
    }

    /// A loaded Java skin.
    pub(super) fn apply_skin(&mut self, uuid: u128, skin: &crate::skin::Skin) {
        if self.head_skin(uuid, skin) {
            return;
        }
        if self
            .world
            .as_ref()
            .is_some_and(|w| w.listed.contains(&uuid))
        {
            self.send(id::PLAYER_SKIN, &bp::player_skin(uuid, skin, self.version));
        }
    }

    /// Sends the own player's teleport after a respawn or dimension change.
    pub(super) fn send_own_position(&mut self, target: [f64; 3]) {
        let Some(w) = &self.world else {
            return;
        };
        let (yaw, pitch, rid) = (w.yaw, w.pitch, rid(w.entity_id));
        let eye = [target[0], target[1] + EYE, target[2]];
        self.send(
            id::MOVE_PLAYER,
            &bp::move_player(rid, f3(eye), pitch, yaw, yaw, move_mode::TELEPORT, false, 0),
        );
    }
}

/// The Java name of an entity type id ("" when unknown).
pub(super) fn java_type_name(id: u16) -> &'static str {
    soulshale_data::registry::Registry::by_name("minecraft:entity_type")
        .and_then(|r| r.name(id))
        .unwrap_or("")
}

/// The size of a painting variant in blocks (the Vanilla variants; others count as 1×1).
fn painting_size(java: &str) -> (i32, i32) {
    let path = java.strip_prefix("minecraft:").unwrap_or(java);
    match path {
        "wanderer" | "graham" | "prairie_ride" => (1, 2),
        "pool" | "courbet" | "sunset" | "sea" | "creebet" => (2, 1),
        "match" | "bust" | "stage" | "void" | "skull_and_roses" | "wither" | "earth" | "wind"
        | "water" | "fire" | "baroque" | "humble" => (2, 2),
        "fighters" | "changing" | "finding" | "lowmist" | "passage" => (4, 2),
        "skeleton" | "donkey_kong" => (4, 3),
        "pointer" | "pigscene" | "burning_skull" | "unpacked" | "orb" => (4, 4),
        "backyard" => (3, 4),
        "bouquet" | "cavebird" | "cotan" | "endboss" | "fern" | "owlemons" | "sunflowers"
        | "tides" => (3, 3),
        "dennis" => (3, 3),
        _ => (1, 1),
    }
}

/// The centre of a painting on its wall (`Painting.calculateBoundingBox`): `direction` is the
/// Java 3D direction it faces.
fn painting_center(block: [i32; 3], direction: u8, w: i32, h: i32) -> [f32; 3] {
    let (nx, nz) = match direction {
        2 => (0.0, -1.0),
        3 => (0.0, 1.0),
        4 => (-1.0, 0.0),
        _ => (1.0, 0.0),
    };
    // `getCounterClockWise`: north -> west, south -> east, west -> south, east -> north.
    let (lx, lz) = (nz, -nx);
    let offset = |size: i32| if size.rem_euclid(2) == 0 { 0.5 } else { 0.0 };
    let c = block.map(|v| f64::from(v) + 0.5);
    [
        c[0] - nx * 0.46875 + lx * offset(w),
        c[1] + offset(h),
        c[2] - nz * 0.46875 + lz * offset(w),
    ]
    .map(f32_of)
}

/// All Bedrock flags of a known entity.
/// The Bedrock flags of the own player's entity data.
pub(super) fn own_actor_flags(e: &Entity) -> i64 {
    actor_flags(e, true, false)
}

fn actor_flags(e: &Entity, player: bool, tnt: bool) -> i64 {
    let mut fl = base_flags(e.flags, player);
    for (on, flag) in [
        (e.baby, meta::FLAG_BABY),
        (tnt, meta::FLAG_IGNITED),
        (e.saddled, meta::FLAG_SADDLED),
        (e.wool & 0x10 != 0, meta::FLAG_SHEARED),
        (e.riding, meta::FLAG_RIDING),
        (e.tamed, meta::FLAG_TAMED),
        (e.chested, meta::FLAG_CHESTED),
        (e.leashed, meta::FLAG_LEASHED),
    ] {
        if on {
            fl |= 1i64.wrapping_shl(flag);
        }
    }
    fl
}

/// The Bedrock flags of an entity from its Java shared flags.
fn base_flags(java: u8, player: bool) -> i64 {
    let mut f = bp::entity_flags(java & shared::CROUCHING != 0, java & shared::SPRINTING != 0);
    if !player {
        f &= !(1i64.wrapping_shl(meta::FLAG_ALWAYS_SHOW_NAME)
            | 1i64.wrapping_shl(meta::FLAG_SHOW_NAME));
    }
    for (bit, flag) in [
        (shared::ON_FIRE, meta::FLAG_ON_FIRE),
        (shared::INVISIBLE, meta::FLAG_INVISIBLE),
        (shared::SWIMMING, meta::FLAG_SWIMMING),
        (shared::FALL_FLYING, meta::FLAG_GLIDING),
    ] {
        if java & bit != 0 {
            f |= 1i64.wrapping_shl(flag);
        }
    }
    f
}

/// Per-entity Java equipment (mainhand, offhand, feet, legs, chest, head, body).
pub(super) type Equipment = FxHashMap<i32, [ItemStack; 7]>;
