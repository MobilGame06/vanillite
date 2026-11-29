//! Slot sources (`SlotSource`, the `minecraft:slot_source` registry and inline definitions) of
//! `/item` and `execute if items`: `group`, `filtered`, `limit_slots`, `slot_range`,
//! `contents` and `empty`, provided in the `command_slot_source` context (`ORIGIN`,
//! `CONTAINER` = the accessor's entity or block, `THIS_ENTITY` = the source's entity).
//!
//! The slot collections are walked as Vanilla's `SlotCollection`s: reading copies, replacing
//! with an item provider and modifying through a `SlotSelector` that filters and counts
//! (`limit_slots` shares the command's count, like `TrackingSelector.limit`).

use std::cell::Cell;
use std::rc::Rc;

use serde_json::{Map, Value};
use soulshale_game::advancements::predicate::ItemPredicate;
use soulshale_game::block::container::ContainerRef;
use soulshale_game::item::ItemStack;
use soulshale_protocol::components::ids;
use soulshale_world::entity::EntityId;

use super::Env;
use super::items::{EntitySlot, entity_slot, slot_get, slot_set};

/// The deepest chain of slot source references followed (Vanilla rejects cycles).
const MAX_DEPTH: u32 = 32;

/// A parsed slot source.
#[derive(Debug)]
pub(crate) enum Src {
    Group(Vec<Src>),
    Filtered(Box<Src>, Box<ItemPredicate>),
    Limit(Box<Src>, usize),
    Range(RangeSource, Vec<i32>),
    Contents(Box<Src>, u16),
    Empty,
}

/// The `source` of `slot_range`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RangeSource {
    /// `container`: the accessor's entity or block.
    Container,
    /// `this`: the command source's entity.
    This,
    /// A parameter the command context does not have.
    Absent,
}

/// Parses a slot source holder (`SlotSources.CODEC`): an id, a typed object or a list (an
/// inline `group`).
pub(crate) fn parse(v: &Value, loot: &soulshale_game::loot::LootTables) -> Result<Src, String> {
    holder(v, loot, 0)
}

fn holder(v: &Value, loot: &soulshale_game::loot::LootTables, depth: u32) -> Result<Src, String> {
    if depth > MAX_DEPTH {
        return Err("slot sources nested too deep".to_owned());
    }
    match v {
        Value::String(id) => reference(id, loot, depth),
        Value::Array(_) => Ok(Src::Group(holder_set(v, loot, depth)?)),
        Value::Object(o) => typed(o, loot, depth),
        other => Err(format!("not a slot source: {other}")),
    }
}

fn reference(id: &str, loot: &soulshale_game::loot::LootTables, depth: u32) -> Result<Src, String> {
    let id = qualify(id);
    let json = loot
        .slot_source(&id)
        .ok_or_else(|| format!("unknown slot source {id}"))?;
    holder(json, loot, depth + 1)
}

/// `SlotSources.LIST_CODEC`: `#tag`, one element or a list (ids or typed objects).
fn holder_set(
    v: &Value,
    loot: &soulshale_game::loot::LootTables,
    depth: u32,
) -> Result<Vec<Src>, String> {
    if let Some(tag) = v.as_str().and_then(|s| s.strip_prefix('#')) {
        let tag = qualify(tag);
        let entries = loot.slot_source_tag(&tag).unwrap_or_default();
        return entries
            .iter()
            .map(|id| reference(id, loot, depth))
            .collect();
    }
    let items: Vec<&Value> = match v {
        Value::Array(a) => a.iter().collect(),
        other => vec![other],
    };
    items
        .into_iter()
        .map(|e| match e {
            Value::String(id) => reference(id, loot, depth),
            Value::Object(o) => typed(o, loot, depth),
            other => Err(format!("not a slot source: {other}")),
        })
        .collect()
}

fn typed(
    o: &Map<String, Value>,
    loot: &soulshale_game::loot::LootTables,
    depth: u32,
) -> Result<Src, String> {
    let field = |k: &str| o.get(k).ok_or_else(|| format!("missing field `{k}`"));
    let ty = qualify(field("type")?.as_str().ok_or("`type` is not a string")?);
    let inner = || holder(field("slot_source")?, loot, depth + 1).map(Box::new);
    Ok(match ty.as_str() {
        "minecraft:group" => Src::Group(holder_set(field("terms")?, loot, depth + 1)?),
        "minecraft:filtered" => Src::Filtered(
            inner()?,
            Box::new(ItemPredicate::parse(field("item_filter")?)?),
        ),
        "minecraft:limit_slots" => {
            let limit = field("limit")?
                .as_i64()
                .filter(|l| *l > 0)
                .ok_or("`limit` is not a positive int")?;
            Src::Limit(inner()?, usize::try_from(limit).unwrap_or(usize::MAX))
        }
        "minecraft:slot_range" => {
            let source = match o.get("source").and_then(Value::as_str) {
                None | Some("container") => RangeSource::Container,
                Some("this") => RangeSource::This,
                Some(
                    "attacker" | "direct_attacker" | "attacking_player" | "target_entity"
                    | "interacting_entity" | "block_entity",
                ) => RangeSource::Absent,
                Some(other) => return Err(format!("unknown slot source {other}")),
            };
            let name = field("slots")?.as_str().ok_or("`slots` is not a string")?;
            let slots = soulshale_command::slot_range(name)
                .ok_or_else(|| format!("unknown slot range {name}"))?;
            Src::Range(source, slots)
        }
        "minecraft:contents" => Src::Contents(
            inner()?,
            soulshale_game::loot::container_component(field("component")?)?,
        ),
        "minecraft:empty" => Src::Empty,
        other => return Err(format!("unknown slot source type {other}")),
    })
}

fn qualify(id: &str) -> String {
    if id.contains(':') {
        id.to_owned()
    } else {
        format!("minecraft:{id}")
    }
}

/// A `SlotProvider`: an entity or a block container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Holder {
    Entity(EntityId),
    Block(ContainerRef),
}

/// One slot of a holder.
#[derive(Debug, Clone, Copy)]
enum Leaf {
    Entity(EntityId, EntitySlot),
    Block(ContainerRef, usize),
}

/// The context of one provision: the accessor (`CONTAINER`) and the source's entity, with
/// the holders whose slots changed.
pub(crate) struct Ctx {
    pub(crate) container: Holder,
    pub(crate) this: Option<EntityId>,
    touched: Vec<Holder>,
}

impl Ctx {
    pub(crate) fn new(container: Holder, this: Option<EntityId>) -> Ctx {
        Ctx {
            container,
            this,
            touched: Vec::new(),
        }
    }

    /// Sends what changed: the inventories of the entities, `setChanged` of the blocks.
    pub(crate) fn finish(self, env: &mut Env<'_>) {
        for h in self.touched {
            match h {
                Holder::Entity(id) => super::items::sync_inventory(&mut env.level.entities, id),
                Holder::Block(c) => c.set_changed(env.level),
            }
        }
    }
}

/// `SlotSelector`: filters, and the count of selected slots with its limit (one counter
/// shared down the chain).
#[derive(Clone)]
pub(crate) struct Selector<'p> {
    non_empty: bool,
    filters: Vec<&'p ItemPredicate>,
    track: Option<(usize, Rc<Cell<usize>>)>,
}

impl<'p> Selector<'p> {
    /// `SlotSelector.tracking(ANY_SLOT | NON_EMPTY_SLOTS, selectedCount)`.
    pub(crate) fn tracking(non_empty: bool) -> Selector<'p> {
        Selector {
            non_empty,
            filters: Vec::new(),
            track: Some((usize::MAX, Rc::new(Cell::new(0)))),
        }
    }

    /// `ANY_SLOT`.
    fn any() -> Selector<'p> {
        Selector {
            non_empty: false,
            filters: Vec::new(),
            track: None,
        }
    }

    /// The number of slots selected so far.
    pub(crate) fn selected(&self) -> usize {
        self.track.as_ref().map_or(0, |(_, c)| c.get())
    }

    fn filter(&self, p: &'p ItemPredicate) -> Selector<'p> {
        let mut s = self.clone();
        s.filters.push(p);
        s
    }

    fn limit(&self, limit: usize) -> Selector<'p> {
        let mut s = self.clone();
        s.track = match &self.track {
            Some((l, c)) if limit < *l => Some((limit, Rc::clone(c))),
            Some(t) => Some(t.clone()),
            None => Some((limit, Rc::new(Cell::new(0)))),
        };
        s
    }

    fn try_select(&self, env: &Env<'_>, stack: &ItemStack) -> bool {
        let test = || {
            (!self.non_empty || !stack.is_empty())
                && self.filters.iter().all(|p| item_matches(env, p, stack))
        };
        match &self.track {
            Some((limit, count)) => {
                if count.get() < *limit && test() {
                    count.set(count.get() + 1);
                    true
                } else {
                    false
                }
            }
            None => test(),
        }
    }
}

fn item_matches(env: &Env<'_>, p: &ItemPredicate, stack: &ItemStack) -> bool {
    let level = &*env.level;
    crate::progress::with_loot_world(level, &level.entities, env.global, None, |w| {
        w.item_matches(p, stack)
    })
}

/// `ItemProvider`: what `replaceSlotItems` puts into the slots.
pub(crate) trait Supply {
    fn has_next(&self) -> bool;
    fn next(&mut self) -> ItemStack;
    /// `findNextNonEmpty`: skips empty stacks; whether a non-empty one comes next.
    fn find_next_non_empty(&mut self) -> bool;
}

/// The slots of a range on a holder (`getSlotsFromRange`: the ones it has).
fn leaves(env: &Env<'_>, holder: Holder, slots: &[i32]) -> Vec<Leaf> {
    match holder {
        Holder::Entity(id) => slots
            .iter()
            .filter_map(|&i| entity_slot(&env.level.entities, id, i))
            .map(|s| Leaf::Entity(id, s))
            .collect(),
        Holder::Block(c) => {
            let size = c.size(env.level);
            slots
                .iter()
                .filter_map(|&i| usize::try_from(i).ok().filter(|&i| i < size))
                .map(|i| Leaf::Block(c, i))
                .collect()
        }
    }
}

fn range_holder(ctx: &Ctx, source: RangeSource) -> Option<Holder> {
    match source {
        RangeSource::Container => Some(ctx.container),
        RangeSource::This => ctx.this.map(Holder::Entity),
        RangeSource::Absent => None,
    }
}

fn leaf_get(env: &Env<'_>, leaf: Leaf) -> ItemStack {
    match leaf {
        Leaf::Entity(id, s) => slot_get(&env.level.entities, id, s),
        Leaf::Block(c, i) => c.get(env.level, i),
    }
}

fn leaf_set(env: &mut Env<'_>, ctx: &mut Ctx, leaf: Leaf, stack: ItemStack) -> bool {
    let (holder, ok) = match leaf {
        Leaf::Entity(id, s) => (
            Holder::Entity(id),
            slot_set(&mut env.level.entities, id, s, stack),
        ),
        Leaf::Block(c, i) => {
            // `BaseContainerBlockEntity.setItem`: `limitSize(getMaxStackSize(stack))`.
            let mut stack = stack;
            let max = soulshale_game::item::max_stack_size(&stack);
            if stack.count > max {
                stack.count = max;
            }
            c.set(env.level, i, stack);
            (Holder::Block(c), true)
        }
    };
    if ok && !ctx.touched.contains(&holder) {
        ctx.touched.push(holder);
    }
    ok
}

/// `SlotCollection.itemCopies`.
pub(crate) fn copies(env: &Env<'_>, ctx: &Ctx, src: &Src) -> Vec<ItemStack> {
    match src {
        Src::Empty => Vec::new(),
        Src::Group(terms) => terms.iter().flat_map(|t| copies(env, ctx, t)).collect(),
        Src::Filtered(inner, p) => copies(env, ctx, inner)
            .into_iter()
            .filter(|s| item_matches(env, p, s))
            .collect(),
        Src::Limit(inner, n) => copies(env, ctx, inner).into_iter().take(*n).collect(),
        Src::Range(source, slots) => match range_holder(ctx, *source) {
            Some(h) => leaves(env, h, slots)
                .into_iter()
                .map(|l| leaf_get(env, l))
                .collect(),
            None => Vec::new(),
        },
        // `ComponentSlotCollection.itemCopies`: nothing without the component.
        Src::Contents(inner, component) => copies(env, ctx, inner)
            .iter()
            .flat_map(|s| {
                soulshale_game::loot::container_contents(s, *component).unwrap_or_default()
            })
            .collect(),
    }
}

/// A slot handed to `modifySlots`' consumer.
enum Access<'a> {
    Leaf(Leaf),
    /// A slot of a container component being edited.
    Item(&'a mut Vec<ItemStack>, usize),
}

/// `SlotCollection.replaceSlotItems(items, selector)`: the slots that got an item.
pub(crate) fn replace(
    env: &mut Env<'_>,
    ctx: &mut Ctx,
    src: &Src,
    items: &mut dyn Supply,
    sel: &Selector<'_>,
) -> usize {
    match src {
        Src::Empty => 0,
        Src::Group(terms) => terms.iter().map(|t| replace(env, ctx, t, items, sel)).sum(),
        Src::Filtered(inner, p) => replace(env, ctx, inner, items, &sel.filter(p)),
        Src::Limit(inner, n) => replace(env, ctx, inner, items, &sel.limit(*n)),
        Src::Range(source, slots) => {
            let Some(h) = range_holder(ctx, *source) else {
                return 0;
            };
            let mut count = 0;
            for leaf in leaves(env, h, slots) {
                if !items.has_next() {
                    break;
                }
                let current = leaf_get(env, leaf);
                if sel.try_select(env, &current) && leaf_set(env, ctx, leaf, items.next()) {
                    count += 1;
                }
            }
            count
        }
        // `FlatMapped.replaceSlotItems`: every slot of the inner collection, its component's
        // slots replaced with the same items and selector.
        Src::Contents(inner, component) => {
            let mut count = 0;
            modify(
                env,
                ctx,
                inner,
                &Selector::any(),
                &mut |env, ctx, access| {
                    let mut stack = get(env, access);
                    count += replace_component(env, &mut stack, *component, items, sel);
                    set(env, ctx, access, stack);
                },
            );
            count
        }
    }
}

/// `SlotCollection.modifySlots(consumer, selector)`.
fn modify(
    env: &mut Env<'_>,
    ctx: &mut Ctx,
    src: &Src,
    sel: &Selector<'_>,
    visit: &mut dyn FnMut(&mut Env<'_>, &mut Ctx, &mut Access<'_>),
) {
    match src {
        Src::Empty => {}
        Src::Group(terms) => {
            for t in terms {
                modify(env, ctx, t, sel, visit);
            }
        }
        Src::Filtered(inner, p) => modify(env, ctx, inner, &sel.filter(p), visit),
        Src::Limit(inner, n) => modify(env, ctx, inner, &sel.limit(*n), visit),
        Src::Range(source, slots) => {
            let Some(h) = range_holder(ctx, *source) else {
                return;
            };
            for leaf in leaves(env, h, slots) {
                let current = leaf_get(env, leaf);
                if sel.try_select(env, &current) {
                    visit(env, ctx, &mut Access::Leaf(leaf));
                }
            }
        }
        Src::Contents(inner, component) => {
            modify(
                env,
                ctx,
                inner,
                &Selector::any(),
                &mut |env, ctx, access| {
                    let mut stack = get(env, access);
                    // `getOrDefault(type, empty)`, edited, then set (also when it was absent).
                    let mut contents = soulshale_game::loot::container_contents(&stack, *component)
                        .unwrap_or_default();
                    for i in 0..contents.len() {
                        if sel.try_select(env, &contents[i]) {
                            visit(env, ctx, &mut Access::Item(&mut contents, i));
                        }
                    }
                    soulshale_game::loot::set_container_contents(&mut stack, *component, contents);
                    set(env, ctx, access, stack);
                },
            );
        }
    }
}

fn get(env: &Env<'_>, access: &Access<'_>) -> ItemStack {
    match access {
        Access::Leaf(leaf) => leaf_get(env, *leaf),
        Access::Item(items, i) => items.get(*i).cloned().unwrap_or_default(),
    }
}

fn set(env: &mut Env<'_>, ctx: &mut Ctx, access: &mut Access<'_>, stack: ItemStack) -> bool {
    match access {
        Access::Leaf(leaf) => leaf_set(env, ctx, *leaf, stack),
        Access::Item(items, i) => match items.get_mut(*i) {
            Some(slot) => {
                *slot = stack;
                true
            }
            None => false,
        },
    }
}

/// `ComponentSlotCollection.replaceSlotItems`: the component's `Mutable` (growable up to its
/// size limit: 256 container slots, 1024 projectiles, a full bundle).
fn replace_component(
    env: &Env<'_>,
    stack: &mut ItemStack,
    component: u16,
    items: &mut dyn Supply,
    sel: &Selector<'_>,
) -> usize {
    let mut contents =
        soulshale_game::loot::container_contents(stack, component).unwrap_or_default();
    let mut count = 0;
    for slot in &mut contents {
        if !items.has_next() {
            break;
        }
        if sel.try_select(env, slot) {
            *slot = items.next();
            count += 1;
        }
    }
    let can_insert = |contents: &[ItemStack]| match component {
        ids::CHARGED_PROJECTILES => contents.len() < 1024,
        ids::BUNDLE_CONTENTS => soulshale_game::bundle::fits_more(contents),
        _ => contents.len() < 256,
    };
    while items.has_next() && can_insert(&contents) && sel.try_select(env, &ItemStack::EMPTY) {
        if component == ids::CHARGED_PROJECTILES && !items.find_next_non_empty() {
            break;
        }
        contents.push(items.next());
        count += 1;
    }
    soulshale_game::loot::set_container_contents(stack, component, contents);
    count
}

/// `CountingModifier` through `modifySlots`: `f` on a copy of every selected stack, set back;
/// the number of slots set.
pub(crate) fn modify_with(
    env: &mut Env<'_>,
    ctx: &mut Ctx,
    src: &Src,
    sel: &Selector<'_>,
    f: &mut dyn FnMut(&mut Env<'_>, &ItemStack) -> Result<ItemStack, super::CommandError>,
) -> Result<usize, super::CommandError> {
    let mut count = 0;
    let mut failure = None;
    modify(env, ctx, src, sel, &mut |env, ctx, access| {
        if failure.is_some() {
            return;
        }
        let current = get(env, access);
        match f(env, &current) {
            Ok(result) => {
                if set(env, ctx, access, result) {
                    count += 1;
                }
            }
            Err(e) => failure = Some(e),
        }
    });
    match failure {
        Some(e) => Err(e),
        None => Ok(count),
    }
}
