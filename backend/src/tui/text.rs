//! Turns text into lines that fit: measuring, wrapping, and reading Markdown.

use crate::tui::theme;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use std::borrow::Cow;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

pub fn width(text: &str) -> usize {
    if text.bytes().all(|b| (0x20..0x7f).contains(&b)) {
        return text.len();
    }
    text.width()
}

/// Cut to `max` columns, with a mark where something is missing.
pub fn fit(text: &str, max: usize) -> String {
    if text.bytes().all(|b| (0x20..0x7f).contains(&b)) {
        if text.len() <= max {
            return text.to_string();
        }
        if max == 0 {
            return String::new();
        }
        let mut out = String::with_capacity(max + 2);
        out.push_str(&text[..max - 1]);
        out.push('…');
        return out;
    }
    if width(text) <= max {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for g in text.graphemes(true) {
        if used + width(g) + 1 > max {
            break;
        }
        used += width(g);
        out.push_str(g);
    }
    if max > 0 {
        out.push('…');
    }
    out
}

/// The first line with something on it, for places that have room for only one.
pub fn first_line(text: &str) -> &str {
    text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("")
}

/// Terminal escape codes, tabs and other control characters would tear up the screen.
pub fn plain(text: &str) -> String {
    plain_cow(text).into_owned()
}

pub(crate) fn plain_cow(text: &str) -> Cow<'_, str> {
    // Beyond ASCII there are more of them: U+009B alone starts an escape code.
    if !text.chars().any(|c| c.is_control() && c != '\n') {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for ch in chars.by_ref() {
                        if ('@'..='~').contains(&ch) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(ch) = chars.next() {
                        if ch == '\x07' {
                            break;
                        }
                        if ch == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some('(' | ')') => {
                    chars.next();
                    chars.next();
                }
                _ => {}
            },
            '\t' => out.push_str("    "),
            '\n' => out.push('\n'),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    Cow::Owned(out)
}

pub fn line_width(line: &Line) -> usize {
    line.spans.iter().map(|s| width(&s.content)).sum()
}

/// Break styled text into lines of at most `max` columns, between words where possible.
/// Every line after the first starts with `hang`.
pub fn wrap(spans: Vec<Span<'static>>, max: usize, hang: Vec<Span<'static>>) -> Vec<Line<'static>> {
    let hang_width: usize = hang.iter().map(|s| width(&s.content)).sum();
    let max = max.max(hang_width + 4);
    // Fast path: single line that already fits without any wrapping.
    let total_width: usize = spans.iter().map(|s| width(&s.content)).sum();
    if total_width <= max {
        let mut line: Vec<Span<'static>> = Vec::with_capacity(spans.len());
        for span in spans {
            push_str(&mut line, &span.content, span.style);
        }
        return vec![Line::from(line)];
    }

    let mut lines: Vec<Vec<Span<'static>>> = vec![Vec::new()];
    let mut used = 0;
    let mut word: Vec<(&str, Style)> = Vec::new();
    let mut word_width = 0;
    // Room to break lines only matters once something other than the hang or leading spaces is on the line.
    let mut empty = true;

    let place = |lines: &mut Vec<Vec<Span<'static>>>,
                 word: &mut Vec<(&str, Style)>,
                 word_width: &mut usize,
                 used: &mut usize,
                 empty: &mut bool,
                 is_space: bool| {
        if word.is_empty() {
            return;
        }
        if *used + *word_width > max && !*empty {
            // The space before the word is not needed at the end of a line.
            if let Some(last) = lines.last_mut() {
                while last
                    .last()
                    .is_some_and(|s| s.content.bytes().all(|b| b == b' '))
                {
                    last.pop();
                }
            }
            lines.push(hang.clone());
            *used = hang_width;
            *empty = true;
        }
        for (piece, style) in word.drain(..) {
            let pw = width(piece);
            if *used + pw <= max {
                *used += pw;
                push_str(lines.last_mut().expect("there is a line"), piece, style);
                continue;
            }
            // Longer than a whole line: break it anywhere.
            let mut part = String::new();
            for g in piece.graphemes(true) {
                let gw = width(g);
                if *used + gw > max && (*used > hang_width || !part.is_empty()) {
                    if !part.is_empty() {
                        push_str(lines.last_mut().expect("there is a line"), &part, style);
                        part.clear();
                    }
                    lines.push(hang.clone());
                    *used = hang_width;
                }
                *used += gw;
                part.push_str(g);
            }
            if !part.is_empty() {
                push_str(lines.last_mut().expect("there is a line"), &part, style);
            }
        }
        *word_width = 0;
        if !is_space {
            *empty = false;
        }
    };

    for span in &spans {
        let style = span.style;
        let text = span.content.as_ref();
        if text.is_ascii() {
            // Fast ASCII word/space segmentation (no Unicode UAX #29 tables or String allocs).
            let bytes = text.as_bytes();
            let mut i = 0;
            while i < bytes.len() {
                let start = i;
                if bytes[i] == b' ' {
                    while i < bytes.len() && bytes[i] == b' ' {
                        i += 1;
                    }
                    let piece = &text[start..i];
                    place(&mut lines, &mut word, &mut word_width, &mut used, &mut empty, false);
                    if used + piece.len() <= max && !(empty && used == hang_width && hang_width > 0) {
                        word.push((piece, style));
                        word_width = piece.len();
                        place(&mut lines, &mut word, &mut word_width, &mut used, &mut empty, true);
                    } else if !empty {
                        // The gap is the end of this line, and the next word starts another.
                        used = max;
                    }
                } else {
                    while i < bytes.len() && bytes[i] != b' ' {
                        i += 1;
                    }
                    let piece = &text[start..i];
                    word.push((piece, style));
                    word_width += piece.len();
                }
            }
        } else {
            for piece in text.split_word_bounds() {
                if !piece.is_empty() && piece.bytes().all(|b| b == b' ') {
                    place(&mut lines, &mut word, &mut word_width, &mut used, &mut empty, false);
                    if used + piece.len() <= max && !(empty && used == hang_width && hang_width > 0) {
                        word.push((piece, style));
                        word_width = piece.len();
                        place(&mut lines, &mut word, &mut word_width, &mut used, &mut empty, true);
                    } else if !empty {
                        // The gap is the end of this line, and the next word starts another.
                        used = max;
                    }
                } else {
                    word.push((piece, style));
                    word_width += width(piece);
                }
            }
        }
    }
    place(&mut lines, &mut word, &mut word_width, &mut used, &mut empty, false);
    lines.into_iter().map(Line::from).collect()
}

/// Join neighbours of the same style, so there is less to draw.
fn push_str(line: &mut Vec<Span<'static>>, text: &str, style: Style) {
    if text.is_empty() {
        return;
    }
    match line.last_mut() {
        Some(last) if last.style == style => last.content.to_mut().push_str(text),
        _ => line.push(Span::styled(text.to_string(), style)),
    }
}

/// Remove the notes agents leave for Legatus. They are shown in their own place.
pub fn without_directives(text: &str) -> String {
    if !text.contains("[[") {
        return text.trim().to_string();
    }
    const TAGS: [(&str, &str); 4] = [
        ("[[BLACKBOARD", "[[/BLACKBOARD]]"),
        ("[[MESSAGE", "[[/MESSAGE]]"),
        ("[[SPAWN_TASK", "[[/SPAWN_TASK]]"),
        ("[[ENLIST", "[[/ENLIST]]"),
    ];
    let mut buf = text.to_string();
    for (open, close) in TAGS {
        while let Some(start) = buf.find(open) {
            let end = buf[start..]
                .find(close)
                .map_or(buf.len(), |i| start + i + close.len());
            buf.replace_range(start..end, "");
        }
    }
    buf.trim().to_string()
}

/// Markdown as lines that fit into `max` columns.
pub fn markdown(source: &str, max: usize, base: Style) -> Vec<Line<'static>> {
    markdown_limited(source, max, base, None).0
}

/// Render at most `glimpse` lines of Markdown (or `glimpse + 1` if there is only 1 extra line),
/// and count any remaining lines without allocating spans, strings, or syntax highlighting.
/// Returns `(rendered_lines, hidden_lines)`.
pub fn markdown_glimpse(
    source: &str,
    max: usize,
    base: Style,
    glimpse: usize,
) -> (Vec<Line<'static>>, usize) {
    markdown_limited(source, max, base, Some(glimpse))
}

fn markdown_limited(
    source: &str,
    max: usize,
    base: Style,
    glimpse: Option<usize>,
) -> (Vec<Line<'static>>, usize) {
    let source = plain_cow(source);
    let mut out: Vec<Line<'static>> = Vec::new();
    let mut total_lines: usize = 0;
    let mut last_was_blank = true;
    let mut lines = source.lines().peekable();

    let count_only = |out: &[Line<'static>], total: usize| -> bool {
        glimpse.is_some_and(|g| out.len() > g + 1 && total > g + 1)
    };

    let push_blank = |out: &mut Vec<Line<'static>>, total: &mut usize, last_blank: &mut bool| {
        if !*last_blank {
            if !count_only(out, *total) {
                out.push(Line::default());
            }
            *total += 1;
            *last_blank = true;
        }
    };

    let push_lines = |out: &mut Vec<Line<'static>>,
                      total: &mut usize,
                      last_blank: &mut bool,
                      added: Vec<Line<'static>>| {
        if let Some(last) = added.last() {
            *last_blank = line_width(last) == 0;
        }
        *total += added.len();
        out.extend(added);
    };

    while let Some(raw) = lines.next() {
        let line = raw.trim_end();
        let body = line.trim_start();
        let indent = (line.len() - body.len()).min(12);
        let skipping = count_only(&out, total_lines);

        if let Some(fence) = ["```", "~~~"].into_iter().find(|f| body.starts_with(f)) {
            let language = if skipping {
                String::new()
            } else {
                body.trim_start_matches(['`', '~']).trim().to_lowercase()
            };
            push_blank(&mut out, &mut total_lines, &mut last_was_blank);
            if skipping {
                let inner = max.saturating_sub(4).max(8);
                let mut had_code = false;
                for l in lines.by_ref() {
                    if l.trim_start().starts_with(fence) {
                        break;
                    }
                    let stripped = strip_spaces_prefix(l, indent);
                    total_lines += count_wrapped_plain(stripped, inner, 0);
                    had_code = true;
                }
                if had_code {
                    last_was_blank = false;
                }
                if lines.peek().is_some_and(|l| !l.trim().is_empty()) {
                    total_lines += 1;
                    last_was_blank = true;
                }
                continue;
            }
            let mut code = Vec::new();
            for l in lines.by_ref() {
                if l.trim_start().starts_with(fence) {
                    break;
                }
                code.push(strip_spaces_prefix(l, indent).to_string());
            }
            push_lines(&mut out, &mut total_lines, &mut last_was_blank, code_block(&code, &language, max));
            if lines.peek().is_some_and(|l| !l.trim().is_empty()) {
                out.push(Line::default());
                total_lines += 1;
                last_was_blank = true;
            }
            continue;
        }
        if body.is_empty() {
            push_blank(&mut out, &mut total_lines, &mut last_was_blank);
            continue;
        }
        if body.starts_with('|') && lines.peek().is_some_and(|l| is_table_rule(l)) {
            let mut rows = vec![table_row(body)];
            lines.next();
            while let Some(l) = lines.next_if(|l| l.trim_start().starts_with('|')) {
                rows.push(table_row(l.trim()));
            }
            push_blank(&mut out, &mut total_lines, &mut last_was_blank);
            let tbl = table(&rows, max, base);
            if skipping {
                if !tbl.is_empty() {
                    total_lines += tbl.len();
                    last_was_blank = false;
                }
            } else {
                push_lines(&mut out, &mut total_lines, &mut last_was_blank, tbl);
            }
            continue;
        }
        let level = body.bytes().take_while(|b| *b == b'#').count();
        if (1..=6).contains(&level) && body[level..].starts_with(' ') {
            push_blank(&mut out, &mut total_lines, &mut last_was_blank);
            let heading = body[level..].trim();
            if skipping {
                total_lines += count_wrapped_inline(heading, max, 0);
                last_was_blank = false;
            } else {
                let style = if level <= 2 { theme::bold(theme::BRIGHT) } else { theme::bold(theme::TEXT) };
                push_lines(&mut out, &mut total_lines, &mut last_was_blank, wrap(inline(heading, style), max, Vec::new()));
            }
            continue;
        }
        if (body.starts_with("---") || body.starts_with("***") || body.starts_with("___"))
            && body.chars().all(|c| "-*_ ".contains(c))
        {
            if !skipping {
                out.push(Line::styled("─".repeat(max.min(48)), theme::fg(theme::EDGE)));
            }
            total_lines += 1;
            last_was_blank = false;
            continue;
        }
        if let Some(quote) = body.strip_prefix('>') {
            let text = quote.trim();
            if skipping {
                total_lines += count_wrapped_inline(text, max, 2);
                last_was_blank = false;
            } else {
                let bar = || Span::styled("▎ ", theme::fg(theme::EDGE_ACTIVE));
                let mut spans = vec![bar()];
                spans.extend(inline(text, base.fg(theme::SOFT)));
                push_lines(&mut out, &mut total_lines, &mut last_was_blank, wrap(spans, max, vec![bar()]));
            }
            continue;
        }
        let (mark, rest) = list_item(body);
        if let Some(mark) = mark {
            let hang_w = indent + width(&mark);
            if skipping {
                total_lines += count_wrapped_inline(rest, max, hang_w);
                last_was_blank = false;
            } else {
                let pad = " ".repeat(indent);
                let hang = " ".repeat(hang_w);
                let mut spans = vec![Span::raw(pad), Span::styled(mark, theme::fg(theme::SOFT))];
                spans.extend(inline(rest, base));
                push_lines(&mut out, &mut total_lines, &mut last_was_blank, wrap(spans, max, vec![Span::raw(hang)]));
            }
            continue;
        }
        if skipping {
            total_lines += count_wrapped_inline(body, max, indent);
            last_was_blank = false;
        } else {
            let pad = " ".repeat(indent);
            let mut spans = vec![Span::raw(pad.clone())];
            spans.extend(inline(body, base));
            push_lines(&mut out, &mut total_lines, &mut last_was_blank, wrap(spans, max, vec![Span::raw(pad)]));
        }
    }
    if last_was_blank && total_lines > 0 {
        total_lines -= 1;
        if out.last().is_some_and(|l| line_width(l) == 0) {
            out.pop();
        }
    }
    while out.last().is_some_and(|l| line_width(l) == 0) {
        out.pop();
    }
    let Some(g) = glimpse else {
        return (out, 0);
    };
    let hidden = total_lines.saturating_sub(g);
    if hidden > 1 {
        out.truncate(g);
        (out, hidden)
    } else {
        (out, 0)
    }
}

fn strip_spaces_prefix(s: &str, max_spaces: usize) -> &str {
    let bytes = s.as_bytes();
    if bytes.len() >= max_spaces && bytes[..max_spaces].iter().all(|&b| b == b' ') {
        &s[max_spaces..]
    } else {
        s
    }
}

/// Count how many lines `text` wraps into with a `hang_width` prefix, without allocations.
fn count_wrapped_plain(text: &str, max: usize, hang_width: usize) -> usize {
    let max = max.max(hang_width + 4);
    let avail = max.saturating_sub(hang_width).max(1);
    let w = width(text);
    if hang_width + w <= max {
        return 1;
    }
    if text.is_ascii() {
        let bytes = text.as_bytes();
        let mut lines = 1usize;
        let mut used = hang_width;
        let mut empty = true;
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b' ' {
                let start = i;
                while i < bytes.len() && bytes[i] == b' ' {
                    i += 1;
                }
                let sp = i - start;
                if used + sp <= max && !(empty && used == hang_width && hang_width > 0) {
                    used += sp;
                }
            } else {
                let start = i;
                while i < bytes.len() && bytes[i] != b' ' {
                    i += 1;
                }
                let ww = i - start;
                if used + ww > max && !empty {
                    lines += 1;
                    used = hang_width;
                }
                if used + ww <= max {
                    used += ww;
                } else {
                    let rem = ww.saturating_sub(max.saturating_sub(used));
                    lines += rem.div_ceil(avail);
                    let tail = rem % avail;
                    used = hang_width + if tail == 0 { avail } else { tail };
                }
                empty = false;
            }
        }
        return lines;
    }
    w.div_ceil(avail).max(1)
}

fn count_wrapped_inline(text: &str, max: usize, hang_width: usize) -> usize {
    if !text
        .bytes()
        .any(|b| matches!(b, b'`' | b'*' | b'_' | b'[' | b'\\'))
    {
        return count_wrapped_plain(text, max, hang_width);
    }
    let max = max.max(hang_width + 4);
    if hang_width + width(text) <= max {
        return 1;
    }
    let spans = inline(text, Style::new());
    wrap(spans, max, vec![Span::raw(" ".repeat(hang_width))]).len()
}

fn list_item(body: &str) -> (Option<String>, &str) {
    for bullet in ["- ", "* ", "+ "] {
        if let Some(rest) = body.strip_prefix(bullet) {
            let rest = rest.trim_start();
            return match rest.get(..4) {
                Some("[ ] ") => (Some("○ ".into()), &rest[4..]),
                Some("[x] " | "[X] ") => (Some("● ".into()), &rest[4..]),
                _ => (Some("• ".into()), rest),
            };
        }
    }
    let digits = body.bytes().take_while(u8::is_ascii_digit).count();
    if (1..=3).contains(&digits)
        && let Some(rest) = body[digits..].strip_prefix(". ").or_else(|| body[digits..].strip_prefix(") "))
    {
        return (Some(format!("{}. ", &body[..digits])), rest.trim_start());
    }
    (None, body)
}

/// Bold, italics, code and links within a line.
pub fn inline(text: &str, base: Style) -> Vec<Span<'static>> {
    if !text
        .bytes()
        .any(|b| matches!(b, b'`' | b'*' | b'_' | b'[' | b'\\'))
    {
        return if text.is_empty() {
            Vec::new()
        } else {
            vec![Span::styled(text.to_string(), base)]
        };
    }
    let mut out = Vec::new();
    let mut plain = String::new();
    let mut rest = text;
    let flush = |plain: &mut String, out: &mut Vec<Span<'static>>| {
        if !plain.is_empty() {
            out.push(Span::styled(std::mem::take(plain), base));
        }
    };
    while !rest.is_empty() {
        // Bulk-copy plain text up to the next inline markup character.
        let next_special = rest
            .bytes()
            .position(|b| matches!(b, b'`' | b'*' | b'_' | b'[' | b'\\'))
            .unwrap_or(rest.len());
        if next_special > 0 {
            plain.push_str(&rest[..next_special]);
            rest = &rest[next_special..];
            if rest.is_empty() {
                break;
            }
        }
        let b = rest.as_bytes()[0];
        let word_before = plain.chars().last().is_some_and(char::is_alphanumeric);
        if b == b'`' {
            let ticks = rest.bytes().take_while(|b| *b == b'`').count();
            let fence = &rest[..ticks];
            if let Some(end) = rest[ticks..].find(fence) {
                flush(&mut plain, &mut out);
                let code = rest[ticks..ticks + end].trim_matches(' ');
                out.push(Span::styled(code.to_string(), base.fg(theme::CODE)));
                rest = &rest[ticks + end + ticks..];
                continue;
            }
        }
        if b == b'*' || b == b'_' {
            let marks: [&str; 2] = if b == b'*' { ["**", "*"] } else { ["__", "_"] };
            let marked = marks.into_iter().find_map(|mark| {
                let inner = rest.strip_prefix(mark)?;
                // `snake_case` and `2 * 3` are not emphasis.
                if inner.starts_with([' ', '*', '_']) || (b == b'_' && word_before) {
                    return None;
                }
                let end = inner
                    .find(mark)
                    .filter(|e| *e > 0 && !inner[..*e].ends_with(' '))?;
                let after = inner[end + mark.len()..].chars().next();
                if b == b'_' && after.is_some_and(char::is_alphanumeric) {
                    return None;
                }
                let style = if mark.len() == 2 {
                    base.fg(theme::BRIGHT).add_modifier(Modifier::BOLD)
                } else {
                    base.add_modifier(Modifier::ITALIC)
                };
                Some((inline(&inner[..end], style), &inner[end + mark.len()..]))
            });
            if let Some((spans, after)) = marked {
                flush(&mut plain, &mut out);
                out.extend(spans);
                rest = after;
                continue;
            }
        }
        if b == b'['
            && let Some((label, after)) = rest[1..].split_once("](")
            && let Some((url, after)) = after.split_once(')')
            && !label.contains('[')
        {
            flush(&mut plain, &mut out);
            out.push(Span::styled(label.replace('`', ""), base.fg(theme::LINK)));
            // Only addresses are worth the room. A path is already named by its label.
            if url.starts_with("http") && url != label {
                out.push(Span::styled(format!(" ({url})"), base.fg(theme::DIM)));
            }
            rest = after;
            continue;
        }
        if b == b'\\' && rest[1..].starts_with(|c: char| c.is_ascii_punctuation()) {
            rest = &rest[1..];
        }
        let c = rest.chars().next().unwrap_or_default();
        plain.push(c);
        rest = &rest[c.len_utf8()..];
    }
    flush(&mut plain, &mut out);
    out
}

fn is_table_rule(line: &str) -> bool {
    let line = line.trim();
    line.starts_with('|') && line.contains("--") && line.chars().all(|c| "|-: ".contains(c))
}

fn table_row(line: &str) -> Vec<String> {
    line.trim().trim_matches('|').split('|').map(|c| c.trim().to_string()).collect()
}

fn table(rows: &[Vec<String>], max: usize, base: Style) -> Vec<Line<'static>> {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let cells: Vec<Vec<Vec<Span<'static>>>> = rows
        .iter()
        .enumerate()
        .map(|(i, row)| {
            let style = if i == 0 { theme::bold(theme::BRIGHT) } else { base };
            (0..columns).map(|c| inline(row.get(c).map_or("", String::as_str), style)).collect()
        })
        .collect();
    let mut widths: Vec<usize> = (0..columns)
        .map(|c| {
            let longest = cells.iter().map(|row| row[c].iter().map(|s| width(&s.content)).sum::<usize>());
            longest.max().unwrap_or(0).max(3)
        })
        .collect();
    let room = max.saturating_sub(columns.saturating_sub(1) * 3).max(columns * 6);
    while widths.iter().sum::<usize>() > room {
        let Some(widest) = widths.iter_mut().max() else { break };
        *widest -= 1;
    }

    let gap = || Span::styled(" │ ", theme::fg(theme::EDGE));
    let mut out = Vec::new();
    for (i, row) in cells.into_iter().enumerate() {
        let wrapped: Vec<Vec<Line<'static>>> =
            row.into_iter().zip(&widths).map(|(cell, w)| wrap(cell, *w, Vec::new())).collect();
        for y in 0..wrapped.iter().map(Vec::len).max().unwrap_or(0) {
            let mut spans = Vec::new();
            for (c, w) in widths.iter().enumerate() {
                if c > 0 {
                    spans.push(gap());
                }
                let line = wrapped[c].get(y).cloned().unwrap_or_default();
                let pad = w.saturating_sub(line_width(&line));
                spans.extend(line.spans);
                if c + 1 < columns {
                    spans.push(Span::raw(" ".repeat(pad)));
                }
            }
            out.push(Line::from(spans));
        }
        if i == 0 {
            let rule: Vec<String> = widths.iter().map(|w| "─".repeat(*w)).collect();
            out.push(Line::styled(rule.join("─┼─"), theme::fg(theme::EDGE)));
        }
    }
    out
}

/// Code on a slightly raised ground, wrapped rather than cut off.
fn code_block(code: &[String], language: &str, max: usize) -> Vec<Line<'static>> {
    let ground = Style::new().bg(theme::RAISED);
    let inner = max.saturating_sub(4).max(8);
    let mut out = Vec::new();
    for line in code {
        for piece in wrap(paint(line, language), inner, Vec::new()) {
            let pad = inner.saturating_sub(line_width(&piece));
            let mut spans = vec![Span::raw("  ")];
            spans.extend(piece.spans);
            spans.push(Span::raw(" ".repeat(pad + 2)));
            out.push(Line::from(spans).style(ground));
        }
    }
    out
}

const KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "case", "catch", "class", "const", "continue", "def", "do", "elif",
    "else", "enum", "export", "extends", "false", "finally", "fn", "for", "from", "func", "function", "if",
    "impl", "import", "in", "interface", "let", "loop", "match", "mod", "move", "mut", "new", "nil", "none",
    "null", "pub", "raise", "return", "self", "static", "struct", "super", "switch", "this", "throw", "trait",
    "true", "try", "type", "undefined", "use", "var", "where", "while", "with", "yield",
];

/// Enough colour to see the shape of the code, without knowing every language.
pub fn paint(line: &str, language: &str) -> Vec<Span<'static>> {
    let line = plain_cow(line);
    if language == "diff" || language == "patch" {
        let color = match line.chars().next() {
            Some('+') => theme::GOOD,
            Some('-') => theme::BAD,
            Some('@') => theme::LINK,
            _ => theme::SOFT,
        };
        return vec![Span::styled(line.into_owned(), theme::fg(color))];
    }
    if matches!(language, "text" | "txt" | "console" | "output" | "log") {
        return vec![Span::styled(line.into_owned(), theme::fg(theme::TEXT))];
    }
    let hash_comments = !matches!(language, "rust" | "rs" | "js" | "ts" | "tsx" | "jsx" | "c" | "cpp" | "css" | "go" | "java");
    let mut out: Vec<Span<'static>> = Vec::new();
    let mut rest = line.as_ref();
    let mut take = |rest: &mut &str, bytes: usize, color| {
        push_str(&mut out, &rest[..bytes], theme::fg(color));
        *rest = &rest[bytes..];
    };
    let mut at_start = true;
    while let Some(c) = rest.chars().next() {
        if rest.starts_with("//") || (c == '#' && hash_comments && at_start) {
            let all = rest.len();
            take(&mut rest, all, theme::DIM);
        } else if matches!(c, '"' | '`') || (c == '\'' && rest[1..].contains('\'')) {
            let mut escaped = false;
            let end = rest[1..].char_indices().find(|(_, d)| {
                let hit = *d == c && !escaped;
                escaped = *d == '\\' && !escaped;
                hit
            });
            let bytes = end.map_or(rest.len(), |(i, _)| i + 2);
            take(&mut rest, bytes, theme::GOOD);
        } else if c.is_alphabetic() || c == '_' {
            let bytes = rest.find(|c: char| !c.is_alphanumeric() && c != '_').unwrap_or(rest.len());
            let word = &rest[..bytes];
            let color = if KEYWORDS.binary_search(&word).is_ok()
                || (word.chars().all(|c| c.is_ascii_uppercase()) && language == "sql")
            {
                ratatui::style::Color::Rgb(0xbb, 0x9a, 0xf7)
            } else if c.is_uppercase() {
                ratatui::style::Color::Rgb(0x73, 0xda, 0xca)
            } else if rest[bytes..].starts_with('(') {
                theme::LINK
            } else {
                theme::TEXT
            };
            take(&mut rest, bytes, color);
        } else if c.is_ascii_digit() {
            let bytes = rest.find(|c: char| !c.is_ascii_alphanumeric() && c != '.' && c != '_').unwrap_or(rest.len());
            take(&mut rest, bytes, theme::WARN);
        } else {
            take(&mut rest, c.len_utf8(), if c.is_whitespace() { theme::TEXT } else { theme::SOFT });
            at_start = at_start && c.is_whitespace() || c.is_whitespace();
            continue;
        }
        at_start = false;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(lines: &[Line]) -> Vec<String> {
        let text = |l: &Line| l.spans.iter().map(|s| s.content.as_ref()).collect::<String>();
        lines.iter().map(|l| text(l).trim_end().to_string()).collect()
    }

    fn md(source: &str, max: usize) -> Vec<String> {
        shown(&markdown(source, max, Style::new()))
    }

    #[test]
    fn control_characters_beyond_ascii_are_removed_too() {
        assert_eq!(plain("a\u{9b}31mb\u{9d}c"), "a31mbc");
        assert_eq!(plain("Grüße, 漢\nok"), "Grüße, 漢\nok");
    }

    #[test]
    fn a_wide_gap_never_glues_two_words_together() {
        for text in ["legatus muster         # which agent CLIs", "größe muster         # which agent CLIs"] {
            for wide in 8..60 {
                let lines = wrap(vec![Span::raw(text)], wide, Vec::new());
                let all: Vec<String> = lines.iter().map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect()).collect();
                assert!(!all.iter().any(|l| l.contains("muster#")), "{wide}: {all:?}");
                assert!(all.iter().all(|l| width(l) <= wide), "{wide}: {all:?}");
            }
        }
    }

    #[test]
    fn long_text_breaks_between_words() {
        assert_eq!(md("one two three four", 9), ["one two", "three", "four"]);
        assert_eq!(md("- one two three", 9), ["• one two", "  three"]);
        assert_eq!(md("abcdefghijkl", 5), ["abcde", "fghij", "kl"]);
        // Wide characters take two columns.
        assert!(markdown("漢字漢字漢字", 6, Style::new()).iter().all(|l| line_width(l) <= 6));
    }

    #[test]
    fn nothing_is_ever_wider_than_asked() {
        let text = "# A heading that is long\n\nSome **bold words** and `code` with a [link](https://example.com/a/long/path).\n\n| Name | What it does |\n| --- | --- |\n| `alpha` | does a great many things |\n\n```rust\nlet answer = \"a string that is rather long\";\n```\n> a quote that goes on\n1. first\n2. second item";
        for max in 12..70 {
            for line in markdown(text, max, Style::new()) {
                assert!(line_width(&line) <= max.max(16), "{max}: {:?}", shown(&[line]));
            }
        }
    }

    #[test]
    fn marks_are_read_and_names_are_left_alone() {
        assert_eq!(md("**bold** and *soft* and `code`", 60), ["bold and soft and code"]);
        assert_eq!(md("snake_case_name and 2 * 3 * 4", 60), ["snake_case_name and 2 * 3 * 4"]);
        assert_eq!(md("[the file](src/main.rs)", 60), ["the file"]);
        assert_eq!(md("an unclosed `tick and **star", 60), ["an unclosed `tick and **star"]);
    }

    #[test]
    fn escape_codes_never_reach_the_screen() {
        assert_eq!(plain("\x1b[31mred\x1b[0m\x07 \x1b]0;title\x07x\ty"), "red x    y");
    }

    #[test]
    fn notes_to_legatus_are_not_shown() {
        let text = "Done.\n\n[[BLACKBOARD key=\"a\"]]value[[/BLACKBOARD]]\n[[MESSAGE to=\"*\" topic=\"x\"]]hello[[/MESSAGE]]";
        assert_eq!(without_directives(text), "Done.");
        assert_eq!(without_directives("Half [[ENLIST handle=\"x\""), "Half");
    }

    #[test]
    fn short_text_is_cut_with_a_mark() {
        assert_eq!(fit("hello world", 8), "hello w…");
        assert_eq!(fit("hello", 8), "hello");
        assert_eq!(fit("漢字漢字", 5), "漢字…");
    }

    #[test]
    fn multibyte_lines_and_osc_st_and_indented_long_words_are_safe() {
        assert_eq!(md("It’s fixed", 40), ["It’s fixed"]);
        assert_eq!(md("🚀 Deployed", 40), ["🚀 Deployed"]);
        assert_eq!(md("éé", 40), ["éé"]);
        assert_eq!(md("---", 10), ["──────────"]);
        assert_eq!(plain("\x1b]0;title\x1b\\ok\x1b(B!"), "ok!");
        let wrapped = md("  abcdefghijkl", 8);
        assert!(!wrapped[0].trim().is_empty(), "no blank first line: {wrapped:?}");
    }

    #[test]
    fn markdown_glimpse_matches_full_markdown_prefix_and_hidden_count() {
        let doc = "# Heading One\n\nParagraph with **bold** and `inline` words that will wrap nicely across columns.\n\n- bullet alpha item that is fairly long\n- [x] checked task item\n\n> quoted remark with *italics* inside\n\n```rust\nlet x = 42;\nlet y = x + 1;\n```\n\n| ColA | ColB |\n| --- | --- |\n| one | two |\n| three | four |\n\nFinal plain paragraph.";
        for max in [24, 60, 100] {
            let full = markdown(doc, max, Style::new());
            for limit in [0, 1, 5, 10, 50] {
                let (glimpse, hidden) = markdown_glimpse(doc, max, Style::new(), limit);
                let expected_shown = full.len().min(limit);
                assert_eq!(
                    shown(&glimpse),
                    shown(&full[..expected_shown]),
                    "prefix mismatch for max={max}, limit={limit}"
                );
                assert_eq!(
                    hidden,
                    full.len().saturating_sub(limit),
                    "hidden count mismatch for max={max}, limit={limit}"
                );
            }
        }
    }
}
