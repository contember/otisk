//! Issue 262 (Phase 9) — parallel-XML CMYK / spot-colour recovery for
//! SVG payloads.
//!
//! ## Why this module exists
//!
//! usvg normalises every colour to sRGB at parse time. The `usvg::Color`
//! type carries only `(u8, u8, u8)` — there is no slot for a CMYK
//! quadruple, a spot-colour ink reference, or an ICC-tagged colour.
//! Authors who write `device-cmyk(...)` / `color(--my-spot 1)` /
//! `color(--prophoto-rgb …)` in their SVGs lose the colour identity
//! before svg2pdf gets a chance to emit anything to the PDF content
//! stream.
//!
//! Phase 8 Issue 252 surfaced this via the `W0022 SvgCmykColorDropped`
//! informational diagnostic. The output-intent ICC pipeline (Phase 4
//! Issues 76-79) still does the bulk of the work for production
//! PDF/X-4 output — the OutputIntent converts the SVG-emitted sRGB to
//! CMYK at the document boundary, which is approximately correct for
//! ~95% of real-world print SVGs. The remaining ~5% — authors who
//! deliberately target a specific Pantone ink or a wide-gamut ICC
//! profile for one element — see their declared colour collapsed.
//!
//! This module closes the gap via the **parallel-parse override**
//! approach (Approach A from Issue 262's spec):
//!
//! 1. Walk the raw SVG bytes BEFORE usvg sees them, using a tiny
//!    read-only XML parser ([`roxmltree`]).
//! 2. For each renderable shape, resolve its effective `fill` /
//!    `stroke` value (own attribute / inline `style` / nearest
//!    ancestor attribute / SVG default) via the engine's existing CSS
//!    `parse_color_value` (which understands `device-cmyk()` /
//!    `color()` / `spot-color()` per CSS Color 4 §9 + 5 §6.2). If the
//!    result is a non-sRGB colour, record the override together with
//!    the **document-order paint-event ordinal** (Issue 425) of the
//!    `scn` operator svg2pdf will emit for it.
//! 3. The plan is then consumed by `apply_cmyk_recovery` in
//!    `otisk-pdf`'s `svg_emit::emit` after `svg2pdf::to_chunk` emits
//!    the Form XObject. The emitted content stream is decompressed,
//!    paint operators are walked in document order, and the operator
//!    whose role-local index equals a recorded ordinal is rewritten to
//!    emit DeviceCMYK (`k` / `K`) or a `/Separation` colour space.
//!
//! ## Determinism
//!
//! Every recorded override flows from a deterministic XML traversal in
//! document order. The plan structure (`Vec<PaintOverride>`) keeps
//! source-order insertion, and each entry carries its precomputed
//! `paint_event_ordinal`. The byte-rewriting pass in `emit.rs` walks
//! the content stream linearly, counting paint events per role and
//! pairing them against the stored ordinals — no hash maps, no
//! random-iteration sources. Identical input bytes therefore produce
//! identical recovered PDF output across native + WASM.
//!
//! ## Scope
//!
//! This module implements ONLY the parallel-parse step. The byte-level
//! rewrite of svg2pdf's emitted content stream lives in `otisk-pdf`'s
//! `svg_emit::emit` so the post-process pipeline sits next to the
//! existing `emit_svg_form_xobject` Form XObject splice.
//!
//! Issue 425 widened the walk from "elements with a direct `fill` /
//! `stroke` attribute" to "renderable shapes with an *effective*
//! paint" so the ordinal counter mirrors svg2pdf's emission (see
//! [`role_indexed_overrides`] for the full mirroring contract). A
//! side effect is that `fill="device-cmyk(...)"` declared on a `<g>`
//! wrapper now recovers correctly on each shape child (the pre-425
//! walk recorded a single override on the `<g>` itself, which paired
//! with an unrelated paint operator).
//!
//! ## Issue 389 — gradient stop-colour approximation
//!
//! usvg also drops a non-sRGB `stop-color` (e.g.
//! `stop-color="device-cmyk(...)"`) to the SVG-initial **black** —
//! which is strictly worse than an sRGB approximation, because the
//! brand gradient then renders as a flat black fill instead of a
//! correctly-shaped colour ramp. svgtypes cannot parse the value, so
//! there is no operator in the emitted content stream to rewrite (a
//! gradient emits a `/Pattern` shading whose colours live in a
//! separate shading dictionary, not the root content stream).
//!
//! [`approximate_gradient_stops`] closes the worst part of that gap by
//! pre-processing the raw SVG **text** BEFORE usvg sees it: every
//! gradient `<stop>` whose `stop-color` parses as a non-sRGB colour
//! (`device-cmyk()` / `cmyk()` / `color()` / `spot-color()`) is
//! rewritten in-place to the `#rrggbb` sRGB approximation of the
//! declared colour (the same naive `(1−c)(1−k)` preview math
//! [`otisk_style::css::value::Color::to_rgb_fallback`] uses for non-gradient
//! paints). usvg then builds a *correctly-shaped colour gradient*
//! instead of collapsing the whole shading to black. A pure-sRGB
//! gradient produces no rewrite, so the bytes handed to usvg are
//! identical to the pre-389 path (byte-identity / wasm_parity
//! invariant).
//!
//! Full DeviceCMYK / Separation **shading-dictionary** recovery
//! (rewriting the emitted `/ColorSpace` to `/DeviceCMYK` and the
//! function `C0`/`C1` arrays to 4-component CMYK) is deferred — see
//! the DEVIATIONS note on [`approximate_gradient_stops`]. The
//! approximation is the acceptance-critical "no black collapse" fix.
//!
//! Out of scope (deferred to sub-issues):
//! * Full DeviceCMYK / Separation shading-dictionary recovery for
//!   gradient stops (the approximation above ships the sRGB ramp; a
//!   colorimetric CMYK shading is a follow-up).
//! * Pattern-fill CMYK recovery.
//! * Cross-SVG `<style>` cascade CMYK (only presentation attributes +
//!   the inline `style="…"` attribute are walked — `<style>` sheets
//!   are not).
//! * `<use>`-referenced element CMYK propagation (usvg instantiates
//!   the referenced subtree at the `<use>` site; the walk does not).
//! * Stroke-side recovery: usvg cannot parse `device-cmyk()` /
//!   `color()` / `spot-color()` stroke values and **drops the whole
//!   stroke** ("Fallback to no stroke"), so there is no operator in
//!   the emitted stream to rewrite. Such declarations surface via
//!   `unsupported_count` (→ `W0022 SvgCmykColorDropped`).
//! * Shapes inside isolated groups (`opacity` < 1, `mask`, `filter`,
//!   `mix-blend-mode`, `isolation: isolate`) — svg2pdf renders those
//!   into a nested Form XObject whose content stream the rewriter
//!   never visits. Non-sRGB declarations inside them surface via
//!   `unsupported_count`.

use otisk_style::css::value::{CmykMode, Color, Rgb};

/// Which paint role this override targets. svg2pdf emits a `cs` /
/// `scn` pair (lowercase) for the fill side and `CS` / `SCN`
/// (uppercase) for the stroke side; matching the role is what lets us
/// pair operators with plan entries when both fill and stroke change
/// on the same element.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PaintRole {
    /// `fill` attribute / `style: fill:`. Maps to svg2pdf's
    /// `set_fill_color_space` + `set_fill_color` pair (`cs` / `scn`).
    Fill,
    /// `stroke` attribute / `style: stroke:`. Maps to svg2pdf's
    /// `set_stroke_color_space` + `set_stroke_color` pair (`CS` /
    /// `SCN`).
    Stroke,
}

/// One shape-level paint override extracted from the parallel-XML
/// walk. The plan is a `Vec<PaintOverride>` in document order; the
/// content-stream rewriter pairs entries with svg2pdf-emitted paint
/// operators via [`Self::paint_event_ordinal`].
///
/// `element_path` is a synthetic DOM path (e.g. `/svg/g[0]/rect[2]`)
/// for the element. Authors writing `id="..."` attributes get the bare
/// id stored alongside, but the path is the primary debug carrier
/// because not every element carries an id.
#[derive(Clone, Debug, PartialEq)]
pub struct PaintOverride {
    /// Synthetic DOM path, used in the W0022 diagnostic's `reason`
    /// field when recovery fails.
    pub element_path: String,
    /// Author-supplied `id="..."`, when present.
    pub element_id: Option<String>,
    /// Fill or stroke side.
    pub role: PaintRole,
    /// The CMYK / spot / ICC-named colour the author declared.
    /// Guaranteed to be a non-sRGB `Color` variant (`Cmyk` / `Spot` /
    /// `Named`); other variants are filtered before insertion.
    pub color: Color,
    /// Issue 425 — document-order **paint-event ordinal** within this
    /// override's role. The N-th solid-paint operator (`scn` with
    /// three numeric operands for `Fill`, `SCN` for `Stroke`) that
    /// svg2pdf emits into the root Form XObject content stream pairs
    /// with the override whose ordinal is N. Plain sRGB paints bump
    /// the ordinal too — they produce no override but DO produce an
    /// `scn` the consumer counts. See [`role_indexed_overrides`] for
    /// the full counting contract.
    pub paint_event_ordinal: usize,
}

/// The full recovery plan for one SVG document.
///
/// Construct via [`analyze_svg`]. Empty plans are the common case for
/// SVGs without CMYK / spot declarations — the engine short-circuits
/// the entire content-stream rewrite path when [`Self::is_empty`]
/// returns true, keeping the wasm_parity SHA-256 baseline byte-
/// identical for the existing 9-fixture corpus.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CmykRecoveryPlan {
    /// Overrides in document order. Each entry carries the document-
    /// order paint-event ordinal of the operator it rewrites; the
    /// content-stream rewriter walks the stream linearly, advancing a
    /// counter for every solid-paint operator it sees in the matching
    /// role, and rewrites the operator whose counter value equals a
    /// stored ordinal.
    pub overrides: Vec<PaintOverride>,
    /// Count of declarations whose `fill` / `stroke` parsed as a
    /// non-sRGB function but the engine could not recover — e.g. a
    /// `device-cmyk()` with the wrong number of components, a
    /// non-sRGB **stroke** (usvg drops the whole stroke, so there is
    /// no operator to rewrite), or a non-sRGB declaration inside a
    /// non-rendered (`<defs>`-like) or isolated (`opacity` < 1 /
    /// `mask` / `filter`) subtree whose operators land outside the
    /// root content stream. The pipeline surfaces one `W0022
    /// SvgCmykColorDropped` per `unsupported_count`; recovered
    /// overrides do NOT contribute to the warning surface.
    pub unsupported_count: usize,
    /// Set to true when the parallel-XML parse failed. The caller
    /// (`crate::decode`) treats this as a soft-fail: usvg still
    /// gets the bytes and the recovery pass is skipped (the
    /// pre-Issue-262 behaviour — W0022 fires as before).
    pub parse_failed: bool,
}

impl CmykRecoveryPlan {
    /// True when the plan carries no overrides — the SVG had no CMYK /
    /// spot / ICC-named colour declarations. The content-stream
    /// rewrite is skipped entirely in this case; the emitted PDF
    /// bytes are byte-identical to the pre-Issue-262 baseline.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.overrides.is_empty()
    }
}

/// Walk `bytes` as an XML document and extract every renderable
/// shape's effective `fill` / `stroke` declaration. Non-sRGB colours
/// (`device-cmyk(...)` / `color(--name ...)` / `spot-color(...)`) on
/// the fill side are recorded as [`PaintOverride`]s in document
/// order, each carrying the paint-event ordinal of the `scn`
/// operator svg2pdf will emit for the shape.
///
/// Pure function of `bytes`. No I/O, no allocations beyond the
/// returned `Vec`s.
#[must_use]
pub fn analyze_svg(bytes: &[u8]) -> CmykRecoveryPlan {
    // Decode bytes as UTF-8. Most SVGs in the wild are UTF-8; the
    // tiny handful that aren't surface as `parse_failed` and the
    // recovery pass is skipped.
    let Ok(text) = std::str::from_utf8(bytes) else {
        return CmykRecoveryPlan {
            parse_failed: true,
            ..CmykRecoveryPlan::default()
        };
    };
    let doc = match roxmltree::Document::parse(text) {
        Ok(d) => d,
        Err(_) => {
            return CmykRecoveryPlan {
                parse_failed: true,
                ..CmykRecoveryPlan::default()
            };
        }
    };

    let mut plan = CmykRecoveryPlan::default();
    let mut counters = PaintEventCounters::default();
    let mut path_buf = String::new();
    // The root element is `<svg>`; render it as `/svg[0]` for
    // consistency with deeper-tree formatting (every element carries
    // a `[idx]` suffix; the root's "idx among same-named siblings of
    // the document root" is by definition 0).
    let root = doc.root_element();
    let tag = root.tag_name().name();
    path_buf.push('/');
    path_buf.push_str(tag);
    path_buf.push_str("[0]");
    walk(
        root,
        &mut path_buf,
        Inherited::default(),
        &mut counters,
        &mut plan,
    );
    plan
}

/// Issue 389 — pre-process gradient `<stop>` declarations so a non-sRGB
/// `stop-color` (`device-cmyk()` / `cmyk()` / `color()` /
/// `spot-color()`) does NOT collapse the whole gradient to black.
///
/// usvg parses `stop-color` through svgtypes, which knows none of the
/// non-sRGB colour functions; an unparseable `stop-color` degrades to
/// the SVG-initial value **black** (`#000000`). A two-stop brand fade
/// `device-cmyk(...) → white` therefore renders as `black → white`
/// (or, when both stops are CMYK, flat black) — strictly worse than a
/// correctly-shaped sRGB approximation of the declared colour.
///
/// This function rewrites the raw SVG **text** BEFORE it reaches usvg:
/// every gradient `<stop>` whose effective `stop-color` parses as a
/// non-sRGB [`Color`] is rewritten in-place to the `#rrggbb`
/// approximation produced by [`Color::to_rgb_fallback`] — the same
/// naive `(1−c)(1−k)` preview math the engine already uses for
/// non-gradient CMYK paints (`convert.rs`). usvg then builds a real
/// colour ramp whose shape + endpoints match the author's intent.
///
/// Returns:
/// * `Some(rewritten_bytes)` when at least one stop was approximated —
///   the caller hands these bytes (NOT the originals) to usvg.
/// * `None` when no gradient stop declared a non-sRGB colour. In that
///   case the caller keeps the original bytes, so a pure-sRGB gradient
///   takes the **exact same path** as the pre-389 engine (byte-
///   identity / wasm_parity invariant).
///
/// ## Scope (DEVIATION — full recovery deferred)
///
/// This is the spec's "minimum bar": it stops the black collapse with
/// an sRGB approximation. It does NOT perform full DeviceCMYK /
/// Separation **shading-dictionary** recovery (rewriting the emitted
/// `/ColorSpace` to `/DeviceCMYK` and the Type-2/3 function `C0`/`C1`
/// arrays to 4-component CMYK). That post-process matches gradient
/// shadings by stop colour across multiple indirect objects and is a
/// follow-up; the approximation already satisfies the acceptance
/// criterion that "no reachable path renders a declared brand gradient
/// as black". Spot stops are approximated to their declared / resolved
/// sRGB fallback here (a single-spot Separation shading is the deferred
/// full-recovery case).
///
/// Pure function of `bytes`. The rewrite is a set of disjoint
/// value-range substitutions applied in descending offset order, so
/// the byte arithmetic is deterministic + identical across native +
/// WASM.
#[must_use]
pub fn approximate_gradient_stops(bytes: &[u8]) -> Option<Vec<u8>> {
    let text = std::str::from_utf8(bytes).ok()?;
    let doc = roxmltree::Document::parse(text).ok()?;

    // Collect `(value_range, replacement)` edits. `value_range` is the
    // byte range in `text` to overwrite; `replacement` is the
    // `#rrggbb` (or trimmed `stop-color:#rrggbb` declaration) string.
    let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();

    for node in doc.descendants().filter(roxmltree::Node::is_element) {
        if node.tag_name().name() != "stop" {
            continue;
        }
        // Effective stop-color: inline `style="stop-color:…"` wins over
        // the `stop-color` presentation attribute (SVG 2 §6.4 — same
        // precedence as the fill/stroke `prop` resolver above).
        if let Some(style_attr) = own_attribute(node, "style") {
            if let Some(replacement) = rewrite_style_stop_color(style_attr.value()) {
                edits.push((style_attr.range_value(), replacement));
                continue;
            }
        }
        if let Some(color_attr) = own_attribute(node, "stop-color") {
            if let Some(hex) = approximate_non_srgb(color_attr.value()) {
                edits.push((color_attr.range_value(), hex));
            }
        }
    }

    if edits.is_empty() {
        return None;
    }

    // Apply edits in descending start order so earlier offsets stay
    // valid while we splice. roxmltree yields attributes in document
    // order; sorting by start handles both `style` and `stop-color`
    // edits uniformly.
    edits.sort_by_key(|e| std::cmp::Reverse(e.0.start));
    let mut out = bytes.to_vec();
    for (range, replacement) in edits {
        out.splice(range, escape_attribute(&replacement).into_bytes());
    }
    Some(out)
}

/// `value`, which the parser has unescaped, as the text of an attribute in
/// either kind of quotes. Written back as it is, a quote or an entity in it
/// would end the attribute or begin an element.
fn escape_attribute(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&apos;"),
            c => escaped.push(c),
        }
    }
    escaped
}

/// Parse one `stop-color` value string; if it is a non-sRGB colour
/// function, return its `#rrggbb` sRGB approximation. Plain sRGB
/// values (hex / named / `rgb()` / `currentColor` / `none` / `inherit`)
/// return `None` so the original text is left untouched.
fn approximate_non_srgb(value: &str) -> Option<String> {
    let trimmed = value.trim();
    let lower = trimmed.to_ascii_lowercase();
    let is_candidate = lower.starts_with("device-cmyk(")
        || lower.starts_with("cmyk(")
        || lower.starts_with("color(")
        || lower.starts_with("spot-color(");
    if !is_candidate {
        return None;
    }
    let color = otisk_style::css::parse::parse_color_string(trimmed)?;
    // Only rewrite genuinely non-sRGB variants. A `color(srgb …)` that
    // the parser collapses to a plain `Color::Rgb` is left alone —
    // usvg can render it (and rewriting would be a needless byte
    // divergence).
    if !matches!(
        color,
        Color::Cmyk { .. } | Color::Spot { .. } | Color::Named { .. }
    ) {
        return None;
    }
    let rgb = color.to_rgb_fallback();
    Some(format!("#{:02x}{:02x}{:02x}", rgb.r, rgb.g, rgb.b))
}

/// Rewrite a `style="…"` attribute value's `stop-color` declaration to
/// its sRGB approximation, preserving the rest of the declaration
/// string. Returns the FULL replacement style string when a non-sRGB
/// `stop-color` was found, or `None` otherwise.
///
/// CSS functional notation (`device-cmyk(0 1 1 0)`) contains spaces but
/// no `;`, so splitting on `;` keeps each declaration intact; within a
/// declaration only the first `:` separates name from value.
fn rewrite_style_stop_color(style: &str) -> Option<String> {
    let mut found = false;
    let mut out = String::with_capacity(style.len());
    for (i, decl) in style.split(';').enumerate() {
        if i > 0 {
            out.push(';');
        }
        let Some((name, val)) = decl.split_once(':') else {
            out.push_str(decl);
            continue;
        };
        if name.trim().eq_ignore_ascii_case("stop-color") {
            if let Some(hex) = approximate_non_srgb(val) {
                out.push_str(name);
                out.push(':');
                // Preserve any leading whitespace the author wrote so
                // the rewrite is a minimal in-value substitution.
                let ws_len = val.len() - val.trim_start().len();
                out.push_str(&val[..ws_len]);
                out.push_str(&hex);
                found = true;
                continue;
            }
        }
        out.push_str(decl);
    }
    found.then_some(out)
}

// =====================================================================
// Issue 432 — full DeviceCMYK / Separation shading-dictionary recovery.
//
// Issue 389 (`approximate_gradient_stops` above) stops the black
// collapse by substituting an sRGB approximation of each non-sRGB
// gradient stop into the SVG text BEFORE usvg sees it. svg2pdf then
// emits a correctly-shaped — but sRGB ICCBased — shading. This section
// is the POST-process half: it carries the ORIGINAL declared CMYK / spot
// stop colours out of the pre-process (`analyze_gradients`), then
// locates the svg2pdf-emitted shading objects in the renumbered chunk
// bytes and rewrites them to true ink:
//
//   * device-cmyk() gradients → `/DeviceCMYK` colour space + 4-component
//     `C0`/`C1` arrays on every Type-2 sub-function;
//   * single-spot two-stop gradients → a `/Separation` colour space over
//     the spot ink with a single-ink tint transfer function (built by
//     the caller via the `otisk-color` Separation machinery — see
//     `GradientSpotResolver`).
//
// Issue 452 — "true ink" is only true where the document's OutputIntent
// backs it. Under a non-CMYK intent the first bullet lands in
// `/DeviceRGB` instead (see `GradientCmykTarget`) and the second's
// alternate space follows suit inside the resolver; a `/DeviceCMYK`
// shading under an sRGB DestOutputProfile is an unbacked usage that ISO
// 15930-7 §6.2.4 and ISO 19005-2 §6.2.4.3 t3 both reject.
//
// Match key: the deterministic sRGB approximation 389 wrote, which is
// exactly what svg2pdf serialises into the shading function's `C0`/`C1`
// arrays (`r/255 g/255 b/255` per `Color::to_rgb_fallback`). The walk
// reconstructs each gradient's padded stop sequence and pairs it against
// the shading's ordered sub-function endpoints.
// =====================================================================

/// One gradient stop carried out of the Issue 389 pre-process: the
/// deterministic sRGB approximation 389 substituted (the post-process
/// match key) plus the author's ORIGINAL declared [`Color`] (the
/// rewrite target — `Cmyk` / `Spot` / plain `Rgb`).
#[derive(Clone, Debug, PartialEq)]
pub struct GradientStop {
    /// The `#rrggbb` sRGB approximation 389 wrote, expressed as the
    /// `(r/255, g/255, b/255)` triple svg2pdf serialises verbatim into
    /// the shading function's `C0`/`C1` array. This is the match key.
    pub srgb: [f32; 3],
    /// The author's declared stop colour. `Cmyk` → DeviceCMYK rewrite;
    /// `Spot` → single-spot Separation rewrite; anything else (plain
    /// sRGB) leaves this stop on its approximation.
    pub color: Color,
}

/// One recovered gradient: its stops in document order (NOT yet padded
/// — the matcher pads to mirror svg2pdf's `pad_stops`). Constructed by
/// [`analyze_gradients`].
#[derive(Clone, Debug, PartialEq)]
pub struct GradientRecovery {
    /// Stops in `<stop>` document order. `offset` is carried so the
    /// matcher can pad endpoints exactly like svg2pdf does.
    pub stops: Vec<(f32, GradientStop)>,
}

impl GradientRecovery {
    /// True when EVERY stop declared a `device-cmyk()` colour — the
    /// shape that recovers to a `/DeviceCMYK` shading. A gradient mixing
    /// CMYK and plain-sRGB stops is NOT this shape (the sRGB stops have
    /// no 4-component identity) and stays on the 389 approximation.
    #[must_use]
    pub fn all_cmyk(&self) -> bool {
        !self.stops.is_empty()
            && self
                .stops
                .iter()
                .all(|(_, s)| matches!(s.color, Color::Cmyk { .. }))
    }

    /// True when this is the single-spot two-stop brand-fade shape: at
    /// least one `Spot` stop, every `Spot` stop references the SAME ink,
    /// and no `Cmyk` stop. The other stop is typically white / a plain
    /// sRGB tone (tint 0). Multi-spot (two different inks) returns
    /// `false` — that is OUT OF SCOPE and stays on the approximation.
    #[must_use]
    pub fn single_spot(&self) -> Option<&str> {
        let mut ink: Option<&str> = None;
        let mut saw_spot = false;
        for (_, s) in &self.stops {
            match &s.color {
                Color::Spot { name, .. } => {
                    saw_spot = true;
                    match ink {
                        None => ink = Some(name.as_str()),
                        Some(existing) if existing == name => {}
                        // Different spot ink → multi-spot → out of scope.
                        Some(_) => return None,
                    }
                }
                // A CMYK stop mixed with a spot is not the single-spot
                // shape this case handles.
                Color::Cmyk { .. } => return None,
                _ => {}
            }
        }
        if saw_spot {
            ink
        } else {
            None
        }
    }

    /// True when this gradient carries a non-sRGB stop the post-process
    /// CANNOT recover — i.e. an OUT-OF-SCOPE shape (a multi-spot
    /// gradient: ≥2 distinct spot inks, or a spot ink mixed with a CMYK
    /// stop). Such gradients stay on the Issue 389 sRGB approximation
    /// and must keep `W0022 SvgCmykColorDropped` firing for the dropped
    /// ink identity. An all-CMYK gradient and a single-spot gradient are
    /// both fully recoverable → NOT out of scope.
    #[must_use]
    pub fn is_out_of_scope(&self) -> bool {
        let has_spot = self
            .stops
            .iter()
            .any(|(_, s)| matches!(s.color, Color::Spot { .. }));
        if !has_spot {
            // No spot → either all-CMYK (recoverable) or a CMYK/sRGB mix
            // (the CMYK stops have no shared identity, but there is no
            // dropped spot ink to diagnose — it stays approximated
            // silently, same as the 389 behaviour for mixed gradients).
            return false;
        }
        // Has a spot stop: recoverable only as the single-spot shape.
        self.single_spot().is_none()
    }
}

/// Walk `bytes` as XML and capture, per gradient, the ordered stop
/// list with both the 389 sRGB approximation (the match key) and the
/// author's declared [`Color`] (the rewrite target).
///
/// Only gradients carrying at least one non-sRGB (`device-cmyk()` /
/// `cmyk()` / `color()` / `spot-color()`) stop are returned — a
/// pure-sRGB gradient produces nothing, so the post-process pass
/// short-circuits and the emitted shading stays byte-identical (the
/// byte-identity invariant, mirrored from `approximate_gradient_stops`'s
/// `None` short-circuit).
///
/// Pure function of `bytes`; deterministic document-order traversal.
#[must_use]
pub fn analyze_gradients(bytes: &[u8]) -> Vec<GradientRecovery> {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Vec::new();
    };
    let Ok(doc) = roxmltree::Document::parse(text) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for grad in doc.descendants().filter(|n| {
        n.is_element() && matches!(n.tag_name().name(), "linearGradient" | "radialGradient")
    }) {
        let mut stops: Vec<(f32, GradientStop)> = Vec::new();
        let mut saw_non_srgb = false;
        for stop in grad
            .children()
            .filter(|n| n.is_element() && n.tag_name().name() == "stop")
        {
            // Effective stop-color: inline `style` wins over the
            // presentation attribute (same precedence as the 389
            // pre-process).
            let value = own_attribute(stop, "style")
                .and_then(|a| style_stop_color_value(a.value()))
                .or_else(|| own_attribute(stop, "stop-color").map(|a| a.value().to_owned()));
            let Some(value) = value else {
                // No stop-color → SVG-initial black; carry it as a
                // plain sRGB black stop so the padded sequence + index
                // alignment stays correct.
                stops.push((
                    stop_offset(stop),
                    GradientStop {
                        srgb: [0.0, 0.0, 0.0],
                        color: Color::Rgb(Rgb::new(0, 0, 0)),
                    },
                ));
                continue;
            };
            let trimmed = value.trim();
            let declared = parse_stop_color(trimmed);
            if matches!(
                declared,
                Color::Cmyk { .. } | Color::Spot { .. } | Color::Named { .. }
            ) {
                saw_non_srgb = true;
            }
            let rgb = declared.to_rgb_fallback();
            stops.push((
                stop_offset(stop),
                GradientStop {
                    srgb: [
                        f32::from(rgb.r) / 255.0,
                        f32::from(rgb.g) / 255.0,
                        f32::from(rgb.b) / 255.0,
                    ],
                    color: declared,
                },
            ));
        }
        if saw_non_srgb && stops.len() >= 2 {
            out.push(GradientRecovery { stops });
        }
    }
    out
}

/// Parse one `<stop>`'s `offset` attribute (`0`, `0.5`, `50%`),
/// defaulting to `0.0`. Used to mirror svg2pdf's endpoint padding.
fn stop_offset(stop: roxmltree::Node) -> f32 {
    let raw = own_attribute(stop, "offset").map_or("0", |a| a.value().trim());
    let parsed = if let Some(pct) = raw.strip_suffix('%') {
        pct.trim().parse::<f32>().ok().map(|v| v / 100.0)
    } else {
        raw.parse::<f32>().ok()
    };
    parsed.unwrap_or(0.0).clamp(0.0, 1.0)
}

/// Extract the `stop-color` value from a `style="…"` attribute, or
/// `None` when the style carries no `stop-color` declaration.
fn style_stop_color_value(style: &str) -> Option<String> {
    let mut found = None;
    for decl in style.split(';') {
        if let Some((name, val)) = decl.split_once(':') {
            if name.trim().eq_ignore_ascii_case("stop-color") {
                found = Some(val.trim().to_owned());
            }
        }
    }
    found
}

/// Parse a stop-color string into a [`Color`], falling back to plain
/// sRGB black for anything the engine's CSS colour parser rejects (the
/// same degradation usvg applies).
fn parse_stop_color(value: &str) -> Color {
    otisk_style::css::parse::parse_color_string(value).unwrap_or(Color::Rgb(Rgb::new(0, 0, 0)))
}

/// Pad a stop sequence to span `[0, 1]` exactly the way svg2pdf's
/// `pad_stops` does: if the first stop's offset isn't 0 a copy is
/// prepended at offset 0; if the last isn't 1 a copy is appended at
/// offset 1. The padded colour list is what the shading's sub-function
/// `C0`/`C1` endpoints walk through.
fn pad_stop_colors(stops: &[(f32, GradientStop)]) -> Vec<GradientStop> {
    let mut out: Vec<GradientStop> = stops.iter().map(|(_, s)| s.clone()).collect();
    if let Some((first_off, first)) = stops.first() {
        if (*first_off - 0.0).abs() > f32::EPSILON {
            out.insert(0, first.clone());
        }
    }
    if let Some((last_off, last)) = stops.last() {
        if (*last_off - 1.0).abs() > f32::EPSILON {
            out.push(last.clone());
        }
    }
    out
}

/// Resolver the caller (which owns the `otisk-color` spot registry)
/// implements so the gradient post-process can build a `/Separation`
/// shading without `otisk-svg` depending on `otisk-color`.
///
/// `otisk-svg` does not link `otisk-color`; the spot registry lives in
/// `otisk-color`. This trait is the seam: [`rewrite_gradient_shadings`]
/// calls it to turn a spot name + use-site tint into the bytes of a
/// `/Separation` colour-space array (the same array
/// `otisk-color::spot` builds for solid spot fills) plus the tint to
/// emit at each stop endpoint.
pub trait GradientSpotResolver {
    /// Resolve `name` to `(separation_array_bytes, default_tint)`, or
    /// `None` when the ink is unregistered (the gradient then stays on
    /// the 389 approximation). `separation_array_bytes` is the full
    /// `[/Separation /<ink> /Device{CMYK,RGB} <tint-fn>]` array.
    ///
    /// Issue 452 — the *alternate* space inside those bytes follows the
    /// document's `OutputIntent`, which only the caller knows; the
    /// resolver is where that decision is already made, so this trait
    /// needs no extra parameter. Either way the array's tint transform
    /// has a **single-component** input, so the shading's `/Range` and
    /// endpoint arity below are unaffected by the choice.
    fn resolve(&self, name: &str) -> Option<(Vec<u8>, f32)>;
}

/// Issue 452 — which device colour space a recovered `device-cmyk()`
/// gradient shading is serialised in, decided by the document's
/// `OutputIntent`.
///
/// A shading whose `/ColorSpace` is `/DeviceCMYK` is a DeviceCMYK usage
/// under ISO 15930-7 §6.2.4 / ISO 19005-2 §6.2.4.3 testNumber 3 — it is
/// exactly the finding veraPDF reported against the `svg_gradient_cmyk`
/// fixture at `…/shading[0]/colorSpace[0]`. Under a non-CMYK
/// OutputIntent nothing backs those four plates, so the recovery must
/// land in the space the intent does back.
///
/// `otisk-svg` does not link `otisk-color` (see [`GradientSpotResolver`]
/// for the same layering constraint), so the CMYK→RGB inversion is
/// supplied by the caller as a plain function pointer — in practice
/// `otisk_color::naive_cmyk_to_rgb_pdf`, the one shared owner of that
/// arithmetic (Issue 451). This crate never writes an inversion of its
/// own.
#[derive(Clone, Copy, Debug)]
pub enum GradientCmykTarget {
    /// CMYK OutputIntent — `/DeviceCMYK` with 4-component endpoints.
    /// Byte-for-byte the pre-Issue-452 behaviour.
    DeviceCmyk,
    /// Non-CMYK OutputIntent — `/DeviceRGB` with 3-component endpoints,
    /// each declared quadruple passed through the supplied inversion.
    DeviceRgb(fn(f32, f32, f32, f32) -> (f32, f32, f32)),
}

/// Issue 432 — locate every svg2pdf-emitted gradient shading in
/// `chunk_bytes` and rewrite the ones whose function `C0`/`C1` arrays
/// match a recovered gradient's padded sRGB stop sequence.
///
/// * `gradients` — the declared gradients from [`analyze_gradients`].
/// * `spot` — optional resolver for the single-spot Separation case.
/// * `cmyk_target` — Issue 452: the device space an all-`device-cmyk()`
///   gradient recovers into, per the document's `OutputIntent`. The
///   single-spot arm is unaffected (its colour space comes from `spot`,
///   which already resolved the intent).
///
/// Returns the number of shadings rewritten. A return of 0 means no
/// shading matched (every gradient stayed on its 389 approximation),
/// in which case `chunk_bytes` is left byte-identical.
///
/// The rewrite is a set of disjoint byte splices applied in ascending
/// offset order, so it is deterministic + identical native ↔ WASM.
#[must_use]
pub fn rewrite_gradient_shadings(
    chunk_bytes: &mut Vec<u8>,
    gradients: &[GradientRecovery],
    spot: Option<&dyn GradientSpotResolver>,
    cmyk_target: GradientCmykTarget,
) -> usize {
    if gradients.is_empty() {
        return 0;
    }
    let shadings = locate_shadings(chunk_bytes);
    if shadings.is_empty() {
        return 0;
    }

    // Each rewrite is `(start, end, replacement)` over the ORIGINAL
    // chunk byte offsets. We collect all of them, then apply ascending.
    let mut splices: Vec<(usize, usize, Vec<u8>)> = Vec::new();
    // Track which gradients have already claimed a shading so two
    // shadings with identical colours don't both consume the same
    // gradient (degenerate, but keeps the pairing one-to-one).
    let mut claimed = vec![false; gradients.len()];
    let mut applied = 0usize;

    for sh in &shadings {
        // Reconstruct this shading's ordered colour endpoints from its
        // function objects.
        let endpoints = shading_endpoints(chunk_bytes, sh);
        if endpoints.is_empty() {
            continue;
        }
        // Find a not-yet-claimed gradient whose padded sRGB stop
        // sequence equals these endpoints.
        let Some(gi) = gradients.iter().enumerate().position(|(gi, g)| {
            !claimed[gi] && padded_srgb_matches(&pad_stop_colors(&g.stops), &endpoints)
        }) else {
            continue;
        };
        let grad = &gradients[gi];
        let padded = pad_stop_colors(&grad.stops);

        if grad.all_cmyk() {
            if let Some(splice_set) = build_cmyk_rewrite(chunk_bytes, sh, &padded, cmyk_target) {
                splices.extend(splice_set);
                claimed[gi] = true;
                applied += 1;
            }
        } else if let (Some(ink), Some(resolver)) = (grad.single_spot(), spot) {
            if let Some((sep_array, default_tint)) = resolver.resolve(ink) {
                if let Some(splice_set) =
                    build_spot_rewrite(chunk_bytes, sh, &padded, &sep_array, default_tint)
                {
                    splices.extend(splice_set);
                    claimed[gi] = true;
                    applied += 1;
                }
            }
        }
    }

    if splices.is_empty() {
        return 0;
    }
    splices.sort_by_key(|s| s.0);
    let mut out = Vec::with_capacity(chunk_bytes.len() + 64);
    let mut cursor = 0usize;
    for (start, end, replacement) in splices {
        if start < cursor {
            // Overlapping splices would corrupt the output — bail by
            // returning the un-spliced count (defensive; the offset
            // sets we build are disjoint by construction).
            return applied;
        }
        out.extend_from_slice(&chunk_bytes[cursor..start]);
        out.extend_from_slice(&replacement);
        cursor = end;
    }
    out.extend_from_slice(&chunk_bytes[cursor..]);
    *chunk_bytes = out;
    applied
}

/// One located gradient shading dict + the function objects it (and its
/// stitching sub-functions) reference.
#[derive(Debug)]
struct ShadingLoc {
    /// Byte range of the `/ColorSpace [...]` value (the `[...]` array,
    /// or a bare name token) inside the shading dict — replaced with
    /// `/DeviceCMYK` or `/CS_<spot>`.
    colorspace_range: std::ops::Range<usize>,
    /// Byte ranges of each Type-2 (exponential) sub-function's dict,
    /// in `/Function` reference order. For a two-stop gradient this is
    /// the single top-level exponential function; for 3+ stops these
    /// are the stitching function's sub-functions.
    exp_functions: Vec<ExpFuncLoc>,
    /// For a 3+-stop gradient, the byte range of the Type-3 stitching
    /// function's own `/Range` array (`None` for a single top-level
    /// Type-2 function). The stitching function's `/Range` describes
    /// the composite output and must widen from 3- to 4-component for
    /// the DeviceCMYK rewrite (and narrow to 1-component for Separation).
    stitch_range_range: Option<std::ops::Range<usize>>,
}

/// One Type-2 exponential function object: the byte ranges of its
/// `/Range`, `/C0`, and `/C1` array values.
#[derive(Debug)]
struct ExpFuncLoc {
    range_range: std::ops::Range<usize>,
    c0_range: std::ops::Range<usize>,
    c1_range: std::ops::Range<usize>,
    /// The parsed `C0` / `C1` colour endpoints (3-component sRGB).
    c0: Vec<f32>,
    c1: Vec<f32>,
}

/// Locate every `/ShadingType 2|3` shading dict in the chunk and the
/// Type-2 sub-functions it references. Resolves indirect `/Function`
/// references (Type-2 directly, or a Type-3 stitching function's
/// `/Functions [a 0 R b 0 R …]` list) to the concrete exponential
/// function objects.
fn locate_shadings(chunk: &[u8]) -> Vec<ShadingLoc> {
    let objects = index_objects(chunk);
    let mut out = Vec::new();
    for (_, body) in &objects {
        let body_slice = &chunk[body.clone()];
        if find_subslice(body_slice, b"/ShadingType").is_none() {
            continue;
        }
        // Only axial / radial function-based shadings carry a
        // `/ColorSpace [/ICCBased …]` + `/Function`. Mesh shadings
        // (Type 4-7) are out of scope and svg2pdf doesn't emit them
        // for linear/radial gradients.
        let Some(cs_range) = colorspace_value_range(chunk, body.clone()) else {
            continue;
        };
        // Resolve `/Function N 0 R`.
        let Some(fn_ref) = dict_ref_value(body_slice, b"/Function") else {
            continue;
        };
        let mut exp_functions = Vec::new();
        let mut stitch_range_range = None;
        if let Some(fn_body) = objects
            .iter()
            .find(|(id, _)| *id == fn_ref)
            .map(|(_, r)| r.clone())
        {
            let fn_slice = &chunk[fn_body.clone()];
            let ftype = dict_int_value(fn_slice, b"/FunctionType");
            match ftype {
                Some(2) => {
                    if let Some(loc) = parse_exp_function(chunk, fn_body.clone()) {
                        exp_functions.push(loc);
                    }
                }
                Some(3) => {
                    // Stitching function: capture its own `/Range` (the
                    // composite output range) + gather sub-function refs.
                    stitch_range_range = array_value_range(chunk, fn_body.clone(), b"/Range");
                    for sub_ref in dict_ref_array(fn_slice, b"/Functions") {
                        if let Some(sub_body) = objects
                            .iter()
                            .find(|(id, _)| *id == sub_ref)
                            .map(|(_, r)| r.clone())
                        {
                            if let Some(loc) = parse_exp_function(chunk, sub_body) {
                                exp_functions.push(loc);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if !exp_functions.is_empty() {
            out.push(ShadingLoc {
                colorspace_range: cs_range,
                exp_functions,
                stitch_range_range,
            });
        }
    }
    out
}

/// The ordered colour endpoints a shading's function visits: `C0` of
/// the first sub-function, then `C1` of each sub-function. For a single
/// exponential function that's `[C0, C1]`; for a stitching chain it's
/// `[C0_0, C1_0(=C0_1), C1_1, …]` — i.e. the padded stop sequence.
fn shading_endpoints(_chunk: &[u8], sh: &ShadingLoc) -> Vec<Vec<f32>> {
    let mut out = Vec::new();
    if let Some(first) = sh.exp_functions.first() {
        out.push(first.c0.clone());
    }
    for f in &sh.exp_functions {
        out.push(f.c1.clone());
    }
    out
}

/// True when the padded stop sequence's sRGB approximations equal the
/// shading's endpoint colour arrays (3-component, within a tight
/// tolerance — both sides derive from `r/255` rationals).
fn padded_srgb_matches(padded: &[GradientStop], endpoints: &[Vec<f32>]) -> bool {
    if padded.len() != endpoints.len() {
        return false;
    }
    padded.iter().zip(endpoints).all(|(stop, ep)| {
        ep.len() == 3
            && (ep[0] - stop.srgb[0]).abs() < 1e-4
            && (ep[1] - stop.srgb[1]).abs() < 1e-4
            && (ep[2] - stop.srgb[2]).abs() < 1e-4
    })
}

/// Build the rewrite splice set for one matched all-`device-cmyk()`
/// shading.
///
/// Under [`GradientCmykTarget::DeviceCmyk`]: `/ColorSpace` →
/// `/DeviceCMYK`, each sub-function's `/Range` → 4-component, `/C0`/
/// `/C1` → the declared CMYK quadruples.
///
/// Under [`GradientCmykTarget::DeviceRgb`] (Issue 452): `/ColorSpace` →
/// `/DeviceRGB`, `/Range` stays 3-component and `/C0`/`/C1` become the
/// declared quadruples through the caller's inversion. Note that the
/// arity of the splice *set* is the same in both arms — same ranges,
/// same count, same ascending-disjoint property — so the determinism
/// contract on [`rewrite_gradient_shadings`] holds identically.
///
/// Returns `None` if any stop is not CMYK (shouldn't happen — caller
/// gates on `all_cmyk`).
fn build_cmyk_rewrite(
    _chunk: &[u8],
    sh: &ShadingLoc,
    padded: &[GradientStop],
    target: GradientCmykTarget,
) -> Option<Vec<(usize, usize, Vec<u8>)>> {
    let (cs_name, range_array): (&[u8], &[u8]) = match target {
        GradientCmykTarget::DeviceCmyk => (b"/DeviceCMYK", b"[0 1 0 1 0 1 0 1]"),
        GradientCmykTarget::DeviceRgb(_) => (b"/DeviceRGB", b"[0 1 0 1 0 1]"),
    };
    let endpoint = |color: &Color| -> Option<Vec<u8>> {
        match target {
            GradientCmykTarget::DeviceCmyk => cmyk_array(color),
            GradientCmykTarget::DeviceRgb(convert) => rgb_array(color, convert),
        }
    };
    let mut splices = Vec::new();
    splices.push((
        sh.colorspace_range.start,
        sh.colorspace_range.end,
        cs_name.to_vec(),
    ));
    // Re-state the Type-3 stitching function's composite `/Range` so it
    // matches the output arity (widened to 4 for DeviceCMYK; left at 3
    // for DeviceRGB, where the splice is a self-assignment in practice
    // but keeps the two arms structurally identical).
    if let Some(r) = &sh.stitch_range_range {
        splices.push((r.start, r.end, range_array.to_vec()));
    }
    // Each exponential function i spans padded[i] → padded[i+1].
    for (i, f) in sh.exp_functions.iter().enumerate() {
        let c0 = endpoint(&padded.get(i)?.color)?;
        let c1 = endpoint(&padded.get(i + 1)?.color)?;
        splices.push((f.range_range.start, f.range_range.end, range_array.to_vec()));
        splices.push((f.c0_range.start, f.c0_range.end, c0));
        splices.push((f.c1_range.start, f.c1_range.end, c1));
    }
    Some(splices)
}

/// Build the single-spot Separation rewrite splice set: `/ColorSpace`
/// → the resolver-supplied `[/Separation …]` array, and each
/// sub-function's `C0`/`C1` → single-component tint values (`0` for the
/// non-spot endpoint, the spot's effective tint for the spot endpoint).
/// `/Range` becomes 1-component (`[0 1]`).
fn build_spot_rewrite(
    _chunk: &[u8],
    sh: &ShadingLoc,
    padded: &[GradientStop],
    sep_array: &[u8],
    default_tint: f32,
) -> Option<Vec<(usize, usize, Vec<u8>)>> {
    let mut splices = Vec::new();
    splices.push((
        sh.colorspace_range.start,
        sh.colorspace_range.end,
        sep_array.to_vec(),
    ));
    // Narrow the Type-3 stitching function's composite `/Range` to the
    // single-component Separation tint output.
    if let Some(r) = &sh.stitch_range_range {
        splices.push((r.start, r.end, b"[0 1]".to_vec()));
    }
    let tint_of = |stop: &GradientStop| -> Vec<u8> {
        match &stop.color {
            Color::Spot { tint, .. } => {
                let t = tint.unwrap_or(default_tint).clamp(0.0, 1.0);
                format_tint(t)
            }
            // Non-spot endpoint (white / sRGB tone) → tint 0 (no ink).
            _ => b"[0]".to_vec(),
        }
    };
    for (i, f) in sh.exp_functions.iter().enumerate() {
        splices.push((f.range_range.start, f.range_range.end, b"[0 1]".to_vec()));
        splices.push((f.c0_range.start, f.c0_range.end, tint_of(padded.get(i)?)));
        splices.push((
            f.c1_range.start,
            f.c1_range.end,
            tint_of(padded.get(i + 1)?),
        ));
    }
    Some(splices)
}

/// Format a CMYK colour as a 4-component PDF array `[c m y k]`,
/// rounded to three decimals for byte-stable output (mirrors the
/// solid-paint `format_cmyk_op` rounding in `otisk-pdf`). Returns
/// `None` for non-CMYK colours.
fn cmyk_array(color: &Color) -> Option<Vec<u8>> {
    let (c, m, y, k, _mode) = cmyk_components(color)?;
    let r = |v: f32| (v.clamp(0.0, 1.0) * 1000.0).round() / 1000.0;
    Some(format!("[{} {} {} {}]", r(c), r(m), r(y), r(k)).into_bytes())
}

/// Issue 452 — format a CMYK colour as a 3-component PDF array
/// `[r g b]` for the `/DeviceRGB` shading arm, using the caller-supplied
/// inversion (`otisk_color::naive_cmyk_to_rgb_pdf`, which already
/// quantises to the emit tier's 0.001 grid — this function adds no
/// arithmetic of its own, per Issue 451's "one shared owner of the
/// inversion" rule). Returns `None` for non-CMYK colours.
fn rgb_array(color: &Color, convert: fn(f32, f32, f32, f32) -> (f32, f32, f32)) -> Option<Vec<u8>> {
    let (c, m, y, k, _mode) = cmyk_components(color)?;
    let (r, g, b) = convert(c, m, y, k);
    Some(format!("[{r} {g} {b}]").into_bytes())
}

/// Format a single-component tint array `[t]`, rounded to three
/// decimals for byte stability.
fn format_tint(t: f32) -> Vec<u8> {
    let rounded = (t.clamp(0.0, 1.0) * 1000.0).round() / 1000.0;
    format!("[{rounded}]").into_bytes()
}

/// Search for the first occurrence of `needle` in `haystack`.
fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Index every `<id> 0 obj … endobj` block in `chunk`, returning
/// `(id, body_range)` where `body_range` spans the dict/stream content
/// between the `obj` header and the `endobj` footer.
fn index_objects(chunk: &[u8]) -> Vec<(i32, std::ops::Range<usize>)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < chunk.len() {
        let Some(rel) = find_subslice(&chunk[i..], b" 0 obj") else {
            break;
        };
        let abs = i + rel;
        let mut id_start = abs;
        while id_start > 0 && chunk[id_start - 1].is_ascii_digit() {
            id_start -= 1;
        }
        if id_start == abs {
            i = abs + b" 0 obj".len();
            continue;
        }
        let id: i32 = std::str::from_utf8(&chunk[id_start..abs])
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let body_start = abs + b" 0 obj".len();
        let Some(end_rel) = find_subslice(&chunk[body_start..], b"endobj") else {
            break;
        };
        let body_end = body_start + end_rel;
        if id > 0 {
            out.push((id, body_start..body_end));
        }
        i = body_end + b"endobj".len();
    }
    out
}

/// Find the `/ColorSpace` value range inside a shading dict body. The
/// value is either an inline array (`[/ICCBased N 0 R]`) or a bare
/// name; we return the range covering the whole value token so it can
/// be replaced wholesale.
fn colorspace_value_range(
    chunk: &[u8],
    body: std::ops::Range<usize>,
) -> Option<std::ops::Range<usize>> {
    let body_slice = &chunk[body.clone()];
    let rel = find_subslice(body_slice, b"/ColorSpace")?;
    let mut p = body.start + rel + b"/ColorSpace".len();
    while p < body.end && matches!(chunk[p], b' ' | b'\t' | b'\r' | b'\n') {
        p += 1;
    }
    if p >= body.end {
        return None;
    }
    let start = p;
    if chunk[p] == b'[' {
        // Inline array — find the matching `]`.
        let mut depth = 0i32;
        while p < body.end {
            match chunk[p] {
                b'[' => depth += 1,
                b']' => {
                    depth -= 1;
                    if depth == 0 {
                        return Some(start..p + 1);
                    }
                }
                _ => {}
            }
            p += 1;
        }
        None
    } else if chunk[p] == b'/' {
        // Bare name token — run to the next delimiter / whitespace.
        p += 1;
        while p < body.end
            && !matches!(
                chunk[p],
                b' ' | b'\t' | b'\r' | b'\n' | b'/' | b'[' | b']' | b'<' | b'>'
            )
        {
            p += 1;
        }
        Some(start..p)
    } else {
        None
    }
}

/// Read an indirect reference value `/Key N 0 R` from a dict body.
fn dict_ref_value(body: &[u8], key: &[u8]) -> Option<i32> {
    let rel = find_subslice(body, key)?;
    let mut p = rel + key.len();
    while p < body.len() && matches!(body[p], b' ' | b'\t' | b'\r' | b'\n') {
        p += 1;
    }
    let num_start = p;
    while p < body.len() && body[p].is_ascii_digit() {
        p += 1;
    }
    if p == num_start {
        return None;
    }
    // Expect ` 0 R`.
    let id: i32 = std::str::from_utf8(&body[num_start..p])
        .ok()?
        .parse()
        .ok()?;
    Some(id)
}

/// Read an integer value `/Key N` from a dict body.
fn dict_int_value(body: &[u8], key: &[u8]) -> Option<i32> {
    let rel = find_subslice(body, key)?;
    let mut p = rel + key.len();
    while p < body.len() && matches!(body[p], b' ' | b'\t' | b'\r' | b'\n') {
        p += 1;
    }
    let start = p;
    if p < body.len() && matches!(body[p], b'+' | b'-') {
        p += 1;
    }
    while p < body.len() && body[p].is_ascii_digit() {
        p += 1;
    }
    if p == start {
        return None;
    }
    std::str::from_utf8(&body[start..p]).ok()?.parse().ok()
}

/// Read an array of indirect references `/Key [a 0 R b 0 R …]`.
fn dict_ref_array(body: &[u8], key: &[u8]) -> Vec<i32> {
    let mut out = Vec::new();
    let Some(rel) = find_subslice(body, key) else {
        return out;
    };
    let mut p = rel + key.len();
    while p < body.len() && matches!(body[p], b' ' | b'\t' | b'\r' | b'\n') {
        p += 1;
    }
    if p >= body.len() || body[p] != b'[' {
        return out;
    }
    p += 1;
    while p < body.len() && body[p] != b']' {
        if body[p].is_ascii_digit() {
            let start = p;
            while p < body.len() && body[p].is_ascii_digit() {
                p += 1;
            }
            if let Some(id) = std::str::from_utf8(&body[start..p])
                .ok()
                .and_then(|s| s.parse().ok())
            {
                out.push(id);
            }
            // Skip ` 0 R`.
            while p < body.len() && body[p] != b']' && !body[p].is_ascii_digit() {
                // stop at the next digit (next ref's id) or close
                if body[p] == b'R' {
                    p += 1;
                    break;
                }
                p += 1;
            }
        } else {
            p += 1;
        }
    }
    out
}

/// Parse a Type-2 exponential function object: locate its `/Range`,
/// `/C0`, `/C1` array value ranges (chunk-absolute) and parse the
/// `C0`/`C1` numeric endpoints.
fn parse_exp_function(chunk: &[u8], body: std::ops::Range<usize>) -> Option<ExpFuncLoc> {
    let range_range = array_value_range(chunk, body.clone(), b"/Range")?;
    let c0_range = array_value_range(chunk, body.clone(), b"/C0")?;
    let c1_range = array_value_range(chunk, body.clone(), b"/C1")?;
    let c0 = parse_num_array(&chunk[c0_range.clone()]);
    let c1 = parse_num_array(&chunk[c1_range.clone()]);
    Some(ExpFuncLoc {
        range_range,
        c0_range,
        c1_range,
        c0,
        c1,
    })
}

/// Find the `[ … ]` array value range (chunk-absolute) for `key` in a
/// dict body. Returns the range covering the brackets inclusive.
fn array_value_range(
    chunk: &[u8],
    body: std::ops::Range<usize>,
    key: &[u8],
) -> Option<std::ops::Range<usize>> {
    let body_slice = &chunk[body.clone()];
    let rel = find_subslice(body_slice, key)?;
    let mut p = body.start + rel + key.len();
    while p < body.end && chunk[p] != b'[' {
        // Bail if we hit another key / dict close before the array.
        if matches!(chunk[p], b'/' | b'>') {
            return None;
        }
        p += 1;
    }
    if p >= body.end || chunk[p] != b'[' {
        return None;
    }
    let start = p;
    while p < body.end {
        if chunk[p] == b']' {
            return Some(start..p + 1);
        }
        p += 1;
    }
    None
}

/// Parse a `[a b c …]` numeric array's components.
fn parse_num_array(arr: &[u8]) -> Vec<f32> {
    let inner = arr
        .strip_prefix(b"[")
        .and_then(|s| s.strip_suffix(b"]"))
        .unwrap_or(arr);
    inner
        .split(|&b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
        .filter(|s| !s.is_empty())
        .filter_map(|s| std::str::from_utf8(s).ok().and_then(|t| t.parse().ok()))
        .collect()
}

/// Per-role document-order paint-event counters threaded through the
/// walk. `fill` counts the `scn` operators (3 numeric operands)
/// svg2pdf will emit; `stroke` counts the `SCN` ones.
#[derive(Default)]
struct PaintEventCounters {
    fill: usize,
    stroke: usize,
}

/// Inheritable presentation values resolved so far on the ancestor
/// chain — mirrors usvg's `node.ancestors().find(|n|
/// n.has_attribute(...))` lookup in `resolve_fill` / `resolve_stroke`.
/// Slices borrow the parsed document text.
#[derive(Clone, Copy, Default)]
struct Inherited<'a> {
    fill: Option<&'a str>,
    stroke: Option<&'a str>,
    stroke_width: Option<&'a str>,
    visibility: Option<&'a str>,
}

/// Container subtrees usvg never renders in place: their contents are
/// either invisible (`<defs>`, `<symbol>`, metadata) or rendered into
/// a *different* PDF object than the root Form XObject content stream
/// (clip paths, masks, patterns, gradients, markers, filters). The
/// walk neither counts paint events nor records overrides inside
/// them; non-sRGB declarations inside surface via
/// `unsupported_count` so W0022 stays honest.
const SKIP_SUBTREES: &[&str] = &[
    "defs",
    "clipPath",
    "mask",
    "marker",
    "symbol",
    "pattern",
    "linearGradient",
    "radialGradient",
    "filter",
    "metadata",
    "title",
    "desc",
    "style",
    "script",
    "foreignObject",
];

/// Elements usvg converts to renderable `Path` nodes whose fill /
/// stroke svg2pdf emits as `cs`/`scn` (+ `CS`/`SCN`) pairs.
const SHAPE_TAGS: &[&str] = &[
    "rect", "circle", "ellipse", "line", "polyline", "polygon", "path", "text",
];

/// Recursive walker. On entry, `path_buf` already carries the full
/// path to `node` (including its tag + `[idx]` suffix); the function
/// processes `node` itself (counting paint events / recording
/// overrides when it is a renderable shape), then iterates children
/// appending the child's `/<tag>[idx]` segment per occurrence.
fn walk<'a>(
    node: roxmltree::Node<'a, '_>,
    path_buf: &mut String,
    inherited: Inherited<'a>,
    counters: &mut PaintEventCounters,
    plan: &mut CmykRecoveryPlan,
) {
    if !node.is_element() {
        return;
    }

    // `display: none` removes the element + subtree from the usvg
    // tree entirely — nothing is rendered, nothing is dropped.
    if prop(node, "display").is_some_and(|v| v.eq_ignore_ascii_case("none")) {
        return;
    }

    let tag = node.tag_name().name();

    // Non-rendered containers: skip counting + recovery, surface
    // non-sRGB declarations as unsupported (W0022).
    if SKIP_SUBTREES.contains(&tag) {
        scan_unsupported(node, plan);
        return;
    }

    // Isolated subtrees (opacity < 1 / mask / filter / blend /
    // isolation) — svg2pdf renders these into a nested Form XObject
    // whose content stream the rewriter never visits, so their paint
    // operators must not advance the root-stream ordinals.
    if subtree_is_isolated(node) {
        scan_unsupported(node, plan);
        return;
    }

    // Resolve this element's own paint declarations (inline `style`
    // wins over presentation attributes per SVG 2 §6.4) and merge
    // them over the inherited chain. A literal `inherit` keyword
    // defers to the ancestor value, mirroring usvg's svgtree
    // resolution.
    let own = |name: &str| prop(node, name).filter(|v| !v.eq_ignore_ascii_case("inherit"));
    let effective = Inherited {
        fill: own("fill").or(inherited.fill),
        stroke: own("stroke").or(inherited.stroke),
        stroke_width: own("stroke-width").or(inherited.stroke_width),
        visibility: own("visibility").or(inherited.visibility),
    };

    if SHAPE_TAGS.contains(&tag) {
        consider_shape(node, tag, path_buf, effective, counters, plan);
    }

    // Recurse into children. The DOM path appends `/<tag>[idx]` for
    // each child — `[idx]` counts occurrences of the same tag among
    // the element siblings (XPath-style). The whole `/<tag>[idx]`
    // segment is pushed by the parent and truncated after the child's
    // walk so `walk()` itself only manipulates the path on entry.
    let mut tag_counts: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    for child in node.children() {
        if !child.is_element() {
            continue;
        }
        let child_tag = child.tag_name().name().to_owned();
        let idx = tag_counts.entry(child_tag.clone()).or_insert(0);
        let before = path_buf.len();
        path_buf.push('/');
        path_buf.push_str(&child_tag);
        path_buf.push_str(&format!("[{}]", *idx));
        *idx += 1;
        walk(child, path_buf, effective, counters, plan);
        path_buf.truncate(before);
    }
}

/// Count the paint events one renderable shape contributes and record
/// overrides for non-sRGB fills. Mirrors usvg's `convert_path` +
/// svg2pdf's `fill_path` / `stroke_path` (see
/// [`role_indexed_overrides`] for the contract):
///
/// * usvg resolves the fill from the nearest ancestor attribute and
///   defaults to **black** when nothing declares one; unparseable
///   fill values (which include every `device-cmyk()` / `color()` /
///   `spot-color()` declaration — svgtypes knows none of them) also
///   degrade to black. Both emit an `scn`.
/// * usvg resolves the stroke the same way but with **no default**,
///   and *drops the whole stroke* for unparseable values — no `SCN`
///   is emitted for a non-sRGB stroke, so stroke-side recovery is
///   impossible at this seam (surfaced via `unsupported_count`).
/// * svg2pdf skips the fill of a degenerate (zero-width or
///   zero-height bounds) path and skips the stroke only when both
///   dimensions are zero — [`shape_paint_extent`] mirrors that.
fn consider_shape(
    node: roxmltree::Node,
    tag: &str,
    path: &str,
    effective: Inherited,
    counters: &mut PaintEventCounters,
    plan: &mut CmykRecoveryPlan,
) {
    // usvg drops shapes whose geometry is invalid (zero-size rect,
    // r=0 circle, empty path, …) before svg2pdf sees them.
    let Some(extent) = shape_paint_extent(node, tag) else {
        return;
    };

    // `visibility: hidden | collapse` disables rendering of the shape
    // (usvg keeps the node but svg2pdf returns early) — no operators.
    if effective
        .visibility
        .is_some_and(|v| v.eq_ignore_ascii_case("hidden") || v.eq_ignore_ascii_case("collapse"))
    {
        return;
    }

    let element_id = own_attribute(node, "id").map(|a| a.value().to_owned());

    // --- Fill side. Default is black per SVG when no ancestor
    //     declares a fill (usvg `resolve_fill`).
    if extent.fill_two_dimensional {
        let value = effective.fill.unwrap_or("black");
        match classify_paint(value) {
            PaintClass::NoPaint | PaintClass::UrlRef => {}
            PaintClass::Srgb | PaintClass::CurrentColor | PaintClass::Unparseable => {
                counters.fill += 1;
            }
            PaintClass::NonSrgb(color) => {
                plan.overrides.push(PaintOverride {
                    element_path: path.to_owned(),
                    element_id: element_id.clone(),
                    role: PaintRole::Fill,
                    color,
                    paint_event_ordinal: counters.fill,
                });
                counters.fill += 1;
            }
            PaintClass::MalformedCandidate => {
                // Looked like a CMYK / spot / ICC function but failed
                // to parse — count as unsupported so the pipeline
                // surfaces W0022 with the element path. usvg still
                // emits the black-fallback `scn`, so the ordinal
                // advances.
                plan.unsupported_count += 1;
                counters.fill += 1;
            }
        }
    }

    // --- Stroke side. No default; a non-positive stroke-width
    //     suppresses the stroke entirely (usvg `resolve_valid_length`).
    if extent.stroke_any_extent {
        if let Some(value) = effective.stroke {
            let width_positive = effective
                .stroke_width
                .map_or(1.0, |w| parse_number_prefix(w).unwrap_or(1.0))
                > 0.0;
            if width_positive {
                match classify_paint(value) {
                    PaintClass::NoPaint | PaintClass::UrlRef => {}
                    PaintClass::Srgb | PaintClass::CurrentColor => {
                        counters.stroke += 1;
                    }
                    // usvg: "Failed to parse stroke value … Fallback
                    // to no stroke." — the stroke is dropped, no SCN
                    // is emitted, the ordinal must NOT advance.
                    PaintClass::Unparseable => {}
                    // Non-sRGB strokes are unparseable to usvg too:
                    // the declared colour AND the stroke itself are
                    // dropped. Nothing to rewrite — surface W0022.
                    PaintClass::NonSrgb(_) | PaintClass::MalformedCandidate => {
                        plan.unsupported_count += 1;
                    }
                }
            }
        }
    }
}

/// Surface every non-sRGB `fill` / `stroke` declaration inside a
/// subtree the recovery pass cannot reach (non-rendered containers,
/// isolated groups) as `unsupported_count` so `W0022
/// SvgCmykColorDropped` reports the dropped colour identity.
fn scan_unsupported(node: roxmltree::Node, plan: &mut CmykRecoveryPlan) {
    for n in node.descendants().filter(roxmltree::Node::is_element) {
        for name in ["fill", "stroke"] {
            if let Some(value) = prop(n, name) {
                match classify_paint(value) {
                    PaintClass::NonSrgb(_) | PaintClass::MalformedCandidate => {
                        plan.unsupported_count += 1;
                    }
                    _ => {}
                }
            }
        }
    }
}

/// How svg2pdf will treat one paint value, derived from usvg 0.47's
/// `convert_paint` (`parser/style.rs`) + svgtypes' `Paint` grammar.
enum PaintClass {
    /// `none` — no paint, no operator.
    NoPaint,
    /// `url(#…)` — pattern / gradient. svg2pdf emits a *name*-operand
    /// `scn` the consumer's 3-numeric-operand filter already skips.
    UrlRef,
    /// Parses as a plain sRGB solid (hex / named / `rgb()` / …) —
    /// svg2pdf emits a 3-numeric-operand `scn` / `SCN`.
    Srgb,
    /// `currentColor` — usvg resolves it against the `color` property
    /// and emits a plain solid `scn` / `SCN`.
    CurrentColor,
    /// A well-formed `device-cmyk()` / `cmyk()` / `color()` /
    /// `spot-color()` declaration. svgtypes cannot parse any of these,
    /// so usvg degrades the FILL to the black fallback (the carrier
    /// `0 0 0 scn` the rewriter replaces) and DROPS the stroke.
    NonSrgb(Color),
    /// Looked like one of the non-sRGB functions but failed to parse.
    MalformedCandidate,
    /// Junk svgtypes cannot parse: black-fallback `scn` on the fill
    /// side, dropped on the stroke side.
    Unparseable,
}

/// Classify one fill/stroke value string. See [`PaintClass`].
fn classify_paint(value: &str) -> PaintClass {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        // svgtypes rejects the empty string → black fill fallback.
        return PaintClass::Unparseable;
    }
    if trimmed.eq_ignore_ascii_case("none") {
        return PaintClass::NoPaint;
    }
    if trimmed.eq_ignore_ascii_case("currentcolor") {
        return PaintClass::CurrentColor;
    }
    // `transparent` parses as rgba(0,0,0,0) in svgtypes — the shape
    // still emits its (invisible) paint operator.
    if trimmed.eq_ignore_ascii_case("transparent") {
        return PaintClass::Srgb;
    }
    if trimmed.starts_with("url(") {
        return PaintClass::UrlRef;
    }
    let lower = trimmed.to_ascii_lowercase();
    let is_candidate = lower.starts_with("device-cmyk(")
        || lower.starts_with("cmyk(")
        || lower.starts_with("color(")
        || lower.starts_with("spot-color(");
    if is_candidate {
        return match otisk_style::css::parse::parse_color_string(trimmed) {
            Some(color) => {
                // Only treat non-sRGB variants as overrides; a plain
                // `color(srgb …)` that collapses to sRGB behaves like
                // any other solid (usvg still can't parse it, but the
                // engine has nothing to recover — black fallback is
                // what usvg renders, count the event only).
                if matches!(
                    color,
                    Color::Cmyk { .. } | Color::Spot { .. } | Color::Named { .. }
                ) {
                    PaintClass::NonSrgb(color)
                } else {
                    PaintClass::Unparseable
                }
            }
            None => PaintClass::MalformedCandidate,
        };
    }
    match otisk_style::css::parse::parse_color_string(trimmed) {
        Some(_) => PaintClass::Srgb,
        None => PaintClass::Unparseable,
    }
}

/// Effective per-element value of a presentation property: the inline
/// `style="…"` declaration wins over the presentation attribute per
/// SVG 2 §6.4 ("CSS rules using the style attribute… override
/// presentation attributes"); the last declaration wins within the
/// style attribute per CSS.
fn prop<'a>(node: roxmltree::Node<'a, '_>, name: &str) -> Option<&'a str> {
    if let Some(style) = own_attribute(node, "style") {
        let mut found: Option<&'a str> = None;
        for decl in style.value().split(';') {
            let Some((decl_name, decl_value)) = decl.split_once(':') else {
                continue;
            };
            if decl_name.trim().eq_ignore_ascii_case(name) {
                found = Some(decl_value.trim());
            }
        }
        if found.is_some() {
            return found;
        }
    }
    own_attribute(node, name).map(|a| a.value().trim())
}

/// The attribute `name` that SVG itself defines: one without a namespace.
///
/// `roxmltree`'s own lookup by a plain name takes the first attribute with
/// that local name in any namespace, so an editor's `x:fill` in front of the
/// real `fill` would be read instead of it. `usvg` skips foreign attributes,
/// and this pre-pass has to see the paint `usvg` sees.
fn own_attribute<'a, 'input>(
    node: roxmltree::Node<'a, 'input>,
    name: &str,
) -> Option<roxmltree::Attribute<'a, 'input>> {
    node.attributes()
        .find(|a| a.namespace().is_none() && a.name() == name)
}

/// True when svg2pdf renders this element's subtree into a nested
/// Form XObject instead of inlining it into the root content stream —
/// `GroupExt::is_isolated` in svg2pdf's `util/helper.rs`: isolation,
/// mask, blend mode, filters, or a group opacity below 1 (usvg wraps
/// shapes carrying these properties in a `Group` too).
fn subtree_is_isolated(node: roxmltree::Node) -> bool {
    if let Some(v) = prop(node, "opacity") {
        if parse_opacity(v) < 1.0 {
            return true;
        }
    }
    if prop(node, "mask").is_some_and(|v| !v.eq_ignore_ascii_case("none")) {
        return true;
    }
    if prop(node, "filter").is_some_and(|v| !v.eq_ignore_ascii_case("none")) {
        return true;
    }
    if prop(node, "mix-blend-mode").is_some_and(|v| !v.eq_ignore_ascii_case("normal")) {
        return true;
    }
    if prop(node, "isolation").is_some_and(|v| v.eq_ignore_ascii_case("isolate")) {
        return true;
    }
    false
}

/// Parse an `opacity` value (`0.5` / `50%`), defaulting to fully
/// opaque on malformed input + clamping to `[0, 1]` like usvg.
fn parse_opacity(value: &str) -> f64 {
    let trimmed = value.trim();
    let parsed = if let Some(pct) = trimmed.strip_suffix('%') {
        parse_number_prefix(pct).map(|n| n / 100.0)
    } else {
        parse_number_prefix(trimmed)
    };
    parsed.unwrap_or(1.0).clamp(0.0, 1.0)
}

/// Which paint operators a shape's geometry allows svg2pdf to emit.
struct PaintExtent {
    /// Bounds are non-degenerate in BOTH dimensions — `fill_path`
    /// emits the fill (`bounds.width() == 0 || bounds.height() == 0`
    /// returns early).
    fill_two_dimensional: bool,
    /// Bounds are non-degenerate in at least ONE dimension —
    /// `stroke_path` only skips when both are zero.
    stroke_any_extent: bool,
}

/// Geometry gate per shape kind. Returns `None` when usvg drops the
/// shape entirely (invalid / zero-size geometry — no `Path` node is
/// produced, so no operators are emitted for either role).
fn shape_paint_extent(node: roxmltree::Node, tag: &str) -> Option<PaintExtent> {
    let length = |name: &str| prop(node, name).and_then(parse_number_prefix);
    match tag {
        "rect" => {
            let w = length("width").unwrap_or(0.0);
            let h = length("height").unwrap_or(0.0);
            (w > 0.0 && h > 0.0).then_some(PaintExtent {
                fill_two_dimensional: true,
                stroke_any_extent: true,
            })
        }
        "circle" => (length("r").unwrap_or(0.0) > 0.0).then_some(PaintExtent {
            fill_two_dimensional: true,
            stroke_any_extent: true,
        }),
        "ellipse" => {
            // `rx` / `ry` default to `auto` = mirror the other axis.
            let rx_attr = length("rx");
            let ry_attr = length("ry");
            let rx = rx_attr.or(ry_attr).unwrap_or(0.0);
            let ry = ry_attr.or(rx_attr).unwrap_or(0.0);
            (rx > 0.0 && ry > 0.0).then_some(PaintExtent {
                fill_two_dimensional: true,
                stroke_any_extent: true,
            })
        }
        "line" => {
            let dx = (length("x2").unwrap_or(0.0) - length("x1").unwrap_or(0.0)).abs();
            let dy = (length("y2").unwrap_or(0.0) - length("y1").unwrap_or(0.0)).abs();
            Some(PaintExtent {
                fill_two_dimensional: dx > 0.0 && dy > 0.0,
                stroke_any_extent: dx > 0.0 || dy > 0.0,
            })
        }
        "polyline" | "polygon" => {
            let points = prop(node, "points")?;
            let coords: Vec<f64> = NumberLexer::new(points).collect();
            if coords.len() < 4 {
                // Fewer than two points — usvg drops the shape.
                return None;
            }
            let sx = axis_spread(&coords, 0);
            let sy = axis_spread(&coords, 1);
            Some(PaintExtent {
                fill_two_dimensional: sx && sy,
                stroke_any_extent: sx || sy,
            })
        }
        "path" => path_paint_extent(prop(node, "d")?),
        "text" => {
            // usvg flattens text to one filled/stroked path per
            // layouted span. The walk approximates "one paint event
            // per role" — exact for single-span text, an accepted
            // divergence for `<tspan>`-split content (the rewriter's
            // black-carrier guard degrades a mispairing to a no-op
            // instead of recolouring the wrong element).
            let has_text = node
                .descendants()
                .any(|d| d.is_text() && !d.text().unwrap_or("").trim().is_empty());
            has_text.then_some(PaintExtent {
                fill_two_dimensional: true,
                stroke_any_extent: true,
            })
        }
        _ => None,
    }
}

/// Coordinate-spread scan over a path's `d` attribute, mirroring the
/// `tiny_skia_path` bounds checks svg2pdf performs: the fill is
/// skipped for flat (zero-width or zero-height) paths, the stroke
/// only for zero-extent ones. Control points participate — a Bézier
/// hull that is flat produces a flat curve and vice versa, which is
/// all the zero-test needs. Arcs are treated as two-dimensional (a
/// non-degenerate arc always bulges off the chord; degenerate arcs
/// are a corner case the rewriter's black-carrier guard absorbs).
///
/// Returns `None` when fewer than two on-curve points exist (usvg
/// requires `path.len() >= 2` and drops the shape otherwise).
fn path_paint_extent(d: &str) -> Option<PaintExtent> {
    let mut lexer = PathLexer::new(d);
    let mut bounds = PathBounds::default();
    let mut cur = (0.0_f64, 0.0_f64);
    let mut start = (0.0_f64, 0.0_f64);

    let mut cmd: Option<char> = None;
    while let Some(token) = lexer.next_token() {
        let c = match token {
            PathToken::Command(c) => {
                cmd = Some(c);
                if matches!(c, 'Z' | 'z') {
                    cur = start;
                }
                continue;
            }
            PathToken::Number(n) => n,
        };
        // A number with no active command is a syntax error — stop,
        // mirroring svgtypes' parse-prefix recovery.
        let Some(active) = cmd else { break };
        let rel = active.is_ascii_lowercase();
        let upper = active.to_ascii_uppercase();
        // Pull the remaining numbers for one segment of this command.
        // `c` is the first; the loop below fetches the rest.
        let mut nums = vec![c];
        let needed = match upper {
            'M' | 'L' | 'T' => 2,
            'H' | 'V' => 1,
            'C' => 6,
            'S' | 'Q' => 4,
            'A' => 7,
            _ => break,
        };
        let mut truncated = false;
        while nums.len() < needed {
            match lexer.next_token() {
                Some(PathToken::Number(n)) => nums.push(n),
                // Truncated segment — svgtypes stops at the error;
                // evaluate what parsed so far.
                _ => {
                    truncated = true;
                    break;
                }
            }
        }
        if truncated {
            break;
        }
        let base = if rel { cur } else { (0.0, 0.0) };
        match upper {
            'M' | 'L' | 'T' => {
                cur = (base.0 + nums[0], base.1 + nums[1]);
                bounds.record(cur);
                if upper == 'M' {
                    start = cur;
                    // Subsequent pairs are implicit LineTo segments.
                    cmd = Some(if rel { 'l' } else { 'L' });
                }
            }
            'H' => {
                cur = (base.0 + nums[0], cur.1);
                bounds.record(cur);
            }
            'V' => {
                cur = (cur.0, base.1 + nums[0]);
                bounds.record(cur);
            }
            'C' => {
                bounds.record((base.0 + nums[0], base.1 + nums[1]));
                bounds.record((base.0 + nums[2], base.1 + nums[3]));
                cur = (base.0 + nums[4], base.1 + nums[5]);
                bounds.record(cur);
            }
            'S' | 'Q' => {
                bounds.record((base.0 + nums[0], base.1 + nums[1]));
                cur = (base.0 + nums[2], base.1 + nums[3]);
                bounds.record(cur);
            }
            'A' => {
                bounds.saw_arc = true;
                cur = (base.0 + nums[5], base.1 + nums[6]);
                bounds.record(cur);
            }
            _ => break,
        }
    }
    bounds.into_extent()
}

/// Accumulated coordinate bounds of a path scan. `points` counts
/// recorded points so usvg's `path.len() >= 2` shape-drop rule can be
/// mirrored.
struct PathBounds {
    min_x: f64,
    max_x: f64,
    min_y: f64,
    max_y: f64,
    points: usize,
    saw_arc: bool,
}

impl Default for PathBounds {
    fn default() -> Self {
        Self {
            min_x: f64::INFINITY,
            max_x: f64::NEG_INFINITY,
            min_y: f64::INFINITY,
            max_y: f64::NEG_INFINITY,
            points: 0,
            saw_arc: false,
        }
    }
}

impl PathBounds {
    fn record(&mut self, p: (f64, f64)) {
        self.min_x = self.min_x.min(p.0);
        self.max_x = self.max_x.max(p.0);
        self.min_y = self.min_y.min(p.1);
        self.max_y = self.max_y.max(p.1);
        self.points += 1;
    }

    fn into_extent(self) -> Option<PaintExtent> {
        if self.points < 2 {
            return None;
        }
        let sx = self.saw_arc || self.max_x - self.min_x > 0.0;
        let sy = self.saw_arc || self.max_y - self.min_y > 0.0;
        Some(PaintExtent {
            fill_two_dimensional: sx && sy,
            stroke_any_extent: sx || sy,
        })
    }
}

/// Spread test over every other coordinate of a flat number list
/// (`offset` 0 = X axis, 1 = Y axis).
fn axis_spread(coords: &[f64], offset: usize) -> bool {
    let mut min = f64::INFINITY;
    let mut max = f64::NEG_INFINITY;
    for &v in coords.iter().skip(offset).step_by(2) {
        min = min.min(v);
        max = max.max(v);
    }
    max - min > 0.0
}

/// One token of an SVG path data string.
enum PathToken {
    Command(char),
    Number(f64),
}

/// Minimal SVG path-data lexer: commands are single ASCII letters,
/// numbers follow the SVG number grammar (optional sign, digits, one
/// dot, optional exponent; packed forms like `.5.5` and `10-5`
/// tokenise correctly). Whitespace and commas separate tokens.
struct PathLexer<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> PathLexer<'a> {
    fn new(d: &'a str) -> Self {
        Self {
            bytes: d.as_bytes(),
            pos: 0,
        }
    }

    fn next_token(&mut self) -> Option<PathToken> {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n' | b',')
        {
            self.pos += 1;
        }
        let b = *self.bytes.get(self.pos)?;
        if b.is_ascii_alphabetic() {
            self.pos += 1;
            return Some(PathToken::Command(b as char));
        }
        let start = self.pos;
        let mut seen_digit = false;
        let mut seen_dot = false;
        if matches!(self.bytes.get(self.pos), Some(b'+' | b'-')) {
            self.pos += 1;
        }
        while let Some(&c) = self.bytes.get(self.pos) {
            match c {
                b'0'..=b'9' => {
                    seen_digit = true;
                    self.pos += 1;
                }
                b'.' if !seen_dot => {
                    seen_dot = true;
                    self.pos += 1;
                }
                b'e' | b'E' if seen_digit => {
                    // Exponent: [eE][+-]?digits — only consume when a
                    // digit follows.
                    let mut probe = self.pos + 1;
                    if matches!(self.bytes.get(probe), Some(b'+' | b'-')) {
                        probe += 1;
                    }
                    if self.bytes.get(probe).is_some_and(u8::is_ascii_digit) {
                        self.pos = probe;
                        while self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
                            self.pos += 1;
                        }
                    }
                    break;
                }
                _ => break,
            }
        }
        if !seen_digit {
            // Not a number (stray punctuation) — abort lexing.
            self.pos = self.bytes.len();
            return None;
        }
        std::str::from_utf8(&self.bytes[start..self.pos])
            .ok()
            .and_then(|s| s.parse::<f64>().ok())
            .map(PathToken::Number)
    }
}

/// Iterator over the plain numbers of a `points` attribute (same
/// lexer, commands abort the scan).
struct NumberLexer<'a>(PathLexer<'a>);

impl<'a> NumberLexer<'a> {
    fn new(s: &'a str) -> Self {
        Self(PathLexer::new(s))
    }
}

impl Iterator for NumberLexer<'_> {
    type Item = f64;

    fn next(&mut self) -> Option<f64> {
        match self.0.next_token()? {
            PathToken::Number(n) => Some(n),
            PathToken::Command(_) => None,
        }
    }
}

/// Parse the leading number of a length-ish attribute value (`10`,
/// `10.5px`, `50%`, `1e2`). Only the sign/magnitude matters to the
/// geometry gates, so units are ignored.
fn parse_number_prefix(value: &str) -> Option<f64> {
    let trimmed = value.trim();
    let bytes = trimmed.as_bytes();
    let mut end = 0;
    let mut seen_digit = false;
    let mut seen_dot = false;
    if matches!(bytes.first(), Some(b'+' | b'-')) {
        end += 1;
    }
    while let Some(&c) = bytes.get(end) {
        match c {
            b'0'..=b'9' => {
                seen_digit = true;
                end += 1;
            }
            b'.' if !seen_dot => {
                seen_dot = true;
                end += 1;
            }
            b'e' | b'E' if seen_digit => {
                let mut probe = end + 1;
                if matches!(bytes.get(probe), Some(b'+' | b'-')) {
                    probe += 1;
                }
                if bytes.get(probe).is_some_and(u8::is_ascii_digit) {
                    end = probe;
                    while bytes.get(end).is_some_and(u8::is_ascii_digit) {
                        end += 1;
                    }
                }
                break;
            }
            _ => break,
        }
    }
    if !seen_digit {
        return None;
    }
    trimmed[..end].parse::<f64>().ok()
}

/// Pair every recorded override with the index of the paint operator
/// inside the **same paint role** that the content-stream rewriter
/// will see. svg2pdf emits paint operators in document order (its
/// `Render` impl on `usvg::Node` walks the tree depth-first; see
/// `crates/svg2pdf/src/render/mod.rs::Render`), and the walk
/// precomputes each override's [`PaintOverride::paint_event_ordinal`]
/// in that same order.
///
/// ## Mirroring contract (Issue 425)
///
/// The consumer (`rewrite_content_stream` in `otisk-pdf`) advances a
/// per-role counter for EVERY `scn` / `SCN` with exactly three
/// numeric operands — i.e. every solid paint svg2pdf emitted into the
/// root Form XObject stream, sRGB or degraded-non-sRGB alike. The
/// walk therefore counts, per role and in document order, every
/// renderable shape paint that svg2pdf turns into such an operator:
///
/// * plain sRGB solids (hex / named / `rgb()` / `transparent`) — they
///   produce no override but DO bump the ordinal;
/// * `currentColor` — usvg resolves it to a concrete solid;
/// * the SVG **default black fill** of shapes that declare no fill
///   anywhere on their ancestor chain;
/// * unparseable fill values — usvg degrades them to black (this is
///   exactly how `device-cmyk()` / `spot-color()` fills become the
///   `0 0 0 scn` carrier the rewriter replaces);
///
/// and skips everything that does NOT become a 3-numeric-operand
/// operator:
///
/// * `fill="none"` / absent strokes;
/// * `url(#…)` pattern / gradient references (name-operand `scn`,
///   filtered out by the consumer's numeric-operand check);
/// * unparseable STROKE values (usvg drops the whole stroke);
/// * zero-width strokes, degenerate-geometry shapes (fill skipped for
///   flat bounds, stroke for empty bounds), hidden / `display:none`
///   elements;
/// * entire subtrees svg2pdf renders outside the root content stream
///   (`<defs>`-like containers and isolated groups).
///
/// Known divergences (accepted; the rewriter's black-carrier operand
/// guard degrades any residual mispairing to "no recovery" instead of
/// recolouring the wrong element): `<use>` instantiation, `<switch>`
/// branch selection, multi-span `<text>`, markers, and paint-server
/// `url(#…)` references with a missing target + colour fallback.
///
/// Returns a vector of `(role, paint_event_ordinal, color)` tuples in
/// plan order — the content-stream rewriter consumes this in linear
/// time.
#[must_use]
pub fn role_indexed_overrides(plan: &CmykRecoveryPlan) -> Vec<(PaintRole, usize, Color)> {
    plan.overrides
        .iter()
        .map(|ov| (ov.role, ov.paint_event_ordinal, ov.color.clone()))
        .collect()
}

/// True when the override colour reduces to a CMYK quadruple via the
/// engine's existing emit-time dispatcher — i.e. `Cmyk { Device }`
/// or `Cmyk { Managed }`. Used by the content-stream rewriter to
/// emit the literal `c m y k k` / `c m y k K` operators.
#[must_use]
pub fn is_cmyk(color: &Color) -> bool {
    matches!(color, Color::Cmyk { .. })
}

/// Extract the `(c, m, y, k)` quadruple for a CMYK colour. Returns
/// `None` for non-CMYK variants. Used by the content-stream rewriter
/// to format the `k` / `K` operator's operand list.
#[must_use]
pub fn cmyk_components(color: &Color) -> Option<(f32, f32, f32, f32, CmykMode)> {
    if let Color::Cmyk { c, m, y, k, mode } = color {
        Some((*c, *m, *y, *k, *mode))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Issue 262 — `device-cmyk(0.5 0 0 0)` survives the parallel-XML
    /// parse and lands as `Color::Cmyk { c: 0.5, m: 0, y: 0, k: 0,
    /// mode: Device }`. This is the primary parser unit test the
    /// spec's Acceptance section calls out.
    #[test]
    fn issue262_device_cmyk_fill_round_trips() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
            <rect width="10" height="10" fill="device-cmyk(0.5 0 0 0)"/>
        </svg>"##;
        let plan = analyze_svg(svg);
        assert_eq!(
            plan.overrides.len(),
            1,
            "expected one fill override; got {plan:?}"
        );
        let ov = &plan.overrides[0];
        assert_eq!(ov.role, PaintRole::Fill);
        assert_eq!(ov.paint_event_ordinal, 0);
        match &ov.color {
            Color::Cmyk { c, m, y, k, mode } => {
                assert!((c - 0.5).abs() < 1e-6, "c mismatch: {c}");
                assert_eq!(*m, 0.0);
                assert_eq!(*y, 0.0);
                assert_eq!(*k, 0.0);
                assert_eq!(*mode, CmykMode::Device);
            }
            other => panic!("expected Color::Cmyk; got {other:?}"),
        }
        assert_eq!(plan.unsupported_count, 0);
        assert!(!plan.parse_failed);
    }

    /// Issue 262 — `color(--my-spot 1)` round-trips to a
    /// [`Color::Named`] reference. The spot-colour registry
    /// resolution happens later (at PDF emit time, against the
    /// document-scope `@spot-color` registry); the parallel-parse
    /// step only needs to capture that this is a non-sRGB declaration.
    #[test]
    fn issue262_color_function_named_profile_round_trips() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
            <rect width="10" height="10" fill="color(--my-spot 1)"/>
        </svg>"##;
        let plan = analyze_svg(svg);
        assert_eq!(plan.overrides.len(), 1);
        match &plan.overrides[0].color {
            Color::Named {
                name, components, ..
            } => {
                assert_eq!(name, "my-spot");
                assert_eq!(components.len(), 1);
                assert!((components[0] - 1.0).abs() < 1e-6);
            }
            other => panic!("expected Color::Named; got {other:?}"),
        }
    }

    /// Issue 262 — `spot-color(--pantone-185)` lands as `Color::Spot`.
    /// The cascade-side resolver in `crate::color::spot::resolve_spot_fallback`
    /// patches the placeholder fallback once the `@spot-color` registry
    /// is consulted at PDF emit time.
    #[test]
    fn issue262_spot_color_function_round_trips() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
            <rect width="10" height="10" fill="spot-color(--pantone-185-c)"/>
        </svg>"##;
        let plan = analyze_svg(svg);
        assert_eq!(plan.overrides.len(), 1);
        match &plan.overrides[0].color {
            Color::Spot { name, .. } => {
                assert_eq!(name, "pantone-185-c");
            }
            other => panic!("expected Color::Spot; got {other:?}"),
        }
    }

    /// Issue 262 — plain `#rrggbb` / named-colour / `rgb()` fills
    /// are filtered out. The plan stays empty so the rewrite pass
    /// short-circuits and the emitted PDF bytes match the pre-262
    /// baseline. Load-bearing for wasm_parity SHA-256 stability.
    #[test]
    fn issue262_plain_rgb_is_filtered() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
            <rect width="10" height="10" fill="red"/>
            <rect width="5" height="5" fill="#aabbcc"/>
            <rect width="5" height="5" fill="rgb(10, 20, 30)"/>
        </svg>"##;
        let plan = analyze_svg(svg);
        assert!(
            plan.is_empty(),
            "plain RGB must not produce overrides; plan={plan:?}"
        );
    }

    /// Issue 262 — inline `style="fill: device-cmyk(...)"` wins over a
    /// presentation `fill="..."` attribute, matching SVG 2 §6.4.
    #[test]
    fn issue262_inline_style_overrides_presentation_attribute() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
            <rect width="10" height="10" fill="red" style="fill: device-cmyk(0 1 1 0)"/>
        </svg>"##;
        let plan = analyze_svg(svg);
        assert_eq!(plan.overrides.len(), 1);
        assert!(matches!(&plan.overrides[0].color, Color::Cmyk { .. }));
    }

    /// Issue 262 — element path captures the DOM location for
    /// W0022's `reason` field. Nested elements get a path like
    /// `/svg/g[0]/rect[1]`.
    #[test]
    fn issue262_element_path_captures_dom_location() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
            <g>
                <rect width="5" height="5" fill="red"/>
                <rect width="5" height="5" fill="device-cmyk(0 1 1 0)"/>
            </g>
        </svg>"##;
        let plan = analyze_svg(svg);
        assert_eq!(plan.overrides.len(), 1);
        // The first <rect> uses `fill="red"` and is skipped; the
        // second one is the only override. Element paths are XPath-
        // style: each segment is `/<tag>[idx]` where idx counts
        // occurrences of the same tag among element siblings.
        assert_eq!(
            plan.overrides[0].element_path, "/svg[0]/g[0]/rect[1]",
            "DOM path mismatch"
        );
        // Issue 425 — the red rect's scn is paint event 0, so the
        // override pairs with event 1 (NOT override-index 0).
        assert_eq!(plan.overrides[0].paint_event_ordinal, 1);
    }

    /// Issue 262 — `fill="none"` / `url(#...)` are not paint-bearing
    /// for our purposes and must not produce overrides. Critical for
    /// byte-identity on the existing `inline_svg_block` /
    /// `img_svg_logo` fixtures whose `<rect>`s declare currentColor
    /// inheritance.
    #[test]
    fn issue262_keywords_and_url_refs_are_ignored() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
            <rect width="10" height="10" fill="none"/>
            <rect width="10" height="10" fill="currentColor"/>
            <rect width="10" height="10" fill="url(#grad)"/>
        </svg>"##;
        let plan = analyze_svg(svg);
        assert!(
            plan.is_empty(),
            "keywords must not produce overrides; got {plan:?}"
        );
    }

    /// Issue 425 — `device-cmyk(...)` on the stroke side cannot be
    /// recovered: usvg fails to parse the value and drops the WHOLE
    /// stroke ("Fallback to no stroke"), so svg2pdf never emits an
    /// `SCN` to rewrite. The declaration surfaces via
    /// `unsupported_count` (→ W0022) instead of producing an
    /// override that would steal another element's stroke operator
    /// (the pre-425 behaviour).
    #[test]
    fn issue425_stroke_non_srgb_is_unsupported_not_overridden() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
            <rect width="10" height="10"
                  fill="device-cmyk(0 1 1 0)"
                  stroke="device-cmyk(1 0 0 0)"/>
        </svg>"##;
        let plan = analyze_svg(svg);
        assert_eq!(
            plan.overrides.len(),
            1,
            "only the fill side is recoverable; got {plan:?}"
        );
        assert_eq!(plan.overrides[0].role, PaintRole::Fill);
        assert_eq!(
            plan.unsupported_count, 1,
            "the dropped stroke must surface as unsupported (W0022)"
        );

        let role_idx = role_indexed_overrides(&plan);
        assert_eq!(role_idx.len(), 1);
        assert_eq!(
            role_idx[0],
            (PaintRole::Fill, 0, plan.overrides[0].color.clone())
        );
    }

    /// Issue 262 — malformed `device-cmyk()` (wrong arg count, etc.)
    /// counts as `unsupported_count` so the pipeline surfaces W0022
    /// with the element path. The recovery does NOT silently swallow
    /// the bad value.
    #[test]
    fn issue262_malformed_device_cmyk_counts_as_unsupported() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
            <rect width="10" height="10" fill="device-cmyk()"/>
        </svg>"##;
        let plan = analyze_svg(svg);
        assert!(plan.overrides.is_empty(), "malformed → no recovery");
        assert_eq!(
            plan.unsupported_count, 1,
            "malformed → unsupported count bumps"
        );
    }

    /// Issue 262 — non-UTF-8 input or unparsable XML produces a
    /// `parse_failed` plan; the caller falls back to the pre-262
    /// behaviour (W0022 surfaces unchanged).
    #[test]
    fn issue262_malformed_xml_sets_parse_failed() {
        let plan = analyze_svg(b"\xFF\xFE not even close to xml");
        assert!(plan.parse_failed || plan.is_empty());
    }

    /// Issue 425 (a) — the inverted-pairing repro. Plain sRGB paints
    /// bump the document-order ordinal so the device-cmyk and spot
    /// rects pair with paint events 1 and 3, not 0 and 1.
    #[test]
    fn issue425_mixed_srgb_and_non_srgb_pair_by_document_order() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 40 10">
            <rect width="10" height="10" fill="red"/>
            <rect x="10" width="10" height="10" fill="device-cmyk(0 1 1 0)"/>
            <rect x="20" width="10" height="10" fill="blue"/>
            <rect x="30" width="10" height="10" fill="spot-color(--accent)"/>
        </svg>"##;
        let plan = analyze_svg(svg);
        assert_eq!(plan.overrides.len(), 2, "plan: {plan:?}");
        assert_eq!(plan.overrides[0].paint_event_ordinal, 1);
        assert!(matches!(plan.overrides[0].color, Color::Cmyk { .. }));
        assert_eq!(plan.overrides[1].paint_event_ordinal, 3);
        assert!(matches!(plan.overrides[1].color, Color::Spot { .. }));
        assert_eq!(plan.unsupported_count, 0);
    }

    /// Issue 425 — shapes WITHOUT any fill declaration get the SVG
    /// default black fill, which usvg/svg2pdf still emit as a
    /// `0 0 0 scn` paint event. The ordinal counter must see it.
    #[test]
    fn issue425_default_black_fill_bumps_ordinal() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 10">
            <rect width="10" height="10"/>
            <rect x="10" width="10" height="10" fill="device-cmyk(0 1 1 0)"/>
        </svg>"##;
        let plan = analyze_svg(svg);
        assert_eq!(plan.overrides.len(), 1);
        assert_eq!(
            plan.overrides[0].paint_event_ordinal, 1,
            "the attribute-less rect's default-black scn is event 0"
        );
    }

    /// Issue 425 — `currentColor`, `transparent`, and junk values all
    /// resolve to solid paints in usvg (junk fills degrade to black)
    /// and bump the ordinal; `none` and `url(#…)` do not.
    #[test]
    fn issue425_current_color_transparent_and_junk_bump_ordinal() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 60 10">
            <rect width="10" height="10" fill="currentColor"/>
            <rect x="10" width="10" height="10" fill="transparent"/>
            <rect x="20" width="10" height="10" fill="bogus-value"/>
            <rect x="30" width="10" height="10" fill="none"/>
            <rect x="40" width="10" height="10" fill="url(#grad)"/>
            <rect x="50" width="10" height="10" fill="device-cmyk(0 1 1 0)"/>
        </svg>"##;
        let plan = analyze_svg(svg);
        assert_eq!(plan.overrides.len(), 1);
        assert_eq!(
            plan.overrides[0].paint_event_ordinal, 3,
            "currentColor + transparent + junk count; none + url() do not"
        );
    }

    /// Issue 425 — a `<g fill="…">` wrapper paints each shape child
    /// (usvg resolves the nearest ancestor attribute), so the counter
    /// advances once per child, and a non-sRGB group fill recovers on
    /// every child shape.
    #[test]
    fn issue425_group_fill_inherits_to_children() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 30 10">
            <g fill="red">
                <rect width="10" height="10"/>
                <rect x="10" width="10" height="10"/>
            </g>
            <g fill="device-cmyk(0 1 1 0)">
                <rect x="20" width="10" height="10"/>
            </g>
        </svg>"##;
        let plan = analyze_svg(svg);
        assert_eq!(plan.overrides.len(), 1, "plan: {plan:?}");
        assert_eq!(
            plan.overrides[0].paint_event_ordinal, 2,
            "the two red children each emit one scn"
        );
        assert_eq!(plan.overrides[0].element_path, "/svg[0]/g[1]/rect[0]");
    }

    /// Issue 425 — `<defs>`-like containers and isolated groups
    /// (opacity < 1) render outside the root content stream: nothing
    /// inside them counts, and their non-sRGB declarations surface as
    /// unsupported (W0022) instead of producing unmatchable overrides.
    #[test]
    fn issue425_defs_and_isolated_groups_do_not_count() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 10">
            <defs>
                <rect id="tpl" width="10" height="10" fill="device-cmyk(1 0 0 0)"/>
            </defs>
            <g opacity="0.5">
                <rect width="10" height="10" fill="device-cmyk(0 0 1 0)"/>
            </g>
            <rect x="10" width="10" height="10" fill="device-cmyk(0 1 1 0)"/>
        </svg>"##;
        let plan = analyze_svg(svg);
        assert_eq!(plan.overrides.len(), 1, "plan: {plan:?}");
        assert_eq!(
            plan.overrides[0].paint_event_ordinal, 0,
            "defs + isolated-group paints do not advance the root-stream ordinal"
        );
        assert_eq!(
            plan.unsupported_count, 2,
            "the two unreachable declarations surface via W0022"
        );
    }

    /// Issue 425 — degenerate geometry mirrors svg2pdf's bounds
    /// gates: a flat path (`H` only) emits no fill, a zero-size rect
    /// emits nothing at all.
    #[test]
    fn issue425_degenerate_geometry_does_not_count() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 10">
            <path d="M 0 5 H 10" stroke="red"/>
            <rect width="0" height="10" fill="blue"/>
            <rect x="10" width="10" height="10" fill="device-cmyk(0 1 1 0)"/>
        </svg>"##;
        let plan = analyze_svg(svg);
        assert_eq!(plan.overrides.len(), 1);
        assert_eq!(
            plan.overrides[0].paint_event_ordinal, 0,
            "the flat path's default-black fill is skipped by svg2pdf \
             (zero-height bounds) and the zero-width rect is dropped by usvg"
        );
    }

    /// Issue 425 — fill + stroke on one element are independent
    /// ordinal spaces; a stroked sRGB element advances only the
    /// stroke counter.
    #[test]
    fn issue425_fill_and_stroke_count_independently() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 10">
            <rect width="10" height="10" fill="none" stroke="green"/>
            <rect x="10" width="10" height="10" fill="device-cmyk(0 1 1 0)" stroke="blue"/>
        </svg>"##;
        let plan = analyze_svg(svg);
        assert_eq!(plan.overrides.len(), 1);
        assert_eq!(plan.overrides[0].role, PaintRole::Fill);
        assert_eq!(
            plan.overrides[0].paint_event_ordinal, 0,
            "fill=none emits nothing; the cmyk rect's fill is event 0"
        );
        assert_eq!(plan.unsupported_count, 0);
    }

    // ---------------------------------------------------------------
    // Issue 389 — gradient stop-colour approximation.
    // ---------------------------------------------------------------

    /// Helper: decode the rewritten bytes back to UTF-8 for substring
    /// assertions. Panics if `approximate_gradient_stops` returned
    /// non-UTF-8 (it never does — it splices ASCII `#rrggbb` into an
    /// already-UTF-8 document).
    fn approx_str(svg: &[u8]) -> Option<String> {
        approximate_gradient_stops(svg).map(|b| String::from_utf8(b).expect("utf-8"))
    }

    /// Issue 389 — a `device-cmyk(...)` `stop-color` attribute is
    /// rewritten to its `#rrggbb` sRGB approximation so usvg builds a
    /// real colour ramp instead of collapsing the gradient to black.
    /// `device-cmyk(0 1 1 0)` → (1-0)(1-0)=1, (1-1)·1=0, (1-1)·1=0 →
    /// `#ff0000`; `device-cmyk(1 0 0 0)` → `#00ffff`.
    #[test]
    fn issue389_device_cmyk_stop_color_approximated() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
            <defs>
                <linearGradient id="g">
                    <stop offset="0" stop-color="device-cmyk(0 1 1 0)"/>
                    <stop offset="1" stop-color="device-cmyk(1 0 0 0)"/>
                </linearGradient>
            </defs>
            <rect width="10" height="10" fill="url(#g)"/>
        </svg>"##;
        let out = approx_str(svg).expect("non-sRGB stops must trigger a rewrite");
        assert!(
            out.contains(r##"stop-color="#ff0000""##),
            "first stop approximated to #ff0000; got:\n{out}"
        );
        assert!(
            out.contains(r##"stop-color="#00ffff""##),
            "second stop approximated to #00ffff; got:\n{out}"
        );
        assert!(
            !out.contains("device-cmyk"),
            "no device-cmyk() literal must survive into the usvg input; got:\n{out}"
        );
    }

    /// Issue 389 — the inline `style="stop-color:…"` form is rewritten
    /// in place, preserving the rest of the declaration string. CSS
    /// functional notation contains spaces but no `;`, so the
    /// declaration split survives `device-cmyk(0 1 1 0)`.
    #[test]
    fn issue389_inline_style_stop_color_approximated() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
            <defs>
                <linearGradient id="g">
                    <stop offset="0" style="stop-opacity:1;stop-color:device-cmyk(0 1 1 0)"/>
                    <stop offset="1" stop-color="white"/>
                </linearGradient>
            </defs>
            <rect width="10" height="10" fill="url(#g)"/>
        </svg>"##;
        let out = approx_str(svg).expect("inline-style non-sRGB stop must rewrite");
        assert!(
            out.contains("stop-color:#ff0000"),
            "inline style stop-color approximated to #ff0000; got:\n{out}"
        );
        assert!(
            out.contains("stop-opacity:1"),
            "sibling declarations in the style string must be preserved; got:\n{out}"
        );
        assert!(!out.contains("device-cmyk"), "got:\n{out}");
    }

    /// The rest of a rewritten `style` keeps meaning what it meant: what
    /// was escaped in the attribute is escaped again.
    #[test]
    fn a_rewritten_style_stays_inside_its_attribute() {
        for quote in ['"', '\''] {
            let style = "stop-color:device-cmyk(0 1 1 0);\
                         --x:&quot;&apos;/&gt;&lt;g id=&quot;new&quot;&gt;&amp;amp;";
            let svg = format!(
                "<svg xmlns='http://www.w3.org/2000/svg'><linearGradient>\
                 <stop style={quote}{style}{quote}/></linearGradient></svg>"
            );
            let out = approx_str(svg.as_bytes()).expect("rewrites");
            let parsed = |text: &str| {
                let document = roxmltree::Document::parse(text).expect("well-formed");
                let elements = document.descendants().filter(roxmltree::Node::is_element);
                let styles = elements.clone().filter_map(|e| e.attribute("style"));
                (elements.count(), styles.collect::<String>())
            };
            let (elements, before) = parsed(&svg);
            let expected = before.replace("device-cmyk(0 1 1 0)", "#ff0000");
            assert_eq!(parsed(&out), (elements, expected));
        }
    }

    /// An attribute in a foreign namespace is not the SVG one, wherever it
    /// stands: `usvg` ignores it, so the recovery must too.
    #[test]
    fn a_foreign_attribute_before_the_real_one_is_ignored() {
        let shape = br##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:x="urn:example:editor">
            <rect width="48" height="48" x:id="no" x:style="fill:none" x:fill="none"
                  id="yes" fill="device-cmyk(0 1 1 0)"/>
        </svg>"##;
        let plan = analyze_svg(shape);
        assert_eq!(plan.overrides.len(), 1, "got {plan:?}");
        assert!(matches!(
            plan.overrides[0].color,
            Color::Cmyk { c, m, y, k, .. } if [c, m, y, k] == [0.0, 1.0, 1.0, 0.0]
        ));
        assert_eq!(plan.overrides[0].element_id.as_deref(), Some("yes"));

        let gradient = br##"<svg xmlns="http://www.w3.org/2000/svg" xmlns:x="urn:example:editor">
            <linearGradient id="g">
                <stop x:offset="1" x:stop-color="device-cmyk(1 0 0 0)"
                      offset="0" stop-color="device-cmyk(0 1 1 0)"/>
                <stop x:style="stop-color:device-cmyk(1 0 0 0)"
                      offset="1" style="stop-color:device-cmyk(0 0 1 0)"/>
            </linearGradient>
        </svg>"##;
        let out = approx_str(gradient).expect("both stops are rewritten");
        assert!(out.contains(r##" stop-color="#ff0000""##), "got:\n{out}");
        assert!(
            out.contains(r##" style="stop-color:#ffff00""##),
            "got:\n{out}"
        );
        assert_eq!(
            out.matches("device-cmyk(1 0 0 0)").count(),
            2,
            "the foreign attributes stay as they were; got:\n{out}"
        );

        let recovered = analyze_gradients(gradient);
        assert_eq!(recovered.len(), 1);
        let offsets: Vec<f32> = recovered[0].stops.iter().map(|s| s.0).collect();
        assert_eq!(offsets, [0.0, 1.0]);
    }

    /// Issue 389 — a `spot-color(...)` stop is approximated to its
    /// declared / resolved sRGB fallback (placeholder black off the
    /// bare parser). The point is that the gradient SHAPE survives —
    /// full single-spot Separation shading recovery is the deferred
    /// follow-up. The rewrite still fires (so the gradient is not the
    /// initial-black collapse).
    #[test]
    fn issue389_spot_color_stop_approximated_to_fallback() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
            <defs>
                <linearGradient id="g">
                    <stop offset="0" stop-color="spot-color(--brand)"/>
                    <stop offset="1" stop-color="white"/>
                </linearGradient>
            </defs>
            <rect width="10" height="10" fill="url(#g)"/>
        </svg>"##;
        let out = approx_str(svg).expect("spot stop must rewrite to its fallback hex");
        assert!(!out.contains("spot-color"), "got:\n{out}");
        // The bare-parser fallback for an unresolved spot is sRGB black.
        assert!(
            out.contains(r##"stop-color="#000000""##),
            "unresolved spot approximates to its black fallback; got:\n{out}"
        );
    }

    /// Issue 389 — BYTE-IDENTITY SHORT-CIRCUIT. A gradient whose stops
    /// are all plain sRGB (hex / named / `rgb()`) produces NO rewrite,
    /// so the caller hands the ORIGINAL bytes to usvg and the emit path
    /// is byte-identical to the pre-389 baseline. This is the
    /// load-bearing invariant for the wasm_parity corpus.
    #[test]
    fn issue389_pure_srgb_gradient_is_not_rewritten() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
            <defs>
                <linearGradient id="g">
                    <stop offset="0" stop-color="#123456"/>
                    <stop offset="0.5" stop-color="red"/>
                    <stop offset="1" style="stop-color:rgb(1,2,3)"/>
                </linearGradient>
            </defs>
            <rect width="10" height="10" fill="url(#g)"/>
        </svg>"##;
        assert!(
            approximate_gradient_stops(svg).is_none(),
            "pure-sRGB gradient must NOT trigger a rewrite (byte-identity)"
        );
    }

    /// Issue 389 — an SVG with no gradients at all (the dominant case)
    /// short-circuits with `None`, so the decode path is untouched.
    #[test]
    fn issue389_no_gradient_short_circuits() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
            <rect width="10" height="10" fill="device-cmyk(0 1 1 0)"/>
        </svg>"##;
        assert!(
            approximate_gradient_stops(svg).is_none(),
            "no <stop> → no gradient rewrite (the fill is handled by analyze_svg)"
        );
    }

    /// Issue 389 — malformed XML / non-UTF-8 yields `None` (soft-fail);
    /// the caller falls back to handing the original bytes to usvg,
    /// preserving the pre-389 behaviour.
    #[test]
    fn issue389_malformed_input_short_circuits() {
        assert!(approximate_gradient_stops(b"\xFF\xFE not xml").is_none());
        assert!(approximate_gradient_stops(b"<svg><stop").is_none());
    }

    // ---------------------------------------------------------------
    // Issue 432 — full DeviceCMYK / Separation shading-dict recovery.
    // ---------------------------------------------------------------

    /// Issue 432 — `analyze_gradients` carries each gradient's declared
    /// CMYK stops out alongside their 389 sRGB approximations (the match
    /// key). `device-cmyk(1 0 0 0)` → sRGB `[0 1 1]`; `device-cmyk(0 0
    /// 0 0)` → `[1 1 1]`.
    #[test]
    fn issue432_analyze_gradients_carries_cmyk_stops() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
            <defs><linearGradient id="g">
                <stop offset="0" stop-color="device-cmyk(1 0 0 0)"/>
                <stop offset="1" stop-color="device-cmyk(0 0 0 0)"/>
            </linearGradient></defs>
            <rect width="10" height="10" fill="url(#g)"/>
        </svg>"##;
        let grads = analyze_gradients(svg);
        assert_eq!(grads.len(), 1, "one recovered gradient; got {grads:?}");
        let g = &grads[0];
        assert!(g.all_cmyk(), "both stops are device-cmyk");
        assert_eq!(g.stops.len(), 2);
        // First stop: sRGB approx cyan [0 1 1], declared CMYK [1 0 0 0].
        assert!((g.stops[0].1.srgb[0] - 0.0).abs() < 1e-4);
        assert!((g.stops[0].1.srgb[1] - 1.0).abs() < 1e-4);
        assert!((g.stops[0].1.srgb[2] - 1.0).abs() < 1e-4);
        match &g.stops[0].1.color {
            Color::Cmyk { c, m, y, k, .. } => {
                assert!((c - 1.0).abs() < 1e-6 && *m == 0.0 && *y == 0.0 && *k == 0.0);
            }
            other => panic!("expected Cmyk; got {other:?}"),
        }
    }

    /// Issue 432 — a pure-sRGB gradient produces NO recovery entry, so
    /// the post-process short-circuits (byte-identity invariant).
    #[test]
    fn issue432_pure_srgb_gradient_yields_no_recovery() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
            <defs><linearGradient id="g">
                <stop offset="0" stop-color="#00ffff"/>
                <stop offset="1" stop-color="red"/>
            </linearGradient></defs>
            <rect width="10" height="10" fill="url(#g)"/>
        </svg>"##;
        assert!(
            analyze_gradients(svg).is_empty(),
            "pure-sRGB gradient must yield no recovery (byte-identity)"
        );
    }

    /// Issue 432 — a single-spot gradient (one spot ink + a plain sRGB
    /// stop) is the in-scope Separation shape; a multi-spot gradient
    /// (two DIFFERENT inks) is out of scope.
    #[test]
    fn issue432_single_vs_multi_spot_classification() {
        let single = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
            <defs><linearGradient id="g">
                <stop offset="0" stop-color="spot-color(--brand)"/>
                <stop offset="1" stop-color="white"/>
            </linearGradient></defs>
            <rect width="10" height="10" fill="url(#g)"/>
        </svg>"##;
        let g = &analyze_gradients(single)[0];
        assert_eq!(g.single_spot(), Some("brand"));
        assert!(!g.all_cmyk());

        let multi = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10">
            <defs><linearGradient id="g">
                <stop offset="0" stop-color="spot-color(--brand)"/>
                <stop offset="1" stop-color="spot-color(--accent)"/>
            </linearGradient></defs>
            <rect width="10" height="10" fill="url(#g)"/>
        </svg>"##;
        let gm = &analyze_gradients(multi)[0];
        assert_eq!(
            gm.single_spot(),
            None,
            "two different spot inks → multi-spot → out of scope"
        );
    }

    /// Issue 432 — the shading-dict byte rewrite on a synthetic
    /// svg2pdf-shaped chunk: a two-stop axial shading with a single
    /// Type-2 exponential function over an sRGB `/ICCBased` colour
    /// space recovers to `/DeviceCMYK` with the declared CMYK `C0`/`C1`.
    #[test]
    fn issue432_rewrite_two_stop_cmyk_shading_bytes() {
        // sRGB approx: device-cmyk(1 0 0 0) → cyan [0 1 1];
        //              device-cmyk(0 1 1 0) → red  [1 0 0].
        let chunk = b"\n9 0 obj\n<<\n  /FunctionType 2\n  /Range [0 1 0 1 0 1]\n  /C0 [0 1 1]\n  /C1 [1 0 0]\n  /Domain [0 1]\n  /N 1\n>>\nendobj\n\n12 0 obj\n<<\n  /ShadingType 2\n  /ColorSpace [/ICCBased 13 0 R]\n  /Function 9 0 R\n  /Coords [0 0 1 0]\n  /Extend [true true]\n>>\nendobj\n".to_vec();
        let gradients = vec![GradientRecovery {
            stops: vec![
                (
                    0.0,
                    GradientStop {
                        srgb: [0.0, 1.0, 1.0],
                        color: Color::Cmyk {
                            c: 1.0,
                            m: 0.0,
                            y: 0.0,
                            k: 0.0,
                            mode: CmykMode::Device,
                        },
                    },
                ),
                (
                    1.0,
                    GradientStop {
                        srgb: [1.0, 0.0, 0.0],
                        color: Color::Cmyk {
                            c: 0.0,
                            m: 1.0,
                            y: 1.0,
                            k: 0.0,
                            mode: CmykMode::Device,
                        },
                    },
                ),
            ],
        }];
        let mut bytes = chunk.clone();
        let applied =
            rewrite_gradient_shadings(&mut bytes, &gradients, None, GradientCmykTarget::DeviceCmyk);
        assert_eq!(applied, 1, "one shading rewritten");
        let s = String::from_utf8(bytes).unwrap();
        assert!(s.contains("/ColorSpace /DeviceCMYK"), "got:\n{s}");
        assert!(s.contains("/C0 [1 0 0 0]"), "C0 → declared CMYK; got:\n{s}");
        assert!(s.contains("/C1 [0 1 1 0]"), "C1 → declared CMYK; got:\n{s}");
        assert!(
            s.contains("/Range [0 1 0 1 0 1 0 1]"),
            "Range widened; got:\n{s}"
        );
        assert!(
            !s.contains("/ICCBased"),
            "sRGB ICCBased must be gone; got:\n{s}"
        );
    }

    /// Issue 452 — the same synthetic chunk under a **non-CMYK**
    /// OutputIntent: the shading recovers to `/DeviceRGB` with
    /// 3-component endpoints put through the caller-supplied inversion,
    /// and no `/DeviceCMYK` token survives anywhere.
    ///
    /// The inversion passed here is the arithmetic
    /// `otisk_color::naive_cmyk_to_rgb_pdf` implements (`otisk-svg`
    /// cannot link `otisk-color`); the end-to-end pinning that the
    /// engine passes *that* function is
    /// `crates/otisk/tests/issue_452_svg_device_cmyk_under_srgb.rs`.
    #[test]
    fn issue452_rewrite_two_stop_cmyk_shading_under_srgb_is_device_rgb() {
        fn naive(c: f32, m: f32, y: f32, k: f32) -> (f32, f32, f32) {
            let inv_k = 1.0 - k;
            (
                ((1.0 - c) * inv_k * 1000.0).round() / 1000.0,
                ((1.0 - m) * inv_k * 1000.0).round() / 1000.0,
                ((1.0 - y) * inv_k * 1000.0).round() / 1000.0,
            )
        }
        let chunk = b"\n9 0 obj\n<<\n  /FunctionType 2\n  /Range [0 1 0 1 0 1]\n  /C0 [0 1 1]\n  /C1 [1 0 0]\n  /Domain [0 1]\n  /N 1\n>>\nendobj\n\n12 0 obj\n<<\n  /ShadingType 2\n  /ColorSpace [/ICCBased 13 0 R]\n  /Function 9 0 R\n  /Coords [0 0 1 0]\n  /Extend [true true]\n>>\nendobj\n".to_vec();
        let gradients = vec![GradientRecovery {
            stops: vec![
                (
                    0.0,
                    GradientStop {
                        srgb: [0.0, 1.0, 1.0],
                        color: Color::Cmyk {
                            c: 1.0,
                            m: 0.0,
                            y: 0.0,
                            k: 0.0,
                            mode: CmykMode::Device,
                        },
                    },
                ),
                (
                    1.0,
                    GradientStop {
                        srgb: [1.0, 0.0, 0.0],
                        color: Color::Cmyk {
                            c: 0.0,
                            m: 1.0,
                            y: 1.0,
                            k: 0.0,
                            mode: CmykMode::Device,
                        },
                    },
                ),
            ],
        }];
        let mut bytes = chunk.clone();
        let applied = rewrite_gradient_shadings(
            &mut bytes,
            &gradients,
            None,
            GradientCmykTarget::DeviceRgb(naive),
        );
        assert_eq!(applied, 1, "one shading rewritten");
        let s = String::from_utf8(bytes).unwrap();
        assert!(s.contains("/ColorSpace /DeviceRGB"), "got:\n{s}");
        assert!(
            !s.contains("DeviceCMYK"),
            "no DeviceCMYK may survive under a non-CMYK intent; got:\n{s}"
        );
        // device-cmyk(1 0 0 0) → (0, 1, 1); device-cmyk(0 1 1 0) → (1, 0, 0).
        assert!(s.contains("/C0 [0 1 1]"), "C0 → inverted CMYK; got:\n{s}");
        assert!(s.contains("/C1 [1 0 0]"), "C1 → inverted CMYK; got:\n{s}");
        assert!(
            s.contains("/Range [0 1 0 1 0 1]") && !s.contains("/Range [0 1 0 1 0 1 0 1]"),
            "Range stays 3-component; got:\n{s}"
        );
    }

    /// Issue 452 — a fractional quadruple, so the RGB arm's numerals are
    /// distinguishable from the Issue 389 `r/255` approximation the
    /// shading arrived with. `device-cmyk(0.5 0.25 0 0)` inverts to
    /// `(0.5, 0.75, 1)`; the u8 approximation would have been
    /// `128/255 = 0.502`.
    #[test]
    fn issue452_rgb_arm_uses_the_emit_tier_grid_not_the_u8_approximation() {
        fn naive(c: f32, m: f32, y: f32, k: f32) -> (f32, f32, f32) {
            let inv_k = 1.0 - k;
            (
                ((1.0 - c) * inv_k * 1000.0).round() / 1000.0,
                ((1.0 - m) * inv_k * 1000.0).round() / 1000.0,
                ((1.0 - y) * inv_k * 1000.0).round() / 1000.0,
            )
        }
        let chunk = b"\n9 0 obj\n<<\n  /FunctionType 2\n  /Range [0 1 0 1 0 1]\n  /C0 [0.5019608 0.7529412 1]\n  /C1 [0 0 0]\n  /Domain [0 1]\n  /N 1\n>>\nendobj\n\n12 0 obj\n<<\n  /ShadingType 2\n  /ColorSpace [/ICCBased 13 0 R]\n  /Function 9 0 R\n>>\nendobj\n".to_vec();
        let gradients = vec![GradientRecovery {
            stops: vec![
                (
                    0.0,
                    GradientStop {
                        srgb: [0.501_960_8, 0.752_941_2, 1.0],
                        color: Color::Cmyk {
                            c: 0.5,
                            m: 0.25,
                            y: 0.0,
                            k: 0.0,
                            mode: CmykMode::Device,
                        },
                    },
                ),
                (
                    1.0,
                    GradientStop {
                        srgb: [0.0, 0.0, 0.0],
                        color: Color::Cmyk {
                            c: 0.0,
                            m: 0.0,
                            y: 0.0,
                            k: 1.0,
                            mode: CmykMode::Device,
                        },
                    },
                ),
            ],
        }];
        let mut bytes = chunk.clone();
        let applied = rewrite_gradient_shadings(
            &mut bytes,
            &gradients,
            None,
            GradientCmykTarget::DeviceRgb(naive),
        );
        assert_eq!(applied, 1);
        let s = String::from_utf8(bytes).unwrap();
        assert!(s.contains("/C0 [0.5 0.75 1]"), "got:\n{s}");
        assert!(s.contains("/C1 [0 0 0]"), "K=1 inverts to black; got:\n{s}");
    }

    /// Issue 432 — the rewrite is a strict no-op when the shading's
    /// `C0`/`C1` do not match any declared gradient (defensive: an
    /// ordinal/colour mismatch leaves the bytes untouched rather than
    /// recolouring the wrong shading).
    #[test]
    fn issue432_rewrite_no_match_is_byte_identical() {
        let chunk = b"\n9 0 obj\n<<\n  /FunctionType 2\n  /Range [0 1 0 1 0 1]\n  /C0 [0.5 0.5 0.5]\n  /C1 [0.2 0.2 0.2]\n  /Domain [0 1]\n  /N 1\n>>\nendobj\n\n12 0 obj\n<<\n  /ShadingType 2\n  /ColorSpace [/ICCBased 13 0 R]\n  /Function 9 0 R\n  /Coords [0 0 1 0]\n  /Extend [true true]\n>>\nendobj\n".to_vec();
        let gradients = vec![GradientRecovery {
            stops: vec![
                (
                    0.0,
                    GradientStop {
                        srgb: [0.0, 1.0, 1.0],
                        color: Color::Cmyk {
                            c: 1.0,
                            m: 0.0,
                            y: 0.0,
                            k: 0.0,
                            mode: CmykMode::Device,
                        },
                    },
                ),
                (
                    1.0,
                    GradientStop {
                        srgb: [1.0, 0.0, 0.0],
                        color: Color::Cmyk {
                            c: 0.0,
                            m: 1.0,
                            y: 1.0,
                            k: 0.0,
                            mode: CmykMode::Device,
                        },
                    },
                ),
            ],
        }];
        for target in [
            GradientCmykTarget::DeviceCmyk,
            GradientCmykTarget::DeviceRgb(|c, m, y, k| {
                let inv_k = 1.0 - k;
                ((1.0 - c) * inv_k, (1.0 - m) * inv_k, (1.0 - y) * inv_k)
            }),
        ] {
            let mut bytes = chunk.clone();
            let applied = rewrite_gradient_shadings(&mut bytes, &gradients, None, target);
            assert_eq!(applied, 0, "no shading matched ({target:?})");
            assert_eq!(
                bytes, chunk,
                "non-matching chunk must be byte-identical ({target:?})"
            );
        }
    }

    /// Issue 432 — empty gradient list short-circuits to a no-op.
    #[test]
    fn issue432_empty_gradients_is_no_op() {
        let chunk =
            b"12 0 obj\n<< /ShadingType 2 /ColorSpace [/ICCBased 13 0 R] >>\nendobj\n".to_vec();
        let mut bytes = chunk.clone();
        let applied =
            rewrite_gradient_shadings(&mut bytes, &[], None, GradientCmykTarget::DeviceCmyk);
        assert_eq!(applied, 0);
        assert_eq!(bytes, chunk);
    }
}
