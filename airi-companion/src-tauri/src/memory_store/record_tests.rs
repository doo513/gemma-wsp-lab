use super::*;
use crate::{
    companion::Scope,
    visual_sensing::{FrameTiming, VisualSensingState},
};

const SID: &str = "chat-trace";
fn temp() -> (MemoryStore, PathBuf) {
    let dir = std::env::temp_dir().join(format!("airi-test-{}", uuid::Uuid::new_v4()));
    let m = MemoryStore::new(dir.clone());
    m.activate(SID).unwrap();
    (m, dir)
}
fn scope() -> Scope {
    Scope {
        session: SID.into(),
        episode: "run-A".into(),
        media_key: "video:src".into(),
        generation: 1,
        position_ms: Some(30000),
        ..Default::default()
    }
}
fn event(id: &str, ms: u64, kind: &str, label: &str, refs: &[&str]) -> StoredEventRecord {
    serde_json::from_value(json!({"eventId":id,"sessionId":SID,"source":"media",
      "appOrUrl":scope().storage_key(),"playbackGen":1,"mediaPositionMs":ms,
      "observedAtMs":100000+ms,"interpretedAtMs":109000+ms,"eventType":kind,
      "summary":label,"evidence":refs}))
    .unwrap()
}
fn observe(m: &MemoryStore, id: &str, ms: u64, key: &str, value: &str, source: &str) -> bool {
    m.record_with_evidence(event(id,ms,"observation",value,&[source]),BTreeMap::from([(key.into(),value.into())]),
      "테스트".into(),json!({"attributes":[{"key":key,"entity":"lamp","field":"lit","value":value}],"axis":"media"}))
}
#[test]
fn typed_diversity_preserves_distinct_sources_and_checks_direct_quotes() {
    let (m, dir) = temp();
    assert!(m.append_captured(
        event("cue", 500, "caption", "alpha beta", &[]),
        json!({"basis":"cue"})
    ));
    for i in 0..9 {
        let t = if i == 0 {
            "alpha beta".to_owned()
        } else {
            format!("alpha beta {i}")
        };
        assert!(m.record_with_evidence(
            event(
                &format!("obs-item-{i}"),
                1000 + i,
                "observation",
                &t,
                &["cue"]
            ),
            BTreeMap::new(),
            "demo".into(),
            json!({"channel":"speech_summary","extract":true})
        ));
    }
    assert!(m.append_captured(
        event("screen", 2000, "observation", "alpha visible", &[]),
        json!({"channel":"visual"})
    ));
    let view = m.read_view(&scope());
    let res = view.retrieve("observation", "alpha beta zeta", None, 5);
    assert_eq!(res["retrieval"]["top5"][1]["id"], "screen");
    assert_eq!(res["evidence"][1]["kind"], "observation");
    assert_eq!(
        view.retrieve("observation", "", Some((1000, 1001)), 3)["evidence"][0]["basis"],
        "direct"
    );
    assert_eq!(
        view.retrieve("observation", "", Some((1000, 1001)), 3)["evidence"][1]["basis"],
        "inferred"
    );
    drop(view);
    drop(m);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn initialisms_need_an_in_scope_phrase_and_literal_uppercase() {
    let (m, dir) = temp();
    for (id, label) in [
        ("exp", "network protocol"),
        ("alias", "NP 34%"),
        ("lower", "np 8%"),
        ("unrelated", "NN 72%"),
    ] {
        assert!(m.append_captured(
            event(id, 500, "observation", label, &[]),
            json!({"channel":"visual"})
        ));
    }
    let view = m.read_view(&scope());
    let r = view.retrieve("observation", "network protocol count", None, 7);
    assert!(r["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["id"] == "alias" && row["match"] == "possible_initials"));
    assert!(!r["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .any(|row| row["id"] == "lower"));
    assert_eq!(
        view.retrieve("observation", "network name count", None, 7)["evidence"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    drop(view);
    drop(m);
    let _ = fs::remove_dir_all(dir);
}
#[test]
fn old_specific_hits_survive_a_flood_and_keep_rank() {
    let (m, dir) = temp();
    assert!(m.append_event(event("old", 1100, "caption", "quartz 2/3", &[])));
    for i in 0..108 {
        assert!(m.append_event(event(
            &format!("near-{i}"),
            2000 + i,
            "caption",
            &format!("generic {i}"),
            &[]
        )));
    }
    let mut other = event("other", 500, "caption", "generic quartz", &[]);
    other.playback_gen = Some(2);
    assert!(m.append_event(other));
    let view = m.read_view(&scope());
    let result = view.retrieve("speech", "generic quartz", None, 5);
    assert_eq!(result["evidence"][0]["id"], "old");
    assert_eq!(result["retrieval"]["top5"][0]["id"], "old");
    assert!(result["retrieval"]["candidateCount"].as_u64().unwrap() <= 96);
    assert!(!result.to_string().contains("other"));
    assert_eq!(
        view.retrieve("speech", "2/3", None, 5)["evidence"][0]["id"],
        "old"
    );
    assert_eq!(
        view.retrieve("speech", "quartz", Some((5000, 9000)), 5)["found"],
        false
    );
    assert_eq!(
        view.retrieve("speech", "absent", None, 5)["status"],
        "no_match"
    );
    drop(view);
    drop(m);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn grouped_events_seek_each_sample_without_stretching_across_a_gap() {
    let (m, dir) = temp();
    let mut s = scope();
    let visual = VisualSensingState::default();
    let now = current_unix_ms();
    s.generation = visual.sync_playback_clock("src", 1, 50000, true, now).0;
    let mut refs = Vec::new();
    for ms in [15000, 16000] {
        visual
            .ingest_timed_frame(
                "",
                Some(&[255, 216, 9, 255, 217]),
                64,
                36,
                Some(ms),
                now + ms,
                true,
                None,
                FrameTiming::default(),
            )
            .unwrap();
        refs.push(
            m.remember_frame(&s, &visual.current_at_question(u64::MAX).unwrap())
                .unwrap(),
        );
    }
    let mut e = event(
        "obs-group",
        15000,
        "observation",
        "Blue banner",
        &[&refs[0], &refs[1]],
    );
    e.playback_gen = Some(s.generation);
    assert!(m.record_with_evidence(
        e,
        BTreeMap::new(),
        "sample".into(),
        json!({
        "kind":"interpretation","axis":"media","language":"en","frameTimesMs":[15000,16000]})
    ));
    drop(m);
    {
        let m = MemoryStore::new(dir.clone());
        m.activate(SID).unwrap();
        let view = m.read_view(&s);
        for q in ["", "banner"] {
            let hit = view.retrieve("observation", q, Some((16000, 16000)), 2);
            assert_eq!(hit["evidence"][0]["at"], "00:16", "{hit}");
            assert_eq!(hit["evidence"][0]["refs"], json!([refs[1]]));
            assert_eq!(
                view.retrieve("observation", q, Some((15001, 15999)), 2)["found"],
                false
            );
            assert_eq!(
                view.explore(q, Some((16000, 16000)), None, false)["evidence"][0]["refs"],
                json!([refs[1]])
            );
        }
        s.position_ms = Some(15000);
        assert_eq!(
            m.read_view(&s).retrieve("observation", "", None, 2)["evidence"][0]["refs"],
            json!([refs[0]])
        );
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn actual_frame_trace_is_stable_and_visible_without_jpeg() {
    let (m, dir) = temp();
    let visual = VisualSensingState::default();
    let mut scope = scope();
    let now = current_unix_ms();
    let (gen, _, _) = visual.sync_playback_clock("src", 0, 50000, true, now);
    scope.generation = gen;
    visual
        .ingest_timed_frame(
            "",
            Some(&[255, 216, 9, 255, 217]),
            64,
            36,
            Some(0),
            now,
            true,
            None,
            FrameTiming {
                received_ms: Some(now + 15),
                player_ms: Some(11),
                presented_ms: Some(0),
                decoder_us: Some(500),
            },
        )
        .unwrap();
    let img = visual.current_at_question(u64::MAX).unwrap();
    let id = m.remember_frame(&scope, &img).unwrap();
    assert_eq!(Some(id.clone()), m.remember_frame(&scope, &img));
    assert!(visual.available_assets().contains(&id));
    let mut ev = event("obs-A", 0, "observation", "표시등 켜짐", &[&id]);
    ev.playback_gen = Some(gen);
    ev.observed_at_ms = now;
    assert!(m.record_with_evidence(ev,BTreeMap::from([("lamp.lit".into(),"true".into())]),"test".into(),
        json!({"attributes":[{"key":"lamp.lit","entity":"lamp","field":"lit","value":true}],"axis":"media"})));
    visual.reset();
    assert!(visual.available_assets().is_empty());
    let page = m.log_page(i64::MAX, "").unwrap();
    assert_eq!(page["events"][0]["record"]["kind"], "summary");
    assert_eq!(page["events"][0]["related"].as_array().unwrap().len(), 2);
    let all = m.export_records(SID).unwrap();
    assert_eq!(all.len(), 3);
    assert!(!json!(all).to_string().contains("base64"));
    let input = all.iter().find(|r| r["id"] == id).unwrap();
    assert_eq!(input["time"]["position"]["startMs"], 0);
    assert_eq!(input["time"]["receivedAtMs"], now + 15);
    assert_eq!(input["data"]["frameUs"], 500);
    assert_eq!(input["data"]["playerMs"], 11);
    assert!(all.iter().any(|v| v["data"]["value"] == true));
    let export = m.export_jsonl(SID, "session", &all).unwrap();
    assert_eq!(
        fs::read_to_string(export["path"].as_str().unwrap())
            .unwrap()
            .lines()
            .count(),
        3
    );
    dump("frame", &all);
    drop(m);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn late_events_preserve_as_of_view_and_latest_per_field() {
    let (m, dir) = temp();
    let add = |id: &str, ms, value: &str| {
        let e = event(id, ms, "caption", value, &[]);
        assert!(m.append_captured(e.clone(), json!({"basis":"cue","axis":"media"})));
        assert!(m.append_captured(e.clone(), json!({"basis":"cue","axis":"media"})));
        assert!(!m.append_event(event(id, ms, "caption", "different", &[])));
        assert!(observe(&m, &format!("obs-{id}"), ms, "lamp.lit", value, id))
    };
    add("a", 10000, "off");
    add("b", 16000, "off");
    let before = m.read_view(&scope());
    add("c", 12000, "on");
    assert_eq!(
        before.retrieve("observation", "on", Some((11000, 15000)), 5)["found"],
        false
    );
    assert_eq!(
        m.read_view(&scope())
            .retrieve("observation", "on", Some((11000, 15000)), 5)["found"],
        true
    );
    assert_eq!(
        m.read_view(&scope())
            .retrieve("observation", "on", Some((15000, 16000)), 5)["found"],
        false
    );
    assert_eq!(m.visible_log().len(), 6);
    let restored = m.activate(SID).unwrap().unwrap();
    assert_eq!(restored.state_card.entries[0].value, "off");
    assert_eq!(restored.state_card.media_pos_ms, Some(16000));
    assert!(!m.append_event(event("a", 10000, "caption", "conflict", &[])));
    drop(before);
    drop(m);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn corrected_cue_invalidates_dependent_summary_and_survives_restart() {
    let (m, dir) = temp();
    assert!(m.append_captured(
        event("old", 0, "caption", "처음", &[]),
        json!({"axis":"watch","basis":"cue"})
    ));
    assert!(observe(&m, "obs-A", 0, "lamp.lit", "old", "old"));
    let before = m.read_view(&scope());
    assert!(m.append_captured(
        event("new", 0, "caption", "처음입니다", &[]),
        json!({"axis":"watch","replaces":"old","basis":"cue","endMs":800})
    ));
    assert_eq!(before.retrieve("observation", "", None, 8)["found"], true);
    let after = m.read_view(&scope());
    assert_eq!(
        after.retrieve("speech", "처음", Some((700, 799)), 8)["found"],
        true
    );
    assert_eq!(
        after.retrieve("speech", "", Some((800, 900)), 8)["found"],
        false
    );
    assert_eq!(after.retrieve("observation", "", None, 8)["found"], false);
    assert_eq!(
        after.retrieve("speech", "", None, 8)["evidence"][0]["id"],
        "new"
    );
    assert!(m.append_captured(
        event("gap-A", 1000, "gap", "누락", &[]),
        json!({"axis":"watch","channel":"asr","reason":"unavailable"})
    ));
    let mut tool = event("tool-A", 1100, "tool_result", "조회 완료", &["new"]);
    tool.source = "tool".into();
    assert!(m.append_captured(tool,json!({"tool":"search_transcript","callId":"c","taskId":"k","turnId":"t","outcome":"returned"})));
    let all = m.export_records(SID).unwrap();
    assert!(all
        .iter()
        .any(|x| x["replaces"] == "old" && x["time"]["position"]["axis"] == "watch"));
    assert!(!all.iter().any(|x| x["id"] == "obs-A"));
    dump("session", &all);
    assert!(!observe(&m, "late", 1100, "lamp.lit", "old", "old"));
    let restored = m.activate(SID).unwrap().unwrap();
    assert!(restored.state_card.entries.is_empty());
    for id in ["old", "obs-A"] {
        assert_eq!(
            restored
                .recent_events
                .iter()
                .find(|r| r.event_id == id)
                .unwrap()
                .status,
            "superseded"
        );
    }
    drop(before);
    drop(after);
    drop(m);
    let _ = fs::remove_dir_all(dir);
}

pub(crate) fn dump(name: &str, rows: &[Value]) {
    if let Some(dir) = std::env::var_os("AIRI_TEST_RECORDS") {
        let dir = PathBuf::from(dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(format!("{name}.jsonl")),
            rows.iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n"),
        )
        .unwrap();
    }
}
