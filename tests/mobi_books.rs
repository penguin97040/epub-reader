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
    /// `HUFF` and `CDIC` records, stored after the images.
    huffman: Vec<Vec<u8>>,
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
            huffman: Vec::new(),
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
        if !self.huffman.is_empty() {
            let first = text_records + 2 + self.images.len() as u32;
            put(112, &first.to_be_bytes());
            put(116, &(self.huffman.len() as u32).to_be_bytes());
        }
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
        records.extend(self.huffman.iter().cloned());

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

fn asset(book: &Book, key: &str) -> Option<Vec<u8>> {
    book.assets.get(key).map(|bytes| bytes.to_vec())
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
    assert_eq!(asset(&book, "recindex:000001").as_deref(), Some(PNG));
    assert_eq!(asset(&book, "recindex:000002").as_deref(), None);
    assert_eq!(asset(&book, "recindex:000003").as_deref(), Some(JPEG));
    assert_eq!(asset(&book, "cover:__").as_deref(), Some(PNG));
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
    assert_eq!(asset(&book, "recindex:000001").as_deref(), None);
    assert_eq!(asset(&book, "recindex:000002").as_deref(), Some(PNG));
    assert_eq!(asset(&book, "recindex:000003").as_deref(), Some(JPEG));
    assert_eq!(asset(&book, "cover:__").as_deref(), Some(PNG));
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
        assert_eq!(
            asset(&book, "cover:__").as_deref(),
            Some(expected),
            "{offset}"
        );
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
    for compression in [1, 2, 17480] {
        let file = Fixture {
            compression,
            huffman: byte_tables(&[]),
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

/// A phrase for a Huffman code: its bytes, and whether they are text rather
/// than more codes.
type Phrase = (Vec<u8>, bool);

/// A `HUFF` record. `prefixes` gives the length, the flag for a complete entry
/// and the highest code for each first byte; `lengths` gives the lowest and
/// highest code of each length from 1 to 32.
fn huff_record(
    prefixes: impl Fn(u8) -> (u32, bool, u32),
    lengths: impl Fn(u32) -> (u32, u32),
) -> Vec<u8> {
    let mut record = b"HUFF".to_vec();
    for value in [24u32, 24, 24 + 1024, 0, 0] {
        record.extend(value.to_be_bytes());
    }
    for byte in 0..=255 {
        let (length, complete, highest) = prefixes(byte);
        let entry = highest << 8 | u32::from(complete) << 7 | length;
        record.extend(entry.to_be_bytes());
    }
    for length in 1..=32 {
        let (lowest, highest) = lengths(length);
        record.extend(lowest.to_be_bytes());
        record.extend(highest.to_be_bytes());
    }
    record
}

/// `CDIC` records that hold two to the power of `bits` phrases each.
fn cdic_records(phrases: &[Phrase], bits: u32) -> Vec<Vec<u8>> {
    let records = phrases.chunks(1 << bits).map(|chunk| {
        let mut record = b"CDIC".to_vec();
        for value in [16, phrases.len() as u32, bits] {
            record.extend(value.to_be_bytes());
        }
        let mut body = Vec::new();
        for (data, literal) in chunk {
            record.extend(((chunk.len() * 2 + body.len()) as u16).to_be_bytes());
            let size = data.len() as u16 | u16::from(*literal) << 15;
            body.extend(size.to_be_bytes());
            body.extend(data);
        }
        record.extend(body);
        record
    });
    records.collect()
}

/// Tables in which every code is one byte and stands for itself, apart from
/// the bytes given other phrases.
fn byte_tables(special: &[(u8, Phrase)]) -> Vec<Vec<u8>> {
    // Codes count down as phrases count up.
    let mut phrases: Vec<Phrase> = (0..=255).rev().map(|byte| (vec![byte], true)).collect();
    for (code, phrase) in special {
        phrases[usize::from(255 - code)] = phrase.clone();
    }
    let huff = huff_record(|_| (8, true, 0xFF), |_| (0, 0));
    [vec![huff], cdic_records(&phrases, 6)].concat()
}

/// Tables in which every code is two bytes and counts down from 0xFFFF.
fn wide_tables(phrases: &[Phrase]) -> Vec<Vec<u8>> {
    let huff = huff_record(|_| (16, true, 0xFFFF), |_| (0, 0));
    [vec![huff], cdic_records(phrases, 10)].concat()
}

/// The code in `wide_tables` for a phrase.
fn wide_code(number: usize) -> [u8; 2] {
    (0xFFFF - number as u16).to_be_bytes()
}

fn huffman_book(huffman: Vec<Vec<u8>>, text: Vec<Vec<u8>>) -> Fixture {
    Fixture {
        compression: 17480,
        text,
        huffman,
        ..Fixture::default()
    }
}

#[test]
fn huffman_text_is_decoded() {
    let text = "<html><body><p>Kia ora, wāhine 日本</p></body></html>";
    let bytes = text.as_bytes();
    for split in 1..bytes.len() {
        let book = Fixture {
            images: image_records(),
            ..huffman_book(
                byte_tables(&[]),
                vec![bytes[..split].to_vec(), bytes[split..].to_vec()],
            )
        }
        .open();
        assert_eq!(book.chapters[0].html, text, "split at {split}");
        assert_eq!(asset(&book, "recindex:000003").as_deref(), Some(JPEG));
    }

    let book = Fixture {
        encoding: 1252,
        ..huffman_book(
            byte_tables(&[]),
            vec![b"<p>caf\xE9 \x93hi\x94</p>".to_vec()],
        )
    }
    .open();
    assert_eq!(book.chapters[0].html, "<p>café “hi”</p>");
}

#[test]
fn trailing_entries_are_removed_from_huffman_records() {
    let book = Fixture {
        extra_flags: 0b11,
        ..huffman_book(
            byte_tables(&[]),
            vec![b"<p>one\x00junk\x85".to_vec(), b" two</p>\x00\x81".to_vec()],
        )
    }
    .open();
    assert_eq!(book.chapters[0].html, "<p>one two</p>");
}

#[test]
fn huffman_phrases_can_hold_other_phrases() {
    let tables = byte_tables(&[
        (1, (b"<p>".to_vec(), true)),
        (2, (b"K\x03 ora".to_vec(), false)),
        (3, (b"i\x04".to_vec(), false)),
        (4, (b"a".to_vec(), true)),
    ]);
    let book = huffman_book(tables, vec![b"\x01\x02, \x02".to_vec(), b"!</p>".to_vec()]).open();
    assert_eq!(book.chapters[0].html, "<p>Kia ora, Kia ora!</p>");
}

/// The code in `mixed_tables` for a phrase, and its length. Phrases 0 to 127
/// count down from 0xFF, 128 to 191 from 0x1FF and the rest from 0x1BFF.
fn mixed_code(number: usize) -> (u32, u32) {
    match number as u32 {
        n @ 0..=127 => (0xFF - n, 8),
        n @ 128..=191 => (0x1FF + 128 - n, 10),
        n => (0x1BFF + 192 - n, 14),
    }
}

/// Tables with codes of 8, 10 and 14 bits.
fn mixed_tables(phrases: &[Phrase]) -> Vec<Vec<u8>> {
    let huff = huff_record(
        |byte| match byte {
            0x80.. => (8, true, 0xFF),
            _ => (9, false, 0),
        },
        |length| match length {
            // Unused lengths have a lowest code above every shorter prefix.
            1..=9 => (1 << (length - 1), 0),
            10 => (0x1C0, 0x1FF + 128),
            11..=13 => (0x1C0 << (length - 10), 0),
            14 => (0x1BC0, 0x1BFF + 192),
            _ => (0, 0),
        },
    );
    [vec![huff], cdic_records(phrases, 7)].concat()
}

/// Pack codes from the top bit down, and fill the last byte with zeros.
fn pack(codes: impl Iterator<Item = (u32, u32)>) -> Vec<u8> {
    let bits: Vec<u8> = codes
        .flat_map(|(code, length)| (0..length).rev().map(move |bit| (code >> bit & 1) as u8))
        .collect();
    bits.chunks(8)
        .map(|byte| {
            byte.iter()
                .enumerate()
                .fold(0, |sum, (i, bit)| sum | bit << (7 - i))
        })
        .collect()
}

#[test]
fn huffman_codes_can_be_longer_than_a_byte() {
    // Printable characters are spread over all three lengths.
    let byte_of = |number: usize| (number as u8).wrapping_mul(5);
    let number_of = |byte: u8| (0..256).find(|&n| byte_of(n) == byte).unwrap();
    let phrases = |inner: &[u8]| -> Vec<Phrase> {
        (0..256)
            .map(|n| match byte_of(n) {
                b'#' => (inner.to_vec(), false),
                byte => (vec![byte], true),
            })
            .collect()
    };
    let encode = |text: &str| pack(text.bytes().map(|byte| mixed_code(number_of(byte))));
    let tables = mixed_tables(&phrases(&encode("wāhine")));

    let text = "<p>Kia ora, # and the quick brown fox jumps over 1234567890!</p>";
    let lengths: std::collections::BTreeSet<u32> = text
        .bytes()
        .map(|byte| mixed_code(number_of(byte)).1)
        .collect();
    assert_eq!(lengths.into_iter().collect::<Vec<_>>(), [8, 10, 14]);
    // Every split leaves a different number of spare bits.
    for split in 1..text.len() {
        let (first, second) = text.split_at(split);
        let book = huffman_book(tables.clone(), vec![encode(first), encode(second)]).open();
        assert_eq!(book.chapters[0].html, text.replace('#', "wāhine"));
    }
}

/// Damage ends one record early, and the next one is still read.
#[test]
fn damaged_huffman_records_do_not_lose_the_book() {
    let read = |tables, first: Vec<u8>| {
        let book = huffman_book(tables, vec![first, b"tail</p>".to_vec()]).open();
        book.chapters[0].html.clone()
    };
    // A phrase that holds itself.
    let tables = byte_tables(&[(1, (b"\x01".to_vec(), false))]);
    assert_eq!(read(tables, b"<p>one\x01lost".to_vec()), "<p>onetail</p>");
    // Two that hold each other, many times over.
    let tables = byte_tables(&[(1, (vec![2; 9], false)), (2, (vec![1; 9], false))]);
    assert_eq!(read(tables, b"<p>one\x01lost".to_vec()), "<p>onetail</p>");
    // A phrase that lies outside its record.
    let mut tables = byte_tables(&[]);
    let at = 16 + 2 * usize::from(255 - b'#') % 128;
    let record = 1 + usize::from(255 - b'#') / 64;
    tables[record][at..at + 2].copy_from_slice(&[0xFF, 0xFF]);
    assert_eq!(read(tables, b"<p>one#lost".to_vec()), "<p>onetail</p>");
    // A first byte whose code has no length.
    let mut tables = byte_tables(&[]);
    let at = 24 + 4 * usize::from(b'#');
    tables[0][at..at + 4].fill(0);
    assert_eq!(read(tables, b"<p>one#lost".to_vec()), "<p>onetail</p>");
}

#[test]
fn huffman_data_that_ends_inside_a_code_drops_it() {
    let phrases = [(b"<p>one".to_vec(), true), (b" two".to_vec(), true)];
    let text = [wide_code(0).as_slice(), &wide_code(1)[..1]].concat();
    let book = huffman_book(wide_tables(&phrases), vec![text, wide_code(1).to_vec()]).open();
    assert_eq!(book.chapters[0].html, "<p>one two");
}

#[test]
fn deep_huffman_phrases_are_not_followed() {
    let mut phrases = vec![(b"<p>end".to_vec(), true)];
    phrases.extend((0..1_000).map(|n| (wide_code(n).to_vec(), false)));
    let text = vec![wide_code(0).to_vec(), wide_code(1_000).to_vec()];
    let book = huffman_book(wide_tables(&phrases), text).open();
    assert_eq!(book.chapters[0].html, "<p>end");
}

/// Each phrase holds the one before a thousand times.
fn nested_phrases(inner: &[u8]) -> Vec<Phrase> {
    let mut phrases = vec![(inner.to_vec(), true)];
    phrases.extend((0..20).map(|n| (wide_code(n).repeat(1_000), false)));
    phrases
}

#[test]
fn huge_huffman_phrases_are_cut_short() {
    let text = vec![wide_code(20).to_vec(); 3];
    let book = huffman_book(wide_tables(&nested_phrases(b"abcd")), text).open();
    assert_eq!(book.chapters[0].html, "abcd".repeat(3 * 16 * 1024));
}

/// Phrases that add no text must not take work without limit, in one record or
/// in many.
#[test]
fn empty_huffman_phrases_do_not_take_long() {
    let start = std::time::Instant::now();
    let tables = wide_tables(&nested_phrases(b""));
    for records in [1, 40] {
        let text = vec![wide_code(20).to_vec(); records];
        assert!(open_bytes(&huffman_book(tables.clone(), text).build()).is_err());
    }
    assert!(start.elapsed().as_secs() < 60, "{:?}", start.elapsed());
}

#[test]
fn huffman_counts_can_be_larger_than_the_records() {
    let text = "<p>Text</p>";
    for bits in [8u32, 31, 32, 63, 64, u32::MAX] {
        let mut tables = byte_tables(&[]);
        let phrases: Vec<Phrase> = (0..=255).rev().map(|byte| (vec![byte], true)).collect();
        tables.truncate(1);
        tables.extend(cdic_records(&phrases, 8));
        tables[1][8..12].copy_from_slice(&u32::MAX.to_be_bytes());
        tables[1][12..16].copy_from_slice(&bits.to_be_bytes());
        let result = open_bytes(&huffman_book(tables, vec![text.into()]).build());
        match result {
            Ok(book) => assert_eq!(book.chapters[0].html, text, "{bits}"),
            Err(_) => assert!(bits >= 64, "{bits}"),
        }
    }
}

#[test]
fn truncated_huffman_tables_do_not_panic() {
    let text = "<p>Text</p>";
    let whole = byte_tables(&[]);
    for record in 0..whole.len() {
        for len in (0..whole[record].len()).step_by(3) {
            let mut tables = whole.clone();
            tables[record].truncate(len);
            let result = open_bytes(&huffman_book(tables, vec![text.into()]).build());
            assert!(record > 0 || result.is_err(), "{len}");
        }
    }
    for count in 0..whole.len() {
        let tables = whole[..count].to_vec();
        let _ = open_bytes(&huffman_book(tables, vec![text.into()]).build());
    }
    // The wrong kind of record in either place.
    for record in 0..2 {
        let mut tables = whole.clone();
        tables[record][0] = b'X';
        assert!(open_bytes(&huffman_book(tables, vec![text.into()]).build()).is_err());
    }
}

#[test]
fn huffman_table_offsets_are_checked() {
    for at in [8, 12] {
        for offset in [1_400, u32::MAX - 3, u32::MAX] {
            let mut tables = byte_tables(&[]);
            tables[0][at..at + 4].copy_from_slice(&offset.to_be_bytes());
            assert!(open_bytes(&huffman_book(tables, vec![b"<p>".to_vec()]).build()).is_err());
        }
    }
}

#[test]
fn missing_huffman_tables_are_reported() {
    let file = huffman_book(byte_tables(&[]), vec![b"<p>Text</p>".to_vec()]).build();
    let start = record0(&file);
    // First record and count: outside the file, at the wrong record, or none.
    for (first, count) in [(1_000, 5), (NONE, NONE), (0, 5), (3, 0), (3, 1)] {
        let mut file = file.clone();
        file[start + 112..start + 116].copy_from_slice(&first.to_be_bytes());
        file[start + 116..start + 120].copy_from_slice(&count.to_be_bytes());
        match open_bytes(&file) {
            Err(BookError::Parse(reason)) => assert!(reason.contains("Huffman"), "{reason}"),
            other => panic!("unexpected result for {first}, {count}: {other:?}"),
        }
    }
}

/// Tables in which every code is three bytes and counts down from 0xFFFFFF.
fn long_tables(phrases: &[Phrase], bits: u32) -> Vec<Vec<u8>> {
    let huff = huff_record(|_| (24, true, 0xFF_FFFF), |_| (0, 0));
    [vec![huff], cdic_records(phrases, bits)].concat()
}

/// The code in `long_tables` for a phrase.
fn long_code(number: usize) -> [u8; 3] {
    let [_, code @ ..] = (0xFF_FFFF - number as u32).to_be_bytes();
    code
}

/// As many phrases as asked for, the last of which is the text of a book.
fn many_phrases(count: usize) -> Vec<Phrase> {
    let mut phrases = vec![(b"-".to_vec(), true); count];
    phrases[count - 1] = (b"<p>last".to_vec(), true);
    phrases
}

/// No phrase may go missing without a word, however many there are and however
/// many records they are in.
#[test]
fn every_huffman_phrase_is_read_or_the_book_is_refused() {
    const MOST: usize = 1024 * 1024;
    for (count, bits) in [(3_000, 1), (300_000, 12), (MOST, 13)] {
        let mut tables = long_tables(&many_phrases(count), bits);
        let text = [long_code(count - 1), long_code(0)].concat();
        let book = huffman_book(tables.clone(), vec![text.clone()]).open();
        assert_eq!(book.chapters[0].html, "<p>last-", "{count}");

        // The number of phrases in the header does not matter.
        for wrong in [1, u32::MAX] {
            for record in &mut tables[1..] {
                record[8..12].copy_from_slice(&wrong.to_be_bytes());
            }
            let book = huffman_book(tables.clone(), vec![text.clone()]).open();
            assert_eq!(book.chapters[0].html, "<p>last-", "{count} as {wrong}");
        }
    }

    let tables = long_tables(&many_phrases(MOST + 1), 13);
    let text = vec![[long_code(MOST), long_code(0)].concat()];
    match open_bytes(&huffman_book(tables, text).build()) {
        Err(BookError::Unsupported(reason)) => {
            assert_eq!(reason, "its Huffman tables are too large");
        }
        other => panic!("unexpected result: {other:?}"),
    }
}
