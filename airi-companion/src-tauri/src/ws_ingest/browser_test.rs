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
