// otisk local patch: this file is not part of upstream.

//! What a converted piece costs whoever uses it.
//!
//! Masks, clip paths, patterns and filters are shared behind an `Arc`, so a
//! second use converts nothing. Every pass over the tree and every renderer
//! still walks the whole piece again. So each piece knows how deep and how
//! big it is with everything it refers to written out, and [`Cache::reuse`]
//! charges that at every use.
//!
//! [`Cache::reuse`]: super::converter::Cache::reuse

use std::sync::Arc;

use crate::filter::{Kind, Primitive};
use crate::{ClipPath, Fill, Group, ImageKind, Mask, Node, Paint, Path, Stroke, Text, TextSpan};

/// Units of work of an element. The smaller weights below are parts of it.
pub(crate) const ELEMENT: usize = 16;

/// Units of a use of a mask, clip path, pattern or filter, on top of what is
/// in it: a renderer makes a layer or an object of its own for each.
pub(crate) const REFERENCE: usize = 16 * ELEMENT;

/// Units of a character of text: a glyph and its outline.
pub(crate) const CHARACTER: usize = ELEMENT;

/// Units of `len` bytes that are copied: attributes, text, images.
pub(crate) fn bytes(len: usize) -> usize {
    len.div_ceil(16)
}

/// Units of `len` points of a path.
pub(crate) fn points(len: usize) -> usize {
    len.div_ceil(2)
}

/// The levels a piece nests and its units of work, everything it refers to
/// written out. The levels count as [`Cache::nest`] does.
///
/// [`Cache::nest`]: super::converter::Cache::nest
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Cost {
    pub(crate) levels: usize,
    pub(crate) size: usize,
}

impl Cost {
    /// Side by side.
    fn and(self, other: Self) -> Self {
        Self {
            levels: self.levels.max(other.levels),
            size: self.size.saturating_add(other.size),
        }
    }

    /// Inside something that takes a level and `size` units.
    fn within(self, size: usize) -> Self {
        Self {
            levels: self.levels + 1,
            size: self.size.saturating_add(size),
        }
    }

    /// Everything in `group`, without the group itself.
    pub(crate) fn content(group: &Group) -> Self {
        let children = group.children.iter().map(Self::node);
        children.fold(Self::default(), Self::and)
    }

    pub(crate) fn clip_path(root: &Group, linked: Option<&Arc<ClipPath>>) -> Self {
        let linked = linked.map_or(Self::default(), |clip| clip.cost.within(REFERENCE));
        Self::content(root).and(linked)
    }

    pub(crate) fn mask(root: &Group, linked: Option<&Arc<Mask>>) -> Self {
        let linked = linked.map_or(Self::default(), |mask| mask.cost.within(REFERENCE));
        Self::content(root).and(linked)
    }

    /// A filter whose primitives took `size` units to convert.
    pub(crate) fn filter(primitives: &[Primitive], size: usize) -> Self {
        let own = Self { levels: 0, size };
        primitives.iter().fold(own, |cost, primitive| {
            cost.and(match &primitive.kind {
                Kind::Image(image) => Self::content(&image.root).within(0),
                _ => Self::default(),
            })
        })
    }

    pub(crate) fn node(node: &Node) -> Self {
        match node {
            Node::Group(group) => Self::group(group),
            Node::Path(path) => Self::path(path),
            Node::Image(image) => match &image.kind {
                ImageKind::SVG(tree) => Self::content(&tree.root).within(ELEMENT),
                ImageKind::JPEG(data)
                | ImageKind::PNG(data)
                | ImageKind::GIF(data)
                | ImageKind::WEBP(data) => Self::default().within(ELEMENT + bytes(data.len())),
            },
            Node::Text(text) => Self::text(text),
        }
    }

    fn group(group: &Group) -> Self {
        let mut cost = Self::content(group);
        if let Some(clip) = &group.clip_path {
            cost = cost.and(clip.cost.within(REFERENCE));
        }
        if let Some(mask) = &group.mask {
            cost = cost.and(mask.cost.within(REFERENCE));
        }
        for filter in &group.filters {
            cost = cost.and(filter.cost.within(REFERENCE));
        }
        cost.within(ELEMENT + bytes(group.id.len()))
    }

    fn path(path: &Path) -> Self {
        Self::paints(path.fill.as_ref(), path.stroke.as_ref())
            .within(ELEMENT + bytes(path.id.len()) + points(path.data.len()))
    }

    fn text(text: &Text) -> Self {
        let spans = text.chunks.iter().flat_map(|chunk| &chunk.spans);
        spans
            .fold(Self::content(&text.flattened), |cost, span| {
                cost.and(Self::span(span))
            })
            .within(ELEMENT + bytes(text.id.len()))
    }

    /// A span of text, which owns a copy of its style.
    pub(crate) fn span(span: &TextSpan) -> Self {
        let decoration = &span.decoration;
        let styles = [
            &decoration.underline,
            &decoration.overline,
            &decoration.line_through,
        ];
        let families = span.font.families.iter();
        let own = Self {
            levels: 0,
            size: ELEMENT + bytes(families.map(|family| family.to_string().len()).sum()),
        };
        styles.into_iter().flatten().fold(
            own.and(Self::paints(span.fill.as_ref(), span.stroke.as_ref())),
            |cost, style| cost.and(Self::paints(style.fill.as_ref(), style.stroke.as_ref())),
        )
    }

    pub(crate) fn paints(fill: Option<&Fill>, stroke: Option<&Stroke>) -> Self {
        let fill = fill.map_or(Self::default(), |fill| Self::paint(&fill.paint));
        let stroke = stroke.map_or(Self::default(), |stroke| {
            let dashes = stroke.dasharray.as_ref().map_or(0, Vec::len);
            let paint = Self::paint(&stroke.paint);
            paint.and(Self {
                levels: 0,
                size: points(dashes),
            })
        });
        fill.and(stroke)
    }

    /// The use of a paint, its level included.
    pub(crate) fn paint(paint: &Paint) -> Self {
        let stops = |stops: usize| Self {
            levels: 0,
            size: stops,
        };
        match paint {
            Paint::Color(_) => Self::default(),
            Paint::LinearGradient(gradient) => stops(gradient.stops.len()),
            Paint::RadialGradient(gradient) => stops(gradient.stops.len()),
            Paint::Pattern(pattern) => pattern.cost.within(REFERENCE),
        }
    }
}
