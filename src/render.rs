//! XHTML → block tree. Book markup is untrusted, so this parser never panics:
//! anything it does not understand is rendered as plain text or skipped.

use html5ever::tendril::TendrilSink;
use html5ever::{local_name, parse_document};
use markup5ever_rcdom::{Handle, NodeData, RcDom};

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
            scale: self.scale * other.scale,
        }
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
    Table(Vec<Vec<Vec<Block>>>),
}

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

/// Parse a chapter's XHTML into a block tree.
pub fn parse_blocks(html: &str) -> Vec<Block> {
    let html = expand_self_closing(html);
    let dom = parse_document(RcDom::default(), Default::default())
        .from_utf8()
        .read_from(&mut html.as_bytes())
        .unwrap_or_default();
    let mut out = Vec::new();
    let state = StyleState::default();
    walk_blocks(&dom.document, &state, &mut out);
    out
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
    href: Option<String>,
    align: Option<Align>,
}

fn walk_blocks(node: &Handle, state: &StyleState, out: &mut Vec<Block>) {
    match &node.data {
        NodeData::Element { name, attrs, .. } => {
            let tag = name.local.as_ref();
            let attrs = attrs.borrow();
            if is_hidden(tag, &attrs) {
                return;
            }
            let mut state = state.clone();
            apply_block_attrs(&attrs, &mut state);

            match tag {
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                    let level = tag[1..].parse().unwrap_or(6);
                    let mut inlines = Vec::new();
                    for child in node.children.borrow().iter() {
                        walk_inlines(child, &state, &mut inlines);
                    }
                    clean_inlines(&mut inlines);
                    out.push(Block::Heading {
                        level,
                        inlines,
                        align: state.align.unwrap_or_default(),
                    });
                }
                "p" => {
                    let mut inlines = Vec::new();
                    for child in node.children.borrow().iter() {
                        walk_inlines(child, &state, &mut inlines);
                    }
                    clean_inlines(&mut inlines);
                    out.push(Block::Paragraph {
                        inlines,
                        align: state.align.unwrap_or_default(),
                        first_indent_em: indent_attr(&attrs),
                    });
                }
                "ul" | "ol" => {
                    let ordered = tag == "ol";
                    let start = attrs
                        .iter()
                        .find(|a| a.name.local == local_name!("start"))
                        .and_then(|a| a.value.parse().ok())
                        .unwrap_or(1);
                    let mut items: Vec<Vec<Block>> = Vec::new();
                    let is_item = |node: &Handle| element_tag(node).as_deref() == Some("li");
                    let children = node.children.borrow();
                    for group in children.chunk_by(|a, b| !is_item(a) && !is_item(b)) {
                        if is_item(&group[0]) {
                            let mut item = Vec::new();
                            let inner = group[0].children.borrow();
                            walk_container(&inner, &state, Align::Left, &mut item);
                            items.push(item);
                        } else {
                            // Not valid in a list, but common: keep it with the
                            // item before it.
                            let mut stray = Vec::new();
                            walk_container(group, &state, Align::Left, &mut stray);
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
                "blockquote" => {
                    let mut inner = Vec::new();
                    let align = state.align.unwrap_or_default();
                    walk_container(&node.children.borrow(), &state, align, &mut inner);
                    out.push(Block::Quote(inner));
                }
                "pre" => {
                    let mut text = String::new();
                    collect_text(node, &mut text);
                    out.push(Block::Pre(text));
                }
                "hr" => out.push(Block::Rule),
                "table" => {
                    for child in node.children.borrow().iter() {
                        if element_tag(child).as_deref() == Some("caption") {
                            walk_blocks(child, &state, out);
                        }
                    }
                    let mut rows = Vec::new();
                    collect_table_rows(node, &state, &mut rows);
                    if !rows.is_empty() {
                        out.push(Block::Table(rows));
                    }
                }
                _ => {
                    let align = state.align.unwrap_or_default();
                    walk_container(&node.children.borrow(), &state, align, out);
                }
            }
        }
        _ => {
            for child in node.children.borrow().iter() {
                walk_blocks(child, state, out);
            }
        }
    }
}

/// Convert the children of a block container: each run of inline content
/// becomes one paragraph, and block-level children are handled as blocks.
fn walk_container(children: &[Handle], state: &StyleState, align: Align, out: &mut Vec<Block>) {
    let mut run = Vec::new();
    walk_flow(children, state, align, &mut run, out);
    flush_run(&mut run, align, out);
}

/// Gather inline content into `run`, looking through inline elements so that a
/// block nested in one (`<a><div>`, `<font><p>`) still ends the run.
fn walk_flow(
    children: &[Handle],
    state: &StyleState,
    align: Align,
    run: &mut Vec<Inline>,
    out: &mut Vec<Block>,
) {
    for child in children {
        match &child.data {
            NodeData::Element { name, attrs, .. } => {
                let tag = name.local.as_ref();
                if is_block_level(tag) {
                    flush_run(run, align, out);
                    walk_blocks(child, state, out);
                } else if matches!(tag, "br" | "img" | "svg") {
                    walk_inlines(child, state, run);
                } else if let Some(state) = inline_state(tag, &attrs.borrow(), state) {
                    walk_flow(&child.children.borrow(), &state, align, run, out);
                }
            }
            _ => walk_inlines(child, state, run),
        }
    }
}

/// Turn the gathered run into a paragraph. An image that is not surrounded by
/// text becomes a block of its own, because only block images are drawn as
/// pictures.
fn flush_run(run: &mut Vec<Inline>, align: Align, out: &mut Vec<Block>) {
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
                push_paragraph(&mut line, align, out);
                out.push(Block::Image { src, alt });
            }
            inline => line.push(inline),
        }
    }
    push_paragraph(&mut line, align, out);
}

/// Push `line` as a paragraph without its outer line breaks, unless it is blank.
fn push_paragraph(line: &mut Vec<Inline>, align: Align, out: &mut Vec<Block>) {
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
    let inlines = std::mem::take(line);
    if !blank {
        out.push(Block::Paragraph {
            inlines,
            align,
            first_indent_em: 0.0,
        });
    }
}

fn walk_inlines(node: &Handle, state: &StyleState, out: &mut Vec<Inline>) {
    match &node.data {
        NodeData::Text { contents } => {
            let text = contents.borrow().to_string();
            if !text.is_empty() {
                out.push(Inline::Text {
                    text,
                    style: state.span,
                    href: state.href.clone(),
                });
            }
        }
        NodeData::Element { name, attrs, .. } => {
            let tag = name.local.as_ref();
            let attrs = attrs.borrow();
            let Some(state) = inline_state(tag, &attrs, state) else {
                return;
            };

            match tag {
                "br" => out.push(Inline::Break),
                "img" => {
                    if let Some(src) = image_src(&attrs) {
                        let alt = attr(&attrs, "alt").unwrap_or_default();
                        out.push(Inline::Image { src, alt });
                    }
                }
                "svg" => {
                    if let Some(src) = find_svg_image(node) {
                        out.push(Inline::Image {
                            src,
                            alt: String::new(),
                        });
                    }
                }
                _ => recurse_inlines(node, &state, out),
            }
        }
        _ => recurse_inlines(node, state, out),
    }
}

fn recurse_inlines(node: &Handle, state: &StyleState, out: &mut Vec<Inline>) {
    for child in node.children.borrow().iter() {
        walk_inlines(child, state, out);
    }
}

/// The style inside an inline element, or `None` if its content is not shown.
fn inline_state(
    tag: &str,
    attrs: &[markup5ever::Attribute],
    state: &StyleState,
) -> Option<StyleState> {
    if is_hidden(tag, attrs) {
        return None;
    }
    let mut state = state.clone();
    apply_inline_tag(tag, &mut state);
    apply_style_attr(attrs, &mut state);
    if tag == "a"
        && let Some(href) = attr(attrs, "href")
    {
        let href = href.trim();
        if !href.is_empty() && !href.starts_with('#') {
            state.href = Some(href.to_owned());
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

fn apply_block_attrs(attrs: &[markup5ever::Attribute], state: &mut StyleState) {
    if let Some(align) = attr(attrs, "align").as_deref().and_then(parse_align) {
        state.align = Some(align);
    }
    apply_style_attr(attrs, state);
}

fn apply_style_attr(attrs: &[markup5ever::Attribute], state: &mut StyleState) {
    for (key, value) in style_attr(attrs) {
        match key.as_str() {
            "font-weight" => {
                if matches!(
                    value.as_str(),
                    "bold" | "bolder" | "600" | "700" | "800" | "900"
                ) {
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
                if let Some(align) = parse_align(&value) {
                    state.align = Some(align);
                }
            }
            "font-size" => {
                if let Some(scale) = parse_font_size_keyword(&value) {
                    state.span.scale *= scale;
                }
            }
            _ => {}
        }
    }
}

fn parse_font_size_keyword(value: &str) -> Option<f32> {
    Some(match value.trim() {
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

fn indent_attr(attrs: &[markup5ever::Attribute]) -> f32 {
    style_attr(attrs)
        .iter()
        .find(|(k, _)| k == "text-indent")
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

fn style_attr(attrs: &[markup5ever::Attribute]) -> Vec<(String, String)> {
    let Some(raw) = attr(attrs, "style") else {
        return Vec::new();
    };
    raw.split(';')
        .filter_map(|pair| {
            let (k, v) = pair.split_once(':')?;
            Some((k.trim().to_ascii_lowercase(), v.trim().to_ascii_lowercase()))
        })
        .collect()
}

fn attr(attrs: &[markup5ever::Attribute], name: &str) -> Option<String> {
    attrs
        .iter()
        .find(|a| a.name.local.as_ref() == name)
        .map(|a| a.value.to_string())
}

fn image_src(attrs: &[markup5ever::Attribute]) -> Option<String> {
    attr(attrs, "src")
        .or_else(|| attr(attrs, "href"))
        .or_else(|| attr(attrs, "xlink:href"))
        .or_else(|| {
            attr(attrs, "recindex").and_then(|i| {
                i.trim()
                    .parse::<u32>()
                    .ok()
                    .map(|n| format!("recindex:{n:06}"))
            })
        })
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn find_svg_image(node: &Handle) -> Option<String> {
    for child in node.children.borrow().iter() {
        if let NodeData::Element { name, attrs, .. } = &child.data {
            if name.local.as_ref() == "image" {
                let attrs = attrs.borrow();
                if let Some(src) = attr(&attrs, "href").or_else(|| attr(&attrs, "xlink:href")) {
                    return Some(src);
                }
            }
            if let Some(src) = find_svg_image(child) {
                return Some(src);
            }
        } else if let Some(src) = find_svg_image(child) {
            return Some(src);
        }
    }
    None
}

fn collect_table_rows(node: &Handle, state: &StyleState, rows: &mut Vec<Vec<Vec<Block>>>) {
    for child in node.children.borrow().iter() {
        match element_tag(child).as_deref() {
            Some("tr") => {
                let mut cells = Vec::new();
                for cell in child.children.borrow().iter() {
                    let tag = element_tag(cell).unwrap_or_default();
                    if tag == "td" || tag == "th" {
                        let mut blocks = Vec::new();
                        walk_container(&cell.children.borrow(), state, Align::Left, &mut blocks);
                        cells.push(blocks);
                    }
                }
                if !cells.is_empty() {
                    rows.push(cells);
                }
            }
            Some("thead") | Some("tbody") | Some("tfoot") => {
                collect_table_rows(child, state, rows);
            }
            _ => {}
        }
    }
}

fn collect_text(node: &Handle, out: &mut String) {
    match &node.data {
        NodeData::Text { contents } => out.push_str(&contents.borrow()),
        NodeData::Element { name, .. } if name.local == local_name!("br") => out.push('\n'),
        NodeData::Element { .. } => {
            for child in node.children.borrow().iter() {
                collect_text(child, out);
            }
        }
        _ => {
            for child in node.children.borrow().iter() {
                collect_text(child, out);
            }
        }
    }
}

fn element_tag(node: &Handle) -> Option<String> {
    match &node.data {
        NodeData::Element { name, .. } => Some(name.local.to_string()),
        _ => None,
    }
}

fn is_hidden(tag: &str, attrs: &[markup5ever::Attribute]) -> bool {
    is_skipped(tag)
        || style_attr(attrs)
            .iter()
            .any(|(k, v)| k == "display" && v == "none" || k == "visibility" && v == "hidden")
}

fn is_skipped(tag: &str) -> bool {
    matches!(
        tag,
        "script" | "style" | "head" | "title" | "meta" | "link" | "noscript" | "template"
    )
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
        let Block::Table(rows) = &blocks[1] else {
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
}
