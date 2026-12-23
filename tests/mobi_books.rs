//! MOBI tests on generated files laid out like real ones: headers in record 0,
//! text in the records after it, then images with other records between them.

use std::path::Path;

use epub_reader::book::{self, Book, BookError};

const TITLE: &str = "Fixture MOBI Book";
const NONE: u32 = 0xFFFF_FFFF;
const PNG: &[u8] = b"\x89PNG\r\n\x1a\nfirst";
const JPEG: &[u8] = b"\xFF\xD8\xFF\xE0second";
/// Offset of the first entry in the record table.
const TABLE: usize = 78;

struct Fixture {
    compression: u16,
    encoding: u32,
    /// Flags for the extra data that follows the text in each record.
    extra_flags: u16,
    /// Text records as stored, extra data included.
    text: Vec<Vec<u8>>,
    /// Records from the first image record onwards.
    images: Vec<Vec<u8>>,
    cover_offset: Option<u32>,
}

impl Default for Fixture {
    fn default() -> Self {
        Fixture {
            compression: 1,
            encoding: 65001,
            extra_flags: 0,
            text: vec![b"<html><body><h1>One</h1><p>Text</p></body></html>".to_vec()],
            images: Vec::new(),
            cover_offset: None,
        }
    }
}

impl Fixture {
    fn build(&self) -> Vec<u8> {
        let text_records = self.text.len() as u32;
        let mut exth = Vec::new();
        if let Some(offset) = self.cover_offset {
            exth.extend(b"EXTH");
            for value in [24u32, 1, 201, 12, offset] {
                exth.extend(value.to_be_bytes());
            }
        }

        // PalmDOC header (16 bytes), then a 232-byte MOBI header.
        let mut header = vec![0u8; 248];
        let mut put = |at: usize, value: &[u8]| {
            header[at..at + value.len()].copy_from_slice(value);
        };
        put(0, &self.compression.to_be_bytes());
        put(8, &(text_records as u16).to_be_bytes());
        put(10, &4096u16.to_be_bytes());
        put(16, b"MOBI");
        put(20, &232u32.to_be_bytes());
        put(24, &2u32.to_be_bytes());
        put(28, &self.encoding.to_be_bytes());
        put(36, &6u32.to_be_bytes());
        // One index record sits between the text and the images.
        put(80, &(text_records + 1).to_be_bytes());
        put(84, &(248 + exth.len() as u32).to_be_bytes());
        put(88, &(TITLE.len() as u32).to_be_bytes());
        put(108, &(text_records + 2).to_be_bytes());
        if self.cover_offset.is_some() {
            put(128, &0x40u32.to_be_bytes());
        }
        put(168, &NONE.to_be_bytes());
        put(192, &1u16.to_be_bytes());
        put(242, &self.extra_flags.to_be_bytes());
        put(244, &NONE.to_be_bytes());
        header.extend(exth);
        header.extend(TITLE.as_bytes());

        let mut records = vec![header];
        records.extend(self.text.iter().cloned());
        records.push(b"INDX index".to_vec());
        records.extend(self.images.iter().cloned());

        let mut file = vec![0u8; 60];
        file.extend(b"BOOKMOBI");
        file.extend([0u8; 8]);
        file.extend((records.len() as u16).to_be_bytes());
        let mut offset = TABLE + records.len() * 8 + 2;
        for (i, record) in records.iter().enumerate() {
            file.extend((offset as u32).to_be_bytes());
            file.extend((i as u32).to_be_bytes());
            offset += record.len();
        }
        file.extend([0u8; 2]);
        file.extend(records.concat());
        file
    }

    fn open(&self) -> Book {
        open_bytes(&self.build()).expect("book opens")
    }
}

fn open_bytes(bytes: &[u8]) -> Result<Book, BookError> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fixture.mobi");
    std::fs::write(&path, bytes).unwrap();
    book::open(Path::new(&path))
}

/// Start of record 0 in a built file.
fn record0(file: &[u8]) -> usize {
    u32::from_be_bytes(file[TABLE..TABLE + 4].try_into().unwrap()) as usize
}

fn asset<'a>(book: &'a Book, key: &str) -> Option<&'a [u8]> {
    book.assets.get(key).map(Vec::as_slice)
}

fn image_records() -> Vec<Vec<u8>> {
    vec![PNG.to_vec(), b"FONT not an image".to_vec(), JPEG.to_vec()]
}

#[test]
fn images_are_keyed_by_position_from_the_first_image_record() {
    let book = Fixture {
        images: image_records(),
        ..Fixture::default()
    }
    .open();
    assert_eq!(asset(&book, "recindex:000001"), Some(PNG));
    assert_eq!(asset(&book, "recindex:000002"), None);
    assert_eq!(asset(&book, "recindex:000003"), Some(JPEG));
    assert_eq!(asset(&book, "cover:__"), Some(PNG));
    assert_eq!(book.assets.len(), 3);
}

/// The crate leaves index records out of its image list, which would shift
/// every later number.
#[test]
fn index_records_between_images_use_up_a_number() {
    let book = Fixture {
        images: vec![b"RESC data".to_vec(), PNG.to_vec(), JPEG.to_vec()],
        ..Fixture::default()
    }
    .open();
    assert_eq!(asset(&book, "recindex:000001"), None);
    assert_eq!(asset(&book, "recindex:000002"), Some(PNG));
    assert_eq!(asset(&book, "recindex:000003"), Some(JPEG));
    assert_eq!(asset(&book, "cover:__"), Some(PNG));
}

#[test]
fn cover_follows_the_metadata() {
    for (offset, expected) in [(2, JPEG), (1, PNG), (NONE, PNG)] {
        let book = Fixture {
            images: image_records(),
            cover_offset: Some(offset),
            ..Fixture::default()
        }
        .open();
        assert_eq!(asset(&book, "cover:__"), Some(expected), "{offset}");
    }
}

#[test]
fn characters_split_across_records_are_joined() {
    let text = "<html><body><p>Kia ora, wāhine 日本</p></body></html>";
    let bytes = text.as_bytes();
    for split in 1..bytes.len() {
        let book = Fixture {
            text: vec![bytes[..split].to_vec(), bytes[split..].to_vec()],
            ..Fixture::default()
        }
        .open();
        assert_eq!(book.chapters[0].html, text, "split at {split}");
    }
}

#[test]
fn trailing_entries_are_not_shown_as_text() {
    let text = "<html><body><p>wāhine</p></body></html>";
    let split = text.find('ā').unwrap() + 1;
    let (first, second) = text.as_bytes().split_at(split);
    // The rest of the split character with its size, then one sized entry.
    let first = [first, &second[..1], b"\x01", b"junk\x85"].concat();
    let second = [second, b"\x00", b"\x81"].concat();
    let book = Fixture {
        extra_flags: 0b11,
        text: vec![first, second],
        ..Fixture::default()
    }
    .open();
    assert_eq!(book.chapters[0].html, text);
}

#[test]
fn trailing_entries_are_removed_from_palmdoc_records() {
    let book = Fixture {
        compression: 2,
        extra_flags: 0b11,
        text: vec![
            b"<html><body><p>one\x00junk\x85".to_vec(),
            b" two</p></body></html>\x00\x81".to_vec(),
        ],
        ..Fixture::default()
    }
    .open();
    assert_eq!(
        book.chapters[0].html,
        "<html><body><p>one two</p></body></html>"
    );
}

#[test]
fn windows_1252_text_is_decoded() {
    let book = Fixture {
        encoding: 1252,
        text: vec![b"<p>caf\xE9 ".to_vec(), b"\x93quoted\x94</p>".to_vec()],
        ..Fixture::default()
    }
    .open();
    assert_eq!(book.chapters[0].html, "<p>café “quoted”</p>");
}

#[test]
fn contents_labels_decode_entities() {
    let book = Fixture {
        text: vec![b"<html><h1>Tom &amp; Jerry</h1><p>Text</p></html>".to_vec()],
        ..Fixture::default()
    }
    .open();
    assert_eq!(book.toc[0].label, "Tom & Jerry");
}

#[test]
fn truncated_files_do_not_panic() {
    let file = Fixture {
        images: image_records(),
        cover_offset: Some(2),
        ..Fixture::default()
    }
    .build();
    for len in 0..file.len() {
        let _ = open_bytes(&file[..len]);
    }
    // Only the last image is cut short, so the text is still readable.
    assert!(open_bytes(&file[..file.len() - 3]).is_ok());
}

#[test]
fn nonsensical_headers_do_not_panic() {
    for compression in [1, 2] {
        let file = Fixture {
            compression,
            extra_flags: 0b11,
            images: image_records(),
            cover_offset: Some(2),
            ..Fixture::default()
        }
        .build();
        let start = record0(&file);
        for at in (76..start + 280).step_by(2) {
            for value in [[0u8, 0], [0, 1], [0x7F, 0xFF], [0xFF, 0xFF]] {
                let mut damaged = file.clone();
                damaged[at..at + 2].copy_from_slice(&value);
                let _ = open_bytes(&damaged);
            }
        }
    }
}

#[test]
fn unusable_record_tables_are_rejected() {
    let file = Fixture::default().build();
    let mut descending = file.clone();
    descending[TABLE + 8..TABLE + 12].copy_from_slice(&1u32.to_be_bytes());
    assert!(open_bytes(&descending).is_err());

    let mut inside_table = file.clone();
    inside_table[TABLE..TABLE + 4].copy_from_slice(&4u32.to_be_bytes());
    assert!(open_bytes(&inside_table).is_err());

    let mut full_table = file;
    full_table[76..78].copy_from_slice(&u16::MAX.to_be_bytes());
    full_table.resize(TABLE + usize::from(u16::MAX) * 8 + 512, 0);
    assert!(open_bytes(&full_table).is_err());
}

#[test]
fn huffman_compression_is_reported_as_unsupported() {
    let book = Fixture {
        compression: 17480,
        ..Fixture::default()
    };
    match open_bytes(&book.build()) {
        Err(BookError::Unsupported(reason)) => assert!(reason.contains("Huffman"), "{reason}"),
        other => panic!("unexpected result: {other:?}"),
    }
}

/// Store bytes as PalmDOC literal runs, which any byte value can use.
fn palmdoc_literals(bytes: &[u8]) -> Vec<u8> {
    bytes
        .chunks(8)
        .flat_map(|run| [&[run.len() as u8], run].concat())
        .collect()
}

#[test]
fn characters_split_across_palmdoc_records_are_joined() {
    let text = "<html><body><p>Kia ora, wāhine 日本</p></body></html>";
    let bytes = text.as_bytes();
    for split in 1..bytes.len() {
        let book = Fixture {
            compression: 2,
            text: vec![
                palmdoc_literals(&bytes[..split]),
                palmdoc_literals(&bytes[split..]),
            ],
            ..Fixture::default()
        }
        .open();
        assert_eq!(book.chapters[0].html, text, "split at {split}");
    }
}

#[test]
fn palmdoc_back_references_keep_the_rest_of_the_record() {
    let book = Fixture {
        compression: 2,
        text: vec![b"<p>abc\x80\x18 -\x80\x0F tail</p>".to_vec()],
        ..Fixture::default()
    }
    .open();
    assert_eq!(book.chapters[0].html, "<p>abcabc ----------- tail</p>");
}

/// Headers shorter than 0xE4 bytes, or older than version 5, have no flags.
#[test]
fn flags_are_not_read_from_old_headers() {
    // The last two bytes are extra data only if the flags are read.
    let text = "<html><body><p>plain text</p></body></html>\0\u{1}";
    let file = Fixture {
        extra_flags: 0b1,
        text: vec![text.as_bytes().to_vec()],
        ..Fixture::default()
    }
    .build();
    let start = record0(&file);
    // The crate cannot read short headers, so look at the file it is given.
    let keeps_text = |length: u32, version: u32| {
        let mut file = file.clone();
        file[start + 20..start + 24].copy_from_slice(&length.to_be_bytes());
        file[start + 36..start + 40].copy_from_slice(&version.to_be_bytes());
        let patched = book::patch_mobi_records(&file).expect("records are readable");
        patched.windows(text.len()).any(|w| w == text.as_bytes())
    };
    assert!(keeps_text(0xE3, 6));
    assert!(keeps_text(232, 4));
    assert!(!keeps_text(0xE4, 5));
}

/// Record 0 may end before the flags.
#[test]
fn a_short_first_record_has_no_flags() {
    let file = Fixture::default().build();
    let start = record0(&file);
    let mut short = file[..start + 240].to_vec();
    short[start + 20..start + 24].copy_from_slice(&0xE4u32.to_be_bytes());
    short[76..78].copy_from_slice(&1u16.to_be_bytes());
    assert!(book::patch_mobi_records(&short).is_some());
}

#[test]
fn long_titles_and_labels_are_shortened() {
    let heading = "a".repeat(10_000);
    let book = Fixture {
        text: vec![format!("<h1>{heading}</h1>").into_bytes()],
        ..Fixture::default()
    }
    .open();
    assert_eq!(book.toc[0].label.chars().count(), 300);

    let mut file = Fixture::default().build();
    let start = record0(&file);
    // Make the title run on into the text.
    file.extend([b'a'; 2_000]);
    file[start + 88..start + 92].copy_from_slice(&1_000u32.to_be_bytes());
    let book = open_bytes(&file).expect("book opens");
    assert_eq!(book.title.chars().count(), 300);
}

/// Positions count the bytes in the file, before the text is decoded.
#[test]
fn links_by_position_lead_to_the_right_section() {
    for encoding in [65001, 1252] {
        let encode = |text: &str| match encoding {
            65001 => text.as_bytes().to_vec(),
            _ => text.chars().map(|c| c as u8).collect(),
        };
        let link = |target: usize| format!("<a filepos={target:010}>note</a>");
        let before = |target| {
            encode(&format!(
                "<h1>One</h1><p>café {}</p><mbp:pagebreak/><h1>Two</h1><p>résumé</p>",
                link(target)
            ))
        };
        let target = before(0).len();
        let text = [before(target), encode("<p>The note</p>")].concat();

        // Split into two records, which positions do not count.
        let (first, second) = text.split_at(20);
        let book = Fixture {
            encoding,
            text: vec![first.to_vec(), second.to_vec()],
            ..Fixture::default()
        }
        .open();
        assert_eq!(book.chapter_paths, ["section-1", "section-2"]);
        let link = format!("<a href=\"section-2#filepos{target}\">note</a>");
        assert_eq!(
            book.chapters[0].html,
            format!("<h1>One</h1><p>café {link}</p>")
        );
        let anchor = format!("<span id=\"filepos{target}\"></span>");
        assert_eq!(
            book.chapters[1].html,
            format!("<h1>Two</h1><p>résumé</p>{anchor}<p>The note</p>")
        );
        assert_eq!(book.toc[1].label, "Two");
    }
}
