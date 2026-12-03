//! High-performance HTML transformation for MOBI/KF8 processing.
//!
//! Handles kindle: reference transformation and attribute stripping.

use bstr::ByteSlice;
use memchr::memmem;

use super::parser::DivElement;

/// Parse Kindle base32 encoding (0-9A-V) to number.
#[inline]
pub fn parse_base32(s: &[u8]) -> usize {
    let mut result = 0usize;
    for &b in s {
        result = result.wrapping_mul(32);
        let val = match b {
            b'0'..=b'9' => (b - b'0') as usize,
            b'A'..=b'V' => (b - b'A') as usize + 10,
            b'a'..=b'v' => (b - b'a') as usize + 10,
            _ => continue,
        };
        result = result.wrapping_add(val);
    }
    result
}

/// Result of finding a kindle reference in the input.
struct KindleRef {
    /// End position (after closing quote/paren).
    end: usize,
    /// Type of reference.
    kind: RefKind,
}

enum RefKind {
    /// kindle:flow:XXXX?mime=...
    Flow { flow_num: usize },
    /// kindle:pos:fid:XXXX:off:YYYY
    PosFid { elem_idx: usize, offset: usize },
    /// kindle:pos:fid:XXXX (old format)
    PosFidOld { elem_idx: usize },
    /// kindle:embed:XXXX?mime=...
    Embed { img_idx: usize, ext: &'static str },
    /// Malformed reference to remove.
    Malformed,
}

/// Transform kindle: references in HTML to standard EPUB-style paths.
///
/// Converts:
/// - `kindle:flow:XXXX` → `styles/styleNNNN.css`
/// - `kindle:pos:fid:XXXX:off:YYYY` → `partNNNN.html#id` or `partNNNN.html`
/// - `kindle:embed:XXXX` → `images/image_NNNN.ext`
pub fn transform_kindle_refs(
    html: &[u8],
    elems: &[DivElement],
    anchors: &AnchorResolver<'_>,
) -> Vec<u8> {
    let mut output = Vec::with_capacity(html.len());
    let mut pos = 0;

    let finder = memmem::Finder::new(b"kindle:");

    while let Some(rel_start) = finder.find(&html[pos..]) {
        let start = pos + rel_start;
        output.extend_from_slice(&html[pos..start]);

        if let Some(kindle_ref) = parse_kindle_ref(&html[start..]) {
            let replacement = generate_replacement(&kindle_ref, elems, anchors);
            output.extend_from_slice(&replacement);
            pos = start + kindle_ref.end;
        } else {
            output.extend_from_slice(b"kindle:");
            pos = start + 7;
        }
    }

    output.extend_from_slice(&html[pos..]);
    output
}

/// Parse a kindle: reference starting at the given position.
fn parse_kindle_ref(data: &[u8]) -> Option<KindleRef> {
    if !data.starts_with(b"kindle:") {
        return None;
    }

    let end_pos = data[7..]
        .iter()
        .position(|&b| b == b'"' || b == b'\'' || b == b')')?;
    let end = 7 + end_pos;
    let content = &data[7..end];

    let kind = if content.starts_with(b"flow:") {
        let id_end = content[5..].find_byte(b'?').unwrap_or(content.len() - 5);
        let flow_num = parse_base32(&content[5..5 + id_end]);
        RefKind::Flow { flow_num }
    } else if content.starts_with(b"pos:fid:") {
        parse_pos_fid(content)
    } else if content.starts_with(b"embed:") {
        let id_end = content[6..].find_byte(b'?').unwrap_or(content.len() - 6);
        let img_num = parse_base32(&content[6..6 + id_end]);
        let img_idx = img_num.saturating_sub(1);

        let ext = if content.find(b"image/png").is_some() {
            "png"
        } else if content.find(b"image/gif").is_some() {
            "gif"
        } else {
            "jpg"
        };

        RefKind::Embed { img_idx, ext }
    } else {
        RefKind::Malformed
    };

    Some(KindleRef { end, kind })
}

/// Parse kindle:pos:fid:... format.
fn parse_pos_fid(content: &[u8]) -> RefKind {
    let rest = &content[8..]; // After "pos:fid:"

    let fid_end = rest.find_byte(b':').unwrap_or(rest.len());
    let elem_idx = parse_base32(&rest[..fid_end]);

    if fid_end < rest.len() && rest[fid_end..].starts_with(b":off:") {
        let off_start = fid_end + 5;
        let offset = parse_base32(&rest[off_start..]);
        RefKind::PosFid { elem_idx, offset }
    } else {
        RefKind::PosFidOld { elem_idx }
    }
}

/// Every `kindle:pos:fid:XXXX:off:YYYY` target in `html`, as
/// `(file_number, position)` — see [`pos_fid_position`].
pub fn pos_fid_targets(html: &[u8], elems: &[DivElement]) -> Vec<(usize, usize)> {
    memmem::find_iter(html, b"kindle:pos:fid:")
        .filter_map(|start| match parse_kindle_ref(&html[start..])?.kind {
            RefKind::PosFid { elem_idx, offset } => pos_fid_position(elems, elem_idx, offset),
            _ => None,
        })
        .collect()
}

/// Where `kindle:pos:fid` (or an NCX `pos_fid`) points: the fragment's file
/// number, and its `insert_pos` plus the offset — a position in the
/// *assembled* rawML, which [`AnchorResolver`] understands.
pub fn pos_fid_position(
    elems: &[DivElement],
    elem_idx: usize,
    offset: usize,
) -> Option<(usize, usize)> {
    let elem = elems.get(elem_idx)?;
    // Both operands are attacker-controlled (insert_pos parses from the
    // div-index entry name, offset from base32 in the book's own HTML); an
    // unchecked add aborts in release builds.
    Some((
        elem.file_number as usize,
        (elem.insert_pos as usize).saturating_add(offset),
    ))
}

/// Generate replacement text for a kindle reference.
fn generate_replacement(
    kindle_ref: &KindleRef,
    elems: &[DivElement],
    anchors: &AnchorResolver<'_>,
) -> Vec<u8> {
    match &kindle_ref.kind {
        RefKind::Flow { flow_num } => {
            let css_idx = flow_num.saturating_sub(1);
            format!("styles/style{:04}.css", css_idx).into_bytes()
        }
        RefKind::PosFid { elem_idx, offset } => match pos_fid_position(elems, *elem_idx, *offset) {
            Some((file_number, pos)) => anchors.resolve(file_number, pos).href().into_bytes(),
            None => b"part0000.html".to_vec(),
        },
        RefKind::PosFidOld { elem_idx } => {
            let file_num = elems
                .get(*elem_idx)
                .map(|e| e.file_number as usize)
                .unwrap_or(0);
            format!("part{:04}.html", file_num).into_bytes()
        }
        RefKind::Embed { img_idx, ext } => {
            format!("images/image_{:04}.{}", img_idx, ext).into_bytes()
        }
        RefKind::Malformed => Vec::new(),
    }
}

/// One assembled KF8 part — a skeleton file with its fragments spliced back
/// in — and where it sits in assembled-rawML position space.
#[derive(Debug, Clone, Copy)]
pub struct PartSpan<'a> {
    /// Index of the part in reading order (its chapter index).
    pub index: usize,
    /// Skeleton file number (the `NNNN` of `partNNNN.html`).
    pub file_number: usize,
    /// The skeleton's `start_pos`: the part covers `[start, start + html.len())`.
    pub start: usize,
    /// The assembled markup.
    pub html: &'a [u8],
}

/// The anchor a `kindle:pos:fid` target resolves to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Anchor {
    /// An `id` (or legacy `name`) the element already carries.
    Id(String),
    /// The element carries only an Amazon `aid`. The fragment is
    /// `aid-{value}`, so the element must be given that `id` (see
    /// [`strip_kindle_attributes_keeping`]) or the link dangles.
    Aid(String),
}

impl Anchor {
    /// The URL fragment (without `#`) that addresses this anchor.
    pub fn fragment(&self) -> String {
        match self {
            Anchor::Id(id) => id.clone(),
            Anchor::Aid(aid) => format!("aid-{aid}"),
        }
    }
}

/// Where a `kindle:pos:fid` target lands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// Index of the part containing the position, if any.
    pub part: Option<usize>,
    /// File number of that part (or of the fragment, when no part contains
    /// the position).
    pub file_number: usize,
    /// Anchor to link to; `None` links to the top of the part.
    pub anchor: Option<Anchor>,
}

impl Target {
    /// `partNNNN.html[#fragment]`.
    pub fn href(&self) -> String {
        match &self.anchor {
            Some(anchor) => format!("part{:04}.html#{}", self.file_number, anchor.fragment()),
            None => format!("part{:04}.html", self.file_number),
        }
    }
}

/// Resolves `kindle:pos:fid` positions to anchors the way Kindle — and
/// KindleUnpack's `getIDTag` — do.
///
/// A fragment's `insert_pos`, and so `insert_pos + off`, is a position in the
/// *assembled* rawML, where every fragment has been spliced into its
/// skeleton. The raw flow text stores each skeleton followed by its
/// fragments instead, so the same offset there lands on whatever happens to
/// sit at that byte — another chapter entirely once several chapters share
/// one skeleton file.
pub struct AnchorResolver<'a> {
    parts: Vec<PartSpan<'a>>,
}

impl<'a> AnchorResolver<'a> {
    /// A resolver over the assembled parts of a book.
    pub fn new(parts: Vec<PartSpan<'a>>) -> Self {
        Self { parts }
    }

    /// Resolve a target given as `(file_number, position)` (see
    /// [`pos_fid_position`]). The part containing the position decides the
    /// file; a position outside every part links to the top of
    /// `file_number`, as KindleUnpack does.
    pub fn resolve(&self, file_number: usize, pos: usize) -> Target {
        let containing = self
            .parts
            .iter()
            .find(|p| pos >= p.start && pos - p.start < p.html.len());
        match containing {
            Some(part) => Target {
                part: Some(part.index),
                file_number: part.file_number,
                anchor: nearest_anchor(part.html, pos - part.start),
            },
            None => Target {
                part: self
                    .parts
                    .iter()
                    .find(|p| p.file_number == file_number)
                    .map(|p| p.index),
                file_number,
                anchor: None,
            },
        }
    }
}

/// KindleUnpack's `getIDTag`: the closest `id`/`name` — else `aid` — on the
/// tag at `offset` or on any tag before it. `None` once `<body` is reached:
/// the target is the top of the part.
fn nearest_anchor(html: &[u8], offset: usize) -> Option<Anchor> {
    let offset = offset.min(html.len());

    // A target at (or inside) a tag names that tag: search through its `>`.
    let mut end = offset;
    let next_lt = memchr::memchr(b'<', &html[offset..]).map(|i| offset + i);
    if let Some(gt) = memchr::memchr(b'>', &html[offset..]).map(|i| offset + i)
        && next_lt.is_none_or(|lt| lt == offset || gt < lt)
    {
        end = gt + 1;
    }

    let mut cursor = end;
    while let Some(lt) = memchr::memrchr(b'<', &html[..cursor]) {
        let tag_end = memchr::memchr(b'>', &html[lt..cursor]).map_or(cursor, |i| lt + i + 1);
        let tag = &html[lt..tag_end];
        cursor = lt;

        if is_start_tag(tag, b"body") {
            return None;
        }
        if tag.starts_with(b"</")
            || tag.starts_with(b"<!")
            || tag.starts_with(b"<?")
            || is_start_tag(tag, b"meta")
        {
            continue;
        }
        let id = attr_value(tag, b"id")
            .filter(|v| is_fragment_safe(v))
            .or_else(|| attr_value(tag, b"name").filter(|v| is_fragment_safe(v)));
        if let Some(id) = id {
            return Some(Anchor::Id(String::from_utf8_lossy(id).into_owned()));
        }
        if let Some(aid) = attr_value(tag, b"aid").filter(|v| is_fragment_safe(v)) {
            return Some(Anchor::Aid(String::from_utf8_lossy(aid).into_owned()));
        }
    }
    None
}

/// Whether `tag` is a `<name ...>` start tag (ASCII case-insensitive).
fn is_start_tag(tag: &[u8], name: &[u8]) -> bool {
    tag.len() > name.len()
        && tag[1..=name.len()].eq_ignore_ascii_case(name)
        && tag
            .get(name.len() + 1)
            .is_none_or(|&b| b.is_ascii_whitespace() || b == b'>' || b == b'/')
}

/// Value of attribute `want` (ASCII case-insensitive) in a start tag.
fn attr_value<'t>(tag: &'t [u8], want: &[u8]) -> Option<&'t [u8]> {
    // Skip `<` and the tag name.
    let mut i = tag
        .iter()
        .position(|&b| b.is_ascii_whitespace() || b == b'>' || b == b'/')?;
    loop {
        while i < tag.len() && (tag[i].is_ascii_whitespace() || tag[i] == b'/') {
            i += 1;
        }
        if i >= tag.len() || tag[i] == b'>' {
            return None;
        }
        let name_start = i;
        while i < tag.len()
            && !tag[i].is_ascii_whitespace()
            && !matches!(tag[i], b'=' | b'>' | b'/')
        {
            i += 1;
        }
        let name = &tag[name_start..i];
        while i < tag.len() && tag[i].is_ascii_whitespace() {
            i += 1;
        }
        let mut value: &[u8] = b"";
        if i < tag.len() && tag[i] == b'=' {
            i += 1;
            while i < tag.len() && tag[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < tag.len() && (tag[i] == b'"' || tag[i] == b'\'') {
                let quote = tag[i];
                let start = i + 1;
                i = start;
                while i < tag.len() && tag[i] != quote {
                    i += 1;
                }
                value = &tag[start..i];
                i = (i + 1).min(tag.len());
            } else {
                let start = i;
                while i < tag.len() && !tag[i].is_ascii_whitespace() && tag[i] != b'>' {
                    i += 1;
                }
                value = &tag[start..i];
            }
        }
        if name.eq_ignore_ascii_case(want) {
            return Some(value);
        }
    }
}

/// Whether an attribute value can be used verbatim as a URL fragment.
fn is_fragment_safe(value: &[u8]) -> bool {
    !value.is_empty()
        && !value.iter().any(|&b| {
            b.is_ascii_whitespace() || matches!(b, b'"' | b'\'' | b'<' | b'>' | b'#' | b'&')
        })
}

/// Strip Amazon-specific attributes from HTML.
///
/// Removes: aid="...", data-AmznRemoved..., data-AmznPageBreak="..." — except
/// that an `aid` value for which `keep_as_id` returns true becomes
/// `id="aid-{value}"` on an element without an `id` of its own: links
/// resolved to [`Anchor::Aid`] point there.
pub fn strip_kindle_attributes_keeping(html: &[u8], keep_as_id: impl Fn(&[u8]) -> bool) -> Vec<u8> {
    let mut output = Vec::with_capacity(html.len());
    let mut pos = 0;

    while pos < html.len() {
        if let Some(tag_start) = memchr::memchr(b'<', &html[pos..]) {
            let abs_tag_start = pos + tag_start;
            output.extend_from_slice(&html[pos..abs_tag_start]);

            if let Some(tag_end) = memchr::memchr(b'>', &html[abs_tag_start..]) {
                let abs_tag_end = abs_tag_start + tag_end + 1;
                let tag = &html[abs_tag_start..abs_tag_end];

                let cleaned = clean_tag(tag, &keep_as_id);
                output.extend_from_slice(&cleaned);

                pos = abs_tag_end;
            } else {
                output.extend_from_slice(&html[abs_tag_start..]);
                break;
            }
        } else {
            output.extend_from_slice(&html[pos..]);
            break;
        }
    }

    output
}

/// Clean a single tag by removing Amazon-specific attributes.
fn clean_tag(tag: &[u8], keep_aid_as_id: &impl Fn(&[u8]) -> bool) -> Vec<u8> {
    // Skip comments and special tags
    if tag.starts_with(b"<!--")
        || tag.starts_with(b"<!DOCTYPE")
        || tag.starts_with(b"<?")
        || tag.starts_with(b"</")
    {
        return tag.to_vec();
    }

    let mut result = Vec::with_capacity(tag.len());
    let mut i = 0;

    // Copy tag name
    result.push(b'<');
    i += 1;

    while i < tag.len() && tag[i] != b' ' && tag[i] != b'>' && tag[i] != b'/' {
        result.push(tag[i]);
        i += 1;
    }

    // Process attributes
    while i < tag.len() {
        // Skip whitespace
        while i < tag.len() && (tag[i] == b' ' || tag[i] == b'\t' || tag[i] == b'\n') {
            result.push(tag[i]);
            i += 1;
        }

        if i >= tag.len() || tag[i] == b'>' || tag[i] == b'/' {
            break;
        }

        // Get attribute name
        let attr_start = i;
        while i < tag.len() && tag[i] != b'=' && tag[i] != b' ' && tag[i] != b'>' && tag[i] != b'/'
        {
            i += 1;
        }
        let attr_name = &tag[attr_start..i];

        // Check if this is an attribute to strip
        let is_aid = attr_name.eq_ignore_ascii_case(b"aid");
        let should_strip =
            is_aid || attr_name.starts_with(b"data-Amzn") || attr_name.starts_with(b"data-amzn");

        if should_strip {
            // Skip the attribute value
            let mut value: &[u8] = b"";
            if i < tag.len() && tag[i] == b'=' {
                i += 1;
                if i < tag.len() && (tag[i] == b'"' || tag[i] == b'\'') {
                    let quote = tag[i];
                    i += 1;
                    let value_start = i;
                    while i < tag.len() && tag[i] != quote {
                        i += 1;
                    }
                    value = &tag[value_start..i];
                    if i < tag.len() {
                        i += 1;
                    }
                } else {
                    let value_start = i;
                    while i < tag.len() && tag[i] != b' ' && tag[i] != b'>' {
                        i += 1;
                    }
                    value = &tag[value_start..i];
                }
            }
            // A link targets this element by its aid: keep it as the id.
            if is_aid
                && is_fragment_safe(value)
                && keep_aid_as_id(value)
                && attr_value(tag, b"id").is_none()
            {
                result.extend_from_slice(b"id=\"aid-");
                result.extend_from_slice(value);
                result.push(b'"');
            }
        } else {
            // Keep this attribute
            result.extend_from_slice(attr_name);
            if i < tag.len() && tag[i] == b'=' {
                result.push(b'=');
                i += 1;
                if i < tag.len() && (tag[i] == b'"' || tag[i] == b'\'') {
                    let quote = tag[i];
                    result.push(quote);
                    i += 1;
                    let value_start = i;
                    while i < tag.len() && tag[i] != quote {
                        i += 1;
                    }
                    result.extend_from_slice(&tag[value_start..i]);
                    if i < tag.len() {
                        result.push(quote);
                        i += 1;
                    }
                } else {
                    let value_start = i;
                    while i < tag.len() && tag[i] != b' ' && tag[i] != b'>' {
                        i += 1;
                    }
                    result.extend_from_slice(&tag[value_start..i]);
                }
            }
        }
    }

    // Copy closing
    while i < tag.len() {
        result.push(tag[i]);
        i += 1;
    }

    // Ensure img tags have alt attribute
    if result.starts_with(b"<img ") || result.starts_with(b"<IMG ") {
        return ensure_img_alt(&result);
    }

    result
}

/// Ensure img tag has alt attribute.
fn ensure_img_alt(tag: &[u8]) -> Vec<u8> {
    if memmem::find(tag, b"alt=").is_some() {
        return tag.to_vec();
    }

    let mut result = Vec::with_capacity(tag.len() + 7);

    if let Some(close_pos) = tag.iter().rposition(|&b| b == b'/' || b == b'>') {
        result.extend_from_slice(&tag[..close_pos]);
        if !result.ends_with(b" ") {
            result.push(b' ');
        }
        result.extend_from_slice(b"alt=\"\"");
        result.extend_from_slice(&tag[close_pos..]);
    } else {
        result.extend_from_slice(tag);
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_base32() {
        assert_eq!(parse_base32(b"0000"), 0);
        assert_eq!(parse_base32(b"0001"), 1);
        assert_eq!(parse_base32(b"000V"), 31);
        assert_eq!(parse_base32(b"0010"), 32);
    }

    #[test]
    fn test_strip_aid_attribute() {
        let input = b"<p aid=\"0001\">Hello</p>";
        let output = strip_kindle_attributes_keeping(input, |_| false);
        let output_str = String::from_utf8_lossy(&output);
        eprintln!("Output: {:?}", output_str);
        assert!(!output.contains_str("aid="));
        // After stripping aid, there may be trailing whitespace before >
        assert!(
            output_str.starts_with("<p") && output_str.contains(">Hello</p>"),
            "Expected <p...>Hello</p>, got: {}",
            output_str
        );
    }

    /// One skeleton file holding two chapters as two fragments, the way
    /// Calibre/kindlegen lay out a book whose chapters share one XHTML file.
    /// Returns the raw flow text (skeleton, then fragments), the assembled
    /// part, and the div table.
    fn two_chapter_file() -> (Vec<u8>, Vec<u8>, Vec<DivElement>) {
        let skeleton: &[u8] = b"<html><head></head><body aid=\"0\"></body></html>";
        let body_at = skeleton.windows(7).position(|w| w == b"</body>").unwrap();
        let ch1: &[u8] = b"<h3 id=\"c1\" aid=\"1\">1</h3><p aid=\"2\">first chapter text</p>";
        let ch2: &[u8] = b"<h3 aid=\"3\">2</h3><p aid=\"4\">second chapter text</p>";

        let raw = [skeleton, ch1, ch2].concat();
        let assembled = [&skeleton[..body_at], ch1, ch2, &skeleton[body_at..]].concat();
        let div = |insert_pos: usize, start_pos: usize, len: usize| DivElement {
            insert_pos: insert_pos as u32,
            toc_text: None,
            file_number: 0,
            sequence_number: 0,
            start_pos: start_pos as u32,
            length: len as u32,
        };
        let elems = vec![
            div(body_at, 0, ch1.len()),
            div(body_at + ch1.len(), ch1.len(), ch2.len()),
        ];
        (raw, assembled, elems)
    }

    fn resolver(assembled: &[u8]) -> AnchorResolver<'_> {
        AnchorResolver::new(vec![PartSpan {
            index: 0,
            file_number: 0,
            start: 0,
            html: assembled,
        }])
    }

    #[test]
    fn pos_fid_resolves_in_the_assembled_part_not_the_raw_stream() {
        let (raw, assembled, elems) = two_chapter_file();
        let anchors = resolver(&assembled);

        // Chapter 2 starts at the second fragment's insert_pos (offset 0).
        let (file, pos) = pos_fid_position(&elems, 1, 0).unwrap();
        assert!(assembled[pos..].starts_with(b"<h3 aid=\"3\">2</h3>"));
        assert!(
            !raw[pos..].starts_with(b"<h3 aid=\"3\">"),
            "fixture must place chapter 2 elsewhere in the raw stream"
        );
        let target = anchors.resolve(file, pos);
        assert_eq!(target.anchor, Some(Anchor::Aid("3".into())));
        assert_eq!(target.href(), "part0000.html#aid-3");

        // Chapter 1's heading carries a real id, which wins over its aid.
        let (file, pos) = pos_fid_position(&elems, 0, 0).unwrap();
        assert_eq!(anchors.resolve(file, pos).href(), "part0000.html#c1");
    }

    #[test]
    fn target_in_text_or_at_body_uses_kindleunpack_rules() {
        let (_, assembled, _) = two_chapter_file();
        let anchors = resolver(&assembled);
        let at = |needle: &[u8]| {
            assembled
                .windows(needle.len())
                .position(|w| w == needle)
                .unwrap()
        };

        // Inside an element's text: the element that contains it.
        let in_text = at(b"second chapter") + 3;
        assert_eq!(
            anchors.resolve(0, in_text).anchor,
            Some(Anchor::Aid("4".into()))
        );
        // At <body>, or anywhere before the first anchored element in it:
        // the top of the part.
        assert_eq!(anchors.resolve(0, at(b"<body")).anchor, None);
        assert_eq!(anchors.resolve(0, 0).href(), "part0000.html");
        // Past every part: the top of the fragment's own file.
        assert_eq!(
            anchors.resolve(7, assembled.len() + 10).href(),
            "part0007.html"
        );
    }

    #[test]
    fn linked_aids_become_ids_and_others_are_stripped() {
        let html = b"<h3 aid=\"3\">2</h3><p aid=\"4\">x</p><p id=\"own\" aid=\"5\">y</p>";
        let out = strip_kindle_attributes_keeping(html, |aid| aid == b"3" || aid == b"5");
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("<h3 id=\"aid-3\">"), "{out}");
        assert!(
            !out.contains("aid=\"4\"") && !out.contains("aid-4"),
            "{out}"
        );
        // An element with its own id keeps that one only.
        assert!(out.contains("<p id=\"own\" >y</p>"), "{out}");
    }

    #[test]
    fn test_img_alt() {
        let input = b"<img src=\"test.jpg\"/>";
        let output = ensure_img_alt(input);
        assert!(output.contains_str("alt=\"\""));
    }
}
