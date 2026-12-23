//! Book model: open EPUB, KEPUB and MOBI files into a common shape.
//!
//! Book content is untrusted input. Every loader here returns an error on
//! malformed or encrypted files instead of panicking, and never touches the
//! network.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};

use epub::doc::{EpubDoc, NavPoint};
use html5ever::parse_document;
use html5ever::tendril::TendrilSink;
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use mobi::headers::{Compression, ExthRecord, TextEncoding};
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
    let Some(patched) = patch_mobi_records(&bytes) else {
        // Let the crate name formats it recognises but cannot read.
        let reason = match mobi::MobiMetadata::new(&bytes) {
            Err(e) => e.to_string(),
            Ok(_) => "the record table is damaged".to_owned(),
        };
        return Err(BookError::Parse(reason));
    };
    let mobi = mobi::Mobi::new(&patched).map_err(|e| BookError::Parse(e.to_string()))?;

    if !matches!(mobi.encryption(), mobi::headers::Encryption::No) {
        return Err(BookError::Unsupported(
            "this file is DRM-protected".to_owned(),
        ));
    }

    let raw = mobi_text(&mobi)?;
    let html = strip_record_preamble(&raw);
    if html.trim().is_empty() {
        return Err(BookError::Parse("no readable content found".to_owned()));
    }

    // Markup counts every record from the first image record, starting at one,
    // so records that are not images still use up a number.
    let first_image = mobi.metadata.mobi.first_image_index as usize;
    let mut assets = HashMap::new();
    let mut first_key = None;
    for (offset, record) in mobi
        .raw_records()
        .records()
        .iter()
        .skip(first_image)
        .enumerate()
    {
        if !looks_like_image(record.content) {
            continue;
        }
        let key = recindex_key(offset);
        first_key.get_or_insert_with(|| key.clone());
        assets.insert(key, record.content.to_vec());
    }

    let cover = mobi_cover_offset(&mobi)
        .and_then(|offset| assets.get(&recindex_key(offset)))
        .or_else(|| assets.get(first_key.as_ref()?))
        .cloned();
    if let Some(bytes) = cover {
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

/// Asset key for the image record `offset` places after the first one.
fn recindex_key(offset: usize) -> String {
    format!("recindex:{:06}", offset.saturating_add(1))
}

/// Position of the cover, counted from the first image record, if the
/// metadata names one.
fn mobi_cover_offset(mobi: &mobi::Mobi) -> Option<usize> {
    let values = mobi.metadata.exth_record(ExthRecord::CoverOffset)?;
    be_u32(values.first()?, 0).map(|offset| offset as usize)
}

/// Most text one PalmDOC record may expand to. The nominal size is 4096 bytes.
const MOBI_RECORD_CAP: usize = 64 * 1024;
/// Most text a whole MOBI file may hold.
const MOBI_TEXT_CAP: usize = 256 * 1024 * 1024;

/// Read the text records. A character can be split across two records, so the
/// bytes are joined before they are decoded.
fn mobi_text(mobi: &mobi::Mobi) -> Result<String, BookError> {
    let compressed = match mobi.compression() {
        Compression::No => false,
        Compression::PalmDoc => true,
        Compression::Huff => {
            return Err(BookError::Unsupported(
                "this MOBI file uses Huffman compression, which this app cannot read".to_owned(),
            ));
        }
    };
    let raw = mobi.raw_records();
    let records = raw
        .range(mobi.readable_records_range())
        .iter()
        .map(|record| record.content);
    let bytes = join_text_records(records, compressed, MOBI_TEXT_CAP)
        .ok_or_else(|| BookError::Unsupported("this book holds too much text".to_owned()))?;
    Ok(match mobi.text_encoding() {
        TextEncoding::CP1252 => decode_windows_1252(&bytes),
        TextEncoding::UTF8 | TextEncoding::Unknown(_) => {
            String::from_utf8_lossy(&bytes).into_owned()
        }
    })
}

/// Returns `None` if the text would grow past `cap` bytes.
fn join_text_records<'a>(
    records: impl Iterator<Item = &'a [u8]>,
    compressed: bool,
    cap: usize,
) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    for record in records {
        let text = if compressed {
            Cow::Owned(decompress_palmdoc(record))
        } else {
            Cow::Borrowed(record)
        };
        if text.len() > cap.saturating_sub(out.len()) {
            return None;
        }
        out.extend_from_slice(&text);
    }
    Some(out)
}

/// Decompress one PalmDOC record, up to `MOBI_RECORD_CAP` bytes. `mobi-rs` has
/// a decoder, but it can drop the rest of a record at a back-reference and
/// cuts overlapping copies short. Back-references that point outside the
/// record's own text are skipped.
fn decompress_palmdoc(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len().min(MOBI_RECORD_CAP));
    let mut input = data.iter().copied();
    while out.len() < MOBI_RECORD_CAP {
        let Some(byte) = input.next() else {
            break;
        };
        match byte {
            // The next one to eight bytes are literal.
            0x01..=0x08 => out.extend(input.by_ref().take(usize::from(byte))),
            0x00 | 0x09..=0x7F => out.push(byte),
            // Two bytes: a marker, an 11-bit distance and a 3-bit length.
            0x80..=0xBF => {
                let Some(low) = input.next() else {
                    break;
                };
                let pair = u16::from_be_bytes([byte & 0x3F, low]);
                let distance = usize::from(pair >> 3);
                let length = usize::from(pair & 7) + 3;
                if distance == 0 {
                    continue;
                }
                // The copy may overlap the text it is adding.
                for _ in 0..length {
                    let Some(&copied) = out
                        .len()
                        .checked_sub(distance)
                        .and_then(|from| out.get(from))
                    else {
                        break;
                    };
                    out.push(copied);
                }
            }
            // A space and a character.
            0xC0..=0xFF => out.extend([b' ', byte ^ 0x80]),
        }
    }
    out.truncate(MOBI_RECORD_CAP);
    out
}

fn decode_windows_1252(bytes: &[u8]) -> String {
    /// Characters for 0x80 to 0x9F; the rest match Unicode. Unassigned bytes
    /// keep their own value.
    const HIGH: [char; 32] = [
        '€', '\u{81}', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', '\u{8D}', 'Ž',
        '\u{8F}', '\u{90}', '‘', '’', '“', '”', '•', '–', '—', '˜', '™', 'š', '›', 'œ', '\u{9D}',
        'ž', 'Ÿ',
    ];
    bytes
        .iter()
        .map(|&byte| {
            usize::from(byte)
                .checked_sub(0x80)
                .and_then(|i| HIGH.get(i).copied())
                .unwrap_or(char::from(byte))
        })
        .collect()
}

/// `mobi-rs` offers any record that is not a known index record as an image,
/// so check the magic bytes ourselves before trusting a record.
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

fn be_u16(bytes: &[u8], at: usize) -> Option<u16> {
    let raw = bytes.get(at..at.checked_add(2)?)?;
    Some(u16::from_be_bytes(raw.try_into().ok()?))
}

fn be_u32(bytes: &[u8], at: usize) -> Option<u32> {
    let raw = bytes.get(at..at.checked_add(4)?)?;
    Some(u32::from_be_bytes(raw.try_into().ok()?))
}

/// Rebuild a MOBI file in memory so `mobi-rs` reads it correctly. The file on
/// disk is not touched. Returns `None` if the record table is unusable.
///
/// - The crate's range helper treats the end of the text as one record early,
///   which drops the last text record. Bumping the first non-book index and
///   appending a dummy trailing record makes it return every one.
/// - The crate ignores the extra data that can follow the text in each record,
///   so it is removed here.
/// - The crate slices records without bounds checks, so the offsets are
///   checked and rewritten here. Records cut off by the end of the file are
///   shortened.
pub fn patch_mobi_records(bytes: &[u8]) -> Option<Vec<u8>> {
    const LIST: usize = 78;
    let num = usize::from(be_u16(bytes, 76)?);
    let new_num = u16::try_from(num + 1).ok()?;

    let mut offsets = Vec::with_capacity(num + 1);
    for i in 0..num {
        offsets.push((be_u32(bytes, LIST + i * 8)? as usize).min(bytes.len()));
    }
    offsets.push(bytes.len());
    if offsets[0] < LIST + num * 8 {
        return None;
    }
    // A descending pair of offsets has no slice, which rejects the file.
    let records = offsets
        .windows(2)
        .map(|pair| bytes.get(pair[0]..pair[1]))
        .collect::<Option<Vec<&[u8]>>>()?;

    let mut header = records.first()?.to_vec();
    let text_records = usize::from(be_u16(&header, 8)?);
    let first_non_book = be_u32(&header, 80)? as usize;
    let first_content = usize::from(be_u16(&header, 192)?);
    let extra_flags = be_u16(&header, 242)?;
    let mut text_end = first_non_book.min(num);
    if text_records > 0 {
        // Padding and index records can sit between the text and that index.
        text_end = text_end.min(first_content.max(1) + text_records);
    }
    let text_end = text_end.max(first_content + 1);
    let new_first_non_book = u32::try_from(text_end + 1).ok()?;
    header
        .get_mut(80..84)?
        .copy_from_slice(&new_first_non_book.to_be_bytes());

    let mut contents: Vec<&[u8]> = vec![&header];
    for (i, record) in records.iter().enumerate().skip(1) {
        if (first_content..text_end).contains(&i) {
            contents.push(strip_trailing_entries(record, extra_flags));
        } else {
            contents.push(record);
        }
    }
    contents.push(&[0u8; 4]);

    let mut out = Vec::with_capacity(bytes.len() + 16);
    out.extend_from_slice(&bytes[..76]);
    out.extend_from_slice(&new_num.to_be_bytes());
    let mut offset = LIST + contents.len() * 8 + 2;
    for (i, content) in contents.iter().enumerate() {
        out.extend_from_slice(&u32::try_from(offset).ok()?.to_be_bytes());
        let id = if i < num {
            be_u32(bytes, LIST + i * 8 + 4)?
        } else {
            0
        };
        out.extend_from_slice(&id.to_be_bytes());
        offset += content.len();
    }
    // The crate shortens every record by the value of this padding.
    out.extend_from_slice(&[0u8; 2]);
    for content in contents {
        out.extend_from_slice(content);
    }
    Some(out)
}

/// Remove the extra data that follows the text in a record. Each flag bit
/// above the lowest stands for one entry that ends with its own size; the
/// lowest stands for the rest of a character split across two records, which
/// the next record repeats. An impossible size leaves what remains untouched.
fn strip_trailing_entries(record: &[u8], flags: u16) -> &[u8] {
    let mut rest = record;
    for _ in 0..(flags >> 1).count_ones() {
        let size = trailing_entry_size(rest);
        match rest.len().checked_sub(size) {
            Some(end) if size > 0 => rest = &rest[..end],
            _ => return rest,
        }
    }
    if flags & 1 != 0
        && let Some(last) = rest.last()
    {
        let size = usize::from(last & 3) + 1;
        if let Some(end) = rest.len().checked_sub(size) {
            rest = &rest[..end];
        }
    }
    rest
}

/// Entry sizes are stored in up to four bytes, seven bits each, with the high
/// bit marking the first byte. The size includes these bytes.
fn trailing_entry_size(record: &[u8]) -> usize {
    let tail = &record[record.len().saturating_sub(4)..];
    tail.iter().fold(0, |size, &byte| {
        let size = if byte & 0x80 != 0 { 0 } else { size };
        (size << 7) | usize::from(byte & 0x7F)
    })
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
    let lower = html.to_ascii_lowercase();
    let mut chapters = Vec::new();
    let mut start = 0;
    while let Some(found) = lower[start..].find("<mbp:pagebreak") {
        let pos = start + found;
        chapters.push(mobi_chapter(&html[start..pos]));
        start = html[pos..].find('>').map_or(html.len(), |i| pos + i + 1);
    }
    chapters.push(mobi_chapter(&html[start..]));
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
        let cleaned = collapse_ws(&decode_entities(&strip_tags(text)));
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

/// Decode character entities in text that has no tags left in it.
fn decode_entities(text: &str) -> String {
    fn push_text(node: &Handle, out: &mut String) {
        if let NodeData::Text { contents } = &node.data {
            out.push_str(&contents.borrow());
        }
        for child in node.children.borrow().iter() {
            push_text(child, out);
        }
    }

    let dom = html5ever::parse_document(RcDom::default(), Default::default()).one(text);
    let mut out = String::with_capacity(text.len());
    push_text(&dom.document, &mut out);
    out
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
    #[test]
    fn mobi_labels_decode_entities() {
        let label = |text: &str| first_heading(&format!("<h1>{text}</h1>"));
        assert_eq!(label("Tom &amp; Jerry").as_deref(), Some("Tom & Jerry"));
        assert_eq!(
            label("&lt;b&gt; <i>&quot;x&quot;</i>").as_deref(),
            Some("<b> \"x\"")
        );
        assert_eq!(label("caf&#233; &#xE9;").as_deref(), Some("café é"));
        assert_eq!(label("a&nbsp;&#10; b").as_deref(), Some("a b"));
        // Decoded once only.
        assert_eq!(label("&amp;lt;").as_deref(), Some("&lt;"));
        assert_eq!(label("&nbsp;"), None);
    }

    #[test]
    fn mobi_labels_survive_malformed_entities() {
        let label = |text: &str| first_heading(&format!("<h1>{text}</h1>"));
        assert_eq!(label("AT&T & Co").as_deref(), Some("AT&T & Co"));
        assert_eq!(label("x &bogus; &").as_deref(), Some("x &bogus; &"));
        assert_eq!(label("x &#; &#x;").as_deref(), Some("x &#; &#x;"));
        for text in ["&#0;", "&#xD800;", "&#99999999999999999999;", "&#x110000;"] {
            assert_eq!(label(text).as_deref(), Some("\u{FFFD}"), "{text}");
        }
    }

    #[test]
    fn trailing_entries_are_removed() {
        assert_eq!(strip_trailing_entries(b"text", 0), b"text");
        // One sized entry: two bytes of data and the size.
        assert_eq!(strip_trailing_entries(b"textxx\x83", 0b10), b"text");
        // Size spread over two bytes: 0x81 0x02 is 130.
        let mut long = b"text".to_vec();
        long.extend([b'x'; 128]);
        long.extend([0x81, 0x02]);
        assert_eq!(strip_trailing_entries(&long, 0b10), b"text");
        // The split character comes before the sized entries.
        assert_eq!(
            strip_trailing_entries(b"text\xA9\x01x\x82\x81", 0b111),
            b"text"
        );
    }

    #[test]
    fn impossible_trailing_entries_are_left_alone() {
        assert_eq!(strip_trailing_entries(b"", 0xFFFF), b"");
        assert_eq!(strip_trailing_entries(b"ab\x80", 0b10), b"ab\x80");
        assert_eq!(strip_trailing_entries(b"ab\xFF", 0b10), b"ab\xFF");
        assert_eq!(strip_trailing_entries(b"\x03", 0b1), b"\x03");
    }
    #[test]
    fn mobi_split_handles_many_pagebreaks() {
        const COUNT: usize = 50_000;
        let html: String = (0..COUNT)
            .map(|i| format!("<h1>Part {i}</h1>āé<MBP:PageBreak />"))
            .collect();
        let chapters = split_mobi_chapters(&html);
        assert_eq!(chapters.len(), COUNT);
        for (i, chapter) in chapters.iter().enumerate() {
            assert_eq!(chapter.html, format!("<h1>Part {i}</h1>āé"));
        }
    }

    #[test]
    fn mobi_split_handles_an_unclosed_pagebreak() {
        let chapters = split_mobi_chapters("one<mbp:pagebreak two");
        assert_eq!(chapters.len(), 1);
        assert_eq!(chapters[0].html, "one");
    }

    #[test]
    fn palmdoc_decodes_every_control_byte() {
        for byte in (0x09..=0x7F).chain([0]) {
            assert_eq!(decompress_palmdoc(&[byte]), [byte]);
        }
        for count in 0x01..=0x08u8 {
            let literal = vec![0xFF; usize::from(count)];
            let data = [&[count], literal.as_slice(), b"z"].concat();
            assert_eq!(
                decompress_palmdoc(&data),
                [literal.as_slice(), b"z"].concat()
            );
        }
        for byte in 0xC0..=0xFFu8 {
            assert_eq!(decompress_palmdoc(&[byte]), [b' ', byte ^ 0x80]);
        }
        // Distance 4, every length from 3 to 10.
        for extra in 0..8u8 {
            let expected: Vec<u8> = b"abcd"
                .iter()
                .copied()
                .cycle()
                .take(7 + extra as usize)
                .collect();
            assert_eq!(
                decompress_palmdoc(&[b"abcd", &[0x80, 0x20 | extra][..]].concat()),
                expected
            );
        }
        // The longest distance uses the low bits of the marker byte.
        let mut data = b"xyz".to_vec();
        data.extend([b'a'; 2044]);
        data.extend([0xBF, 0xF8]);
        assert!(decompress_palmdoc(&data).ends_with(b"axyz"));
    }

    #[test]
    fn palmdoc_repeats_short_runs() {
        assert_eq!(decompress_palmdoc(b"-\x80\x0F"), b"-----------");
        assert_eq!(decompress_palmdoc(b"abc\x80\x18 tail"), b"abcabc tail");
    }

    #[test]
    fn palmdoc_skips_impossible_back_references() {
        // Distance zero, then one past the start of the text, then no text.
        assert_eq!(decompress_palmdoc(b"ab\x80\x00c"), b"abc");
        assert_eq!(decompress_palmdoc(b"ab\x80\x18c"), b"abc");
        assert_eq!(decompress_palmdoc(b"\x80\x08c"), b"c");
    }

    #[test]
    fn palmdoc_handles_input_cut_at_any_length() {
        let data = b"ab\x03\xC4\x81z\xE1\x80\x18-\x80\x0F\x08tail";
        let full = decompress_palmdoc(data);
        for len in 0..=data.len() {
            let part = decompress_palmdoc(&data[..len]);
            assert!(full.starts_with(&part), "{len}");
        }
    }

    #[test]
    fn mobi_text_is_capped() {
        let mut bomb = b"a".to_vec();
        bomb.extend(b"\x80\x0F".repeat(MOBI_RECORD_CAP));
        assert_eq!(decompress_palmdoc(&bomb).len(), MOBI_RECORD_CAP);

        let join = |compressed, cap| {
            let records = [b"abc".as_slice(), b"-\x80\x08"];
            join_text_records(records.into_iter(), compressed, cap)
        };
        assert_eq!(join(true, 7).as_deref(), Some(b"abc----".as_slice()));
        assert_eq!(join(true, 6), None);
        assert_eq!(join(false, 6).as_deref(), Some(b"abc-\x80\x08".as_slice()));
        assert_eq!(join(false, 5), None);
    }

    #[test]
    fn windows_1252_covers_every_byte() {
        let all: Vec<u8> = (0..=255).collect();
        let text = decode_windows_1252(&all);
        assert_eq!(text.chars().count(), 256);
        assert!(text.starts_with("\0\u{1}"));
        assert!(text.contains("\u{7F}€\u{81}‚"));
        assert!(text.contains("žŸ\u{A0}¡"));
        assert!(text.ends_with("þÿ"));
    }
}
