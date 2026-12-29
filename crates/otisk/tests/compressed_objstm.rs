//! Issue 118/119 — compressed object streams (lopdf post-process),
//! verified end-to-end through the public Engine.
//!
//! These tests render real documents and then assert on the
//! `rebuild_with_objstm` post-process output. They lived in
//! `pdf/objstm_post.rs` while pdf was an engine module, but the emitter is
//! now the `otisk-pdf` crate and these drive the full `otisk::Engine`, so
//! they belong here at the engine level. Gated on `compressed-objstm`
//! (the feature that enables the lopdf post-process).
#![cfg(feature = "compressed-objstm")]

mod tests {
    use lopdf::Document;
    use otisk::pdf::rebuild_with_objstm;
    use otisk::RenderOptions;
    use otisk::{Engine, InMemoryResolver};
    use std::path::PathBuf;

    /// Tiny but real PDF rendered through the production pipeline.
    /// Used by tests that only need "any valid PDF the engine emits".
    fn render_hello_world() -> Vec<u8> {
        let engine = Engine::builder()
            .build()
            .expect("default builder must succeed");
        engine
            .render(
                "<!doctype html><html><body><p>hello world</p></body></html>",
                "p { color: black; }",
            )
            .expect("hello-world render must succeed")
            .bytes
    }

    fn fixture_path(name: &str, suffix: &str) -> PathBuf {
        let mut p = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        p.push("tests");
        p.push("fixtures");
        p.push("visual");
        p.push(format!("{name}{suffix}"));
        p
    }

    /// Issue 118 — render `brand_brochure` via the public API. Same
    /// resolver shape as `tests/acrobat_preflight_proxies.rs` so the
    /// FOGRA39 + photo-asset graph is wired correctly.
    fn render_brand_brochure(compress_objstm: bool) -> Vec<u8> {
        use otisk::ColorProfile;
        let mut resolver = InMemoryResolver::new();
        resolver.add(
            "CoatedFOGRA39.icc",
            otisk::color::IccProfile::fogra39().bytes().to_vec(),
        );
        let logo =
            std::fs::read(fixture_path("", "assets/logo.png")).expect("brand_brochure logo asset");
        resolver.add("assets/logo.png", logo);

        let html = std::fs::read_to_string(fixture_path("brand_brochure", ".html"))
            .expect("brand_brochure.html");
        let css = std::fs::read_to_string(fixture_path("brand_brochure", ".css"))
            .expect("brand_brochure.css");

        let mut builder = Engine::builder()
            .with_asset_resolver(Box::new(resolver))
            .with_color_profile(ColorProfile::Fogra39);
        if compress_objstm {
            builder = builder.with_compress_objstm(true);
        }
        let engine = builder.build().expect("brand_brochure builder");
        engine
            .render(&html, &css)
            .expect("brand_brochure render")
            .bytes
    }

    /// Default-off contract — the pipeline must not run the post-
    /// process pass when `compress_objstm = false`. This is the
    /// regression guard for the WASM-parity SHA-256 baseline.
    #[test]
    fn default_off_keeps_bytes_unchanged() {
        let bytes = render_hello_world();
        // Re-render with the explicit-off flag — should be byte-
        // identical (the pipeline runs the same code path).
        let opts = RenderOptions::default();
        assert!(
            !opts.compress_objstm,
            "RenderOptions::default().compress_objstm must be false"
        );

        let engine = Engine::builder()
            .build()
            .expect("default builder must succeed");
        let again = engine
            .render(
                "<!doctype html><html><body><p>hello world</p></body></html>",
                "p { color: black; }",
            )
            .expect("hello-world re-render must succeed")
            .bytes;
        assert_eq!(bytes, again, "default render must be byte-deterministic");
    }

    /// Pass-through fallback — feeding bytes that lopdf cannot parse
    /// returns the original input verbatim. Tests the identity-on-
    /// failure contract documented on `rebuild_with_objstm`.
    #[test]
    fn malformed_input_returns_original_bytes() {
        let garbage = b"this is not a PDF file".to_vec();
        let out = rebuild_with_objstm(garbage.clone());
        assert_eq!(out, garbage, "garbage input must pass through identity");

        // A near-PDF — has the header but no xref / trailer — should
        // also fall back gracefully without a panic.
        let mut near_pdf = b"%PDF-1.7\n".to_vec();
        near_pdf.extend_from_slice(b"%\xE2\xE3\xCF\xD3\n");
        near_pdf.extend_from_slice(b"junk-without-trailer\n");
        let out2 = rebuild_with_objstm(near_pdf.clone());
        assert_eq!(out2, near_pdf, "near-PDF must pass through identity");
    }

    /// `brand_brochure` shrinks with the post-process pass on.
    ///
    /// Every stream is already compressed by the emitter, so what the pass
    /// saves is the `n 0 obj` envelopes and the xref table it replaces
    /// with object and cross-reference streams: under 1 % on this
    /// image- and profile-heavy fixture, which is why the bound is only
    /// "strictly smaller".
    #[test]
    fn brand_brochure_shrinks_with_compress_objstm() {
        let baseline = render_brand_brochure(false);
        let compressed = render_brand_brochure(true);

        let baseline_len = baseline.len();
        let compressed_len = compressed.len();
        eprintln!(
            "brand_brochure size: {baseline_len} -> {compressed_len} bytes ({:.2}% reduction)",
            (baseline_len - compressed_len) as f64 / baseline_len as f64 * 100.0,
        );
        assert!(
            compressed_len < baseline_len,
            "compressed output must be smaller: {baseline_len} -> {compressed_len}",
        );

        // Sanity: the output must still be a syntactically valid
        // PDF — the next test exercises the lopdf round-trip in
        // isolation; here we just spot-check the header.
        assert!(
            compressed.starts_with(b"%PDF-"),
            "compressed output must still carry a %PDF- header",
        );
        assert!(
            compressed.windows(5).any(|w| w == b"%%EOF"),
            "compressed output must still terminate with %%EOF",
        );
    }

    /// Output validity — round-trip the compressed PDF through
    /// `lopdf::Document::load_mem`. If lopdf can re-parse the
    /// compressed output (including dereferencing objects from the
    /// `/ObjStm` containers we wrote), the output is structurally
    /// valid.
    ///
    /// Deviation note: the Issue 118 spec mentions "pdfium-render +
    /// veraPDF" for output validity, but pdfium-render is only
    /// enabled under the `visual_regression` Cargo feature (not
    /// always on). The lopdf round-trip is the spec-allowed
    /// fallback. veraPDF runs separately in CI via the `verapdf`
    /// feature and `xtask/verapdf.sh`.
    #[test]
    fn compressed_output_round_trips_through_lopdf() {
        let compressed = render_brand_brochure(true);
        let doc = Document::load_mem(&compressed)
            .expect("compressed brand_brochure must round-trip through lopdf");

        // Must have a /Root reference in the trailer.
        let root_ref = doc
            .trailer
            .get(b"Root")
            .expect("trailer must carry /Root")
            .as_reference()
            .expect("/Root must be a reference");
        // The /Root catalog must exist in the object graph (after
        // ObjStm dereferencing, which lopdf::load_mem handles
        // transparently).
        let catalog = doc
            .get_object(root_ref)
            .expect("/Root must resolve to a catalog object");
        let dict = catalog.as_dict().expect("catalog must be a dictionary");
        assert!(
            dict.has_type(b"Catalog"),
            "/Root must be a /Type /Catalog dictionary",
        );

        // The Pages tree must dereference correctly.
        let pages_ref = dict
            .get(b"Pages")
            .expect("catalog must carry /Pages")
            .as_reference()
            .expect("/Pages must be a reference");
        let _ = doc
            .get_dictionary(pages_ref)
            .expect("/Pages must dereference to a dictionary");

        // At least one ObjStm container must exist in the output
        // — otherwise the post-process pass didn't do anything.
        let has_objstm = doc.objects.values().any(|o| {
            if let Ok(s) = o.as_stream() {
                s.dict.has_type(b"ObjStm")
            } else {
                false
            }
        });
        // After lopdf's load_mem materialises the ObjStm members
        // back into individual objects the container streams remain
        // in the object graph as well; this assertion guards against
        // a pass that emits no ObjStm at all.
        assert!(
            has_objstm,
            "compressed output must contain at least one /Type /ObjStm container",
        );
    }

    // -----------------------------------------------------------------
    // Issue 119 — cross-reference STREAM `/Type /XRef` invariants.
    //
    // Issue 118 already had to emit a cross-reference stream alongside
    // the `/ObjStm` containers (lopdf's legacy xref-table writer, as of 0.36
    // marks Type-2 entries as "unusable free" rows, producing a
    // syntactically invalid file). Issue 119 formalises that contract
    // with explicit tests so a regression that drops back to the legacy
    // `xref<NL>0 N` table surfaces here — not at a downstream PDF/X-4
    // viewer or the veraPDF gate.
    // -----------------------------------------------------------------

    /// Issue 119 — the compressed output's trailer block carries a
    /// `/Type /XRef` cross-reference stream, with the `W` field-widths
    /// array and a `/Size` count. We assert against the raw bytes
    /// (the xref-stream object's dict header is ASCII and located
    /// before the FlateDecode'd binary entries blob), so a regression
    /// that swaps the cross-reference back to a legacy `xref` table
    /// fails this test directly rather than at the veraPDF gate.
    #[test]
    fn issue_119_compressed_output_contains_xref_stream() {
        let compressed = render_brand_brochure(true);
        // `windows()` byte-search is sufficient — the xref-stream
        // dict tokens are plain ASCII inside the trailing `<<…>>`
        // dictionary that precedes the FlateDecode'd binary payload.
        assert!(
            compressed
                .windows(b"/Type /XRef".len())
                .any(|w| w == b"/Type /XRef")
                || compressed
                    .windows(b"/Type/XRef".len())
                    .any(|w| w == b"/Type/XRef"),
            "compressed output must carry a `/Type /XRef` cross-reference stream dict entry",
        );
        // The `/W` field-widths array is mandatory on `/Type /XRef`
        // streams (ISO 32000-1 §7.5.8). Our emitter hard-codes
        // `W=[1 4 2]`.
        assert!(
            compressed
                .windows(b"/W[1 4 2]".len())
                .any(|w| w == b"/W[1 4 2]")
                || compressed
                    .windows(b"/W [1 4 2]".len())
                    .any(|w| w == b"/W [1 4 2]")
                || compressed
                    .windows(b"/W[ 1 4 2 ]".len())
                    .any(|w| w == b"/W[ 1 4 2 ]"),
            "xref-stream dict must declare W=[1 4 2] field widths",
        );
        // `/Size N` — the highest object id + 1 (also mandatory).
        assert!(
            compressed.windows(b"/Size ".len()).any(|w| w == b"/Size ")
                || compressed.windows(b"/Size".len()).any(|w| w == b"/Size"),
            "xref-stream dict must declare /Size",
        );
    }

    /// Issue 119 — the compressed output must NOT carry a legacy
    /// `xref<NL>0 N` cross-reference table. The legacy table is what
    /// pdf-writer emits in the default-off path; once `compress_objstm`
    /// flips on we exclusively emit a `/Type /XRef` stream.
    #[test]
    fn issue_119_compressed_output_has_no_legacy_xref_table() {
        let compressed = render_brand_brochure(true);
        // The legacy xref-table header is the literal bytes `xref`
        // followed by a newline and then the first subsection's
        // `<first-id> <count>` line. The post-process pass strips it
        // entirely.
        let lf_marker = b"\nxref\n0 ";
        let crlf_marker = b"\nxref\r\n0 ";
        assert!(
            !compressed.windows(lf_marker.len()).any(|w| w == lf_marker),
            "compressed output must not carry a legacy `\\nxref\\n0 …` table header",
        );
        assert!(
            !compressed
                .windows(crlf_marker.len())
                .any(|w| w == crlf_marker),
            "compressed output must not carry a legacy `\\nxref\\r\\n0 …` table header",
        );
    }

    /// Issue 119 — after lopdf re-parses the compressed output, the
    /// xref-stream's dict must carry every required key per
    /// ISO 32000-1 §7.5.8: `/Type /XRef`, `/Size`, `/Root`. The
    /// `/Info` and `/ID` keys are optional but we forward them when
    /// the source trailer had them — `brand_brochure` carries `Info`,
    /// so it MUST be present here.
    ///
    /// lopdf's `Document::load_mem` consumes a parsed cross-reference
    /// stream object and merges the surviving dict keys into
    /// `doc.trailer` (it strips `/Length`, `/W`, `/Index` during
    /// parsing — those are representation-level, not semantic — so we
    /// verify `/W` directly against the raw bytes in
    /// `issue_119_compressed_output_contains_xref_stream`). The keys
    /// asserted here are the surviving "trailer view" the lopdf
    /// reader API exposes — exactly what a downstream reader uses to
    /// dereference the catalog.
    #[test]
    fn issue_119_xref_stream_carries_required_dict_entries() {
        let compressed = render_brand_brochure(true);
        let doc = Document::load_mem(&compressed)
            .expect("compressed brand_brochure must round-trip through lopdf");

        let dict = &doc.trailer;

        // /Type /XRef — lopdf merges the xref-stream dict into
        // `doc.trailer`, so the trailer view itself must carry the
        // type tag.
        assert!(
            dict.has_type(b"XRef"),
            "trailer (merged xref-stream dict) must declare /Type /XRef",
        );

        // /Size N — present and > 0.
        let size = dict
            .get(b"Size")
            .expect("trailer must carry /Size")
            .as_i64()
            .expect("/Size must be an integer");
        assert!(size > 0, "/Size must be positive, got {size}");

        // /Root — present and a reference.
        let _root_ref = dict
            .get(b"Root")
            .expect("trailer must carry /Root")
            .as_reference()
            .expect("/Root must be a reference");

        // /Info — forwarded from source trailer (brand_brochure
        // does carry one). Absence here is a regression in the
        // forwarding logic in `write_xref_stream`.
        let _info_ref = dict
            .get(b"Info")
            .expect("trailer must forward /Info from the source trailer")
            .as_reference()
            .expect("/Info must be a reference");

        // The xref index lopdf built from the stream must contain
        // entries — empty xref means "nothing to dereference", which
        // would mean we emitted a broken stream. lopdf exposes the
        // xref via `Document::reference_table`-equivalent at
        // `doc.reference_table.entries`.
        assert!(
            !doc.reference_table.entries.is_empty(),
            "xref-stream must decode into a non-empty xref table",
        );
    }

    /// Issue 430 — the cross-reference stream object must itself be
    /// listed in the xref data with a Type-1 entry at its own offset
    /// (ISO 32000-1 §7.5.8; validators flag "xref stream not in xref"
    /// otherwise). We read the xref-stream object id + offset off the
    /// raw bytes (the `startxref` pointer aims at its `N 0 obj`
    /// header) and assert the decoded table carries a matching
    /// `Normal` entry for it.
    #[test]
    fn issue_430_xref_stream_has_self_entry() {
        let compressed = render_brand_brochure(true);

        // Parse the startxref pointer off the file tail.
        let marker = b"\nstartxref\n";
        let sx = compressed
            .windows(marker.len())
            .rposition(|w| w == marker)
            .expect("compressed output must carry startxref");
        let after = &compressed[sx + marker.len()..];
        let digits: String = after
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .map(|&b| b as char)
            .collect();
        let xref_offset: u32 = digits.parse().expect("startxref offset must be numeric");

        // The bytes at that offset are the xref stream's own
        // `<id> 0 obj` header — read the id.
        let at = &compressed[xref_offset as usize..];
        let id_digits: String = at
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .map(|&b| b as char)
            .collect();
        let xref_id: u32 = id_digits.parse().expect("object id at startxref offset");

        let doc = Document::load_mem(&compressed)
            .expect("compressed brand_brochure must round-trip through lopdf");
        match doc.reference_table.entries.get(&xref_id) {
            Some(lopdf::xref::XrefEntry::Normal { offset, generation }) => {
                assert_eq!(
                    *offset, xref_offset,
                    "self-entry must point at the xref stream's own offset"
                );
                assert_eq!(*generation, 0, "self-entry generation must be 0");
            }
            other => {
                panic!("xref stream object {xref_id} must have a Type-1 self-entry, got {other:?}")
            }
        }
    }

    /// Issue 430 — `qpdf --check` structural pass over the objstm
    /// output (the self-entry closes qpdf's "cross-reference stream
    /// not in xref" complaint class). Degrades to skip without qpdf
    /// on PATH, per CI policy.
    #[test]
    fn issue_430_qpdf_check_passes_on_objstm_output() {
        use std::process::Command;
        if Command::new("qpdf").arg("--version").output().is_err() {
            eprintln!("  skipping qpdf --check pass — qpdf not found on PATH");
            return;
        }
        let compressed = render_brand_brochure(true);
        let mut path = std::env::temp_dir();
        path.push(format!("otisk-issue430-objstm-{}.pdf", std::process::id()));
        std::fs::write(&path, &compressed).expect("write objstm output to temp");
        let out = Command::new("qpdf")
            .arg("--check")
            .arg(&path)
            .output()
            .expect("run qpdf --check");
        let _ = std::fs::remove_file(&path);
        assert!(
            out.status.success(),
            "qpdf --check must pass on the objstm output;\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
