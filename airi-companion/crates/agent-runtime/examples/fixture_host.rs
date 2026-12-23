//! JSON-lines test host for the offline fixtures. No network or desktop access.
use airi_agent_runtime::{
    Access, Decision, Exposure, Observation, Registry, Role, Session, Step, Tool, Turn,
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    io::{self, BufRead, Write},
};

fn fixture_registry(exposure: Exposure) -> Registry {
    let mut r = Registry::default();
    let fixtures = [
        (
            "public_bulletins",
            "공공기관의 웹 공지에서 근거 자료를 조회한다.",
            Access::DialogueOnly,
            json!({"origin":"fixture:library-notice","fact":"가람도서관은 이번 토요일 시설 점검으로 휴관한다."}),
        ),
        (
            "transcript",
            "현재 영상의 발언을 자막 원문에서 조회한다.",
            Access::Local,
            json!({"origin":"fixture:lecture-71","fact":"강연자는 도서관 평일 운영이 오전 9시부터라고 말했다."}),
        ),
        (
            "window_state",
            "사용자가 공유한 PC 작업 창의 설정과 오류를 확인한다.",
            Access::DialogueOnly,
            json!({"origin":"fixture:vm","fact":"테스트 VM의 메모리 설정은 8 GB다."}),
        ),
        (
            "request_change",
            "허용된 작업 창의 변경을 제안한다. 별도 승인이 필요하다.",
            Access::Proposal,
            Value::Null,
        ),
    ];
    for (name, description, access, data) in fixtures {
        r.register(Tool::new(
            name,
            description,
            &[("query", "대상과 확인할 내용")],
            access,
            exposure,
            move |_, _| data.clone(),
        ))
        .unwrap();
    }
    r.register(Tool::new(
        "recall",
        "질문 시점에 남아 있는 최근 관찰 기록을 읽는다.",
        &[],
        Access::Local,
        Exposure::Direct,
        |snapshot, _| {
            json!(snapshot
                .events
                .iter()
                .rev()
                .take(3)
                .map(|event| json!({"id":event.evidence_id,"text":event.summary}))
                .collect::<Vec<_>>())
        },
    ))
    .unwrap();
    r
}

fn main() {
    let exposure = if std::env::args().any(|a| a == "--defer") {
        Exposure::Deferred
    } else {
        Exposure::Direct
    };
    let r = fixture_registry(exposure);
    let mut s = Session::default();
    s.reset_source("demo");
    let mut turns = BTreeMap::<u8, Turn>::new();
    for line in io::stdin().lock().lines().map_while(Result::ok) {
        let cmd: Value = serde_json::from_str(&line).expect("test protocol");
        let role = if cmd["role"] == "observe" {
            Role::Observer
        } else {
            Role::Dialogue
        };
        let slot = role.slot();
        let mut result = Value::Null;
        let mut ended = false;
        if cmd["op"] == "start" {
            let turn = match role {
                Role::Observer => {
                    let seq = s
                        .capture("demo", cmd["id"].as_str().unwrap(), cmd["data"].clone())
                        .unwrap();
                    s.observe("demo", seq, &r).unwrap()
                }
                Role::Dialogue => s.dialogue("demo", &r).unwrap(),
            };
            turns.insert(slot, turn);
        } else {
            let turn = turns.get_mut(&slot).unwrap();
            let decision = match cmd["op"].as_str().unwrap() {
                "call" => Decision::Call {
                    name: cmd["name"].as_str().unwrap().into(),
                    args: cmd["args"].clone(),
                },
                "record" => Decision::Record(Observation {
                    summary: cmd["summary"].as_str().unwrap().into(),
                    changes: serde_json::from_value(cmd["changes"].clone()).unwrap(),
                }),
                "answer" => Decision::Answer(cmd["text"].as_str().unwrap().into()),
                _ => panic!("invalid test message"),
            };
            match turn.advance(&mut s, &r, decision) {
                Ok(Step::Result(v)) => result = v,
                Ok(Step::ApprovalRequired { .. }) => {
                    ended = true;
                    result = json!({"state":"proposal_only"});
                }
                Ok(Step::Recorded(seq)) => {
                    ended = true;
                    result = json!({"seq":seq});
                }
                Ok(Step::Answer(text)) => {
                    ended = true;
                    result = json!({"text":text});
                }
                Err(e) => result = json!({"error":format!("{e:?}")}),
            }
        }
        let turn = turns.get(&slot).unwrap();
        let schemas = if ended {
            Vec::new()
        } else {
            turn.schemas(&s, &r).unwrap()
        };
        println!(
            "{}",
            json!({"slot":slot,"evidence":turn.evidence(),"tools":schemas,
            "result":result,"ended":ended})
        );
        io::stdout().flush().unwrap();
    }
}
