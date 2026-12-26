//! The whole interface, driven by keys the way a person drives it. The agents are simulated
//! and do not pause, so an order is carried out in a moment.

use super::app::{Action, App, DRILL_ORDER, Sheet, View};
use super::draw::draw;
use super::feed::{Feed, Msg};
use super::model::{Campaign, Entry, Phase, State};
use crate::army::{Army, Formation};
use crate::config::LegatusConfig;
use crate::models::MissionStatus;
use crate::orchestrator::OrchestratorEngine;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};
use tokio::runtime::Handle;

struct Stage {
    app: App,
    rx: Receiver<Msg>,
    engine: OrchestratorEngine,
}

impl Stage {
    /// `pace` is in percent of how long agents would naturally take.
    fn open(pace: u64) -> Self {
        let mut config = LegatusConfig::drill();
        for provider in config.providers.values_mut() {
            provider.simulated_latency_ms = Some(pace);
        }
        let engine = OrchestratorEngine::new(config).unwrap();
        let statuses: Vec<_> = engine.router.provider_statuses().into_iter().map(|s| s.status).collect();
        let army = Arc::new(Army::muster(&engine.config, &statuses));
        let (tx, rx) = channel();
        let feed = Feed::start(engine.clone(), army, tx, Handle::current());
        Self { app: App::new(feed, PathBuf::from("/work/app"), None, true), rx, engine }
    }

    fn catch_up(&mut self) {
        while let Ok(msg) = self.rx.try_recv() {
            self.app.handle(msg);
        }
        self.app.tick(Instant::now());
    }

    async fn until(&mut self, what: &str, done: impl Fn(&App) -> bool) {
        let start = Instant::now();
        loop {
            self.catch_up();
            if done(&self.app) {
                return;
            }
            assert!(start.elapsed() < Duration::from_secs(30), "it never came to this: {what}");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    }

    fn hold(&mut self, modifiers: KeyModifiers, code: KeyCode) {
        self.app.handle(Msg::Input(Event::Key(KeyEvent::new(code, modifiers))));
    }

    fn press(&mut self, code: KeyCode) {
        self.hold(KeyModifiers::NONE, code);
    }

    fn control(&mut self, key: char) {
        self.hold(KeyModifiers::CONTROL, KeyCode::Char(key));
    }

    fn write(&mut self, text: &str) {
        for c in text.chars() {
            self.press(KeyCode::Char(c));
        }
    }

    fn order(&mut self, text: &str) {
        self.write(text);
        self.press(KeyCode::Enter);
    }

    /// The rows of the screen as text.
    fn screen(&mut self, wide: u16, high: u16) -> Vec<String> {
        let area = Rect::new(0, 0, wide, high);
        let mut buffer = Buffer::empty(area);
        if let Some((x, y)) = draw(&mut self.app, area, &mut buffer) {
            assert!(x < wide && y < high, "the cursor is outside at {wide}x{high}");
        }
        (0..high).map(|y| (0..wide).map(|x| buffer[(x, y)].symbol()).collect::<String>().trim_end().into()).collect()
    }

    fn sees(&mut self, text: &str) -> bool {
        self.screen(130, 44).iter().any(|row| row.contains(text))
    }

    /// Nothing may ever go wrong because of the size of the window.
    fn in_every_window(&mut self) {
        for wide in [1, 20, 36, 41, 60, 72, 80, 100, 108, 130, 210] {
            for high in [1, 5, 9, 11, 14, 17, 24, 30, 44, 70] {
                self.screen(wide, high);
            }
        }
    }
}

fn is_done(app: &App) -> bool {
    app.campaign.as_ref().is_some_and(|c| c.phase == Phase::Done)
}

fn is_quiet(app: &App) -> bool {
    app.campaign.as_ref().is_some_and(|c| !c.is_busy() && c.log.len() > 1)
}

#[tokio::test(flavor = "multi_thread")]
async fn an_order_from_the_first_key_to_the_report() {
    let mut stage = Stage::open(0);
    stage.until("camp is read", |app| app.camp_read).await;
    assert!(stage.sees("Orders to begin with"));
    assert!(stage.sees("Claude Code"));

    // What the drill suggests is there to be sent, or to be written over.
    assert_eq!(stage.app.editor.text(), DRILL_ORDER);
    stage.press(KeyCode::Enter);
    stage.until("the order is done", is_done).await;
    assert_eq!(stage.app.view, View::Campaign);
    let campaign = stage.app.campaign.as_ref().unwrap();
    assert_eq!(campaign.agents.len(), 6, "Legatus and five others");
    assert!(campaign.agents.iter().all(|a| a.state == State::Done && a.live.is_empty()));
    let names: Vec<&str> = campaign.agents.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, ["Legatus", "survey", "server", "interface", "tests", "review"], "in the order of the plan");
    assert!(stage.sees("This was a drill."));

    // Into an agent, on to the next one, and all the way out again.
    stage.press(KeyCode::Down);
    stage.press(KeyCode::Enter);
    assert_eq!(stage.app.view, View::Agent);
    assert!(stage.sees("Ran cargo test keys") || stage.sees("Read src/session.rs"));
    stage.press(KeyCode::Tab);
    stage.press(KeyCode::Esc);
    assert_eq!(stage.app.view, View::Campaign);
    stage.press(KeyCode::Tab);
    assert!(stage.app.map && stage.sees("report"));
    stage.press(KeyCode::Esc);
    stage.press(KeyCode::Esc);
    assert_eq!(stage.app.view, View::Camp);
    stage.until("camp lists it", |app| app.camp.len() == 1 && app.camp[0].status == "completed").await;
    assert!(stage.sees("Campaigns"));

    // And back in, by choosing it.
    stage.press(KeyCode::Down);
    stage.press(KeyCode::Enter);
    stage.until("it is open again", |app| app.view == View::Campaign).await;
    assert!(is_done(&stage.app));
}

#[tokio::test(flavor = "multi_thread")]
async fn every_screen_fits_every_window() {
    let mut stage = Stage::open(0);
    stage.in_every_window();
    stage.until("camp is read", |app| app.camp_read).await;
    stage.in_every_window();
    stage.press(KeyCode::Down);
    stage.in_every_window();

    for formation in Formation::ALL {
        stage.control('c');
        stage.app.change_formation(formation);
        stage.write("Fix the wide 日本語 text and the 👩‍👩‍👧 in `src/ui.rs`, ");
        stage.write(&"then check every other place where it may be wrong. ".repeat(12));
        stage.in_every_window();
        stage.press(KeyCode::Enter);
        // The first look, while it is still going on.
        stage.until("it is on screen", |app| app.view == View::Campaign).await;
        stage.in_every_window();
        stage.until("it is over", is_quiet).await;
        stage.in_every_window();
        stage.control('g');
        stage.in_every_window();
        stage.control('g');
        for agent in 0..stage.app.campaign.as_ref().unwrap().agents.len() {
            stage.app.agent = agent;
            stage.press(KeyCode::Enter);
            assert_eq!(stage.app.view, View::Agent);
            stage.press(KeyCode::Up);
            stage.press(KeyCode::Enter);
            stage.in_every_window();
            stage.press(KeyCode::Home);
            stage.in_every_window();
            stage.press(KeyCode::Esc);
        }
        stage.write("/");
        stage.in_every_window();
        stage.control('c');
        stage.press(KeyCode::Esc);
        assert_eq!(stage.app.view, View::Camp);
    }

    let note = ("api_shape".to_string(), "server".to_string(), "Two endpoints. ".repeat(60));
    for sheet in [Sheet::Keys, Sheet::Cohorts(3), Sheet::Leave, Sheet::Notes(vec![note; 9])] {
        stage.app.sheet = Some(sheet);
        stage.in_every_window();
    }
}

/// Everything about a campaign that can be seen, without what is only there for a moment.
fn story(campaign: &Campaign) -> Vec<String> {
    let c = campaign;
    let mut lines = vec![format!("{} | {} | {:?} | {} orders", c.title, c.formation, c.phase, c.orders)];
    let tokens = c.usage();
    lines.push(format!("{} in, {} out", tokens.input_tokens, tokens.output_tokens));
    for a in &c.agents {
        lines.push(format!("{} | {} | {:?} | {:?} | {:?}", a.name, a.title, a.state, a.after, a.folder));
        lines.push(format!("  {:?} | {:?} | {:?} | {:?}", a.provider, a.model, a.session, a.live));
        lines.extend(a.steps.iter().map(|s| format!("  {s:?}")));
    }
    lines.extend(c.log.iter().map(|l| format!("{:?}", l.entry)));
    lines
}

#[tokio::test(flavor = "multi_thread")]
async fn history_tells_what_was_seen_live() {
    for formation in Formation::ALL {
        let mut stage = Stage::open(1);
        stage.app.change_formation(formation);
        stage.app.standing.tribune = true;
        stage.press(KeyCode::Enter);
        stage.until("it is over", is_quiet).await;
        // On a board, the last word comes a moment before everyone sits down.
        tokio::time::sleep(Duration::from_millis(60)).await;
        stage.catch_up();
        let live = stage.app.campaign.as_ref().unwrap();
        let read = stage.app.feed.read(&live.id, live.is_board).unwrap();
        for (was, is) in story(live).iter().zip(&story(&read)) {
            assert_eq!(was, is, "{formation:?}");
        }
        assert_eq!(story(live).len(), story(&read).len(), "{formation:?}");
    }

    // The same when it was broken off in the middle.
    let mut stage = Stage::open(12);
    stage.press(KeyCode::Enter);
    let someone_writes = |app: &App| {
        app.campaign.as_ref().is_some_and(|c| c.agents.iter().any(|a| !a.commands && a.live.len() > 20))
    };
    stage.until("somebody is writing", someone_writes).await;
    stage.order("/recall");
    stage.until("it is recalled", |app| !app.campaign.as_ref().unwrap().is_busy()).await;
    let live = stage.app.campaign.as_ref().unwrap();
    assert_eq!(live.phase, Phase::Recalled);
    let read = stage.app.feed.read(&live.id, false).unwrap();
    assert_eq!(story(live), story(&read));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_next_order_waits_for_its_turn() {
    let mut stage = Stage::open(4);
    stage.press(KeyCode::Enter);
    stage.until("agents are at work", |app| app.campaign.as_ref().is_some_and(|c| c.phase == Phase::Fighting)).await;
    stage.order("Now write the documentation for it");
    assert!(stage.sees("next  Now write the documentation for it"));
    stage.until("both are done", |app| app.campaign.as_ref().is_some_and(|c| c.orders == 2 && c.phase == Phase::Done))
        .await;
    let campaign = stage.app.campaign.as_ref().unwrap();
    assert_eq!(campaign.log.iter().filter(|l| matches!(l.entry, Entry::Report { .. })).count(), 2);
    assert!(stage.app.queue.values().all(Vec::is_empty));
    // Both belong to one campaign, and the second knows what the first one said.
    let missions = stage.engine.store.campaign_missions(&campaign.id).unwrap();
    assert_eq!(missions.len(), 2);
    let notes = stage.engine.store.list_blackboard(&missions[1].id).unwrap();
    assert!(notes.iter().any(|n| n.key == "earlier_report" && n.value.as_str().is_some_and(|v| v.contains("drill"))));
}

#[tokio::test(flavor = "multi_thread")]
async fn agents_in_open_order_answer_when_they_are_named() {
    let mut stage = Stage::open(0);
    stage.app.change_formation(Formation::Open);
    assert!(stage.sees("to claude"), "without a name it goes to the first");
    stage.press(KeyCode::Enter);
    stage.until("everyone is done", |app| is_quiet(app) && app.campaign.as_ref().unwrap().log.len() == 4).await;
    let said = |stage: &Stage| -> Vec<String> {
        let campaign = stage.app.campaign.as_ref().unwrap();
        let entries = campaign.log.iter().filter_map(|l| match &l.entry {
            Entry::Dispatch { agent, text, .. } => Some(format!("{}: {text}", campaign.agents[*agent].name)),
            _ => None,
        });
        entries.collect()
    };
    let first = said(&stage);
    assert!(first[0].starts_with("claude: I have looked at it."), "{first:?}");
    assert!(first.iter().any(|s| s.starts_with("codex: The endpoints are in")), "{first:?}");
    assert!(first.iter().any(|s| s.starts_with("grok: I tried to break it")), "{first:?}");

    // A name is completed, and decides who gets the message.
    stage.write("@mu");
    assert_eq!(stage.app.menu().unwrap().items[0].0, "@muse");
    stage.press(KeyCode::Tab);
    assert_eq!(stage.app.editor.text(), "@muse ");
    assert!(stage.sees("to muse"));
    stage.order("is it ready?");
    stage.until("muse has answered", |app| app.campaign.as_ref().unwrap().log.len() > 5 && is_quiet(app)).await;
    assert!(said(&stage)[3].starts_with("muse: "));

    // Halted, nobody hears an order. It is not lost, either.
    stage.order("/halt");
    stage.until("it is halted", |app| app.campaign.as_ref().unwrap().phase == Phase::Halted).await;
    stage.order("anyone there?");
    assert_eq!(stage.app.editor.text(), "anyone there?");
    stage.control('c');
    stage.order("/advance");
    stage.until("it is ready", |app| app.campaign.as_ref().unwrap().phase == Phase::Ready).await;
    stage.order("/dismiss");
    stage.until("it is dismissed", |app| app.campaign.as_ref().unwrap().phase == Phase::Dismissed).await;
    stage.order("/advance");
    stage.until("it is ready", |app| app.campaign.as_ref().unwrap().phase == Phase::Ready).await;
    assert!(stage.app.campaign.as_ref().unwrap().agents.iter().all(|a| a.state == State::Ready));
}

#[tokio::test(flavor = "multi_thread")]
async fn stopping_takes_two_presses() {
    let mut stage = Stage::open(100);
    stage.press(KeyCode::Enter);
    stage.until("it is on screen", |app| app.view == View::Campaign).await;
    // The first press only clears what is written.
    stage.write("half an order");
    stage.control('c');
    assert!(stage.app.editor.is_empty());
    stage.control('c');
    assert!(stage.sees("Press Ctrl+C again to recall this order"));
    assert!(stage.app.campaign.as_ref().unwrap().is_busy());
    stage.control('c');
    stage.until("it is recalled", |app| app.campaign.as_ref().unwrap().phase == Phase::Recalled).await;
    assert!(stage.sees("You recalled this order."));
    assert_eq!(stage.engine.running_missions(), 0);

    // With nothing running, two presses leave.
    stage.control('c');
    assert!(stage.app.actions.is_empty());
    stage.control('c');
    assert_eq!(stage.app.actions, [Action::Quit]);
}

#[tokio::test(flavor = "multi_thread")]
async fn leaving_asks_first_and_stops_everyone() {
    let mut stage = Stage::open(100);
    stage.press(KeyCode::Enter);
    stage.until("it is on screen", |app| app.view == View::Campaign).await;
    stage.order("/quit");
    assert_eq!(stage.app.sheet, Some(Sheet::Leave));
    assert!(stage.sees("Quitting stops them."));
    stage.press(KeyCode::Esc);
    assert!(stage.app.sheet.is_none() && stage.app.actions.is_empty());

    let start = Instant::now();
    stage.engine.shutdown().await;
    assert!(start.elapsed() < Duration::from_secs(3));
    let id = stage.app.campaign.as_ref().unwrap().mission.clone();
    let mission = stage.engine.store.get_mission(&id).unwrap();
    assert_eq!(mission.status, MissionStatus::Cancelled);
    assert_eq!(mission.error.as_deref(), Some(crate::store::CLOSED));
}

#[tokio::test(flavor = "multi_thread")]
async fn commands_can_be_found_and_used() {
    let mut stage = Stage::open(0);
    stage.until("camp is read", |app| app.camp_read).await;
    stage.control('c');
    stage.write("/form");
    assert_eq!(stage.app.menu().unwrap().items[0].0, "/formation");
    // It takes a formation name, so choosing it does not run it yet.
    stage.press(KeyCode::Enter);
    assert_eq!(stage.app.editor.text(), "/formation ");
    stage.order("wedge");
    assert_eq!(stage.app.standing.formation, Formation::Wedge);
    assert!(stage.sees("Wedge"));
    stage.order("/tribune");
    assert!(stage.app.standing.tribune && stage.sees("tribune"));
    stage.order("/worktrees");
    assert!(stage.app.standing.worktrees && stage.sees("worktrees"));
    stage.order("/nonsense");
    assert!(stage.sees("There is no command /nonsense here."));
    // Commands that need a campaign are not offered at camp.
    stage.write("/");
    let offered: Vec<String> = stage.app.menu().unwrap().items.into_iter().map(|(name, _)| name).collect();
    assert!(!offered.contains(&"/recall".to_string()) && offered.contains(&"/march".to_string()));
    stage.press(KeyCode::Esc);
    stage.control('c');

    // Choices last until the next time.
    let feed = stage.app.feed.clone();
    stage.until("it is written down", |app| {
        app.feed.engine.store.preference("standing").unwrap().is_some_and(|s| s.contains("wedge"))
    })
    .await;
    let again = App::new(feed, PathBuf::from("/work/app"), Some("Tidy up the imports".into()), false);
    assert_eq!(again.standing, stage.app.standing);
    assert_eq!(again.editor.text(), "Tidy up the imports");
}

#[tokio::test(flavor = "multi_thread")]
async fn cohorts_are_chosen_from_a_list() {
    let mut stage = Stage::open(0);
    stage.press(KeyCode::Tab);
    assert!(matches!(stage.app.sheet, Some(Sheet::Cohorts(0))));
    // Leave the first two behind.
    stage.press(KeyCode::Char(' '));
    stage.press(KeyCode::Down);
    stage.press(KeyCode::Char(' '));
    stage.press(KeyCode::Enter);
    assert!(stage.app.sheet.is_none());
    assert_eq!(stage.app.standing.cohorts, ["grok", "antigravity", "muse", "hermes", "opencode"]);
    stage.press(KeyCode::Enter);
    stage.until("the order is done", is_done).await;
    let used: Vec<&str> =
        stage.app.campaign.as_ref().unwrap().agents.iter().filter_map(|a| a.provider.as_deref()).collect();
    assert!(used.iter().all(|p| !p.starts_with("claude") && !p.starts_with("codex")), "{used:?}");
    // `a` brings everyone back.
    stage.control('t');
    stage.press(KeyCode::Char('a'));
    assert!(stage.app.standing.cohorts.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_list_at_camp_moves_with_keys_and_wheel() {
    let mut stage = Stage::open(0);
    for n in 0..14 {
        let request = stage.app.standing.mission(&stage.app.army, &format!("Order number {n}"), None);
        stage.engine.run_mission_blocking(request).await.unwrap();
    }
    stage.until("camp lists them", |app| app.camp.len() == 14).await;
    stage.control('c');
    let wheel = |stage: &mut Stage, kind| {
        let event = MouseEvent { kind, column: 5, row: 20, modifiers: KeyModifiers::NONE };
        stage.app.handle(Msg::Input(Event::Mouse(event)));
    };
    wheel(&mut stage, MouseEventKind::ScrollDown);
    wheel(&mut stage, MouseEventKind::ScrollDown);
    assert_eq!(stage.app.picked, Some(1));
    stage.press(KeyCode::PageDown);
    stage.press(KeyCode::PageDown);
    assert_eq!(stage.app.picked, Some(13), "it stops at the end");
    assert!(stage.screen(100, 26).iter().any(|row| row.contains("Order number 0")), "and it is in sight");
    stage.press(KeyCode::Home);
    assert_eq!(stage.app.picked, Some(0));
    assert!(stage.screen(100, 26).iter().any(|row| row.contains("Order number 13")));
}

#[tokio::test(flavor = "multi_thread")]
async fn small_window_with_queue_and_reduced_motion_and_paste_and_idle_work() {
    let mut stage = Stage::open(4);
    stage.until("camp is read", |app| app.camp_read).await;

    // H2: Raw paste is sanitized of ANSI escapes and control characters.
    stage.control('c');
    stage.app.handle(Msg::Input(Event::Paste("fix\x1b[31m\tnow\x07\r\nnext".into())));
    assert_eq!(stage.app.editor.text(), "fix    now\nnext");

    // Ctrl+H deletes one grapheme, not the whole word.
    stage.control('h');
    assert_eq!(stage.app.editor.text(), "fix    now\nnex");
    stage.control('c');

    // H18.1: Hidden scroll keys in Camp do not spin next_frame at 60fps.
    stage.hold(KeyModifiers::SHIFT, KeyCode::Up);
    stage.app.tick(Instant::now() + Duration::from_secs(10));
    assert_ne!(stage.app.next_frame(), Some(super::motion::FRAME));

    // H18.2: With motion off, a notice renders visibly (fg != GROUND) immediately.
    stage.order("/motion");
    assert!(!stage.app.motion);
    stage.app.say(super::model::Tone::Warn, "Visible warning");
    let area = Rect::new(0, 0, 80, 24);
    let mut buf = Buffer::empty(area);
    draw(&mut stage.app, area, &mut buf);
    let notice_visible = (0..area.height).any(|y| {
        let row: String = (0..area.width).map(|x| buf[(x, y)].symbol()).collect();
        if let Some(col) = row.find("Visible warning") {
            buf[(col as u16, y)].fg != super::theme::GROUND
        } else {
            false
        }
    });
    assert!(notice_visible, "notice must not be drawn in GROUND colour when motion is off");

    // C2: Height 9 with 3 queued orders and a 3-line editor must never underflow or panic.
    stage.order("Initial order");
    stage.until("campaign is open", |app| app.view == View::Campaign).await;
    let id = stage.app.campaign.as_ref().unwrap().id.clone();
    stage.app.queue.insert(
        id,
        vec![
            ("First queued".into(), stage.app.standing.clone()),
            ("Second queued".into(), stage.app.standing.clone()),
            ("Third queued".into(), stage.app.standing.clone()),
        ],
    );
    stage.app.editor.set("line one\nline two\nline three");
    stage.screen(40, 9);
    stage.engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn saved_legacy_budget_warns_and_requires_confirmation_before_sending() {
    let mut config = LegatusConfig::drill();
    for provider in config.providers.values_mut() {
        provider.simulated_latency_ms = Some(0);
    }
    let engine = OrchestratorEngine::new(config).unwrap();
    engine
        .store
        .set_preference(
            "standing",
            r#"{"formation":"legion","cohorts":[],"tribune":false,"worktrees":false,"budget_usd":4.0}"#,
        )
        .unwrap();
    let statuses: Vec<_> = engine.router.provider_statuses().into_iter().map(|s| s.status).collect();
    let army = Arc::new(Army::muster(&engine.config, &statuses));
    let (tx, rx) = channel();
    let feed = Feed::start(engine.clone(), army, tx, Handle::current());
    let mut stage = Stage {
        app: App::new(feed, PathBuf::from("/work/app"), None, false),
        rx,
        engine,
    };

    assert!(
        stage.app.notice.as_ref().is_some_and(|(_, msg, _)| msg.contains("$4.00")),
        "startup notice must warn about dropped legacy spending limit"
    );

    // First Enter must warn instead of silently running uncapped, keeping the order text.
    stage.order("Run all tasks");
    assert!(!stage.app.is_sending(), "first Enter must not dispatch while legacy budget is unacknowledged");
    assert_eq!(stage.app.editor.text(), "Run all tasks");
    assert!(stage.sees("Press Enter again to send without one."));

    // Second Enter explicitly confirms sending without a spending limit.
    stage.press(KeyCode::Enter);
    stage.until("order is done", is_done).await;
    stage.engine.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn orders_that_waited_come_back_and_old_campaigns_are_no_news() {
    use crate::models::{SwarmEvent, SwarmEventKind};
    let mut stage = Stage::open(0);
    stage.order("Do the first thing");
    stage.until("the order is done", |app| app.campaign.as_ref().is_some_and(|c| c.phase == Phase::Done)).await;
    let (id, mission) = {
        let campaign = stage.app.campaign.as_ref().unwrap();
        (campaign.id.clone(), campaign.mission.clone())
    };

    // Read again because another process wrote something: it was over long ago.
    let fresh = super::feed::read_campaign_for_report(&stage.engine.store, stage.app.army.clone(), &id, false).unwrap();
    stage.app.finished_missions.clear();
    stage.app.actions.clear();
    stage.app.handle(Msg::Input(Event::FocusLost));
    stage.app.handle(Msg::Opened(stage.app.open_seq, Box::new(fresh)));
    assert!(!stage.app.actions.iter().any(|a| matches!(a, Action::Notify(_))));

    // Two orders wait for one that ends half done.
    let waiting = ["Second", "Third"].map(|o| (o.to_string(), stage.app.standing.clone()));
    stage.app.queue.insert(id.clone(), waiting.to_vec());
    let mut partly = stage.engine.store.get_mission(&mission).unwrap();
    partly.status = MissionStatus::Partial;
    let event = SwarmEvent::new(&mission, SwarmEventKind::MissionCompleted, "partly done");
    stage.app.handle(Msg::Event(Box::new((event, super::model::Extra::Mission(Box::new(partly))))));
    assert_eq!(stage.app.editor.text(), "Second\n\nThird");
    assert!(!stage.app.queue.contains_key(&id));
    stage.engine.shutdown().await;
}
