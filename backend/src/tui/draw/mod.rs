//! Everything on the screen, drawn from the state of the app.

mod agent;
mod camp;
mod campaign;
mod map;
mod order;
mod sheets;

pub use campaign::log_entry;
pub use order::short_path;

use crate::army::Army;
use crate::providers::tool::ToolKind;
use crate::tui::app::{App, Hit, View};
use crate::tui::model::{Agent, Phase, State, Step, Tone, Tool, looks_like_json};
use crate::tui::motion::{self, ease_out, progress, shimmer};
use crate::tui::text::{fit, first_line, inline, plain, width};
use crate::tui::theme::{self, mix};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};

/// Draw the whole screen. Returns where the cursor belongs.
pub fn draw(app: &mut App, area: Rect, buf: &mut Buffer) -> Option<(u16, u16)> {
    buf.set_style(area, Style::new().fg(theme::TEXT).bg(theme::GROUND));
    app.places.rows.clear();
    if area.width < 36 || area.height < 9 {
        put(buf, area.x, area.y, area.width, vec![span("Legatus needs a larger window.", theme::SOFT)]);
        return None;
    }
    // Air at the edges, as far as there is room for it.
    let side = if area.width >= 72 { 2 } else { 1 };
    let (top, gap, foot) = (u16::from(area.height >= 26), u16::from(area.height >= 32), u16::from(area.height >= 30));
    let inner = Rect::new(
        area.x + side,
        area.y + top,
        area.width.saturating_sub(2 * side),
        area.height.saturating_sub(top + foot),
    );

    let bar = inner.bottom().saturating_sub(1);
    let max_order = inner.height.saturating_sub(2 + gap).max(3);
    let high = order::height(app, inner).min(max_order);
    let order_y = bar.saturating_sub(gap).saturating_sub(high).max(inner.y);
    let order = Rect::new(inner.x, order_y, inner.width, bar.saturating_sub(gap).saturating_sub(order_y));
    let max_queued = order.y.saturating_sub(inner.y).saturating_sub(1);
    let queued = (order::queued(app).len().min(3) as u16).min(max_queued);
    // One row stays free above the order box, for a word from Legatus.
    let word = order.y.saturating_sub(queued).saturating_sub(1).max(inner.y);
    let body = Rect::new(inner.x, inner.y, inner.width, word.saturating_sub(inner.y));

    match app.view {
        View::Camp => camp::draw(app, body, buf),
        View::Campaign => campaign::draw(app, body, buf),
        View::Agent => agent::draw(app, body, buf),
    }
    if app.motion {
        fade(buf, body, ease_out(progress(app.shown, app.now, 180)));
    }

    order::draw_queued(app, Rect::new(inner.x, word + 1, inner.width, queued), buf);
    if let Some((tone, text, since)) = &app.notice {
        let base = tone_color(*tone);
        let color = if app.motion {
            mix(theme::GROUND, base, ease_out(progress(*since, app.now, 160)))
        } else {
            base
        };
        let room = inner.width.saturating_sub(4);
        put(buf, inner.x + 2, word, room, vec![span(fit(text, room as usize), color)]);
    }
    let cursor = order::draw(app, order, buf);
    order::draw_bar(app, Rect::new(inner.x, bar, inner.width, 1), buf);
    order::draw_menu(app, order, buf);
    if app.sheet.is_some() {
        sheets::draw(app, area, buf);
        return None;
    }
    Some(cursor)
}

pub(super) fn span(text: impl Into<String>, color: Color) -> Span<'static> {
    Span::styled(text.into(), theme::fg(color))
}

pub(super) fn strong(text: impl Into<String>, color: Color) -> Span<'static> {
    Span::styled(text.into(), theme::bold(color))
}

/// Write one line, and return the column after it.
pub(super) fn put(buf: &mut Buffer, x: u16, y: u16, room: u16, spans: Vec<Span<'static>>) -> u16 {
    if y >= buf.area.bottom() || x >= buf.area.right() {
        return x;
    }
    buf.set_line(x, y, &Line::from(spans), room).0
}

/// Write one line that ends before `right`, and return the column where it starts.
pub(super) fn put_right(buf: &mut Buffer, right: u16, y: u16, spans: Vec<Span<'static>>) -> u16 {
    let wide = spans_width(&spans) as u16;
    let x = right.saturating_sub(wide);
    put(buf, x, y, wide, spans);
    x
}

pub(super) fn spans_width(spans: &[Span]) -> usize {
    spans.iter().map(|s| width(&s.content)).sum()
}

/// Give a stretch of the screen another ground.
pub(super) fn ground(buf: &mut Buffer, area: Rect, color: Color) {
    buf.set_style(area.intersection(buf.area), Style::new().bg(color));
}

pub(super) fn clear(buf: &mut Buffer, area: Rect, color: Color) {
    let area = area.intersection(buf.area);
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            let cell = &mut buf[(x, y)];
            cell.reset();
            cell.set_fg(theme::TEXT).set_bg(color);
        }
    }
}

/// A box with round corners.
pub(super) fn frame(buf: &mut Buffer, area: Rect, color: Color) {
    if area.width < 2 || area.height < 2 {
        return;
    }
    let (right, bottom) = (area.right() - 1, area.bottom() - 1);
    let mut set = |x: u16, y: u16, c: char| {
        if let Some(cell) = buf.cell_mut((x, y)) {
            cell.set_char(c).set_fg(color);
        }
    };
    for x in area.x + 1..right {
        set(x, area.y, '─');
        set(x, bottom, '─');
    }
    for y in area.y + 1..bottom {
        set(area.x, y, '│');
        set(right, y, '│');
    }
    set(area.x, area.y, '╭');
    set(right, area.y, '╮');
    set(area.x, bottom, '╰');
    set(right, bottom, '╯');
}

/// Let what is drawn come up out of the ground.
fn fade(buf: &mut Buffer, area: Rect, t: f32) {
    if t >= 1.0 {
        return;
    }
    let area = area.intersection(buf.area);
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            let cell = &mut buf[(x, y)];
            cell.fg = mix(theme::GROUND, cell.fg, t);
            cell.bg = mix(theme::GROUND, cell.bg, t);
        }
    }
}

pub(super) fn tone_color(tone: Tone) -> Color {
    match tone {
        Tone::Quiet => theme::SOFT,
        Tone::Good => theme::GOOD,
        Tone::Warn => theme::WARN,
        Tone::Bad => theme::BAD,
    }
}

/// The standard, small enough to stand at the start of a line.
pub(super) fn standard() -> Span<'static> {
    span("▛▜", theme::RED)
}

pub(super) fn cohort_color(army: &Army, agent: &Agent) -> Color {
    theme::cohort(agent.provider.as_deref().and_then(|p| army.of(p)))
}

pub(super) fn cohort_name(army: &Army, agent: &Agent) -> String {
    agent.provider.as_deref().map_or(String::new(), |p| army.name_of(p).to_string())
}

/// How an agent is doing, in one character.
pub(super) fn mark(app: &App, agent: &Agent, seed: usize) -> Span<'static> {
    mark_state(app, agent.state, cohort_color(&app.army, agent), seed)
}

pub(super) fn mark_state(app: &App, state: State, color: Color, seed: usize) -> Span<'static> {
    match state {
        State::Working => span(app.tent(seed), color),
        State::Review => span(app.tent(seed), theme::LINK),
        State::Waiting => span("·", theme::DIM),
        State::Ready => span("●", mix(theme::GROUND, color, 0.6)),
        State::Done => span("✓", theme::GOOD),
        State::Failed => span("✗", theme::BAD),
        State::Stopped => span("○", theme::DIM),
    }
}

/// `Editing src/routes.rs`
pub(super) fn deed(tool: &Tool) -> String {
    let kind = ToolKind::of(&tool.name);
    let verb = kind.verb(tool.ok.is_some());
    let what = first_line(&tool.summary);
    match (kind, what.is_empty()) {
        (ToolKind::Other, false) => format!("{verb} {}: {what}", tool.name),
        (_, false) => format!("{verb} {what}"),
        (ToolKind::Run | ToolKind::Other, true) => format!("{verb} {}", tool.name),
        (_, true) => verb.to_string(),
    }
}

/// One line that gives an idea of a longer text.
pub(super) fn preview(text: &str) -> String {
    let line = plain(first_line(text));
    let line = line.trim_start_matches(['#', '>', '-', '*', ' ']);
    inline(line, Style::new()).into_iter().map(|s| s.content.into_owned()).collect()
}

/// What an agent is doing right now, or how it ended.
pub(super) fn activity(agent: &Agent, phase: Phase) -> (String, Color) {
    let last_said = agent.steps.iter().rev().find_map(|s| match s {
        Step::Said(text) if !text.is_empty() => Some(preview(text)),
        _ => None,
    });
    match agent.state {
        State::Working => {
            if let Some(tool) = agent.last_tool().filter(|t| t.ok.is_none()) {
                return (deed(tool), theme::SOFT);
            }
            if agent.commands {
                let doing = if phase == Phase::Reporting { "Writing the report" } else { "Planning the work" };
                return (doing.into(), theme::SOFT);
            }
            let line = agent.live.trim_end().lines().next_back().map(preview).unwrap_or_default();
            if agent.thinking || line.is_empty() || looks_like_json(&agent.live) {
                ("Thinking".into(), theme::SOFT)
            } else {
                (line, theme::SOFT)
            }
        }
        State::Review => ("The tribune is checking it".into(), theme::LINK),
        State::Waiting => (agent.title.clone(), theme::DIM),
        State::Done | State::Ready => (last_said.unwrap_or_else(|| agent.title.clone()), theme::DIM),
        State::Stopped => ("Stopped".into(), theme::DIM),
        State::Failed => {
            let why = agent.steps.iter().rev().find_map(|s| match s {
                Step::Note(Tone::Bad, text) => Some(preview(text)),
                _ => None,
            });
            (why.unwrap_or_else(|| "Failed".into()), mix(theme::GROUND, theme::BAD, 0.75))
        }
    }
}

/// `▛▜ Legatus › campaign › agent`, and at the right how it is going.
pub(super) fn head(app: &mut App, area: Rect, buf: &mut Buffer) {
    if area.height == 0 || area.width < 4 {
        return;
    }
    let Some(campaign) = &app.campaign else { return };
    let agent = (app.view == View::Agent).then(|| campaign.agents.get(app.agent)).flatten();
    let y = area.y;

    let seconds = |end: chrono::DateTime<chrono::Utc>| {
        campaign.started.map(|s| motion::duration((end - s).num_seconds().max(0) as u64))
    };
    let elapsed = if campaign.is_board { None } else { seconds(campaign.ended.unwrap_or_else(chrono::Utc::now)) };
    let working = campaign.working();
    let mut right = match campaign.phase {
        Phase::Planning => shimmer("Planning", app.clock(), theme::SOFT, theme::BRIGHT),
        Phase::Reporting => shimmer("Writing the report", app.clock(), theme::SOFT, theme::BRIGHT),
        Phase::Fighting => vec![span(format!("{working} at work"), theme::TEXT)],
        Phase::Done => vec![span("✓ ", theme::GOOD), span("Done", theme::TEXT)],
        Phase::Partial => vec![span("! ", theme::WARN), span("Partly done", theme::TEXT)],
        Phase::Failed => vec![span("✗ ", theme::BAD), span("Failed", theme::TEXT)],
        Phase::Recalled => vec![span("Recalled", theme::SOFT)],
        Phase::Ready => vec![span("Ready", theme::SOFT)],
        Phase::Halted => vec![span("Halted", theme::WARN)],
        Phase::Dismissed => vec![span("Dismissed", theme::DIM)],
    };
    if let Some(elapsed) = elapsed {
        right.push(span(format!("  {elapsed}"), theme::DIM));
    }
    let right_x = put_right(buf, area.right() - 1, y, right);

    let more = span(" › ", theme::FAINT);
    let x = put(buf, area.x + 1, y, area.width, vec![standard(), span(" Legatus", theme::SOFT)]);
    app.places.rows.push((Rect::new(area.x, y, x - area.x, 1), Hit::Camp));
    let room = right_x.saturating_sub(x + 6) as usize;
    let name = agent.map(|a| a.name.clone());
    let title_room = room.saturating_sub(name.as_ref().map_or(0, |n| width(n) + 3));
    let title = fit(&campaign.title, title_room);
    let title = if agent.is_some() { span(title, theme::SOFT) } else { strong(title, theme::BRIGHT) };
    let end = put(buf, x, y, room as u16 + 3, vec![more.clone(), title]);
    if let Some(name) = name {
        app.places.rows.push((Rect::new(x + 3, y, end.saturating_sub(x + 3), 1), Hit::Title));
        put(buf, end, y, right_x.saturating_sub(end), vec![more, strong(name, theme::BRIGHT)]);
    }
}
