//! Environment attributes (`EnvironmentAttributeSystem`) as far as number providers read them
//! (`environment_attribute`, #335): the float attributes, compiled at load from the dimension
//! types, the biomes and the timelines; the value is the attribute's default changed by the
//! dimension type, the noise biome at the position, the dimension's timelines and the weather,
//! in this order, then clamped to the attribute's range.

use std::collections::HashMap;

use serde_json::Value;

/// A float attribute of `EnvironmentAttributes` (types `float` and `angle_degrees`, the ones
/// `AttributeType.toFloat` converts; no attribute of type `integer` exists).
#[derive(Debug)]
pub struct FloatAttribute {
    /// Registry id, e.g. `minecraft:visual/cloud_height`.
    pub name: &'static str,
    pub default: f32,
    min: f32,
    max: f32,
    /// `isPositional`: read at the origin, else the dimension value.
    pub positional: bool,
}

const ANY: (f32, f32) = (f32::NEG_INFINITY, f32::INFINITY);
const UNIT: (f32, f32) = (0.0, 1.0);
const NON_NEGATIVE: (f32, f32) = (0.0, f32::INFINITY);

const fn attr(
    name: &'static str,
    default: f32,
    (min, max): (f32, f32),
    positional: bool,
) -> FloatAttribute {
    FloatAttribute {
        name,
        default,
        min,
        max,
        positional,
    }
}

/// The float attributes in registry order.
pub static FLOAT_ATTRIBUTES: [FloatAttribute; 18] = [
    attr("minecraft:visual/fog_start_distance", 0.0, ANY, true),
    attr(
        "minecraft:visual/fog_end_distance",
        1024.0,
        NON_NEGATIVE,
        true,
    ),
    attr(
        "minecraft:visual/sky_fog_end_distance",
        512.0,
        NON_NEGATIVE,
        true,
    ),
    attr(
        "minecraft:visual/cloud_fog_end_distance",
        2048.0,
        NON_NEGATIVE,
        true,
    ),
    attr("minecraft:visual/water_fog_start_distance", -8.0, ANY, true),
    attr(
        "minecraft:visual/water_fog_end_distance",
        96.0,
        NON_NEGATIVE,
        true,
    ),
    attr("minecraft:visual/cloud_height", 192.33, ANY, true),
    attr("minecraft:visual/sun_angle", 0.0, ANY, true),
    attr("minecraft:visual/moon_angle", 0.0, ANY, true),
    attr("minecraft:visual/star_angle", 0.0, ANY, true),
    attr("minecraft:visual/star_brightness", 0.0, UNIT, true),
    attr("minecraft:visual/sky_light_factor", 1.0, UNIT, true),
    attr("minecraft:audio/music_volume", 1.0, UNIT, true),
    attr(
        "minecraft:gameplay/sky_light_level",
        15.0,
        (0.0, 15.0),
        false,
    ),
    attr(
        "minecraft:gameplay/turtle_egg_hatch_chance",
        0.002,
        UNIT,
        true,
    ),
    attr(
        "minecraft:gameplay/surface_slime_spawn_chance",
        0.0,
        UNIT,
        true,
    ),
    attr(
        "minecraft:gameplay/cat_waking_up_gift_chance",
        0.0,
        UNIT,
        true,
    ),
    attr(
        "minecraft:gameplay/creature_world_gen_spawn_probability",
        0.1,
        (0.0, 0.999_999_9),
        true,
    ),
];

/// The index of a float attribute (a name without namespace is `minecraft:`).
pub fn float_attribute(name: &str) -> Option<u16> {
    let full;
    let name = if name.contains(':') {
        name
    } else {
        full = format!("minecraft:{name}");
        &full
    };
    FLOAT_ATTRIBUTES
        .iter()
        .position(|a| a.name == name)
        .and_then(|i| u16::try_from(i).ok())
}

/// The kind of a discrete attribute (`AttributeType`s that are not interpolated).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiscreteKind {
    Bool,
    TriState,
    Activity,
    MoonPhase,
    BedRule,
}

/// A discrete attribute of `EnvironmentAttributes` (types `boolean`, `tri_state`, `activity`,
/// `moon_phase` and `bed_rule`): read for `environment_attribute_check`.
#[derive(Debug)]
pub struct DiscreteAttribute {
    /// Registry id, e.g. `minecraft:gameplay/piglins_zombify`.
    pub name: &'static str,
    kind: DiscreteKind,
    /// The default value as JSON.
    default: &'static str,
    /// `isPositional`.
    pub positional: bool,
}

const fn discrete(
    name: &'static str,
    kind: DiscreteKind,
    default: &'static str,
    positional: bool,
) -> DiscreteAttribute {
    DiscreteAttribute {
        name,
        kind,
        default,
        positional,
    }
}

/// `BedRule.CAN_SLEEP_WHEN_DARK`.
const CAN_SLEEP_WHEN_DARK: &str = r#"{"can_sleep":"when_dark","can_set_spawn":"always","error_message":{"translate":"block.minecraft.bed.no_sleep"}}"#;
/// `BedRule.DESTROY_ON_LEAVE`.
const DESTROY_ON_LEAVE: &str = r#"{"can_sleep":"when_dark","can_set_spawn":"never","destroy_on_leave":true,"error_message":{"translate":"block.minecraft.bed.no_sleep"}}"#;

/// The discrete attributes in registry order.
pub static DISCRETE_ATTRIBUTES: [DiscreteAttribute; 19] = {
    use DiscreteKind::{Activity, BedRule, Bool, MoonPhase, TriState};
    [
        discrete(
            "minecraft:visual/moon_phase",
            MoonPhase,
            "\"full_moon\"",
            true,
        ),
        discrete("minecraft:audio/firefly_bush_sounds", Bool, "false", true),
        discrete("minecraft:gameplay/can_start_raid", Bool, "true", true),
        discrete("minecraft:gameplay/water_evaporates", Bool, "false", true),
        discrete(
            "minecraft:gameplay/bed_rule",
            BedRule,
            CAN_SLEEP_WHEN_DARK,
            true,
        ),
        discrete(
            "minecraft:gameplay/straw_bed_rule",
            BedRule,
            DESTROY_ON_LEAVE,
            true,
        ),
        discrete(
            "minecraft:gameplay/respawn_anchor_works",
            Bool,
            "false",
            true,
        ),
        discrete(
            "minecraft:gameplay/nether_portal_spawns_piglin",
            Bool,
            "false",
            true,
        ),
        discrete("minecraft:gameplay/fast_lava", Bool, "false", false),
        discrete(
            "minecraft:gameplay/increased_fire_burnout",
            Bool,
            "false",
            true,
        ),
        discrete(
            "minecraft:gameplay/eyeblossom_open",
            TriState,
            "\"default\"",
            true,
        ),
        discrete("minecraft:gameplay/piglins_zombify", Bool, "true", true),
        discrete("minecraft:gameplay/snow_golem_melts", Bool, "false", true),
        discrete("minecraft:gameplay/creaking_active", Bool, "false", true),
        discrete("minecraft:gameplay/bees_stay_in_hive", Bool, "false", true),
        discrete("minecraft:gameplay/monsters_burn", Bool, "false", true),
        discrete(
            "minecraft:gameplay/can_pillager_patrol_spawn",
            Bool,
            "true",
            true,
        ),
        discrete(
            "minecraft:gameplay/villager_activity",
            Activity,
            "\"minecraft:idle\"",
            true,
        ),
        discrete(
            "minecraft:gameplay/baby_villager_activity",
            Activity,
            "\"minecraft:idle\"",
            true,
        ),
    ]
};

/// The index of a discrete attribute (a name without namespace is `minecraft:`).
pub fn discrete_attribute(name: &str) -> Option<u16> {
    let full;
    let name = if name.contains(':') {
        name
    } else {
        full = format!("minecraft:{name}");
        &full
    };
    DISCRETE_ATTRIBUTES
        .iter()
        .position(|a| a.name == name)
        .and_then(|i| u16::try_from(i).ok())
}

/// A value of a discrete attribute, normalised so that equal values compare equal
/// (`value.equals(actual)`).
#[derive(Clone, Debug, PartialEq)]
pub enum Discrete {
    Bool(bool),
    /// An enum value or registry id (activities qualified).
    Name(Box<str>),
    /// A `BedRule` with its optional fields filled in.
    Record(Value),
}

impl Discrete {
    /// The value codec of the attribute `index`.
    pub fn parse(index: u16, v: &Value) -> Option<Discrete> {
        let def = DISCRETE_ATTRIBUTES.get(usize::from(index))?;
        Self::parse_kind(def.kind, v)
    }

    fn parse_kind(kind: DiscreteKind, v: &Value) -> Option<Discrete> {
        Some(match kind {
            DiscreteKind::Bool => Discrete::Bool(v.as_bool()?),
            // `Codec.either(BOOL, enum)`.
            DiscreteKind::TriState => match v {
                Value::Bool(b) => Discrete::Name(if *b { "true" } else { "false" }.into()),
                Value::String(s) if matches!(s.as_str(), "true" | "false" | "default") => {
                    Discrete::Name(s.as_str().into())
                }
                _ => return None,
            },
            DiscreteKind::Activity => {
                let s = v.as_str()?;
                Discrete::Name(if s.contains(':') {
                    s.into()
                } else {
                    format!("minecraft:{s}").into()
                })
            }
            DiscreteKind::MoonPhase => {
                const PHASES: [&str; 8] = [
                    "full_moon",
                    "waning_gibbous",
                    "third_quarter",
                    "waning_crescent",
                    "new_moon",
                    "waxing_crescent",
                    "first_quarter",
                    "waxing_gibbous",
                ];
                let s = v.as_str()?;
                PHASES.contains(&s).then(|| Discrete::Name(s.into()))?
            }
            DiscreteKind::BedRule => {
                let o = v.as_object()?;
                let rule = |k: &str| {
                    o.get(k)
                        .and_then(Value::as_str)
                        .filter(|r| matches!(*r, "always" | "when_dark" | "never"))
                        .map(|r| Value::String(r.to_owned()))
                };
                let flag = |k: &str| match o.get(k) {
                    None => Some(false),
                    Some(v) => v.as_bool(),
                };
                let mut rule_record = serde_json::Map::new();
                rule_record.insert("can_sleep".into(), rule("can_sleep")?);
                rule_record.insert("can_set_spawn".into(), rule("can_set_spawn")?);
                rule_record.insert(
                    "destroy_on_use".into(),
                    Value::Bool(flag("destroy_on_use")?),
                );
                rule_record.insert(
                    "destroy_on_leave".into(),
                    Value::Bool(flag("destroy_on_leave")?),
                );
                if let Some(m) = o.get("error_message") {
                    // Components compare by value: one JSON form for each.
                    let c = vanillite_protocol::text::Component::from_json(m);
                    rule_record.insert("error_message".into(), c.to_json());
                }
                Discrete::Record(Value::Object(rule_record))
            }
        })
    }

    /// The default value of the attribute `index`.
    pub fn default_of(index: u16) -> Discrete {
        DISCRETE_ATTRIBUTES
            .get(usize::from(index))
            .and_then(|d| {
                let v: Value = serde_json::from_str(d.default).ok()?;
                Self::parse_kind(d.kind, &v)
            })
            .unwrap_or(Discrete::Bool(false))
    }
}

/// The operation of a discrete modifier: `override`, or a `BooleanModifier`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BoolOp {
    Override,
    And,
    Nand,
    Or,
    Nor,
    Xor,
    Xnor,
}

/// An attribute map entry or track of a discrete attribute: the operation and its argument.
#[derive(Clone, Debug, PartialEq)]
struct DiscreteModifier {
    op: BoolOp,
    argument: Discrete,
}

impl DiscreteModifier {
    /// `Entry.CODEC`: a plain value (override) or `{modifier, argument}`.
    fn parse(kind: DiscreteKind, v: &Value) -> Option<DiscreteModifier> {
        if let Some(value) = Discrete::parse_kind(kind, v) {
            return Some(DiscreteModifier {
                op: BoolOp::Override,
                argument: value,
            });
        }
        let o = v.as_object()?;
        let op = bool_op(kind, o.get("modifier"))?;
        Some(DiscreteModifier {
            op,
            argument: Discrete::parse_kind(kind, o.get("argument")?)?,
        })
    }

    fn apply(&self, subject: &Discrete) -> Discrete {
        let (Discrete::Bool(s), Discrete::Bool(a)) = (subject, &self.argument) else {
            return self.argument.clone();
        };
        let (s, a) = (*s, *a);
        Discrete::Bool(match self.op {
            BoolOp::Override => a,
            BoolOp::And => a && s,
            BoolOp::Nand => !a || !s,
            BoolOp::Or => a || s,
            BoolOp::Nor => !a && !s,
            BoolOp::Xor => a ^ s,
            BoolOp::Xnor => a == s,
        })
    }
}

/// The modifier of a discrete attribute's entry (booleans have `BOOLEAN_LIBRARY`).
fn bool_op(kind: DiscreteKind, name: Option<&Value>) -> Option<BoolOp> {
    let Some(name) = name else {
        return Some(BoolOp::Override);
    };
    let op = match name.as_str()? {
        "override" => BoolOp::Override,
        "and" => BoolOp::And,
        "nand" => BoolOp::Nand,
        "or" => BoolOp::Or,
        "nor" => BoolOp::Nor,
        "xor" => BoolOp::Xor,
        "xnor" => BoolOp::Xnor,
        _ => return None,
    };
    (op == BoolOp::Override || kind == DiscreteKind::Bool).then_some(op)
}

/// The discrete attributes of an attribute map.
fn discrete_map(v: Option<&Value>) -> Box<[(u16, DiscreteModifier)]> {
    let Some(map) = v.and_then(Value::as_object) else {
        return Box::default();
    };
    let mut out: Vec<(u16, DiscreteModifier)> = map
        .iter()
        .filter_map(|(k, v)| {
            let index = discrete_attribute(k)?;
            let kind = DISCRETE_ATTRIBUTES.get(usize::from(index))?.kind;
            Some((index, DiscreteModifier::parse(kind, v)?))
        })
        .collect();
    out.sort_by_key(|(a, _)| *a);
    out.dedup_by_key(|(a, _)| *a);
    out.into()
}

/// A timeline's track of a discrete attribute: keyframes without interpolation
/// (`LerpFunction.ofStep(1)`: the earlier keyframe's value until the next one is reached).
#[derive(Clone, Debug)]
struct DiscreteTrack {
    op: BoolOp,
    keyframes: Box<[(i32, Discrete)]>,
    period: Option<i32>,
    clock: usize,
}

impl DiscreteTrack {
    fn parse(kind: DiscreteKind, v: &Value, period: Option<i32>, clock: usize) -> Option<Self> {
        let o = v.as_object()?;
        let op = bool_op(kind, o.get("modifier"))?;
        let keyframes = o
            .get("keyframes")?
            .as_array()?
            .iter()
            .map(|k| {
                let ticks = i32::try_from(k.get("ticks")?.as_i64()?).ok()?;
                Some((ticks, Discrete::parse_kind(kind, k.get("value")?)?))
            })
            .collect::<Option<Box<[_]>>>()?;
        if keyframes.is_empty() {
            return None;
        }
        Some(DiscreteTrack {
            op,
            keyframes,
            period,
            clock,
        })
    }

    /// `KeyframeTrackSampler.sample` with a step: the last keyframe reached; before the first
    /// one the last (periodic) or the first.
    fn sample(&self, ticks: i64) -> &Discrete {
        let t = match self.period {
            Some(p) => ticks.rem_euclid(i64::from(p)),
            None => ticks,
        };
        let reached = self
            .keyframes
            .iter()
            .rev()
            .find(|(at, _)| i64::from(*at) <= t);
        match (reached, self.period) {
            (Some((_, v)), _) => v,
            (None, Some(_)) => &self.keyframes[self.keyframes.len() - 1].1,
            (None, None) => &self.keyframes[0].1,
        }
    }
}

/// The operation of a float modifier (`AttributeModifier.FLOAT_LIBRARY` and `override`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Override,
    AlphaBlend,
    Add,
    Subtract,
    Multiply,
    Minimum,
    Maximum,
}

impl Op {
    fn parse(name: &str) -> Option<Op> {
        Some(match name {
            "override" => Op::Override,
            "alpha_blend" => Op::AlphaBlend,
            "add" => Op::Add,
            "subtract" => Op::Subtract,
            "multiply" => Op::Multiply,
            "minimum" => Op::Minimum,
            "maximum" => Op::Maximum,
            _ => return None,
        })
    }

    /// `apply(subject, argument)`; `alpha` only counts for `alpha_blend`.
    fn apply(self, subject: f32, (value, alpha): (f32, f32)) -> f32 {
        match self {
            Op::Override => value,
            Op::AlphaBlend => lerp(alpha, subject, value),
            Op::Add => subject + value,
            Op::Subtract => subject - value,
            Op::Multiply => subject * value,
            Op::Minimum => java_min(subject, value),
            Op::Maximum => java_max(subject, value),
        }
    }

    /// The argument of a modifier: a float, for `alpha_blend` a `FloatWithAlpha` (a float or
    /// `{value, alpha}`).
    fn argument(self, v: &Value) -> Option<(f32, f32)> {
        if let Some(f) = number(v) {
            return Some((f, 1.0));
        }
        if self != Op::AlphaBlend {
            return None;
        }
        let o = v.as_object()?;
        let alpha = match o.get("alpha") {
            Some(a) => number(a)?,
            None => 1.0,
        };
        Some((number(o.get("value")?)?, alpha))
    }
}

#[allow(clippy::cast_possible_truncation)]
fn number(v: &Value) -> Option<f32> {
    v.as_f64().map(|f| f as f32)
}

/// `Mth.lerp(float, float, float)`.
fn lerp(delta: f32, start: f32, end: f32) -> f32 {
    start + delta * (end - start)
}

/// `Math.min(float, float)`.
fn java_min(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() {
        f32::NAN
    } else if a == 0.0 && b == 0.0 {
        if a.is_sign_negative() { a } else { b }
    } else if a <= b {
        a
    } else {
        b
    }
}

/// `Math.max(float, float)`.
fn java_max(a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() {
        f32::NAN
    } else if a == 0.0 && b == 0.0 {
        if a.is_sign_negative() { b } else { a }
    } else if a >= b {
        a
    } else {
        b
    }
}

/// An `EnvironmentAttributeMap` entry: a modifier with its argument.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Modifier {
    op: Op,
    argument: (f32, f32),
}

impl Modifier {
    /// `Entry.CODEC`: a plain value (override) or `{modifier, argument}`.
    fn parse(v: &Value) -> Option<Modifier> {
        if let Some(f) = number(v) {
            return Some(Modifier {
                op: Op::Override,
                argument: (f, 1.0),
            });
        }
        let o = v.as_object()?;
        let op = match o.get("modifier") {
            Some(m) => Op::parse(m.as_str()?)?,
            None => Op::Override,
        };
        Some(Modifier {
            op,
            argument: op.argument(o.get("argument")?)?,
        })
    }

    fn apply(&self, subject: f32) -> f32 {
        self.op.apply(subject, self.argument)
    }
}

/// The float attributes of an attribute map (`attributes` of a dimension type or a biome).
fn attribute_map(v: Option<&Value>) -> Box<[(u16, Modifier)]> {
    let Some(map) = v.and_then(Value::as_object) else {
        return Box::default();
    };
    let mut out: Vec<(u16, Modifier)> = map
        .iter()
        .filter_map(|(k, v)| Some((float_attribute(k)?, Modifier::parse(v)?)))
        .collect();
    out.sort_by_key(|(a, _)| *a);
    out.into()
}

fn lookup(map: &[(u16, Modifier)], attribute: u16) -> Option<&Modifier> {
    map.binary_search_by_key(&attribute, |(a, _)| *a)
        .ok()
        .map(|i| &map[i].1)
}

/// `EasingType`.
#[derive(Clone, Copy, Debug)]
enum Easing {
    Named(fn(f32) -> f32),
    CubicBezier([f32; 4]),
}

impl Easing {
    fn parse(v: &Value) -> Option<Easing> {
        if let Some(name) = v.as_str() {
            return named_easing(name).map(Easing::Named);
        }
        let c = v.get("cubic_bezier")?.as_array()?;
        let c: Vec<f32> = c.iter().map(number).collect::<Option<_>>()?;
        Some(Easing::CubicBezier(c.try_into().ok()?))
    }

    fn apply(self, x: f32) -> f32 {
        match self {
            Easing::Named(f) => f(x),
            Easing::CubicBezier([x1, y1, x2, y2]) => crate::mob::cubic_bezier(x1, y1, x2, y2, x),
        }
    }
}

/// `Mth.sin(double)`.
fn msin(x: f32) -> f32 {
    vanillite_base::math::sin(f64::from(x))
}

/// `Mth.cos(double)`.
fn mcos(x: f32) -> f32 {
    vanillite_base::math::cos(f64::from(x))
}

fn pow(base: f64, exponent: f64) -> f64 {
    base.powf(exponent)
}

/// `Ease.outBounce`.
fn out_bounce(x: f32) -> f32 {
    let sq = |v: f32| v * v;
    if x < 0.363_636_37 {
        7.5625 * sq(x)
    } else if x < 0.727_272_75 {
        7.5625 * sq(x - 0.545_454_56) + 0.75
    } else if f64::from(x) < 0.909_090_909_090_909_1 {
        7.5625 * sq(x - 0.818_181_8) + 0.9375
    } else {
        7.5625 * sq(x - 0.954_545_44) + 0.984_375
    }
}

/// The simple easings of `EasingType.SIMPLE_REGISTRY` (`Ease`).
#[allow(clippy::cast_possible_truncation, clippy::too_many_lines)]
fn named_easing(name: &str) -> Option<fn(f32) -> f32> {
    const C4: f32 = (std::f64::consts::PI * 2.0 / 3.0) as f32;
    const HALF_PI: f32 = std::f64::consts::FRAC_PI_2 as f32;
    const PI: f32 = std::f64::consts::PI as f32;
    let f: fn(f32) -> f32 = match name {
        "constant" => |_| 0.0,
        "linear" => |x| x,
        "in_back" => |x| x * x * (2.701_58 * x - 1.701_58),
        "in_bounce" => |x| 1.0 - out_bounce(1.0 - x),
        "in_circ" => |x| (-f64::from(1.0 - x * x).sqrt()) as f32 + 1.0,
        "in_cubic" => |x| x * x * x,
        "in_elastic" => |x| {
            if x == 0.0 {
                0.0
            } else if x == 1.0 {
                1.0
            } else {
                let x = f64::from(x);
                (-pow(2.0, 10.0 * x - 10.0) * ((x * 10.0 - 10.75) * f64::from(C4)).sin()) as f32
            }
        },
        "in_expo" => |x| {
            if x == 0.0 {
                0.0
            } else {
                pow(2.0, 10.0 * f64::from(x) - 10.0) as f32
            }
        },
        "in_quad" => |x| x * x,
        "in_quart" => |x| (x * x) * (x * x),
        "in_quint" => |x| (x * x) * (x * x) * x,
        "in_sine" => |x| 1.0 - mcos(x * HALF_PI),
        "in_out_back" => |x| {
            if x < 0.5 {
                4.0 * x * x * (7.189_819 * x - 2.594_909_4) / 2.0
            } else {
                let dt = 2.0 * x - 2.0;
                (dt * dt * (3.594_909_4 * dt + 2.594_909_4) + 2.0) / 2.0
            }
        },
        "in_out_bounce" => |x| {
            if x < 0.5 {
                (1.0 - out_bounce(1.0 - 2.0 * x)) / 2.0
            } else {
                (1.0 + out_bounce(2.0 * x - 1.0)) / 2.0
            }
        },
        "in_out_circ" => |x| {
            let x = f64::from(x);
            if x < 0.5 {
                ((1.0 - (1.0 - pow(2.0 * x, 2.0)).sqrt()) / 2.0) as f32
            } else {
                (((1.0 - pow(-2.0 * x + 2.0, 2.0)).sqrt() + 1.0) / 2.0) as f32
            }
        },
        "in_out_cubic" => |x| {
            if x < 0.5 {
                4.0 * x * x * x
            } else {
                (1.0 - pow(-2.0 * f64::from(x) + 2.0, 3.0) / 2.0) as f32
            }
        },
        "in_out_elastic" => |x| {
            if x == 0.0 {
                0.0
            } else if x == 1.0 {
                1.0
            } else {
                let c5 = f64::from(PI * 4.0 / 9.0);
                let xd = f64::from(x);
                let sin = ((20.0 * xd - 11.125) * c5).sin();
                if x < 0.5 {
                    (-(pow(2.0, 20.0 * xd - 10.0) * sin) / 2.0) as f32
                } else {
                    (pow(2.0, -20.0 * xd + 10.0) * sin / 2.0 + 1.0) as f32
                }
            }
        },
        "in_out_expo" => |x| {
            let xd = f64::from(x);
            if x < 0.5 {
                if x == 0.0 {
                    0.0
                } else {
                    (pow(2.0, 20.0 * xd - 10.0) / 2.0) as f32
                }
            } else if x == 1.0 {
                1.0
            } else {
                ((2.0 - pow(2.0, -20.0 * xd + 10.0)) / 2.0) as f32
            }
        },
        "in_out_quad" => |x| {
            if x < 0.5 {
                2.0 * x * x
            } else {
                (1.0 - pow(-2.0 * f64::from(x) + 2.0, 2.0) / 2.0) as f32
            }
        },
        "in_out_quart" => |x| {
            if x < 0.5 {
                8.0 * (x * x) * (x * x)
            } else {
                (1.0 - pow(-2.0 * f64::from(x) + 2.0, 4.0) / 2.0) as f32
            }
        },
        "in_out_quint" => |x| {
            if x < 0.5 {
                16.0 * x * x * x * x * x
            } else {
                (1.0 - pow(-2.0 * f64::from(x) + 2.0, 5.0) / 2.0) as f32
            }
        },
        "in_out_sine" => |x| -(mcos(PI * x) - 1.0) / 2.0,
        "out_back" => |x| {
            let d = x - 1.0;
            1.0 + 2.701_58 * (d * d * d) + 1.701_58 * (d * d)
        },
        "out_bounce" => out_bounce,
        "out_circ" => |x| f64::from(1.0 - (x - 1.0) * (x - 1.0)).sqrt() as f32,
        "out_cubic" => |x| {
            let d = 1.0 - x;
            1.0 - d * d * d
        },
        "out_elastic" => |x| {
            if x == 0.0 {
                0.0
            } else if x == 1.0 {
                1.0
            } else {
                let x = f64::from(x);
                (pow(2.0, -10.0 * x) * ((x * 10.0 - 0.75) * f64::from(C4)).sin() + 1.0) as f32
            }
        },
        "out_expo" => |x| {
            if x == 1.0 {
                1.0
            } else {
                1.0 - pow(2.0, -10.0 * f64::from(x)) as f32
            }
        },
        "out_quad" => |x| 1.0 - (1.0 - x) * (1.0 - x),
        "out_quart" => |x| {
            let d = (1.0 - x) * (1.0 - x);
            1.0 - d * d
        },
        "out_quint" => |x| 1.0 - pow(1.0 - f64::from(x), 5.0) as f32,
        "out_sine" => |x| msin(x * HALF_PI),
        _ => return None,
    };
    Some(f)
}

/// `KeyframeTrackSampler.Segment`.
#[derive(Clone, Copy, Debug)]
struct Segment {
    easing: Easing,
    from: (f32, f32),
    from_ticks: i32,
    to: (f32, f32),
    to_ticks: i32,
}

/// A timeline's track of one attribute (`AttributeTrackSampler`).
#[derive(Clone, Debug)]
struct Track {
    op: Op,
    segments: Box<[Segment]>,
    period: Option<i32>,
    /// Index of the timeline's clock.
    clock: usize,
}

impl Track {
    /// `AttributeTrack` with `KeyframeTrackSampler.bakeSegments`.
    fn parse(v: &Value, period: Option<i32>, clock: usize) -> Option<Track> {
        let o = v.as_object()?;
        let op = match o.get("modifier") {
            Some(m) => Op::parse(m.as_str()?)?,
            None => Op::Override,
        };
        let easing = match o.get("ease") {
            Some(e) => Easing::parse(e)?,
            None => Easing::Named(|x| x),
        };
        let keyframes: Vec<(i32, (f32, f32))> = o
            .get("keyframes")?
            .as_array()?
            .iter()
            .map(|k| {
                let ticks = i32::try_from(k.get("ticks")?.as_i64()?).ok()?;
                Some((ticks, op.argument(k.get("value")?)?))
            })
            .collect::<Option<_>>()?;
        let (&first, &last) = (keyframes.first()?, keyframes.last()?);
        let segment =
            |from: (i32, (f32, f32)), from_ticks, to: (i32, (f32, f32)), to_ticks| Segment {
                easing,
                from: from.1,
                from_ticks,
                to: to.1,
                to_ticks,
            };
        let mut segments = Vec::new();
        if keyframes.len() == 1 {
            segments.push(Segment {
                easing: Easing::Named(|_| 0.0),
                from: first.1,
                from_ticks: 0,
                to: first.1,
                to_ticks: 0,
            });
        } else {
            if let Some(p) = period {
                segments.push(segment(last, last.0 - p, first, first.0));
            }
            for pair in keyframes.windows(2) {
                segments.push(segment(pair[0], pair[0].0, pair[1], pair[1].0));
            }
            if let Some(p) = period {
                segments.push(segment(last, last.0, first, first.0 + p));
            }
        }
        Some(Track {
            op,
            segments: segments.into(),
            period,
            clock,
        })
    }

    /// `KeyframeTrackSampler.sample(ticks)`.
    fn sample(&self, ticks: i64) -> (f32, f32) {
        let ticks = match self.period {
            Some(p) => ticks.rem_euclid(i64::from(p)),
            None => ticks,
        };
        let Some(last) = self.segments.last() else {
            return (0.0, 1.0);
        };
        let s = self
            .segments
            .iter()
            .find(|s| ticks < i64::from(s.to_ticks))
            .unwrap_or(last);
        if ticks <= i64::from(s.from_ticks) {
            s.from
        } else if ticks >= i64::from(s.to_ticks) {
            s.to
        } else {
            #[allow(clippy::cast_precision_loss)]
            let alpha =
                (ticks - i64::from(s.from_ticks)) as f32 / (s.to_ticks - s.from_ticks) as f32;
            let eased = s.easing.apply(alpha);
            (lerp(eased, s.from.0, s.to.0), lerp(eased, s.from.1, s.to.1))
        }
    }
}

/// A dimension type's attributes and timelines.
#[derive(Clone, Debug, Default)]
struct DimensionLayers {
    constants: Box<[(u16, Modifier)]>,
    discrete: Box<[(u16, DiscreteModifier)]>,
    /// Indices into [`EnvironmentAttributes::timelines`], in the dimension type's order.
    timelines: Box<[usize]>,
}

/// A timeline's float tracks, by attribute.
#[derive(Clone, Debug, Default)]
struct TimelineTracks {
    tracks: Box<[(u16, Track)]>,
    discrete: Box<[(u16, DiscreteTrack)]>,
}

/// The weather layers (`WeatherAttributes.RAIN`, `THUNDER`) of the float attributes.
fn weather_modifier(attribute: &str, thunder: bool) -> Option<Modifier> {
    let alpha = if thunder { 0.527_343_75 } else { 0.3125 };
    Some(match attribute {
        "minecraft:gameplay/sky_light_level" => Modifier {
            op: Op::AlphaBlend,
            argument: (4.0, alpha),
        },
        "minecraft:visual/sky_light_factor" => Modifier {
            op: Op::AlphaBlend,
            argument: (0.24, alpha),
        },
        "minecraft:visual/star_brightness" => Modifier {
            op: Op::Override,
            argument: (0.0, 1.0),
        },
        _ => return None,
    })
}

/// Where and when an attribute is read.
#[allow(missing_debug_implementations)]
#[derive(Clone, Copy)]
pub struct Sample<'a> {
    /// The dimension type of the level.
    pub dimension_type: &'a str,
    /// The noise biome at the position (`getNoiseBiomeAtPosition`); `None` for the dimension
    /// value.
    pub biome: Option<&'a str>,
    /// The total ticks of a clock by index.
    pub clock_ticks: &'a dyn Fn(usize) -> i64,
    /// `canHaveWeather` with the rain and thunder levels (`getRainLevel(1)`,
    /// `getThunderLevel(1)`).
    pub weather: Option<(f32, f32)>,
}

/// The compiled environment attribute layers of the server's data.
#[derive(Clone, Debug, Default)]
pub struct EnvironmentAttributes {
    dimension_types: HashMap<String, DimensionLayers>,
    biomes: HashMap<String, Box<[(u16, Modifier)]>>,
    discrete_biomes: HashMap<String, Box<[(u16, DiscreteModifier)]>>,
    timelines: Vec<TimelineTracks>,
}

impl EnvironmentAttributes {
    /// Compiles the layers: `timelines` are `(id, json)` with the index of their clock,
    /// `timeline_tag` resolves a timeline tag (without `#`) to timeline ids.
    pub fn load<'a>(
        dimension_types: impl IntoIterator<Item = (&'a str, &'a Value)>,
        biomes: impl IntoIterator<Item = (&'a str, &'a Value)>,
        timelines: impl IntoIterator<Item = (&'a str, &'a Value, usize)>,
        timeline_tag: &dyn Fn(&str) -> Vec<String>,
    ) -> EnvironmentAttributes {
        let mut ids = HashMap::new();
        let mut compiled = Vec::new();
        for (id, json, clock) in timelines {
            let period = json
                .get("period_ticks")
                .and_then(Value::as_i64)
                .and_then(|p| i32::try_from(p).ok());
            let mut tracks: Vec<(u16, Track)> = json
                .get("tracks")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
                .filter_map(|(k, v)| Some((float_attribute(k)?, Track::parse(v, period, clock)?)))
                .collect();
            tracks.sort_by_key(|(a, _)| *a);
            let mut discrete: Vec<(u16, DiscreteTrack)> = json
                .get("tracks")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
                .filter_map(|(k, v)| {
                    let index = discrete_attribute(k)?;
                    let kind = DISCRETE_ATTRIBUTES.get(usize::from(index))?.kind;
                    Some((index, DiscreteTrack::parse(kind, v, period, clock)?))
                })
                .collect();
            discrete.sort_by_key(|(a, _)| *a);
            ids.insert(id.to_owned(), compiled.len());
            compiled.push(TimelineTracks {
                tracks: tracks.into(),
                discrete: discrete.into(),
            });
        }
        let dimension_types = dimension_types
            .into_iter()
            .map(|(id, json)| {
                let mut timelines = Vec::new();
                let mut add = |entry: &str| match entry.strip_prefix('#') {
                    Some(tag) => timelines
                        .extend(timeline_tag(tag).iter().filter_map(|t| ids.get(t).copied())),
                    None => timelines.extend(ids.get(entry).copied()),
                };
                match json.get("timelines") {
                    Some(Value::String(s)) => add(s),
                    Some(Value::Array(a)) => a.iter().filter_map(Value::as_str).for_each(&mut add),
                    _ => {}
                }
                let layers = DimensionLayers {
                    constants: attribute_map(json.get("attributes")),
                    discrete: discrete_map(json.get("attributes")),
                    timelines: timelines.into(),
                };
                (id.to_owned(), layers)
            })
            .collect();
        let mut discrete_biomes = HashMap::new();
        let biomes = biomes
            .into_iter()
            .map(|(id, json)| {
                let discrete = discrete_map(json.get("attributes"));
                if !discrete.is_empty() {
                    discrete_biomes.insert(id.to_owned(), discrete);
                }
                (id.to_owned(), attribute_map(json.get("attributes")))
            })
            .filter(|(_, map)| !map.is_empty())
            .collect();
        EnvironmentAttributes {
            dimension_types,
            biomes,
            discrete_biomes,
            timelines: compiled,
        }
    }

    /// `EnvironmentAttributeSystem.getValue` (with a biome) or `getDimensionValue` (without)
    /// of the discrete attribute `attribute`: the dimension type's value, the biome's, the
    /// timelines' and the weather's (`bees_stay_in_hive` once it fully rains).
    pub fn discrete_value(&self, attribute: u16, at: &Sample<'_>) -> Discrete {
        let mut value = Discrete::default_of(attribute);
        let find = |map: &[(u16, DiscreteModifier)]| {
            map.binary_search_by_key(&attribute, |(a, _)| *a)
                .ok()
                .map(|i| map[i].1.clone())
        };
        let dimension = self.dimension_types.get(at.dimension_type);
        if let Some(m) = dimension.and_then(|d| find(&d.discrete)) {
            value = m.apply(&value);
        }
        if let Some(m) = at
            .biome
            .and_then(|b| self.discrete_biomes.get(b))
            .and_then(|map| find(map))
        {
            value = m.apply(&value);
        }
        for &t in dimension.map_or(&[][..], |d| &d.timelines) {
            let Some(tracks) = self.timelines.get(t) else {
                continue;
            };
            if let Ok(i) = tracks
                .discrete
                .binary_search_by_key(&attribute, |(a, _)| *a)
            {
                let track = &tracks.discrete[i].1;
                let m = DiscreteModifier {
                    op: track.op,
                    argument: track.sample((at.clock_ticks)(track.clock)).clone(),
                };
                value = m.apply(&value);
            }
        }
        if let Some((rain_level, thunder)) = at.weather
            && DISCRETE_ATTRIBUTES
                .get(usize::from(attribute))
                .map(|a| a.name)
                == Some("minecraft:gameplay/bees_stay_in_hive")
            // `WeatherAttributes.addLayer`: a boolean's state-change lerp is `ofStep(0)`, so
            // any rain or thunder sets it.
            && (rain_level - thunder > 0.0 || thunder > 0.0)
        {
            value = Discrete::Bool(true);
        }
        value
    }

    /// `EnvironmentAttributeSystem.getValue` (with a biome) or `getDimensionValue` (without)
    /// of the float attribute `attribute`.
    pub fn float_value(&self, attribute: u16, at: &Sample<'_>) -> f32 {
        let Some(def) = FLOAT_ATTRIBUTES.get(usize::from(attribute)) else {
            return 0.0;
        };
        let dimension = self.dimension_types.get(at.dimension_type);
        let mut value = def.default;
        if let Some(m) = dimension.and_then(|d| lookup(&d.constants, attribute)) {
            value = m.apply(value);
        }
        if let Some(m) = at
            .biome
            .and_then(|b| self.biomes.get(b))
            .and_then(|map| lookup(map, attribute))
        {
            value = m.apply(value);
        }
        for &t in dimension.map_or(&[][..], |d| &d.timelines) {
            let Some(tracks) = self.timelines.get(t) else {
                continue;
            };
            if let Ok(i) = tracks.tracks.binary_search_by_key(&attribute, |(a, _)| *a) {
                let track = &tracks.tracks[i].1;
                value = track
                    .op
                    .apply(value, track.sample((at.clock_ticks)(track.clock)));
            }
        }
        if let Some((rain_level, thunder)) = at.weather {
            let rain = rain_level - thunder;
            if rain > 0.0
                && let Some(m) = weather_modifier(def.name, false)
            {
                value = lerp(rain, value, m.apply(value));
            }
            if thunder > 0.0
                && let Some(m) = weather_modifier(def.name, true)
            {
                value = lerp(thunder, value, m.apply(value));
            }
        }
        // `AttributeRange.sanitize` (`Mth.clamp`; NaN stays NaN).
        if value < def.min {
            def.min
        } else if value > def.max {
            def.max
        } else {
            value
        }
    }
}
