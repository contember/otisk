//! Locale-aware diagnostic formatter built on `fluent-bundle`.
//!
//! Each [`LocaleBundle`] owns one parsed Fluent resource for the active
//! locale. The FTL strings are embedded via `include_str!` at compile
//! time (spec §3.7 — the engine never touches the filesystem at
//! runtime); unknown locales fall back to English so a caller passing
//! `"de"` still gets a readable message.
//!
//! ## Why not concurrent::FluentBundle?
//!
//! `fluent_bundle::concurrent::FluentBundle` adds `Send + Sync` at the
//! cost of `Arc<…>` plumbing. The engine is single-render-at-a-time;
//! callers that need parallel renders build one [`crate::Engine`] per
//! thread (cheap — the only owned data is the resolver and a couple of
//! `String`s). The non-concurrent bundle wins on simplicity.

use std::collections::BTreeMap;

use fluent_bundle::{FluentArgs, FluentBundle, FluentResource, FluentValue};
use unic_langid::LanguageIdentifier;

use super::code::DiagCode;
use super::i18n::Locale;

/// Embedded English diagnostic bundle. Canonical fallback per spec §4.6.
const EN_FTL: &str = include_str!("../locales/en.ftl");

/// Embedded Czech diagnostic bundle.
const CS_FTL: &str = include_str!("../locales/cs.ftl");

/// All locales the engine ships with. The first entry is the canonical
/// fallback (English) — `LocaleBundle::new` returns it for any
/// unrecognised input.
pub(crate) const BUILTIN_LOCALES: &[(&str, &str)] = &[("en", EN_FTL), ("cs", CS_FTL)];

// Every bundled locale has a message for every `DiagCode`, checked at
// compile time: a code added without its translations, or a bundle
// missing one, stops the build.
const _: () = {
    /// Whether `ftl` has a line starting `<id> =`, the form every message
    /// in the bundled `.ftl` files takes.
    const fn ftl_defines(ftl: &str, id: &str) -> bool {
        let ftl = ftl.as_bytes();
        let id = id.as_bytes();
        let mut line = 0;
        while line < ftl.len() {
            let mut i = 0;
            while i < id.len() && line + i < ftl.len() && ftl[line + i] == id[i] {
                i += 1;
            }
            let rest = line + i;
            if i == id.len() && rest + 1 < ftl.len() && ftl[rest] == b' ' && ftl[rest + 1] == b'=' {
                return true;
            }
            while line < ftl.len() && ftl[line] != b'\n' {
                line += 1;
            }
            line += 1;
        }
        false
    }

    let mut locale = 0;
    while locale < BUILTIN_LOCALES.len() {
        let ftl = BUILTIN_LOCALES[locale].1;
        let mut code = 0;
        while code < DiagCode::ALL.len() {
            let id = DiagCode::ALL[code].fluent_id();
            if !ftl_defines(ftl, id) {
                panic!("{}", id); // this Fluent id has no message in a locales/*.ftl
            }
            code += 1;
        }
        locale += 1;
    }
};

/// Locale-aware diagnostic message formatter.
///
/// Constructed via [`LocaleBundle::new`]; cheap to keep around but not
/// cheap to construct (we parse the FTL string on every call), so a
/// pipeline that emits N diagnostics should build the bundle once and
/// pass `&LocaleBundle` to each emit site. The engine does exactly
/// this — see `crate::pipeline::render`.
pub struct LocaleBundle {
    bundle: FluentBundle<FluentResource>,
    /// The locale tag the bundle ended up with (after fallback resolution).
    /// Exposed for tests / logging.
    resolved_locale: String,
}

impl LocaleBundle {
    /// Build a bundle for `locale`. Falls back to English on any
    /// unrecognised tag.
    ///
    /// The recognition is a flat lookup against `BUILTIN_LOCALES` —
    /// Phase 1 ships EN + CS. A future loader can replace the slice with
    /// a richer matcher (e.g. `fluent-langneg`) without changing the
    /// signature.
    #[must_use]
    pub fn new(locale: &str) -> Self {
        let (resolved_tag, source) = pick_locale(locale);
        // `langid_en` / `langid_cs` always parses (static strings); the
        // `expect` here only fires if a future maintainer pushes a
        // malformed tag into `BUILTIN_LOCALES`.
        let lang: LanguageIdentifier = resolved_tag
            .parse()
            .expect("BUILTIN_LOCALES tag must be a valid BCP-47 identifier");
        let resource = FluentResource::try_new(source.to_owned())
            .expect("embedded FTL must parse: every `diag::tests` bundle test builds both");
        let mut bundle = FluentBundle::new(vec![lang]);
        // Fluent inserts U+2068 / U+2069 bidi isolate marks around
        // interpolated arguments by default. They render as garbage in
        // plain-text terminals; we strip them.
        bundle.set_use_isolating(false);
        bundle
            .add_resource(resource)
            .expect("embedded FTL had a duplicate message id — fix the .ftl file");
        Self {
            bundle,
            resolved_locale: resolved_tag.to_owned(),
        }
    }

    /// Build a bundle for the typed [`Locale`] enum — Issue 141's
    /// preferred entry point. Type-safe sugar over [`Self::new`] that
    /// avoids the stringly-typed BCP-47 surface; the underlying parse
    /// path is the same.
    #[must_use]
    pub fn for_locale(locale: Locale) -> Self {
        Self::new(locale.as_bcp47())
    }

    /// The locale this bundle ended up using. Equal to the input if it
    /// was recognised, otherwise `"en"` (the fallback).
    #[must_use]
    pub fn resolved_locale(&self) -> &str {
        &self.resolved_locale
    }

    /// Format `code`'s message with `args`. Each `{$arg}` placeholder
    /// in the FTL bundle pulls from `args` by name; missing arguments
    /// render as `{$name}` literally so a debug build surfaces the gap
    /// loudly.
    ///
    /// Falls back to a synthesized `"<missing fluent id Exxxx>"` if the
    /// code's id is absent from the bundle. The built-in locales cannot
    /// hit that (the crate does not compile unless they cover every
    /// code), but the behaviour is defensive enough for
    /// community-supplied bundles.
    #[must_use]
    pub fn format(&self, code: DiagCode, args: &BTreeMap<String, String>) -> String {
        let id = code.fluent_id();
        let Some(msg) = self.bundle.get_message(id) else {
            return format!("<missing fluent id {id} for {code}>");
        };
        let Some(pattern) = msg.value() else {
            return format!("<fluent id {id} has no value for {code}>");
        };
        let mut fluent_args = FluentArgs::new();
        for (k, v) in args {
            fluent_args.set(k.clone(), FluentValue::from(v.clone()));
        }
        let mut errors = Vec::new();
        let formatted = self
            .bundle
            .format_pattern(pattern, Some(&fluent_args), &mut errors);
        // Fluent returns `Cow<str>`; we own a `String` regardless of
        // whether interpolation actually happened. Errors are
        // intentionally ignored — they're either "missing argument"
        // (already loud in the rendered output via the `{$name}`
        // literal) or "type mismatch" (impossible: we only pass
        // strings).
        formatted.into_owned()
    }
}

/// Pick the (resolved-tag, FTL source) pair for `requested`. Defaults
/// to English when nothing matches. Case-insensitive on the tag prefix
/// so `"CS"`, `"cs-CZ"` and `"cs"` all hit the Czech bundle.
fn pick_locale(requested: &str) -> (&'static str, &'static str) {
    let needle = requested.to_ascii_lowercase();
    let prefix: &str = needle.split(['-', '_']).next().unwrap_or(&needle);
    for (tag, source) in BUILTIN_LOCALES {
        if *tag == prefix {
            return (*tag, *source);
        }
    }
    // Fallback: first entry in BUILTIN_LOCALES is always English.
    BUILTIN_LOCALES[0]
}
