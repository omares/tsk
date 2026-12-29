use super::*;
use crate::app::dispatch_flow::elsewhere;
use crate::domain::{AgentHost, Dispatch};

fn record_in(host: AgentHost) -> Dispatch {
    Dispatch {
        host,
        session: "session:s/window:w".into(),
        ..super::bulk_dispatch::earlier_dispatch()
    }
}

/// `code` on the board or the page, in Rex.
fn press(
    temp: &Temp,
    domain: &mut DomainState,
    model: &mut BoardModel,
    host: &mut FakeHost,
    code: KeyCode,
) -> BoardIntent {
    let intent = key(model, code, KeyModifiers::NONE);
    handle_on(HostKind::Rex, temp, domain, model, intent.clone(), host);
    intent
}

#[test]
fn y_goes_to_the_agent_from_the_board_and_the_page_and_saves_nothing() {
    let (temp, mut domain, mut model) = dispatched_board("focus");
    let mut host = fake_host(&temp);
    host.agent = Some(true);
    let before = std::fs::read(temp.dir.join("tsk.json")).expect("store");

    let y = KeyCode::Char('y');
    let intent = press(&temp, &mut domain, &mut model, &mut host, y);
    assert_eq!(intent, BoardIntent::FocusAgent);
    assert!(!board_intent_may_persist(&model, &intent));
    assert_eq!(model.message(), Some("went to T1's agent"));
    press(&temp, &mut domain, &mut model, &mut host, KeyCode::Enter);
    assert_eq!(model.input_mode(), BoardInputMode::TaskPage);
    press(&temp, &mut domain, &mut model, &mut host, y);
    assert_eq!(model.input_mode(), BoardInputMode::TaskPage);

    assert_eq!(host.focused, ["session:s/window:w:p1"; 2]);
    let after = std::fs::read(temp.dir.join("tsk.json")).expect("store");
    assert_eq!(after, before);
}

#[test]
fn an_agent_that_cannot_be_gone_to_says_why_on_the_status_row() {
    let temp = Temp::new("focus-refused", &[]);
    let (mut domain, mut model, ids) = board(&temp, &["look at me"]);
    select(&mut domain, &mut model, ids[0]);
    let mut host = fake_host(&temp);
    let y = KeyCode::Char('y');
    press(&temp, &mut domain, &mut model, &mut host, y);
    assert_eq!(
        model.message(),
        Some("T1 has no dispatch, so no agent to go to")
    );
    for (record, gone, expected) in [
        (AgentHost::Herdr, false, "tsk goes to agents in Rex only"),
        (AgentHost::Rex, true, "T1's agent is not running"),
    ] {
        domain
            .record_dispatch(ids[0], record_in(record))
            .expect("record");
        model.sync_from_domain(&domain);
        host.workspace_gone = gone;
        press(&temp, &mut domain, &mut model, &mut host, y);
        let message = model.message().unwrap_or_default();
        assert!(message.contains(expected), "{message}");
    }
    assert!(host.focused.is_empty());
}

#[test]
fn a_joined_devices_board_goes_to_no_agent() {
    assert_eq!(
        elsewhere::refusal(&BoardIntent::FocusAgent),
        Some(dispatch::FOCUS_ELSEWHERE)
    );
}

#[test]
fn the_palette_offers_the_agent_only_while_its_dispatch_lives() {
    let temp = Temp::new("focus-palette", &[]);
    let (mut domain, mut model, ids) = board(&temp, &["look at me"]);
    select(&mut domain, &mut model, ids[0]);
    let offered = |model: &BoardModel| {
        let commands = model.available_commands();
        let found = commands.iter().find(|it| it.label == "go to agent");
        found.map(|it| it.intent.clone())
    };
    assert_eq!(offered(&model), None);
    domain
        .record_dispatch(ids[0], record_in(AgentHost::Rex))
        .expect("record");
    model.sync_from_domain(&domain);
    assert_eq!(offered(&model), Some(BoardIntent::FocusAgent));
    domain
        .record_dispatch_cleaned(ids[0], crate::domain::CleanupOutcome::Removed)
        .expect("clean");
    model.sync_from_domain(&domain);
    assert_eq!(offered(&model), None);
}

/// T1 with a Rex dispatch, selected on a saved board.
fn dispatched_board(label: &str) -> (Temp, DomainState, BoardModel) {
    let temp = Temp::new(label, &["builder"]);
    let (mut domain, mut model, ids) = assigned_board(&temp, &["look at me"]);
    domain
        .record_dispatch(ids[0], record_in(AgentHost::Rex))
        .expect("record");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    select(&mut domain, &mut model, ids[0]);
    (temp, domain, model)
}

#[test]
fn an_agent_on_its_way_to_the_front_holds_off_another_and_lands_on_a_wake() {
    let (temp, mut domain, mut model) = dispatched_board("focus-held");
    let mut host = fake_host(&temp);
    let pane = "session:s/window:w:p1";
    host.agent = Some(true);
    host.names.insert(pane.into(), "t1-builder".into());
    host.held_focus = Some(Vec::new());
    let y = KeyCode::Char('y');
    press(&temp, &mut domain, &mut model, &mut host, y);
    assert_eq!(model.message(), Some("going to T1's agent…"));
    press(&temp, &mut domain, &mut model, &mut host, y);
    assert_eq!(model.message(), Some("already on the way to an agent"));

    let held = host.held_focus.take().expect("held");
    let [(job, request)] = held.as_slice() else {
        panic!("one waits: {held:?}");
    };
    job.finish(dispatch::focus_agent_with_host(request, &mut host));
    board_background_step(
        &temp.store,
        &mut domain,
        &mut model,
        &mut SaveRecovery::new(),
        HostKind::Rex,
        &mut host,
        &mut |_| {},
    )
    .expect("background step");
    assert_eq!(model.message(), Some("went to T1's agent"));
    press(&temp, &mut domain, &mut model, &mut host, y);
    assert_eq!(host.focused, [pane; 2]);
}

#[test]
fn a_double_tap_of_a_cards_y_stays_on_the_board() {
    let (temp, mut domain, mut model) = dispatched_board("focus-double");
    let mut host = fake_host(&temp);
    host.agent = Some(true);
    for answer in [
        BoardIntent::ConfirmDispatch,
        BoardIntent::ConfirmCleanup,
        BoardIntent::LaunchUnarchive,
    ] {
        handle_on(
            HostKind::Rex,
            &temp,
            &mut domain,
            &mut model,
            answer,
            &mut host,
        );
        let before = host.focused.len();
        let y = KeyCode::Char('y');
        press(&temp, &mut domain, &mut model, &mut host, y);
        assert_eq!(host.focused.len(), before);
        model.note_card_answered(std::time::Instant::now() - crate::ui::board::CARD_ENTER_GUARD);
        press(&temp, &mut domain, &mut model, &mut host, y);
        assert_eq!(host.focused.len(), before + 1);
    }
}
