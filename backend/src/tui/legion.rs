//! The mark of Legatus: a red standard, and behind it an army that spells the name.
//!
//! Every dot is one soldier. They march in when Legatus starts, and when you choose a
//! formation they take it up, so the choice can be seen and not only read.

use crate::army::Formation;
use crate::tui::motion::{ease_in_out, progress};
use crate::tui::theme::{self, mix};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Color;
use std::time::{Duration, Instant};

const FLAG_WIDTH: u16 = 11;
const FIELD: (usize, usize) = (84, 24);
const CELLS: (usize, usize) = (FIELD.0 / 2, FIELD.1 / 4);
pub const WIDTH: u16 = FLAG_WIDTH + 3 + CELLS.0 as u16;
pub const HEIGHT: u16 = 7;

const MARCH_MS: u64 = 620;
/// The last soldiers set off this much later than the first.
const DELAY_MS: u64 = 380;
const WAVE_MS: u64 = 1_100;

/// One letter: its rows from top to bottom, and how many times each is repeated.
type Letter = &'static [(&'static str, usize)];

const NAME: [(Letter, usize); 7] = [
    (&[("###......", 19), ("#########", 5)], 2),
    (&[("#########", 5), ("###......", 4), ("#######..", 5), ("###......", 5), ("#########", 5)], 2),
    (
        &[
            ("...#####...", 1), ("..#######..", 1), (".#########.", 1), ("####...####", 1),
            ("###.....###", 3), ("###........", 5), ("###..######", 4), ("###.....###", 4),
            ("####...####", 1), (".##########", 1), ("..#######..", 1), ("...#####...", 1),
        ],
        2,
    ),
    (
        &[
            ("....####....", 3), ("...######...", 4), ("...##..##...", 3), ("..###..###..", 4),
            ("..########..", 4), (".###....###.", 3), ("###......###", 3),
        ],
        1,
    ),
    (&[("###########", 5), ("....###....", 14), ("...#####...", 5)], 1),
    (
        &[
            ("###.....###", 19), ("####...####", 1), (".#########.", 2), ("..#######..", 1), ("...#####...", 1),
        ],
        2,
    ),
    (
        &[
            ("...####...", 1), ("..######..", 1), (".########.", 1), ("###....###", 3), ("###.......", 1),
            ("####......", 1), ("######....", 1), (".#######..", 1), ("..#######.", 1), ("...#######", 1),
            (".....#####", 1), ("......####", 1), (".......###", 2), ("###....###", 4), (".########.", 2),
            ("..######..", 1), ("...####...", 1),
        ],
        0,
    ),
];

type Point = (f32, f32);

/// Where the soldiers stand to spell the name.
fn name_points() -> Vec<Point> {
    let mut points = Vec::new();
    let mut left = 0;
    for (letter, gap) in NAME {
        let rows = letter.iter().flat_map(|(row, times)| std::iter::repeat_n(row, *times));
        for (y, row) in rows.enumerate() {
            let filled = row.bytes().enumerate().filter(|(_, b)| *b == b'#');
            points.extend(filled.map(|(x, _)| ((left + x) as f32, y as f32)));
        }
        left += letter[0].0.len() + gap;
    }
    points
}

/// Where they stand in a formation, on a field of any size.
fn formation_points(formation: Formation, wide: usize, high: usize) -> Vec<Point> {
    let (w, h) = (wide as f32, high as f32);
    let mut points = Vec::new();
    let mut fill = |inside: &dyn Fn(f32, f32) -> bool| {
        for x in 0..wide {
            for y in 0..high {
                if inside(x as f32, y as f32) {
                    points.push((x as f32, y as f32));
                }
            }
        }
    };
    match formation {
        // Ten cohorts in three lines, each covering the gaps of the line before.
        Formation::Legion => {
            let block = ((w * 4.0 / 21.0).round(), (h / 4.0).round());
            let step = ((w - block.0) / 3.0, (h - block.1) / 2.0);
            fill(&|x, y| {
                (0..3).any(|line| {
                    let top = (line as f32 * step.1).round();
                    let (count, shift) = if line == 0 { (4, 0.0) } else { (3, 0.5) };
                    (top..top + block.1).contains(&y)
                        && (0..count).any(|i| {
                            let left = ((i as f32 + shift) * step.0).round();
                            (left..left + block.0).contains(&x)
                        })
                })
            });
        }
        Formation::Wedge => {
            let middle = (h - 1.0) / 2.0;
            fill(&|x, y| x < w * (1.0 - (y - middle).abs() / (middle + 0.5)));
        }
        Formation::Circle => {
            let center = ((w - 1.0) / 2.0, (h - 1.0) / 2.0);
            let within = |x: f32, y: f32, part: f32| {
                let (dx, dy) = ((x - center.0) / (w / 2.0 * part), (y - center.1) / (h / 2.0 * part));
                dx * dx + dy * dy <= 1.0
            };
            fill(&|x, y| within(x, y, 1.0) && !within(x, y, 0.63));
        }
        Formation::Open => fill(&|x, y| ((x + y) as usize).is_multiple_of(2)),
    }
    points
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Shape {
    Name,
    Formation(Formation),
}

impl Shape {
    /// Exactly `count` places, from left to right, so soldiers do not cross each other.
    fn places(self, count: usize) -> Vec<Point> {
        let mut points = match self {
            Self::Name => name_points(),
            Self::Formation(f) => formation_points(f, FIELD.0, FIELD.1),
        };
        // Too many places: the rear rank stays short, evenly at both ends.
        let from_middle = |p: &Point| (p.1 - (FIELD.1 as f32 - 1.0) / 2.0).abs();
        points.sort_by(|a, b| a.0.total_cmp(&b.0).then(from_middle(b).total_cmp(&from_middle(a))));
        points.drain(..points.len().saturating_sub(count));
        points.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
        // Too few places: some are shared by two.
        for i in 0..count.saturating_sub(points.len()) {
            points.push(points[i]);
        }
        points
    }
}

struct Soldier {
    from: Point,
    to: Point,
}

pub struct Legion {
    soldiers: Vec<Soldier>,
    shape: Shape,
    ordered: Instant,
    still: bool,
    phase: f32,
    last_frame: Instant,
}

impl Legion {
    /// With `still`, they stand in place from the start and never move.
    pub fn new(now: Instant, still: bool) -> Self {
        static NAME_PLACES: std::sync::OnceLock<Vec<Point>> = std::sync::OnceLock::new();
        let places = NAME_PLACES.get_or_init(|| {
            let pts = name_points();
            Shape::Name.places(pts.len())
        });
        let long_ago = now.checked_sub(Duration::from_secs(60)).unwrap_or(now);
        Self {
            soldiers: places
                .iter()
                .map(|&to| Soldier { from: (to.0 - FIELD.0 as f32 * 0.7 - 8.0, to.1), to })
                .collect(),
            shape: Shape::Name,
            ordered: if still { long_ago } else { now },
            still,
            phase: 0.0,
            last_frame: now,
        }
    }

    pub fn shape(&self) -> Shape {
        self.shape
    }

    /// Give the order to take up another shape, from wherever they are now.
    pub fn form(&mut self, shape: Shape, now: Instant) {
        if self.shape == shape {
            return;
        }
        let mut here: Vec<Point> = self.soldiers.iter().map(|s| self.position(s, now)).collect();
        here.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
        let places = shape.places(here.len());
        self.soldiers = here.into_iter().zip(places).map(|(from, to)| Soldier { from, to }).collect();
        self.shape = shape;
        if !self.still {
            self.ordered = now;
        }
    }

    /// Everyone in place at once, for whoever does not want to wait.
    pub fn finish(&mut self, now: Instant) {
        if self.is_moving(now) {
            self.ordered = now.checked_sub(Duration::from_secs(60)).unwrap_or(now);
        }
    }

    pub fn is_moving(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.ordered).as_millis() < u128::from(MARCH_MS + DELAY_MS + WAVE_MS)
    }

    fn position(&self, soldier: &Soldier, now: Instant) -> Point {
        // The order travels from the standard to the far end.
        let delay = (soldier.to.0 / FIELD.0 as f32 * DELAY_MS as f32) as u64;
        let t = ease_in_out(progress(self.ordered + Duration::from_millis(delay), now, MARCH_MS));
        let ((x0, y0), (x1, y1)) = (soldier.from, soldier.to);
        (x0 + (x1 - x0) * t, y0 + (y1 - y0) * t)
    }

    /// `wind` moves the cloth: 1 is a breeze, 0 is none.
    pub fn draw(&mut self, area: Rect, buffer: &mut Buffer, now: Instant, wind: f32) {
        let gone = now.saturating_duration_since(self.last_frame).as_secs_f32().min(0.1);
        self.last_frame = now;
        if !self.still {
            self.phase += gone * 3.1 * wind;
        }
        flag(area, buffer, self.phase);

        let mut bits = [0u8; CELLS.0 * CELLS.1];
        for soldier in &self.soldiers {
            let (x, y) = self.position(soldier, now);
            let (x, y) = (x.round(), y.round());
            if x < 0.0 || y < 0.0 || x >= FIELD.0 as f32 || y >= FIELD.1 as f32 {
                continue;
            }
            let (x, y) = (x as usize, y as usize);
            bits[y / 4 * CELLS.0 + x / 2] |= dot(x % 2, y % 4);
        }
        // Once in place, a light goes through the ranks and they stand to attention.
        let since = now.saturating_duration_since(self.ordered).as_secs_f32();
        let front = (since - (MARCH_MS as f32 + DELAY_MS as f32 * 0.6) / 1000.0) * 46.0;
        for (i, bits) in bits.into_iter().enumerate().filter(|(_, b)| *b != 0) {
            let (x, y) = (i % CELLS.0, i / CELLS.0);
            let away = (x as f32 + 4.0).hypot((y as f32 - 3.0) * 2.0);
            let glow = (1.0 - (away - front).abs() / 7.0).max(0.0);
            let rest = if front > away { theme::TEXT } else { theme::SOFT };
            let at = (area.x + FLAG_WIDTH + 3 + x as u16, area.y + y as u16);
            if let Some(cell) = buffer.cell_mut(at).filter(|_| at.0 < area.right() && at.1 < area.bottom()) {
                cell.set_char(braille(bits)).set_fg(mix(rest, theme::BRIGHT, glow));
            }
        }
    }
}

/// The bit of one dot in a braille cell of two by four.
pub fn dot(x: usize, y: usize) -> u8 {
    [[0x01, 0x02, 0x04, 0x40], [0x08, 0x10, 0x20, 0x80]][x][y]
}

pub fn braille(bits: u8) -> char {
    char::from_u32(0x2800 + u32::from(bits)).unwrap_or(' ')
}

/// The standard, in half blocks: a pole, a crossbar, and a red cloth that moves with the wind.
fn flag(area: Rect, buffer: &mut Buffer, phase: f32) {
    let pixel = |x: u16, y: u16| -> Option<Color> {
        match y {
            0 | 1 | 11..=13 => (x == 5).then_some(theme::POLE),
            2 => Some(theme::POLE),
            10 if x.is_multiple_of(2) || x > 9 => None,
            3..=10 if (1..=9).contains(&x) => {
                let fold = (f32::from(x) * 0.95 - phase + f32::from(y) * 0.25).sin();
                Some(mix(theme::RED_DEEP, theme::RED_LIT, 0.5 + 0.42 * fold))
            }
            _ => None,
        }
    };
    for row in 0..HEIGHT.min(area.height) {
        for x in 0..FLAG_WIDTH.min(area.width) {
            let Some(cell) = buffer.cell_mut((area.x + x, area.y + row)) else { continue };
            match (pixel(x, row * 2), pixel(x, row * 2 + 1)) {
                (Some(top), Some(bottom)) => cell.set_char('▀').set_fg(top).set_bg(bottom),
                (Some(top), None) => cell.set_char('▀').set_fg(top),
                (None, Some(bottom)) => cell.set_char('▄').set_fg(bottom),
                (None, None) => continue,
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everyone_has_a_place_in_every_shape() {
        let count = name_points().len();
        assert_eq!(count, 955);
        for shape in Formation::ALL.map(Shape::Formation).into_iter().chain([Shape::Name]) {
            let places = shape.places(count);
            assert_eq!(places.len(), count, "{shape:?}");
            let inside = |p: &Point| p.0 >= 0.0 && p.0 < FIELD.0 as f32 && p.1 >= 0.0 && p.1 < FIELD.1 as f32;
            assert!(places.iter().all(inside), "{shape:?}");
        }
    }

    #[test]
    fn they_come_to_rest() {
        let start = Instant::now();
        let mut legion = Legion::new(start, false);
        assert!(legion.is_moving(start));
        let later = start + Duration::from_secs(3);
        assert!(!legion.is_moving(later));
        legion.form(Shape::Formation(Formation::Wedge), later);
        assert!(legion.is_moving(later));
        legion.finish(later);
        assert!(!legion.is_moving(later));
        assert!(!Legion::new(start, true).is_moving(start));
    }
}
