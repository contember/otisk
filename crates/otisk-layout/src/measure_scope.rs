//! State shared by every inline measurement of one layout pass: the
//! inline-block results already computed, and the time the pass may take.
//!
//! An inline-block is sized shrink-to-fit, so measuring one lays its
//! interior out three times: at the two intrinsic-width probes and at the
//! used width. Each of those lays out the inline-blocks inside it the same
//! way, so without remembered results `n` nested inline-blocks cost `3^n`
//! layouts. With them, a box is laid out once per distinct used width.

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use otisk_box_tree::BoxId;
use rustc_hash::FxHashMap;

use crate::inline_block::InlineBlockFragment;

/// The moment after which layout stops measuring.
///
/// There is no clock on `wasm32-unknown-unknown`: a deadline never passes
/// there, and the host enforces its own limit.
#[derive(Clone, Copy, Debug)]
pub struct LayoutDeadline {
    #[cfg(not(target_arch = "wasm32"))]
    at: std::time::Instant,
}

impl LayoutDeadline {
    /// A deadline that passes at `at`.
    #[cfg(not(target_arch = "wasm32"))]
    #[must_use]
    pub fn at(at: std::time::Instant) -> Self {
        Self { at }
    }

    /// Whether the deadline has passed.
    #[must_use]
    pub fn passed(&self) -> bool {
        #[cfg(not(target_arch = "wasm32"))]
        {
            std::time::Instant::now() >= self.at
        }
        #[cfg(target_arch = "wasm32")]
        {
            false
        }
    }
}

/// See the module docs. One scope serves one arena and one font provider;
/// the results it holds are only valid for those.
#[derive(Default)]
pub(crate) struct MeasureScope {
    /// `(min-content, max-content)` content widths per inline-block.
    intrinsic: RefCell<FxHashMap<BoxId, (f32, f32)>>,
    /// Laid-out inline-blocks by the bits of their used content width,
    /// which together with the box decides the whole fragment.
    fragments: RefCell<FxHashMap<(BoxId, u32), Arc<InlineBlockFragment>>>,
    deadline: Option<LayoutDeadline>,
    timed_out: Cell<bool>,
}

impl MeasureScope {
    pub(crate) fn set_deadline(&mut self, deadline: Option<LayoutDeadline>) {
        self.deadline = deadline;
    }

    /// Whether the deadline has passed. Once it has, every measurement
    /// returns an empty layout, so the pass unwinds quickly; its result is
    /// meaningless and the caller reports the timeout instead.
    pub(crate) fn out_of_time(&self) -> bool {
        if !self.timed_out.get() && self.deadline.is_some_and(|d| d.passed()) {
            self.timed_out.set(true);
        }
        self.timed_out.get()
    }

    /// Whether a measurement was cut short by the deadline.
    pub(crate) fn timed_out(&self) -> bool {
        self.timed_out.get()
    }

    // Looking up and remembering are separate calls, rather than one that
    // takes a closure, because the measurement in between recurses: each
    // frame saved is saved once per level of nesting.

    /// The intrinsic widths of `id`, if it was measured before.
    pub(crate) fn intrinsic_widths(&self, id: BoxId) -> Option<(f32, f32)> {
        self.intrinsic.borrow().get(&id).copied()
    }

    pub(crate) fn remember_intrinsic_widths(&self, id: BoxId, widths: (f32, f32)) {
        self.intrinsic.borrow_mut().insert(id, widths);
    }

    /// The fragment of `id` at `content_width_pt`, if it was laid out before.
    pub(crate) fn fragment(
        &self,
        id: BoxId,
        content_width_pt: f32,
    ) -> Option<Arc<InlineBlockFragment>> {
        let key = (id, content_width_pt.to_bits());
        self.fragments.borrow().get(&key).cloned()
    }

    pub(crate) fn remember_fragment(
        &self,
        id: BoxId,
        content_width_pt: f32,
        fragment: InlineBlockFragment,
    ) -> Arc<InlineBlockFragment> {
        let fragment = Arc::new(fragment);
        self.fragments
            .borrow_mut()
            .insert((id, content_width_pt.to_bits()), Arc::clone(&fragment));
        fragment
    }
}
