//! Bundles (`bundle_contents`). Bedrock shows the contents of a bundle as a dynamic container
//! named by the `bundle_id` of the item (here the stack id of its slot, so every change from
//! the server is a new container) and moves items in and out with item stack requests on that
//! container. Java does it with clicks on the bundle (`BundleItem.overrideStackedOnOther`,
//! `overrideOtherStackedOnMe`) and `bundle_item_selected` for the item a right click takes out.
//! Bedrock lists the contents in reverse order (its slot 0 is the last Java item).

use vanillite_protocol::item::ItemStack;
use vanillite_protocol::packets::play::serverbound::{self as psb, ContainerInput};

use super::Session;
use super::inventory::{MENU, Refused, Target, max_stack, same};
use crate::packets::{self as bp, SlotRef, container, id};

/// The Bedrock window of dynamic containers.
const WINDOW: u32 = 125;
/// Slots of a Bedrock bundle container.
const SLOTS: usize = 64;
/// Dynamic containers the client keeps before the stale ones are cleaned up.
const KEEP: usize = 16;

/// The items of a bundle, Java order (index 0 is what a right click takes out first).
fn contents(stack: &ItemStack) -> Vec<ItemStack> {
    let Some(raw) = stack.component(vanillite_protocol::components::ids::BUNDLE_CONTENTS) else {
        return Vec::new();
    };
    let mut r = vanillite_protocol::codec::Reader::new(raw);
    let n = r.varint().unwrap_or(0).clamp(0, 64);
    let mut items = Vec::new();
    for _ in 0..n {
        match ItemStack::decode_template(&mut r) {
            Ok(s) if !s.is_empty() => items.push(s),
            Ok(_) => {}
            Err(_) => break,
        }
    }
    items
}

/// The bundle with other contents.
fn with_contents(bundle: &ItemStack, items: &[ItemStack]) -> ItemStack {
    let mut value = Vec::with_capacity(items.len().saturating_mul(8).saturating_add(2));
    vanillite_protocol::codec::write_varint(&mut value, i32::try_from(items.len()).unwrap_or(0));
    for s in items {
        s.encode_template(&mut value);
    }
    let mut out = bundle.clone();
    out.set_component(
        vanillite_protocol::components::ids::BUNDLE_CONTENTS,
        value.into_boxed_slice(),
    );
    out
}

/// `BundleContents.Mutable.tryInsert`: merges with an equal stack or goes first.
fn insert(items: &mut Vec<ItemStack>, stack: ItemStack) {
    let found = items
        .iter()
        .position(|s| same(s, &stack) && s.count < max_stack(s));
    match found {
        Some(i) => {
            let mut merged = items.remove(i);
            merged.grow(stack.count);
            items.insert(0, merged);
        }
        None => items.insert(0, stack),
    }
}

impl Session {
    /// The target holding the bundle of a dynamic container id.
    fn bundle_target(&self, dynamic: u32) -> Option<Target> {
        let id = i32::try_from(dynamic).ok().filter(|&d| d > 0)?;
        let tags = self.enchantments.tags();
        let is = |t: Target| {
            self.inv
                .slot(t)
                .is_some_and(|s| s.net == id && tags.is_bundle(s.stack.item))
        };
        if is(Target::Cursor) {
            return Some(Target::Cursor);
        }
        let open = self.inv.open.as_ref().map_or(0, |o| o.slots.len());
        (0..open)
            .map(Target::Open)
            .chain((1..MENU).map(Target::Menu))
            .find(|&t| is(t))
    }

    /// Sends the contents of the bundle in `t` (if it holds one) as its dynamic container.
    pub(super) fn send_bundle(&mut self, t: Target) {
        let Some((stack, net)) = self
            .inv
            .slot(t)
            .filter(|s| s.net > 0 && self.enchantments.tags().is_bundle(s.stack.item))
            .map(|s| (s.stack.clone(), s.net))
        else {
            return;
        };
        let Ok(dynamic) = u32::try_from(net) else {
            return;
        };
        let items = self.version.palette.items();
        let list = contents(&stack);
        let mut body = Vec::with_capacity(SLOTS.saturating_mul(8));
        for s in list.iter().rev().take(SLOTS) {
            let net = self.inv.fresh();
            items.write_instance(&mut body, s, net, &self.enchantments);
        }
        for _ in list.len()..SLOTS {
            items.write_instance(&mut body, &ItemStack::EMPTY, 0, &self.enchantments);
        }
        let mut storage = Vec::with_capacity(32);
        items.write_instance(&mut storage, &stack, net, &self.enchantments);
        self.send(
            id::INVENTORY_CONTENT,
            &bp::dynamic_content(WINDOW, SLOTS, &body, dynamic, &storage),
        );
        if !self.inv.bundles.contains(&dynamic) {
            self.inv.bundles.push(dynamic);
        }
        if self.inv.bundles.len() > KEEP {
            self.clean_bundles();
        }
    }

    /// Lets the client forget the containers of bundles no longer in a slot (like BDS).
    fn clean_bundles(&mut self) {
        let mut live: Vec<u32> = Vec::new();
        let open = self.inv.open.as_ref().map_or(0, |o| o.slots.len());
        for t in std::iter::once(Target::Cursor)
            .chain((0..open).map(Target::Open))
            .chain((0..MENU).map(Target::Menu))
        {
            if let Some(n) = self.inv.slot(t).and_then(|s| u32::try_from(s.net).ok()) {
                live.push(n);
            }
        }
        let (keep, gone): (Vec<u32>, Vec<u32>) =
            self.inv.bundles.iter().partition(|b| live.contains(b));
        self.inv.bundles = keep;
        if !gone.is_empty() {
            self.send(
                id::CONTAINER_REGISTRY_CLEANUP,
                &bp::container_registry_cleanup(&gone),
            );
        }
    }

    /// A take or place that moves `n` items into or out of a bundle's dynamic container.
    pub(super) fn bundle_action(
        &mut self,
        n: i32,
        src: SlotRef,
        dst: SlotRef,
        creative: bool,
    ) -> Result<(), Refused> {
        match (
            src.container == container::DYNAMIC,
            dst.container == container::DYNAMIC,
        ) {
            // Rearranging inside the bundle: Java has no such move.
            (true, true) => Ok(()),
            (false, true) => {
                let bundle = self.bundle_target(dst.dynamic).ok_or(Refused)?;
                let from = self.inv.target(&src).ok_or(Refused)?;
                if creative {
                    self.creative_into_bundle(bundle, from, n)
                } else {
                    self.put_in_bundle(bundle, from, n)
                }
            }
            (true, false) => {
                let bundle = self.bundle_target(src.dynamic).ok_or(Refused)?;
                let to = self.inv.target(&dst).ok_or(Refused)?;
                let items = contents(&self.inv.get(bundle));
                // Bedrock slot 0 is the last Java item.
                let index = items
                    .len()
                    .checked_sub(1)
                    .and_then(|l| l.checked_sub(usize::from(src.slot)))
                    .ok_or(Refused)?;
                if creative {
                    self.creative_out_of_bundle(bundle, to, items, index)
                } else {
                    self.take_from_bundle(bundle, to, &items, index)
                }
            }
            (false, false) => Err(Refused),
        }
    }

    /// Survival: `n` items of `from` into the bundle in `bundle`.
    fn put_in_bundle(&mut self, bundle: Target, from: Target, n: i32) -> Result<(), Refused> {
        if n <= 0 || matches!(from, Target::Created) {
            return Err(Refused);
        }
        if bundle == Target::Cursor {
            // Holding the bundle: a left click on the item takes it in.
            let mut s = self.inv.get(from);
            if s.count < n {
                return Err(Refused);
            }
            let slot = self.inv.java_slot(Some(from))?;
            self.send_click(slot, 0, ContainerInput::Pickup)?;
            s.shrink(n);
            self.inv.put(from, s);
            return Ok(());
        }
        let picked = from != Target::Cursor;
        if picked {
            if !self.inv.cursor.stack.is_empty() {
                return Err(Refused);
            }
            self.click(Some(from), 0, ContainerInput::Pickup)?;
        }
        let mut c = self.inv.cursor.stack.clone();
        if c.count < n {
            return Err(Refused);
        }
        // A left click on the bundle with the item on the cursor puts it in.
        let slot = self.inv.java_slot(Some(bundle))?;
        self.send_click(slot, 0, ContainerInput::Pickup)?;
        c.shrink(n);
        self.inv.put(Target::Cursor, c);
        if picked && !self.inv.cursor.stack.is_empty() {
            self.click(Some(from), 0, ContainerInput::Pickup)?;
        }
        Ok(())
    }

    /// Survival: item `index` of the bundle in `bundle` into `to`.
    fn take_from_bundle(
        &mut self,
        bundle: Target,
        to: Target,
        items: &[ItemStack],
        index: usize,
    ) -> Result<(), Refused> {
        let item = items.get(index).ok_or(Refused)?.clone();
        if bundle == Target::Cursor {
            // Holding the bundle: a right click on an empty slot puts out the first item (the
            // selection only exists for bundles in slots).
            if index != 0 || to == Target::Cursor || !self.inv.get(to).is_empty() {
                return Err(Refused);
            }
            let slot = self.inv.java_slot(Some(to))?;
            self.send_click(slot, 1, ContainerInput::Pickup)?;
            self.inv.put(to, item);
            return Ok(());
        }
        if !self.inv.cursor.stack.is_empty() {
            return Err(Refused);
        }
        let d = self.inv.get(to);
        if to != Target::Cursor
            && !d.is_empty()
            && (!same(&d, &item) || d.count.saturating_add(item.count) > max_stack(&d))
        {
            return Err(Refused);
        }
        let slot = self.inv.java_slot(Some(bundle))?;
        self.java_send(&psb::SelectBundleItem {
            slot_id: i32::from(slot),
            selected_item_index: i32::try_from(index).map_err(|_| Refused)?,
        });
        // A right click on the bundle with an empty cursor takes the selected item out.
        self.send_click(slot, 1, ContainerInput::Pickup)?;
        self.inv.put(Target::Cursor, item);
        if to != Target::Cursor {
            self.click(Some(to), 0, ContainerInput::Pickup)?;
        }
        Ok(())
    }

    /// Creative: the inventory menu takes creative slots, so the result is set directly.
    fn creative_into_bundle(
        &mut self,
        bundle: Target,
        from: Target,
        n: i32,
    ) -> Result<(), Refused> {
        let mut s = self.inv.get(from);
        if n <= 0 || s.count < n || from == bundle {
            return Err(Refused);
        }
        let b = self.inv.get(bundle);
        let mut items = contents(&b);
        insert(&mut items, s.with_count(n));
        s.shrink(n);
        self.creative_put(from, s);
        self.creative_put(bundle, with_contents(&b, &items));
        self.resend(bundle);
        Ok(())
    }

    fn creative_out_of_bundle(
        &mut self,
        bundle: Target,
        to: Target,
        mut items: Vec<ItemStack>,
        index: usize,
    ) -> Result<(), Refused> {
        if index >= items.len() || to == bundle {
            return Err(Refused);
        }
        let item = items.remove(index);
        let d = self.inv.get(to);
        let placed = if d.is_empty() {
            item
        } else if same(&d, &item) && d.count.saturating_add(item.count) <= max_stack(&d) {
            d.with_count(d.count.saturating_add(item.count))
        } else {
            return Err(Refused);
        };
        let b = self.inv.get(bundle);
        self.creative_put(to, placed);
        self.creative_put(bundle, with_contents(&b, &items));
        self.resend(bundle);
        Ok(())
    }

    /// Sends a slot the server does not echo (creative changes).
    fn resend(&mut self, t: Target) {
        match t {
            Target::Menu(i) => self.send_slot(i),
            Target::Cursor => self.send_cursor(),
            Target::Open(_) | Target::Created => {}
        }
    }
}
