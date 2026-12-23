use airi_agent_runtime::*;
use serde_json::{json, Value};

#[test]
fn real_opening_survives_more_than_a_full_window_of_observations() {
    let (mut s, r) = init();
    for n in 0..310 {
        let mut job = insert(&mut s, &r, &format!("frame-{n}"));
        job.advance(&mut s, &r, record(&n.to_string())).unwrap();
    }
    let q = s.dialogue("video", &r).unwrap();
    let view = q.snapshot();
    assert_eq!(view.events.first().unwrap().evidence_id, "frame-0");
    assert_eq!(view.events.last().unwrap().evidence_id, "frame-309");
    assert_eq!(view.facts["score"], "309");
    assert!(view.events.len() <= 257);
}

#[test]
fn async_provider_validates_and_cannot_finish_a_replaced_turn() {
    let (mut s, mut r) = init();
    r.register(
        Tool::host(json!({"type":"function","function":{"name":"clock_lookup",
        "parameters":{"type":"object","properties":{"seconds":{"type":"integer"},
            "kind":{"type":"string","enum":["time","range"]}},"required":["seconds"]}}}))
        .unwrap(),
    )
    .unwrap();
    let mut ob = insert(&mut s, &r, "ob");
    assert_eq!(
        ob.begin_host(&s, &r, "clock_lookup", json!({"seconds":0})),
        Err(Error::Unavailable)
    );
    let mut q = s.dialogue("video", &r).unwrap();
    for bad in [
        json!({}),
        json!({"seconds":-1}),
        json!({"seconds":2,"kind":"write"}),
    ] {
        assert_eq!(
            q.begin_host(&s, &r, "clock_lookup", bad),
            Err(Error::InvalidArguments)
        );
    }
    q.begin_host(&s, &r, "clock_lookup", json!({"seconds":0}))
        .unwrap();
    s.cancel_dialogue();
    assert_eq!(q.finish_host(&s, &r, json!(true)), Err(Error::Stale));
    assert!(q.receipts().is_empty());
}

fn init() -> (Session, Registry) {
    let mut s = Session::default();
    s.reset_source("video");
    s.reset_source("vm");
    let mut r = Registry::default();
    r.register(Tool::new(
        "history",
        "Facts at request time",
        &[],
        Access::Local,
        Exposure::Direct,
        |v, _| json!(v.facts),
    ))
    .unwrap();
    (s, r)
}
fn record(value: &str) -> Decision {
    Decision::Record(Observation {
        summary: "same scene".into(),
        changes: [("score".into(), value.into())].into(),
    })
}
fn call(name: &str, args: Value) -> Decision {
    Decision::Call {
        name: name.into(),
        args,
    }
}
fn insert(s: &mut Session, r: &Registry, id: &str) -> Turn {
    let c = s.capture("video", id, json!({"frame":id})).unwrap();
    s.observe("video", c, r).unwrap()
}

#[test]
fn capture_during_reply_is_seen_only_by_next_question() {
    let (mut s, r) = init();
    let mut a = insert(&mut s, &r, "a");
    a.advance(&mut s, &r, record("1-0")).unwrap();
    let mut q = s.dialogue("video", &r).unwrap();
    let mut b = insert(&mut s, &r, "b");
    assert_eq!((q.role().slot(), b.role().slot()), (0, 1));
    b.advance(&mut s, &r, record("2-0")).unwrap();
    assert_eq!(
        q.advance(&mut s, &r, call("history", json!({}))),
        Ok(Step::Result(json!({"score":"1-0"})))
    );
    q.advance(&mut s, &r, Decision::Answer("1-0".into()))
        .unwrap();
    let next = s.dialogue("video", &r).unwrap();
    assert_eq!(next.snapshot().facts["score"], "2-0");
    assert_eq!(next.snapshot().events.len(), 2);
}
#[test]
fn later_capture_wins_even_if_processed_first() {
    let (mut s, r) = init();
    let seq = s.capture("video", "a", json!("old")).unwrap();
    let mut b = insert(&mut s, &r, "b");
    b.advance(&mut s, &r, record("2-0")).unwrap();
    let mut a = s.observe("video", seq, &r).unwrap();
    assert!(a.snapshot().facts.is_empty());
    assert!(a.snapshot().events.is_empty());
    a.advance(&mut s, &r, record("1-0")).unwrap();
    let q = s.dialogue("video", &r).unwrap();
    assert_eq!(q.snapshot().facts["score"], "2-0");
}
#[test]
fn new_question_cancels_speech_without_cancelling_observation() {
    let (mut s, r) = init();
    let mut ob = insert(&mut s, &r, "a");
    let mut old = s.dialogue("video", &r).unwrap();
    let current = s.dialogue("vm", &r).unwrap();
    assert_eq!(
        old.advance(&mut s, &r, Decision::Answer("old".into())),
        Err(Error::Stale)
    );
    ob.advance(&mut s, &r, record("1-0")).unwrap();
    assert!(current.snapshot().facts.is_empty());
}
#[test]
fn seek_invalidates_inflight_capture_without_touching_other_sources() {
    let (mut s, r) = init();
    let mut ob = insert(&mut s, &r, "a");
    let mut q = s.dialogue("vm", &r).unwrap();
    s.reset_source("video");
    assert_eq!(ob.advance(&mut s, &r, record("2-0")), Err(Error::Stale));
    assert!(q.advance(&mut s, &r, Decision::Answer("ok".into())).is_ok());
    assert!(s.dialogue("video", &r).unwrap().snapshot().facts.is_empty());
}
#[test]
fn expired_sample_moves_from_pending_to_gap() {
    let (mut s, r) = init();
    let seq = s.capture("video", "a", json!(1)).unwrap();
    let mut ob = s.observe("video", seq, &r).unwrap();
    assert_eq!(s.dialogue("video", &r).unwrap().snapshot().pending, ["a"]);
    s.expire("video", seq).unwrap();
    assert_eq!(ob.advance(&mut s, &r, record("3-0")), Err(Error::Stale));
    let q = s.dialogue("video", &r).unwrap();
    assert!(q.snapshot().pending.is_empty());
    assert_eq!(q.snapshot().gaps, ["a"]);
}
#[test]
fn deferred_tool_is_discoverable_only_in_permitted_role_and_turn() {
    let (mut s, mut r) = init();
    r.register(Tool::new(
        "external_example",
        "optional",
        &[("query", "subject")],
        Access::DialogueOnly,
        Exposure::Deferred,
        |_, a| a["query"].clone(),
    ))
    .unwrap();
    let mut ob = insert(&mut s, &r, "a");
    assert!(!json!(ob.schemas(&s, &r).unwrap())
        .to_string()
        .contains("external_example"));
    assert_eq!(
        ob.advance(
            &mut s,
            &r,
            call("tool_describe", json!({"name":"external_example"}))
        ),
        Err(Error::Unavailable)
    );
    let mut q = s.dialogue("video", &r).unwrap();
    let valid = || call("external_example", json!({"query":"ok"}));
    assert_eq!(q.advance(&mut s, &r, valid()), Err(Error::Unavailable));
    q.advance(
        &mut s,
        &r,
        call("tool_describe", json!({"name":"external_example"})),
    )
    .unwrap();
    assert!(q
        .schemas(&s, &r)
        .unwrap()
        .iter()
        .any(|t| t["function"]["name"] == "external_example"));
    assert_eq!(
        q.advance(&mut s, &r, call("external_example", json!({"wrong":"x"}))),
        Err(Error::InvalidArguments)
    );
    assert_eq!(
        q.advance(&mut s, &r, valid()),
        Ok(Step::Result(json!("ok")))
    );
    let mut fresh = s.dialogue("video", &r).unwrap();
    assert_eq!(fresh.advance(&mut s, &r, valid()), Err(Error::Unavailable));
}
#[test]
fn no_mutating_handler_runs_even_after_proposal() {
    let (mut s, mut r) = init();
    r.register(Tool::new(
        "change",
        "proposal",
        &[],
        Access::Proposal,
        Exposure::Direct,
        |_, _| panic!("side effect"),
    ))
    .unwrap();
    let mut ob = insert(&mut s, &r, "a");
    assert_eq!(
        ob.advance(&mut s, &r, call("change", json!({}))),
        Err(Error::Unavailable)
    );
    assert_eq!(
        ob.advance(&mut s, &r, Decision::Answer("no".into())),
        Err(Error::WrongRole)
    );
    let mut q = s.dialogue("video", &r).unwrap();
    assert_eq!(q.advance(&mut s, &r, record("2-0")), Err(Error::WrongRole));
    assert!(matches!(
        q.advance(&mut s, &r, call("change", json!({}))),
        Ok(Step::ApprovalRequired { .. })
    ));
    assert_eq!(
        q.advance(&mut s, &r, call("change", json!({}))),
        Err(Error::Finished)
    );
}
#[test]
fn removing_a_tool_revokes_old_plans() {
    let (mut s, mut r) = init();
    let mut q = s.dialogue("video", &r).unwrap();
    r.remove("history");
    assert_eq!(
        q.advance(&mut s, &r, call("history", json!({}))),
        Err(Error::Stale)
    );
    let q = s.dialogue("video", &r).unwrap();
    assert!(q.schemas(&s, &r).unwrap().is_empty());
}
#[test]
fn repeated_calls_and_invalid_arguments_consume_budget() {
    let (mut s, r) = init();
    let mut q = s.dialogue("video", &r).unwrap();
    q.advance(&mut s, &r, call("history", json!({}))).unwrap();
    assert_eq!(
        q.advance(&mut s, &r, call("history", json!({}))),
        Err(Error::DuplicateCall)
    );
    for _ in 0..2 {
        assert_eq!(
            q.advance(&mut s, &r, call("history", json!({"extra":true}))),
            Err(Error::InvalidArguments)
        );
    }
    assert_eq!(
        q.advance(&mut s, &r, call("history", json!({}))),
        Err(Error::Budget)
    );
    assert!(q.schemas(&s, &r).unwrap().is_empty());
    assert_eq!(q.receipts().len(), 1);
    assert!(q
        .advance(&mut s, &r, Decision::Answer("done".into()))
        .is_ok());
}
#[test]
fn duplicate_capture_and_replayed_observation_cannot_commit_twice() {
    let (mut s, r) = init();
    let seq = s.capture("video", "same", json!(0)).unwrap();
    let mut a = s.observe("video", seq, &r).unwrap();
    let mut b = s.observe("video", seq, &r).unwrap();
    a.advance(&mut s, &r, record("1-0")).unwrap();
    assert_eq!(b.advance(&mut s, &r, record("2-0")), Err(Error::Stale));
    assert_eq!(
        s.capture("video", "same", json!(0)),
        Err(Error::InvalidArguments)
    );
}
