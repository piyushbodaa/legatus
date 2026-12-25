//! A long list of blocks of text, seen through a window.
//!
//! The position is counted from the end, because that is where things happen. Blocks are
//! only laid out once they come into sight, so a long history costs nothing to open.

use crate::tui::text::line_width;
use crate::tui::theme;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::Line;
use std::collections::HashMap;
use std::ops::Range;

struct Block {
    stamp: u64,
    lines: Vec<Line<'static>>,
}

#[derive(Default)]
pub struct Scroll {
    /// Lines below the window. At zero the newest line is in sight.
    below: f32,
    target: f32,
    jump_to: Option<usize>,
    blocks: HashMap<usize, Block>,
    width: usize,
    height: usize,
    count: usize,
    live: usize,
    /// Which rows of the screen show which block.
    seen: Vec<(Range<u16>, usize)>,
}

impl Scroll {
    pub fn by(&mut self, lines: i32) {
        self.jump_to = None;
        self.target = (self.target + lines as f32).max(0.0);
    }

    pub fn page(&mut self, up: bool) {
        let page = self.height.saturating_sub(3).max(1) as i32;
        self.by(if up { page } else { -page });
    }

    pub fn go_to_end(&mut self) {
        self.jump_to = None;
        self.target = 0.0;
    }

    pub fn go_to_start(&mut self) {
        self.jump_to = None;
        self.target = f32::MAX / 4.0;
    }

    /// Jump without gliding, for when something new is shown.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Drop cached laid-out blocks without losing the current scroll position.
    pub fn invalidate(&mut self) {
        self.blocks.clear();
    }

    /// Stop any in-progress glide immediately.
    pub fn snap(&mut self) {
        self.jump_to = None;
        self.below = self.target;
    }

    pub fn is_at_end(&self) -> bool {
        self.jump_to.is_none() && self.target < 0.5
    }

    pub fn is_moving(&self) -> bool {
        self.jump_to.is_some() || (self.target - self.below).abs() > 0.01
    }

    pub fn block_at(&self, row: u16) -> Option<usize> {
        self.seen.iter().find(|(rows, _)| rows.contains(&row)).map(|(_, i)| *i)
    }

    /// Scroll so that a block can be read from its beginning.
    pub fn show(&mut self, index: usize) {
        self.jump_to = Some(index);
    }

    fn lines_of(&self, index: usize) -> usize {
        self.blocks.get(&index).map_or(3, |b| b.lines.len())
    }

    /// Draw `count` blocks and the `live` lines after them. `stamp` tells when a block has
    /// changed, `lay_out` makes its lines, and `mark` colours the edge of a chosen block.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        area: Rect,
        buffer: &mut Buffer,
        count: usize,
        stamp: impl Fn(usize) -> u64,
        lay_out: impl Fn(usize, usize) -> Vec<Line<'static>>,
        live: &[Line<'static>],
        chosen: impl Fn(usize) -> bool,
        glide: bool,
    ) {
        let (width, height) = (area.width as usize, area.height as usize);
        self.seen.clear();
        if width < 4 || height == 0 {
            return;
        }
        if width != self.width || count < self.count {
            self.blocks.clear();
            self.width = width;
            self.count = count;
        }
        self.height = height;
        let ensure = |blocks: &mut HashMap<usize, Block>, i: usize| {
            let stamp = stamp(i);
            let block = blocks.entry(i).or_insert_with(|| Block { stamp, lines: lay_out(i, width) });
            if block.stamp != stamp {
                *block = Block { stamp, lines: lay_out(i, width) };
            }
            block.lines.len()
        };

        if let Some(index) = self.jump_to.take() {
            if index < count {
                let exact_end = count.min(index.saturating_add(400));
                let exact: usize = (index..exact_end).map(|i| ensure(&mut self.blocks, i)).sum();
                let est: usize = (exact_end..count).map(|i| self.lines_of(i)).sum();
                self.target = (exact + est + live.len()).saturating_sub(height) as f32;
            } else {
                self.target = 0.0;
            }
        } else if self.below > 0.0 && !self.is_at_end() {
            // Someone reading further up should not be moved by what is added at the end.
            let added: usize = (self.count..count).map(|i| ensure(&mut self.blocks, i)).sum();
            let shift = added as f32 + live.len() as f32 - self.live as f32;
            self.below = (self.below + shift).max(0.0);
            self.target = (self.target + shift).max(0.0);
        }
        self.count = count;
        self.live = live.len();

        let gap = self.target - self.below;
        self.below = if !glide || gap.abs() < 0.6 { self.target } else { self.below + gap * 0.38 };

        let mut below = self.below.round() as usize;
        let mut first = count;
        let mut have = live.len();
        while first > 0 && have < below.saturating_add(height) {
            first -= 1;
            have += ensure(&mut self.blocks, first);
        }
        if first == 0 {
            let most = have.saturating_sub(height);
            if below > most {
                below = most;
                self.below = most as f32;
                self.target = self.target.min(self.below);
            }
        }

        let mut skip = have.saturating_sub(below + height);
        let mut y = area.y;
        let mut show = |lines: &[Line<'static>], index: Option<usize>, y: &mut u16, skip: &mut usize| {
            let from = *y;
            for (n, line) in lines.iter().enumerate() {
                if *skip > 0 {
                    *skip -= 1;
                    continue;
                }
                if *y >= area.bottom() {
                    break;
                }
                let row = Rect::new(area.x, *y, area.width, 1);
                buffer.set_style(row, line.style);
                buffer.set_line(area.x, *y, line, area.width);
                // The last line of a block only keeps it apart from the next one.
                let part = n + 1 < lines.len() || line_width(line) > 0;
                if part && index.is_some_and(&chosen) && area.x > 0 {
                    buffer.set_string(area.x - 1, *y, "▎", theme::fg(theme::EDGE_ACTIVE));
                }
                *y += 1;
            }
            if let Some(index) = index.filter(|_| *y > from) {
                self.seen.push((from..*y, index));
            }
        };
        for i in first..count {
            show(&self.blocks[&i].lines, Some(i), &mut y, &mut skip);
        }
        show(live, None, &mut y, &mut skip);

        if self.blocks.len() > 256 {
            let keep_from = first.saturating_sub(64);
            let keep_to = first.saturating_add(192).max(count);
            self.blocks.retain(|&idx, _| (keep_from..=keep_to).contains(&idx));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(scroll: &mut Scroll, count: usize, live: &[&str]) -> Vec<String> {
        let area = Rect::new(1, 0, 10, 4);
        let mut buffer = Buffer::empty(Rect::new(0, 0, 11, 4));
        let live: Vec<Line<'static>> = live.iter().map(|s| Line::from(s.to_string())).collect();
        let block = |i: usize, _| vec![Line::from(format!("{i}a")), Line::from(format!("{i}b"))];
        scroll.draw(area, &mut buffer, count, |_| 0, block, &live, |_| false, false);
        (0..4)
            .map(|y| (1..11).map(|x| buffer[(x, y)].symbol()).collect::<String>().trim_end().to_string())
            .collect()
    }

    #[test]
    fn it_follows_the_end_and_stays_put_when_scrolled() {
        let mut scroll = Scroll::default();
        assert_eq!(window(&mut scroll, 1, &[]), ["0a", "0b", "", ""]);
        assert_eq!(window(&mut scroll, 5, &[]), ["3a", "3b", "4a", "4b"]);
        scroll.by(2);
        assert_eq!(window(&mut scroll, 5, &[]), ["2a", "2b", "3a", "3b"]);
        // New blocks and live lines do not move what is being read.
        assert_eq!(window(&mut scroll, 7, &["x"]), ["2a", "2b", "3a", "3b"]);
        scroll.go_to_end();
        assert_eq!(window(&mut scroll, 7, &["x"]), ["5b", "6a", "6b", "x"]);
        scroll.go_to_start();
        assert_eq!(window(&mut scroll, 7, &["x"]), ["0a", "0b", "1a", "1b"]);
        assert_eq!(scroll.block_at(2), Some(1));
        scroll.by(-1);
        assert_eq!(window(&mut scroll, 7, &["x"]), ["0b", "1a", "1b", "2a"]);
    }
}
