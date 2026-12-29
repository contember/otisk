//! Generic runner for every example under `<repo-root>/examples/`.
//!
//! Replaces the ten near-identical per-example runners that shipped
//! through Issue 160 Phases B + C. A single binary handles every slug
//! in the gallery; per-example knobs (CMYK output intent, ICC profile
//! bundling) live in an optional `example.toml` next to each example's
//! HTML / CSS source.
//!
//! ## Invocation
//!
//! ```sh
//! cargo example <slug>      # render one example
//! cargo example --all       # render every example
//! cargo example             # same as --all (no arg)
//! ```
//!
//! ## What it does, per slug
//!
//! 1. Resolves the example directory `<repo-root>/examples/<slug>/`.
//! 2. Reads `<slug>.html` + `<slug>.css` from that directory.
//! 3. Wires a [`FilesystemResolver`] rooted at the example directory
//!    so relative URLs (`assets/logo.png`, `fonts/Foo.ttf`, ...) read
//!    straight off disk.
//! 4. If `example.toml` declares `bundled_icc = ["fogra39", ...]`,
//!    layers an in-memory pre-load on top of the filesystem resolver
//!    so the named ICC profiles resolve under their canonical URLs
//!    (e.g. `CoatedFOGRA39.icc`).
//! 5. Applies the per-example `color_profile = "..."` knob when set
//!    (the default is the engine's default sRGB output intent).
//! 6. Calls `Engine::render(html, css)` and writes the resulting
//!    bytes to `<repo-root>/examples/<slug>/output.pdf`.
//!
//! ## Example discovery (--all)
//!
//! Every directory under `<repo-root>/examples/` whose name is not in
//! the excluded set (`_template`, `web-ui`) AND which contains a
//! `<slug>.html` file is considered an example. The discovery is
//! intentionally permissive: drop a new directory in and `--all`
//! picks it up automatically.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use otisk::{
    AssetResolver, ColorProfile, Engine, FetchError, FilesystemResolver, InMemoryResolver,
};

/// Directory names under `examples/` that are NOT runnable examples.
const EXCLUDED_DIRS: &[&str] = &["_template", "web-ui"];

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let root = repo_root().join("examples");

    let slugs: Vec<String> = match args.first().map(String::as_str) {
        None | Some("--all") => discover_slugs(&root)?,
        Some("--help") | Some("-h") => {
            print_help();
            return Ok(());
        }
        Some(slug) if slug.starts_with("--") => {
            return Err(format!("unknown flag {slug:?}; expected a slug, --all, or --help").into());
        }
        Some(slug) => vec![slug.to_string()],
    };

    if slugs.is_empty() {
        eprintln!("no examples found under {}", root.display());
        return Ok(());
    }

    let mut failures: Vec<(String, String)> = Vec::new();
    for slug in &slugs {
        match render_one(&root, slug) {
            Ok(()) => {}
            Err(err) => {
                eprintln!("{slug}: ERROR: {err}");
                failures.push((slug.clone(), err.to_string()));
            }
        }
    }

    if !failures.is_empty() {
        return Err(format!(
            "{n} example(s) failed: {names}",
            n = failures.len(),
            names = failures
                .iter()
                .map(|(s, _)| s.as_str())
                .collect::<Vec<_>>()
                .join(", "),
        )
        .into());
    }
    Ok(())
}

fn print_help() {
    eprintln!(
        "Usage:\n  \
         cargo example <slug>   render examples/<slug>/<slug>.{{html,css}}\n  \
         cargo example --all    render every example (default)\n  \
         cargo example --help   print this help\n\n\
         Per-example knobs (CMYK output intent, bundled ICC profiles) live in\n\
         an optional `examples/<slug>/example.toml` next to the HTML / CSS.\n\
         See `examples/_template/README.md` for the schema."
    );
}

/// Render a single example by slug. Reads sources, wires the
/// resolver + colour profile, calls `Engine::render`, writes
/// `output.pdf`.
fn render_one(examples_root: &Path, slug: &str) -> Result<(), Box<dyn std::error::Error>> {
    let dir = examples_root.join(slug);
    if !dir.is_dir() {
        return Err(format!("no directory at {}", dir.display()).into());
    }
    let html_path = dir.join(format!("{slug}.html"));
    let css_path = dir.join(format!("{slug}.css"));
    let html = std::fs::read_to_string(&html_path)
        .map_err(|e| format!("read {}: {e}", html_path.display()))?;
    let css = std::fs::read_to_string(&css_path)
        .map_err(|e| format!("read {}: {e}", css_path.display()))?;

    let config = ExampleConfig::load(&dir.join("example.toml"))?;

    let resolver = build_resolver(&dir, &config);
    let mut builder = Engine::builder().with_asset_resolver(resolver);
    if let Some(profile) = config.color_profile {
        builder = builder.with_color_profile(profile);
    }
    let engine = builder.build()?;
    let result = engine.render(&html, &css)?;

    let out = dir.join("output.pdf");
    std::fs::write(&out, &result.bytes)?;
    let profile_tag = config
        .color_profile
        .map(|p| format!(", {p:?}"))
        .unwrap_or_default();
    eprintln!(
        "{slug}: wrote {bytes} bytes to {path} ({diags} diagnostics{profile_tag})",
        bytes = result.bytes.len(),
        path = out.display(),
        diags = result.diagnostics.len(),
    );
    Ok(())
}

/// Build the asset resolver for the example: a
/// [`FilesystemResolver`] rooted at the example directory, optionally
/// layered with an in-memory pre-load for bundled ICC profiles the
/// example references via their canonical URL (e.g.
/// `CoatedFOGRA39.icc`) but does not physically ship.
fn build_resolver(dir: &Path, config: &ExampleConfig) -> Box<dyn AssetResolver> {
    let fs = FilesystemResolver::new(dir);
    if config.bundled_icc.is_empty() {
        return Box::new(fs);
    }
    let mut mem = InMemoryResolver::new();
    for name in &config.bundled_icc {
        match name.as_str() {
            "fogra39" => mem.add(
                "CoatedFOGRA39.icc",
                otisk::color::IccProfile::fogra39().bytes().to_vec(),
            ),
            other => panic!("example.toml: unknown bundled_icc {other:?} (known: \"fogra39\")"),
        }
    }
    Box::new(LayeredResolver {
        primary: mem,
        fallback: fs,
    })
}

/// Two-layer resolver: tries `primary` first, falls back to
/// `fallback` on [`FetchError::NotFound`]. Anything else (denied
/// path, IO error, decode error) bubbles up from the first layer.
struct LayeredResolver {
    primary: InMemoryResolver,
    fallback: FilesystemResolver,
}

impl AssetResolver for LayeredResolver {
    fn fetch(&self, url: &str) -> Result<Vec<u8>, FetchError> {
        match self.primary.fetch(url) {
            Ok(bytes) => Ok(bytes),
            Err(FetchError::NotFound) => self.fallback.fetch(url),
            Err(other) => Err(other),
        }
    }
}

/// List every example slug under `examples_root` in sorted order,
/// skipping the excluded directories and any directory that does not
/// carry a matching `<slug>.html` source. The deterministic ordering
/// keeps `--all` runs reproducible.
fn discover_slugs(examples_root: &Path) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let mut slugs: Vec<String> = Vec::new();
    for entry in std::fs::read_dir(examples_root)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if EXCLUDED_DIRS.contains(&name.as_str()) {
            continue;
        }
        // Require a matching `<slug>.html` so we only pick up dirs
        // that actually carry a runnable example (the `_template`
        // directory uses `example.html` instead and is excluded by
        // name above; this check defends against future stray dirs).
        if !entry.path().join(format!("{name}.html")).is_file() {
            continue;
        }
        slugs.push(name);
    }
    slugs.sort();
    Ok(slugs)
}

/// Per-example configuration loaded from `examples/<slug>/example.toml`.
/// Absent or empty file → all defaults (sRGB output intent, no
/// bundled ICC).
#[derive(Debug, Default)]
struct ExampleConfig {
    /// Output colour profile / output intent. `None` → engine
    /// default (sRGB).
    color_profile: Option<ColorProfile>,
    /// Names of ICC profiles to pre-load into the resolver at their
    /// canonical URLs. Currently the only supported name is
    /// `"fogra39"` (loaded under `CoatedFOGRA39.icc`).
    bundled_icc: Vec<String>,
}

impl ExampleConfig {
    fn load(path: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        if !path.is_file() {
            return Ok(Self::default());
        }
        let text =
            std::fs::read_to_string(path).map_err(|e| format!("read {}: {e}", path.display()))?;
        Self::parse(&text).map_err(|e| format!("{}: {e}", path.display()).into())
    }

    /// Tiny hand-rolled TOML-ish parser: one `key = value` per line,
    /// `#` line comments, blank lines ignored. Values are either a
    /// double-quoted string or a `["a", "b"]` array of strings.
    /// Sufficient for the closed schema this runner accepts; avoids
    /// pulling a `toml` crate dependency just for the runner.
    fn parse(text: &str) -> Result<Self, String> {
        let mut kv: BTreeMap<String, Value> = BTreeMap::new();
        for (lineno, raw) in text.lines().enumerate() {
            let line = strip_comment(raw).trim();
            if line.is_empty() {
                continue;
            }
            let (key, val) = line
                .split_once('=')
                .ok_or_else(|| format!("line {}: missing `=`", lineno + 1))?;
            let key = key.trim().to_string();
            let val = parse_value(val.trim()).map_err(|e| format!("line {}: {e}", lineno + 1))?;
            kv.insert(key, val);
        }

        let mut cfg = Self::default();
        for (key, val) in kv {
            match (key.as_str(), val) {
                ("color_profile", Value::Str(s)) => {
                    cfg.color_profile = Some(match s.as_str() {
                        "srgb" | "srgb_only" => ColorProfile::SrgbOnly,
                        "fogra39" => ColorProfile::Fogra39,
                        "swop_v2" | "swopv2" => ColorProfile::SwopV2,
                        other => {
                            return Err(format!(
                                "unknown color_profile {other:?} (known: srgb, fogra39, swop_v2)"
                            ))
                        }
                    });
                }
                ("bundled_icc", Value::Array(xs)) => {
                    cfg.bundled_icc = xs;
                }
                (other, _) => return Err(format!("unknown key {other:?}")),
            }
        }
        Ok(cfg)
    }
}

enum Value {
    Str(String),
    Array(Vec<String>),
}

fn strip_comment(line: &str) -> &str {
    // Naive but sufficient: `#` outside a string starts a comment.
    // The closed schema never embeds `#` inside a value.
    match line.find('#') {
        Some(i) => &line[..i],
        None => line,
    }
}

fn parse_value(s: &str) -> Result<Value, String> {
    if let Some(inner) = s.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        return Ok(Value::Str(inner.to_string()));
    }
    if let Some(inner) = s.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        let items = inner
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| {
                s.strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .map(str::to_string)
                    .ok_or_else(|| format!("array element not a quoted string: {s:?}"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        return Ok(Value::Array(items));
    }
    Err(format!("value not a quoted string or array: {s:?}"))
}

/// Repo root: `<CARGO_MANIFEST_DIR>/../../`.
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .map(PathBuf::from)
        .expect("`crates/otisk` lives two levels under the repo root")
}
