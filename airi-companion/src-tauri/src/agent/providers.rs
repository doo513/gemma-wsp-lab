use super::*;

#[derive(Clone)]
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

// Keep misses distinct from a successful unfiltered timeline request.
pub(crate) fn scoped_memory(memory: &MemoryStore, scope: &Scope, args: &Value) -> Value {
    let q = args["query"].as_str().unwrap_or_default().trim();
    let range = scope.range().or_else(|| {
        let a = args["since_sec"].as_u64();
        let b = args["until_sec"].as_u64();
        (a.is_some() || b.is_some()).then(|| {
            (
                a.unwrap_or(0).saturating_mul(1000),
                b.map_or(u64::MAX, |v| v.saturating_mul(1000).saturating_add(999)),
            )
        })
    });
    let mut result = memory.retrieve("observation", q, range, 7);
    if result["found"] == false && result.get("error").is_none() && !q.is_empty() && range.is_none()
    {
        let speech = memory.retrieve("speech", q, None, 6);
        if speech["found"] == true || speech.get("error").is_some() {
            result = speech;
            result["fallback"] = json!("speech");
        } else {
            result["speechStatus"] = speech["status"].clone();
            if result["status"] == "no_match" {
                result["hint"] = json!("현재 회차의 관찰 기록에 이 검색어와 일치한 항목이 없다. 필요한 경우 query를 생략해 시간을 기준으로 찾는다.");
            }
        }
    }
    result
}

fn requested_range(scope: &Scope, args: &Value) -> Option<(u64, u64)> {
    scope.range().or_else(|| {
        let a = args["since_sec"].as_u64();
        let b = args["until_sec"].as_u64();
        (a.is_some() || b.is_some()).then(|| {
            (
                a.unwrap_or(0).saturating_mul(1000),
                b.map(|x| x.saturating_mul(1000).saturating_add(999))
                    .unwrap_or(u64::MAX),
            )
        })
    })
}

impl Sources<'_> {
    pub fn context(&self) -> Value {
        let ws = self.ws.status();
        let active = ws.connected
            && ws.watchable
            && !ws.is_ad
            && format!("video:{}", ws.video_id) == self.scope.media_key;
        let page = if active
            && !crate::memory_store::is_sensitive_memory_text("", &self.scope.page.to_string())
        {
            self.scope.page.clone()
        } else {
            Value::Null
        };
        let range = self.visual.stored_range(self.scope, self.cutoff);
        json!({"found":!page.is_null()||range.is_some(),"page":page,"active":active,
               "live":self.scope.live,"cursorMs":self.scope.position_ms,"generation":self.scope.generation,
               "imageRangeMs":range,"imageCoverage":"sparse",
               "audio":if active {json!({"track":ws.audio_track,"context":ws.audio_context,
                  "pcmReceived":ws.pcm_packets,"queueDrops":ws.pcm_dropped,"asrErrors":ws.asr_failures,
                  "asrActive":ws.asr_active,"asrLines":ws.asr_lines,"counterScope":"bridge"})}else{Value::Null},
               "seekRequiresApproval":active&&!self.scope.live,
               "evidence":[{"id":"page","kind":"metadata","atMs":self.scope.position_ms}]})
    }

    fn image_ref(&self, f: &StoredKeyframe) -> String {
        self.memory
            .remember_frame(self.scope, f)
            .unwrap_or_else(|| format!("frame-{}", f.asset.simple()))
    }
    pub async fn run(&self, op: Provider, args: &Value) -> Evidence {
        self.run_bounded(op, args, 3).await
    }
    pub(super) async fn run_bounded(
        &self,
        op: Provider,
        args: &Value,
        frame_limit: usize,
    ) -> Evidence {
        let mut out = Evidence::default();
        let q = args["query"].as_str().unwrap_or_default();
        let range = requested_range(self.scope, args);
        let start = self.scope.page["observedFromMs"].as_u64().unwrap_or(0);
        if matches!(
            op,
            Provider::Memory
                | Provider::Audience
                | Provider::Transcript
                | Provider::Timeline
                | Provider::Entity
                | Provider::Past
                | Provider::Segment
                | Provider::Compare
        ) && range.is_some_and(|(_, end)| end < start)
        {
            out.data = json!({"found":false,"status":"outside_session","observedFromMs":start,"rangeMs":range});
            return out;
        }
        out.data = match op {
            Provider::Audience => self.ws.read_audience(self.scope, self.cutoff, q, range),
            Provider::Context => {
                let mut context = self.context();
                if let Some(id) =
                    self.memory
                        .remember_page(self.scope, self.cutoff, &context["page"])
                {
                    context["evidence"][0]["id"] = json!(id);
                } else {
                    context["evidence"] = json!([]);
                }
                context
            }
            Provider::Timeline | Provider::Entity => {
                self.memory
                    .explore(q, range, args["before"].as_u64(), op == Provider::Entity)
            }
            Provider::Segment | Provider::Compare => {
                let end = self.scope.position_ms.unwrap_or_default();
                let interval = range.unwrap_or((end.saturating_sub(30000), end));
                let interval = (interval.0, interval.1.min(end));
                let frames =
                    self.visual
                        .segment_frames(self.scope, interval, self.cutoff, frame_limit);
                let mut refs = Vec::new();
                for f in &frames {
                    out.frame(f);
                    refs.push(
                        json!({"id":self.image_ref(f),"kind":"frame","atMs":f.media_position_ms}),
                    );
                }
                let mut result = json!({"rangeMs":interval,"found":!refs.is_empty(),"frames":refs.len(),
                    "evidence":refs,"status":if frames.len()>=2{"ok"}else if frames.is_empty(){"image_unavailable"}else{"partial"}});
                if op == Provider::Segment {
                    let raw = self.memory.window_evidence(interval);
                    result["gaps"] = raw["speech"]["gaps"].clone();
                    for source in ["speech", "screenSummaries"] {
                        if let Some(v) = raw[source]["evidence"].as_array() {
                            result["evidence"]
                                .as_array_mut()
                                .unwrap()
                                .extend(v.iter().cloned());
                        }
                    }
                    result["found"] = json!(!result["evidence"].as_array().unwrap().is_empty());
                    if result["found"] == true && frames.is_empty() {
                        result["status"] = json!("partial")
                    }
                }
                if op == Provider::Compare && frames.len() < 2 {
                    result["found"] = json!(false);
                }
                if frames.is_empty()
                    && !self.scope.live
                    && self.ws.status().connected
                    && interval.0 <= interval.1
                {
                    result["reviewAtMs"] = json!(interval.0 + (interval.1 - interval.0) / 2);
                }
                result
            }
            Provider::Conversation => self.journal.past_chat(
                &self.scope.session,
                q,
                self.scope
                    .asked_at_ms
                    .unwrap_or(self.cutoff)
                    .min(self.cutoff)
                    .saturating_sub(1),
            ),
            Provider::Notes => {
                let notes = self.journal.notes(q);
                json!({"found":!notes.is_empty(),"approved":notes})
            }
            Provider::Zoom => {
                if let Some(frame) =
                    current_image(self.scope, self.ws, self.visual, self.cutoff).await
                {
                    out.frame(&frame);
                    if let Some(region) = args["region"].as_str().filter(|s| *s != "full") {
                        if let Some(detail) = ocr::crop(&frame, region).await {
                            out.images
                                .push((format!("원본 #{}의 {region} 확대", frame.id), detail))
                        }
                    }
                    let ocr = ocr::read(&frame).await;
                    json!({"found":!out.images.is_empty(),"frame_id":frame.id,"time_ms":frame.media_position_ms,"captured_at":frame.at_ms,"ocr_candidates":ocr,"evidence":[{"id":self.image_ref(&frame),"kind":"frame","atMs":frame.media_position_ms}]})
                } else {
                    json!({"error":"요청한 현재 화면을 받지 못했습니다.","status":self.ws.status().last_frame_error.unwrap_or_else(||"unavailable".into())})
                }
            }
            Provider::Past => {
                let sec = args["timestamp_sec"].as_u64().unwrap_or_default();
                let mut refs = Vec::new();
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
                        refs.push(json!({"id":self.image_ref(&item.frame),"kind":"frame","atMs":item.frame.media_position_ms}));
                        if let Some(text) = ocr::read(&item.frame).await {
                            if let Some((label, _)) = out.images.last_mut() {
                                label.push_str(&format!(" [OCR 참고 · 오류 가능] {text}"));
                            }
                        }
                    }
                }
                if out.images.is_empty() {
                    json!({"found":false,"status":"image_unavailable","storedRangeMs":self.visual.stored_range(self.scope,self.cutoff),
                        "reviewAtMs":(!self.scope.live && self.ws.status().connected && self.scope.position_ms.is_some_and(|p|sec*1000<=p)).then_some(sec*1000)})
                } else {
                    json!({"found":true,"seconds":sec,"frames":out.images.len(),"evidence":refs})
                }
            }
            Provider::Memory if self.scope.episode.starts_with("run-") => {
                scoped_memory(&self.memory, self.scope, args)
            }
            Provider::Memory => self.memory.query_memory(
                q,
                args["source"].as_str(),
                args["since_sec"].as_i64(),
                args["until_sec"].as_i64(),
                Some(5),
            ),
            Provider::Transcript if self.scope.episode.starts_with("run-") => {
                let mut result = self.memory.retrieve("speech", q, range, 12);
                if result["found"] == false {
                    result["hint"]=json!("전사 검색 결과가 없다. 화면 요약을 발화로 인용하지 말고 필요하면 구간 또는 원문 조건을 바꾼다.");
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
        if let Some(items) = out.data["evidence"].as_array_mut() {
            let mut available = None;
            for item in items {
                let frames = item["refs"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .filter(|id| id.starts_with("frame-"))
                    .collect::<Vec<_>>();
                if !frames.is_empty() {
                    let active = available.get_or_insert_with(|| self.visual.available_assets());
                    let any = frames.iter().any(|id| active.contains(*id));
                    item["original"] = json!(if any { "retained" } else { "unavailable" });
                }
            }
        }
        if matches!(
            op,
            Provider::Segment
                | Provider::Compare
                | Provider::Memory
                | Provider::Transcript
                | Provider::Timeline
                | Provider::Entity
        ) {
            crate::memory_store::moments::attach(&mut out.data);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_executes_valid_calls_and_a_miss_is_not_a_timeline_match() {
        let root = std::env::temp_dir().join(format!(
            "airi-scoped-host-{}-{}",
            std::process::id(),
            current_unix_ms()
        ));
        let store = MemoryStore::new(root);
        store.activate("check").unwrap();
        let scope = Scope {
            session: "check".into(),
            media_key: "video:a".into(),
            episode: "run-selected".into(),
            generation: 1,
            position_ms: Some(10000),
            ..Default::default()
        };
        for (i, (kind, body)) in [
            ("observation", "검은 화면 아래 시계가 표시된다"),
            ("asr", "온도 17도"),
        ]
        .into_iter()
        .enumerate()
        {
            let record=serde_json::from_value(json!({"eventId":format!("e{i}"),"sessionId":"check",
              "appOrUrl":scope.storage_key(),"source":"media","playbackGen":1,"mediaPositionMs":2000+i*1000,
              "observedAtMs":current_unix_ms(),"eventType":kind,"summary":body})).unwrap();
            assert!(store.append_event(record));
        }
        let view = store.read_view(&scope);
        let runtime = Runtime::default();
        let mut job = runtime.dialogue(&scope, true, false, false).unwrap();
        let prefix = scoped_memory(&view, &scope, &json!({"query":"시계 변화"}));
        assert_eq!(prefix["evidence"][0]["id"], "e0");
        let q = json!({"query":"물고기"});
        assert_eq!(
            job.begin("query_memory", q.clone()).unwrap(),
            Provider::Memory
        );
        let miss = scoped_memory(&view, &scope, &q);
        assert_eq!(miss["found"], false);
        assert_eq!(miss["status"], "no_match");
        assert!(miss["hint"].is_string());
        assert_eq!(miss["evidence"], json!([]));
        job.finish(miss).unwrap();
        assert!(job.begin("query_memory", q).is_err());
        assert!(job.begin("not_registered", json!({})).is_err());
        let mut valid = runtime.dialogue(&scope, true, false, false).unwrap();
        assert_eq!(
            valid
                .begin("search_transcript", json!({"query":"온도"}))
                .unwrap(),
            Provider::Transcript
        );
        let speech = view.retrieve("speech", "온도", None, 10);
        assert_eq!(speech["evidence"][0]["id"], "e1");
        valid.finish(speech).unwrap();
        valid.answer("온도 17도").unwrap();
        assert_eq!(
            scoped_memory(&view, &scope, &json!({}))["evidence"][0]["id"],
            "e0"
        );
        assert_eq!(
            scoped_memory(&view, &scope, &json!({"query":"온도"}))["fallback"],
            "speech"
        );
    }
}
