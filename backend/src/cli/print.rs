//! Styled output for the ordinary terminal. The ground is whatever the user has chosen,
//! so plain text keeps the user's own colour, and only accents have one of ours.

use crate::army::{Army, formation_name};
use crate::config::{LegatusConfig, OLD_RECORDS, ProviderKind, project_of};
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
use std::time::Duration;

/// `println!` without the panic. When whoever reads the output has seen enough, as `head`
/// does, there is nothing left to do.
pub fn line(text: impl std::fmt::Display) {
    if let Err(error) = writeln!(std::io::stdout(), "{text}")
        && error.kind() == std::io::ErrorKind::BrokenPipe
    {
        std::process::exit(0);
    }
}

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

/// The list. A campaign from somewhere else than `here` says where.
pub fn campaigns(campaigns: &[CampaignSummary], here: &Path) {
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
            "partial" => span("! ", theme::WARN),
            "failed" => span("✗ ", theme::BAD),
            "cancelled" | "stopped" => span("○ ", theme::DIM),
            _ => span("● ", theme::DIM),
        };
        let agents = match (c.agents, c.working) {
            (1, 0) => "1 agent".to_string(),
            (n, 0) => format!("{n} agents"),
            (n, w) => format!("{w} of {n} busy"),
        };
        let elsewhere = c.working_dir.as_deref().map(Path::new).filter(|f| project_of(f) != project_of(here));
        let place = elsewhere.and_then(Path::file_name).map(|f| format!("  in {}", f.to_string_lossy())).unwrap_or_default();
        let name = format!("{}{place}", fit(&c.title, (title - 2).saturating_sub(width(&place)).max(12)));
        let line = Line::from(vec![
            sign,
            cell(short_id(&c.id), 10, theme::DIM),
            cell(&name, title - 2, theme::TEXT),
            Span::raw("  "),
            cell(formation_name(c.topology), 12, theme::SOFT),
            cell(&agents, 14, theme::SOFT),
            span(age((now - c.updated_at).num_seconds()), theme::DIM),
        ]);
        let _ = writeln!(out, "{}", pen.write(&line));
    }
    let _ = out.flush();
}

pub async fn muster(engine: &OrchestratorEngine, army: &Army, config: Option<&Path>, folder: &Path) -> Result<()> {
    let statuses: Vec<ProviderStatus> = engine
        .router
        .provider_statuses()
        .into_iter()
        .map(|p| p.status)
        .collect();
    let (versions, signed_in) = tokio::join!(resolve_versions_async(&engine.store, army), sign_ins(army));
    render_muster(&engine.store, &engine.config, army, &statuses, &versions, &signed_in, config, folder)
}

/// `legatus muster` without an engine. Versions are remembered, but whether you are signed in
/// is asked each time.
pub fn muster_sync(
    store: &Store,
    legatus_cfg: &LegatusConfig,
    army: &Army,
    statuses: &[ProviderStatus],
    config: Option<&Path>,
    folder: &Path,
) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let (versions, signed_in) =
        runtime.block_on(async { tokio::join!(resolve_versions_async(store, army), sign_ins(army)) });
    render_muster(store, legatus_cfg, army, statuses, &versions, &signed_in, config, folder)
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

#[allow(clippy::too_many_arguments)]
fn render_muster(
    store: &Store,
    legatus_cfg: &LegatusConfig,
    army: &Army,
    statuses: &[ProviderStatus],
    versions: &[String],
    signed_in: &SignIns,
    config: Option<&Path>,
    folder: &Path,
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
    let mut unsure = false;
    for (cohort, version) in army.cohorts.iter().zip(versions) {
        let known = signed_in.get(&cohort.id).copied().flatten();
        unsure |= cohort.ready && cohort.kind.is_cli() && known.is_none();
        let (sign, note) = if known == Some(false) {
            let login = if cohort.kind == ProviderKind::ClaudeCli { "claude auth login" } else { "codex login" };
            (span("! ", theme::WARN), format!("not signed in. Run `{login}`"))
        } else if cohort.ready {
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
    let settings = match config.map(Path::to_path_buf).or_else(|| LegatusConfig::find(folder)) {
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
    if unsure {
        show(Vec::new());
        show(vec![span("Only Claude Code and Codex can say whether you are signed in. The others are installed.", theme::DIM)]);
    }
    let old = folder.join(OLD_RECORDS);
    if old.is_file() && old.canonicalize().ok() != Path::new(&legatus_cfg.storage.database_path).canonicalize().ok() {
        show(Vec::new());
        show(vec![span(format!("This folder has records from an earlier version. To see them: legatus --db {OLD_RECORDS} campaigns"), theme::DIM)]);
    }
    drop(show);
    if !army.cohorts.iter().any(|c| c.ready && c.is_agent()) {
        let _ = writeln!(out, "\nNo agent CLI was found. Install one first, such as Claude Code or Codex.");
        let _ = writeln!(out, "To look around before that, try `legatus drill`.");
    }
    let _ = out.flush();
    Ok(())
}

type SignIns = std::collections::HashMap<String, Option<bool>>;

/// [`sign_ins`] for whoever has no runtime.
pub fn sign_ins_sync(army: &Army) -> Result<SignIns> {
    Ok(tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(sign_ins(army)))
}

/// Ask the CLIs that can tell whether you are signed in. `None` when one cannot, or when its
/// answer is not clear. Nothing but that is read from the answer.
pub async fn sign_ins(army: &Army) -> SignIns {
    let asked: Vec<_> = army
        .cohorts
        .iter()
        .filter(|c| c.ready)
        .map(|c| {
            let (id, kind, binary) = (c.id.clone(), c.kind, c.binary.clone().or(c.kind.default_binary().map(String::from)));
            tokio::spawn(async move { (id, signed_in(kind, binary).await) })
        })
        .collect();
    let mut known = std::collections::HashMap::new();
    for answer in asked {
        known.extend(answer.await.ok());
    }
    known
}

async fn signed_in(kind: ProviderKind, binary: Option<String>) -> Option<bool> {
    let args = match kind {
        ProviderKind::ClaudeCli => ["auth", "status"],
        ProviderKind::CodexCli => ["login", "status"],
        _ => return None,
    };
    let mut command = tokio::process::Command::new(binary?);
    command.args(args).stdin(std::process::Stdio::null()).kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(5), command.output()).await.ok()?.ok()?;
    let said = [output.stdout, output.stderr].map(|o| String::from_utf8_lossy(&o).to_lowercase()).concat();
    reads_as_signed_in(&said)
}

fn reads_as_signed_in(said: &str) -> Option<bool> {
    let said: String = said.chars().filter(|c| !c.is_whitespace() && *c != '"').collect();
    if said.contains("loggedin:false") || said.contains("notloggedin") {
        Some(false)
    } else if said.contains("loggedin:true") || said.contains("loggedin") {
        Some(true)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_clear_answer_counts_as_signed_in_or_out() {
        assert_eq!(reads_as_signed_in("{\n  \"loggedin\": false\n}"), Some(false));
        assert_eq!(reads_as_signed_in("{\"loggedin\": true}"), Some(true));
        assert_eq!(reads_as_signed_in("not logged in"), Some(false));
        assert_eq!(reads_as_signed_in("logged in using chatgpt"), Some(true));
        assert_eq!(reads_as_signed_in("unknown command: auth"), None);
    }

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
