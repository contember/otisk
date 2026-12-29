//! The stylesheets a render reads.
//!
//! A render reads every `<style>` element of the document, in tree order,
//! and then the `css` argument. The argument comes last, so on equal
//! specificity the caller's sheet wins over the document's, the way an
//! extra stylesheet handed to a print engine overrides the document.
//!
//! The sheets go to [`parse_stylesheets_with_resolver`] as separate
//! top-level sheets: their rules are concatenated in that order, one
//! custom-property harvest spans all of them (so `var()` in `css` sees a
//! `--x` a `<style>` block declares), and an `@import`ed file is included
//! once per render, at its first position. A `<style media="…">` block is
//! left out when its media list names only non-print types (`screen`,
//! `speech`, …), as `@media screen` is. A list with no media type at all,
//! such as `(min-width: 900px)`, applies: media features are not
//! evaluated yet (#177). A document without `<style>` parses exactly as
//! `css` alone.
//!
//! Skipped: `<style>` in the SVG namespace (the SVG renderer applies those
//! to its own subtree), `<style>` inside `<template>`, and a `type` other
//! than `text/css`. A browser applies a `<style>` inside inline `<svg>` to
//! the whole document; this engine keeps it to the SVG.
//!
//! `<link rel="stylesheet">` is not fetched; it raises
//! `W0040 StylesheetLinkIgnored` instead (see that code's documentation),
//! unless a browser would not print it either (`alternate`, `disabled`, a
//! `media` list that does not apply, no `href`).

use std::collections::BTreeMap;

use crate::asset::AssetResolver;
use crate::diag::{emit_capped, DiagCode, Diagnostic, LocaleBundle, PER_CODE_DIAGNOSTIC_CAP};
use crate::dom::{Document, Node, NodeId, NodeKind};
use crate::style::css::nesting::{nests_too_deep, MAX_CSS_NESTING, MAX_SELECTOR_COMBINATORS};
use crate::style::css::parse::{media_list_applies, parse_stylesheets_with_resolver, Stylesheet};
use crate::RenderError;

/// Parse the stylesheets of a render: the document's `<style>` elements,
/// then `css`. Pushes one `W0040` per `<link rel="stylesheet">`, capped at
/// [`PER_CODE_DIAGNOSTIC_CAP`].
///
/// # Errors
///
/// [`RenderError::ResourceLimit`] when a stylesheet or a `style` attribute
/// nests deeper than [`MAX_CSS_NESTING`] (GH #210): the parser and the
/// matcher recurse over the nesting. The same when a selector has more
/// than [`MAX_SELECTOR_COMBINATORS`] combinators.
pub(crate) fn parse_render_stylesheet(
    document: &Document,
    css: &str,
    resolver: &dyn AssetResolver,
    diagnostics: &mut Vec<Diagnostic>,
    bundle: &LocaleBundle,
) -> Result<Stylesheet, RenderError> {
    let mut sheets = Vec::new();
    let mut links = Vec::new();
    collect(document, document.root, &mut sheets, &mut links);
    // `collect` stops at one past the cap: enough for the summary, and no
    // localized message is built for a link that would be dropped.
    for href in links {
        push_link_ignored(diagnostics, &href, bundle);
    }
    let mut texts: Vec<&str> = sheets.iter().map(String::as_str).collect();
    texts.push(css);
    let stylesheet = parse_stylesheets_with_resolver(&texts, Some(resolver));
    let too_deep = if stylesheet.nests_too_deep {
        "a stylesheet"
    } else if document.nodes().iter().any(has_too_deep_style_attribute) {
        "a style attribute"
    } else if stylesheet.selector_too_long {
        return Err(RenderError::ResourceLimit(format!(
            "a CSS selector exceeds the limit of {MAX_SELECTOR_COMBINATORS} combinators",
        )));
    } else {
        return Ok(stylesheet);
    };
    Err(RenderError::ResourceLimit(format!(
        "CSS nesting depth in {too_deep} exceeds the {MAX_CSS_NESTING} limit",
    )))
}

fn has_too_deep_style_attribute(node: &Node) -> bool {
    let NodeKind::Element { attrs, .. } = &node.kind else {
        return false;
    };
    attrs
        .iter()
        .any(|(k, v)| k.local.as_ref().eq_ignore_ascii_case("style") && nests_too_deep(v))
}

/// One `W0040`, or the `W0006` summary once [`PER_CODE_DIAGNOSTIC_CAP`] is
/// reached. The summary is `Info` like `W0040` itself, so a document with
/// many links still passes `--strict`.
fn push_link_ignored(out: &mut Vec<Diagnostic>, href: &str, bundle: &LocaleBundle) {
    let mut args = BTreeMap::new();
    args.insert(
        "href".to_owned(),
        otisk_asset::truncate_url_for_diagnostic(href),
    );
    let diag = Diagnostic::from_code(
        DiagCode::StylesheetLinkIgnored,
        DiagCode::StylesheetLinkIgnored.default_severity(),
        None,
        args,
        bundle,
    );
    emit_capped(
        out,
        diag,
        PER_CODE_DIAGNOSTIC_CAP,
        DiagCode::ResourceLimitExceeded,
        || {
            let mut args = BTreeMap::new();
            args.insert("limit".to_owned(), "stylesheet-link-ignored".to_owned());
            args.insert(
                "detail".to_owned(),
                format!(
                    "more than {PER_CODE_DIAGNOSTIC_CAP} stylesheet links were not loaded; remainder suppressed"
                ),
            );
            Diagnostic::from_code(
                DiagCode::ResourceLimitExceeded,
                DiagCode::StylesheetLinkIgnored.default_severity(),
                None,
                args,
                bundle,
            )
        },
    );
}

/// Walk the tree in document order, collecting the text of each `<style>`
/// block that applies to print and the `href` of each
/// `<link rel="stylesheet">`.
fn collect(document: &Document, id: NodeId, sheets: &mut Vec<String>, links: &mut Vec<String>) {
    if let NodeKind::Element {
        local_name,
        namespace,
        attrs,
        ..
    } = &document.node(id).kind
    {
        let html = namespace.as_ref() == "http://www.w3.org/1999/xhtml";
        let attr = |name: &str| {
            attrs
                .iter()
                .find(|(k, _)| k.local.as_ref().eq_ignore_ascii_case(name))
                .map(|(_, v)| v.as_str())
        };
        match (html, local_name.as_ref()) {
            (true, "template") => return,
            (true, "style") => {
                let css_type = attr("type").is_none_or(|t| {
                    let t = t.trim();
                    t.is_empty() || t.eq_ignore_ascii_case("text/css")
                });
                if css_type && attr("media").is_none_or(media_list_applies) {
                    let mut text = String::new();
                    for child in document.children(id) {
                        if let NodeKind::Text(t) = &document.node(child).kind {
                            text.push_str(t);
                        }
                    }
                    sheets.push(text);
                }
                return;
            }
            (true, "link") => {
                // A link a browser would not print either is not worth a
                // notice: `alternate stylesheet`, `disabled`, a `media`
                // list that does not apply, or no `href` at all.
                let stylesheet = attr("rel").is_some_and(|rel| {
                    let has = |name: &str| {
                        rel.split_ascii_whitespace()
                            .any(|token| token.eq_ignore_ascii_case(name))
                    };
                    has("stylesheet") && !has("alternate")
                });
                let printed = stylesheet
                    && attr("disabled").is_none()
                    && attr("media").is_none_or(media_list_applies);
                if let Some(href) = attr("href").map(str::trim).filter(|h| !h.is_empty()) {
                    if printed && links.len() <= PER_CODE_DIAGNOSTIC_CAP {
                        links.push(href.to_owned());
                    }
                }
            }
            _ => {}
        }
    }
    for child in document.children(id) {
        collect(document, child, sheets, links);
    }
}
