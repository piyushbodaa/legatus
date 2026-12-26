//! Styled output for the ordinary terminal. The ground is whatever the user has chosen,
//! so plain text keeps the user's own colour, and only accents have one of ours.

use crate::army::{Army, formation_name};
use crate::config::LegatusConfig;
use crate::orchestrator::OrchestratorEngine;
use crate::providers::ProviderStatus;
use crate::store::{CampaignSummary, Store};
use crate::tui::feed;
use crate::tui::theme::{self, Depth};
use crate::tui::{self, age, cohort_color, fit, short_path, width};
use anyhow::Result;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use serde::Serialize;
use std::fmt::Write as FmtWrite;
use std::io::{BufWriter, IsTerminal, Write};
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
        let cap: usize = line.spans.iter().map(|s| s.content.len() + 12).sum();
        let mut out = String::with_capacity(cap);
        for span in &line.spans {
            if let Some(depth) = self.depth {
                let style = line.style.patch(span.style);
                let mark = out.len();
                if write_codes(&mut out, style, depth) {
                    out.push('m');
                    out.push_str(&span.content);
                    out.push_str("\x1b[0m");
                } else {
                    out.truncate(mark);
                    out.push_str(&span.content);
                }
            } else {
                out.push_str(&span.content);
            }
        }
        out.truncate(out.trim_end().len());
        out
    }
}

/// Appends `\x1b[<sgr>` directly to `out` without intermediate allocations. Returns true if
/// any SGR code was emitted.
fn write_codes(out: &mut String, style: Style, depth: Depth) -> bool {
    let mut wrote = false;
    let mut push = |out: &mut String, part: &str| {
        if !wrote {
            out.push_str("\x1b[");
            wrote = true;
        } else {
            out.push(';');
        }
        out.push_str(part);
    };
    if style.add_modifier.contains(Modifier::BOLD) {
        push(out, "1");
    }
    if style.add_modifier.contains(Modifier::ITALIC) {
        push(out, "3");
    }
    match style.fg {
        None | Some(Color::Reset) | Some(theme::TEXT | theme::BRIGHT) => {}
        Some(
            theme::SOFT
            | theme::DIM
            | theme::FAINT
            | theme::EDGE
            | theme::EDGE_ACTIVE
            | theme::LINE,
        ) => {
            push(out, "2");
        }
        Some(color) => match depth.nearest(color, false) {
            Color::Rgb(r, g, b) => {
                if !wrote {
                    out.push_str("\x1b[");
                    wrote = true;
                } else {
                    out.push(';');
                }
                let _ = write!(out, "38;2;{r};{g};{b}");
            }
            Color::Indexed(i) => {
                if !wrote {
                    out.push_str("\x1b[");
                    wrote = true;
                } else {
                    out.push(';');
                }
                let _ = write!(out, "38;5;{i}");
            }
            // The ground is the terminal's own here, and may be light. These can be read on both.
            Color::Red | Color::LightRed => push(out, "31"),
            Color::Green | Color::LightGreen => push(out, "32"),
            Color::Yellow | Color::LightYellow => push(out, "33"),
            Color::Blue | Color::LightBlue => push(out, "94"),
            Color::Magenta | Color::LightMagenta => push(out, "35"),
            Color::Cyan | Color::LightCyan => push(out, "36"),
            _ => {}
        },
    }
    wrote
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
    let mut out = BufWriter::with_capacity(64 * 1024, std::io::stdout().lock());
    serde_json::to_writer_pretty(&mut out, value)?;
    writeln!(out)?;
    out.flush()?;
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

pub fn short_id(id: &str) -> &str {
    id.char_indices().nth(8).map_or(id, |(end, _)| &id[..end])
}

pub fn campaigns(campaigns: &[CampaignSummary]) {
    let pen = Pen::stdout();
    let mut out = BufWriter::new(std::io::stdout().lock());
    if campaigns.is_empty() {
        let _ = writeln!(out, "There are no campaigns yet. `legatus` starts one.");
        let _ = out.flush();
        return;
    }
    let wide = if pen.is_terminal() { columns() } else { 160 };
    let title = wide.saturating_sub(2 + 10 + 12 + 14 + 5).max(16);
    let now = chrono::Utc::now();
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
        let line = Line::from(vec![
            sign,
            cell(short_id(&c.id), 10, theme::DIM),
            cell(&c.title, title - 2, theme::TEXT),
            Span::raw("  "),
            cell(formation_name(c.topology), 12, theme::SOFT),
            cell(&agents, 14, theme::SOFT),
            span(age((now - c.updated_at).num_seconds()), theme::DIM),
        ]);
        let _ = writeln!(out, "{}", pen.write(&line));
    }
    let _ = out.flush();
}

pub async fn muster(engine: &OrchestratorEngine, army: &Army, config: Option<&Path>) -> Result<()> {
    let statuses: Vec<ProviderStatus> = engine
        .router
        .provider_statuses()
        .into_iter()
        .map(|p| p.status)
        .collect();
    let versions = resolve_versions_async(&engine.store, army).await;
    render_muster(&engine.store, &engine.config, army, &statuses, &versions, config)
}

/// Synchronous `legatus muster`: uses cached binary versions so warm runs need no subprocesses
/// and no Tokio runtime, spawning a lightweight runtime only for uncached or changed binaries.
pub fn muster_sync(
    store: &Store,
    legatus_cfg: &LegatusConfig,
    army: &Army,
    statuses: &[ProviderStatus],
    config_path: Option<&Path>,
) -> Result<()> {
    let mut cache = feed::load_version_cache(store);
    let mut versions: Vec<Option<String>> = Vec::with_capacity(army.cohorts.len());
    let mut missing: Vec<(usize, String)> = Vec::new();

    for (idx, cohort) in army.cohorts.iter().enumerate() {
        let binary = cohort.binary.as_deref().filter(|b| {
            cohort.ready
                && cohort.kind != crate::config::ProviderKind::CustomCli
                && !b.contains('/')
                && !b.contains('\\')
        });
        let Some(binary) = binary else {
            versions.push(Some(String::new()));
            continue;
        };
        if let Some(hit) = feed::cached_version(&cache, binary) {
            versions.push(Some(hit));
        } else {
            versions.push(None);
            missing.push((idx, binary.to_string()));
        }
    }

    if !missing.is_empty() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let probed: Vec<(usize, String, Option<String>)> = rt.block_on(async {
            let handles: Vec<_> = missing
                .into_iter()
                .map(|(idx, binary)| {
                    tokio::spawn(async move {
                        let ver = feed::version(&binary).await;
                        (idx, binary, ver)
                    })
                })
                .collect();
            let mut out = Vec::with_capacity(handles.len());
            for h in handles {
                if let Ok(item) = h.await {
                    out.push(item);
                }
            }
            out
        });
        let mut updated = false;
        for (idx, binary, ver) in probed {
            let text = ver.unwrap_or_default();
            if !text.is_empty() && feed::record_cached_version(&mut cache, &binary, text.clone()) {
                updated = true;
            }
            versions[idx] = Some(text);
        }
        if updated {
            feed::save_version_cache(store, &cache);
        }
    }

    let final_versions: Vec<String> = versions.into_iter().map(Option::unwrap_or_default).collect();
    render_muster(store, legatus_cfg, army, statuses, &final_versions, config_path)
}

async fn resolve_versions_async(store: &Store, army: &Army) -> Vec<String> {
    let mut cache = feed::load_version_cache(store);
    let mut versions: Vec<Option<String>> = Vec::with_capacity(army.cohorts.len());
    let mut missing: Vec<(usize, String)> = Vec::new();

    for (idx, cohort) in army.cohorts.iter().enumerate() {
        let binary = cohort.binary.as_deref().filter(|b| {
            cohort.ready
                && cohort.kind != crate::config::ProviderKind::CustomCli
                && !b.contains('/')
                && !b.contains('\\')
        });
        let Some(binary) = binary else {
            versions.push(Some(String::new()));
            continue;
        };
        if let Some(hit) = feed::cached_version(&cache, binary) {
            versions.push(Some(hit));
        } else {
            versions.push(None);
            missing.push((idx, binary.to_string()));
        }
    }

    if !missing.is_empty() {
        let handles: Vec<_> = missing
            .into_iter()
            .map(|(idx, binary)| {
                tokio::spawn(async move {
                    let ver = feed::version(&binary).await;
                    (idx, binary, ver)
                })
            })
            .collect();
        let mut updated = false;
        for h in handles {
            if let Ok((idx, binary, ver)) = h.await {
                let text = ver.unwrap_or_default();
                if !text.is_empty()
                    && feed::record_cached_version(&mut cache, &binary, text.clone())
                {
                    updated = true;
                }
                versions[idx] = Some(text);
            }
        }
        if updated {
            feed::save_version_cache(store, &cache);
        }
    }
    versions.into_iter().map(Option::unwrap_or_default).collect()
}

fn render_muster(
    store: &Store,
    legatus_cfg: &LegatusConfig,
    army: &Army,
    statuses: &[ProviderStatus],
    versions: &[String],
    config: Option<&Path>,
) -> Result<()> {
    let pen = Pen::stdout();
    let cols = columns();
    let mut out = BufWriter::new(std::io::stdout().lock());
    let mut show = |spans: Vec<Span<'static>>| {
        let _ = writeln!(out, "{}", pen.write(&Line::from(spans)));
    };

    let paths: std::collections::HashMap<&str, &str> = statuses
        .iter()
        .map(|p| (p.name.as_str(), p.detail.as_str()))
        .collect();
    let names = army.cohorts.iter().map(|c| width(&c.name)).max().unwrap_or(0) + 2;
    let ids = army.cohorts.iter().map(|c| width(&c.id)).max().unwrap_or(0) + 2;
    show(vec![Span::styled("Cohorts", theme::bold(theme::TEXT))]);
    for (cohort, version) in army.cohorts.iter().zip(versions) {
        let (sign, note) = if cohort.ready {
            let path = paths.get(cohort.provider.as_str()).copied().unwrap_or("");
            (
                span("● ", cohort_color(Some(cohort))),
                short_path(path, cols.saturating_sub(names + ids + 16)),
            )
        } else {
            (span("○ ", theme::DIM), cohort.missing().to_string())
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

    let count = store.campaign_count()?;
    let settings = match config.map(Path::to_path_buf).or_else(LegatusConfig::find) {
        Some(path) => short_path(&path.display().to_string(), 80),
        None => "built in. `legatus init` writes a file to change them".into(),
    };
    let mut records = short_path(&legatus_cfg.storage.database_path, 80);
    records.push_str(&match count {
        1 => ", 1 campaign".to_string(),
        n => format!(", {n} campaigns"),
    });
    show(Vec::new());
    show(vec![span("Settings  ", theme::DIM), span(settings, theme::TEXT)]);
    show(vec![span("Records   ", theme::DIM), span(records, theme::TEXT)]);
    drop(show);
    if !army.cohorts.iter().any(|c| c.ready && c.is_agent()) {
        let _ = writeln!(out, "\nNo agent CLI was found. Install one first, such as Claude Code or Codex.");
        let _ = writeln!(out, "To look around before that, try `legatus drill`.");
    }
    let _ = out.flush();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortened_campaign_ids_keep_whole_characters() {
        assert_eq!(short_id("01234567-abcd"), "01234567");
        assert_eq!(short_id("week-12🚀-followup"), "week-12🚀");
        assert_eq!(short_id("short"), "short");
    }

    #[test]
    fn files_get_text_and_terminals_get_colour() {
        let line = Line::from(vec![span("✓ ", theme::GOOD), span("done", theme::TEXT), span("  now", theme::DIM)]);
        assert_eq!(Pen { depth: None }.write(&line), "✓ done  now");
        let full = Pen { depth: Some(Depth::Full) }.write(&line);
        assert_eq!(full, "\x1b[38;2;158;206;106m✓ \x1b[0mdone\x1b[2m  now\x1b[0m");
        assert_eq!(Pen { depth: Some(Depth::Basic) }.write(&line), "\x1b[32m✓ \x1b[0mdone\x1b[2m  now\x1b[0m");
    }
}
