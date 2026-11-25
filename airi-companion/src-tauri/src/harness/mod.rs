pub(super) mod process;
mod project;
mod web;

use super::{
    initiative::{Initiative, ModelTask},
    normalize_base_url, send_chat_response, AppState, ChatMessage,
};
use futures_util::future::Abortable;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, State};

#[derive(Clone, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Policy {
    workspace: Option<PathBuf>,
    web: bool,
    edge: bool,
    #[serde(rename = "delegate")]
    _legacy_delegate: bool,
    edits: bool,
    checks: std::collections::BTreeMap<String, Check>,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Check {
    executable: PathBuf,
    args: Vec<String>,
}
impl Policy {
    fn load(dir: &Path) -> Result<Self, String> {
        let path = dir.join("harness.json");
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| format!("harness.json: {e}")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self {
                web: true,
                edge: true,
                ..Self::default()
            }),
            Err(e) => Err(e.to_string()),
        }
    }
    fn root(&self) -> Result<PathBuf, String> {
        self.workspace
            .as_ref()
            .filter(|p| p.is_absolute() && p.is_dir())
            .ok_or("프로젝트 경로가 설정되지 않았습니다.")?
            .canonicalize()
            .map_err(|e| e.to_string())
    }
}
#[derive(Default)]
pub struct Harness {
    commands: Mutex<HashMap<String, (Instant, PathBuf, String)>>,
    edits: Mutex<HashMap<String, (Instant, PathBuf, project::Edit)>>,
    seq: AtomicU64,
}
impl Harness {
    fn id(&self, prefix: &str) -> String {
        format!(
            "{prefix}-{:x}-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis(),
            self.seq.fetch_add(1, Ordering::Relaxed) + 1
        )
    }
}

#[derive(Clone, Debug, Default, Deserialize, serde::Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct CompanionRuntimeState {
    pub personal_only: bool,
    pub(super) question_evidence: Option<crate::QuestionEvidence>,
    pub screen_sharing: bool,
    pub source_name: String,
    pub audio_sharing: bool,
    pub watch_mode: String,
    pub watch_goal: String,
    pub awaiting_window_choice: bool,
    pub pending_watch_mode: String,
    pub pending_watch_goal: String,
    pub pending_duration_sec: u64,
    pub pending_windows: Vec<crate::app_audio::Source>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Grants {
    companion: bool,
    terminal: bool,
    curl: bool,
    project: bool,
    web: bool,
    edge: bool,
    edit: bool,
}
fn tool(name: &str, desc: &str, fields: &[(&str, &str)]) -> Value {
    let properties = fields
        .iter()
        .map(|(key, d)| ((*key).into(), json!({"type":"string","description":d})))
        .collect::<serde_json::Map<_, _>>();
    json!({"type":"function","function":{"name":name,"description":desc,"parameters":{"type":"object","properties":properties,"required":fields.iter().map(|x|x.0).collect::<Vec<_>>(),"additionalProperties":false}}})
}
fn tools(p: &Policy, g: &Grants) -> Vec<Value> {
    let mut v = vec![];
    if p.web && g.curl {
        return vec![tool("terminal_curl","Use Windows curl to request the exact public HTTPS URL typed by the user. GET or HEAD only; do not invent a target or substitute for another HTTP method.", &[("url","URL explicitly supplied in the typed request"),("method","GET or HEAD")])];
    }
    if g.companion {
        v.push(tool(
            "list_open_windows",
            "List currently open Windows application windows so the user can choose which window to share and monitor.",
            &[],
        ));
        v.push(tool(
            "start_window_share",
            "Start sharing and observing a specific open window matched by title, app name, or list number, and optionally enable real-time watch or timed live briefing.",
            &[
                ("window_query", "Window title, app name (e.g. Chrome, VS Code, 메모장), or 1-based number from list_open_windows"),
                ("watch_mode", "watch (continuous monitoring for changes/anomalies), briefing (continuous live commentary for duration_sec), or off"),
                ("watch_goal", "What to watch or brief about in Korean"),
                ("duration_sec", "Duration in seconds for timed live briefing (e.g. 20), or 0 for continuous watch"),
            ],
        ));
        v.push(tool(
            "set_companion_watch",
            "Configure real-time screen monitoring or timed live briefing on the shared screen (or inspect open windows if screen sharing is off).",
            &[
                ("mode", "watch (continuous monitoring for changes/anomalies), briefing (continuous live briefing for duration_sec), or off (stop watching)"),
                ("goal", "User's monitoring or briefing goal in Korean"),
                ("duration_sec", "Duration in seconds for timed live briefing (e.g. 20), or 0 for continuous watch"),
            ],
        ));
    }
    if p.workspace.is_some() && g.terminal {
        v.push(tool("prepare_terminal", "Propose a WSL bash command for explicit user review. Prefer an available registered tool for the task.", &[("command","one noninteractive shell command to run in the workspace")]));
    }
    if p.workspace.is_some() && (g.project || g.edit || g.terminal) {
        v.push(tool(
            "search_files",
            "Find a literal string or filename in project source.",
            &[("query", "literal search")],
        ));
        v.push(tool(
            "read_file",
            "Read project source lines (line numbers start at 1).",
            &[
                ("path", "project-relative path"),
                ("line", "first line, e.g. 1"),
            ],
        ));
        v.push(tool("git_status", "Get real Git working tree status.", &[]));
        v.push(tool(
            "git_diff_stat",
            "Get a summary of unstaged changes.",
            &[],
        ));
        if !p.checks.is_empty() {
            let choices = p.checks.keys().cloned().collect::<Vec<_>>().join(", ");
            v.push(tool(
                "run_project_check",
                "Run a preconfigured project test or build by ID.",
                &[("id", &choices)],
            ));
        }
        v.push(tool(
            "git_diff",
            "Show unstaged diff for one project source file.",
            &[("path", "project-relative source path")],
        ));
        if p.edits && g.edit {
            v.push(tool(
                "propose_edit",
                "Stage a reviewable change. User must apply it.",
                &[
                    ("path", "project-relative file"),
                    ("old", "unique exact original text, empty for new file"),
                    ("new", "replacement text"),
                ],
            ))
        }
    }
    if p.web && g.web {
        v.push(tool(
            "web_search",
            "Search Bing for sources.",
            &[("query", "public search terms")],
        ));
        v.push(tool(
            "read_page",
            "Read static text of a public HTTPS document.",
            &[("url", "public https URL")],
        ));
    }
    if p.edge && g.edge {
        v.push(tool(
            "open_edge_search",
            "Show Bing search results to the user in Edge.",
            &[("query", "public search terms")],
        ))
    }
    v
}
fn arg<'a>(v: &'a Value, k: &str, limit: usize) -> Result<&'a str, String> {
    v[k].as_str()
        .filter(|s| {
            s.len() <= limit
                && !s.contains('\0')
                && (k == "old" || k == "new" || !s.trim().is_empty())
        })
        .ok_or_else(|| format!("Invalid argument: {k}"))
}
async fn execute(name: &str, args: &Value, p: &Policy, h: &Harness) -> Result<Value, String> {
    match name {
        "prepare_terminal" => {
            let command = arg(args, "command", 2000)?;
            if command.chars().any(|c| {
                c.is_control()
                    || ('\u{202a}'..='\u{202e}').contains(&c)
                    || ('\u{2066}'..='\u{2069}').contains(&c)
            }) {
                return Err("한 줄의 가시적인 명령만 제안할 수 있습니다.".into());
            }
            let root = p.root()?;
            let id = h.id("cmd");
            let preview = format!(
                "WSL Ubuntu-24.04 · {}\n\n{}\n\n이 명령을 실행하려면 /run {}",
                root.display(),
                command,
                id
            );
            let mut proposals = h.commands.lock().unwrap();
            proposals.retain(|_, (t, _, _)| t.elapsed() < Duration::from_secs(300));
            if proposals.len() >= 8 {
                return Err("미실행 명령이 너무 많습니다.".into());
            }
            proposals.insert(id, (Instant::now(), root, command.to_owned()));
            Ok(json!({"preview":preview}))
        }
        "terminal_curl" => {
            web::terminal_curl(arg(args, "url", 2048)?, arg(args, "method", 4)?).await
        }
        "web_search" => web::search(arg(args, "query", 400)?).await,
        "read_page" => web::read(arg(args, "url", 2048)?).await,
        "open_edge_search" => {
            let u = web::search_url(arg(args, "query", 400)?);
            let edge = ["ProgramFiles(x86)", "ProgramFiles"]
                .into_iter()
                .filter_map(std::env::var_os)
                .map(|s| PathBuf::from(s).join("Microsoft/Edge/Application/msedge.exe"))
                .find(|p| p.is_file())
                .ok_or("Edge executable not found")?;
            std::process::Command::new(edge)
                .arg(u.as_str())
                .spawn()
                .map_err(|e| e.to_string())?;
            Ok(json!({"opened":u.as_str()}))
        }
        "run_project_check" => {
            let id = arg(args, "id", 80)?;
            let spec = p.checks.get(id).ok_or("Unknown check ID")?;
            if !spec.executable.is_absolute() || !spec.executable.is_file() {
                return Err("Configured check executable is missing".into());
            }
            let mut c = tokio::process::Command::new(&spec.executable);
            c.current_dir(p.root()?).args(&spec.args);
            Ok(json!({"check":id,"exit":0,"output":process::run(c,None,90).await?}))
        }
        "git_diff" => {
            let rel = arg(args, "path", 512)?;
            let root = p.root()?;
            project::checked(&root, rel)?;
            Ok(json!({"path":rel,"output":process::git(&root,true,Some(rel)).await?}))
        }
        "git_status" | "git_diff_stat" => Ok(
            json!({"exit":0,"output":process::git(&p.root()?,name=="git_diff_stat",None).await?}),
        ),
        "read_file" => project::read(
            &p.root()?,
            arg(args, "path", 512)?,
            arg(args, "line", 10)?.parse().map_err(|_| "Invalid line")?,
        ),
        "search_files" => {
            let root = p.root()?;
            let q = arg(args, "query", 256)?.to_owned();
            tokio::task::spawn_blocking(move || project::search(&root, &q))
                .await
                .map_err(|e| e.to_string())?
        }
        "propose_edit" => {
            let root = p.root()?;
            let e = project::Edit::propose(
                &root,
                arg(args, "path", 512)?,
                arg(args, "old", 2400)?,
                arg(args, "new", 4000)?,
            )?;
            let id = h.id("edit");
            let preview = format!(
                "{}\n--- 기존\n{}\n+++ 변경\n{}\n\n적용하려면 /apply {}",
                e.path, e.old, e.new, id
            );
            let mut edits = h.edits.lock().unwrap();
            edits.retain(|_, (t, _, _)| t.elapsed() < Duration::from_secs(900));
            if edits.len() >= 12 {
                return Err("미적용 변경안이 너무 많습니다.".into());
            }
            edits.insert(id.clone(), (Instant::now(), root, e));
            Ok(json!({"proposal":id,"preview":preview}))
        }
        _ => Err("Unknown tool".into()),
    }
}

pub(crate) async fn completion_choice(state: &AppState, body: &Value) -> Result<Value, String> {
    let base = state.settings.read().unwrap().base_url.clone();
    let r = state
        .client
        .post(format!("{}/chat/completions", normalize_base_url(&base)))
        .json(body)
        .timeout(Duration::from_secs(90))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let sent_audio = body["messages"].as_array().is_some_and(|messages| {
        messages
            .iter()
            .any(|m| super::initiative::evidence_has_part(&m["content"], "input_audio"))
    });
    let r = super::initiative::read_media_response(r, sent_audio).await?;
    r.pointer("/choices/0")
        .cloned()
        .ok_or("Missing model response".into())
}

async fn completion(state: &AppState, body: &Value) -> Result<Value, String> {
    let choice = completion_choice(state, body).await?;
    choice
        .get("message")
        .cloned()
        .ok_or("Missing model message".into())
}

fn has_screen_images(messages: &[ChatMessage]) -> bool {
    messages
        .last()
        .and_then(|m| m.content.as_array())
        .is_some_and(|parts| {
            parts
                .iter()
                .any(|part| part.get("type").and_then(Value::as_str) == Some("image_url"))
        })
}

pub(crate) fn extract_duration_seconds(typed: &str) -> u64 {
    let lower = typed.to_lowercase();
    let chars: Vec<char> = lower.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i].is_ascii_digit() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            let num: u64 = chars[start..i]
                .iter()
                .collect::<String>()
                .parse()
                .unwrap_or(0);
            let rest: String = chars[i..].iter().take(4).collect();
            let rest_trimmed = rest.trim_start();
            if rest_trimmed.starts_with('초') || rest_trimmed.starts_with("sec") {
                return num.clamp(5, 600);
            }
            if rest_trimmed.starts_with('분') || rest_trimmed.starts_with("min") {
                return (num * 60).clamp(10, 600);
            }
        } else {
            i += 1;
        }
    }
    0
}

pub(crate) fn infer_watch_mode(typed: &str) -> &'static str {
    let lower = typed.to_lowercase();
    if [
        "감시 그만",
        "브리핑 그만",
        "중계 그만",
        "그만 봐",
        "감시 중지",
        "브리핑 중지",
        "감시 꺼",
        "브리핑 꺼",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
    {
        return "off";
    }
    if lower.contains("브리핑")
        || lower.contains("중계")
        || (extract_duration_seconds(typed) > 0
            && (lower.contains("동안") || lower.contains("이내") || lower.contains("앞으로")))
    {
        return "briefing";
    }
    "watch"
}

pub(crate) fn has_companion_control_intent(typed: &str, cs: &CompanionRuntimeState) -> bool {
    if cs.awaiting_window_choice {
        return true;
    }
    let lower = typed.to_lowercase();
    if [
        "실시간",
        "감시",
        "브리핑",
        "중계",
        "특이사항",
        "지켜봐",
        "계속 봐",
        "화면 공유",
        "창 공유",
        "창을 공유",
        "어떤 창",
        "열린 창",
        "창 목록",
        "창 봐줘",
        "창을 봐줘",
        "화면 봐줘",
        "소리 공유",
        "음성 인식",
        "음성도",
        "소리도",
        "오디오도",
        "대사도",
        "들어줘",
        "듣고",
        "그만 봐",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
    {
        return true;
    }
    (lower.contains("앞으로") || lower.contains("동안") || lower.contains("이내"))
        && extract_duration_seconds(typed) > 0
        && (lower.contains("알려")
            || lower.contains("말해")
            || lower.contains("설명")
            || lower.contains("봐"))
}

fn may_need_tools_with_screen(typed: &str) -> bool {
    let lower = typed.to_lowercase();
    [
        "검색",
        "찾아",
        "search",
        "bing",
        "edge",
        "브라우저",
        "https://",
        "http://",
        "curl",
        "파일",
        "코드",
        "프로젝트",
        "소스",
        "git",
        "diff",
        "status",
        "커밋",
        "수정",
        "고쳐",
        "만들어",
        "작성",
        "터미널",
        "명령",
        "실행",
        "빌드",
        "테스트",
        "검사",
        "check",
        "wsl",
        "bash",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

fn selected_window_for_request(
    typed: &str,
    pending: &CompanionRuntimeState,
    available: &[crate::app_audio::Source],
) -> Option<crate::app_audio::Source> {
    use crate::app_audio::{find_window_by_query, window_list_index};
    if let Some(index) = window_list_index(typed) {
        if !pending.awaiting_window_choice {
            return None;
        }
        let selected = pending.pending_windows.get(index)?;
        return available
            .iter()
            .find(|window| window.window == selected.window && window.pid == selected.pid)
            .cloned();
    }

    // A model-generated query is never authority to choose a capture window.
    let text = typed.to_lowercase();
    if [
        "공유하지 마",
        "공유하지 말",
        "공유하지 않",
        "보지 마",
        "보지 말",
        "켜지 마",
        "켜지 말",
        "감시 그만",
        "감시하지 마",
        "공유 중지",
        "공유 종료",
        "don't",
        "do not",
    ]
    .iter()
    .any(|word| text.contains(word))
    {
        return None;
    }
    if !pending.awaiting_window_choice
        && ![
            "공유해",
            "공유 해",
            "봐줘",
            "봐 줘",
            "지켜봐",
            "확인해",
            "브리핑 해",
            "브리핑해",
            "감시해",
            "share ",
            "watch ",
        ]
        .iter()
        .any(|word| text.contains(word))
    {
        return None;
    }
    find_window_by_query(typed, available)
}

fn execute_companion_tool<R: tauri::Runtime>(
    app: &AppHandle<R>,
    name: &str,
    args: &Value,
    typed: &str,
    cs: &CompanionRuntimeState,
) -> Option<Result<Value, String>> {
    match name {
        "list_open_windows" => {
            let sources = crate::app_audio::audio_sources();
            let list: Vec<Value> = sources
                .iter()
                .take(15)
                .enumerate()
                .map(|(i, s)| {
                    json!({
                        "index": i + 1,
                        "window": s.window,
                        "pid": s.pid,
                        "title": s.title
                    })
                })
                .collect();
            let inferred_mode = infer_watch_mode(typed);
            let inferred_dur = extract_duration_seconds(typed);
            let _ = app.emit(
                "companion-control",
                json!({
                    "action": "await_window_choice",
                    "pendingWatchMode": inferred_mode,
                    "pendingWatchGoal": typed,
                    "pendingDurationSec": inferred_dur,
                    "windowChoices": sources.iter().take(15).collect::<Vec<_>>(),
                }),
            );
            Some(Ok(json!({
                "screen_sharing": cs.screen_sharing,
                "open_windows": list,
                "instruction": "사용자에게 아직 화면 공유가 켜져 있지 않다고 알리고, 위 open_windows 목록 중 어떤 창을 공유해서 볼지 자연스럽게 물어보세요."
            })))
        }
        "set_companion_watch" => {
            let raw_mode = args["mode"].as_str().unwrap_or("").trim().to_lowercase();
            let mode = match raw_mode.as_str() {
                "briefing" | "watch" | "off" => raw_mode,
                _ => infer_watch_mode(typed).to_string(),
            };
            let goal = args["goal"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(typed)
                .chars()
                .take(200)
                .collect::<String>();
            let arg_dur: u64 = args["duration_sec"]
                .as_str()
                .unwrap_or("0")
                .chars()
                .filter(|c| c.is_ascii_digit())
                .collect::<String>()
                .parse()
                .unwrap_or(0);
            let duration_sec = if arg_dur > 0 {
                arg_dur.clamp(5, 600)
            } else {
                extract_duration_seconds(typed)
            };
            let effective_mode = if duration_sec > 0 && mode != "off" {
                "briefing".to_string()
            } else {
                mode
            };
            if !cs.screen_sharing && effective_mode != "off" {
                let sources = crate::app_audio::audio_sources();
                let list: Vec<Value> = sources
                    .iter()
                    .take(15)
                    .enumerate()
                    .map(|(i, s)| {
                        json!({
                            "index": i + 1,
                            "window": s.window,
                            "pid": s.pid,
                            "title": s.title
                        })
                    })
                    .collect();
                let _ = app.emit(
                    "companion-control",
                    json!({
                        "action": "await_window_choice",
                        "pendingWatchMode": effective_mode,
                        "pendingWatchGoal": goal,
                        "pendingDurationSec": duration_sec,
                    "windowChoices": sources.iter().take(15).collect::<Vec<_>>(),
                    }),
                );
                return Some(Ok(json!({
                    "status": "needs_window_selection",
                    "screen_sharing": false,
                    "requested_mode": effective_mode,
                    "requested_goal": goal,
                    "requested_duration_sec": duration_sec,
                    "open_windows": list,
                    "instruction": "현재 공유 중인 화면이 없습니다. 사용자에게 아직 화면 공유가 켜져 있지 않다고 말하고, 위 open_windows 목록에서 어떤 창을 공유해 실시간으로 확인할지 물어보세요."
                })));
            }
            let _ = app.emit(
                "companion-control",
                json!({
                    "action": "set_watch",
                    "watchMode": effective_mode,
                    "watchGoal": goal,
                    "durationSec": duration_sec,
                }),
            );
            Some(Ok(json!({
                "status": "watch_requested",
                "screen_sharing": cs.screen_sharing,
                "source_name": cs.source_name,
                "audio_sharing": cs.audio_sharing,
                "watch_mode": effective_mode,
                "watch_goal": goal,
                "duration_sec": duration_sec,
                "instruction": "공유 중인 화면의 감시 모드 변경 요청을 전달했습니다. audio_sharing=false이면 소리는 공유되지 않으며 원하면 사용자가 별도로 켤 수 있다고 안내하세요."
            })))
        }
        "start_window_share" => {
            let query = args["window_query"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(typed);
            let sources = crate::app_audio::audio_sources();
            let matched = selected_window_for_request(typed, cs, &sources);
            let Some(target) = matched else {
                let list: Vec<Value> = sources
                    .iter()
                    .take(15)
                    .enumerate()
                    .map(|(i, s)| {
                        json!({
                            "index": i + 1,
                            "window": s.window,
                            "pid": s.pid,
                            "title": s.title
                        })
                    })
                    .collect();
                let _ = app.emit(
                    "companion-control",
                    json!({
                        "action": "await_window_choice",
                        "pendingWatchMode": if cs.pending_watch_mode.is_empty() { infer_watch_mode(typed) } else { &cs.pending_watch_mode },
                        "pendingWatchGoal": if cs.pending_watch_goal.is_empty() { typed } else { &cs.pending_watch_goal },
                        "pendingDurationSec": if cs.pending_duration_sec > 0 { cs.pending_duration_sec } else { extract_duration_seconds(typed) },
                    "windowChoices": sources.iter().take(15).collect::<Vec<_>>(),
                    }),
                );
                return Some(Ok(json!({
                    "status": "window_not_found",
                    "query": query,
                    "open_windows": list,
                    "instruction": "해당 이름의 창을 찾지 못했습니다. open_windows 목록을 보여주고 번호나 창 이름으로 다시 알려달라고 하세요."
                })));
            };
            let raw_mode = args["watch_mode"]
                .as_str()
                .unwrap_or("")
                .trim()
                .to_lowercase();
            let mut effective_mode = if matches!(raw_mode.as_str(), "watch" | "briefing" | "off") {
                raw_mode
            } else if !cs.pending_watch_mode.is_empty() {
                cs.pending_watch_mode.clone()
            } else {
                infer_watch_mode(typed).to_string()
            };
            let arg_dur: u64 = args["duration_sec"]
                .as_str()
                .unwrap_or("0")
                .chars()
                .filter(|c| c.is_ascii_digit())
                .collect::<String>()
                .parse()
                .unwrap_or(0);
            let effective_dur = if arg_dur > 0 {
                arg_dur.clamp(5, 600)
            } else if cs.pending_duration_sec > 0 {
                cs.pending_duration_sec
            } else {
                extract_duration_seconds(typed)
            };
            if effective_dur > 0 && effective_mode != "off" {
                effective_mode = "briefing".into();
            }
            let effective_goal = args["watch_goal"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .or_else(|| {
                    (!cs.pending_watch_goal.is_empty()).then(|| cs.pending_watch_goal.clone())
                })
                .unwrap_or_else(|| typed.chars().take(200).collect());
            let _ = app.emit(
                "companion-control",
                json!({
                    "action": "start_window_share",
                    "window": target.window,
                    "pid": target.pid,
                    "title": target.title,
                    "watchMode": effective_mode,
                    "watchGoal": effective_goal,
                    "durationSec": effective_dur,
                }),
            );
            Some(Ok(json!({
                "status": "share_requested",
                "window": target.window,
                "pid": target.pid,
                "title": target.title,
                "watch_mode": effective_mode,
                "watch_goal": effective_goal,
                "duration_sec": effective_dur,
                "instruction": "선택한 창의 화면 공유 시작 요청을 전달했습니다. 실제 시작은 앱 상태 표시를 확인하도록 안내하세요. 소리는 별도 설정입니다."
            })))
        }
        _ => None,
    }
}

async fn grants(state: &AppState, model: &str, typed: &str) -> Result<Grants, String> {
    let body = json!({"model":model,"messages":[{"role":"system","content":"Classify the capabilities relevant to this user request. Return booleans: companion (user wants to start/stop screen sharing, pick an open window to share, or start/stop real-time screen monitoring, anomaly watching, or live briefing), terminal (the user explicitly wants to run a terminal command), curl (user explicitly requests executing a curl GET or HEAD, not merely explaining curl), project (needs project source or git inspection), edit (asks to change or create project files), web (needs web search or a public page), edge (asks to open or show a search in the browser). Ordinary questions, single-shot screen questions and conversation need none. Only classify the supplied user request."},{"role":"user","content":typed}],"response_format":{"type":"json_object"},"chat_template_kwargs":{"enable_thinking":false},"stream":false,"temperature":0,"max_tokens":90});
    let r = completion(state, &body).await?;
    serde_json::from_str(r["content"].as_str().unwrap_or(""))
        .map_err(|e| format!("intent decoding: {e}"))
}

#[tauri::command]
pub fn cancel_agent_turn(state: State<Initiative>, id: String) {
    state.cancel(&id, true);
}
#[tauri::command]
pub async fn agent_chat<R: tauri::Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    harness: State<'_, Harness>,
    initiative: State<'_, Initiative>,
    request_id: String,
    typed: String,
    messages: Vec<ChatMessage>,
    companion_state: Option<CompanionRuntimeState>,
) -> Result<String, String> {
    run_agent_chat(
        app,
        state,
        harness,
        initiative,
        request_id,
        typed,
        messages,
        companion_state,
        &mut None,
    )
    .await
}

#[tauri::command]
pub async fn agent_chat_with_inputs<R: tauri::Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    harness: State<'_, Harness>,
    initiative: State<'_, Initiative>,
    request_id: String,
    typed: String,
    messages: Vec<ChatMessage>,
    companion_state: Option<CompanionRuntimeState>,
) -> Result<Value, String> {
    let mut inputs = None;
    let text = run_agent_chat(
        app,
        state,
        harness,
        initiative,
        request_id,
        typed,
        messages,
        companion_state,
        &mut inputs,
    )
    .await?;
    Ok(json!({"text":text,"inputs":inputs}))
}

async fn run_agent_chat<R: tauri::Runtime>(
    app: AppHandle<R>,
    state: State<'_, AppState>,
    harness: State<'_, Harness>,
    initiative: State<'_, Initiative>,
    request_id: String,
    typed: String,
    mut messages: Vec<ChatMessage>,
    companion_state: Option<CompanionRuntimeState>,
    receipt: &mut Option<crate::ReplyInputs>,
) -> Result<String, String> {
    let policy = Policy::load(
        state
            .settings_path
            .parent()
            .ok_or("config directory unavailable")?,
    )?;
    let h = &*harness;
    if let Some(id) = typed.trim().strip_prefix("/run ") {
        let (created, root, command) = h
            .commands
            .lock()
            .unwrap()
            .remove(id)
            .ok_or("명령 제안이 없거나 이미 실행됐습니다.")?;
        if created.elapsed() > Duration::from_secs(300) || root != policy.root()? {
            return Err("제안이 만료되거나 작업 폴더가 변경됐습니다.".into());
        }
        let output = process::reviewed_command(&root, &command).await?;
        return Ok(format!("종료 코드 0\n{output}"));
    }
    if let Some(id) = typed.trim().strip_prefix("/apply ") {
        if !policy.edits {
            return Err("파일 변경이 비활성화됐습니다.".into());
        }
        let (_, root, edit) = h
            .edits
            .lock()
            .unwrap()
            .remove(id)
            .filter(|(t, _, _)| t.elapsed() < Duration::from_secs(900))
            .ok_or("변경안이 없거나 만료됐습니다.")?;
        if root != policy.root()? {
            return Err("프로젝트가 변경됐습니다.".into());
        }
        edit.apply(&root, id)?;
        return Ok(format!("{} 변경을 적용했습니다.", edit.path));
    }
    let Some((_request, reg)) = initiative.begin(&request_id, ModelTask::Answer) else {
        return Err("다른 답변을 생성하는 중입니다.".into());
    };
    let work = async {
        let settings = state.settings.read().unwrap().clone();
        let model = settings.model.clone();
        let cs = companion_state.unwrap_or_default();
        let screen_attached = has_screen_images(&messages);
        let companion_intent = !cs.personal_only && has_companion_control_intent(&typed, &cs);
        let answering_flow = matches!(cs.question_evidence, Some(crate::QuestionEvidence::Flow))
            && messages
                .last()
                .and_then(|message| message.content.as_array())
                .is_some_and(|parts| {
                    parts
                        .iter()
                        .any(|part| part["airi_evidence_window"] == "conversation_flow")
                });
        let answering_recall = matches!(
            cs.question_evidence,
            Some(crate::QuestionEvidence::ShareRecall)
        ) && messages
            .last()
            .and_then(|m| m.content.as_array())
            .is_some_and(|parts| parts.iter().any(|p| p["airi_record_key"].is_string()));
        let answering_shared_evidence = (answering_flow
            || answering_recall
            || cs
                .question_evidence
                .and_then(|scope| scope.available_window(&messages))
                .is_some())
            && !["https://", "http://", "curl"]
                .iter()
                .any(|term| typed.to_lowercase().contains(term));
        let mut g = if !companion_intent
            && (answering_shared_evidence
                || (screen_attached && !may_need_tools_with_screen(&typed)))
        {
            Grants::default()
        } else if companion_intent && !may_need_tools_with_screen(&typed) {
            Grants {
                companion: true,
                ..Default::default()
            }
        } else {
            grants(&state, &model, &typed).await.unwrap_or_default()
        };
        if cs.personal_only {
            g.companion = false;
        } else if companion_intent {
            g.companion = true;
        }
        g.curl &= typed.to_ascii_lowercase().contains("curl");
        if g.curl && !typed.contains("https://") {
            return Ok("curl 요청을 보낼 공개 HTTPS URL을 적어 주세요.".into());
        }
        let offered = tools(&policy, &g);
        if offered.is_empty() {
            return send_chat_response(
                app.clone(),
                state,
                request_id.clone(),
                messages,
                cs.question_evidence,
                receipt,
            )
            .await;
        }
        *receipt = Some(crate::ReplyInputs::inspect(&messages));
        crate::strip_evidence_windows(&mut messages);
        let names: HashSet<&str> = offered
            .iter()
            .filter_map(|t| t.pointer("/function/name")?.as_str())
            .collect();
        let mut sys_prompt = crate::companion_system_prompt(&settings, true);
        if g.companion {
            sys_prompt.push_str(&format!(
                "\n\n[Companion Runtime State]\n\
                - screen_sharing: {}\n\
                - current_source: {}\n\
                - watch_mode: {}\n\
                - awaiting_window_choice: {}\n\
                - rule: 사용자가 실시간 감시·특이사항 알림·실시간 브리핑을 요청했을 때 screen_sharing이 ON이면 set_companion_watch를 호출해 즉시 감시/브리핑을 켜라. \
                screen_sharing이 OFF이면 set_companion_watch 또는 list_open_windows를 호출해 열린 창 목록을 확인하고 어떤 창을 공유할지 물어봐라. \
                사용자가 공유할 창을 지정했을 때만 start_window_share를 호출해라. 창 목록이나 사용법을 묻는 요청은 캡처 권한이 아니다.",
                if cs.screen_sharing { "ON" } else { "OFF" },
                if cs.source_name.is_empty() { "none" } else { &cs.source_name },
                if cs.watch_mode.is_empty() { "off" } else { &cs.watch_mode },
                cs.awaiting_window_choice
            ));
        }
        let mut turns = vec![json!({
            "role": "system",
            "content": sys_prompt
        })];
        turns.extend(messages.iter().map(|m| json!(m)));
        let mut used = HashSet::new();
        let mut links = HashSet::<String>::new();
        let mut tool_bytes = 0;
        for round in 0..5 {
            let mut b = json!({"model":model,"messages":turns,"stream":false,"chat_template_kwargs":{"enable_thinking":false},"temperature":0.15,"max_tokens":900});
            if round < 4 && used.len() < 6 && tool_bytes < 10000 {
                b["tools"] = json!(offered);
                if round == 0 && (!screen_attached || companion_intent) {
                    b["tool_choice"] = json!("required");
                }
            }
            let r = completion(&state, &b).await?;
            let calls = r["tool_calls"].as_array().filter(|c| !c.is_empty());
            let Some(calls) = calls else {
                let text = r["content"]
                    .as_str()
                    .filter(|s| !s.trim().is_empty())
                    .map(String::from)
                    .ok_or_else(|| String::from("모델이 응답을 반환하지 않았습니다."))?;
                let _ = app.emit(
                    "chat-delta",
                    crate::ChatDelta {
                        request_id: request_id.clone(),
                        content: text.clone(),
                    },
                );
                let _ = app.emit(
                    "chat-finished",
                    crate::ChatFinished {
                        request_id: request_id.clone(),
                        error: None,
                    },
                );
                return Ok(text);
            };
            if round == 4 || calls.len() > 4 || calls.len() + used.len() > 6 || tool_bytes >= 10000
            {
                return Err("도구 호출 한도에 도달했습니다.".into());
            }
            turns.push(r.clone());
            let mut previews = Vec::<String>::new();
            for call in calls {
                let id = call["id"].as_str().ok_or("Missing tool call ID")?;
                let name = call
                    .pointer("/function/name")
                    .and_then(Value::as_str)
                    .ok_or("Missing tool name")?;
                let args = serde_json::from_str::<Value>(
                    call.pointer("/function/arguments")
                        .and_then(Value::as_str)
                        .unwrap_or(""),
                )
                .unwrap_or(Value::Null);
                let record = |phase: &str| {
                    let _ = app.emit(
                        "agent-tool",
                        json!({"requestId":request_id,"callId":id,"tool":name,"phase":phase}),
                    );
                };
                record("started");
                let res = if !names.contains(name) {
                    Err("Tool is not enabled for this request".into())
                } else if name == "terminal_curl"
                    && !args["url"].as_str().is_some_and(|u| {
                        let Ok(target) = reqwest::Url::parse(u) else {
                            return false;
                        };
                        typed.split_whitespace().any(|w| {
                            reqwest::Url::parse(w.trim_matches(|c: char| "`.,()<>[]".contains(c)))
                                .ok()
                                .as_ref()
                                == Some(&target)
                        })
                    })
                {
                    Err("현재 채팅에 URL을 공백으로 구분해 직접 적어 주세요.".into())
                } else if name == "read_page"
                    && !args["url"].as_str().is_some_and(|u| {
                        links.contains(u)
                            || typed
                                .split_whitespace()
                                .any(|w| w.trim_matches(|c: char| ".,()<>[]".contains(c)) == u)
                    })
                {
                    Err("Read only a URL found by web_search or explicitly supplied in the user request.".into())
                } else if !used.insert((name.to_string(), args.to_string())) {
                    Err("Duplicate call already processed".into())
                } else if let Some(companion_res) =
                    execute_companion_tool(&app, name, &args, &typed, &cs)
                {
                    companion_res
                } else {
                    execute(name, &args, &policy, h).await
                };
                record(if res.is_ok() { "completed" } else { "failed" });
                if let Ok(v) = &res {
                    if name == "open_edge_search" {
                        if let Some(url) = v["opened"].as_str() {
                            previews.push(format!("Edge 검색을 열었습니다. {url}"));
                        }
                    }
                }
                let value = match res {
                    Ok(v) => v,
                    Err(e) => json!({"error":e}),
                };
                if let Some(s) = value["preview"].as_str() {
                    previews.push(s.into());
                }
                if name == "web_search" {
                    if let Some(results) = value["results"].as_array() {
                        links.extend(
                            results
                                .iter()
                                .filter_map(|hit| hit["url"].as_str().map(str::to_owned)),
                        );
                    }
                }
                let mut output = value.to_string();
                let budget = 6000usize.min(10000usize.saturating_sub(tool_bytes));
                if output.len() > budget {
                    let mut cut = budget.saturating_sub(24);
                    while !output.is_char_boundary(cut) {
                        cut -= 1
                    }
                    output.truncate(cut);
                    output.push_str(" [output truncated]");
                }
                tool_bytes += output.len();
                turns.push(json!({"role":"tool","tool_call_id":id,"name":name,"content":output}));
            }
            if !previews.is_empty() {
                return Ok(previews.join("\n\n"));
            }
        }
        Err("도구 처리 한도에 도달했습니다.".into())
    };
    Abortable::new(work, reg)
        .await
        .unwrap_or_else(|_| Err("요청을 취소했습니다.".into()))
}

#[cfg(test)]
mod tests;
