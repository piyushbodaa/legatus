use crate::models::{BoardAgentState, SwarmGraph};
use crate::tui::state::{EdgePulse, GraphScope};
use crate::tui::theme::{Theme, glyphs};
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    symbols::Marker,
    text::{Line, Span},
    widgets::{
        Block, BorderType, Borders,
        canvas::{Canvas, Circle, Line as CanvasLine, Points},
    },
};
use std::collections::{BTreeMap, HashMap};
use std::f64::consts::TAU;

/// High-resolution Unicode Braille Swarm Graph styled in exact GrokNight (`groknight.rs`) colors:
/// matte `#141414` canvas, `#3c3c41` rounded hairline frame, and TokyoNight Night accents.
#[allow(clippy::too_many_arguments)]
pub fn render_swarm_graph(
    f: &mut Frame,
    area: Rect,
    graph: Option<&SwarmGraph>,
    scope: GraphScope,
    pulses: &[EdgePulse],
    tick: u64,
    selected_handle: Option<&str>,
) {
    let title_line = match scope {
        GraphScope::ActiveBoard => Line::from(vec![
            Span::styled(
                format!(" {} ", glyphs::DIAMOND_DOTTED),
                Style::default().fg(Theme::ACCENT_RUNNING),
            ),
            Span::styled(
                "Swarm Graph ",
                Style::default()
                    .fg(Theme::TEXT_PRIMARY)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("· ctrl+g galaxy ", Style::default().fg(Theme::GRAY)),
        ]),
        GraphScope::GlobalGalaxy => Line::from(vec![
            Span::styled(
                format!(" {} ", glyphs::DIAMOND_FILLED),
                Style::default().fg(Theme::ACCENT_MODEL),
            ),
            Span::styled(
                "Global Galaxy ",
                Style::default()
                    .fg(Theme::TEXT_PRIMARY)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("· ctrl+g board ", Style::default().fg(Theme::GRAY)),
        ]),
    };

    let block = Block::default()
        .title(title_line)
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(Theme::SELECTION_BORDER))
        .style(Style::default().bg(Theme::BG_BASE));

    let Some(g) = graph else {
        let empty = Canvas::default()
            .background_color(Theme::BG_BASE)
            .block(block)
            .marker(Marker::Braille)
            .x_bounds([-100.0, 100.0])
            .y_bounds([-100.0, 100.0])
            .paint(|ctx| {
                ctx.print(
                    -32.0,
                    6.0,
                    Line::from(Span::styled(
                        "No active swarm yet",
                        Style::default().fg(Theme::TEXT_SECONDARY),
                    )),
                );
                ctx.print(
                    -42.0,
                    -10.0,
                    Line::from(Span::styled(
                        "Type /demo or /swarm <goal> below",
                        Style::default().fg(Theme::GRAY),
                    )),
                );
            });
        f.render_widget(empty, area);
        return;
    };

    match scope {
        GraphScope::ActiveBoard => {
            render_board_orbital_graph(f, area, block, g, pulses, tick, selected_handle)
        }
        GraphScope::GlobalGalaxy => render_galaxy_graph(f, area, block, g, pulses, tick),
    }
}

fn render_board_orbital_graph(
    f: &mut Frame,
    area: Rect,
    block: Block<'_>,
    g: &SwarmGraph,
    pulses: &[EdgePulse],
    tick: u64,
    selected_handle: Option<&str>,
) {
    let mut coords: HashMap<String, (f64, f64)> = HashMap::new();
    coords.insert("human".to_string(), (0.0, 0.0));
    coords.insert("coordinator".to_string(), (0.0, 0.0));

    let n = g.agents.len();
    let orbit_rx = 74.0;
    let orbit_ry = 66.0;

    for (i, a) in g.agents.iter().enumerate() {
        let angle = -TAU / 4.0 + (i as f64) * TAU / (n.max(1) as f64);
        coords.insert(
            a.handle.clone(),
            (orbit_rx * angle.cos(), orbit_ry * angle.sin()),
        );
    }

    let active_board_id = g.boards.first().map(|b| b.id.as_str()).unwrap_or("");
    let pulse_phase = ((tick % 16) as f64) / 16.0;

    let canvas = Canvas::default()
        .background_color(Theme::BG_BASE)
        .block(block)
        .marker(Marker::Braille)
        .x_bounds([-112.0, 112.0])
        .y_bounds([-100.0, 100.0])
        .paint(|ctx| {
            // Subtle orbital ring guide
            ctx.draw(&Circle {
                x: 0.0,
                y: 0.0,
                radius: orbit_ry,
                color: Theme::BG_HIGHLIGHT,
            });

            // Directed message edges (subtle gray -> blue -> cyan by weight)
            for edge in &g.edges {
                let (Some(&(x1, y1)), Some(&(x2, y2))) =
                    (coords.get(&edge.source), coords.get(&edge.target))
                else {
                    continue;
                };
                let edge_color = if edge.weight >= 5 {
                    Theme::CYAN
                } else if edge.weight >= 2 {
                    Theme::BLUE
                } else {
                    Theme::GRAY_DIM
                };
                ctx.draw(&CanvasLine {
                    x1,
                    y1,
                    x2,
                    y2,
                    color: edge_color,
                });

                if edge.weight > 1 {
                    let mx = x1 * 0.45 + x2 * 0.55;
                    let my = y1 * 0.45 + y2 * 0.55;
                    ctx.print(
                        mx,
                        my,
                        Line::from(Span::styled(
                            format!("{}", edge.weight),
                            Style::default().fg(edge_color),
                        )),
                    );
                }
            }

            // Live animated signal comets in GrokNight yellow/magenta
            for pulse in pulses {
                if pulse.board_id != active_board_id {
                    continue;
                }
                let Some(t) = pulse.progress() else {
                    continue;
                };
                let (Some(&(x1, y1)), Some(&(x2, y2))) =
                    (coords.get(&pulse.source), coords.get(&pulse.target))
                else {
                    continue;
                };
                let px = x1 + (x2 - x1) * t;
                let py = y1 + (y2 - y1) * t;
                let t_tail = (t - 0.10).max(0.0);
                ctx.draw(&CanvasLine {
                    x1: x1 + (x2 - x1) * t_tail,
                    y1: y1 + (y2 - y1) * t_tail,
                    x2: px,
                    y2: py,
                    color: Theme::YELLOW,
                });
                ctx.draw(&Circle {
                    x: px,
                    y: py,
                    radius: 3.0,
                    color: Theme::TEXT_PRIMARY,
                });
            }

            // Center operator node
            ctx.draw(&Circle {
                x: 0.0,
                y: 0.0,
                radius: 8.0,
                color: Theme::TEXT_SECONDARY,
            });
            ctx.print(
                -7.0,
                -2.0,
                Line::from(Span::styled(
                    "you",
                    Style::default()
                        .fg(Theme::TEXT_PRIMARY)
                        .add_modifier(Modifier::BOLD),
                )),
            );

            // Agent nodes with GrokNight diamond/spinner & magenta working halo
            for a in &g.agents {
                let Some(&(x, y)) = coords.get(&a.handle) else {
                    continue;
                };
                let activity = (a.messages_sent + a.messages_received) as f64;
                let base_r = (8.0 + activity.sqrt() * 2.5).min(17.5);
                let prov = a.provider.as_deref().unwrap_or(&a.route);
                let cli_color = Theme::cli_color(prov);
                let is_selected = selected_handle == Some(a.handle.as_str());

                if a.state == BoardAgentState::Working {
                    ctx.draw(&Circle {
                        x,
                        y,
                        radius: base_r + 3.0 + pulse_phase * 9.0,
                        color: Theme::ACCENT_RUNNING,
                    });
                }

                if is_selected {
                    ctx.draw(&Circle {
                        x,
                        y,
                        radius: base_r + 2.4,
                        color: Theme::TEXT_PRIMARY,
                    });
                }

                ctx.draw(&Circle {
                    x,
                    y,
                    radius: base_r,
                    color: cli_color,
                });

                ctx.draw(&Points {
                    coords: &[(x, y)],
                    color: Theme::agent_state_color(a.state),
                });

                let icon = match a.state {
                    BoardAgentState::Working => glyphs::spinner(tick),
                    BoardAgentState::Waiting => glyphs::DIAMOND_HOLLOW,
                    BoardAgentState::Paused => glyphs::DIAMOND_FILLED,
                    BoardAgentState::Stopped => glyphs::BALLOT_X,
                };
                let label = format!("{icon} @{} {}", a.handle, Theme::cli_short_name(prov));
                let label_x = (x - (label.len() as f64) * 1.35).clamp(-104.0, 66.0);
                let label_y = if y >= 0.0 {
                    (y + base_r + 5.0).min(92.0)
                } else {
                    (y - base_r - 7.5).max(-94.0)
                };
                ctx.print(
                    label_x,
                    label_y,
                    Line::from(Span::styled(
                        label,
                        Style::default()
                            .fg(if is_selected {
                                Theme::TEXT_PRIMARY
                            } else {
                                cli_color
                            })
                            .add_modifier(Modifier::BOLD),
                    )),
                );
            }
        });

    f.render_widget(canvas, area);
}

fn render_galaxy_graph(
    f: &mut Frame,
    area: Rect,
    block: Block<'_>,
    g: &SwarmGraph,
    pulses: &[EdgePulse],
    tick: u64,
) {
    let mut by_dept: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (idx, b) in g.boards.iter().enumerate() {
        by_dept.entry(b.department.clone()).or_default().push(idx);
    }

    let dept_names: Vec<String> = by_dept.keys().cloned().collect();
    let num_depts = dept_names.len().max(1);
    let pulse_phase = ((tick % 16) as f64) / 16.0;

    let mut dept_anchors: Vec<(String, f64, Color)> = Vec::new();
    let mut board_centers: HashMap<String, (f64, f64, f64, Color)> = HashMap::new();

    for (d_idx, dept) in dept_names.iter().enumerate() {
        let color = Theme::department_color(dept);
        let sector_width = 180.0 / (num_depts as f64);
        let anchor_x = -90.0 + sector_width * (d_idx as f64 + 0.5);
        dept_anchors.push((dept.clone(), anchor_x, color));

        let indices = &by_dept[dept];
        let count = indices.len();
        for (local_i, &b_idx) in indices.iter().enumerate() {
            let b = &g.boards[b_idx];
            let spread = (sector_width * 0.36).min(38.0);
            let angle = (local_i as f64) * 2.39996;
            let radial = if count <= 1 {
                0.0
            } else {
                spread * ((local_i + 1) as f64 / count as f64).sqrt()
            };
            let cx = (anchor_x + radial * angle.cos()).clamp(-90.0, 90.0);
            let cy = (-8.0 + radial * 0.78 * angle.sin() - (local_i as f64 * 4.5).min(24.0))
                .clamp(-74.0, 44.0);
            let radius = (10.0 + ((b.message_count + 1) as f64).sqrt() * 3.8).min(25.0);
            board_centers.insert(b.id.clone(), (cx, cy, radius, color));
        }
    }

    let canvas = Canvas::default()
        .background_color(Theme::BG_BASE)
        .block(block)
        .marker(Marker::Braille)
        .x_bounds([-112.0, 112.0])
        .y_bounds([-100.0, 100.0])
        .paint(|ctx| {
            for (dept, ax, color) in &dept_anchors {
                ctx.print(
                    (*ax - (dept.len() as f64) * 1.4).clamp(-104.0, 82.0),
                    88.0,
                    Line::from(Span::styled(
                        format!("{} {dept}", glyphs::DIAMOND_FILLED),
                        Style::default().fg(*color).add_modifier(Modifier::BOLD),
                    )),
                );
                if let Some(indices) = by_dept.get(dept) {
                    for &b_idx in indices {
                        let b = &g.boards[b_idx];
                        if let Some(&(bx, by, br, _)) = board_centers.get(&b.id) {
                            ctx.draw(&CanvasLine {
                                x1: *ax,
                                y1: 82.0,
                                x2: bx,
                                y2: by + br,
                                color: *color,
                            });
                        }
                    }
                }
            }

            for b in &g.boards {
                let Some(&(bx, by, br, dept_color)) = board_centers.get(&b.id) else {
                    continue;
                };

                if b.working_agents > 0 {
                    ctx.draw(&Circle {
                        x: bx,
                        y: by,
                        radius: br + 2.5 + pulse_phase * 7.0,
                        color: Theme::ACCENT_RUNNING,
                    });
                }

                ctx.draw(&Circle {
                    x: bx,
                    y: by,
                    radius: br,
                    color: dept_color,
                });
                if b.message_count >= 5 {
                    ctx.draw(&Circle {
                        x: bx,
                        y: by,
                        radius: (br - 2.0).max(4.0),
                        color: dept_color,
                    });
                }

                let board_agents: Vec<_> =
                    g.agents.iter().filter(|a| a.board_id == b.id).collect();
                let ac = board_agents.len().max(1);
                let mut local_pos: HashMap<&str, (f64, f64)> = HashMap::new();
                for (i, a) in board_agents.iter().enumerate() {
                    let ang = (i as f64) * TAU / (ac as f64) + (tick as f64) * 0.008;
                    let ax = bx + (br + 5.5) * ang.cos();
                    let ay = by + (br + 5.5) * ang.sin();
                    local_pos.insert(a.handle.as_str(), (ax, ay));
                    let c = Theme::cli_color(a.provider.as_deref().unwrap_or(&a.route));
                    ctx.draw(&Circle {
                        x: ax,
                        y: ay,
                        radius: 2.2,
                        color: c,
                    });
                }

                for e in g.edges.iter().filter(|e| e.board_id == b.id) {
                    if let (Some(&(x1, y1)), Some(&(x2, y2))) = (
                        local_pos.get(e.source.as_str()),
                        local_pos.get(e.target.as_str()),
                    ) {
                        ctx.draw(&CanvasLine {
                            x1,
                            y1,
                            x2,
                            y2,
                            color: Theme::GRAY_DIM,
                        });
                    }
                }

                for p in pulses.iter().filter(|p| p.board_id == b.id) {
                    if let Some(t) = p.progress()
                        && let (Some(&(x1, y1)), Some(&(x2, y2))) = (
                            local_pos.get(p.source.as_str()),
                            local_pos.get(p.target.as_str()),
                        )
                    {
                        ctx.draw(&Circle {
                            x: x1 + (x2 - x1) * t,
                            y: y1 + (y2 - y1) * t,
                            radius: 2.6,
                            color: Theme::YELLOW,
                        });
                    }
                }

                let short_name: String = b.name.chars().take(16).collect();
                let label = format!("{short_name} · {}", b.message_count);
                ctx.print(
                    (bx - (label.len() as f64) * 1.3).clamp(-104.0, 68.0),
                    (by - br - 8.5).max(-95.0),
                    Line::from(Span::styled(
                        label,
                        Style::default()
                            .fg(Theme::TEXT_PRIMARY)
                            .add_modifier(Modifier::BOLD),
                    )),
                );
            }
        });

    f.render_widget(canvas, area);
}
