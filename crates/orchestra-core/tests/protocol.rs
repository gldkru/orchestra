//! Single-step protocol behavior: validation, stale and duplicate signals,
//! gates, holds and claims, driven event by event.

use orchestra_core::sim::presets::{config, task};
use orchestra_core::*;

struct H {
    s: State,
    cfg: Config,
    t: Ts,
    log: Vec<Effect>,
}

impl H {
    fn new(cfg: Config) -> Self {
        cfg.validate().unwrap();
        H { s: State::new(&cfg), cfg, t: 0, log: vec![] }
    }

    /// Step, then acknowledge workspace and session effects so tasks run.
    fn send(&mut self, ev: Event) -> Result<Vec<Effect>, String> {
        self.t += 1;
        let out = step(&mut self.s, &self.cfg, self.t, &ev)?;
        let mut produced = vec![];
        let mut queue: Vec<Outgoing> = out.effects;
        while let Some(o) = (!queue.is_empty()).then(|| queue.remove(0)) {
            produced.push(o.effect.clone());
            self.log.push(o.effect.clone());
            if matches!(o.effect, Effect::CreateWorkspace { .. } | Effect::StartSession { .. }) {
                let ack = Event::EffectOk { effect: o.id, handle: Some(format!("h{}", o.id)) };
                queue.extend(step(&mut self.s, &self.cfg, self.t, &ack).unwrap().effects);
            }
        }
        invariants::check(&self.s, &self.cfg).unwrap();
        Ok(produced)
    }

    fn phase(&self, key: &str) -> Phase {
        self.s.task(self.s.task_ix(key).unwrap()).phase
    }

    fn worker_starts(&self) -> usize {
        self.log.iter().filter(|e| matches!(e, Effect::StartSession { role: Role::Worker, .. })).count()
    }

    fn worker(&self, key: &str) -> SessionId {
        self.s.task(self.s.task_ix(key).unwrap()).worker.unwrap()
    }

    fn done(&mut self, key: &str, f: impl FnOnce(&mut Report)) -> Vec<Effect> {
        let ix = self.s.task_ix(key).unwrap();
        let mut r = Report { branch: self.s.task(ix).branch.clone(), head: format!("{key}-h{}", self.t), evidence: vec!["e".into()], ..Default::default() };
        f(&mut r);
        self.send(Event::Done { session: self.worker(key), report: r }).unwrap()
    }
}

fn add(h: &mut H, tasks: Vec<TaskSpec>) -> Result<Vec<Effect>, String> {
    h.send(Event::AddTasks { tasks })
}

#[test]
fn add_tasks_validates_before_mutating() {
    let mut h = H::new(config(2, 2, 1, &[]));
    let mut a = task("a", Tier::S);
    a.after = vec!["b".into()];
    let mut b = task("b", Tier::S);
    b.after = vec!["a".into()];
    assert!(add(&mut h, vec![a, b]).unwrap_err().contains("cycle"));
    let mut c = task("c", Tier::S);
    c.after = vec!["nope".into()];
    assert!(add(&mut h, vec![c]).is_err());
    let mut d = task("d", Tier::S);
    d.lanes = vec!["unknown".into()];
    assert!(add(&mut h, vec![d]).is_err());
    let mut e = task("e", Tier::S);
    e.requires = vec!["display".into()];
    assert!(add(&mut h, vec![e]).unwrap_err().contains("display"));
    assert!(add(&mut h, vec![task("x", Tier::S), task("x", Tier::S)]).is_err());
    assert!(h.s.tasks.is_empty(), "a refused batch leaves no trace");
}

#[test]
fn stale_done_from_a_replaced_session_is_ignored() {
    let mut h = H::new(config(1, 1, 1, &[]));
    add(&mut h, vec![task("a", Tier::S)]).unwrap();
    let old = h.worker("a");
    h.send(Event::Exited { session: old, reason: "crash".into() }).unwrap();
    let new = h.worker("a");
    assert_ne!(old, new);
    let r = Report { branch: "task/a".into(), head: "x".into(), ..Default::default() };
    let out = step(&mut h.s, &h.cfg, 10, &Event::Done { session: old, report: r }).unwrap();
    assert!(out.notes[0].contains("stale"));
    assert_eq!(h.phase("a"), Phase::Running);
}

#[test]
fn incomplete_reports_are_returned_then_escalated() {
    let mut h = H::new(config(1, 1, 1, &[]));
    add(&mut h, vec![task("a", Tier::S)]).unwrap();
    for _ in 0..h.cfg.engine.max_report_fixes {
        let out = h.done("a", |r| r.dirty = true);
        assert!(out.iter().any(|e| matches!(e, Effect::SendMessage { message: Message::FixReport { .. }, .. })));
        assert_eq!(h.phase("a"), Phase::Running);
    }
    h.done("a", |r| r.branch = "elsewhere".into());
    assert_eq!(h.phase("a"), Phase::Escalated);
}

#[test]
fn budget_overrun_escalates_and_accept_continues_to_review() {
    let mut h = H::new(config(1, 1, 1, &[Tier::M]));
    add(&mut h, vec![task("a", Tier::M)]).unwrap();
    h.done("a", |r| r.diff_lines = 601); // 400 * 150% = 600
    assert_eq!(h.phase("a"), Phase::Escalated);
    let d = h.s.decisions.iter().find(|d| d.open && d.kind == DecisionKind::BudgetExceeded).unwrap().id;
    h.send(Event::Resolve { decision: d, resolution: Resolution::Accept }).unwrap();
    assert_eq!(h.phase("a"), Phase::InReview);
}

#[test]
fn human_gate_blocks_the_merge_queue_until_approved() {
    let mut h = H::new(config(1, 1, 1, &[]));
    let mut a = task("a", Tier::S);
    a.human_gate = true;
    add(&mut h, vec![a]).unwrap();
    h.done("a", |_| {});
    assert_eq!(h.phase("a"), Phase::AwaitingHuman);
    let out = h.send(Event::Approve { task: "a".into() }).unwrap();
    assert!(out.iter().any(|e| matches!(e, Effect::Enqueue { .. })));
    assert_eq!(h.phase("a"), Phase::Enqueued);
}

/// Parking changes what a queued task needs (a new session, not a wake) in
/// the middle of an admission pass. The parked task must be admitted as what
/// it is now, or the pool's session cap is broken.
#[test]
fn a_task_parked_during_admission_needs_a_session_slot_again() {
    let mut cfg = config(3, 3, 1, &[]);
    cfg.engine.park_idle_after_secs = 20;
    let mut h = H::new(cfg);
    let at = |key: &str, priority: &str| TaskSpec { priority: Some(priority.into()), ..task(key, Tier::S) };
    add(&mut h, vec![at("a", "p0"), at("b", "p3"), at("e", "p2")]).unwrap();
    h.send(Event::Hold { name: "h".into(), pool: Some("work".into()), enqueue: false, reason: "r".into() }).unwrap();
    // a and b queue for rework with idle sessions, b the longest idle of the two.
    h.done("b", |r| r.dirty = true);
    h.done("a", |r| r.dirty = true);
    for _ in 0..30 {
        h.send(Event::Tick).unwrap();
    }
    // e is idle too, but not yet long enough to be parked.
    h.send(Event::Ask { session: h.worker("e"), question: "?".into() }).unwrap();
    add(&mut h, vec![at("c", "p1"), at("d", "p1")]).unwrap();
    h.send(Event::Release { name: "h".into() }).unwrap();
    // a wakes, c takes the slot of b's parked session, then nothing is left.
    assert_eq!(h.phase("a"), Phase::Running);
    assert_eq!(h.phase("c"), Phase::Running);
    assert_eq!(h.phase("d"), Phase::Queued);
    assert_eq!(h.phase("b"), Phase::Queued);
    assert_eq!(h.s.sessions.len(), 3);
}

fn revise(h: &mut H, key: &str, text: &str) -> Vec<Effect> {
    h.send(Event::Revise { task: key.into(), text: text.into() }).unwrap()
}

fn revised(changes: &str) -> Message {
    Message::Revised { changes: changes.into(), also: None }
}

/// What the replacement of the lost session of `key` is told.
fn restarted_with(h: &mut H, key: &str) -> (String, Option<Message>) {
    let out = h.send(Event::Exited { session: h.worker(key), reason: "crash".into() }).unwrap();
    out.into_iter()
        .find_map(|e| match e {
            Effect::StartSession { message: Some(Message::Revised { changes, also }), .. } => Some((changes, also.map(|m| *m))),
            _ => None,
        })
        .expect("restarted with the revision")
}

#[test]
fn a_running_worker_is_told_and_what_it_sent_before_that_does_not_count() {
    let mut h = H::new(config(1, 1, 1, &[]));
    add(&mut h, vec![task("a", Tier::S)]).unwrap();
    let session = h.worker("a");
    let out = step(&mut h.s, &h.cfg, 10, &Event::Revise { task: "a".into(), text: "use UTF-8".into() }).unwrap();
    let [Outgoing { id, effect: Effect::SendMessage { message, .. } }] = out.effects.as_slice() else { panic!("{out:?}") };
    assert_eq!(*message, revised("use UTF-8"));
    let report = Report { branch: "task/a".into(), head: "old".into(), evidence: vec!["e".into()], ..Default::default() };
    for ev in [Event::Done { session, report }, Event::Ask { session, question: "?".into() }] {
        let out = step(&mut h.s, &h.cfg, 11, &ev).unwrap();
        assert!(out.notes[0].contains("before the revision"), "{out:?}");
        assert_eq!(h.phase("a"), Phase::Running);
    }
    h.send(Event::EffectOk { effect: *id, handle: None }).unwrap();
    h.done("a", |_| {});
    assert_eq!(h.phase("a"), Phase::Enqueued);
    assert_eq!(h.worker_starts(), 1, "the session and its work are kept");
}

#[test]
fn a_revision_stops_the_review_and_voids_approval_of_the_same_head() {
    let mut h = H::new(config(1, 2, 1, &[Tier::M]));
    let mut a = task("a", Tier::M);
    a.human_gate = true;
    add(&mut h, vec![a]).unwrap();
    h.done("a", |r| r.head = "a1".into());
    h.send(Event::Approve { task: "a".into() }).unwrap();
    assert_eq!(h.phase("a"), Phase::InReview);
    let ix = h.s.task_ix("a").unwrap();
    let reviewer = h.s.task(ix).reviewer.unwrap();

    let out = revise(&mut h, "a", "also handle quotes");
    assert!(out.iter().any(|e| matches!(e, Effect::StopSession { session, .. } if *session == reviewer)), "{out:?}");
    assert!(out.iter().any(|e| matches!(e, Effect::RemoveWorkspace { .. })), "{out:?}");
    assert!(out.iter().any(|e| matches!(e, Effect::SendMessage { message, .. } if *message == revised("also handle quotes"))), "{out:?}");
    assert_eq!(h.phase("a"), Phase::Running);
    let late = step(&mut h.s, &h.cfg, h.t, &Event::Verdict { session: reviewer, head: Some("a1".into()), verdict: Verdict::Pass }).unwrap();
    assert!(late.notes[0].contains("stale"), "{late:?}");

    h.done("a", |r| r.head = "a1".into());
    assert_eq!(h.phase("a"), Phase::InReview, "the same head is reviewed again");
    let reviewer = h.s.task(ix).reviewer.unwrap();
    h.send(Event::Verdict { session: reviewer, head: Some("a1".into()), verdict: Verdict::Pass }).unwrap();
    assert_eq!(h.phase("a"), Phase::AwaitingHuman, "and approved again");

    revise(&mut h, "a", "and tabs");
    assert!(h.s.decisions.iter().all(|d| !d.open), "the approval request is withdrawn");
    assert_eq!(h.phase("a"), Phase::Running);
}

#[test]
fn revising_an_enqueued_parent_takes_its_stack_out_of_the_queue() {
    let mut h = H::new(config(2, 2, 1, &[]));
    let mut b = task("b", Tier::S);
    b.stacked_on = Some("a".into());
    add(&mut h, vec![task("a", Tier::S), b]).unwrap();
    h.done("a", |r| r.head = "a1".into());
    h.done("b", |r| r.base = Some("a1".into()));
    assert_eq!((h.phase("a"), h.phase("b")), (Phase::Enqueued, Phase::Enqueued));

    let out = revise(&mut h, "a", "rename the column");
    let dequeued: Vec<&str> = out.iter().filter_map(|e| if let Effect::Dequeue { task, .. } = e { Some(task.as_str()) } else { None }).collect();
    assert_eq!(dequeued, ["b", "a"]);
    assert!(out.iter().any(|e| matches!(e, Effect::StartSession { message: Some(m), .. } if *m == revised("rename the column"))), "{out:?}");
    assert_eq!((h.phase("a"), h.phase("b")), (Phase::Running, Phase::Approved));
}

#[test]
fn a_revision_answers_the_open_question_and_resets_effort_but_not_money() {
    let mut h = H::new(config(1, 1, 1, &[]));
    add(&mut h, vec![task("a", Tier::S)]).unwrap();
    h.done("a", |r| r.dirty = true);
    let session = h.worker("a");
    h.send(Event::Usage { session, cents: 70 }).unwrap();
    h.send(Event::Ask { session, question: "comma or semicolon?".into() }).unwrap();
    let out = revise(&mut h, "a", "semicolon");
    let expected = Message::Revised {
        changes: "semicolon".into(),
        also: Some(Box::new(Message::FixReport { problem: "workspace has uncommitted changes; commit everything".into() })),
    };
    assert!(out.iter().any(|e| matches!(e, Effect::SendMessage { message, .. } if *message == expected)), "{out:?}");
    assert_eq!(h.phase("a"), Phase::Running);
    assert!(h.s.decisions.iter().all(|d| !d.open));
    let t = h.s.task(h.s.task_ix("a").unwrap());
    assert_eq!((t.report_fixes, t.cost_granted), (0, 0));
}

#[test]
fn a_task_not_started_gets_the_revision_with_its_brief() {
    let mut h = H::new(config(1, 1, 1, &[]));
    add(&mut h, vec![task("a", Tier::S), task("b", Tier::S)]).unwrap();
    assert!(revise(&mut h, "b", "one").is_empty());
    assert!(revise(&mut h, "b", "two").is_empty());
    let out = h.done("a", |_| {});
    assert!(out.iter().any(|e| matches!(e, Effect::StartSession { task, message: Some(m), .. } if task == "b" && *m == revised("one\ntwo"))), "{out:?}");
}

#[test]
fn a_revision_keeps_a_message_that_was_never_delivered() {
    let mut h = H::new(config(1, 1, 1, &[]));
    add(&mut h, vec![task("a", Tier::S)]).unwrap();
    h.send(Event::Ask { session: h.worker("a"), question: "port?".into() }).unwrap();
    h.send(Event::Hold { name: "h".into(), pool: None, enqueue: false, reason: "r".into() }).unwrap();
    h.send(Event::Answer { task: "a".into(), text: "8080".into() }).unwrap();
    revise(&mut h, "a", "serve TLS");
    let out = h.send(Event::Release { name: "h".into() }).unwrap();
    let expected = Message::Revised { changes: "serve TLS".into(), also: Some(Box::new(Message::Answer { text: "8080".into() })) };
    assert!(out.iter().any(|e| matches!(e, Effect::SendMessage { message, .. } if *message == expected)), "{out:?}");
}

#[test]
fn a_restarted_session_still_gets_the_findings_under_revision() {
    let mut h = H::new(config(1, 2, 1, &[Tier::M]));
    add(&mut h, vec![task("a", Tier::M)]).unwrap();
    h.done("a", |_| {});
    let reviewer = h.s.task(h.s.task_ix("a").unwrap()).reviewer.unwrap();
    h.send(Event::Verdict { session: reviewer, head: None, verdict: Verdict::Return { findings: "F1".into() } }).unwrap();
    revise(&mut h, "a", "R1");
    assert_eq!(restarted_with(&mut h, "a"), ("R1".into(), Some(Message::Return { findings: "F1".into() })));
}

#[test]
fn revisions_outlive_later_messages_and_lost_sessions_until_reported() {
    let mut h = H::new(config(1, 1, 1, &[]));
    h.cfg.engine.max_attempts = 5;
    add(&mut h, vec![task("a", Tier::S)]).unwrap();
    revise(&mut h, "a", "R1");
    revise(&mut h, "a", "R2");
    let (changes, also) = restarted_with(&mut h, "a");
    assert_eq!(changes, "R1\nR2");
    assert!(matches!(also, Some(Message::Resume { .. })), "{also:?}");

    h.send(Event::Ask { session: h.worker("a"), question: "?".into() }).unwrap();
    h.send(Event::Answer { task: "a".into(), text: "yes".into() }).unwrap();
    assert_eq!(restarted_with(&mut h, "a"), ("R1\nR2".into(), Some(Message::Answer { text: "yes".into() })));

    h.done("a", |_| {});
    assert_eq!(h.s.task(h.s.task_ix("a").unwrap()).revision, None);
}

#[test]
fn revise_is_refused_where_there_is_nothing_to_send_it_to() {
    let mut h = H::new(config(3, 3, 1, &[]));
    add(&mut h, vec![task("landed", Tier::S), task("gone", Tier::S), task("stuck", Tier::S)]).unwrap();
    h.done("landed", |r| r.head = "l1".into());
    h.send(Event::Landed { branch: "task/landed".into(), head: "l1".into(), main: None }).unwrap();
    h.send(Event::Cancel { task: "gone".into() }).unwrap();
    for _ in 0..=h.cfg.engine.max_report_fixes {
        h.done("stuck", |r| r.dirty = true);
    }
    let id = h.s.decisions.iter().find(|d| d.open).unwrap().id;
    let before = h.s.clone();
    for (key, hint) in [("landed", "add a new task"), ("gone", "add a new task"), ("stuck", "resolve decision"), ("nobody", "unknown task")] {
        let err = h.send(Event::Revise { task: key.into(), text: "x".into() }).unwrap_err();
        assert!(err.contains(hint), "{err}");
    }
    assert!(h.send(Event::Revise { task: "stuck".into(), text: "x".into() }).unwrap_err().contains(&id.to_string()));
    assert_eq!(h.s, before);
}

#[test]
fn holds_stop_admission_and_enqueue() {
    let mut h = H::new(config(2, 2, 1, &[]));
    h.send(Event::Hold { name: "maint".into(), pool: Some("work".into()), enqueue: true, reason: "disk".into() }).unwrap();
    add(&mut h, vec![task("a", Tier::S)]).unwrap();
    assert_eq!(h.phase("a"), Phase::Queued);
    h.send(Event::Release { name: "maint".into() }).unwrap();
    assert_eq!(h.phase("a"), Phase::Running);
    h.send(Event::Hold { name: "q".into(), pool: None, enqueue: true, reason: "main red".into() }).unwrap();
    h.done("a", |_| {});
    assert_eq!(h.phase("a"), Phase::Approved);
    h.send(Event::Release { name: "q".into() }).unwrap();
    assert_eq!(h.phase("a"), Phase::Enqueued);
}

#[test]
fn overlapping_claims_serialize_unless_stacked() {
    let mut h = H::new(config(3, 3, 1, &[]));
    let mut a = task("a", Tier::S);
    a.claims = vec!["crates/server".into()];
    let mut b = task("b", Tier::S);
    b.claims = vec!["crates/server/src/search".into()];
    let mut c = task("c", Tier::S);
    c.claims = vec!["crates/server-tools".into()];
    add(&mut h, vec![a, b, c]).unwrap();
    assert_eq!((h.phase("a"), h.phase("b"), h.phase("c")), (Phase::Running, Phase::Queued, Phase::Running));
    let mut d = task("d", Tier::S);
    d.claims = vec!["crates/server".into()];
    d.stacked_on = Some("a".into());
    add(&mut h, vec![d]).unwrap();
    assert_eq!(h.phase("d"), Phase::Queued, "stacked child waits for the parent's head");
    h.done("a", |_| {});
    assert_eq!(h.phase("d"), Phase::Running, "child shares the parent's claims");
}

#[test]
fn stacked_child_is_rebased_when_the_parent_moves() {
    let mut h = H::new(config(2, 2, 1, &[]));
    let mut b = task("b", Tier::S);
    b.stacked_on = Some("a".into());
    add(&mut h, vec![task("a", Tier::S), b]).unwrap();
    h.done("a", |r| r.head = "a1".into());
    h.done("b", |r| r.base = Some("a0".into()));
    assert_eq!(h.phase("b"), Phase::Running);
    assert!(matches!(h.log.last(), Some(Effect::SendMessage { message: Message::Rebase { .. }, .. }) | Some(Effect::StartSession { message: Some(Message::Rebase { .. }), .. })));
    h.done("b", |r| r.base = Some("a1".into()));
    assert_eq!(h.phase("b"), Phase::Enqueued);
}

#[test]
fn spending_past_the_budget_waits_for_a_decision() {
    let mut cfg = config(1, 4, 1, &[Tier::M]);
    cfg.engine.budget_cents = 100;
    let mut h = H::new(cfg);
    add(&mut h, vec![task("a", Tier::M)]).unwrap();
    let spend = |h: &mut H, cents| h.send(Event::Usage { session: h.s.sessions.values().find(|x| x.is_active()).unwrap().id, cents }).unwrap();
    spend(&mut h, 90);
    spend(&mut h, 90);
    assert_eq!((h.phase("a"), h.s.task(0).cost()), (Phase::Running, 90), "a repeat is not new spending");
    let out = spend(&mut h, 101);
    assert!(out.iter().any(|e| matches!(e, Effect::StopSession { checkpoint: true, .. })), "{out:?}");
    let d = h.s.decisions.iter().find(|d| d.open && d.kind == DecisionKind::CostExceeded).unwrap().id;
    h.send(Event::Resolve { decision: d, resolution: Resolution::Accept }).unwrap();
    spend(&mut h, 201);
    assert_eq!(h.phase("a"), Phase::Running, "the decision granted the budget again");
    // The reviewer has a workspace, and so a meter, of its own.
    h.done("a", |_| {});
    spend(&mut h, 1);
    assert_eq!((h.phase("a"), h.s.task(0).cost()), (Phase::Escalated, 202));
    assert_eq!((h.s.tally["w"].cents, h.s.tally["r"].cents), (201, 1));
}

fn passed(h: &mut H, key: &str) {
    let ix = h.s.task_ix(key).unwrap();
    let (session, head) = (h.s.task(ix).reviewer.unwrap(), h.s.task(ix).head.clone());
    h.send(Event::Verdict { session, head, verdict: Verdict::Pass }).unwrap();
}

fn rejected(h: &mut H, key: &str, reason: Rejection) -> Vec<Effect> {
    let t = h.s.task(h.s.task_ix(key).unwrap());
    let ev = Event::Rejected { branch: t.branch.clone(), head: t.enqueued_head.clone().unwrap(), reason };
    h.send(ev).unwrap()
}

/// A fix for a queue rejection is new code: neither the review nor the
/// person's approval covers it. An unchanged patch keeps both.
#[test]
fn approvals_do_not_outlive_the_patch() {
    let mut h = H::new(config(1, 4, 1, &[Tier::M]));
    let mut a = task("a", Tier::M);
    a.human_gate = true;
    add(&mut h, vec![a]).unwrap();
    assert!(h.send(Event::Approve { task: "a".into() }).is_err(), "nothing to approve yet");
    h.done("a", |_| {});
    passed(&mut h, "a");
    h.send(Event::Approve { task: "a".into() }).unwrap();
    assert_eq!(h.phase("a"), Phase::Enqueued);

    rejected(&mut h, "a", Rejection::Conflict { files: vec!["x".into()] });
    h.done("a", |r| r.same_patch = true);
    assert_eq!(h.phase("a"), Phase::Enqueued, "a clean rebase needs nobody");

    rejected(&mut h, "a", Rejection::Checks { log: "test x failed".into() });
    h.done("a", |_| {});
    assert_eq!(h.phase("a"), Phase::InReview);
    passed(&mut h, "a");
    assert_eq!(h.phase("a"), Phase::AwaitingHuman);
}

#[test]
fn an_answered_question_waives_neither_evidence_nor_budget() {
    let mut cfg = config(1, 4, 1, &[Tier::M]);
    cfg.engine.evidence_tiers = vec![Tier::M];
    let mut h = H::new(cfg);
    add(&mut h, vec![task("a", Tier::M)]).unwrap();
    let session = h.worker("a");
    h.send(Event::Ask { session, question: "which?".into() }).unwrap();
    h.send(Event::Answer { task: "a".into(), text: "this".into() }).unwrap();
    let out = h.done("a", |r| r.evidence.clear());
    assert!(out.iter().any(|e| matches!(e, Effect::SendMessage { message: Message::FixReport { .. }, .. })), "{out:?}");
    h.done("a", |r| r.diff_lines = 601);
    assert!(h.s.decisions.iter().any(|d| d.open && d.kind == DecisionKind::BudgetExceeded));
}

/// a <- b <- c, all in the merge queue.
fn enqueued_stack() -> H {
    let mut h = H::new(config(3, 3, 1, &[]));
    let (mut b, mut c) = (task("b", Tier::S), task("c", Tier::S));
    b.stacked_on = Some("a".into());
    c.stacked_on = Some("b".into());
    add(&mut h, vec![task("a", Tier::S), b, c]).unwrap();
    h.done("a", |r| r.head = "a1".into());
    h.done("b", |r| (r.head, r.base) = ("b1".into(), Some("a1".into())));
    h.done("c", |r| (r.head, r.base) = ("c1".into(), Some("b1".into())));
    assert_eq!([h.phase("a"), h.phase("b"), h.phase("c")], [Phase::Enqueued; 3]);
    h
}

fn dequeued(out: &[Effect]) -> Vec<&str> {
    let mut keys: Vec<&str> = out.iter().filter_map(|e| if let Effect::Dequeue { task, .. } = e { Some(task.as_str()) } else { None }).collect();
    keys.sort_unstable();
    keys
}

#[test]
fn a_stack_leaves_the_merge_queue_whole() {
    let mut h = enqueued_stack();
    let out = rejected(&mut h, "a", Rejection::Checks { log: "red".into() });
    assert_eq!(dequeued(&out), ["b", "c"], "the queue dropped a itself");
    assert_eq!((h.phase("b"), h.phase("c")), (Phase::Approved, Phase::Approved));

    let mut h = enqueued_stack();
    let out = h.send(Event::Cancel { task: "a".into() }).unwrap();
    assert_eq!(dequeued(&out), ["a", "b", "c"]);
    assert_eq!(h.phase("b"), Phase::Escalated);
}

#[test]
fn another_landed_commit_is_a_decision() {
    for (resolution, phase) in [(Resolution::Accept, Phase::Landed), (Resolution::Retry { profile: None }, Phase::Enqueued)] {
        let mut h = enqueued_stack();
        let out = h.send(Event::Landed { branch: "task/a".into(), head: "a2".into(), main: None }).unwrap();
        assert_eq!(dequeued(&out), ["b", "c"]);
        assert_eq!(h.phase("a"), Phase::Escalated);
        let d = h.s.decisions.iter().find(|d| d.open && d.kind == DecisionKind::LandedOther).unwrap().id;
        h.send(Event::Resolve { decision: d, resolution }).unwrap();
        assert_eq!(h.phase("a"), phase);
        assert!(h.s.decisions.iter().all(|d| !d.open));
    }
}

#[test]
fn a_change_to_a_file_of_another_live_task_is_refused() {
    let mut h = H::new(config(3, 3, 1, &[]));
    let (mut a, mut b, mut c) = (task("a", Tier::S), task("b", Tier::S), task("c", Tier::S));
    a.claims = vec!["src/a".into()];
    b.claims = vec!["src/b".into()];
    c.claims = vec!["src/b".into()];
    c.stacked_on = Some("b".into());
    add(&mut h, vec![a, b, c]).unwrap();
    let out = h.done("a", |r| r.files = vec!["src/a/x.rs".into(), "src/b/y.rs".into()]);
    let refusal = out.iter().find_map(|e| if let Effect::SendMessage { message: Message::FixReport { problem }, .. } = e { Some(problem.as_str()) } else { None });
    assert!(refusal.is_some_and(|p| p.contains("src/b/y.rs") && p.contains("task b")), "{out:?}");
    // Nobody claims the lock file: allowed, but visible.
    h.done("a", |r| r.files = vec!["src/a/x.rs".into(), "Cargo.lock".into()]);
    assert_eq!(h.phase("a"), Phase::Enqueued);
    assert_eq!(h.s.task(0).outside_claims, ["Cargo.lock"]);
    h.done("b", |r| (r.head, r.files) = ("b1".into(), vec!["src/b/y.rs".into()]));
    h.done("c", |r| (r.base, r.files) = (Some("b1".into()), vec!["src/b/y.rs".into()]));
    assert_eq!(h.phase("c"), Phase::Enqueued, "a stack shares its files");
}

/// Found by `orchestra sim -n 1000`: a stacked child retried after its
/// parent was cancelled waited for the parent's merge forever.
#[test]
fn a_cancelled_dependency_leaves_only_cancel() {
    let mut h = H::new(config(2, 2, 1, &[]));
    let mut b = task("b", Tier::S);
    b.stacked_on = Some("a".into());
    add(&mut h, vec![task("a", Tier::S), b]).unwrap();
    h.done("a", |_| {});
    h.send(Event::Cancel { task: "a".into() }).unwrap();
    assert_eq!(h.phase("b"), Phase::Escalated);
    let d = h.s.decisions.iter().find(|d| d.open).unwrap().id;
    for r in [Resolution::Retry { profile: None }, Resolution::Accept] {
        assert!(h.send(Event::Resolve { decision: d, resolution: r }).unwrap_err().contains("cancel this task"));
    }
    let mut c = task("c", Tier::S);
    c.after = vec!["a".into()];
    assert!(add(&mut h, vec![c]).unwrap_err().contains("cancelled"));
    h.send(Event::Resolve { decision: d, resolution: Resolution::Cancel }).unwrap();
    assert_eq!(h.phase("b"), Phase::Cancelled);
}

/// Found live: reviewers' fixable findings arrived as `block`. The
/// coordinator turns the escalation into a return; the worker gets the
/// findings in its workspace and the task is reviewed again.
#[test]
fn a_review_block_can_be_sent_back_as_findings() {
    let mut h = H::new(config(1, 4, 1, &[Tier::M]));
    add(&mut h, vec![task("a", Tier::M)]).unwrap();
    h.done("a", |_| {});
    let reviewer = h.s.task(0).reviewer.unwrap();
    h.send(Event::Verdict { session: reviewer, head: None, verdict: Verdict::Block { reason: "undo loses tags".into() } }).unwrap();
    assert_eq!(h.phase("a"), Phase::Escalated);
    let d = h.s.decisions.iter().find(|d| d.open).unwrap().id;
    let out = h.send(Event::Resolve { decision: d, resolution: Resolution::Return { findings: "undo loses tags".into(), profile: None } }).unwrap();
    assert!(out.iter().any(|e| matches!(e, Effect::StartSession { message: Some(Message::Return { findings }), .. } if findings == "undo loses tags")), "{out:?}");
    h.done("a", |_| {});
    assert_eq!(h.phase("a"), Phase::InReview, "fixed work is reviewed again");
}

/// Found live: a host went down with escalated tasks on it. Returning the
/// findings on a profile of another pool reworks the branch in a new
/// workspace there and reports the stranded one, while the dead pool is
/// held.
#[test]
fn a_return_on_another_pool_moves_the_task_to_a_new_workspace() {
    let mut cfg = config(1, 4, 1, &[Tier::M]);
    cfg.pools.push(PoolConfig { name: "spare".into(), max_sessions: 1, max_active: 1, capabilities: vec![] });
    cfg.profiles.push(ProfileConfig { name: "s".into(), pool: "spare".into(), provider: "a".into(), escalate_to: None });
    let mut h = H::new(cfg);
    add(&mut h, vec![task("a", Tier::M)]).unwrap();
    h.done("a", |_| {});
    let reviewer = h.s.task(0).reviewer.unwrap();
    h.send(Event::Verdict { session: reviewer, head: None, verdict: Verdict::Block { reason: "fix it".into() } }).unwrap();
    h.send(Event::Hold { name: "down".into(), pool: Some("work".into()), enqueue: false, reason: "host down".into() }).unwrap();
    let d = h.s.decisions.iter().find(|d| d.open).unwrap().id;
    let out = h.send(Event::Resolve { decision: d, resolution: Resolution::Return { findings: "fix it".into(), profile: Some("s".into()) } }).unwrap();
    assert!(out.iter().any(|e| matches!(e, Effect::CreateWorkspace { role: Role::Worker, .. })), "a new workspace on the other pool: {out:?}");
    assert!(h.s.decisions.iter().any(|d| d.open && d.kind == DecisionKind::Leak), "the stranded workspace is reported");
    h.done("a", |_| {});
    assert_eq!(h.phase("a"), Phase::InReview);
}

fn adoption(spec: TaskSpec, phase: AdoptPhase) -> Adoption {
    Adoption {
        task: spec,
        phase,
        workspace: Some("/ws".into()),
        worker: None,
        reviewer: None,
        review_workspace: None,
        head: Some("h1".into()),
        base: None,
        ordinals: Default::default(),
        question: None,
    }
}

/// Tasks in flight under the old process enter at their phase and follow
/// the engine from there: an enqueued parent lands, its approved stacked
/// child is enqueued after a rebase onto the landed head, the idle worker
/// of the child takes the rebase.
#[test]
fn adopted_tasks_continue_from_their_phase() {
    let mut h = H::new(config(2, 2, 1, &[]));
    let parent = adoption(task("p", Tier::S), AdoptPhase::Enqueued);
    let mut c = task("c", Tier::S);
    c.stacked_on = Some("p".into());
    let mut child = adoption(c, AdoptPhase::Approved);
    child.worker = Some("disp-c".into());
    child.base = Some("old".into());
    let mut r = adoption(task("r", Tier::S), AdoptPhase::Running);
    r.worker = Some("disp-r".into());
    let out = h.send(Event::Adopt { tasks: vec![parent, child, r] }).unwrap();
    assert!(out.iter().any(|e| matches!(e, Effect::SendMessage { message: Message::Rebase { .. }, handle, .. } if handle == "disp-c")), "{out:?}");
    assert_eq!((h.phase("p"), h.phase("c"), h.phase("r")), (Phase::Enqueued, Phase::Running, Phase::Running));
    h.send(Event::Landed { branch: "task/p".into(), head: "h1".into(), main: None }).unwrap();
    h.done("c", |r| r.base = Some("h1".into()));
    assert_eq!(h.phase("c"), Phase::Enqueued);
}

#[test]
fn adoption_is_refused_whole_when_any_task_is_inconsistent() {
    let mut h = H::new(config(4, 4, 1, &[Tier::M]));
    let mut a = task("a", Tier::S);
    a.claims = vec!["crates/x".into()];
    let mut b = task("b", Tier::S);
    b.claims = vec!["crates/x/y".into()];
    let err = h.send(Event::Adopt { tasks: vec![adoption(a.clone(), AdoptPhase::Approved), adoption(b, AdoptPhase::Approved)] }).unwrap_err();
    assert!(err.contains("claims overlap"), "{err}");
    let mut running = adoption(task("r", Tier::S), AdoptPhase::Running);
    running.worker = None;
    assert!(h.send(Event::Adopt { tasks: vec![running] }).unwrap_err().contains("worker"));
    let mut q = adoption(task("q", Tier::S), AdoptPhase::WaitingAnswer);
    q.question = Some("which table?".into());
    h.send(Event::Adopt { tasks: vec![q] }).unwrap();
    assert!(h.s.decisions.iter().any(|d| d.open && d.kind == DecisionKind::Question));
    assert_eq!(h.s.tasks.len(), 1, "refused batches left nothing behind");
}

#[test]
fn verdict_for_another_head_is_stale() {
    let mut h = H::new(config(1, 4, 1, &[Tier::M]));
    add(&mut h, vec![task("a", Tier::M)]).unwrap();
    h.done("a", |r| r.head = "h2".into());
    let reviewer = h.s.task(0).reviewer.unwrap();
    let out = step(&mut h.s, &h.cfg, 99, &Event::Verdict { session: reviewer, head: Some("h1".into()), verdict: Verdict::Pass }).unwrap();
    assert!(out.notes[0].contains("stale"));
    assert_eq!(h.phase("a"), Phase::InReview);
    h.send(Event::Verdict { session: reviewer, head: Some("h2".into()), verdict: Verdict::Pass }).unwrap();
    assert_eq!(h.phase("a"), Phase::Enqueued);
}

#[test]
fn idle_session_exit_is_not_a_lost_attempt() {
    let mut h = H::new(config(1, 4, 1, &[Tier::M]));
    add(&mut h, vec![task("a", Tier::M)]).unwrap();
    h.done("a", |_| {});
    let w = h.worker("a");
    h.send(Event::Exited { session: w, reason: "finished".into() }).unwrap();
    assert_eq!(h.s.task(0).attempt, 0);
    assert_eq!(h.phase("a"), Phase::InReview);
}

/// Only the polls of `run` see a loaded host recover: `run` must not return
/// while work waits for that.
#[test]
fn work_held_back_by_a_loaded_host_is_not_at_rest() {
    let mut h = H::new(config(1, 1, 1, &[Tier::M]));
    let pressure = |h: &mut H, high| {
        for pool in ["work", "review"] {
            h.send(Event::Pressure { pool: pool.into(), high }).unwrap();
        }
    };
    pressure(&mut h, true);
    assert!(view::at_rest(&h.s), "nothing waits");
    add(&mut h, vec![task("a", Tier::M)]).unwrap();
    assert_eq!(h.phase("a"), Phase::Queued);
    assert!(!view::at_rest(&h.s));

    pressure(&mut h, false);
    pressure(&mut h, true);
    h.done("a", |_| {});
    assert_eq!(h.phase("a"), Phase::ReviewQueued);
    assert!(!view::at_rest(&h.s));

    pressure(&mut h, false);
    assert_eq!(h.phase("a"), Phase::InReview);
}

/// Without a merge queue `enqueue` is confirmed by the person who merges.
#[test]
fn a_merge_by_hand_counts_as_waiting_for_a_person() {
    let mut h = H::new(config(2, 2, 1, &[]));
    add(&mut h, vec![task("a", Tier::S)]).unwrap();
    let enqueue = |h: &mut H| {
        h.done("a", |_| {});
        h.s.task(0).handover.unwrap()
    };
    let waited = |h: &H, now: Ts| view::stats(&h.s, now).waiting_for_person;
    let first = enqueue(&mut h);
    let t0 = h.t;
    assert_eq!(waited(&h, t0 + 50), 50, "still waiting");

    // Back to the worker unconfirmed: the wait ends with the phase.
    h.t = t0 + 99;
    let head = h.s.task(0).head.clone().unwrap();
    h.send(Event::Rejected { branch: "task/a".into(), head, reason: Rejection::Other { reason: "no".into() } }).unwrap();
    assert_eq!(waited(&h, h.t + 500), 100);

    let second = enqueue(&mut h);
    let t1 = h.t;
    h.t = t1 + 9;
    h.send(Event::EffectOk { effect: first, handle: None }).unwrap();
    assert_eq!(waited(&h, t1 + 20), 120, "a late answer to the first one ends nothing");
    h.t = t1 + 29;
    h.send(Event::EffectOk { effect: second, handle: None }).unwrap();
    assert_eq!(waited(&h, t1 + 5000), 130, "the queue's own time does not count");
    assert_eq!(view::stats(&h.s, t1 + 5000).handover_secs, 130);
}

#[test]
fn landing_releases_everything() {
    let mut h = H::new(config(1, 1, 1, &[]));
    add(&mut h, vec![task("a", Tier::S)]).unwrap();
    h.done("a", |r| r.head = "z".into());
    let out = h.send(Event::Landed { branch: "task/a".into(), head: "z".into(), main: None }).unwrap();
    assert!(out.iter().any(|e| matches!(e, Effect::RemoveWorkspace { .. })));
    assert!(h.s.sessions.is_empty());
    let dup = step(&mut h.s, &h.cfg, 50, &Event::Landed { branch: "task/a".into(), head: "z".into(), main: None }).unwrap();
    assert!(dup.effects.is_empty() && !dup.notes.is_empty(), "duplicate landing is a no-op");
}

#[test]
fn claims_overlap_on_path_boundaries() {
    for (a, b, overlap) in [
        ("crates/a", "crates/a", true),
        ("crates/a", "crates/a/src", true),
        ("crates/a/", "crates/a/src", true),
        ("crates/a", "crates/ab", false),
        ("docs", "crates/docs", false),
    ] {
        assert_eq!(claims_overlap(a, b), overlap, "{a} vs {b}");
        assert_eq!(claims_overlap(b, a), overlap, "{b} vs {a}");
    }
}

#[test]
fn state_round_trips_through_json() {
    let mut h = H::new(config(2, 2, 1, &[Tier::M]));
    add(&mut h, vec![task("a", Tier::M), task("b", Tier::S)]).unwrap();
    h.done("a", |_| {});
    let json = serde_json::to_string(&h.s).unwrap();
    let mut back: State = serde_json::from_str(&json).unwrap();
    back.rebuild();
    assert_eq!(back, h.s);
}
