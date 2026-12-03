//! AZW3 `kindle:pos:fid` targets must resolve to anchors that exist.
//!
//! KF8 positions are offsets into the *assembled* part (every fragment spliced
//! into its skeleton). Resolving them against the raw flow text instead put
//! TOC entries on the wrong element — another chapter, when several share one
//! skeleton file — and an element found only by its Amazon `aid` got a
//! `#aid-…` fragment whose id was then stripped from the content, so the link
//! dangled (39 of epictetus.azw3's 243 TOC entries).

use std::collections::HashMap;
use std::io::{Cursor, Read};
use std::path::Path;

use boko::Book;
use boko::export::{EpubExporter, Exporter};
use zip::ZipArchive;

const FIXTURE: &str = "tests/fixtures/epictetus.azw3";

/// Every `attr="…"` value in `text` (double-quoted only, as the exporter writes).
fn attr_values<'a>(text: &'a str, attr: &str) -> Vec<&'a str> {
    let needle = format!("{attr}=\"");
    text.match_indices(&needle)
        .filter_map(|(at, _)| {
            let rest = &text[at + needle.len()..];
            rest.find('"').map(|end| &rest[..end])
        })
        .collect()
}

fn export_epub() -> HashMap<String, String> {
    let book = Book::open(FIXTURE).expect("open epictetus.azw3");
    let mut buf = Cursor::new(Vec::new());
    EpubExporter::new()
        .export(&book, &mut buf)
        .expect("epub export");
    let mut zip = ZipArchive::new(Cursor::new(buf.into_inner())).expect("open epub zip");
    let mut files = HashMap::new();
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).expect("zip entry");
        let name = entry.name().expect("entry name").into_owned();
        if name.ends_with(".html") || name.ends_with(".xhtml") || name.ends_with(".ncx") {
            let mut text = String::new();
            entry.read_to_string(&mut text).expect("read entry");
            files.insert(name, text);
        }
    }
    files
}

#[test]
fn azw3_toc_and_link_fragments_exist_in_their_targets() {
    if !Path::new(FIXTURE).exists() {
        eprintln!("Skipping test - fixture not found: {FIXTURE}");
        return;
    }
    let files = export_epub();

    let mut checked = 0;
    let mut dangling = Vec::new();
    for (name, text) in &files {
        let dir = name.rsplit_once('/').map_or("", |(dir, _)| dir);
        let links = attr_values(text, "href")
            .into_iter()
            .chain(attr_values(text, "src"));
        for link in links {
            let Some((file, fragment)) = link.split_once('#') else {
                continue;
            };
            if link.contains("://") || fragment.is_empty() {
                continue;
            }
            let path = match file {
                "" => name.clone(),
                file if dir.is_empty() => file.to_string(),
                file => format!("{dir}/{file}"),
            };
            checked += 1;
            let target = files.get(&path).map(String::as_str).unwrap_or("");
            if !attr_values(target, "id").contains(&fragment) {
                dangling.push(format!("{name}: {link}"));
            }
        }
    }

    assert!(
        checked > 200,
        "expected the TOC's fragment links, checked only {checked}"
    );
    assert!(
        dangling.is_empty(),
        "{} of {checked} fragment links point at ids that do not exist:\n{}",
        dangling.len(),
        dangling.join("\n")
    );
}

#[test]
fn azw3_toc_entries_land_on_their_headings() {
    if !Path::new(FIXTURE).exists() {
        eprintln!("Skipping test - fixture not found: {FIXTURE}");
        return;
    }
    let files = export_epub();
    let ncx = files
        .iter()
        .find(|(name, _)| name.ends_with(".ncx"))
        .map(|(_, text)| text.as_str())
        .expect("toc.ncx");

    // The Enchiridion's numbered sections share one skeleton file; each must
    // land on its own section, whose text starts with the section number.
    let mut checked = 0;
    let mut misplaced = Vec::new();
    for nav_point in ncx.split("<navPoint").skip(1) {
        let label = nav_point
            .split_once("<text>")
            .and_then(|(_, rest)| rest.split_once("</text>"))
            .map(|(label, _)| label.trim())
            .unwrap_or_default();
        let is_roman = !label.is_empty() && label.chars().all(|c| "IVXLC".contains(c));
        let Some(src) = attr_values(nav_point, "src").first().copied() else {
            continue;
        };
        let Some((file, fragment)) = src.split_once('#') else {
            continue;
        };
        if !is_roman {
            continue;
        }
        let Some(doc) = files
            .iter()
            .find(|(name, _)| name.ends_with(file))
            .map(|(_, t)| t)
        else {
            continue;
        };
        let Some(at) = doc.find(&format!("id=\"{fragment}\"")) else {
            continue;
        };
        // Text right after the anchored element's start tag.
        let after = &doc[at..];
        let text: String = after
            .split('<')
            .filter_map(|piece| piece.split_once('>').map(|(_, text)| text))
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        checked += 1;
        // The numeral, not a longer one (`I` vs `II`); a footnote number
        // may follow it directly (`XXIX20 In every act…`).
        let lands = text
            .strip_prefix(label)
            .is_some_and(|rest| !rest.starts_with(|c: char| "IVXLC".contains(c)));
        if !lands {
            misplaced.push(format!(
                "{label} -> #{fragment}: {:?}",
                text.chars().take(30).collect::<String>()
            ));
        }
    }

    assert!(
        checked > 40,
        "expected the Enchiridion's numbered sections, checked {checked}"
    );
    assert!(
        misplaced.is_empty(),
        "{} of {checked} numbered TOC entries land on the wrong text:\n{}",
        misplaced.len(),
        misplaced.join("\n")
    );
}
