//! The HTML5 DOM, backed by `html5ever`.
//!
//! The `html5ever` tokenizer + tree builder drive our own `Vec<Node>`
//! arena through a custom [`markup5ever::interface::TreeSink`], instead
//! of `markup5ever_rcdom`'s `Rc<RefCell<_>>` nodes, for determinism and
//! cache-friendliness.
//!
//! # Layout
//!
//! * `tree`: node / arena types ([`Document`], [`Node`], [`NodeId`],
//!   [`NodeKind`], [`Doctype`], [`format_dom`]).
//! * `parse`: the `html5ever` driver. Only one symbol escapes:
//!   [`parse_html`].
//!
//! # Public surface
//!
//! ```ignore
//! use otisk::dom::{parse_html, Document, NodeId, NodeKind};
//!
//! let doc: Document = parse_html("<h1>Hello</h1>");
//! ```
//!
//! The selector adapter (in otisk-style) wraps `(NodeId, &Document)`
//! pairs in an `ElementRef` and implements `selectors::Element` against
//! that. The wrapper stays *out* of this crate so the DOM layer has no
//! dependency on the selectors crate.
//!
//! # What's deliberately missing
//!
//! * No DOM mutation API. The engine is one-shot per `SPECIFICATION.md`
//!   §2.2: after `parse_html` returns, the tree is read-only.
//! * No script-element execution (§2.3). `<script>` elements parse fine
//!   and the box-tree builder skips them.
//! * No fragment parsing entry point; nothing needs one.

mod parse;
mod toc;
mod tree;

#[cfg(test)]
mod tests;

pub use parse::parse_html;
pub use toc::generate_toc;
pub use tree::{format_dom, Doctype, Document, Node, NodeId, NodeKind, ProcessingInstructionData};
