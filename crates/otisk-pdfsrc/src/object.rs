//! The COS object model this crate reads and hands to the emitter.
//!
//! Deliberately small: the reader only needs enough of ISO 32000-1 §7.3 to
//! walk a page tree, resolve inherited attributes and copy a resource graph
//! verbatim. Nothing here mutates a source document.
//!
//! ## Why a `BTreeMap` for dictionaries
//!
//! PDF dictionary key order is semantically irrelevant (§7.3.7: "the entries
//! ... may appear in any order"), and the engine's whole output is required
//! to be byte-deterministic. A `BTreeMap<Vec<u8>, Object>` gives one
//! canonical serialisation order for free, dedups a malformed source's
//! repeated keys (last wins, matching every real-world reader), and removes
//! an entire class of "the same input produced two different files" bug.

use std::collections::BTreeMap;

/// An indirect object's identity: `(object number, generation number)`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Hash, Default)]
pub struct ObjId(pub u32, pub u16);

/// How a string literal was written in the source file.
///
/// Preserved because the emitter copies strings verbatim and a hex string
/// carrying arbitrary bytes is cheaper (and safer) to re-emit as hex than to
/// escape back into literal form.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum StrForm {
    /// `(...)` — literal, with `\` escapes already decoded.
    Literal,
    /// `<...>` — hexadecimal, already decoded to bytes.
    Hex,
}

/// A COS dictionary. See the module docs for why the map is ordered.
pub type Dict = BTreeMap<Vec<u8>, Object>;

/// A COS stream: its dictionary plus the **raw** (still-filtered) bytes.
///
/// The reader never eagerly decodes a stream — a placed logo's JPEG stays a
/// `/DCTDecode` blob all the way into the output. Decoding happens only
/// where the reader itself must understand the bytes (object streams,
/// cross-reference streams, and the page content stream it audits).
#[derive(Clone, PartialEq, Debug)]
pub struct Stream {
    /// The stream's dictionary, including `/Filter`, `/Length` and friends.
    pub dict: Dict,
    /// Raw stream body exactly as it appeared between `stream` and
    /// `endstream`, with the leading EOL already consumed.
    pub data: Vec<u8>,
}

/// A COS object (ISO 32000-1 §7.3).
#[derive(Clone, PartialEq, Debug)]
pub enum Object {
    /// `null`, and the value every dangling reference resolves to.
    Null,
    /// `true` / `false`.
    Bool(bool),
    /// An integer. Reals that are exactly integral still parse as `Real` —
    /// use [`Object::as_f64`] when you want a number rather than a type.
    Int(i64),
    /// A real number.
    Real(f64),
    /// `/Name`, stored **without** the leading slash and with `#xx`
    /// escapes already decoded.
    Name(Vec<u8>),
    /// A string, with its source form so the emitter can round-trip it.
    Str(Vec<u8>, StrForm),
    /// `[ ... ]`.
    Array(Vec<Object>),
    /// `<< ... >>`.
    Dict(Dict),
    /// A stream. Only ever produced for a top-level indirect object.
    Stream(Stream),
    /// `n g R`.
    Ref(ObjId),
}

impl Object {
    /// The object's numeric value, for the many PDF entries that accept
    /// either an integer or a real (box coordinates, `/Rotate`, matrices).
    #[must_use]
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Object::Int(i) => Some(*i as f64),
            Object::Real(r) => Some(*r),
            _ => None,
        }
    }

    /// The object's integer value, truncating a real.
    #[must_use]
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Object::Int(i) => Some(*i),
            Object::Real(r) if r.is_finite() => Some(*r as i64),
            _ => None,
        }
    }

    /// The name's bytes, without the leading slash.
    #[must_use]
    pub fn as_name(&self) -> Option<&[u8]> {
        match self {
            Object::Name(n) => Some(n),
            _ => None,
        }
    }

    /// The array's elements.
    #[must_use]
    pub fn as_array(&self) -> Option<&[Object]> {
        match self {
            Object::Array(a) => Some(a),
            _ => None,
        }
    }

    /// The dictionary, whether the object is a bare dict or a stream (in
    /// which case the stream's dictionary is returned).
    #[must_use]
    pub fn as_dict(&self) -> Option<&Dict> {
        match self {
            Object::Dict(d) => Some(d),
            Object::Stream(s) => Some(&s.dict),
            _ => None,
        }
    }

    /// The stream, if this is one.
    #[must_use]
    pub fn as_stream(&self) -> Option<&Stream> {
        match self {
            Object::Stream(s) => Some(s),
            _ => None,
        }
    }

    /// True for `Object::Null`.
    #[must_use]
    pub fn is_null(&self) -> bool {
        matches!(self, Object::Null)
    }
}
