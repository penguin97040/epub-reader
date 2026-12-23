//! Book model: open EPUB, KEPUB and MOBI files into a common shape.
//!
//! Book content is untrusted input. Every loader here returns an error on
//! malformed or encrypted files instead of panicking, and never touches the
//! network.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;
use std::fs::File;
use std::io::{self, BufReader, Cursor, Read, Seek, SeekFrom, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;

use epub::doc::{EpubDoc, NavPoint};
use html5ever::parse_document;
use html5ever::tendril::TendrilSink;
use markup5ever_rcdom::{Handle, NodeData, RcDom};
use mobi::headers::{Compression, ExthRecord, TextEncoding};
use percent_encoding::{AsciiSet, CONTROLS, percent_decode_str, utf8_percent_encode};
use zip::ZipArchive;
use zip::result::ZipError;

use crate::render::MAX_ID_LEN;

/// Deepest level of the contents list that is kept.
const MAX_TOC_DEPTH: usize = 32;
/// Most entries kept in the contents list.
const MAX_TOC_ENTRIES: usize = 10_000;
/// Most characters kept of a title, an author or a contents label.
const MAX_LABEL_CHARS: usize = 300;
/// Most chapters with the same file name compared by path suffix.
const MAX_SUFFIX_CHECKS: usize = 1_000;
/// Deepest nesting allowed in the files the `epub` crate parses recursively.
const MAX_PACKAGE_DEPTH: usize = 100;
/// Most elements in one of those files, or in a navigation document.
const MAX_PACKAGE_ELEMENTS: usize = 250_000;
/// Most bytes of namespace declarations, counted once for every element they
/// apply to, as the crate copies them to each one.
const MAX_NAMESPACE_BYTES: usize = 64 * 1024 * 1024;
/// Longest archive path of those files. The crate copies the folder part to
/// every entry they list.
const MAX_PACKAGE_PATH: usize = 512;
/// Deepest nesting allowed in a navigation document.
const MAX_MARKUP_DEPTH: usize = 2_000;
/// Most places in a MOBI book that its links can lead to.
const MAX_MOBI_TARGETS: usize = 20_000;
/// Most bytes of pictures kept in memory after they are read.
const PICTURE_CACHE_BYTES: usize = 64 * 1024 * 1024;
/// Stack for the loader thread.
const LOADER_STACK: usize = 64 * 1024 * 1024;

/// Limits on how much a book may hold. Tests use smaller ones.
struct Limits {
    /// Most entries in an EPUB archive.
    entries: usize,
    /// Most bytes one archive entry may expand to, other than a picture.
    entry_bytes: u64,
    /// Most bytes read to open a book, counted after decompression.
    total_bytes: u64,
    /// Most bytes in the container, package and NCX files together.
    package_bytes: usize,
    /// Most chapters.
    chapters: usize,
    /// Most bytes of chapter text.
    text_bytes: usize,
    /// Most bytes one picture may expand to. Larger ones are not shown.
    picture_bytes: usize,
}

const LIMITS: Limits = Limits {
    entries: 20_000,
    entry_bytes: 256 * 1024 * 1024,
    total_bytes: 1024 * 1024 * 1024,
    package_bytes: 16 * 1024 * 1024,
    chapters: 10_000,
    text_bytes: 256 * 1024 * 1024,
    picture_bytes: 128 * 1024 * 1024,
};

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
    /// The id of the place in the chapter it points at, if not the top.
    pub fragment: Option<String>,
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
    /// A MOBI book has no such files, so its sections get made-up names.
    pub chapter_paths: Vec<String>,
    /// Pictures named by normalised path (EPUB) or `recindex:NNNNNN` (MOBI).
    pub assets: Assets,
}

/// The name of the cover among a book's pictures, whatever its own name is.
pub const COVER_KEY: &str = "cover:__";

/// The pictures of an open book, read from its file when they are needed.
///
/// The file stays open, so that a read need not parse the archive's directory
/// again, and so that a file put in its place does not mix with this one. If a
/// read fails, the file is opened again, as a file on a network share or a
/// removable disk that went away for a while never works again otherwise. That
/// is only done if it still has the size and time it had at first.
pub struct Assets {
    names: HashMap<String, Picture>,
    /// Behind a lock, as reading moves the place in the file.
    store: Mutex<PictureStore>,
    /// Most bytes one picture may expand to.
    max_bytes: usize,
}

/// Why a picture could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PictureError {
    /// It is missing, damaged or too large, and always will be.
    Refused,
    /// It could not be read this time. Others in the file may be readable.
    Unreadable,
    /// The book's file cannot be reached, so no picture can be read for now.
    FileGone,
}

struct PictureStore {
    source: Source,
    cache: PictureCache,
    /// How often the source was read, for tests.
    #[cfg(test)]
    reads: usize,
}

/// Where a picture is in the book's file.
#[derive(Clone, Copy)]
struct Picture {
    /// Number of the archive entry (EPUB) or offset in the file (MOBI).
    position: u64,
    /// The size the file declares, which is only a hint.
    size: u64,
}

/// A book's file, and what it takes to open the same one again.
#[derive(Clone)]
struct BookFile {
    file: Arc<File>,
    path: PathBuf,
    /// The size and time it had when the book was opened. `None` if they could
    /// not be found out.
    stamp: Option<Stamp>,
}

type Stamp = (u64, Option<SystemTime>);

impl BookFile {
    fn open(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        Ok(BookFile {
            stamp: Self::stamp(&file),
            file: Arc::new(file),
            path: path.to_path_buf(),
        })
    }

    fn stamp(file: &File) -> Option<Stamp> {
        let metadata = file.metadata().ok()?;
        Some((metadata.len(), metadata.modified().ok()))
    }

    /// Whether the open file can be reached and is as it was.
    fn is_unchanged(&self) -> bool {
        self.stamp.is_some() && Self::stamp(&self.file) == self.stamp
    }

    /// Open the file again. `None` if it is not there or is not the same one.
    fn reopen(&self) -> Option<Self> {
        let file = BookFile::open(&self.path).ok()?;
        (file.stamp.is_some() && file.stamp == self.stamp).then_some(file)
    }
}

enum Source {
    Epub(ZipArchive<BufReader<Arc<File>>>, BookFile),
    Mobi(BookFile),
    /// Pictures for tests, by position, or the error to give instead of them.
    #[cfg(test)]
    Memory(Vec<Result<Vec<u8>, PictureError>>),
}

impl Source {
    /// Read up to `limit` bytes of a picture, from a file opened again if this
    /// one fails.
    fn read(
        &mut self,
        picture: Picture,
        limit: u64,
        bytes: &mut Vec<u8>,
    ) -> Result<(), PictureError> {
        let file = match self {
            Source::Epub(_, file) | Source::Mobi(file) => file.clone(),
            #[cfg(test)]
            Source::Memory(pictures) => {
                let stored = pictures[picture.position as usize].as_ref();
                bytes.extend(stored.map_err(|e| *e)?.iter().take(limit as usize));
                return Ok(());
            }
        };
        let Err(error) = self.read_once(picture, limit, bytes) else {
            return Ok(());
        };
        // Not the disk's fault, so it would be the same another time.
        if error.raw_os_error().is_none() && file.is_unchanged() {
            return Err(PictureError::Refused);
        }
        let Some(file) = file.reopen() else {
            // The open file may still have the others.
            return Err(match error.raw_os_error() {
                Some(_) => PictureError::FileGone,
                None => PictureError::Unreadable,
            });
        };
        match self {
            Source::Epub(zip, old) => {
                let reader = BufReader::new(Arc::clone(&file.file));
                // The same file, so its entries have the same numbers.
                *zip = ZipArchive::new(reader).map_err(|_| PictureError::FileGone)?;
                *old = file;
            }
            Source::Mobi(old) => *old = file,
            #[cfg(test)]
            Source::Memory(_) => {}
        }
        bytes.clear();
        self.read_once(picture, limit, bytes)
            .map_err(|error| match error.raw_os_error() {
                Some(_) => PictureError::Unreadable,
                None => PictureError::Refused,
            })
    }

    fn read_once(&mut self, picture: Picture, limit: u64, bytes: &mut Vec<u8>) -> io::Result<()> {
        match self {
            Source::Epub(zip, _) => {
                let position = usize::try_from(picture.position).map_err(io::Error::other)?;
                let entry = zip.by_index(position).map_err(|error| match error {
                    // As it is, with the code from the system.
                    ZipError::Io(error) => error,
                    error => error.into(),
                })?;
                entry.take(limit).read_to_end(bytes)?;
            }
            Source::Mobi(BookFile { file, .. }) => {
                let mut file = file.as_ref();
                file.seek(SeekFrom::Start(picture.position))?;
                let limit = limit.min(picture.size);
                file.take(limit).read_to_end(bytes)?;
                // The records were all there when the book was opened.
                if (bytes.len() as u64) < limit {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
            }
            #[cfg(test)]
            Source::Memory(_) => {}
        }
        Ok(())
    }
}

/// Pictures read lately, by position, the latest last.
#[derive(Default)]
struct PictureCache {
    pictures: VecDeque<(u64, Arc<[u8]>)>,
    bytes: usize,
}

impl PictureCache {
    fn get(&mut self, position: u64) -> Option<Arc<[u8]>> {
        let at = self.pictures.iter().position(|(p, _)| *p == position)?;
        let picture = self.pictures.remove(at)?;
        let bytes = Arc::clone(&picture.1);
        self.pictures.push_back(picture);
        Some(bytes)
    }

    fn insert(&mut self, position: u64, bytes: &Arc<[u8]>) {
        // One this large would only push out all the others.
        if bytes.len() > PICTURE_CACHE_BYTES {
            return;
        }
        self.bytes += bytes.len();
        self.pictures.push_back((position, Arc::clone(bytes)));
        while self.bytes > PICTURE_CACHE_BYTES
            && let Some((_, oldest)) = self.pictures.pop_front()
        {
            self.bytes -= oldest.len();
        }
    }
}

impl Assets {
    fn new(names: HashMap<String, Picture>, source: Source, limits: &Limits) -> Self {
        Assets {
            names,
            store: Mutex::new(PictureStore {
                source,
                cache: PictureCache::default(),
                #[cfg(test)]
                reads: 0,
            }),
            max_bytes: limits.picture_bytes,
        }
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.names.keys()
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.names.contains_key(key)
    }

    /// Read a whole picture. `None` if that fails, for whatever reason.
    pub fn get(&self, key: &str) -> Option<Arc<[u8]>> {
        self.read(key, usize::MAX, &mut 0).ok()
    }

    /// A picture that is in memory already.
    pub fn cached(&self, key: &str) -> Option<Arc<[u8]>> {
        let position = self.names.get(key)?.position;
        self.store().cache.get(position)
    }

    fn store(&self) -> MutexGuard<'_, PictureStore> {
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Read a picture, or only its first `max` bytes if it is longer, adding
    /// the bytes that had to be unpacked to `spent`. May give more than `max`
    /// if the picture is in memory already.
    pub fn read(&self, key: &str, max: usize, spent: &mut u64) -> Result<Arc<[u8]>, PictureError> {
        let picture = *self.names.get(key).ok_or(PictureError::Refused)?;
        if picture.size > self.max_bytes as u64 {
            return Err(PictureError::Refused);
        }
        let mut store = self.store();
        if let Some(cached) = store.cache.get(picture.position) {
            return Ok(cached);
        }
        #[cfg(test)]
        {
            store.reads += 1;
        }
        let limit = max.min(self.max_bytes);
        let mut bytes = Vec::new();
        // One byte more shows whether the picture goes on.
        let result = store.source.read(picture, limit as u64 + 1, &mut bytes);
        *spent = spent.saturating_add(bytes.len() as u64);
        result?;
        if bytes.len() > limit {
            bytes.truncate(limit);
            return if max <= self.max_bytes {
                Ok(bytes.into())
            } else {
                Err(PictureError::Refused)
            };
        }
        let bytes: Arc<[u8]> = bytes.into();
        store.cache.insert(picture.position, &bytes);
        Ok(bytes)
    }
}

impl fmt::Debug for Assets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.names.keys()).finish()
    }
}

#[cfg(test)]
impl Assets {
    /// Make reads of a picture held in memory fail, or give these bytes.
    pub fn set(&self, key: &str, picture: Result<Vec<u8>, PictureError>) {
        if let Source::Memory(pictures) = &mut self.store().source {
            pictures[self.names[key].position as usize] = picture;
        }
    }

    /// How many times a picture has been looked for outside the memory.
    pub fn reads(&self) -> usize {
        self.store().reads
    }
}

/// Pictures held in memory, for tests.
#[cfg(test)]
impl FromIterator<(String, Vec<u8>)> for Assets {
    fn from_iter<T: IntoIterator<Item = (String, Vec<u8>)>>(pictures: T) -> Self {
        let mut names = HashMap::new();
        let mut stored = Vec::new();
        for (key, bytes) in pictures {
            let picture = Picture {
                position: stored.len() as u64,
                size: bytes.len() as u64,
            };
            names.insert(key, picture);
            stored.push(Ok(bytes));
        }
        Assets::new(names, Source::Memory(stored), &LIMITS)
    }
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

fn too_large() -> BookError {
    BookError::Unsupported("this book is too large to open safely".to_owned())
}

/// Open a book, choosing the parser from the file extension and content.
///
/// The work is done on a thread of its own, so that a panic in one of the
/// parsing crates becomes an error and deep recursion has room to finish.
pub fn open(path: &Path) -> Result<Book, BookError> {
    on_loader_thread(|| open_with(path, &LIMITS))
}

fn on_loader_thread<T: Send>(
    load: impl FnOnce() -> Result<T, BookError> + Send,
) -> Result<T, BookError> {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("book loader".to_owned())
            .stack_size(LOADER_STACK)
            .spawn_scoped(scope, load)
            .map_err(|e| BookError::Io(e.to_string()))?
            .join()
            .unwrap_or_else(|_| Err(BookError::Parse("the file is damaged".to_owned())))
    })
}

fn open_with(path: &Path, limits: &Limits) -> Result<Book, BookError> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match ext.as_str() {
        "epub" | "kepub" | "kepub.epub" => open_epub(path, limits),
        "mobi" | "azw" | "prc" => open_mobi(path, limits),
        _ => match sniff(path)? {
            Format::Epub => open_epub(path, limits),
            Format::Mobi => open_mobi(path, limits),
        },
    }
}

fn sniff(path: &Path) -> Result<Format, BookError> {
    // A Palm database keeps its type and creator, `BOOKMOBI`, at bytes 60..68.
    let mut head = Vec::with_capacity(68);
    File::open(path)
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

fn open_epub(path: &Path, limits: &Limits) -> Result<Book, BookError> {
    let file = BookFile::open(path).map_err(|e| BookError::Io(e.to_string()))?;
    let mut archive = Archive::new(BufReader::new(Arc::clone(&file.file)), limits)?;
    let doc = read_package(&mut archive, limits)?;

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
        .map(|m| shorten(m.value.clone()))
        .filter(|v| !v.trim().is_empty());

    let mut chapters = Vec::new();
    let mut chapter_paths: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    let mut text_left = limits.text_bytes;
    let mut readable = false;
    for spine_item in &doc.spine {
        if chapters.len() == limits.chapters {
            break;
        }
        let Some(item) = doc.resources.get(&spine_item.idref) else {
            continue;
        };
        let src = archive_path(&item.path);
        // A file may be listed only once. Copies could fill the memory.
        if seen.contains(&src) {
            continue;
        }
        let html = if item.mime.contains("html") || item.mime.contains("xml") {
            match read_text(&mut archive, &item.path)? {
                Some(content) => {
                    readable = true;
                    content
                }
                None => UNREADABLE_SECTION.to_owned(),
            }
        } else if item.mime.starts_with("image/") {
            readable = true;
            // The leading slash keeps the path from being joined to `base`.
            let href = utf8_percent_encode(&src, HREF_ESCAPES);
            format!("<html><body><p><img src=\"/{href}\" alt=\"\"/></p></body></html>")
        } else {
            continue;
        };
        text_left = text_left.checked_sub(html.len()).ok_or_else(too_large)?;
        chapters.push(Chapter {
            html,
            base: parent_dir(&src),
            label: None,
        });
        seen.insert(src.clone());
        chapter_paths.push(src);
    }

    if !readable {
        return Err(BookError::Parse("no readable content found".to_owned()));
    }

    let index = ChapterIndex::new(&chapter_paths);
    let mut entries_left = MAX_TOC_ENTRIES;
    let mut toc = flatten_toc(&doc.toc, &index, 1, &mut entries_left);
    if toc.is_empty() {
        toc = nav_toc(&mut archive, &doc, &index)?;
    }
    let names = picture_names(&archive, &doc);
    let assets = Assets::new(names, Source::Epub(archive.zip, file), limits);

    Ok(Book {
        title: shorten(title),
        author,
        format: Format::Epub,
        path: path.to_path_buf(),
        chapters,
        toc,
        chapter_paths,
        assets,
    })
}

/// Characters that would end a path early in an `href` or an attribute.
const HREF_ESCAPES: &AsciiSet = &CONTROLS
    .add(b' ')
    .add(b'"')
    .add(b'#')
    .add(b'%')
    .add(b'&')
    .add(b'<')
    .add(b'>')
    .add(b'?');

/// The names of the cover and of every image that the archive holds.
fn picture_names<R: Read + Seek>(archive: &Archive<R>, doc: &Package) -> HashMap<String, Picture> {
    let cover = doc.get_cover_id().and_then(|id| doc.resources.get(&id));
    let mut images: Vec<&PathBuf> = doc
        .resources
        .values()
        .filter(|item| item.mime.starts_with("image/"))
        .map(|item| &item.path)
        .collect();
    // Keep the same one each time if two have the same name.
    images.sort();

    let mut names = HashMap::new();
    for path in cover.map(|item| &item.path).into_iter().chain(images) {
        if let Some(picture) = archive.picture(path) {
            names.entry(archive_path(path)).or_insert(picture);
        }
    }
    if let Some(picture) = cover.and_then(|item| archive.picture(&item.path)) {
        names.insert(COVER_KEY.to_owned(), picture);
    }
    names
}

/// An EPUB archive that counts the bytes it really unpacks. The sizes in the
/// file's own headers are not trusted.
struct Archive<R> {
    zip: ZipArchive<R>,
    names: HashMap<String, usize>,
    entry_bytes: u64,
    bytes_left: u64,
}

impl<R: Read + Seek> Archive<R> {
    fn new(reader: R, limits: &Limits) -> Result<Self, BookError> {
        let zip = ZipArchive::new(reader).map_err(|e| BookError::Parse(e.to_string()))?;
        if zip.len() > limits.entries {
            return Err(too_large());
        }
        let mut names = HashMap::new();
        for (i, name) in zip.file_names().enumerate() {
            if let Ok(name) = name {
                names.entry(name.into_owned()).or_insert(i);
            }
        }
        Ok(Archive {
            zip,
            names,
            entry_bytes: limits.entry_bytes,
            bytes_left: limits.total_bytes,
        })
    }

    /// Look up a path as written, then percent-decoded.
    fn position(&self, path: &Path) -> Option<usize> {
        let path = path.to_str()?;
        self.names
            .get(path)
            .or_else(|| {
                let decoded = percent_decode_str(path).decode_utf8().ok()?;
                self.names.get(&*decoded)
            })
            .copied()
    }

    /// Where a picture is, without reading it.
    fn picture(&self, path: &Path) -> Option<Picture> {
        let position = self.position(path)?;
        let entry = self.zip.by_index_data(position).ok()?;
        Some(Picture {
            position: position as u64,
            size: entry.size(),
        })
    }

    /// Unpack an entry. `None` if it is missing or damaged; an error if it
    /// goes over a limit.
    fn read(&mut self, path: &Path) -> Result<Option<Vec<u8>>, BookError> {
        let Some(position) = self.position(path) else {
            return Ok(None);
        };
        let Ok(entry) = self.zip.by_index(position) else {
            return Ok(None);
        };
        let limit = self.entry_bytes.min(self.bytes_left);
        let mut bytes = Vec::new();
        let result = entry.take(limit + 1).read_to_end(&mut bytes);
        self.bytes_left = self
            .bytes_left
            .checked_sub(bytes.len() as u64)
            .ok_or_else(too_large)?;
        if bytes.len() as u64 > limit {
            return Err(too_large());
        }
        Ok(result.is_ok().then_some(bytes))
    }
}

type Package = EpubDoc<Cursor<Vec<u8>>>;

/// Read the metadata, manifest, spine and NCX contents with the `epub` crate.
///
/// The crate has no limits, recurses once per level of nesting and panics on
/// some paths. So it is never given the book itself, only a small archive in
/// memory that holds the files it parses, once they have been checked.
fn read_package<R: Read + Seek>(
    archive: &mut Archive<R>,
    limits: &Limits,
) -> Result<Package, BookError> {
    const CONTAINER: &str = "META-INF/container.xml";
    let mut bytes_left = limits.package_bytes;
    let mut read = |path: &str| -> Result<Option<Vec<u8>>, BookError> {
        let Some(bytes) = archive.read(Path::new(path))? else {
            return Ok(None);
        };
        bytes_left = bytes_left.checked_sub(bytes.len()).ok_or_else(too_large)?;
        checked_xml(bytes)
    };

    let container = read(CONTAINER)?
        .ok_or_else(|| BookError::Parse("the container file is missing or damaged".into()))?;
    let root = attribute(
        &String::from_utf8_lossy(&container),
        "rootfile",
        "full-path",
    )
    .filter(|root| Path::new(root).parent().is_some())
    .ok_or_else(|| BookError::Parse("the package file is not named".into()))?;
    if root.len() > MAX_PACKAGE_PATH {
        return Err(too_large());
    }
    let package = read(&root)?
        .ok_or_else(|| BookError::Parse("the package file is missing or damaged".into()))?;

    let toc_id = attribute(&String::from_utf8_lossy(&package), "spine", "toc");

    let mut files = vec![(CONTAINER.to_owned(), container), (root, package)];
    let doc = parse_package(&files)?;
    for (id, item) in &doc.resources {
        let Some(path) = item.path.to_str() else {
            continue;
        };
        let is_ncx = item.mime == "application/x-dtbncx+xml"
            || id == "ncx"
            // Some books name their navigation document here instead.
            || toc_id.as_ref() == Some(id) && !item.mime.contains("html")
            || path.to_ascii_lowercase().ends_with(".ncx");
        if !is_ncx || path.len() > MAX_PACKAGE_PATH || files.iter().any(|(name, _)| name == path) {
            continue;
        }
        if let Some(bytes) = read(path)? {
            files.push((path.to_owned(), bytes));
        }
    }
    if files.len() == 2 {
        return Ok(doc);
    }
    parse_package(&files)
}

fn parse_package(files: &[(String, Vec<u8>)]) -> Result<Package, BookError> {
    let failed = |e: &dyn fmt::Display| BookError::Parse(e.to_string());
    let options =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for (name, bytes) in files {
        zip.start_file(name, options).map_err(|e| failed(&e))?;
        zip.write_all(bytes).map_err(|e| failed(&e))?;
    }
    let archive = zip.finish().map_err(|e| failed(&e))?;
    EpubDoc::from_reader(archive).map_err(|e| failed(&e))
}

/// The value of an attribute of the first element with this name.
fn attribute(xml: &str, element: &str, attribute: &str) -> Option<String> {
    let tag = Tags(xml)
        .find(|tag| tag.kind != TagKind::Close && tag.name.rsplit(':').next() == Some(element))?;
    let mut rest = &tag.text[tag.name.len()..];
    while let Some((name, after)) = rest.split_once('=') {
        let after = after.trim_start();
        let quote = after.chars().next().filter(|c| matches!(c, '"' | '\''))?;
        let (value, after) = after[1..].split_once(quote)?;
        if name.trim() == attribute {
            return Some(value.replace("&amp;", "&"));
        }
        rest = after;
    }
    None
}

/// Check a file before the `epub` crate parses it, and remove its byte-order
/// mark so that the crate reads the same characters that were checked. `None`
/// if it cannot be XML.
fn checked_xml(bytes: Vec<u8>) -> Result<Option<Vec<u8>>, BookError> {
    let bytes = match bytes.as_slice() {
        [0xFF, 0xFE, ..] | [0xFE, 0xFF, ..] => decode_text(&bytes).into_bytes(),
        [0xEF, 0xBB, 0xBF, rest @ ..] => rest.to_vec(),
        _ => bytes,
    };
    if !bytes.first().is_some_and(u8::is_ascii) || bytes.contains(&0) {
        return Ok(None);
    }
    check_markup(&String::from_utf8_lossy(&bytes), Markup::Package)?;
    Ok(Some(bytes))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Markup {
    /// XML for the `epub` crate, so any doubt counts towards the limits.
    Package,
    /// A navigation document, which is read as HTML. HTML ignores the slash in
    /// `<div/>`, so such tags count as left open.
    Nav,
}

/// Refuse markup that is nested too deeply or holds too many elements. Chapters
/// are not checked: the converter in `render` has limits of its own.
fn check_markup(text: &str, markup: Markup) -> Result<(), BookError> {
    let refused = |reason: &str| Err(BookError::Unsupported(reason.to_owned()));
    let max_depth = match markup {
        Markup::Package => MAX_PACKAGE_DEPTH,
        Markup::Nav => MAX_MARKUP_DEPTH,
    };
    let is_html = markup == Markup::Nav;
    // Each open element, with the size of the namespaces that apply inside it.
    let mut open: Vec<(&str, usize)> = Vec::new();
    let mut elements = 0;
    let mut namespace_bytes = 0;
    for tag in Tags(text) {
        match tag.kind {
            TagKind::Doctype => {
                // An internal subset can define entities that expand to tags.
                if !is_html && tag.text.contains(['[', '<']) {
                    return refused("a package file defines its own XML entities");
                }
            }
            TagKind::Close => {
                let skipped = open
                    .iter()
                    .rev()
                    .take_while(|(name, _)| {
                        is_html && !name.eq_ignore_ascii_case(tag.name) && closes_itself(name)
                    })
                    .count();
                // An end tag that matches nothing is ignored.
                if let Some(at) = open.len().checked_sub(skipped + 1)
                    && open[at].0.eq_ignore_ascii_case(tag.name)
                {
                    open.truncate(at);
                }
            }
            TagKind::Open | TagKind::Empty => {
                elements += 1;
                let mut in_scope = open.last().map_or(0, |(_, bytes)| *bytes);
                if tag.text.contains("xmlns") {
                    in_scope += tag.text.len();
                }
                namespace_bytes += in_scope;
                if elements > MAX_PACKAGE_ELEMENTS
                    || !is_html && namespace_bytes > MAX_NAMESPACE_BYTES
                {
                    return Err(too_large());
                }
                if tag.kind == TagKind::Empty && !is_html || is_html && is_void(tag.name) {
                    continue;
                }
                if is_html
                    && closes_itself(tag.name)
                    && open
                        .last()
                        .is_some_and(|(name, _)| name.eq_ignore_ascii_case(tag.name))
                {
                    continue;
                }
                open.push((tag.name, in_scope));
                if open.len() > max_depth {
                    return refused("its markup is nested too deeply");
                }
            }
        }
    }
    Ok(())
}

/// HTML elements that never have an end tag.
fn is_void(name: &str) -> bool {
    [
        "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param",
        "source", "track", "wbr",
    ]
    .iter()
    .any(|void| void.eq_ignore_ascii_case(name))
}

/// HTML elements whose end tag may be left out.
fn closes_itself(name: &str) -> bool {
    ["p", "li", "dt", "dd", "tr", "td", "th", "option"]
        .iter()
        .any(|tag| tag.eq_ignore_ascii_case(name))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TagKind {
    Open,
    Close,
    Empty,
    Doctype,
}

struct Tag<'a> {
    kind: TagKind,
    name: &'a str,
    /// Everything from the name up to the closing bracket.
    text: &'a str,
}

/// The tags in some markup, in order. Comments, CDATA sections and processing
/// instructions are skipped.
struct Tags<'a>(&'a str);

impl<'a> Iterator for Tags<'a> {
    type Item = Tag<'a>;

    fn next(&mut self) -> Option<Tag<'a>> {
        loop {
            let rest = &self.0[self.0.find('<')? + 1..];
            let skipped = [("!--", "-->"), ("![CDATA[", "]]>"), ("?", "?>")]
                .into_iter()
                .find_map(|(start, end)| Some((rest.strip_prefix(start)?, end)));
            if let Some((inside, end)) = skipped {
                // Nothing more can be read if the end is missing.
                self.0 = inside.find(end).map_or("", |i| &inside[i + end.len()..]);
                continue;
            }
            let (kind, text) = if let Some(text) = rest.strip_prefix('/') {
                (TagKind::Close, text)
            } else if let Some(text) = rest.strip_prefix('!') {
                (TagKind::Doctype, text)
            } else if rest.starts_with(|c: char| c.is_whitespace() || c.is_ascii_digit()) {
                // A stray bracket in the text.
                self.0 = rest;
                continue;
            } else {
                (TagKind::Open, rest)
            };
            let Some(end) = tag_end(text) else {
                self.0 = "";
                return None;
            };
            self.0 = &text[end + 1..];
            let mut text = &text[..end];
            let mut kind = kind;
            if kind == TagKind::Open
                && let Some(without_slash) = text.strip_suffix('/')
            {
                kind = TagKind::Empty;
                text = without_slash;
            }
            let name = text
                .split(|c: char| c.is_ascii_whitespace() || c == '/')
                .next()
                .unwrap_or_default();
            return Some(Tag { kind, name, text });
        }
    }
}

/// Position of the bracket that ends a tag, ignoring any in quoted values.
fn tag_end(text: &str) -> Option<usize> {
    let mut at = 0;
    loop {
        at += text[at..].find(['>', '"', '\''])?;
        let found = &text[at..=at];
        if found == ">" {
            return Some(at);
        }
        at += 1;
        at += text[at..].find(found)? + 1;
    }
}

/// Cut a label from a book to a sensible length.
fn shorten(label: String) -> String {
    if label.chars().nth(MAX_LABEL_CHARS).is_none() {
        return label;
    }
    let mut short: String = label.chars().take(MAX_LABEL_CHARS - 1).collect();
    short.push('…');
    short
}

/// Read a markup resource as text. `None` if it is missing or is binary data
/// (such as an encrypted file) rather than text.
fn read_text<R: Read + Seek>(
    archive: &mut Archive<R>,
    path: &Path,
) -> Result<Option<String>, BookError> {
    let Some(bytes) = archive.read(path)? else {
        return Ok(None);
    };
    let text = decode_text(&bytes);
    let invalid = text.chars().filter(|&c| c == char::REPLACEMENT_CHARACTER);
    Ok((invalid.count() <= text.chars().count() / 10).then_some(text))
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
fn flatten_toc(
    nav: &[NavPoint],
    index: &ChapterIndex,
    depth: usize,
    entries_left: &mut usize,
) -> Vec<TocNode> {
    let mut out = Vec::new();
    for point in nav {
        if *entries_left == 0 {
            break;
        }
        *entries_left -= 1;

        let raw = point.content.to_string_lossy();
        let without_frag = raw.split('#').next().unwrap_or_default();
        let target = index
            .find(&archive_path(Path::new(without_frag)))
            .map(|chapter| (chapter, fragment(&raw)));
        let children = if depth < MAX_TOC_DEPTH {
            flatten_toc(&point.children, index, depth + 1, entries_left)
        } else {
            Vec::new()
        };
        out.extend(toc_node(point.label.trim().to_owned(), target, children));
    }
    out
}

/// An entry that does not resolve itself (such as a "Part" heading) points at
/// its first resolvable descendant, and is dropped only if there is none.
fn toc_node(
    label: String,
    target: Option<(usize, Option<String>)>,
    children: Vec<TocNode>,
) -> Option<TocNode> {
    let (chapter, fragment) =
        target.or_else(|| children.first().map(|c| (c.chapter, c.fragment.clone())))?;
    Some(TocNode {
        label: shorten(label),
        chapter,
        fragment,
        children,
    })
}

/// Finds the chapter for a normalised path without scanning them all.
struct ChapterIndex<'a> {
    paths: &'a [String],
    by_path: HashMap<&'a str, usize>,
    by_name: HashMap<&'a str, Vec<usize>>,
}

impl<'a> ChapterIndex<'a> {
    fn new(paths: &'a [String]) -> Self {
        let mut by_path = HashMap::new();
        let mut by_name: HashMap<&str, Vec<usize>> = HashMap::new();
        for (i, path) in paths.iter().enumerate() {
            by_path.entry(path.as_str()).or_insert(i);
            by_name.entry(file_name(path)).or_default().push(i);
        }
        ChapterIndex {
            paths,
            by_path,
            by_name,
        }
    }

    /// Prefers an exact match, then a path that ends with `key`, then the
    /// first chapter with the same file name.
    fn find(&self, key: &str) -> Option<usize> {
        if key.is_empty() {
            return None;
        }
        if let Some(&chapter) = self.by_path.get(key) {
            return Some(chapter);
        }
        // A path that ends with `key` also has its file name.
        let same_name = self.by_name.get(file_name(key))?;
        let suffix = format!("/{key}");
        same_name
            .iter()
            .take(MAX_SUFFIX_CHECKS)
            .find(|&&i| self.paths[i].ends_with(&suffix))
            .or(same_name.first())
            .copied()
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// Contents from the EPUB 3 navigation document. Empty if there is none.
fn nav_toc<R: Read + Seek>(
    archive: &mut Archive<R>,
    doc: &Package,
    index: &ChapterIndex,
) -> Result<Vec<TocNode>, BookError> {
    let Some(item) = doc.resources.values().find(|item| {
        let properties = item.properties.as_deref().unwrap_or_default();
        properties.split_ascii_whitespace().any(|p| p == "nav")
    }) else {
        return Ok(Vec::new());
    };
    let Some(text) = read_text(archive, &item.path)? else {
        return Ok(Vec::new());
    };
    // The HTML parser slows down badly on deep nesting.
    if check_markup(&text, Markup::Nav).is_err() {
        return Ok(Vec::new());
    }
    // The HTML parser does not honour XHTML's `<title/>`, which would swallow
    // the rest of the file, so start at the body.
    let body = text.find("<body").map_or(text.as_str(), |i| &text[i..]);
    let dom = parse_document(RcDom::default(), Default::default()).one(body);
    let Some(list) = find_toc_nav(&dom.document).and_then(|nav| child_element(&nav, "ol")) else {
        return Ok(Vec::new());
    };
    let path = archive_path(&item.path);
    let mut entries_left = MAX_TOC_ENTRIES;
    Ok(nav_list(&list, &path, index, 1, &mut entries_left))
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
    index: &ChapterIndex,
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
        let target = link.as_ref().and_then(|a| {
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
            Some((index.find(&key)?, fragment(href)))
        });
        let label = link
            .or_else(|| child_element(item, "span"))
            .map(|node| text_content(&node))
            .unwrap_or_default();
        let children = match child_element(item, "ol") {
            Some(sublist) if depth < MAX_TOC_DEPTH => {
                nav_list(&sublist, nav_path, index, depth + 1, entries_left)
            }
            _ => Vec::new(),
        };
        out.extend(toc_node(label, target, children));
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

fn open_mobi(path: &Path, limits: &Limits) -> Result<Book, BookError> {
    let mut bytes = Vec::new();
    let file = BookFile::open(path).map_err(|e| BookError::Io(e.to_string()))?;
    file.file
        .as_ref()
        .take(limits.total_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| BookError::Io(e.to_string()))?;
    if bytes.len() as u64 > limits.total_bytes {
        return Err(too_large());
    }
    let Some(patched) = patch_mobi_records(&bytes) else {
        // Let the crate name formats it recognises but cannot read.
        let reason = match mobi::MobiMetadata::new(&bytes) {
            Err(e) => e.to_string(),
            Ok(_) => "the record table is damaged".to_owned(),
        };
        return Err(BookError::Parse(reason));
    };
    let offsets = record_offsets(&bytes).unwrap_or_default();
    drop(bytes);
    let mobi = mobi::Mobi::new(&patched).map_err(|e| BookError::Parse(e.to_string()))?;
    // The crate keeps a copy of its own.
    drop(patched);

    if !matches!(mobi.encryption(), mobi::headers::Encryption::No) {
        return Err(BookError::Unsupported(
            "this file is DRM-protected".to_owned(),
        ));
    }

    let raw = mobi_text(&mobi, limits)?;
    let html = strip_record_preamble(&raw);
    if html.trim().is_empty() {
        return Err(BookError::Parse("no readable content found".to_owned()));
    }

    // Markup counts every record from the first image record, starting at one,
    // so records that are not images still use up a number.
    let first_image = mobi.metadata.mobi.first_image_index as usize;
    let mut names = HashMap::new();
    let mut first = None;
    let records = mobi.raw_records();
    // Patching keeps the records in order, so the file's own offsets apply.
    let places = records.records().iter().zip(offsets.windows(2));
    for (offset, (record, place)) in places.skip(first_image).enumerate() {
        if !looks_like_image(record.content) {
            continue;
        }
        let picture = Picture {
            position: place[0] as u64,
            size: (place[1] - place[0]) as u64,
        };
        first.get_or_insert(picture);
        names.insert(recindex_key(offset), picture);
    }
    let cover = mobi_cover_offset(&mobi)
        .and_then(|offset| names.get(&recindex_key(offset)).copied())
        .or(first);
    if let Some(picture) = cover {
        names.insert(COVER_KEY.to_owned(), picture);
    }

    let title = {
        let t = mobi.title();
        if t.trim().is_empty() {
            file_stem(path).unwrap_or_else(|| "Untitled".to_owned())
        } else {
            t
        }
    };
    let author = mobi.author().map(shorten).filter(|a| !a.trim().is_empty());

    let chapters = split_mobi_chapters(html, limits.chapters);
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
                fragment: None,
                children: Vec::new(),
            })
        })
        .collect();

    let chapter_paths = (0..chapters.len()).map(mobi_section_name).collect();

    Ok(Book {
        title: shorten(title),
        author,
        format: Format::Mobi,
        path: path.to_path_buf(),
        chapters,
        toc,
        chapter_paths,
        assets: Assets::new(names, Source::Mobi(file), limits),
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

/// Most text one compressed record may expand to. The nominal size is 4096 bytes.
const MOBI_RECORD_CAP: usize = 64 * 1024;
/// Most Huffman phrases kept for one book, at 8 bytes each. A book with more is
/// refused.
const MAX_HUFFMAN_PHRASES: usize = 1024 * 1024;
/// Most bytes in all those phrases together. Damaged records can use the same
/// bytes for many of them.
const MAX_PHRASE_BYTES: usize = 64 * 1024 * 1024;
/// Most phrases in one record. The 16-bit places of the phrases come before
/// them, so no more than this can point past the list of places.
const MAX_RECORD_PHRASES: usize = 32 * 1024;
/// Most Huffman phrases open at once, each inside the one before.
const MAX_HUFFMAN_DEPTH: usize = 32;
/// Most Huffman codes read for one text record, those inside phrases included.
/// Phrases can be empty, so the limit on text does not limit the work.
const MAX_RECORD_CODES: usize = 4 * MOBI_RECORD_CAP;
/// Huffman codes that may be read for one book whatever they produce.
const FREE_CODES: usize = 16 * 1024 * 1024;
/// Bytes of text that pay for one code more. Real books yield 2 to 4 bytes a
/// code, those inside phrases included, so they never use up the free ones.
const BYTES_PER_CODE: usize = 2;

/// How the text records are stored.
enum TextCodec {
    Plain,
    PalmDoc,
    Huffman(Huffman),
}

/// Read the text records. A character can be split across two records, so the
/// bytes are joined before they are decoded.
fn mobi_text(mobi: &mobi::Mobi, limits: &Limits) -> Result<String, BookError> {
    let raw = mobi.raw_records();
    let codec = match mobi.compression() {
        Compression::No => TextCodec::Plain,
        Compression::PalmDoc => TextCodec::PalmDoc,
        Compression::Huff => {
            let header = &mobi.metadata.mobi;
            let tables = raw
                .records()
                .iter()
                .map(|record| record.content)
                .skip(header.first_huff_record as usize)
                .take(header.huff_record_count as usize);
            let huffman = Huffman::new(tables).ok_or_else(|| {
                BookError::Parse("the tables for its Huffman compression are damaged".to_owned())
            })?;
            if huffman.is_too_large() {
                return Err(BookError::Unsupported(
                    "its Huffman tables are too large".to_owned(),
                ));
            }
            TextCodec::Huffman(huffman)
        }
    };
    let records = raw
        .range(mobi.readable_records_range())
        .iter()
        .map(|record| record.content);
    let bytes = join_text_records(records, &codec, limits.text_bytes, FREE_CODES)
        .ok_or_else(|| BookError::Unsupported("this book holds too much text".to_owned()))?;
    let bytes = anchor_mobi_links(bytes, limits.chapters);
    Ok(match mobi.text_encoding() {
        TextEncoding::CP1252 => decode_windows_1252(&bytes),
        TextEncoding::UTF8 | TextEncoding::Unknown(_) => {
            String::from_utf8_lossy(&bytes).into_owned()
        }
    })
}

/// Returns `None` if the text would grow past `cap` bytes, or takes too much
/// work to decompress: `free_codes` more than its length allows.
fn join_text_records<'a>(
    records: impl Iterator<Item = &'a [u8]>,
    codec: &TextCodec,
    cap: usize,
    free_codes: usize,
) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut codes_left = free_codes;
    for record in records {
        let text = match codec {
            TextCodec::Plain => Cow::Borrowed(record),
            TextCodec::PalmDoc => Cow::Owned(decompress_palmdoc(record)),
            TextCodec::Huffman(huffman) => Cow::Owned(huffman.decompress(record, &mut codes_left)?),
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

/// A phrase that a Huffman code stands for.
#[derive(Clone, Copy)]
struct Phrase {
    /// Where it is in `Huffman::data`.
    start: u32,
    length: u16,
    /// Whether it is text, rather than more codes.
    literal: bool,
}

/// The tables for a book's Huffman compression. A `HUFF` record says how long
/// each code is, and the `CDIC` records after it hold the phrases.
struct Huffman {
    /// For each value of a code's first byte: the code length in the low five
    /// bits, a flag at bit 7, and the code that the first phrase of that length
    /// would have in the top 24. Without the flag the length is only a minimum,
    /// and `lengths` has the rest.
    prefixes: Vec<u32>,
    /// For each length from 1 to 32, the lowest code of that length and the
    /// code that the first phrase would have, both aligned to 32 bits.
    lengths: Vec<(u64, u64)>,
    /// For each length to start from, the least of the lowest codes from there
    /// up to each length. They only go down, so that a length is found without
    /// trying all of them.
    floors: Vec<[u64; 32]>,
    /// `None` keeps the place of a phrase that cannot be read.
    phrases: Vec<Option<Phrase>>,
    /// The bytes of all the phrases. Reading them from all over the file would
    /// take several times as long.
    data: Vec<u8>,
}

impl Huffman {
    /// Returns `None` if the first record is unusable or there are no phrases.
    /// Stops once they are too large.
    fn new<'a>(mut records: impl Iterator<Item = &'a [u8]>) -> Option<Self> {
        let huff = records
            .next()
            .filter(|record| record.starts_with(b"HUFF\0\0\0\x18"))?;
        let prefixes_at = be_u32(huff, 8)? as usize;
        let lengths_at = be_u32(huff, 12)? as usize;
        let prefixes = (0..256)
            .map(|i| be_u32(huff, prefixes_at.checked_add(i * 4)?))
            .collect::<Option<_>>()?;
        let lengths: Vec<(u64, u64)> = (1..=32)
            .map(|length| {
                let at = lengths_at.checked_add((length as usize - 1) * 8)?;
                let lowest = u64::from(be_u32(huff, at)?) << (32 - length);
                Some((
                    lowest,
                    align_code(be_u32(huff, at.checked_add(4)?)?, length),
                ))
            })
            .collect::<Option<_>>()?;

        let mut huffman = Huffman {
            prefixes,
            floors: floors(&lengths),
            lengths,
            phrases: Vec::new(),
            data: Vec::new(),
        };
        for record in records {
            // Phrases are numbered across records, so none can follow a gap of
            // unknown size.
            if huffman.read_phrases(record).is_none() || huffman.is_too_large() {
                break;
            }
        }
        (!huffman.phrases.is_empty()).then_some(huffman)
    }

    fn is_too_large(&self) -> bool {
        self.phrases.len() > MAX_HUFFMAN_PHRASES || self.data.len() > MAX_PHRASE_BYTES
    }

    /// Add the phrases in a `CDIC` record. Returns `None` if its header is
    /// damaged.
    fn read_phrases(&mut self, record: &[u8]) -> Option<()> {
        const HEADER: usize = 16;
        if !record.starts_with(b"CDIC\0\0\0\x10") {
            return None;
        }
        // Every record but the last holds two to the power of this. The number
        // for the whole book comes before it, but is not needed and may be
        // wrong.
        let per_record = 1usize.checked_shl(be_u32(record, 12)?)?;
        let body = record.get(HEADER..)?;
        let next = self.phrases.len() + per_record.min(MAX_RECORD_PHRASES);
        // The phrases begin where the list of their places ends. What follows
        // the list in the last record must not be taken for more of it.
        let mut list_end = body.len();
        let mut at = 0;
        while self.phrases.len() < next && at < list_end && !self.is_too_large() {
            let place = usize::from(be_u16(body, at)?);
            at += 2;
            if place >= at {
                list_end = list_end.min(place);
            }
            let phrase = self.read_phrase(body, place);
            self.phrases.push(phrase);
        }
        if !self.is_too_large() {
            self.phrases.resize(next, None);
        }
        Some(())
    }

    fn read_phrase(&mut self, body: &[u8], at: usize) -> Option<Phrase> {
        let size = be_u16(body, at)?;
        let length = size & 0x7FFF;
        let bytes = body.get(at + 2..at + 2 + usize::from(length))?;
        let start = u32::try_from(self.data.len()).ok()?;
        self.data.extend_from_slice(bytes);
        Some(Phrase {
            start,
            length,
            literal: size & 0x8000 != 0,
        })
    }

    /// Decompress one record, up to `MOBI_RECORD_CAP` bytes. Damage ends the
    /// record early. The text earns more codes. Returns `None` if the book has
    /// none left to spend.
    fn decompress(&self, data: &[u8], codes_left: &mut usize) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        let limit = MAX_RECORD_CODES.min(*codes_left);
        let mut record_codes_left = limit;
        // Text decoded before any damage is kept.
        let _ = self.expand(data, &mut record_codes_left, &mut out);
        out.truncate(MOBI_RECORD_CAP);
        *codes_left -= limit - record_codes_left;
        if *codes_left == 0 {
            return None;
        }
        *codes_left += out.len() / BYTES_PER_CODE;
        Some(out)
    }

    /// Returns `None` at a code that makes no sense or goes past a limit.
    fn expand(&self, data: &[u8], codes_left: &mut usize, out: &mut Vec<u8>) -> Option<()> {
        // The record and the phrases open inside it, with the bits read so far.
        let mut open = vec![(data, 0)];
        while let Some((data, position)) = open.last_mut() {
            if out.len() >= MOBI_RECORD_CAP {
                break;
            }
            let bits_left = data.len() * 8 - *position;
            if bits_left == 0 {
                open.pop();
                continue;
            }
            *codes_left = codes_left.checked_sub(1)?;
            let code = code_at(data, *position);
            let (length, first) = self.find_length(code)?;
            // The last byte is filled up with part of a code.
            if length as usize > bits_left {
                open.pop();
                continue;
            }
            *position += length as usize;

            // Codes count down as phrase numbers count up.
            let number = first.checked_sub(u64::from(code))? >> (32 - length);
            let phrase = (*self.phrases.get(usize::try_from(number).ok()?)?)?;
            let start = phrase.start as usize;
            let data = self.data.get(start..start + usize::from(phrase.length))?;
            if phrase.literal {
                out.extend_from_slice(data);
            } else if open.len() <= MAX_HUFFMAN_DEPTH {
                open.push((data, 0));
            } else {
                return None;
            }
        }
        Some(())
    }

    /// The length of the code that starts these 32 bits, and the code that the
    /// first phrase of that length would have.
    fn find_length(&self, code: u32) -> Option<(u32, u64)> {
        let prefix = *self.prefixes.get((code >> 24) as usize)?;
        let length = prefix & 0x1F;
        if length == 0 {
            return None;
        }
        if prefix & 0x80 != 0 {
            return Some((length, align_code(prefix >> 8, length)));
        }
        let floors = self.floors.get(length as usize - 1)?;
        let index = floors.partition_point(|floor| u64::from(code) < *floor);
        let (_, first) = self.lengths.get(index)?;
        Some((index as u32 + 1, *first))
    }
}

/// `Huffman::floors` for these lengths.
fn floors(lengths: &[(u64, u64)]) -> Vec<[u64; 32]> {
    let from = |start| {
        let mut floors = [u64::MAX; 32];
        let mut floor = u64::MAX;
        for (slot, (lowest, _)) in floors.iter_mut().zip(lengths).skip(start) {
            floor = floor.min(*lowest);
            *slot = floor;
        }
        floors
    };
    (0..lengths.len()).map(from).collect()
}

/// Move a code of `length` bits, from 1 to 32, to the top of 32 bits and set
/// the bits below it. The tables can hold values too large for that, so the
/// result has room to spare.
fn align_code(code: u32, length: u32) -> u64 {
    ((u64::from(code) + 1) << (32 - length)) - 1
}

/// The 32 bits at a bit position, with zeros past the end of the data.
fn code_at(data: &[u8], position: usize) -> u32 {
    let mut window = [0u8; 8];
    let rest = data.get(position / 8..).unwrap_or_default();
    for (slot, &byte) in window.iter_mut().zip(rest) {
        *slot = byte;
    }
    ((u64::from_be_bytes(window) << (position % 8)) >> 32) as u32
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

/// Where the record table starts in a MOBI file.
const RECORD_TABLE: usize = 78;

/// Where each record starts in a MOBI file, then where the last one ends. A
/// record past the end of the file starts at its end.
fn record_offsets(bytes: &[u8]) -> Option<Vec<usize>> {
    let num = usize::from(be_u16(bytes, 76)?);
    let mut offsets = Vec::with_capacity(num + 1);
    for i in 0..num {
        offsets.push((be_u32(bytes, RECORD_TABLE + i * 8)? as usize).min(bytes.len()));
    }
    offsets.push(bytes.len());
    Some(offsets)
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
    const LIST: usize = RECORD_TABLE;
    let num = usize::from(be_u16(bytes, 76)?);
    let new_num = u16::try_from(num + 1).ok()?;

    let offsets = record_offsets(bytes)?;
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
    // Older headers end before the flags, and hold something else there.
    let has_flags = be_u32(&header, 20)? >= 0xE4 && be_u32(&header, 36)? >= 5;
    let extra_flags = be_u16(&header, 242).filter(|_| has_flags).unwrap_or(0);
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

/// The next tag at or after `from`, from its opening bracket to the end of its
/// closing one, or to the end of the text if that is missing.
fn next_tag(text: &[u8], from: usize) -> Option<Range<usize>> {
    let starts_tag = |pair: &[u8]| {
        pair[0] == b'<' && (pair[1].is_ascii_alphabetic() || matches!(pair[1], b'/' | b'!' | b'?'))
    };
    let start = from + text.get(from..)?.windows(2).position(starts_tag)?;
    let end = text[start..]
        .iter()
        .position(|&byte| byte == b'>')
        .map_or(text.len(), |i| start + i + 1);
    Some(start..end)
}

fn is_page_break(tag: &[u8]) -> bool {
    const START: &[u8] = b"<mbp:pagebreak";
    tag.get(..START.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(START))
}

/// Find the `filepos` attribute of a link's tag: where it is, and the position
/// it names.
fn filepos_attribute(tag: &[u8]) -> Option<(Range<usize>, usize)> {
    const NAME: &[u8] = b"filepos=";
    if !matches!(tag, [b'<', b'a' | b'A', space, ..] if space.is_ascii_whitespace()) {
        return None;
    }
    let start = 1 + tag
        .windows(NAME.len() + 1)
        .position(|part| part[0].is_ascii_whitespace() && part[1..].eq_ignore_ascii_case(NAME))?;
    let mut value = start + NAME.len();
    let quote = tag.get(value).filter(|b| matches!(b, b'"' | b'\''));
    value += usize::from(quote.is_some());
    let digits = tag[value..].iter().take_while(|b| b.is_ascii_digit());
    let mut end = value + digits.count();
    let position = std::str::from_utf8(&tag[value..end]).ok()?.parse().ok()?;
    if quote.is_some() && tag.get(end) == quote {
        end += 1;
    }
    Some((start..end, position))
}

/// The name that links use for a section of a MOBI book.
fn mobi_section_name(chapter: usize) -> String {
    format!("section-{}", chapter + 1)
}

/// MOBI links name a byte offset in the whole text: `<a filepos=0000012345>`.
/// Put an element with an id at each of those places, and turn the links into
/// `href="section-2#filepos12345"`. This is done before the text is decoded,
/// which can change the offsets.
fn anchor_mobi_links(text: Vec<u8>, max_chapters: usize) -> Vec<u8> {
    let mut targets = BTreeSet::new();
    let mut breaks = Vec::new();
    let mut at = 0;
    while let Some(tag) = next_tag(&text, at) {
        at = tag.end;
        if is_page_break(&text[tag.clone()]) {
            // The same ones as `split_mobi_chapters` uses.
            if breaks.len() + 1 < max_chapters {
                breaks.push(tag.start);
            }
        } else if let Some((_, target)) = filepos_attribute(&text[tag])
            && target < text.len()
            && targets.len() < MAX_MOBI_TARGETS
        {
            targets.insert(target);
        }
    }
    if targets.is_empty() {
        return text;
    }

    let mut out = Vec::with_capacity(text.len() + text.len() / 8);
    let mut copied = 0;
    let mut waiting = targets.iter().copied().peekable();
    at = 0;
    loop {
        // After the last tag, an empty range stands for the end of the text.
        let tag = next_tag(&text, at).unwrap_or(text.len()..text.len());
        while let Some(target) = waiting.next_if(|&target| target < tag.end) {
            // Never inside a tag, nor inside a UTF-8 character.
            let mut place = target.min(tag.start);
            if target >= tag.start && is_page_break(&text[tag.clone()]) {
                place = tag.end;
            }
            while place > copied && text.get(place).is_some_and(|byte| byte & 0xC0 == 0x80) {
                place -= 1;
            }
            out.extend_from_slice(&text[copied..place]);
            copied = place;
            out.extend_from_slice(format!("<span id=\"filepos{target}\"></span>").as_bytes());
        }
        if tag.is_empty() {
            break;
        }
        if let Some((attribute, target)) = filepos_attribute(&text[tag.clone()])
            && targets.contains(&target)
        {
            out.extend_from_slice(&text[copied..tag.start + attribute.start]);
            copied = tag.start + attribute.end;
            let section = mobi_section_name(breaks.partition_point(|&start| start <= target));
            out.extend_from_slice(format!("href=\"{section}#filepos{target}\"").as_bytes());
        }
        at = tag.end;
    }
    out.extend_from_slice(&text[copied..]);
    out
}

/// Classic MOBI marks section breaks with `<mbp:pagebreak/>`; each section
/// becomes a chapter so the contents list and progress stay useful. Past `max`
/// chapters, the rest of the text stays together in the last one.
fn split_mobi_chapters(html: &str, max: usize) -> Vec<Chapter> {
    let mut chapters = Vec::new();
    let mut start = 0;
    let mut at = 0;
    while chapters.len() + 1 < max
        && let Some(tag) = next_tag(html.as_bytes(), at)
    {
        at = tag.end;
        if is_page_break(&html.as_bytes()[tag.clone()]) {
            chapters.push(mobi_chapter(&html[start..tag.start]));
            start = tag.end;
        }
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
        // Enough to fill the label even if every character is an entity.
        let start_of_text: String = strip_tags(text)
            .chars()
            .take(MAX_LABEL_CHARS * 16)
            .collect();
        let cleaned = collapse_ws(&decode_entities(&start_of_text));
        if !cleaned.is_empty() {
            return Some(shorten(cleaned));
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

/// The id after the `#` in a link, percent-decoded.
pub fn fragment(href: &str) -> Option<String> {
    let (_, id) = href.split_once('#')?;
    let id = percent_decode_str(id).decode_utf8_lossy();
    (1..=MAX_ID_LEN)
        .contains(&id.len())
        .then(|| id.into_owned())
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
        let index = ChapterIndex::new(&paths);
        assert_eq!(index.find("p/a.xhtml"), Some(1));
        assert_eq!(index.find(""), None);
    }

    #[test]
    fn mobi_split_uses_pagebreaks() {
        let html = "<html><body><h1>One</h1>text<mbp:pagebreak/><h2>Two</h2>more<mbp:pagebreak/></body></html>";
        let chapters = split_mobi_chapters(html, usize::MAX);
        assert_eq!(chapters.len(), 2);
        assert_eq!(chapters[0].label.as_deref(), Some("One"));
        assert_eq!(chapters[1].label.as_deref(), Some("Two"));
    }

    #[test]
    fn mobi_split_keeps_single_chapter_without_breaks() {
        let chapters = split_mobi_chapters("<html><body><p>hello</p></body></html>", usize::MAX);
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
        let chapters = split_mobi_chapters(&html, usize::MAX);
        assert_eq!(chapters.len(), COUNT);
        for (i, chapter) in chapters.iter().enumerate() {
            assert_eq!(chapter.html, format!("<h1>Part {i}</h1>āé"));
        }
    }

    #[test]
    fn mobi_split_handles_an_unclosed_pagebreak() {
        let chapters = split_mobi_chapters("one<mbp:pagebreak two", usize::MAX);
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

        let join = |codec, cap| {
            let records = [b"abc".as_slice(), b"-\x80\x08"];
            join_text_records(records.into_iter(), &codec, cap, FREE_CODES)
        };
        let (plain, palmdoc) = (|| TextCodec::Plain, || TextCodec::PalmDoc);
        assert_eq!(join(palmdoc(), 7).as_deref(), Some(b"abc----".as_slice()));
        assert_eq!(join(palmdoc(), 6), None);
        assert_eq!(
            join(plain(), 6).as_deref(),
            Some(b"abc-\x80\x08".as_slice())
        );
        assert_eq!(join(plain(), 5), None);
    }

    /// Tables in which every code is one byte, and stands for the phrase with
    /// that number.
    fn byte_codes(phrases: &[(&[u8], bool)]) -> Huffman {
        let mut all = vec![None; 256];
        let mut bytes = Vec::new();
        for (i, &(data, literal)) in phrases.iter().enumerate() {
            all[255 - i] = Some(Phrase {
                start: bytes.len() as u32,
                length: data.len() as u16,
                literal,
            });
            bytes.extend_from_slice(data);
        }
        Huffman {
            prefixes: vec![0xFF << 8 | 0x80 | 8; 256],
            lengths: vec![(0, 0); 32],
            floors: Vec::new(),
            phrases: all,
            data: bytes,
        }
    }

    #[test]
    fn huffman_tables_are_limited() {
        assert_eq!(size_of::<Option<Phrase>>(), 8);
        let huff = [
            b"HUFF".as_slice(),
            &24u32.to_be_bytes(),
            &24u32.to_be_bytes(),
            &24u32.to_be_bytes(),
            &[0; 8 + 1024],
        ]
        .concat();
        // Every phrase is the same 30,000 bytes, one after the other.
        let mut cdic = b"CDIC\0\0\0\x10\0\0\0\0\0\0\0\x0A".to_vec();
        cdic.extend(2_048u16.to_be_bytes().repeat(1_024));
        cdic.extend((0x8000u16 | 30_000).to_be_bytes());
        cdic.extend([b'a'; 30_000]);
        let read = |cdic: &[u8], count| {
            let records = std::iter::repeat_n(cdic, count);
            Huffman::new(std::iter::once(huff.as_slice()).chain(records)).unwrap()
        };
        let tables = read(&cdic, 1);
        assert_eq!(tables.phrases.len(), 1_024);
        assert!(!tables.is_too_large());
        // The last record may have room for more phrases than it holds. The
        // text of the ones it does hold is not taken for more.
        cdic[15] = 14;
        let tables = read(&cdic, 1);
        assert_eq!(tables.phrases.len(), 1 << 14);
        assert_eq!(tables.data.len(), 1_024 * 30_000);
        cdic[15] = 10;
        let tables = read(&cdic, 50);
        assert!(tables.is_too_large());
        assert!(tables.data.len() <= MAX_PHRASE_BYTES + 30_000);
    }

    #[test]
    fn huffman_text_is_capped() {
        let tables = byte_codes(&[(b"ab", true), (&[0; 300], false), (&[1; 300], false)]);
        let mut codes_left = FREE_CODES;
        let text = tables.decompress(&[2; 300], &mut codes_left).unwrap();
        assert_eq!(text, b"ab".repeat(MOBI_RECORD_CAP / 2));
        // The text pays for one code a phrase, but not for the few around them.
        assert!((1..300).contains(&(FREE_CODES - codes_left)));

        let codec = TextCodec::Huffman(tables);
        let join =
            |cap| join_text_records([[2].as_slice(); 3].into_iter(), &codec, cap, FREE_CODES);
        assert_eq!(
            join(3 * MOBI_RECORD_CAP).unwrap().len(),
            3 * MOBI_RECORD_CAP
        );
        assert_eq!(join(3 * MOBI_RECORD_CAP - 1), None);
    }

    #[test]
    fn huffman_lengths_are_found_as_if_tried_in_turn() {
        // The lowest codes need not make sense.
        let lowest = |i: u64| (i * 0x9E37_79B9 + 7) % (0xFFFF_FFFF - i * 0x700_0000);
        let mut tables = byte_codes(&[]);
        tables.prefixes = (0..256).map(|i| i % 32).collect();
        tables.lengths = (0..32).map(|i| (lowest(i), i)).collect();
        tables.floors = floors(&tables.lengths);
        for code in (0..=u32::MAX).step_by(9_999_991) {
            let shortest = code >> 24 & 0x1F;
            let expected = (shortest..=32)
                .filter(|_| shortest > 0)
                .find(|length| u64::from(code) >= lowest(u64::from(length - 1)));
            let found = tables.find_length(code).map(|(length, _)| length);
            assert_eq!(found, expected, "{code}");
        }
    }

    /// Phrases that add no text take work without reaching the limit on text.
    #[test]
    fn huffman_work_is_capped() {
        let tables = byte_codes(&[(b"", true), (&[0; 1_000], false), (&[1; 1_000], false)]);
        let mut codes_left = MAX_RECORD_CODES + 10;
        assert_eq!(
            tables.decompress(&[2; 1_000], &mut codes_left).as_deref(),
            Some([].as_slice())
        );
        assert_eq!(codes_left, 10);
        assert_eq!(tables.decompress(&[2], &mut codes_left), None);
        assert_eq!(codes_left, 0);
    }

    /// The allowance grows with the text, so that it never stops an honest book.
    #[test]
    fn long_huffman_books_have_enough_codes() {
        let phrases = [(b"ab".as_slice(), true), (b"", true), (&[0; 9], false)];
        let codec = TextCodec::Huffman(byte_codes(&phrases));
        let join = |record: &[u8], count| {
            let records = std::iter::repeat_n(record, count);
            join_text_records(records, &codec, usize::MAX, 1_000)
        };
        // As many bytes a code as in the most awkward of real books.
        assert_eq!(join(&[0; 900], 5_000).unwrap().len(), 2 * 900 * 5_000);
        // A little that is wasted comes out of the free codes.
        assert_eq!(join(&[2; 9], 100).unwrap().len(), 2 * 9 * 9 * 100);
        assert!(join(&[2; 9], 110).is_none());
        // No text earns nothing.
        assert!(join(&[1; 900], 1).is_some());
        assert!(join(&[1; 900], 2).is_none());
    }

    #[test]
    fn huffman_phrases_nest_up_to_the_limit() {
        let codes: Vec<u8> = (0..=u8::MAX).collect();
        let mut phrases = vec![(b"x".as_slice(), true)];
        phrases.extend(codes.chunks(1).take(100).map(|code| (code, false)));
        let tables = byte_codes(&phrases);
        let depth = MAX_HUFFMAN_DEPTH as u8;
        let decompress = |data: &[u8]| tables.decompress(data, &mut { FREE_CODES }).unwrap();
        assert_eq!(decompress(&[0, depth, 0]), b"xxx");
        assert_eq!(decompress(&[0, depth + 1, 0]), b"x");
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

    const PAGE: &str = "<html><body><p>Text</p></body></html>";

    fn container(root: &str) -> String {
        format!(r#"<container><rootfiles><rootfile full-path="{root}"/></rootfiles></container>"#)
    }

    fn package(manifest: &str, spine: &str) -> String {
        format!(
            r#"<package version="2.0"><metadata/><manifest>{manifest}</manifest><spine toc="ncx">{spine}</spine></package>"#
        )
    }

    fn open_files(files: &[(&str, &str)], limits: &Limits) -> Result<Book, BookError> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default();
        for (name, text) in files {
            zip.start_file(*name, options).unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("book.epub");
        std::fs::write(&path, zip.finish().unwrap().into_inner()).unwrap();
        on_loader_thread(|| open_with(&path, limits))
    }

    /// Open a book with these files in `OEBPS/`, listed as `f0`, `f1` and so
    /// on, with every page in the spine.
    fn open_listed(files: &[(&str, &str)], limits: &Limits) -> Result<Book, BookError> {
        let mut manifest = String::new();
        let mut spine = String::new();
        for (i, (name, _)) in files.iter().enumerate() {
            let mime = if name.ends_with(".png") {
                "image/png"
            } else {
                spine += &format!(r#"<itemref idref="f{i}"/>"#);
                "application/xhtml+xml"
            };
            manifest += &format!(r#"<item id="f{i}" href="{name}" media-type="{mime}"/>"#);
        }
        let container = container("OEBPS/c.opf");
        let package = package(&manifest, &spine);
        let names: Vec<String> = files.iter().map(|(n, _)| format!("OEBPS/{n}")).collect();
        let mut all = vec![
            ("META-INF/container.xml", container.as_str()),
            ("OEBPS/c.opf", package.as_str()),
        ];
        all.extend(
            names
                .iter()
                .zip(files)
                .map(|(n, (_, text))| (n.as_str(), *text)),
        );
        open_files(&all, limits)
    }

    fn is_too_large(result: Result<Book, BookError>) -> bool {
        matches!(result, Err(BookError::Unsupported(reason)) if reason.contains("too large"))
    }

    #[test]
    fn a_panic_while_loading_is_an_error() {
        let result: Result<(), _> = on_loader_thread(|| panic!("expected by this test"));
        assert!(matches!(result, Err(BookError::Parse(_))));
    }

    #[test]
    fn package_file_must_be_named_and_present() {
        for root in ["", "/", "gone.opf"] {
            let files = [("META-INF/container.xml", &*container(root))];
            match open_files(&files, &LIMITS) {
                Err(BookError::Parse(reason)) => {
                    assert!(reason.starts_with("the package file is"), "{reason}");
                }
                other => panic!("{root:?}: {other:?}"),
            }
        }
        assert!(open_files(&[("a", "b")], &LIMITS).is_err());
    }

    #[test]
    fn unpacked_bytes_are_limited() {
        let long = format!("<html><body><p>{}</p></body></html>", "a".repeat(5_000));
        let files = [("a.xhtml", long.as_str()), ("b.xhtml", long.as_str())];
        assert_eq!(open_listed(&files, &LIMITS).unwrap().chapters.len(), 2);
        for limits in [
            Limits {
                entry_bytes: 4_000,
                ..LIMITS
            },
            Limits {
                total_bytes: 9_000,
                ..LIMITS
            },
            Limits {
                text_bytes: 9_000,
                ..LIMITS
            },
            Limits {
                package_bytes: 100,
                ..LIMITS
            },
            Limits {
                entries: 3,
                ..LIMITS
            },
        ] {
            assert!(is_too_large(open_listed(&files, &limits)));
        }
    }

    #[test]
    fn a_picture_past_the_limit_is_not_shown() {
        let image = "x".repeat(1_000);
        let files = [
            ("a.xhtml", PAGE),
            ("1.png", image.as_str()),
            ("2.png", "small"),
        ];
        let limits = Limits {
            picture_bytes: 999,
            // Pictures do not count towards opening the book.
            total_bytes: 1_100,
            ..LIMITS
        };
        let book = open_listed(&files, &limits).unwrap();
        assert_eq!(book.assets.len(), 2);
        assert_eq!(book.assets.get("OEBPS/1.png"), None);
        assert_eq!(
            book.assets.get("OEBPS/2.png").as_deref(),
            Some(&b"small"[..])
        );
    }

    #[test]
    fn pictures_can_be_read_in_part() {
        let pictures = [("a".to_owned(), vec![7; 100])];
        let assets: Assets = pictures.into_iter().collect();
        let mut spent = 0;
        assert_eq!(assets.read("a", 10, &mut spent).unwrap().len(), 10);
        // The one byte more that shows there is a rest.
        assert_eq!(spent, 11);
        assert_eq!(assets.read("a", 100, &mut spent).unwrap().len(), 100);
        assert_eq!(spent, 111);
        // From memory now.
        assert_eq!(assets.get("a").unwrap().len(), 100);
        assets.read("a", 10, &mut spent).unwrap();
        assert_eq!(spent, 111);
        assert_eq!(assets.get("b"), None);
    }

    #[test]
    fn a_book_file_that_fails_is_opened_again() {
        let stored = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored);
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for name in ["a", "b", "damaged"] {
            zip.start_file(name, stored).unwrap();
            zip.write_all(name.repeat(50).as_bytes()).unwrap();
        }
        let mut whole = zip.finish().unwrap().into_inner();
        let damaged = whole.windows(14).position(|w| w == b"damageddamaged");
        // The first one is the name.
        whole[damaged.unwrap() + 7] = b'x';

        for is_epub in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("book");
            std::fs::write(&path, &whole).unwrap();
            let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
            let file = BookFile::open(&path).unwrap();
            let (source, positions) = if is_epub {
                let reader = BufReader::new(Arc::clone(&file.file));
                let zip = ZipArchive::new(reader).unwrap();
                (Source::Epub(zip, file), [0, 1, 2])
            } else {
                (Source::Mobi(file), [0, 1, whole.len() as u64])
            };
            let names = ["a", "b", "damaged"].into_iter().zip(positions);
            let names = names.map(|(name, position)| {
                let size = 50;
                (name.to_owned(), Picture { position, size })
            });
            let assets = Assets::new(names.collect(), source, &LIMITS);
            let read = |key| {
                assets
                    .read(key, usize::MAX, &mut 0)
                    .map(|bytes| bytes.len())
            };

            // Damage is told apart, whether or not the file had to be opened.
            assert_eq!(read("damaged"), Err(PictureError::Refused));

            // A handle that can only be written to stands in for a dead one.
            let break_handle = || {
                let dead = Arc::new(File::options().write(true).open(&path).unwrap());
                match &mut assets.store().source {
                    Source::Epub(zip, file) => {
                        // SAFETY: the metadata is from the same file.
                        *zip = unsafe {
                            ZipArchive::unsafe_new_with_metadata(
                                BufReader::new(Arc::clone(&dead)),
                                zip.metadata(),
                            )
                        };
                        file.file = dead;
                    }
                    Source::Mobi(file) => file.file = dead,
                    Source::Memory(_) => unreachable!(),
                }
            };
            break_handle();
            assert_eq!(read("a"), Ok(50));

            // Another file in its place is left alone, even if it could be read.
            let put_back = |time| {
                let file = File::options().write(true).open(&path).unwrap();
                file.set_modified(time).unwrap();
            };
            break_handle();
            put_back(modified + std::time::Duration::from_secs(60));
            assert_eq!(read("b"), Err(PictureError::FileGone));
            assert_eq!(read("a"), Ok(50), "still in memory");
            std::fs::remove_file(&path).unwrap();
            assert_eq!(read("b"), Err(PictureError::FileGone));

            std::fs::write(&path, &whole).unwrap();
            put_back(modified);
            assert_eq!(read("b"), Ok(50));
        }
    }

    #[test]
    fn a_wrong_declared_size_does_not_lift_the_limit() {
        let limits = Limits {
            picture_bytes: 50,
            ..LIMITS
        };
        let picture = Picture {
            position: 0,
            size: 1,
        };
        let names = HashMap::from([("a".to_owned(), picture)]);
        let assets = Assets::new(names, Source::Memory(vec![Ok(vec![7; 100])]), &limits);
        let mut spent = 0;
        assert_eq!(
            assets.read("a", usize::MAX, &mut spent),
            Err(PictureError::Refused)
        );
        assert_eq!(spent, 51);
    }

    #[test]
    fn the_picture_cache_stays_within_its_budget() {
        let mut cache = PictureCache::default();
        let picture: Arc<[u8]> = vec![0; PICTURE_CACHE_BYTES / 4].into();
        for position in 0..4 {
            cache.insert(position, &picture);
        }
        // Used last, so the second one makes room.
        assert!(cache.get(0).is_some());
        cache.insert(4, &picture);
        assert!(cache.bytes <= PICTURE_CACHE_BYTES);
        let kept = [0, 1, 2, 3, 4].map(|position| cache.get(position).is_some());
        assert_eq!(kept, [true, false, true, true, true]);

        cache.insert(5, &vec![0; PICTURE_CACHE_BYTES + 1].into());
        assert!(cache.get(5).is_none());
        assert!(cache.get(0).is_some());
    }

    #[test]
    fn chapters_are_limited_and_not_repeated() {
        let files = [("a.xhtml", PAGE), ("b.xhtml", PAGE), ("c.xhtml", PAGE)];
        let limits = Limits {
            chapters: 2,
            ..LIMITS
        };
        assert_eq!(open_listed(&files, &limits).unwrap().chapters.len(), 2);

        let manifest = r#"<item id="a" href="a.xhtml" media-type="application/xhtml+xml"/>
            <item id="b" href="a.xhtml" media-type="application/xhtml+xml"/>"#;
        let spine = r#"<itemref idref="a"/><itemref idref="a"/><itemref idref="b"/>"#;
        let files = [
            ("META-INF/container.xml", &*container("c.opf")),
            ("c.opf", &*package(manifest, spine)),
            ("a.xhtml", PAGE),
        ];
        assert_eq!(
            open_files(&files, &LIMITS).unwrap().chapter_paths,
            ["a.xhtml"]
        );
    }

    fn package_check(text: &str) -> Result<(), BookError> {
        check_markup(text, Markup::Package)
    }

    #[test]
    fn package_nesting_is_limited() {
        let nested = |n: usize| format!("{}{}", "<a>".repeat(n), "</a>".repeat(n));
        assert!(package_check(&nested(MAX_PACKAGE_DEPTH)).is_ok());
        assert!(package_check(&nested(MAX_PACKAGE_DEPTH + 1)).is_err());
        assert!(package_check(&"<a b='>'/><c></c>".repeat(500)).is_ok());
        // None of these hide the nesting.
        for tag in [
            "<a b='</a>'>",
            "<a b=\"/\">",
            "<a><!--></a>-->",
            "<a><![CDATA[</a>]]>",
            "<p>",
            "<br>",
        ] {
            assert!(package_check(&tag.repeat(500)).is_err(), "{tag}");
        }
        // Tags inside comments and the like do not count.
        for text in ["<!--<a>-->", "<![CDATA[<a>]]>", "<?x <a>?>"] {
            assert!(package_check(&text.repeat(500)).is_ok(), "{text}");
        }
    }

    #[test]
    fn package_files_may_not_define_entities() {
        let plain = r#"<!DOCTYPE ncx PUBLIC "-//NISO//DTD ncx 2005-1//EN" "ncx-2005-1.dtd"><ncx/>"#;
        assert!(package_check(plain).is_ok());
        let subset = r#"<!DOCTYPE ncx [<!ENTITY a "<b><b><b>">]><ncx>&a;</ncx>"#;
        assert!(package_check(subset).is_err());
    }

    #[test]
    fn package_elements_and_namespaces_are_limited() {
        assert!(package_check(&"<a/>".repeat(MAX_PACKAGE_ELEMENTS)).is_ok());
        assert!(package_check(&"<a/>".repeat(MAX_PACKAGE_ELEMENTS + 1)).is_err());
        let long = "x".repeat(MAX_NAMESPACE_BYTES / 1_000);
        let children = "<b/>".repeat(1_000);
        assert!(package_check(&format!("<a xmlns='{long}'>{children}</a>")).is_err());
        assert!(package_check(&format!("<a title='{long}'>{children}</a>")).is_ok());
    }

    #[test]
    fn nav_nesting_ignores_tags_html_leaves_open() {
        let check = |text: String| check_markup(&text, Markup::Nav);
        assert!(check("<p>one<br>two<img src='a'>".repeat(5_000)).is_ok());
        assert!(check("<div><p>text</div>".repeat(5_000)).is_ok());
        assert!(check("1 < 2 ".repeat(5_000)).is_ok());
        assert!(check("<a id='x'/>".repeat(5_000)).is_err());
        assert!(check("<div>".repeat(MAX_MARKUP_DEPTH + 1)).is_err());
    }

    #[test]
    fn package_files_in_utf_16_are_checked_too() {
        let text = "<a>".repeat(MAX_PACKAGE_DEPTH + 1);
        let mut bytes = vec![0xFF, 0xFE];
        bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        assert!(checked_xml(bytes.clone()).is_err());
        // Without its mark it is not read at all.
        assert!(checked_xml(bytes.split_off(2)).unwrap().is_none());
        assert!(checked_xml(Vec::new()).unwrap().is_none());
    }

    #[test]
    fn labels_are_shortened_between_characters() {
        let exact = "ā".repeat(MAX_LABEL_CHARS);
        assert_eq!(shorten(exact.clone()), exact);
        let short = shorten(exact + "ā");
        assert_eq!(short.chars().count(), MAX_LABEL_CHARS);
        assert!(short.ends_with("ā…"));
        let heading = format!("<h1>{}</h1>", "&amp;".repeat(5_000));
        assert_eq!(
            first_heading(&heading).unwrap().chars().count(),
            MAX_LABEL_CHARS
        );
    }

    #[test]
    fn find_chapter_falls_back_to_suffix_then_file_name() {
        let paths = ["a/x.xhtml", "b/c/x.xhtml", "d/c/x.xhtml"].map(str::to_owned);
        let index = ChapterIndex::new(&paths);
        assert_eq!(index.find("c/x.xhtml"), Some(1));
        assert_eq!(index.find("gone/x.xhtml"), Some(0));
        assert_eq!(index.find("x.xhtml"), Some(0));
        assert_eq!(index.find("y.xhtml"), None);
    }

    #[test]
    fn mobi_split_stops_at_the_limit() {
        let chapters = split_mobi_chapters("a<mbp:pagebreak/>b<mbp:pagebreak/>c", 2);
        assert_eq!(chapters.len(), 2);
        assert_eq!(chapters[1].html, "b<mbp:pagebreak/>c");
    }

    #[test]
    fn fragments_are_decoded_and_limited() {
        assert_eq!(fragment("a.xhtml#n%C4%81"), Some("nā".to_owned()));
        assert_eq!(fragment("#a#b"), Some("a#b".to_owned()));
        for href in ["a.xhtml", "a.xhtml#", ""] {
            assert_eq!(fragment(href), None);
        }
        assert!(fragment(&format!("#{}", "x".repeat(MAX_ID_LEN))).is_some());
        assert_eq!(fragment(&format!("#{}", "x".repeat(MAX_ID_LEN + 1))), None);
    }

    fn anchored(text: &[u8], max_chapters: usize) -> String {
        let out = anchor_mobi_links(text.to_vec(), max_chapters);
        String::from_utf8(out).expect("characters stay whole")
    }

    #[test]
    fn mobi_positions_become_anchors() {
        let span = |target| format!("<span id=\"filepos{target}\"></span>");
        for (target, before, after) in [
            // At a tag, inside it, in the text and inside a character.
            (20, "", "<p>aoāo</p>"),
            (22, "", "<p>aoāo</p>"),
            (24, "<p>a", "oāo</p>"),
            (26, "<p>ao", "āo</p>"),
            (28, "<p>aoāo", "</p>"),
        ] {
            let text = format!("<a filepos={target:03}>x</a><p>aoāo</p>");
            let link = format!("<a href=\"section-1#filepos{target}\">x</a>");
            let expected = format!("{link}{before}{}{after}", span(target));
            assert_eq!(anchored(text.as_bytes(), 9), expected);
        }

        // Quoted, in capitals, repeated, and at the start of the text.
        let text = "<p><A class=x FILEPOS=\"0\">x</A><a filepos='000' id=y>y</a>";
        let expected = format!(
            "{}<p><A class=x href=\"section-1#filepos0\">x</A><a href=\"section-1#filepos0\" id=y>y</a>",
            span(0)
        );
        assert_eq!(anchored(text.as_bytes(), 9), expected);
    }

    #[test]
    fn mobi_positions_that_make_no_sense_are_left_alone() {
        for text in [
            "<a filepos=9999>x</a>",
            "<a filepos=>x</a>",
            "<a filepos=99999999999999999999999>x</a>",
            "<a filepos=-1>x</a>",
            "<b filepos=0>x</b>",
            "<a xfilepos=0>x</a>",
            "filepos=0 < 1",
            "<a",
            "<",
            "",
        ] {
            assert_eq!(anchored(text.as_bytes(), 9), text);
        }
        // Unfinished markup must not panic, wherever it stops.
        let text = b"<a filepos='3'>x</a>\xC4\x81<mbp:pagebreak/>\x80<a filepos=\"21\" ";
        for end in 0..text.len() {
            let _ = anchor_mobi_links(text[..end].to_vec(), 2);
        }
    }

    #[test]
    fn mobi_links_name_the_section_of_their_target() {
        let text =
            "<a filepos=060><a filepos=077><a filepos=062>a<mbp:pagebreak/>b<mbp:pagebreak/>c";
        assert_eq!(text.find(">b<"), Some(61));
        for (max, sections) in [(9, [2, 3, 2]), (2, [2, 2, 2]), (1, [1, 1, 1])] {
            let html = anchored(text.as_bytes(), max);
            let chapters = split_mobi_chapters(&html, max);
            for (section, target) in sections.into_iter().zip([60, 77, 62]) {
                assert!(html.contains(&format!("\"section-{section}#filepos{target}\"")));
                let id = format!("id=\"filepos{target}\"");
                assert!(chapters[section - 1].html.contains(&id), "{max} {target}");
            }
        }
    }

    #[test]
    fn mobi_positions_are_limited_and_quick() {
        let links: String = (0..MAX_MOBI_TARGETS + 50)
            .map(|i| format!("<a filepos={i:010}>x</a>"))
            .collect();
        let html = anchored(links.as_bytes(), 9);
        assert_eq!(html.matches("<span id=").count(), MAX_MOBI_TARGETS);
        assert_eq!(html.matches("href=").count(), MAX_MOBI_TARGETS);

        // Quadratic work on inputs of this size would take minutes.
        for unit in ["<", "<a ", "<a filepos=", "<a filepos=9>", "\u{81}"] {
            let text = format!("<a filepos=90000>{}", unit.repeat(500_000));
            let _ = anchor_mobi_links(text.into_bytes(), 9);
        }
    }
}
