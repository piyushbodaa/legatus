//! One agent: what it was told, and everything it has said and done since.

use super::campaign::{note, quote};
use super::{cohort_color, cohort_name, deed, mark, put, span};
use crate::tui::app::{App, Hit};
use crate::tui::model::{Agent, State, Step, looks_like_json, titles_so_far};
use crate::tui::motion::{amount, duration, shimmer};
use crate::tui::text::{fit, markdown, paint, plain, width, wrap};
use crate::tui::theme::{self, mix};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

pub fn draw(app: &mut App, area: Rect, buf: &mut Buffer) {
    super::head(app, area, buf);
    if area.height < 5 {
        return;
    }
    facts(app, Rect::new(area.x + 1, area.y + 1, area.width - 2, 1), buf);
    let area = Rect::new(area.x + 1, area.y + 3, (area.width - 2).min(116), area.height - 3);

    let live = live(app, area.width as usize);
    let clock = (app.clock() * 11.0) as u64;
    let sign = app.tent(app.agent);
    let (glide, chosen) = (app.motion, app.step);
    let App { campaign: Some(campaign), agent, transcript, opened, .. } = app else { return };
    let Some(agent) = campaign.agents.get(*agent) else { return };
    let steps = &agent.steps;
    let tool = |i: usize| matches!(steps.get(i), Some(Step::Tool(_)));
    transcript.draw(
        area,
        buf,
        steps.len(),
        |i| {
            let running = match &steps[i] {
                Step::Tool(t) => t.ok.map_or(2 + clock, u64::from),
                _ => 0,
            };
            running * 8 + u64::from(opened.contains(&i)) * 2 + u64::from(tool(i + 1))
        },
        |i, wide| {
            let mut lines = block(&steps[i], wide, opened.contains(&i), sign);
            // Tools that follow each other belong together.
            if !(tool(i) && tool(i + 1)) {
                lines.push(Line::default());
            }
            lines
        },
        &live,
        |i| chosen == Some(i),
        glide,
    );
    app.places.rows.push((area, Hit::Transcript));
}

/// `Build the interface   Claude Code · claude-opus-5-5 · 1m 04s · 14 tools · 12k tokens`
fn facts(app: &App, area: Rect, buf: &mut Buffer) {
    let Some(agent) = app.chosen_agent() else { return };
    let mut parts = Vec::new();
    let who = cohort_name(&app.army, agent);
    if !who.is_empty() {
        parts.push((who, mix(theme::DIM, cohort_color(&app.army, agent), 0.8)));
    }
    // A CLI that does not tell its model goes by its name in the settings. That is no model.
    let told = |model: &String| agent.provider.as_ref() != Some(model);
    parts.extend(agent.model.clone().filter(told).map(|m| (m, theme::DIM)));
    parts.extend(agent.seconds(chrono::Utc::now()).map(|s| (duration(s), theme::DIM)));
    match agent.tools_used() {
        0 => {}
        1 => parts.push(("1 tool".into(), theme::DIM)),
        n => parts.push((format!("{n} tools"), theme::DIM)),
    }
    let tokens = agent.usage.input_tokens + agent.usage.output_tokens;
    if tokens > 0 {
        parts.push((format!("{} tokens", amount(tokens)), theme::DIM));
    }
    if agent.usage.cost_usd > 0.0 {
        parts.push((format!("${:.2}", agent.usage.cost_usd), theme::DIM));
    }

    let room = area.width as usize;
    let title = fit(&agent.title, room / 2);
    let mut used = width(&title) + 5;
    let mut spans = vec![mark(app, agent, app.agent), Span::raw(" "), span(title, theme::TEXT), Span::raw("   ")];
    for (i, (text, color)) in parts.into_iter().enumerate() {
        used += width(&text) + if i > 0 { 3 } else { 0 };
        if used > room {
            break;
        }
        if i > 0 {
            spans.push(span(" · ", theme::FAINT));
        }
        spans.push(span(text, color));
    }
    put(buf, area.x, area.y, area.width, spans);
}

fn block(step: &Step, wide: usize, opened: bool, running: &'static str) -> Vec<Line<'static>> {
    match step {
        Step::Brief(text) => quote(text, wide, if opened { usize::MAX } else { 6 }),
        Step::Said(text) => markdown(text, wide, theme::fg(theme::TEXT)),
        Step::Note(tone, text) => note(*tone, text, wide),
        Step::Tool(tool) => {
            let output = plain(tool.output.trim_end());
            let (sign, color) = match tool.ok {
                None => (span(running, theme::BRIGHT), theme::TEXT),
                Some(true) => (span("◆", theme::DIM), theme::SOFT),
                Some(false) => (span("◆", theme::BAD), theme::SOFT),
            };
            let more = if output.is_empty() || opened { "" } else { " ⋯" };
            let text = fit(&deed(tool), wide - 2 - width(more));
            let (verb, rest) = text.split_once(' ').unwrap_or((&text, ""));
            let mut lines = vec![Line::from(vec![
                sign,
                Span::raw(" "),
                span(format!("{verb} "), color),
                span(rest.to_string(), if tool.ok.is_none() { theme::BRIGHT } else { theme::TEXT }),
                span(more, theme::FAINT),
            ])];
            // What went wrong is worth seeing without asking for it.
            let most = if opened { 400 } else if tool.ok == Some(false) { 4 } else { 0 };
            let all: Vec<&str> = output.lines().collect();
            let from = if opened { 0 } else { all.len().saturating_sub(most) };
            for line in all.iter().skip(from).take(most) {
                let diff = opened && (line.starts_with('+') || line.starts_with('-') || line.starts_with("@@"));
                let spans = if diff { paint(line, "diff") } else { vec![span(*line, theme::DIM)] };
                let edge = || span("  │ ", theme::LINE);
                lines.extend(wrap([vec![edge()], spans].concat(), wide, vec![edge()]));
            }
            lines
        }
    }
}

/// What it is writing now.
fn live(app: &App, wide: usize) -> Vec<Line<'static>> {
    let Some(agent) = app.chosen_agent().filter(|a| a.state.is_busy()) else {
        return idle(app, wide);
    };
    let glow = |text: &str| Line::from(shimmer(text, app.clock(), theme::DIM, theme::TEXT));
    if agent.state == State::Review {
        return vec![glow("The tribune is checking it")];
    }
    let text = agent.writing();
    if looks_like_json(text) {
        let mut lines = vec![glow("Writing the plan")];
        let titles = titles_so_far(text).into_iter();
        lines.extend(titles.map(|t| Line::from(vec![span("○ ", theme::FAINT), span(fit(&t, wide - 2), theme::SOFT)])));
        return lines;
    }
    if !text.trim().is_empty() {
        return markdown(text, wide, theme::fg(theme::TEXT));
    }
    if agent.last_tool().is_some_and(|t| t.ok.is_none()) {
        return Vec::new();
    }
    vec![glow(if agent.thinking || agent.tools_used() > 0 { "Thinking" } else { "Getting ready" })]
}

fn idle(app: &App, wide: usize) -> Vec<Line<'static>> {
    let Some(agent) = app.chosen_agent() else { return Vec::new() };
    let text = match agent.state {
        State::Waiting if !agent.after.is_empty() => format!("Waits for {}.", names_of(app, agent)),
        State::Waiting => "Waits for a free place.".to_string(),
        State::Ready if agent.steps.is_empty() => "Nobody has given it an order yet.".to_string(),
        _ => return Vec::new(),
    };
    wrap(vec![span(text, theme::DIM)], wide, Vec::new())
}

fn names_of(app: &App, agent: &Agent) -> String {
    let all = app.campaign.iter().flat_map(|c| &c.agents);
    let names: Vec<String> = agent
        .after
        .iter()
        .map(|key| all.clone().find(|a| a.key == *key && a.order == agent.order).map_or(key.clone(), |a| a.name.clone()))
        .collect();
    names.join(", ")
}
