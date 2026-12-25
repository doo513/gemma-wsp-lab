use super::*;

mod journal;

fn cue_indices(platform: &Value) -> Vec<usize> {
    let Some(rows) = platform["captions"].as_array() else {
        return vec![];
    };
    // A prior clause is context for dialogue, never a new utterance. The
    // scheduler bounds pending speech without consuming newer events.
    let limit = if platform["pendingSpeech"] == true {
        5
    } else {
        4
    };
    let begin = (platform["freshFrom"].as_u64().unwrap_or(0) as usize)
        .min(rows.len())
        .max(rows.len().saturating_sub(limit));
    (begin..rows.len())
        .filter(|i| rows[*i].as_str().is_some_and(|s| !s.trim().is_empty()))
        .collect()
}

fn utterance(p: &Value) -> String {
    cue_indices(p)
        .iter()
        .filter_map(|&i| p["captions"][i].as_str())
        .map(|s| compact(s, 240))
        .collect::<Vec<_>>()
        .join(" ")
}

fn compact_platform(platform: &Value) -> String {
    let mut rows = vec![];
    // No implicit whole-page fallback for an empty patch. The response lane
    // retains the full snapshot for explicit page reads.
    let delta = platform.get("domDelta").unwrap_or(platform);
    for (key, limit) in [("title", 76), ("channel", 56), ("chapter", 64)] {
        if let Some(x) = delta[key].as_str() {
            rows.push(format!("page.{key}={}", compact(x, limit)))
        }
    }
    let speech = utterance(platform);
    if !speech.is_empty() {
        rows.push(format!("Speech: {speech}"));
    }
    rows.join("\n")
}

fn ocr_hint(rows: &[Value]) -> String {
    let mut lines = rows.iter().collect::<Vec<_>>();
    lines.sort_by_key(|v| {
        (
            v["boxPx"][1].as_u64().unwrap_or(0) / 12,
            v["boxPx"][0].as_u64().unwrap_or(0),
        )
    });
    lines
        .iter()
        .filter_map(|v| {
            v["text"]
                .as_str()
                .map(|s| format!("[{},{}] {}", v["boxPx"][0], v["boxPx"][1], s))
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

#[cfg(test)]
fn cue_lines(platform: &Value) -> Vec<&str> {
    let lines = cue_indices(platform)
        .into_iter()
        .filter_map(|i| platform["captions"][i].as_str())
        .collect();
    lines
}

// Geometry only, with the origin at the upper left. This signal never
// selects a tool, guesses an object name, or enters memory as a model fact.
fn region_hint([x, y, w, h]: [u8; 4]) -> Option<String> {
    if x > 100 || y > 100 || w == 0 || h == 0 || w > 100 || h > 100 {
        return None;
    }
    let column = ["left", "center", "right"][(x as usize * 3 / 100).min(2)];
    let row = ["top", "middle", "bottom"][(y as usize * 3 / 100).min(2)];
    Some(format!("Change candidate {column} {row} ({x}%,{y}%)"))
}

fn compact(text: &str, limit: usize) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(limit)
        .collect()
}

#[test]
fn observer_only_receives_unprocessed_text_without_clock_or_id() {
    let mut p = json!({"cueIds":["evt-internal"],"cueTimes":[1798120500000u64],"captions":["old","previous","new"],
        "sources":[["caption","00:01"],["caption","00:02"],["asr","00:04"]],"freshFrom":2});
    let text = compact_platform(&p);
    assert!(!text.contains("evt-") && !text.contains("179812") && !text.contains("old"));
    assert_eq!(text, "Speech: new");
    p["freshFrom"] = json!(3);
    assert!(cue_lines(&p).is_empty());
    let rows = vec![
        json!({"text":"value","boxPx":[220,11,230,22]}),
        json!({"text":"label","boxPx":[12,10,54,22]}),
    ];
    let hint = ocr_hint(&rows);
    assert!(hint.find("label") < hint.find("value"));
}
#[test]
fn dom_snapshots_are_not_replayed_by_the_prompt() {
    let mut page =
        json!({"title":"hidden","channel":"old","clock":"00:05","domDelta":{"chapter":"opening"}});
    assert_eq!(compact_platform(&page), "page.chapter=opening");
    page["domDelta"] = json!({});
    assert_eq!(compact_platform(&page), "");
    page["domDelta"] = json!({"chapter":""});
    assert_eq!(compact_platform(&page), "page.chapter=");
}
#[test]
fn visual_decision_requires_actual_caption_context() {
    assert!(cue_lines(&json!({"title":"look now","clock":"00:01"})).is_empty());
    assert!(cue_lines(&json!({"captions":[" ",null]})).is_empty());
    assert_eq!(
        cue_lines(&json!({"captions":["0","a","b","c","d"]})),
        vec!["a", "b", "c", "d"]
    );
}

#[tauri::command]
pub async fn agent_observe(
    state: State<'_, AppState>,
    memory: State<'_, MemoryStore>,
    runtime: State<'_, Runtime>,
    lanes: State<'_, Lanes>,
    visual: State<'_, VisualSensingState>,
    ws: State<'_, WsIngestState>,
    request_id: String,
    scope: Scope,
    platform: Value,
    allow_suggestion: bool,
) -> Result<Value, String> {
    observe_batch(
        &state,
        &memory,
        &runtime,
        &lanes,
        &visual,
        &ws,
        request_id,
        scope,
        platform,
        allow_suggestion,
    )
    .await
}

pub(super) async fn observe_batch(
    state: &AppState,
    memory: &MemoryStore,
    runtime: &Runtime,
    lanes: &Lanes,
    visual: &VisualSensingState,
    ws: &WsIngestState,
    request_id: String,
    scope: Scope,
    platform: Value,
    allow_suggestion: bool,
) -> Result<Value, String> {
    let settings = state.settings.read().unwrap().clone();
    let caps = resolve_capabilities(&settings);
    let started = Instant::now();
    let wall = current_unix_ms();
    let status = ws.status();
    if !status.connected && scope.scene_connection != 0 {
        return Err("__ABORTED__".into());
    }
    if status.connected
        && (!status.watchable
            || status.is_ad
            || format!("video:{}", status.video_id) != scope.media_key
            || scope.live != status.is_live
            || (scope.scene_connection != 0
                && (scope.scene_connection != status.connection_seq
                    || scope.scene_epoch != status.frame_epoch)))
    {
        return Err("__ABORTED__".into());
    }
    // Continuous input needs a live player signal or an explicit per-window opt-in.
    let live = scope.live
        && if status.connected {
            status.is_live && !status.is_ad && status.watchable
        } else {
            visual.window_live_active()
        };
    if scope.live && !live {
        return Err("__ABORTED__".into());
    }
    let suggest = allow_suggestion && settings.video_chatter_enabled;
    let work = async {
        let mut job = runtime.observer(
            &scope,
            &request_id,
            json!({
                "frames":scope.scene_ids,"dom":platform["domDelta"],"sampleMs":scope.sample_ms
            }),
        )?;
        let batch = !scope.scene_ids.is_empty();
        if batch && scope.speech_only {
            return Err("__ABORTED__".into());
        }
        let mut frames = Vec::new();
        if batch {
            if caps.is_remote_api
                || scope.scene_ids.len() > caps.max_images_per_turn.min(4)
                || !status.connected
                || status.paused
                || (!live && !status.adaptive_vod)
                || status.connection_seq != scope.scene_connection
                || status.frame_epoch != scope.scene_epoch
                || !scope
                    .scene_ids
                    .iter()
                    .all(|id| status.accepted_samples.contains(id))
            {
                return Err("__ABORTED__".into());
            }
            frames = visual.observation_scenes(
                &scope.scene_ids,
                wall,
                scope.position_ms.unwrap_or_default(),
            );
            if !frames
                .iter()
                .map(|f| f.id)
                .eq(scope.scene_ids.iter().copied())
                || frames.iter().any(|f| {
                    f.at_ms < scope.started_ms
                        || f.playback_gen != scope.generation
                        || f.episode_id != status.video_id
                })
                || frames.windows(2).any(|w| {
                    w[0].at_ms > w[1].at_ms || w[0].media_position_ms > w[1].media_position_ms
                })
            {
                return Err("__ABORTED__".into());
            }
        } else if live
            && !scope.speech_only
            && !status.connected
            && !caps.is_remote_api
            && caps.supports_vision
        {
            let target = if scope.observer_busy { 4 } else { 3 };
            let cutoff = if scope.sample_ms > 0 {
                wall.min(scope.sample_ms)
            } else {
                wall
            };
            frames = visual.window_observation_batch(
                &scope,
                cutoff,
                caps.max_images_per_turn.min(target),
            );
            if frames.is_empty() {
                return Err("__ABORTED__".into());
            }
        } else if live && !scope.speech_only && caps.supports_vision {
            frames.push(
                image_for(&scope, ws, visual, wall, "observer")
                    .await
                    .ok_or("실시간 프레임이 만료되었습니다.")?,
            );
        }
        let mut path = if scope.speech_only {
            "speech"
        } else {
            match (status.connected, live) {
                (true, true) => "live",
                (true, false) if batch => "scene",
                (true, false) => "platform",
                (false, true) => "window_live",
                (false, false) => "window_info",
            }
        };
        let mut input_tokens = 0;
        let mut cache = 0;
        let mut generated = 0;
        let mut text_chars = 0;
        let mut calls = 0;
        let mut requested = false;
        let cues = cue_indices(&platform);
        let spoken = !cues.is_empty()
            && cues.iter().any(|&i| {
                platform["cueIds"][i]
                    .as_str()
                    .is_some_and(|id| id.starts_with("evt-"))
            });
        let decision = !batch
            && !live
            && scope.can_request_frame
            && caps.supports_vision
            && (!cues.is_empty()
                || platform["domDelta"].as_object().is_some_and(|d| {
                    d.values()
                        .any(|v| v.as_str().is_some_and(|s| !s.is_empty()))
                }));
        if scope.speech_only && !spoken {
            return Err("__ABORTED__".into());
        }
        let uttered = utterance(&platform);
        let mut page_only = platform.clone();
        page_only["captions"] = json!([]);
        let page = compact_platform(&page_only);
        let extract = spoken && journal::can_extract(&uttered);
        if !spoken && frames.is_empty() && page.is_empty() {
            return Err("__ABORTED__".into());
        }
        let mut ocr_rows = Vec::new();
        let mut model_frame_age_ms = None;
        let mut cap = 0;
        let mut truncated = false;
        let mut output = journal::Journal::default();
        let mut stages = Vec::new();
        // The web scheduler normally submits one channel. Older combined
        // clients and an on-demand frame still get isolated model contexts.
        let mut speech_pending = spoken;
        loop {
            let speech = std::mem::take(&mut speech_pending);
            let n = if speech { 0 } else { frames.len() };
            let can_request = decision && !requested && n == 0;
            let allow_suggest = suggest && n > 0;
            let prompt = journal::instruction(
                n,
                can_request,
                allow_suggest,
                speech,
                speech && extract,
                !caps.is_remote_api,
            );
            let mut parts = Vec::new();
            let previous = platform["previousVisual"]
                .as_str()
                .filter(|_| n > 0 && !requested);
            if speech {
                parts.push(json!({"type":"text","text":format!("Speech: {uttered}")}));
            } else {
                if !page.is_empty() {
                    parts.push(json!({"type":"text","text":page}))
                }
                if let Some(prior) = previous {
                    parts.push(json!({"type":"text","text":format!("Prior visual state, context only: {}",compact(prior,130))}));
                }
            }
            let phase_start = Instant::now();
            // CPU OCR is bounded by the same 4-frame admission check. Each set of
            // hints belongs to its own image, never the rest of a batch.
            if n > 0 {
                ocr_rows = futures_util::future::join_all(frames.iter().map(ocr::lines)).await;
                for (i, f) in frames.iter().enumerate() {
                    let dt = f
                        .media_position_ms
                        .zip(frames[0].media_position_ms)
                        .map(|(a, b)| a.saturating_sub(b))
                        .unwrap_or_else(|| f.at_ms.saturating_sub(frames[0].at_ms));
                    let mut header = format!("[{}; +{dt}ms]", i + 1);
                    if i + 1 == n {
                        if let Some(region) = scope.region_hint.and_then(region_hint) {
                            header.push_str(&format!(" {region}"))
                        }
                    }
                    if !ocr_rows[i].is_empty() && (i == 0 || ocr_rows[i] != ocr_rows[i - 1]) {
                        header
                            .push_str(&format!(" [x,y] {}", compact(&ocr_hint(&ocr_rows[i]), 220)));
                    }
                    parts.push(json!({"type":"text","text":header}));
                    parts.push(image_part(f.data_url.as_deref().ok_or("화면 데이터 없음")?));
                }
            }
            text_chars += prompt.chars().count()
                + parts
                    .iter()
                    .filter_map(|v| v["text"].as_str())
                    .map(|t| t.chars().count())
                    .sum::<usize>();
            let messages = [
                json!({"role":"system","content":prompt}),
                json!({"role":"user","content":parts}),
            ];
            let mut req = body(
                &settings,
                PromptMode::ObserveReact,
                job.slot(),
                &messages,
                &[],
            );
            let limit = if speech {
                88
            } else {
                journal::limit(n, scope.observer_busy)
            };
            cap += limit;
            req[if caps.use_max_completion_tokens {
                "max_completion_tokens"
            } else {
                "max_tokens"
            }] = json!(limit);
            if !caps.is_remote_api {
                req["grammar"] = json!(journal::grammar(
                    n,
                    can_request,
                    allow_suggest,
                    scope.observer_busy,
                    speech,
                    speech && extract
                ));
                req.as_object_mut().unwrap().remove("repeat_penalty");
            }
            if n > 0 {
                model_frame_age_ms = frames
                    .last()
                    .map(|f| current_unix_ms().saturating_sub(f.at_ms));
            }
            let result = complete(state, &settings, req).await?;
            calls += 1;
            generated += result["usage"]["completion_tokens"]
                .as_u64()
                .unwrap_or_default();
            let (tokens, hit) = stats(&result);
            input_tokens += tokens;
            cache += hit;
            truncated |= result["choices"][0]["finish_reason"] == "length";
            let raw = result["choices"][0]["message"]["content"]
                .as_str()
                .unwrap_or("");
            let mut piece = journal::parse_batch(raw, n, can_request, allow_suggest, speech);
            if speech {
                piece.resolve_extract(&platform)
            }
            piece.check(&prompt, if speech { &uttered } else { "" }, previous);
            let wants_image = piece.request && result["choices"][0]["finish_reason"] != "length";
            stages.push(
                json!({"channel":if speech{"speech"}else if n==0{"page"}else{"visual"},
                "tokens":tokens,"cached":hit,"outputTokens":result["usage"]["completion_tokens"],
                "elapsedMs":phase_start.elapsed().as_millis(),"rejected":piece.rejected.len(),
                "speechKept":piece.speech.is_some()}),
            );
            if speech {
                if frames.is_empty() {
                    output.complete = piece.complete
                }
                output.speech = piece.speech.take();
                output.extract = piece.extract;
                if !frames.is_empty() {
                    continue;
                }
            } else {
                piece.speech = output.speech.take();
                piece.extract = output.extract;
                output = piece;
            }
            if !wants_image {
                break;
            }
            requested = true;
            trace(
                state,
                json!({"lane":1,"kind":"frame_request","source":"observer","run":scope.episode,
                "mediaPosMs":scope.position_ms,"hasContext":true,"decision":"model"}),
            );
            if let Some(f)=image_for(&scope,ws,visual,wall,"observer").await.filter(|f|
                f.at_ms>=scope.started_ms && f.playback_gen==scope.generation &&
                (!status.connected || (f.episode_id==status.video_id &&
                    matches!((scope.position_ms,f.media_position_ms),(Some(p),Some(t)) if p.abs_diff(t)<=8000)))) {
                frames.push(f);
                path=if status.connected {"requested"}else{"window"};
            }
            if frames.is_empty() {
                break;
            }
        }
        let returned = requested && !frames.is_empty();
        let ids: Vec<_> = frames.iter().map(|f| f.id).collect();
        let evidence_times: Vec<_> = frames.iter().filter_map(|f| f.media_position_ms).collect();
        let missing = ids
            .iter()
            .enumerate()
            .filter(|(i, _)| *i >= output.complete || output.rejected.contains(i))
            .map(|(_, id)| *id)
            .collect::<Vec<_>>();
        let missing_frames: Vec<_> = frames
            .iter()
            .filter(|f| missing.contains(&f.id))
            .map(|f| {
                json!({
                    "frameId":f.id,"capturedAt":f.at_ms,"mediaPosMs":f.media_position_ms
                })
            })
            .collect();
        let frame_at = frames.last().map(|f| f.at_ms);
        let ocr_chars: usize = ocr_rows
            .iter()
            .flatten()
            .filter_map(|v| v["text"].as_str())
            .map(|s| s.chars().count())
            .sum();
        let mut metrics = json!({"lane":1,"run":scope.episode,"input":path,"calls":calls,"frameIds":ids,"ocrChars":ocr_chars,
            "evidenceTimesMs":evidence_times,"regionCount":scope.regions.len(),"regionHint":scope.region_hint,"modelFrameAgeMs":model_frame_age_ms,"frameAtMs":frame_at,
            "visualDecision":decision,"captureAgeMs":frame_at.map(|t|wall.saturating_sub(t)),"sampleAgeMs":wall.saturating_sub(scope.sample_ms),"fusedSummary":decision&&!requested,"visualProposed":requested,"frameRequested":requested,"frameReturned":returned,
            "mediaPosMs":scope.position_ms,"tokens":input_tokens,"cached":cache,"mainTextChars":text_chars,"mainOutputTokens":generated,"cueCount":cues.len(),"started":wall,
            "stages":stages,"priorMinuteTokens":scope.observer_tokens,"batchSize":ids.len(),"tokenCap":cap,"closedRows":output.complete,"missingFrameIds":missing,"truncated":truncated,
            "domChanges":platform["domDelta"].as_object().map(|m|m.len()),"busy":scope.observer_busy,"skippedFrames":scope.skipped_frames});
        if output.complete == 0 && output.speech.is_none() {
            metrics["kind"] = json!("observation_incomplete");
            metrics["elapsedMs"] = json!(started.elapsed().as_millis());
            trace(state, metrics);
            return Err("완성된 영어 상황일지 항목이 없습니다.".into());
        }
        if !status.connected && (ws.status().connected || (live && !visual.window_live_active())) {
            return Err("__ABORTED__".into());
        }
        if status.connected {
            let current = ws.status();
            if !current.connected
                || current.is_ad
                || !current.watchable
                || current.is_live != scope.live
                || current.video_id != status.video_id
                || current.connection_seq != status.connection_seq
                || current.frame_epoch != status.frame_epoch
                || (batch && !live && !current.adaptive_vod)
            {
                return Err("__ABORTED__".into());
            }
        }
        // Revalidate the runtime generation before writing evidence. No
        // model-generated key or clock is ever used to address a record.
        job.schemas()?;
        let db = memory.clone();
        let source = journal::Batch {
            scope: scope.clone(),
            frames,
            ocr: ocr_rows,
            platform,
            path,
            wall,
        };
        let saved = tokio::task::spawn_blocking(move || output.save(&db, source))
            .await
            .map_err(|e| e.to_string())??;
        let seq = job.commit(&saved.timed, saved.changes.clone())?;
        let elapsed = started.elapsed().as_millis() as u64;
        let last = saved.rows.last().cloned().unwrap_or(Value::Null);
        let pos = last["mediaPosMs"].as_u64().or(scope.position_ms);
        metrics["event"] = json!(seq);
        metrics["elapsedMs"] = json!(elapsed);
        metrics["mediaPosMs"] = json!(pos);
        let speech_saved = saved.rows.iter().any(|r| r["channel"] == "speech_summary");
        metrics["speechExpected"] = json!(spoken);
        metrics["speechRecorded"] = json!(speech_saved);
        metrics["journalEntries"] = json!(saved.rows.len());
        metrics["journalIds"] = json!(saved
            .rows
            .iter()
            .map(|row| &row["eventId"])
            .collect::<Vec<_>>());
        trace(state, metrics);
        Ok(
            json!({"seq":seq,"eventId":last["eventId"],"observedAtMs":last["observedAtMs"],
            "evidence":last["evidence"],"memory":saved.memory,"summary":last["summary"],"entries":saved.rows,
            "changes":saved.changes,"speechRecorded":speech_saved,"speechExpected":spoken,"mediaPosMs":pos,"frameIds":ids,"evidenceTimesMs":evidence_times,"missingFrameIds":missing,"missingFrames":missing_frames,"frameAtMs":frame_at,
            "input":path,"stages":stages,"inputTokens":input_tokens,"outputTokens":generated,"frameRequested":requested,"frameReturned":returned,"elapsedMs":elapsed,
            "frameError":if requested && !returned{ws.status().last_frame_error}else{None},"suggestion":saved.suggestion}),
        )
    };
    lanes
        .run(
            1,
            &request_id,
            caps.is_remote_api || local_model_supports_dual_slot(&settings),
            work,
        )
        .await
}
