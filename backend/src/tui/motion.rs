//! Movement. Everything that moves has a reason to, and stops when the reason is gone.

use crate::tui::theme::{self, mix};
use ratatui::style::Color;
use ratatui::text::Span;
use std::time::{Duration, Instant};

/// Time between frames while something moves.
pub const FRAME: Duration = Duration::from_millis(33);

/// Fast at first, gentle at the end.
pub fn ease_out(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

pub fn ease_in_out(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// How far along something is that began at `start`, from 0 to 1.
pub fn progress(start: Instant, now: Instant, millis: u64) -> f32 {
    let gone = now.saturating_duration_since(start).as_secs_f32() * 1000.0;
    (gone / millis as f32).clamp(0.0, 1.0)
}

/// Eight soldiers share a tent. One falls in after the other, and then they start again.
const TENT: [&str; 14] = ["⡀", "⣀", "⣄", "⣤", "⣦", "⣶", "⣷", "⣿", "⣾", "⣶", "⣴", "⣤", "⣠", "⣀"];

/// The sign of an agent at work. `seed` keeps two agents from moving in step.
pub fn tent(clock: f32, seed: usize) -> &'static str {
    TENT[((clock * 11.0) as usize + seed * 5) % TENT.len()]
}

/// A soft light that passes over a few words while something is going on.
pub fn shimmer(text: &str, clock: f32, low: Color, high: Color) -> Vec<Span<'static>> {
    let count = text.chars().count() as f32;
    let at = (clock * 14.0) % (count + 14.0) - 5.0;
    text.chars()
        .enumerate()
        .map(|(i, c)| {
            let near = (1.0 - (i as f32 - at).abs() / 5.0).max(0.0);
            Span::styled(c.to_string(), theme::fg(mix(low, high, near)))
        })
        .collect()
}

/// Shows text that arrives in bursts as an even flow.
#[derive(Debug, Clone, Default)]
pub struct Flow {
    shown: usize,
}

impl Flow {
    /// How much of `total` characters to show now. The further behind, the faster it goes.
    pub fn advance(&mut self, total: usize) -> usize {
        let behind = total.saturating_sub(self.shown);
        self.shown = (self.shown + behind.div_ceil(5)).min(total);
        self.shown
    }

    pub fn shown(&self) -> usize {
        self.shown
    }

    pub fn restart(&mut self) {
        self.shown = 0;
    }

    pub fn skip_to(&mut self, total: usize) {
        self.shown = total;
    }
}

/// `42s`, `3m 05s`, `1h 12m`.
pub fn duration(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m {:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h {:02}m", seconds / 3600, seconds % 3600 / 60),
    }
}

/// `now`, `5m`, `3h`, `2d`, `6w`.
pub fn age(seconds: i64) -> String {
    match seconds {
        ..60 => "now".into(),
        60..3600 => format!("{}m", seconds / 60),
        3600..86_400 => format!("{}h", seconds / 3600),
        86_400..1_209_600 => format!("{}d", seconds / 86_400),
        _ => format!("{}w", seconds / 604_800),
    }
}

/// `940`, `12k`, `1.4M`.
pub fn amount(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..10_000 => format!("{:.1}k", n as f64 / 1e3),
        10_000..1_000_000 => format!("{}k", n / 1_000),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_flows_and_catches_up() {
        let mut flow = Flow::default();
        let first = flow.advance(100);
        assert!(first > 0 && first < 100);
        for _ in 0..40 {
            flow.advance(100);
        }
        assert_eq!(flow.shown(), 100);
        assert_eq!(flow.advance(101), 101);
    }

    #[test]
    fn numbers_read_naturally() {
        assert_eq!(duration(42), "42s");
        assert_eq!(duration(185), "3m 05s");
        assert_eq!(duration(4320), "1h 12m");
        assert_eq!(age(20), "now");
        assert_eq!(age(7300), "2h");
        assert_eq!(amount(940), "940");
        assert_eq!(amount(12_400), "12k");
        assert_eq!(amount(1_430_000), "1.4M");
    }
}
