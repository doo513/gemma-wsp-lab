//! Shared on-disk envelope. The host selects kind, producer, id and scope.
//! The event index and journal remain backwards compatible read models.
use super::{current_unix_ms, is_sensitive_memory_text, StoredEventRecord};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};

pub(crate) const FORMAT: &str = "airi.memory/1";

pub(crate) fn install(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS memory_records(
      seq INTEGER PRIMARY KEY AUTOINCREMENT, id TEXT NOT NULL UNIQUE,
      session TEXT NOT NULL, event_seq INTEGER, body TEXT NOT NULL CHECK(json_valid(body)),
      replaced_by TEXT UNIQUE);
      CREATE INDEX IF NOT EXISTS memory_scope ON memory_records(session,seq);
      CREATE INDEX IF NOT EXISTS memory_event ON memory_records(event_seq);
      CREATE TABLE IF NOT EXISTS memory_edges(child TEXT NOT NULL REFERENCES memory_records(id) ON DELETE CASCADE,
      parent TEXT NOT NULL,PRIMARY KEY(child,parent),CHECK(child<>parent));
      CREATE INDEX IF NOT EXISTS memory_parent ON memory_edges(parent,child);")
}

pub(crate) fn valid(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && s.bytes()
            .all(|x| x.is_ascii_alphanumeric() || matches!(x, b'.' | b'_' | b'-'))
}

pub(crate) fn build(
    id: &str,
    kind: &str,
    producer: &str,
    scope: &Value,
    at: Option<u64>,
    data: Value,
    refs: Vec<String>,
) -> Value {
    let mut t = json!({"recordedAtMs":current_unix_ms()});
    if let Some(a) = at {
        t["eventAtMs"] = json!(a);
    }
    json!({"schema":FORMAT,"id":id,"kind":kind,"producer":producer,"scope":scope,
           "data":data,"refs":refs,"time":t})
}

pub(crate) fn position(v: &mut Value, axis: &str, ms: Option<u64>, end: Option<u64>, basis: &str) {
    if let Some(start) = ms {
        let mut p = json!({"axis":axis,"startMs":start,"basis":basis});
        if let Some(stop) = end.filter(|n| *n > start) {
            p["endMs"] = json!(stop)
        }
        v["time"]["position"] = p;
    }
}

pub(crate) fn scope(sid: &str, key: &str, gen: Option<u64>) -> Value {
    let (src, run) = key.split_once('#').unwrap_or(("workspace", sid));
    let source = src
        .strip_prefix("video:")
        .or_else(|| src.strip_prefix("window:"))
        .unwrap_or(src);
    json!({"sessionId":sid,"sourceId":if valid(source){source}else{"workspace"},
        "runId":if valid(run){run}else{sid},"generation":gen.unwrap_or(0)})
}

pub(crate) fn get(db: &Connection, id: &str) -> rusqlite::Result<Option<Value>> {
    let line: Option<String> = db
        .query_row("SELECT body FROM memory_records WHERE id=?", [id], |r| {
            r.get(0)
        })
        .optional()?;
    Ok(line.and_then(|v| serde_json::from_str(&v).ok()))
}

pub(crate) fn put(db: &Connection, seq: Option<i64>, mut record: Value) -> rusqlite::Result<()> {
    let id = record["id"].as_str().unwrap_or("").to_owned();
    let sid = record["scope"]["sessionId"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    if !valid(&id) || !valid(&sid) {
        return Err(rusqlite::Error::InvalidQuery);
    }
    if let Some(mut prior) = get(db, &id)? {
        prior["time"]["recordedAtMs"] = record["time"]["recordedAtMs"].clone();
        return if prior == record {
            Ok(())
        } else {
            Err(rusqlite::Error::InvalidQuery)
        };
    }
    let refs = record["refs"]
        .as_array_mut()
        .ok_or(rusqlite::Error::InvalidQuery)?;
    let mut seen = std::collections::HashSet::new();
    refs.retain(|v| {
        v.as_str()
            .is_some_and(|s| valid(s) && s != id && seen.insert(s.to_string()))
    });
    if let Some(target) = record["replaces"].as_str() {
        let changed=db.execute("UPDATE memory_records SET replaced_by=? WHERE id=? AND session=? AND replaced_by IS NULL",
            params![id,target,sid])?;
        if changed != 1 {
            return Err(rusqlite::Error::InvalidQuery);
        }
    }
    db.execute(
        "INSERT INTO memory_records(id,session,event_seq,body) VALUES(?,?,?,?)",
        params![id, sid, seq, record.to_string()],
    )?;
    for parent in seen {
        db.execute(
            "INSERT INTO memory_edges(child,parent) VALUES(?,?)",
            params![id, parent],
        )?;
    }
    Ok(())
}

pub(crate) fn frame_record(
    scope_in: &crate::companion::Scope,
    f: &crate::visual_sensing::StoredKeyframe,
) -> Value {
    let id = format!("frame-{}", f.asset.simple());
    let t = f.timing;
    let mut data = json!({"channel":"frame","assetId":id});
    if let Some(x) = t.player_ms {
        data["playerMs"] = json!(x)
    }
    if let Some(x) = t.presented_ms {
        data["presentedMs"] = json!(x)
    }
    if let Some(x) = t.decoder_us {
        data["frameUs"] = json!(x)
    }
    let s = scope(
        &scope_in.session,
        &scope_in.storage_key(),
        Some(f.playback_gen),
    );
    let mut v = build(&id, "input", "capture", &s, Some(f.at_ms), data, vec![]);
    if let Some(x) = t.received_ms {
        v["time"]["receivedAtMs"] = json!(x)
    }
    let basis = if scope_in.live {
        "elapsed"
    } else if t.presented_ms == f.media_position_ms && t.presented_ms.is_some() {
        "presented"
    } else if t.player_ms == f.media_position_ms && t.player_ms.is_some() {
        "player"
    } else {
        "estimated"
    };
    position(
        &mut v,
        if scope_in.live { "watch" } else { "media" },
        f.media_position_ms,
        None,
        basis,
    );
    v
}

fn text<'a>(m: &'a Value, k: &str) -> Option<&'a str> {
    m[k].as_str().filter(|v| valid(v))
}

fn trusted_inputs(db: &Connection, scope: &Value, ids: &[String]) -> rusqlite::Result<Vec<String>> {
    let mut out = vec![];
    for id in ids {
        if let Some(x) = get(db, id)? {
            if x["scope"] == *scope && x["kind"] == "input" && !out.contains(id) {
                out.push(id.clone())
            }
        }
    }
    Ok(out)
}

// Convert legacy projections without manufacturing missing timestamps or frame ids.
pub(super) fn project(e: &StoredEventRecord, meta: &Value, legacy: bool) -> Value {
    let s = scope(&e.session_id, &e.app_or_url, e.playback_gen);
    let axis = match meta["axis"].as_str() {
        Some("watch") => "watch",
        Some("run") => "run",
        _ => "media",
    };
    let at = (!legacy || e.event_type != "observation").then_some(e.observed_at_ms);
    let mut v = match e.event_type.as_str() {
        "gap" => build(
            &e.event_id,
            "gap",
            "host",
            &s,
            at,
            json!({"channel":match meta["channel"].as_str(){Some("asr")=>"asr",Some("speech_summary")=>"speech_summary",_=>"observation"},
                   "reason":match meta["reason"].as_str(){Some("expired")=>"expired",Some("unavailable")=>"unavailable",
                      Some("restricted")=>"restricted",Some("disconnected")=>"disconnected",_=>"not_processed"}}),
            vec![],
        ),
        "tool_result" => build(
            &e.event_id,
            "tool",
            "host",
            &json!({"sessionId":e.session_id}),
            at,
            json!({"turnId":text(meta,"turnId").unwrap_or(&e.event_id),"callId":text(meta,"callId").unwrap_or(&e.event_id),
                   "tool":text(meta,"tool").unwrap_or("legacy"),
                   "outcome":match meta["outcome"].as_str(){Some("rejected")=>"rejected",Some("partial")=>"partial",
                      Some("cancelled")=>"cancelled",Some("empty")=>"empty",Some("failed")=>"failed",
                      Some("returned")=>"returned",_=>"partial"},"text":e.summary}),
            e.evidence.clone(),
        ),
        "observation" | "visual_interpretation" => build(
            &e.event_id,
            "observation",
            "observer",
            &s,
            at,
            json!({"subject":"scene","field":"description","value":e.summary,
               "text":e.summary,"basis":if legacy||e.status=="uncertain"{"uncertain"}else{"inferred"}}),
            e.evidence.clone(),
        ),
        _ => {
            let channel = match e.event_type.as_str() {
                "asr" => "asr",
                "caption" => "caption",
                "ocr" => "ocr",
                "document" => "document",
                _ if e.source.starts_with("desktop") => "ui",
                _ => "page",
            };
            let mut data = json!({"channel":channel,"text":e.summary});
            if let Some(finalized) = meta["final"].as_bool() {
                data["final"] = json!(finalized)
            }
            build(
                &e.event_id,
                "input",
                if matches!(channel, "asr" | "ocr") {
                    "recognizer"
                } else {
                    "capture"
                },
                &s,
                at,
                data,
                vec![],
            )
        }
    };
    if v["kind"] == "observation" {
        match text(meta, "channel") {
            Some("speech_summary") => {
                v["data"]["subject"] = json!("speech");
                v["data"]["channel"] = json!("speech_summary");
            }
            Some("page") => {
                v["data"]["subject"] = json!("page");
                v["data"]["channel"] = json!("page_summary");
            }
            _ => {}
        }
    }
    if v["kind"] != "tool" && (!legacy || meta.get("axis").is_some()) {
        let basis = match meta["basis"].as_str() {
            Some("cue") => "cue",
            Some("audio") => "audio",
            Some("player") => "player",
            _ if v["kind"] == "observation" => "derived",
            _ => "estimated",
        };
        position(
            &mut v,
            axis,
            e.media_position_ms,
            meta["endMs"].as_u64(),
            basis,
        );
    }
    if v["kind"] == "observation" && meta["sampleTimesMs"].is_array() {
        v["time"]["position"]["sampleTimesMs"] = meta["sampleTimesMs"].clone();
    }
    if legacy {
        v["time"]["recordedAtMs"] = json!(e.interpreted_at_ms.unwrap_or(e.observed_at_ms))
    }
    if let Some(ms) = meta["receivedAtMs"].as_u64() {
        v["time"]["receivedAtMs"] = json!(ms)
    }
    v
}

pub(super) fn index(db: &Connection, seq: i64, line: &str) -> rusqlite::Result<()> {
    let raw: Value = serde_json::from_str(line).map_err(|_| rusqlite::Error::InvalidQuery)?;
    if raw["kind"] == "supersede" {
        let Some(id) = text(&raw, "targetEventId") else {
            return Ok(());
        };
        let Some(new) = text(&raw, "supersededBy") else {
            return Ok(());
        };
        // Also accept old callers which wrote a separate supersession marker.
        db.execute("UPDATE memory_records SET replaced_by=?1 WHERE id=?2 AND replaced_by IS NULL
                     AND EXISTS (SELECT 1 FROM memory_records n WHERE n.id=?1 AND n.session=memory_records.session)",params![new,id])?;
        invalidate(db, id, new, seq)?;
        return Ok(());
    }
    let e: StoredEventRecord =
        serde_json::from_value(raw.clone()).map_err(|_| rusqlite::Error::InvalidQuery)?;
    if !valid(&e.event_id) || !valid(&e.session_id) {
        return Ok(());
    }
    let m = &raw["capture"];
    let mut v = project(&e, m, false);
    let id = &e.event_id;
    let s = v["scope"].clone();
    if let Some(old) = text(m, "replaces") {
        if let Some(prev) = get(db, old)? {
            if prev["scope"] != s
                || prev["kind"] != v["kind"]
                || prev["data"]["channel"] != v["data"]["channel"]
            {
                return Err(rusqlite::Error::InvalidQuery);
            }
            v["replaces"] = json!(old);
            db.execute(
                "INSERT OR IGNORE INTO corrections(id,seq,by_id) VALUES(?,?,?)",
                params![old, seq, id],
            )?;
            invalidate(db, old, id, seq)?;
        }
    }
    if v["kind"] == "observation" {
        let refs = trusted_inputs(db, &s, &e.evidence)?;
        if refs.is_empty() {
            // Never invent a frame or promote an ungrounded answer to raw input.
            if let Some(page) = m["page"]
                .as_str()
                .filter(|x| !x.is_empty() && !is_sensitive_memory_text("", x))
            {
                let pid = format!("page-{id}");
                let mut p = build(
                    &pid,
                    "input",
                    "capture",
                    &s,
                    Some(e.observed_at_ms),
                    json!({"channel":"page","text":page}),
                    vec![],
                );
                p["time"] = v["time"].clone();
                put(db, Some(seq), p)?;
                v["refs"] = json!([pid]);
            } else {
                return Ok(());
            }
        } else {
            if m["extract"] == true
                && m["channel"] == "speech_summary"
                && e.status == "observed"
                && refs.len() == e.evidence.len()
            {
                // A model choosing verbatim extraction is not enough. Compare with the
                // authorized source records before assigning a direct basis.
                let mut originals = Vec::new();
                for key in &refs {
                    if let Some(row) = get(db, key)?.filter(|r| r["data"]["channel"] == "caption") {
                        if let Some(t) = row["data"]["text"].as_str() {
                            originals.push(t.trim().to_owned())
                        }
                    }
                }
                if originals.len() == refs.len() && originals.join(" ") == e.summary {
                    v["data"]["basis"] = json!("direct")
                }
            }
            v["refs"] = json!(refs)
        }
        let attrs = raw
            .pointer("/provenance/attributes")
            .and_then(Value::as_array);
        let mut children = Vec::new();
        for (i, a) in attrs.into_iter().flatten().enumerate() {
            let (Some(subject), Some(field)) = (text(a, "entity"), text(a, "field")) else {
                continue;
            };
            let val = &a["value"];
            if !val.is_string() && !val.is_boolean() && !val.is_number() {
                continue;
            }
            let mut fact = v.clone();
            let child = format!("{id}.{i}");
            fact["id"] = json!(child);
            fact["data"] = json!({"subject":subject,"field":field,"value":val,"basis":"inferred","text":e.summary});
            if let Some(fid) =
                text(a, "inputId").filter(|x| v["refs"].as_array().unwrap().iter().any(|f| f == x))
            {
                if let Some(input) = get(db, fid)? {
                    fact["refs"] = json!([fid]);
                    fact["time"] = input["time"].clone();
                    fact["time"]["recordedAtMs"] = v["time"]["recordedAtMs"].clone();
                }
            }
            put(db, Some(seq), fact)?;
            children.push(child);
        }
        if !children.is_empty() {
            v["kind"] = json!("summary");
            v["data"] = json!({"text":e.summary});
            v["refs"] = json!(children);
        }
    }
    if v["kind"] == "tool" {
        if let Some(task) = text(m, "taskId") {
            v["data"]["taskId"] = json!(task);
            let mut step = build(
                &format!("step-{id}"),
                "task",
                "host",
                &s,
                Some(e.observed_at_ms),
                json!({"taskId":task,"state":match v["data"]["outcome"].as_str(){
                    Some("failed"|"rejected")=>"failed",Some("cancelled")=>"cancelled",_=>"done"},
                    "text":v["data"]["tool"]}),
                vec![id.clone()],
            );
            step["time"] = v["time"].clone();
            put(db, Some(seq), v)?;
            return put(db, Some(seq), step);
        }
    }
    put(db, Some(seq), v)
}

// Materialize the first invalidating sequence so historical reads stay reproducible.
fn invalidate(db: &Connection, id: &str, new: &str, seq: i64) -> rusqlite::Result<()> {
    db.execute("WITH RECURSIVE invalid(id) AS (
       VALUES(?1) UNION SELECT e.child FROM memory_edges e JOIN invalid p ON e.parent=p.id
       JOIN memory_records r ON r.id=e.child WHERE json_extract(r.body,'$.kind') IN ('observation','summary')
    ) INSERT OR IGNORE INTO corrections(id,seq,by_id)
      SELECT id,?2,?3 FROM invalid WHERE id<>?3",params![id,seq,new])?;
    Ok(())
}

// Bounded trace for one session event. Never traverse to another thread.
pub(super) fn trace(db: &Connection, sid: &str, id: &str) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = db.prepare_cached(
        "WITH RECURSIVE chain(id,depth) AS (
      SELECT ?1,0 UNION SELECT l.parent,c.depth+1 FROM chain c
      JOIN memory_edges l ON l.child=c.id WHERE c.depth<3
    ) SELECT DISTINCT r.body FROM chain c JOIN memory_records r ON r.id=c.id
      WHERE r.session=?2 AND c.depth>0 AND r.replaced_by IS NULL LIMIT 16",
    )?;
    let rows = stmt.query_map(params![id, sid], |r| r.get::<_, String>(0))?;
    let mut v = Vec::new();
    for row in rows {
        if let Ok(record) = serde_json::from_str::<Value>(&row?) {
            v.push(record)
        }
    }
    Ok(v)
}

pub(super) fn collection(db: &Connection, sid: &str) -> rusqlite::Result<Vec<Value>> {
    let mut stmt = db.prepare("SELECT body FROM memory_records WHERE session=? ORDER BY seq")?;
    let mut rows = stmt.query([sid])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let mut v: Value = serde_json::from_str(&row.get::<_, String>(0)?)
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
        if v["kind"] == "observation" || v["kind"] == "summary" {
            if db.query_row(
                "SELECT EXISTS(SELECT 1 FROM corrections WHERE id=?)",
                [v["id"].as_str()],
                |r| r.get::<_, bool>(0),
            )? {
                continue;
            }
        }
        if !v["data"].is_null() && !is_sensitive_memory_text("", &v["data"].to_string()) {
            if let Some(refs) = v["refs"].as_array_mut() {
                refs.retain(|r| r.is_string());
            }
            out.push(v)
        }
    }
    // Lazy projection for untouched pre-format sessions. Never invent an
    // observation source when the legacy writer did not assign a usable ID.
    let mut old = db.prepare(
        "SELECT e.body FROM events e JOIN timeline t ON e.seq=t.seq
       WHERE NOT EXISTS(SELECT 1 FROM memory_records m WHERE m.id=t.id)
         AND NOT EXISTS(SELECT 1 FROM corrections c WHERE c.id=t.id) ORDER BY e.seq",
    )?;
    let rows = old.query_map([], |row| row.get::<_, String>(0))?;
    for row in rows {
        let Ok(e) = serde_json::from_str::<StoredEventRecord>(&row?) else {
            continue;
        };
        if e.session_id != sid
            || !valid(&e.event_id)
            || is_sensitive_memory_text(&e.app_or_url, &e.summary)
        {
            continue;
        }
        let mut v = project(&e, &Value::Null, true);
        if let Some(ids) = v["refs"].as_array_mut() {
            let mut seen = std::collections::HashSet::new();
            ids.retain(|x| {
                x.as_str().is_some_and(|s| {
                    valid(s) && seen.insert(s.to_owned()) && !is_sensitive_memory_text("", s)
                })
            });
        }
        if v["kind"] == "observation" && v["refs"].as_array().is_none_or(Vec::is_empty) {
            continue;
        }
        out.push(v);
    }
    out.sort_by_key(|r| r["time"]["recordedAtMs"].as_u64());
    Ok(out)
}
