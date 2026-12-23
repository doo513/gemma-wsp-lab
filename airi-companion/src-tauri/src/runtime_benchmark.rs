//! Compiled only into the isolated, non-bundled benchmark application.
use crate::{
    ws_ingest::{WsIngestState, WS_INGEST_URL},
    AppState,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::{io::Write, sync::OnceLock};
use tauri::State;
use tokio_tungstenite::{connect_async, tungstenite::Message};

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
static CLIENT: OnceLock<tokio::sync::Mutex<Option<Socket>>> = OnceLock::new();

pub fn profile(app: &tauri::AppHandle) -> Result<String, std::io::Error> {
    let id = std::env::var("AIRI_BENCH_PROFILE").unwrap_or_default();
    if app.config().identifier != "com.local.airi-companion.runtimebench"
        || id.len() != 32
        || !id.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(std::io::Error::other(
            "Benchmark requires an isolated test profile",
        ));
    }
    Ok(id)
}

#[tauri::command]
pub async fn benchmark_step(
    app: tauri::AppHandle,
    state: State<'_, AppState>,
    bridge: State<'_, WsIngestState>,
    op: String,
    data: Value,
) -> Result<Value, String> {
    profile(&app).map_err(|e| e.to_string())?;
    match op.as_str() {
        "ready" => Ok(
            json!({"phase":std::env::var("AIRI_BENCH_PHASE").unwrap_or_default(),"running":bridge.status().running}),
        ),
        "connect" => {
            if !bridge.status().running {
                return Err("isolated input port unavailable".into());
            }
            let (mut socket, _) = connect_async(WS_INGEST_URL)
                .await
                .map_err(|e| e.to_string())?;
            socket
                .send(Message::Text(
                    json!({"type":"hello","client":"runtime-benchmark","token":bridge.token()})
                        .to_string(),
                ))
                .await
                .map_err(|e| e.to_string())?;
            let ack = socket
                .next()
                .await
                .ok_or("No WS ack")?
                .map_err(|e| e.to_string())?;
            if !ack.to_string().contains("hello_ack") {
                return Err("WS connection rejected".into());
            }
            *CLIENT.get_or_init(Default::default).lock().await = Some(socket);
            Ok(json!(true))
        }
        "send" => {
            let mut lock = CLIENT.get_or_init(Default::default).lock().await;
            let sock = lock.as_mut().ok_or("No input bridge")?;
            sock.send(Message::Text(data.to_string()))
                .await
                .map_err(|e| e.to_string())?;
            Ok(Value::Null)
        }
        "control" => {
            let mut lock = CLIENT.get_or_init(Default::default).lock().await;
            let sock = lock.as_mut().ok_or("No input bridge")?;
            if let Ok(Some(Ok(Message::Text(line)))) = tokio::time::timeout(std::time::Duration::from_millis(20),sock.next()).await {
                return serde_json::from_str(&line).map_err(|e|e.to_string())
            }
            Ok(Value::Null)
        }
        // VOD samples are platform information unless the app requested one image.
        // No player automation, scraping or URL fetch from the test executable.
        "sample" => {
            let index = data.as_u64().ok_or("missing sample number")?;
            let path = state
                .settings_path
                .with_file_name(format!("player-{index}.json"));
            let file = match std::fs::read(&path) {
                Ok(bytes) => bytes,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Value::Null),
                Err(e) => return Err(e.to_string()),
            };
            let Ok(frame) = serde_json::from_slice::<Value>(&file) else {
                return Ok(Value::Null);
            };
            std::fs::remove_file(&path).map_err(|e| e.to_string())?;
            Ok(frame)
        }
        "log" => {
            static OUTPUT: std::sync::Mutex<()> = std::sync::Mutex::new(());
            let _serial = OUTPUT.lock().map_err(|e|e.to_string())?;
            let path = state.settings_path.with_file_name("results.jsonl");
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .map_err(|e| e.to_string())?;
            file.write_all(format!("{data}\n").as_bytes()).map_err(|e| e.to_string())?;
            Ok(Value::Null)
        }
        "exit" => {
            let _ = crate::stop_local_server(state);
            app.exit(0);
            Ok(Value::Null)
        }
        _ => Err("unknown test operation".into()),
    }
}
