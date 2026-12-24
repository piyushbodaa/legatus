//! Exact GrokNight theme, glyphs, color blending, and diagonal shimmer math
//! ported from xAI's open-source `xai-org/grok-build` (`groknight.rs`, `glyphs.rs`, `logo.rs`).

use crate::models::{BoardAgentState, BoardStatus};
use ratatui::style::{Color, Style};
use std::sync::OnceLock;
use std::time::Instant;

const fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color::Rgb(r, g, b)
}

/// Exact Grok Build (`groknight.rs`) palette — neutral gray base anchored at `#141414` / `#e1e1e1`
/// paired with TokyoNight Night accents.
#[allow(dead_code)]
pub struct Theme;

#[allow(dead_code)]
impl Theme {
    // ── Backgrounds (groknight.rs) ───────────────────────────────────────
    pub const BG_TERMINAL: Color = rgb(10, 10, 10); // #0a0a0a
    pub const BG_DARKEST: Color = rgb(12, 12, 12); // #0c0c0c
    pub const BG_STORM_DARK: Color = rgb(17, 17, 17); // #111111
    pub const BG_BASE: Color = rgb(20, 20, 20); // #141414, main canvas bg
    pub const BG_DARK: Color = rgb(28, 28, 28); // #1c1c1c, code blocks / elevated cards
    pub const BG_HIGHLIGHT: Color = rgb(36, 36, 36); // #242424, selected row / menu highlight
    pub const BG_HOVER: Color = rgb(44, 44, 44); // #2c2c2c
    pub const BG_VISUAL: Color = rgb(54, 54, 54); // #363636

    // ── Borders (groknight.rs) ───────────────────────────────────────────
    pub const HOVER_BORDER: Color = rgb(30, 30, 34); // #1e1e22
    pub const PROMPT_BORDER: Color = rgb(50, 50, 55); // #323237
    pub const SELECTION_BORDER: Color = rgb(60, 60, 65); // #3c3c41
    pub const PROMPT_BORDER_ACTIVE: Color = rgb(80, 80, 88); // #505058

    // ── Text / Grays (groknight.rs) ──────────────────────────────────────
    pub const TEXT_PRIMARY: Color = rgb(225, 225, 225); // #e1e1e1
    pub const TEXT_SECONDARY: Color = rgb(200, 200, 200); // #c8c8c8
    pub const GRAY_BRIGHT: Color = rgb(120, 120, 120); // #787878 (DARK5)
    pub const GRAY: Color = rgb(108, 108, 108); // #6c6c6c (COMMENT)
    pub const DARK3: Color = rgb(90, 90, 90); // #5a5a5a
    pub const GRAY_DIM: Color = rgb(88, 88, 88); // #585858
    pub const FG_GUTTER: Color = rgb(65, 65, 65); // #414141

    // ── Accents (TokyoNight Night from groknight.rs) ─────────────────────
    pub const BLUE: Color = rgb(122, 162, 247); // #7aa2f7 — accent_system, fuzzy_accent
    pub const BLUE0: Color = rgb(61, 89, 161); // #3d59a1
    pub const BLUE1: Color = rgb(58, 149, 171); // #3a95ab — md_code
    pub const CYAN: Color = rgb(125, 207, 255); // #7dcfff — running
    pub const GREEN: Color = rgb(158, 206, 106); // #9ece6a — accent_success
    pub const GREEN1: Color = rgb(115, 218, 202); // #73daca
    pub const MAGENTA: Color = rgb(187, 154, 247); // #bb9af7 — accent_assistant / running / verify
    pub const ORANGE: Color = rgb(255, 158, 100); // #ff9e64 — path
    pub const PURPLE: Color = rgb(157, 124, 216); // #9d7cd8
    pub const RED: Color = rgb(247, 118, 142); // #f7768e — accent_error
    pub const TEAL: Color = rgb(26, 188, 156); // #1abc9c — accent_model, h1
    pub const YELLOW: Color = rgb(224, 175, 104); // #e0af68 — command, warning
    pub const ACCENT_PLAN: Color = rgb(255, 219, 141); // #ffdb8d
    pub const LINK_FG: Color = rgb(122, 166, 218); // #7aa6da

    // ── Exact Grok Build semantic aliases ────────────────────────────────
    pub const ACCENT_USER: Color = Self::TEXT_SECONDARY;
    pub const ACCENT_ASSISTANT: Color = Self::MAGENTA;
    pub const ACCENT_RUNNING: Color = Self::MAGENTA;
    pub const ACCENT_TOOL: Color = Self::GRAY_BRIGHT;
    pub const ACCENT_SYSTEM: Color = Self::BLUE;
    pub const ACCENT_SUCCESS: Color = Self::GREEN;
    pub const ACCENT_ERROR: Color = Self::RED;
    pub const ACCENT_MODEL: Color = Self::TEAL;
    pub const WARNING: Color = Self::YELLOW;

    pub fn cli_color(route_or_provider: &str) -> Color {
        let lower = route_or_provider.to_lowercase();
        if lower.contains("grok") {
            Self::MAGENTA
        } else if lower.contains("codex") || lower.contains("openai") {
            Self::GREEN
        } else if lower.contains("claude") || lower.contains("anthropic") {
            Self::ORANGE
        } else if lower.contains("agy") || lower.contains("gemini") {
            Self::BLUE
        } else if lower.contains("muse") {
            Self::TEAL
        } else if lower.contains("hermes") {
            Self::YELLOW
        } else if lower.contains("mock") || lower.contains("ollama") {
            Self::GRAY_BRIGHT
        } else {
            Self::CYAN
        }
    }

    pub fn cli_short_name(route_or_provider: &str) -> &'static str {
        let lower = route_or_provider.to_lowercase();
        if lower.contains("grok") {
            "grok"
        } else if lower.contains("codex") {
            "codex"
        } else if lower.contains("claude") {
            "claude"
        } else if lower.contains("agy") {
            "agy"
        } else if lower.contains("muse") {
            "muse"
        } else if lower.contains("hermes") {
            "hermes"
        } else if lower.contains("openai") {
            "openai"
        } else if lower.contains("anthropic") {
            "anthropic"
        } else if lower.contains("gemini") {
            "gemini"
        } else if lower.contains("ollama") {
            "ollama"
        } else if lower.contains("mock") {
            "sim"
        } else {
            "swarm"
        }
    }

    pub fn department_color(dept: &str) -> Color {
        match dept.to_lowercase().as_str() {
            "epd" | "engineering" | "core" | "core product" => Self::ORANGE,
            "product" | "design" | "growth" => Self::MAGENTA,
            "security" | "qa" | "trust" => Self::RED,
            "ops" | "operations" | "devops" | "infra" => Self::TEAL,
            "sales" | "marketing" => Self::BLUE,
            "admin" | "finance" => Self::YELLOW,
            _ => Self::GREEN1,
        }
    }

    pub fn agent_state_color(state: BoardAgentState) -> Color {
        match state {
            BoardAgentState::Working => Self::ACCENT_RUNNING,
            BoardAgentState::Waiting => Self::GRAY_DIM,
            BoardAgentState::Paused => Self::WARNING,
            BoardAgentState::Stopped => Self::ACCENT_ERROR,
        }
    }

    pub fn board_status_style(status: BoardStatus) -> Style {
        match status {
            BoardStatus::Active => Style::default().fg(Self::ACCENT_SUCCESS),
            BoardStatus::Paused => Style::default().fg(Self::WARNING),
            BoardStatus::Stopped => Style::default().fg(Self::ACCENT_ERROR),
        }
    }
}

/// Exact chrome glyphs from `xai-grok-pager-render/src/glyphs.rs`.
#[allow(dead_code)]
pub mod glyphs {
    pub const PROMPT_ARROW: &str = "\u{276F} "; // "❯ "
    pub const SELECTION_BAR: &str = "\u{2759}"; // "❙"
    pub const DIAMOND_FILLED: &str = "\u{25C6}"; // "◆"
    pub const DIAMOND_HOLLOW: &str = "\u{25C7}"; // "◇"
    pub const DIAMOND_DOTTED: &str = "\u{25C8}"; // "◈"
    pub const CHECK_MARK: &str = "\u{2713}"; // "✓"
    pub const BALLOT_X: &str = "\u{2717}"; // "✗"
    pub const TOKEN_ARROW: &str = "\u{21E3}"; // "⇣"
    pub const BRANCH_ICON: &str = "\u{2387}"; // "⎇"
    pub const BRAILLE_SPINNER: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
    pub const MONITOR_FRAMES: &[&str] = &["○", "◎", "◉", "◎"];

    pub fn spinner(tick: u64) -> &'static str {
        BRAILLE_SPINNER[(tick as usize) % BRAILLE_SPINNER.len()]
    }
}

/// Exact Grok Build orbital Braille emblem (`logo07.txt` style) — compact 7×14 Braille ring + slash,
/// rendered with Grok Build's exact diagonal raised-cosine shimmer animation (`welcome/logo.rs`).
pub const HERO_LOGO_BRAILLE: &[&str] = &[
    "⠀⠀⠀⠀⠀⠀⣀⣀⡀⠀⠀⠀⢀⠄",
    "⠀⠀⠀⣠⣾⠿⠛⠛⠛⠛⢀⡴⠁⠀",
    "⠀⠀⣼⡟⠁⠀⠀⠀⢀⡴⠻⣿⡀⠀",
    "⠀⠀⣿⡇⠀⠀⠀⠔⠁⠀⠀⣿⡇⠀",
    "⠀⠀⢹⣷⠀⠀⠀⠀⠀⢀⣴⡿⠀⠀",
    "⠀⢀⠞⠁⠠⢶⣶⣶⣶⠿⠋⠀⠀⠀",
    "⠐⠁⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀",
];

pub fn anim_phase_secs() -> f32 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f32()
}

/// Exact shimmer curve from `xai-grok-pager/src/views/welcome/logo.rs`:
/// a raised-cosine sheen sweeps bottom-left → top-right over 1.3s every 4s cycle with a gentle 5s breath.
pub fn shine_opacity(diag: f32, secs: f32) -> f32 {
    const BAND: f32 = 0.38;
    const CYCLE: f32 = 4.0;
    const SWEEP_FRAC: f32 = 0.32;
    const SHINE: f32 = 0.33;
    const PULSE: f32 = 0.06;
    const PULSE_SECS: f32 = 5.0;

    let p = (secs % CYCLE) / CYCLE;
    let q = (p / SWEEP_FRAC).min(1.0);
    let band_pos = -BAND + q * (1.0 + 2.0 * BAND);
    let pulse = PULSE * (0.5 - 0.5 * (std::f32::consts::TAU * secs / PULSE_SECS).cos());

    let d = (diag - band_pos).abs();
    let shine = if d < BAND {
        0.5 * (1.0 + (std::f32::consts::PI * d / BAND).cos())
    } else {
        0.0
    };
    (pulse + SHINE * shine).clamp(0.0, 1.0)
}

/// Linear RGB blend matching `xai-grok-pager-render/src/render/color.rs`.
pub fn blend_color(base: Color, target: Color, alpha: f32) -> Color {
    let a = alpha.clamp(0.0, 1.0);
    if let (Color::Rgb(r1, g1, b1), Color::Rgb(r2, g2, b2)) = (base, target) {
        let lerp = |c1: u8, c2: u8| -> u8 {
            ((c1 as f32) + ((c2 as f32) - (c1 as f32)) * a).round() as u8
        };
        Color::Rgb(lerp(r1, r2), lerp(g1, g2), lerp(b1, b2))
    } else {
        base
    }
}

/// Format compact current directory path like Grok Build's `location.rs` (`~/Legatus/backend`).
pub fn display_cwd() -> String {
    let cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|_| ".".to_string());
    if let Ok(home) = std::env::var("HOME")
        && let Some(stripped) = cwd.strip_prefix(&home)
    {
        return format!("~{stripped}");
    }
    cwd
}

/// Detect current git branch without blocking (reads `.git/HEAD` directly if present).
pub fn detect_git_branch() -> Option<String> {
    let mut dir = std::env::current_dir().ok()?;
    loop {
        let head = dir.join(".git").join("HEAD");
        if head.is_file() {
            let content = std::fs::read_to_string(head).ok()?;
            let trimmed = content.trim();
            if let Some(branch) = trimmed.strip_prefix("ref: refs/heads/") {
                return Some(branch.to_string());
            }
            return Some(trimmed.chars().take(7).collect());
        }
        if !dir.pop() {
            break;
        }
    }
    None
}
