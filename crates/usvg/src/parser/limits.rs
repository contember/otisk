// otisk local patch: this file is not part of upstream.

//! Limits on what an SVG may make the parser do.
//!
//! The XML parser, the parser here and every renderer of a [`Tree`] recurse
//! over nested elements, and the conversion also recurses from an element
//! into the ones it refers to. Counting where the conversion itself recurses
//! means that nothing can be missed and nothing that is not converted counts:
//! a loop of references is simply nesting that does not end.
//!
//! [`Tree`]: crate::Tree

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use super::Error;
use super::converter::Cache;
use super::cost::{Cost, ELEMENT, REFERENCE};

/// Levels the elements of the text may nest, and levels the conversion may
/// nest: elements, the masks, clip paths, patterns, markers and filters they
/// refer to, and SVG images inside the SVG.
///
/// The smallest stack bounds it: a level takes up to about 15 KiB in an
/// unoptimised build, and a spawned thread has 2 MiB.
pub const MAX_NESTING: usize = 64;

/// Levels the elements may nest once every `use` is replaced by what it links
/// to. More than [`MAX_NESTING`], since not every element is converted and a
/// `use` takes a level or two of its own.
pub const MAX_ELEMENT_DEPTH: usize = 2 * MAX_NESTING;

/// Combinators a selector of a `<style>` element may have. Matching recurses
/// once per combinator.
pub const MAX_SELECTOR_COMBINATORS: usize = 256;

/// Links of a chain of `href` that are followed for the attributes a paint
/// server or a filter takes over. What is beyond counts as absent.
pub(crate) const MAX_HREF_LINKS: usize = 256;

/// Bytes a gzipped SVG may unpack to, the outermost one or an image inside.
/// Gzip packs a thousand bytes into one, so the packed size bounds nothing.
pub const MAX_UNPACKED: usize = 64 << 20;

/// Units of work one SVG may take, those of a million elements. What is used
/// again counts again, so references that fan out, which multiply without
/// nesting deep, reach it. See [`cost`] for the units.
///
/// [`cost`]: super::cost
const MAX_WORK: usize = 1_000_000 * ELEMENT;

/// How far the conversion of an SVG has come towards its limits.
///
/// The SVG images inside it, and the SVG glyphs of its texts, count on from
/// there, because their options share this. Atomic only because options are
/// `Sync`: one SVG is converted on one thread, and two at once must not
/// share it.
#[derive(Debug, Default)]
pub struct Limits {
    level: AtomicUsize,
    work: AtomicUsize,
    refused_image: AtomicBool,
}

impl Limits {
    /// Whether an SVG image was left out for a limit since the last call.
    pub fn take_refused_image(&self) -> bool {
        self.refused_image.swap(false, Ordering::Relaxed)
    }

    pub(crate) fn refuse_image(&self) {
        self.refused_image.store(true, Ordering::Relaxed);
    }

    /// Start an SVG, which is the outermost one unless a level is open.
    pub(crate) fn start(&self) {
        if self.level.load(Ordering::Relaxed) == 0 {
            self.work.store(0, Ordering::Relaxed);
        }
    }

    pub(crate) fn charge(&self, units: usize) -> Result<(), Error> {
        let work = self.work.load(Ordering::Relaxed).saturating_add(units);
        self.work.store(work, Ordering::Relaxed);
        if work > MAX_WORK {
            return Err(Error::ElementsLimitReached);
        }
        Ok(())
    }

    /// Whether `levels` more fit where the conversion is.
    fn fits(&self, levels: usize) -> Result<(), Error> {
        if self.level.load(Ordering::Relaxed) + levels > MAX_NESTING {
            return Err(Error::NestingLimitReached);
        }
        Ok(())
    }

    fn enter(&self) -> Result<(), Error> {
        self.charge(ELEMENT)?;
        self.fits(1)?;
        self.level.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn leave(&self) {
        self.level.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Cache {
    /// Run `convert` one level deeper. `None` past a limit and from then on:
    /// the SVG is refused as a whole, so the rest need not be converted.
    pub(crate) fn nest<T>(&mut self, convert: impl FnOnce(&mut Self) -> Option<T>) -> Option<T> {
        if self.refused.is_some() {
            return None;
        }
        if let Err(e) = self.limits.enter() {
            self.refused = Some(e);
            return None;
        }
        let converted = convert(self);
        self.limits.leave();
        if self.refused.is_some() {
            return None;
        }
        converted
    }

    /// [`Self::nest`] for the mask, clip path, pattern or filter an element
    /// refers to, converted now or [`Self::reuse`]d.
    pub(crate) fn refer<T>(&mut self, convert: impl FnOnce(&mut Self) -> Option<T>) -> Option<T> {
        self.charge(REFERENCE)?;
        self.nest(convert)
    }

    /// Use a converted piece where the conversion is. It converts nothing,
    /// but counts as if it did.
    pub(crate) fn reuse(&mut self, cost: Cost) -> Option<()> {
        self.charge(cost.size)?;
        let fits = self.limits.fits(cost.levels);
        fits.map_err(|e| self.refuse(e)).ok()
    }

    /// Count work that nests nothing. `None` as in [`Self::nest`].
    pub(crate) fn charge(&mut self, units: usize) -> Option<()> {
        if self.refused.is_some() {
            return None;
        }
        let charged = self.limits.charge(units);
        charged.map_err(|e| self.refuse(e)).ok()
    }

    pub(crate) fn refuse(&mut self, e: Error) {
        self.refused.get_or_insert(e);
    }
}

/// Whether a selector has more than [`MAX_SELECTOR_COMBINATORS`] combinators.
///
/// `simplecss` shows them only in the selector's text, where they are the
/// runs of spaces, `>` and `+` outside of an attribute's brackets.
pub(crate) fn has_too_many_combinators(selector: &simplecss::Selector) -> bool {
    let mut combinators = 0;
    let mut in_attribute = false;
    let mut in_run = false;
    for c in selector.to_string().chars() {
        match c {
            '[' => in_attribute = true,
            ']' => in_attribute = false,
            _ => {}
        }
        let in_combinator = !in_attribute && matches!(c, ' ' | '>' | '+');
        if in_combinator && !in_run {
            combinators += 1;
        }
        in_run = in_combinator;
    }
    combinators > MAX_SELECTOR_COMBINATORS
}

/// Whether the elements of an XML text nest deeper than [`MAX_NESTING`]. Such
/// a text must not be given to `roxmltree`, which recurses over them.
///
/// Reads as the parser does: up to the first error in the text, the depth
/// found is never less than what the parser recurses to.
pub fn nests_too_deep(xml: &str) -> bool {
    element_depth(xml) > MAX_NESTING
}

/// Entities within entities that `roxmltree` follows.
const ENTITY_DEPTH: usize = 10;

fn element_depth(xml: &str) -> usize {
    let mut rest = xml.strip_prefix('\u{feff}').unwrap_or(xml);
    let mut in_entities = 0;
    loop {
        rest = rest.trim_start();
        if let Some(after) = skip_misc(rest) {
            rest = after;
        } else if let Some(doctype) = rest.strip_prefix("<!DOCTYPE") {
            (in_entities, rest) = entities(doctype);
        } else {
            break;
        }
    }
    in_content(rest) + ENTITY_DEPTH * in_entities
}

/// The text after the first `end`.
fn after<'a>(text: &'a str, end: &str) -> &'a str {
    text.split_once(end).map_or("", |(_, rest)| rest)
}

/// Skip a comment or a processing instruction.
fn skip_misc(text: &str) -> Option<&str> {
    if let Some(comment) = text.strip_prefix("<!--") {
        return Some(after(comment, "-->"));
    }
    text.strip_prefix("<?").map(|rest| after(rest, "?>"))
}

/// Skip to the end of what `text` starts in, a declaration or a tag, which is
/// the first of `ends` outside of quotes. Calls `quoted` for each quoted
/// text. Returns the end found too.
fn skip_quoting<'a>(
    text: &'a str,
    ends: &[char],
    mut quoted: impl FnMut(&'a str),
) -> (&'a str, char) {
    let mut rest = text;
    while let Some(at) = rest.find(|c| c == '"' || c == '\'' || ends.contains(&c)) {
        let found = &rest[at..];
        let end = char::from(found.as_bytes()[0]);
        rest = &found[1..];
        if ends.contains(&end) {
            return (rest, end);
        }
        let (value, after) = rest.split_once(end).unwrap_or((rest, ""));
        quoted(value);
        rest = after;
    }
    ("", '>')
}

/// The deepest value of an entity the document type declares, and the text
/// after the declaration.
fn entities(doctype: &str) -> (usize, &str) {
    let (mut rest, end) = skip_quoting(doctype, &['[', '>'], |_| {});
    let mut deepest = 0;
    while end == '[' && !rest.is_empty() {
        rest = rest.trim_start();
        if let Some(after) = skip_misc(rest) {
            rest = after;
        } else if let Some(entity) = rest.strip_prefix("<!ENTITY") {
            rest = skip_quoting(entity, &['>'], |value| {
                deepest = deepest.max(in_content(value));
            })
            .0;
        } else if let Some(end) = rest.strip_prefix(']') {
            return (deepest, after(end, ">"));
        } else {
            rest = after(rest, ">");
        }
    }
    (deepest, rest)
}

fn in_content(content: &str) -> usize {
    let mut rest = content;
    let (mut depth, mut deepest) = (0_usize, 0);
    while let Some(at) = rest.find('<') {
        rest = &rest[at..];
        if let Some(after) = skip_misc(rest) {
            rest = after;
        } else if let Some(cdata) = rest.strip_prefix("<![CDATA[") {
            rest = after(cdata, "]]>");
        } else if rest.starts_with("</") {
            depth = depth.saturating_sub(1);
            rest = after(rest, ">");
        } else {
            let (after, _) = skip_quoting(&rest[1..], &['>'], |_| {});
            let tag = &rest[..rest.len() - after.len()];
            deepest = deepest.max(depth + 1);
            if !tag.ends_with("/>") {
                depth += 1;
            }
            rest = after;
        }
    }
    deepest
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Options, Tree};

    #[test]
    fn elements_count_as_the_xml_parser_reads_them() {
        for (xml, depth) in [
            ("<a><b/><b/><b></b></a>", 2),
            ("<a x='/>' y=\"</a>\"><b z='>'><c/></b></a>", 3),
            (
                "<?xml version='1.0'?><!-- <x><x> --><a><!-- </a> --><b/></a>",
                2,
            ),
            ("<a><![CDATA[</a></a>]]><b><c/></b></a>", 3),
            ("\u{feff}<!DOCTYPE a><a><b/></a>", 2),
            (
                "<!DOCTYPE a PUBLIC \"[\" '>' [ <!ELEMENT a '<!--'> ]><a><b/></a>",
                2,
            ),
            (
                "<!DOCTYPE a [<!-- ]> --><!ENTITY n 'http://x'> ] ><a><b/></a>",
                2,
            ),
            ("<!DOCTYPE a [<!ENTITY e ']><b><c/></b>'>]><a>&e;</a>", 21),
            ("<a", 1),
            ("not xml", 0),
        ] {
            assert_eq!(element_depth(xml), depth, "{xml}");
        }
    }

    fn parse(body: &str) -> Result<Tree, Error> {
        let svg =
            format!("<svg xmlns='http://www.w3.org/2000/svg' width='9' height='9'>{body}</svg>");
        Tree::from_str(&svg, &Options::default())
    }

    #[test]
    fn nesting_is_refused_past_the_limit() {
        // The `<svg>` and the `<rect>` are two of the levels.
        let groups = |levels: usize| {
            let (open, close) = ("<g>".repeat(levels - 2), "</g>".repeat(levels - 2));
            parse(&format!("{open}<rect width='9' height='9'/>{close}"))
        };
        assert!(groups(MAX_NESTING).is_ok());
        for levels in [MAX_NESTING + 1, MAX_ELEMENT_DEPTH + 1, 100_000] {
            assert!(matches!(groups(levels), Err(Error::NestingLimitReached)));
        }
    }

    /// Every mask holds two shapes with the next mask, so each doubles the
    /// work, within the limit on nesting.
    fn fan_out() -> String {
        let masks: String = (0..25)
            .map(|i| {
                let shape = format!("<rect width='9' height='9' mask='url(#m{})'/>", i + 1);
                format!("<mask id='m{i}'>{shape}{shape}</mask>")
            })
            .collect();
        format!(
            "{masks}<mask id='m25'><rect width='9' height='9' fill='red'/></mask>\
             <rect width='9' height='9' mask='url(#m0)'/>"
        )
    }

    #[test]
    fn references_that_fan_out_are_refused() {
        assert!(matches!(
            parse(&fan_out()),
            Err(Error::ElementsLimitReached)
        ));
    }

    /// `font` with `svg` for its glyph `glyph`: one more table, `SVG `.
    #[cfg(feature = "text")]
    fn font_with_svg_glyph(font: &[u8], glyph: u16, svg: &str) -> Vec<u8> {
        let (header, rest) = font.split_at(12);
        let count = u16::from_be_bytes([header[4], header[5]]);
        let (records, data) = rest.split_at(usize::from(count) * 16);

        let mut table = Vec::new();
        table.extend(0_u16.to_be_bytes()); // version
        table.extend(10_u32.to_be_bytes()); // offset of the list
        table.extend(0_u32.to_be_bytes());
        table.extend(1_u16.to_be_bytes()); // records in the list
        table.extend(glyph.to_be_bytes());
        table.extend(glyph.to_be_bytes());
        table.extend(14_u32.to_be_bytes()); // offset in the list
        table.extend((svg.len() as u32).to_be_bytes());
        table.extend(svg.as_bytes());

        let mut directory: Vec<Vec<u8>> = records
            .chunks(16)
            .map(|record| {
                let offset = u32::from_be_bytes(record[8..12].try_into().unwrap()) + 16;
                [&record[..8], &offset.to_be_bytes(), &record[12..]].concat()
            })
            .collect();
        let mut record = b"SVG \0\0\0\0".to_vec();
        record.extend((font.len() as u32 + 16).to_be_bytes());
        record.extend((table.len() as u32).to_be_bytes());
        directory.push(record);
        directory.sort();

        let count = (count + 1).to_be_bytes();
        let header = [&header[..4], &count, &header[6..]].concat();
        [header, directory.concat(), data.to_vec(), table].concat()
    }

    /// A glyph that is an SVG counts towards the limits of the document, and
    /// so does every use of it.
    #[cfg(feature = "text")]
    #[test]
    fn svg_glyphs_share_the_limits_of_the_document() {
        let font = concat!(env!("CARGO_MANIFEST_DIR"), "/../otisk-text/assets/font.ttf");
        let font = std::fs::read(font).expect("the font");
        let face = rustybuzz::ttf_parser::Face::parse(&font, 0).expect("a face");
        let glyph = face.glyph_index('x').expect("a glyph").0;

        let convert = |glyph_body: &str, text: &str| {
            let svg = format!("<svg xmlns='http://www.w3.org/2000/svg'>{glyph_body}</svg>");
            let mut options = Options::default();
            let fonts = options.fontdb_mut();
            fonts.load_font_data(font_with_svg_glyph(&font, glyph, &svg));
            let family = fonts.faces().next().expect("a face").families[0].0.clone();
            let svg = format!(
                "<svg xmlns='http://www.w3.org/2000/svg' width='9' height='9'>\
                 <text font-family='{family}' y='9'>{text}</text></svg>"
            );
            let tree = Tree::from_str(&svg, &options);
            tree.map(|_| options.limits.work.load(Ordering::Relaxed))
        };

        let rects = "<rect width='9' height='9'/>".repeat(100);
        let uses = |uses: usize| convert(&rects, &"x".repeat(uses)).expect("it converts");
        for (more, fewer) in [(2, 1), (3, 2)] {
            assert!(uses(more) - uses(fewer) >= 100 * ELEMENT);
        }
        assert!(matches!(
            convert(&fan_out(), "x"),
            Err(Error::ElementsLimitReached)
        ));
        // The glyph alone is within the limit, the text takes it over.
        let levels = MAX_NESTING - 2;
        let deep = format!("{}{rects}{}", "<g>".repeat(levels), "</g>".repeat(levels));
        assert!(parse(&deep).is_ok());
        assert!(matches!(
            convert(&deep, "x"),
            Err(Error::NestingLimitReached)
        ));
    }

    /// The work it takes to convert `body`.
    fn work(body: &str) -> usize {
        let options = Options::default();
        let svg = format!(
            "<svg xmlns='http://www.w3.org/2000/svg' xmlns:xlink='http://www.w3.org/1999/xlink' \
             width='9' height='9'>{body}</svg>"
        );
        Tree::from_str(&svg, &options).expect("the SVG converts");
        options.limits.work.load(Ordering::Relaxed)
    }

    /// Converted again or taken from the cache, a piece counts whole.
    #[test]
    fn every_use_counts_what_it_uses() {
        let rects = "<rect width='1' height='1'/>".repeat(100);
        let text = "x".repeat(100 * 16 * ELEMENT);
        let stops: String = (0..100 * ELEMENT)
            .map(|i| format!("<stop offset='{}'/>", i as f32 / 2000.0))
            .collect();
        let gradient = format!("<linearGradient id='g'>{stops}</linearGradient>");
        for (name, defs, using) in [
            (
                "clip path",
                format!("<clipPath id='a'>{rects}</clipPath>"),
                "<rect width='9' height='9' clip-path='url(#a)'/>",
            ),
            (
                "mask",
                format!(
                    "<mask id='a' maskUnits='userSpaceOnUse' width='9' height='9'>{rects}</mask>"
                ),
                "<rect width='9' height='9' mask='url(#a)'/>",
            ),
            (
                "mask of the bounding box",
                format!("<mask id='a'>{rects}</mask>"),
                "<rect width='9' height='9' mask='url(#a)'/>",
            ),
            (
                "pattern",
                format!(
                    "<pattern id='a' patternUnits='userSpaceOnUse' width='9' height='9'>\
                     {rects}</pattern>"
                ),
                "<rect width='9' height='9' fill='url(#a)'/>",
            ),
            (
                "pattern of the bounding box",
                format!("<pattern id='a' width='1' height='1'>{rects}</pattern>"),
                "<rect width='9' height='9' stroke='url(#a)'/>",
            ),
            (
                "pattern from the context",
                format!(
                    "<pattern id='a' patternUnits='userSpaceOnUse' width='9' height='9'>\
                     {rects}</pattern><rect id='b' width='9' height='9' fill='context-fill'/>"
                ),
                "<use xlink:href='#b' fill='url(#a)'/>",
            ),
            (
                "filter",
                format!(
                    "<filter id='a' filterUnits='userSpaceOnUse' width='9' height='9'>{}</filter>",
                    "<feOffset dx='1'/>".repeat(100)
                ),
                "<rect width='9' height='9' filter='url(#a)'/>",
            ),
            (
                "filter of the bounding box",
                format!(
                    "<filter id='a'>{}</filter>",
                    "<feOffset dx='1'/>".repeat(100)
                ),
                "<rect width='9' height='9' filter='url(#a)'/>",
            ),
            (
                "filter with an image",
                format!(
                    "<g id='b'>{rects}</g><filter id='a' filterUnits='userSpaceOnUse' \
                     width='9' height='9'><feImage xlink:href='#b'/></filter>"
                ),
                "<rect width='9' height='9' filter='url(#a)'/>",
            ),
            (
                "gradient",
                gradient.clone(),
                "<rect width='9' height='9' fill='url(#g)'/>",
            ),
            (
                "path",
                format!("<path id='a' d='M0 0{}'/>", "H9V9".repeat(100 * ELEMENT)),
                "<use xlink:href='#a'/>",
            ),
            (
                "text that is not shown",
                format!("<text id='a'>{text}</text>"),
                "<defs><use xlink:href='#a'/></defs>",
            ),
            (
                "text",
                format!("<text id='a'>{}</text>", "x".repeat(100)),
                "<use xlink:href='#a'/>",
            ),
            (
                "text placed by the character",
                format!("{gradient}<text id='a' fill='url(#g)' x='1 2 3'>xyz</text>"),
                "<use xlink:href='#a'/>",
            ),
        ] {
            let uses = |uses: usize| work(&format!("<defs>{defs}</defs>{}", using.repeat(uses)));
            // The first use may take less: a copy is made only to share.
            let (second, third) = (uses(2) - uses(1), uses(3) - uses(2));
            for (use_, units) in [("second", second), ("third", third)] {
                assert!(units >= 100 * ELEMENT, "{name}: {units} in the {use_} use");
            }
        }
    }

    /// Converted from the innermost one outwards, no conversion nests, and
    /// yet the last piece holds all the others.
    #[test]
    fn what_is_used_again_counts_with_its_depth() {
        let units = "width='9' height='9'";
        for (element, property, attributes) in [
            ("clipPath", "clip-path", String::new()),
            (
                "mask",
                "mask",
                format!("maskUnits='userSpaceOnUse' {units}"),
            ),
            (
                "pattern",
                "fill",
                format!("patternUnits='userSpaceOnUse' {units}"),
            ),
        ] {
            let chain = |links: usize| {
                let mut body = String::new();
                let mut inner = String::new();
                for i in 0..links {
                    let outer = format!("{property}='url(#k{i})'");
                    body += &format!(
                        "<{element} id='k{i}' {attributes}><rect {units} {inner}/></{element}>\
                         <rect {units} {outer}/>"
                    );
                    inner = outer;
                }
                parse(&body).map(|_| ())
            };
            assert!(chain(20).is_ok(), "{element}");
            let refused = chain(200);
            assert!(
                matches!(refused, Err(Error::NestingLimitReached)),
                "{element}: {refused:?}"
            );
        }
    }

    /// Every tspan is a level, with the pattern that paints it on top.
    #[test]
    fn tspans_nest_like_elements() {
        let text = |tspans: usize| {
            let pattern = "<pattern id='p' width='9' height='9' patternUnits='userSpaceOnUse'>\
                           <rect width='9' height='9'/></pattern>";
            let (open, close) = ("<tspan>".repeat(tspans), "</tspan>".repeat(tspans));
            parse(&format!(
                "{pattern}<text fill='url(#p)'>{open}x{close}</text>"
            ))
        };
        // `<svg>`, `<text>`, the pattern and what is in it.
        assert!(text(MAX_NESTING - 4).is_ok());
        assert!(matches!(
            text(MAX_NESTING - 3),
            Err(Error::NestingLimitReached)
        ));
    }

    /// A gzipped SVG of a rectangle and `spaces` spaces.
    fn gzipped(spaces: usize) -> Vec<u8> {
        use std::io::{Read, Write};

        let svg = "<svg xmlns='http://www.w3.org/2000/svg' width='9' height='9'>\
                   <rect width='9' height='9'/>";
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gzip.write_all(svg.as_bytes()).unwrap();
        std::io::copy(&mut std::io::repeat(b' ').take(spaces as u64), &mut gzip).unwrap();
        gzip.write_all(b"</svg>").unwrap();
        gzip.finish().unwrap()
    }

    fn gzipped_image(spaces: usize) -> String {
        use base64::Engine;

        let data = base64::engine::general_purpose::STANDARD.encode(gzipped(spaces));
        format!("<image width='9' height='9' xlink:href='data:image/svg+xml;base64,{data}'/>")
    }

    #[test]
    fn a_gzipped_svg_that_unpacks_to_too_much_is_refused() {
        let bomb = gzipped(MAX_UNPACKED);
        assert!(bomb.len() < MAX_UNPACKED / 100);
        assert!(matches!(
            Tree::from_data(&bomb, &Options::default()),
            Err(Error::UnpackedLimitReached)
        ));

        // What is past the ceiling is not unpacked: the end is missing here,
        // and nothing gets far enough to notice.
        let cut = &gzipped(2 * MAX_UNPACKED);
        assert!(matches!(
            super::super::decompress_svgz(&cut[..cut.len() * 3 / 4]),
            Err(Error::UnpackedLimitReached)
        ));

        // Inside another SVG only the image is left out.
        let options = Options::default();
        let svg = format!(
            "<svg xmlns='http://www.w3.org/2000/svg' xmlns:xlink='http://www.w3.org/1999/xlink' \
             width='9' height='9'><rect width='9' height='9'/>{}</svg>",
            gzipped_image(MAX_UNPACKED)
        );
        let tree = Tree::from_str(&svg, &options).expect("the outer SVG converts");
        assert_eq!(tree.root().children().len(), 1);
        assert!(options.limits.take_refused_image());
    }

    /// Below the ceiling the unpacked bytes count, at every use.
    #[test]
    fn a_gzipped_svg_counts_by_what_it_unpacks_to() {
        let unpacked = 1 << 20;
        let image = gzipped_image(unpacked);
        let (one, two) = (work(&image), work(&image.repeat(2)));
        assert!(one >= crate::parser::cost::bytes(unpacked));
        assert!(two - one >= crate::parser::cost::bytes(unpacked));
    }

    /// The same options serve one SVG after another.
    #[test]
    fn a_refusal_leaves_nothing_behind() {
        let options = Options::default();
        let svg = |levels: usize| {
            format!(
                "<svg xmlns='http://www.w3.org/2000/svg' width='9' height='9'>\
                 {}<rect width='9' height='9'/>{}</svg>",
                "<g>".repeat(levels - 2),
                "</g>".repeat(levels - 2)
            )
        };
        for _ in 0..3 {
            assert!(Tree::from_str(&svg(MAX_NESTING + 1), &options).is_err());
            assert!(Tree::from_str(&svg(MAX_NESTING), &options).is_ok());
        }
    }

    #[test]
    fn the_default_resolver_reads_no_files() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/lib.rs");
        assert!(std::path::Path::new(path).exists());
        let resolver = crate::ImageHrefResolver::default();
        assert!((resolver.resolve_string)(path, &Options::default()).is_none());
    }
}
