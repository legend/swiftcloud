//! Markdown in track descriptions and profile bios (`TrackPage.swift:108`, `ProfileView.swift:161`).
//!
//! The Mac app shows them with `Text(LocalizedStringKey(d))`: SwiftUI's inline-only
//! Markdown, line breaks kept. That is CommonMark's inline layer and nothing else: `**bold**`,
//! `*italic*` / `_italic_`, `~~strikethrough~~`, `` `code` ``, `[text](url)`, `<https://…>` and
//! backslash escapes. Headings, lists, quotes and the like stay literal text ("# 1" shows as
//! "# 1"), and `@mentions` are not touched. This module parses exactly that (`parse`, the
//! CommonMark delimiter-run rules, so `snake_case_names`, `2 * 3 * 4` and `5*` stay text).
//!
//! One thing goes beyond SwiftUI: bare `https://…` / `www.…` addresses are made links
//! (`AUTOLINK`). SwiftUI shows them as selectable text; Slint cannot select text, so a plain
//! address would be neither clickable nor copyable. Links open only when their scheme is
//! http, https or mailto (`safe_link`); anything else is shown as its text.
//!
//! Slint 1.18 draws `StyledText` (wrapping, bold, italic, links with a pointer cursor) but
//! parses full CommonMark, where a line starting "1." or "-" would become a list and an
//! unsupported construct fails the whole text. So the runs this module produces are written
//! back out as Markdown in which every literal character is escaped (`to_markdown`), and that
//! text goes to Slint (`styled`). If Slint refuses it anyway the plain text is shown.

/// A run of text with one style.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Span {
    /// May contain `\n`.
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub strike: bool,
    pub code: bool,
    /// Where a click goes (http, https or mailto).
    pub link: Option<String>,
}

impl Span {
    fn plain(text: impl Into<String>) -> Self {
        Span { text: text.into(), ..Default::default() }
    }

    fn same_style(&self, other: &Span) -> bool {
        (self.bold, self.italic, self.strike, self.code, &self.link)
            == (other.bold, other.italic, other.strike, other.code, &other.link)
    }
}

/// Bare addresses become links (see the module comment).
const AUTOLINK: bool = true;

/// Longer texts are parsed up to here and the rest is shown plain: the delimiter matching is
/// quadratic in the worst case, and no real description is this long.
const MAX_CHARS: usize = 20_000;

/// The text as styled runs, adjacent runs of one style merged. Never fails, whatever the input.
pub fn parse(src: &str) -> Vec<Span> {
    let src = src.replace("\r\n", "\n").replace('\r', "\n");
    let (head, tail) = match src.char_indices().nth(MAX_CHARS) {
        Some((i, _)) => src.split_at(i),
        None => (src.as_str(), ""),
    };
    let mut out = Vec::new();
    // Inline constructs never cross a blank line: each paragraph is parsed on its own.
    let mut paragraph = String::new();
    let mut previous_blank = true;
    for (i, line) in head.split('\n').enumerate() {
        let blank = line.trim().is_empty();
        if i > 0 {
            if blank || previous_blank {
                flush_paragraph(&mut paragraph, &mut out);
                out.push(Span::plain("\n"));
            } else {
                paragraph.push('\n');
            }
        }
        if !blank {
            paragraph.push_str(line);
        }
        previous_blank = blank;
    }
    flush_paragraph(&mut paragraph, &mut out);
    if !tail.is_empty() {
        out.push(Span::plain(tail));
    }
    merge(out)
}

fn flush_paragraph(paragraph: &mut String, out: &mut Vec<Span>) {
    if !paragraph.is_empty() {
        out.extend(Inline::new(paragraph).run());
        paragraph.clear();
    }
}

fn merge(spans: Vec<Span>) -> Vec<Span> {
    let mut out: Vec<Span> = Vec::with_capacity(spans.len());
    for s in spans.into_iter().filter(|s| !s.text.is_empty()) {
        match out.last_mut() {
            Some(last) if last.same_style(&s) => last.text.push_str(&s.text),
            _ => out.push(s),
        }
    }
    out
}

// ------------------------------------------------------------------ inline parsing

enum Item {
    Text(String),
    Code(String),
    /// A run of `*`, `_` or `~~`: its length when written (`orig`, which the "rule of 3"
    /// reads) and what is left of it after matching (`n`).
    Delim {
        ch: char,
        n: usize,
        orig: usize,
        open: bool,
        close: bool,
    },
    /// A `[`; `used`: it started a link (and shows nothing).
    Bracket {
        active: bool,
        delim_base: usize,
        used: bool,
    },
    /// The `]` of a link.
    Nothing,
    /// An address: what is shown, where it goes.
    Auto {
        shown: String,
        url: String,
    },
}

/// A live delimiter: an index into `Inline::items`.
struct Delim {
    item: usize,
    alive: bool,
}

struct Inline {
    cs: Vec<char>,
    items: Vec<Item>,
    delims: Vec<Delim>,
    /// Matched emphasis: (opener item, closer item, char, length used).
    pairs: Vec<(usize, usize, char, usize)>,
    /// Links: (`[` item, `]` item, url or None when the scheme isn't allowed).
    links: Vec<(usize, usize, Option<String>)>,
}

impl Inline {
    fn new(text: &str) -> Self {
        Inline {
            cs: text.chars().collect(),
            items: Vec::new(),
            delims: Vec::new(),
            pairs: Vec::new(),
            links: Vec::new(),
        }
    }

    fn run(mut self) -> Vec<Span> {
        self.tokenize();
        self.process_emphasis(0);
        self.flatten()
    }

    fn tokenize(&mut self) {
        let mut buf = String::new();
        let mut brackets: Vec<usize> = Vec::new();
        let mut i = 0;
        while i < self.cs.len() {
            let c = self.cs[i];
            match c {
                '\\' => match self.cs.get(i + 1) {
                    Some(&n) if n.is_ascii_punctuation() || n == '\n' => {
                        buf.push(n);
                        i += 2;
                    }
                    _ => {
                        buf.push('\\');
                        i += 1;
                    }
                },
                '`' => {
                    let n = self.run_len(i, '`');
                    match self.code_end(i + n, n) {
                        Some(end) => {
                            flush(&mut buf, &mut self.items);
                            self.items.push(Item::Code(code_text(&self.cs[i + n..end])));
                            i = end + n;
                        }
                        None => {
                            buf.extend(std::iter::repeat_n('`', n));
                            i += n;
                        }
                    }
                }
                '<' => match self.angle_link(i) {
                    Some((shown, url, next)) => {
                        flush(&mut buf, &mut self.items);
                        self.items.push(Item::Auto { shown, url });
                        i = next;
                    }
                    None => {
                        buf.push('<');
                        i += 1;
                    }
                },
                '*' | '_' | '~' => {
                    let n = self.run_len(i, c);
                    let (open, close) = self.flanking(c, i, n);
                    if (c == '~' && n != 2) || (!open && !close) {
                        buf.extend(std::iter::repeat_n(c, n));
                    } else {
                        flush(&mut buf, &mut self.items);
                        self.delims.push(Delim { item: self.items.len(), alive: true });
                        self.items.push(Item::Delim { ch: c, n, orig: n, open, close });
                    }
                    i += n;
                }
                '[' => {
                    flush(&mut buf, &mut self.items);
                    brackets.push(self.items.len());
                    self.items.push(Item::Bracket { active: true, delim_base: self.delims.len(), used: false });
                    i += 1;
                }
                ']' => {
                    flush(&mut buf, &mut self.items);
                    let Some(open) = brackets.pop() else {
                        buf.push(']');
                        i += 1;
                        continue;
                    };
                    let Item::Bracket { active, delim_base, .. } = self.items[open] else { unreachable!() };
                    let tail = if active { link_tail(&self.cs, i + 1) } else { None };
                    match tail {
                        Some((dest, next)) => {
                            // Emphasis inside the text closes before the link does.
                            self.process_emphasis(delim_base);
                            if let Item::Bracket { used, .. } = &mut self.items[open] {
                                *used = true;
                            }
                            self.links.push((open, self.items.len(), safe_link(&dest)));
                            self.items.push(Item::Nothing);
                            // Links don't nest: the `[`s before this one are plain text now.
                            for &b in &brackets {
                                if let Item::Bracket { active, .. } = &mut self.items[b] {
                                    *active = false;
                                }
                            }
                            i = next;
                        }
                        None => {
                            buf.push(']');
                            i += 1;
                        }
                    }
                }
                'h' | 'H' | 'w' | 'W' if AUTOLINK && self.address_may_start(i) => match bare_address(&self.cs, i) {
                    Some((shown, url, next)) => {
                        flush(&mut buf, &mut self.items);
                        self.items.push(Item::Auto { shown, url });
                        i = next;
                    }
                    None => {
                        buf.push(c);
                        i += 1;
                    }
                },
                _ => {
                    buf.push(c);
                    i += 1;
                }
            }
        }
        flush(&mut buf, &mut self.items);
    }

    fn run_len(&self, i: usize, ch: char) -> usize {
        self.cs[i..].iter().take_while(|&&c| c == ch).count()
    }

    /// The start of the next backtick run of exactly `n` at or after `from`.
    fn code_end(&self, from: usize, n: usize) -> Option<usize> {
        let mut j = from;
        while j < self.cs.len() {
            if self.cs[j] == '`' {
                let m = self.run_len(j, '`');
                if m == n {
                    return Some(j);
                }
                j += m;
            } else {
                j += 1;
            }
        }
        None
    }

    /// CommonMark's left/right-flanking rules for the run `cs[i..i + n]` of `ch`.
    fn flanking(&self, ch: char, i: usize, n: usize) -> (bool, bool) {
        let before = if i == 0 { ' ' } else { self.cs[i - 1] };
        let after = self.cs.get(i + n).copied().unwrap_or(' ');
        let (ws_b, ws_a) = (before.is_whitespace(), after.is_whitespace());
        let (p_b, p_a) = (is_punct(before), is_punct(after));
        let left = !ws_a && (!p_a || ws_b || p_b);
        let right = !ws_b && (!p_b || ws_a || p_a);
        if ch == '_' {
            (left && (!right || p_b), right && (!left || p_a))
        } else {
            (left, right)
        }
    }

    /// `<https://example.com>` / `<name@example.com>` at `i`: shown, url, index after `>`.
    fn angle_link(&self, i: usize) -> Option<(String, String, usize)> {
        let end = i + 1 + self.cs[i + 1..].iter().position(|&c| c == '>' || c == '<' || c.is_whitespace())?;
        if self.cs[end] != '>' || end == i + 1 {
            return None;
        }
        let inner: String = self.cs[i + 1..end].iter().collect();
        let scheme_len = inner.find(':');
        let is_uri = scheme_len.is_some_and(|n| {
            (2..=32).contains(&n)
                && inner.as_bytes()[0].is_ascii_alphabetic()
                && inner[..n].bytes().all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b))
        });
        let url = if is_uri {
            safe_link(&inner)?
        } else if inner.contains('@') && !inner.contains(['\\', '/']) && inner.split('@').count() == 2 {
            format!("mailto:{inner}")
        } else {
            return None;
        };
        Some((inner, url, end + 1))
    }

    /// A bare address can start here: not in the middle of a word or an address.
    fn address_may_start(&self, i: usize) -> bool {
        i == 0 || !(self.cs[i - 1].is_alphanumeric() || "/@._-=&%#+".contains(self.cs[i - 1]))
    }

    /// CommonMark's "process emphasis" over the delimiters from `bottom` on, which are then
    /// done with (what is left of them stays text).
    fn process_emphasis(&mut self, bottom: usize) {
        use std::collections::HashMap;
        // Where a closer of this kind last found no opener: nothing below needs looking at again.
        let mut floors: HashMap<(char, bool, usize), usize> = HashMap::new();
        let mut ci = bottom;
        while ci < self.delims.len() {
            let ci_item = self.delims[ci].item;
            let Item::Delim { ch, n: cn, orig: c_orig, open: c_open, close: c_close } = self.items[ci_item] else {
                unreachable!()
            };
            if !self.delims[ci].alive || !c_close || cn == 0 {
                ci += 1;
                continue;
            }
            let key = (ch, c_open, c_orig % 3);
            let floor = floors.get(&key).copied().unwrap_or(bottom).max(bottom);
            let mut found = None;
            let mut oi = ci;
            while oi > floor {
                oi -= 1;
                if !self.delims[oi].alive {
                    continue;
                }
                let Item::Delim { ch: och, n: on, orig: o_orig, open: o_open, close: o_close } =
                    self.items[self.delims[oi].item]
                else {
                    unreachable!()
                };
                if och != ch || !o_open || on == 0 {
                    continue;
                }
                // "Rule of 3": a run that can open and close pairs only when the lengths allow.
                if (c_open || o_close) && (o_orig + c_orig) % 3 == 0 && !(o_orig % 3 == 0 && c_orig % 3 == 0) {
                    continue;
                }
                found = Some(oi);
                break;
            }
            let Some(oi) = found else {
                floors.insert(key, ci);
                if !c_open {
                    self.delims[ci].alive = false;
                }
                ci += 1;
                continue;
            };
            let o_item = self.delims[oi].item;
            let Item::Delim { n: on, .. } = self.items[o_item] else { unreachable!() };
            let used = if ch == '~' || (on >= 2 && cn >= 2) { 2 } else { 1 };
            self.pairs.push((o_item, ci_item, ch, used));
            for d in &mut self.delims[oi + 1..ci] {
                d.alive = false;
            }
            if let Item::Delim { n, .. } = &mut self.items[o_item] {
                *n -= used;
                if *n == 0 {
                    self.delims[oi].alive = false;
                }
            }
            if let Item::Delim { n, .. } = &mut self.items[ci_item] {
                *n -= used;
                if *n == 0 {
                    self.delims[ci].alive = false;
                    ci += 1;
                }
            }
        }
        self.delims.truncate(bottom);
    }

    fn flatten(self) -> Vec<Span> {
        let n = self.items.len();
        // Styles over item ranges, as differences (a pair covers the items between its ends).
        let mut bold = vec![0i32; n + 1];
        let mut italic = vec![0i32; n + 1];
        let mut strike = vec![0i32; n + 1];
        for &(o, c, ch, used) in &self.pairs {
            let d = match (ch, used) {
                ('~', _) => &mut strike,
                (_, 2) => &mut bold,
                _ => &mut italic,
            };
            d[o + 1] += 1;
            d[c] -= 1;
        }
        let mut link: Vec<Option<String>> = self
            .items
            .iter()
            .map(|it| match it {
                Item::Auto { url, .. } => Some(url.clone()),
                _ => None,
            })
            .collect();
        for (o, c, url) in &self.links {
            for l in &mut link[o + 1..*c] {
                *l = url.clone();
            }
        }
        let (mut b, mut i, mut s) = (0, 0, 0);
        let mut out = Vec::with_capacity(n);
        for (k, item) in self.items.iter().enumerate() {
            b += bold[k];
            i += italic[k];
            s += strike[k];
            let (text, code) = match item {
                Item::Text(t) => (t.clone(), false),
                Item::Code(t) => (t.clone(), true),
                Item::Delim { ch, n, .. } => (ch.to_string().repeat(*n), false),
                Item::Bracket { used: true, .. } | Item::Nothing => continue,
                Item::Bracket { .. } => ("[".to_string(), false),
                Item::Auto { shown, .. } => (shown.clone(), false),
            };
            out.push(Span { text, bold: b > 0, italic: i > 0, strike: s > 0, code, link: link[k].clone() });
        }
        out
    }
}

fn flush(buf: &mut String, items: &mut Vec<Item>) {
    if !buf.is_empty() {
        items.push(Item::Text(std::mem::take(buf)));
    }
}

/// What CommonMark's flanking rules count as punctuation: ASCII punctuation, and (as in the
/// reference implementations) any other symbol, which includes emoji.
fn is_punct(c: char) -> bool {
    c.is_ascii_punctuation() || (!c.is_ascii() && !c.is_alphanumeric() && !c.is_whitespace())
}

/// A code span's text: line breaks are spaces, and one space on each side goes unless the
/// span is only spaces.
fn code_text(cs: &[char]) -> String {
    let mut s: String = cs.iter().map(|&c| if c == '\n' { ' ' } else { c }).collect();
    if s.len() > 2 && s.starts_with(' ') && s.ends_with(' ') && s.chars().any(|c| c != ' ') {
        s = s[1..s.len() - 1].to_string();
    }
    s
}

/// After a link's `]`: `(destination "title")`. The destination (escapes resolved) and the
/// index after `)`. A link needs a destination.
fn link_tail(cs: &[char], at: usize) -> Option<(String, usize)> {
    if cs.get(at) != Some(&'(') {
        return None;
    }
    let skip_ws = |mut i: usize| {
        while cs.get(i).is_some_and(|c| c.is_whitespace()) {
            i += 1;
        }
        i
    };
    let mut i = skip_ws(at + 1);
    let mut dest = String::new();
    if cs.get(i) == Some(&'<') {
        i += 1;
        loop {
            match cs.get(i)? {
                '>' => break,
                '<' | '\n' => return None,
                '\\' if cs.get(i + 1).is_some_and(char::is_ascii_punctuation) => {
                    dest.push(cs[i + 1]);
                    i += 2;
                }
                &c => {
                    dest.push(c);
                    i += 1;
                }
            }
        }
        i += 1;
    } else {
        let mut depth = 0usize;
        while let Some(&c) = cs.get(i) {
            match c {
                '\\' if cs.get(i + 1).is_some_and(char::is_ascii_punctuation) => {
                    dest.push(cs[i + 1]);
                    i += 2;
                    continue;
                }
                '(' => depth += 1,
                ')' if depth == 0 => break,
                ')' => depth -= 1,
                c if c.is_whitespace() || c.is_control() => break,
                _ => {}
            }
            dest.push(c);
            i += 1;
        }
        if depth != 0 {
            return None;
        }
    }
    if dest.is_empty() {
        return None;
    }
    let after = skip_ws(i);
    // An optional title: "…", '…' or (…).
    if after > i {
        if let Some(&q) = cs.get(after).filter(|c| matches!(c, '"' | '\'' | '(')) {
            let close = if q == '(' { ')' } else { q };
            let mut j = after + 1;
            loop {
                match cs.get(j)? {
                    '\\' => j += 2,
                    &c if c == close => break,
                    _ => j += 1,
                }
            }
            i = skip_ws(j + 1);
        } else {
            i = after;
        }
    } else {
        i = after;
    }
    (cs.get(i) == Some(&')')).then_some((dest, i + 1))
}

/// A bare `http://…`, `https://…` or `www.…` at `i`: shown, url, index after it.
fn bare_address(cs: &[char], i: usize) -> Option<(String, String, usize)> {
    let starts = |p: &str| {
        let mut it = cs[i..].iter();
        p.chars().all(|pc| it.next().is_some_and(|c| c.to_ascii_lowercase() == pc))
    };
    let prefix = if starts("https://") {
        8
    } else if starts("http://") {
        7
    } else if starts("www.") {
        4
    } else {
        return None;
    };
    let mut end = i + prefix;
    while end < cs.len() {
        let c = cs[end];
        let ok = if c.is_ascii() { c.is_ascii_graphic() && !"<>\"[]`{}|^\\".contains(c) } else { c.is_alphanumeric() };
        if !ok {
            break;
        }
        end += 1;
    }
    // Sentence punctuation and an unbalanced ")" after the address aren't part of it.
    while end > i + prefix {
        let c = cs[end - 1];
        let opens = cs[i..end].iter().filter(|&&c| c == '(').count();
        let closes = cs[i..end].iter().filter(|&&c| c == ')').count();
        if "?!.,:;*_~'\"".contains(c) || (c == ')' && closes > opens) {
            end -= 1;
        } else {
            break;
        }
    }
    let shown: String = cs[i..end].iter().collect();
    let rest = &shown[prefix..];
    // Something that looks like a host, not the bare scheme or "www.".
    if rest.is_empty() || !rest.chars().next().is_some_and(char::is_alphanumeric) {
        return None;
    }
    if prefix == 4 && !rest.contains('.') && !rest.contains('/') {
        return None;
    }
    let url = if prefix == 4 { format!("https://{shown}") } else { shown.clone() };
    Some((shown, url, end))
}

/// The destination a click may open: http, https or mailto, with an address that has no
/// scheme taken as https (`[x](example.com)`). None: show the text, not a link.
pub fn safe_link(dest: &str) -> Option<String> {
    let d = dest.trim();
    if d.is_empty() || d.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    if let Some(colon) = d.find(':') {
        let scheme = &d[..colon];
        if !scheme.is_empty()
            && scheme.as_bytes()[0].is_ascii_alphabetic()
            && scheme.bytes().all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b))
        {
            let lower = scheme.to_ascii_lowercase();
            return match lower.as_str() {
                "http" | "https" => (d.len() > colon + 3 && d[colon + 1..].starts_with("//")).then(|| d.to_string()),
                "mailto" => (d.len() > colon + 1).then(|| d.to_string()),
                _ => None,
            };
        }
    }
    if let Some(rest) = d.strip_prefix("//") {
        return (!rest.is_empty()).then(|| format!("https:{d}"));
    }
    // "example.com/path": a host with a dot before any slash.
    let host = d.split(['/', '?', '#']).next().unwrap_or("");
    (host.contains('.') && !host.starts_with('.') && !host.ends_with('.')).then(|| format!("https://{d}"))
}

// ------------------------------------------------------------------ Slint's text

/// A line of the output: its pieces (no `\n` in any).
type Line = Vec<Span>;

fn lines(spans: &[Span]) -> Vec<Line> {
    let mut out: Vec<Line> = vec![Vec::new()];
    for s in spans {
        for (k, part) in s.text.split('\n').enumerate() {
            if k > 0 {
                out.push(Vec::new());
            }
            if !part.is_empty() {
                out.last_mut().unwrap().push(Span { text: part.to_string(), ..s.clone() });
            }
        }
    }
    out
}

/// Whitespace at the edge of an emphasised run is moved out of it: a delimiter next to a
/// space doesn't parse. A whitespace-only run isn't emphasised at all.
fn peel(line: Line) -> Line {
    let mut out = Line::new();
    for s in line {
        let emphasised = s.bold || s.italic || s.strike;
        if !emphasised || s.code {
            out.push(s);
            continue;
        }
        let body = s.text.trim_matches(|c: char| c.is_whitespace());
        if body.is_empty() {
            out.push(Span { bold: false, italic: false, strike: false, ..s });
            continue;
        }
        let lead = &s.text[..s.text.len() - s.text.trim_start().len()];
        let trail = &s.text[s.text.trim_end().len()..];
        let plain = |t: &str| Span { text: t.to_string(), bold: false, italic: false, strike: false, ..s.clone() };
        if !lead.is_empty() {
            out.push(plain(lead));
        }
        out.push(Span { text: body.to_string(), ..s.clone() });
        if !trail.is_empty() {
            out.push(plain(trail));
        }
    }
    out
}

fn escape(text: &str, out: &mut String) {
    for c in text.chars() {
        if c.is_ascii_punctuation() {
            out.push('\\');
        }
        out.push(c);
    }
}

fn link_destination(url: &str, out: &mut String) {
    for c in url.chars() {
        match c {
            '<' => out.push_str("%3C"),
            '>' => out.push_str("%3E"),
            '\\' => out.push_str("%5C"),
            ' ' => out.push_str("%20"),
            '\n' | '\r' => {}
            '&' => out.push_str("\\&"),
            c => out.push(c),
        }
    }
}

fn code_span(text: &str, out: &mut String) {
    let longest = text.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest + 1);
    let pad = text.starts_with('`')
        || text.ends_with('`')
        || (text.starts_with(' ') && text.ends_with(' ') && text.trim() != "");
    out.push_str(&fence);
    if pad {
        out.push(' ');
    }
    out.push_str(text);
    if pad {
        out.push(' ');
    }
    out.push_str(&fence);
}

/// The runs as Markdown for Slint, and the plain text Slint should read back from it.
/// Every literal character is escaped and styles are closed at the end of each line (Slint
/// starts a paragraph per line, and a style can't span two), so the only constructs Slint sees
/// are the ones written here. A blank line is a non-breaking space: Slint drops empty lines.
pub fn to_markdown(spans: &[Span]) -> (String, String) {
    let mut md = String::new();
    let mut plain = String::new();
    if spans.is_empty() {
        return (md, plain);
    }
    for (n, line) in lines(spans).into_iter().enumerate() {
        if n > 0 {
            md.push('\n');
            plain.push('\n');
        }
        let mut line = peel(line);
        // Markdown drops blanks at the end of a line, so they aren't written.
        while let Some(last) = line.last_mut() {
            last.text.truncate(last.text.trim_end_matches([' ', '\t']).len());
            if last.text.is_empty() {
                line.pop();
            } else {
                break;
            }
        }
        // Leading blanks would make an indented code block (and are lost): keep them as
        // non-breaking spaces.
        if let Some(first) = line.first_mut() {
            let rest = first.text.trim_start_matches([' ', '\t']);
            let lead = first.text.len() - rest.len();
            first.text = format!("{}{rest}", "\u{a0}".repeat(lead));
        }
        if line.iter().all(|s| s.text.is_empty()) {
            md.push('\u{a0}');
            plain.push('\u{a0}');
            continue;
        }
        // Open styles, outermost first: link, strike, bold, italic.
        let mut open: Vec<Style> = Vec::new();
        for s in &line {
            let mut want: Vec<Style> = Vec::new();
            if let Some(url) = &s.link {
                want.push(Style::Link(url.clone()));
            }
            if s.strike {
                want.push(Style::Strike);
            }
            if s.bold {
                want.push(Style::Bold);
            }
            if s.italic {
                want.push(Style::Italic);
            }
            let keep = open.iter().zip(&want).take_while(|(a, b)| a == b).count();
            while open.len() > keep {
                open.pop().unwrap().close(&mut md);
            }
            for st in &want[keep..] {
                st.open(&mut md);
                open.push(st.clone());
            }
            if s.code {
                code_span(&s.text, &mut md);
            } else {
                escape(&s.text, &mut md);
            }
            plain.push_str(&s.text);
        }
        while let Some(st) = open.pop() {
            st.close(&mut md);
        }
    }
    (md, plain)
}

#[derive(Clone, PartialEq)]
enum Style {
    Link(String),
    Strike,
    Bold,
    Italic,
}

impl Style {
    fn open(&self, out: &mut String) {
        out.push_str(match self {
            Style::Link(_) => "[",
            Style::Strike => "~~",
            Style::Bold => "**",
            Style::Italic => "*",
        });
    }

    fn close(&self, out: &mut String) {
        match self {
            Style::Link(url) => {
                out.push_str("](<");
                link_destination(url, out);
                out.push_str(">)");
            }
            Style::Strike => out.push_str("~~"),
            Style::Bold => out.push_str("**"),
            Style::Italic => out.push('*'),
        }
    }
}

/// `text` for a Slint `StyledText` element: its Markdown, styled and linked. If Slint
/// can't take it, the text as it is, unstyled.
pub fn styled(text: &str) -> slint::StyledText {
    let (md, _) = to_markdown(&parse(text));
    slint::StyledText::from_markdown(&md).unwrap_or_else(|_| slint::StyledText::from_plain_text(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b(text: &str) -> Span {
        Span { text: text.into(), bold: true, ..Default::default() }
    }
    fn i(text: &str) -> Span {
        Span { text: text.into(), italic: true, ..Default::default() }
    }
    fn p(text: &str) -> Span {
        Span::plain(text)
    }
    fn l(text: &str, url: &str) -> Span {
        Span { text: text.into(), link: Some(url.into()), ..Default::default() }
    }

    #[test]
    fn plain_text_is_one_run() {
        assert_eq!(parse("hello world"), [p("hello world")]);
        assert_eq!(parse(""), []);
    }

    #[test]
    fn bold_italic_strike_and_code() {
        assert_eq!(parse("a **b** c"), [p("a "), b("b"), p(" c")]);
        assert_eq!(parse("a *b* c"), [p("a "), i("b"), p(" c")]);
        assert_eq!(parse("a _b_ c"), [p("a "), i("b"), p(" c")]);
        assert_eq!(parse("a __b__ c"), [p("a "), b("b"), p(" c")]);
        assert_eq!(parse("***both***"), [Span { text: "both".into(), bold: true, italic: true, ..Default::default() }]);
        assert_eq!(parse("~~gone~~"), [Span { text: "gone".into(), strike: true, ..Default::default() }]);
        assert_eq!(parse("`x*y`"), [Span { text: "x*y".into(), code: true, ..Default::default() }]);
        assert_eq!(
            parse("**a *b* c**"),
            [b("a "), Span { text: "b".into(), bold: true, italic: true, ..Default::default() }, b(" c")]
        );
    }

    #[test]
    fn delimiters_that_cant_open_or_close_stay_text() {
        assert_eq!(parse("snake_case_name"), [p("snake_case_name")]);
        assert_eq!(parse("2 * 3 * 4"), [p("2 * 3 * 4")]);
        assert_eq!(parse("rated 5* ok"), [p("rated 5* ok")]);
        assert_eq!(parse("** not bold **"), [p("** not bold **")]);
        assert_eq!(parse("**unclosed"), [p("**unclosed")]);
        assert_eq!(parse("*a **b*"), [p("*a *"), i("b")]);
        assert_eq!(parse("~single~ and ~~~three~~~"), [p("~single~ and ~~~three~~~")]);
    }

    #[test]
    fn links_and_autolinks() {
        assert_eq!(
            parse("see [my site](https://example.com/a?b=1) now"),
            [p("see "), l("my site", "https://example.com/a?b=1"), p(" now")]
        );
        assert_eq!(parse("[t](https://e.com \"title\")"), [l("t", "https://e.com")]);
        // (an address with a space in it isn't one)
        assert_eq!(parse("[t](<https://e.com/a b>)"), [p("t")]);
        assert_eq!(parse("[t](https://e.com/a_(b))"), [l("t", "https://e.com/a_(b)")]);
        assert_eq!(parse("<https://example.com>"), [l("https://example.com", "https://example.com")]);
        assert_eq!(parse("<me@example.com>"), [l("me@example.com", "mailto:me@example.com")]);
        // Emphasis inside link text; a link inside bold.
        assert_eq!(
            parse("[**hi**](https://e.com)"),
            [Span { text: "hi".into(), bold: true, link: Some("https://e.com".into()), ..Default::default() }]
        );
        assert_eq!(
            parse("**[x](https://e.com)**"),
            [Span { text: "x".into(), bold: true, link: Some("https://e.com".into()), ..Default::default() }]
        );
        // No destination, no link; brackets without a tail are text.
        assert_eq!(parse("[a]() [b] [c](d"), [p("[a]() [b] [c](d")]);
    }

    #[test]
    fn only_web_and_mail_links_are_links() {
        assert_eq!(parse("[click](javascript:alert(1))"), [p("click")]);
        assert_eq!(parse("[f](file:///etc/passwd)"), [p("f")]);
        assert_eq!(parse("<javascript:alert(1)>"), [p("<javascript:alert(1)>")]);
        assert_eq!(parse("[x](example.com/a)"), [l("x", "https://example.com/a")]);
        assert_eq!(parse("[x](//example.com)"), [l("x", "https://example.com")]);
        assert_eq!(parse("[x](nothost)"), [p("x")]);
        assert_eq!(safe_link("HTTPS://E.com").as_deref(), Some("HTTPS://E.com"));
        assert_eq!(safe_link("mailto:a@b.c").as_deref(), Some("mailto:a@b.c"));
        assert_eq!(safe_link("http:"), None);
        assert_eq!(safe_link("https://a b"), None);
    }

    #[test]
    fn links_dont_nest() {
        assert_eq!(
            parse("[a [b](https://one.com) c](https://two.com)"),
            [p("[a "), l("b", "https://one.com"), p(" c]("), l("https://two.com", "https://two.com"), p(")")]
        );
    }

    #[test]
    fn bare_addresses_become_links_without_their_sentence_punctuation() {
        assert_eq!(
            parse("go to https://example.com."),
            [p("go to "), l("https://example.com", "https://example.com"), p(".")]
        );
        assert_eq!(
            parse("(see https://example.com/a_(b))"),
            [p("(see "), l("https://example.com/a_(b)", "https://example.com/a_(b)"), p(")")]
        );
        assert_eq!(parse("(https://e.com/x)"), [p("("), l("https://e.com/x", "https://e.com/x"), p(")")]);
        assert_eq!(parse("www.example.com/x!"), [l("www.example.com/x", "https://www.example.com/x"), p("!")]);
        // Underscores and asterisks inside an address are part of it, not emphasis.
        assert_eq!(parse("https://e.com/a_b_c/*x*"), [l("https://e.com/a_b_c/*x", "https://e.com/a_b_c/*x"), p("*")]);
        // Not addresses.
        assert_eq!(parse("https:// nothing"), [p("https:// nothing")]);
        assert_eq!(parse("www. or www.x"), [p("www. or www.x")]);
        assert_eq!(parse("xhttps://e.com"), [p("xhttps://e.com")]);
        assert_eq!(parse("me@www.example.com"), [p("me@www.example.com")]);
        // A very long one stays one link.
        let long = format!("https://example.com/{}", "a".repeat(5000));
        assert_eq!(parse(&long), [l(&long, &long)]);
    }

    #[test]
    fn escapes_and_unmatched_backticks() {
        assert_eq!(parse(r"\*not italic\*"), [p("*not italic*")]);
        assert_eq!(parse(r"a \\ b \q"), [p(r"a \ b \q")]);
        assert_eq!(parse("``a ` b``"), [Span { text: "a ` b".into(), code: true, ..Default::default() }]);
        assert_eq!(parse("`open"), [p("`open")]);
        assert_eq!(parse("` `` `"), [Span { text: "``".into(), code: true, ..Default::default() }]);
    }

    #[test]
    fn block_syntax_stays_literal() {
        assert_eq!(
            parse("# not a heading\n- not a list\n1. nor this\n> nor a quote"),
            [p("# not a heading\n- not a list\n1. nor this\n> nor a quote")]
        );
        assert_eq!(parse("@someone #house <b>x</b>"), [p("@someone #house <b>x</b>")]);
    }

    #[test]
    fn newlines_are_kept_and_a_blank_line_ends_the_paragraph() {
        assert_eq!(parse("a\nb"), [p("a\nb")]);
        assert_eq!(parse("a\r\nb\rc"), [p("a\nb\nc")]);
        assert_eq!(parse("a\n\n\nb"), [p("a\n\n\nb")]);
        assert_eq!(parse("\n\nx\n"), [p("\n\nx\n")]);
        // Emphasis runs over a line break, but not over a blank line.
        assert_eq!(parse("**a\nb**"), [b("a\nb")]);
        assert_eq!(parse("**a\n\nb**"), [p("**a\n\nb**")]);
        assert_eq!(parse("a\n  \nb"), [p("a\n\nb")]);
    }

    #[test]
    fn emoji_and_unicode_are_text_and_count_as_punctuation_for_flanking() {
        assert_eq!(parse("**🔥 fire**"), [b("🔥 fire")]);
        assert_eq!(parse("**fire 🔥**"), [b("fire 🔥")]);
        assert_eq!(parse("été **très** bon 👨‍👩‍👧"), [p("été "), b("très"), p(" bon 👨‍👩‍👧")]);
        assert_eq!(parse("日本語 *テスト*"), [p("日本語 "), i("テスト")]);
        assert_eq!(parse("https://e.com🔥"), [l("https://e.com", "https://e.com"), p("🔥")]);
    }

    #[test]
    fn nonsense_never_panics_and_keeps_every_character() {
        let alphabet: Vec<char> = "*_~`[]()<>\\\n !h.:/aw€é🔥&\"'#-".chars().collect();
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        for _ in 0..3000 {
            let len = {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                (seed >> 33) % 40
            };
            let text: String = (0..len)
                .map(|_| {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    alphabet[(seed >> 33) as usize % alphabet.len()]
                })
                .collect();
            let spans = parse(&text);
            let (md, plain) = to_markdown(&spans);
            // Slint takes what we write, and reads back the text the runs hold (brackets and
            // delimiters that styled something are gone, so the runs are the reference).
            let styled = slint::StyledText::from_markdown(&md).unwrap_or_else(|e| panic!("{text:?} -> {md:?}: {e}"));
            let read = i_slint_core::styled_text::get_raw_text(&styled);
            assert_eq!(read, plain, "{text:?} -> {md:?}");
            // Links are always safe ones.
            for s in &spans {
                if let Some(u) = &s.link {
                    assert_eq!(safe_link(u).as_deref(), Some(u.as_str()), "{text:?}");
                }
            }
        }
    }

    #[test]
    fn pathological_input_is_bounded() {
        let started = std::time::Instant::now();
        for text in [
            "*a ".repeat(8000),
            "_".repeat(30_000),
            "[".repeat(30_000),
            "`a ``b ```c ".repeat(2000),
            "**_~~[".repeat(5000),
            "(".repeat(30_000),
            format!("[x]({})", "(".repeat(30_000)),
            "<".repeat(30_000),
        ] {
            let spans = parse(&text);
            let (md, _) = to_markdown(&spans);
            assert!(slint::StyledText::from_markdown(&md).is_ok());
        }
        assert!(started.elapsed() < std::time::Duration::from_secs(20), "{:?}", started.elapsed());
    }

    #[test]
    fn text_past_the_limit_is_shown_plain() {
        let text = format!("{}**late**", "x".repeat(MAX_CHARS));
        let spans = parse(&text);
        // (one run: the tail is plain text next to the plain head)
        assert_eq!(spans, [p(&text)]);
        assert!(spans.iter().all(|s| !s.bold));
    }

    // ---- what Slint is given

    #[test]
    fn markdown_for_slint_escapes_everything_literal() {
        let (md, plain) = to_markdown(&parse("# 1. a_b *x* <b> & [y](https://e.com/?a=1&b=2)"));
        assert_eq!(md, r"\# 1\. a\_b *x* \<b\> \& [y](<https://e.com/?a=1\&b=2>)");
        assert_eq!(plain, "# 1. a_b x <b> & y");
    }

    #[test]
    fn lines_close_their_styles_blank_lines_and_indents_survive() {
        let (md, plain) = to_markdown(&parse("**a\nb**\n\n    code?"));
        assert_eq!(md, "**a**\n**b**\n\u{a0}\n\u{a0}\u{a0}\u{a0}\u{a0}code\\?");
        assert_eq!(plain, "a\nb\n\u{a0}\n\u{a0}\u{a0}\u{a0}\u{a0}code?");
        let styled = slint::StyledText::from_markdown(&md).unwrap();
        assert_eq!(i_slint_core::styled_text::get_raw_text(&styled), plain);
    }

    #[test]
    fn whitespace_leaves_the_emphasis_so_it_still_parses() {
        // "**a **" would not parse back; the space goes outside.
        let spans = [Span { text: " a ".into(), bold: true, ..Default::default() }, p("z")];
        let (md, _) = to_markdown(&spans);
        assert_eq!(md, "\u{a0}**a** z");
    }

    #[test]
    fn code_spans_with_backticks_get_a_longer_fence() {
        let spans = [Span { text: "a`b".into(), code: true, ..Default::default() }];
        assert_eq!(to_markdown(&spans).0, "``a`b``");
        let spans = [Span { text: "`x`".into(), code: true, ..Default::default() }];
        assert_eq!(to_markdown(&spans).0, "`` `x` ``");
    }

    #[test]
    fn styled_text_carries_links_and_falls_back_to_plain() {
        let s = styled("hi **there** [x](https://e.com)");
        let debug = format!("{s:?}");
        assert!(debug.contains("https://e.com"), "{debug}");
        assert!(debug.contains("Strong"), "{debug}");
        assert_eq!(i_slint_core::styled_text::get_raw_text(&styled("")), "");
    }
}
