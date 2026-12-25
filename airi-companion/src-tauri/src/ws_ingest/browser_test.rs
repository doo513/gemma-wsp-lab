//! Optional loopback integration. Never touches production AIRI data, the
//! production WS port, user tabs, or a user's installed extension.
use super::*;
use tokio::{
    io::AsyncWriteExt,
    process::Command,
    time::{sleep, timeout},
};

#[tokio::test]
#[ignore = "requires FFmpeg, playwright for Python and Chrome for Testing"]
async fn browser_media_bridge() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bridge = WsIngestState::default();
    let mut child = Command::new("python")
        .arg("../scripts/media-input/bridge.py")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env(
            "AIRI_TEST_SOCKET",
            listener.local_addr().unwrap().to_string(),
        )
        .env("AIRI_TEST_BRIDGE", bridge.token())
        .stdin(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let (stream, _) = timeout(Duration::from_secs(45), async {
        tokio::select! {
            accepted=listener.accept()=>accepted.unwrap(),
            ended=child.wait()=>panic!("browser quit before connecting: {ended:?}"),
        }
    })
    .await
    .unwrap();
    let b = bridge.clone();
    let server = tokio::spawn(async move {
        handle_ws_connection(
            stream,
            b,
            &VisualSensingState::default(),
            &AppAudio::default(),
            &AsrRouterState::default(),
            None,
            None,
        )
        .await
    });
    let wait = |live| {
        let b = bridge.clone();
        async move {
            timeout(Duration::from_secs(16), async {
                loop {
                    let st = b.status();
                    if st.watchable
                        && st.is_live == live
                        && if live {
                            st.frames_received >= 3
                        } else {
                            st.caption_lines > 0
                        }
                    {
                        return st;
                    }
                    sleep(Duration::from_millis(80)).await
                }
            })
            .await
            .unwrap_or_else(|_| panic!("missing input live={live}, status {:?}", b.status()))
        }
    };
    let vod = wait(false).await;
    assert_eq!(vod.site, "web");
    assert!(vod.video_id.starts_with("web-"));
    assert!(!vod.url.contains('?'));
    sleep(Duration::from_secs(2)).await;
    assert_eq!(bridge.status().frames_received, 0);
    let frame = bridge
        .request_frame(&format!("video:{}", vod.video_id))
        .await
        .unwrap_or_else(|| panic!("missing requested still {:?}", bridge.status()));
    assert!(frame.data_url.as_deref().unwrap().len() > 1000);
    assert_eq!(bridge.status().binary_frames, 1);
    let v = bridge.status();
    println!(
        "AIRI_VOD {}",
        json!({"frames":v.frames_received,"captionLines":v.caption_lines,"frame":v.last_frame_input})
    );
    input.write_all(b"live\n").await.unwrap();
    let live = wait(true).await;
    assert_ne!(live.video_id, vod.video_id);
    assert_eq!(live.binary_frames, live.frames_received);
    assert!(live.position_ms > 0);
    println!(
        "AIRI_LIVE {}",
        json!({"frames":live.frames_received-1,"frame":live.last_frame_input})
    );
    if std::env::var_os("AIRI_BRIDGE_SOAK").is_some() {
        // Distinguish player failures from a broken socket or stalled frame
        // callback. Observe six heartbeat periods, beyond the reported fault.
        let started = std::time::Instant::now();
        let mut prior = live.frames_received;
        let mut min_frames = u64::MAX;
        for _ in 0..18 {
            sleep(Duration::from_secs(5)).await;
            let st = bridge.status();
            assert!(st.connected && st.watchable && st.is_live);
            assert_eq!(st.connection_seq, live.connection_seq);
            assert_eq!(st.video_id, live.video_id);
            assert!(st.frames_received > prior, "live bridge stalled at {prior}");
            min_frames = min_frames.min(st.frames_received - prior);
            prior = st.frames_received;
        }
        let elapsed = bridge.status().position_ms.saturating_sub(live.position_ms);
        assert!(elapsed >= 84_000);
        println!(
            "AIRI_SOAK {}",
            json!({"wallMs":started.elapsed().as_millis(),
            "elapsedMs":elapsed,"frames":prior-live.frames_received,"minPer5s":min_frames})
        );
    }
    input.write_all(b"done\n").await.unwrap();
    assert!(timeout(Duration::from_secs(12), child.wait())
        .await
        .unwrap()
        .unwrap()
        .success());
    timeout(Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
#[tokio::test]
#[ignore = "requires Playwright and Chrome for Testing"]
async fn browser_media_bridge_audience() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bridge = WsIngestState::default();
    let mut child = Command::new("python")
        .arg("../scripts/media-input/audience_probe.py")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env(
            "AIRI_TEST_SOCKET",
            listener.local_addr().unwrap().to_string(),
        )
        .env("AIRI_TEST_BRIDGE", bridge.token())
        .stdin(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let (stream, _) = timeout(Duration::from_secs(25), listener.accept())
        .await
        .unwrap()
        .unwrap();
    let b = bridge.clone();
    let server = tokio::spawn(async move {
        handle_ws_connection(
            stream,
            b,
            &VisualSensingState::default(),
            &AppAudio::default(),
            &AsrRouterState::default(),
            None,
            None,
        )
        .await
        .unwrap()
    });
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"done\n")
        .await
        .unwrap();
    let mut peak = 0;
    let mut observed = Vec::new();
    let exit = timeout(Duration::from_secs(20), async {
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            let st = bridge.status();
            if st.chat_lines > peak {
                peak = st.chat_lines;
                let s = crate::companion::Scope {
                    media_key: "video:airiFixture".into(),
                    live: true,
                    scene_epoch: st.frame_epoch,
                    scene_connection: st.connection_seq,
                    generation: 1,
                    position_ms: Some(20000),
                    audience: true,
                    ..Default::default()
                };
                observed = bridge.read_audience(&s, current_unix_ms(), "", None)["evidence"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                println!(
                    "AIRI_CHAT version={} count={} captionLines={}",
                    st.bridge_version, peak, st.caption_lines
                );
                assert_eq!(st.caption_lines, 0);
            }
            sleep(Duration::from_millis(80)).await;
        }
    })
    .await
    .unwrap();
    assert!(exit.success());
    timeout(Duration::from_secs(4), server)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        observed
            .iter()
            .map(|v| v["text"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["nice play", "good catch"]
    );
}
