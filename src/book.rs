//! Book model: open EPUB, KEPUB and MOBI files into a common shape.
//!
//! Book content is untrusted input. Every loader here returns an error on
//! malformed or encrypted files instead of panicking, and never touches the
//! network.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};

use epub::doc::{EpubDoc, NavPoint};
use html5ever::parse_document;
use html5ever::tendril::TendrilSink;
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use percent_encoding::percent_decode_str;

/// Limits on a navigation document, which is untrusted input.
const MAX_TOC_DEPTH: usize = 32;
const MAX_TOC_ENTRIES: usize = 10_000;

/// Shown in place of a section that cannot be read, so later sections keep
/// their positions.
const UNREADABLE_SECTION: &str = "<html><body><p>This section could not be read.</p></body></html>";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Epub,
    Mobi,
}

impl fmt::Display for Format {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Format::Epub => write!(f, "EPUB"),
            Format::Mobi => write!(f, "MOBI"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Chapter {
    /// XHTML source for this reading unit.
    pub html: String,
    /// Directory the source lives in, for resolving relative asset paths.
    pub base: String,
    /// Label shown in the contents list, if any.
    pub label: Option<String>,
}

#[derive(Debug, Clone)]
pub struct TocNode {
    pub label: String,
    pub chapter: usize,
    pub children: Vec<TocNode>,
}

#[derive(Debug)]
pub struct Book {
    pub title: String,
    pub author: Option<String>,
    pub format: Format,
    pub path: PathBuf,
    pub chapters: Vec<Chapter>,
    pub toc: Vec<TocNode>,
    /// Normalised archive path of each chapter, for resolving internal links.
    pub chapter_paths: Vec<String>,
    /// Asset bytes keyed by normalised path (EPUB) or `recindex:NNNNNN` (MOBI).
    pub assets: HashMap<String, Vec<u8>>,
}

#[derive(Debug)]
pub enum BookError {
    Io(String),
    Unsupported(String),
    Parse(String),
}

impl fmt::Display for BookError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BookError::Io(msg) => write!(f, "Could not read the file: {msg}"),
            BookError::Unsupported(msg) => write!(f, "Unsupported book: {msg}"),
            BookError::Parse(msg) => write!(f, "Could not open this book: {msg}"),
        }
    }
}

impl std::error::Error for BookError {}

/// Open a book, choosing the parser from the file extension and content.
pub fn open(path: &Path) -> Result<Book, BookError> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match ext.as_str() {
        "epub" | "kepub" | "kepub.epub" => open_epub(path),
        "mobi" | "azw" | "prc" => open_mobi(path),
        _ => match sniff(path)? {
            Format::Epub => open_epub(path),
            Format::Mobi => open_mobi(path),
        },
    }
}

fn sniff(path: &Path) -> Result<Format, BookError> {
    // A Palm database keeps its type and creator, `BOOKMOBI`, at bytes 60..68.
    let mut head = Vec::with_capacity(68);
    use std::io::Read;
    std::fs::File::open(path)
        .and_then(|file| file.take(68).read_to_end(&mut head))
        .map_err(|e| BookError::Io(e.to_string()))?;
    if head.get(60..68) == Some(b"BOOKMOBI".as_slice()) {
        return Ok(Format::Mobi);
    }
    if head.len() >= 4 && &head[..2] == b"PK" {
        return Ok(Format::Epub);
    }
    Err(BookError::Unsupported(format!(
        "not an EPUB, KEPUB or MOBI file ({})",
        path.display()
    )))
}

fn open_epub(path: &Path) -> Result<Book, BookError> {
    let mut doc = EpubDoc::new(path).map_err(|e| BookError::Parse(e.to_string()))?;

    let title = doc
        .get_title()
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| file_stem(path).unwrap_or_else(|| "Untitled".to_owned()));
    let author = doc
        .metadata
        .iter()
        .find(|m| {
            let p = m.property.to_ascii_lowercase();
            p == "creator" || p == "dc:creator" || p.ends_with(":creator")
        })
        .map(|m| m.value.clone())
        .filter(|v| !v.trim().is_empty());

    let cover = doc.get_cover().map(|(bytes, _mime)| bytes);

    let mut assets = HashMap::new();
    let image_ids: Vec<String> = doc
        .resources
        .iter()
        .filter(|(_, item)| item.mime.starts_with("image/"))
        .map(|(id, _)| id.clone())
        .collect();
    for id in image_ids {
        if let Some((bytes, _)) = doc.get_resource(&id) {
            let key = doc
                .resources
                .get(&id)
                .map(|item| archive_path(&item.path))
                .unwrap_or_else(|| id.clone());
            assets.insert(key, bytes);
        }
    }

    if let Some(cover) = &cover {
        assets.insert("cover:__".to_owned(), cover.clone());
    }

    let mut chapters = Vec::new();
    let mut chapter_paths: Vec<String> = Vec::new();
    let mut readable = false;
    let spine = doc.spine.clone();
    for spine_item in spine.iter() {
        let Some(item) = doc.resources.get(&spine_item.idref).cloned() else {
            continue;
        };
        let src = archive_path(&item.path);
        let html = if item.mime.contains("html") || item.mime.contains("xml") {
            match read_text(&mut doc, &spine_item.idref) {
                Some(content) => {
                    readable = true;
                    content
                }
                None => UNREADABLE_SECTION.to_owned(),
            }
        } else if item.mime.starts_with("image/") {
            readable = true;
            format!("<html><body><p><img src=\"{src}\" alt=\"\"/></p></body></html>")
        } else {
            continue;
        };
        chapters.push(Chapter {
            html,
            base: parent_dir(&src),
            label: None,
        });
        chapter_paths.push(src);
    }

    if !readable {
        return Err(BookError::Parse("no readable content found".to_owned()));
    }

    let mut toc = flatten_toc(&doc.toc, &chapter_paths);
    if toc.is_empty() {
        toc = nav_toc(&mut doc, &chapter_paths);
    }

    Ok(Book {
        title,
        author,
        format: Format::Epub,
        path: path.to_path_buf(),
        chapters,
        toc,
        chapter_paths,
        assets,
    })
}

/// Read a markup resource as text. `None` if it is missing or is binary data
/// (such as an encrypted file) rather than text.
fn read_text<R: std::io::Read + std::io::Seek>(doc: &mut EpubDoc<R>, id: &str) -> Option<String> {
    let (bytes, _) = doc.get_resource(id)?;
    let text = decode_text(&bytes);
    let invalid = text.chars().filter(|&c| c == char::REPLACEMENT_CHARACTER);
    (invalid.count() <= text.chars().count() / 10).then_some(text)
}

/// Decode UTF-16 when there is a byte-order mark for it, otherwise UTF-8.
fn decode_text(bytes: &[u8]) -> String {
    match bytes {
        [0xFF, 0xFE, rest @ ..] => decode_utf16(rest, u16::from_le_bytes),
        [0xFE, 0xFF, rest @ ..] => decode_utf16(rest, u16::from_be_bytes),
        [0xEF, 0xBB, 0xBF, rest @ ..] => String::from_utf8_lossy(rest).into_owned(),
        _ => String::from_utf8_lossy(bytes).into_owned(),
    }
}

fn decode_utf16(bytes: &[u8], unit: fn([u8; 2]) -> u16) -> String {
    let units = bytes.as_chunks::<2>().0.iter().map(|&pair| unit(pair));
    char::decode_utf16(units)
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

/// Contents from an NCX file, as read by the `epub` crate.
fn flatten_toc(nav: &[NavPoint], chapter_paths: &[String]) -> Vec<TocNode> {
    nav.iter()
        .filter_map(|point| {
            let raw = point.content.to_string_lossy();
            let without_frag = raw.split('#').next().unwrap_or_default();
            let key = archive_path(Path::new(without_frag));
            toc_node(
                point.label.trim().to_owned(),
                find_chapter(&key, chapter_paths),
                flatten_toc(&point.children, chapter_paths),
            )
        })
        .collect()
}

/// An entry that does not resolve itself (such as a "Part" heading) points at
/// its first resolvable descendant, and is dropped only if there is none.
fn toc_node(label: String, chapter: Option<usize>, children: Vec<TocNode>) -> Option<TocNode> {
    let chapter = chapter.or_else(|| children.first().map(|c| c.chapter))?;
    Some(TocNode {
        label,
        chapter,
        children,
    })
}

/// Find the chapter for a normalised path, preferring an exact match.
fn find_chapter(key: &str, chapter_paths: &[String]) -> Option<usize> {
    if key.is_empty() {
        return None;
    }
    let suffix = format!("/{key}");
    chapter_paths
        .iter()
        .position(|p| p == key)
        .or_else(|| chapter_paths.iter().position(|p| p.ends_with(&suffix)))
        .or_else(|| chapter_paths.iter().position(|p| p.file_name_eq(key)))
}

/// Contents from the EPUB 3 navigation document. Empty if there is none.
fn nav_toc<R: std::io::Read + std::io::Seek>(
    doc: &mut EpubDoc<R>,
    chapter_paths: &[String],
) -> Vec<TocNode> {
    let Some((id, path)) = doc.resources.iter().find_map(|(id, item)| {
        let properties = item.properties.as_deref()?;
        properties
            .split_ascii_whitespace()
            .any(|p| p == "nav")
            .then(|| (id.clone(), archive_path(&item.path)))
    }) else {
        return Vec::new();
    };
    let Some(text) = read_text(doc, &id) else {
        return Vec::new();
    };
    // The HTML parser does not honour XHTML's `<title/>`, which would swallow
    // the rest of the file, so start at the body.
    let body = text.find("<body").map_or(text.as_str(), |i| &text[i..]);
    let dom = parse_document(RcDom::default(), Default::default()).one(body);
    let Some(list) = find_toc_nav(&dom.document).and_then(|nav| child_element(&nav, "ol")) else {
        return Vec::new();
    };
    let mut entries_left = MAX_TOC_ENTRIES;
    nav_list(&list, &path, chapter_paths, 1, &mut entries_left)
}

/// The `<nav epub:type="toc">` element. Walks with a stack, not recursion, as
/// the markup may be nested arbitrarily deeply.
fn find_toc_nav(root: &Handle) -> Option<Handle> {
    let mut stack = vec![root.clone()];
    while let Some(node) = stack.pop() {
        if let NodeData::Element { name, attrs, .. } = &node.data {
            let is_toc = attrs.borrow().iter().any(|a| {
                &*a.name.local == "epub:type"
                    && a.value.split_ascii_whitespace().any(|v| v == "toc")
            });
            if &*name.local == "nav" && is_toc {
                return Some(node.clone());
            }
        }
        stack.extend(node.children.borrow().iter().rev().cloned());
    }
    None
}

fn is_element(node: &Handle, tag: &str) -> bool {
    matches!(&node.data, NodeData::Element { name, .. } if &*name.local == tag)
}

fn child_element(node: &Handle, tag: &str) -> Option<Handle> {
    let children = node.children.borrow();
    children.iter().find(|c| is_element(c, tag)).cloned()
}

/// Turn one `<ol>` of the navigation document into contents entries.
fn nav_list(
    list: &Handle,
    nav_path: &str,
    chapter_paths: &[String],
    depth: usize,
    entries_left: &mut usize,
) -> Vec<TocNode> {
    let mut out = Vec::new();
    for item in list.children.borrow().iter() {
        if !is_element(item, "li") {
            continue;
        }
        if *entries_left == 0 {
            break;
        }
        *entries_left -= 1;

        let link = child_element(item, "a");
        let chapter = link.as_ref().and_then(|a| {
            let NodeData::Element { attrs, .. } = &a.data else {
                return None;
            };
            let attrs = attrs.borrow();
            let href = &attrs.iter().find(|a| &*a.name.local == "href")?.value;
            if href.contains("://") {
                return None;
            }
            let key = if href.starts_with('#') {
                nav_path.to_owned()
            } else {
                resolve_href(&parent_dir(nav_path), href)
            };
            find_chapter(&key, chapter_paths)
        });
        let label = link
            .or_else(|| child_element(item, "span"))
            .map(|node| text_content(&node))
            .unwrap_or_default();
        let children = match child_element(item, "ol") {
            Some(sublist) if depth < MAX_TOC_DEPTH => {
                nav_list(&sublist, nav_path, chapter_paths, depth + 1, entries_left)
            }
            _ => Vec::new(),
        };
        out.extend(toc_node(label, chapter, children));
    }
    out
}

/// The text inside an element, with runs of white space collapsed.
fn text_content(node: &Handle) -> String {
    let mut out = String::new();
    let mut stack = vec![node.clone()];
    while let Some(node) = stack.pop() {
        if let NodeData::Text { contents } = &node.data {
            out.push_str(&contents.borrow());
        }
        stack.extend(node.children.borrow().iter().rev().cloned());
    }
    collapse_ws(&out)
}

trait FileNameEq {
    fn file_name_eq(&self, other: &str) -> bool;
}

impl FileNameEq for String {
    fn file_name_eq(&self, other: &str) -> bool {
        self.rsplit('/').next().unwrap_or(self) == other.rsplit('/').next().unwrap_or(other)
    }
}

fn open_mobi(path: &Path) -> Result<Book, BookError> {
    let bytes = std::fs::read(path).map_err(|e| BookError::Io(e.to_string()))?;
    let mobi =
        mobi::Mobi::new(patch_mobi_records(bytes)).map_err(|e| BookError::Parse(e.to_string()))?;

    if !matches!(mobi.encryption(), mobi::headers::Encryption::No) {
        return Err(BookError::Unsupported(
            "this file is DRM-protected".to_owned(),
        ));
    }

    let raw = mobi.content_as_string_lossy();
    let html = strip_record_preamble(&raw);
    if html.trim().is_empty() {
        return Err(BookError::Parse("no readable content found".to_owned()));
    }

    let first_image = mobi.metadata.mobi.first_image_index as usize;
    let mut assets = HashMap::new();
    for (offset, record) in mobi.image_records().iter().enumerate() {
        if !looks_like_image(record.content) {
            continue;
        }
        let index = first_image + offset;
        let key = format!("recindex:{:06}", index);
        assets.insert(key, record.content.to_vec());
    }

    if let Some(bytes) = assets.get(&format!("recindex:{first_image:06}")).cloned() {
        assets.insert("cover:__".to_owned(), bytes);
    }

    let title = {
        let t = mobi.title();
        if t.trim().is_empty() {
            file_stem(path).unwrap_or_else(|| "Untitled".to_owned())
        } else {
            t
        }
    };
    let author = mobi.author().filter(|a| !a.trim().is_empty());

    let chapters = split_mobi_chapters(html);
    if chapters.is_empty() {
        return Err(BookError::Parse("no readable content found".to_owned()));
    }

    let toc = chapters
        .iter()
        .enumerate()
        .filter_map(|(i, c)| {
            let label = c.label.clone()?;
            Some(TocNode {
                label,
                chapter: i,
                children: Vec::new(),
            })
        })
        .collect();

    let chapter_paths: Vec<String> = Vec::new();

    Ok(Book {
        title,
        author,
        format: Format::Mobi,
        path: path.to_path_buf(),
        chapters,
        toc,
        chapter_paths,
        assets,
    })
}

/// `mobi-rs` classifies any record that is not a known index record as an
/// image, so check the magic bytes ourselves before trusting a record.
fn looks_like_image(bytes: &[u8]) -> bool {
    matches!(
        bytes,
        [0x89, b'P', b'N', b'G', ..]
            | [0xFF, 0xD8, 0xFF, ..]
            | [b'G', b'I', b'F', b'8', ..]
            | [b'B', b'M', ..]
            | [b'R', b'I', b'F', b'F', ..]
    )
}

/// `mobi-rs` reads the readable record range as `first_content..first_non_book`
/// but its range helper treats the end as one record early, so the last text
/// record of a book is dropped. Rewriting the header in memory (bumping the
/// first non-book index and appending a dummy trailing record) makes the
/// crate return every text record without touching the file on disk.
pub fn patch_mobi_records(bytes: Vec<u8>) -> Vec<u8> {
    const LIST: usize = 78;
    if bytes.len() < LIST + 2 {
        return bytes;
    }
    let num = u16::from_be_bytes([bytes[76], bytes[77]]) as usize;
    if num == 0 || bytes.len() < LIST + num * 8 + 2 {
        return bytes;
    }
    let data_start = LIST + num * 8 + 2;
    let rec0 = u32::from_be_bytes([
        bytes[LIST],
        bytes[LIST + 1],
        bytes[LIST + 2],
        bytes[LIST + 3],
    ]) as usize;
    let fnb_at = rec0 + 80;
    let fc_at = rec0 + 192;
    if fnb_at + 4 > bytes.len() || fc_at + 2 > bytes.len() || rec0 < data_start {
        return bytes;
    }
    let fnb = u32::from_be_bytes([
        bytes[fnb_at],
        bytes[fnb_at + 1],
        bytes[fnb_at + 2],
        bytes[fnb_at + 3],
    ]);
    let fc = u16::from_be_bytes([bytes[fc_at], bytes[fc_at + 1]]) as u32;
    let num_u32 = num as u32;
    let new_fnb = if fnb == 0xFFFF_FFFF {
        num_u32 + 1
    } else {
        fnb.min(num_u32).max(fc + 1) + 1
    };

    let mut out = Vec::with_capacity(bytes.len() + 8 + 4);
    out.extend_from_slice(&bytes[..76]);
    out.extend_from_slice(&(num_u32 as u16 + 1).to_be_bytes());
    for i in 0..num {
        let at = LIST + i * 8;
        let offset = u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
        out.extend_from_slice(&(offset + 8).to_be_bytes());
        out.extend_from_slice(&bytes[at + 4..at + 8]);
    }
    let dummy_offset = (bytes.len() + 8) as u32;
    out.extend_from_slice(&dummy_offset.to_be_bytes());
    out.extend_from_slice(&[0u8, 0, 0, 0]);
    out.extend_from_slice(&bytes[data_start - 2..data_start]);
    out.extend_from_slice(&bytes[data_start..]);
    let fnb_at = fnb_at + 8;
    out[fnb_at..fnb_at + 4].copy_from_slice(&new_fnb.to_be_bytes());
    out.extend_from_slice(&[0u8, 0, 0, 0]);
    out
}

/// Record 0 of a MOBI file carries binary headers (and the book's name) before
/// the markup; drop everything up to the first tag so the renderer sees HTML only.
fn strip_record_preamble(html: &str) -> &str {
    match html.find('<') {
        Some(i) if i <= 512 => &html[i..],
        _ => html,
    }
}

/// Classic MOBI marks section breaks with `<mbp:pagebreak/>`; each section
/// becomes a chapter so the contents list and progress stay useful.
fn split_mobi_chapters(html: &str) -> Vec<Chapter> {
    let mut chapters = Vec::new();
    let mut rest = html;
    loop {
        let Some(pos) = find_tag_ci(rest, "mbp:pagebreak") else {
            chapters.push(mobi_chapter(rest));
            break;
        };
        let end = rest[pos..]
            .find('>')
            .map(|i| pos + i + 1)
            .unwrap_or(rest.len());
        chapters.push(mobi_chapter(&rest[..pos]));
        rest = &rest[end..];
    }
    // Drop trailing sections with no visible text, but keep at least one.
    while chapters.len() > 1
        && chapters
            .last()
            .is_some_and(|c| strip_tags(&c.html).is_empty())
    {
        chapters.pop();
    }
    chapters
}

fn mobi_chapter(html: &str) -> Chapter {
    let label = first_heading(html);
    Chapter {
        html: html.to_owned(),
        base: String::new(),
        label,
    }
}

fn first_heading(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    for tag in ["<h1", "<h2", "<h3"] {
        let Some(start) = lower.find(tag) else {
            continue;
        };
        let Some(gt) = lower[start..].find('>') else {
            continue;
        };
        let Some(close) = lower[start + gt..].find("</h") else {
            continue;
        };
        let text = &html[start + gt + 1..start + gt + close];
        let cleaned = strip_tags(text);
        let cleaned = cleaned.trim().to_owned();
        if !cleaned.is_empty() {
            return Some(cleaned);
        }
    }
    None
}

fn strip_tags(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut in_tag = false;
    for ch in html.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    collapse_ws(&out)
}

fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_ws = false;
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !prev_ws && !out.is_empty() {
                out.push(' ');
            }
            prev_ws = true;
        } else {
            out.push(ch);
            prev_ws = false;
        }
    }
    out.trim().to_owned()
}

fn find_tag_ci(hay: &str, tag: &str) -> Option<usize> {
    let lower = hay.to_ascii_lowercase();
    lower.find(&format!("<{tag}"))
}

/// Normalise a path reported by the `epub` crate, which uses backslashes in
/// some paths on Windows.
fn archive_path(path: &Path) -> String {
    normalise_path(&path.to_string_lossy().replace('\\', "/"))
}

/// Normalise an archive path: percent-decode, strip a leading slash, drop
/// `.` segments and resolve `..` lexically.
pub fn normalise_path(raw: &str) -> String {
    let decoded = percent_decode_str(raw).decode_utf8_lossy();
    let trimmed = decoded.trim_start_matches('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in trimmed.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

fn parent_dir(path: &str) -> String {
    match path.rfind('/') {
        Some(i) => path[..i].to_owned(),
        None => String::new(),
    }
}

/// Resolve a possibly-relative href against a chapter base directory.
pub fn resolve_href(base: &str, href: &str) -> String {
    let decoded = percent_decode_str(href.split('#').next().unwrap_or(href))
        .decode_utf8_lossy()
        .to_string();
    if decoded.starts_with('/') {
        return normalise_path(&decoded);
    }
    let joined = if base.is_empty() {
        decoded
    } else {
        format!("{base}/{decoded}")
    };
    normalise_path(&joined)
}

fn file_stem(path: &Path) -> Option<String> {
    path.file_stem().map(|s| s.to_string_lossy().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalise_resolves_dot_segments() {
        assert_eq!(
            normalise_path("/OEBPS/../OEBPS/./img/a.png"),
            "OEBPS/img/a.png"
        );
        assert_eq!(normalise_path("text%20one/x.html"), "text one/x.html");
    }

    #[test]
    fn resolve_href_joins_relative() {
        assert_eq!(
            resolve_href("OEBPS/text", "../img/a.png"),
            "OEBPS/img/a.png"
        );
        assert_eq!(resolve_href("", "img/a.png"), "img/a.png");
        assert_eq!(resolve_href("OEBPS", "/img/a.png"), "img/a.png");
    }

    #[test]
    fn archive_path_accepts_backslashes() {
        assert_eq!(
            archive_path(Path::new("OEBPS\\text/../a%20b.xhtml")),
            "OEBPS/a b.xhtml"
        );
    }

    #[test]
    fn find_chapter_prefers_an_exact_path() {
        let paths = ["x/p/a.xhtml".to_owned(), "p/a.xhtml".to_owned()];
        assert_eq!(find_chapter("p/a.xhtml", &paths), Some(1));
        assert_eq!(find_chapter("", &paths), None);
    }

    #[test]
    fn mobi_split_uses_pagebreaks() {
        let html = "<html><body><h1>One</h1>text<mbp:pagebreak/><h2>Two</h2>more<mbp:pagebreak/></body></html>";
        let chapters = split_mobi_chapters(html);
        assert_eq!(chapters.len(), 2);
        assert_eq!(chapters[0].label.as_deref(), Some("One"));
        assert_eq!(chapters[1].label.as_deref(), Some("Two"));
    }

    #[test]
    fn mobi_split_keeps_single_chapter_without_breaks() {
        let chapters = split_mobi_chapters("<html><body><p>hello</p></body></html>");
        assert_eq!(chapters.len(), 1);
        assert!(chapters[0].html.contains("hello"));
    }
}
