//! Sheets that lie on top of everything else until you put them away.

use super::{clear, frame, ground, put, put_right, span, strong};
use crate::tui::app::{App, Sheet};
use crate::tui::text::{fit, plain, width, wrap};
use crate::tui::theme::{self, mix};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

const KEYS: [(&str, &str); 15] = [
    ("Enter", "Send the order, or open what is chosen"),
    ("Alt+Enter", "Start a new line"),
    ("Esc", "Go back"),
    ("↑ ↓", "Choose a campaign, an agent or a step"),
    ("PgUp PgDn", "Scroll. The wheel works too"),
    ("Shift+Tab", "Change the formation"),
    ("Tab", "Cohorts, the map, or the next agent"),
    ("Ctrl+o", "Take over an agent in its own CLI"),
    ("Ctrl+g", "The map"),
    ("Ctrl+t", "Choose cohorts"),
    ("Ctrl+y", "Copy the report"),
    ("Ctrl+p Ctrl+n", "Earlier orders"),
    ("Ctrl+c", "Clear. Twice: recall, or quit"),
    ("/", "Commands"),
    ("@", "Name an agent, in open order"),
];

const WORDS: [(&str, &str); 9] = [
    ("Order", "What you want done"),
    ("Campaign", "Everything that came of an order"),
    ("Cohort", "An agent CLI on this machine"),
    ("Formation", "How agents work together"),
    ("Dispatch", "What an agent reports back"),
    ("Legatus", "Plans the work, writes the report"),
    ("Tribune", "Checks each piece of work"),
    ("March", "Carries out a plan from a file"),
    ("Recall", "Stops what is running"),
];

pub fn draw(app: &mut App, area: Rect, buf: &mut Buffer) {
    for cell in &mut buf.content {
        cell.fg = mix(theme::GROUND, cell.fg, 0.4);
        cell.bg = mix(theme::GROUND, cell.bg, 0.4);
    }
    match app.sheet.clone() {
        Some(Sheet::Keys) => keys(area, buf),
        Some(Sheet::Cohorts(at)) => cohorts(app, at, area, buf),
        Some(Sheet::Leave) => leave(app, area, buf),
        Some(Sheet::Notes(notes)) => read(&notes, area, buf),
        None => {}
    }
}

/// A card in the middle of the screen. Returns the room inside.
fn card(buf: &mut Buffer, area: Rect, wide: u16, high: u16, title: &str, hints: &[(&'static str, &str)]) -> Rect {
    let (wide, high) = ((wide + 4).min(area.width - 2), (high + 4).min(area.height));
    let card = Rect::new(area.x + (area.width - wide) / 2, area.y + (area.height - high) / 2, wide, high);
    clear(buf, card, theme::RAISED);
    frame(buf, card, theme::EDGE_ACTIVE);
    put(buf, card.x + 2, card.y, wide - 4, vec![strong(format!(" {title} "), theme::BRIGHT)]);
    let mut spans = vec![span(" ", theme::DIM)];
    for (i, (key, what)) in hints.iter().enumerate() {
        if i > 0 {
            spans.push(span("  ", theme::DIM));
        }
        spans.extend([strong(*key, theme::SOFT), span(format!(":{what}"), theme::DIM)]);
    }
    spans.push(span(" ", theme::DIM));
    put_right(buf, card.right() - 2, card.bottom() - 1, spans);
    for y in [card.y, card.bottom() - 1] {
        ground(buf, Rect::new(card.x, y, wide, 1), theme::RAISED);
    }
    Rect::new(card.x + 2, card.y + 2, wide - 4, high.saturating_sub(4))
}

fn keys(area: Rect, buf: &mut Buffer) {
    let column = |list: &[(&str, &str)]| {
        let name = list.iter().map(|(k, _)| width(k)).max().unwrap_or(0) as u16 + 2;
        (name, name + list.iter().map(|(_, w)| width(w)).max().unwrap_or(0) as u16)
    };
    let (key, left) = column(&KEYS);
    let (word, right) = column(&WORDS);
    let beside = area.width >= left + right + 12;
    let below = !beside && area.height as usize >= KEYS.len() + WORDS.len() + 6;
    let high = KEYS.len() + if below { WORDS.len() + 1 } else { 0 };
    let wide = if beside { left + right + 5 } else { left };
    let inner = card(buf, area, wide, high as u16, "Keys and words", &[("Esc", "close")]);
    let mut list = |x: u16, y: u16, name: u16, list: &[(&str, &str)]| {
        for (i, (key, what)) in list.iter().enumerate() {
            let y = y + i as u16;
            if y >= inner.bottom() {
                break;
            }
            put(buf, x, y, name, vec![strong(*key, theme::TEXT)]);
            put(buf, x + name, y, inner.right().saturating_sub(x + name), vec![span(*what, theme::SOFT)]);
        }
    };
    list(inner.x, inner.y, key, &KEYS);
    if beside {
        list(inner.x + left + 5, inner.y, word, &WORDS);
    } else if below {
        list(inner.x, inner.y + KEYS.len() as u16 + 1, word.max(key), &WORDS);
    }
}

fn cohorts(app: &App, at: usize, area: Rect, buf: &mut Buffer) {
    let all = &app.army.cohorts;
    let hints = [("Space", "choose"), ("a", "all"), ("Enter", "done")];
    let inner = card(buf, area, 62, all.len() as u16 + 2, "Cohorts", &hints);
    put(buf, inner.x, inner.y, inner.width, vec![span("Who takes part in the next orders.", theme::SOFT)]);
    let chosen = app.army.chosen(&app.standing.cohorts);
    let names = all.iter().map(|c| width(&c.name)).max().unwrap_or(0).min(24) as u16;
    for (i, cohort) in all.iter().enumerate() {
        let line = Rect::new(inner.x - 1, inner.y + 2 + i as u16, inner.width + 2, 1);
        if line.y >= inner.bottom() {
            break;
        }
        if i == at {
            ground(buf, line, theme::HOVER);
        }
        let place = chosen.iter().position(|c| c.id == cohort.id);
        let color = theme::cohort(Some(cohort));
        let (sign, name) = match (place, cohort.ready) {
            (Some(_), _) => (span("● ", color), theme::BRIGHT),
            (None, true) => (span("○ ", mix(theme::RAISED, color, 0.6)), theme::SOFT),
            (None, false) => (span("· ", theme::FAINT), theme::FAINT),
        };
        put(buf, inner.x, line.y, names + 2, vec![sign, span(cohort.name.clone(), name)]);
        let version = match cohort.ready {
            _ if cohort.is_simulated() => "simulated".to_string(),
            true => app.versions.get(&cohort.id).cloned().unwrap_or_default(),
            false => cohort.missing().into(),
        };
        put(buf, inner.x + names + 5, line.y, 14, vec![span(fit(&version, 14), theme::DIM)]);
        // The first one leads, which matters more than its place in a list suggests.
        let part = if place == Some(0) { "plans and reports" } else { "" };
        let x = inner.x + names + 5 + 15;
        let room = inner.right().saturating_sub(x);
        put(buf, x, line.y, room, vec![span(fit(part, room as usize), theme::SOFT)]);
    }
}

fn leave(app: &App, area: Rect, buf: &mut Buffer) {
    let engine = &app.feed.engine;
    let working = engine.boards.working_agents()
        + app.camp.iter().filter(|c| !c.is_board).map(|c| c.working).sum::<usize>();
    let text = match working {
        0 => "An order is still being carried out.".to_string(),
        1 => "One agent is still at work.".to_string(),
        n => format!("{n} agents are still at work."),
    };
    let inner = card(buf, area, 50, 2, "Quit?", &[("Enter", "quit"), ("Esc", "stay")]);
    put(buf, inner.x, inner.y, inner.width, vec![strong(text, theme::BRIGHT)]);
    let what = "Quitting stops them. What is done so far is kept.";
    put(buf, inner.x, inner.y + 1, inner.width, vec![span(what, theme::SOFT)]);
}

fn read(notes: &[(String, String, String)], area: Rect, buf: &mut Buffer) {
    let wide = 84.min(area.width.saturating_sub(6));
    let mut lines = Vec::new();
    for (key, author, value) in notes {
        let from = span(format!("  {}", author.replace('_', " ")), theme::DIM);
        lines.push(ratatui::text::Line::from(vec![strong(key.replace('_', " "), theme::BRIGHT), from]));
        let text = plain(value).split_whitespace().collect::<Vec<_>>().join(" ");
        let mut body = wrap(vec![span(text, theme::SOFT)], wide as usize, Vec::new());
        if body.len() > 4 {
            body.truncate(4);
            body.push(span("…", theme::DIM).into());
        }
        lines.extend(body);
        lines.push(Default::default());
    }
    lines.pop();
    let high = (lines.len() as u16).min(area.height.saturating_sub(6));
    let inner = card(buf, area, wide, high, "Notes", &[("Esc", "close")]);
    for (i, line) in lines.into_iter().take(inner.height as usize).enumerate() {
        put(buf, inner.x, inner.y + i as u16, inner.width, line.spans);
    }
}
