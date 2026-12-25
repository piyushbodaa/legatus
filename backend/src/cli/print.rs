//! Styled output for the ordinary terminal. The ground is whatever the user has chosen,
//! so plain text keeps the user's own colour, and only accents have one of ours.

use crate::army::{Army, formation_name};
use crate::config::LegatusConfig;
use crate::orchestrator::OrchestratorEngine;
use crate::store::CampaignSummary;
use crate::tui::theme::{self, Depth};
use crate::tui::{self, age, cohort_color, fit, short_path, width};
use anyhow::Result;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use serde::Serialize;
use std::io::{IsTerminal, Write};
use std::net::SocketAddr;
use std::path::Path;
use std::process::ExitCode;

/// Turns styled lines into text for one of the two outputs.
#[derive(Clone, Copy)]
pub struct Pen {
    /// `None` for a file or a program, which want nothing but the text.
    depth: Option<Depth>,
}

impl Pen {
    pub fn stdout() -> Self {
        Self { depth: std::io::stdout().is_terminal().then(Depth::detect) }
    }

    pub fn stderr() -> Self {
        Self { depth: std::io::stderr().is_terminal().then(Depth::detect) }
    }

    pub fn is_terminal(self) -> bool {
        self.depth.is_some()
    }

    pub fn write(self, line: &Line) -> String {
        let mut out = String::new();
        for span in &line.spans {
            let codes = self.depth.map_or(String::new(), |d| codes(line.style.patch(span.style), d));
            if codes.is_empty() {
                out.push_str(&span.content);
            } else {
                out.push_str(&format!("\x1b[{codes}m{}\x1b[0m", span.content));
            }
        }
        out.truncate(out.trim_end().len());
        out
    }
}

fn codes(style: Style, depth: Depth) -> String {
    let mut codes: Vec<String> = Vec::new();
    if style.add_modifier.contains(Modifier::BOLD) {
        codes.push("1".into());
    }
    if style.add_modifier.contains(Modifier::ITALIC) {
        codes.push("3".into());
    }
    match style.fg {
        None | Some(Color::Reset) | Some(theme::TEXT | theme::BRIGHT) => {}
        Some(theme::SOFT | theme::DIM | theme::FAINT | theme::EDGE | theme::EDGE_ACTIVE | theme::LINE) => {
            codes.push("2".into());
        }
        Some(color) => codes.extend(match depth.nearest(color, false) {
            Color::Rgb(r, g, b) => Some(format!("38;2;{r};{g};{b}")),
            Color::Indexed(i) => Some(format!("38;5;{i}")),
            // The ground is the terminal's own here, and may be light. These can be read on both.
            Color::Red | Color::LightRed => Some("31".into()),
            Color::Green | Color::LightGreen => Some("32".into()),
            Color::Yellow | Color::LightYellow => Some("33".into()),
            Color::Blue | Color::LightBlue => Some("94".into()),
            Color::Magenta | Color::LightMagenta => Some("35".into()),
            Color::Cyan | Color::LightCyan => Some("36".into()),
            _ => None,
        }),
    }
    codes.join(";")
}

/// Columns to write in: as many as there are, but no more than are pleasant to read.
pub fn columns() -> usize {
    crossterm::terminal::size().map_or(80, |(w, _)| usize::from(w)).clamp(40, 104)
}

/// Remove the line that tells what is going on right now.
pub fn clear_status() {
    if std::io::stderr().is_terminal() {
        eprint!("\r\x1b[2K");
        let _ = std::io::stderr().flush();
    }
}

pub fn json(value: &impl Serialize) -> Result<ExitCode> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(ExitCode::SUCCESS)
}

fn span(text: impl Into<String>, color: Color) -> Span<'static> {
    Span::styled(text.into(), theme::fg(color))
}

/// A cell of a table, filled up to its width.
fn cell(text: &str, wide: usize, color: Color) -> Span<'static> {
    let text = fit(text, wide);
    let pad = " ".repeat(wide.saturating_sub(width(&text)));
    span(format!("{text}{pad}"), color)
}

pub fn campaigns(campaigns: &[CampaignSummary]) {
    let pen = Pen::stdout();
    if campaigns.is_empty() {
        println!("There are no campaigns yet. `legatus` starts one.");
        return;
    }
    let wide = if pen.is_terminal() { columns() } else { 160 };
    let title = wide.saturating_sub(2 + 10 + 12 + 14 + 9 + 5).max(16);
    for c in campaigns {
        let running = tui::is_running(c);
        let sign = match c.status.as_str() {
            _ if running => span("▸ ", theme::RED),
            "completed" => span("✓ ", theme::GOOD),
            "failed" => span("✗ ", theme::BAD),
            "cancelled" | "stopped" => span("○ ", theme::DIM),
            _ => span("● ", theme::DIM),
        };
        let agents = match (c.agents, c.working) {
            (n, 0) => format!("{n} agents"),
            (n, w) => format!("{w} of {n} busy"),
        };
        let cost = if c.cost_usd > 0.0 { format!("${:.2}", c.cost_usd) } else { String::new() };
        let line = Line::from(vec![
            sign,
            cell(&c.id[..c.id.len().min(8)], 10, theme::DIM),
            cell(&c.title, title - 2, theme::TEXT),
            Span::raw("  "),
            cell(formation_name(c.topology), 12, theme::SOFT),
            cell(&agents, 14, theme::SOFT),
            cell(&cost, 9, theme::SOFT),
            span(age((chrono::Utc::now() - c.updated_at).num_seconds()), theme::DIM),
        ]);
        println!("{}", pen.write(&line));
    }
}

pub async fn muster(engine: &OrchestratorEngine, army: &Army, config: Option<&Path>) -> Result<()> {
    let pen = Pen::stdout();
    let show = |spans: Vec<Span<'static>>| println!("{}", pen.write(&Line::from(spans)));

    // Every built-in CLI is asked for its version at the same time.
    let asked: Vec<_> = army
        .cohorts
        .iter()
        .map(|c| {
            c.binary
                .clone()
                .filter(|b| c.ready && c.kind != crate::config::ProviderKind::CustomCli && !b.contains('/') && !b.contains('\\'))
        })
        .map(|binary| tokio::spawn(async move { tui::feed::version(&binary?).await }))
        .collect();
    let mut versions = Vec::new();
    for answer in asked {
        versions.push(answer.await.ok().flatten().unwrap_or_default());
    }

    let paths: std::collections::HashMap<String, String> =
        engine.router.provider_statuses().into_iter().map(|p| (p.status.name, p.status.detail)).collect();
    let names = army.cohorts.iter().map(|c| width(&c.name)).max().unwrap_or(0) + 2;
    let ids = army.cohorts.iter().map(|c| width(&c.id)).max().unwrap_or(0) + 2;
    show(vec![Span::styled("Cohorts", theme::bold(theme::TEXT))]);
    for (cohort, version) in army.cohorts.iter().zip(&versions) {
        let (sign, note) = if cohort.ready {
            let path = paths.get(&cohort.provider).map_or("", String::as_str);
            (span("● ", cohort_color(Some(cohort))), short_path(path, columns().saturating_sub(names + ids + 16)))
        } else if cohort.is_agent() {
            (span("○ ", theme::DIM), "not installed".to_string())
        } else {
            (span("○ ", theme::DIM), paths.get(&cohort.provider).cloned().unwrap_or_default())
        };
        let color = if cohort.ready { theme::TEXT } else { theme::DIM };
        show(vec![
            sign,
            cell(&cohort.name, names, color),
            cell(&cohort.id, ids, theme::SOFT),
            cell(version, 14, theme::SOFT),
            span(note, theme::DIM),
        ]);
    }

    let stats = engine.store.get_system_stats()?;
    let count = engine.store.list_campaigns(10_000)?.len();
    let settings = match config.map(Path::to_path_buf).or_else(LegatusConfig::find) {
        Some(path) => short_path(&path.display().to_string(), 80),
        None => "built in. `legatus init` writes a file to change them".into(),
    };
    let mut records = short_path(&engine.config.storage.database_path, 80);
    records.push_str(&match count {
        1 => ", 1 campaign".to_string(),
        n => format!(", {n} campaigns"),
    });
    if stats.total_cost_usd > 0.0 {
        records.push_str(&format!(", ${:.2} in all", stats.total_cost_usd));
    }
    println!();
    show(vec![span("Settings  ", theme::DIM), span(settings, theme::TEXT)]);
    show(vec![span("Records   ", theme::DIM), span(records, theme::TEXT)]);
    if !army.cohorts.iter().any(|c| c.ready && c.is_agent()) {
        println!("\nNo agent CLI was found. Install one first, such as Claude Code or Codex.");
        println!("To look around before that, try `legatus drill`.");
    }
    Ok(())
}

pub fn serving(address: SocketAddr, army: &Army) {
    let pen = Pen::stdout();
    let ready: Vec<&str> = army.cohorts.iter().filter(|c| c.ready).map(|c| c.name.as_str()).collect();
    let rows = [
        ("HTTP", format!("http://{address}/api/v1")),
        ("Events", format!("ws://{address}/api/v1/ws")),
        ("Cohorts", if ready.is_empty() { "none is ready".into() } else { ready.join(", ") }),
    ];
    let title = vec![span("▛▜ ", theme::RED), Span::styled("Legatus is listening", theme::bold(theme::TEXT))];
    println!("{}", pen.write(&Line::from(title)));
    for (name, value) in rows {
        println!("{}", pen.write(&Line::from(vec![cell(name, 10, theme::DIM), span(value, theme::TEXT)])));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_get_text_and_terminals_get_colour() {
        let line = Line::from(vec![span("✓ ", theme::GOOD), span("done", theme::TEXT), span("  now", theme::DIM)]);
        assert_eq!(Pen { depth: None }.write(&line), "✓ done  now");
        let full = Pen { depth: Some(Depth::Full) }.write(&line);
        assert_eq!(full, "\x1b[38;2;158;206;106m✓ \x1b[0mdone\x1b[2m  now\x1b[0m");
        assert_eq!(Pen { depth: Some(Depth::Basic) }.write(&line), "\x1b[32m✓ \x1b[0mdone\x1b[2m  now\x1b[0m");
    }
}
