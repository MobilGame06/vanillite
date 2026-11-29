//! Functions added with ABI 1.30: the item use of living entities (`startUsingItem`,
//! `stopUsingItem`, `releaseUsingItem`, `completeUsingItem`).

use vanillite_abi::{self as abi, entity_prop};

use super::Ctx;
use crate::types::{Error, Hand, Uuid, World};

fn hand_code(hand: Hand) -> f64 {
    f64::from(match hand {
        Hand::Main => abi::hand::MAIN,
        Hand::Off => abi::hand::OFF,
    })
}

impl Ctx<'_> {
    /// The hand whose item a living entity uses now; `None` while it uses none. Since
    /// ABI 1.30.
    pub fn item_use_hand(&mut self, world: World, entity: Uuid) -> Result<Option<Hand>, Error> {
        let hand = self.entity_prop(world, entity, entity_prop::ITEM_USE_HAND)?;
        Ok(if hand < 0.0 {
            None
        } else if hand == f64::from(abi::hand::OFF) {
            Some(Hand::Off)
        } else {
            Some(Hand::Main)
        })
    }

    /// Ticks the item use of a living entity still takes (0 while none goes on). Since
    /// ABI 1.30.
    pub fn item_use_remaining(&mut self, world: World, entity: Uuid) -> Result<i32, Error> {
        let ticks = self.entity_prop(world, entity, entity_prop::ITEM_USE_REMAINING)?;
        #[allow(clippy::as_conversions, clippy::cast_possible_truncation)]
        Ok(ticks as i32)
    }

    /// Lets a player's item use end `ticks` from now. Since ABI 1.30.
    pub fn set_item_use_remaining(
        &mut self,
        world: World,
        player: Uuid,
        ticks: i32,
    ) -> Result<(), Error> {
        self.set_entity_prop(
            world,
            player,
            entity_prop::ITEM_USE_REMAINING,
            f64::from(ticks.max(0)),
        )
    }

    /// A player starts using the item in `hand` (`LivingEntity.startUsingItem`); nothing while
    /// it uses an item or the hand is empty. Since ABI 1.30.
    pub fn start_using_item(
        &mut self,
        world: World,
        player: Uuid,
        hand: Hand,
    ) -> Result<(), Error> {
        self.set_entity_prop(world, player, entity_prop::ITEM_USE_START, hand_code(hand))
    }

    /// A living entity stops using its item without the item's effect (`stopUsingItem`).
    /// Since ABI 1.30.
    pub fn stop_using_item(&mut self, world: World, entity: Uuid) -> Result<(), Error> {
        self.end_item_use(world, entity, abi::item_use_end::STOP)
    }

    /// A player lets go of its item as the client does (`releaseUsingItem`: a drawn bow
    /// shoots). Since ABI 1.30.
    pub fn release_using_item(&mut self, world: World, player: Uuid) -> Result<(), Error> {
        self.end_item_use(world, player, abi::item_use_end::RELEASE)
    }

    /// A player's item use finishes now (`completeUsingItem`: food is eaten). Since ABI 1.30.
    pub fn complete_using_item(&mut self, world: World, player: Uuid) -> Result<(), Error> {
        self.end_item_use(world, player, abi::item_use_end::COMPLETE)
    }

    fn end_item_use(&mut self, world: World, entity: Uuid, how: u32) -> Result<(), Error> {
        self.set_entity_prop(world, entity, entity_prop::ITEM_USE_END, f64::from(how))
    }
}
