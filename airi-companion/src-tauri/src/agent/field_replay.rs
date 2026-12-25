//! Opt-in local integration probes against an already running loopback Gemma.
//! No user profile, capture, network tools or desktop actions are opened.
use super::*;
use std::sync::{Arc, RwLock};

#[test]
#[ignore = "requires a private fixture and the local model on port 9931"]
fn replay_saved_evidence() {
    let file = std::env::var_os("AIRI_FIELD_FIXTURE").expect("fixture path");
    let cases: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    let dir = std::env::temp_dir().join(format!("airi-replay-{}", uuid::Uuid::new_v4()));
    let (settings, state) = local_state(&dir);
    {
        let journal = crate::journal::Journal::open(&dir).unwrap();
        let runtime = Runtime::default();
        let memory = MemoryStore::new(dir.join("memory"));
        let mut selected = String::new();
        let visual = VisualSensingState::default();
        let ws = WsIngestState::default();
        let audio = AppAudio::default();
        let desktop = DesktopObserverState::default();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        for case in cases.as_array().unwrap() {
            let scope: Scope = serde_json::from_value(case["scope"].clone()).unwrap();
            if selected != scope.session {
                memory.activate(&scope.session).unwrap();
                selected = scope.session.clone();
            }
            for row in case["events"].as_array().unwrap() {
                assert!(memory.replay_captured(
                    serde_json::from_value(row.clone()).unwrap(),
                    row["capture"].clone()
                ));
            }
            let sources = providers::Sources {
                state: &state,
                scope: &scope,
                cutoff: current_unix_ms(),
                ws: &ws,
                visual: &visual,
                audio: &audio,
                audio_token: None,
                memory: memory.read_view(&scope),
                journal: &journal,
                desktop: &desktop,
            };
            let mut job = runtime.dialogue(&scope, true, false, false).unwrap();
            let name = case["name"].as_str().unwrap();
            let h: Vec<crate::ChatMessage> =
                serde_json::from_value(case["history"].clone()).unwrap();
            let outcome = rt.block_on(grounding::handle(
                &sources,
                &mut job,
                &settings,
                name,
                Instant::now(),
                case["question"].as_str().unwrap(),
                &h,
                "한국어로 답한다.",
                0,
            ));
            let v = match outcome {
                Ok(Some(v)) => v,
                Ok(None) => json!({"error":"not_local_read"}),
                Err(e) => json!({"error":e}),
            };
            let steps = v["toolSteps"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|e| json!([e["tool"], e["args"], e["outcome"]]))
                .collect::<Vec<_>>();
            let trace =
                std::fs::read_to_string(dir.join("agent-metrics.jsonl")).unwrap_or_default();
            let funnel = trace
                .lines()
                .rev()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok())
                .find(|row| row["kind"] == "evidence_funnel" && row["requestId"] == name)
                .unwrap_or_default();
            let probes=case["probeIds"].as_array().into_iter().flatten().map(|id|{
                let contains=|arr:&Value|arr.as_array().is_some_and(|a|a.contains(id));
                let rank=funnel["lookups"].as_array().into_iter().flatten()
                    .filter_map(|l|l["top5"].as_array()?.iter().position(|r|r["id"]==*id).map(|i|i+1)).min();
                let selected=funnel["lookups"].as_array().into_iter().flatten().any(|l|contains(&l["selected"]));
                json!({"rank":rank,"selected":selected,"prompted":contains(&funnel["prompted"]),
                    "claimed":contains(&funnel["claimed"]),"accepted":contains(&funnel["accepted"])})
            }).collect::<Vec<_>>();
            println!(
                "REPLAY {}",
                json!({"case":name,"topMs":funnel["lookups"].as_array().map(|v|v.iter().map(|r|r["top5"].as_array().map(|l|l.iter().map(|x|&x["atMs"]).collect::<Vec<_>>())).collect::<Vec<_>>()),"probes":probes,"coverage":v["coverage"],"period":v["period"],"reply":v["reply"],"status":v["verification"]["status"],"err":v["error"],"tokens":v["promptTokens"],"cached":v["promptCachedTokens"],"used":v["verification"]["used"].as_array().map(|a|a.iter().map(|v|json!([v["kind"],v["atMs"]])).collect::<Vec<_>>()),"output":v["outputTokens"],"ms":v["elapsedMs"],"passes":v["passes"],"steps":steps,"retry":v["protocolRetry"]})
            );
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

fn local_state(dir: &std::path::Path) -> (AppSettings, AppState) {
    let settings = AppSettings {
        model: "unsloth/gemma-4-E4B-it-GGUF:Q4_K_M".into(),
        base_url: "http://127.0.0.1:9931/v1".into(),
        ..AppSettings::default()
    };
    let state = AppState {
        settings: Arc::new(RwLock::new(settings.clone())),
        client: reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(42))
            .build()
            .unwrap(),
        history_path: dir.join("history"),
        settings_path: dir.join("settings"),
        personas_dir: dir.join("personas"),
        server_log_path: dir.join("server.log"),
        server_child: Mutex::new(None),
        #[cfg(windows)]
        child_job: crate::ChildProcessJob::new().unwrap(),
    };
    (settings, state)
}

// Opt-in integration probe. Uses the local, silent fixture from
// scripts/media-input/temporal.py, the production websocket handler, OCR,
// observer, SQLite and tool planner. Only the external page is simulated.
#[tokio::test]
#[ignore = "requires ffmpeg, the silent temporal fixture and local Gemma on port 9931"]
async fn journal_and_audience_probe() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use futures_util::{SinkExt, StreamExt};
    use tokio::net::TcpListener;
    use tokio_tungstenite::{connect_async, tungstenite::Message};
    let fixture =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/airi-temporal-silent.mp4");
    let dir = std::env::temp_dir().join(format!("airi-local-watch-{}", uuid::Uuid::new_v4()));
    let (settings, state) = local_state(&dir);
    {
        let mut images = Vec::new();
        for t in [15, 16, 19, 21] {
            let jpg = std::process::Command::new("ffmpeg")
                .args(["-hide_banner", "-ss", &t.to_string(), "-i"])
                .arg(&fixture)
                .args([
                    "-frames:v",
                    "1",
                    "-q:v",
                    "3",
                    "-c:v",
                    "mjpeg",
                    "-f",
                    "image2pipe",
                    "pipe:1",
                ])
                .output()
                .unwrap();
            assert!(jpg.status.success());
            images.push((t, STANDARD.encode(jpg.stdout)));
        }
        let journal = crate::journal::Journal::open(&dir).unwrap();
        let db = MemoryStore::new(dir.join("memory"));
        let session = "chat-journal-probe";
        db.activate(session).unwrap();
        let runtime = Runtime::default();
        let lanes = Lanes::default();
        let ws = WsIngestState::default();
        let bridge = ws.clone();
        let visual = Arc::new(VisualSensingState::default());
        let video = visual.clone();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            crate::ws_ingest::handle_ws_connection(
                stream,
                bridge,
                &video,
                &AppAudio::default(),
                &crate::asr_router::AsrRouterState::default(),
                None,
                None,
            )
            .await
            .unwrap();
        });
        let (mut client, _) = connect_async(format!("ws://{addr}/ingest")).await.unwrap();
        let msg = |v: Value| Message::Text(v.to_string());
        client.send(msg(json!({"type":"hello","protocolVersion":3,"token":ws.token(),"shareId":"fixture-tab","adaptiveVod":true}))).await.unwrap();
        assert!(client
            .next()
            .await
            .unwrap()
            .unwrap()
            .to_string()
            .contains("hello_ack"));
        let media = json!({"type":"media_state","site":"youtube","url":"https://www.youtube.com/watch?v=sample",
            "title":"Sample","isLive":false,"videoId":"sample","frameEpoch":1,"positionMs":21000,
            "durationMs":60000,"adaptiveVod":true});
        let start = current_unix_ms();
        client.send(msg(media)).await.unwrap();
        for (t, jpg) in images {
            client.send(msg(json!({"type":"video_frame","adaptiveSample":true,"provider":"video_frame",
                "videoId":"sample","frameEpoch":1,"wallMs":current_unix_ms(),"mediaPosMs":t*1000,
                "selection":"cut","sceneCut":true,"width":960,"height":540,"presentedMs":t*1000,"jpegBase64":jpg}))).await.unwrap();
        }
        client.send(msg(json!({"type":"ping"}))).await.unwrap();
        assert!(client
            .next()
            .await
            .unwrap()
            .unwrap()
            .to_string()
            .contains("pong"));
        let st = ws.status();
        assert_eq!(st.accepted_samples.len(), 4);
        let generation = visual.current_at_question(u64::MAX).unwrap().playback_gen;
        let scope = Scope {
            media_key: "video:sample".into(),
            session: session.into(),
            episode: "run-frames".into(),
            generation,
            started_ms: start,
            sample_ms: current_unix_ms(),
            position_ms: Some(21000),
            scene_ids: st.accepted_samples,
            scene_epoch: 1,
            scene_connection: st.connection_seq,
            ..Default::default()
        };
        let answer = observer::observe_batch(
            &state,
            &db,
            &runtime,
            &lanes,
            &visual,
            &ws,
            uuid::Uuid::new_v4().to_string(),
            scope.clone(),
            json!({"title":"Sample","domDelta":{"title":"Sample"},"captions":[]}),
            false,
        )
        .await
        .unwrap();
        println!("LOG {}", answer);
        assert!(answer["missingFrameIds"].as_array().unwrap().is_empty());
        let rows = db
            .read_view(&scope)
            .retrieve("observation", "", Some((19000, 19000)), 4);
        println!("RECALL {}", rows);
        assert_eq!(rows["found"], true);
        assert!(rows["evidence"][0]["text"]
            .as_str()
            .unwrap()
            .to_uppercase()
            .contains("REVIEW"));
        for t in [15000, 16000, 21000] {
            let repeated = db
                .read_view(&scope)
                .retrieve("observation", "", Some((t, t)), 2);
            assert_eq!(repeated["found"], true);
            assert!(!repeated["evidence"][0]["text"]
                .as_str()
                .unwrap()
                .to_uppercase()
                .contains("REVIEW"));
        }
        // A speech clause and its frame share a request, but never inherit each
        // other's citations, subject, or clock.
        let cue = format!("evt-{}", uuid::Uuid::new_v4());
        let stamp = current_unix_ms();
        let speech = "The group meets every Friday for lunch at the restaurant.";
        assert!(db.append_event(
            serde_json::from_value(json!({"eventId":cue,"sessionId":session,
            "source":"browser_dom","appOrUrl":scope.storage_key(),"observedAtMs":stamp,
            "mediaPositionMs":20500,"playbackGen":scope.generation,"eventType":"caption",
            "summary":speech,"evidence":["caption-20500"]}))
            .unwrap()
        ));
        let mut single = scope.clone();
        single.scene_ids = vec![scope.scene_ids[3]];
        single.sample_ms = stamp;
        let dual=observer::observe_batch(&state,&db,&runtime,&lanes,&visual,&ws,uuid::Uuid::new_v4().to_string(),
            single,json!({"title":"Sample","domDelta":{},"captions":[speech],"cuePositions":[20500],"cueTimes":[stamp],
            "cueIds":[cue],"sources":[["caption","00:20"]],"freshFrom":0}),false).await.unwrap();
        println!("SPLIT {} {}", dual["entries"], dual["stages"]);
        assert_eq!(dual["stages"][0]["channel"], "speech");
        assert_eq!(dual["stages"][1]["channel"], "visual");
        assert_eq!(dual["entries"][0]["channel"], "speech_summary");
        assert_eq!(dual["entries"][0]["evidence"], json!([cue]));
        assert_eq!(dual["entries"][0]["mediaPosMs"], 20500);
        assert!(dual["entries"][0]["summary"]
            .as_str()
            .unwrap()
            .to_lowercase()
            .contains("friday"));
        assert_eq!(dual["entries"][1]["channel"], "visual");
        let spoken = dual["entries"][0]["summary"]
            .as_str()
            .unwrap()
            .to_ascii_lowercase();
        for label in ["blue", "red square", "scoreboard"] {
            assert!(
                !spoken.contains(label),
                "visual-only evidence leaked into speech"
            );
        }
        assert_eq!(dual["entries"][1]["evidence"].as_array().unwrap().len(), 1);
        assert_eq!(
            db.read_view(&scope)
                .retrieve("observation", "", Some((20500, 20500)), 2)["evidence"][0]["kind"],
            "speech_summary"
        );
        let live_start = current_unix_ms();
        client.send(msg(json!({"type":"media_state","site":"youtube","url":"https://www.youtube.com/watch?v=match",
            "title":"Match","isLive":true,"videoId":"match","frameEpoch":2,"chatReady":true}))).await.unwrap();
        client
            .send(msg(
                json!({"type":"live_chat","videoId":"match","frameEpoch":2,"lines":[
            {"text":"보라색 응원봉 너무 예쁘다","wallMs":current_unix_ms()},
            {"text":"관중석 보라색 응원봉 최고","wallMs":current_unix_ms()}]}),
            ))
            .await
            .unwrap();
        client.send(msg(json!({"type":"ping"}))).await.unwrap();
        while !client
            .next()
            .await
            .unwrap()
            .unwrap()
            .to_string()
            .contains("pong")
        {}
        let mut live = Scope {
            media_key: "video:match".into(),
            session: session.into(),
            episode: "run-match".into(),
            generation: 1,
            started_ms: live_start,
            live: true,
            position_ms: Some(1000),
            scene_epoch: 2,
            scene_connection: st.connection_seq,
            ..Default::default()
        };
        live.audience = ws.audience_enabled(&live);
        assert!(live.audience);
        let sources = providers::Sources {
            state: &state,
            scope: &live,
            cutoff: current_unix_ms(),
            ws: &ws,
            visual: &visual,
            audio: &AppAudio::default(),
            audio_token: None,
            journal: &journal,
            desktop: &DesktopObserverState::default(),
            memory: db.read_view(&live),
        };
        let mut job = runtime.dialogue(&live, true, false, false).unwrap();
        let v = grounding::handle(
            &sources,
            &mut job,
            &settings,
            "chat-probe",
            Instant::now(),
            "지금 방송을 보고 있는 시청자들은 뭘 좋아하고 있어? 채팅 반응을 봐줘.",
            &[],
            "한국어로 답한다.",
            0,
        )
        .await
        .unwrap()
        .unwrap();
        println!("RESPONSE {}", v);
        assert_eq!(v["toolSteps"][0]["tool"], "read_live_chat");
        assert_eq!(v["toolSteps"][0]["found"], true);
        assert!(!db
            .export_records(session)
            .unwrap()
            .iter()
            .any(|row| row.to_string().contains("응원봉")));
        assert!(!v["toolSteps"].to_string().contains("응원봉"));
        assert!(v["reply"].as_str().unwrap().contains("응원봉"));
        client.close(None).await.unwrap();
        server.await.unwrap();
    }
    std::fs::remove_dir_all(dir).unwrap();
}

// Opt-in speech-only counterfactual. Uses complete historical cue payloads,
// no screen reconstruction. Preserve real IDs, positions and capture order.
#[tokio::test]
#[ignore = "requires an explicit local cue archive and local model"]
async fn replay_speech_journal() {
    let path = std::env::var_os("AIRI_SPEECH_FIXTURE").expect("local cue file");
    let events: Vec<crate::memory_store::StoredEventRecord> =
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    let dir = std::env::temp_dir().join(format!("airi-speech-probe-{}", uuid::Uuid::new_v4()));
    let (_, state) = local_state(&dir);
    {
        let db = MemoryStore::new(dir.join("memory"));
        let session = &events[0].session_id;
        db.activate(session).unwrap();
        let (key, run) = events[0].app_or_url.split_once('#').unwrap();
        let mut scope = Scope {
            episode: run.to_owned(),
            media_key: key.to_owned(),
            session: session.clone(),
            generation: events[0].playback_gen.unwrap(),
            ..Default::default()
        };
        let rt = Runtime::default();
        let lanes = Lanes::default();
        let visual = VisualSensingState::default();
        let ws = WsIngestState::default();
        let mut i = 0;
        while i < events.len() {
            let bucket = events[i].media_position_ms.unwrap() / 5000;
            let start = i;
            while i < events.len()
                && i - start < 5
                && events[i].media_position_ms.unwrap() / 5000 == bucket
            {
                let event = &events[i];
                assert!(matches!(event.event_type.as_str(), "asr" | "caption"));
                assert_eq!(event.app_or_url, scope.storage_key());
                assert!(db.append_event(event.clone()));
                i += 1;
            }
            let first = if start > 0
                && events[start]
                    .media_position_ms
                    .unwrap()
                    .saturating_sub(events[start - 1].media_position_ms.unwrap())
                    < 4500
            {
                start - 1
            } else {
                start
            };
            let rows = &events[first..i];
            scope.position_ms = rows.last().unwrap().media_position_ms;
            scope.sample_ms = rows.last().unwrap().observed_at_ms;
            scope.speech_only = true;
            let page = json!({"title":"Lecture","domDelta":{},"pendingSpeech":true,"freshFrom":start-first,
                "cuePositions":rows.iter().map(|e|e.media_position_ms).collect::<Vec<_>>(),
                "cueTimes":rows.iter().map(|e|e.observed_at_ms).collect::<Vec<_>>(),
                "cueIds":rows.iter().map(|e|&e.event_id).collect::<Vec<_>>(),
                "captions":rows.iter().map(|e|&e.summary).collect::<Vec<_>>(),
                "sources":rows.iter().map(|e|{let t=e.media_position_ms.unwrap()/1000;json!([e.event_type,format!("{:02}:{:02}",t/60,t%60)])}).collect::<Vec<_>>()});
            let v = observer::observe_batch(
                &state,
                &db,
                &rt,
                &lanes,
                &visual,
                &ws,
                uuid::Uuid::new_v4().to_string(),
                scope.clone(),
                page,
                false,
            )
            .await
            .unwrap();
            let recorded = v["speechRecorded"] == true;
            if recorded {
                let ev = &v["entries"][0];
                assert_eq!(ev["channel"], "speech_summary");
                assert_eq!(ev["mediaPosMs"], json!(scope.position_ms));
                assert!(ev["frameIds"].as_array().unwrap().is_empty());
                assert!(ev["evidence"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|r| rows.iter().any(|e| *r == e.event_id)));
            }
            println!(
                "SPEECH {}",
                json!({"ms":scope.position_ms,"count":i-start,"input":v["inputTokens"],"cached":v["stages"][0]["cached"],"output":v["outputTokens"],"extract":v["entries"][0]["extract"],"recorded":recorded,"summary":v["summary"],"elapsed":v["elapsedMs"]})
            );
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}
