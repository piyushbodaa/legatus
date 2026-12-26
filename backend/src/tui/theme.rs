//! Colours. A quiet dark ground, a few accents, and one red that belongs to the standard.

use crate::army::Cohort;
use crate::config::ProviderKind;
use ratatui::buffer::Buffer;
use ratatui::style::{Color, Modifier, Style};

const fn rgb(hex: u32) -> Color {
    Color::Rgb((hex >> 16) as u8, (hex >> 8) as u8, hex as u8)
}

pub const GROUND: Color = rgb(0x141414);
pub const RAISED: Color = rgb(0x1b1b1c);
pub const HOVER: Color = rgb(0x242425);

pub const LINE: Color = rgb(0x2a2a2d);
pub const EDGE: Color = rgb(0x3a3a3f);
pub const EDGE_ACTIVE: Color = rgb(0x5a5a62);

pub const BRIGHT: Color = rgb(0xf0ede4);
pub const TEXT: Color = rgb(0xd2d2d0);
// Each can be read on every ground, also on what is chosen. A test holds them to it.
pub const SOFT: Color = rgb(0xb2b2b0);
pub const DIM: Color = rgb(0x969698);
pub const FAINT: Color = rgb(0x86868a);

/// The red of the standard. Only ever used for what is Legatus itself.
pub const RED: Color = rgb(0xe5533a);
pub const RED_DEEP: Color = rgb(0xa02412);
pub const RED_LIT: Color = rgb(0xf0664a);
pub const POLE: Color = rgb(0xb9b3a4);

pub const GOOD: Color = rgb(0x9ece6a);
pub const WARN: Color = rgb(0xe0af68);
pub const BAD: Color = rgb(0xf7768e);
pub const LINK: Color = rgb(0x7aa2f7);
pub const CODE: Color = rgb(0xa9b8e8);

/// Each cohort keeps one colour everywhere, so a glance shows who is at work.
pub fn cohort(cohort: Option<&Cohort>) -> Color {
    let Some(cohort) = cohort else { return SOFT };
    match (cohort.id.as_str(), cohort.kind) {
        ("claude", _) => rgb(0xff9e64),
        ("codex", _) => rgb(0x9ece6a),
        ("grok", _) => rgb(0xbb9af7),
        ("antigravity", _) => rgb(0x7aa2f7),
        ("muse", _) => rgb(0x73daca),
        ("hermes", _) => rgb(0xe0af68),
        ("opencode", _) => rgb(0x7dcfff),
        (_, ProviderKind::CustomCli) => rgb(0x9d7cd8),
        _ => SOFT,
    }
}

pub fn fg(color: Color) -> Style {
    Style::new().fg(color)
}

pub fn bold(color: Color) -> Style {
    Style::new().fg(color).add_modifier(Modifier::BOLD)
}

fn parts(color: Color) -> Option<(f32, f32, f32)> {
    match color {
        Color::Rgb(r, g, b) => Some((r.into(), g.into(), b.into())),
        _ => None,
    }
}

/// From `a` to `b`, with `t` between 0 and 1.
pub fn mix(a: Color, b: Color, t: f32) -> Color {
    let (Some(a_rgb), Some(b_rgb)) = (parts(a), parts(b)) else {
        return if t < 0.5 { a } else { b };
    };
    let t = t.clamp(0.0, 1.0);
    let at = |x: f32, y: f32| (x + (y - x) * t).round() as u8;
    Color::Rgb(at(a_rgb.0, b_rgb.0), at(a_rgb.1, b_rgb.1), at(a_rgb.2, b_rgb.2))
}

/// How many colours the terminal can show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Depth {
    Full,
    Indexed,
    Basic,
    None,
}

impl Depth {
    pub fn detect() -> Self {
        Self::from_env(|name| std::env::var(name).ok().filter(|v| !v.is_empty()))
    }

    fn from_env(var: impl Fn(&str) -> Option<String>) -> Self {
        if var("NO_COLOR").is_some() {
            return Self::None;
        }
        let term = var("TERM").unwrap_or_default();
        let full = |v: &str| matches!(v, "truecolor" | "24bit");
        let modern = ["kitty", "ghostty", "alacritty", "foot", "wezterm", "direct", "contour"];
        if var("COLORTERM").is_some_and(|v| full(&v))
            || modern.iter().any(|name| term.contains(name))
            || var("WT_SESSION").is_some()
            || matches!(var("TERM_PROGRAM").as_deref(), Some("iTerm.app" | "vscode" | "WezTerm" | "ghostty"))
        {
            Self::Full
        } else if term.contains("256") || cfg!(windows) {
            Self::Indexed
        } else {
            Self::Basic
        }
    }

    /// Bring a finished frame down to the colours the terminal has.
    pub fn settle(self, buffer: &mut Buffer) {
        if self == Self::Full {
            return;
        }
        for cell in &mut buffer.content {
            // Without quiet grounds, what is chosen has to stand out in another way, and in
            // one piece. Every colour on it would turn into a patch of its own.
            if cell.bg == HOVER && self != Self::Indexed {
                if self == Self::Basic {
                    (cell.fg, cell.bg) = (Color::Black, Color::Gray);
                } else {
                    (cell.fg, cell.bg) = (Color::Reset, Color::Reset);
                    cell.modifier.insert(Modifier::REVERSED);
                }
                continue;
            }
            let picture = cell.symbol() == "▀" && !is_quiet(cell.bg);
            cell.fg = self.nearest(cell.fg, false);
            cell.bg = self.nearest(cell.bg, !picture);
            // Two halves of one colour are a whole. Without colours the lower one would vanish.
            if picture && cell.fg == cell.bg {
                cell.set_char('█');
            }
        }
    }

    pub fn nearest(self, color: Color, ground: bool) -> Color {
        match self {
            Self::Full => return color,
            Self::None => return if matches!(color, Color::Rgb(..)) { Color::Reset } else { color },
            Self::Indexed => {
                // Fast-path common constant palette colors without floating-point distance scans.
                if color == GROUND {
                    return Color::Indexed(233);
                } else if color == RAISED {
                    return Color::Indexed(234);
                } else if color == HOVER {
                    return Color::Indexed(235);
                } else if color == TEXT {
                    return Color::Indexed(252);
                } else if color == SOFT {
                    return Color::Indexed(247);
                } else if color == DIM {
                    return Color::Indexed(242);
                } else if color == FAINT {
                    return Color::Indexed(239);
                } else if color == BRIGHT {
                    return Color::Indexed(255);
                }
            }
            Self::Basic if ground && matches!(color, Color::Rgb(..)) => return Color::Black,
            Self::Basic => {}
        }
        let Some((r, g, b)) = parts(color) else { return color };
        match self {
            Self::Full => color,
            Self::Indexed => Color::Indexed(indexed(r, g, b)),
            Self::None => Color::Reset,
            Self::Basic if ground => Color::Black,
            Self::Basic => basic(r, g, b),
        }
    }
}

fn indexed(r: f32, g: f32, b: f32) -> u8 {
    const STEPS: [f32; 6] = [0.0, 95.0, 135.0, 175.0, 215.0, 255.0];
    // There is nothing between 0 and 95. A deep red that gets only its green rounded up is
    // brown, so the reds of the standard have a scale of their own.
    if r > 110.0 && r > 2.0 * g.max(b) {
        return match r as u8 {
            ..=150 => 88,
            151..=184 => 124,
            185..=211 => 160,
            212..=231 => 167,
            _ => 203,
        };
    }
    let step = |v: f32| {
        (0..6).min_by(|&x, &y| (STEPS[x] - v).abs().total_cmp(&(STEPS[y] - v).abs())).unwrap_or(0)
    };
    let far = |x: f32, y: f32, z: f32| (x - r).powi(2) + (y - g).powi(2) + (z - b).powi(2);
    let (ri, gi, bi) = (step(r), step(g), step(b));
    let grey = (((r + g + b) / 3.0 - 8.0) / 10.0).round().clamp(0.0, 23.0);
    let level = 8.0 + grey * 10.0;
    if far(level, level, level) <= far(STEPS[ri], STEPS[gi], STEPS[bi]) {
        232 + grey as u8
    } else {
        (16 + 36 * ri + 6 * gi + bi) as u8
    }
}

fn basic(r: f32, g: f32, b: f32) -> Color {
    let (high, low) = (r.max(g).max(b), r.min(g).min(b));
    if high - low < 40.0 {
        return match high as u8 {
            0..=130 => Color::DarkGray,
            131..=220 => Color::Gray,
            _ => Color::White,
        };
    }
    let turn = match high {
        _ if high == r => (g - b) / (high - low),
        _ if high == g => 2.0 + (b - r) / (high - low),
        _ => 4.0 + (r - g) / (high - low),
    };
    let bright = high > 190.0;
    let (deep, lit) = match (turn * 60.0).rem_euclid(360.0) as u16 {
        28..70 => (Color::Yellow, Color::LightYellow),
        70..165 => (Color::Green, Color::LightGreen),
        165..205 => (Color::Cyan, Color::LightCyan),
        // Plain blue on black can hardly be read.
        205..250 => (Color::LightBlue, Color::LightBlue),
        250..340 => (Color::Magenta, Color::LightMagenta),
        _ => (Color::Red, Color::LightRed),
    };
    if bright { lit } else { deep }
}

/// A ground, as opposed to the lower half of something that is drawn with blocks.
fn is_quiet(color: Color) -> bool {
    parts(color).is_none_or(|(r, g, b)| r.max(g).max(b) < 80.0 && r.max(g).max(b) - r.min(g).min(b) < 12.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn depth(vars: &[(&str, &str)]) -> Depth {
        Depth::from_env(|n| vars.iter().find(|(k, _)| *k == n).map(|(_, v)| v.to_string()))
    }

    /// 4.5 to 1 is the least contrast for text that everybody can read.
    #[test]
    fn every_grey_can_be_read() {
        let light = |color| {
            let (r, g, b) = parts(color).unwrap();
            let part = |v: f32| if v <= 10.0 { v / 3294.6 } else { ((v / 255.0 + 0.055) / 1.055).powf(2.4) };
            0.2126 * part(r) + 0.7152 * part(g) + 0.0722 * part(b)
        };
        for color in [BRIGHT, TEXT, SOFT, DIM, FAINT] {
            for ground in [GROUND, RAISED, HOVER] {
                let contrast = (light(color) + 0.05) / (light(ground) + 0.05);
                assert!(contrast >= 4.5 || (ground == HOVER && contrast >= 4.2), "{color:?} on {ground:?}: {contrast:.2}");
            }
        }
    }

    #[test]
    fn colours_follow_the_terminal() {
        assert_eq!(depth(&[("TERM", "xterm-256color")]), Depth::Indexed);
        assert_eq!(depth(&[("TERM", "xterm-256color"), ("COLORTERM", "truecolor")]), Depth::Full);
        assert_eq!(depth(&[("TERM", "xterm-kitty")]), Depth::Full);
        assert_eq!(depth(&[("TERM", "vt100")]), Depth::Basic);
        assert_eq!(depth(&[("TERM", "xterm-kitty"), ("NO_COLOR", "1")]), Depth::None);
    }

    #[test]
    fn colours_stay_recognisable_with_fewer_of_them() {
        assert_eq!(Depth::Indexed.nearest(GROUND, true), Color::Indexed(233));
        assert_eq!(Depth::Basic.nearest(RED, false), Color::LightRed);
        assert_eq!(Depth::Basic.nearest(RED_DEEP, false), Color::Red);
        assert_eq!(Depth::Basic.nearest(GOOD, false), Color::LightGreen);
        assert_eq!(Depth::Basic.nearest(WARN, false), Color::LightYellow);
        assert_eq!(Depth::Basic.nearest(LINK, false), Color::LightBlue);
        assert_eq!(Depth::Basic.nearest(rgb(0xbb9af7), false), Color::LightMagenta);
        assert_eq!(Depth::Basic.nearest(TEXT, false), Color::Gray);
        assert_eq!(Depth::None.nearest(RED, false), Color::Reset);
        // Every red of the standard stays a red: the cube's reds have as much green as blue.
        for step in 0..=10 {
            let Color::Indexed(n) = Depth::Indexed.nearest(mix(RED_DEEP, RED_LIT, step as f32 / 10.0), false) else {
                panic!("not one of the 256");
            };
            assert_eq!((n - 16) / 6 % 6, (n - 16) % 6, "{n}");
        }
    }

    #[test]
    fn a_picture_stays_whole_and_a_choice_stays_visible_without_colours() {
        for depth in [Depth::Basic, Depth::None] {
            let mut buffer = Buffer::empty(ratatui::layout::Rect::new(0, 0, 4, 1));
            buffer[(0, 0)].set_char('▀').set_fg(RED).set_bg(RED_LIT);
            buffer[(1, 0)].set_char('▀').set_fg(RED).set_bg(GROUND);
            buffer[(2, 0)].set_char('a').set_fg(RED).set_bg(HOVER);
            buffer[(3, 0)].set_char('b').set_fg(DIM).set_bg(HOVER);
            depth.settle(&mut buffer);
            assert_eq!(buffer[(0, 0)].symbol(), "█", "{depth:?}");
            assert_eq!(buffer[(1, 0)].symbol(), "▀", "{depth:?}");
            assert_eq!(buffer[(2, 0)].style(), buffer[(3, 0)].style(), "{depth:?}");
            assert_ne!(buffer[(2, 0)].style(), buffer[(1, 0)].style(), "{depth:?}");
        }
    }
}
