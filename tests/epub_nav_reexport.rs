//! Regression tests: EPUB -> EPUB export regenerates the nav document, so the
//! source's own nav must not also be re-bundled as an ordinary asset.
//!
//! Re-bundling it left a stale copy behind on every pass. A book exported by
//! boko already holds `nav.xhtml` (stale copy) plus `boko-nav.xhtml` (the
//! generated nav), and exporting it again wrote `OEBPS/boko-nav.xhtml` twice,
//! failing with a duplicate-filename ZIP error.

use std::collections::HashSet;
use std::io::{Cursor, Read, Write};

use boko::Book;
use boko::model::Format;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const CONTAINER_XML: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>
"#;

fn xhtml(title: &str, body: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<!DOCTYPE html>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
<head><title>{title}</title></head>
<body>{body}</body>
</html>
"#
    )
}

/// A nav document whose TOC links are relative to `prefix` (the nav's own
/// directory relative to the chapters).
fn nav_doc(prefix: &str) -> String {
    xhtml(
        "Contents",
        &format!(
            r#"<nav epub:type="toc"><ol>
<li><a href="{prefix}ch1.xhtml">One</a></li>
<li><a href="{prefix}ch2.xhtml">Two</a></li>
</ol></nav>"#
        ),
    )
}

/// OPF with two chapters under `text/`, plus the given extra manifest items
/// and extra spine itemrefs (both inserted verbatim).
fn opf(extra_items: &str, spine_prefix: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="bookid">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:identifier id="bookid">urn:uuid:nav-reexport-test</dc:identifier>
    <dc:title>Nav Reexport</dc:title>
    <dc:language>en</dc:language>
  </metadata>
  <manifest>
{extra_items}    <item id="ch1" href="text/ch1.xhtml" media-type="application/xhtml+xml"/>
    <item id="ch2" href="text/ch2.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine>
{spine_prefix}    <itemref idref="ch1"/>
    <itemref idref="ch2"/>
  </spine>
</package>
"#
    )
}

fn build_epub(entries: &[(&str, String)]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
    let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    let deflated = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);

    zip.start_file("mimetype", stored).unwrap();
    zip.write_all(b"application/epub+zip").unwrap();
    zip.start_file("META-INF/container.xml", deflated).unwrap();
    zip.write_all(CONTAINER_XML.as_bytes()).unwrap();
    for (name, content) in entries {
        zip.start_file(*name, deflated).unwrap();
        zip.write_all(content.as_bytes()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn chapters() -> Vec<(&'static str, String)> {
    vec![
        (
            "OEBPS/text/ch1.xhtml",
            xhtml("One", "<h1>One</h1><p>First.</p>"),
        ),
        (
            "OEBPS/text/ch2.xhtml",
            xhtml("Two", "<h1>Two</h1><p>Second.</p>"),
        ),
    ]
}

fn export_epub(data: &[u8]) -> Vec<u8> {
    let book = Book::from_bytes(data, Format::Epub).expect("open EPUB");
    let mut out = Cursor::new(Vec::new());
    book.export(Format::Epub, &mut out).expect("export EPUB");
    out.into_inner()
}

struct Exported {
    names: Vec<String>,
    opf: String,
}

fn inspect(data: &[u8]) -> Exported {
    let mut zip = ZipArchive::new(Cursor::new(data)).expect("valid ZIP");
    let names: Vec<String> = zip
        .file_names()
        .map(|name| name.expect("entry name").into_owned())
        .collect();
    let mut opf = String::new();
    zip.by_name("OEBPS/content.opf")
        .expect("content.opf")
        .read_to_string(&mut opf)
        .unwrap();
    Exported { names, opf }
}

/// Export `source` several times in a row (each pass reading the previous
/// output) and check the invariants after every pass. Returns the last output.
fn assert_stable_reexports(source: Vec<u8>, expected_nav: &str, expected_xhtml: usize) -> Vec<u8> {
    let mut data = source;
    for pass in 1..=3 {
        data = export_epub(&data);
        let out = inspect(&data);

        let unique: HashSet<&String> = out.names.iter().collect();
        assert_eq!(
            unique.len(),
            out.names.len(),
            "pass {pass}: duplicate ZIP entries {:?}",
            out.names
        );

        assert_eq!(
            out.opf.matches(r#"properties="nav""#).count(),
            1,
            "pass {pass}: exactly one nav item expected in\n{}",
            out.opf
        );
        let nav_href = expected_nav.strip_prefix("OEBPS/").unwrap();
        assert!(
            out.opf.contains(&format!(
                r#"href="{nav_href}" media-type="application/xhtml+xml" properties="nav""#
            )),
            "pass {pass}: nav expected at {expected_nav} in\n{}",
            out.opf
        );

        let xhtml = out.names.iter().filter(|n| n.ends_with(".xhtml")).count();
        assert_eq!(
            xhtml, expected_xhtml,
            "pass {pass}: stale nav copies accumulated: {:?}",
            out.names
        );

        let book = Book::from_bytes(&data, Format::Epub).unwrap();
        let titles: Vec<&str> = book.toc().iter().map(|e| e.title.as_str()).collect();
        assert_eq!(titles, ["One", "Two"], "pass {pass}: TOC lost");
    }
    data
}

#[test]
fn source_nav_is_regenerated_not_copied() {
    let mut entries = vec![
        (
            "OEBPS/content.opf",
            opf(
                r#"    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
"#,
                "",
            ),
        ),
        ("OEBPS/nav.xhtml", nav_doc("text/")),
    ];
    entries.extend(chapters());

    // Two chapters + the one regenerated nav, at the source nav's path.
    assert_stable_reexports(build_epub(&entries), "OEBPS/nav.xhtml", 3);
}

#[test]
fn reexporting_boko_output_with_a_stale_nav_copy_succeeds() {
    // The shape of a book boko exported before this fix: the original nav
    // survived as a plain asset and the generated one is `boko-nav.xhtml`.
    let mut entries = vec![
        (
            "OEBPS/content.opf",
            opf(
                r#"    <item id="asset_4" href="nav.xhtml" media-type="application/xhtml+xml"/>
    <item id="nav" href="boko-nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
"#,
                "",
            ),
        ),
        ("OEBPS/nav.xhtml", nav_doc("text/")),
        ("OEBPS/boko-nav.xhtml", nav_doc("text/")),
    ];
    entries.extend(chapters());

    // The stale plain-asset copy can't be told apart from content, so it is
    // kept, but it no longer multiplies and nothing collides.
    assert_stable_reexports(build_epub(&entries), "OEBPS/boko-nav.xhtml", 4);
}

#[test]
fn nav_listed_in_the_spine_stays_a_chapter() {
    let mut entries = vec![
        (
            "OEBPS/content.opf",
            opf(
                r#"    <item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
"#,
                r#"    <itemref idref="nav"/>
"#,
            ),
        ),
        ("OEBPS/nav.xhtml", nav_doc("text/")),
    ];
    entries.extend(chapters());

    // First pass: the visible TOC page stays a chapter at nav.xhtml, so the
    // generated nav goes to the next free name. Later passes see a plain
    // chapter plus that nav, and keep both without growing.
    let data = export_epub(&build_epub(&entries));
    let out = inspect(&data);
    assert!(out.names.iter().any(|n| n == "OEBPS/nav.xhtml"));
    assert_stable_reexports(data, "OEBPS/boko-nav.xhtml", 4);
}

#[test]
fn nav_in_a_subdirectory_is_regenerated_at_the_content_root() {
    // The generated nav's hrefs are relative to OEBPS/, so it must not reuse
    // a nested source path. A stylesheet elsewhere keeps the content root at
    // OEBPS/ rather than OEBPS/text/.
    let mut entries = vec![
        (
            "OEBPS/content.opf",
            opf(
                r#"    <item id="nav" href="text/toc.xhtml" media-type="application/xhtml+xml" properties="nav"/>
    <item id="css" href="styles/book.css" media-type="text/css"/>
"#,
                "",
            ),
        ),
        ("OEBPS/text/toc.xhtml", nav_doc("")),
        ("OEBPS/styles/book.css", "p { margin: 0; }".to_string()),
    ];
    entries.extend(chapters());

    let data = assert_stable_reexports(build_epub(&entries), "OEBPS/nav.xhtml", 3);
    assert!(
        !inspect(&data)
            .names
            .iter()
            .any(|n| n.ends_with("toc.xhtml"))
    );
}
