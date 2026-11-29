//! Text components: JSON strings until 1.21.5, NBT since (`UnflattenTextComponentFix`), and the
//! fixes of their NBT form.

use std::fmt::Write as _;

use soulshale_nbt::{Compound, Tag};

use super::{Ctx, compound_mut, get_str, item, list_mut, rename};

/// The fixes of one version step of a text component value.
pub(super) fn step(tag: &mut Tag, key: i32) {
    match key {
        4290_0 => {
            if let Tag::String(json) = tag {
                *tag = unflatten(json);
            }
        }
        4291_0 => visit(tag, &mut |c| {
            legacy_hover_event(c);
            for flag in [
                "bold",
                "italic",
                "underlined",
                "strikethrough",
                "obfuscated",
            ] {
                if let Some(Tag::String(value)) = c.get(flag) {
                    let value = value.eq_ignore_ascii_case("true");
                    c.insert(flag, value);
                }
            }
        }),
        4292_0 => visit(tag, &mut hover_and_click_event),
        _ => {}
    }
}

/// The fixes of one version step of an optional text field.
pub(super) fn field_step(c: &mut Compound, field: &str, key: i32) {
    if let Some(tag) = c.get_mut(field) {
        step(tag, key);
    }
}

/// The fixes of one version step of a list of text components.
pub(super) fn list_step(c: &mut Compound, field: &str, key: i32) {
    if let Some(lines) = list_mut(c, field) {
        for line in lines {
            step(line, key);
        }
    }
}

/// The item stacks in the hover events of a text component (typed since 1.21.5): fixed from
/// 1.21.5 on, as they were plain JSON before.
pub(super) fn children(tag: &mut Tag, cx: Ctx) {
    let cx = cx.at_least(4292_0);
    visit(tag, &mut |c| {
        if let Some(hover) = compound_mut(c, "hover_event")
            && get_str(hover, "action") == Some("show_item")
        {
            item::item_fields(hover, cx);
        }
    });
}

/// Calls `f` on every compound of a text component, nested ones (`extra`, `separator`, hover
/// texts) after their parent.
fn visit(tag: &mut Tag, f: &mut dyn FnMut(&mut Compound)) {
    match tag {
        Tag::List(list) => list.0.iter_mut().for_each(|t| visit(t, f)),
        Tag::Compound(c) => {
            f(c);
            if let Some(extra) = list_mut(c, "extra") {
                extra.iter_mut().for_each(|t| visit(t, f));
            }
            if let Some(separator) = c.get_mut("separator") {
                visit(separator, f);
            }
            // Before 1.21.5 (4292) `hoverEvent` holds `contents`, since `hover_event` holds
            // the fields itself.
            for (hover, text, entity_name) in [
                ("hoverEvent", "contents", ["contents", "name"]),
                ("hover_event", "value", ["name", ""]),
            ] {
                let Some(event) = compound_mut(c, hover) else {
                    continue;
                };
                match get_str(event, "action") {
                    Some("show_text") => {
                        if let Some(text) = event.get_mut(text) {
                            visit(text, f);
                        }
                    }
                    Some("show_entity") => {
                        let name = if entity_name[1].is_empty() {
                            event.get_mut(entity_name[0])
                        } else {
                            compound_mut(event, entity_name[0])
                                .and_then(|c| c.get_mut(entity_name[1]))
                        };
                        if let Some(name) = name {
                            visit(name, f);
                        }
                    }
                    _ => {}
                }
            }
        }
        _ => {}
    }
}

/// `UnflattenTextComponentFix.unflattenJson`: the JSON as NBT, the string itself if it is no
/// JSON (or `null`).
pub(super) fn unflatten(json: &str) -> Tag {
    serde_json::from_str::<serde_json::Value>(json)
        .ok()
        .and_then(|value| from_json(&value))
        .unwrap_or_else(|| Tag::String(json.to_owned()))
}

/// `JsonOps.convertTo(NbtOps)`: integral numbers as the smallest integer type, others as float
/// if exact, else double; booleans as bytes; `null` dropped.
fn from_json(value: &serde_json::Value) -> Option<Tag> {
    use serde_json::Value;
    Some(match value {
        Value::Null => return None,
        Value::Bool(b) => Tag::from(*b),
        Value::Number(n) => {
            let integral = n.as_i64().or_else(|| {
                n.as_f64()
                    .filter(|d| d.fract() == 0.0 && d.abs() < 9.2e18)
                    .map(|d| d as i64)
            });
            match integral {
                Some(l) => {
                    if let Ok(b) = i8::try_from(l) {
                        Tag::Byte(b)
                    } else if let Ok(s) = i16::try_from(l) {
                        Tag::Short(s)
                    } else if let Ok(i) = i32::try_from(l) {
                        Tag::Int(i)
                    } else {
                        Tag::Long(l)
                    }
                }
                None => {
                    let d = n.as_f64().unwrap_or(0.0);
                    #[allow(clippy::cast_possible_truncation)]
                    let f = d as f32;
                    if f64::from(f) == d {
                        Tag::Float(f)
                    } else {
                        Tag::Double(d)
                    }
                }
            }
        }
        Value::String(s) => Tag::String(s.clone()),
        Value::Array(items) => super::list_of(items.iter().filter_map(from_json).collect()),
        Value::Object(map) => {
            let mut c = Compound::with_capacity(map.len());
            for (key, value) in map {
                if let Some(value) = from_json(value) {
                    c.insert(key.as_str(), value);
                }
            }
            Tag::Compound(c)
        }
    })
}

/// `LegacyHoverEventFix`: hover events with a legacy `value`.
fn legacy_hover_event(c: &mut Compound) {
    let Some(event) = compound_mut(c, "hoverEvent") else {
        return;
    };
    if event.get("value").is_none() {
        return;
    }
    if get_str(event, "action") == Some("show_text") {
        rename(event, "value", "contents");
    } else {
        let mut text = String::from("Legacy hoverEvent: ");
        stable_json(&Tag::Compound(event.clone()), &mut text);
        let mut contents = Compound::new();
        contents.insert("text", text);
        let mut placeholder = Compound::new();
        placeholder.insert("action", "show_text");
        placeholder.insert("contents", contents);
        *event = placeholder;
    }
}

/// `GsonHelper.toStableString` of an NBT value converted to JSON: keys sorted, no spaces.
fn stable_json(tag: &Tag, out: &mut String) {
    match tag {
        Tag::Byte(v) => {
            let _ = write!(out, "{v}");
        }
        Tag::Short(v) => {
            let _ = write!(out, "{v}");
        }
        Tag::Int(v) => {
            let _ = write!(out, "{v}");
        }
        Tag::Long(v) => {
            let _ = write!(out, "{v}");
        }
        Tag::Float(v) => {
            let _ = write!(out, "{v:?}");
        }
        Tag::Double(v) => {
            let _ = write!(out, "{v:?}");
        }
        Tag::String(s) => json_string(s, out),
        Tag::ByteArray(v) => json_array(v.iter().map(|&b| Tag::Byte(b)), out),
        Tag::IntArray(v) => json_array(v.iter().map(|&i| Tag::Int(i)), out),
        Tag::LongArray(v) => json_array(v.iter().map(|&l| Tag::Long(l)), out),
        Tag::List(list) => json_array(list.0.iter().cloned(), out),
        Tag::Compound(c) => {
            let mut entries: Vec<(&str, &Tag)> = c.iter().collect();
            entries.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
            entries.dedup_by(|a, b| a.0 == b.0);
            out.push('{');
            for (i, (name, value)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                json_string(name, out);
                out.push(':');
                stable_json(value, out);
            }
            out.push('}');
        }
    }
}

fn json_array(items: impl Iterator<Item = Tag>, out: &mut String) {
    out.push('[');
    for (i, item) in items.enumerate() {
        if i > 0 {
            out.push(',');
        }
        stable_json(&item, out);
    }
    out.push(']');
}

/// A JSON string as Gson's `JsonWriter` writes it.
fn json_string(s: &str, out: &mut String) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\u{c}' => out.push_str("\\f"),
            '\u{2028}' | '\u{2029}' => {
                let _ = write!(out, "\\u{:04x}", u32::from(ch));
            }
            c if u32::from(c) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// `TextComponentHoverAndClickEventFix`.
fn hover_and_click_event(c: &mut Compound) {
    if let Some(Tag::Compound(mut event)) = c.remove("hoverEvent") {
        match get_str(&event, "action").unwrap_or("") {
            "show_text" => rename(&mut event, "contents", "value"),
            "show_item" => {
                if let Some(Tag::Compound(contents)) = event.remove("contents") {
                    for field in ["id", "count", "components"] {
                        if let Some(value) = contents.get(field) {
                            event.insert(field, value.clone());
                        }
                    }
                }
            }
            "show_entity" => {
                if let Some(Tag::Compound(contents)) = event.remove("contents") {
                    for (from, to) in [("id", "uuid"), ("type", "id"), ("name", "name")] {
                        if let Some(value) = contents.get(from) {
                            event.insert(to, value.clone());
                        }
                    }
                }
            }
            _ => {}
        }
        c.insert("hover_event", event);
    } else if let Some(event) = c.remove("hoverEvent") {
        c.insert("hover_event", event);
    }
    if let Some(event) = c.remove("clickEvent") {
        if let Tag::Compound(mut event) = event {
            if click_event(&mut event) {
                c.insert("click_event", event);
            }
        } else {
            c.insert("click_event", event);
        }
    }
}

/// `TextComponentHoverAndClickEventFix.fixClickEvent`; false if the event is dropped.
fn click_event(event: &mut Compound) -> bool {
    let value = get_str(event, "value").unwrap_or("").to_owned();
    match get_str(event, "action").unwrap_or("") {
        "open_url" => {
            if !valid_uri(&value) {
                return false;
            }
            rename(event, "value", "url");
        }
        "open_file" => rename(event, "value", "path"),
        "run_command" | "suggest_command" => {
            if value.chars().any(|c| c == '§' || c < ' ' || c == '\u{7f}') {
                return false;
            }
            rename(event, "value", "command");
        }
        "change_page" => {
            let page = match event.get("value") {
                Some(Tag::String(s)) => s.parse::<i32>().ok(),
                Some(tag) if super::number(tag).is_some() => Some(super::int_or(Some(tag), 0)),
                _ => None,
            };
            let Some(page) = page else { return false };
            event.remove("value");
            event.insert("page", page.max(1));
        }
        _ => {}
    }
    true
}

/// `new URI(uri)` with an `http` or `https` scheme.
fn valid_uri(uri: &str) -> bool {
    let Some((scheme, rest)) = uri.split_once(':') else {
        return false;
    };
    let scheme_ok = scheme
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'));
    scheme_ok
        && (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
        && !rest.chars().any(|c| {
            c.is_control()
                || c.is_whitespace()
                || matches!(c, '"' | '<' | '>' | '\\' | '^' | '`' | '{' | '|' | '}')
        })
}

/// `LegacyComponentDataFixUtils.createTranslatableComponentJson`.
pub(super) fn translatable_json(key: &str) -> String {
    let mut out = String::from("{\"translate\":");
    json_string(key, &mut out);
    out.push('}');
    out
}

/// `LegacyComponentDataFixUtils.extractTranslationString` of a JSON text component.
pub(super) fn translation_key(json: &str) -> Option<String> {
    match serde_json::from_str::<serde_json::Value>(json).ok()? {
        serde_json::Value::Object(map) => map.get("translate")?.as_str().map(str::to_owned),
        _ => None,
    }
}

/// `ExtraDataFixUtils.getPlainTranslationKey` of an NBT text component: a compound with only
/// `translate`.
pub(super) fn plain_translation_key(tag: &Tag) -> Option<&str> {
    let c = tag.as_compound()?;
    (c.len() == 1).then(|| get_str(c, "translate")).flatten()
}

/// `LegacyComponentDataFixUtils.isStrictlyValidJson`.
pub(super) fn is_strict_json(tag: &Tag) -> bool {
    tag.as_str()
        .is_some_and(|s| serde_json::from_str::<serde_json::Value>(s).is_ok())
}
