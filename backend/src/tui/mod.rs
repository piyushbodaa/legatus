pub mod graph_widget;
pub mod state;
pub mod theme;
pub mod views;

use crate::orchestrator::OrchestratorEngine;
use anyhow::Result;
use crossterm::{
    event::{
        self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEvent, KeyEventKind,
        KeyModifiers, MouseEventKind,
    },
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode},
};
use ratatui::{Terminal, backend::CrosstermBackend};
use state::{ActiveTab, CLI_ROUTE_PRESETS, EnlistForm, GraphScope, Modal, NewBoardForm, TuiApp};
use std::io;
use std::time::Duration;

/// Launch the Grok-Build-styled Legatus TUI.
pub async fn run_tui(
    engine: OrchestratorEngine,
    initial_board_id: Option<&str>,
    launch_demo: bool,
) -> Result<()> {
    let original_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let _ = execute!(io::stdout(), LeaveAlternateScreen, DisableMouseCapture);
        original_hook(info);
    }));

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    terminal.clear()?;

    let mut rx = engine.events.subscribe();
    let mut app = TuiApp::new(engine, initial_board_id);
    if launch_demo {
        app.launch_demo_swarm();
        app.tab = ActiveTab::Board;
    }

    let mut tick_interval = tokio::time::interval(Duration::from_millis(80));
    let mut run_result: Result<()> = Ok(());

    while !app.should_quit {
        if let Err(e) = terminal.draw(|f| views::draw(f, &app)) {
            run_result = Err(e.into());
            break;
        }

        while let Ok(ev) = rx.try_recv() {
            app.on_swarm_event(ev);
        }

        if event::poll(Duration::from_millis(40))? {
            match event::read()? {
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    handle_key_event(&mut app, key);
                }
                Event::Mouse(mouse) => match mouse.kind {
                    MouseEventKind::ScrollUp => {
                        app.follow_tail = false;
                        app.board_scroll_offset = app.board_scroll_offset.saturating_sub(3);
                    }
                    MouseEventKind::ScrollDown => {
                        app.board_scroll_offset = app.board_scroll_offset.saturating_add(3);
                    }
                    _ => {}
                },
                _ => {}
            }
        } else {
            tokio::select! {
                _ = tick_interval.tick() => {
                    app.on_tick();
                }
                recv = rx.recv() => {
                    if let Ok(ev) = recv {
                        app.on_swarm_event(ev);
                    }
                }
            }
        }
    }

    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableMouseCapture
    )?;
    terminal.show_cursor()?;

    run_result
}

/// Grok Build direct-prompt keyboard model:
/// Prompt is always ready (`❯ Type a message...`); shortcuts use `ctrl+a/g/n/e/d/b/p/q/c`.
pub fn handle_key_event(app: &mut TuiApp, key: KeyEvent) {
    if key.modifiers.contains(KeyModifiers::CONTROL)
        && matches!(key.code, KeyCode::Char('c') | KeyCode::Char('q'))
    {
        app.should_quit = true;
        return;
    }

    if !matches!(app.modal, Modal::None) {
        handle_modal_key(app, key);
        return;
    }

    if key.modifiers.contains(KeyModifiers::CONTROL) {
        match key.code {
            KeyCode::Char('a') => {
                app.tab = if app.tab == ActiveTab::Dashboard && app.active_board.is_some() {
                    ActiveTab::Board
                } else {
                    ActiveTab::Dashboard
                };
                return;
            }
            KeyCode::Char('g') => {
                if app.tab == ActiveTab::Graph {
                    app.graph_scope = match app.graph_scope {
                        GraphScope::ActiveBoard => GraphScope::GlobalGalaxy,
                        GraphScope::GlobalGalaxy => GraphScope::ActiveBoard,
                    };
                } else {
                    app.tab = ActiveTab::Graph;
                }
                return;
            }
            KeyCode::Char('b') => {
                app.select_next_board();
                return;
            }
            KeyCode::Char('d') => {
                app.launch_demo_swarm();
                app.tab = ActiveTab::Board;
                return;
            }
            KeyCode::Char('e') => {
                app.modal = Modal::Enlist(EnlistForm::default());
                return;
            }
            KeyCode::Char('n') => {
                app.modal = Modal::NewBoard(NewBoardForm::default());
                return;
            }
            KeyCode::Char('p') => {
                app.toggle_pause_active_board();
                return;
            }
            KeyCode::Char('x') => {
                app.stop_active_board();
                return;
            }
            KeyCode::Char('r') => {
                app.refresh_data();
                app.set_banner("refreshed");
                return;
            }
            KeyCode::Char('u') => {
                app.composer_input.clear();
                return;
            }
            _ => {}
        }
    }

    if key.modifiers.contains(KeyModifiers::ALT) {
        match key.code {
            KeyCode::Char('1') => {
                app.tab = ActiveTab::Welcome;
                return;
            }
            KeyCode::Char('2') => {
                app.tab = ActiveTab::Dashboard;
                return;
            }
            KeyCode::Char('3') => {
                app.tab = ActiveTab::Board;
                return;
            }
            KeyCode::Char('4') => {
                app.tab = ActiveTab::Graph;
                return;
            }
            _ => {}
        }
    }

    match key.code {
        KeyCode::F(1) => app.tab = ActiveTab::Dashboard,
        KeyCode::F(2) => app.tab = ActiveTab::Board,
        KeyCode::F(3) => app.tab = ActiveTab::Graph,
        KeyCode::BackTab => app.tab = app.tab.next(),

        KeyCode::Up => app.select_prev_item(),
        KeyCode::Down => app.select_next_item(),
        KeyCode::PageUp => {
            app.follow_tail = false;
            app.board_scroll_offset = app.board_scroll_offset.saturating_sub(8);
        }
        KeyCode::PageDown => {
            app.board_scroll_offset = app.board_scroll_offset.saturating_add(8);
        }
        KeyCode::End => app.follow_tail = true,

        KeyCode::Esc => {
            if !app.composer_input.is_empty() {
                app.composer_input.clear();
            } else if app.tab != ActiveTab::Welcome {
                app.tab = ActiveTab::Dashboard;
            }
        }
        KeyCode::Tab => app.autocomplete(),
        KeyCode::Enter => app.submit_composer(),
        KeyCode::Backspace => {
            app.composer_input.pop();
            app.autocomplete_idx = 0;
        }
        KeyCode::Char(c) => {
            app.composer_input.push(c);
            app.autocomplete_idx = 0;
        }
        _ => {}
    }
}

fn handle_modal_key(app: &mut TuiApp, key: KeyEvent) {
    match &mut app.modal {
        Modal::None => {}
        Modal::Help => {
            if matches!(
                key.code,
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter | KeyCode::Char('?')
            ) {
                app.modal = Modal::None;
            }
        }
        Modal::Enlist(form) => match key.code {
            KeyCode::Esc => app.modal = Modal::None,
            KeyCode::Tab | KeyCode::Down => form.field = (form.field + 1) % 4,
            KeyCode::BackTab | KeyCode::Up => form.field = (form.field + 3) % 4,
            KeyCode::Right if form.field == 2 => {
                form.route_idx = (form.route_idx + 1) % CLI_ROUTE_PRESETS.len();
            }
            KeyCode::Left if form.field == 2 => {
                form.route_idx =
                    (form.route_idx + CLI_ROUTE_PRESETS.len() - 1) % CLI_ROUTE_PRESETS.len();
            }
            KeyCode::Enter => app.submit_enlist_modal(),
            KeyCode::Backspace => match form.field {
                0 => {
                    form.handle.pop();
                }
                1 => {
                    form.role.pop();
                }
                3 => {
                    form.brief.pop();
                }
                _ => {}
            },
            KeyCode::Char(c) => match form.field {
                0 => form.handle.push(c),
                1 => form.role.push(c),
                2 if c == ' ' => {
                    form.route_idx = (form.route_idx + 1) % CLI_ROUTE_PRESETS.len();
                }
                3 => form.brief.push(c),
                _ => {}
            },
            _ => {}
        },
        Modal::NewBoard(form) => match key.code {
            KeyCode::Esc => app.modal = Modal::None,
            KeyCode::Tab | KeyCode::Down => form.field = (form.field + 1) % 5,
            KeyCode::BackTab | KeyCode::Up => form.field = (form.field + 4) % 5,
            KeyCode::Right if form.field == 3 => {
                form.preset_idx = (form.preset_idx + 1) % NewBoardForm::PRESETS.len();
            }
            KeyCode::Left if form.field == 3 => {
                form.preset_idx = (form.preset_idx + NewBoardForm::PRESETS.len() - 1)
                    % NewBoardForm::PRESETS.len();
            }
            KeyCode::Enter => app.submit_new_board_modal(),
            KeyCode::Backspace => match form.field {
                0 => {
                    form.name.pop();
                }
                1 => {
                    form.department.pop();
                }
                2 => {
                    form.goal.pop();
                }
                4 => {
                    form.initial_msg.pop();
                }
                _ => {}
            },
            KeyCode::Char(c) => match form.field {
                0 => form.name.push(c),
                1 => form.department.push(c),
                2 => form.goal.push(c),
                3 if c == ' ' => {
                    form.preset_idx = (form.preset_idx + 1) % NewBoardForm::PRESETS.len();
                }
                4 => form.initial_msg.push(c),
                _ => {}
            },
            _ => {}
        },
    }
}
