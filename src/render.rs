//! XHTML → block tree. Book markup is untrusted, so this parser never panics:
//! anything it does not understand is rendered as plain text or skipped.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use html5ever::tendril::StrTendril;
use html5ever::tokenizer::{
    BufferQueue, CharacterTokens, CommentToken, EOFToken, ParseError, StartTag, Tag, TagToken,
    Token, TokenSink, TokenSinkResult, Tokenizer,
};
use html5ever::tree_builder::{
    AppendNode, AppendText, ElementFlags, NodeOrText, QuirksMode, Tracer, TreeBuilder, TreeSink,
};
use html5ever::{Attribute, ExpandedName, LocalName, QualName, TokenizerResult, local_name};
use markup5ever_rcdom::{Handle, Node, NodeData};

/// Caps on the work and memory one chapter may use. They grow with the markup,
/// so that a chapter is not cut for being long, only for producing far more
/// than its size can account for. Past a cap the rest of the chapter is
/// dropped and a note says so.
struct Limits {
    /// Bytes of markup.
    input: usize,
    /// Nodes in the parsed tree, with every two attributes counted as one more.
    nodes: usize,
    /// Blocks produced, counting list items and table cells.
    blocks: usize,
    /// Inline fragments produced.
    inlines: usize,
    /// Time spent parsing, for markup that is slow without being large.
    time: Duration,
}

/// The caps for a short chapter, however little markup it has.
const MIN_LIMITS: Limits = Limits {
    input: MAX_INPUT,
    nodes: 400_000,
    blocks: 200_000,
    inlines: 200_000,
    time: Duration::from_secs(2),
};

/// The caps no chapter may go past. A node takes about 200 bytes, a block with
/// a short text about 250 and a further inline fragment about 100, so together
/// they stay within 1 GiB.
const MAX_LIMITS: Limits = Limits {
    input: MAX_INPUT,
    nodes: 3_000_000,
    blocks: 1_500_000,
    inlines: 2_000_000,
    time: Duration::from_secs(5),
};

const MAX_INPUT: usize = 32 * 1024 * 1024;
/// The least markup that can stand for one node, block or inline fragment. The
/// densest is a tag of three bytes and a letter, as in `<p>x`, which makes two
/// nodes; `<td>x` makes two blocks and `x<br>` two fragments. Closing tags and
/// real words leave ample room for the elements that the parser adds.
const MIN_BYTES_PER_ITEM: usize = 2;
/// Room for elements that every document has, even if the markup leaves them
/// out: `html`, `head`, `body` and the like.
const IMPLIED_ITEMS: usize = 8;
/// Added to the time limit for each MiB. An optimised build needs about half of
/// this for ordinary markup that is dense with tags.
const TIME_PER_MIB: Duration = Duration::from_millis(100);

impl Limits {
    /// The caps for a chapter of `len` bytes.
    fn for_markup(len: usize) -> Self {
        let items = len / MIN_BYTES_PER_ITEM + IMPLIED_ITEMS;
        let mib = len.min(MAX_INPUT).div_ceil(1024 * 1024) as u32;
        Self {
            input: MAX_INPUT,
            nodes: items.clamp(MIN_LIMITS.nodes, MAX_LIMITS.nodes),
            blocks: items.clamp(MIN_LIMITS.blocks, MAX_LIMITS.blocks),
            inlines: items.clamp(MIN_LIMITS.inlines, MAX_LIMITS.inlines),
            time: (MIN_LIMITS.time + TIME_PER_MIB * mib).min(MAX_LIMITS.time),
        }
    }
}

/// Shown at the end of a chapter that went past a limit.
const CUT_SHORT: &str = "This chapter was cut short because it is too large to show in full.";

/// Bytes handed to the parser between checks of the limits.
const PIECE_LEN: usize = 4096;
/// Elements the parser may hold open before further ones are flattened.
const MAX_OPEN: usize = 256;
/// The same for formatting elements, which the parser reopens in every
/// paragraph for as long as they stay unclosed.
const MAX_OPEN_FORMATTING: usize = 128;
/// Elements the walkers descend into before the rest becomes plain text.
const MAX_DEPTH: usize = 64;
/// Quotes, lists and tables nested in one another in the output.
const MAX_BLOCK_NESTING: usize = 16;
/// Bytes of the style declarations kept from one element.
const MAX_STYLE_LEN: usize = 256;
/// Bytes in a link target or an image path.
const MAX_HREF_LEN: usize = 2048;
/// Bytes in all the link targets of a chapter, as each fragment has a copy.
const MAX_HREF_TOTAL: usize = 16 * 1024 * 1024;
/// Bytes in an image written into the markup as a `data:` address.
const MAX_DATA_URI_LEN: usize = 16 * 1024 * 1024;
/// Ids kept in one chapter as the targets of links.
const MAX_ANCHORS: usize = 20_000;
/// Bytes in one of those ids. Longer ones are ignored.
pub(crate) const MAX_ID_LEN: usize = 256;
/// Relative font sizes, however deeply they are nested.
const MIN_SCALE: f32 = 0.5;
const MAX_SCALE: f32 = 3.0;
/// The largest list number HTML allows.
const MAX_LIST_START: u64 = i32::MAX as u64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
    Justify,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpanStyle {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub code: bool,
    pub superscript: bool,
    pub subscript: bool,
    /// Relative font size, e.g. from `<small>` or an inline `font-size`.
    pub scale: f32,
}

impl Default for SpanStyle {
    fn default() -> Self {
        Self {
            bold: false,
            italic: false,
            underline: false,
            strike: false,
            code: false,
            superscript: false,
            subscript: false,
            scale: 1.0,
        }
    }
}

impl SpanStyle {
    fn new() -> Self {
        Self::default()
    }

    fn merged(&self, other: &SpanStyle) -> Self {
        Self {
            bold: self.bold || other.bold,
            italic: self.italic || other.italic,
            underline: self.underline || other.underline,
            strike: self.strike || other.strike,
            code: self.code || other.code,
            superscript: self.superscript || other.superscript,
            subscript: self.subscript || other.subscript,
            scale: clamp_scale(self.scale * other.scale),
        }
    }
}

fn clamp_scale(scale: f32) -> f32 {
    if scale.is_finite() {
        scale.clamp(MIN_SCALE, MAX_SCALE)
    } else {
        1.0
    }
}

#[derive(Debug, Clone)]
pub enum Inline {
    Text {
        text: String,
        style: SpanStyle,
        href: Option<String>,
    },
    Break,
    Image {
        src: String,
        alt: String,
    },
}

#[derive(Debug, Clone)]
pub enum Block {
    Heading {
        level: u8,
        inlines: Vec<Inline>,
        align: Align,
    },
    Paragraph {
        inlines: Vec<Inline>,
        align: Align,
        /// First-line indent, in multiples of the font size.
        first_indent_em: f32,
    },
    List {
        ordered: bool,
        start: u64,
        items: Vec<Vec<Block>>,
    },
    Quote(Vec<Block>),
    Pre(String),
    Image {
        src: String,
        alt: String,
    },
    Rule,
    Table {
        rows: Vec<Vec<Vec<Block>>>,
        /// How many of the first rows are headings for the columns.
        header_rows: usize,
    },
    /// An id that links can point at, in front of the block that carries it.
    Anchor(Arc<str>),
    /// One piece of a block that is too large to lay out at once. The others
    /// come right before and after it. Only `split_large` makes these.
    Piece(Box<Piece>),
}

#[derive(Debug, Clone)]
pub struct Piece {
    pub block: Block,
    pub seams: Seams,
}

/// How a piece joins the ones around it, so that together they look like the
/// whole block.
#[derive(Debug, Clone, Default)]
pub struct Seams {
    /// Whether another piece comes before this one, and after it.
    pub above: bool,
    pub below: bool,
    /// Whether the first list item or table row began in the piece before.
    pub inside_above: bool,
    /// Whether the last one goes on in the piece after.
    pub inside_below: bool,
    /// The last number of the whole list, which its numbers are aligned for.
    pub last_number: Option<u64>,
    /// The whole table's column weights, from the function that `split_large`
    /// was given.
    pub columns: Option<Arc<[usize]>>,
}

/// A row of a table: its cells, and the blocks in each.
type Row = Vec<Vec<Block>>;
/// Gives each column of a table its share of the width.
type ColumnWeights = fn(&[Row]) -> Vec<usize>;

impl Block {
    pub fn is_empty(&self) -> bool {
        match self {
            Block::Paragraph { inlines, .. } | Block::Heading { inlines, .. } => {
                inlines.iter().all(|i| match i {
                    Inline::Text { text, .. } => text.trim().is_empty(),
                    _ => false,
                })
            }
            _ => false,
        }
    }
}

/// A block is laid out whole, so one that is enormous is split into pieces. The
/// sizes are in bytes of text, plus an allowance for everything else that takes
/// time to lay out. 16 KiB takes a few milliseconds.
const PIECE_SIZE: usize = 16 * 1024;
/// Lists, quotes and tables over this size are split. Their pieces join without
/// a trace, so it does not matter that an honest index can be larger.
const LARGE_CONTAINER: usize = 32 * 1024;
/// Paragraphs, headings and preformatted text over this size are split. The cut
/// can leave a line of a paragraph short, so this is more than nearly any has:
/// about ten thousand words. A novel in one paragraph gets a few such lines.
const LARGE_TEXT: usize = 64 * 1024;
/// Most cells side by side in a table. Any more go in a row of their own, since
/// a row is laid out whole. Honest tables have a few dozen at the most.
const MAX_COLUMNS: usize = 100;
/// Most header rows kept in one piece with the row after them.
const MAX_HEADER_ROWS: usize = 50;
/// What a block, list item or table cell counts for besides its text.
const BLOCK_SIZE: usize = 60;
/// What an inline fragment counts for besides its text.
const INLINE_SIZE: usize = 20;
/// The longest word, in the units of `PIECE_SIZE`, that a cut makes way for.
const LONGEST_WORD: usize = 1024;
/// Most combining marks on one character that a cut keeps with it.
const MAX_MARKS: usize = 16;

/// Split the blocks that are too large to lay out at once into pieces, and drop
/// the ones that show nothing. `column_weights` says how a table shares its
/// width between its columns, which every piece needs to know.
pub fn split_large(blocks: Vec<Block>, column_weights: ColumnWeights) -> Vec<Block> {
    let mut out = Vec::with_capacity(blocks.len());
    for block in blocks {
        if !block.is_empty() {
            split_block(block, column_weights, &mut out);
        }
    }
    out
}

fn split_block(block: Block, column_weights: ColumnWeights, out: &mut Vec<Block>) {
    let size = block_size(&block);
    let largest = match block {
        Block::Paragraph { .. } | Block::Heading { .. } | Block::Pre(_) => LARGE_TEXT,
        _ => LARGE_CONTAINER,
    };
    if size <= largest {
        out.push(block);
        return;
    }
    let join = |blocks: Vec<Block>, out: &mut Vec<Block>| {
        let last = blocks.len().saturating_sub(1);
        out.extend(blocks.into_iter().enumerate().map(|(i, block)| {
            let seams = Seams {
                above: i > 0,
                below: i < last,
                ..Seams::default()
            };
            Block::Piece(Box::new(Piece { block, seams }))
        }));
    };
    match block {
        Block::Paragraph {
            inlines,
            align,
            first_indent_em,
        } => {
            let pieces = split_inlines(inlines).into_iter().enumerate();
            let piece = |(i, inlines)| Block::Paragraph {
                inlines,
                align,
                first_indent_em: if i == 0 { first_indent_em } else { 0.0 },
            };
            join(pieces.map(piece).collect(), out);
        }
        Block::Heading {
            level,
            inlines,
            align,
        } => {
            let piece = |inlines| Block::Heading {
                level,
                inlines,
                align,
            };
            join(split_inlines(inlines).into_iter().map(piece).collect(), out);
        }
        Block::Pre(text) => {
            let mut pieces = Vec::new();
            let mut rest = text.as_str();
            while !rest.is_empty() {
                // The line break itself is dropped, as the next piece starts a
                // new line anyway.
                let (piece, after) = cut_lines(rest);
                pieces.push(Block::Pre(piece.to_owned()));
                rest = after.strip_prefix('\n').unwrap_or(after);
            }
            join(pieces, out);
        }
        Block::Quote(inner) => {
            let inner = split_large(inner, column_weights);
            let mut groups = group(inner, block_size);
            if groups.is_empty() {
                groups.push(Vec::new());
            }
            join(groups.into_iter().map(Block::Quote).collect(), out);
        }
        Block::List {
            ordered,
            start,
            items,
        } => split_list(ordered, start, items, column_weights, out),
        Block::Table { rows, header_rows } => split_table(rows, header_rows, column_weights, out),
        block => out.push(block),
    }
}

fn split_list(
    ordered: bool,
    start: u64,
    items: Vec<Vec<Block>>,
    column_weights: ColumnWeights,
    out: &mut Vec<Block>,
) {
    let last_number = start.saturating_add(items.len().saturating_sub(1) as u64);
    let mut number = start;
    let mut parts = Vec::new();
    for item in items {
        if blocks_size(&item) <= LARGE_CONTAINER {
            parts.push((number, vec![item], [false, false]));
        } else {
            let mut groups = group(split_large(item, column_weights), block_size);
            if groups.is_empty() {
                groups.push(Vec::new());
            }
            let last = groups.len() - 1;
            for (i, part) in groups.into_iter().enumerate() {
                parts.push((number, vec![part], [i > 0, i < last]));
            }
        }
        number = number.saturating_add(1);
    }
    let parts = group_parts(parts, |item| blocks_size(item), 1);
    let last = parts.len().saturating_sub(1);
    for (i, (start, items, inside)) in parts.into_iter().enumerate() {
        let block = Block::List {
            ordered,
            start,
            items,
        };
        let seams = Seams {
            above: i > 0,
            below: i < last,
            inside_above: inside[0],
            inside_below: inside[1],
            last_number: Some(last_number),
            columns: None,
        };
        out.push(Block::Piece(Box::new(Piece { block, seams })));
    }
}

fn split_table(
    rows: Vec<Row>,
    header_rows: usize,
    column_weights: ColumnWeights,
    out: &mut Vec<Block>,
) {
    let mut columns = column_weights(&rows);
    columns.truncate(MAX_COLUMNS);
    let columns: Arc<[usize]> = columns.into();
    let mut parts = Vec::new();
    let mut rows_left = Vec::new();
    // Rows of the header, counting what a wide one is broken into.
    let mut header_lines = 0;
    for (i, row) in rows.into_iter().enumerate() {
        let mut cells = row.into_iter();
        loop {
            rows_left.push(cells.by_ref().take(MAX_COLUMNS).collect::<Row>());
            if cells.len() == 0 {
                break;
            }
        }
        if i < header_rows {
            header_lines += rows_left.len();
        }
        for row in rows_left.drain(..) {
            if row_size(&row) <= LARGE_CONTAINER {
                parts.push((0, vec![row], [false, false]));
                continue;
            }
            // Each cell goes on below itself.
            let share = PIECE_SIZE / row.len().max(1);
            let mut cells: Vec<_> = row
                .into_iter()
                .map(|cell| {
                    let blocks = split_large(cell, column_weights);
                    group_within(blocks, block_size, share).into_iter()
                })
                .collect();
            let count = cells
                .iter()
                .map(|cell| cell.len())
                .max()
                .unwrap_or(0)
                .max(1);
            for i in 0..count {
                let row = cells.iter_mut().map(|cell| cell.next().unwrap_or_default());
                parts.push((0, vec![row.collect()], [i > 0, i + 1 < count]));
            }
        }
    }
    // The rule under the header is drawn above the first row after it, so they
    // stay together. A header too large for that goes without.
    let first = if header_lines < MAX_HEADER_ROWS {
        header_lines + 1
    } else {
        1
    };
    let parts = group_parts(parts, |row| row_size(row), first);
    let last = parts.len().saturating_sub(1);
    for (i, (_, rows, inside)) in parts.into_iter().enumerate() {
        let block = Block::Table {
            rows,
            header_rows: if i == 0 { header_lines } else { 0 },
        };
        let seams = Seams {
            above: i > 0,
            below: i < last,
            inside_above: inside[0],
            inside_below: inside[1],
            last_number: None,
            columns: Some(columns.clone()),
        };
        out.push(Block::Piece(Box::new(Piece { block, seams })));
    }
}

/// Items or rows that go in one piece: the number of the first, and whether the
/// first began in the piece before and the last goes on in the one after.
type Part<T> = (u64, Vec<T>, [bool; 2]);

/// Join parts until each is about `PIECE_SIZE`, but never one that goes on with
/// another. The first gets at least `min_first` items.
fn group_parts<T>(
    parts: Vec<Part<T>>,
    size_of: impl Fn(&T) -> usize,
    min_first: usize,
) -> Vec<Part<T>> {
    let mut grouped: Vec<Part<T>> = Vec::new();
    let mut size = 0;
    for mut part in parts {
        let added: usize = part.1.iter().map(&size_of).sum();
        let is_first = grouped.len() == 1;
        if let Some((_, items, inside)) = grouped.last_mut()
            && !inside[1]
            && !part.2[0]
            && !part.2[1]
            && (size + added <= PIECE_SIZE || is_first && items.len() < min_first)
        {
            items.append(&mut part.1);
            size += added;
        } else {
            grouped.push(part);
            size = added;
        }
    }
    grouped
}

fn group(blocks: Vec<Block>, size_of: impl Fn(&Block) -> usize) -> Vec<Vec<Block>> {
    group_within(blocks, size_of, PIECE_SIZE)
}

/// Share blocks out between groups of up to `max` in size, or of one block.
fn group_within(
    blocks: Vec<Block>,
    size_of: impl Fn(&Block) -> usize,
    max: usize,
) -> Vec<Vec<Block>> {
    let mut groups: Vec<Vec<Block>> = Vec::new();
    let mut size = 0;
    for block in blocks {
        let added = size_of(&block);
        match groups.last_mut() {
            Some(group) if size + added <= max => {
                group.push(block);
                size += added;
            }
            _ => {
                groups.push(vec![block]);
                size = added;
            }
        }
    }
    groups
}

/// Cut a run of text into pieces, as `find_cuts` says.
fn split_inlines(inlines: Vec<Inline>) -> Vec<Vec<Inline>> {
    let mut cuts = find_cuts(&inlines).into_iter().peekable();
    let mut pieces = Vec::new();
    let mut piece = Vec::new();
    for (i, inline) in inlines.into_iter().enumerate() {
        let mut starts_piece = false;
        // How much of a text is in the pieces before.
        let mut start = 0;
        while let Some(cut) = cuts.next_if(|cut| cut.inline == i) {
            if let Inline::Text { text, style, href } = &inline
                && cut.at > start
            {
                piece.push(Inline::Text {
                    text: text[start..cut.at].to_owned(),
                    style: *style,
                    href: href.clone(),
                });
            }
            pieces.push(std::mem::take(&mut piece));
            starts_piece = true;
            start = cut.at;
        }
        match inline {
            // The piece starts a new line anyway.
            Inline::Break if starts_piece => {}
            Inline::Text { text, style, href } if start > 0 => piece.push(Inline::Text {
                text: text[start..].to_owned(),
                style,
                href,
            }),
            inline => piece.push(inline),
        }
    }
    if !piece.is_empty() {
        pieces.push(piece);
    }
    pieces
}

/// A place in a run of text: in front of this byte of this fragment.
#[derive(Clone, Copy)]
struct Place {
    inline: usize,
    at: usize,
    /// What the run counts for up to there.
    size: usize,
}

/// Where to cut a run of text into pieces, in order. A piece ends in front of
/// the last space, line break or image within `PIECE_SIZE`. If it has none, it
/// goes on to the next one, up to `LONGEST_WORD` further. If there is none that
/// near either, the cut is between any two characters.
fn find_cuts(inlines: &[Inline]) -> Vec<Place> {
    let mut finder = CutFinder {
        inlines,
        cuts: Vec::new(),
        start: 0,
        between_words: None,
        within: None,
    };
    let mut size = 0;
    for (i, inline) in inlines.iter().enumerate() {
        let place = |at, size| Place {
            inline: i,
            at,
            size,
        };
        let Inline::Text { text, .. } = inline else {
            finder.pass(place(0, size), true);
            size += inline_size(inline);
            continue;
        };
        finder.pass(place(0, size), text.starts_with(' '));
        for (at, c) in text.char_indices().skip(1) {
            finder.pass(place(at, size + INLINE_SIZE + at), c == ' ');
        }
        size += inline_size(inline);
    }
    let end = Place {
        inline: inlines.len(),
        at: 0,
        size,
    };
    finder.pass(end, false);
    finder.cuts
}

struct CutFinder<'a> {
    inlines: &'a [Inline],
    cuts: Vec<Place>,
    /// What the run counts for up to the start of this piece.
    start: usize,
    /// The last place in this piece that is not inside a word.
    between_words: Option<Place>,
    /// The last place that keeps this piece within `PIECE_SIZE`.
    within: Option<Place>,
}

impl CutFinder<'_> {
    /// Go on to the next place, after cutting off what has become too large.
    fn pass(&mut self, place: Place, is_between_words: bool) {
        if place.size > self.start + PIECE_SIZE
            && let Some(cut) = self.between_words
        {
            self.cut(cut);
        }
        if place.size > self.start + PIECE_SIZE + LONGEST_WORD
            && let Some(cut) = self.within
        {
            self.cut(before_marks(self.inlines, cut));
        }
        if place.size > self.start + PIECE_SIZE {
            if is_between_words {
                self.cut(place);
            }
        } else if place.size > self.start {
            self.within = Some(place);
            if is_between_words {
                self.between_words = Some(place);
            }
        }
    }

    fn cut(&mut self, place: Place) {
        // The rest of a fragment counts as a fragment too.
        self.start = place.size - if place.at > 0 { INLINE_SIZE } else { 0 };
        self.between_words = None;
        self.within = None;
        self.cuts.push(place);
    }
}

/// The place itself, or the start of the character that the marks on both sides
/// of it belong to. Gives up after `MAX_MARKS`.
fn before_marks(inlines: &[Inline], place: Place) -> Place {
    let Some(Inline::Text { text, .. }) = inlines.get(place.inline) else {
        return place;
    };
    let (before, after) = text.split_at(place.at);
    if place.at == 0 || !after.starts_with(is_mark) {
        return place;
    }
    let mut chars = before.char_indices().rev().take(MAX_MARKS);
    match chars.find(|(_, c)| !is_mark(*c)) {
        Some((at, _)) => {
            let mut size = place.size - (place.at - at);
            if at == 0 {
                size -= INLINE_SIZE;
            }
            Place { at, size, ..place }
        }
        None => place,
    }
}

/// Whether a character belongs to the one before it, as a combining accent
/// does. The standard library has no direct test, but writes these as escapes.
fn is_mark(c: char) -> bool {
    c.escape_debug().nth(1) == Some('u')
}

/// Cut a piece off preformatted text: in front of a line break, or else after a
/// space, or else between any two characters. The first two may take it up to
/// `LONGEST_WORD` past `PIECE_SIZE`. The piece always has something in it.
fn cut_lines(text: &str) -> (&str, &str) {
    if text.len() <= PIECE_SIZE {
        return (text, "");
    }
    let end = text.floor_char_boundary(PIECE_SIZE);
    let far = text.floor_char_boundary(PIECE_SIZE + LONGEST_WORD);
    let find = |separator| {
        let before = text[..end].rfind(separator).filter(|&at| at > 0);
        before.or_else(|| text[end..far].find(separator).map(|at| end + at))
    };
    let cut = find('\n').or_else(|| find(' ').map(|at| at + 1));
    text.split_at(cut.unwrap_or_else(|| {
        let mut chars = text[..end].char_indices().rev().take(MAX_MARKS);
        match text[end..].starts_with(is_mark) {
            true => chars.find(|(_, c)| !is_mark(*c)).map_or(end, |(at, _)| at),
            false => end,
        }
    }))
}

fn inline_size_of(text: &str) -> usize {
    INLINE_SIZE + text.len()
}

fn inline_size(inline: &Inline) -> usize {
    match inline {
        Inline::Text { text, .. } => inline_size_of(text),
        Inline::Break => INLINE_SIZE,
        // The space around it and the file it names take time too.
        Inline::Image { .. } => 2 * BLOCK_SIZE,
    }
}

fn blocks_size(blocks: &[Block]) -> usize {
    BLOCK_SIZE + blocks.iter().map(block_size).sum::<usize>()
}

fn row_size(row: &[Vec<Block>]) -> usize {
    row.iter().map(|cell| blocks_size(cell)).sum()
}

/// About how long a block takes to lay out, in the units of `PIECE_SIZE`.
fn block_size(block: &Block) -> usize {
    BLOCK_SIZE
        + match block {
            Block::Heading { inlines, .. } | Block::Paragraph { inlines, .. } => {
                inlines.iter().map(inline_size).sum()
            }
            Block::List { items, .. } => items.iter().map(|item| blocks_size(item)).sum(),
            Block::Quote(inner) => blocks_size(inner),
            Block::Pre(text) => text.len(),
            Block::Table { rows, .. } => rows.iter().map(|row| row_size(row)).sum(),
            Block::Piece(piece) => block_size(&piece.block),
            Block::Image { .. } | Block::Rule | Block::Anchor(_) => 0,
        }
}

/// Parse a chapter's XHTML into a block tree.
pub fn parse_blocks(html: &str) -> Vec<Block> {
    parse_blocks_within(html, &Limits::for_markup(html.len()))
}

fn parse_blocks_within(html: &str, limits: &Limits) -> Vec<Block> {
    let kept = &html[..html.floor_char_boundary(limits.input)];
    let (document, parsed_whole) = parse_tree(&expand_self_closing(kept), limits);
    let mut walker = Walker::new(limits);
    let mut out = Vec::new();
    walker.walk_blocks(&document, &StyleState::default(), &mut out);
    // Ids at the very end, with nothing after them.
    walker.place_anchors(&mut out);
    if walker.cut || !parsed_whole || kept.len() < html.len() {
        out.push(Block::Paragraph {
            inlines: vec![Inline::Text {
                text: CUT_SHORT.to_owned(),
                style: SpanStyle::new(),
                href: None,
            }],
            align: Align::default(),
            first_indent_em: 0.0,
        });
    }
    out
}

/// Build the document tree, a piece at a time so that it can stop at a limit.
/// Returns the tree and whether all of `html` went into it.
fn parse_tree(html: &str, limits: &Limits) -> (Handle, bool) {
    let started = Instant::now();
    let tokenizer = Tokenizer::new(TokenFilter::new(limits.nodes), Default::default());
    let input = BufferQueue::default();
    let mut rest = html;
    let mut whole = true;
    while !rest.is_empty() {
        if tokenizer.sink.full.get() || started.elapsed() >= limits.time {
            whole = false;
            break;
        }
        let (piece, after) = rest.split_at(rest.floor_char_boundary(PIECE_LEN));
        rest = after;
        input.push_back(StrTendril::from_slice(piece));
        // The tokeniser pauses for scripts, which are never run.
        while !matches!(tokenizer.feed(&input), TokenizerResult::Done) {}
    }
    tokenizer.end();
    let filter = &tokenizer.sink;
    (
        filter.tree.sink.document.clone(),
        whole && !filter.full.get(),
    )
}

/// Sits between the tokeniser and the tree builder. It drops what the walkers
/// never read, and tags that would nest too deeply, so that neither the tree
/// nor the builder's own lists can grow out of proportion to the markup.
struct TokenFilter {
    tree: TreeBuilder<Handle, ChapterSink>,
    max_nodes: usize,
    /// Set once content has been dropped because the tree is full.
    full: Cell<bool>,
    /// Dropped start tags whose end tags have yet to come.
    dropped: RefCell<Vec<LocalName>>,
}

impl TokenFilter {
    fn new(max_nodes: usize) -> Self {
        Self {
            tree: TreeBuilder::new(ChapterSink::default(), Default::default()),
            max_nodes,
            full: Cell::new(false),
            dropped: RefCell::default(),
        }
    }

    /// Whether the tag may reach the tree builder.
    fn admits(&self, tag: &Tag) -> bool {
        let name = tag.name.as_ref();
        let mut dropped = self.dropped.borrow_mut();
        if tag.kind != StartTag {
            let matches_dropped = dropped.last() == Some(&tag.name);
            if matches_dropped {
                dropped.pop();
            }
            return !matches_dropped;
        }
        let limit = if is_formatting(name) {
            MAX_OPEN_FORMATTING
        } else {
            MAX_OPEN
        };
        if self.open_count() < limit {
            dropped.clear();
            return true;
        }
        // These cannot nest in themselves in HTML, but can in SVG and MathML.
        let foreign = self
            .tree
            .adjusted_current_node_present_but_not_in_html_namespace();
        if !foreign && (name == "p" || is_void(name) || is_raw_text(name)) {
            return true;
        }
        dropped.push(tag.name.clone());
        false
    }

    /// How many elements the tree builder is keeping track of: the open ones
    /// and the formatting elements it may have to reopen.
    fn open_count(&self) -> usize {
        struct Counter(Cell<usize>);
        impl Tracer for Counter {
            type Handle = Handle;
            fn trace_handle(&self, _node: &Handle) {
                self.0.set(self.0.get() + 1);
            }
        }
        let counter = Counter(Cell::new(0));
        self.tree.trace_handles(&counter);
        counter.0.get()
    }
}

impl TokenSink for TokenFilter {
    type Handle = Handle;

    fn process_token(&self, token: Token, line: u64) -> TokenSinkResult<Handle> {
        let token = match token {
            EOFToken => EOFToken,
            CommentToken(_) | ParseError(_) => return TokenSinkResult::Continue,
            _ if self.tree.sink.nodes.get() >= self.max_nodes => {
                self.full.set(true);
                return TokenSinkResult::Continue;
            }
            TagToken(tag) if !self.admits(&tag) => {
                if !is_block_boundary(&tag.name) {
                    return TokenSinkResult::Continue;
                }
                // Keep the words on either side apart.
                CharacterTokens(StrTendril::from_slice(" "))
            }
            TagToken(mut tag) => {
                tag.attrs.retain_mut(tidy_attribute);
                tag.attrs.shrink_to_fit();
                TagToken(tag)
            }
            token => token,
        };
        self.tree.process_token(token, line)
    }

    fn end(&self) {
        self.tree.end();
    }

    fn adjusted_current_node_present_but_not_in_html_namespace(&self) -> bool {
        self.tree
            .adjusted_current_node_present_but_not_in_html_namespace()
    }
}

/// Reduce an attribute to what the walkers read, or return false to drop it.
/// The tree builder copies the attributes of every element it reopens.
fn tidy_attribute(attribute: &mut Attribute) -> bool {
    match attribute.name.local.as_ref() {
        "style" => {
            attribute.value = tidy_style(&attribute.value).into();
            !attribute.value.is_empty()
        }
        "id" | "name" => (1..=MAX_ID_LEN).contains(&attribute.value.len()),
        "align" | "alt" | "href" | "recindex" | "src" | "start" | "xlink:href" => true,
        _ => false,
    }
}

/// Keep the declarations that affect the output, in lower case.
fn tidy_style(style: &str) -> String {
    let mut out = String::new();
    for declaration in style.split(';') {
        let Some((key, value)) = declaration.split_once(':') else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        let is_used = [
            "display",
            "font-size",
            "font-style",
            "font-weight",
            "text-align",
            "text-decoration",
            "text-indent",
            "visibility",
        ]
        .iter()
        .any(|used| key.eq_ignore_ascii_case(used));
        if is_used && out.len() + key.len() + value.len() + 2 <= MAX_STYLE_LEN {
            out.push_str(&key.to_ascii_lowercase());
            out.push(':');
            out.push_str(&value.to_ascii_lowercase());
            out.push(';');
        }
    }
    out
}

/// Elements the HTML parser reopens when they are left unclosed.
fn is_formatting(tag: &str) -> bool {
    matches!(
        tag,
        "a" | "b"
            | "big"
            | "code"
            | "em"
            | "font"
            | "i"
            | "nobr"
            | "s"
            | "small"
            | "strike"
            | "strong"
            | "tt"
            | "u"
    )
}

/// Elements whose content is not markup. The tokeniser learns that from the
/// tree builder, so their tags must always reach it.
fn is_raw_text(tag: &str) -> bool {
    matches!(
        tag,
        "iframe"
            | "noembed"
            | "noframes"
            | "noscript"
            | "plaintext"
            | "script"
            | "style"
            | "textarea"
            | "title"
            | "xmp"
    )
}

/// The document tree under construction, counting its nodes. Unlike `RcDom` it
/// does not collect parse errors, and it looks for siblings from the end, where
/// the tree builder works, so a long run of them stays quick.
struct ChapterSink {
    document: Handle,
    nodes: Cell<usize>,
}

impl Default for ChapterSink {
    fn default() -> Self {
        Self {
            document: Node::new(NodeData::Document),
            nodes: Cell::new(0),
        }
    }
}

impl ChapterSink {
    fn new_node(&self, data: NodeData) -> Handle {
        self.nodes.set(self.nodes.get() + 1);
        Node::new(data)
    }

    /// Insert `child` among the children of `parent`, joining adjacent text.
    fn insert(&self, parent: &Handle, index: usize, child: NodeOrText<Handle>) {
        let child = match child {
            AppendNode(node) => node,
            AppendText(text) => {
                if let Some(before) = index.checked_sub(1)
                    && let NodeData::Text { contents } = &parent.children.borrow()[before].data
                {
                    contents.borrow_mut().push_tendril(&text);
                    return;
                }
                self.new_node(NodeData::Text {
                    contents: RefCell::new(text),
                })
            }
        };
        child.parent.set(Some(Rc::downgrade(parent)));
        parent.children.borrow_mut().insert(index, child);
    }
}

/// The parent of a node and the node's place among its children.
fn parent_and_index(node: &Handle) -> Option<(Handle, usize)> {
    let weak = node.parent.take();
    let parent = weak.as_ref().and_then(|weak| weak.upgrade());
    node.parent.set(weak);
    let parent = parent?;
    let index = parent
        .children
        .borrow()
        .iter()
        .rposition(|child| Rc::ptr_eq(child, node))?;
    Some((parent, index))
}

impl TreeSink for ChapterSink {
    type Handle = Handle;
    type Output = Self;
    type ElemName<'a> = ExpandedName<'a>;

    fn finish(self) -> Self {
        self
    }

    fn parse_error(&self, _msg: Cow<'static, str>) {}

    fn get_document(&self) -> Handle {
        self.document.clone()
    }

    fn elem_name<'a>(&'a self, target: &'a Handle) -> ExpandedName<'a> {
        match &target.data {
            NodeData::Element { name, .. } => name.expanded(),
            _ => unreachable!("the tree builder only names elements"),
        }
    }

    fn create_element(&self, name: QualName, attrs: Vec<Attribute>, flags: ElementFlags) -> Handle {
        // They take memory too, and are copied when an element is reopened.
        self.nodes.set(self.nodes.get() + attrs.len() / 2);
        self.new_node(NodeData::Element {
            name,
            attrs: RefCell::new(attrs),
            template_contents: RefCell::new(
                flags.template.then(|| self.new_node(NodeData::Document)),
            ),
            mathml_annotation_xml_integration_point: flags.mathml_annotation_xml_integration_point,
        })
    }

    fn create_comment(&self, contents: StrTendril) -> Handle {
        self.new_node(NodeData::Comment { contents })
    }

    fn create_pi(&self, target: StrTendril, contents: StrTendril) -> Handle {
        self.new_node(NodeData::ProcessingInstruction { target, contents })
    }

    fn append(&self, parent: &Handle, child: NodeOrText<Handle>) {
        let end = parent.children.borrow().len();
        self.insert(parent, end, child);
    }

    fn append_before_sibling(&self, sibling: &Handle, child: NodeOrText<Handle>) {
        if let AppendNode(node) = &child {
            self.remove_from_parent(node);
        }
        if let Some((parent, index)) = parent_and_index(sibling) {
            self.insert(&parent, index, child);
        }
    }

    fn append_based_on_parent_node(
        &self,
        element: &Handle,
        prev_element: &Handle,
        child: NodeOrText<Handle>,
    ) {
        if parent_and_index(element).is_some() {
            self.append_before_sibling(element, child);
        } else {
            self.append(prev_element, child);
        }
    }

    fn append_doctype_to_document(&self, _: StrTendril, _: StrTendril, _: StrTendril) {}

    fn get_template_contents(&self, target: &Handle) -> Handle {
        match &target.data {
            NodeData::Element {
                template_contents, ..
            } => template_contents.borrow().clone(),
            _ => None,
        }
        .unwrap_or_else(|| target.clone())
    }

    fn same_node(&self, x: &Handle, y: &Handle) -> bool {
        Rc::ptr_eq(x, y)
    }

    fn set_quirks_mode(&self, _mode: QuirksMode) {}

    fn add_attrs_if_missing(&self, target: &Handle, new: Vec<Attribute>) {
        if let NodeData::Element { attrs, .. } = &target.data {
            let mut attrs = attrs.borrow_mut();
            for attribute in new {
                if !attrs.iter().any(|a| a.name == attribute.name) {
                    attrs.push(attribute);
                }
            }
        }
    }

    fn remove_from_parent(&self, target: &Handle) {
        if let Some((parent, index)) = parent_and_index(target) {
            parent.children.borrow_mut().remove(index);
            target.parent.set(None);
        }
    }

    fn reparent_children(&self, node: &Handle, new_parent: &Handle) {
        let children = node.children.take();
        for child in &children {
            child.parent.set(Some(Rc::downgrade(new_parent)));
        }
        new_parent.children.borrow_mut().extend(children);
    }

    fn is_mathml_annotation_xml_integration_point(&self, target: &Handle) -> bool {
        matches!(
            target.data,
            NodeData::Element {
                mathml_annotation_xml_integration_point: true,
                ..
            }
        )
    }
}

/// Rewrite XHTML's `<x/>` as `<x></x>`, because the HTML parser ignores the
/// slash and would leave the element open. HTML void elements are left alone,
/// as are comments, CDATA, processing instructions, doctypes, scripts and
/// styles. One forward scan; anything unterminated is copied through as is.
fn expand_self_closing(html: &str) -> String {
    let bytes = html.as_bytes();
    let mut out = String::with_capacity(html.len() + html.len() / 16);
    let mut copied = 0;
    let mut pos = 0;
    while let Some(start) = find(bytes, pos, b"<") {
        let rest = &bytes[start..];
        let next = if rest.starts_with(b"<!--") {
            // From the third byte, so that `<!-->` counts as a whole comment.
            find_end(bytes, start + 2, b"-->")
        } else if rest.starts_with(b"<![CDATA[") {
            find_end(bytes, start, b"]]>")
        } else if rest.starts_with(b"<?") {
            find_end(bytes, start, b"?>")
        } else if rest.starts_with(b"<!") {
            doctype_end(bytes, start)
        } else if rest.get(1).is_some_and(u8::is_ascii_alphabetic) {
            let name_len = rest[1..]
                .iter()
                .position(|b| b.is_ascii_whitespace() || matches!(b, b'/' | b'>'))
                .unwrap_or(rest.len() - 1);
            let name_end = start + 1 + name_len;
            let name = &html[start + 1..name_end];
            match tag_end(bytes, name_end) {
                Some((end, true)) => {
                    if !is_void(name) {
                        out.push_str(&html[copied..end - 2]);
                        out.push_str("></");
                        out.push_str(name);
                        out.push('>');
                        copied = end;
                    }
                    Some(end)
                }
                Some((end, false)) if name.eq_ignore_ascii_case("script") => {
                    find(bytes, end, b"</script")
                }
                Some((end, false)) if name.eq_ignore_ascii_case("style") => {
                    find(bytes, end, b"</style")
                }
                Some((end, false)) => Some(end),
                None => None,
            }
        } else {
            Some(start + 1)
        };
        let Some(next) = next else { break };
        pos = next;
    }
    out.push_str(&html[copied..]);
    out
}

/// Position of the first `needle` at or after `from`, ignoring ASCII case.
fn find(bytes: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    bytes
        .get(from..)?
        .windows(needle.len())
        .position(|w| w.eq_ignore_ascii_case(needle))
        .map(|i| from + i)
}

fn find_end(bytes: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    find(bytes, from, needle).map(|i| i + needle.len())
}

/// End of a `<!...>` declaration, including any `[...]` internal subset.
fn doctype_end(bytes: &[u8], start: usize) -> Option<usize> {
    let stop = start
        + bytes[start..]
            .iter()
            .position(|b| matches!(b, b'>' | b'['))?;
    if bytes[stop] == b'>' {
        return Some(stop + 1);
    }
    find_end(bytes, find(bytes, stop, b"]")?, b">")
}

/// Find the end of a tag, scanning from just after its name. Returns the
/// position after `>` and whether the tag closed itself. As in HTML, quotes
/// only count after `=`, and an unquoted value may end in a slash.
fn tag_end(bytes: &[u8], from: usize) -> Option<(usize, bool)> {
    let mut i = from;
    loop {
        match *bytes.get(i)? {
            b'>' => return Some((i + 1, false)),
            b'/' if bytes.get(i + 1) == Some(&b'>') => return Some((i + 2, true)),
            b'=' => {
                i += 1;
                while bytes.get(i)?.is_ascii_whitespace() {
                    i += 1;
                }
                let first = bytes[i];
                if matches!(first, b'"' | b'\'') {
                    i = find_end(bytes, i + 1, &[first])?;
                } else {
                    while !bytes.get(i)?.is_ascii_whitespace() && bytes[i] != b'>' {
                        i += 1;
                    }
                }
            }
            _ => i += 1,
        }
    }
}

fn is_void(tag: &str) -> bool {
    [
        "br", "hr", "img", "meta", "link", "input", "col", "area", "base", "embed", "source",
        "track", "wbr",
    ]
    .iter()
    .any(|void| tag.eq_ignore_ascii_case(void))
}

#[derive(Debug, Clone, Default)]
struct StyleState {
    span: SpanStyle,
    href: Option<Rc<str>>,
    align: Option<Align>,
    /// Elements walked into so far.
    depth: usize,
    /// Quotes, lists and tables around this point in the output.
    nesting: usize,
}

/// Turns the document tree into blocks, keeping count of what it produces.
struct Walker<'a> {
    limits: &'a Limits,
    blocks: usize,
    inlines: usize,
    href_bytes: usize,
    /// Ids seen so far. Only the first use of each counts.
    ids: HashSet<Arc<str>>,
    /// Ids waiting for the next block, which is the one they belong to.
    anchors: Vec<Arc<str>>,
    /// Set once content has been dropped because of a limit.
    cut: bool,
}

impl<'a> Walker<'a> {
    fn new(limits: &'a Limits) -> Self {
        Self {
            limits,
            blocks: 0,
            inlines: 0,
            href_bytes: 0,
            ids: HashSet::new(),
            anchors: Vec::new(),
            cut: false,
        }
    }

    /// Count one more block, or return false if the chapter has enough. A block
    /// is counted before its content, so that a container is never lost.
    fn take_block(&mut self) -> bool {
        if self.blocks >= self.limits.blocks {
            self.cut = true;
            return false;
        }
        self.blocks += 1;
        true
    }

    /// Note the names that links may use for an element.
    fn note_ids(&mut self, tag: &str, attrs: &[Attribute]) {
        let name = attr(attrs, "name").filter(|_| tag == "a");
        for id in attr(attrs, "id").into_iter().chain(name) {
            if self.ids.len() < MAX_ANCHORS && !self.ids.contains(id) {
                let id: Arc<str> = id.into();
                self.ids.insert(id.clone());
                self.anchors.push(id);
            }
        }
    }

    fn place_anchors(&mut self, out: &mut Vec<Block>) {
        out.extend(self.anchors.drain(..).map(Block::Anchor));
    }

    /// Add a block that holds no others, after the ids that belong to it.
    fn push_block(&mut self, block: Block, out: &mut Vec<Block>) {
        self.place_anchors(out);
        out.push(block);
    }

    fn push_inline(&mut self, inline: Inline, out: &mut Vec<Inline>) {
        if self.inlines >= self.limits.inlines {
            self.cut = true;
            return;
        }
        self.inlines += 1;
        out.push(inline);
    }

    fn push_text(&mut self, text: &str, state: &StyleState, out: &mut Vec<Inline>) {
        if text.is_empty() {
            return;
        }
        let href = state.href.as_deref().filter(|href| {
            self.href_bytes += href.len();
            self.href_bytes <= MAX_HREF_TOTAL
        });
        let inline = Inline::Text {
            text: text.to_owned(),
            style: state.span,
            href: href.map(str::to_owned),
        };
        self.push_inline(inline, out);
    }

    fn walk_blocks(&mut self, node: &Handle, state: &StyleState, out: &mut Vec<Block>) {
        if self.cut {
            return;
        }
        match &node.data {
            NodeData::Element { name, attrs, .. } => {
                let tag = name.local.as_ref();
                let attrs = attrs.borrow();
                if is_hidden(tag, &attrs) {
                    return;
                }
                self.note_ids(tag, &attrs);
                let mut state = state.clone();
                apply_block_attrs(&attrs, &mut state);
                state.depth += 1;

                let can_nest = state.nesting < MAX_BLOCK_NESTING;
                if state.depth > MAX_DEPTH || tag == "table" && !can_nest {
                    let align = state.align.unwrap_or_default();
                    let mut run = Vec::new();
                    self.flatten(node, &state, align, &mut run, Some(out));
                    self.flush_run(&mut run, align, out);
                    return;
                }

                match tag {
                    "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                        if !self.take_block() {
                            return;
                        }
                        let level = tag[1..].parse().unwrap_or(6);
                        let mut inlines = Vec::new();
                        for child in node.children.borrow().iter() {
                            self.walk_inlines(child, &state, &mut inlines);
                        }
                        clean_inlines(&mut inlines);
                        let heading = Block::Heading {
                            level,
                            inlines,
                            align: state.align.unwrap_or_default(),
                        };
                        self.push_block(heading, out);
                    }
                    "p" => {
                        if !self.take_block() {
                            return;
                        }
                        let mut inlines = Vec::new();
                        for child in node.children.borrow().iter() {
                            self.walk_inlines(child, &state, &mut inlines);
                        }
                        clean_inlines(&mut inlines);
                        let paragraph = Block::Paragraph {
                            inlines,
                            align: state.align.unwrap_or_default(),
                            first_indent_em: indent_attr(&attrs),
                        };
                        self.push_block(paragraph, out);
                    }
                    "ul" | "ol" if can_nest => {
                        if !self.take_block() {
                            return;
                        }
                        state.nesting += 1;
                        let ordered = tag == "ol";
                        let start = attrs
                            .iter()
                            .find(|a| a.name.local == local_name!("start"))
                            .and_then(|a| a.value.parse().ok())
                            .unwrap_or(1)
                            .min(MAX_LIST_START);
                        let mut items: Vec<Vec<Block>> = Vec::new();
                        let is_item = |node: &Handle| element_tag(node).as_deref() == Some("li");
                        let children = node.children.borrow();
                        for group in children.chunk_by(|a, b| !is_item(a) && !is_item(b)) {
                            if self.cut {
                                break;
                            }
                            if is_item(&group[0]) {
                                if !self.take_block() {
                                    break;
                                }
                                if let NodeData::Element { attrs, .. } = &group[0].data {
                                    self.note_ids("li", &attrs.borrow());
                                }
                                let mut item = Vec::new();
                                let inner = group[0].children.borrow();
                                self.walk_container(&inner, &state, Align::Left, &mut item);
                                item.shrink_to_fit();
                                items.push(item);
                            } else {
                                // Not valid in a list, but common: keep it with the
                                // item before it.
                                let mut stray = Vec::new();
                                self.walk_container(group, &state, Align::Left, &mut stray);
                                match items.last_mut() {
                                    Some(item) => item.append(&mut stray),
                                    None if !stray.is_empty() => items.push(stray),
                                    None => {}
                                }
                            }
                        }
                        out.push(Block::List {
                            ordered,
                            start,
                            items,
                        });
                    }
                    "blockquote" if can_nest => {
                        if !self.take_block() {
                            return;
                        }
                        state.nesting += 1;
                        let mut inner = Vec::new();
                        let align = state.align.unwrap_or_default();
                        self.walk_container(&node.children.borrow(), &state, align, &mut inner);
                        out.push(Block::Quote(inner));
                    }
                    "pre" => {
                        if !self.take_block() {
                            return;
                        }
                        let mut text = String::new();
                        self.collect_text(node, &mut text);
                        self.push_block(Block::Pre(text), out);
                    }
                    "hr" => {
                        if self.take_block() {
                            self.push_block(Block::Rule, out);
                        }
                    }
                    "table" => {
                        for child in node.children.borrow().iter() {
                            if element_tag(child).as_deref() == Some("caption") {
                                self.walk_blocks(child, &state, out);
                            }
                        }
                        if !self.take_block() {
                            return;
                        }
                        state.nesting += 1;
                        let (rows, header_rows) = self.collect_table_rows(node, &state);
                        if !rows.is_empty() {
                            out.push(Block::Table { rows, header_rows });
                        }
                    }
                    _ => {
                        let align = state.align.unwrap_or_default();
                        self.walk_container(&node.children.borrow(), &state, align, out);
                    }
                }
            }
            _ => {
                for child in node.children.borrow().iter() {
                    self.walk_blocks(child, state, out);
                }
            }
        }
    }

    /// Convert the children of a block container: each run of inline content
    /// becomes one paragraph, and block-level children are handled as blocks.
    fn walk_container(
        &mut self,
        children: &[Handle],
        state: &StyleState,
        align: Align,
        out: &mut Vec<Block>,
    ) {
        let mut run = Vec::new();
        self.walk_flow(children, state, align, &mut run, out);
        self.flush_run(&mut run, align, out);
    }

    /// Gather inline content into `run`, looking through inline elements so that a
    /// block nested in one (`<a><div>`, `<font><p>`) still ends the run.
    fn walk_flow(
        &mut self,
        children: &[Handle],
        state: &StyleState,
        align: Align,
        run: &mut Vec<Inline>,
        out: &mut Vec<Block>,
    ) {
        for child in children {
            if self.cut {
                return;
            }
            match &child.data {
                NodeData::Element { name, attrs, .. } => {
                    let tag = name.local.as_ref();
                    if is_block_level(tag) {
                        self.flush_run(run, align, out);
                        self.walk_blocks(child, state, out);
                    } else if matches!(tag, "br" | "img" | "svg") {
                        self.walk_inlines(child, state, run);
                    } else if state.depth >= MAX_DEPTH {
                        self.flatten(child, state, align, run, Some(out));
                    } else if let Some(state) = inline_state(tag, &attrs.borrow(), state) {
                        self.note_ids(tag, &attrs.borrow());
                        self.walk_flow(&child.children.borrow(), &state, align, run, out);
                    }
                }
                _ => self.walk_inlines(child, state, run),
            }
        }
    }

    /// Turn the gathered run into a paragraph. An image that is not surrounded by
    /// text becomes a block of its own, because only block images are drawn as
    /// pictures.
    fn flush_run(&mut self, run: &mut Vec<Inline>, align: Align, out: &mut Vec<Block>) {
        clean_inlines(run);
        let is_text = |inline: Option<&Inline>| matches!(inline, Some(Inline::Text { .. }));
        let standalone: Vec<bool> = (0..run.len())
            .map(|i| {
                matches!(run[i], Inline::Image { .. })
                    && !(i > 0 && is_text(run.get(i - 1)) && is_text(run.get(i + 1)))
            })
            .collect();
        let mut line = Vec::new();
        for (inline, standalone) in run.drain(..).zip(standalone) {
            match inline {
                Inline::Image { src, alt } if standalone => {
                    self.push_paragraph(&mut line, align, out);
                    if self.take_block() {
                        self.push_block(Block::Image { src, alt }, out);
                    }
                }
                inline => line.push(inline),
            }
        }
        self.push_paragraph(&mut line, align, out);
    }

    /// Push `line` as a paragraph without its outer line breaks, unless it is blank.
    fn push_paragraph(&mut self, line: &mut Vec<Inline>, align: Align, out: &mut Vec<Block>) {
        while matches!(line.last(), Some(Inline::Break)) {
            line.pop();
        }
        let breaks = line
            .iter()
            .take_while(|i| matches!(i, Inline::Break))
            .count();
        line.drain(..breaks);
        if let Some(Inline::Text { text, .. }) = line.first_mut()
            && text.starts_with(' ')
        {
            text.remove(0);
        }
        let blank = line.iter().all(|i| match i {
            Inline::Text { text, .. } => text.trim().is_empty(),
            Inline::Break => true,
            Inline::Image { .. } => false,
        });
        let mut inlines = std::mem::take(line);
        inlines.shrink_to_fit();
        if !blank && self.take_block() {
            let paragraph = Block::Paragraph {
                inlines,
                align,
                first_indent_em: 0.0,
            };
            self.push_block(paragraph, out);
        }
    }

    fn walk_inlines(&mut self, node: &Handle, state: &StyleState, out: &mut Vec<Inline>) {
        if self.cut {
            return;
        }
        match &node.data {
            NodeData::Text { contents } => self.push_text(&contents.borrow(), state, out),
            NodeData::Element { name, attrs, .. } => {
                let tag = name.local.as_ref();
                let attrs = attrs.borrow();
                let Some(state) = inline_state(tag, &attrs, state) else {
                    return;
                };
                self.note_ids(tag, &attrs);

                match tag {
                    "br" => self.push_inline(Inline::Break, out),
                    "img" => {
                        if let Some(src) = image_src(&attrs) {
                            let alt = attr(&attrs, "alt").unwrap_or_default().to_owned();
                            self.push_inline(Inline::Image { src, alt }, out);
                        }
                    }
                    "svg" => {
                        if let Some(src) = find_svg_image(node) {
                            let alt = String::new();
                            self.push_inline(Inline::Image { src, alt }, out);
                        }
                    }
                    _ if state.depth > MAX_DEPTH => {
                        self.flatten(node, &state, Align::default(), out, None);
                    }
                    _ => {
                        for child in node.children.borrow().iter() {
                            self.walk_inlines(child, &state, out);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// Gather the content of an element that is nested too deeply to walk: its
    /// text and images, without further styling. Blocks in it end the run if there
    /// is an `out` to put paragraphs in, and otherwise only separate words.
    fn flatten(
        &mut self,
        node: &Handle,
        state: &StyleState,
        align: Align,
        run: &mut Vec<Inline>,
        mut out: Option<&mut Vec<Block>>,
    ) {
        // `None` marks the end of a block.
        let mut pending = vec![Some(node.clone())];
        while let Some(next) = pending.pop() {
            if self.cut {
                return;
            }
            let mut is_boundary = next.is_none();
            if let Some(node) = &next {
                match &node.data {
                    NodeData::Element { name, attrs, .. } => {
                        let tag = name.local.as_ref();
                        if matches!(tag, "br" | "img" | "svg") {
                            self.walk_inlines(node, state, run);
                        } else if !is_hidden(tag, &attrs.borrow()) {
                            is_boundary = is_block_boundary(tag);
                            if is_boundary {
                                pending.push(None);
                            }
                            pending.extend(node.children.borrow().iter().rev().cloned().map(Some));
                        }
                    }
                    _ => self.walk_inlines(node, state, run),
                }
            }
            if is_boundary {
                match &mut out {
                    Some(out) => self.flush_run(run, align, out),
                    None => self.push_text(" ", state, run),
                }
            }
            // Only now, so that they do not go to the text before a boundary.
            if let Some(node) = &next
                && let NodeData::Element { name, attrs, .. } = &node.data
            {
                self.note_ids(&name.local, &attrs.borrow());
            }
        }
    }

    /// The text of an element, without its markup.
    fn collect_text(&mut self, node: &Handle, out: &mut String) {
        let mut pending = vec![node.clone()];
        while let Some(node) = pending.pop() {
            if let NodeData::Element { name, attrs, .. } = &node.data {
                self.note_ids(&name.local, &attrs.borrow());
            }
            match &node.data {
                NodeData::Text { contents } => out.push_str(&contents.borrow()),
                NodeData::Element { name, .. } if name.local == local_name!("br") => out.push('\n'),
                _ => pending.extend(node.children.borrow().iter().rev().cloned()),
            }
        }
    }

    /// The rows of a table, and how many of the first ones are header rows: in
    /// a `<thead>`, or with nothing but `<th>` cells.
    fn collect_table_rows(
        &mut self,
        table: &Handle,
        state: &StyleState,
    ) -> (Vec<Vec<Vec<Block>>>, usize) {
        let mut rows = Vec::new();
        let mut header_rows = 0;
        // Each part of the table, and whether it is in a `<thead>`.
        let mut pending = vec![(table.clone(), false)];
        while let Some((node, in_head)) = pending.pop() {
            if self.cut {
                break;
            }
            let NodeData::Element { name, attrs, .. } = &node.data else {
                continue;
            };
            let tag = name.local.as_ref();
            self.note_ids(tag, &attrs.borrow());
            if tag != "tr" {
                let in_head = tag == "thead";
                let children = node.children.borrow();
                let is_part = |node: &&Handle| {
                    matches!(
                        element_tag(node).as_deref(),
                        Some("tr" | "thead" | "tbody" | "tfoot")
                    )
                };
                let parts = children.iter().rev().filter(is_part);
                pending.extend(parts.map(|part| (part.clone(), in_head)));
                continue;
            }
            let mut cells = Vec::new();
            let mut is_header = true;
            for cell in node.children.borrow().iter() {
                let NodeData::Element { name, attrs, .. } = &cell.data else {
                    continue;
                };
                let tag = name.local.as_ref();
                if !matches!(tag, "td" | "th") {
                    continue;
                }
                if !self.take_block() {
                    break;
                }
                self.note_ids(tag, &attrs.borrow());
                let mut state = state.clone();
                if tag == "th" {
                    state.span.bold = true;
                } else {
                    is_header = in_head;
                }
                let mut blocks = Vec::new();
                self.walk_container(&cell.children.borrow(), &state, Align::Left, &mut blocks);
                blocks.shrink_to_fit();
                cells.push(blocks);
            }
            if !cells.is_empty() {
                if is_header && header_rows == rows.len() {
                    header_rows += 1;
                }
                rows.push(cells);
            }
        }
        (rows, header_rows)
    }
}

/// The style inside an inline element, or `None` if its content is not shown.
fn inline_state(tag: &str, attrs: &[Attribute], state: &StyleState) -> Option<StyleState> {
    if is_hidden(tag, attrs) {
        return None;
    }
    let mut state = state.clone();
    state.depth += 1;
    apply_inline_tag(tag, &mut state);
    apply_style_attr(attrs, &mut state);
    if tag == "a"
        && let Some(href) = attr(attrs, "href")
    {
        let href = href.trim();
        if href.len() > MAX_HREF_LEN {
            state.href = None;
        } else if !matches!(href, "" | "#") {
            state.href = Some(href.into());
        }
    }
    Some(state)
}

fn apply_inline_tag(tag: &str, state: &mut StyleState) {
    let mut extra = SpanStyle::new();
    match tag {
        "strong" | "b" => extra.bold = true,
        "em" | "i" | "cite" | "var" | "dfn" | "address" => extra.italic = true,
        "u" | "ins" => extra.underline = true,
        "s" | "strike" | "del" => extra.strike = true,
        "code" | "tt" | "kbd" | "samp" => extra.code = true,
        "sup" => extra.superscript = true,
        "sub" => extra.subscript = true,
        "small" => extra.scale *= 0.85,
        "big" => extra.scale *= 1.15,
        _ => {}
    }
    state.span = state.span.merged(&extra);
}

fn apply_block_attrs(attrs: &[Attribute], state: &mut StyleState) {
    if let Some(align) = attr(attrs, "align").and_then(parse_align) {
        state.align = Some(align);
    }
    apply_style_attr(attrs, state);
}

fn apply_style_attr(attrs: &[Attribute], state: &mut StyleState) {
    for (key, value) in style_attr(attrs) {
        match key {
            "font-weight" => {
                if matches!(value, "bold" | "bolder" | "600" | "700" | "800" | "900") {
                    state.span.bold = true;
                }
            }
            "font-style" => {
                if value == "italic" || value == "oblique" {
                    state.span.italic = true;
                }
            }
            "text-decoration" => {
                if value.contains("underline") {
                    state.span.underline = true;
                }
                if value.contains("line-through") {
                    state.span.strike = true;
                }
            }
            "text-align" => {
                if let Some(align) = parse_align(value) {
                    state.align = Some(align);
                }
            }
            "font-size" => {
                if let Some(scale) = parse_font_size(value, state.span.scale) {
                    state.span.scale = clamp_scale(scale);
                }
            }
            _ => {}
        }
    }
}

/// The scale a `font-size` asks for inside text of the scale `parent`. Sizes
/// in fixed units are ignored, so that the reader's own size still counts.
fn parse_font_size(value: &str, parent: f32) -> Option<f32> {
    let value = value.trim();
    let (number, unit) = if let Some(number) = value.strip_suffix("rem") {
        (number, 1.0)
    } else if let Some(number) = value.strip_suffix("em") {
        (number, parent)
    } else if let Some(number) = value.strip_suffix('%') {
        (number, parent / 100.0)
    } else {
        return parse_font_size_keyword(value).map(|scale| scale * parent);
    };
    let number = number.trim().parse::<f32>().ok()?;
    (number.is_finite() && number >= 0.0).then_some(number * unit)
}

fn parse_font_size_keyword(value: &str) -> Option<f32> {
    Some(match value {
        "xx-small" => 0.7,
        "x-small" => 0.78,
        "small" => 0.86,
        "medium" => 1.0,
        "large" => 1.15,
        "x-large" => 1.3,
        "xx-large" => 1.5,
        "smaller" => 0.85,
        "larger" => 1.2,
        _ => return None,
    })
}

fn parse_align(value: &str) -> Option<Align> {
    Some(match value.trim() {
        "center" | "centre" => Align::Center,
        "right" => Align::Right,
        "justify" => Align::Justify,
        "left" | "start" => Align::Left,
        _ => return None,
    })
}

fn indent_attr(attrs: &[Attribute]) -> f32 {
    style_attr(attrs)
        .find(|(k, _)| *k == "text-indent")
        .and_then(|(_, v)| parse_indent_em(v))
        .unwrap_or(0.0)
}

/// Convert a CSS length to em. Percentages and unknown units are ignored.
fn parse_indent_em(value: &str) -> Option<f32> {
    let (number, per_em) = if let Some(number) = value.strip_suffix("em") {
        (number, 1.0)
    } else if let Some(number) = value.strip_suffix("px") {
        (number, 16.0)
    } else {
        (value.strip_suffix("pt")?, 12.0)
    };
    let em = number.trim().parse::<f32>().ok()? / per_em;
    em.is_finite().then(|| em.clamp(0.0, 4.0))
}

/// The declarations of a `style` attribute, as left by `tidy_style`.
fn style_attr(attrs: &[Attribute]) -> impl Iterator<Item = (&str, &str)> {
    attr(attrs, "style")
        .unwrap_or_default()
        .split(';')
        .filter_map(|pair| pair.split_once(':'))
}

fn attr<'a>(attrs: &'a [Attribute], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|a| a.name.local.as_ref() == name)
        .map(|a| a.value.as_ref())
}

fn image_src(attrs: &[Attribute]) -> Option<String> {
    let src = attr(attrs, "src")
        .or_else(|| attr(attrs, "href"))
        .or_else(|| attr(attrs, "xlink:href"));
    match src {
        Some(src) => checked_src(src),
        None => {
            let index = attr(attrs, "recindex")?.trim().parse::<u32>().ok()?;
            Some(format!("recindex:{index:06}"))
        }
    }
}

/// An image source, unless it is empty or longer than any real one.
fn checked_src(src: &str) -> Option<String> {
    let src = src.trim();
    let is_data = src
        .get(..5)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("data:"));
    let limit = if is_data {
        MAX_DATA_URI_LEN
    } else {
        MAX_HREF_LEN
    };
    (!src.is_empty() && src.len() <= limit).then(|| src.to_owned())
}

fn find_svg_image(svg: &Handle) -> Option<String> {
    let mut pending = vec![svg.clone()];
    while let Some(node) = pending.pop() {
        if let NodeData::Element { name, attrs, .. } = &node.data
            && name.local.as_ref() == "image"
        {
            let attrs = attrs.borrow();
            let src = attr(&attrs, "href").or_else(|| attr(&attrs, "xlink:href"));
            if let Some(src) = src.and_then(checked_src) {
                return Some(src);
            }
        }
        pending.extend(node.children.borrow().iter().rev().cloned());
    }
    None
}

fn element_tag(node: &Handle) -> Option<String> {
    match &node.data {
        NodeData::Element { name, .. } => Some(name.local.to_string()),
        _ => None,
    }
}

fn is_hidden(tag: &str, attrs: &[Attribute]) -> bool {
    is_skipped(tag)
        || style_attr(attrs)
            .any(|(k, v)| k == "display" && v == "none" || k == "visibility" && v == "hidden")
}

fn is_skipped(tag: &str) -> bool {
    matches!(
        tag,
        "script" | "style" | "head" | "title" | "meta" | "link" | "noscript" | "template"
    )
}

/// Whether text on either side of the tag belongs to separate paragraphs.
fn is_block_boundary(tag: &str) -> bool {
    is_block_level(tag) || matches!(tag, "caption" | "td" | "th" | "tr")
}

fn is_block_level(tag: &str) -> bool {
    matches!(
        tag,
        "html"
            | "body"
            | "p"
            | "div"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "ul"
            | "ol"
            | "li"
            | "dl"
            | "dt"
            | "dd"
            | "blockquote"
            | "pre"
            | "hr"
            | "table"
            | "section"
            | "article"
            | "figure"
            | "figcaption"
            | "header"
            | "footer"
            | "nav"
            | "aside"
            | "main"
            | "address"
            | "center"
            | "details"
            | "summary"
            | "fieldset"
            | "form"
            | "hgroup"
            | "mbp:pagebreak"
    )
}

/// Collapse whitespace across inline fragments and trim the ends and the start
/// of each line. Only ASCII whitespace collapses; non-breaking spaces stay.
fn clean_inlines(inlines: &mut Vec<Inline>) {
    let mut cleaned: Vec<Inline> = Vec::with_capacity(inlines.len());
    let mut pending_space = false;
    for inline in inlines.drain(..) {
        match inline {
            Inline::Text { text, style, href } => {
                let mut collapsed = String::with_capacity(text.len());
                let mut ws = pending_space;
                for ch in text.chars() {
                    if ch.is_ascii_whitespace() {
                        ws = true;
                    } else {
                        let line_start = collapsed.is_empty()
                            && matches!(cleaned.last(), None | Some(Inline::Break));
                        if ws && !line_start {
                            collapsed.push(' ');
                        }
                        ws = false;
                        collapsed.push(ch);
                    }
                }
                pending_space = ws;
                if !collapsed.is_empty() {
                    cleaned.push(Inline::Text {
                        text: collapsed,
                        style,
                        href,
                    });
                }
            }
            Inline::Break => {
                cleaned.push(Inline::Break);
                pending_space = false;
            }
            Inline::Image { src, alt } => {
                cleaned.push(Inline::Image { src, alt });
                pending_space = false;
            }
        }
    }
    *inlines = cleaned;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn first_paragraph(blocks: &[Block]) -> String {
        blocks
            .iter()
            .find_map(|b| match b {
                Block::Paragraph { inlines, .. } => Some(
                    inlines
                        .iter()
                        .map(|i| match i {
                            Inline::Text { text, .. } => text.clone(),
                            _ => String::new(),
                        })
                        .collect::<String>(),
                ),
                _ => None,
            })
            .unwrap_or_default()
    }

    #[test]
    fn parses_headings_and_paragraphs() {
        let blocks =
            parse_blocks("<html><body><h1>Title</h1><p>One <b>bold</b> word.</p></body></html>");
        assert!(matches!(blocks[0], Block::Heading { level: 1, .. }));
        assert_eq!(first_paragraph(&blocks), "One bold word.");
        let Block::Paragraph { inlines, .. } = &blocks[1] else {
            panic!("expected paragraph");
        };
        assert!(matches!(&inlines[1], Inline::Text { style, .. } if style.bold));
    }

    #[test]
    fn plain_text_uses_the_full_font_scale() {
        let blocks = parse_blocks("<p>plain decade</p>");
        let Block::Paragraph { inlines, .. } = &blocks[0] else {
            panic!("expected paragraph");
        };
        for inline in inlines {
            if let Inline::Text { style, .. } = inline {
                assert_eq!(style.scale, 1.0);
            }
        }
    }

    #[test]
    fn collapses_whitespace_across_nodes() {
        let blocks = parse_blocks("<p>Hello   <i>  world </i> again</p>");
        assert_eq!(first_paragraph(&blocks), "Hello world again");
    }

    #[test]
    fn parses_lists_and_quotes() {
        let blocks =
            parse_blocks("<ul><li>one</li><li>two</li></ul><blockquote><p>quoted</p></blockquote>");
        match &blocks[0] {
            Block::List { ordered, items, .. } => {
                assert!(!ordered);
                assert_eq!(items.len(), 2);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(matches!(&blocks[1], Block::Quote(inner) if inner.len() == 1));
    }

    #[test]
    fn keeps_links_and_images() {
        let blocks = parse_blocks(
            "<p><a href=\"https://example.com\">site</a> <img src=\"img/a.png\" alt=\"A\"/></p>",
        );
        let Block::Paragraph { inlines, .. } = &blocks[0] else {
            panic!("expected paragraph");
        };
        assert!(
            matches!(&inlines[0], Inline::Text { href: Some(h), .. } if h == "https://example.com")
        );
        assert!(matches!(&inlines[1], Inline::Image { src, .. } if src == "img/a.png"));
    }

    #[test]
    fn maps_mobi_recindex_images() {
        let blocks = parse_blocks("<p><img recindex=\"00012\"/></p>");
        let Block::Paragraph { inlines, .. } = &blocks[0] else {
            panic!("expected paragraph");
        };
        assert!(matches!(&inlines[0], Inline::Image { src, .. } if src == "recindex:000012"));
    }

    #[test]
    fn malformed_markup_does_not_panic() {
        let blocks = parse_blocks("<p>unclosed <b>bold <i>and more</p><div></div>");
        assert!(!blocks.is_empty());
        let _ = parse_blocks("<<<>>>");
        let _ = parse_blocks("");
    }

    #[test]
    fn honours_inline_style_and_align() {
        let blocks = parse_blocks("<p style=\"text-align:center;font-weight:bold\">centred</p>");
        match &blocks[0] {
            Block::Paragraph { inlines, align, .. } => {
                assert_eq!(*align, Align::Center);
                assert!(matches!(&inlines[0], Inline::Text { style, .. } if style.bold));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn skips_hidden_and_script_content() {
        let blocks =
            parse_blocks("<script>evil()</script><p style=\"display:none\">hidden</p><p>shown</p>");
        assert_eq!(blocks.len(), 1);
        assert_eq!(first_paragraph(&blocks), "shown");
    }

    /// The text of a paragraph or heading, with breaks as `|` and images as `*`.
    fn text_of(block: &Block) -> String {
        let (Block::Paragraph { inlines, .. } | Block::Heading { inlines, .. }) = block else {
            panic!("expected text, got {block:?}");
        };
        inlines
            .iter()
            .map(|i| match i {
                Inline::Text { text, .. } => text.as_str(),
                Inline::Break => "|",
                Inline::Image { .. } => "*",
            })
            .collect()
    }

    fn texts(blocks: &[Block]) -> Vec<String> {
        blocks.iter().map(text_of).collect()
    }

    fn list_items(block: &Block) -> &[Vec<Block>] {
        let Block::List { items, .. } = block else {
            panic!("expected list, got {block:?}");
        };
        items
    }

    fn indent_of(style: &str) -> f32 {
        let blocks = parse_blocks(&format!("<p style=\"text-indent:{style}\">x</p>"));
        let Block::Paragraph {
            first_indent_em, ..
        } = &blocks[0]
        else {
            panic!("expected paragraph");
        };
        *first_indent_em
    }

    #[test]
    fn self_closed_head_elements_do_not_swallow_the_chapter() {
        for head in ["<title/>", "<script src=\"kobo.js\"/>", "<style />"] {
            let blocks = parse_blocks(&format!(
                "<?xml version=\"1.0\"?><html><head>{head}</head><body><p>shown</p></body></html>"
            ));
            assert_eq!(texts(&blocks), ["shown"], "{head}");
        }
    }

    #[test]
    fn self_closed_inline_elements_do_not_leak() {
        let blocks = parse_blocks("<p><i/>plain <a href=\"x.xhtml\"/>text</p>");
        let Block::Paragraph { inlines, .. } = &blocks[0] else {
            panic!("expected paragraph");
        };
        assert_eq!(text_of(&blocks[0]), "plain text");
        for inline in inlines {
            assert!(
                matches!(inline, Inline::Text { style, href: None, .. } if !style.italic),
                "{inline:?}"
            );
        }
    }

    #[test]
    fn expands_only_self_closed_non_void_elements() {
        for (input, expected) in [
            ("<a id=\"x\"/>", "<a id=\"x\"></a>"),
            ("<a title=\"1 > 0 />\" />é", "<a title=\"1 > 0 />\" ></a>é"),
            ("<a title = 'it \"/>'/>", "<a title = 'it \"/>'></a>"),
            ("<é/><xé/>", "<é/><xé></xé>"),
            ("<p title=\"é\"><I/></p>", "<p title=\"é\"><I></I></p>"),
        ] {
            assert_eq!(expand_self_closing(input), expected);
        }
        for unchanged in [
            "<br/><HR /><img src=\"a\"/><wbr/>",
            "<!-- <i/> --><!--><b></b>",
            "<![CDATA[ > <i/> ]]>",
            "<?pi > <i/> ?>",
            "<!DOCTYPE html [ <!ENTITY a \"<i/>\"> ]>",
            "<script>if (a<b && c == \"<i/>\") {}</script>",
            "<a href=http://example.com/>link</a>",
        ] {
            assert_eq!(expand_self_closing(unchanged), unchanged);
            let followed = format!("{unchanged}<i/>");
            assert_eq!(
                expand_self_closing(&followed),
                format!("{unchanged}<i></i>")
            );
        }
    }

    #[test]
    fn self_closing_scan_survives_truncated_input() {
        for input in [
            "<",
            "a <",
            "< /",
            "</",
            "<!",
            "<!-",
            "<!--",
            "<!-- <i/>",
            "<![CDATA[",
            "<?",
            "<!D [",
            "<!D ]",
            "<a",
            "<a/",
            "<a ",
            "<a b",
            "<a b=",
            "<a b= ",
            "<a b=\"",
            "<a b='é/>",
            "<a b=é",
            "<é",
            "<script>",
            "<script",
            "<style>é",
        ] {
            assert_eq!(expand_self_closing(input), input);
            let _ = parse_blocks(input);
        }
        // Every prefix of a document must be safe, wherever it is cut.
        let doc = "<!DOCTYPE x [é]><?x é?><!--é--><a é='é/>' b=é/><é/><i é/><script>é</script>é";
        for (end, _) in doc.char_indices() {
            let _ = expand_self_closing(&doc[..end]);
        }
    }

    #[test]
    fn self_closing_scan_is_linear() {
        // Quadratic work on inputs of this size would take minutes.
        for unit in [
            "<",
            "<a ",
            "<a b=\"",
            "<!--",
            "<?a>",
            "<!D [",
            "<![CDATA[",
            "<script>",
            "<i/>",
        ] {
            let _ = expand_self_closing(&unit.repeat(500_000));
        }
    }

    #[test]
    fn container_text_stays_one_styled_paragraph() {
        for tag in ["div", "section", "figcaption", "dd", "aside", "unknown"] {
            let blocks = parse_blocks(&format!(
                "<{tag}>Hello <i>big</i>\n world, <a href=\"c0.xhtml\">link</a><br/>\n end</{tag}>"
            ));
            assert_eq!(texts(&blocks), ["Hello big world, link|end"], "{tag}");
            let Block::Paragraph { inlines, .. } = &blocks[0] else {
                panic!("expected paragraph");
            };
            assert!(matches!(&inlines[1], Inline::Text { style, .. } if style.italic));
            assert!(inlines.iter().any(|i| matches!(
                i,
                Inline::Text { text, href: Some(h), .. } if text == " link" && h == "c0.xhtml"
            )));
        }
    }

    #[test]
    fn blocks_split_runs_of_container_text() {
        let blocks = parse_blocks("<div>\n one <b>two</b>\n<p>three</p> \n <br/> four </div>");
        assert_eq!(texts(&blocks), ["one two", "three", "four"]);
        assert!(parse_blocks("<div> \n <span> </span><br/></div>").is_empty());

        let blocks = parse_blocks("<blockquote>a <i>b</i><p>c</p>d</blockquote>");
        let Block::Quote(inner) = &blocks[0] else {
            panic!("expected quote");
        };
        assert_eq!(texts(inner), ["a b", "c", "d"]);

        let blocks = parse_blocks("<dl><dt>term</dt><dd>meaning</dd></dl>");
        assert_eq!(texts(&blocks), ["term", "meaning"]);
    }

    #[test]
    fn blocks_inside_inline_elements_stay_separate() {
        let blocks = parse_blocks("<div>x<a href=\"c.xhtml\"><div>a</div><div>b</div></a></div>");
        assert_eq!(texts(&blocks), ["x", "a", "b"]);
        let Block::Paragraph { inlines, .. } = &blocks[1] else {
            panic!("expected paragraph");
        };
        assert!(matches!(&inlines[0], Inline::Text { href: Some(h), .. } if h == "c.xhtml"));
    }

    #[test]
    fn container_images_are_still_drawn_as_blocks() {
        let blocks = parse_blocks("<div><span><img src=\"cover.png\"/></span></div>");
        assert!(matches!(&blocks[..], [Block::Image { src, .. }] if src == "cover.png"));
        let blocks = parse_blocks("<div><svg><image xlink:href=\"cover.png\"/></svg></div>");
        assert!(matches!(&blocks[..], [Block::Image { src, .. }] if src == "cover.png"));

        let blocks = parse_blocks("<div>above<br/><img src=\"a.png\"/> Caption</div>");
        assert_eq!(blocks.len(), 3);
        assert_eq!(text_of(&blocks[0]), "above");
        assert!(matches!(&blocks[1], Block::Image { .. }));
        assert_eq!(text_of(&blocks[2]), "Caption");

        let blocks = parse_blocks("<div>mid <img src=\"a.png\"/> sentence</div>");
        assert_eq!(texts(&blocks), ["mid* sentence"]);
    }

    #[test]
    fn stray_list_content_joins_the_previous_item() {
        let blocks =
            parse_blocks("<ul><li>a</li><ul><li>b</li></ul>stray <i>text</i><li>c</li></ul>");
        let items = list_items(&blocks[0]);
        assert_eq!(items.len(), 2);
        assert_eq!(text_of(&items[0][0]), "a");
        assert_eq!(text_of(&list_items(&items[0][1])[0][0]), "b");
        assert_eq!(text_of(&items[0][2]), "stray text");
        assert_eq!(texts(&items[1]), ["c"]);

        let blocks = parse_blocks("<ol>\n<p>first</p>\n<li>a</li>\n</ol>");
        let items = list_items(&blocks[0]);
        assert_eq!(items.len(), 2);
        assert_eq!(texts(&items[0]), ["first"]);
    }

    #[test]
    fn table_captions_come_before_the_table() {
        let blocks = parse_blocks(
            "<table><caption>Table <b>1</b></caption><tr><td>a <i>b</i></td></tr></table>",
        );
        assert_eq!(text_of(&blocks[0]), "Table 1");
        let Block::Table { rows, .. } = &blocks[1] else {
            panic!("expected table");
        };
        assert_eq!(texts(&rows[0][0]), ["a b"]);
    }

    #[test]
    fn lines_after_a_break_have_no_leading_space() {
        let blocks = parse_blocks("<p>one<br/>\n  two<br/>\n <i> three</i></p>");
        assert_eq!(text_of(&blocks[0]), "one|two|three");
    }

    #[test]
    fn keeps_non_breaking_spaces() {
        let blocks = parse_blocks("<p>&nbsp;&nbsp;a&nbsp; \t\u{2003}b&nbsp;</p>");
        assert_eq!(text_of(&blocks[0]), "\u{a0}\u{a0}a\u{a0} \u{2003}b\u{a0}");
    }

    #[test]
    fn text_indent_is_measured_in_em() {
        for (style, expected) in [
            ("1.5em", 1.5),
            ("24px", 1.5),
            ("18 pt", 1.5),
            ("1e30em", 4.0),
            ("-2em", 0.0),
            ("0", 0.0),
            ("5%", 0.0),
            ("3vw", 0.0),
            ("nanem", 0.0),
            ("infpx", 0.0),
            ("1e99em", 0.0),
            ("em", 0.0),
        ] {
            assert_eq!(indent_of(style), expected, "{style}");
        }
    }

    /// Run a test on a stack far smaller than the interface thread's.
    fn on_a_small_stack(test: impl FnOnce() + Send + 'static) {
        std::thread::Builder::new()
            .stack_size(512 * 1024)
            .spawn(test)
            .expect("thread starts")
            .join()
            .expect("test passes");
    }

    /// Visit every block, however deep, and return the deepest nesting. Only
    /// used on output that is meant to be shallow.
    fn visit(blocks: &[Block], see: &mut impl FnMut(&Block)) -> usize {
        let mut deepest = 0;
        for block in blocks {
            see(block);
            let nested: Vec<&Vec<Block>> = match block {
                Block::Quote(inner) => vec![inner],
                Block::List { items, .. } => items.iter().collect(),
                Block::Table { rows, .. } => rows.iter().flatten().collect(),
                _ => continue,
            };
            for inner in nested {
                deepest = deepest.max(1 + visit(inner, see));
            }
        }
        deepest
    }

    fn all_inlines(blocks: &[Block]) -> Vec<Inline> {
        let mut all = Vec::new();
        visit(blocks, &mut |block| {
            if let Block::Paragraph { inlines, .. } | Block::Heading { inlines, .. } = block {
                all.extend(inlines.iter().cloned());
            }
        });
        all
    }

    fn all_text(blocks: &[Block]) -> String {
        let mut text = String::new();
        visit(blocks, &mut |block| match block {
            Block::Paragraph { .. } | Block::Heading { .. } => {
                text.push_str(&text_of(block));
                text.push('\n');
            }
            Block::Pre(pre) => text.push_str(pre),
            _ => {}
        });
        text
    }

    fn is_cut_short(blocks: &[Block]) -> bool {
        matches!(blocks.last(), Some(last @ Block::Paragraph { .. }) if text_of(last) == CUT_SHORT)
    }

    /// Limits without the time limit, so that slow machines get the same result.
    fn untimed() -> Limits {
        Limits {
            time: Duration::MAX,
            ..MIN_LIMITS
        }
    }

    #[test]
    fn deep_nesting_is_flattened_without_losing_text() {
        on_a_small_stack(|| {
            for (open, close) in [
                ("<div>", "</div>"),
                ("<span>", "</span>"),
                ("<b>", "</b>"),
                ("<blockquote>", "</blockquote>"),
                ("<ul><li>", "</li></ul>"),
                ("<ul>", "</ul>"),
                ("<table><tr><td>", "</td></tr></table>"),
                ("<pre>", "</pre>"),
                ("<svg>", "</svg>"),
                ("<object>", "</object>"),
                ("<template>", "</template>"),
            ] {
                for depth in [70, 1_000, 100_000] {
                    let html = format!(
                        "<p>before</p>{}middle{}<p>after</p>",
                        open.repeat(depth),
                        close.repeat(depth)
                    );
                    let blocks = parse_blocks_within(&html, &untimed());
                    let text = all_text(&blocks);
                    assert!(text.contains("before"), "{open} {depth}");
                    if !matches!(open, "<svg>" | "<template>") {
                        assert!(text.contains("middle"), "{open} {depth}");
                    }
                    assert!(text.contains("after"), "{open} {depth}");
                    assert!(!is_cut_short(&blocks), "{open} {depth}");
                    assert!(visit(&blocks, &mut |_| {}) <= MAX_BLOCK_NESTING);
                }
            }
        });
    }

    #[test]
    fn unclosed_nesting_keeps_later_paragraphs_apart() {
        on_a_small_stack(|| {
            for depth in [100, 1_000] {
                let html = format!("{}<p>one</p><p>two</p>", "<blockquote>".repeat(depth));
                let blocks = parse_blocks(&html);
                assert_eq!(all_text(&blocks), "one\ntwo\n", "{depth}");
            }
            let html = format!(
                "{}<div>one</div>two<table><tr><td>three</td><td>four</td></tr></table>",
                "<div>".repeat(1_000)
            );
            let text = all_text(&parse_blocks(&html));
            let words: Vec<&str> = text.split_whitespace().collect();
            assert_eq!(words, ["one", "two", "three", "four"]);
        });
    }

    #[test]
    fn flattened_content_keeps_images_and_hides_scripts() {
        let html = format!(
            "{}<p>a</p><script>evil()</script><i style=\"display:none\">no</i><img src=\"x.png\"/>b",
            "<div>".repeat(100)
        );
        let blocks = parse_blocks(&html);
        assert_eq!(blocks.len(), 3);
        assert_eq!(text_of(&blocks[0]), "a");
        assert!(matches!(&blocks[1], Block::Image { src, .. } if src == "x.png"));
        assert_eq!(text_of(&blocks[2]), "b");
    }

    #[test]
    fn reopened_formatting_stops_at_the_node_limit() {
        // Inside a paragraph, so that each later one has to reopen them all.
        let mut html = String::from("<p>");
        for i in 0..300 {
            html.push_str(&format!("<b style=\"font-size:{i}px\">"));
        }
        html.push_str(&"<p>x".repeat(20_000));
        let limits = Limits {
            // Well above what the paragraphs alone would need.
            nodes: 100_000,
            ..untimed()
        };
        let (_, whole) = parse_tree(&html, &limits);
        assert!(!whole);

        let filter = TokenFilter::new(limits.nodes);
        let tokenizer = Tokenizer::new(filter, Default::default());
        let input = BufferQueue::default();
        input.push_back(html.as_str().into());
        while !matches!(tokenizer.feed(&input), TokenizerResult::Done) {}
        // One token may overshoot, by the formatting elements it reopens.
        assert!(tokenizer.sink.tree.sink.nodes.get() < limits.nodes + 2 * MAX_OPEN);

        let blocks = parse_blocks_within(&html, &limits);
        assert!(blocks.len() > 10);
        assert!(is_cut_short(&blocks));
    }

    #[test]
    fn long_chapters_are_cut_short_with_a_note() {
        let paragraphs = "<p>x</p>".repeat(50);
        for (limits, expected) in [
            (untimed(), 50),
            (
                Limits {
                    input: 8 * 20 + 2,
                    ..untimed()
                },
                21,
            ),
            (
                Limits {
                    blocks: 20,
                    ..untimed()
                },
                21,
            ),
            (
                Limits {
                    time: Duration::ZERO,
                    ..MIN_LIMITS
                },
                1,
            ),
        ] {
            let blocks = parse_blocks_within(&paragraphs, &limits);
            assert_eq!(blocks.len(), expected);
            assert_eq!(is_cut_short(&blocks), expected != 50);
        }

        let limits = Limits {
            inlines: 20,
            ..untimed()
        };
        let blocks = parse_blocks_within(&"x<br/>".repeat(50), &limits);
        assert_eq!(text_of(&blocks[0]).matches('x').count(), 10);
        assert!(is_cut_short(&blocks));

        // What was gathered inside a container is kept with it.
        let limits = Limits {
            blocks: 20,
            ..untimed()
        };
        for html in [
            format!("<blockquote>{paragraphs}</blockquote>"),
            format!("<ul>{}</ul>", "<li>x</li>".repeat(50)),
            format!("<table>{}</table>", "<tr><td>x</td></tr>".repeat(50)),
        ] {
            let blocks = parse_blocks_within(&html, &limits);
            assert_eq!(blocks.len(), 2, "{html}");
            assert!(all_text(&blocks[..1]).matches('x').count() >= 9, "{html}");
            assert!(is_cut_short(&blocks));
        }

        // Cutting inside a character must not panic.
        for input in 0..12 {
            let limits = Limits { input, ..untimed() };
            let _ = parse_blocks_within("<p>ééé</p>", &limits);
        }
    }

    /// The caps a chapter gets, without the time limit.
    fn untimed_for(html: &str) -> Limits {
        Limits {
            time: Duration::MAX,
            ..Limits::for_markup(html.len())
        }
    }

    #[test]
    fn long_chapters_are_shown_in_full() {
        const MIB: usize = 1024 * 1024;
        let tagged = "some <i>ital</i> and <b>bold</b> or <a href=\"c.html\">link</a> ".repeat(16);
        let sentence = "The quick brown fox jumps over the lazy dog. ";
        for (paragraph, size, lines) in [
            (format!("<p>{tagged}</p>\n"), 4 * MIB, 1),
            (
                format!("<p>{}</p>\n", "A line of verse<br/>".repeat(30)),
                6 * MIB,
                30,
            ),
            (format!("<p>{}</p>\n", sentence.repeat(3)), 30 * MIB, 1),
        ] {
            let count = size / paragraph.len();
            let html = paragraph.repeat(count);
            let blocks = parse_blocks_within(&html, &untimed_for(&html));
            assert!(!is_cut_short(&blocks));
            assert_eq!(blocks.len(), count);
            let mut found = 0;
            for block in &blocks {
                let Block::Paragraph { inlines, .. } = block else {
                    panic!("expected paragraph, got {block:?}");
                };
                let is_break = |inline: &&Inline| matches!(inline, Inline::Break);
                found += inlines.iter().filter(is_break).count().max(1);
            }
            assert_eq!(found, count * lines);
        }
    }

    #[test]
    fn limits_grow_with_the_markup() {
        // 85 KB that would fill gigabytes is stopped where it always was.
        let short = Limits::for_markup(85 * 1024);
        assert_eq!(short.nodes, MIN_LIMITS.nodes);
        assert_eq!(short.blocks, MIN_LIMITS.blocks);
        assert_eq!(short.inlines, MIN_LIMITS.inlines);
        for len in [MAX_INPUT, usize::MAX] {
            let long = Limits::for_markup(len);
            assert_eq!(long.nodes, MAX_LIMITS.nodes);
            assert_eq!(long.blocks, MAX_LIMITS.blocks);
            assert_eq!(long.inlines, MAX_LIMITS.inlines);
            assert_eq!(long.time, MAX_LIMITS.time);
        }

        // The densest markup, just past the smallest caps.
        for (open, unit) in [("", "<p>x"), ("", "x<br>"), ("<table><tr>", "<td>x")] {
            let html = format!("{open}{}", unit.repeat(210_000));
            let blocks = parse_blocks_within(&html, &untimed_for(&html));
            assert_eq!(all_text(&blocks).matches('x').count(), 210_000, "{unit}");
            assert!(!is_cut_short(&blocks), "{unit}");
        }
    }

    #[test]
    fn reopened_attributes_count_towards_the_node_limit() {
        let limits = Limits {
            nodes: 100_000,
            ..untimed()
        };
        for (attributes, expected) in [("", true), ("name=b alt=c src=d align=e start=f", false)] {
            let bold: String = (0..100)
                .map(|i| format!("<b id=a{i} {attributes}>"))
                .collect();
            let html = format!("<p>{bold}{}", "<p>x".repeat(1_000));
            let (_, whole) = parse_tree(&html, &limits);
            assert_eq!(whole, expected, "{attributes}");
        }
    }

    #[test]
    fn nested_font_sizes_stay_in_range() {
        for (open, expected) in [
            ("<big>", MAX_SCALE),
            ("<span style=\"font-size:xx-large\">", MAX_SCALE),
            ("<small>", MIN_SCALE),
            ("<span style=\"FONT-SIZE: Smaller\">", MIN_SCALE),
        ] {
            let blocks = parse_blocks(&format!("<div>{}x", open.repeat(30)));
            let inlines = all_inlines(&blocks);
            assert!(
                matches!(&inlines[..], [Inline::Text { style, .. }] if style.scale == expected),
                "{open} {inlines:?}"
            );
        }
        assert_eq!(clamp_scale(f32::NAN), 1.0);
        assert_eq!(clamp_scale(f32::INFINITY), 1.0);
    }

    #[test]
    fn overlong_links_become_plain_text() {
        for (len, is_link) in [(MAX_HREF_LEN, true), (MAX_HREF_LEN + 1, false)] {
            let href = "x".repeat(len);
            let blocks = parse_blocks(&format!("<p><a href=\"{href}\">text</a></p>"));
            assert_eq!(text_of(&blocks[0]), "text");
            assert!(
                matches!(&all_inlines(&blocks)[0], Inline::Text { href, .. } if href.is_some() == is_link)
            );
        }

        // The targets of one unclosed link must not add up without limit.
        let href = "x".repeat(MAX_HREF_LEN);
        let html = format!("<a href=\"{href}\">{}", "<p>x</p>".repeat(20_000));
        let inlines = all_inlines(&parse_blocks_within(&html, &untimed()));
        assert_eq!(inlines.len(), 20_000);
        let total: usize = inlines
            .iter()
            .map(|i| match i {
                Inline::Text { href: Some(h), .. } => h.len(),
                _ => 0,
            })
            .sum();
        assert_eq!(total, MAX_HREF_TOTAL);
    }

    #[test]
    fn overlong_image_sources_are_dropped() {
        let path = "x".repeat(MAX_HREF_LEN);
        let data = format!("DATA:image/png;base64,{path}");
        for src in [&path, &data] {
            assert_eq!(checked_src(src).as_deref(), Some(src.as_str()));
        }
        assert_eq!(checked_src(&format!("{path}x")), None);
        let long_data = format!("data:{}", "x".repeat(MAX_DATA_URI_LEN));
        assert_eq!(checked_src(&long_data), None);
        assert!(parse_blocks(&format!("<img src=\"{path}x\"/>")).is_empty());
        let svg = format!("<svg><image xlink:href=\"{path}x\"/></svg>");
        assert!(parse_blocks(&svg).is_empty());
    }

    #[test]
    fn only_used_attributes_reach_the_tree() {
        assert_eq!(
            tidy_style("Color: red; TEXT-ALIGN : Center;; bad; font-weight:Bold"),
            "text-align:center;font-weight:bold;"
        );
        assert!(tidy_style(&"font-size:larger;".repeat(1_000)).len() <= MAX_STYLE_LEN);

        let (document, _) = parse_tree(
            "<p id=a class=b style='color:red' align=right>x",
            &untimed(),
        );
        let mut pending = vec![document];
        while let Some(node) = pending.pop() {
            if let NodeData::Element { attrs, .. } = &node.data {
                let attrs = attrs.borrow();
                let is_used = |a: &Attribute| matches!(a.name.local.as_ref(), "align" | "id");
                assert!(attrs.iter().all(is_used));
            }
            pending.extend(node.children.borrow().iter().cloned());
        }
    }

    #[test]
    fn list_numbers_leave_room_to_count() {
        for (start, expected) in [
            ("7", 7),
            ("-1", 1),
            ("18446744073709551615", MAX_LIST_START),
            ("99999999999999999999", 1),
        ] {
            let blocks = parse_blocks(&format!("<ol start=\"{start}\"><li>x</li></ol>"));
            assert!(matches!(&blocks[0], Block::List { start, .. } if *start == expected));
        }
    }

    #[test]
    fn slow_markup_is_stopped_in_time() {
        on_a_small_stack(|| {
            let attributes: String = (0..300_000).map(|i| format!(" a{i}")).collect();
            for html in [
                format!("<p>x</p><p{attributes}>y</p>"),
                format!("<p>x</p><![CDATA[ > </p{attributes}> ]]>"),
                format!("<table>{}", "x<i></i>".repeat(100_000)),
                format!("{}{}", "<x>".repeat(255), "</y>".repeat(1_000_000)),
                format!("<svg>{}", "<title><style>".repeat(100_000)),
                "<b><div></b>".repeat(100_000),
                "<a><table>".repeat(100_000),
                "&#x110000;&#0;&#99999999999999;&amp".repeat(50_000),
                "\0<\0".repeat(300_000),
            ] {
                let started = Instant::now();
                let _ = parse_blocks(&html);
                let start: String = html.chars().take(20).collect();
                assert!(started.elapsed() < MAX_LIMITS.time * 2, "{start}");
            }
        });
    }

    /// The blocks one after another, with anchors as `#id` and other blocks as
    /// their text.
    fn outline(blocks: &[Block]) -> Vec<String> {
        let mut out = Vec::new();
        visit(blocks, &mut |block| match block {
            Block::Anchor(id) => out.push(format!("#{id}")),
            Block::Paragraph { .. } | Block::Heading { .. } => out.push(text_of(block)),
            Block::Pre(text) => out.push(text.clone()),
            Block::Rule => out.push("rule".to_owned()),
            Block::Image { .. } => out.push("*".to_owned()),
            _ => {}
        });
        out
    }

    #[test]
    fn ids_are_placed_before_the_block_that_carries_them() {
        for (html, expected) in [
            (
                "<h1 id=a>A</h1><p>one <a id=b></a>two</p><p name=x>x</p>",
                vec!["#a", "A", "#b", "one two", "x"],
            ),
            (
                "<div>one<p id=a>two</p><a name=b id=c>three</a></div>",
                vec!["one", "#a", "two", "#c", "#b", "three"],
            ),
            (
                "<section id=a><blockquote id=b><p>x</p></blockquote></section>",
                vec!["#a", "#b", "x"],
            ),
            (
                "<ul id=a><li id=b>x</li><li id=c><p id=d>y</p></li></ul>",
                vec!["#a", "#b", "x", "#c", "#d", "y"],
            ),
            (
                "<table id=a><tr id=b><td id=c></td><td id=d>x</td></tr></table>",
                vec!["#a", "#b", "#c", "#d", "x"],
            ),
            (
                "<pre id=a>x<i id=b>y</i></pre><hr id=c><div><img id=d src=p></div>",
                vec!["#a", "#b", "xy", "#c", "rule", "#d", "*"],
            ),
            // One with no block of its own goes to the next, or to the end.
            (
                "<a id=a></a> <p>x</p><div id=b></div>",
                vec!["#a", "x", "#b"],
            ),
            // Only the first use of an id counts, and hidden ones do not.
            (
                "<p id=a>x</p><p id=a>y</p><p id=b style='display:none'>z</p>",
                vec!["#a", "x", "y"],
            ),
        ] {
            assert_eq!(outline(&parse_blocks(html)), expected, "{html}");
        }

        // Too deep to walk, where the content is flattened.
        let html = format!("{}one<p id=a>two</p>", "<div>".repeat(100));
        assert_eq!(outline(&parse_blocks(&html)), ["one", "#a", "two"]);
    }

    #[test]
    fn ids_are_limited_in_length_and_number() {
        let long = "x".repeat(MAX_ID_LEN);
        let html = format!("<p id=\"\">a</p><p id={long}>b</p><p id={long}x>c</p>");
        let expected = ["a".to_owned(), format!("#{long}"), "b".into(), "c".into()];
        assert_eq!(outline(&parse_blocks(&html)), expected);

        let html: String = (0..MAX_ANCHORS + 10)
            .map(|i| format!("<a id={i}></a>"))
            .collect();
        assert_eq!(parse_blocks_within(&html, &untimed()).len(), MAX_ANCHORS);
    }

    #[test]
    fn links_within_a_chapter_are_kept() {
        for (href, expected) in [("#n1", Some("#n1")), ("#", None), ("", None)] {
            let blocks = parse_blocks(&format!("<p><a href=\"{href}\">x</a></p>"));
            assert!(
                matches!(&all_inlines(&blocks)[0], Inline::Text { href, .. } if href.as_deref() == expected)
            );
        }
    }

    #[test]
    fn header_rows_are_counted_and_bold() {
        let head = "<tr><th>a</th><th>b</th></tr>";
        let body = "<tr><td>c</td><td>d</td></tr>";
        for (table, expected) in [
            (format!("{head}{body}"), 1),
            (format!("{head}{head}{body}{head}"), 2),
            (format!("<thead>{body}</thead><tbody>{body}</tbody>"), 1),
            (format!("<thead><tr></tr>{head}</thead>{body}"), 1),
            (format!("{body}{head}"), 0),
            (format!("{body}<thead>{head}</thead>"), 0),
            ("<tr><th>a</th><td>b</td></tr>".to_owned(), 0),
        ] {
            let blocks = parse_blocks(&format!("<table>{table}</table>"));
            let Block::Table { header_rows, .. } = &blocks[0] else {
                panic!("expected table");
            };
            assert_eq!(*header_rows, expected, "{table}");
        }
        // A row header is bold too, but only it.
        let blocks = parse_blocks("<table><tr><th>a</th><td>b</td></tr></table>");
        let bold: Vec<bool> = all_inlines(&blocks)
            .iter()
            .map(|i| matches!(i, Inline::Text { style, .. } if style.bold))
            .collect();
        assert_eq!(bold, [true, false]);
    }

    #[test]
    fn font_sizes_are_relative_to_the_text_around_them() {
        let scale = |html: &str| {
            let blocks = parse_blocks(html);
            match all_inlines(&blocks).last() {
                Some(Inline::Text { style, .. }) => style.scale,
                other => panic!("unexpected {other:?}"),
            }
        };
        for (size, expected) in [
            ("1.5em", 1.5),
            (" 0.8EM ", 0.8),
            ("120%", 1.2),
            ("1.25rem", 1.25),
            ("larger", 1.2),
            ("smaller", 0.85),
            ("x-large", 1.3),
            ("medium", 1.0),
            ("0", 1.0),
            ("0em", MIN_SCALE),
            ("9em", MAX_SCALE),
            ("1e30em", MAX_SCALE),
            ("-2em", 1.0),
            ("1e99em", 1.0),
            ("nanem", 1.0),
            ("inf%", 1.0),
            ("em", 1.0),
            ("12px", 1.0),
            ("calc(1em + 2px)", 1.0),
        ] {
            for tag in ["p", "span", "h2"] {
                let got = scale(&format!("<{tag} style=\"font-size:{size}\">x</{tag}>"));
                assert!((got - expected).abs() < 1e-4, "{tag} {size}: {got}");
            }
        }
        let nested = |outer: &str, inner: &str| {
            scale(&format!(
                "<p style=\"font-size:{outer}\"><span style=\"font-size:{inner}\">x</span></p>"
            ))
        };
        assert!((nested("2em", "50%") - 1.0).abs() < 1e-4);
        assert!((nested("0.8em", "1.5em") - 1.2).abs() < 1e-4);
        assert!((nested("2em", "0.9rem") - 0.9).abs() < 1e-4);
    }

    fn weights(rows: &[Row]) -> Vec<usize> {
        vec![1; rows.iter().map(Vec::len).max().unwrap_or(0)]
    }

    /// The text of a chapter's paragraphs with nothing between them, looking
    /// into the pieces.
    fn joined_text(blocks: &[Block], out: &mut String) {
        for block in blocks {
            match block {
                Block::Piece(piece) => joined_text(std::slice::from_ref(&piece.block), out),
                Block::Paragraph { .. } | Block::Heading { .. } => {
                    out.push_str(&text_of(block));
                }
                Block::Pre(text) => out.push_str(text),
                Block::Quote(inner) => joined_text(inner, out),
                Block::List { items, .. } => items.iter().for_each(|item| joined_text(item, out)),
                Block::Table { rows, .. } => {
                    let cells = rows.iter().flatten();
                    cells.for_each(|cell| joined_text(cell, out));
                }
                _ => {}
            }
        }
    }

    #[test]
    fn only_enormous_blocks_are_split() {
        let words = "plain words ";
        for (html, is_split) in [
            (format!("<p>{}</p>", words.repeat(4_000)), false),
            (format!("<p>{}</p>", words.repeat(40_000)), true),
            (format!("<p>{}</p>", "é".repeat(100_000)), true),
            (format!("<p>{}</p>", "<i>a</i>b<br/>".repeat(10_000)), true),
            (format!("<h1>{}</h1>", words.repeat(40_000)), true),
            (format!("<pre>{}</pre>", words.repeat(40_000)), true),
            (format!("<ul>{}</ul>", "<li>x</li>".repeat(100)), false),
            (format!("<ul>{}</ul>", "<li>x</li>".repeat(10_000)), true),
            (
                format!("<ul><li>{}</li></ul>", "<p>x</p>".repeat(10_000)),
                true,
            ),
            (
                format!("<table>{}</table>", "<tr><td>x</td></tr>".repeat(10_000)),
                true,
            ),
            (
                format!("<table><tr>{}</tr></table>", "<td>x</td>".repeat(10_000)),
                true,
            ),
            (
                format!(
                    "<table><tr><td>{}</td></tr></table>",
                    "<p>x</p>".repeat(10_000)
                ),
                true,
            ),
            (
                format!("{}{}", "<blockquote>".repeat(9), "<p>x</p>".repeat(10_000)),
                true,
            ),
        ] {
            let blocks = parse_blocks(&html);
            let name = &html[..html.floor_char_boundary(40)];
            assert_eq!(blocks.len(), 1, "{name}");
            let mut before = String::new();
            joined_text(&blocks, &mut before);
            let pieces = split_large(blocks, weights);
            assert_eq!(pieces.len() > 1, is_split, "{name}");
            let mut after = String::new();
            joined_text(&pieces, &mut after);
            // A space or line break may be lost where a piece starts a line.
            let bare = |text: &str| text.replace([' ', '|', '\n'], "");
            assert!(bare(&after) == bare(&before), "{name}");
            for piece in &pieces {
                assert!(block_size(piece) <= LARGE_TEXT, "{name}");
            }
            let inside = pieces.iter().map(|piece| match piece {
                Block::Piece(piece) => (piece.seams.above, piece.seams.below),
                _ => (false, false),
            });
            let last = pieces.len() - 1;
            for (i, seams) in inside.enumerate() {
                assert_eq!(seams, (i > 0, i < last), "{name}");
            }
        }
    }

    #[test]
    fn pieces_of_a_list_go_on_counting() {
        let long = "<p>x</p>".repeat(2_000);
        let items = "<li>x</li>".repeat(1_000);
        let html = format!("<ol start=\"5\">{items}<li>{long}</li>{items}</ol>");
        let mut next = 5;
        for piece in split_large(parse_blocks(&html), weights) {
            let Block::Piece(piece) = piece else {
                panic!("expected a piece");
            };
            let Block::List { start, items, .. } = &piece.block else {
                panic!("expected a list");
            };
            assert_eq!(piece.seams.last_number, Some(2_005));
            assert_eq!(*start, next - u64::from(piece.seams.inside_above));
            next = start + items.len() as u64;
        }
        assert_eq!(next, 2_006);
    }

    #[test]
    fn a_header_stays_with_the_first_row() {
        let head = format!("<th>{}</th>", "wide ".repeat(4_000));
        let html = format!(
            "<table><tr>{head}</tr>{}</table>",
            "<tr><td>x</td></tr>".repeat(2_000)
        );
        let pieces = split_large(parse_blocks(&html), weights);
        let headers = pieces.iter().map(|piece| match piece {
            Block::Piece(piece) => match &piece.block {
                Block::Table { rows, header_rows } => (*header_rows, rows.len() > *header_rows),
                _ => panic!("expected a table"),
            },
            _ => panic!("expected a piece"),
        });
        for (i, header) in headers.enumerate() {
            assert_eq!(header, (usize::from(i == 0), true));
        }
        // A row without cells is still a row.
        let rows = vec![
            vec![Vec::new(); 250],
            Vec::new(),
            vec![vec![Block::Rule]; 900],
        ];
        let pieces = split_large(
            vec![Block::Table {
                rows,
                header_rows: 1,
            }],
            weights,
        );
        assert!(pieces.len() > 1);
    }

    fn run(text: impl Into<String>, italic: bool) -> Inline {
        Inline::Text {
            text: text.into(),
            style: SpanStyle {
                italic,
                ..SpanStyle::default()
            },
            href: None,
        }
    }

    /// The text of a run, with a line break for each break and a mark for each
    /// image.
    fn run_text(inlines: &[Inline]) -> String {
        let text = inlines.iter().map(|inline| match inline {
            Inline::Text { text, .. } => text.as_str(),
            Inline::Break => "\n",
            Inline::Image { .. } => "\u{FFFC}",
        });
        text.collect()
    }

    /// Check the pieces of a run against the whole: nothing lost or repeated,
    /// none too large, and no cut inside a word that ends nearby.
    fn check_pieces(inlines: &[Inline], name: &str) {
        let whole = run_text(inlines);
        // What the run counts for up to each byte of its text.
        let mut sizes = Vec::with_capacity(whole.len() + 1);
        let mut total = 0;
        for inline in inlines {
            let len = run_text(std::slice::from_ref(inline)).len();
            let start = total + inline_size(inline) - len;
            sizes.extend((0..len).map(|i| if i == 0 { total } else { start + i }));
            total += inline_size(inline);
        }
        sizes.push(total);

        let pieces = split_inlines(inlines.to_vec());
        let last = pieces.len() - 1;
        let mut at = 0;
        for (i, piece) in pieces.iter().enumerate() {
            let size: usize = piece.iter().map(inline_size).sum();
            assert!(size <= PIECE_SIZE + LONGEST_WORD, "{name}: {size}");
            let text = run_text(piece);
            assert!(!text.is_empty(), "{name}: piece {i} is empty");
            assert!(whole[at..].starts_with(&text), "{name}: piece {i}");
            at += text.len();
            if i == last {
                break;
            }
            // A line break at a cut is dropped, as each piece starts a line.
            if whole[at..].starts_with('\n') {
                at += 1;
                continue;
            }
            let next = whole[at..].chars().next().unwrap();
            if matches!(next, ' ' | '\u{FFFC}') {
                continue;
            }
            let places = [' ', '\n', '\u{FFFC}'];
            let near = |place: usize| sizes[place].abs_diff(sizes[at]) <= LONGEST_WORD;
            for place in [
                whole[..at].rfind(places),
                whole[at..].find(places).map(|p| at + p),
            ] {
                assert!(!place.is_some_and(near), "{name}: cut in a word at {at}");
            }
            assert!(!is_mark(next), "{name}: cut before a mark at {at}");
        }
        assert_eq!(at, whole.len(), "{name}");
    }

    #[test]
    fn a_cut_never_falls_inside_a_word() {
        let plain = "plain words ".repeat(1_700) + "he wrote: “";
        let letter = "Dear John, I am well. ".repeat(2_300);
        check_pieces(&[run(plain, false), run(letter, true)], "a long letter");

        // The word at the limit is made of many fragments.
        let mut inlines = vec![run("a ".repeat(PIECE_SIZE / 2 - 100), false)];
        inlines.extend((0..200).map(|i| run("word", i % 2 == 0)));
        inlines.push(run(" and more".repeat(5_000), false));
        check_pieces(&inlines, "a word in fragments");

        let unbroken = |len: usize| run("x".repeat(len), false);
        for len in [
            PIECE_SIZE - INLINE_SIZE,
            PIECE_SIZE,
            PIECE_SIZE + 500,
            90_000,
        ] {
            for start in ["", "a ", "a"] {
                let inlines = [
                    run(start, true),
                    unbroken(len),
                    run(" b".repeat(9_000), true),
                ];
                let name = format!("{start:?} and {len}");
                check_pieces(&inlines[usize::from(start.is_empty())..], &name);
            }
        }

        for text in ["日本語", "é", "e\u{301}", "a\u{301}\u{323}", "🙂"] {
            for start in 0..5 {
                let text = "x".repeat(start) + &text.repeat(20_000);
                check_pieces(&[run(text, false)], "no spaces");
            }
        }
        check_pieces(&vec![Inline::Break; 10_000], "breaks");
    }

    #[test]
    fn preformatted_text_is_cut_at_a_line_or_a_space() {
        let lines = |line: &str| line.repeat(100_000 / line.len());
        for (text, separator) in [
            (lines("a line\n"), "\n"),
            (lines("only words "), ""),
            (lines("\n"), "\n"),
            (format!("\n{}\nend", lines("one line ")), ""),
            (lines("日本e\u{301}"), ""),
            // The next separator is a little past the limit.
            (format!("{}\nb", "x".repeat(PIECE_SIZE + 1_000)), "\n"),
            (format!("{} b", "x".repeat(PIECE_SIZE + 1_000)), ""),
        ] {
            let name = &text[..text.floor_char_boundary(20)];
            let mut rest = text.as_str();
            while !rest.is_empty() {
                let (piece, after) = cut_lines(rest);
                assert!(!piece.is_empty(), "{name:?}");
                assert!(piece.len() <= PIECE_SIZE + LONGEST_WORD, "{name:?}");
                assert!(!after.starts_with(is_mark), "{name:?}");
                assert!(
                    after.is_empty()
                        || after.starts_with('\n')
                        || separator.is_empty() && (piece.ends_with(' ') || !text.contains(' ')),
                    "{name:?}"
                );
                rest = after.strip_prefix('\n').unwrap_or(after);
            }
        }
    }

    #[test]
    fn any_run_is_split_well() {
        // A small generator, so that each run of the test is the same.
        let mut state = 1u64;
        let mut random = |below: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % below as u64) as usize
        };
        let texts = [
            "word ",
            " word",
            "x",
            "日本",
            "e\u{301}",
            "ā b",
            "longer words ",
        ];
        for case in 0..400 {
            let mut inlines = Vec::new();
            let mut size = 0;
            // Mostly tiny fragments in some, mostly huge ones in others.
            let widest = [2, 40, 3_000, 20_000, 100_000][random(5)];
            let kinds = 1 + random(texts.len());
            while size < 100_000 && inlines.len() < 6_000 {
                let inline = match random(60) {
                    0 => Inline::Break,
                    1 => Inline::Image {
                        src: String::new(),
                        alt: String::new(),
                    },
                    _ => {
                        let unit = texts[random(kinds)];
                        let mut text = unit.repeat(1 + random(widest) / unit.len());
                        if random(4) == 0 {
                            text.push(' ');
                        }
                        let mut inline = run(text, random(2) == 0);
                        if let Inline::Text { href, .. } = &mut inline
                            && random(5) == 0
                        {
                            *href = Some("a".to_owned());
                        }
                        inline
                    }
                };
                size += inline_size(&inline);
                inlines.push(inline);
            }
            check_pieces(&inlines, &format!("case {case}"));
        }
    }
}
