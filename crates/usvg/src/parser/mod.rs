// Copyright 2018 the Resvg Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

mod clippath;
mod converter;
pub(crate) mod cost; // otisk local patch
mod filter;
mod image;
mod limits; // otisk local patch
mod marker;
mod mask;
mod options;
mod paint_server;
mod shapes;
mod style;
mod svgtree;
mod switch;
mod units;
mod use_node;

#[cfg(feature = "text")]
mod text;
#[cfg(feature = "text")]
pub(crate) use converter::Cache;
pub use image::{ImageHrefDataResolverFn, ImageHrefResolver, ImageHrefStringResolverFn};
// otisk local patch
pub use limits::{
    Limits, MAX_ELEMENT_DEPTH, MAX_NESTING, MAX_SELECTOR_COMBINATORS, MAX_UNPACKED, nests_too_deep,
};
pub use options::Options;
pub(crate) use svgtree::{AId, EId};

/// List of all errors.
#[derive(Clone, Debug)]
pub enum Error {
    /// Only UTF-8 content are supported.
    NotAnUtf8Str,

    /// Compressed SVG must use the GZip algorithm.
    MalformedGZip,

    /// We do not allow SVG with more than 1_000_000 elements for security reasons.
    ElementsLimitReached,

    /// otisk local patch: the SVG nests deeper than [`MAX_NESTING`] or
    /// [`MAX_ELEMENT_DEPTH`], or its elements refer to each other in a loop.
    NestingLimitReached,

    /// otisk local patch: a selector has more than
    /// [`MAX_SELECTOR_COMBINATORS`].
    SelectorLimitReached,

    /// otisk local patch: a gzipped SVG unpacks to more than
    /// [`MAX_UNPACKED`] bytes.
    UnpackedLimitReached,

    /// SVG doesn't have a valid size.
    ///
    /// Occurs when width and/or height are <= 0.
    ///
    /// Also occurs if width, height and viewBox are not set.
    InvalidSize,

    /// Failed to parse an SVG data.
    ParsingFailed(roxmltree::Error),
}

impl From<roxmltree::Error> for Error {
    fn from(e: roxmltree::Error) -> Self {
        Error::ParsingFailed(e)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match *self {
            Error::NotAnUtf8Str => {
                write!(f, "provided data has not an UTF-8 encoding")
            }
            Error::MalformedGZip => {
                write!(f, "provided data has a malformed GZip content")
            }
            Error::ElementsLimitReached => {
                write!(f, "the maximum number of SVG elements has been reached")
            }
            Error::NestingLimitReached => {
                write!(
                    f,
                    "the SVG nests more than {MAX_NESTING} levels, what its elements refer to \
                     included, or refers to itself in a loop"
                )
            }
            Error::UnpackedLimitReached => {
                write!(
                    f,
                    "a gzipped SVG unpacks to more than {} MiB",
                    MAX_UNPACKED >> 20
                )
            }
            Error::SelectorLimitReached => {
                write!(
                    f,
                    "a selector in an SVG <style> has more than {MAX_SELECTOR_COMBINATORS} combinators"
                )
            }
            Error::InvalidSize => {
                write!(f, "SVG has an invalid size")
            }
            Error::ParsingFailed(ref e) => {
                write!(f, "SVG data parsing failed cause {}", e)
            }
        }
    }
}

impl Error {
    /// otisk local patch: whether the SVG was refused for a limit.
    pub fn is_limit(&self) -> bool {
        matches!(
            self,
            Error::ElementsLimitReached
                | Error::NestingLimitReached
                | Error::SelectorLimitReached
                | Error::UnpackedLimitReached
        )
    }
}

impl std::error::Error for Error {}

pub(crate) trait OptionLog {
    fn log_none<F: FnOnce()>(self, f: F) -> Self;
}

impl<T> OptionLog for Option<T> {
    #[inline]
    fn log_none<F: FnOnce()>(self, f: F) -> Self {
        self.or_else(|| {
            f();
            None
        })
    }
}

impl crate::Tree {
    /// Parses `Tree` from an SVG data.
    ///
    /// Can contain an SVG string or a gzip compressed data.
    pub fn from_data(data: &[u8], opt: &Options) -> Result<Self, Error> {
        if data.starts_with(&[0x1f, 0x8b]) {
            let data = decompress_svgz(data)?;
            // otisk local patch: an SVG image inside an SVG counts at every
            // use, as other data does.
            opt.limits.start();
            opt.limits.charge(cost::bytes(data.len()))?;
            let text = std::str::from_utf8(&data).map_err(|_| Error::NotAnUtf8Str)?;
            Self::from_str(text, opt)
        } else {
            let text = std::str::from_utf8(data).map_err(|_| Error::NotAnUtf8Str)?;
            Self::from_str(text, opt)
        }
    }

    /// Similar to the `from_data` method, except that it ignores all `image` elements linking to
    /// external files, as required by the SVG specification when SVG files are loaded
    /// for `<image href="..." />` tags.
    pub fn from_data_nested(data: &[u8], opt: &Options) -> Result<Self, Error> {
        let nested_opt = Options {
            resources_dir: None,
            dpi: opt.dpi,
            font_size: opt.font_size,
            languages: opt.languages.clone(),
            shape_rendering: opt.shape_rendering,
            text_rendering: opt.text_rendering,
            image_rendering: opt.image_rendering,
            default_size: opt.default_size,
            image_href_resolver: ImageHrefResolver {
                resolve_data: Box::new(|a, b, c| (opt.image_href_resolver.resolve_data)(a, b, c)),
                // External images should be ignored.
                resolve_string: Box::new(|_, _| None),
            },
            // In the referenced SVG, we start with the unmodified user-provided
            // fontdb, not the one from the cache.
            #[cfg(feature = "text")]
            fontdb: opt.fontdb.clone(),
            // Can't clone the resolver, so we create a new one that forwards to it.
            #[cfg(feature = "text")]
            font_resolver: crate::FontResolver {
                select_font: Box::new(|font, db| (opt.font_resolver.select_font)(font, db)),
                select_fallback: Box::new(|c, used_fonts, db| {
                    (opt.font_resolver.select_fallback)(c, used_fonts, db)
                }),
            },
            // otisk local patch: the levels of a nested SVG count on.
            limits: opt.limits.clone(),
            ..Options::default()
        };

        Self::from_data(data, &nested_opt)
    }

    /// Parses `Tree` from an SVG string.
    pub fn from_str(text: &str, opt: &Options) -> Result<Self, Error> {
        // otisk local patch: before `roxmltree`, which recurses over elements.
        if nests_too_deep(text) {
            return Err(Error::NestingLimitReached);
        }

        let xml_opt = roxmltree::ParsingOptions {
            allow_dtd: true,
            ..Default::default()
        };

        let doc =
            roxmltree::Document::parse_with_options(text, xml_opt).map_err(Error::ParsingFailed)?;

        Self::from_xmltree(&doc, opt)
    }

    /// Parses `Tree` from `roxmltree::Document`.
    pub fn from_xmltree(doc: &roxmltree::Document, opt: &Options) -> Result<Self, Error> {
        // otisk local patch: the limits count from here on.
        opt.limits.start();
        let doc =
            svgtree::Document::parse_tree(doc, opt.style_sheet.as_deref(), opt.limits.clone())?;
        self::converter::convert_doc(&doc, opt)
    }
}

/// Decompresses an SVGZ file.
///
/// otisk local patch: one of at most [`MAX_UNPACKED`] bytes, however little
/// it takes packed.
pub fn decompress_svgz(data: &[u8]) -> Result<Vec<u8>, Error> {
    use std::io::Read;

    let mut decoder = flate2::read::GzDecoder::new(data).take(MAX_UNPACKED as u64 + 1);
    let mut decoded = Vec::with_capacity(data.len().saturating_mul(2).min(MAX_UNPACKED));
    decoder
        .read_to_end(&mut decoded)
        .map_err(|_| Error::MalformedGZip)?;
    if decoded.len() > MAX_UNPACKED {
        return Err(Error::UnpackedLimitReached);
    }
    Ok(decoded)
}

#[inline]
pub(crate) fn f32_bound(min: f32, val: f32, max: f32) -> f32 {
    debug_assert!(min.is_finite());
    debug_assert!(val.is_finite());
    debug_assert!(max.is_finite());

    if val > max {
        max
    } else if val < min {
        min
    } else {
        val
    }
}
