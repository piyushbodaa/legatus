//! A campaign: what has happened as a log, and beside it who is doing what.

use super::{activity, cohort_color, cohort_name, deed, ground, map, mark, preview, put, put_right, span, strong, tone_color};
use crate::army::Army;
use crate::tui::app::{App, Hit};
use crate::tui::model::{Agent, Campaign, Entry, Phase, Planned, State, Step, Tone, looks_like_json, titles_so_far};
use crate::tui::motion::{duration, shimmer};
use crate::tui::text::{fit, line_width, markdown, markdown_glimpse, plain, width, wrap};
use crate::tui::theme::{self, mix};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use std::collections::VecDeque;

/// Lines of a finished piece of work that are shown before you ask for all of it.
const GLIMPSE: usize = 5;

pub fn draw(app: &mut App, area: Rect, buf: &mut Buffer) {
    super::head(app, area, buf);
    let body = Rect::new(area.x, area.y + 2, area.width, area.height.saturating_sub(2));
    let Some(campaign) = app.campaign.as_ref().filter(|_| body.height > 0) else { return };
    if app.map {
        return map::draw(app, body, buf);
    }
    let beside = body.width >= 104 && campaign.agents.len() > 1;
    let rail = if beside { ((u32::from(body.width) * 37 / 100) as u16).clamp(38, 58) } else { 0 };
    let room = body.width.saturating_sub(rail).saturating_sub(if beside { 4 } else { 2 });
    draw_log(app, Rect::new(body.x + 1, body.y, room.min(112), body.height), beside, buf);
    if beside {
        draw_ranks(app, Rect::new(body.right() - rail, body.y, rail, body.height), buf);
    }
}

fn draw_log(app: &mut App, area: Rect, beside: bool, buf: &mut Buffer) {
    let live = live(app, area.width as usize, area.height as usize, beside);
    let (chosen, glide) = (app.agent, app.motion);
    let App { campaign: Some(campaign), log, army, .. } = app else { return };
    log.draw(
        area,
        buf,
        campaign.log.len(),
        |i| stamp(campaign, i),
        |i, width| log_entry(campaign, army, i, width),
        &live,
        |i| matches!(&campaign.log[i].entry, Entry::Dispatch { agent, .. } if *agent == chosen),
        glide,
    );
    app.places.rows.push((area, Hit::Log));
}

/// The order an entry of the log belongs to.
fn order_of(campaign: &Campaign, entry: usize) -> usize {
    let orders = campaign.log[..=entry].iter().filter(|l| matches!(l.entry, Entry::Order(_)));
    orders.count().saturating_sub(1)
}

fn planned<'a>(campaign: &'a Campaign, order: usize, task: &Planned) -> Option<&'a Agent> {
    campaign.agents.iter().find(|a| a.order == order && a.key == task.key)
}

/// Changes when an entry has to be laid out again. Only a plan does, as its tasks go on.
fn stamp(campaign: &Campaign, entry: usize) -> u64 {
    let Entry::Plan { tasks, .. } = &campaign.log[entry].entry else { return 0 };
    let order = order_of(campaign, entry);
    tasks.iter().fold(1, |sum: u64, task| {
        let state = planned(campaign, order, task).map_or(0, |a| a.state as u64 + 1);
        sum.wrapping_mul(11).wrapping_add(state)
    })
}

/// One entry of the log, laid out for `wide` columns.
pub fn log_entry(campaign: &Campaign, army: &Army, entry: usize, wide: usize) -> Vec<Line<'static>> {
    let logged = &campaign.log[entry];
    let time = logged.seconds.map(duration);
    let base = theme::fg(theme::TEXT);
    let mut lines = match &logged.entry {
        Entry::Order(text) => quote(text, wide, 14),
        Entry::Plan { strategy, tasks } => plan(campaign, order_of(campaign, entry), strategy, tasks, time, wide),
        Entry::Dispatch { agent, text, ok } => {
            let agent = &campaign.agents[*agent];
            let sign = if *ok { span("✓", theme::GOOD) } else { span("✗", theme::BAD) };
            let mut lines = vec![title(army, agent, sign, time)];
            let style = if *ok { base } else { theme::fg(theme::SOFT) };
            // On a board this is the answer. Elsewhere it is a part, and the report follows.
            let mut body = if campaign.is_board {
                markdown(text, wide - 2, style)
            } else {
                let (mut rendered, hidden) = markdown_glimpse(text, wide - 2, style, GLIMPSE);
                if hidden > 1 {
                    rendered.push(Line::from(span(format!("{hidden} more lines"), theme::FAINT)));
                }
                rendered
            };
            lines.extend(body.drain(..).map(indent));
            lines
        }
        Entry::Report { text, .. } => {
            let mut lines = vec![headline("Report", time)];
            lines.extend(markdown(text, wide - 2, base).into_iter().map(indent));
            lines
        }
        Entry::Note(tone, text) => note(*tone, text, wide),
    };
    lines.push(Line::default());
    lines
}

/// Something Legatus itself has to say.
fn headline(name: &str, time: Option<String>) -> Line<'static> {
    let time = time.map_or(String::new(), |t| format!("  {t}"));
    Line::from(vec![span("◆ ", theme::RED), strong(name, theme::BRIGHT), span(time, theme::DIM)])
}

/// `✓ server  Claude Code  1m 04s`
fn title(army: &Army, agent: &Agent, sign: Span<'static>, time: Option<String>) -> Line<'static> {
    Line::from(vec![
        sign,
        Span::raw(" "),
        strong(agent.name.clone(), theme::BRIGHT),
        span(format!("  {}", cohort_name(army, agent)), mix(theme::DIM, cohort_color(army, agent), 0.8)),
        span(time.map_or(String::new(), |t| format!("  {t}")), theme::DIM),
    ])
}

fn indent(mut line: Line<'static>) -> Line<'static> {
    if line_width(&line) > 0 {
        line.spans.insert(0, Span::raw("  "));
        // The margin does not belong to the ground of a block of code.
        if let Some(color) = line.style.bg.take() {
            for piece in line.spans.iter_mut().skip(1) {
                piece.style.bg = Some(color);
            }
        }
    }
    line
}

/// What somebody was told, on a raised ground.
pub fn quote(text: &str, wide: usize, most: usize) -> Vec<Line<'static>> {
    let mut rows: Vec<Line<'static>> = Vec::new();
    for paragraph in plain(text.trim()).lines() {
        rows.extend(wrap(vec![span(paragraph.trim_end(), theme::TEXT)], wide - 4, Vec::new()));
    }
    let hidden = rows.len().saturating_sub(most);
    if hidden > 1 {
        rows.truncate(most);
        rows.push(Line::from(span(format!("{hidden} more lines"), theme::DIM)));
    }
    rows.into_iter()
        .enumerate()
        .map(|(i, mut row)| {
            let pad = wide.saturating_sub(line_width(&row) + 3);
            row.spans.insert(0, strong(if i == 0 { " ❯ " } else { "   " }, theme::SOFT));
            row.spans.push(Span::raw(" ".repeat(pad)));
            row.style(Style::new().bg(theme::RAISED))
        })
        .collect()
}

pub fn note(tone: Tone, text: &str, wide: usize) -> Vec<Line<'static>> {
    let sign = match tone {
        Tone::Quiet => "· ",
        Tone::Good => "✓ ",
        Tone::Warn => "! ",
        Tone::Bad => "✗ ",
    };
    let mut lines = Vec::new();
    for (i, paragraph) in plain(text.trim()).lines().enumerate() {
        let sign = if i == 0 { sign } else { "  " };
        let spans = vec![span(sign, tone_color(tone)), span(paragraph.trim(), theme::SOFT)];
        lines.extend(wrap(spans, wide, vec![Span::raw("  ")]));
    }
    lines
}

fn plan(
    campaign: &Campaign,
    order: usize,
    strategy: &str,
    tasks: &[Planned],
    time: Option<String>,
    wide: usize,
) -> Vec<Line<'static>> {
    let mut lines = vec![headline("Plan", time)];
    lines.extend(markdown(strategy, wide - 2, theme::fg(theme::SOFT)).into_iter().map(indent));
    lines.push(Line::default());

    let name = |key: &str| {
        let agent = campaign.agents.iter().find(|a| a.order == order && a.key == key);
        agent.map_or_else(|| key.replace('_', " "), |a| a.name.clone())
    };
    let names = tasks.iter().map(|t| width(&name(&t.key))).max().unwrap_or(0).min(20);
    for task in tasks {
        let state = planned(campaign, order, task).map_or(State::Waiting, |a| a.state);
        let (sign, color) = match state {
            State::Done => (span("✓", theme::GOOD), theme::SOFT),
            State::Failed => (span("✗", theme::BAD), theme::SOFT),
            State::Working | State::Review => (span("▸", theme::BRIGHT), theme::BRIGHT),
            _ => (span("○", theme::FAINT), theme::SOFT),
        };
        let key = fit(&name(&task.key), names);
        let mut used = 4 + names + 2;
        let title = fit(&task.title, wide.saturating_sub(used));
        used += width(&title);
        let pad = " ".repeat(names - width(&key) + 2);
        let mut spans =
            vec![Span::raw("  "), sign, Span::raw(" "), strong(key, color), span(pad, color), span(title, color)];
        if !task.after.is_empty() {
            let after = task.after.iter().map(|k| name(k)).collect::<Vec<_>>().join(", ");
            let after = format!("   after {after}");
            if used + width(&after) <= wide {
                spans.push(span(after, theme::FAINT));
            }
        }
        lines.push(Line::from(spans));
    }
    lines
}

/// What is happening at this moment, after everything that has happened.
fn live(app: &App, wide: usize, high: usize, beside: bool) -> Vec<Line<'static>> {
    let Some(campaign) = &app.campaign else { return Vec::new() };
    let now = chrono::Utc::now();
    let mut lines = Vec::new();
    let busy: Vec<usize> = (0..campaign.agents.len()).filter(|i| campaign.agents[*i].state.is_busy()).collect();
    let room = (high * 6 / 10 / busy.len().max(1)).saturating_sub(2).clamp(1, 8);

    for i in busy {
        let agent = &campaign.agents[i];
        let time = agent.seconds(now).map(duration);
        if agent.commands && campaign.phase == Phase::Reporting {
            // It grows in the place where the finished report is going to be.
            let mut head = headline("Report", time);
            head.spans[0] = span(format!("{} ", app.tent(i)), theme::RED);
            lines.push(head);
            let text = agent.writing();
            if text.is_empty() {
                lines.push(indent(Line::from(shimmer("Reading what everyone found", app.clock(), theme::DIM, theme::TEXT))));
            }
            lines.extend(markdown(text, wide - 2, theme::fg(theme::TEXT)).into_iter().map(indent));
        } else {
            lines.push(title(&app.army, agent, mark(app, agent, i), time));
            let body = if agent.commands && looks_like_json(&agent.live) {
                titles_so_far(agent.writing()).into_iter().map(|t| Line::from(vec![span("○ ", theme::FAINT), span(fit(&t, wide - 6), theme::SOFT)])).collect()
            } else {
                let most = if campaign.is_board { room.max(high / 2) } else { room };
                recent(app, agent, wide - 2, most)
            };
            lines.extend(body.into_iter().map(indent));
        }
        lines.push(Line::default());
    }

    let latest = campaign.orders.saturating_sub(1);
    let waiting = campaign.agents.iter().filter(|a| a.state == State::Waiting && a.order == latest && !a.commands);
    let names: Vec<&str> = waiting.map(|a| a.name.as_str()).collect();
    if !beside && !names.is_empty() && campaign.phase.is_open() {
        let text = fit(&format!("{} to follow", names.join(", ")), wide - 2);
        lines.push(Line::from(vec![span("· ", theme::DIM), span(text, theme::DIM)]));
    }
    if app.is_sending() && !campaign.phase.is_open() {
        lines.push(Line::from(shimmer("The order is on its way", app.clock(), theme::DIM, theme::TEXT)));
    }
    lines
}

/// The last few things an agent did, with the newest at the end.
fn recent(app: &App, agent: &Agent, wide: usize, most: usize) -> Vec<Line<'static>> {
    let mut lines = VecDeque::new();
    let text = agent.writing();
    if agent.state == State::Review {
        lines.push_front(Line::from(shimmer("The tribune is checking it", app.clock(), theme::DIM, theme::TEXT)));
    } else if !text.trim().is_empty() && !looks_like_json(text) {
        let mut all = markdown(end_of(text), wide, theme::fg(theme::SOFT));
        lines.extend(all.split_off(all.len().saturating_sub(most)));
    } else if agent.last_tool().is_none_or(|t| t.ok.is_some()) {
        let doing = match (agent.commands, agent.thinking || !agent.steps.is_empty()) {
            (true, _) => "Planning the work",
            (_, true) => "Thinking",
            _ => "Getting ready",
        };
        lines.push_front(Line::from(shimmer(doing, app.clock(), theme::DIM, theme::TEXT)));
    }
    for step in agent.steps.iter().rev() {
        if lines.len() >= most {
            break;
        }
        let line = match step {
            Step::Tool(tool) => {
                let (sign, color) = match tool.ok {
                    None => (span(app.tent(3), theme::SOFT), theme::TEXT),
                    Some(true) => (span("✓", theme::FAINT), theme::DIM),
                    Some(false) => (span("✗", mix(theme::GROUND, theme::BAD, 0.7)), theme::DIM),
                };
                Line::from(vec![sign, Span::raw(" "), span(fit(&deed(tool), wide - 2), color)])
            }
            Step::Said(text) => Line::from(span(fit(&preview(text), wide), theme::DIM)),
            Step::Note(tone, text) => {
                Line::from(vec![span("! ", tone_color(*tone)), span(fit(&preview(text), wide - 2), theme::DIM)])
            }
            Step::Brief(_) => break,
        };
        lines.push_front(line);
    }
    lines.into()
}

/// The last paragraphs of a text that is still being written. All of it is not needed to
/// show its end, and the beginning is not cut in the middle of a line.
fn end_of(text: &str) -> &str {
    const ENOUGH: usize = 1_600;
    if text.len() <= ENOUGH {
        return text;
    }
    let from = (text.len() - ENOUGH..text.len()).find(|i| text.is_char_boundary(*i)).unwrap_or(0);
    let from = text[from..].find('\n').map_or(from, |i| from + i + 1);
    // Never start inside a block of code.
    let fences = text[..from].lines().filter(|l| l.trim_start().starts_with("```")).count();
    if fences % 2 == 1 { &text[text[..from].rfind("```").unwrap_or(0)..] } else { &text[from..] }
}

/// Everyone in the campaign, with one line on what each is doing.
fn draw_ranks(app: &mut App, area: Rect, buf: &mut Buffer) {
    for y in area.y..area.bottom() {
        put(buf, area.x, y, 1, vec![span("│", theme::LINE)]);
    }
    let area = Rect::new(area.x + 2, area.y, area.width - 2, area.height);
    let Some(campaign) = &app.campaign else { return };
    let latest = campaign.orders.saturating_sub(1);
    let current = |a: &&Agent| campaign.is_board || (a.order == latest && !a.commands);
    let total = campaign.agents.iter().filter(current).count();
    let done = campaign.agents.iter().filter(current).filter(|a| a.state == State::Done).count();
    let counted = match campaign.is_board {
        true => format!("  {} of {total} at work", campaign.working()),
        false if total == 0 => String::new(),
        false => format!("  {done} of {total} done"),
    };
    put(buf, area.x + 1, area.y, area.width, vec![span("Ranks", theme::DIM), span(counted, theme::FAINT)]);

    let order = app.ranks();
    let area = Rect::new(area.x, area.y + 1, area.width, area.height.saturating_sub(1));
    let high = area.height as usize;
    if high == 0 {
        return;
    }
    let each = [3, 2].into_iter().find(|n| order.len() * n <= high).unwrap_or(1);
    let shown = (high / each).min(order.len());
    let at = order.iter().position(|i| *i == app.agent).unwrap_or(0);
    let first = (at + 1).saturating_sub(shown);
    let now = chrono::Utc::now();
    let mut hits = Vec::new();

    for (row, i) in order.iter().enumerate().skip(first).take(shown) {
        let agent = &campaign.agents[*i];
        let y = area.y + ((row - first) * each) as u16 + u16::from(each == 3);
        let spot = Rect::new(area.x, y, area.width, each.min(2) as u16);
        if spot.bottom() > area.bottom() {
            break;
        }
        hits.push((spot, Hit::Agent(*i)));
        let chosen = *i == app.agent;
        if chosen {
            ground(buf, spot, theme::HOVER);
        }
        let time = agent.seconds(now).map(duration).unwrap_or_default();
        let right = put_right(buf, area.right() - 1, y, vec![span(time, theme::DIM)]);
        let color = match (chosen, agent.state.is_busy(), agent.order == latest || campaign.is_board) {
            (true, ..) => theme::BRIGHT,
            (_, true, _) => theme::TEXT,
            (_, _, true) => theme::SOFT,
            _ => theme::DIM,
        };
        let room = right.saturating_sub(area.x + 4) as usize;
        let who = cohort_name(&app.army, agent);
        let name = fit(&agent.name, room.saturating_sub(if room > 24 { width(&who).min(12) + 2 } else { 0 }));
        let who = fit(&who, room.saturating_sub(width(&name) + 2));
        let spans = vec![
            mark(app, agent, *i),
            Span::raw(" "),
            strong(name, color),
            span(format!("  {who}"), mix(theme::GROUND, cohort_color(&app.army, agent), if chosen { 0.95 } else { 0.7 })),
        ];
        put(buf, area.x + 1, y, right.saturating_sub(area.x + 2), spans);
        if each > 1 {
            let (text, color) = activity(agent, campaign.phase);
            put(buf, area.x + 3, y + 1, area.width.saturating_sub(4), vec![span(fit(&text, (area.width as usize).saturating_sub(4)), color)]);
        }
    }
    let after = order.len().saturating_sub(first + shown);
    if after > 0 {
        put_right(buf, area.right() - 1, area.y - 1, vec![span(format!("{after} more below"), theme::FAINT)]);
    }
    app.places.rows.extend(hits);
}
