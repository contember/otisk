//! The ICC profile of a CMYK JPEG, as an `<img>` and inside an SVG.
//!
//! The box-tree builder puts the profile of every CMYK JPEG in the document
//! into [`BoxArena::icc_pool`](crate::tree::BoxArena::icc_pool), where the
//! pipeline looks for data a slim build is missing. The PDF emitter asks here
//! again to find the pool entry of a JPEG inside an SVG.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use otisk_color::IccProfile;
use otisk_image::icc_detect::sniff_jpeg;
use otisk_svg::SvgDocument;

use crate::tree::IccPoolEntry;

/// The ICC profile in the four-component `jpeg`, when that one has four
/// components too: `/N` has to match the samples, whatever the file claims.
/// Without one a PDF tags the image with the bundled Coated FOGRA39.
pub(crate) fn own_profile(jpeg: &[u8]) -> Option<Vec<u8>> {
    sniff_jpeg(jpeg)
        .and_then(|sniff| sniff.embedded_icc)
        .filter(|icc| IccProfile::load(icc).is_ok_and(|profile| profile.n_components() == 4))
}

/// The four-component JPEGs of one SVG and their profiles.
///
/// A file from outside can hold very many of them, so nothing here compares
/// every image with every other.
#[derive(Debug, Default)]
pub struct SvgCmykJpegs {
    /// Each JPEG with the index of its own profile in `own`; `None` stands
    /// for FOGRA39.
    jpegs: Vec<(Arc<Vec<u8>>, Option<usize>)>,
    /// The distinct profiles the JPEGs bring.
    own: Vec<Arc<Vec<u8>>>,
}

/// The pool entries of the profiles in an [`SvgCmykJpegs`].
struct Slots {
    own: Vec<Option<usize>>,
    fogra39: Option<usize>,
}

impl SvgCmykJpegs {
    /// Every four-component JPEG `doc` draws: in patterns, masks, clip paths,
    /// filters and nested SVGs too. One the SVG draws repeatedly is there
    /// once; equal files that it holds twice are there twice.
    #[must_use]
    pub fn of(doc: &SvgDocument) -> Self {
        let mut walk = Walk::default();
        walk.root(doc.tree.root());
        let mut found = Self::default();
        let mut index: HashMap<Arc<Vec<u8>>, usize> = HashMap::new();
        for jpeg in walk.jpegs {
            let profile = own_profile(&jpeg).map(|icc| {
                let icc = Arc::new(icc);
                *index.entry(icc).or_insert_with_key(|icc| {
                    found.own.push(icc.clone());
                    found.own.len() - 1
                })
            });
            found.jpegs.push((jpeg, profile));
        }
        found
    }

    /// Add the profiles `pool` does not have yet. In a slim build that has
    /// not been given the FOGRA39 file, that one is an empty entry.
    pub(crate) fn intern(&self, pool: &mut Vec<IccPoolEntry>) {
        let slots = self.slots(pool);
        let missing = |slot: &Option<usize>| slot.is_none();
        for (icc, _) in self.own.iter().zip(&slots.own).filter(|(_, s)| missing(s)) {
            pool.push(IccPoolEntry {
                bytes: icc.to_vec(),
                n_components: 4,
            });
        }
        if self.needs_fogra39() && slots.fogra39.is_none() {
            pool.push(IccPoolEntry {
                bytes: IccProfile::fogra39().bytes_or_empty().to_vec(),
                n_components: 4,
            });
        }
    }

    /// Each JPEG with the index of its profile in `pool`, without those whose
    /// profile is not there.
    #[must_use]
    pub fn in_pool(self, pool: &[IccPoolEntry]) -> Vec<(Arc<Vec<u8>>, usize)> {
        let slots = self.slots(pool);
        self.jpegs
            .into_iter()
            .filter_map(|(jpeg, own)| {
                let slot = own.map_or(slots.fogra39, |own| slots.own[own])?;
                Some((jpeg, slot))
            })
            .collect()
    }

    fn needs_fogra39(&self) -> bool {
        self.jpegs.iter().any(|(_, own)| own.is_none())
    }

    fn slots(&self, pool: &[IccPoolEntry]) -> Slots {
        let index: HashMap<&[u8], usize> = self
            .own
            .iter()
            .enumerate()
            .map(|(i, icc)| (icc.as_slice(), i))
            .collect();
        // Hashing a large profile costs more than knowing it cannot match.
        let lengths: HashSet<usize> = self.own.iter().map(|icc| icc.len()).collect();
        let fogra39 = self.needs_fogra39().then(IccProfile::fogra39);
        let mut slots = Slots {
            own: vec![None; self.own.len()],
            fogra39: None,
        };
        for (slot, entry) in pool.iter().enumerate() {
            if entry.n_components != 4 {
                continue;
            }
            if let Some(fogra39) = &fogra39 {
                if slots.fogra39.is_none() && entry.bytes == fogra39.bytes_or_empty() {
                    slots.fogra39 = Some(slot);
                }
            }
            if lengths.contains(&entry.bytes.len()) {
                if let Some(&own) = index.get(entry.bytes.as_slice()) {
                    slots.own[own].get_or_insert(slot);
                }
            }
        }
        slots
    }
}

/// Collects the four-component JPEGs of an SVG tree, each subtree and each
/// file once however often it is used.
#[derive(Default)]
struct Walk {
    jpegs: Vec<Arc<Vec<u8>>>,
    /// Addresses of the files and the shared subtrees already seen. The
    /// borrowed tree keeps them all alive.
    files: HashSet<*const Vec<u8>>,
    roots: HashSet<*const usvg::Group>,
}

impl Walk {
    /// Walk a pattern, mask, clip path, filter image or nested SVG. False
    /// when that has been done.
    fn root(&mut self, root: &usvg::Group) -> bool {
        let new = self.roots.insert(std::ptr::from_ref(root));
        if new {
            self.group(root);
        }
        new
    }

    fn group(&mut self, group: &usvg::Group) {
        // `Node::subroots` stops at the second link of these two chains.
        let mut clip_path = group.clip_path();
        while let Some(clip) = clip_path.filter(|clip| self.root(clip.root())) {
            clip_path = clip.clip_path();
        }
        let mut mask = group.mask();
        while let Some(link) = mask.filter(|mask| self.root(mask.root())) {
            mask = link.mask();
        }
        for filter in group.filters() {
            for primitive in filter.primitives() {
                if let usvg::filter::Kind::Image(image) = primitive.kind() {
                    self.root(image.root());
                }
            }
        }
        for node in group.children() {
            match node {
                usvg::Node::Group(group) => self.group(group),
                usvg::Node::Image(image) => {
                    if let usvg::ImageKind::JPEG(data) = image.kind() {
                        if self.files.insert(Arc::as_ptr(data))
                            && otisk_jpeg::cmyk_samples(data).is_some()
                        {
                            self.jpegs.push(data.clone());
                        }
                    }
                    node.subroots(|root| {
                        self.root(root);
                    });
                }
                usvg::Node::Path(_) | usvg::Node::Text(_) => node.subroots(|root| {
                    self.root(root);
                }),
            }
        }
    }
}
