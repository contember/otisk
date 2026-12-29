//! A bounded, panic-free COS tokeniser (ISO 32000-1 §7.2 / §7.3).
//!
//! Every entry point takes a byte slice and a cursor and can only ever
//! return `None` or advance; there is no indexing that is not preceded by a
//! bounds check, no recursion that is not depth-capped, and no arithmetic
//! that can overflow into a slice index. This is an **untrusted input path**
//! — `<img src="…pdf">` bytes arrive from the same place `<img src="…png">`
//! bytes do — so the invariant this module has to hold is "malformed input
//! is an error, never a panic and never unbounded work".
//!
//! Caps:
//!
//! * [`MAX_DEPTH`] on nested arrays / dictionaries, so a file of 100 000
//!   `[` characters cannot blow the stack.
//! * [`MAX_ARRAY_LEN`] and [`MAX_DICT_LEN`] on container sizes.
//! * [`MAX_TOKEN_LEN`] on a single name / number / string.
//!
//! These bounds are all far above anything a real page carries; they exist
//! to make the worst case finite, not to constrain legitimate input.

use crate::object::{Dict, ObjId, Object, StrForm};

/// Maximum nesting depth for arrays and dictionaries.
pub const MAX_DEPTH: u32 = 64;
/// Maximum number of elements in one array.
pub const MAX_ARRAY_LEN: usize = 65_536;
/// Maximum number of entries in one dictionary.
pub const MAX_DICT_LEN: usize = 8_192;
/// Maximum byte length of one name, number or string token.
pub const MAX_TOKEN_LEN: usize = 1 << 20;

/// True for the six PDF whitespace bytes (§7.2.3 table 1).
#[must_use]
pub fn is_ws(b: u8) -> bool {
    matches!(b, b'\0' | b'\t' | b'\n' | b'\x0c' | b'\r' | b' ')
}

/// True for the eight PDF delimiter bytes (§7.2.3 table 2).
#[must_use]
pub fn is_delim(b: u8) -> bool {
    matches!(
        b,
        b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
    )
}

/// True for a "regular character" — neither whitespace nor a delimiter.
#[must_use]
pub fn is_regular(b: u8) -> bool {
    !is_ws(b) && !is_delim(b)
}

/// Advance `pos` past whitespace and `%` comments.
pub fn skip_ws(buf: &[u8], pos: &mut usize) {
    loop {
        while *pos < buf.len() && is_ws(buf[*pos]) {
            *pos += 1;
        }
        if *pos < buf.len() && buf[*pos] == b'%' {
            while *pos < buf.len() && buf[*pos] != b'\n' && buf[*pos] != b'\r' {
                *pos += 1;
            }
        } else {
            return;
        }
    }
}

/// Consume `kw` if it is the next token; return whether it was.
pub fn eat_keyword(buf: &[u8], pos: &mut usize, kw: &[u8]) -> bool {
    let mut p = *pos;
    skip_ws(buf, &mut p);
    if buf.len() - p.min(buf.len()) >= kw.len() && buf[p..].starts_with(kw) {
        let after = p + kw.len();
        // A keyword must be followed by a delimiter, whitespace or EOF —
        // otherwise `endstream` would match the prefix of `endstreamX`.
        if after >= buf.len() || !is_regular(buf[after]) {
            *pos = after;
            return true;
        }
    }
    false
}

/// Decode a `#xx` escape sequence inside a name (§7.3.5).
fn decode_name_escapes(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'#' && i + 2 < raw.len() {
            let hi = (raw[i + 1] as char).to_digit(16);
            let lo = (raw[i + 2] as char).to_digit(16);
            if let (Some(hi), Some(lo)) = (hi, lo) {
                out.push((hi * 16 + lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(raw[i]);
        i += 1;
    }
    out
}

/// Parse a `/Name`. `buf[*pos]` must be `/`.
fn parse_name(buf: &[u8], pos: &mut usize) -> Option<Object> {
    if *pos >= buf.len() || buf[*pos] != b'/' {
        return None;
    }
    *pos += 1;
    let start = *pos;
    while *pos < buf.len() && is_regular(buf[*pos]) {
        if *pos - start > MAX_TOKEN_LEN {
            return None;
        }
        *pos += 1;
    }
    Some(Object::Name(decode_name_escapes(&buf[start..*pos])))
}

/// Parse a `(...)` literal string, honouring `\` escapes and balanced
/// parentheses (§7.3.4.2).
fn parse_literal_string(buf: &[u8], pos: &mut usize) -> Option<Object> {
    if *pos >= buf.len() || buf[*pos] != b'(' {
        return None;
    }
    *pos += 1;
    let mut out: Vec<u8> = Vec::new();
    let mut depth = 1u32;
    while *pos < buf.len() {
        if out.len() > MAX_TOKEN_LEN {
            return None;
        }
        let b = buf[*pos];
        *pos += 1;
        match b {
            b'\\' => {
                if *pos >= buf.len() {
                    return None;
                }
                let e = buf[*pos];
                *pos += 1;
                match e {
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'b' => out.push(8),
                    b'f' => out.push(12),
                    b'(' | b')' | b'\\' => out.push(e),
                    b'\r' => {
                        // Line continuation; swallow an following LF.
                        if *pos < buf.len() && buf[*pos] == b'\n' {
                            *pos += 1;
                        }
                    }
                    b'\n' => {}
                    b'0'..=b'7' => {
                        let mut v = u32::from(e - b'0');
                        for _ in 0..2 {
                            if *pos < buf.len() && (b'0'..=b'7').contains(&buf[*pos]) {
                                v = v * 8 + u32::from(buf[*pos] - b'0');
                                *pos += 1;
                            } else {
                                break;
                            }
                        }
                        out.push((v & 0xFF) as u8);
                    }
                    other => out.push(other),
                }
            }
            b'(' => {
                depth += 1;
                out.push(b);
            }
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Some(Object::Str(out, StrForm::Literal));
                }
                out.push(b);
            }
            other => out.push(other),
        }
    }
    None
}

/// Parse a `<...>` hexadecimal string (§7.3.4.3).
fn parse_hex_string(buf: &[u8], pos: &mut usize) -> Option<Object> {
    if *pos >= buf.len() || buf[*pos] != b'<' {
        return None;
    }
    *pos += 1;
    let mut out: Vec<u8> = Vec::new();
    let mut hi: Option<u8> = None;
    while *pos < buf.len() {
        if out.len() > MAX_TOKEN_LEN {
            return None;
        }
        let b = buf[*pos];
        *pos += 1;
        if b == b'>' {
            if let Some(h) = hi {
                out.push(h << 4);
            }
            return Some(Object::Str(out, StrForm::Hex));
        }
        if is_ws(b) {
            continue;
        }
        let Some(d) = (b as char).to_digit(16) else {
            // A stray non-hex byte: the spec says ignore, most readers do.
            continue;
        };
        match hi {
            None => hi = Some(d as u8),
            Some(h) => {
                out.push((h << 4) | d as u8);
                hi = None;
            }
        }
    }
    None
}

/// Parse a numeric token, or an `n g R` reference when the lookahead says so.
fn parse_number_or_ref(buf: &[u8], pos: &mut usize) -> Option<Object> {
    let start = *pos;
    if *pos < buf.len() && (buf[*pos] == b'+' || buf[*pos] == b'-') {
        *pos += 1;
    }
    let mut saw_digit = false;
    let mut saw_dot = false;
    while *pos < buf.len() {
        match buf[*pos] {
            b'0'..=b'9' => {
                saw_digit = true;
                *pos += 1;
            }
            b'.' if !saw_dot => {
                saw_dot = true;
                *pos += 1;
            }
            // Some producers write "--5" or "1.2.3"; swallow the extra
            // signs/dots rather than desynchronising the whole parse.
            b'-' | b'+' | b'.' => *pos += 1,
            _ => break,
        }
        if *pos - start > 64 {
            return None;
        }
    }
    if !saw_digit && !saw_dot {
        return None;
    }
    let text = core::str::from_utf8(&buf[start..*pos]).ok()?;

    if !saw_dot {
        if let Ok(n) = text.parse::<i64>() {
            // Reference lookahead: `<int> <int> R`.
            if n >= 0 {
                let mut probe = *pos;
                skip_ws(buf, &mut probe);
                let g_start = probe;
                while probe < buf.len() && buf[probe].is_ascii_digit() && probe - g_start < 8 {
                    probe += 1;
                }
                if probe > g_start {
                    let gen_text = core::str::from_utf8(&buf[g_start..probe]).ok();
                    let mut after = probe;
                    if let Some(gen_text) = gen_text {
                        if eat_keyword(buf, &mut after, b"R") {
                            if let (Ok(num), Ok(gen)) = (u32::try_from(n), gen_text.parse::<u16>())
                            {
                                *pos = after;
                                return Some(Object::Ref(ObjId(num, gen)));
                            }
                        }
                    }
                }
            }
            return Some(Object::Int(n));
        }
    }
    // Fall back to a real. `-.5`, `4.` and `--3` all land here.
    let cleaned: String = {
        let mut s = String::with_capacity(text.len());
        let mut seen_dot = false;
        for (i, ch) in text.chars().enumerate() {
            match ch {
                '-' | '+' if i == 0 => s.push(ch),
                '.' if !seen_dot => {
                    seen_dot = true;
                    s.push('.');
                }
                '0'..='9' => s.push(ch),
                _ => {}
            }
        }
        s
    };
    let v: f64 = cleaned.parse().ok()?;
    if v.is_finite() {
        Some(Object::Real(v))
    } else {
        Some(Object::Real(0.0))
    }
}

/// Parse one COS object at `*pos`.
///
/// Returns `None` on a malformed or over-deep construct; the caller decides
/// whether that is fatal. A stream is **never** produced here — streams only
/// exist as indirect objects and are assembled by [`crate::doc`].
pub fn parse_object(buf: &[u8], pos: &mut usize, depth: u32) -> Option<Object> {
    if depth > MAX_DEPTH {
        return None;
    }
    skip_ws(buf, pos);
    if *pos >= buf.len() {
        return None;
    }
    match buf[*pos] {
        b'/' => parse_name(buf, pos),
        b'(' => parse_literal_string(buf, pos),
        b'[' => {
            *pos += 1;
            let mut items = Vec::new();
            loop {
                skip_ws(buf, pos);
                if *pos >= buf.len() {
                    return None;
                }
                if buf[*pos] == b']' {
                    *pos += 1;
                    return Some(Object::Array(items));
                }
                if items.len() >= MAX_ARRAY_LEN {
                    return None;
                }
                let before = *pos;
                let item = parse_object(buf, pos, depth + 1)?;
                if *pos == before {
                    return None; // no progress — refuse rather than spin
                }
                items.push(item);
            }
        }
        b'<' => {
            if buf.get(*pos + 1) == Some(&b'<') {
                *pos += 2;
                let mut dict = Dict::new();
                loop {
                    skip_ws(buf, pos);
                    if *pos >= buf.len() {
                        return None;
                    }
                    if buf[*pos] == b'>' {
                        if buf.get(*pos + 1) == Some(&b'>') {
                            *pos += 2;
                            return Some(Object::Dict(dict));
                        }
                        return None;
                    }
                    if dict.len() >= MAX_DICT_LEN {
                        return None;
                    }
                    let Some(Object::Name(key)) = parse_name(buf, pos) else {
                        return None;
                    };
                    let before = *pos;
                    let value = parse_object(buf, pos, depth + 1)?;
                    if *pos == before {
                        return None;
                    }
                    dict.insert(key, value);
                }
            } else {
                parse_hex_string(buf, pos)
            }
        }
        b']' | b'>' | b')' | b'}' | b'{' => None,
        b't' if buf[*pos..].starts_with(b"true") => {
            *pos += 4;
            Some(Object::Bool(true))
        }
        b'f' if buf[*pos..].starts_with(b"false") => {
            *pos += 5;
            Some(Object::Bool(false))
        }
        b'n' if buf[*pos..].starts_with(b"null") => {
            *pos += 4;
            Some(Object::Null)
        }
        b'0'..=b'9' | b'+' | b'-' | b'.' => parse_number_or_ref(buf, pos),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(src: &[u8]) -> Option<Object> {
        let mut pos = 0;
        parse_object(src, &mut pos, 0)
    }

    #[test]
    fn parses_the_basic_shapes() {
        assert_eq!(p(b"42"), Some(Object::Int(42)));
        assert_eq!(p(b"-3.5"), Some(Object::Real(-3.5)));
        assert_eq!(p(b"true"), Some(Object::Bool(true)));
        assert_eq!(p(b"null"), Some(Object::Null));
        assert_eq!(p(b"/Name"), Some(Object::Name(b"Name".to_vec())));
        assert_eq!(p(b"7 0 R"), Some(Object::Ref(ObjId(7, 0))));
    }

    #[test]
    fn decodes_name_escapes() {
        assert_eq!(p(b"/A#20B"), Some(Object::Name(b"A B".to_vec())));
    }

    #[test]
    fn parses_strings_both_ways() {
        assert_eq!(
            p(b"(a\\(b\\)c)"),
            Some(Object::Str(b"a(b)c".to_vec(), StrForm::Literal))
        );
        assert_eq!(
            p(b"<48656C6C6F>"),
            Some(Object::Str(b"Hello".to_vec(), StrForm::Hex))
        );
        // Odd digit count pads with a trailing zero nibble (§7.3.4.3).
        assert_eq!(p(b"<4>"), Some(Object::Str(vec![0x40], StrForm::Hex)));
    }

    #[test]
    fn parses_nested_containers() {
        let o = p(b"<< /A [1 2 << /B (x) >>] /C 9 0 R >>").expect("parse");
        let d = o.as_dict().expect("dict");
        assert_eq!(d.len(), 2);
        assert_eq!(d[b"C".as_slice()], Object::Ref(ObjId(9, 0)));
    }

    #[test]
    fn refuses_over_deep_nesting_without_recursing_forever() {
        let src = b"[".repeat(MAX_DEPTH as usize + 8);
        assert!(p(&src).is_none());
    }

    #[test]
    fn refuses_truncated_input_rather_than_panicking() {
        for cut in 0..40usize {
            let full = b"<< /A [1 2 (abc)] /B <AB> /C 3 0 R >>";
            let _ = p(&full[..cut.min(full.len())]);
        }
    }

    #[test]
    fn last_duplicate_key_wins() {
        let o = p(b"<< /A 1 /A 2 >>").expect("parse");
        assert_eq!(o.as_dict().expect("dict")[b"A".as_slice()], Object::Int(2));
    }

    #[test]
    fn a_bare_integer_is_not_swallowed_by_the_reference_lookahead() {
        let o = p(b"[1 2 3]").expect("parse");
        assert_eq!(o.as_array().expect("array").len(), 3);
    }
}
