//! The Java scoreboard sidebar as a Bedrock sidebar objective, the below-name objective as the
//! line under player name tags, teams as the colours, prefixes
//! and suffixes of player name tags, plus entity teleports and the own movement speed.

use rustc_hash::FxHashMap;
use vanillite_protocol::codec::{Decode, Reader as JReader};
use vanillite_protocol::packets::play::clientbound::{self as pcb, relative};

use super::Session;
use crate::packets::{self as bp, id};

/// Most objectives and scores per objective kept (the server's own limits are far below).
const MAX_OBJECTIVES: usize = 256;
const MAX_SCORES: usize = 1024;
/// Java `DisplaySlot.SIDEBAR` and `BELOW_NAME`.
const SIDEBAR: i32 = 1;
const BELOW_NAME: i32 = 2;

#[derive(Debug, Default)]
struct Objective {
    display: String,
    /// Owner -> score, shown name and Bedrock entry id.
    scores: FxHashMap<String, (i32, Option<String>, i64)>,
}

/// The Java objectives and which one the sidebar shows.
#[derive(Debug, Default)]
pub(super) struct Scoreboard {
    objectives: FxHashMap<String, Objective>,
    sidebar: Option<String>,
    /// The objective shown under players' name tags.
    below_name: Option<String>,
    next_entry: i64,
}

/// Most teams and team members kept.
const MAX_TEAMS: usize = 1024;
const MAX_MEMBERS: usize = 1 << 16;

/// One Java team: what it adds to its members' name tags.
#[derive(Debug, Default, Clone)]
struct Team {
    prefix: String,
    suffix: String,
    /// `ChatFormatting` id of the name colour (0-15).
    color: Option<i32>,
    /// `Team.Visibility` id of the name tags.
    visibility: i32,
}

/// The Java teams and their members (player names).
#[derive(Debug, Default)]
pub(super) struct Teams {
    teams: FxHashMap<String, Team>,
    member_of: FxHashMap<String, String>,
}

impl Team {
    fn from(p: &pcb::TeamParameters) -> Team {
        Team {
            prefix: p.prefix.plain(),
            suffix: p.suffix.plain(),
            color: p.color.filter(|c| (0..16).contains(c)),
            visibility: p.nametag_visibility,
        }
    }
}

impl Session {
    /// The name tag of a player: team prefix, colour and suffix, empty when the team hides it
    /// from this player. `None` without a team.
    pub(super) fn team_name(&self, name: &str) -> Option<String> {
        let team_name = self.teams.member_of.get(name)?;
        let team = self.teams.teams.get(team_name)?;
        let own = self.teams.member_of.get(&self.name) == Some(team_name);
        // `Team.Visibility`: always, never, hide for other teams, hide for own team.
        let hidden = match team.visibility {
            1 => true,
            2 => !own,
            3 => own,
            _ => false,
        };
        if hidden {
            return Some(String::new());
        }
        let color = team
            .color
            .and_then(|c| b"0123456789abcdef".get(usize::try_from(c).ok()?))
            .map(|&c| format!("\u{a7}{}", char::from(c)))
            .unwrap_or_default();
        let reset = if team.color.is_some() { "\u{a7}r" } else { "" };
        Some(format!(
            "{}{color}{name}{reset}{}",
            team.prefix, team.suffix
        ))
    }

    /// Sends the name tags of the player entities named in `names` again.
    fn refresh_name_tags(&mut self, names: &[String]) {
        let Some(w) = &self.world else {
            return;
        };
        let targets: Vec<(i32, String)> = w
            .entities
            .iter()
            .filter(|(_, e)| e.kind == super::Kind::Player && e.uuid != 0)
            .filter_map(|(&id, e)| {
                let name = w.names.get(&e.uuid)?;
                names.contains(name).then(|| (id, name.clone()))
            })
            .collect();
        for (java, name) in targets {
            let tag = self.team_name(&name).unwrap_or(name);
            let m = bp::Metadata::default().string(bp::meta::NAME, &tag);
            let runtime = self.actor(java);
            self.send(id::SET_ACTOR_DATA, &bp::set_actor_data(runtime, &m));
        }
    }

    /// The line under the name tag of a player entity: its score and the objective's name
    /// (Java shows 0 without a score), empty without a `below_name` objective.
    fn below_name_line(&self, name: &str) -> String {
        let board = &self.scoreboard;
        let Some(o) = board
            .below_name
            .as_deref()
            .and_then(|n| board.objectives.get(n))
        else {
            return String::new();
        };
        let score = o.scores.get(name).map_or(0, |s| s.0);
        format!("{score} \u{a7}r{}", o.display)
    }

    /// Sends the below-name line of one player entity.
    pub(super) fn below_name_of(&mut self, java: i32) {
        if self.scoreboard.below_name.is_none() {
            return;
        }
        let Some(name) = self.world.as_ref().and_then(|w| {
            let e = w.entities.get(&java)?;
            w.names.get(&e.uuid).cloned()
        }) else {
            return;
        };
        let line = self.below_name_line(&name);
        let m = bp::Metadata::default().string(bp::meta::SCORE, &line);
        let runtime = self.actor(java);
        self.send(id::SET_ACTOR_DATA, &bp::set_actor_data(runtime, &m));
    }

    /// Sends the below-name lines of the player entities named in `names` (`None`: all; the
    /// own player too, whose line shows to nobody but keeps the client's state like Java's).
    fn refresh_below_names(&mut self, names: Option<&str>) {
        let Some(w) = &self.world else {
            return;
        };
        let mut targets: Vec<(i32, String)> = w
            .entities
            .iter()
            .filter(|(_, e)| e.kind == super::Kind::Player && e.uuid != 0)
            .filter_map(|(&id, e)| {
                let name = w.names.get(&e.uuid)?;
                names.is_none_or(|n| n == name).then(|| (id, name.clone()))
            })
            .collect();
        if names.is_none_or(|n| n == self.name) {
            targets.push((w.java_id, self.name.clone()));
        }
        for (java, name) in targets {
            let line = self.below_name_line(&name);
            let m = bp::Metadata::default().string(bp::meta::SCORE, &line);
            let runtime = self.actor(java);
            self.send(id::SET_ACTOR_DATA, &bp::set_actor_data(runtime, &m));
        }
    }

    /// `set_player_team`: a team added, changed or removed, or members joining or leaving.
    pub(super) fn java_team(&mut self, t: pcb::SetPlayerTeam) {
        let teams = &mut self.teams;
        let changed: Vec<String> = match t.action {
            pcb::TeamAction::Add(p, members) => {
                if teams.teams.len() >= MAX_TEAMS && !teams.teams.contains_key(&t.name) {
                    return;
                }
                teams.teams.insert(t.name.clone(), Team::from(&p));
                for m in &members {
                    if teams.member_of.len() < MAX_MEMBERS {
                        teams.member_of.insert(m.clone(), t.name.clone());
                    }
                }
                members
            }
            pcb::TeamAction::Remove => {
                teams.teams.remove(&t.name);
                let gone: Vec<String> = teams
                    .member_of
                    .iter()
                    .filter(|(_, team)| **team == t.name)
                    .map(|(m, _)| m.clone())
                    .collect();
                for m in &gone {
                    teams.member_of.remove(m);
                }
                gone
            }
            pcb::TeamAction::Change(p) => {
                let Some(team) = teams.teams.get_mut(&t.name) else {
                    return;
                };
                *team = Team::from(&p);
                teams
                    .member_of
                    .iter()
                    .filter(|(_, team)| **team == t.name)
                    .map(|(m, _)| m.clone())
                    .collect()
            }
            pcb::TeamAction::Join(members) => {
                if !teams.teams.contains_key(&t.name) {
                    return;
                }
                for m in &members {
                    if teams.member_of.len() < MAX_MEMBERS || teams.member_of.contains_key(m) {
                        teams.member_of.insert(m.clone(), t.name.clone());
                    }
                }
                members
            }
            pcb::TeamAction::Leave(members) => {
                for m in &members {
                    if teams.member_of.get(m) == Some(&t.name) {
                        teams.member_of.remove(m);
                    }
                }
                members
            }
        };
        // The own team decides what the other teams' visibility rules show.
        if changed.contains(&self.name) {
            let all: Vec<String> = self.teams.member_of.keys().cloned().collect();
            self.refresh_name_tags(&all);
        } else {
            self.refresh_name_tags(&changed);
        }
    }

    /// Shows the sidebar objective again (after a removal or a new objective).
    fn redraw_sidebar(&mut self, previous: Option<&str>) {
        if let Some(old) = previous {
            self.send(id::REMOVE_OBJECTIVE, &bp::remove_objective(old));
        }
        let board = &self.scoreboard;
        let Some((name, o)) = board
            .sidebar
            .as_deref()
            .and_then(|n| Some((n, board.objectives.get(n)?)))
        else {
            return;
        };
        let display = bp::set_display_objective("sidebar", name, &o.display);
        let scores = bp::set_score(
            o.scores
                .iter()
                .map(|(owner, (score, shown, entry))| {
                    (*entry, name, *score, shown.as_deref().unwrap_or(owner))
                })
                .collect::<Vec<_>>()
                .into_iter(),
        );
        self.send(id::SET_DISPLAY_OBJECTIVE, &display);
        self.send(id::SET_SCORE, &scores);
    }

    /// `set_objective`, `set_display_objective`, `set_score` and `reset_score`.
    pub(super) fn java_scoreboard(&mut self, packet: i32, r: &mut JReader<'_>) {
        use vanillite_protocol::ids::play::clientbound as ids;
        let shown = self.scoreboard.sidebar.clone();
        let below = self.scoreboard.below_name.clone();
        // The below-name lines to send again: Some(None) = all players.
        let mut below_refresh: Option<Option<String>> = None;
        let board = &mut self.scoreboard;
        let redraw = match packet {
            ids::SET_OBJECTIVE => {
                let Ok(p) = pcb::SetObjective::decode(r) else {
                    return;
                };
                let sidebar = shown.as_deref() == Some(p.name.as_str());
                if below.as_deref() == Some(p.name.as_str()) {
                    below_refresh = Some(None);
                }
                match p.action {
                    pcb::ObjectiveAction::Add(params) | pcb::ObjectiveAction::Change(params) => {
                        if board.objectives.len() >= MAX_OBJECTIVES
                            && !board.objectives.contains_key(&p.name)
                        {
                            return;
                        }
                        board.objectives.entry(p.name).or_default().display =
                            params.display_name.plain();
                    }
                    pcb::ObjectiveAction::Remove => {
                        board.objectives.remove(&p.name);
                        if sidebar {
                            board.sidebar = None;
                        }
                        if below.as_deref() == Some(p.name.as_str()) {
                            board.below_name = None;
                        }
                    }
                }
                sidebar
            }
            ids::SET_DISPLAY_OBJECTIVE => {
                let Ok(d) = pcb::SetDisplayObjective::decode(r) else {
                    return;
                };
                let objective = (!d.objective.is_empty()).then_some(d.objective);
                match d.slot {
                    SIDEBAR => {
                        board.sidebar = objective;
                        true
                    }
                    BELOW_NAME => {
                        board.below_name = objective;
                        below_refresh = Some(None);
                        false
                    }
                    _ => return,
                }
            }
            ids::SET_SCORE => {
                let Ok(s) = pcb::SetScore::decode(r) else {
                    return;
                };
                let next = board.next_entry.saturating_add(1);
                let Some(o) = board.objectives.get_mut(&s.objective) else {
                    return;
                };
                if o.scores.len() >= MAX_SCORES && !o.scores.contains_key(&s.owner) {
                    return;
                }
                let shown_name = s.display.map(|c| c.plain());
                let entry = match o.scores.get(&s.owner) {
                    Some(e) => e.2,
                    None => {
                        board.next_entry = next;
                        next
                    }
                };
                o.scores
                    .insert(s.owner.clone(), (s.score, shown_name.clone(), entry));
                if below.as_deref() == Some(s.objective.as_str()) {
                    below_refresh = Some(Some(s.owner.clone()));
                }
                if shown.as_deref() == Some(s.objective.as_str()) {
                    let name = shown_name.as_deref().unwrap_or(&s.owner);
                    let body =
                        bp::set_score([(entry, s.objective.as_str(), s.score, name)].into_iter());
                    self.send(id::SET_SCORE, &body);
                }
                false
            }
            ids::RESET_SCORE => {
                let Ok(s) = pcb::ResetScore::decode(r) else {
                    return;
                };
                let mut hit = false;
                for (name, o) in &mut board.objectives {
                    if s.objective.as_ref().is_none_or(|n| n == name)
                        && o.scores.remove(&s.owner).is_some()
                    {
                        hit |= shown.as_deref() == Some(name.as_str());
                        if below.as_deref() == Some(name.as_str()) {
                            below_refresh = Some(Some(s.owner.clone()));
                        }
                    }
                }
                hit
            }
            _ => false,
        };
        if redraw {
            self.redraw_sidebar(shown.as_deref());
        }
        if let Some(names) = below_refresh {
            self.refresh_below_names(names.as_deref());
        }
    }

    /// `teleport_entity`.
    pub(super) fn java_teleport_entity(&mut self, r: &mut JReader<'_>) {
        let Ok(t) = pcb::TeleportEntity::decode(r) else {
            return;
        };
        let Some(e) = self
            .world
            .as_mut()
            .and_then(|w| w.entities.get_mut(&t.entity_id))
        else {
            return;
        };
        let rel = |bit: i32| t.relatives & bit != 0;
        let p = &t.change.position;
        for (i, (v, bit)) in [(p.x, relative::X), (p.y, relative::Y), (p.z, relative::Z)]
            .into_iter()
            .enumerate()
        {
            if let Some(c) = e.pos.get_mut(i) {
                *c = if rel(bit) { *c + v } else { v };
            }
        }
        e.yaw = if rel(relative::Y_ROT) {
            e.yaw + t.change.y_rot
        } else {
            t.change.y_rot
        };
        e.pitch = if rel(relative::X_ROT) {
            e.pitch + t.change.x_rot
        } else {
            t.change.x_rot
        };
        e.head_yaw = e.yaw;
        self.send_entity_move(t.entity_id, t.on_ground, true);
    }

    /// `update_attributes` of the own player: the movement speed without the sprint bonus
    /// (Bedrock adds it itself).
    pub(super) fn java_attributes(&mut self, r: &mut JReader<'_>) {
        let Some(w) = &self.world else {
            return;
        };
        let (own, java_id) = (w.entity_id, w.java_id);
        let Ok(entity) = r.varint() else {
            return;
        };
        let attributes = vanillite_data::registry::Registry::by_name("minecraft:attribute");
        let name_of = |id: i32| {
            u16::try_from(id)
                .ok()
                .and_then(|i| attributes.and_then(|a| a.name(i)))
                .unwrap_or("")
        };
        if entity != java_id {
            // Other entities: their size, and what the client predicts of a mount.
            let Ok(n) = r.varint() else {
                return;
            };
            for _ in 0..n.clamp(0, 64) {
                let Some((attribute, value)) = read_attribute(r) else {
                    return;
                };
                match name_of(attribute) {
                    "minecraft:scale" => self.entity_scale(entity, crate::num::f32_of(value)),
                    name @ ("minecraft:movement_speed"
                    | "minecraft:jump_strength"
                    | "minecraft:max_health") => {
                        self.mount_attribute(entity, name, crate::num::f32_of(value));
                    }
                    _ => {}
                }
            }
            return;
        }
        let speed_id = attributes
            .and_then(|a| a.id("minecraft:movement_speed"))
            .map(i32::from);
        let max_health_id = attributes
            .and_then(|a| a.id("minecraft:max_health"))
            .map(i32::from);
        let Ok(n) = r.varint() else {
            return;
        };
        for _ in 0..n.clamp(0, 64) {
            let (Ok(attribute), Ok(base), Ok(modifiers)) = (r.varint(), r.f64(), r.varint()) else {
                return;
            };
            let (mut add, mut base_mul, mut total_mul) = (0.0f64, 0.0f64, 1.0f64);
            for _ in 0..modifiers.clamp(0, 256) {
                let (Ok(modifier), Ok(amount), Ok(op)) = (r.string(32767), r.f64(), r.u8()) else {
                    return;
                };
                if modifier == "minecraft:sprinting" {
                    continue;
                }
                match op {
                    0 => add += amount,
                    1 => base_mul += amount,
                    _ => total_mul *= 1.0 + amount,
                }
            }
            match name_of(attribute) {
                "minecraft:scale" => {
                    let value = (base + add) * (1.0 + base_mul) * total_mul;
                    self.entity_scale(java_id, crate::num::f32_of(value));
                }
                name @ ("minecraft:attack_speed"
                | "minecraft:jump_strength"
                | "minecraft:gravity") => {
                    let value = (base + add) * (1.0 + base_mul) * total_mul;
                    self.own_extra_attribute(name, value);
                }
                _ => {}
            }
            if Some(attribute) == max_health_id {
                let value = (base + add) * (1.0 + base_mul) * total_mul;
                let value = crate::num::f32_of(value.clamp(1.0, 1024.0));
                if let Some(w) = &mut self.world {
                    w.max_health = value;
                }
            }
            if Some(attribute) == speed_id {
                let value = (base + add) * (1.0 + base_mul) * total_mul;
                let value = crate::num::f32_of(value.clamp(0.0, 1024.0));
                self.send(
                    id::UPDATE_ATTRIBUTES,
                    &bp::update_movement_speed(super::rid(own), value, 0),
                );
            }
        }
    }
}

/// One attribute of `update_attributes`: its id and value (base with the modifiers).
fn read_attribute(r: &mut JReader<'_>) -> Option<(i32, f64)> {
    let (attribute, base, modifiers) = (r.varint().ok()?, r.f64().ok()?, r.varint().ok()?);
    let (mut add, mut base_mul, mut total_mul) = (0.0f64, 0.0f64, 1.0f64);
    for _ in 0..modifiers.clamp(0, 256) {
        let (_, amount, op) = (r.string(32767).ok()?, r.f64().ok()?, r.u8().ok()?);
        match op {
            0 => add += amount,
            1 => base_mul += amount,
            _ => total_mul *= 1.0 + amount,
        }
    }
    Some((attribute, (base + add) * (1.0 + base_mul) * total_mul))
}

impl Session {
    /// `block_entity_data`: signs and banners.
    pub(super) fn java_block_entity(&mut self, r: &mut JReader<'_>) {
        let Ok(d) = pcb::BlockEntityData::decode(r) else {
            return;
        };
        let pos = [d.pos.x, d.pos.y, d.pos.z];
        let kind = u16::try_from(d.kind)
            .ok()
            .and_then(|k| vanillite_data::registry::BLOCK_ENTITY_TYPE.name(k));
        let fallback = match kind {
            Some("minecraft:sign") => "minecraft:oak_sign",
            Some("minecraft:hanging_sign") => "minecraft:oak_hanging_sign",
            _ => "",
        };
        let state = self.recent_blocks.get(&pos).copied().or_else(|| {
            vanillite_data::block::BlockId::by_name(fallback)
                .map(|b| u32::from(b.default_state().0))
        });
        let Some(state) = state else {
            return;
        };
        let mut input = d.nbt.as_slice();
        let mut budget = vanillite_nbt::Budget::network();
        let Ok(Some(vanillite_nbt::Tag::Compound(nbt))) =
            vanillite_nbt::read::read_network(&mut input, &mut budget)
        else {
            return;
        };
        let head = u16::try_from(state).is_ok_and(|s| {
            let s = vanillite_data::block::BlockState(s);
            s.is_valid() && crate::blockentity::is_player_head(s.block().name())
        });
        if head {
            match crate::blockentity::head_textures(&nbt) {
                Some(t) => self.head_found(pos, state, &t),
                None => self.head_gone(pos),
            }
        }
        if let Some(actor) =
            crate::blockentity::translate(pos, state, Some(&nbt), self.version.palette)
        {
            self.send(id::BLOCK_ACTOR_DATA, &bp::block_actor_data(pos, &actor));
        }
    }

    /// `block_actor_data` from the client: the text of the sign the server let it edit.
    pub(super) fn sign_edited(&mut self, body: &[u8]) -> crate::io::Result<()> {
        let mut r = crate::io::Reader::new(body);
        let pos = [r.vari32()?, r.vari32()?, r.vari32()?];
        let Some((sign, front)) = self.editing_sign.filter(|(p, _)| *p == pos) else {
            return Ok(());
        };
        let texts = crate::nbt::sign_texts(&mut r)?;
        let Some(text) = texts.get(usize::from(!front)).cloned().flatten() else {
            return Ok(());
        };
        self.editing_sign = None;
        let mut lines: [String; 4] = Default::default();
        for (line, part) in lines.iter_mut().zip(text.split('\n')) {
            *line = part.chars().filter(|c| !c.is_control()).take(384).collect();
        }
        self.java_send(
            &vanillite_protocol::packets::play::serverbound::SignUpdate {
                pos: vanillite_protocol::types::BlockPos {
                    x: sign[0],
                    y: sign[1],
                    z: sign[2],
                },
                lines,
                front,
            },
        );
        Ok(())
    }
}
