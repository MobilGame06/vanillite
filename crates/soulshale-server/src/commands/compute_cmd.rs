//! `ComputeCommand` and the `compute` source of `data modify` (#352): a context number
//! provider (`context_int_provider`, `context_float_provider`) evaluated in the loot context
//! of the command (`LootContextSources`).

use soulshale_command::Arg as ErrArg;
use soulshale_command::Args;
use soulshale_command::error::CommandError;
use soulshale_game::commands::ComputeType;
use soulshale_protocol::text::{Arg, Component};

use super::Env;
use super::loot_cmd::{self, Params};
use super::source::CommandSource;

/// A provider's value: an arithmetic failure carries its message.
pub(crate) enum Computed {
    Int(Result<i32, String>),
    Float(Result<f32, String>),
}

fn missing(name: &str) -> CommandError {
    CommandError::new(
        "command.exception",
        vec![ErrArg::Str(format!("missing argument {name}"))],
    )
}

/// `LootContextSources.ContextDecorator.createContext` of the source node (`default`,
/// `block <computePos>`, `entity <computeTarget>`), then the provider's unsafe value in it,
/// with the level's random.
pub(crate) fn compute(
    ty: ComputeType,
    args: &Args,
    source: &CommandSource,
    env: &mut Env<'_>,
) -> Result<Computed, CommandError> {
    let provider = loot_cmd::resource_or_inline(args, "provider")?;
    let block_state = if args.has("computePos") {
        let pos = super::execute::loaded_block_pos(args, "computePos", source, env)?;
        Some(env.level.block(pos))
    } else {
        None
    };
    let target_entity = if args.has("computeTarget") {
        let selector = args
            .selector("computeTarget")
            .ok_or_else(|| missing("computeTarget"))?;
        super::select::single(env, source, selector)?.entity
    } else {
        None
    };
    let this_entity = source
        .entity
        .as_ref()
        .filter(|e| e.world == env.world)
        .and_then(|e| e.id);
    let params = Params {
        origin: Some(source.pos),
        this_entity,
        block_state,
        target_entity,
        ..Params::default()
    };
    let parsed = loot_cmd::with_context(env, params, |data, ctx, rng| match ty {
        ComputeType::Integer => data
            .loot
            .compute_int(provider.0.as_deref(), provider.1.as_ref(), ctx, rng)
            .map(Computed::Int),
        ComputeType::Float => data
            .loot
            .compute_float(provider.0.as_deref(), provider.1.as_ref(), ctx, rng)
            .map(Computed::Float),
    });
    parsed.map_err(|e| CommandError::new("command.exception", vec![ErrArg::Str(e)]))
}

/// `ComputeCommand.computeAsInt` / `computeAsFloat`.
pub(crate) fn run(
    ty: ComputeType,
    args: &Args,
    source: &CommandSource,
    env: &mut Env<'_>,
) -> Result<i32, CommandError> {
    let name = loot_cmd::resource_or_inline(args, "provider")?.0;
    let invalid = |value: String| match &name {
        Some(id) => CommandError::new(
            "command.compute.result.named.invalid",
            vec![
                ErrArg::Component(Box::new(Component::text(id.clone()))),
                ErrArg::Str(value),
            ],
        ),
        None => CommandError::new(
            "command.compute.result.unnamed.invalid",
            vec![ErrArg::Str(value)],
        ),
    };
    let exact = |result: i32| match &name {
        Some(id) => Component::translatable_args(
            "command.compute.result.named.exact",
            vec![
                Arg::Component(Box::new(Component::text(id.clone()))),
                Arg::Int(result),
            ],
        ),
        None => Component::translatable_args(
            "command.compute.result.unnamed.exact",
            vec![Arg::Int(result)],
        ),
    };
    match compute(ty, args, source, env)? {
        Computed::Int(value) => {
            let result = value.map_err(invalid)?;
            source.send_success(env.global, exact(result), false);
            Ok(result)
        }
        Computed::Float(value) => {
            let original = value.map_err(invalid)?;
            if !original.is_finite() {
                return Err(invalid(java_float(original)));
            }
            let scale = args.float("scale").copied().unwrap_or(1.0);
            // `Mth.floor(original * scale)`.
            let result = floor(original * scale);
            #[allow(clippy::cast_precision_loss, clippy::as_conversions)]
            let message = if result as f32 == original {
                exact(result)
            } else {
                match &name {
                    Some(id) => Component::translatable_args(
                        "command.compute.result.named.rounded",
                        vec![
                            Arg::Component(Box::new(Component::text(id.clone()))),
                            Arg::Float(original),
                            Arg::Int(result),
                        ],
                    ),
                    None => Component::translatable_args(
                        "command.compute.result.unnamed.rounded",
                        vec![Arg::Float(original), Arg::Int(result)],
                    ),
                }
            };
            source.send_success(env.global, message, false);
            Ok(result)
        }
    }
}

/// `Mth.floor(float)`.
#[allow(clippy::cast_possible_truncation, clippy::as_conversions)]
fn floor(v: f32) -> i32 {
    let i = v as i32;
    #[allow(clippy::cast_precision_loss)]
    if v < i as f32 { i - 1 } else { i }
}

/// `Float.toString` of a value that is not finite.
fn java_float(v: f32) -> String {
    if v.is_nan() {
        "NaN".to_owned()
    } else if v > 0.0 {
        "Infinity".to_owned()
    } else {
        "-Infinity".to_owned()
    }
}
