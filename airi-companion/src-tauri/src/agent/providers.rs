use super::*;

pub(super) struct Sources<'a> {
    pub state: &'a AppState,
    pub visual: &'a VisualSensingState,
    pub ws: &'a WsIngestState,
    pub audio: &'a AppAudio,
    pub audio_token: Option<&'a str>,
    pub desktop: &'a DesktopObserverState,
    pub scope: &'a Scope,
    pub memory: MemoryStore,
    pub journal: &'a crate::journal::Journal,
    pub cutoff: u64,
}

#[derive(Default)]
pub(super) struct Evidence {
    pub data: Value,
    pub images: Vec<(String, String)>,
    pub proposal: Option<Value>,
}

impl Evidence {
    fn frame(&mut self, f: &StoredKeyframe) {
        if let Some(url) = &f.data_url {
            let time = f
                .media_position_ms
                .map(|p| format!("{:02}:{:02}", p / 60000, (p / 1000) % 60))
                .unwrap_or_default();
            self.images
                .push((format!("원본 프레임 #{} · {time}", f.id), url.clone()));
        }
    }
}

impl Sources<'_> {
    pub async fn run(&self, op: Provider, args: &Value) -> Evidence {
        let mut out = Evidence::default();
        let q = args["query"].as_str().unwrap_or_default();
        out.data = match op {
            Provider::Conversation => self.journal.past_chat(&self.scope.session, q, self.cutoff),
            Provider::Notes => {
                let notes = self.journal.notes(q);
                json!({"found":!notes.is_empty(),"approved":notes})
            }
            Provider::Zoom => {
                if let Some(frame) =
                    current_image(self.scope, self.ws, self.visual, self.cutoff).await
                {
                    out.frame(&frame);
                    let ocr = ocr::read(&frame).await;
                    json!({"found":!out.images.is_empty(),"frame_id":frame.id,"time_ms":frame.media_position_ms,"captured_at":frame.at_ms,"ocr_candidates":ocr})
                } else {
                    json!({"error":"요청한 현재 화면을 받지 못했습니다. 연결과 공유 상태를 확인하세요."})
                }
            }
            Provider::Past => {
                let sec = args["timestamp_sec"].as_u64().unwrap_or_default();
                let frames =
                    self.visual
                        .frames_at_question(sec, 2, self.cutoff, self.scope.position_ms);
                for item in frames.selected {
                    if item
                        .frame
                        .media_position_ms
                        .is_some_and(|p| p.abs_diff(sec * 1000) <= 3000)
                    {
                        if !self.scope.allows_frame(
                            item.frame.media_position_ms,
                            item.frame.at_ms,
                            item.frame.playback_gen,
                        ) {
                            continue;
                        }
                        out.frame(&item.frame);
                        if let Some(text) = ocr::read(&item.frame).await {
                            if let Some((label, _)) = out.images.last_mut() {
                                label.push_str(&format!(" [OCR 참고 · 오류 가능] {text}"));
                            }
                        }
                    }
                }
                if out.images.is_empty() {
                    json!({"error":"해당 시점에 보관된 프레임이 없습니다. 이번 영상의 자막이나 관찰 기록을 확인하세요."})
                } else {
                    json!({"seconds":sec,"frames":out.images.len()})
                }
            }
            Provider::Memory if self.scope.episode.starts_with("run-") => {
                let range = self.scope.range().or_else(|| {
                    let a = args["since_sec"].as_u64();
                    let b = args["until_sec"].as_u64();
                    (a.is_some() || b.is_some()).then(|| {
                        (
                            a.unwrap_or(0).saturating_mul(1000),
                            b.map_or(u64::MAX, |v| v.saturating_mul(1000).saturating_add(999)),
                        )
                    })
                });
                let mut result = self.memory.retrieve("observation", q, range, 7);
                if result["found"] == false && !q.is_empty() && range.is_none() {
                    let speech = self.memory.retrieve("speech", q, range, 6);
                    if speech["found"] == true {
                        result = speech;
                        result["fallback"] = json!("speech")
                    }
                }
                if result["found"] == false && range.is_none() {
                    result = self.memory.retrieve("observation", "", None, 6);
                    result["fallback"] = json!("no lexical match; sampled timeline")
                }
                result
            }
            Provider::Memory => self.memory.query_memory(
                q,
                args["source"].as_str(),
                args["since_sec"].as_i64(),
                args["until_sec"].as_i64(),
                Some(5),
            ),
            Provider::Transcript if self.scope.episode.starts_with("run-") => {
                let mut result = self.memory.retrieve("speech", q, self.scope.range(), 10);
                if result["found"] == false && self.scope.range().is_none() && !q.is_empty() {
                    result["relatedSummariesOnly"] =
                        self.memory.retrieve("observation", q, None, 4);
                }
                result
            }
            Provider::Transcript => {
                let rows: Vec<_> = self
                    .audio
                    .search_transcript_lines(self.audio_token, q, 12)
                    .into_iter()
                    .filter(|(t, _)| *t <= self.cutoff)
                    .map(|(_, s)| s)
                    .take(8)
                    .collect();
                json!({"found":!rows.is_empty(),"lines":rows})
            }
            Provider::Web => {
                if crate::memory_store::is_sensitive_memory_text("", q) {
                    json!({"error":"민감한 검색어를 제외했습니다."})
                } else {
                    crate::web_search::execute_web_search(&self.state.client, q).await
                }
            }
            Provider::Catalog => crate::model_adapter::describe_tool_catalog(
                args["category"].as_str().unwrap_or("all"),
                !self.scope.media_key.is_empty(),
                !self.desktop.permitted_targets().is_empty(),
            ),
            Provider::Window | Provider::Propose => {
                let targets = self.desktop.permitted_targets();
                let Some(t) = targets
                    .first()
                    .filter(|t| self.desktop.is_permitted_hwnd(t.hwnd))
                else {
                    return Evidence {
                        data: json!({"error":"허용된 창이 없습니다."}),
                        ..Default::default()
                    };
                };
                let snap = self.desktop.poll_target_sync(Some(t.hwnd));
                if snap.is_media_playback_url
                    || crate::desktop_observer::is_sensitive_privacy_context(
                        &snap.url,
                        &snap.document_title,
                    )
                {
                    json!({"error":"이 창은 작업 대상이 아닙니다."})
                } else if op == Provider::Window {
                    if let Ok(url) = crate::desktop_observer::capture_permitted_desktop_frame_1280(
                        self.desktop,
                        t.hwnd,
                    ) {
                        out.images.push(("사용자가 허용한 작업 창".into(), url))
                    }
                    json!({"title":snap.document_title,
                        "errors":snap.errors.iter().map(|e|&e.summary).take(6).collect::<Vec<_>>(),
                        "controls":snap.interactive_controls.iter().take(12).map(|c|json!({"id":c.control_id,"name":c.name})).collect::<Vec<_>>()})
                } else {
                    let kind = args["kind"].as_str().unwrap_or_default();
                    let id = args["control_id"].as_str();
                    let button = id.and_then(|v| self.desktop.find_verified_control(t.hwnd, v));
                    if kind == "uia_invoke_control" && button.is_none() {
                        json!({"error":"확인된 컨트롤이 필요합니다."})
                    } else {
                        let label = match kind {
                            "browser_reload" => "페이지 새로고침".into(),
                            "focus_window" => "작업 창 앞으로 가져오기".into(),
                            _ => format!(
                                "버튼 실행 · {}",
                                button.as_ref().map(|c| c.name.as_str()).unwrap_or_default()
                            ),
                        };
                        out.proposal = Some(
                            json!({"kind":kind,"targetHwnd":t.hwnd,"targetTitle":t.title,"controlId":id,"label":label}),
                        );
                        json!({"approval_required":true,"executed":false})
                    }
                }
            }
        };
        out
    }
}
