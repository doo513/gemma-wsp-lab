//! Chat threads and explicitly curated cross-thread memories. Media stays in
//! MemoryStore (independent retention); no JPEG, PCM or model request bodies here.
use crate::{
    app_audio::current_unix_ms as now,
    memory_store::{is_sensitive_memory_text as blocked, MemoryStore},
};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::{path::Path, sync::Mutex};
use tauri::State;

pub struct Journal(Mutex<Connection>);

fn safe(s: &str) -> bool {
    !s.trim().is_empty() && !blocked("", s)
}
fn clipped(s: &str, n: usize) -> String {
    s.chars().take(n).collect()
}

impl Journal {
    pub fn open(dir: &Path) -> rusqlite::Result<Self> {
        std::fs::create_dir_all(dir).ok();
        let mut db = Connection::open(dir.join("library.sqlite3"))?;
        db.busy_timeout(std::time::Duration::from_secs(2))?;
        db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA secure_delete=ON;
        CREATE TABLE IF NOT EXISTS threads(id TEXT PRIMARY KEY,title TEXT,updated INTEGER,active INTEGER);
        CREATE UNIQUE INDEX IF NOT EXISTS active_thread ON threads(active) WHERE active=1;
        CREATE TABLE IF NOT EXISTS messages(seq INTEGER PRIMARY KEY,thread TEXT REFERENCES threads(id) ON DELETE CASCADE,mid TEXT UNIQUE,at INTEGER,role TEXT,body TEXT,origin TEXT,run TEXT,detail TEXT);
        CREATE INDEX IF NOT EXISTS by_thread ON messages(thread,seq);
        CREATE TABLE IF NOT EXISTS memories(id INTEGER PRIMARY KEY AUTOINCREMENT,body TEXT UNIQUE,at INTEGER,origin TEXT,approved INTEGER,version INTEGER DEFAULT 1);
        CREATE TABLE IF NOT EXISTS note_links(mid INTEGER PRIMARY KEY REFERENCES memories(id) ON DELETE CASCADE, message_id TEXT REFERENCES messages(mid) ON DELETE SET NULL);
        CREATE TABLE IF NOT EXISTS memory_log(seq INTEGER PRIMARY KEY,mid INTEGER,op TEXT,at INTEGER);
        ")?;
        let count: i64 = db.query_row("SELECT count(*) FROM threads", [], |r| r.get(0))?;
        if count == 0 {
            let tx = db.transaction()?;
            // One-time import. The legacy file remains untouched.
            let old: Vec<Value> = std::fs::read(dir.join("chat-history-v2.json"))
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or_default();
            if !old.is_empty() {
                tx.execute(
                    "INSERT INTO threads VALUES('legacy','이전 대화 · 0.2',?,0)",
                    [now()],
                )?;
                for (i, m) in old.iter().enumerate() {
                    let body = m["content"].as_str().unwrap_or_default();
                    let role = m["role"].as_str().unwrap_or_default();
                    if matches!(role, "user" | "assistant") && safe(body) {
                        tx.execute("INSERT INTO messages(thread,mid,at,role,body,origin,run,detail) VALUES('legacy',?,0,?,?,'legacy','','')",params![format!("legacy-{i}"),role,body])?;
                    }
                }
            }
            Self::create(&tx)?;
            tx.commit()?;
        }
        Ok(Self(Mutex::new(db)))
    }
    fn create(db: &Connection) -> rusqlite::Result<()> {
        db.execute("UPDATE threads SET active=0 WHERE active=1", [])?;
        db.execute(
            "INSERT INTO threads VALUES('chat-'||lower(hex(randomblob(12))),'새 대화',?,1)",
            [now()],
        )?;
        Ok(())
    }
    pub fn notes(&self, query: &str) -> Vec<String> {
        let db = self.0.lock().unwrap();
        let Ok(mut stmt) =
            db.prepare("SELECT body FROM memories WHERE approved=1 ORDER BY at DESC,id DESC")
        else {
            return vec![];
        };
        let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) else {
            return vec![];
        };
        let q = query.to_lowercase();
        let mut v: Vec<_> = rows.flatten().filter(|s| safe(s)).collect();
        v.sort_by_key(|s| {
            std::cmp::Reverse(
                q.split_whitespace()
                    .filter(|w| w.chars().count() > 1 && s.to_lowercase().contains(w))
                    .count(),
            )
        });
        v.into_iter().take(5).map(|s| clipped(&s, 140)).collect()
    }
    pub fn past_chat(&self, id: &str, query: &str, cutoff: u64) -> Value {
        let db = self.0.lock().unwrap();
        let data = Self::messages(&db, id, cutoff).unwrap_or_default();
        let q = query.trim().to_lowercase();
        let mut found: Vec<_> = data
            .iter()
            .enumerate()
            .rev()
            .filter(|(_, m)| {
                let body = m["content"].as_str().unwrap_or("").to_lowercase();
                q.is_empty() || q.split_whitespace().any(|w| body.contains(w))
            })
            .take(4)
            .map(|(i, _)| i)
            .flat_map(|i| i.saturating_sub(1)..=(i + 1).min(data.len() - 1))
            .collect();
        found.sort();
        found.dedup();
        let hits:Vec<_>=found.iter().map(|&i|json!({"id":data[i]["id"],"role":data[i]["role"],"at":data[i]["at"],"text":clipped(data[i]["content"].as_str().unwrap_or(""),180)})).collect();
        json!({"found":!hits.is_empty(),"messages":hits,"kind":"conversation"})
    }
    fn messages(db: &Connection, id: &str, until: u64) -> rusqlite::Result<Vec<Value>> {
        let mut stmt=db.prepare("SELECT mid,at,role,body,origin,run,detail FROM messages WHERE thread=? AND at<=? ORDER BY seq")?;
        let rows=stmt.query_map(params![id,until],|r|{
            let origin:String=r.get(4)?;
            Ok(json!({"id":r.get::<_,String>(0)?,"at":r.get::<_,u64>(1)?,"role":r.get::<_,String>(2)?,"content":r.get::<_,String>(3)?,"proactive":origin=="proactive","origin":origin,"run":r.get::<_,String>(5)?,"detail":r.get::<_,String>(6)?}))
        })?;
        rows.collect()
    }
    pub fn candidate_input(&self, sid: &str, mid: &str) -> Option<String> {
        let db = self.0.lock().unwrap();
        let s:String=db.query_row("SELECT body FROM messages WHERE mid=? AND thread=? AND role='user' AND origin='chat' AND thread IN (SELECT id FROM threads WHERE active=1)",params![mid,sid],|r|r.get(0)).ok()?;
        (safe(&s) && s.chars().count() <= 1200 && !s.starts_with("[민감한 내용")).then_some(s)
    }
    pub fn propose(&self, sid: &str, mid: &str, excerpt: &str) -> Result<bool, String> {
        if !safe(excerpt) || excerpt.chars().count() > 240 || excerpt.chars().count() < 4 {
            return Ok(false);
        }
        let mut db = self.0.lock().unwrap();
        let tx = db.transaction().map_err(|e| e.to_string())?;
        // Only allow verbatim, still-existing, user-authored evidence. A model
        // cannot turn its own guesses, a quote from a video or a study turn into preferences.
        let count = tx
            .execute(
                "INSERT OR IGNORE INTO memories(body,at,origin,approved)
            SELECT ?1,?2,'자동 제안 · 승인 필요',0 FROM messages WHERE thread=?3 AND mid=?4
            AND thread IN (SELECT id FROM threads WHERE active=1)
            AND role='user' AND origin='chat' AND instr(body,?1)>0",
                params![excerpt, now(), sid, mid],
            )
            .map_err(|e| e.to_string())?;
        if count > 0 {
            let id = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO memory_log(mid,op,at) VALUES(?,'candidate',?)",
                params![id, now()],
            )
            .map_err(|e| e.to_string())?;
            tx.execute(
                "INSERT INTO note_links(mid,message_id) VALUES(?,?)",
                params![id, mid],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(count > 0)
    }
    fn execute(&self, op: &str, data: &Value) -> Result<Value, String> {
        let mut db = self.0.lock().unwrap();
        let id = data["id"].as_str().unwrap_or_default();
        let text = data["text"].as_str().unwrap_or("").trim();
        let mid = data["mid"].as_i64().unwrap_or(-1);
        let tx = db.transaction().map_err(|e| e.to_string())?;
        let current: String = tx
            .query_row("SELECT id FROM threads WHERE active=1", [], |r| r.get(0))
            .map_err(|e| e.to_string())?;
        if matches!(op, "append" | "clear" | "rename") && id != current {
            return Err("대화가 변경되었습니다.".into());
        }
        let task = || -> rusqlite::Result<Value> {
            match op {
                "new" => Self::create(&tx)?,
                "select" => {
                    tx.execute("UPDATE threads SET active=0 WHERE active=1", [])?;
                    if tx.execute("UPDATE threads SET active=1 WHERE id=?", [id])? == 0 {
                        return Err(rusqlite::Error::QueryReturnedNoRows);
                    }
                }
                "clear" => {
                    tx.execute("DELETE FROM memories WHERE approved=0 AND id IN (SELECT note_links.mid FROM note_links JOIN messages ON messages.mid=note_links.message_id WHERE thread=?)",[id])?;
                    tx.execute("DELETE FROM messages WHERE thread=?", [id])?;
                    tx.execute("UPDATE threads SET title='새 대화' WHERE id=?", [id])?;
                }
                "rename" if safe(text) => {
                    tx.execute(
                        "UPDATE threads SET title=? WHERE id=?",
                        params![clipped(text, 60), id],
                    )?;
                }
                "append" => {
                    for m in data["items"].as_array().into_iter().flatten() {
                        let role = m["role"].as_str().unwrap_or("");
                        let content = m["content"].as_str().unwrap_or("");
                        let uid = m["id"].as_str().unwrap_or("");
                        if uid.is_empty() || !matches!(role, "user" | "assistant") {
                            continue;
                        }
                        let content = if safe(content) {
                            content
                        } else {
                            "[민감한 내용 저장 생략]"
                        };
                        let origin = match m["origin"].as_str() {
                            Some("proactive") => "proactive",
                            Some("study") => "study",
                            _ => "chat",
                        };
                        let detail = m["detail"].as_str().filter(|d| safe(d)).unwrap_or("");
                        let added=tx.execute("INSERT OR IGNORE INTO messages(thread,mid,at,role,body,origin,run,detail) VALUES(?,?,?,?,?,?,?,?)",
                            params![id,uid,m["at"].as_u64().unwrap_or_else(now),role,content,origin,m["run"].as_str().unwrap_or(""),clipped(detail,4096)])?;
                        if added > 0 {
                            tx.execute("UPDATE threads SET updated=?, title=CASE WHEN title='새 대화' AND ?='user' THEN ? ELSE title END WHERE id=?",params![now(),role,clipped(content,36),id])?;
                        }
                    }
                    return Ok(Value::Null);
                }
                "note" | "candidate" if safe(text) && text.chars().count() <= 400 => {
                    let approved = op == "note";
                    let origin = if approved {
                        "직접 입력"
                    } else {
                        "사용자 대화에서 선택"
                    };
                    if tx.execute(
                        "INSERT OR IGNORE INTO memories(body,at,origin,approved) VALUES(?,?,?,?)",
                        params![text, now(), origin, approved],
                    )? > 0
                    {
                        let key = tx.last_insert_rowid();
                        tx.execute(
                            "INSERT INTO memory_log(mid,op,at) VALUES(?,?,?)",
                            params![key, op, now()],
                        )?;
                    }
                }
                "forget" | "approve" | "edit" => {
                    let n = match op {
                        "forget" => tx.execute("DELETE FROM memories WHERE id=?", [mid])?,
                        "approve" => tx.execute(
                            "UPDATE memories SET approved=1,at=? WHERE id=?",
                            params![now(), mid],
                        )?,
                        _ if safe(text) && text.chars().count() <= 400 => tx.execute(
                            "UPDATE memories SET body=?,version=version+1,at=? WHERE id=?",
                            params![text, now(), mid],
                        )?,
                        _ => return Err(rusqlite::Error::InvalidQuery),
                    };
                    if n > 0 {
                        tx.execute(
                            "INSERT INTO memory_log(mid,op,at) VALUES(?,?,?)",
                            params![mid, op, now()],
                        )?;
                    }
                }
                "open" | "list" => {}
                _ => return Err(rusqlite::Error::InvalidQuery),
            }
            let active: String =
                tx.query_row("SELECT id FROM threads WHERE active=1", [], |r| r.get(0))?;
            let mut a=tx.prepare("SELECT id,title,updated,(SELECT count(*) FROM messages WHERE thread=threads.id) FROM threads ORDER BY updated DESC,rowid DESC")?;
            let threads=a.query_map([],|r|Ok(json!({"id":r.get::<_,String>(0)?,"title":r.get::<_,String>(1)?,"updated":r.get::<_,u64>(2)?,"count":r.get::<_,i64>(3)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
            let mut b = tx.prepare(
                "SELECT id,body,at,origin,approved,version FROM memories ORDER BY at DESC,id DESC",
            )?;
            let notes=b.query_map([],|r|Ok(json!({"id":r.get::<_,i64>(0)?,"text":r.get::<_,String>(1)?,"at":r.get::<_,u64>(2)?,"origin":r.get::<_,String>(3)?,"approved":r.get::<_,bool>(4)?,"version":r.get::<_,u32>(5)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
            let mut c =
                tx.prepare("SELECT mid,op,at FROM memory_log ORDER BY seq DESC LIMIT 100")?;
            let log=c.query_map([],|r|Ok(json!({"mid":r.get::<_,i64>(0)?,"op":r.get::<_,String>(1)?,"at":r.get::<_,u64>(2)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(
                json!({"id":active,"threads":threads,"notes":notes,"log":log,"messages":Self::messages(&tx,&active,i64::MAX as u64)?}),
            )
        };
        let result = task().map_err(|e| {
            if matches!(e, rusqlite::Error::InvalidQuery) {
                "내용이 비어 있거나 민감한 정보가 포함되어 있습니다.".to_string()
            } else {
                e.to_string()
            }
        })?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(result)
    }
}

#[tauri::command]
pub fn library(
    journal: State<'_, Journal>,
    memory: State<'_, MemoryStore>,
    op: String,
    data: Value,
) -> Result<Value, String> {
    let mut out = journal.execute(&op, &data)?;
    if matches!(op.as_str(), "open" | "select" | "new") {
        let sid = out["id"].as_str().unwrap();
        let restored = memory.activate(sid)?;
        out["restored"] = json!(restored);
    }
    if op == "list" {
        out["events"] = json!(memory.visible_log())
    }
    Ok(out)
}

#[cfg(test)]
mod performance;

#[cfg(test)]
mod tests {
    use super::*;
    fn temp_dir(label: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "airi-notebook-{}-{}-{}",
            label,
            std::process::id(),
            now()
        ))
    }
    #[test]
    fn threads_have_private_history_and_shared_approved_notes() {
        let dir = temp_dir("history");
        let j = Journal::open(&dir).unwrap();
        let first = j.execute("open", &json!({})).unwrap()["id"].clone();
        let body = json!({"id":first,"items":[{"id":"q1","role":"user","content":"대화 1"},{"id":"a1","role":"assistant","content":"첫 응답","detail":"도구 결과"}]});
        j.execute("append", &body).unwrap();
        j.execute("append", &body).unwrap();
        let n = j
            .execute("candidate", &json!({"text":"구간을 표시해 줘"}))
            .unwrap();
        let id = &n["notes"][0]["id"];
        assert!(j.notes("").is_empty());
        assert!(!j
            .propose(first.as_str().unwrap(), "q1", "없던 발언")
            .unwrap());
        assert!(!j.propose(first.as_str().unwrap(), "a1", "첫 응답").unwrap());
        j.execute("approve", &json!({"mid":id})).unwrap();
        let second = j.execute("new", &json!({})).unwrap();
        assert_ne!(first, second["id"]);
        assert_eq!(second["messages"], json!([]));
        assert_eq!(j.notes(""), vec!["구간을 표시해 줘"]);
        assert!(j.execute("append", &body).is_err());
        assert!(j.execute("select", &json!({"id":"missing"})).is_err());
        drop(j);
        let j = Journal::open(&dir).unwrap();
        assert_eq!(j.execute("open", &json!({})).unwrap()["id"], second["id"]);
        let h = j.execute("select", &json!({"id":first})).unwrap();
        assert_eq!(h["messages"].as_array().unwrap().len(), 2);
        assert_eq!(h["messages"][1]["detail"], "도구 결과");
        j.execute("edit", &json!({"mid":id,"text":"짧게"})).unwrap();
        assert_eq!(j.notes(""), vec!["짧게"]);
        j.execute("forget", &json!({"mid":id})).unwrap();
        assert!(j.notes("").is_empty());
        assert!(j
            .execute("note", &json!({"text":"4111 1111 1111 1111"}))
            .is_err());
    }
    #[test]
    fn unapproved_auto_notes_are_literal_and_follow_their_source() {
        let j = Journal::open(&temp_dir("candidate")).unwrap();
        let id = j.execute("open", &json!({})).unwrap()["id"].clone();
        let sid = id.as_str().unwrap();
        j.execute(
            "append",
            &json!({"id":id,"items":[
                {"id":"user1","role":"user","content":"답변은 간단하게 부탁해"},
                {"id":"assistant1","role":"assistant","content":"답변은 간단하게 부탁해"},
                {"id":"study1","role":"user","origin":"study","content":"이전 기록을 찾아줘"}
            ]}),
        )
        .unwrap();
        assert!(j.candidate_input(sid, "study1").is_none());
        assert!(j.candidate_input(sid, "assistant1").is_none());
        assert!(j.propose(sid, "user1", "답변은 간단하게").unwrap());
        assert!(!j.propose(sid, "user1", "답변은 간단하게").unwrap());
        assert!(j.notes("답변").is_empty());
        let cleared = j.execute("clear", &json!({"id":id})).unwrap();
        assert_eq!(cleared["notes"], json!([]));
        assert!(!j.propose(sid, "user1", "답변은 간단하게").unwrap());
    }
    #[test]
    fn scoped_speech_is_separate_from_screen_and_reconnect() {
        let store = MemoryStore::new(temp_dir("runs"));
        store.activate("chat-1").unwrap();
        let scope = crate::companion::Scope {
            session: "chat-1".to_string(),
            media_key: "video:a".to_string(),
            episode: "run-current".to_string(),
            generation: 1,
            position_ms: Some(1040000),
            time_refs: vec![1023000, 1035000],
            ..Default::default()
        };
        for (i, (run, gen, ms, event)) in [
            ("old", 1, 1023000, "asr"),
            ("current", 2, 1024000, "caption"),
            ("current", 1, 615000, "observation"),
            ("current", 1, 1026000, "asr"),
            ("current", 1, 1032000, "asr"),
            ("current", 1, 1100000, "asr"),
        ]
        .into_iter()
        .enumerate()
        {
            let rec=serde_json::from_value(json!({"eventId":format!("e{i}"),"sessionId":"chat-1","appOrUrl":format!("video:a#run-{run}"),"source":"media","playbackGen":gen,"mediaPositionMs":ms,"observedAtMs":now(),"eventType":event,"summary":format!("실험 {i}")})).unwrap();
            assert!(store.append_event(rec));
        }
        store.activate("chat-2").unwrap();
        assert!(store.visible_log().is_empty());
        store.activate("chat-1").unwrap();
        let view = store.read_view(&scope);
        let r = view.retrieve("speech", "다른 단어", scope.range(), 10);
        assert_eq!(r["evidence"].as_array().unwrap().len(), 2);
        assert_eq!(r["evidence"][0]["at"], "17:06");
        assert_eq!(r["evidence"][1]["at"], "17:12");
        let data = view.window_evidence(scope.range().unwrap());
        assert_eq!(data["screenSummaries"]["found"], false);
        assert_eq!(data["speech"]["evidence"].as_array().unwrap().len(), 2);
        assert!(!scope.allows_frame(Some(615000), now(), 1));
        assert!(!scope.allows_frame(Some(1026000), now(), 2));
        assert!(scope.allows_frame(Some(1026000), now(), 1));
        let runtime = crate::companion::Runtime::default();
        let job = runtime.dialogue(&scope, true, false, false).unwrap();
        assert!(job.provider("query_memory").is_some());
        assert!(job.provider("recall_memory").is_none());
        assert!(job.provider("zoom_current_frame").is_none());
        assert!(runtime
            .dialogue(&scope, true, false, true)
            .unwrap()
            .provider("recall_memory")
            .is_some());
        assert_eq!(
            view.retrieve("observation", "", scope.range(), 7)["found"],
            false
        );
    }
}
