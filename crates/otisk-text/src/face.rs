//! Owned TTF/OTF font face with a long-lived `ttf_parser::Face<'static>`.
//!
//! `ttf_parser::Face` is parsed against a `'static` byte slice. The workspace
//! `unsafe_code = "deny"` lint rules out a `transmute`-style projection of an
//! `Arc`'s contents, so the slice is either the bundled `include_bytes!` data
//! itself or a copy in [`PROGRAMS`], made once per distinct font program and
//! kept for the whole process (GH #187).
//!
//! Embedding-policy: `OS/2.fsType=2` is rejected as
//! [`FontError::RestrictedEmbedding`]. `fsType=0` (Installable),
//! `fsType=4` (PreviewAndPrint) and `fsType=8` (Editable) are accepted;
//! see `SPECIFICATION.md` §3.6.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use otisk_asset::data::DataItem;
use ttf_parser::Permissions;

use super::error::FontError;

/// One concrete font face — owns the bytes and exposes a parsed
/// `ttf_parser::Face`.
///
/// `bytes` is an `Arc<Vec<u8>>` so the shaper (rustybuzz) and the PDF
/// emit pass (Issue 20+) can borrow `&[u8]` without depending on the
/// `'static` copy. `face` is a `ttf_parser::Face<'static>` borrowing
/// from a `'static` copy of the same bytes (see [`PROGRAMS`]).
pub struct FontFace {
    /// Raw TTF / OTF bytes (mirrored heap copy). Kept alongside the
    /// `'static` slice so external consumers — rustybuzz, PDF emit — can
    /// borrow `&[u8]` without depending on the lifetime trick.
    pub bytes: Arc<Vec<u8>>,
    /// The `'static` copy of [`Self::bytes`] that [`Self::face`] borrows
    /// from: the bundled data for [`Self::from_static`], otherwise the
    /// process-wide copy in [`PROGRAMS`]. Crate-internal: it backs the
    /// lazily-parsed [`Self::rb_face`] (built once via `from_slice` over
    /// this `'static` slice) and is not part of the public API.
    data: &'static [u8],
    /// `ttf-parser` view over the `'static` copy of [`Self::bytes`].
    pub face: ttf_parser::Face<'static>,
    /// Issue 375 — the TrueType-Collection face index this face was
    /// parsed at. `0` for a standalone font (the only case pre-375) and
    /// for the first face of a collection; `N` when the `@font-face`
    /// source carried a `url(...#N)` fragment selecting face `N` of a
    /// `ttcf` collection. Threaded through every downstream consumer that
    /// re-opens the bytes — the cached rustybuzz shaping face
    /// ([`Self::rb_face`]), the variable-shaping re-parse in
    /// `otisk_layout::inline`, and the PDF subsetter — so the WHOLE
    /// pipeline shapes / subsets / embeds the *same* face the loader
    /// selected, rather than silently snapping back to face 0.
    ///
    /// It is also part of the face's *identity*: two faces sharing one
    /// `.ttc` byte payload at different indices are DIFFERENT faces. The
    /// Issue 337 load-time dedup and the Issue 347 subset tag both fold
    /// the index in alongside the bytes so the two never collapse.
    face_index: u32,
    /// Lazily-parsed rustybuzz shaping face over [`Self::data`], cached for
    /// the process lifetime. Parsing a `rustybuzz::Face` (table directory,
    /// cmap, GSUB/GPOS) is the dominant per-shape cost; the inline shaper
    /// calls `rustybuzz::Face::from_slice` once per text run, thousands of
    /// times against the same handful of faces. Caching it here collapses
    /// that to one parse per face. `OnceLock` (not `OnceCell`) keeps
    /// `FontFace: Sync` for the thread-pool layout path. `None` inside the
    /// cell means rustybuzz rejected the bytes — the caller degrades
    /// gracefully (skips the run) exactly as the old per-call path did.
    ///
    /// Only the *variation-free* shape path uses this cached face (its
    /// coordinates are never mutated). Variable faces that need
    /// `set_variations` still parse a fresh, mutable face per run, so the
    /// shared cached face is never observed with non-default coordinates.
    rb_face: OnceLock<Option<rustybuzz::Face<'static>>>,
    /// The bundled font this face only stands in for, because the build
    /// leaves its data out and the host has not supplied that file yet. See
    /// [`Self::stand_in`].
    missing: Option<DataItem>,
    /// The shape plans [`Self::shape`] has made for [`Self::rb_face`].
    plans: Mutex<Vec<(PlanKey, Arc<rustybuzz::ShapePlan>)>>,
}

/// All a shape plan depends on besides the face.
#[derive(Clone, PartialEq)]
struct PlanKey {
    direction: rustybuzz::Direction,
    script: rustybuzz::Script,
    features: Vec<rustybuzz::Feature>,
}

/// How many plans a face keeps. A document uses a few per face: one for each
/// script and each set of features.
const MAX_PLANS: usize = 16;

/// The longest feature list a kept plan may have. A plan holds its whole list,
/// `font-feature-settings` has no length limit, and the bundled faces live as
/// long as the process, so a plan with a longer list is dropped after its run.
const MAX_KEPT_FEATURES: usize = 64;

impl FontFace {
    /// A face to register where the bundled font `item` belongs while its
    /// file is missing. It keeps a render going so that the render can name
    /// everything it lacks; [`crate::FontCacheProvider`] records `item` as
    /// soon as anything reads the face, and that fails the render.
    ///
    /// # Panics
    ///
    /// Panics if the bundled CJK subset fails to parse, which only a
    /// corrupted build can reach.
    pub(crate) fn stand_in(item: DataItem) -> Self {
        // The item's number at the end makes every stand-in's bytes its own,
        // so nothing that identifies a font by content takes one for another
        // or for the CJK subset itself. The parser ignores it.
        let mut bytes = crate::cache::CJK_FONT_BYTES.to_vec();
        bytes.push(item as u8);
        let mut face = Self::parse(bytes).expect("the bundled CJK subset must parse");
        face.missing = Some(item);
        face
    }

    /// The bundled font this face stands in for, if it is a stand-in.
    pub(crate) fn missing(&self) -> Option<DataItem> {
        self.missing
    }

    /// Shape `text` with the face at its default variation coordinates: what
    /// `rustybuzz::shape` returns, with the plan kept for the next run of the
    /// same direction, script and features. Runs are short, so making a plan
    /// for each would be a noticeable part of shaping them.
    ///
    /// `None` when rustybuzz rejects the font. `features` have to apply to
    /// the whole text, and `direction` cannot be `Invalid`.
    #[must_use]
    pub fn shape(
        &self,
        text: &str,
        direction: rustybuzz::Direction,
        script: rustybuzz::Script,
        features: Vec<rustybuzz::Feature>,
    ) -> Option<rustybuzz::GlyphBuffer> {
        let face = self.rb_face()?;
        let key = PlanKey {
            direction,
            script,
            features,
        };
        let plans = || self.plans.lock().unwrap_or_else(PoisonError::into_inner);
        let known = plans()
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, plan)| Arc::clone(plan));
        let plan = known.unwrap_or_else(|| {
            let plan = Arc::new(rustybuzz::ShapePlan::new(
                face,
                direction,
                Some(script),
                None,
                &key.features,
            ));
            if key.features.len() <= MAX_KEPT_FEATURES {
                let mut plans = plans();
                if plans.len() >= MAX_PLANS {
                    plans.clear();
                }
                plans.push((key, Arc::clone(&plan)));
            }
            plan
        });
        let mut buffer = rustybuzz::UnicodeBuffer::new();
        buffer.push_str(text);
        buffer.set_direction(direction);
        buffer.set_script(script);
        Some(rustybuzz::shape_with_plan(face, &plan, buffer))
    }

    /// Parse `bytes` as a TTF/OTF font, verify the OS/2 embedding policy,
    /// and return the owned face on success.
    ///
    /// # Errors
    ///
    /// Returns [`FontError::Parse`] if `ttf_parser` rejects the bytes,
    /// [`FontError::RestrictedEmbedding`] if `OS/2.fsType=2`, and
    /// [`FontError::InvalidFsType`] if the OS/2 table is malformed.
    pub fn parse(bytes: Vec<u8>) -> Result<Self, FontError> {
        Self::parse_indexed(bytes, 0)
    }

    /// Issue 375 — parse face `face_index` of a (possibly collection)
    /// font program.
    ///
    /// For a standalone TTF/OTF (and for index 0 of a `ttcf` collection)
    /// this is identical to [`Self::parse`]. For `face_index > 0` it opens
    /// the corresponding face of a TrueType / OpenType collection: the
    /// `@font-face` loader resolves a `url(...#N)` fragment to `N` and
    /// passes it here. The selected index is recorded on the face
    /// ([`Self::face_index`]) so every downstream re-parse (rustybuzz,
    /// the subsetter) targets the same face.
    ///
    /// # Errors
    ///
    /// Same as [`Self::parse`], plus: an out-of-range `face_index`
    /// surfaces as [`FontError::TtcIndexOutOfRange`] (carrying the
    /// collection's real face count) — `ttf_parser::Face::parse` returns
    /// `FaceParsingError::FaceIndexOutOfBounds` for that case, which we
    /// re-map so the loader can build an actionable diagnostic.
    pub fn parse_indexed(bytes: Vec<u8>, face_index: u32) -> Result<Self, FontError> {
        // GH #29 — normalise the *container* before parsing. An sfnt or
        // a `ttcf` passes through by value, unchanged and uncopied, so
        // every font the engine already accepted takes exactly the
        // pre-GH-29 path; a `wOFF` is reconstructed into the sfnt it
        // wraps, and since GH #62 so is a `wOF2`. Doing it here rather
        // than at each registration point means the `@font-face` loader
        // gets WOFF support on the same line as the font registry, and
        // that the bytes this face hands downstream — to rustybuzz, to
        // the subsetter, into `/FontFile2` — are always sfnt.
        let bytes = crate::woff::to_sfnt(bytes)?;
        // Check the bytes before keeping a copy in `PROGRAMS`, so a font
        // that is rejected costs nothing once this call returns.
        parse_checked(&bytes, face_index)?;
        let data = static_program(&bytes);
        Self::from_program(bytes, data, face_index)
    }

    /// Build the face for face `face_index` of `data`, which holds the
    /// same bytes as `bytes` (already an sfnt or a collection).
    fn from_program(
        bytes: Vec<u8>,
        data: &'static [u8],
        face_index: u32,
    ) -> Result<Self, FontError> {
        let face = parse_checked(data, face_index)?;
        Ok(Self {
            bytes: Arc::new(bytes),
            data,
            face,
            face_index,
            rb_face: OnceLock::new(),
            missing: None,
            plans: Mutex::default(),
        })
    }

    /// GH #29 — answer "would [`Self::parse_indexed`] accept these
    /// bytes?" **without** building a face.
    ///
    /// Exists so a *checked* registration call —
    /// `EngineBuilder::try_with_font`, `OtiskEngine.tryRegisterFont` —
    /// can reject bytes it cannot use at the moment the caller hands
    /// them over, instead of storing them and letting the render quietly
    /// fall back to the bundled face. That silence is the whole of GH
    /// #29: `fontCount()` counts submissions, so a host's "my
    /// provisioning ran" assertion passes for a face that could never be
    /// drawn — unless every face went in through one of these doors,
    /// which is exactly what they exist to make possible. The unchecked
    /// siblings (`with_font`, `registerFont`) keep the bytes and let the
    /// render raise `W0004`; they are not silent, they are just later.
    ///
    /// It runs the same three gates `parse_indexed` does — container
    /// normalisation, the `ttf_parser` parse (behind the same panic
    /// boundary), and the OS/2 embedding-permission plus outline-flavour
    /// checks — so a caller cannot be told *yes* here and *no* at
    /// render time.
    ///
    /// Unlike `parse_indexed` it **keeps nothing**. `FontFace` owns a
    /// `ttf_parser::Face<'static>` over a copy of the bytes that lives for
    /// the whole process (one per distinct font, see [`PROGRAMS`]), which
    /// is wrong to pay for a face that is only being checked: a WASM
    /// module validating a font set would grow its heap by the whole
    /// font set and never give it back. Validation borrows instead.
    ///
    /// # Errors
    ///
    /// The same [`FontError`]s [`Self::parse_indexed`] returns:
    /// [`FontError::Container`] for a malformed `wOFF` / `wOF2`,
    /// [`FontError::Parse`] for bytes `ttf_parser` rejects or a face
    /// with no embeddable outline table,
    /// [`FontError::RestrictedEmbedding`] for `fsType=2`, and
    /// [`FontError::TtcIndexOutOfRange`] for an out-of-range collection
    /// index.
    pub fn validate(bytes: &[u8], face_index: u32) -> Result<(), FontError> {
        // Borrowed for an sfnt (the common case allocates nothing); a
        // WOFF1 or WOFF2 is reconstructed into an owned buffer that is
        // dropped when this function returns.
        //
        // This mirrors `to_sfnt`'s `match` rather than calling it,
        // because `to_sfnt` takes the bytes by value and this door must
        // not copy an sfnt it is only being asked about. The two arms
        // have to stay in step — `validate_agrees_with_parse` in
        // `crate::woff`'s tests is what enforces that.
        let decoded: Option<Vec<u8>> = match crate::woff::sniff(bytes) {
            crate::woff::FontContainer::Woff => Some(crate::woff::decode_woff(bytes)?),
            crate::woff::FontContainer::Woff2 => Some(crate::woff2::decode_woff2(bytes)?),
            _ => None,
        };
        let sfnt: &[u8] = decoded.as_deref().unwrap_or(bytes);
        parse_checked(sfnt, face_index).map(drop)
    }

    /// Issue 375 — the TrueType-Collection face index this face was
    /// parsed at (`0` for standalone fonts). Downstream re-parsers
    /// (rustybuzz shaping, PDF subsetter) read this so they target the
    /// same face the loader selected.
    #[must_use]
    pub fn face_index(&self) -> u32 {
        self.face_index
    }

    /// Borrow the cached `rustybuzz::Face` for this font, parsing it on
    /// first use. Returns `None` if rustybuzz cannot parse the bytes (the
    /// caller should skip shaping that run rather than panic).
    ///
    /// The returned face has default variation coordinates and must not be
    /// mutated — it is shared across every variation-free shape call for
    /// this face. Callers needing `set_variations` must parse their own
    /// mutable face from [`Self::bytes`] / [`Self::data`].
    #[must_use]
    pub fn rb_face(&self) -> Option<&rustybuzz::Face<'static>> {
        self.rb_face
            .get_or_init(|| rustybuzz::Face::from_slice(self.data, self.face_index))
            .as_ref()
    }

    /// Issue 338 — the face's x-height in **points** at `font_size_pt`.
    ///
    /// Reads OS/2 `sxHeight` when the table is version ≥ 2 and the
    /// value is positive. When the metric is absent (no OS/2 table,
    /// version < 2) or non-positive (some fonts ship `sxHeight = 0`,
    /// e.g. the bundled Morx Test face), falls back to the
    /// **usvg / Firefox heuristic**: `0.45 × (ascender − descender)`
    /// (descender is negative, so this is 45 % of the ascent-to-descent
    /// span). The heuristic is chosen deliberately to match what the
    /// SVG side already does via usvg (`usvg::text::layout` resolves
    /// the same fallback), so `vertical-align: middle` on HTML text and
    /// `alignment-baseline: central`-style SVG maths agree on the same
    /// x-height for the same face.
    ///
    /// Returns `0.0` for a degenerate face (`unitsPerEm == 0`); callers
    /// treat that as "no shift".
    #[must_use]
    pub fn x_height_pt(&self, font_size_pt: f32) -> f32 {
        let units = match self.face.x_height() {
            Some(xh) if xh > 0 => f32::from(xh),
            _ => 0.45 * (f32::from(self.face.ascender()) - f32::from(self.face.descender())),
        };
        // Same `units × font_size ÷ upem` formula and `upem <= 0 → 0.0`
        // degenerate fallback as before, now via the shared helper.
        self.scale_metric_pt(units, font_size_pt).unwrap_or(0.0)
    }

    /// The cap height in **points** at `font_size_pt`: OS/2
    /// `sCapHeight` (CSS Inline 3 `text-box-edge: cap`). A face without
    /// the metric (no OS/2 table, an OS/2 version below 2, or a value of
    /// 0) falls back to the ascent, i.e. to the `text` edge, rather than
    /// inventing a ratio. `0.0` for a degenerate face (`unitsPerEm == 0`).
    #[must_use]
    pub fn cap_height_pt(&self, font_size_pt: f32) -> f32 {
        let units = match self.face.capital_height() {
            Some(ch) if ch > 0 => f32::from(ch),
            _ => f32::from(self.face.ascender()),
        };
        self.scale_metric_pt(units, font_size_pt).unwrap_or(0.0)
    }

    /// Issue 338 — the OS/2 `ySuperscriptYOffset` metric in **points**
    /// at `font_size_pt`, or `None` when the face carries no usable
    /// metric (no OS/2 table, or an offset ≤ 0 — fonts that don't fill
    /// the field in ship `0`, which would silently collapse `super` to
    /// `baseline` if honoured literally). Positive = raise above the
    /// baseline. The caller falls back to the engine's em-ratio default
    /// (`+0.33 × font-size`, DEVIATIONS 56.3) on `None`.
    ///
    /// For the bundled Noto Sans (upem 1000, `ySuperscriptYOffset`
    /// 350) this is `0.35 × font_size_pt`.
    #[must_use]
    pub fn superscript_offset_pt(&self, font_size_pt: f32) -> Option<f32> {
        let metrics = self.face.superscript_metrics()?;
        if metrics.y_offset > 0 {
            // `y_offset × font_size ÷ upem` via the shared helper (which
            // also carries the `upem <= 0 → None` degenerate guard).
            self.scale_metric_pt(f32::from(metrics.y_offset), font_size_pt)
        } else {
            None
        }
    }

    /// Issue 338 — the OS/2 `ySubscriptYOffset` metric in **points** at
    /// `font_size_pt`, or `None` when the face carries no usable metric
    /// (mirror of [`Self::superscript_offset_pt`]). The OS/2 field is
    /// positive-downward; the returned value keeps that convention
    /// (positive = drop below the baseline), so callers negate it for a
    /// raise-positive shift. The caller falls back to the engine's
    /// em-ratio default (`-0.20 × font-size`, DEVIATIONS 56.3) on
    /// `None`.
    ///
    /// For the bundled Noto Sans (upem 1000, `ySubscriptYOffset` 75)
    /// this is `0.075 × font_size_pt`.
    #[must_use]
    pub fn subscript_offset_pt(&self, font_size_pt: f32) -> Option<f32> {
        let metrics = self.face.subscript_metrics()?;
        if metrics.y_offset > 0 {
            // `y_offset × font_size ÷ upem` via the shared helper (which
            // also carries the `upem <= 0 → None` degenerate guard).
            self.scale_metric_pt(f32::from(metrics.y_offset), font_size_pt)
        } else {
            None
        }
    }

    /// Scale a raw font-design-unit metric to **points** at
    /// `font_size_pt`: `units × font_size_pt ÷ unitsPerEm`.
    ///
    /// The single home for the design-unit→pt conversion that the layout
    /// crate (Issue 174 ascent, Issue 338 vertical-align metrics, …)
    /// previously re-derived at a dozen call sites, each reaching through
    /// to the raw [`ttf_parser::Face`] with its own `unitsPerEm <= 0`
    /// guard and its own divergent degenerate-face fallback. Returns
    /// `None` for a degenerate face (`unitsPerEm == 0`) so every caller
    /// keeps its OWN local fallback policy — some want `0.0`, some
    /// `0.8 × font_size`, some `None` — at the call site: the formula is
    /// unified, the fallbacks are deliberately not (harmonising them would
    /// change layout for degenerate fonts).
    ///
    /// The operation order is load-bearing. `units × font_size_pt ÷ upem`
    /// evaluates as `(units × font_size_pt)` rounded, then `÷ upem`
    /// rounded — f32 arithmetic is **not** associative and the
    /// deterministic-output / SHA-parity contract pins the exact bits. Call
    /// sites whose historical expression precomputed a reused
    /// `scale = size ÷ upem` factor and then multiplied several metrics by
    /// it use [`Self::scale_factor`] instead, so their (different) op order
    /// is preserved rather than silently reassociated here.
    #[must_use]
    pub fn scale_metric_pt(&self, units: f32, font_size_pt: f32) -> Option<f32> {
        let upem = f32::from(self.face.units_per_em());
        if upem <= 0.0 {
            return None;
        }
        Some(units * font_size_pt / upem)
    }

    /// The reusable design-unit→pt **scale factor**
    /// (`font_size_pt ÷ unitsPerEm`), or `None` for a degenerate face
    /// (`unitsPerEm == 0`).
    ///
    /// Companion to [`Self::scale_metric_pt`] for the call sites whose
    /// historical arithmetic computed this factor once and multiplied
    /// several metrics by it (`units × (size ÷ upem)`, e.g. a face's own
    /// ascent *and* descent from one `scale`). Those sites keep that exact
    /// op order — reassociating into `scale_metric_pt`'s
    /// `units × size ÷ upem` would perturb the low bits and break the
    /// byte-identical-output contract — while still folding their
    /// `unitsPerEm` read and degenerate-face guard onto this one helper.
    #[must_use]
    pub fn scale_factor(&self, font_size_pt: f32) -> Option<f32> {
        let upem = f32::from(self.face.units_per_em());
        if upem <= 0.0 {
            return None;
        }
        Some(font_size_pt / upem)
    }

    /// Issue 174 — the face's `hhea` **ascender** in points at
    /// `font_size_pt` (`ascender × font_size_pt ÷ unitsPerEm`), or `None`
    /// for a degenerate face. Thin metric-specific wrapper over
    /// [`Self::scale_metric_pt`] so the layout crate reads the ascent
    /// without touching the raw [`ttf_parser::Face`].
    #[must_use]
    pub fn ascender_pt(&self, font_size_pt: f32) -> Option<f32> {
        self.scale_metric_pt(f32::from(self.face.ascender()), font_size_pt)
    }

    /// Issue 338 — the face's `hhea` **descender** in points at
    /// `font_size_pt`, or `None` for a degenerate face. The value keeps
    /// the font's sign convention (descenders are negative); callers that
    /// want the magnitude apply `.abs()` — bit-identical to the historical
    /// `abs(units) × size ÷ upem` because `size` and `upem` are positive,
    /// so `abs` only flips the sign the multiply/divide already produced.
    /// Wrapper over [`Self::scale_metric_pt`].
    #[must_use]
    pub fn descender_pt(&self, font_size_pt: f32) -> Option<f32> {
        self.scale_metric_pt(f32::from(self.face.descender()), font_size_pt)
    }

    /// Build a face from a `'static` byte slice (`include_bytes!`).
    ///
    /// Used by [`super::cache::FontCache::with_default`] for the bundled
    /// Noto Sans fallback. The default font ships with `fsType=0` so the
    /// embedding check is a no-op for it; the function still calls it for
    /// uniformity.
    ///
    /// # Errors
    ///
    /// Same as [`Self::parse`]. The bundled font is known-good so the
    /// `with_default` path can `expect()` the result; external callers
    /// must handle the error.
    pub fn from_static(bytes: &'static [u8]) -> Result<Self, FontError> {
        let sfnt = crate::woff::to_sfnt(bytes.to_vec())?;
        // An sfnt passes `to_sfnt` unchanged, so the face can borrow the
        // bundled bytes themselves; a WOFF needs its decoded copy.
        let data = if sfnt.as_slice() == bytes {
            bytes
        } else {
            static_program(&sfnt)
        };
        Self::from_program(sfnt, data, 0)
    }
}

/// Parse face `face_index` of `sfnt` and run the embedding-permission and
/// outline-flavour checks: the gates [`FontFace::parse_indexed`] and
/// [`FontFace::validate`] share, so the two cannot disagree.
fn parse_checked(sfnt: &[u8], face_index: u32) -> Result<ttf_parser::Face<'_>, FontError> {
    // `ttf_parser` promises never to panic, but it does not always keep
    // that promise: `ttf-parser` 0.25.1 trips a `debug_assert!` on some
    // malformed TrueType-Collection headers (an offset that overflows
    // `u32`). The assert is compiled out in release (there the same
    // bytes parse to a clean `Err`), but a *debug* build (tests, local
    // dev) of an engine ingesting an untrusted `@font-face` font would
    // abort the whole process. Treat any parser panic as just another
    // rejected font: catch it and surface `FontError::Parse`. This is a
    // boundary against the whole class of upstream panics, not only the
    // one known TTC assert. See the `malformed_ttc_*` regression tests.
    let parsed = std::panic::catch_unwind(|| ttf_parser::Face::parse(sfnt, face_index))
        .map_err(|_| FontError::Parse("font parser panicked on malformed input".to_string()))?;
    let face = parsed.map_err(|e| match e {
        // An out-of-range collection index is actionable: report it
        // distinctly so the loader's diagnostic can name the real
        // face count (Issue 375 task 3).
        ttf_parser::FaceParsingError::FaceIndexOutOfBounds => FontError::TtcIndexOutOfRange {
            index: face_index,
            count: face_count(sfnt),
        },
        other => FontError::Parse(format!("{other:?}")),
    })?;
    check_permissions(&face)?;
    check_outline_flavor(&face)?;
    Ok(face)
}

/// Every font program a [`FontFace`] has been parsed from, one `'static`
/// copy each.
///
/// [`FontFace::face`] is a `ttf_parser::Face<'static>`, so the bytes it reads
/// must outlive any face, and without `unsafe` the only way to get such a
/// slice from a `Vec` is to leak it. The engine parses every font again on
/// each render (each `@font-face` and caller-registered font), so leaking a
/// copy per parse grew a long-lived process by the size of its fonts on
/// every render: about 2 MB a render in `@otisk/preview`, until wasm ran out
/// of memory (GH #187). Looking the program up by content first keeps one
/// copy per distinct program, so memory grows with the fonts a process has
/// seen, not with how often it renders.
static PROGRAMS: Mutex<Vec<&'static [u8]>> = Mutex::new(Vec::new());

/// The `'static` copy of `bytes` in [`PROGRAMS`], made on first sight.
fn static_program(bytes: &[u8]) -> &'static [u8] {
    let mut programs = PROGRAMS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(&kept) = programs.iter().find(|kept| ***kept == *bytes) {
        return kept;
    }
    let kept: &'static [u8] = std::boxed::Box::leak(bytes.to_vec().into_boxed_slice());
    programs.push(kept);
    kept
}

/// Issue 375 — number of faces in `bytes`.
///
/// Returns the `ttcf` collection's face count for a TrueType / OpenType
/// Collection, and `1` for a standalone font (`ttf_parser`'s
/// [`ttf_parser::fonts_in_collection`] returns `None` for a non-collection
/// — there is exactly one face). Used to (a) build the
/// [`FontError::TtcIndexOutOfRange`] message with the real count, and (b)
/// let the loader detect the "multi-face collection, no `#index`"
/// ambiguity case (Issue 375 task 2).
///
/// Wrapped in `catch_unwind` for the same reason [`FontFace::parse`] is:
/// `fonts_in_collection` walks an attacker-controllable `ttcf` header and
/// `ttf_parser` 0.25.1 can trip a `debug_assert!` on a malformed one. A
/// panic (or any unparseable header) collapses to `1` — the safe
/// single-face reading.
#[must_use]
pub fn face_count(bytes: &[u8]) -> u32 {
    let count = std::panic::catch_unwind(|| ttf_parser::fonts_in_collection(bytes).unwrap_or(1))
        .unwrap_or(1)
        .max(1);
    // `fonts_in_collection` reads the `numFonts` field without bounds-
    // checking the offset table it implies, so a truncated / malformed
    // `ttcf` header can yield an absurd count. Validate that the header
    // actually carries `count` Offset32 entries (12-byte header +
    // count*4); if not, treat the input as a single face — the parse
    // that follows will reject it anyway, and we must not raise a
    // spurious ambiguity warning off garbage.
    let needs = 12usize.saturating_add((count as usize).saturating_mul(4));
    if needs > bytes.len() {
        return 1;
    }
    count
}

/// Map `ttf_parser::Permissions` back to its canonical OS/2 `fsType`
/// nibble (0/2/4/8). Used so [`FontError::InvalidFsType`] can echo the
/// numeric value back to the user.
const fn permissions_to_fs_type(p: Permissions) -> u16 {
    match p {
        Permissions::Installable => 0,
        Permissions::Restricted => 2,
        Permissions::PreviewAndPrint => 4,
        Permissions::Editable => 8,
    }
}

/// Issue 348 (task 4) — reject faces whose outline flavour the PDF
/// emit pipeline cannot embed validly, *at load time*, with a clear
/// recoverable error instead of a downstream panic or silently
/// spec-invalid output.
///
/// The embed pipeline (`otisk-pdf::pdf::subset` → `subsetter` 0.2.3)
/// supports exactly two outline flavours:
///
/// * `glyf` (TrueType outlines) → `/FontFile2` + `/CIDFontType2`;
/// * `CFF ` (PostScript outlines, incl. the `OTTO` wrapper) →
///   `/FontFile3` `/Subtype /OpenType` + `/CIDFontType0` (Issue 348).
///
/// Everything else — `CFF2`-only faces (`subsetter::subset` returns
/// `Unimplemented` for them) and outline-less faces (bitmap-only
/// `EBDT`/`CBDT` colour fonts, for which `subsetter` returns
/// `UnknownKind`) — would previously sail through this parse, shape
/// fine via rustybuzz, and then **panic** inside
/// `subset_with_axes`'s `expect()` at emit time. Rejecting here
/// surfaces the standard `E0004 FontNotFound` diagnostic via
/// [`FontError::Parse`] and the loader falls back to the bundled
/// face — never a crash, never a silent mislabel.
///
/// Raw-table presence (not `ttf-parser`'s parsed views) mirrors the
/// `subsetter` crate's own flavour dispatch (`glyf` first, then
/// `CFF `, then `CFF2`) so the two layers can never disagree.
fn check_outline_flavor(face: &ttf_parser::Face<'_>) -> Result<(), FontError> {
    let raw = face.raw_face();
    let has = |tag: &[u8; 4]| raw.table(ttf_parser::Tag::from_bytes(tag)).is_some();
    if has(b"glyf") || has(b"CFF ") {
        return Ok(());
    }
    if has(b"CFF2") {
        return Err(FontError::Parse(
            "font carries CFF2-only outlines, which the PDF embed pipeline cannot \
             subset (no CFF2 support in the subsetter); falling back to the bundled face"
                .to_string(),
        ));
    }
    Err(FontError::Parse(
        "font carries no embeddable outline table (`glyf` or `CFF `); bitmap-only \
         faces cannot be embedded into a PDF — falling back to the bundled face"
            .to_string(),
    ))
}

fn check_permissions(face: &ttf_parser::Face<'_>) -> Result<(), FontError> {
    match face.permissions() {
        Some(Permissions::Restricted) => Err(FontError::RestrictedEmbedding),
        Some(p) => {
            // 0 / 4 / 8 are all acceptable per spec §3.6.
            let _ = permissions_to_fs_type(p);
            Ok(())
        }
        None => {
            // No OS/2 table or a malformed nibble. Spec §3.6 says
            // "default policy: warn but proceed" for ambiguous flags;
            // we surface this as a recoverable error so the loader can
            // decide. For the v1 cache builder we treat absence-of-OS/2
            // as Installable (the most permissive interpretation), but
            // distinguish a malformed-but-present nibble.
            //
            // ttf-parser returns `None` both for "table absent" and for
            // "version >= 3 with unknown nibble"; we can't tell them
            // apart through the public API, so we default to OK. The
            // dedicated `InvalidFsType` variant exists for explicit
            // future opt-in once Issue 26's diagnostic surface lands.
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A kept plan must never serve a run it was not made for: every
    /// combination, in an order that mixes them and overflows the cache,
    /// shapes as `rustybuzz::shape` does.
    #[test]
    fn shaping_with_kept_plans_matches_shaping_without() {
        use rustybuzz::{script, Direction, Feature};
        let fonts = [
            crate::cache::DEFAULT_FONT_BYTES,
            crate::cache::ARABIC_FONT_BYTES,
        ]
        .map(|bytes| FontFace::from_static(bytes).expect("parses"));
        let feature = |tag: &[u8; 4], value| {
            Feature::new(rustybuzz::ttf_parser::Tag::from_bytes(tag), value, ..)
        };
        let feature_sets = [
            vec![],
            vec![feature(b"kern", 0)],
            vec![feature(b"kern", 1)],
            vec![feature(b"liga", 0)],
            vec![feature(b"liga", 0), feature(b"kern", 0)],
            vec![feature(b"smcp", 1)],
        ];
        let runs = [
            ("AVATAR office", Direction::LeftToRight, script::LATIN),
            ("AVATAR office", Direction::RightToLeft, script::LATIN),
            ("Привет", Direction::LeftToRight, script::CYRILLIC),
            ("مرحبا بالعالم", Direction::RightToLeft, script::ARABIC),
        ];
        assert!(feature_sets.len() * runs.len() > MAX_PLANS);
        let glyphs = |shaped: &rustybuzz::GlyphBuffer| {
            let infos = shaped.glyph_infos().iter();
            infos
                .zip(shaped.glyph_positions())
                .map(|(i, p)| {
                    (
                        (i.glyph_id, i.cluster),
                        (p.x_advance, p.y_advance, p.x_offset, p.y_offset),
                    )
                })
                .collect::<Vec<_>>()
        };
        for _ in 0..2 {
            for font in &fonts {
                for features in &feature_sets {
                    for (text, direction, script) in runs {
                        let mut buffer = rustybuzz::UnicodeBuffer::new();
                        buffer.push_str(text);
                        buffer.set_direction(direction);
                        buffer.set_script(script);
                        let fresh =
                            rustybuzz::shape(font.rb_face().expect("parses"), features, buffer);
                        for _ in 0..2 {
                            let kept = font
                                .shape(text, direction, script, features.clone())
                                .expect("shapes");
                            assert_eq!(glyphs(&kept), glyphs(&fresh), "{text} {features:?}");
                        }
                        assert!(font.plans.lock().expect("not poisoned").len() <= MAX_PLANS);
                    }
                }
            }
        }
    }

    /// The length of a feature list is up to the document, so a long one must
    /// not stay in the face. It still has to take effect.
    #[test]
    fn a_plan_with_a_long_feature_list_is_not_kept() {
        use rustybuzz::{script, Direction, Feature};
        let font = FontFace::from_static(crate::cache::DEFAULT_FONT_BYTES).expect("parses");
        let feature = |tag: &[u8; 4], value| {
            Feature::new(rustybuzz::ttf_parser::Tag::from_bytes(tag), value, ..)
        };
        // Kerning off, then tags the font does not have.
        let list = |len: usize| {
            let unknown = (b'!'..=b'~').map(|c| feature(&[b'Z', b'Z', b'Z', c], 1));
            let list: Vec<_> = std::iter::once(feature(b"kern", 0))
                .chain(unknown)
                .take(len)
                .collect();
            assert_eq!(list.len(), len);
            list
        };
        let advances = |features| {
            let shaped = font
                .shape("AVATAR", Direction::LeftToRight, script::LATIN, features)
                .expect("shapes");
            let positions = shaped.glyph_positions().iter();
            positions.map(|p| p.x_advance).collect::<Vec<_>>()
        };
        let kept = || font.plans.lock().expect("not poisoned").len();

        let long = advances(list(MAX_KEPT_FEATURES + 1));
        assert_eq!(kept(), 0);
        assert_eq!(long, advances(list(MAX_KEPT_FEATURES)));
        assert_eq!(kept(), 1);
        assert_ne!(long, advances(vec![]), "the font kerns this text");
    }

    /// A malformed TrueType-Collection header that makes `ttf-parser`
    /// 0.25.1 trip its internal `debug_assert!` (an offset that overflows
    /// `u32`) instead of returning `Err`. Found by the `font_parser` fuzz
    /// target (libFuzzer artifact `crash-019c28f9…`). The bytes are the
    /// `ttcf` magic followed by a bogus 4-byte first-face offset.
    const CRASH_TTC: &[u8] = &[
        0x74, 0x74, 0x63, 0x66, // "ttcf"
        0xe4, 0x66, 0x66, 0x66, // overflowing offset
        0x82, 0x0a, 0x66, 0x82,
    ];

    /// Regression: parsing the fuzz-discovered TTC must return an error,
    /// not panic. Without the `catch_unwind` boundary in `FontFace::parse`
    /// this test aborts the whole test binary in a debug build (where
    /// `debug_assert!` is live).
    #[test]
    fn malformed_ttc_returns_err_not_panic() {
        let result = FontFace::parse(CRASH_TTC.to_vec());
        assert!(
            matches!(result, Err(FontError::Parse(_))),
            "malformed TTC must be rejected as FontError::Parse, got {:?}",
            result.map(|_| "Ok(face)"),
        );
    }

    /// The boundary must not swallow valid fonts: the bundled fallback
    /// parses successfully through the same `catch_unwind` path.
    #[test]
    fn valid_font_still_parses_through_boundary() {
        let bytes = super::super::cache::DEFAULT_FONT_BYTES.to_vec();
        assert!(
            FontFace::parse(bytes).is_ok(),
            "bundled default font must parse through the catch_unwind boundary",
        );
    }

    /// Issue 338 — the bundled Noto Sans Regular carries OS/2 version 4
    /// with `sxHeight = 536` (upem 1000), so the x-height accessor must
    /// return the real metric, not the heuristic fallback.
    #[test]
    fn issue_338_bundled_noto_x_height_reads_os2_sx_height() {
        let face = FontFace::from_static(super::super::cache::DEFAULT_FONT_BYTES)
            .expect("bundled default font must parse");
        let xh = face.x_height_pt(10.0);
        assert!(
            (xh - 5.36).abs() < 1e-3,
            "Noto Sans sxHeight=536/upem 1000 at 10pt must give 5.36pt; got {xh}",
        );
    }

    /// Issue 338 — the bundled Morx Test face ships OS/2 version 3 with
    /// `sxHeight = 0`; the accessor must fall back to the usvg/Firefox
    /// heuristic `0.45 × (ascender − descender)` = 0.45 × (800 + 200)
    /// = 450 units → `0.45 × font-size`.
    #[test]
    fn issue_338_metricless_face_x_height_uses_usvg_heuristic() {
        let face = FontFace::from_static(super::super::cache::MORX_TEST_FONT_BYTES)
            .expect("bundled Morx Test font must parse");
        let xh = face.x_height_pt(10.0);
        assert!(
            (xh - 4.5).abs() < 1e-3,
            "MorxTest sxHeight=0 must fall back to 0.45 × (800 − (−200)) units → 4.5pt at \
             10pt; got {xh}",
        );
    }

    /// Issue 338 — the bundled Noto Sans Regular's OS/2 sub/superscript
    /// y-offsets are 75 / 350 (upem 1000); the accessors must surface
    /// them em-scaled.
    #[test]
    fn issue_338_bundled_noto_sub_super_offsets_read_os2_metrics() {
        let face = FontFace::from_static(super::super::cache::DEFAULT_FONT_BYTES)
            .expect("bundled default font must parse");
        let sup = face
            .superscript_offset_pt(10.0)
            .expect("Noto Sans carries ySuperscriptYOffset=350");
        assert!(
            (sup - 3.5).abs() < 1e-3,
            "ySuperscriptYOffset=350/upem 1000 at 10pt must give 3.5pt; got {sup}",
        );
        let sub = face
            .subscript_offset_pt(10.0)
            .expect("Noto Sans carries ySubscriptYOffset=75");
        assert!(
            (sub - 0.75).abs() < 1e-3,
            "ySubscriptYOffset=75/upem 1000 at 10pt must give 0.75pt; got {sub}",
        );
    }

    /// Issue 348 — the bundled CFF-outline `.otf` (OTTO magic, `CFF `
    /// table) must parse through `FontFace::parse` and pass the new
    /// outline-flavour check: CFF is an embeddable flavour
    /// (`/FontFile3` + `/CIDFontType0` downstream).
    #[test]
    fn issue_348_cff_otf_parses_through_outline_check() {
        let face = FontFace::from_static(super::super::cache::CFF_TEST_FONT_BYTES)
            .expect("bundled CFF Test font must parse — CFF is an embeddable outline flavour");
        assert!(
            face.face.tables().cff.is_some(),
            "bundled CFFTest-Regular.otf must expose a CFF table",
        );
        assert!(
            face.face.tables().glyf.is_none(),
            "bundled CFFTest-Regular.otf must NOT carry glyf outlines — \
             otherwise the Issue 348 integration pins test the wrong flavour",
        );
    }

    /// Retag the bundled CFF test font's `CFF ` directory entry so the
    /// face presents a different (or no) outline flavour while staying
    /// parseable (`head`/`hhea`/`maxp` untouched; ttf-parser treats
    /// outline tables as optional). The table *contents* no longer
    /// matter — `check_outline_flavor` keys on raw directory presence,
    /// mirroring the subsetter's own flavour dispatch.
    fn retag_cff_table(new_tag: &[u8; 4]) -> Vec<u8> {
        let mut bytes = super::super::cache::CFF_TEST_FONT_BYTES.to_vec();
        let n_tables = usize::from(u16::from_be_bytes([bytes[4], bytes[5]]));
        let dir_end = 12 + n_tables * 16;
        let pos = (12..dir_end)
            .step_by(16)
            .find(|&off| &bytes[off..off + 4] == b"CFF ")
            .expect("bundled CFF test font must list a CFF directory entry");
        bytes[pos..pos + 4].copy_from_slice(new_tag);
        bytes
    }

    /// Issue 348 (task 4) — a CFF2-only face must be rejected at parse
    /// time with a recoverable `FontError::Parse` (→ E0004 fallback)
    /// instead of sailing through and panicking inside the PDF
    /// subsetter (`subsetter` 0.2.3 returns `Unimplemented` for CFF2).
    #[test]
    fn issue_348_cff2_only_face_rejected_at_parse() {
        let bytes = retag_cff_table(b"CFF2");
        let result = FontFace::parse(bytes);
        match result {
            Err(FontError::Parse(msg)) => assert!(
                msg.contains("CFF2"),
                "rejection must name CFF2 so the diagnostic is actionable; got: {msg}",
            ),
            other => panic!(
                "CFF2-only font must be rejected as FontError::Parse, got {:?}",
                other.map(|_| "Ok(face)"),
            ),
        }
    }

    /// Issue 348 (task 4) — a face with NO outline table at all
    /// (bitmap-only EBDT/CBDT class) must be rejected at parse time —
    /// pre-348 it would reach the emit stage and panic with the
    /// subsetter's `UnknownKind`.
    #[test]
    fn issue_348_outline_less_face_rejected_at_parse() {
        let bytes = retag_cff_table(b"XXXX");
        let result = FontFace::parse(bytes);
        match result {
            Err(FontError::Parse(msg)) => assert!(
                msg.contains("no embeddable outline"),
                "rejection must state the missing-outline cause; got: {msg}",
            ),
            other => panic!(
                "outline-less font must be rejected as FontError::Parse, got {:?}",
                other.map(|_| "Ok(face)"),
            ),
        }
    }

    // -----------------------------------------------------------------
    // Issue 375 — TrueType-Collection `#index` face selection
    // -----------------------------------------------------------------

    /// Width of the glyph the cmap maps `ch` to, in font units, shaped
    /// through the face's cached rustybuzz face (so it reflects the
    /// ACTUAL face the engine shapes with, not a fresh re-parse).
    fn advance_via_rb(face: &FontFace, ch: char) -> i32 {
        let rb = face.rb_face().expect("rustybuzz parses the selected face");
        let mut buf = rustybuzz::UnicodeBuffer::new();
        buf.push_str(&ch.to_string());
        let shaped = rustybuzz::shape(rb, &[], buf);
        shaped.glyph_positions()[0].x_advance
    }

    /// Issue 375 — `parse_indexed` opens the requested collection face:
    /// face 0 of the bundled Regular+Bold `.ttc` is Regular, face 1 is
    /// Bold, and Bold advances are wider (heavier letterforms). This is
    /// the core acceptance: `#1` shapes with Bold, with widths that
    /// differ from face 0.
    #[test]
    fn issue_375_ttc_index_selects_bold_with_different_widths() {
        let ttc = crate::test_ttc::build_ttc(&[
            super::super::cache::DEFAULT_FONT_BYTES,
            super::super::cache::BOLD_FONT_BYTES,
        ]);
        let face0 = FontFace::parse_indexed(ttc.clone(), 0).expect("face 0 (Regular) parses");
        let face1 = FontFace::parse_indexed(ttc, 1).expect("face 1 (Bold) parses");
        assert_eq!(face0.face_index(), 0);
        assert_eq!(face1.face_index(), 1);

        // Compare shaped advances against the standalone bundled fonts:
        // face 0 must match Regular, face 1 must match Bold.
        let regular = FontFace::from_static(super::super::cache::DEFAULT_FONT_BYTES).unwrap();
        let bold = FontFace::from_static(super::super::cache::BOLD_FONT_BYTES).unwrap();
        let w0 = advance_via_rb(&face0, 'H');
        let w1 = advance_via_rb(&face1, 'H');
        assert_eq!(w0, advance_via_rb(&regular, 'H'), "face 0 == Regular");
        assert_eq!(w1, advance_via_rb(&bold, 'H'), "face 1 == Bold");
        assert_ne!(
            w0, w1,
            "Bold (face 1) must advance differently from Regular (face 0); got {w0} vs {w1}"
        );
    }

    /// Issue 375 — `face_count` reports the collection's face count for a
    /// `ttcf` and `1` for a standalone font.
    #[test]
    fn issue_375_face_count_reports_collection_size() {
        let ttc = crate::test_ttc::build_ttc(&[
            super::super::cache::DEFAULT_FONT_BYTES,
            super::super::cache::BOLD_FONT_BYTES,
        ]);
        assert_eq!(face_count(&ttc), 2, "2-face collection");
        assert_eq!(
            face_count(super::super::cache::DEFAULT_FONT_BYTES),
            1,
            "standalone font is a single face"
        );
        // Malformed / empty input collapses to the safe single-face read.
        assert_eq!(face_count(&[]), 1);
        assert_eq!(face_count(CRASH_TTC), 1);
    }

    /// Issue 375 (task 3) — an out-of-range `#index` is rejected with the
    /// distinct `TtcIndexOutOfRange` error carrying the real face count
    /// (so the loader's diagnostic can name it).
    #[test]
    fn issue_375_out_of_range_index_reports_face_count() {
        let ttc = crate::test_ttc::build_ttc(&[
            super::super::cache::DEFAULT_FONT_BYTES,
            super::super::cache::BOLD_FONT_BYTES,
        ]);
        match FontFace::parse_indexed(ttc, 9) {
            Err(FontError::TtcIndexOutOfRange { index, count }) => {
                assert_eq!(index, 9);
                assert_eq!(count, 2, "must report the collection's real face count");
            }
            other => panic!(
                "out-of-range #index must be TtcIndexOutOfRange, got {:?}",
                other.map(|_| "Ok(face)")
            ),
        }
    }

    /// Issue 375 — `parse(bytes)` stays exactly `parse_indexed(bytes, 0)`:
    /// the default standalone path is unchanged (face_index 0).
    #[test]
    fn issue_375_plain_parse_is_index_zero() {
        let face = FontFace::from_static(super::super::cache::DEFAULT_FONT_BYTES).unwrap();
        assert_eq!(face.face_index(), 0);
    }

    /// Issue 338 — the bundled Morx Test face ships all four OS/2
    /// sub/superscript fields as `0`; the accessors must return `None`
    /// so the caller takes the em-ratio fallback instead of collapsing
    /// the shift to zero.
    #[test]
    fn issue_338_zeroed_os2_sub_super_metrics_return_none() {
        let face = FontFace::from_static(super::super::cache::MORX_TEST_FONT_BYTES)
            .expect("bundled Morx Test font must parse");
        assert!(
            face.superscript_offset_pt(10.0).is_none(),
            "ySuperscriptYOffset=0 must be treated as absent",
        );
        assert!(
            face.subscript_offset_pt(10.0).is_none(),
            "ySubscriptYOffset=0 must be treated as absent",
        );
    }
}
