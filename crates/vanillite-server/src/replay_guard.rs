//! The viewers of the replay viewer (`debug.replay-library`, #444) watch in creative mode
//! but must not change anything: this guard sits in front of the plugin hooks of every world
//! of the viewer server (`plugins::Hooks`) and cancels what a viewer does to a world (breaking,
//! placing, using items, touching entities, dropping and picking up items, moving items,
//! stepping on pressure plates). The recorded players replay as before: their events go on to
//! the plugins.
//!
//! What a viewer does with the control items of its hotbar and in the viewer's menus becomes
//! an [`Action`] the server takes each tick (`server/replay.rs`).

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError, RwLock};

use vanillite_abi::event;

/// What a viewer did that the viewer acts on.
#[derive(Clone, Debug)]
pub(crate) enum Action {
    /// A right click with a control item of the hotbar (`item` its id).
    Use {
        player: u128,
        item: String,
        sneaking: bool,
    },
    /// A click in a viewer menu.
    Menu {
        player: u128,
        screen: Screen,
        slot: usize,
        /// Right click.
        right: bool,
    },
}

/// What a viewer menu shows, by slot.
#[derive(Clone, Debug)]
pub(crate) enum Screen {
    /// The recordings: the recording id of each slot.
    Library { slots: Vec<Option<String>> },
    /// One recording.
    Details { id: String },
    /// The recorded players to follow: the name of each slot.
    Players { slots: Vec<Option<String>> },
}

/// The guard of the viewer server ([`crate::global::Global::replay_guard`]).
#[derive(Debug, Default)]
pub(crate) struct Guard {
    /// The recorded players of the replay that runs: they are no viewers.
    bots: RwLock<Vec<u128>>,
    /// The viewers that sneak.
    sneaking: Mutex<Vec<u128>>,
    /// The viewer menu each viewer has open.
    menus: Mutex<HashMap<u128, Screen>>,
    actions: Mutex<Vec<Action>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The kinds the guard looks at.
const KINDS: [u32; 15] = [
    event::BLOCK_BREAK,
    event::BLOCK_PLACE,
    event::PLAYER_INTERACT,
    event::PLAYER_INTERACT_ENTITY,
    event::PLAYER_ATTACK_ENTITY,
    event::PLAYER_DROP_ITEM,
    event::ENTITY_PICKUP_ITEM,
    event::PLAYER_TOGGLE_SNEAK,
    event::PLAYER_SWAP_HANDS,
    event::VEHICLE_ENTER,
    event::INVENTORY_OPEN,
    event::INVENTORY_CLICK,
    event::INVENTORY_DRAG,
    event::INVENTORY_CLOSE,
    event::PLAYER_LAUNCH_PROJECTILE,
];

impl Guard {
    /// Whether the guard looks at events of `kind`.
    pub(crate) fn wants(&self, kind: u32) -> bool {
        KINDS.contains(&kind)
    }

    /// Whether `player` watches (is no recorded player).
    pub(crate) fn is_viewer(&self, player: u128) -> bool {
        player != 0
            && !self
                .bots
                .read()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(&player)
    }

    /// A recorded player joins (it stays known: recorded names repeat).
    pub(crate) fn add_bot(&self, bot: u128) {
        let mut bots = self.bots.write().unwrap_or_else(PoisonError::into_inner);
        if !bots.contains(&bot) {
            bots.push(bot);
        }
    }

    /// The actions since the last call.
    pub(crate) fn take_actions(&self) -> Vec<Action> {
        std::mem::take(&mut *lock(&self.actions))
    }

    /// A viewer menu opened for `player` (after the menu it had closed).
    pub(crate) fn opened(&self, player: u128, screen: Screen) {
        lock(&self.menus).insert(player, screen);
    }

    /// A viewer left: what the guard knows of it goes.
    pub(crate) fn forget(&self, player: u128) {
        lock(&self.menus).remove(&player);
        lock(&self.sneaking).retain(|p| *p != player);
    }

    /// A right click of a viewer with `item` in the main hand.
    fn used(&self, player: u128, hand: u32, item: &str) {
        if hand != vanillite_abi::hand::MAIN || !crate::server::is_control_item(item) {
            return;
        }
        let sneaking = lock(&self.sneaking).contains(&player);
        lock(&self.actions).push(Action::Use {
            player,
            item: item.to_owned(),
            sneaking,
        });
    }

    /// An event of the kinds since ABI 1.6: `true` when it was a viewer's (then it is
    /// cancelled where it can be and the plugins do not see it).
    pub(crate) fn event(&self, e: &mut vanillite_game::hooks::Event) -> bool {
        let player = match e.kind {
            event::ENTITY_PICKUP_ITEM | event::VEHICLE_ENTER
                if e.entity_type != "minecraft:player" =>
            {
                return false;
            }
            _ => e.entity,
        };
        if !self.wants(e.kind) || !self.is_viewer(player) {
            return false;
        }
        match e.kind {
            event::PLAYER_TOGGLE_SNEAK => {
                let mut sneaking = lock(&self.sneaking);
                sneaking.retain(|p| *p != player);
                if e.flags == 1 {
                    sneaking.push(player);
                }
                // Not cancellable: the plugins see it like any other.
                return false;
            }
            event::INVENTORY_CLOSE => {
                lock(&self.menus).remove(&player);
                return false;
            }
            event::INVENTORY_OPEN => {
                // Only the viewer's own menus open.
                e.cancelled = e.flags & vanillite_abi::menu_flag::PLUGIN == 0;
                return true;
            }
            event::INVENTORY_CLICK => {
                if e.flags & vanillite_abi::menu_flag::PLUGIN != 0
                    && let Ok(slot) = usize::try_from(e.value)
                    && let Some(screen) = lock(&self.menus).get(&player).cloned()
                    && matches!(
                        e.cause,
                        vanillite_abi::click::PICKUP | vanillite_abi::click::QUICK_MOVE
                    )
                {
                    lock(&self.actions).push(Action::Menu {
                        player,
                        screen,
                        slot,
                        right: e.extra == 1,
                    });
                }
            }
            _ => {}
        }
        e.cancelled = true;
        true
    }

    /// `PLAYER_INTERACT`: `true` when it was a viewer's (cancelled; a right click with a
    /// control item is an [`Action::Use`]).
    pub(crate) fn interact(&self, player: u128, action: u32, hand: u32, item: &str) -> bool {
        if !self.is_viewer(player) {
            return false;
        }
        if matches!(
            action,
            vanillite_abi::interact::USE_ITEM | vanillite_abi::interact::USE_ON_BLOCK
        ) {
            self.used(player, hand, item);
        }
        true
    }
}
