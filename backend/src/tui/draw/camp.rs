//! Home: the standard, the cohorts that are ready, and the campaigns so far.

use super::{ground, put, put_right, span, spans_width, standard, strong};
use crate::army::{Army, Cohort, formation_name};
use crate::store::CampaignSummary;
use crate::tui::app::{App, Hit, IDEAS, is_running};
use crate::tui::legion::{self, Shape};
use crate::tui::motion::age;
use crate::tui::text::{fit, width};
use crate::tui::theme::{self, mix};
use chrono::Utc;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::Span;

pub fn draw(app: &mut App, area: Rect, buf: &mut Buffer) {
    if area.height == 0 || area.width < 4 {
        return;
    }
    let marked = area.height >= 14 && area.width >= legion::WIDTH + 4;
    let beside = marked && area.width >= legion::WIDTH + 40;
    let mut y = area.y + if area.height >= 28 { 2 } else { u16::from(area.height >= 16) };

    if marked {
        let spot = Rect::new(area.x + 2, y, legion::WIDTH, legion::HEIGHT);
        let wind = app.wind();
        app.legion.draw(spot, buf, app.now, wind);
        if beside {
            let x = spot.right() + 7;
            cohort_column(app, Rect::new(x, spot.y.saturating_sub(1), area.right().saturating_sub(x), legion::HEIGHT + 2), buf);
        }
        y += legion::HEIGHT + 1;
        put(buf, area.x + 2, y, area.width - 2, tagline(app, area.width as usize - 4));
    } else {
        let mut spans = vec![standard(), strong(" Legatus", theme::BRIGHT), span("  ", theme::DIM)];
        spans.extend(tagline(app, (area.width as usize).saturating_sub(16)));
        put(buf, area.x + 2, y, area.width - 2, spans);
    }
    y += 2;
    if !beside && y < area.bottom() {
        let room = area.bottom().saturating_sub(y).min(2);
        y += cohort_lines(app, Rect::new(area.x + 2, y, area.width - 2, room), buf) + 1;
    }
    if y < area.bottom() {
        list(app, Rect::new(area.x, y, area.width, area.bottom() - y), buf);
    }
}

fn tagline(app: &App, room: usize) -> Vec<Span<'static>> {
    if let Shape::Formation(formation) = app.legion.shape() {
        let name = formation.name();
        let what = fit(formation.summary(), room.saturating_sub(width(name) + 2));
        return vec![strong(name, theme::BRIGHT), span(format!("  {what}"), theme::SOFT)];
    }
    if app.drill {
        let what = "The agents are simulated. Nothing is read, changed or paid for.";
        return vec![strong("Drill", theme::WARN), span(format!("  {}", fit(what, room.saturating_sub(7))), theme::SOFT)];
    }
    let mut spans = vec![span(fit("Command an army of AI agents.", room), theme::TEXT)];
    if room > 40 {
        spans.push(span(concat!("  ", env!("CARGO_PKG_VERSION")), theme::FAINT));
    }
    spans
}

/// Sign and name of a cohort. Filled means it takes part, hollow means it stays behind.
fn cohort_name(app: &App, cohort: &Cohort) -> [Span<'static>; 2] {
    let goes = app.army.chosen(&app.standing.cohorts).iter().any(|c| c.id == cohort.id);
    let color = theme::cohort(Some(cohort));
    match (cohort.ready, goes) {
        (true, true) => [span("● ", color), span(cohort.name.clone(), theme::TEXT)],
        (true, false) => [span("○ ", mix(theme::GROUND, color, 0.6)), span(cohort.name.clone(), theme::DIM)],
        _ => [span("· ", theme::FAINT), span(cohort.name.clone(), theme::FAINT)],
    }
}

/// Everyone worth a line. Models behind an API are listed once there is a key for them.
fn at_camp(army: &Army) -> Vec<&Cohort> {
    army.cohorts.iter().filter(|c| c.is_agent() || c.ready).collect()
}

fn cohort_column(app: &mut App, area: Rect, buf: &mut Buffer) {
    if area.height == 0 || area.width == 0 {
        return;
    }
    let all = at_camp(&app.army);
    let ready = all.iter().filter(|c| c.ready).count();
    let head = vec![
        span("Cohorts", theme::DIM),
        span(format!("  {ready} of {} ready", all.len()), theme::FAINT),
    ];
    put(buf, area.x, area.y, area.width, head);
    let room = (area.height as usize).saturating_sub(1);
    let names = all.iter().map(|c| width(&c.name)).max().unwrap_or(0).min(22);
    let more = all.len().saturating_sub(room);
    let shown = if more > 0 { room.saturating_sub(1) } else { room };
    for (i, cohort) in all.into_iter().take(shown).enumerate() {
        let y = area.y + 1 + i as u16;
        put(buf, area.x, y, area.width, cohort_name(app, cohort).to_vec());
        let (note, color) = match (cohort.ready, app.versions.get(&cohort.id)) {
            _ if cohort.is_simulated() => ("simulated".to_string(), theme::FAINT),
            (true, Some(version)) => (version.clone(), theme::DIM),
            (true, None) => (String::new(), theme::DIM),
            (false, _) => (cohort.missing().into(), theme::FAINT),
        };
        let note_x = area.x + 2 + names as u16 + 3;
        let note_room = area.right().saturating_sub(note_x).min(14);
        if note_room > 0 {
            put(buf, note_x, y, note_room, vec![span(fit(&note, note_room as usize), color)]);
        }
    }
    if more > 0 {
        let text = format!("and {} more", more + 1);
        put(buf, area.x + 2, area.bottom() - 1, area.width, vec![span(text, theme::FAINT)]);
    }
    app.places.rows.push((area, Hit::Cohorts));
}

/// The cohorts as running text, for windows that are too narrow for a column.
fn cohort_lines(app: &mut App, area: Rect, buf: &mut Buffer) -> u16 {
    let (mut x, mut y) = (area.x, area.y);
    for cohort in at_camp(&app.army) {
        let spans = cohort_name(app, cohort).to_vec();
        let wide = spans_width(&spans) as u16;
        if x + wide > area.right() {
            if y + 1 >= area.bottom() {
                break;
            }
            (x, y) = (area.x, y + 1);
        }
        x = put(buf, x, y, wide, spans) + 3;
    }
    app.places.rows.push((area, Hit::Cohorts));
    y + 1 - area.y
}

fn list(app: &mut App, area: Rect, buf: &mut Buffer) {
    if app.camp.is_empty() {
        if app.camp_read {
            ideas(app, area, buf);
        }
        return;
    }
    let count = app.camp.len();
    let mut head = vec![span("Campaigns", theme::DIM)];
    let running = app.camp.iter().filter(|c| is_running(c)).count();
    if running > 0 {
        head.push(span(format!("  {running} running"), theme::SOFT));
    }
    put(buf, area.x + 2, area.y, area.width, head);

    let room = (area.height as usize).saturating_sub(1);
    if room == 0 {
        return;
    }
    let shown = if count > room { room - 1 } else { count };
    let first = app.picked.map_or(0, |p| (p + 1).saturating_sub(shown)).min(count - shown);
    for (row, campaign) in app.camp.iter().enumerate().skip(first).take(shown) {
        let line = Rect::new(area.x, area.y + 1 + (row - first) as u16, area.width, 1);
        if app.picked == Some(row) {
            ground(buf, line, theme::HOVER);
        }
        entry(app, campaign, row, line, buf);
        app.places.rows.push((line, Hit::Campaign(row)));
    }
    if count > room {
        let after = count - first - shown;
        let text = if after > 0 { format!("{after} more below") } else { format!("{first} more above") };
        put(buf, area.x + 4, area.bottom() - 1, area.width, vec![span(text, theme::FAINT)]);
    }
}

fn entry(app: &App, campaign: &CampaignSummary, row: usize, line: Rect, buf: &mut Buffer) {
    let running = is_running(campaign);
    let unread = app.unread.contains(&campaign.id);
    let mark = match campaign.status.as_str() {
        _ if running => span(app.tent(row), theme::RED_LIT),
        "completed" => span("✓", if unread { theme::GOOD } else { theme::DIM }),
        "failed" => span("✗", theme::BAD),
        "cancelled" | "stopped" => span("○", theme::FAINT),
        "paused" => span("○", theme::WARN),
        _ => span("●", if unread { theme::GOOD } else { theme::DIM }),
    };
    put(buf, line.x + 2, line.y, 1, vec![mark]);

    let mut right = line.right() - 1;
    let mut column = |wide: u16, spans: Vec<Span<'static>>, to_right: bool, buf: &mut Buffer| {
        if to_right {
            put_right(buf, right, line.y, spans);
        } else {
            put(buf, right.saturating_sub(wide), line.y, wide, spans);
        }
        right = right.saturating_sub(wide + 2);
    };
    let seconds = (Utc::now() - campaign.updated_at).num_seconds();
    column(4, vec![span(age(seconds), theme::DIM)], true, buf);
    if line.width >= 96 {
        let cost = if campaign.cost_usd > 0.0 { format!("${:.2}", campaign.cost_usd) } else { String::new() };
        column(7, vec![span(cost, theme::DIM)], true, buf);
    }
    if line.width >= 72 {
        let who = match (campaign.agents, campaign.working) {
            (0, _) if running => vec![span("planning", theme::SOFT)],
            (n, 0) => vec![span(if n == 1 { "1 agent".into() } else { format!("{n} agents") }, theme::DIM)],
            (n, w) => vec![span(format!("{w} of {n} at work"), theme::SOFT)],
        };
        column(16, who, true, buf);
    }
    if line.width >= 54 {
        column(10, vec![span(formation_name(campaign.topology), theme::DIM)], false, buf);
    }

    let picked = app.picked == Some(row);
    let color = if picked || unread { theme::BRIGHT } else if running { theme::TEXT } else { theme::SOFT };
    let room = right.saturating_sub(line.x + 4) as usize;
    // A campaign from another folder says which one.
    let folder = campaign.working_dir.as_deref().filter(|f| *f != app.folder.display().to_string());
    let folder = folder.and_then(|f| f.rsplit('/').find(|p| !p.is_empty())).filter(|f| room > width(f) + 30);
    let title = fit(&campaign.title, room.saturating_sub(folder.map_or(0, |f| width(f) + 2)));
    let title = if picked || unread { strong(title, color) } else { span(title, color) };
    let mut spans = vec![title];
    if let Some(folder) = folder {
        spans.push(span(format!("  {folder}"), theme::FAINT));
    }
    put(buf, line.x + 4, line.y, room as u16, spans);
}

/// Something to begin with, for whoever is here for the first time.
fn ideas(app: &mut App, area: Rect, buf: &mut Buffer) {
    put(buf, area.x + 2, area.y, area.width, vec![span("Orders to begin with", theme::DIM)]);
    for (i, idea) in IDEAS.iter().enumerate() {
        let line = Rect::new(area.x, area.y + 1 + i as u16, area.width, 1);
        if line.y >= area.bottom() {
            break;
        }
        let picked = app.picked == Some(i);
        if picked {
            ground(buf, line, theme::HOVER);
        }
        let color = if picked { theme::BRIGHT } else { theme::SOFT };
        let text = fit(idea, area.width as usize - 6);
        put(buf, line.x + 2, line.y, line.width - 3, vec![span("❯ ", theme::FAINT), span(text, color)]);
        app.places.rows.push((line, Hit::Idea(i)));
    }
}
