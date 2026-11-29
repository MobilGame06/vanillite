//! The error Vanilla reports for SNBT its grammar rejects (`SnbtGrammar` with
//! `Grammar.parseForCommands`): the packrat parser stores every failed terminal and rule action
//! with its position (`ErrorCollector.LongestOnly`), and the first error stored at the furthest
//! position wins. The fast parser ([`soulshale_nbt::snbt`]) reads valid input; only when it
//! fails, this walks Vanilla's grammar rule by rule (same alternatives, cuts, whitespace
//! skipping and restores) to find that error. Without memoisation a rule may run twice at one
//! position; it stores the same errors again, after the first ones, so the winner is the same.

use crate::error::{Arg, CommandError};
use crate::reader::StringReader;

/// The steps one search may take before it gives up (the caller keeps its own error then).
const MAX_STEPS: u32 = 1 << 20;

/// A stored error: the translation key and its argument.
#[derive(Clone)]
struct Reason {
    key: &'static str,
    arg: Option<String>,
}

/// What the rule actions need of a parsed value (`bool(...)` and `uuid(...)` look at it).
enum V {
    /// A number or boolean (`getNumberValue`).
    Num,
    /// A string.
    Str(String),
    /// A map, list or array.
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sign {
    Plus,
    Minus,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ty {
    Byte,
    Short,
    Int,
    Long,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Base {
    Binary,
    Decimal,
    Hex,
}

#[derive(Clone, Copy)]
struct Suffix {
    /// `Some(true)` signed, `Some(false)` unsigned.
    signed: Option<bool>,
    ty: Option<Ty>,
}

struct IntLit {
    sign: Sign,
    base: Base,
    digits: String,
    suffix: Suffix,
}

/// The outcome of one arm of an alternative: a value, a failure, or a failure after a cut
/// (the alternative tries no further arms).
enum Arm<T> {
    Ok(T),
    Fail,
    Cut,
}

/// The error Vanilla's SNBT grammar reports for the value at `start` of `input`. `None` when
/// the grammar accepts it (the parsers disagree; the caller reports its own error) or the
/// search went too deep or too long.
pub(crate) fn vanilla_error(input: &str, start: usize, max_depth: u32) -> Option<CommandError> {
    let mut r = StringReader::new(input);
    r.set_cursor(start);
    let mut g = Grammar {
        r,
        silent: false,
        best: None,
        depth: 0,
        max_depth: max_depth.saturating_add(2),
        steps: 0,
        aborted: false,
    };
    let ok = g.literal().is_some();
    if ok || g.aborted {
        return None;
    }
    let (cursor, reason) = g.best?;
    let args = reason.arg.map(|a| vec![Arg::from(a)]).unwrap_or_default();
    Some(CommandError::new(reason.key, args).at_position(input, cursor))
}

struct Grammar<'a> {
    r: StringReader<'a>,
    /// Inside a lookahead: nothing is stored (`ParseState.silent`).
    silent: bool,
    /// The furthest position and the first error stored there.
    best: Option<(usize, Reason)>,
    depth: u32,
    max_depth: u32,
    steps: u32,
    aborted: bool,
}

const LITERAL: &str = "argument.literal.incorrect";

impl Grammar<'_> {
    fn store(&mut self, cursor: usize, key: &'static str, arg: Option<String>) {
        if self.silent {
            return;
        }
        if self.best.as_ref().is_none_or(|(c, _)| cursor > *c) {
            self.best = Some((cursor, Reason { key, arg }));
        }
    }

    fn store_here(&mut self, key: &'static str) {
        self.store(self.r.cursor(), key, None);
    }

    fn mark(&self) -> usize {
        self.r.cursor()
    }

    fn restore(&mut self, mark: usize) {
        self.r.set_cursor(mark);
    }

    fn step(&mut self) -> bool {
        self.steps = self.steps.saturating_add(1);
        if self.steps > MAX_STEPS {
            self.aborted = true;
        }
        !self.aborted
    }

    /// `StringReaderTerms.character(s)`: skips whitespace, reads one character (also when it
    /// does not match) and stores `argument.literal.incorrect` with `a|b` on a mismatch.
    fn chars(&mut self, a: char, b: Option<char>) -> bool {
        self.r.skip_whitespace();
        let cursor = self.mark();
        if let Some(c) = self.r.read()
            && (c == a || Some(c) == b)
        {
            return true;
        }
        let expected = match b {
            Some(b) => format!("{a}|{b}"),
            None => a.to_string(),
        };
        self.store(cursor, LITERAL, Some(expected));
        false
    }

    fn ch(&mut self, a: char) -> bool {
        self.chars(a, None)
    }

    /// `Term.positiveLookahead` of a terminal: tested silently, the cursor stays.
    fn lookahead(&mut self, accept: impl Fn(char) -> bool) -> bool {
        let mark = self.mark();
        self.r.skip_whitespace();
        let ok = self.r.read().is_some_and(accept);
        self.restore(mark);
        ok
    }

    /// `sign`.
    fn sign(&mut self) -> Option<Sign> {
        let mark = self.mark();
        if self.ch('+') {
            return Some(Sign::Plus);
        }
        self.restore(mark);
        if self.ch('-') {
            return Some(Sign::Minus);
        }
        self.restore(mark);
        None
    }

    fn optional_sign(&mut self) -> Option<Sign> {
        let mark = self.mark();
        let sign = self.sign();
        if sign.is_none() {
            self.restore(mark);
        }
        sign
    }

    /// `b|B`, `s|S`, `i|I` or `l|L` (the alternatives of `integer_suffix`).
    fn type_suffix(&mut self) -> Option<Ty> {
        let mark = self.mark();
        for (c, ty) in [
            ('b', Ty::Byte),
            ('s', Ty::Short),
            ('i', Ty::Int),
            ('l', Ty::Long),
        ] {
            if self.chars(c, Some(c.to_ascii_uppercase())) {
                return Some(ty);
            }
            self.restore(mark);
        }
        None
    }

    /// `integer_suffix`.
    fn integer_suffix(&mut self) -> Option<Suffix> {
        let mark = self.mark();
        for (c, signed) in [('u', false), ('s', true)] {
            if self.chars(c, Some(c.to_ascii_uppercase()))
                && let Some(ty) = self.type_suffix()
            {
                return Some(Suffix {
                    signed: Some(signed),
                    ty: Some(ty),
                });
            }
            self.restore(mark);
        }
        let ty = self.type_suffix()?;
        Some(Suffix {
            signed: None,
            ty: Some(ty),
        })
    }

    /// `NumberRunParseRule`: skips whitespace, then a run of digits and `_` that neither
    /// starts nor ends with `_`.
    fn numeral(&mut self, base: Base) -> Option<String> {
        self.r.skip_whitespace();
        let start = self.mark();
        let digits = self.r.read_while(|c| {
            c == '_'
                || match base {
                    Base::Binary => matches!(c, '0' | '1'),
                    Base::Decimal => c.is_ascii_digit(),
                    Base::Hex => c.is_ascii_hexdigit(),
                }
        });
        self.restore(start);
        if digits.is_empty() {
            let key = match base {
                Base::Binary => "snbt.parser.expected_binary_numeral",
                Base::Decimal => "snbt.parser.expected_decimal_numeral",
                Base::Hex => "snbt.parser.expected_hex_numeral",
            };
            self.store_here(key);
            return None;
        }
        if digits.starts_with('_') || digits.ends_with('_') {
            self.store_here("snbt.parser.underscore_not_allowed");
            return None;
        }
        let digits = digits.to_owned();
        self.restore(start.saturating_add(digits.len()));
        Some(digits)
    }

    /// `integer_literal`.
    fn integer_literal(&mut self) -> Option<IntLit> {
        let mark = self.mark();
        let sign = self.optional_sign().unwrap_or(Sign::Plus);
        let found = match self.integer_body() {
            Arm::Ok(v) => Some(v),
            Arm::Fail | Arm::Cut => None,
        };
        let Some((base, digits)) = found else {
            self.restore(mark);
            return None;
        };
        let suffix_mark = self.mark();
        let suffix = self.integer_suffix().unwrap_or_else(|| {
            self.restore(suffix_mark);
            Suffix {
                signed: None,
                ty: None,
            }
        });
        Some(IntLit {
            sign,
            base,
            digits,
            suffix,
        })
    }

    /// The alternative of `integer_literal` after the sign: `0` with a cut and its forms, or
    /// a decimal numeral.
    fn integer_body(&mut self) -> Arm<(Base, String)> {
        let mark = self.mark();
        if self.ch('0') {
            // Cut: no other arm after this one.
            let inner = self.mark();
            if self.chars('x', Some('X')) {
                return match self.numeral(Base::Hex) {
                    Some(d) => Arm::Ok((Base::Hex, d)),
                    None => {
                        self.restore(mark);
                        Arm::Cut
                    }
                };
            }
            self.restore(inner);
            if self.chars('b', Some('B'))
                && let Some(d) = self.numeral(Base::Binary)
            {
                return Arm::Ok((Base::Binary, d));
            }
            self.restore(inner);
            if self.numeral(Base::Decimal).is_some() {
                self.store_here("snbt.parser.leading_zero_not_allowed");
                self.restore(mark);
                return Arm::Cut;
            }
            self.restore(inner);
            return Arm::Ok((Base::Decimal, "0".to_owned()));
        }
        self.restore(mark);
        match self.numeral(Base::Decimal) {
            Some(d) => Arm::Ok((Base::Decimal, d)),
            None => {
                self.restore(mark);
                Arm::Fail
            }
        }
    }

    /// `float_exponent_part`.
    fn exponent(&mut self) -> Option<(Sign, String)> {
        let mark = self.mark();
        if self.chars('e', Some('E')) {
            let sign = self.optional_sign().unwrap_or(Sign::Plus);
            if let Some(d) = self.numeral(Base::Decimal) {
                return Some((sign, d));
            }
        }
        self.restore(mark);
        None
    }

    fn optional_exponent(&mut self) -> Option<(Sign, String)> {
        let mark = self.mark();
        let e = self.exponent();
        if e.is_none() {
            self.restore(mark);
        }
        e
    }

    /// `float_type_suffix`: `true` for `f|F`, `false` for `d|D`.
    fn float_suffix(&mut self) -> Option<bool> {
        let mark = self.mark();
        if self.chars('f', Some('F')) {
            return Some(true);
        }
        self.restore(mark);
        if self.chars('d', Some('D')) {
            return Some(false);
        }
        self.restore(mark);
        None
    }

    fn optional_float_suffix(&mut self) -> Option<bool> {
        let mark = self.mark();
        let s = self.float_suffix();
        if s.is_none() {
            self.restore(mark);
        }
        s
    }

    fn optional_numeral(&mut self) -> Option<String> {
        let mark = self.mark();
        let d = self.numeral(Base::Decimal);
        if d.is_none() {
            self.restore(mark);
        }
        d
    }

    /// `float_literal` with its action (`createFloat`).
    fn float_literal(&mut self) -> Option<V> {
        let mark = self.mark();
        let sign = self.optional_sign().unwrap_or(Sign::Plus);
        let Some((whole, fraction, exponent, suffix)) = self.float_body() else {
            self.restore(mark);
            return None;
        };
        let mut text = String::new();
        if sign == Sign::Minus {
            text.push('-');
        }
        text.push_str(&whole.unwrap_or_else(|| "0".to_owned()).replace('_', ""));
        text.push('.');
        text.push_str(&fraction.unwrap_or_else(|| "0".to_owned()).replace('_', ""));
        if let Some((s, digits)) = exponent {
            text.push('e');
            if s == Sign::Minus {
                text.push('-');
            }
            text.push_str(&digits.replace('_', ""));
        }
        let finite = if suffix == Some(true) {
            text.parse::<f32>().is_ok_and(f32::is_finite)
        } else {
            text.parse::<f64>().is_ok_and(f64::is_finite)
        };
        if !finite {
            self.store_here("snbt.parser.infinity_not_allowed");
            self.restore(mark);
            return None;
        }
        Some(V::Num)
    }

    /// The four arms of `float_literal` after the sign: whole part, fraction, exponent and
    /// suffix.
    #[allow(clippy::type_complexity)]
    fn float_body(
        &mut self,
    ) -> Option<(
        Option<String>,
        Option<String>,
        Option<(Sign, String)>,
        Option<bool>,
    )> {
        let mark = self.mark();
        // `whole . ↑ fraction? exponent? suffix?`
        if let Some(whole) = self.numeral(Base::Decimal)
            && self.ch('.')
        {
            let fraction = self.optional_numeral();
            let exponent = self.optional_exponent();
            let suffix = self.optional_float_suffix();
            return Some((Some(whole), fraction, exponent, suffix));
        }
        self.restore(mark);
        // `. ↑ fraction exponent? suffix?`
        if self.ch('.') {
            let fraction = self.numeral(Base::Decimal)?;
            let exponent = self.optional_exponent();
            let suffix = self.optional_float_suffix();
            return Some((None, Some(fraction), exponent, suffix));
        }
        self.restore(mark);
        // `whole exponent ↑ suffix?`
        if let Some(whole) = self.numeral(Base::Decimal)
            && let Some(exponent) = self.exponent()
        {
            let suffix = self.optional_float_suffix();
            return Some((Some(whole), None, Some(exponent), suffix));
        }
        self.restore(mark);
        // `whole exponent? suffix`
        if let Some(whole) = self.numeral(Base::Decimal) {
            let exponent = self.optional_exponent();
            if let Some(suffix) = self.float_suffix() {
                return Some((Some(whole), None, exponent, Some(suffix)));
            }
        }
        self.restore(mark);
        None
    }

    /// `IntegerLiteral.create` with a type: the range checks of Java's number parsers.
    fn create_integer(&mut self, lit: &IntLit, ty: Ty) -> bool {
        let signed = lit.suffix.signed.unwrap_or(lit.base == Base::Decimal);
        if !signed && lit.sign == Sign::Minus {
            self.store_here("snbt.parser.expected_non_negative_number");
            return false;
        }
        let digits = lit.digits.replace('_', "");
        let shown = if lit.sign == Sign::Minus {
            format!("-{digits}")
        } else {
            digits.clone()
        };
        let radix: u32 = match lit.base {
            Base::Binary => 2,
            Base::Decimal => 10,
            Base::Hex => 16,
        };
        match java_parse(&shown, &digits, lit.sign == Sign::Minus, radix, ty, signed) {
            Ok(()) => true,
            Err(message) => {
                let cursor = self.mark();
                self.store(cursor, "snbt.parser.number_parse_failure", Some(message));
                false
            }
        }
    }

    /// `quoted_string_literal`.
    fn quoted_string(&mut self) -> Option<String> {
        let mark = self.mark();
        // `" ↑ contents? "`
        if self.ch('"') {
            let contents = self.string_contents('\'');
            if self.ch('"') {
                return Some(contents);
            }
            self.restore(mark);
            return None;
        }
        self.restore(mark);
        // `' contents? '`
        if self.ch('\'') {
            let contents = self.string_contents('"');
            if self.ch('\'') {
                return Some(contents);
            }
        }
        self.restore(mark);
        None
    }

    /// `double_quoted_string_contents` (`other` = `'`) or `single_quoted_string_contents`:
    /// the repeated chunks.
    fn string_contents(&mut self, other: char) -> String {
        let mut out = String::new();
        loop {
            if !self.step() {
                return out;
            }
            let mark = self.mark();
            match self.string_chunk(other) {
                Some(s) => out.push_str(&s),
                None => {
                    self.restore(mark);
                    return out;
                }
            }
        }
    }

    /// One chunk: plain characters, an escape, or the other quote.
    fn string_chunk(&mut self, other: char) -> Option<String> {
        let mark = self.mark();
        // `PLAIN_STRING_CHUNK`: one or more characters but quotes and `\` (no whitespace
        // skipping).
        let plain = self.r.read_while(|c| !matches!(c, '"' | '\'' | '\\'));
        if !plain.is_empty() {
            return Some(plain.to_owned());
        }
        self.store(mark, "snbt.parser.invalid_string_contents", None);
        self.restore(mark);
        if self.ch('\\')
            && let Some(s) = self.escape()
        {
            return Some(s);
        }
        self.restore(mark);
        if self.ch(other) {
            return Some(other.to_string());
        }
        self.restore(mark);
        None
    }

    /// `string_escape_sequence` with its action.
    fn escape(&mut self) -> Option<String> {
        let mark = self.mark();
        for (c, s) in [
            ('b', "\u{8}"),
            ('s', " "),
            ('t', "\t"),
            ('n', "\n"),
            ('f', "\u{c}"),
            ('r', "\r"),
            ('\\', "\\"),
            ('\'', "'"),
            ('"', "\""),
        ] {
            if self.ch(c) {
                return Some(s.to_owned());
            }
            self.restore(mark);
        }
        for (c, len) in [('x', 2), ('u', 4), ('U', 8)] {
            if self.ch(c)
                && let Some(hex) = self.hex(len)
            {
                let code = u32::from_str_radix(&hex, 16).unwrap_or(u32::MAX);
                // `Character.isValidCodePoint` (surrogates are valid code points).
                if code > 0x10_FFFF {
                    self.store(
                        self.r.cursor(),
                        "snbt.parser.invalid_codepoint",
                        Some(format!("U+{code:08X}")),
                    );
                    self.restore(mark);
                    return None;
                }
                return Some(char::from_u32(code).map_or_else(String::new, String::from));
            }
            self.restore(mark);
        }
        if self.ch('N') && self.ch('{') {
            // `[-a-zA-Z0-9 ]+`; the name is taken as valid (no Unicode name table here).
            let start = self.mark();
            let name = self
                .r
                .read_while(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | ' '));
            if name.is_empty() {
                self.store(start, "snbt.parser.invalid_character_name", None);
            } else if self.ch('}') {
                return Some(String::new());
            }
        }
        self.restore(mark);
        None
    }

    /// `SimpleHexLiteralParseRule`: exactly `len` hex digits.
    fn hex(&mut self, len: usize) -> Option<String> {
        let start = self.mark();
        let rest = &self.r.string()[start..];
        let n = rest
            .bytes()
            .take(len)
            .take_while(u8::is_ascii_hexdigit)
            .count();
        if n < len {
            self.store(
                start,
                "snbt.parser.expected_hex_escape",
                Some(len.to_string()),
            );
            return None;
        }
        self.restore(start.saturating_add(len));
        Some(rest[..len].to_owned())
    }

    /// `UnquotedStringParseRule(1)`.
    fn unquoted_string(&mut self) -> Option<String> {
        self.r.skip_whitespace();
        let cursor = self.mark();
        let s = self.r.read_unquoted_string();
        if s.is_empty() {
            self.store(cursor, "snbt.parser.expected_unquoted_string", None);
            return None;
        }
        Some(s.to_owned())
    }

    /// `unquoted_string_or_builtin` with its action.
    fn unquoted_or_builtin(&mut self) -> Option<V> {
        let mark = self.mark();
        let Some(contents) = self.unquoted_string() else {
            self.restore(mark);
            return None;
        };
        let args_mark = self.mark();
        let mut args = None;
        if self.ch('(') {
            let list = self.repeated(Self::literal);
            if let Some(list) = list
                && self.ch(')')
            {
                args = Some(list);
            }
        }
        if args.is_none() {
            self.restore(args_mark);
        }
        let first = contents.chars().next().unwrap_or('0');
        if matches!(first, '+' | '-' | '.' | '0'..='9') {
            self.store_here("snbt.parser.invalid_unquoted_start");
            self.restore(mark);
            return None;
        }
        let Some(args) = args else {
            return Some(
                if contents.eq_ignore_ascii_case("true") || contents.eq_ignore_ascii_case("false") {
                    V::Num
                } else {
                    V::Str(contents)
                },
            );
        };
        let ok = match (contents.as_str(), args.as_slice()) {
            ("bool", [arg]) => {
                if matches!(arg, V::Num) {
                    Some(V::Num)
                } else {
                    self.store_here("snbt.parser.expected_number_or_boolean");
                    None
                }
            }
            ("uuid", [arg]) => {
                if matches!(arg, V::Str(s) if java_uuid(s)) {
                    Some(V::Other)
                } else {
                    self.store_here("snbt.parser.expected_string_uuid");
                    None
                }
            }
            _ => {
                let key = format!("{contents}/{}", args.len());
                self.store(self.r.cursor(), "snbt.parser.no_such_operation", Some(key));
                None
            }
        };
        if ok.is_none() {
            self.restore(mark);
        }
        ok
    }

    /// `Term.repeatedWithTrailingSeparator(element, ',')`.
    fn repeated<T>(&mut self, element: fn(&mut Self) -> Option<T>) -> Option<Vec<T>> {
        let mut out = Vec::new();
        let mut first = true;
        loop {
            if !self.step() {
                return None;
            }
            let before = self.mark();
            if !first && !self.ch(',') {
                self.restore(before);
                break;
            }
            let after = self.mark();
            match element(self) {
                Some(v) => out.push(v),
                None => {
                    self.restore(after);
                    break;
                }
            }
            first = false;
        }
        Some(out)
    }

    /// `map_entry` with its action.
    fn map_entry(&mut self) -> Option<()> {
        let mark = self.mark();
        let key_mark = self.mark();
        let key = match self.quoted_string() {
            Some(k) => Some(k),
            None => {
                self.restore(key_mark);
                self.unquoted_string()
            }
        };
        let ok = match key {
            Some(key) if self.ch(':') && self.literal().is_some() => {
                if key.is_empty() {
                    self.store_here("snbt.parser.empty_key");
                    None
                } else {
                    Some(())
                }
            }
            _ => None,
        };
        if ok.is_none() {
            self.restore(mark);
        }
        ok
    }

    /// `map_literal`.
    fn map_literal(&mut self) -> Option<V> {
        let mark = self.mark();
        let ok = self.ch('{') && self.repeated(Self::map_entry).is_some() && self.ch('}');
        if !ok {
            self.restore(mark);
            return None;
        }
        Some(V::Other)
    }

    /// `list_literal` with its action (the element types of arrays).
    fn list_literal(&mut self) -> Option<V> {
        let mark = self.mark();
        if !self.ch('[') {
            self.restore(mark);
            return None;
        }
        let inner = self.mark();
        let mut array = None;
        for (c, ty) in [('B', Ty::Byte), ('L', Ty::Long), ('I', Ty::Int)] {
            if self.ch(c) {
                array = Some(ty);
                break;
            }
            self.restore(inner);
        }
        let mut entries = None;
        if let Some(ty) = array {
            if self.ch(';') {
                entries = self.repeated(Self::integer_literal).map(|e| (ty, e));
            }
            if entries.is_none() {
                self.restore(inner);
            }
        }
        if entries.is_none() && self.repeated(Self::literal).is_none() {
            self.restore(mark);
            return None;
        }
        if !self.ch(']') {
            self.restore(mark);
            return None;
        }
        if let Some((ty, entries)) = entries {
            for entry in &entries {
                // `ArrayPrefix.buildNumber`: byte arrays take bytes, int arrays bytes, shorts
                // and ints, long arrays every integer type.
                let actual = match entry.suffix.ty {
                    None => Some(ty),
                    Some(t) => {
                        let allowed = match ty {
                            Ty::Byte => t == Ty::Byte,
                            Ty::Int => t != Ty::Long,
                            _ => true,
                        };
                        allowed.then_some(t)
                    }
                };
                let Some(actual) = actual else {
                    self.store_here("snbt.parser.invalid_array_element_type");
                    self.restore(mark);
                    return None;
                };
                if !self.create_integer(entry, actual) {
                    self.restore(mark);
                    return None;
                }
            }
        }
        Some(V::Other)
    }

    /// `literal` with its action.
    fn literal(&mut self) -> Option<V> {
        if !self.step() || self.depth >= self.max_depth {
            self.aborted = true;
            return None;
        }
        self.depth = self.depth.saturating_add(1);
        let v = self.literal_inner();
        self.depth = self.depth.saturating_sub(1);
        v
    }

    fn literal_inner(&mut self) -> Option<V> {
        let mark = self.mark();
        if self.lookahead(|c| matches!(c, '+' | '-' | '.' | '0'..='9')) {
            if let Some(v) = self.float_literal() {
                return Some(v);
            }
            self.restore(mark);
            if let Some(lit) = self.integer_literal() {
                let ty = lit.suffix.ty.unwrap_or(Ty::Int);
                if self.create_integer(&lit, ty) {
                    return Some(V::Num);
                }
                self.restore(mark);
                return None;
            }
            self.restore(mark);
        }
        if self.lookahead(|c| c == '"' || c == '\'') {
            return self.quoted_string().map(V::Str);
        }
        if self.lookahead(|c| c == '{') {
            return self.map_literal();
        }
        if self.lookahead(|c| c == '[') {
            return self.list_literal();
        }
        let v = self.unquoted_or_builtin();
        if v.is_none() {
            self.restore(mark);
        }
        v
    }
}

/// Java's number parsers as `IntegerLiteral.create` calls them: `Byte/Short/Integer/Long
/// .parseX` for signed values, `UnsignedBytes.parseUnsignedByte`, `parseUnsignedShort`,
/// `Integer.parseUnsignedInt` and `Long.parseUnsignedLong` for unsigned ones, with their
/// `NumberFormatException` messages. `shown` is the number with its sign.
fn java_parse(
    shown: &str,
    digits: &str,
    negative: bool,
    radix: u32,
    ty: Ty,
    signed: bool,
) -> Result<(), String> {
    let for_input = || {
        if radix == 10 {
            format!("For input string: \"{shown}\"")
        } else {
            format!("For input string: \"{shown}\" under radix {radix}")
        }
    };
    // The magnitude, `None` beyond 128 bits.
    let magnitude = u128::from_str_radix(digits, radix).ok();
    let value = magnitude
        .and_then(|m| i128::try_from(m).ok())
        .and_then(|m| if negative { m.checked_neg() } else { Some(m) });
    let int = value.filter(|v| i32::try_from(*v).is_ok());
    if signed {
        match ty {
            Ty::Byte | Ty::Short => {
                let v = int.ok_or_else(for_input)?;
                let fits = if ty == Ty::Byte {
                    i8::try_from(v).is_ok()
                } else {
                    i16::try_from(v).is_ok()
                };
                if !fits {
                    return Err(format!(
                        "Value out of range. Value:\"{shown}\" Radix:{radix}"
                    ));
                }
            }
            Ty::Int => {
                int.ok_or_else(for_input)?;
            }
            Ty::Long => {
                value
                    .filter(|v| i64::try_from(*v).is_ok())
                    .ok_or_else(for_input)?;
            }
        }
        return Ok(());
    }
    match ty {
        Ty::Byte | Ty::Short => {
            let v = int.ok_or_else(for_input)?;
            let bits = if ty == Ty::Byte { 8 } else { 16 };
            if v >> bits != 0 {
                return Err(format!("out of range: {v}"));
            }
        }
        Ty::Int => {
            let len = shown.chars().count();
            if len <= 5 || radix == 10 && len <= 9 {
                int.ok_or_else(for_input)?;
            } else {
                let v = value
                    .filter(|v| i64::try_from(*v).is_ok())
                    .ok_or_else(for_input)?;
                if v >> 32 != 0 {
                    return Err(format!(
                        "String value {shown} exceeds range of unsigned int."
                    ));
                }
            }
        }
        Ty::Long => {
            let len = shown.chars().count();
            if len <= 12 || radix == 10 && len <= 18 {
                value
                    .filter(|v| i64::try_from(*v).is_ok())
                    .ok_or_else(for_input)?;
            } else {
                // `parseLong` of all but the last digit, then the last one with a guard.
                let head = shown.get(..shown.len().saturating_sub(1)).unwrap_or("");
                if let Some(index) = java_long_overflow_index(head, radix) {
                    return Err(format!("Error at index {index} in: \"{head}\""));
                }
                if magnitude.is_none_or(|m| m > u128::from(u64::MAX)) {
                    return Err(format!(
                        "String value {shown} exceeds range of unsigned long."
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Where `Long.parseLong(CharSequence, begin, end, radix)` finds its overflow, `None` when
/// the digits fit.
fn java_long_overflow_index(digits: &str, radix: u32) -> Option<usize> {
    let radix = i64::from(radix);
    let limit = i64::MIN.wrapping_add(1);
    let multmin = limit.checked_div(radix)?;
    let mut result: i64 = 0;
    for (i, c) in digits.chars().enumerate() {
        let digit = i64::from(c.to_digit(u32::try_from(radix).ok()?)?);
        if result < multmin {
            return Some(i);
        }
        result = result.wrapping_mul(radix);
        if result < limit.wrapping_add(digit) {
            return Some(i);
        }
        result = result.wrapping_sub(digit);
    }
    None
}

/// Whether `UUID.fromString` accepts `s`: at most 36 characters, five `-`-separated hex
/// fields (each `Long.parseLong(.., 16)`; a sign is allowed).
fn java_uuid(s: &str) -> bool {
    if s.len() > 36 {
        return false;
    }
    let parts: Vec<&str> = s.split('-').collect();
    parts.len() == 5
        && parts.iter().all(|p| {
            let digits = p.strip_prefix(['+', '-']).unwrap_or(p);
            !digits.is_empty()
                && digits.bytes().all(|b| b.is_ascii_hexdigit())
                && i64::from_str_radix(p, 16).is_ok()
        })
}
