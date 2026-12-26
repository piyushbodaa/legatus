//! The map. For a mission it shows who waits for whom, from the plan on the left to the
//! report on the right. On a board it shows who has spoken to whom.

use super::{activity, clear, cohort_color, cohort_name, ground, mark_state, put, span, strong};
use crate::tui::app::{App, Hit};
use crate::tui::legion::{braille, dot};
use crate::tui::model::{Campaign, Phase, State};
use crate::tui::motion::duration;
use crate::tui::text::{fit, width};
use crate::tui::theme::{self, mix};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::text::Span;

/// A grid of braille dots, each cell with one colour.
struct Dots {
    area: Rect,
    cells: Vec<(u8, Color)>,
}

impl Dots {
    fn new(area: Rect) -> Self {
        Self { area, cells: vec![(0, theme::FAINT); area.area() as usize] }
    }

    /// `x` and `y` count dots from the corner of the map.
    fn set(&mut self, (x, y): (f32, f32), color: Color, over: bool) {
        let (x, y) = (x.round(), y.round());
        if x < 0.0 || y < 0.0 {
            return;
        }
        let (x, y) = (x as usize, y as usize);
        let (column, row) = (x / 2, y / 4);
        if column < self.area.width as usize && row < self.area.height as usize {
            let cell = &mut self.cells[row * self.area.width as usize + column];
            cell.0 |= dot(x % 2, y % 4);
            if over || cell.0.count_ones() == 1 {
                cell.1 = color;
            }
        }
    }

    fn draw(&self, buf: &mut Buffer) {
        for (i, (bits, color)) in self.cells.iter().enumerate().filter(|(_, c)| c.0 != 0) {
            let at = (self.area.x + (i % self.area.width as usize) as u16, self.area.y + (i / self.area.width as usize) as u16);
            if let Some(cell) = buf.cell_mut(at) {
                cell.set_char(braille(*bits)).set_fg(*color);
            }
        }
    }
}

struct Node {
    /// Nobody means you.
    agent: Option<usize>,
    name: String,
    note: String,
    state: State,
    /// Cells from the corner of the map. Part of it may be out of sight.
    x: i32,
    y: i32,
    wide: i32,
}

impl Node {
    fn new(name: String, note: String, agent: Option<usize>, state: State) -> Self {
        let wide = (width(&name) + 2).max(width(&note)) as i32;
        Self { agent, name, note, state, x: 0, y: 0, wide }
    }
}

struct Way {
    from: usize,
    to: usize,
    /// How far the control points of a curve stand out, for ways that would cross a node.
    bend: f32,
}

pub fn draw(app: &mut App, area: Rect, buf: &mut Buffer) {
    if area.height < 6 {
        return;
    }
    let field = Rect::new(area.x + 1, area.y, area.width - 2, area.height - 2);
    let Some(campaign) = &app.campaign else { return };
    let (mut nodes, ways) = if campaign.is_board { ring(app, campaign, field) } else { layers(app, campaign, field) };
    keep_in_sight(&mut nodes, app.agent, field);

    let mut dots = Dots::new(field);
    for (seed, way) in ways.iter().enumerate() {
        path(&mut dots, app, &nodes, way, seed, campaign.is_board);
    }
    dots.draw(buf);

    let mut hits = Vec::new();
    for node in &nodes {
        let (x, y) = (i32::from(field.x) + node.x, i32::from(field.y) + node.y);
        let inside = x >= i32::from(field.x) && y >= i32::from(field.y);
        if !inside || x + node.wide > i32::from(field.right()) || y + 2 > i32::from(field.bottom()) {
            continue;
        }
        let spot = Rect::new(x as u16, y as u16, node.wide as u16, 2);
        let air = Rect::new(spot.x.saturating_sub(1), spot.y, spot.width + 2, 2);
        clear(buf, air, theme::GROUND);
        let agent = node.agent.map(|i| &campaign.agents[i]);
        if node.agent == Some(app.agent) {
            ground(buf, air, theme::HOVER);
        }
        let sign = match agent {
            Some(agent) => mark_state(app, node.state, cohort_color(&app.army, agent), seed(node)),
            None => span("❯", theme::BRIGHT),
        };
        let color = match node.state {
            State::Waiting | State::Stopped => theme::DIM,
            State::Working | State::Review => theme::BRIGHT,
            _ => theme::TEXT,
        };
        put(buf, spot.x, spot.y, spot.width, vec![sign, Span::raw(" "), strong(node.name.clone(), color)]);
        let color = agent.map_or(theme::DIM, |a| mix(theme::GROUND, cohort_color(&app.army, a), 0.7));
        put(buf, spot.x, spot.y + 1, spot.width, vec![span(node.note.clone(), color)]);
        hits.extend(node.agent.map(|i| (air, Hit::Agent(i))));
    }

    if let Some(agent) = campaign.agents.get(app.agent) {
        let (doing, color) = activity(agent, campaign.phase);
        let time = agent.seconds(chrono::Utc::now()).map_or(String::new(), |s| format!("  {}", duration(s)));
        let head = vec![strong(agent.name.clone(), theme::BRIGHT), span(time, theme::DIM), Span::raw("  ")];
        let end = put(buf, area.x + 1, area.bottom() - 1, area.width - 2, head);
        let room = area.right().saturating_sub(end + 1);
        put(buf, end, area.bottom() - 1, room, vec![span(fit(&doing, room as usize), color)]);
    }
    app.places.rows.extend(hits);
}

fn seed(node: &Node) -> usize {
    node.agent.unwrap_or(0)
}

/// Columns from left to right: Legatus plans, agents work as soon as those before them
/// are done, and Legatus writes the report.
fn layers(app: &App, campaign: &Campaign, field: Rect) -> (Vec<Node>, Vec<Way>) {
    let latest = campaign.orders.saturating_sub(1);
    let order = campaign.agents.get(app.agent).map_or(latest, |a| a.order);
    let ours: Vec<usize> = (0..campaign.agents.len()).filter(|i| campaign.agents[*i].order == order).collect();
    let tasks: Vec<usize> = ours.iter().copied().filter(|i| !campaign.agents[*i].commands).collect();
    let commander = ours.iter().copied().find(|i| campaign.agents[*i].commands);

    let task_by_key: std::collections::HashMap<&str, usize> = tasks
        .iter()
        .enumerate()
        .map(|(idx, &agent_i)| (campaign.agents[agent_i].key.as_str(), idx))
        .collect();
    let deps_of: Vec<Vec<usize>> = tasks
        .iter()
        .map(|&agent_i| {
            campaign.agents[agent_i]
                .after
                .iter()
                .filter_map(|k| task_by_key.get(k.as_str()).copied())
                .collect()
        })
        .collect();
    let mut depth = vec![0usize; tasks.len()];
    // Relax layers until convergence (at most `tasks.len()` passes).
    for _ in 0..tasks.len() {
        let mut changed = false;
        for t in 0..tasks.len() {
            let next = deps_of[t]
                .iter()
                .map(|&b| (depth[b] + 1).min(tasks.len()))
                .max()
                .unwrap_or(0);
            if next != depth[t] {
                depth[t] = next;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }

    let mut nodes = Vec::new();
    let mut columns: Vec<Vec<usize>> = Vec::new();
    let mut ways = Vec::new();
    let open = order == latest && campaign.phase.is_open();
    if let Some(i) = commander {
        let agent = &campaign.agents[i];
        // Once there are tasks, the planning is over, whatever Legatus is doing now.
        let state = match (tasks.is_empty(), open) {
            (false, _) => State::Done,
            (true, true) => State::Working,
            (true, false) => agent.state,
        };
        nodes.push(Node::new("plan".into(), cohort_name(&app.army, agent), Some(i), state));
        columns.push(vec![0]);
    }
    let first = nodes.len();
    for i in &tasks {
        let agent = &campaign.agents[*i];
        let who = match (cohort_name(&app.army, agent), agent.state) {
            (name, _) if !name.is_empty() => name,
            (_, State::Waiting) => "waiting".into(),
            _ => " ".into(),
        };
        nodes.push(Node::new(fit(&agent.name, 20), who, Some(*i), agent.state));
    }
    for level in 0..=depth.iter().copied().max().unwrap_or(0) {
        let column: Vec<usize> = (0..tasks.len()).filter(|t| depth[*t] == level).map(|t| first + t).collect();
        if !column.is_empty() {
            columns.push(column);
        }
    }
    let way = |from, to| Way { from, to, bend: 0.0 };
    let mut has_dependent = vec![false; tasks.len()];
    for (t, needs) in deps_of.iter().enumerate() {
        if needs.is_empty() && commander.is_some() {
            ways.push(way(0, first + t));
        }
        for &b in needs {
            has_dependent[b] = true;
            ways.push(way(first + b, first + t));
        }
    }
    if let Some(i) = commander.filter(|_| !tasks.is_empty()) {
        let state = match campaign.phase {
            Phase::Reporting if order == latest => State::Working,
            _ if order == latest && open => State::Waiting,
            _ => campaign.agents[i].state,
        };
        let last = nodes.len();
        let who = cohort_name(&app.army, &campaign.agents[i]);
        nodes.push(Node::new("report".into(), who, Some(i), state));
        for (t, &needed) in has_dependent.iter().enumerate() {
            if !needed {
                ways.push(way(first + t, last));
            }
        }
        columns.push(vec![last]);
    }

    // Spread the columns over the width, and each column around the middle.
    let widths: Vec<i32> = columns.iter().map(|c| c.iter().map(|n| nodes[*n].wide).max().unwrap_or(0)).collect();
    let total: i32 = widths.iter().sum();
    let gaps = columns.len().saturating_sub(1) as i32;
    let gap = if gaps > 0 { ((i32::from(field.width) - total) / gaps).clamp(6, 20) } else { 0 };
    let mut x = ((i32::from(field.width) - total - gap * gaps) / 2).max(0);
    for (column, wide) in columns.iter().zip(widths) {
        let count = column.len() as i32;
        let pitch = (i32::from(field.height) / count).clamp(2, 6);
        let top = ((i32::from(field.height) - pitch * (count - 1) - 2) / 2).max(0);
        for (row, node) in column.iter().enumerate() {
            nodes[*node].x = x;
            nodes[*node].y = top + row as i32 * pitch;
        }
        x += wide + gap;
    }
    (nodes, ways)
}

/// You in the middle, and your agents around you.
fn ring(app: &App, campaign: &Campaign, field: Rect) -> (Vec<Node>, Vec<Way>) {
    let mut nodes = vec![Node::new("you".into(), String::new(), None, State::Done)];
    for (i, agent) in campaign.agents.iter().enumerate() {
        nodes.push(Node::new(fit(&agent.name, 18), cohort_name(&app.army, agent), Some(i), agent.state));
    }
    let widest = nodes.iter().map(|n| n.wide).max().unwrap_or(0);
    let middle = (f32::from(field.width) / 2.0, f32::from(field.height) / 2.0 - 1.0);
    let far = ((f32::from(field.width) - widest as f32) / 2.0 - 2.0).min(middle.1 * 3.4).max(4.0);
    let count = campaign.agents.len().max(1) as f32;
    // Two look better side by side than on top of each other.
    let start = if campaign.agents.len() == 2 { std::f32::consts::PI } else { -std::f32::consts::FRAC_PI_2 };
    nodes[0].x = middle.0 as i32 - nodes[0].wide / 2;
    nodes[0].y = middle.1 as i32;
    for (i, node) in nodes.iter_mut().skip(1).enumerate() {
        let angle = start + i as f32 / count * std::f32::consts::TAU;
        node.x = (middle.0 + angle.cos() * far) as i32 - node.wide / 2;
        node.y = (middle.1 + angle.sin() * (middle.1 - 0.5)).round() as i32;
    }

    let mut ways: Vec<Way> = Vec::new();
    for (from, to) in &campaign.links {
        let (from, to) = (from.map_or(0, |i| i + 1), to + 1);
        // One way for each pair, in the direction of the latest message.
        ways.retain(|w| (w.from, w.to) != (from, to) && (w.to, w.from) != (from, to));
        ways.push(Way { from, to, bend: if from == 0 { 0.0 } else { 0.16 } });
    }
    (nodes, ways)
}

/// Move a map that is larger than the window, so that the chosen agent can be seen.
fn keep_in_sight(nodes: &mut [Node], agent: usize, field: Rect) {
    let Some(chosen) = nodes.iter().find(|n| n.agent == Some(agent)) else { return };
    let shift = |low: i32, high: i32, at: i32, room: i32| {
        if low >= 0 && high <= room { 0 } else { (room / 2 - at).clamp((room - high).min(0), (-low).max(0)) }
    };
    let right = nodes.iter().map(|n| n.x + n.wide).max().unwrap_or(0);
    let bottom = nodes.iter().map(|n| n.y + 2).max().unwrap_or(0);
    let (left, top) = (nodes.iter().map(|n| n.x).min().unwrap_or(0), nodes.iter().map(|n| n.y).min().unwrap_or(0));
    let dx = shift(left, right, chosen.x + chosen.wide / 2, field.width.into());
    let dy = shift(top, bottom, chosen.y, field.height.into());
    for node in nodes {
        node.x += dx;
        node.y += dy;
    }
}

/// Draw one way. A light runs along it towards whoever is at work.
fn path(dots: &mut Dots, app: &App, nodes: &[Node], way: &Way, seed: usize, straight: bool) {
    let (from, to) = (&nodes[way.from], &nodes[way.to]);
    let busy = to.state.is_busy();
    let waiting = to.state == State::Waiting;
    let color = match to.state {
        State::Waiting => theme::FAINT,
        _ if busy => theme::DIM,
        _ => theme::EDGE_ACTIVE,
    };
    let light = to.agent.and_then(|i| app.campaign.as_ref()?.agents.get(i)).map_or(theme::BRIGHT, |a| {
        if a.commands { theme::RED_LIT } else { cohort_color(&app.army, a) }
    });

    let row = |n: &Node| n.y as f32 * 4.0 + 2.0;
    let (start, end) = if straight {
        let center = |n: &Node| ((n.x * 2 + n.wide) as f32, n.y as f32 * 4.0 + 4.0);
        (center(from), center(to))
    } else {
        // From the end of one name to the beginning of the next.
        let wide = width(&from.name) as i32 + 2;
        (((from.x + wide) as f32 * 2.0 + 2.0, row(from)), (to.x as f32 * 2.0 - 4.0, row(to)))
    };
    let (dx, dy) = (end.0 - start.0, end.1 - start.1);
    let (first, second) = if straight {
        let out = (-dy * way.bend, dx * way.bend * 0.5);
        let at = |t: f32| (start.0 + dx * t + out.0, start.1 + dy * t + out.1);
        (at(0.33), at(0.67))
    } else {
        let middle = start.0 + dx / 2.0;
        ((middle, start.1), (middle, end.1))
    };

    let steps = ((dx.abs() + dy.abs()) * 0.8).max(2.0) as usize;
    let pace = 60.0 / steps as f32;
    let head = (app.clock() * pace.clamp(0.3, 1.2) + seed as f32 * 0.29).fract() * 1.2 - 0.1;
    for step in 0..=steps {
        if waiting && step % 3 != 0 || !waiting && !busy && step % 2 != 0 {
            continue;
        }
        let t = step as f32 / steps as f32;
        let u = 1.0 - t;
        let along = |a: f32, b: f32, c: f32, d: f32| u * u * u * a + 3.0 * u * u * t * b + 3.0 * u * t * t * c + t * t * t * d;
        let point = (along(start.0, first.0, second.0, end.0), along(start.1, first.1, second.1, end.1));
        let glow = if !busy {
            0.0
        } else if app.motion {
            (1.0 - (t - head).abs() / 0.09).max(0.0)
        } else {
            0.5
        };
        dots.set(point, mix(color, light, glow), glow > 0.0);
    }
}
