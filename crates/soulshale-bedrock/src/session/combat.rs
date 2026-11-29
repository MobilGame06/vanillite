//! Combat and the own player's extras Bedrock does differently: the attack cooldown indicator,
//! off-hand uses, spear stabs, attributes without a Bedrock attribute (scale, jump strength,
//! gravity), the spectator camera of `set_camera` and parrots on players' shoulders.

use rustc_hash::FxHashMap;
use soulshale_data::block::BlockKind;
use soulshale_data::item::ItemId;
use soulshale_protocol::packets::play::clientbound::GameMode;
use soulshale_protocol::packets::play::serverbound::{self as psb, DigAction, Hand};
use soulshale_protocol::types::BlockPos;

use super::{EYE, Kind, Session, f3, rid};
use crate::entity;
use crate::packets::{self as bp, id, meta};

/// Java's default title times (fade in, stay, fade out).
const TITLE_TIMES: [i32; 3] = [10, 70, 20];
/// Unique ids of shoulder parrot actors start here (below the boss bar actors).
const PARROT_BASE: i64 = 0x7e00_0000;
/// `Attributes.JUMP_STRENGTH` default and the jump power of one Jump Boost level.
const JUMP_STRENGTH: f64 = 0.42;
const JUMP_BOOST_STEP: f64 = 0.1;
/// Glide boost of an attached rocket: ended when the rocket goes (Bedrock rejects much larger
/// durations).
const ROCKET_BOOST_TICKS: i32 = 1_000_000;

/// A main-hand use on a block whose off-hand use waits for the server's answer.
#[derive(Debug, Clone, Copy)]
pub(super) struct OffhandUse {
    sequence: i32,
    pos: [i32; 3],
    face: i32,
    click: [f32; 3],
    /// The state of the used block (the server sends it after every use).
    state: Option<u32>,
    /// The server opened a screen or an editor: the main hand consumed the use.
    consumed: bool,
}

/// The state of this module.
#[derive(Debug)]
pub(super) struct Combat {
    /// The own `attack_speed` attribute.
    attack_speed: f64,
    /// Client ticks (`player_auth_input`) and the tick of the last attack strength reset.
    ticks: u64,
    last_hit: u64,
    cooldown_shown: bool,
    /// The server's title times, and whether the client has the cooldown's instead.
    title_times: [i32; 3],
    times_ours: bool,
    pub(super) offhand: Option<OffhandUse>,
    /// A stab was sent in this tick.
    stabbed: bool,
    /// The own `jump_strength` and the server's Jump Boost (amplifier, duration).
    jump_strength: f64,
    jump_boost: Option<(i32, i32)>,
    /// The Jump Boost level shown for a raised jump strength.
    shown_boost: Option<i32>,
    locks: u32,
    /// The own `gravity` attribute is 0.
    pub(super) weightless: bool,
    /// Entities with a `scale` attribute other than 1.
    scaled: FxHashMap<i32, f32>,
    /// The entity the camera follows (`set_camera`), and a camera clear due next tick.
    camera: Option<i32>,
    camera_clear: bool,
    presets_sent: bool,
    /// Shoulder parrots: (Java player, left) -> Bedrock unique id.
    parrots: FxHashMap<(i32, bool), i64>,
    next_parrot: u32,
    /// The own player's movement of the last tick.
    pub(super) motion: [f32; 3],
    /// The server's view distance (`set_chunk_cache_radius`).
    pub(super) server_radius: Option<i32>,
    /// The client's tick of the last `player_auth_input`.
    pub(super) client_tick: u64,
    /// Firework rockets boosting the own player's elytra flight (Java ids).
    rockets: rustc_hash::FxHashSet<i32>,
}

impl Default for Combat {
    fn default() -> Self {
        Self {
            attack_speed: 4.0,
            // Fully charged at the start.
            ticks: 1000,
            last_hit: 0,
            cooldown_shown: false,
            title_times: TITLE_TIMES,
            times_ours: false,
            offhand: None,
            stabbed: false,
            jump_strength: JUMP_STRENGTH,
            jump_boost: None,
            shown_boost: None,
            locks: 0,
            weightless: false,
            scaled: FxHashMap::default(),
            camera: None,
            camera_clear: false,
            presets_sent: false,
            parrots: FxHashMap::default(),
            next_parrot: 0,
            motion: [0.0; 3],
            server_radius: None,
            client_tick: 0,
            rockets: rustc_hash::FxHashSet::default(),
        }
    }
}

/// Whether a main-hand item passes a block use on to the off hand like the Java client
/// (`InteractionResult.PASS` of `useItemOn` and `use`): an empty hand, or a tool or weapon
/// without a use of its own.
fn passive(item: u16) -> bool {
    if item == 0 {
        return true;
    }
    let info = ItemId(item).info();
    (info.weapon.is_some() || info.tool != u16::MAX)
        && info.block == u16::MAX
        && info.block_transformer.is_empty()
        && info.kinetic_weapon.is_none()
        && info.blocks_attacks.is_none()
        && info.consumable.is_none()
        && info.equip_slot == 255
        // `TridentItem.use` starts charging.
        && item != soulshale_data::item::ids::TRIDENT.0
}

/// Whether a block reacts to a use without an item (the 26.3 blocks overriding
/// `useWithoutItem` that succeed without further conditions).
fn interactive(state: u32) -> bool {
    use BlockKind as K;
    let Ok(s) = u16::try_from(state) else {
        return false;
    };
    let s = soulshale_data::block::BlockState(s);
    if !s.is_valid() {
        return false;
    }
    matches!(
        s.block().info().kind,
        K::FurnaceBlock
            | K::BlastFurnaceBlock
            | K::SmokerBlock
            | K::BrewingStandBlock
            | K::CakeBlock
            | K::CandleCakeBlock
            | K::CaveVinesBlock
            | K::CaveVinesPlantBlock
            | K::ComparatorBlock
            | K::RepeaterBlock
            | K::CraftingTableBlock
            | K::CrafterBlock
            | K::FenceGateBlock
            | K::EnderChestBlock
            | K::LecternBlock
            | K::BedBlock
            | K::AnvilBlock
            | K::ButtonBlock
            | K::BarrelBlock
            | K::BeaconBlock
            | K::ShulkerBoxBlock
            | K::GrindstoneBlock
            | K::CommandBlock
            | K::DoorBlock
            | K::WeatheringCopperDoorBlock
            | K::TrapDoorBlock
            | K::WeatheringCopperTrapDoorBlock
            | K::StructureBlock
            | K::JigsawBlock
            | K::TestBlock
            | K::TestInstanceBlock
            | K::DispenserBlock
            | K::DropperBlock
            | K::BellBlock
            | K::ChiseledBookShelfBlock
            | K::DaylightDetectorBlock
            | K::CartographyTableBlock
            | K::ChestBlock
            | K::TrappedChestBlock
            | K::CopperChestBlock
            | K::WeatheringCopperChestBlock
            | K::ComposterBlock
            | K::DragonEggBlock
            | K::DecoratedPotBlock
            | K::HopperBlock
            | K::EnchantingTableBlock
            | K::FlowerPotBlock
            | K::SmithingTableBlock
            | K::JukeboxBlock
            | K::LightBlock
            | K::LeverBlock
            | K::LoomBlock
            | K::NoteBlock
            | K::SweetBerryBushBlock
            | K::RespawnAnchorBlock
            | K::StandingSignBlock
            | K::WallSignBlock
            | K::CeilingHangingSignBlock
            | K::WallHangingSignBlock
            | K::StonecutterBlock
    )
}

/// The attack cooldown bar of the crosshair (Geyser's idea): ten dots, dark for the charge.
fn cooldown_text(progress: f64) -> String {
    let tenths = crate::num::f32_to_i32(crate::num::f32_of(progress.clamp(0.0, 1.0) * 10.0));
    let dark = usize::try_from(tenths.clamp(0, 10)).unwrap_or(0);
    let mut s = String::with_capacity(40);
    s.push_str("§8");
    s.extend(std::iter::repeat_n('˙', dark));
    s.push_str("§7");
    s.extend(std::iter::repeat_n('˙', 10usize.saturating_sub(dark)));
    s
}

impl Session {
    fn held(&self, slot: usize) -> u16 {
        self.inv.slots.get(slot).map_or(0, |s| s.stack.item)
    }

    fn main_hand_item(&self) -> u16 {
        self.held(36 + usize::from(self.inv.selected))
    }

    // ---- Attack cooldown ----------------------------------------------------------------

    /// The Java attack strength starts again (attack, swing, other item).
    pub(super) fn reset_attack_strength(&mut self) {
        self.combat.last_hit = self.combat.ticks;
    }

    /// One client tick: the cooldown indicator, the camera and late camera clears.
    pub(super) fn combat_tick(&mut self) {
        self.combat.ticks = self.combat.ticks.wrapping_add(1);
        self.combat.stabbed = false;
        if std::mem::take(&mut self.combat.camera_clear) {
            self.send(id::CAMERA_INSTRUCTION, &bp::camera_clear());
        }
        self.camera_tick();
        let Some(w) = &self.world else {
            return;
        };
        let speed = self.combat.attack_speed;
        let progress = if w.game_mode == GameMode::Spectator || speed <= 0.0 || speed > 20.0 {
            // Above 20 a plugin turned the cooldown off (as Geyser assumes).
            1.0
        } else {
            let since = self.combat.ticks.saturating_sub(self.combat.last_hit);
            // `getAttackStrengthScale(0.5)`.
            let since = f64::from(u32::try_from(since).unwrap_or(u32::MAX));
            ((since + 0.5) * speed / 20.0).clamp(0.0, 1.0)
        };
        if progress < 1.0 {
            if !self.combat.times_ours {
                self.combat.times_ours = true;
                self.send(id::SET_TITLE, &bp::set_title(5, "", [0, 1000, 0]));
            }
            self.send(id::SET_TITLE, &bp::set_title(2, " ", [0; 3]));
            let text = cooldown_text(progress);
            self.send(id::SET_TITLE, &bp::set_title(3, &text, [0; 3]));
            self.combat.cooldown_shown = true;
        } else if std::mem::take(&mut self.combat.cooldown_shown) {
            self.send(id::SET_TITLE, &bp::set_title(0, "", [0; 3]));
        }
    }

    /// A server title or subtitle: the server's times first if the cooldown changed them.
    pub(super) fn server_title(&mut self) {
        if std::mem::take(&mut self.combat.times_ours) {
            let t = self.combat.title_times;
            self.send(id::SET_TITLE, &bp::set_title(5, "", t));
        }
    }

    /// `set_titles_animation` (`None`: `clear_titles` with reset).
    pub(super) fn server_title_times(&mut self, times: Option<[i32; 3]>) {
        self.combat.title_times = times.unwrap_or(TITLE_TIMES);
        self.combat.times_ours = false;
    }

    // ---- Attacks and stabs --------------------------------------------------------------

    /// A spear's attack: Java stabs (`STAB`) with a `piercing_weapon` in the main hand
    /// instead of attacking the target, once per tick.
    pub(super) fn try_stab(&mut self) -> bool {
        let item = self.main_hand_item();
        if item == 0 || ItemId(item).info().piercing_weapon.is_none() {
            return false;
        }
        if !std::mem::take(&mut self.combat.stabbed) {
            self.dig(DigAction::Stab, [0; 3], 0);
            self.reset_attack_strength();
        }
        self.combat.stabbed = true;
        true
    }

    // ---- Off hand -----------------------------------------------------------------------

    /// After a main-hand use on a block: whether the off hand may follow.
    pub(super) fn offhand_after_block_use(
        &mut self,
        sequence: i32,
        pos: [i32; 3],
        face: i32,
        click: [f32; 3],
    ) {
        self.combat.offhand =
            (self.held(45) != 0 && passive(self.main_hand_item())).then_some(OffhandUse {
                sequence,
                pos,
                face,
                click,
                state: None,
                consumed: false,
            });
    }

    /// A use of the item in the air: the off hand follows a passive main hand.
    pub(super) fn offhand_after_use(&mut self, yaw: f32, pitch: f32) {
        if self.held(45) == 0 || !passive(self.main_hand_item()) {
            return;
        }
        let sequence = self.next_sequence();
        self.java_send(&psb::UseItem {
            hand: Hand::OffHand,
            sequence,
            y_rot: yaw,
            x_rot: pitch,
        });
    }

    /// A block update: the state of the block a pending off-hand use was on.
    pub(super) fn offhand_block(&mut self, pos: [i32; 3], state: u32) {
        if let Some(u) = &mut self.combat.offhand
            && u.pos == pos
            && u.state.is_none()
        {
            u.state = Some(state);
        }
    }

    /// The server opened a screen or an editor.
    pub(super) fn offhand_consumed(&mut self) {
        if let Some(u) = &mut self.combat.offhand {
            u.consumed = true;
        }
    }

    /// `block_changed_ack`: the main-hand use is done; the off hand uses the block if the main
    /// hand passed (no screen, the block does nothing without an item or the player sneaks).
    pub(super) fn offhand_ack(&mut self, sequence: i32) {
        let Some(u) = self.combat.offhand else {
            return;
        };
        if sequence < u.sequence {
            return;
        }
        self.combat.offhand = None;
        let Some(state) = u.state else {
            return;
        };
        let Some(w) = &self.world else {
            return;
        };
        let (sneaking, yaw, pitch) = (w.sneaking, w.yaw, w.pitch);
        if u.consumed || (!sneaking && interactive(state)) {
            return;
        }
        let sequence = self.next_sequence();
        self.java_send(&psb::UseItemOn {
            hand: Hand::OffHand,
            pos: BlockPos {
                x: u.pos[0],
                y: u.pos[1],
                z: u.pos[2],
            },
            face: u.face,
            cursor_x: u.click[0],
            cursor_y: u.click[1],
            cursor_z: u.click[2],
            inside: false,
            world_border_hit: false,
            sequence,
        });
        // A block item placed itself; other items get their use like on Java.
        if ItemId(self.held(45)).info().block == u16::MAX {
            let sequence = self.next_sequence();
            self.java_send(&psb::UseItem {
                hand: Hand::OffHand,
                sequence,
                y_rot: yaw,
                x_rot: pitch,
            });
        }
    }

    // ---- Attributes ---------------------------------------------------------------------

    /// An attribute of the own player Bedrock has no attribute for.
    pub(super) fn own_extra_attribute(&mut self, name: &str, value: f64) {
        match name {
            "minecraft:attack_speed" => self.combat.attack_speed = value,
            "minecraft:jump_strength" => {
                self.combat.jump_strength = value;
                self.update_jump();
            }
            "minecraft:gravity" => {
                let weightless = value.abs() < 1e-6;
                if weightless != self.combat.weightless {
                    self.combat.weightless = weightless;
                    self.send_own_flags();
                }
            }
            _ => {}
        }
    }

    /// The Java Jump Boost of the own player (`None`: removed). Returns whether the effect
    /// is shown by [`Self::update_jump`] instead.
    pub(super) fn own_jump_boost(&mut self, boost: Option<(i32, i32)>) -> bool {
        self.combat.jump_boost = boost;
        self.update_jump();
        self.combat.shown_boost.is_some()
    }

    /// Bedrock jumps with 0.42 plus Jump Boost: a raised `jump_strength` becomes Jump Boost
    /// levels, a jump strength of 0 locks jumping.
    fn update_jump(&mut self) {
        let js = self.combat.jump_strength;
        let locks = if js < 0.01 {
            self.combat.locks | bp::LOCK_JUMP
        } else {
            self.combat.locks & !bp::LOCK_JUMP
        };
        if locks != self.combat.locks {
            self.combat.locks = locks;
            self.send(id::UPDATE_CLIENT_INPUT_LOCKS, &bp::input_locks(locks));
        }
        let boost_power = self.combat.jump_boost.map_or(0.0, |(a, _)| {
            JUMP_BOOST_STEP * f64::from(a.saturating_add(1))
        });
        let extra = js - JUMP_STRENGTH;
        let shown = if extra > JUMP_BOOST_STEP / 2.0 {
            let levels = ((extra + boost_power) / JUMP_BOOST_STEP)
                .round()
                .clamp(1.0, 255.0);
            Some(crate::num::f32_to_i32(crate::num::f32_of(levels)).saturating_sub(1))
        } else {
            None
        };
        let real = self.combat.jump_boost;
        if shown == self.combat.shown_boost && shown.is_some() {
            return;
        }
        let was_shown = self.combat.shown_boost.is_some();
        self.combat.shown_boost = shown;
        let Some(bedrock) = crate::entity::effect_id("minecraft:jump_boost") else {
            return;
        };
        let own = self.world.as_ref().map_or(0, |w| rid(w.entity_id));
        let body = match (shown, real) {
            (Some(a), real) => {
                let duration = real.map_or(i32::MAX, |(_, d)| d);
                let event = if was_shown { 2 } else { 1 };
                bp::mob_effect(own, event, bedrock, a, false, duration)
            }
            (None, Some((a, d))) if was_shown => bp::mob_effect(own, 2, bedrock, a, false, d),
            (None, None) if was_shown => bp::mob_effect(own, 3, bedrock, 0, false, 0),
            _ => return,
        };
        self.send(id::MOB_EFFECT, &body);
    }

    /// The `scale` attribute of an entity: Bedrock's scale (players also get a box).
    pub(super) fn entity_scale(&mut self, java: i32, scale: f32) {
        let scale = scale.clamp(0.0625, 16.0);
        let known = (scale - 1.0).abs() > 1e-4 || self.combat.scaled.contains_key(&java);
        if !known {
            return;
        }
        if (scale - 1.0).abs() > 1e-4 {
            self.combat.scaled.insert(java, scale);
        } else {
            self.combat.scaled.remove(&java);
        }
        if self.world.as_ref().is_some_and(|w| w.java_id == java) {
            self.send_own_box();
            return;
        }
        let player = self.world.as_ref().is_some_and(|w| {
            w.entities
                .get(&java)
                .is_some_and(|e| e.kind == Kind::Player)
        });
        let mut m = bp::Metadata::default().float(meta::SCALE, scale);
        if player {
            m = m
                .float(meta::WIDTH, 0.6 * scale)
                .float(meta::HEIGHT, 1.8 * scale);
        }
        let runtime = self.actor(java);
        self.send(id::SET_ACTOR_DATA, &bp::set_actor_data(runtime, &m));
    }

    /// The own player's scale and collision box: the box of its Java pose
    /// (`Avatar.POSES`). Bedrock moves the own player with the box it was told last and keeps
    /// the small dying box after a respawn, so a missing box lets it walk into blocks the
    /// server then rejects.
    pub(super) fn send_own_box(&mut self) {
        let Some(w) = &self.world else {
            return;
        };
        let scale = self.combat.scaled.get(&w.java_id).copied().unwrap_or(1.0);
        let (width, height) = match w.me.pose {
            entity::POSE_SLEEPING | entity::POSE_DYING => (0.2, 0.2),
            entity::POSE_FALL_FLYING | entity::POSE_SWIMMING | entity::POSE_SPIN_ATTACK => {
                (0.6 * scale, 0.6 * scale)
            }
            entity::POSE_CROUCHING => (0.6 * scale, 1.5 * scale),
            _ => (0.6 * scale, 1.8 * scale),
        };
        let m = bp::Metadata::default()
            .float(meta::SCALE, scale)
            .float(meta::WIDTH, width)
            .float(meta::HEIGHT, height);
        let runtime = rid(w.entity_id);
        self.send(id::SET_ACTOR_DATA, &bp::set_actor_data(runtime, &m));
    }

    /// An entity left: its scale and shoulder parrots go.
    pub(super) fn combat_entity_removed(&mut self, java: i32) {
        self.combat.scaled.remove(&java);
        self.rocket_attached(java, None);
        self.shoulder_parrot(java, true, None);
        self.shoulder_parrot(java, false, None);
        if self.combat.camera == Some(java) {
            self.stop_camera();
        }
    }

    /// The world was reset: the client dropped every actor.
    pub(super) fn combat_world_reset(&mut self) {
        self.combat.scaled.clear();
        self.combat.rockets.clear();
        self.combat.parrots.clear();
        if self.combat.camera.is_some() {
            self.stop_camera();
        }
        self.combat.offhand = None;
    }

    // ---- Firework boost ------------------------------------------------------------------

    /// A firework rocket boosts `target` (`None`: nothing, or the rocket is gone). Java moves
    /// the gliding player while the rocket lives; Bedrock predicts the glide itself and needs
    /// the boost as a movement effect (long, ended when the last rocket goes, like Geyser).
    pub(super) fn rocket_attached(&mut self, rocket: i32, target: Option<i32>) {
        let own = self.world.as_ref().map(|w| w.java_id);
        let was_empty = self.combat.rockets.is_empty();
        if target.is_some() && target == own {
            self.combat.rockets.insert(rocket);
        } else if !self.combat.rockets.remove(&rocket) {
            return;
        }
        let duration = match (was_empty, self.combat.rockets.is_empty()) {
            (true, false) => ROCKET_BOOST_TICKS,
            (false, true) => 0,
            _ => return,
        };
        let me = self.world.as_ref().map_or(0, |w| rid(w.entity_id));
        self.send(
            id::MOVEMENT_EFFECT,
            &bp::movement_effect(me, 0, duration, self.combat.client_tick),
        );
    }

    // ---- Shoulder parrots ---------------------------------------------------------------

    /// A parrot on a player's shoulder (`variant`, `None`: gone). Java draws it as part of
    /// the player; Bedrock needs a parrot riding the player.
    pub(super) fn shoulder_parrot(&mut self, java: i32, left: bool, variant: Option<i32>) {
        let existing = self.combat.parrots.get(&(java, left)).copied();
        match (variant, existing) {
            (None, Some(parrot)) => {
                self.combat.parrots.remove(&(java, left));
                self.send(id::REMOVE_ACTOR, &bp::remove_actor(parrot));
            }
            (Some(variant), None) => {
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
                self.combat.next_parrot = self.combat.next_parrot.wrapping_add(1) & 0x00ff_ffff;
                let parrot = PARROT_BASE.saturating_add(i64::from(self.combat.next_parrot));
                self.combat.parrots.insert((java, left), parrot);
                let offset = if left { 0.4 } else { -0.4 };
                let m = bp::Metadata::default()
                    .long(meta::FLAGS, bp::entity_flags(false, false))
                    .int(meta::VARIANT, variant)
                    .vec3(meta::SEAT_OFFSET, [offset, -0.22, -0.1])
                    .byte(meta::SEAT_LOCK_RIDER_ROTATION, 1);
                let body = bp::add_actor(
                    self.version,
                    parrot,
                    "minecraft:parrot",
                    f3(pos),
                    [0.0; 3],
                    0.0,
                    0.0,
                    0.0,
                    &m,
                );
                self.send(id::ADD_ACTOR, &body);
                let player = i64::try_from(self.actor(java)).unwrap_or(0);
                let kind = if left { 1 } else { 2 };
                self.send(
                    id::SET_ACTOR_LINK,
                    &bp::set_actor_link(player, parrot, kind, true),
                );
            }
            _ => {}
        }
    }

    // ---- Spectator camera ---------------------------------------------------------------

    /// `set_camera`: the view of another entity (spectators), or the own one again.
    pub(super) fn java_set_camera(&mut self, java: i32) {
        let other = self
            .world
            .as_ref()
            .is_some_and(|w| w.java_id != java && w.entities.contains_key(&java));
        // The camera instructions have the 1.26.60 layout.
        if !other || self.version.before_26_60() {
            self.stop_camera();
            return;
        }
        if !std::mem::replace(&mut self.combat.presets_sent, true) {
            self.send(id::CAMERA_PRESETS, &bp::camera_presets());
        }
        self.combat.camera = Some(java);
        self.combat.camera_clear = false;
        self.camera_tick();
    }

    fn stop_camera(&mut self) {
        if self.combat.camera.take().is_some() {
            self.send(
                id::CAMERA_INSTRUCTION,
                &bp::camera_set(bp::camera::FIRST_PERSON, None),
            );
            self.combat.camera_clear = true;
        }
    }

    /// The camera follows its entity's eyes.
    fn camera_tick(&mut self) {
        let Some(java) = self.combat.camera else {
            return;
        };
        let Some(e) = self.world.as_ref().and_then(|w| w.entities.get(&java)) else {
            self.stop_camera();
            return;
        };
        let eye = if e.kind == Kind::Player {
            EYE
        } else {
            let name = super::play::java_type_name(e.java_type);
            soulshale_data::entity::EntityTypeId::by_name(name)
                .map_or(EYE, |t| f64::from(t.info().eye_height))
        };
        let pos = f3([e.pos[0], e.pos[1] + eye, e.pos[2]]);
        let rot = [e.pitch, e.head_yaw];
        self.send(
            id::CAMERA_INSTRUCTION,
            &bp::camera_set(bp::camera::FREE, Some((pos, rot, 0.1))),
        );
    }

    /// The radius the client gets: its own, at most the server's view distance.
    pub(super) fn effective_radius(&self) -> i32 {
        self.combat
            .server_radius
            .map_or(self.chunk_radius, |r| self.chunk_radius.min(r.max(2)))
    }

    /// The own player's look at a point or an entity (`player_look_at`).
    pub(super) fn java_look_at(
        &mut self,
        l: &soulshale_protocol::packets::play::clientbound::PlayerLookAt,
    ) {
        let Some(w) = &self.world else {
            return;
        };
        let mut target = [l.x, l.y, l.z];
        if let Some(t) = l.entity
            && let Some(e) = w.entities.get(&t.entity_id)
        {
            let height = if e.kind == Kind::Player {
                EYE
            } else {
                soulshale_data::entity::EntityTypeId::by_name(super::play::java_type_name(
                    e.java_type,
                ))
                .map_or(0.0, |i| f64::from(i.info().eye_height))
            };
            target = [
                e.pos[0],
                e.pos[1] + if t.anchor == 1 { height } else { 0.0 },
                e.pos[2],
            ];
        }
        let origin_y = w.pos[1] + if l.from_anchor == 1 { EYE } else { 0.0 };
        let (dx, dy, dz) = (
            target[0] - w.pos[0],
            target[1] - origin_y,
            target[2] - w.pos[2],
        );
        let horizontal = (dx * dx + dz * dz).sqrt();
        let pitch = crate::num::f32_of(-dy.atan2(horizontal).to_degrees());
        let yaw = crate::num::f32_of(dz.atan2(dx).to_degrees() - 90.0);
        let pos = w.pos;
        if let Some(w) = &mut self.world {
            w.yaw = yaw;
            w.pitch = pitch;
        }
        self.send_own_position(pos);
    }

    /// The flags of the own player again (gravity changed).
    fn send_own_flags(&mut self) {
        let Some(w) = &self.world else {
            return;
        };
        let runtime = rid(w.entity_id);
        let mut flags = super::play::own_actor_flags(&w.me);
        if self.combat.weightless {
            flags &= !(1i64 << meta::FLAG_HAS_GRAVITY);
        }
        let m = bp::Metadata::default().long(meta::FLAGS, flags);
        self.send(id::SET_ACTOR_DATA, &bp::set_actor_data(runtime, &m));
    }
}
