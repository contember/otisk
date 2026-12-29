# English diagnostic bundle for otisk (SPECIFICATION.md §4.6).
#
# One entry per `DiagCode` variant. Keep the Fluent message id in
# kebab-case and matching `DiagCode::fluent_id`. Placeholders use
# Fluent's `{$arg}` syntax; the runtime supplies them through the
# `args: BTreeMap<String, String>` field of `Diagnostic`.
#
# Order mirrors the enum (`E0001` → `E0010`) to make audits easy.

parse-html = HTML parse failure at offset {$offset}: {$reason}.
parse-css = CSS parse error in rule {$rule}: {$reason}.
unknown-property = Unknown CSS property "{$name}" — declaration ignored.
font-not-found = Font "{$family}" was not found via the asset resolver; using fallback "{$fallback}".
font-fs-type-restricted = Font "{$family}" has OS/2.fsType=2 (Restricted License) and cannot be embedded.
resource-limit-exceeded = Resource limit "{$limit}" exceeded: {$detail}.
invalid-color = Invalid color value "{$value}" for property "{$property}".
percent-against-indefinite = Percentage on "{$property}" cannot be resolved against an indefinite containing block.
overflow-truncated = {$count} fragments were dropped past the page bottom margin.
empty-document = Document contains no renderable content; output is a blank page.
image-load-failed = Image "{$url}" could not be loaded: {$reason}.
svg-parse-error = SVG "{$url}" could not be parsed: {$reason}.
svg-font-load-error = SVG font family "{$family}" was not found in the engine's font database; usvg fell back.
svg-cmyk-color-dropped = SVG "{$url}" used a colour the engine cannot yet preserve (device-cmyk / color()); {$reason}.
target-counter-target-not-found = target-counter target id "{$id}" was not found; the folio renders as 0.
nested-table-in-inline-block = {$count} table(s) nested inside inline-block interiors were dropped; inline-block interiors lay out inline content only.
percent-edge-unsupported-context = {$count} box(es) declared a percent margin/padding in an inline, inline-block or table-internal context; the percent side resolved to 0 (percent edges resolve only on block-level boxes).
image-gray-profile-dropped = Image "{$url}" embeds a gray ICC profile without a parsable tone curve; samples were tagged sRGB without TRC conversion.
calc-unsupported-property = calc() on property "{$name}" is not supported — declaration ignored.
font-fallback-exhausted = Font fallback chain exhausted for U+{$codepoint} {$char} in font "{$font}"; the final PDF paints .notdef tofu for it.
ttc-face-index-defaulted = Font "{$family}" is a collection of {$count} faces but no #index was given; using face 0 — append a #index fragment to url() to select another.
color-profile-load-failed = Color profile "--{$name}" (src {$src}) could not be loaded: {$reason}; the named profile is unavailable and color(--{$name} …) will use its fallback color.
shadow-raster-limit-exceeded = Blurred box-shadow skipped: the rasterised bitmap would be {$width}×{$height} px, exceeding the {$max} px per-axis cap; the shadow is not painted.
preflight-findings = {$profile} self-preflight found {$count} failed rule(s) in the emitted file: {$rules}.
justification-fallback = Paragraph "{$excerpt}" has no feasible line break at the justification tolerance ({$mode}); its inter-word glue was clamped to the engine’s band, so an affected line stops short of the measure.
baseline-grid-page-shift = Page {$page}: the per-page @page top margin differs from the bare @page by {$declared} pt, which is not a whole number of the {$step} pt baseline grid step; the page was sunk by {$applied} pt instead so it stays in baseline register with its facing page.
font-dir-file-skipped = Font file "{$path}" in a registered font directory was skipped: {$reason}. It provisioned no family, so text that expected it is set in another face.
font-dir-no-families = Font directory "{$dir}" provisioned no families at all: none of its {$count} candidate font file(s) could be registered ({$detail}). Every page of this render is set in a fallback face.
mask-declaration-ignored = This CSS mask is not implemented: {$properties} on "{$element}" reached the cascade and was dropped, so the element renders unmasked and every part of it the mask was to cut away is still on the page. The engine paints every source kind it models — a raster "url(...)", a CSS gradient, an SVG used as an image and a same-document "url(#m)" <mask> element — in a stack of any depth, under any "mask-mode", any "mask-composite" operator and any "mask-clip" box. What is left is an <image> production it has no model for (image-set(), cross-fade(), element()) and a layer that declares no source at all; a stack is all-or-nothing, so one such layer un-paints the whole element. Give every layer a source the engine models, or pre-composite the mask into the asset — bake the alpha channel into the PNG / WebP, or flatten the masked artwork in the source file.
mask-source-uniformly-opaque = The CSS mask on "{$element}" cuts nothing away: with mask-mode: {$mode} the engine reads the {$channel} channel of "{$source}", and that channel is fully opaque on every pixel, so the mask artwork's own shape is ignored and only its placement rectangle removes anything. mask-mode's initial value match-source reads a raster image as alpha, never as brightness — a fully-opaque black-and-white PNG is a no-op here and in every browser. Declare mask-mode: luminance to key on the artwork's brightness, or reference a source whose alpha channel carries the shape.
pdf-image-rejected = A `<img src=…pdf>` source was refused, so the image is dropped and the page renders without it: {$reason}. The engine does read PDF — it places a page as vector, copying the source page into the output as a Form XObject rather than rasterising it, which is what keeps a brand manual's CMYK and spot inks intact — but only when the result can still claim the ISO profile the file declares. A placed page's fonts, colour spaces and transparency become the output's, and the engine's own self-preflight is a byte scan that never looks inside an XObject's resources, so nothing downstream would catch a source that breaks conformance. Refusing the image is the honest failure; shipping a file that claims PDF/X-4 and is not one is not.
stylesheet-link-ignored = The document links a stylesheet (`{$href}`) that is not loaded. A render reads the document's `<style>` elements and the `css` argument; pass this sheet's contents there if they are not already.
named-page-content-overflow = Page {$page}{$name}: text was set past the page's own size and is cut off. A document with named pages is laid out at the size of its largest named page; give this page content that fits it.
filter-blur-not-rasterised = Page {$page}: an element's filter: blur({$radius}pt) is drawn sharp in the PDF, because this build cannot rasterise it (no raster-preview feature) or its image would be over the {$max} px size cap.
