//! The order box at the bottom, with the facts that decide what an order will do set
//! into its border, and the keys that are useful right now below it.

use super::{clear, frame, ground, put, put_right, span, spans_width, strong};
use crate::army::Formation;
use crate::tui::app::{App, COMMANDS, Hit, View};
use crate::tui::model::Phase;
use crate::tui::motion::{amount, shimmer};
use crate::tui::text::{first_line, fit, width};
use crate::tui::theme;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::text::Span;

/// The box grows with the text, up to a third of the screen.
pub fn height(app: &mut App, area: Rect) -> u16 {
    app.order_width = (area.width as usize).saturating_sub(6).max(8);
    let most = (area.height / 3).clamp(1, 8) as usize;
    app.editor.rows(app.order_width).len().clamp(1, most) as u16 + 2
}

/// Orders that go out when the one in hand is done.
pub fn queued(app: &App) -> Vec<String> {
    let campaign = app.campaign.as_ref().filter(|_| app.view != View::Camp);
    let waiting = campaign.and_then(|c| app.queue.get(&c.id));
    waiting.into_iter().flatten().map(|(order, _)| first_line(order).to_string()).collect()
}

pub fn draw_queued(app: &App, area: Rect, buf: &mut Buffer) {
    let all = queued(app);
    for (i, order) in all.iter().take(area.height as usize).enumerate() {
        let more = all.len() - area.height as usize;
        let tail = if i as u16 + 1 == area.height && more > 0 { format!("  and {more} more") } else { String::new() };
        let text = fit(order, (area.width as usize).saturating_sub(12 + tail.len()));
        let spans = vec![span("next  ", theme::FAINT), span(text, theme::SOFT), span(tail, theme::DIM)];
        put(buf, area.x + 2, area.y + i as u16, area.width - 4, spans);
    }
}

/// Draw the box, and return where the cursor belongs.
pub fn draw(app: &mut App, area: Rect, buf: &mut Buffer) -> (u16, u16) {
    let edge = if app.sheet.is_some() { theme::EDGE } else { theme::EDGE_ACTIVE };
    frame(buf, area, edge);
    let command = app.editor.text().starts_with('/');
    let prompt = if command { theme::LINK } else { theme::BRIGHT };
    put(buf, area.x + 2, area.y + 1, 1, vec![strong("❯", prompt)]);

    let rows = app.editor.rows(app.order_width);
    let (row, column) = app.editor.place(&rows);
    let high = area.height.saturating_sub(2).max(1) as usize;
    let first = (row + 1).saturating_sub(high);
    let x = area.x + 4;
    let receivers = app.receivers().filter(|_| !command);
    if app.editor.is_empty() {
        let spans = if app.is_sending() {
            shimmer("The order is on its way", app.clock(), theme::DIM, theme::BRIGHT)
        } else {
            vec![span(fit(placeholder(app), app.order_width), theme::DIM)]
        };
        put(buf, x, area.y + 1, app.order_width as u16, spans);
    }
    for (i, range) in rows.iter().enumerate().skip(first).take(high) {
        let text = &app.editor.text()[range.clone()];
        let spans = words(app, text, command && i == 0, receivers.is_some());
        let end = put(buf, x, area.y + 1 + (i - first) as u16, app.order_width as u16, spans);
        // A command that needs something says what.
        if let Some(name) = text.strip_prefix('/').and_then(|t| t.strip_suffix(' ')).filter(|_| rows.len() == 1)
            && let Some(known) = COMMANDS.iter().find(|c| c.name == name)
        {
            put(buf, end, area.y + 1, area.right().saturating_sub(end + 2), vec![span(known.argument, theme::FAINT)]);
        }
    }

    labels(app, area, buf, receivers);
    let cursor_x = (x + column as u16).min(area.right().saturating_sub(2));
    let cursor_y = (area.y + 1 + (row - first) as u16).min(area.bottom().saturating_sub(1));
    (cursor_x, cursor_y)
}

fn placeholder(app: &App) -> &'static str {
    let Some(campaign) = app.campaign.as_ref().filter(|_| app.view != View::Camp) else {
        return "Give the legion an order";
    };
    match campaign.phase {
        Phase::Halted | Phase::Dismissed => "Nobody is listening. /advance calls everyone back",
        _ if campaign.is_board && app.view == View::Agent => "Give this agent an order",
        _ if campaign.is_board => "Give an order. Name an agent with @",
        _ if campaign.phase.is_open() => "Write the next order. It goes out when this one is done",
        _ => "Give the next order",
    }
}

/// The text of a row, with commands and the names of agents picked out.
fn words(app: &App, text: &str, command: bool, names: bool) -> Vec<Span<'static>> {
    let known = |name: &str| -> Option<Color> {
        if name == "all" {
            return Some(theme::BRIGHT);
        }
        let agent = app.campaign.as_ref().filter(|_| app.view != View::Camp);
        match agent {
            Some(c) => c.agents.iter().find(|a| a.key == name).map(|a| super::cohort_color(&app.army, a)),
            None => app.army.cohorts.iter().find(|c| c.id == name).map(|c| theme::cohort(Some(c))),
        }
    };
    text.split_inclusive(' ')
        .enumerate()
        .map(|(i, word)| {
            if command && i == 0 {
                return strong(word, theme::LINK);
            }
            let name = word.trim_end().trim_end_matches([',', '.', ':', ';', '!', '?']);
            match name.strip_prefix('@').filter(|_| names).and_then(|n| known(&n.to_lowercase())) {
                Some(color) => strong(word, color),
                None => span(word, theme::TEXT),
            }
        })
        .collect()
}

/// Set a label into the border, with a little air around it.
fn label(buf: &mut Buffer, area: Rect, y: u16, right: bool, mut spans: Vec<Span<'static>>) -> Rect {
    spans.insert(0, Span::raw(" "));
    spans.push(Span::raw(" "));
    let wide = spans_width(&spans) as u16;
    let x = if right { area.right().saturating_sub(wide + 2) } else { area.x + 2 };
    put(buf, x, y, wide, spans);
    Rect::new(x, y, wide, 1)
}

fn labels(app: &mut App, area: Rect, buf: &mut Buffer, receivers: Option<Vec<String>>) {
    let wide = area.width as usize;
    let dot = || span(" · ", theme::FAINT);
    let campaign = app.campaign.as_ref().filter(|_| app.view != View::Camp);
    let board = campaign.is_some_and(|c| c.is_board);
    let bottom = area.bottom() - 1;

    // Top left: who is going to read this.
    let mut taken = 0;
    if let Some(receivers) = receivers.filter(|r| !r.is_empty()) {
        let color = |name: &str| match campaign {
            Some(c) => c.agents.iter().find(|a| a.key == name).map(|a| super::cohort_color(&app.army, a)),
            None => app.army.cohorts.iter().find(|c| c.id == name).map(|c| theme::cohort(Some(c))),
        };
        let mut spans = vec![span("to ", theme::DIM)];
        for (i, name) in receivers.iter().enumerate() {
            if i > 0 {
                spans.push(span(", ", theme::DIM));
            }
            spans.push(span(name.clone(), color(name).unwrap_or(theme::TEXT)));
        }
        if spans_width(&spans) + 8 < wide / 2 {
            taken = label(buf, area, area.y, false, spans).width as usize;
        }
    }

    // Top right: where it happens.
    let room = wide.saturating_sub(taken + 10);
    let place = app.place();
    let branch = app.branch.as_deref().filter(|_| place == app.folder.display().to_string());
    let branch = branch.filter(|b| width(b) + 12 < room).map(String::from);
    let folder = short_path(&place, room.saturating_sub(branch.as_ref().map_or(0, |b| width(b) + 3)));
    let mut spans = vec![span(folder, theme::SOFT)];
    if let Some(branch) = branch {
        spans.extend([dot(), span(branch, theme::DIM)]);
    }
    label(buf, area, area.y, true, spans);

    // Bottom left: how agents will work together.
    let formation = if board {
        Formation::Open
    } else if campaign.is_some() && app.standing.formation == Formation::Open {
        Formation::Legion
    } else {
        app.standing.formation
    };
    let spot = label(buf, area, bottom, false, vec![span(formation.name(), theme::TEXT)]);
    let room = wide.saturating_sub(spot.width as usize + 8);
    app.places.rows.push((spot, Hit::Formation));

    // Bottom right: who takes part, and on what terms.
    if board {
        return;
    }
    let mut terms = Vec::new();
    if formation != Formation::Open && app.standing.tribune {
        terms.extend([dot(), span("tribune", theme::LINK)]);
    }
    if app.standing.worktrees {
        terms.extend([dot(), span("worktrees", theme::SOFT)]);
    }
    let chosen = app.army.chosen(&app.standing.cohorts);
    let named = |short: bool| {
        let mut spans = Vec::new();
        for (i, cohort) in chosen.iter().enumerate() {
            if i > 0 {
                spans.push(span(", ", theme::FAINT));
            }
            let name = if short { cohort.id.clone() } else { cohort.name.clone() };
            spans.push(span(name, theme::mix(theme::DIM, theme::cohort(Some(cohort)), 0.75)));
        }
        spans
    };
    let terms_width = spans_width(&terms);
    let fits = |s: &[Span]| !s.is_empty() && spans_width(s) + terms_width <= room;
    let mut spans = {
        let full = named(false);
        if fits(&full) {
            full
        } else {
            let short = named(true);
            if fits(&short) {
                short
            } else {
                let count = match chosen.len() {
                    0 => vec![span("no agent CLI found", theme::BAD)],
                    1 => short,
                    n => vec![span(format!("{n} cohorts"), theme::SOFT)],
                };
                if fits(&count) { count } else { Vec::new() }
            }
        }
    };
    if spans.is_empty() {
        return;
    }
    spans.extend(terms);
    let spot = label(buf, area, bottom, true, spans);
    app.places.rows.push((spot, Hit::Cohorts));
}

/// A path with `~` for the home folder, cut at the front if it is long.
pub fn short_path(path: &str, max: usize) -> String {
    static HOME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let home = HOME.get_or_init(|| std::env::var("HOME").unwrap_or_default());
    let path = match path.strip_prefix(home.as_str()) {
        Some(rest) if !home.is_empty() && (rest.is_empty() || rest.starts_with('/')) => format!("~{rest}"),
        _ => path.to_string(),
    };
    if width(&path) <= max {
        return path;
    }
    let mut parts: Vec<&str> = path.split('/').collect();
    while parts.len() > 1 {
        parts.remove(0);
        let short = format!("…/{}", parts.join("/"));
        if width(&short) <= max {
            return short;
        }
    }
    fit(parts.last().copied().unwrap_or(""), max)
}

/// The keys that do something useful at this moment, and the tokens used so far.
pub fn draw_bar(app: &App, area: Rect, buf: &mut Buffer) {
    let mut right = area.right() - 1;
    if let Some(usage) = app.usage() {
        let tokens = usage.input_tokens + usage.output_tokens;
        if tokens > 0 {
            right = put_right(buf, right, area.y, vec![span(format!("{} tokens", amount(tokens)), theme::DIM)]);
        }
    }

    let mut x = area.x + 1;
    let mut keys = keys(app);
    // When there is no room for all, the way back and the way to all the others stay.
    let wide = |keys: &[(&str, String)]| keys.iter().map(|(k, w)| width(k) + width(w) + 6).sum::<usize>();
    while x as usize + wide(&keys) > right as usize + 3 {
        let spare = keys.iter().rposition(|(key, _)| !matches!(*key, "Ctrl+x" | "Esc"));
        let Some(at) = spare.or(keys.len().checked_sub(1)) else { break };
        keys.remove(at);
    }
    for (i, (key, what)) in keys.into_iter().enumerate() {
        if i > 0 {
            x = put(buf, x, area.y, 5, vec![span("  │  ", theme::FAINT)]);
        }
        let room = right - x;
        x = put(buf, x, area.y, room, vec![strong(key, theme::SOFT), span(format!(":{what}"), theme::DIM)]);
    }
}

fn keys(app: &App) -> Vec<(&'static str, String)> {
    let some = |list: &[(&'static str, &str)]| list.iter().map(|(k, w)| (*k, w.to_string())).collect();
    if app.sheet.is_some() {
        return Vec::new();
    }
    if app.menu().is_some() {
        return some(&[("↑↓", "choose"), ("Enter", "use"), ("Tab", "fill in"), ("Esc", "close")]);
    }
    let writing = !app.editor.is_empty();
    match app.view {
        View::Camp if writing => some(&[
            ("Enter", "send"),
            ("Shift+Tab", "formation"),
            ("Tab", "cohorts"),
            ("Alt+Enter", "new line"),
            ("Ctrl+x", "keys"),
        ]),
        View::Camp => {
            let mut keys: Vec<(&'static str, String)> = Vec::new();
            if app.picked.is_some() {
                keys.push(("Enter", if app.camp.is_empty() { "use".into() } else { "open".into() }));
            }
            let list = if app.camp.is_empty() { "ideas" } else { "campaigns" };
            keys.push(("↑↓", list.into()));
            keys.extend(some(&[("Shift+Tab", "formation"), ("Tab", "cohorts"), ("/", "commands"), ("Ctrl+x", "keys")]));
            keys
        }
        View::Campaign | View::Agent if writing => {
            let open = app.campaign.as_ref().is_some_and(|c| !c.is_board && c.phase.is_open());
            let send = if open { "send after this" } else { "send" };
            some(&[("Enter", send), ("Alt+Enter", "new line"), ("Ctrl+c", "clear"), ("Ctrl+x", "keys")])
        }
        View::Campaign => {
            let name = app.chosen_agent().map_or("agent".into(), |a| fit(&a.name, 16));
            let mut keys = vec![("Enter", format!("open {name}")), ("↑↓", "agents".to_string())];
            if !app.is_at_end() {
                keys.insert(0, ("End", "newest".into()));
            }
            keys.push(("Tab", if app.map { "log".into() } else { "map".into() }));
            keys.extend(some(&[("Ctrl+o", "take over"), ("Esc", "back"), ("Ctrl+x", "keys")]));
            keys
        }
        View::Agent => {
            let mut keys: Vec<(&'static str, String)> = Vec::new();
            if !app.is_at_end() {
                keys.push(("End", "newest".into()));
            }
            if app.step.is_some() {
                keys.push(("Enter", "open or close".into()));
            }
            keys.extend(some(&[
                ("↑↓", "steps"),
                ("Tab", "next agent"),
                ("Ctrl+o", "take over"),
                ("Esc", "back"),
                ("Ctrl+x", "keys"),
            ]));
            keys
        }
    }
}

/// What can be completed, in a list that stands on the order box.
pub fn draw_menu(app: &mut App, order: Rect, buf: &mut Buffer) {
    let Some(menu) = app.menu() else { return };
    let most = usize::from(order.y.saturating_sub(2)).min(10);
    if most < 2 {
        return;
    }
    app.menu_at = app.menu_at.min(menu.items.len() - 1);
    let shown = menu.items.len().min(most);
    let first = (app.menu_at + 1).saturating_sub(shown);
    let names = menu.items.iter().map(|(n, _)| width(n)).max().unwrap_or(0).min(24);
    let area = Rect::new(order.x + 1, order.y - shown as u16, order.width - 2, shown as u16);
    clear(buf, area, theme::RAISED);
    for (row, (name, help)) in menu.items.iter().enumerate().skip(first).take(shown) {
        let y = area.y + (row - first) as u16;
        let here = row == app.menu_at;
        if here {
            ground(buf, Rect::new(area.x, y, area.width, 1), theme::HOVER);
        }
        let shown_name = fit(name, names);
        let pad = " ".repeat(names.saturating_sub(width(&shown_name)));
        let label = format!("{shown_name}{pad}");
        let color = if here { theme::BRIGHT } else { theme::SOFT };
        let end = put(buf, area.x + 3, y, area.width - 4, vec![strong(label, color)]);
        let room = area.right().saturating_sub(end + 4);
        let color = if here { theme::TEXT } else { theme::DIM };
        put(buf, end + 3, y, room, vec![span(fit(help, room as usize), color)]);
    }
    if menu.items.len() > shown {
        let text = format!("{} of {}", app.menu_at + 1, menu.items.len());
        put_right(buf, area.right() - 1, area.bottom() - 1, vec![span(text, theme::FAINT)]);
    }
}
