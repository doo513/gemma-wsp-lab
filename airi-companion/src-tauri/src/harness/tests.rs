use super::*;
use crate::{AppSettings, ChildProcessJob};
use std::sync::{Arc, RwLock};
use tauri::{Listener, Manager};

#[test]
fn stale_proposals_and_outside_paths_are_rejected() {
    let root = std::env::temp_dir().join(format!("companion-edit-test-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    assert!(project::checked(&root, "../settings.json").is_err());
    assert!(project::checked(&root, ".env").is_err());
    let file = root.join("hello.rs");
    std::fs::write(&file, "initial").unwrap();
    let e = project::Edit::propose(&root, "hello.rs", "initial", "changed").unwrap();
    std::fs::write(&file, "concurrent").unwrap();
    assert!(e.apply(&root, "a").is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "concurrent");
    let e = project::Edit::propose(&root, "hello.rs", "concurrent", "changed").unwrap();
    e.apply(&root, "b").unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "changed");
    std::fs::remove_file(file).unwrap();
    std::fs::remove_dir(root).unwrap();
}
#[test]
fn observation_and_disabled_capabilities_expose_no_tools() {
    assert!(tools(
        &Policy::default(),
        &Grants {
            web: true,
            project: true,
            ..Default::default()
        }
    )
    .is_empty());
    assert!(tools(
        &Policy {
            web: true,
            edge: true,
            ..Default::default()
        },
        &Grants::default()
    )
    .is_empty());
}

#[test]
fn screen_observation_turns_skip_tool_classification_unless_tool_keywords_appear() {
    let screen_messages = vec![ChatMessage {
        role: "user".into(),
        content: json!([
            {"type": "text", "text": "지금 화면에서 뭐가 보여?"},
            {"type": "image_url", "image_url": {"url": "data:image/jpeg;base64,AA=="}}
        ]),
    }];
    assert!(has_screen_images(&screen_messages));
    assert!(!may_need_tools_with_screen(
        "지금 화면에서 주인공이 뭐라고 했어?"
    ));
    assert!(may_need_tools_with_screen("이 에러 코드를 웹에서 검색해줘"));
    assert!(may_need_tools_with_screen("프로젝트 git status 확인해줘"));
}

#[test]
fn companion_control_intent_and_window_matching_work_conversationally() {
    let idle = CompanionRuntimeState::default();
    assert!(has_companion_control_intent(
        "지금 공유 중인 화면을 실시간으로 확인하고 특이사항이 있으면 말해줘.",
        &idle
    ));
    assert_eq!(
        infer_watch_mode("지금 공유 중인 화면을 실시간으로 확인하고 특이사항이 있으면 말해줘."),
        "watch"
    );
    assert!(has_companion_control_intent(
        "앞으로 20초 이내의 내용에 대해 실시간 브리핑 해줘",
        &idle
    ));
    assert_eq!(
        infer_watch_mode("앞으로 20초 이내의 내용에 대해 실시간 브리핑 해줘"),
        "briefing"
    );
    assert_eq!(
        extract_duration_seconds("앞으로 20초 이내의 내용에 대해 실시간 브리핑 해줘"),
        20
    );
    assert_eq!(infer_watch_mode("이제 감시 그만 봐도 돼"), "off");

    let awaiting = CompanionRuntimeState {
        awaiting_window_choice: true,
        ..Default::default()
    };
    assert!(has_companion_control_intent("크롬 창으로 해줘", &awaiting));

    let sources = vec![
        crate::app_audio::Source {
            window: 101,
            pid: 1001,
            title: "YouTube - Google Chrome".into(),
        },
        crate::app_audio::Source {
            window: 202,
            pid: 2002,
            title: "airi-companion - Visual Studio Code".into(),
        },
    ];
    assert_eq!(
        crate::app_audio::find_window_by_query("크롬 창 봐줘", &sources)
            .unwrap()
            .window,
        101
    );
    assert!(selected_window_for_request("크롬 화면 공유하지 마", &idle, &sources).is_none());
    assert!(selected_window_for_request("크롬 사용법 알려줘", &idle, &sources).is_none());
    let mut ambiguous = sources.clone();
    ambiguous.push(crate::app_audio::Source {
        window: 303,
        pid: 1001,
        title: "다른 창 - Google Chrome".into(),
    });
    assert!(selected_window_for_request("크롬 창 봐줘", &idle, &ambiguous).is_none());

    let selected_list = CompanionRuntimeState {
        pending_windows: sources.clone(),
        ..awaiting
    };
    let reordered = vec![sources[1].clone(), sources[0].clone()];
    assert_eq!(
        selected_window_for_request("2번", &selected_list, &reordered)
            .unwrap()
            .window,
        202
    );
    assert!(selected_window_for_request("2번", &selected_list, &sources[..1]).is_none());
}

#[tokio::test]
#[ignore = "requires local E4B and live public web"]
async fn live_harness() {
    let app = tauri::test::mock_app();
    let root = std::env::temp_dir().join(format!("companion-agent-check-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let marker = format!("CYPRESS-{}", std::process::id());
    std::fs::write(
        root.join("release.txt"),
        format!("Release marker: {marker}"),
    )
    .unwrap();
    std::fs::write(
        root.join("harness.json"),
        json!({"workspace":root,"web":true,"edge":false,"edits":true,"checks":{"verify-release":{"executable":std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32/hostname.exe"),"args":[]}}}).to_string(),
    )
    .unwrap();
    let settings = AppSettings {
        base_url: std::env::var("AIRI_TEST_API").unwrap(),
        ..Default::default()
    };
    app.manage(AppState {
        embedding_port: 9933,
        settings: Arc::new(RwLock::new(settings)),
        client: reqwest::Client::new(),
        settings_path: root.join("settings.json"),
        history_path: root.join("chat.json"),
        server_child: Mutex::new(None),
        server_log_path: root.join("s.log"),
        embedding_child: Mutex::new(None),
        embedding_log_path: root.join("e.log"),
        child_job: ChildProcessJob::new().unwrap(),
    });
    app.manage(Harness::default());
    app.manage(crate::initiative::Initiative::default());
    let trace = Arc::new(Mutex::new(Vec::<String>::new()));
    let logs = trace.clone();
    app.listen("agent-tool", move |e| {
        logs.lock().unwrap().push(e.payload().to_owned());
    });
    let ask = |text: &'static str| {
        agent_chat(
            app.handle().clone(),
            app.state(),
            app.state(),
            app.state(),
            "test".into(),
            text.into(),
            vec![ChatMessage {
                role: "user".into(),
                content: json!(text),
            }],
            None,
        )
    };
    let answer = ask("프로젝트의 release.txt 파일을 읽고 Release marker 값을 정확히 알려줘.")
        .await
        .unwrap();
    assert!(
        answer.contains(&marker),
        "answer={answer}; trace={:?}",
        trace.lock().unwrap()
    );
    assert!(trace
        .lock()
        .unwrap()
        .iter()
        .any(|s| s.contains("read_file") && s.contains("completed")));
    let staged =
        ask("이 프로젝트에 demo.txt 파일을 새로 만드는 변경안을 만들어줘. 내용은 smoke test.")
            .await
            .unwrap();
    assert!(!root.join("demo.txt").exists());
    let (_, approval) = staged.rsplit_once("/apply ").expect(&staged);
    let applied = agent_chat(
        app.handle().clone(),
        app.state(),
        app.state(),
        app.state(),
        "approve".into(),
        format!("/apply {}", approval.trim()),
        vec![],
        None,
    )
    .await
    .unwrap();
    assert!(root.join("demo.txt").is_file(), "{applied}");
    std::fs::remove_file(root.join("demo.txt")).unwrap();
    let check = ask("프로젝트에 등록된 verify-release 검사를 실행하고 실제 출력 한 줄을 알려줘.")
        .await
        .unwrap();
    assert!(
        trace
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.contains("run_project_check") && s.contains("completed")),
        "{check}"
    );
    let http = ask("curl로 https://example.com 에 HEAD 요청해서 실제 응답 상태 코드를 알려줘.")
        .await
        .unwrap();
    assert!(
        trace
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.contains("terminal_curl") && s.contains("completed")),
        "{http}"
    );
    assert!(http.contains("200"), "{http}");
    let evidence = json!([{"type":"text","text":json!({"dialogue":[{"source":"transcript","text":"이제 질의응답 시간을 시작합니다."}],"conversation":[{"role":"user","text":"질의응답 시작하면 알려줘."}]}).to_string()}]);
    let msg = crate::initiative::consider_initiative(
        app.state(),
        app.state(),
        "cue".into(),
        evidence,
        Some(false),
    )
    .await
    .unwrap();
    assert!(
        msg.as_ref()
            .is_some_and(|o| o.message.contains("질의") || o.message.contains("질문")),
        "{msg:?}"
    );
    eprintln!("Live curl: {http}; initiative: {msg:?}");
    let found = web::search("whisper.cpp github").await.unwrap();
    assert!(!found["results"].as_array().unwrap().is_empty());
    let doc = web::read("https://example.com").await.unwrap();
    assert_eq!(doc["title"], "Example Domain");
    assert!(doc["text"]
        .as_str()
        .unwrap()
        .to_lowercase()
        .contains("documentation"));
    assert!(web::read("http://127.0.0.1").await.is_err());
    eprintln!("LIVE: project read returned {marker}; Bing search and HTTPS extraction succeeded");
    std::fs::remove_file(root.join("release.txt")).unwrap();
    std::fs::remove_file(root.join("harness.json")).unwrap();
    std::fs::remove_dir(root).unwrap();
}

#[tokio::test]
#[ignore = "requires WSL Ubuntu-24.04"]
async fn reviewed_terminal_proposal() {
    let app = tauri::test::mock_app();
    let root = std::env::temp_dir().join(format!("airi-terminal-review-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let policy = Policy {
        workspace: Some(root.clone()),
        ..Default::default()
    };
    std::fs::write(
        root.join("harness.json"),
        json!({"workspace":root}).to_string(),
    )
    .unwrap();
    app.manage(AppState {
        embedding_port: 9933,
        settings: Arc::new(RwLock::new(AppSettings::default())),
        client: reqwest::Client::new(),
        settings_path: root.join("settings.json"),
        history_path: root.join("history"),
        server_child: Mutex::new(None),
        server_log_path: root.join("s"),
        embedding_child: Mutex::new(None),
        embedding_log_path: root.join("e"),
        child_job: ChildProcessJob::new().unwrap(),
    });
    app.manage(Harness::default());
    app.manage(crate::initiative::Initiative::default());
    let proposal = execute(
        "prepare_terminal",
        &json!({"command":"printf reviewed > result.txt"}),
        &policy,
        &app.state::<Harness>(),
    )
    .await
    .unwrap();
    let preview = proposal["preview"].as_str().unwrap();
    assert!(!root.join("result.txt").exists());
    let approval = format!("/run {}", preview.rsplit_once("/run ").unwrap().1);
    let run = || {
        agent_chat(
            app.handle().clone(),
            app.state(),
            app.state(),
            app.state(),
            "review".into(),
            approval.clone(),
            vec![],
            None,
        )
    };
    assert!(run().await.unwrap().contains("종료 코드 0"));
    assert_eq!(
        std::fs::read_to_string(root.join("result.txt")).unwrap(),
        "reviewed"
    );
    assert!(run().await.is_err());
    for f in ["result.txt", "harness.json"] {
        std::fs::remove_file(root.join(f)).unwrap();
    }
    // DrvFS can retain the directory handle briefly after wsl.exe exits.
    for attempt in 0..20 {
        match std::fs::remove_dir(&root) {
            Ok(()) => break,
            Err(error) if error.raw_os_error() == Some(32) && attempt < 19 => {
                tokio::time::sleep(Duration::from_millis(250)).await
            }
            Err(error) => panic!("cleanup failed: {error}"),
        }
    }
}
