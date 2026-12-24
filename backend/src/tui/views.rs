//! Grok Build (`xai-org/grok-build`) faithful TUI layout & visual chrome:
//! - Matte `#141414` (`BG_BASE`) full-frame background
//! - Welcome Hero Box: shimmering Braille emblem left + title, subtitle, 6-CLI pills & right-aligned shortcut menu right
//! - Grok Build Prompt Widget: rounded `#323237`/`#505058` box, `❯ Type a message...`, teal `legatus-6cli · auto` info line
//! - Grok Build Agent Dashboard: location header + state chips (`⠋ N working`, `◇ N idle`, `◆ N msgs`), `+ New Agent` actions row, `❙` 3-row agent list
//! - Grok Build Shortcuts Bar: bold `#c8c8c8` key + `#6c6c6c` lowercase action

use crate::models::{BoardAgentState, SwarmEventKind};
use crate::router::circuit_breaker::CircuitState;
use crate::tui::graph_widget::render_swarm_graph;
use crate::tui::state::{
    ActiveTab, GraphScope, Modal, NewBoardForm, TuiApp, WELCOME_MENU_ITEMS,
};
use crate::tui::theme::{
    HERO_LOGO_BRAILLE, Theme, anim_phase_secs, blend_color, glyphs, shine_opacity,
};
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Direction, Flex, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, BorderType, Borders, Clear, List, ListItem, Paragraph, Wrap},
};

pub fn draw(f: &mut Frame, app: &TuiApp) {
    let area = f.area();

    // Paint the entire frame with GrokNight's signature matte `#141414` base (mirrors `welcome::render` & `dashboard::render`).
    let base_fill = Block::default().style(Style::default().bg(Theme::BG_BASE));
    f.render_widget(base_fill, area);

    let h_margin = if area.width >= 80 { 2 } else { 1 };
    let content = Rect {
        x: area.x + h_margin,
        y: area.y,
        width: area.width.saturating_sub(h_margin * 2),
        height: area.height,
    };

    match app.tab {
        ActiveTab::Welcome => render_welcome_screen(f, content, app),
        ActiveTab::Dashboard => render_dashboard_screen(f, content, app),
        ActiveTab::Board => render_board_screen(f, content, app),
        ActiveTab::Graph => render_graph_screen(f, content, app),
    }

    match &app.modal {
        Modal::None => {}
        Modal::Help => render_help_modal(f, area),
        Modal::Enlist(form) => render_enlist_modal(f, area, form),
        Modal::NewBoard(form) => render_new_board_modal(f, area, form),
    }
}

// ---------------------------------------------------------------------------
// 1. Grok Build Welcome Screen (`welcome/mod.rs`, `hero_box.rs`, `logo.rs`, `menu.rs`, `prompt.rs`)
// ---------------------------------------------------------------------------

fn render_welcome_screen(f: &mut Frame, area: Rect, app: &TuiApp) {
    let slash_matches = app.matching_slash_commands();
    let slash_h = if slash_matches.is_empty() {
        0
    } else {
        (slash_matches.len().min(6) + 2) as u16
    };

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),       // top margin row (always preserved in Grok Build)
            Constraint::Length(1),       // location top bar `{branch} {cwd}`
            Constraint::Min(10),         // vertically centered Hero Box
            Constraint::Length(slash_h), // inline `/` command dropdown
            Constraint::Length(4),       // Grok Build prompt box (3) + model info line (1)
            Constraint::Length(1),       // Grok Build bottom shortcuts bar
        ])
        .split(area);

    render_location_top_bar(f, rows[1], app);
    render_welcome_hero_box(f, rows[2], app);

    if !slash_matches.is_empty() {
        render_slash_dropdown(f, rows[3], &slash_matches);
    }

    render_grok_prompt(f, rows[4], app);
    render_shortcuts_bar(
        f,
        rows[5],
        app,
        &[
            ("enter", "send"),
            ("tab", "complete"),
            ("↑/↓", "menu"),
            ("ctrl+a", "dashboard"),
            ("ctrl+g", "graph"),
            ("ctrl+d", "demo"),
            ("ctrl+q", "quit"),
        ],
    );
}

fn render_location_top_bar(f: &mut Frame, area: Rect, app: &TuiApp) {
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(60), Constraint::Percentage(40)])
        .split(area);

    let mut left = Vec::new();
    if let Some(branch) = &app.git_branch {
        left.push(Span::styled(
            format!("{} {branch} ", glyphs::BRANCH_ICON),
            Style::default()
                .fg(Theme::TEXT_PRIMARY)
                .add_modifier(Modifier::DIM),
        ));
    }
    left.push(Span::styled(
        app.cwd_display.clone(),
        Style::default().fg(Theme::GRAY_DIM),
    ));
    f.render_widget(Paragraph::new(Line::from(left)), cols[0]);

    // Right side: Grok Build style state chips (when boards exist) or 6-CLI ready indicator
    let right = build_status_chips_line(app).right_aligned();
    f.render_widget(Paragraph::new(right), cols[1]);
}

/// Exact Grok Build `hero_box.rs`: rounded `#3c3c41` bordered card, shimmering Braille emblem on left,
/// title + version + subtitle + 6-CLI pills + flush-left/flush-right menu on right!
fn render_welcome_hero_box(f: &mut Frame, area: Rect, app: &TuiApp) {
    let box_width = area.width.saturating_sub(4).min(98);
    let box_height = 14u16.min(area.height);

    let [_, centered_v, _] = Layout::vertical([
        Constraint::Min(0),
        Constraint::Length(box_height),
        Constraint::Min(0),
    ])
    .flex(Flex::Center)
    .areas(area);

    let [_, hero_rect, _] = Layout::horizontal([
        Constraint::Min(0),
        Constraint::Length(box_width),
        Constraint::Min(0),
    ])
    .flex(Flex::Center)
    .areas(centered_v);

    let hero_block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(Theme::SELECTION_BORDER))
        .style(Style::default().bg(Theme::BG_BASE));
    let inner = hero_block.inner(hero_rect);
    f.render_widget(hero_block, hero_rect);

    if inner.width < 46 || inner.height < 8 {
        // Compact fallback on narrow terminals
        render_hero_right_column(f, inner, app);
        return;
    }

    // Side-by-side 2-column layout inside Hero Box (`logo_width + padding | right column`)
    let inner_padded = Rect {
        x: inner.x + 2,
        y: inner.y + 1,
        width: inner.width.saturating_sub(4),
        height: inner.height.saturating_sub(2),
    };

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Length(18),
            Constraint::Length(3),
            Constraint::Min(26),
        ])
        .split(inner_padded);

    // Vertically center the 7-row shimmering Braille logo in left column
    let logo_h = HERO_LOGO_BRAILLE.len() as u16;
    let logo_y = cols[0].y + cols[0].height.saturating_sub(logo_h) / 2;
    let logo_area = Rect {
        x: cols[0].x,
        y: logo_y,
        width: cols[0].width,
        height: logo_h.min(cols[0].height),
    };
    render_shimmering_logo(f, logo_area);

    render_hero_right_column(f, cols[2], app);
}

/// Exact Grok Build `welcome/logo.rs` diagonal shimmer animation (`gray` -> `text_primary`).
fn render_shimmering_logo(f: &mut Frame, area: Rect) {
    let rows = HERO_LOGO_BRAILLE.len().max(1) as f32;
    let cols = HERO_LOGO_BRAILLE
        .iter()
        .map(|l| l.chars().count())
        .max()
        .unwrap_or(1)
        .max(1) as f32;
    let secs = anim_phase_secs();

    let lines: Vec<Line> = HERO_LOGO_BRAILLE
        .iter()
        .enumerate()
        .map(|(row, line)| {
            let mut spans: Vec<Span> = Vec::new();
            let mut run = String::new();
            let mut run_color: Option<Color> = None;

            for (col, ch) in line.chars().enumerate() {
                let diag = (col as f32 + (rows - 1.0 - row as f32)) / (cols + rows);
                let color = blend_color(
                    Theme::GRAY,
                    Theme::TEXT_PRIMARY,
                    shine_opacity(diag, secs),
                );
                if run_color != Some(color) {
                    if let Some(prev) = run_color {
                        spans.push(Span::styled(
                            std::mem::take(&mut run),
                            Style::default().fg(prev),
                        ));
                    }
                    run_color = Some(color);
                }
                run.push(ch);
            }
            if let Some(prev) = run_color {
                spans.push(Span::styled(run, Style::default().fg(prev)));
            }
            Line::from(spans).alignment(Alignment::Center)
        })
        .collect();

    f.render_widget(Paragraph::new(lines), area);
}

fn render_hero_right_column(f: &mut Frame, area: Rect, app: &TuiApp) {
    let mut lines: Vec<Line> = Vec::new();

    // Row 0: Title + version (exact Grok Build style)
    lines.push(Line::from(vec![
        Span::styled(
            "Legatus",
            Style::default()
                .fg(Theme::TEXT_PRIMARY)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("  v{}", env!("CARGO_PKG_VERSION")),
            Style::default().fg(Theme::GRAY),
        ),
    ]));

    // Row 1: Exact Grok Build subtitle cadence
    lines.push(Line::from(Span::styled(
        "Thanks for trying Legatus, orchestrate agent swarms with /swarm!",
        Style::default().fg(Theme::GRAY),
    )));

    // Row 2: Clean 6-CLI status row
    let mut cli_spans: Vec<Span> = Vec::new();
    for (idx, (prov_id, label)) in [
        ("grok-cli", "grok"),
        ("codex-cli", "codex"),
        ("claude-cli", "claude"),
        ("agy-cli", "agy"),
        ("muse-cli", "muse"),
        ("hermes-cli", "hermes"),
    ]
    .iter()
    .enumerate()
    {
        if idx > 0 {
            cli_spans.push(Span::raw("  "));
        }
        let ready = app
            .providers
            .iter()
            .any(|p| p.status.name == *prov_id && p.status.enabled && p.status.ready);
        let col = if ready {
            Theme::cli_color(prov_id)
        } else {
            Theme::GRAY_DIM
        };
        let glyph = if ready {
            glyphs::DIAMOND_FILLED
        } else {
            glyphs::DIAMOND_HOLLOW
        };
        cli_spans.push(Span::styled(format!("{glyph} "), Style::default().fg(col)));
        cli_spans.push(Span::styled(
            *label,
            Style::default().fg(if ready {
                Theme::TEXT_SECONDARY
            } else {
                Theme::GRAY_DIM
            }),
        ));
    }
    lines.push(Line::from(cli_spans));
    lines.push(Line::from("")); // gap before menu

    // Menu rows (`welcome/menu.rs` style: bold label flush-left, gray_bright shortcut flush-right, #242424 highlight)
    let menu_w = area.width.min(54) as usize;
    for (i, (key, label)) in WELCOME_MENU_ITEMS.iter().enumerate() {
        let is_sel = i == app.welcome_menu_idx;
        let bg = if is_sel {
            Theme::BG_HIGHLIGHT
        } else {
            Theme::BG_BASE
        };
        let gap = menu_w.saturating_sub(label.len() + key.len()).max(2);
        lines.push(Line::from(vec![
            Span::styled(
                (*label).to_string(),
                Style::default()
                    .fg(Theme::TEXT_PRIMARY)
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" ".repeat(gap), Style::default().bg(bg)),
            Span::styled(
                (*key).to_string(),
                Style::default().fg(Theme::GRAY_BRIGHT).bg(bg),
            ),
        ]));
    }

    f.render_widget(Paragraph::new(lines), area);
}

// ---------------------------------------------------------------------------
// 2. Grok Build Agent Dashboard (`dashboard/chrome.rs` + `dashboard/render.rs`)
// ---------------------------------------------------------------------------

fn render_dashboard_screen(f: &mut Frame, area: Rect, app: &TuiApp) {
    let slash_matches = app.matching_slash_commands();
    let slash_h = if slash_matches.is_empty() {
        0
    } else {
        (slash_matches.len().min(6) + 2) as u16
    };

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),       // top margin
            Constraint::Length(1),       // dashboard header: location + state chips
            Constraint::Length(1),       // spacer
            Constraint::Length(1),       // primary actions row (`+ New Agent`, `Open Board`, `Swarm Graph`)
            Constraint::Length(1),       // hairline divider
            Constraint::Min(8),          // 3-row agent list with `❙` left selection bar + CLI fleet strip
            Constraint::Length(slash_h), // inline `/` dropdown
            Constraint::Length(4),       // Grok Build prompt box + info line
            Constraint::Length(1),       // bottom shortcuts bar
        ])
        .split(area);

    render_location_top_bar(f, rows[1], app);

    // Exact Grok Build primary actions row (`dashboard/chrome.rs`)
    let actions_line = Line::from(vec![
        Span::styled(
            "+ New Agent",
            Style::default()
                .fg(Theme::ACCENT_SUCCESS)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" ctrl+e", Style::default().fg(Theme::GRAY_DIM)),
        Span::styled("    New Swarm", Style::default().fg(Theme::TEXT_SECONDARY)),
        Span::styled(" ctrl+n", Style::default().fg(Theme::GRAY_DIM)),
        Span::styled("    Open Board", Style::default().fg(Theme::TEXT_SECONDARY)),
        Span::styled(" /board", Style::default().fg(Theme::GRAY_DIM)),
        Span::styled("    Swarm Graph", Style::default().fg(Theme::TEXT_SECONDARY)),
        Span::styled(" ctrl+g", Style::default().fg(Theme::GRAY_DIM)),
        Span::styled("    Demo Swarm", Style::default().fg(Theme::TEXT_SECONDARY)),
        Span::styled(" ctrl+d", Style::default().fg(Theme::GRAY_DIM)),
    ]);
    f.render_widget(Paragraph::new(actions_line), rows[3]);

    let rule = "─".repeat(rows[4].width as usize);
    f.render_widget(
        Paragraph::new(Span::styled(rule, Style::default().fg(Theme::HOVER_BORDER))),
        rows[4],
    );

    // Main body: Active Board Agent Rows (left 66%) + 6-CLI Fleet & Boards (right 34%)
    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage(65),
            Constraint::Length(2),
            Constraint::Percentage(35),
        ])
        .split(rows[5]);

    render_dashboard_agent_rows(f, cols[0], app);
    render_dashboard_fleet_column(f, cols[2], app);

    if !slash_matches.is_empty() {
        render_slash_dropdown(f, rows[6], &slash_matches);
    }

    render_grok_prompt(f, rows[7], app);
    render_shortcuts_bar(
        f,
        rows[8],
        app,
        &[
            ("enter", "open board"),
            ("↑/↓", "nav"),
            ("ctrl+e", "new agent"),
            ("ctrl+b", "next board"),
            ("ctrl+g", "graph"),
            ("ctrl+q", "quit"),
        ],
    );
}

/// Exact Grok Build `dashboard/render.rs` 3-line row cards with left `❙` selection bar!
fn render_dashboard_agent_rows(f: &mut Frame, area: Rect, app: &TuiApp) {
    let Some(detail) = &app.active_board else {
        let empty = Paragraph::new(vec![
            Line::from(""),
            Line::from(Span::styled(
                "  No active agents yet.",
                Style::default().fg(Theme::TEXT_SECONDARY),
            )),
            Line::from(Span::styled(
                "  Press ctrl+n for a 6-CLI swarm, ctrl+d for a demo, or type a message below.",
                Style::default().fg(Theme::GRAY),
            )),
        ]);
        f.render_widget(empty, area);
        return;
    };

    let mut lines: Vec<Line> = Vec::new();
    lines.push(Line::from(vec![
        Span::styled(
            format!("{} ", detail.board.name),
            Style::default()
                .fg(Theme::TEXT_PRIMARY)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(
                "{} · {} ({} msgs)",
                detail.board.department,
                detail.board.status.as_str(),
                detail.board.message_count
            ),
            Style::default().fg(Theme::GRAY),
        ),
    ]));
    lines.push(Line::from(""));

    for (i, a) in detail.agents.iter().enumerate() {
        let is_sel = i == app.selected_agent_idx;
        let bg = if is_sel {
            Theme::BG_HIGHLIGHT
        } else {
            Theme::BG_BASE
        };
        let bar = if is_sel {
            Span::styled(
                format!("{} ", glyphs::SELECTION_BAR),
                Style::default().fg(Theme::ACCENT_RUNNING).bg(bg),
            )
        } else {
            Span::styled("  ", Style::default().bg(bg))
        };

        let prov = a.last_provider.as_deref().unwrap_or(&a.route);
        let (state_glyph, state_col) = match a.state {
            BoardAgentState::Working => (glyphs::spinner(app.tick), Theme::ACCENT_RUNNING),
            BoardAgentState::Waiting => (glyphs::DIAMOND_HOLLOW, Theme::GRAY_DIM),
            BoardAgentState::Paused => (glyphs::DIAMOND_FILLED, Theme::WARNING),
            BoardAgentState::Stopped => (glyphs::BALLOT_X, Theme::ACCENT_ERROR),
        };

        // Row 1: selection bar + state glyph + @handle + teal CLI tag + tokens/cost
        lines.push(Line::from(vec![
            bar.clone(),
            Span::styled(format!("{state_glyph} "), Style::default().fg(state_col).bg(bg)),
            Span::styled(
                format!("@{}", a.handle),
                Style::default()
                    .fg(Theme::TEXT_PRIMARY)
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("  {}", Theme::cli_short_name(prov)),
                Style::default().fg(Theme::ACCENT_MODEL).bg(bg),
            ),
            Span::styled(
                format!(" · {}", a.role),
                Style::default().fg(Theme::GRAY).bg(bg),
            ),
            Span::styled(
                format!(
                    "   {} {}  ·  {} sent / {} recv",
                    glyphs::TOKEN_ARROW,
                    a.usage.total_tokens(),
                    a.messages_sent,
                    a.messages_received
                ),
                Style::default().fg(Theme::GRAY_DIM).bg(bg),
            ),
        ]));

        // Row 2: secondary line (latest posted preview or sleeping status)
        let preview = detail
            .messages
            .iter()
            .rev()
            .find(|m| m.sender == a.handle)
            .map(|m| truncate_line(&m.content, 68))
            .unwrap_or_else(|| match a.state {
                BoardAgentState::Working => "working on turn…".to_string(),
                BoardAgentState::Waiting => "idle · mention @handle to wake".to_string(),
                BoardAgentState::Paused => "paused".to_string(),
                BoardAgentState::Stopped => "stopped".to_string(),
            });
        lines.push(Line::from(vec![
            bar,
            Span::styled("  ", Style::default().bg(bg)),
            Span::styled(preview, Style::default().fg(Theme::GRAY).bg(bg)),
        ]));

        // Row 3: 1-row breathing gap (`ROW_HEIGHT = 3` in Grok Build)
        lines.push(Line::from(""));
    }

    f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
}

fn render_dashboard_fleet_column(f: &mut Frame, area: Rect, app: &TuiApp) {
    let mut lines: Vec<Line> = Vec::new();
    lines.push(Line::from(Span::styled(
        "CLI Fleet",
        Style::default()
            .fg(Theme::TEXT_SECONDARY)
            .add_modifier(Modifier::BOLD),
    )));
    lines.push(Line::from(""));

    for prov_id in [
        "grok-cli",
        "codex-cli",
        "claude-cli",
        "agy-cli",
        "muse-cli",
        "hermes-cli",
        "mock",
    ] {
        if let Some(p) = app.providers.iter().find(|p| p.status.name == prov_id) {
            let ready = p.status.enabled && p.status.ready;
            let dot_col = if p.in_flight > 0 {
                Theme::ACCENT_RUNNING
            } else if ready {
                Theme::ACCENT_SUCCESS
            } else {
                Theme::GRAY_DIM
            };
            let glyph = if p.in_flight > 0 {
                glyphs::spinner(app.tick)
            } else if ready {
                glyphs::DIAMOND_FILLED
            } else {
                glyphs::DIAMOND_HOLLOW
            };
            let circuit_tag = match p.circuit.state {
                CircuitState::Closed => "",
                CircuitState::HalfOpen => " half-open",
                CircuitState::Open => " open",
            };
            lines.push(Line::from(vec![
                Span::styled(format!("{glyph} "), Style::default().fg(dot_col)),
                Span::styled(
                    format!("{:<12}", p.status.name),
                    Style::default().fg(if ready {
                        Theme::TEXT_PRIMARY
                    } else {
                        Theme::GRAY_DIM
                    }),
                ),
                Span::styled(
                    format!("{}/{}", p.in_flight, p.status.max_concurrency),
                    Style::default().fg(Theme::GRAY),
                ),
                Span::styled(circuit_tag, Style::default().fg(Theme::ACCENT_ERROR)),
            ]));
        }
    }

    if !app.boards.is_empty() {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "Boards (ctrl+b)",
            Style::default()
                .fg(Theme::TEXT_SECONDARY)
                .add_modifier(Modifier::BOLD),
        )));
        lines.push(Line::from(""));
        for (i, b) in app.boards.iter().take(6).enumerate() {
            let active = i == app.active_board_idx;
            lines.push(Line::from(vec![
                Span::styled(
                    if active {
                        format!("{} ", glyphs::SELECTION_BAR)
                    } else {
                        "  ".to_string()
                    },
                    Style::default().fg(Theme::ACCENT_RUNNING),
                ),
                Span::styled(
                    b.name.clone(),
                    Style::default()
                        .fg(if active {
                            Theme::TEXT_PRIMARY
                        } else {
                            Theme::GRAY
                        })
                        .add_modifier(if active {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        }),
                ),
                Span::styled(
                    format!(" · {}", b.message_count),
                    Style::default().fg(Theme::GRAY_DIM),
                ),
            ]));
        }
    }

    f.render_widget(Paragraph::new(lines), area);
}

// ---------------------------------------------------------------------------
// 3. Grok Build Board Conversation View (Clean 2-pane matte charcoal pager)
// ---------------------------------------------------------------------------

fn render_board_screen(f: &mut Frame, area: Rect, app: &TuiApp) {
    let slash_matches = app.matching_slash_commands();
    let slash_h = if slash_matches.is_empty() {
        0
    } else {
        (slash_matches.len().min(6) + 2) as u16
    };

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),       // top margin
            Constraint::Length(1),       // location + state chips bar
            Constraint::Length(1),       // hairline divider
            Constraint::Min(8),          // slim agent rail + spacious message transcript
            Constraint::Length(slash_h), // inline `/` dropdown
            Constraint::Length(4),       // Grok Build prompt box + info line
            Constraint::Length(1),       // bottom shortcuts bar
        ])
        .split(area);

    render_location_top_bar(f, rows[1], app);
    let rule = "─".repeat(rows[2].width as usize);
    f.render_widget(
        Paragraph::new(Span::styled(rule, Style::default().fg(Theme::HOVER_BORDER))),
        rows[2],
    );

    if let Some(detail) = &app.active_board {
        let rail_w = (rows[3].width / 4).clamp(20, 26);
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length(rail_w),
                Constraint::Length(1),
                Constraint::Min(30),
            ])
            .split(rows[3]);

        // Left borderless `#111111` matte agent rail
        let mut rail_lines: Vec<Line> = Vec::new();
        rail_lines.push(Line::from(vec![
            Span::styled(
                format!(" {} ", detail.board.name),
                Style::default()
                    .fg(Theme::TEXT_PRIMARY)
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
        rail_lines.push(Line::from(Span::styled(
            format!(" {} · {}", detail.board.department, detail.board.status.as_str()),
            Style::default().fg(Theme::GRAY_DIM),
        )));
        rail_lines.push(Line::from(""));

        for (i, a) in detail.agents.iter().enumerate() {
            let is_sel = i == app.selected_agent_idx;
            let bg = if is_sel {
                Theme::BG_HIGHLIGHT
            } else {
                Theme::BG_STORM_DARK
            };
            let prov = a.last_provider.as_deref().unwrap_or(&a.route);
            let (glyph, gcol) = match a.state {
                BoardAgentState::Working => (glyphs::spinner(app.tick), Theme::ACCENT_RUNNING),
                BoardAgentState::Waiting => (glyphs::DIAMOND_HOLLOW, Theme::GRAY_DIM),
                BoardAgentState::Paused => (glyphs::DIAMOND_FILLED, Theme::WARNING),
                BoardAgentState::Stopped => (glyphs::BALLOT_X, Theme::ACCENT_ERROR),
            };
            rail_lines.push(Line::from(vec![
                Span::styled(
                    if is_sel {
                        format!("{} ", glyphs::SELECTION_BAR)
                    } else {
                        "  ".to_string()
                    },
                    Style::default().fg(Theme::ACCENT_RUNNING).bg(bg),
                ),
                Span::styled(format!("{glyph} "), Style::default().fg(gcol).bg(bg)),
                Span::styled(
                    format!("@{}", a.handle),
                    Style::default()
                        .fg(if is_sel {
                            Theme::TEXT_PRIMARY
                        } else {
                            Theme::TEXT_SECONDARY
                        })
                        .bg(bg),
                ),
            ]));
            rail_lines.push(Line::from(vec![
                Span::styled("    ", Style::default().bg(bg)),
                Span::styled(
                    format!("{} · {}↑", Theme::cli_short_name(prov), a.messages_sent),
                    Style::default().fg(Theme::GRAY_DIM).bg(bg),
                ),
            ]));
        }

        let rail = Paragraph::new(rail_lines)
            .style(Style::default().bg(Theme::BG_STORM_DARK));
        f.render_widget(rail, cols[0]);

        // Right spacious Grok Build conversation transcript
        render_conversation_transcript(f, cols[2], app);
    } else {
        render_welcome_hero_box(f, rows[3], app);
    }

    if !slash_matches.is_empty() {
        render_slash_dropdown(f, rows[4], &slash_matches);
    }

    render_grok_prompt(f, rows[5], app);
    render_shortcuts_bar(
        f,
        rows[6],
        app,
        &[
            ("enter", "send"),
            ("tab", "complete"),
            ("ctrl+a", "dashboard"),
            ("ctrl+g", "graph"),
            ("ctrl+b", "next board"),
            ("ctrl+p", "pause"),
            ("ctrl+q", "quit"),
        ],
    );
}

fn render_conversation_transcript(f: &mut Frame, area: Rect, app: &TuiApp) {
    let Some(detail) = &app.active_board else {
        return;
    };

    let mut lines: Vec<Line> = Vec::new();
    if !detail.board.goal.is_empty() {
        lines.push(Line::from(vec![
            Span::styled("  goal  ", Style::default().fg(Theme::GRAY_DIM)),
            Span::styled(
                detail.board.goal.clone(),
                Style::default().fg(Theme::TEXT_SECONDARY),
            ),
        ]));
        lines.push(Line::from(""));
    }

    for m in &detail.messages {
        let is_human = m.sender_kind == "human";
        let prov = m.provider.as_deref().unwrap_or("mock");

        let mut hdr = if is_human {
            vec![
                Span::styled(
                    format!("  {}", glyphs::PROMPT_ARROW),
                    Style::default().fg(Theme::ACCENT_USER),
                ),
                Span::styled(
                    "you",
                    Style::default()
                        .fg(Theme::TEXT_PRIMARY)
                        .add_modifier(Modifier::BOLD),
                ),
            ]
        } else {
            let col = Theme::cli_color(prov);
            vec![
                Span::styled(
                    format!("  {} ", glyphs::DIAMOND_FILLED),
                    Style::default().fg(col),
                ),
                Span::styled(
                    format!("@{}", m.sender),
                    Style::default()
                        .fg(Theme::TEXT_PRIMARY)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("  {}", Theme::cli_short_name(prov)),
                    Style::default().fg(Theme::ACCENT_MODEL),
                ),
            ]
        };

        hdr.push(Span::styled(
            format!("  {}", m.created_at.format("%H:%M:%S")),
            Style::default().fg(Theme::GRAY_DIM),
        ));
        lines.push(Line::from(hdr));

        for raw_line in m.content.lines() {
            lines.push(highlight_mentions_line(raw_line));
        }
        lines.push(Line::from(""));
    }

    // Live inline working status (exact Grok Build spinner in `#bb9af7` Magenta)
    for a in detail
        .agents
        .iter()
        .filter(|a| a.state == BoardAgentState::Working)
    {
        let prov = a.last_provider.as_deref().unwrap_or(&a.route);
        lines.push(Line::from(vec![
            Span::styled(
                format!("  {} ", glyphs::spinner(app.tick)),
                Style::default().fg(Theme::ACCENT_RUNNING),
            ),
            Span::styled(
                format!("@{} ", a.handle),
                Style::default()
                    .fg(Theme::TEXT_PRIMARY)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("working ({})…", Theme::cli_short_name(prov)),
                Style::default().fg(Theme::GRAY),
            ),
        ]));
        if let Some(stream) = app.agent_streams.get(&a.handle)
            && let Some(last) = stream.back()
        {
            lines.push(Line::from(Span::styled(
                format!("    {}", truncate_line(last, 88)),
                Style::default().fg(Theme::ACCENT_TOOL),
            )));
        }
    }

    if let Some(tool) = app
        .recent_activity
        .iter()
        .rev()
        .find(|e| matches!(e.kind, SwarmEventKind::AgentToolUse))
    {
        lines.push(Line::from(vec![
            Span::styled("  ↳ ", Style::default().fg(Theme::ACCENT_TOOL)),
            Span::styled(
                format!("@{}: {}", tool.agent, tool.text),
                Style::default().fg(Theme::GRAY),
            ),
        ]));
    }

    if detail.messages.is_empty() {
        lines.push(Line::from(Span::styled(
            "  Ready. Type a message below — mention @grok, @codex, @claude, @agy, @muse, or @hermes.",
            Style::default().fg(Theme::GRAY),
        )));
    }

    let inner_height = area.height as usize;
    let max_scroll = lines.len().saturating_sub(inner_height) as u16;
    let scroll_y = if app.follow_tail {
        max_scroll
    } else {
        app.board_scroll_offset.min(max_scroll)
    };

    f.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((scroll_y, 0)),
        area,
    );
}

fn highlight_mentions_line(raw: &str) -> Line<'static> {
    let mut spans: Vec<Span<'static>> = vec![Span::raw("    ")];
    for (idx, word) in raw.split(' ').enumerate() {
        if idx > 0 {
            spans.push(Span::raw(" "));
        }
        if word.starts_with('@') && word.len() > 1 {
            spans.push(Span::styled(
                word.to_string(),
                Style::default()
                    .fg(Theme::BLUE)
                    .add_modifier(Modifier::BOLD),
            ));
        } else {
            spans.push(Span::styled(
                word.to_string(),
                Style::default().fg(Theme::TEXT_SECONDARY),
            ));
        }
    }
    Line::from(spans)
}

// ---------------------------------------------------------------------------
// 4. Swarm Graph Screen (Braille Graph + Grok Build Prompt & Shortcuts)
// ---------------------------------------------------------------------------

fn render_graph_screen(f: &mut Frame, area: Rect, app: &TuiApp) {
    let slash_matches = app.matching_slash_commands();
    let slash_h = if slash_matches.is_empty() {
        0
    } else {
        (slash_matches.len().min(6) + 2) as u16
    };

    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),       // top margin
            Constraint::Length(1),       // location + state chips
            Constraint::Min(10),         // full Braille graph
            Constraint::Length(1),       // top pathways summary line
            Constraint::Length(slash_h), // inline `/` dropdown
            Constraint::Length(4),       // Grok Build prompt box + info line
            Constraint::Length(1),       // bottom shortcuts bar
        ])
        .split(area);

    render_location_top_bar(f, rows[1], app);

    let graph_ref = match app.graph_scope {
        GraphScope::ActiveBoard => app.graph_board.as_ref(),
        GraphScope::GlobalGalaxy => app.graph_global.as_ref(),
    };
    let selected_handle = app
        .active_board
        .as_ref()
        .and_then(|d| d.agents.get(app.selected_agent_idx))
        .map(|a| a.handle.as_str());

    render_swarm_graph(
        f,
        rows[2],
        graph_ref,
        app.graph_scope,
        &app.pulses,
        app.tick,
        selected_handle,
    );

    // Compact 1-line pathway summary
    let summary = if let Some(g) = graph_ref {
        let mut edges = g.edges.clone();
        edges.sort_by_key(|e| std::cmp::Reverse(e.weight));
        let mut spans = vec![Span::styled(
            format!(
                " {} boards · {} agents · {} msgs   ",
                g.totals.total_boards, g.totals.total_agents, g.totals.total_messages
            ),
            Style::default().fg(Theme::GRAY),
        )];
        for (i, e) in edges.iter().take(4).enumerate() {
            if i > 0 {
                spans.push(Span::styled("  ·  ", Style::default().fg(Theme::GRAY_DIM)));
            }
            spans.push(Span::styled(
                format!("@{}", e.source),
                Style::default().fg(Theme::TEXT_SECONDARY),
            ));
            spans.push(Span::styled(" → ", Style::default().fg(Theme::BLUE)));
            spans.push(Span::styled(
                format!("@{}", e.target),
                Style::default().fg(Theme::MAGENTA),
            ));
            spans.push(Span::styled(
                format!(" ({})", e.weight),
                Style::default().fg(Theme::GRAY_DIM),
            ));
        }
        Line::from(spans)
    } else {
        Line::from(Span::styled(
            "  Run /demo or /swarm <goal> to populate the live graph",
            Style::default().fg(Theme::GRAY),
        ))
    };
    f.render_widget(Paragraph::new(summary), rows[3]);

    if !slash_matches.is_empty() {
        render_slash_dropdown(f, rows[4], &slash_matches);
    }

    render_grok_prompt(f, rows[5], app);
    render_shortcuts_bar(
        f,
        rows[6],
        app,
        &[
            ("ctrl+g", "galaxy/board"),
            ("ctrl+a", "dashboard"),
            ("ctrl+b", "next board"),
            ("enter", "send"),
            ("ctrl+q", "quit"),
        ],
    );
}

// ---------------------------------------------------------------------------
// Shared Exact Grok Build Chrome Components
// ---------------------------------------------------------------------------

/// Right-aligned state chips verbatim from `dashboard/chrome.rs` (`⠋ N working`, `◇ N idle`, `◆ N msgs`).
fn build_status_chips_line(app: &TuiApp) -> Line<'static> {
    let (working, idle, msgs) = if let Some(detail) = &app.active_board {
        let w = detail
            .agents
            .iter()
            .filter(|a| a.state == BoardAgentState::Working)
            .count();
        let idl = detail
            .agents
            .iter()
            .filter(|a| a.state == BoardAgentState::Waiting)
            .count();
        (w, idl, detail.board.message_count)
    } else {
        (0, 0, 0)
    };

    let mut spans: Vec<Span<'static>> = Vec::new();
    if working > 0 {
        spans.push(Span::styled(
            glyphs::spinner(app.tick),
            Style::default().fg(Theme::ACCENT_RUNNING),
        ));
        spans.push(Span::styled(
            format!(" {working} working  "),
            Style::default().fg(Theme::GRAY),
        ));
    }
    if idle > 0 {
        spans.push(Span::styled(
            glyphs::DIAMOND_HOLLOW,
            Style::default().fg(Theme::GRAY_DIM),
        ));
        spans.push(Span::styled(
            format!(" {idle} idle  "),
            Style::default().fg(Theme::GRAY),
        ));
    }
    if msgs > 0 {
        spans.push(Span::styled(
            glyphs::DIAMOND_FILLED,
            Style::default().fg(Theme::ACCENT_SUCCESS),
        ));
        spans.push(Span::styled(
            format!(" {msgs} msgs"),
            Style::default().fg(Theme::GRAY),
        ));
    }

    if spans.is_empty() {
        let ready = app
            .providers
            .iter()
            .filter(|p| {
                p.status.is_cli_agent
                    && p.status.enabled
                    && p.status.ready
                    && !p.status.name.ends_with("-opus")
                    && !p.status.name.ends_with("-high")
            })
            .count();
        spans.push(Span::styled(
            glyphs::DIAMOND_FILLED,
            Style::default().fg(Theme::ACCENT_SUCCESS),
        ));
        spans.push(Span::styled(
            format!(" {ready} CLIs ready"),
            Style::default().fg(Theme::GRAY),
        ));
    }

    Line::from(spans)
}

/// Exact Grok Build `PromptWidget` + `PromptInfo` line:
/// - Rounded `#323237` / `#505058` box, `❯ Type a message...`
/// - Subtle info row directly underneath: `legatus-6cli · auto` (`accent_model` teal + `gray`).
fn render_grok_prompt(f: &mut Frame, area: Rect, app: &TuiApp) {
    let rows = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(3), Constraint::Length(1)])
        .split(area);

    let active_border = if app.composer_input.is_empty() {
        Theme::PROMPT_BORDER
    } else {
        Theme::PROMPT_BORDER_ACTIVE
    };

    let line = if app.composer_input.is_empty() {
        Line::from(vec![
            Span::styled(
                format!(" {}", glyphs::PROMPT_ARROW),
                Style::default().fg(Theme::TEXT_PRIMARY),
            ),
            Span::styled("Type a message...", Style::default().fg(Theme::GRAY)),
        ])
    } else {
        Line::from(vec![
            Span::styled(
                format!(" {}", glyphs::PROMPT_ARROW),
                Style::default().fg(Theme::TEXT_PRIMARY),
            ),
            Span::styled(
                app.composer_input.clone(),
                Style::default().fg(Theme::TEXT_PRIMARY),
            ),
            Span::styled("▎", Style::default().fg(Theme::YELLOW)),
        ])
    };

    let box_widget = Paragraph::new(line)
        .style(Style::default().bg(Theme::BG_BASE))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(active_border))
                .style(Style::default().bg(Theme::BG_BASE)),
        );
    f.render_widget(box_widget, rows[0]);

    // Grok Build `PromptInfo` line directly below the box (`grok-3 · auto` pattern!)
    let info_line = if let Some(banner) = app.active_banner() {
        Line::from(vec![
            Span::styled("  ", Style::default()),
            Span::styled(
                format!("{} ", glyphs::DIAMOND_FILLED),
                Style::default().fg(Theme::ACCENT_SYSTEM),
            ),
            Span::styled(banner, Style::default().fg(Theme::TEXT_SECONDARY)),
        ])
    } else {
        Line::from(vec![
            Span::styled("  legatus-6cli", Style::default().fg(Theme::ACCENT_MODEL)),
            Span::styled(
                " · auto · grok · codex · claude · agy · muse · hermes",
                Style::default().fg(Theme::GRAY_DIM),
            ),
        ])
    };
    f.render_widget(Paragraph::new(info_line), rows[1]);
}

/// Exact Grok Build `shortcuts_bar.rs` bottom bar: bold `#c8c8c8` keys + `#6c6c6c` lowercase labels.
fn render_shortcuts_bar(
    f: &mut Frame,
    area: Rect,
    _app: &TuiApp,
    hints: &[(&str, &str)],
) {
    let mut spans: Vec<Span> = vec![Span::raw("  ")];
    for (i, (key, label)) in hints.iter().enumerate() {
        if i > 0 {
            spans.push(Span::raw("   "));
        }
        spans.push(Span::styled(
            (*key).to_string(),
            Style::default()
                .fg(Theme::ACCENT_USER)
                .add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::styled(
            format!(" {label}"),
            Style::default().fg(Theme::GRAY),
        ));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn render_slash_dropdown(
    f: &mut Frame,
    area: Rect,
    matches: &[(&'static str, &'static str)],
) {
    let items: Vec<ListItem> = matches
        .iter()
        .take(6)
        .enumerate()
        .map(|(i, (cmd, desc))| {
            let bg = if i == 0 {
                Theme::BG_HIGHLIGHT
            } else {
                Theme::BG_DARK
            };
            ListItem::new(Line::from(vec![
                Span::styled(
                    format!("  {cmd:<12} "),
                    Style::default()
                        .fg(Theme::TEXT_PRIMARY)
                        .bg(bg)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(*desc, Style::default().fg(Theme::GRAY).bg(bg)),
            ]))
            .style(Style::default().bg(bg))
        })
        .collect();

    let list = List::new(items)
        .style(Style::default().bg(Theme::BG_DARK))
        .block(
            Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(Theme::SELECTION_BORDER))
                .style(Style::default().bg(Theme::BG_DARK)),
        );
    f.render_widget(list, area);
}

fn render_enlist_modal(f: &mut Frame, area: Rect, form: &crate::tui::state::EnlistForm) {
    let popup = centered_rect(58, 46, area);
    f.render_widget(Clear, popup);

    let route = form.selected_route();
    let field_line = |idx: usize, label: &str, val: &str, col: Color| {
        let active = form.field == idx;
        let bg = if active {
            Theme::BG_HIGHLIGHT
        } else {
            Theme::BG_DARK
        };
        Line::from(vec![
            Span::styled(
                if active {
                    format!(" {} ", glyphs::SELECTION_BAR)
                } else {
                    "   ".to_string()
                },
                Style::default().fg(Theme::ACCENT_RUNNING).bg(bg),
            ),
            Span::styled(
                format!("{label:<11} "),
                Style::default().fg(Theme::GRAY).bg(bg),
            ),
            Span::styled(
                format!("{val}{}", if active { "▎" } else { "" }),
                Style::default().fg(col).bg(bg),
            ),
        ])
    };

    let lines = vec![
        Line::from(""),
        field_line(0, "Handle @", &form.handle, Theme::TEXT_PRIMARY),
        Line::from(""),
        field_line(1, "Role", &form.role, Theme::TEXT_SECONDARY),
        Line::from(""),
        field_line(2, "CLI", &format!("◀ {route} ▶"), Theme::ACCENT_MODEL),
        Line::from(""),
        field_line(3, "Brief", &form.brief, Theme::TEXT_SECONDARY),
        Line::from(""),
        Line::from(Span::styled(
            "   tab next · ←/→ switch cli · enter enlist · esc cancel",
            Style::default().fg(Theme::GRAY),
        )),
    ];

    let modal = Paragraph::new(lines)
        .style(Style::default().bg(Theme::BG_DARK))
        .block(
            Block::default()
                .title(Span::styled(
                    " + New Agent ",
                    Style::default()
                        .fg(Theme::TEXT_PRIMARY)
                        .add_modifier(Modifier::BOLD),
                ))
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(Theme::PROMPT_BORDER_ACTIVE))
                .style(Style::default().bg(Theme::BG_DARK)),
        );
    f.render_widget(modal, popup);
}

fn render_new_board_modal(f: &mut Frame, area: Rect, form: &NewBoardForm) {
    let popup = centered_rect(64, 52, area);
    f.render_widget(Clear, popup);

    let field_line = |idx: usize, label: &str, val: &str, col: Color| {
        let active = form.field == idx;
        let bg = if active {
            Theme::BG_HIGHLIGHT
        } else {
            Theme::BG_DARK
        };
        Line::from(vec![
            Span::styled(
                if active {
                    format!(" {} ", glyphs::SELECTION_BAR)
                } else {
                    "   ".to_string()
                },
                Style::default().fg(Theme::ACCENT_RUNNING).bg(bg),
            ),
            Span::styled(
                format!("{label:<11} "),
                Style::default().fg(Theme::GRAY).bg(bg),
            ),
            Span::styled(
                format!("{val}{}", if active { "▎" } else { "" }),
                Style::default().fg(col).bg(bg),
            ),
        ])
    };

    let lines = vec![
        Line::from(""),
        field_line(0, "Name", &form.name, Theme::TEXT_PRIMARY),
        Line::from(""),
        field_line(
            1,
            "Department",
            &form.department,
            Theme::department_color(&form.department),
        ),
        Line::from(""),
        field_line(2, "Goal", &form.goal, Theme::TEXT_SECONDARY),
        Line::from(""),
        field_line(
            3,
            "Preset",
            &format!("◀ {} ▶", form.preset_label()),
            Theme::ACCENT_MODEL,
        ),
        Line::from(""),
        field_line(4, "Prompt", &form.initial_msg, Theme::TEXT_PRIMARY),
        Line::from(""),
        Line::from(Span::styled(
            "   tab next · ←/→ switch preset · enter start · esc cancel",
            Style::default().fg(Theme::GRAY),
        )),
    ];

    let modal = Paragraph::new(lines)
        .style(Style::default().bg(Theme::BG_DARK))
        .block(
            Block::default()
                .title(Span::styled(
                    " New Swarm ",
                    Style::default()
                        .fg(Theme::TEXT_PRIMARY)
                        .add_modifier(Modifier::BOLD),
                ))
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(Theme::PROMPT_BORDER_ACTIVE))
                .style(Style::default().bg(Theme::BG_DARK)),
        );
    f.render_widget(modal, popup);
}

fn render_help_modal(f: &mut Frame, area: Rect) {
    let popup = centered_rect(60, 56, area);
    f.render_widget(Clear, popup);

    let lines = vec![
        Line::from(""),
        Line::from(Span::styled(
            "  Legatus · Keyboard Shortcuts & Slash Commands",
            Style::default()
                .fg(Theme::TEXT_PRIMARY)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(""),
        Line::from("  /swarm <goal>       Start 6-CLI swarm (grok, codex, claude, agy, muse, hermes)"),
        Line::from("  /demo               Launch 3-department demo swarm ($0)"),
        Line::from("  /enlist <id> <cli>  Add agent to active board"),
        Line::from("  /dashboard          Open Agent Dashboard"),
        Line::from("  /graph · /galaxy    Open Braille Swarm Graph / Global Galaxy"),
        Line::from("  /pause · /stop      Pause or stop active board"),
        Line::from(""),
        Line::from("  ctrl+a              Agent dashboard"),
        Line::from("  ctrl+g              Swarm graph / toggle galaxy"),
        Line::from("  ctrl+n / ctrl+e     New swarm / enlist agent"),
        Line::from("  ctrl+b              Next board"),
        Line::from("  ctrl+d              Demo swarm ($0)"),
        Line::from("  tab                 Autocomplete /commands & @handles"),
        Line::from("  ctrl+q / ctrl+c     Quit"),
    ];

    let help = Paragraph::new(lines)
        .style(Style::default().bg(Theme::BG_DARK).fg(Theme::TEXT_SECONDARY))
        .block(
            Block::default()
                .title(Span::styled(
                    " Shortcuts [esc] ",
                    Style::default().fg(Theme::GRAY_BRIGHT),
                ))
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(Theme::SELECTION_BORDER))
                .style(Style::default().bg(Theme::BG_DARK)),
        );
    f.render_widget(help, popup);
}

fn truncate_line(s: &str, max_chars: usize) -> String {
    let first = s.lines().next().unwrap_or(s).trim();
    if first.chars().count() <= max_chars {
        first.to_string()
    } else {
        let mut out: String = first.chars().take(max_chars).collect();
        out.push('…');
        out
    }
}

fn centered_rect(percent_x: u16, percent_y: u16, r: Rect) -> Rect {
    let v = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(r);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(v[1])[1]
}
