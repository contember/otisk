//! The ICC profile of a CMYK JPEG, as an `<img>` and inside an SVG.
//!
//! The box-tree builder puts the profile of every CMYK JPEG in the document
//! into [`BoxArena::icc_pool`](crate::tree::BoxArena::icc_pool), where the
//! pipeline looks for data a slim build is missing. The PDF emitter asks here
//! again to find the pool entry of a JPEG inside an SVG.

use std::sync::Arc;

use otisk_color::IccProfile;
use otisk_image::icc_detect::sniff_jpeg;
use otisk_svg::SvgDocument;

/// The profile a PDF tags the four-component `jpeg` with: its own when that
/// one has four components too, else the bundled Coated FOGRA39. Empty when a
/// slim build has not been given the FOGRA39 file.
#[must_use]
pub fn cmyk_jpeg_profile(jpeg: &[u8]) -> Vec<u8> {
    sniff_jpeg(jpeg)
        .and_then(|sniff| sniff.embedded_icc)
        // `/N` has to match the samples, whatever the file claims.
        .filter(|icc| IccProfile::load(icc).is_ok_and(|profile| profile.n_components() == 4))
        .unwrap_or_else(|| IccProfile::fogra39().bytes_or_empty().to_vec())
}

/// Every four-component JPEG `doc` draws, each once, in document order:
/// in patterns, masks, clip paths, filters and nested SVGs too.
#[must_use]
pub fn cmyk_jpegs_in_svg(doc: &SvgDocument) -> Vec<Arc<Vec<u8>>> {
    fn visit(group: &usvg::Group, found: &mut Vec<Arc<Vec<u8>>>) {
        for node in group.children() {
            match node {
                usvg::Node::Group(group) => visit(group, found),
                usvg::Node::Image(image) => {
                    if let usvg::ImageKind::JPEG(data) = image.kind() {
                        if otisk_jpeg::cmyk_samples(data).is_some() && !found.contains(data) {
                            found.push(data.clone());
                        }
                    }
                }
                _ => {}
            }
            node.subroots(|group| visit(group, found));
        }
    }
    let mut found = Vec::new();
    visit(doc.tree.root(), &mut found);
    found
}
