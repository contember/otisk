//! Issue 142 — Phase 6 public-API stability snapshot.
//!
//! Locks the public symbols exported by the `engine` and `otisk-wasm`
//! crates against a committed snapshot at
//! `crates/otisk/tests/public_api.snapshot`. Any change to the public
//! surface — adding, removing, or renaming a `pub` item — fails this
//! test until the snapshot is regenerated.
//!
//! ## Why a hand-rolled enumerator
//!
//! `cargo public-api` is the canonical tool but requires a nightly
//! toolchain (`-Z unstable-options --output-format json`) and pulls in
//! ~30 MB of compile-time deps. The spec authorises a hand-rolled
//! alternative; we parse the `src/` trees of both crates with `syn`
//! and emit one line per public symbol. The output format is
//! deterministic (sorted), stable across `rustc` versions (we never
//! dereference type parameters), and easy to diff by hand.
//!
//! ## Format
//!
//! Each non-empty line is one of:
//!
//! ```text
//! pub fn   <crate>::<module-path>::<signature>
//! pub struct <crate>::<module-path>::<name>
//! pub enum <crate>::<module-path>::<name>
//! pub trait <crate>::<module-path>::<name>: <supertraits>
//! pub trait method <crate>::<module-path>::<Trait>::<signature>
//! pub trait required method <crate>::<module-path>::<Trait>::<signature>
//! pub trait assoc type <crate>::<module-path>::<Trait>::<name>
//! pub trait assoc const <crate>::<module-path>::<Trait>::<name>: <type>
//! pub type <crate>::<module-path>::<name> = <target>
//! pub const <crate>::<module-path>::<name>: <type>
//! pub static <crate>::<module-path>::<name>: <type>
//! pub use <crate>::<module-path>::<re-exported-path>
//! pub mod <crate>::<module-path>
//! pub macro <crate>::<module-path>::<name>
//! pub method <crate>::<module-path>::<Type>::<signature>
//! pub assoc const <crate>::<module-path>::<Type>::<name>: <type>
//! pub assoc type <crate>::<module-path>::<Type>::<name> = <type>
//! pub impl <crate>::<module-path>::<Type>: <Trait>
//! pub js class <crate>::<JsName> -> <crate>::<module-path>::<Type>
//! pub js <crate>::<JsName> -> <crate>::<module-path>::<name>
//! pub js <crate>::<JsClass>.<jsName> -> <crate>::<module-path>::<Type>::<name>
//! ```
//!
//! ## Methods, impls and the JS surface (GH #60)
//!
//! Until GH #60 `visit_item_impl` was empty, so **no method anywhere in
//! the workspace was recorded** and a signature change on one could not
//! move this file. GH #29 changed `OtiskEngine::register_font` from `()`
//! to `Result<(), JsValue>` — a `docs/versioning.md` §2 break on two
//! triggers at once — and `UPDATE_SNAPSHOT=1` produced no diff; a human
//! caught it during release prep. The rule now is:
//!
//! - every `pub fn` — free or inherent-impl method — carries the
//!   **normalised signature** (see [`render_signature`] for what is
//!   normalised away and what is kept), and an inherent `impl` also
//!   contributes `pub assoc const` / `pub assoc type` lines. A free
//!   function was name-only until the second pass of GH #60: that left
//!   the whole published WASM free-function surface (`render_pdf`,
//!   `render_page_rgba`, `render_page_rgba_bounded`) in the same blind
//!   spot GH #29 walked through one kind over;
//! - a `pub const` / `pub static` carries its declared **type**, and a
//!   `pub type` its **target** — an alias re-pointed at another type
//!   changes every signature that names it;
//! - `const` / `async` / `unsafe` / `extern "…"` qualifiers prefix the
//!   *kind* word (`pub unsafe extern "C" fn …`), not the name;
//! - a trait `impl` contributes one `pub impl Type: Trait` line and no
//!   signatures — the trait's own entry already fixes those, which is
//!   only true because a `pub trait` now records its body: one line per
//!   member, with the signature, and `required` (no default body) kept
//!   distinct from provided because that distinction *is* the §2
//!   trigger;
//! - a `#[wasm_bindgen]` export additionally contributes a `pub js` line
//!   under the name a JS consumer writes (`registerFont`), because §1.1
//!   puts the JS-facing call signature under the contract and the Rust
//!   path is not what a consumer types;
//! - an `impl` on a type the crate does not declare publicly contributes
//!   nothing.
//!
//! Derived impls (`#[derive(Debug)]`) are attributes, not `impl` blocks,
//! so they cost nothing here. See [`ItemVisitor::visit_item_impl`] for
//! the full rationale and for what this still does not cover.
//!
//! Items annotated `#[doc(hidden)]` are prefixed with `[hidden] ` and
//! kept in the snapshot — hiding is a recorded choice, not a deletion.
//! Items behind `#[cfg(feature = "...")]` are prefixed with the feature
//! gate (e.g. `[cfg=parity_export] `). `#[cfg(test)]` items, items whose
//! cfg names `test` at all (`any(test, feature = "test-support")`, the
//! workspace's test fixtures) and items inside a `mod tests { … }` are
//! excluded entirely.
//!
//! ## Regenerating
//!
//! ```bash
//! UPDATE_SNAPSHOT=1 cargo test -p otisk --test public_api
//! ```
//!
//! Review the diff carefully — every added line is a new public API
//! commitment.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use syn::visit::Visit;
use syn::{Attribute, Expr, ItemMod, Lit, Meta, Visibility};
use walkdir::WalkDir;

/// One public symbol entry. Sorting by the rendered `String` gives a
/// deterministic snapshot order; ordering on the struct itself would
/// duplicate the format / parse logic.
#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd)]
struct Entry {
    line: String,
    /// Identifiers this entry needs the crate to declare publicly before it
    /// is kept (GH #60). Empty for everything except `impl`-derived lines:
    /// an `impl` block written on a private type inside a public module
    /// contributes nothing observable, and neither does a trait impl whose
    /// self type and trait both come from elsewhere. Resolved in
    /// [`enumerate_crate`], once the whole crate has been walked.
    requires: Vec<String>,
}

impl Entry {
    fn new(line: String) -> Self {
        Self {
            line,
            requires: Vec::new(),
        }
    }

    /// An entry that survives only if the crate publicly declares at least
    /// one of `requires`.
    fn gated(line: String, requires: Vec<String>) -> Self {
        Self { line, requires }
    }
}

/// Walks every `.rs` file in `crate_root/src/` and records the public
/// items found. The crate's name (`engine` / `otisk-wasm`) prefixes
/// every symbol path so the two crates' surfaces share one snapshot.
fn enumerate_crate(crate_root: &Path, crate_name: &str) -> Vec<Entry> {
    let src = crate_root.join("src");
    let lib_rs = src.join("lib.rs");
    if !lib_rs.exists() {
        panic!("expected {} to exist", lib_rs.display());
    }
    let mut out = Vec::new();
    let mut visited = BTreeSet::new();
    // The module path stack starts at the crate root, which renders as
    // just the crate name. Sub-modules push onto it.
    walk_file(&lib_rs, &src, crate_name, &[], &mut out, &mut visited);
    // Defensive: also scan any `.rs` file the recursive walk did not
    // reach via `mod` declarations. This catches `#[path = "..."]`
    // links that the simple recursion misses, plus any orphaned file
    // an issue-loop drop has accidentally left in-tree. We do NOT emit
    // entries for those — they'd be unreachable from `lib.rs` and so
    // not part of the public surface — but we panic if we find one
    // that contains any `pub` declarations, because that is almost
    // certainly a bug.
    for entry in WalkDir::new(&src) {
        let entry = entry.expect("walkdir");
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "rs") {
            continue;
        }
        let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        if !visited.contains(&canonical) {
            // Tolerate `tests.rs` neighbours of `mod tests;` — those are
            // wired via `#[cfg(test)]` so the module walker skips them.
            // Anything else with `pub` content is a bug.
            let src = fs::read_to_string(path).expect("read .rs");
            if src
                .lines()
                .any(|line| line.trim_start().starts_with("pub "))
            {
                let stem = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default();
                if !matches!(stem, "tests" | "pipeline_tests") {
                    panic!(
                        "public_api enumerator: orphaned source file {} contains `pub` items but \
                         is not reachable from lib.rs",
                        path.display()
                    );
                }
            }
        }
    }
    // GH #60: drop the `impl`-derived entries whose type this crate does not
    // declare publicly. Resolving it here rather than at emit time is what
    // lets a single pass over the tree stay a single pass: the visitor does
    // not know, when it reaches `impl Foo { … }`, whether `Foo` is a `pub`
    // struct declared 400 lines further down.
    let declared: BTreeSet<String> = out
        .iter()
        .filter_map(|e| declared_type_leaf(&e.line))
        .collect();
    out.retain(|e| e.requires.is_empty() || e.requires.iter().any(|r| declared.contains(r)));
    out
}

/// Parse `path` with `syn`, walk its items, and recurse into inline
/// `mod foo { … }` blocks and `mod foo;` sub-modules.
fn walk_file(
    path: &Path,
    src_root: &Path,
    crate_name: &str,
    module_path: &[String],
    out: &mut Vec<Entry>,
    visited: &mut BTreeSet<PathBuf>,
) {
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if !visited.insert(canonical) {
        return;
    }
    let source = fs::read_to_string(path).unwrap_or_else(|e| {
        panic!("read {}: {e}", path.display());
    });
    let file = syn::parse_file(&source).unwrap_or_else(|e| {
        panic!("parse {}: {e}", path.display());
    });
    let mut visitor = ItemVisitor {
        crate_name,
        src_root,
        module_path: module_path.to_vec(),
        current_dir: path
            .parent()
            .expect("source file has a parent")
            .to_path_buf(),
        // The file's own location decides where `mod foo;` looks for
        // children. `lib.rs` and `mod.rs` keep the same dir; a bare
        // `foo.rs` looks under `foo/` for its `bar.rs` children.
        file_is_mod_root: path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(|s| s == "lib" || s == "mod")
            .unwrap_or(false),
        cfg_stack: Vec::new(),
        out,
        visited,
    };
    visitor.visit_file(&file);
}

struct ItemVisitor<'a> {
    crate_name: &'a str,
    src_root: &'a Path,
    module_path: Vec<String>,
    current_dir: PathBuf,
    file_is_mod_root: bool,
    cfg_stack: Vec<String>,
    out: &'a mut Vec<Entry>,
    visited: &'a mut BTreeSet<PathBuf>,
}

impl<'a> ItemVisitor<'a> {
    /// Fully-qualified prefix for items in the current scope, e.g.
    /// `otisk::style::computed`. Joins on `::`.
    fn module_prefix(&self) -> String {
        let mut p = String::from(self.crate_name);
        for seg in &self.module_path {
            p.push_str("::");
            p.push_str(seg);
        }
        p
    }

    /// Build the `[hidden] ` / `[cfg=...] ` markers for an item with
    /// the given attributes, layered on top of the cfg stack inherited
    /// from enclosing `mod foo { … }` blocks.
    fn markers(&self, attrs: &[Attribute]) -> String {
        let mut marks = String::new();
        let mut cfgs: Vec<String> = self.cfg_stack.clone();
        for cfg in extract_cfgs(attrs) {
            cfgs.push(cfg);
        }
        if !cfgs.is_empty() {
            // Stable order: ascending.
            cfgs.sort();
            cfgs.dedup();
            marks.push_str(&format!("[cfg={}] ", cfgs.join(",")));
        }
        if has_doc_hidden(attrs) {
            marks.push_str("[hidden] ");
        }
        marks
    }

    /// Emit a single snapshot line.
    fn push(&mut self, marks: &str, kind: &str, name: &str) {
        let entry = format!("{marks}pub {kind} {}::{name}", self.module_prefix());
        self.out.push(Entry::new(entry));
    }

    /// Emit a single snapshot line for an unnamed item (`pub mod foo`
    /// itself, where the module path already carries the leaf name).
    fn push_no_name(&mut self, marks: &str, kind: &str) {
        let entry = format!("{marks}pub {kind} {}", self.module_prefix());
        self.out.push(Entry::new(entry));
    }

    /// Resolve a `mod foo;` declaration to its file on disk.
    ///
    /// The Rust module resolution rules we care about:
    /// 1. `#[path = "explicit.rs"]` — relative to the containing file's
    ///    directory.
    /// 2. For `lib.rs` / `mod.rs`: look for `foo.rs` then `foo/mod.rs`
    ///    in the same directory.
    /// 3. For `bar.rs` (non-root): look for `bar/foo.rs` then
    ///    `bar/foo/mod.rs`.
    fn resolve_mod(&self, name: &str, attrs: &[Attribute]) -> Option<PathBuf> {
        if let Some(explicit) = extract_path_attr(attrs) {
            return Some(self.current_dir.join(explicit));
        }
        let base = if self.file_is_mod_root {
            self.current_dir.clone()
        } else {
            // The current file is `<stem>.rs`; siblings live under
            // `<current_dir>/<stem>/`. Strip the `.rs` to derive the
            // stem.
            //
            // The stem is the *immediate parent* segment in the module
            // path; we appended it when we entered the file from
            // `walk_file`. So pop it from `module_path` to get the
            // file stem.
            let stem = self.module_path.last().cloned().unwrap_or_default();
            self.current_dir.join(stem)
        };
        let foo_rs = base.join(format!("{name}.rs"));
        if foo_rs.exists() {
            return Some(foo_rs);
        }
        let foo_mod_rs = base.join(name).join("mod.rs");
        if foo_mod_rs.exists() {
            return Some(foo_mod_rs);
        }
        None
    }
}

impl<'a, 'ast> Visit<'ast> for ItemVisitor<'a> {
    // Skip `mod tests { ... }` entirely — `#[cfg(test)]` modules are
    // out of the public surface by definition. We do this here rather
    // than in the generic item visitor so the body is never recursed
    // into (saves a lot of irrelevant work).
    fn visit_item_mod(&mut self, node: &'ast ItemMod) {
        if is_cfg_test(&node.attrs) {
            // Out of the surface, but the file is still reachable: register
            // it so the orphan check does not flag a test-support module
            // (`#[cfg(any(test, feature = "test-support"))] pub mod …;`).
            if node.content.is_none() {
                if let Some(path) = self.resolve_mod(&node.ident.to_string(), &node.attrs) {
                    let canonical = path.canonicalize().unwrap_or_else(|_| path.clone());
                    if self.visited.insert(canonical) {
                        register_private_module_tree(&path, self.visited);
                    }
                }
            }
            return;
        }
        // A `#[cfg_attr(<target>, path = "...")]` file is an alternate body
        // for this module on some other target (GH #81: otisk-asset swaps
        // `http.rs` for a wasm stub). The surface is the host build's, so it
        // stays enumerated from the default file; the alternate is only
        // registered so the orphan check knows it is reachable.
        for alt in extract_cfg_attr_paths(&node.attrs) {
            let path = self.current_dir.join(alt);
            self.visited
                .insert(path.canonicalize().unwrap_or_else(|_| path.clone()));
        }
        let is_pub = matches!(node.vis, Visibility::Public(_));
        let name = node.ident.to_string();
        if is_pub {
            // Push the marker for the `pub mod` itself.
            self.module_path.push(name.clone());
            let marks = {
                // Build markers WITHOUT including the cfgs from `node.attrs`
                // because we manually re-add them below for the nested visit.
                let mut tmp_marks = String::new();
                let mut cfgs: Vec<String> = self.cfg_stack.clone();
                for cfg in extract_cfgs(&node.attrs) {
                    cfgs.push(cfg);
                }
                if !cfgs.is_empty() {
                    cfgs.sort();
                    cfgs.dedup();
                    tmp_marks.push_str(&format!("[cfg={}] ", cfgs.join(",")));
                }
                if has_doc_hidden(&node.attrs) {
                    tmp_marks.push_str("[hidden] ");
                }
                tmp_marks
            };
            self.push_no_name(&marks, "mod");
            self.module_path.pop();
        }
        // Recursion strategy: we walk EVERY `mod` (public or not) so
        // the visited-set covers the full source tree (the orphan check
        // in `enumerate_crate` relies on this). But we only emit items
        // from PUBLIC modules — a private `mod foo;` may still expose
        // `pub fn` items reachable through a `pub use`, but emitting
        // them from inside `foo`'s scope would duplicate the `pub use`
        // entry we already record at the parent scope.
        if !is_pub {
            // Still register the file so the orphan check is satisfied,
            // but skip item emission entirely.
            if node.content.is_none() {
                if let Some(path) = self.resolve_mod(&name, &node.attrs) {
                    let canonical = path.canonicalize().unwrap_or_else(|_| path.clone());
                    if self.visited.insert(canonical) {
                        // We do not walk private module bodies — items
                        // inside are unreachable from outside the crate
                        // unless re-exported, and `pub use` already
                        // records the re-export at the parent scope.
                        // We still need to recurse into nested `mod foo;`
                        // declarations though, so file-tree orphans are
                        // detected. Lightweight recursion: parse the
                        // file, walk only its `mod` declarations.
                        register_private_module_tree(&path, self.visited);
                    }
                }
            }
            return;
        }
        // Track the cfgs from the `mod` for items inside it.
        let mod_cfgs = extract_cfgs(&node.attrs);
        let added_cfgs = mod_cfgs.len();
        for c in mod_cfgs {
            self.cfg_stack.push(c);
        }
        self.module_path.push(name.clone());
        if let Some((_, items)) = &node.content {
            // Inline module body.
            for item in items {
                self.visit_item(item);
            }
        } else {
            // External `mod foo;` — resolve to a file and walk it.
            if let Some(path) = self.resolve_mod(&name, &node.attrs) {
                let stack_snapshot = self.cfg_stack.clone();
                let mut visitor = ItemVisitor {
                    crate_name: self.crate_name,
                    src_root: self.src_root,
                    module_path: self.module_path.clone(),
                    current_dir: path
                        .parent()
                        .expect("resolved module file has a parent")
                        .to_path_buf(),
                    file_is_mod_root: path
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .map(|s| s == "mod" || s == "lib")
                        .unwrap_or(false),
                    cfg_stack: stack_snapshot,
                    out: self.out,
                    visited: self.visited,
                };
                let canonical = path.canonicalize().unwrap_or_else(|_| path.clone());
                if visitor.visited.insert(canonical) {
                    let source = fs::read_to_string(&path)
                        .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
                    let file = syn::parse_file(&source)
                        .unwrap_or_else(|e| panic!("parse {}: {e}", path.display()));
                    visitor.visit_file(&file);
                }
            } else {
                panic!(
                    "public_api enumerator: could not resolve `mod {}` declared in {}",
                    name,
                    self.current_dir.display()
                );
            }
        }
        self.module_path.pop();
        for _ in 0..added_cfgs {
            self.cfg_stack.pop();
        }
    }

    // Per-kind handlers. `syn` already breaks `Item` into typed variants
    // so we get a clean dispatch.

    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        if is_cfg_test(&node.attrs) || !matches!(node.vis, Visibility::Public(_)) {
            return;
        }
        let marks = self.markers(&node.attrs);
        let name = node.sig.ident.to_string();
        // GH #60 — a free function carries its signature for the same
        // reason a method does: `render_pdf` is the most consumer-visible
        // call in the crate and a changed argument or return type on it is
        // a `docs/versioning.md` §2 trigger. Recording only the name left
        // the published WASM free-function surface in exactly the blind
        // spot GH #29 walked through one kind over.
        self.push(
            &marks,
            &format!("{}fn", signature_qualifiers(&node.sig)),
            &render_signature(&node.sig),
        );
        // GH #60 — a `#[wasm_bindgen]` free function is reachable from JS
        // under its camelCased (or `js_name`) spelling, which is the name a
        // consumer writes and the one §1.1 puts under the contract.
        if let Some(export) = wasm_export(&node.attrs) {
            let (js, note) = js_spelling(&name, &export);
            let line = format!(
                "{marks}pub js {}::{js}{note} -> {}::{name}",
                self.crate_name,
                self.module_prefix(),
            );
            self.out.push(Entry::new(line));
        }
    }

    fn visit_item_struct(&mut self, node: &'ast syn::ItemStruct) {
        if is_cfg_test(&node.attrs) || !matches!(node.vis, Visibility::Public(_)) {
            return;
        }
        let marks = self.markers(&node.attrs);
        let name = node.ident.to_string();
        self.push(&marks, "struct", &name);
        // GH #60 — a `#[wasm_bindgen]` struct is a JS class. Its JS name is
        // the class name a consumer writes, and it is what the `pub js`
        // method lines hang off, so record the mapping.
        if let Some(export) = wasm_export(&node.attrs) {
            let js = export.js_name.clone().unwrap_or_else(|| name.clone());
            let line = format!(
                "{marks}pub js class {}::{js} -> {}::{name}",
                self.crate_name,
                self.module_prefix(),
            );
            self.out.push(Entry::new(line));
        }
        // Public fields on a public struct are observable surface too.
        for field in &node.fields {
            if matches!(field.vis, Visibility::Public(_)) {
                if let Some(ident) = &field.ident {
                    let field_marks = self.markers(&field.attrs);
                    let field_line = format!(
                        "{}pub field {}::{}.{}",
                        field_marks,
                        self.module_prefix(),
                        name,
                        ident
                    );
                    self.out.push(Entry::new(field_line));
                }
            }
        }
    }

    fn visit_item_enum(&mut self, node: &'ast syn::ItemEnum) {
        if is_cfg_test(&node.attrs) || !matches!(node.vis, Visibility::Public(_)) {
            return;
        }
        let marks = self.markers(&node.attrs);
        let name = node.ident.to_string();
        self.push(&marks, "enum", &name);
        // Variants of a public enum are part of the API surface.
        for variant in &node.variants {
            let variant_marks = self.markers(&variant.attrs);
            let variant_line = format!(
                "{}pub variant {}::{}::{}",
                variant_marks,
                self.module_prefix(),
                name,
                variant.ident
            );
            self.out.push(Entry::new(variant_line));
        }
    }

    fn visit_item_trait(&mut self, node: &'ast syn::ItemTrait) {
        if is_cfg_test(&node.attrs) || !matches!(node.vis, Visibility::Public(_)) {
            return;
        }
        let marks = self.markers(&node.attrs);
        let name = node.ident.to_string();
        // GH #60 — a trait's identity is its name, its generics and its
        // supertraits: adding a supertrait breaks every existing impl.
        let (generics, where_clause) = render_generics(&node.generics);
        let supertraits = render_bounds(&node.supertraits);
        let head = if supertraits.is_empty() {
            format!("{name}{generics}{where_clause}")
        } else {
            format!("{name}{generics}: {supertraits}{where_clause}")
        };
        self.push(&marks, "trait", &head);
        // …and its **body**. `docs/versioning.md` §2 names "adding a
        // method to a trait without a default body, or tightening a trait
        // method's signature" as a breaking trigger, and a trait recorded
        // by name alone could show neither. `AssetResolver` is in the v1.0
        // anchor list precisely because hosts outside this workspace
        // implement it, which is the population `cargo build` cannot see.
        //
        // Required and provided are distinct kinds, not a note, because
        // the distinction *is* the trigger: adding a provided method is an
        // addition, adding a required one is a break, and a method losing
        // its default body is a break that changes nothing else.
        for item in &node.items {
            match item {
                syn::TraitItem::Fn(f) => {
                    if is_cfg_test(&f.attrs) {
                        continue;
                    }
                    let marks = self.markers(&f.attrs);
                    let kind = format!(
                        "trait {}{}method",
                        if f.default.is_none() { "required " } else { "" },
                        signature_qualifiers(&f.sig),
                    );
                    let line = format!(
                        "{marks}pub {kind} {}::{name}::{}",
                        self.module_prefix(),
                        render_signature(&f.sig),
                    );
                    self.out.push(Entry::new(line));
                }
                syn::TraitItem::Const(c) => {
                    if is_cfg_test(&c.attrs) {
                        continue;
                    }
                    let marks = self.markers(&c.attrs);
                    let line = format!(
                        "{marks}pub trait {}assoc const {}::{name}::{}: {}",
                        if c.default.is_none() { "required " } else { "" },
                        self.module_prefix(),
                        c.ident,
                        render_type(&c.ty),
                    );
                    self.out.push(Entry::new(line));
                }
                syn::TraitItem::Type(t) => {
                    if is_cfg_test(&t.attrs) {
                        continue;
                    }
                    let marks = self.markers(&t.attrs);
                    let bounds = render_bounds(&t.bounds);
                    let line = format!(
                        "{marks}pub trait {}assoc type {}::{name}::{}{}",
                        if t.default.is_none() { "required " } else { "" },
                        self.module_prefix(),
                        t.ident,
                        if bounds.is_empty() {
                            String::new()
                        } else {
                            format!(": {bounds}")
                        },
                    );
                    self.out.push(Entry::new(line));
                }
                _ => {}
            }
        }
    }

    fn visit_item_type(&mut self, node: &'ast syn::ItemType) {
        if is_cfg_test(&node.attrs) || !matches!(node.vis, Visibility::Public(_)) {
            return;
        }
        let marks = self.markers(&node.attrs);
        let name = node.ident.to_string();
        // GH #60 — an alias *is* its target; re-pointing `pub type Foo = A`
        // at `B` changes every signature that names it, and the name alone
        // could not show that.
        let (generics, where_clause) = render_generics(&node.generics);
        self.push(
            &marks,
            "type",
            &format!("{name}{generics} = {}{where_clause}", render_type(&node.ty)),
        );
    }

    fn visit_item_const(&mut self, node: &'ast syn::ItemConst) {
        if is_cfg_test(&node.attrs) || !matches!(node.vis, Visibility::Public(_)) {
            return;
        }
        let marks = self.markers(&node.attrs);
        let name = node.ident.to_string();
        // GH #60 — a const's *type* is what a caller binds against, and
        // `&'static str` -> `String` is a break the name alone cannot show.
        // The value is deliberately not recorded: it is behaviour, gated by
        // §3 and the fixture corpora, not shape.
        self.push(
            &marks,
            "const",
            &format!("{name}: {}", render_type(&node.ty)),
        );
    }

    fn visit_item_static(&mut self, node: &'ast syn::ItemStatic) {
        if is_cfg_test(&node.attrs) || !matches!(node.vis, Visibility::Public(_)) {
            return;
        }
        let marks = self.markers(&node.attrs);
        let name = node.ident.to_string();
        let mutability = if matches!(node.mutability, syn::StaticMutability::Mut(_)) {
            "mut "
        } else {
            ""
        };
        self.push(
            &marks,
            "static",
            &format!("{mutability}{name}: {}", render_type(&node.ty)),
        );
    }

    fn visit_item_macro(&mut self, node: &'ast syn::ItemMacro) {
        if is_cfg_test(&node.attrs) {
            return;
        }
        // `macro_rules!` macros are public iff annotated `#[macro_export]`
        // OR declared `pub macro` (Rust 2.0 macros, not stable). We treat
        // `#[macro_export]` as the canonical public marker.
        let exported = node.attrs.iter().any(|a| a.path().is_ident("macro_export"));
        if !exported {
            return;
        }
        if let Some(name) = &node.ident {
            let marks = self.markers(&node.attrs);
            self.push(&marks, "macro", &name.to_string());
        }
    }

    fn visit_item_use(&mut self, node: &'ast syn::ItemUse) {
        if is_cfg_test(&node.attrs) || !matches!(node.vis, Visibility::Public(_)) {
            return;
        }
        let marks = self.markers(&node.attrs);
        let mut rendered = Vec::new();
        render_use_tree(&node.tree, "", &mut rendered);
        for r in rendered {
            let line = format!("{marks}pub use {}::{r}", self.module_prefix());
            self.out.push(Entry::new(line));
        }
    }

    /// GH #60 — the rule for `impl` blocks, and why it is what it is.
    ///
    /// **Inherent impls**: every `pub` associated item is recorded, *with
    /// its normalised signature* (`pub method`, `pub assoc const`,
    /// `pub assoc type`). A method is a call a consumer writes, and its
    /// argument and return types are the shape of that call — exactly the
    /// `docs/versioning.md` §2 trigger "changing a function or method
    /// signature". Recording only the name would close the "method
    /// removed" half of the hole and leave open the half that actually
    /// bit: GH #29 changed `OtiskEngine::register_font` from `()` to
    /// `Result<(), JsValue>`, a break on two triggers at once, and the
    /// snapshot did not move by one byte.
    ///
    /// **Trait impls**: recorded as a single `pub impl Type: Trait` line
    /// with no method signatures. The trait's own entry already fixes the
    /// signatures, so repeating them per impl would be the redundancy the
    /// old comment here warned about; what the line adds is the *fact* of
    /// the impl, whose removal (`impl Display for X` deleted) is breaking
    /// and is otherwise invisible.
    ///
    /// **What replaced the old rationale.** The comment this replaces said
    /// walking impls "would emit thousands of redundant lines" and that
    /// `cargo build --workspace --all-targets` already caught accidental
    /// method removal. Both claims were wrong in the way that mattered:
    ///
    /// - `#[derive(Debug)]` and friends are *attributes*, not `impl`
    ///   blocks, so `syn` never sees them and they cost zero lines. Only
    ///   hand-written impls are here.
    /// - a workspace build only type-checks callers *inside* the
    ///   workspace. It says nothing about an external consumer, and
    ///   nothing at all about a signature change that still compiles
    ///   internally — which is precisely what GH #29 was, every caller of
    ///   `register_font` being a wasm-bindgen entry point with no
    ///   in-workspace call site.
    ///
    /// **What this still does not cover**: a trait impl's *coherence*
    /// details (generic parameters and where-clauses on the impl are not
    /// rendered, so `impl<T: Copy> Foo for T` and `impl<T> Foo for T` are
    /// one line); associated items on a trait impl; blanket impls beyond
    /// the same one line; and anything inside a private module, which the
    /// walker never enters.
    fn visit_item_impl(&mut self, node: &'ast syn::ItemImpl) {
        if is_cfg_test(&node.attrs) {
            return;
        }
        let self_rendered = render_type(&node.self_ty);
        if let Some((bang, trait_path, _)) = &node.trait_ {
            let trait_rendered = render_path(trait_path);
            // Keep the impl if either side names a type this crate declares
            // publicly — `impl From<RenderError> for JsValue` is surface
            // even though `JsValue` is foreign.
            let mut requires = identifiers_in(&self_rendered);
            requires.extend(identifiers_in(&trait_rendered));
            let marks = self.markers(&node.attrs);
            let line = format!(
                "{marks}pub impl {}::{self_rendered}: {}{}{}",
                self.module_prefix(),
                if node.unsafety.is_some() {
                    "unsafe "
                } else {
                    ""
                },
                if bang.is_some() { "!" } else { "" },
                trait_rendered,
            );
            self.out.push(Entry::gated(line, requires));
            return;
        }
        let Some(self_name) = impl_self_name(&node.self_ty) else {
            return;
        };
        let requires = vec![self_name.clone()];
        // wasm-bindgen exports every `pub fn` in an `#[wasm_bindgen] impl`
        // block; a plain `impl` block on the same type exports none of them.
        let impl_export = wasm_export(&node.attrs);
        let impl_cfgs = extract_cfgs(&node.attrs);
        let added_cfgs = impl_cfgs.len();
        for cfg in impl_cfgs {
            self.cfg_stack.push(cfg);
        }
        let impl_hidden = has_doc_hidden(&node.attrs);
        for item in &node.items {
            match item {
                syn::ImplItem::Fn(f) => {
                    if is_cfg_test(&f.attrs) || !matches!(f.vis, Visibility::Public(_)) {
                        continue;
                    }
                    let mut marks = self.markers(&f.attrs);
                    if impl_hidden && !marks.contains("[hidden]") {
                        marks.push_str("[hidden] ");
                    }
                    let line = format!(
                        "{marks}pub {}method {}::{self_name}::{}",
                        signature_qualifiers(&f.sig),
                        self.module_prefix(),
                        render_signature(&f.sig),
                    );
                    self.out.push(Entry::gated(line, requires.clone()));
                    // The JS-facing name is what a consumer writes
                    // (`docs/versioning.md` §1.1), so it gets its own line.
                    if let Some(export) = wasm_export(&f.attrs).or_else(|| impl_export.clone()) {
                        let rust_name = f.sig.ident.to_string();
                        let (js, note) = js_spelling(&rust_name, &export);
                        let line = format!(
                            "{marks}pub js {}::{self_name}.{js}{note} -> {}::{self_name}::{rust_name}",
                            self.crate_name,
                            self.module_prefix(),
                        );
                        self.out.push(Entry::gated(line, requires.clone()));
                    }
                }
                syn::ImplItem::Const(c) => {
                    if is_cfg_test(&c.attrs) || !matches!(c.vis, Visibility::Public(_)) {
                        continue;
                    }
                    let marks = self.markers(&c.attrs);
                    let line = format!(
                        "{marks}pub assoc const {}::{self_name}::{}: {}",
                        self.module_prefix(),
                        c.ident,
                        render_type(&c.ty),
                    );
                    self.out.push(Entry::gated(line, requires.clone()));
                }
                syn::ImplItem::Type(t) => {
                    if is_cfg_test(&t.attrs) || !matches!(t.vis, Visibility::Public(_)) {
                        continue;
                    }
                    let marks = self.markers(&t.attrs);
                    let line = format!(
                        "{marks}pub assoc type {}::{self_name}::{} = {}",
                        self.module_prefix(),
                        t.ident,
                        render_type(&t.ty),
                    );
                    self.out.push(Entry::gated(line, requires.clone()));
                }
                _ => {}
            }
        }
        for _ in 0..added_cfgs {
            self.cfg_stack.pop();
        }
    }

    fn visit_item_extern_crate(&mut self, _node: &'ast syn::ItemExternCrate) {
        // `extern crate` re-exports — out of scope; the underlying
        // dependency surfaces are governed by their own SemVer.
    }
}

/// Recurse through a private module's `mod foo;` declarations,
/// registering each resolved file as visited. We do not emit any
/// public-API entries — private modules contribute to the surface
/// only via `pub use` at a public parent, which is emitted at the
/// parent scope. The recursion exists solely so the orphan check in
/// `enumerate_crate` does not panic on transitive private modules
/// (e.g. `dom::tree` reached through the private `mod tree;` in
/// `dom/mod.rs`).
fn register_private_module_tree(path: &Path, visited: &mut BTreeSet<PathBuf>) {
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    visited.insert(canonical);
    let source = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(_) => return,
    };
    let file = match syn::parse_file(&source) {
        Ok(f) => f,
        Err(_) => return,
    };
    let current_dir = path.parent().unwrap_or(Path::new(".")).to_path_buf();
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_string();
    let file_is_mod_root = stem == "mod" || stem == "lib";
    for item in &file.items {
        if let syn::Item::Mod(m) = item {
            if is_cfg_test(&m.attrs) || m.content.is_some() {
                continue;
            }
            let name = m.ident.to_string();
            let base = if file_is_mod_root {
                current_dir.clone()
            } else {
                current_dir.join(&stem)
            };
            let candidate_1 = base.join(format!("{name}.rs"));
            let candidate_2 = base.join(&name).join("mod.rs");
            let explicit = extract_path_attr(&m.attrs).map(|p| current_dir.join(p));
            let resolved = explicit
                .filter(|p| p.exists())
                .or_else(|| candidate_1.exists().then_some(candidate_1.clone()))
                .or_else(|| candidate_2.exists().then_some(candidate_2.clone()));
            if let Some(p) = resolved {
                let c = p.canonicalize().unwrap_or_else(|_| p.clone());
                if visited.insert(c) {
                    register_private_module_tree(&p, visited);
                }
            }
        }
    }
}

/// Render every leaf of a `use a::{b, c::d as e};` tree. Each leaf is
/// emitted as a single string, joined with `::` (with ` as <renamed>`
/// suffix where applicable).
fn render_use_tree(tree: &syn::UseTree, prefix: &str, out: &mut Vec<String>) {
    use syn::UseTree;
    match tree {
        UseTree::Path(p) => {
            let next = if prefix.is_empty() {
                p.ident.to_string()
            } else {
                format!("{prefix}::{}", p.ident)
            };
            render_use_tree(&p.tree, &next, out);
        }
        UseTree::Name(n) => {
            let leaf = if prefix.is_empty() {
                n.ident.to_string()
            } else {
                format!("{prefix}::{}", n.ident)
            };
            out.push(leaf);
        }
        UseTree::Rename(r) => {
            let leaf = if prefix.is_empty() {
                format!("{} as {}", r.ident, r.rename)
            } else {
                format!("{prefix}::{} as {}", r.ident, r.rename)
            };
            out.push(leaf);
        }
        UseTree::Glob(_) => {
            let leaf = if prefix.is_empty() {
                "*".to_string()
            } else {
                format!("{prefix}::*")
            };
            out.push(leaf);
        }
        UseTree::Group(g) => {
            for sub in &g.items {
                render_use_tree(sub, prefix, out);
            }
        }
    }
}

fn has_doc_hidden(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|a| {
        if !a.path().is_ident("doc") {
            return false;
        }
        // `#[doc(hidden)]` — match the meta list form.
        if let Meta::List(list) = &a.meta {
            let tokens = list.tokens.to_string();
            return tokens.contains("hidden");
        }
        false
    })
}

fn is_cfg_test(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|a| {
        if !a.path().is_ident("cfg") {
            return false;
        }
        if let Meta::List(list) = &a.meta {
            // Tolerate `cfg(test)` and `cfg(all(test, ...))` /
            // `cfg(any(test, ...))` — anything that names `test` at the
            // top level. We do not want to emit symbols guarded only by
            // a `test`-anchored cfg.
            let tokens = list.tokens.to_string();
            return tokens
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|tok| tok == "test");
        }
        false
    })
}

/// Pull `feature = "..."` operands out of `#[cfg(...)]` attributes.
/// Returns an empty vec for cfg-test items (those are dropped upstream)
/// and ignores `target_*` / `windows` / `unix` style cfgs.
fn extract_cfgs(attrs: &[Attribute]) -> Vec<String> {
    let mut out = Vec::new();
    for a in attrs {
        if !a.path().is_ident("cfg") {
            continue;
        }
        if let Meta::List(list) = &a.meta {
            let tokens = list.tokens.to_string();
            // Crude but adequate: scan for `feature = "..."` literals.
            // We don't try to decode `any` / `all` / `not` operators —
            // every `feature` mention is preserved verbatim with an
            // optional `not-` prefix for negation. The snapshot's
            // signal is "this entry is feature-gated"; tooling sharper
            // than this lives in `cargo public-api`.
            let mut i = 0;
            let bytes = tokens.as_bytes();
            while i < bytes.len() {
                if bytes[i..].starts_with(b"feature") {
                    if let Some(rest) = tokens[i..].strip_prefix("feature") {
                        // Skip whitespace, `=`, whitespace, `"`.
                        let rest = rest.trim_start();
                        if let Some(rest) = rest.strip_prefix("=") {
                            let rest = rest.trim_start();
                            if let Some(rest) = rest.strip_prefix("\"") {
                                if let Some(end) = rest.find('"') {
                                    out.push(rest[..end].to_string());
                                    i += "feature".len()
                                        + (rest.as_ptr() as usize - tokens[i..].as_ptr() as usize)
                                        + end
                                        + 1;
                                    continue;
                                }
                            }
                        }
                    }
                }
                i += 1;
            }
        }
    }
    out
}

/// Decode a `#[path = "..."]` attribute into a relative path. Returns
/// `None` if the attribute is absent or its argument is not a string
/// literal.
fn extract_path_attr(attrs: &[Attribute]) -> Option<PathBuf> {
    for a in attrs {
        if !a.path().is_ident("path") {
            continue;
        }
        if let Meta::NameValue(nv) = &a.meta {
            if let Expr::Lit(expr_lit) = &nv.value {
                if let Lit::Str(s) = &expr_lit.lit {
                    return Some(PathBuf::from(s.value()));
                }
            }
        }
    }
    None
}

/// The `path = "..."` values inside `#[cfg_attr(<predicate>, ...)]`
/// attributes. Unlike [`extract_path_attr`] these name a file that is used
/// only when the predicate holds, so the caller registers rather than walks
/// them.
fn extract_cfg_attr_paths(attrs: &[Attribute]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for a in attrs {
        if !a.path().is_ident("cfg_attr") {
            continue;
        }
        let Ok(args) = a
            .parse_args_with(syn::punctuated::Punctuated::<Meta, syn::Token![,]>::parse_terminated)
        else {
            continue;
        };
        // The first argument is the predicate; the rest are attributes.
        for meta in args.iter().skip(1) {
            if let Meta::NameValue(nv) = meta {
                if nv.path.is_ident("path") {
                    if let Expr::Lit(expr_lit) = &nv.value {
                        if let Lit::Str(s) = &expr_lit.lit {
                            out.push(PathBuf::from(s.value()));
                        }
                    }
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Method / impl surface (GH #60)
//
// Everything below renders an `impl` block's contribution to the public
// surface. The rendering is deliberately *normalised* so that a cosmetic
// edit does not move the snapshot: see `render_signature` for the exact
// list of what is dropped and why.
// ---------------------------------------------------------------------------

/// What a `#[wasm_bindgen(...)]` attribute says about the export it
/// decorates. Parsed from the attribute's token string rather than with
/// `syn`'s meta parser because `js_name = registerFont` takes a bare ident
/// on the right-hand side (wasm-bindgen accepts both that and a string
/// literal) and `Meta::NameValue` will not hold an ident.
#[derive(Default, Clone, Debug)]
struct WasmExport {
    js_name: Option<String>,
    getter: bool,
    setter: bool,
    constructor: bool,
}

/// Decode the `#[wasm_bindgen(...)]` attribute on an item.
fn wasm_export(attrs: &[Attribute]) -> Option<WasmExport> {
    let attr = attrs.iter().find(|a| a.path().is_ident("wasm_bindgen"))?;
    let mut out = WasmExport::default();
    let Meta::List(list) = &attr.meta else {
        return Some(out);
    };
    let tokens = list.tokens.to_string();
    for word in tokens.split(|c: char| !c.is_alphanumeric() && c != '_') {
        match word {
            "getter" => out.getter = true,
            "setter" => out.setter = true,
            "constructor" => out.constructor = true,
            _ => {}
        }
    }
    if let Some(idx) = tokens.find("js_name") {
        let rest = tokens[idx + "js_name".len()..].trim_start();
        if let Some(rest) = rest.strip_prefix('=') {
            let rest = rest.trim_start();
            let name = if let Some(rest) = rest.strip_prefix('"') {
                rest.split('"').next().unwrap_or_default().to_string()
            } else {
                rest.chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '$')
                    .collect::<String>()
            };
            if !name.is_empty() {
                out.js_name = Some(name);
            }
        }
    }
    Some(out)
}

/// wasm-bindgen's default JS spelling of a Rust identifier:
/// `render_page_rgba` -> `renderPageRgba`.
fn to_lower_camel(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut upper_next = false;
    for (i, ch) in name.chars().enumerate() {
        if ch == '_' {
            if i != 0 {
                upper_next = true;
            }
            continue;
        }
        if upper_next {
            out.extend(ch.to_uppercase());
            upper_next = false;
        } else {
            out.push(ch);
        }
    }
    out
}

/// The JS name an export is reachable under, plus a parenthesised note for
/// the accessor forms (a getter is a property, not a call).
fn js_spelling(rust_name: &str, export: &WasmExport) -> (String, &'static str) {
    if export.constructor {
        return ("new".to_string(), " (constructor)");
    }
    let name = export
        .js_name
        .clone()
        .unwrap_or_else(|| to_lower_camel(rust_name));
    let note = if export.getter {
        " (getter)"
    } else if export.setter {
        " (setter)"
    } else {
        ""
    };
    (name, note)
}

/// Render an expression that appears in type position (an array length or a
/// const-generic argument). We only need literals and paths; anything else
/// renders as `_`, which is stable and never silently equal to something
/// else because the surrounding type text still differs.
fn render_expr(expr: &Expr) -> String {
    match expr {
        Expr::Lit(l) => match &l.lit {
            Lit::Int(i) => i.base10_digits().to_string(),
            Lit::Bool(b) => b.value.to_string(),
            Lit::Str(s) => format!("{:?}", s.value()),
            Lit::Char(c) => format!("{:?}", c.value()),
            _ => "_".to_string(),
        },
        Expr::Path(p) => render_path(&p.path),
        Expr::Group(g) => render_expr(&g.expr),
        Expr::Paren(p) => render_expr(&p.expr),
        _ => "_".to_string(),
    }
}

/// Render a list of trait bounds, sorted and de-duplicated so that
/// `Send + Sync` and `Sync + Send` are the same line. Lifetime bounds are
/// dropped (see `render_signature`).
fn render_bounds(
    bounds: &syn::punctuated::Punctuated<syn::TypeParamBound, syn::Token![+]>,
) -> String {
    let mut out = Vec::new();
    for bound in bounds {
        if let syn::TypeParamBound::Trait(t) = bound {
            let maybe = matches!(t.modifier, syn::TraitBoundModifier::Maybe(_));
            out.push(format!(
                "{}{}",
                if maybe { "?" } else { "" },
                render_path(&t.path)
            ));
        }
    }
    out.sort();
    out.dedup();
    out.join(" + ")
}

/// Render a path (`std::fmt::Display`, `Result<(), JsValue>`), dropping
/// lifetime arguments.
fn render_path(path: &syn::Path) -> String {
    let mut segments = Vec::new();
    for seg in &path.segments {
        let mut rendered = seg.ident.to_string();
        match &seg.arguments {
            syn::PathArguments::None => {}
            syn::PathArguments::AngleBracketed(ab) => {
                let mut args = Vec::new();
                for arg in &ab.args {
                    match arg {
                        // Lifetime arguments are not part of the contract we
                        // can express in a text snapshot; drop them.
                        syn::GenericArgument::Lifetime(_) => {}
                        syn::GenericArgument::Type(t) => args.push(render_type(t)),
                        syn::GenericArgument::Const(e) => args.push(render_expr(e)),
                        syn::GenericArgument::AssocType(at) => {
                            args.push(format!("{} = {}", at.ident, render_type(&at.ty)));
                        }
                        syn::GenericArgument::AssocConst(ac) => {
                            args.push(format!("{} = {}", ac.ident, render_expr(&ac.value)));
                        }
                        syn::GenericArgument::Constraint(c) => {
                            args.push(format!("{}: {}", c.ident, render_bounds(&c.bounds)));
                        }
                        _ => args.push("_".to_string()),
                    }
                }
                if !args.is_empty() {
                    rendered.push_str(&format!("<{}>", args.join(", ")));
                }
            }
            syn::PathArguments::Parenthesized(p) => {
                let args = p
                    .inputs
                    .iter()
                    .map(render_type)
                    .collect::<Vec<_>>()
                    .join(", ");
                rendered.push_str(&format!("({args}){}", render_return(&p.output)));
            }
        }
        segments.push(rendered);
    }
    format!(
        "{}{}",
        if path.leading_colon.is_some() {
            "::"
        } else {
            ""
        },
        segments.join("::")
    )
}

/// Render a return type. `-> ()` and an omitted return type are the same
/// thing to a caller, so both render as the empty string — which is what
/// makes `()` -> `Result<(), JsValue>` show up as an added ` -> ...`.
fn render_return(output: &syn::ReturnType) -> String {
    match output {
        syn::ReturnType::Default => String::new(),
        syn::ReturnType::Type(_, ty) => {
            let rendered = render_type(ty);
            if rendered == "()" {
                String::new()
            } else {
                format!(" -> {rendered}")
            }
        }
    }
}

/// Render a type into a stable, lifetime-free string.
fn render_type(ty: &syn::Type) -> String {
    use syn::Type;
    match ty {
        Type::Array(a) => format!("[{}; {}]", render_type(&a.elem), render_expr(&a.len)),
        Type::BareFn(f) => {
            let args = f
                .inputs
                .iter()
                .map(|a| render_type(&a.ty))
                .collect::<Vec<_>>()
                .join(", ");
            format!("fn({args}){}", render_return(&f.output))
        }
        Type::Group(g) => render_type(&g.elem),
        Type::ImplTrait(i) => format!("impl {}", render_bounds(&i.bounds)),
        Type::Infer(_) => "_".to_string(),
        Type::Macro(m) => format!("{}!(..)", render_path(&m.mac.path)),
        Type::Never(_) => "!".to_string(),
        Type::Paren(p) => render_type(&p.elem),
        Type::Path(p) => {
            let base = render_path(&p.path);
            match &p.qself {
                Some(q) => format!("<{} as _>::{base}", render_type(&q.ty)),
                None => base,
            }
        }
        Type::Ptr(p) => format!(
            "*{} {}",
            if p.const_token.is_some() {
                "const"
            } else {
                "mut"
            },
            render_type(&p.elem)
        ),
        Type::Reference(r) => format!(
            "&{}{}",
            if r.mutability.is_some() { "mut " } else { "" },
            render_type(&r.elem)
        ),
        Type::Slice(s) => format!("[{}]", render_type(&s.elem)),
        Type::TraitObject(t) => format!("dyn {}", render_bounds(&t.bounds)),
        Type::Tuple(t) => {
            if t.elems.is_empty() {
                "()".to_string()
            } else {
                format!(
                    "({})",
                    t.elems
                        .iter()
                        .map(render_type)
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
        }
        _ => "_".to_string(),
    }
}

/// Render a generic parameter list and its bounds in canonical form.
///
/// Returns `("<T, const N: usize>", " where T: AsRef<Path>")`. Every bound
/// is moved into the trailing `where` list regardless of whether the source
/// wrote it inline or in a `where` clause, and the list is sorted, so the
/// two spellings of the same signature produce the same line.
fn render_generics(generics: &syn::Generics) -> (String, String) {
    let mut params = Vec::new();
    // key -> bounds, keyed on the rendered bounded type.
    let mut predicates: Vec<(String, Vec<String>)> = Vec::new();

    let mut add_bounds = |key: String, rendered: String| {
        if rendered.is_empty() {
            return;
        }
        let parts: Vec<String> = rendered.split(" + ").map(str::to_string).collect();
        if let Some(slot) = predicates.iter_mut().find(|(k, _)| *k == key) {
            slot.1.extend(parts);
        } else {
            predicates.push((key, parts));
        }
    };

    for param in &generics.params {
        match param {
            // Lifetime parameters are not observable in the snapshot's
            // vocabulary; a renamed lifetime is not an API change.
            syn::GenericParam::Lifetime(_) => {}
            syn::GenericParam::Type(t) => {
                params.push(t.ident.to_string());
                add_bounds(t.ident.to_string(), render_bounds(&t.bounds));
            }
            syn::GenericParam::Const(c) => {
                params.push(format!("const {}: {}", c.ident, render_type(&c.ty)));
            }
        }
    }
    if let Some(where_clause) = &generics.where_clause {
        for predicate in &where_clause.predicates {
            if let syn::WherePredicate::Type(pt) = predicate {
                add_bounds(render_type(&pt.bounded_ty), render_bounds(&pt.bounds));
            }
        }
    }

    let rendered_params = if params.is_empty() {
        String::new()
    } else {
        format!("<{}>", params.join(", "))
    };
    for (_, bounds) in predicates.iter_mut() {
        bounds.sort();
        bounds.dedup();
    }
    predicates.retain(|(_, b)| !b.is_empty());
    predicates.sort();
    let rendered_where = if predicates.is_empty() {
        String::new()
    } else {
        format!(
            " where {}",
            predicates
                .iter()
                .map(|(k, b)| format!("{k}: {}", b.join(" + ")))
                .collect::<Vec<_>>()
                .join(", ")
        )
    };
    (rendered_params, rendered_where)
}

/// Render a function/method signature as `name<G>(args) -> ret where …`.
///
/// **Normalised away**, because none of it can change what a caller may
/// write: argument *names* and binding patterns (`mut self` renders `self`,
/// `_unused: u8` renders `u8`), lifetimes, `-> ()` versus an omitted return
/// type, and the inline-versus-`where` spelling of a bound.
///
/// **Kept**, because all of it can: argument types in order, the return
/// type, generic parameters and their bounds, and the `const` / `async` /
/// `unsafe` / `extern` qualifiers.
fn render_signature(sig: &syn::Signature) -> String {
    let mut args = Vec::new();
    for arg in &sig.inputs {
        match arg {
            syn::FnArg::Receiver(r) => {
                if r.colon_token.is_some() {
                    args.push(format!("self: {}", render_type(&r.ty)));
                } else if r.reference.is_some() {
                    args.push(format!(
                        "&{}self",
                        if r.mutability.is_some() { "mut " } else { "" }
                    ));
                } else {
                    // `mut self` is a binding mode inside the body, not
                    // something a caller can see.
                    args.push("self".to_string());
                }
            }
            syn::FnArg::Typed(t) => args.push(render_type(&t.ty)),
        }
    }
    if sig.variadic.is_some() {
        args.push("...".to_string());
    }
    let (generics, where_clause) = render_generics(&sig.generics);
    format!(
        "{}{generics}({}){}{where_clause}",
        sig.ident,
        args.join(", "),
        render_return(&sig.output)
    )
}

/// The `const` / `async` / `unsafe` / `extern "C"` qualifiers of a
/// signature, rendered as a prefix for the *kind* word rather than for the
/// name: `pub unsafe extern "C" fn otisk_wasm::render_pdf_raw(…)` reads the
/// way the declaration does, whereas gluing them to the name would produce
/// `pub fn otisk_wasm::unsafe extern "C" render_pdf_raw(…)`. Each of them
/// is contract — dropping `const` breaks a const caller — so none is
/// normalised away.
fn signature_qualifiers(sig: &syn::Signature) -> String {
    let mut qualifiers = String::new();
    if sig.constness.is_some() {
        qualifiers.push_str("const ");
    }
    if sig.asyncness.is_some() {
        qualifiers.push_str("async ");
    }
    if sig.unsafety.is_some() {
        qualifiers.push_str("unsafe ");
    }
    if let Some(abi) = &sig.abi {
        match &abi.name {
            Some(name) => qualifiers.push_str(&format!("extern \"{}\" ", name.value())),
            None => qualifiers.push_str("extern "),
        }
    }
    qualifiers
}

/// The bare type name an `impl` block is *for*: `Foo<T>` -> `Foo`,
/// `crate::a::Foo` -> `Foo`. `None` for a self type that is not a plain
/// path (`impl [u8]`, `impl (A, B)`), which cannot be a type this crate
/// declares.
fn impl_self_name(ty: &syn::Type) -> Option<String> {
    match ty {
        syn::Type::Path(p) if p.qself.is_none() => Some(p.path.segments.last()?.ident.to_string()),
        syn::Type::Group(g) => impl_self_name(&g.elem),
        syn::Type::Paren(p) => impl_self_name(&p.elem),
        syn::Type::Reference(r) => impl_self_name(&r.elem),
        _ => None,
    }
}

/// Every identifier in a rendered type/trait string, used to decide whether
/// an `impl` line names a type this crate actually declares publicly.
fn identifiers_in(rendered: &str) -> Vec<String> {
    rendered
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// The leaf name of a snapshot line that declares a nameable type, e.g.
/// `pub struct otisk::Engine` -> `Engine`. Used to filter out `impl` blocks
/// written on types that are not themselves public.
fn declared_type_leaf(line: &str) -> Option<String> {
    let payload = strip_markers(line);
    for kind in [
        "pub struct ",
        "pub enum ",
        "pub trait ",
        "pub type ",
        "pub union ",
    ] {
        if let Some(rest) = payload.strip_prefix(kind) {
            // A `pub type` line now carries ` = <target>`, and the target
            // may itself contain `::`; cut the declaration off first, then
            // take the leaf and drop any generic parameter list.
            let declaration = rest.split(" = ").next().unwrap_or(rest);
            let leaf = declaration.rsplit("::").next()?;
            let leaf: String = leaf
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            return (!leaf.is_empty()).then_some(leaf);
        }
    }
    None
}

/// Render a complete snapshot for both crates, sorted + deduplicated.
fn render_snapshot() -> String {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");
    let engine_root = Path::new(manifest_dir);
    let crates_dir = engine_root.parent().expect("crates/");
    let otisk_wasm_root = crates_dir.join("otisk-wasm");

    let mut all = Vec::new();
    all.extend(enumerate_crate(engine_root, "otisk"));
    all.extend(enumerate_crate(&otisk_wasm_root, "otisk_wasm"));
    // The DOM arena was peeled into `otisk-dom` (re-exported as `otisk::dom`).
    all.extend(enumerate_crate(&crates_dir.join("otisk-dom"), "otisk_dom"));
    // Asset resolution was peeled into `otisk-asset` (re-exported as
    // `otisk::asset`).
    all.extend(enumerate_crate(
        &crates_dir.join("otisk-asset"),
        "otisk_asset",
    ));
    // Diagnostics + localisation peeled into `otisk-diag` (re-exported as
    // `otisk::diag`).
    all.extend(enumerate_crate(
        &crates_dir.join("otisk-diag"),
        "otisk_diag",
    ));
    // The colour engine and the `<color>` value types peeled into
    // `otisk-color` (re-exported as `otisk::color`, the value types also as
    // `otisk::style::css::value`); the stylesheet->registry bridge stayed in
    // `otisk::color_bridge`.
    all.extend(enumerate_crate(
        &crates_dir.join("otisk-color"),
        "otisk_color",
    ));
    // Page-geometry value types peeled into `otisk-geom` (re-exported as
    // `otisk::page::geometry`).
    all.extend(enumerate_crate(
        &crates_dir.join("otisk-geom"),
        "otisk_geom",
    ));
    // The CSS engine peeled into `otisk-style` (re-exported as
    // `otisk::style`).
    all.extend(enumerate_crate(
        &crates_dir.join("otisk-style"),
        "otisk_style",
    ));
    // The text engine peeled into `otisk-text` (re-exported as `otisk::text`).
    all.extend(enumerate_crate(
        &crates_dir.join("otisk-text"),
        "otisk_text",
    ));
    // The SVG decode core peeled into `otisk-svg` (re-exported as `otisk::svg`);
    // the SVG->PDF emit tier stays in `otisk::svg_emit`.
    all.extend(enumerate_crate(&crates_dir.join("otisk-svg"), "otisk_svg"));
    // The dependency-free zlib encoder peeled into `otisk-deflate` (re-exported
    // as `otisk::pdf::deflate`).
    all.extend(enumerate_crate(
        &crates_dir.join("otisk-deflate"),
        "otisk_deflate",
    ));
    // The image decode tier peeled into `otisk-image` (re-exported as
    // `otisk::image`).
    all.extend(enumerate_crate(
        &crates_dir.join("otisk-image"),
        "otisk_image",
    ));
    // The box-tree builder peeled into `otisk-box-tree` (re-exported as
    // `otisk::box_tree`).
    all.extend(enumerate_crate(
        &crates_dir.join("otisk-box-tree"),
        "otisk_box_tree",
    ));
    // The layout engine peeled into `otisk-layout` (re-exported as
    // `otisk::layout`).
    all.extend(enumerate_crate(
        &crates_dir.join("otisk-layout"),
        "otisk_layout",
    ));
    // Pagination + page assembly peeled into `otisk-page` (re-exported as
    // `otisk::page`).
    all.extend(enumerate_crate(
        &crates_dir.join("otisk-page"),
        "otisk_page",
    ));
    // Engine config + error surface peeled into `otisk-options` (re-exported as
    // `otisk::{options, error}`).
    all.extend(enumerate_crate(
        &crates_dir.join("otisk-options"),
        "otisk_options",
    ));
    // The PDF emitter + SVG emit tier peeled into `otisk-pdf` (re-exported as
    // `otisk::{pdf, svg_emit}`).
    all.extend(enumerate_crate(&crates_dir.join("otisk-pdf"), "otisk_pdf"));

    // Sort + dedup. Empty lines never appear; comments are appended in
    // the static header below.
    let mut lines: BTreeSet<String> = all.into_iter().map(|e| e.line).collect();
    // Drop the trivial `pub use super::*;` style entries that simply
    // re-shape the module surface without exposing new names — they
    // resolve to identical leaf entries already covered by the actual
    // items. We do this here rather than at emit time to keep the visitor
    // simple.
    lines.retain(|l| !l.ends_with("::*"));

    let header = "\
# Issue 142 — Public API stability snapshot for the otisk engine + otisk-wasm crates.
# Auto-generated by `crates/otisk/tests/public_api.rs`. Regenerate with:
#   UPDATE_SNAPSHOT=1 cargo test -p otisk --test public_api
# Each non-comment line documents one public symbol. See the test module
# docstring for the line format. Lines beginning with `#` are comments.
#
# `pub method` lines carry a normalised signature (GH #60): argument names,
# lifetimes, `mut self` and the inline-vs-`where` spelling of a bound are
# dropped; argument types, the return type, generic bounds and the
# const/async/unsafe qualifiers are kept. A changed argument or return type
# is therefore a changed line — that is the whole point of them. `pub js`
# lines record the name a JavaScript consumer writes for a
# `#[wasm_bindgen]` export.
";
    let body = lines.into_iter().collect::<Vec<_>>().join("\n");
    format!("{header}\n{body}\n")
}

const SNAPSHOT_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/public_api.snapshot");

/// Strip any leading `[cfg=...] ` and `[hidden] ` markers from a
/// snapshot line so the anchor test can compare on the bare
/// `pub <kind> <path>` payload.
fn strip_markers(mut line: &str) -> &str {
    loop {
        line = line.trim_start();
        if let Some(rest) = line.strip_prefix("[cfg=") {
            if let Some(end) = rest.find(']') {
                line = &rest[end + 1..];
                continue;
            }
            return line;
        }
        if let Some(rest) = line.strip_prefix("[hidden]") {
            line = rest;
            continue;
        }
        return line;
    }
}

/// Test 1: the rendered snapshot matches the committed file.
///
/// Set `UPDATE_SNAPSHOT=1` to regenerate the file in place.
#[test]
fn public_api_snapshot_matches_committed_file() {
    let rendered = render_snapshot();
    if std::env::var("UPDATE_SNAPSHOT").is_ok() {
        fs::write(SNAPSHOT_PATH, &rendered).expect("write snapshot");
        return;
    }
    let committed = fs::read_to_string(SNAPSHOT_PATH).unwrap_or_else(|e| {
        panic!(
            "could not read committed snapshot at {SNAPSHOT_PATH}: {e}\n\
             Run with UPDATE_SNAPSHOT=1 to regenerate.",
        )
    });
    // The repo has no `.gitattributes`, so Windows checks the snapshot out
    // with CRLF while `render_snapshot()` always emits LF. Normalize to LF
    // so this byte-compare gate is stable across platforms rather than
    // failing on Windows with an empty (CRLF-only) diff.
    let committed = committed.replace("\r\n", "\n");
    if rendered != committed {
        // Report the diff as a *set* difference, not a positional one.
        // Both files are sorted, so a single removed line used to shift
        // every following line and print twenty cascading "divergences"
        // for one deletion. Since GH #60 put method signatures in here
        // that is the common case, so the message now says which lines
        // went and which arrived — the same added/removed classification
        // the HTTP sibling gate (`crates/otisk-server/tests/http_surface.rs`)
        // makes, and for the same reason: a REMOVED line is a candidate
        // `docs/versioning.md` §2 break, an ADDED line is an addition.
        let committed_set: BTreeSet<&str> = committed.lines().collect();
        let rendered_set: BTreeSet<&str> = rendered.lines().collect();
        let removed: Vec<&str> = committed_set.difference(&rendered_set).copied().collect();
        let added: Vec<&str> = rendered_set.difference(&committed_set).copied().collect();
        let mut diff_summary = String::new();
        let mut section = |label: &str, lines: &[&str], note: &str| {
            if lines.is_empty() {
                return;
            }
            diff_summary.push_str(&format!("  {} {label} — {note}\n", lines.len()));
            for line in lines.iter().take(20) {
                diff_summary.push_str(&format!("    {line}\n"));
            }
            if lines.len() > 20 {
                diff_summary.push_str(&format!("    … and {} more\n", lines.len() - 20));
            }
        };
        section(
            "REMOVED",
            &removed,
            "gone from the surface; a §2 breaking trigger unless the CHANGELOG says otherwise",
        );
        section("ADDED", &added, "new public-API commitments");
        if diff_summary.is_empty() {
            // Same set of lines, different bytes: ordering or the header
            // block moved. Fall back to the positional view.
            let committed_lines: Vec<&str> = committed.lines().collect();
            let rendered_lines: Vec<&str> = rendered.lines().collect();
            let max = committed_lines.len().max(rendered_lines.len());
            for i in 0..max.min(20) {
                let c = committed_lines.get(i).copied().unwrap_or("");
                let r = rendered_lines.get(i).copied().unwrap_or("");
                if c != r {
                    diff_summary.push_str(&format!(
                        "  line {}: committed: {c:?}\n           rendered:  {r:?}\n",
                        i + 1
                    ));
                }
            }
        }
        panic!(
            "public_api.snapshot does not match the current public API surface.\n\
             {diff_summary}\n\
             Regenerate with UPDATE_SNAPSHOT=1 cargo test -p otisk --test public_api\n\
             Every added line is a new public-API commitment — review carefully.",
        );
    }
}

/// Test 2: the snapshot covers both crates and contains the load-bearing
/// stable symbols. This is a smoke check that survives a snapshot regen:
/// it pins the surface the v1.0 contract documents *by name*, independent
/// of file format, so a sloppy regen that drops the `Engine` type cannot
/// silently sail through the diff gate.
///
/// Keep this list small (≤ 20 entries) — its job is to catch
/// catastrophic regressions, not to mirror the snapshot.
#[test]
fn public_api_snapshot_contains_v1_anchor_symbols() {
    let committed =
        fs::read_to_string(SNAPSHOT_PATH).unwrap_or_else(|e| panic!("read snapshot: {e}"));
    let required: &[&str] = &[
        // Engine builder + render entry points.
        "pub struct otisk::Engine",
        "pub struct otisk::EngineBuilder",
        "pub struct otisk::RenderResult",
        // Config + error surface defined in the `otisk-options` leaf crate
        // (re-exported as `otisk::{error, options}`); the snapshot records
        // the defining-crate path.
        "pub enum otisk_options::error::RenderError",
        // Render options surface.
        "pub struct otisk_options::options::RenderOptions",
        "pub struct otisk_options::options::ResourceLimits",
        "pub enum otisk_options::options::ColorProfile",
        // Asset resolver (Issue 32) — public so JS hosts can implement.
        // Defined in the `otisk-asset` leaf crate (re-exported as
        // `otisk::asset::AssetResolver`, the consumer-facing path); the
        // snapshot records the defining-crate path.
        "pub trait otisk_asset::AssetResolver: Send + Sync",
        // GH #60 — the trait's one *required* method. Hosts outside this
        // workspace implement `AssetResolver`, so adding a second required
        // method breaks them and nothing in the workspace would notice.
        "pub trait required method otisk_asset::AssetResolver::fetch(&self, &str) -> \
         Result<Vec<u8>, FetchError>",
        // Diagnostic surface (Issues 26 / 140 / 141). Defined in the
        // `otisk-diag` leaf crate (re-exported as `otisk::diag::*`, the
        // consumer-facing path); the snapshot records the defining path.
        "pub struct otisk_diag::Diagnostic",
        "pub enum otisk_diag::code::DiagCode",
        "pub enum otisk_diag::i18n::Locale",
        // Page geometry.
        // Page geometry now lives in the `otisk-geom` leaf crate (re-exported
        // as `otisk::page::geometry::*` and `otisk::{Margins,PageSize}`,
        // the consumer-facing paths); snapshot records the defining crate.
        "pub struct otisk_geom::Margins",
        "pub enum otisk_geom::PageSize",
        // WASM surface (Issue 30 / 115 / 116) — cfg-gated behind
        // `bindgen`, so the anchor matches the suffix after the
        // `[cfg=...]` marker (trailing `]` + space).
        "pub fn otisk_wasm::render_pdf(&str, &str, f32, Option<JsValue>, Option<JsValue>, \
         Option<JsValue>) -> Result<Vec<u8>, JsValue>",
        // GH #60 — three method-level anchors. Unlike the type anchors
        // above these pin a *signature*, so the GH #29 break (adding a
        // `Result` return to a published export) fails here too, and this
        // test cannot be regenerated away with `UPDATE_SNAPSHOT=1`.
        "pub method otisk::Engine::render(&self, &str, &str) -> Result<RenderResult, RenderError>",
        "pub method otisk_wasm::OtiskEngine::register_font(&mut self, &str, Vec<u8>)",
        // …and the JS name a consumer actually writes (§1.1).
        "pub js otisk_wasm::OtiskEngine.registerFont -> otisk_wasm::OtiskEngine::register_font",
    ];
    let mut missing = Vec::new();
    for s in required {
        let found = committed.lines().any(|line| {
            // Strip any leading `[cfg=...] ` / `[hidden] ` markers
            // before comparing — the anchor list pins symbol identity,
            // not gating.
            let stripped = strip_markers(line);
            stripped == *s
        });
        if !found {
            missing.push(*s);
        }
    }
    assert!(
        missing.is_empty(),
        "public_api.snapshot is missing load-bearing v1.0 anchor symbols: {missing:#?}",
    );
}
