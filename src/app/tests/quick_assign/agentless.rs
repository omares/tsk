//! Started tasks that no agent works on: the start says so, the row shows it, and assigning one
//! offers the launch.

use super::*;

const AREA: Rect = Rect {
    x: 0,
    y: 0,
    width: 90,
    height: 30,
};

fn started(temp: &Temp, titles: &[&str]) -> (DomainState, BoardModel, Vec<uuid::Uuid>) {
    let (mut domain, mut model, ids) = board(temp, titles);
    for id in &ids {
        domain.set_status(*id, HumanStatus::Started).expect("start");
    }
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    (domain, model, ids)
}

fn pick(
    temp: &Temp,
    domain: &mut DomainState,
    model: &mut BoardModel,
    name: &str,
    host: &mut FakeHost,
) {
    apply_intent(domain, model, BoardIntent::OpenAssigneePicker, None).expect("open picker");
    type_query(domain, model, name);
    handle(temp, domain, model, BoardIntent::ConfirmListPicker, host);
}

#[test]
fn ctrl_s_on_an_unassigned_task_says_that_nothing_launched() {
    let temp = Temp::new("agentless-start", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["by hand"]);
    select(&mut domain, &mut model, ids[0]);
    let mut host = fake_host(&temp);
    let intent = ctrl_s(&model);
    handle(&temp, &mut domain, &mut model, intent, &mut host);
    assert_eq!(status_of(&domain, ids[0]), HumanStatus::Started);
    assert_eq!(model.message(), Some("started · no launch: no assignee"));
    assert_eq!(model.dispatch_prompt(), None);
    assert_eq!(host.ran, 0);
}

#[test]
fn a_marked_set_names_its_unassigned_tasks() {
    let temp = Temp::new("agentless-set", &["builder"]);
    let (mut domain, mut model, ids) = board(&temp, &["one", "two", "dana's", "finished"]);
    let dana = crate::domain::Assignee::person("dana");
    domain.assign(ids[2], Some(dana)).expect("assign");
    domain.set_status(ids[3], HumanStatus::Done).expect("done");
    temp.store.reload_merge_save(&mut domain).expect("save");
    model.sync_from_domain(&domain);
    apply_intent(&mut domain, &mut model, BoardIntent::ToggleMarkMode, None).expect("mark mode");
    for id in &ids[..3] {
        select(&mut domain, &mut model, *id);
        apply_intent(&mut domain, &mut model, BoardIntent::MarkToggle, None).expect("mark");
    }
    let (one, two) = (number_of(&domain, ids[0]), number_of(&domain, ids[1]));
    let mut host = fake_host(&temp);
    let intent = ctrl_s(&model);
    handle(&temp, &mut domain, &mut model, intent, &mut host);
    let message = model.message().expect("message").to_string();
    assert!(
        message.starts_with("started · no launch: no assignee ("),
        "{message}"
    );
    for number in [one, two] {
        assert!(message.contains(&format!("T{number}")), "{message}");
    }
    let person = number_of(&domain, ids[2]);
    assert!(!message.contains(&format!("T{person}")), "{message}");
}

#[test]
fn a_started_row_without_an_assignee_reads_no_assignee() {
    let temp = Temp::new("agentless-row", &["builder"]);
    let (mut domain, mut model, ids) = started(&temp, &["who does this"]);
    let painted = frame_text(&model, AREA);
    assert!(painted.contains("no assignee"), "{painted}");
    assert!(!painted.contains('◉'), "{painted}");

    // With an agent on it, the glyph says so and the label is gone.
    dispatched_before(&temp, &mut domain, &mut model, ids[0], HumanStatus::Started);
    let painted = frame_text(&model, AREA);
    assert!(painted.contains('◉'), "{painted}");
    assert!(!painted.contains("no assignee"), "{painted}");

    // Where no agent could be assigned, nothing is missing.
    let bare = Temp::new("agentless-row-bare", &[]);
    let (_, model, _) = started(&bare, &["who does this"]);
    let painted = frame_text(&model, AREA);
    assert!(!painted.contains("no assignee"), "{painted}");
}

#[test]
fn assigning_a_started_task_offers_the_launch() {
    let temp = Temp::new("agentless-offer", &["builder"]);
    let (mut domain, mut model, ids) = started(&temp, &["late agent"]);
    select(&mut domain, &mut model, ids[0]);
    let mut host = fake_host(&temp);
    pick(&temp, &mut domain, &mut model, "builder", &mut host);
    let prompt = model.dispatch_prompt().expect("launch card");
    assert_eq!(prompt.launch.len(), 1);
    assert_eq!(host.ran, 0, "nothing launches before the answer");

    handle(
        &temp,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmDispatch,
        &mut host,
    );
    assert_eq!(host.ran, 1);
    let saved = temp.store.load().expect("reload");
    let task = saved.get(ids[0]).expect("task");
    assert_eq!(task.status, HumanStatus::Started);
    assert!(task.dispatch.is_some());
}

#[test]
fn declining_the_offer_keeps_the_assignment_and_undo_does_not_ask_again() {
    let temp = Temp::new("agentless-decline", &["builder", "tester"]);
    let (mut domain, mut model, ids) = started(&temp, &["not yet"]);
    select(&mut domain, &mut model, ids[0]);
    let mut host = fake_host(&temp);
    pick(&temp, &mut domain, &mut model, "builder", &mut host);
    let esc = key(&model, KeyCode::Esc, KeyModifiers::NONE);
    handle(&temp, &mut domain, &mut model, esc, &mut host);
    assert_eq!(model.dispatch_prompt(), None);
    let assignee = |domain: &DomainState| domain.get(ids[0]).expect("task").assignee.clone();
    assert_eq!(assignee(&domain).as_deref(), Some("builder"));

    pick(&temp, &mut domain, &mut model, "tester", &mut host);
    assert!(
        model.dispatch_prompt().is_some(),
        "another agent is asked for"
    );
    let esc = key(&model, KeyCode::Esc, KeyModifiers::NONE);
    handle(&temp, &mut domain, &mut model, esc, &mut host);
    handle(&temp, &mut domain, &mut model, BoardIntent::Undo, &mut host);
    assert_eq!(assignee(&domain).as_deref(), Some("builder"));
    assert_eq!(model.dispatch_prompt(), None);
    assert_eq!(host.ran, 0);
}

#[test]
fn no_offer_without_an_agent_to_launch() {
    let temp = Temp::new("agentless-no-offer", &["builder"]);
    // A person, a task that is not started, and a board outside any host.
    let (mut domain, mut model, ids) = started(&temp, &["for dana"]);
    select(&mut domain, &mut model, ids[0]);
    let mut host = fake_host(&temp);
    pick(&temp, &mut domain, &mut model, "dana", &mut host);
    assert_eq!(model.dispatch_prompt(), None);

    let ready = Temp::new("agentless-ready", &["builder"]);
    let (mut domain, mut model, ids) = board(&ready, &["later"]);
    select(&mut domain, &mut model, ids[0]);
    pick(&ready, &mut domain, &mut model, "builder", &mut host);
    assert_eq!(model.dispatch_prompt(), None);

    let bare = Temp::new("agentless-standalone", &["builder"]);
    let (mut domain, mut model, ids) = started(&bare, &["no host"]);
    select(&mut domain, &mut model, ids[0]);
    apply_intent(
        &mut domain,
        &mut model,
        BoardIntent::OpenAssigneePicker,
        None,
    )
    .expect("open");
    type_query(&mut domain, &mut model, "builder");
    handle_on(
        HostKind::Standalone,
        &bare,
        &mut domain,
        &mut model,
        BoardIntent::ConfirmListPicker,
        &mut host,
    );
    assert_eq!(model.dispatch_prompt(), None);
    let assignee = domain.get(ids[0]).expect("task").assignee.as_deref();
    assert_eq!(assignee, Some("builder"));
}
