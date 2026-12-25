//! Chat threads and explicitly curated cross-thread memories. Media stays in
//! MemoryStore (independent retention); no JPEG, PCM or model request bodies here.
use crate::memory_store::records;
use crate::{
    app_audio::current_unix_ms as now,
    memory_store::{is_sensitive_memory_text as blocked, MemoryStore},
};
use rusqlite::{params, Connection, OptionalExtension};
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

// Redact individual payloads before serialising, never cut a JSON document
// inside a string. Only typed, generated identifiers may bypass text checks.
fn bounded_detail(raw: &str) -> String {
    let Ok(mut v) = serde_json::from_str::<Value>(raw) else {
        return if safe(raw) {
            clipped(raw, 4096)
        } else {
            String::new()
        };
    };
    if !v.is_object() {
        return String::new();
    }
    fn redact(v: &mut Value, key: &str) {
        match v {
            Value::Object(o) => {
                o.retain(|k, _| safe(k));
                for (k, field) in o {
                    redact(field, k)
                }
            }
            Value::Array(rows) => {
                for item in rows {
                    redact(item, key)
                }
            }
            Value::String(s)
                if !matches!(key, "id" | "근거") || !crate::memory_store::host_id(s) =>
            {
                if !safe(s) {
                    *v = Value::Null
                }
            }
            Value::Number(n) if blocked("", &n.to_string()) => *v = Value::Null,
            _ => {}
        }
    }
    redact(&mut v, "");
    let compact = v.to_string();
    if compact.chars().count() <= 4096 {
        return compact;
    }
    v["축약"] = json!(true);
    for tool in v["도구"].as_array_mut().into_iter().flatten() {
        if let Some(a) = tool["근거"].as_array_mut() {
            a.truncate(6)
        }
        if let Some(o) = tool.as_object_mut() {
            o.remove("결과");
        }
    }
    if let Some(a) = v
        .pointer_mut("/근거확인/used")
        .and_then(Value::as_array_mut)
    {
        a.truncate(4)
    }
    let compact = v.to_string();
    if compact.chars().count() <= 4096 {
        return compact;
    }
    let steps=v["도구"].as_array().into_iter().flatten().take(4).map(|t|{
        json!({"이름":clipped(t["이름"].as_str().unwrap_or(""),64),"실행":t["실행"].as_bool(),"상태":clipped(t["상태"].as_str().unwrap_or(""),30)})
    }).collect::<Vec<_>>();
    json!({"축약":true,"도구":steps}).to_string()
}

// Log the decision in the same transaction that changes recall eligibility.
// A manual note cites its explicit user action in memory_log.
fn journal_note(tx: &Connection, sid: &str, mid: i64, op: &str) -> rusqlite::Result<()> {
    let log: i64 = tx.query_row("SELECT max(seq) FROM memory_log WHERE mid=?", [mid], |r| {
        r.get(0)
    })?;
    let key = format!("note-{mid}");
    let id = format!("{key}.{log}");
    let previous: Option<String> = tx
        .query_row(
            "SELECT id FROM memory_records WHERE id GLOB ? ORDER BY seq DESC LIMIT 1",
            [format!("{key}.*")],
            |r| r.get(0),
        )
        .optional()?;
    let mut data = json!({"key":key,"decision":"revoked"});
    let mut refs = vec![format!("decision-{log}")];
    if op == "forget" {
        // Forget purges all historical values, even in derived records.
        tx.execute(
            "DELETE FROM memory_records WHERE id GLOB ?",
            [format!("{key}.*")],
        )?;
    } else {
        let (value,approved,source):(String,bool,Option<String>)=tx.query_row(
            "SELECT m.body,m.approved,l.message_id FROM memories m LEFT JOIN note_links l ON m.id=l.mid WHERE m.id=?",
            [mid],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?)))?;
        data["decision"] = json!(if approved { "approved" } else { "candidate" });
        data["value"] = json!(value);
        if let Some(s) = source {
            refs.push(s);
        }
    }
    let owner = if let Some(old) = previous.as_ref().filter(|_| op != "forget") {
        records::get(tx, old)?.and_then(|v| v["scope"]["sessionId"].as_str().map(str::to_owned))
    } else {
        None
    };
    let mut record = records::build(
        &id,
        "note",
        "host",
        &json!({"sessionId":owner.as_deref().unwrap_or(sid)}),
        Some(now()),
        data,
        refs,
    );
    if let Some(old) = previous.filter(|_| op != "forget") {
        record["replaces"] = json!(old);
    }
    records::put(tx, None, record)
}

fn write_message(
    tx: &Connection,
    sid: &str,
    m: &Value,
    body: &str,
    seq: i64,
) -> rusqlite::Result<()> {
    let Some(id) = m["id"].as_str().filter(|id| records::valid(id)) else {
        return Ok(());
    };
    let role = m["role"].as_str().unwrap_or("user");
    let turn = m["turnId"]
        .as_str()
        .filter(|s| records::valid(s))
        .unwrap_or(id);
    let refs = if role == "assistant" {
        m["refs"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| {
                v.as_str()
                    .filter(|s| records::valid(s) && s.starts_with("evt-"))
                    .map(str::to_owned)
            })
            .take(16)
            .collect()
    } else {
        vec![]
    };
    let record = records::build(
        id,
        "message",
        role,
        &json!({"sessionId":sid}),
        m["at"].as_u64(),
        json!({"turnId":turn,"text":body}),
        refs,
    );
    records::put(tx, Some(seq), record)
}

fn remove_thread_records(tx: &Connection, sid: &str) -> rusqlite::Result<()> {
    tx.execute(
        "DELETE FROM memory_records WHERE session=? AND json_extract(body,'$.kind')='message'",
        [sid],
    )?;
    tx.execute("DELETE FROM memory_records WHERE json_extract(body,'$.kind')='note'
        AND json_extract(body,'$.data.key') IN (SELECT 'note-'||m.id FROM memories m
        JOIN note_links l ON m.id=l.mid JOIN messages x ON l.message_id=x.mid WHERE m.approved=0 AND x.thread=?)",[sid])?;
    Ok(())
}

impl Journal {
    pub fn open(dir: &Path) -> rusqlite::Result<Self> {
        std::fs::create_dir_all(dir).ok();
        let mut db = Connection::open(dir.join("library.sqlite3"))?;
        db.busy_timeout(std::time::Duration::from_secs(2))?;
        db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA secure_delete=ON; PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;
        CREATE TABLE IF NOT EXISTS threads(id TEXT PRIMARY KEY,title TEXT,updated INTEGER,active INTEGER);
        CREATE UNIQUE INDEX IF NOT EXISTS active_thread ON threads(active) WHERE active=1;
        CREATE TABLE IF NOT EXISTS messages(seq INTEGER PRIMARY KEY,thread TEXT REFERENCES threads(id) ON DELETE CASCADE,mid TEXT UNIQUE,at INTEGER,role TEXT,body TEXT,origin TEXT,run TEXT,detail TEXT);
        CREATE INDEX IF NOT EXISTS by_thread ON messages(thread,seq);
        CREATE TABLE IF NOT EXISTS memories(id INTEGER PRIMARY KEY AUTOINCREMENT,body TEXT UNIQUE,at INTEGER,origin TEXT,approved INTEGER,version INTEGER DEFAULT 1);
        CREATE TABLE IF NOT EXISTS note_links(mid INTEGER PRIMARY KEY REFERENCES memories(id) ON DELETE CASCADE, message_id TEXT REFERENCES messages(mid) ON DELETE SET NULL);
        CREATE INDEX IF NOT EXISTS recent_threads ON threads(updated DESC,id);
        CREATE INDEX IF NOT EXISTS approved_memories ON memories(approved,at DESC,id DESC);
        CREATE TABLE IF NOT EXISTS memory_log(seq INTEGER PRIMARY KEY,mid INTEGER,op TEXT,at INTEGER);
        ")?;
        records::install(&db)?;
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
        // External-content FTS indexes text only, never the large tool payloads.
        let tx = db.transaction()?;
        let version: i32 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        tx.execute_batch("CREATE VIRTUAL TABLE IF NOT EXISTS chat_fts USING fts5(body,content='messages',content_rowid='seq',tokenize='trigram');
            CREATE TRIGGER IF NOT EXISTS chat_added AFTER INSERT ON messages BEGIN
            INSERT INTO chat_fts(rowid,body) VALUES(new.seq,new.body); END;
            CREATE TRIGGER IF NOT EXISTS chat_removed AFTER DELETE ON messages BEGIN
            INSERT INTO chat_fts(chat_fts,rowid,body) VALUES('delete',old.seq,old.body); END;")?;
        if version == 0 {
            tx.execute_batch(
                "INSERT INTO chat_fts(chat_fts) VALUES('rebuild');PRAGMA user_version=1;",
            )?
        }
        tx.commit()?;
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
    fn export_records(&self, sid: &str, section: &str) -> Result<Vec<Value>, String> {
        let db = self.0.lock().unwrap();
        let read = || -> rusqlite::Result<Vec<Value>> {
            if !db.query_row(
                "SELECT EXISTS(SELECT 1 FROM threads WHERE id=? AND active=1)",
                [sid],
                |r| r.get::<_, bool>(0),
            )? {
                return Err(rusqlite::Error::QueryReturnedNoRows);
            }
            let mut out = Vec::new();
            if section == "messages" {
                let mut stmt = db
                    .prepare("SELECT mid,at,role,body FROM messages WHERE thread=? ORDER BY seq")?;
                let mut rows = stmt.query([sid])?;
                while let Some(row) = rows.next()? {
                    let id: String = row.get(0)?;
                    let value: String = row.get(3)?;
                    if !safe(&value) || !records::valid(&id) {
                        continue;
                    }
                    if let Some(v) = records::get(&db, &id)? {
                        out.push(v)
                    } else {
                        let time: u64 = row.get(1)?;
                        let mut v = records::build(
                            &id,
                            "message",
                            &row.get::<_, String>(2)?,
                            &json!({"sessionId":sid}),
                            (time != 0).then_some(time),
                            json!({"turnId":id,"text":value}),
                            vec![],
                        );
                        v["time"]["recordedAtMs"] = json!(time);
                        out.push(v)
                    }
                }
            } else if section == "notes" {
                let mut stmt =
                    db.prepare("SELECT id,body,at FROM memories WHERE approved=1 ORDER BY at,id")?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    let k = format!("note-{}", row.get::<_, i64>(0)?);
                    let value: String = row.get(1)?;
                    if !safe(&value) {
                        continue;
                    }
                    let id:Option<String>=db.query_row("SELECT id FROM memory_records WHERE id GLOB ? AND replaced_by IS NULL ORDER BY seq DESC LIMIT 1",
                        [format!("{k}.*")],|r|r.get(0)).optional()?;
                    if let Some(id) = id {
                        if let Some(v) = records::get(&db, &id)? {
                            out.push(v)
                        }
                    } else {
                        let at: u64 = row.get(2)?;
                        let mut v = records::build(
                            &k,
                            "note",
                            "host",
                            &json!({"sessionId":"legacy"}),
                            Some(at),
                            json!({"key":k,"value":value,"decision":"approved"}),
                            vec![format!("legacy-{k}")],
                        );
                        v["time"]["recordedAtMs"] = json!(at);
                        out.push(v)
                    }
                }
            }
            Ok(out)
        };
        read().map_err(|e| e.to_string())
    }
    pub fn has_approved(&self) -> bool {
        self.0
            .lock()
            .unwrap()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM memories WHERE approved=1)",
                [],
                |r| r.get(0),
            )
            .unwrap_or(false)
    }
    pub fn notes(&self, query: &str) -> Vec<String> {
        let db = self.0.lock().unwrap();
        let lower = query.trim().to_lowercase();
        let terms: Vec<_> = lower
            .split_whitespace()
            .filter(|w| w.chars().count() > 1)
            .take(12)
            .collect();
        if !lower.is_empty() && terms.is_empty() {
            return vec![];
        }
        let mut stmt=match db.prepare_cached("SELECT body FROM memories WHERE approved=1
            AND (json_array_length(?1)=0 OR EXISTS(SELECT 1 FROM json_each(?1) WHERE instr(lower(memories.body),value)>0))
            ORDER BY (SELECT count(*) FROM json_each(?1) WHERE instr(lower(memories.body),value)>0) DESC, at DESC,id DESC LIMIT 5"){
            Ok(s)=>s,Err(_)=>return vec![]
        };
        let Ok(rows) = stmt.query_map([json!(terms).to_string()], |r| r.get::<_, String>(0)) else {
            return vec![];
        };
        rows.flatten()
            .filter(|s| safe(s))
            .map(|v| clipped(&v, 140))
            .collect()
    }
    pub fn past_chat(&self, id: &str, query: &str, cutoff: u64) -> Value {
        let db = self.0.lock().unwrap();
        let read = || -> rusqlite::Result<Vec<Value>> {
            let lower = query.to_lowercase();
            let terms: Vec<_> = lower.split_whitespace().take(8).collect();
            let needle = terms
                .iter()
                .map(|w| format!("\"{}\"", w.replace('"', "\"\"")))
                .collect::<Vec<_>>()
                .join(" OR ");
            let (condition, value) = if terms.is_empty() {
                ("?3='' ", String::new())
            } else if terms.iter().any(|w| w.chars().count() < 3) {
                (
                    "EXISTS(SELECT 1 FROM json_each(?3) WHERE instr(lower(body),value)>0)",
                    json!(terms).to_string(),
                )
            } else {
                (
                    "seq IN(SELECT rowid FROM chat_fts WHERE chat_fts MATCH ?3)",
                    needle,
                )
            };
            let sql=format!("WITH matches AS (SELECT seq FROM messages WHERE thread=?1 AND at<=?2 AND {condition} ORDER BY seq DESC LIMIT 4),
              nearby AS (SELECT seq FROM matches UNION SELECT (SELECT max(m.seq) FROM messages m WHERE thread=?1 AND m.seq<x.seq AND m.at<=?2) FROM matches x
               UNION SELECT (SELECT min(m.seq) FROM messages m WHERE thread=?1 AND m.seq>x.seq AND m.at<=?2) FROM matches x)
              SELECT mid,role,at,substr(body,1,220) FROM messages WHERE seq IN nearby AND thread=?1 AND at<=?2 ORDER BY seq");
            let mut stmt = db.prepare_cached(&sql)?;
            let rows=stmt.query_map(params![id,cutoff.min(i64::MAX as u64),value],|r|
                Ok(json!({"id":r.get::<_,String>(0)?,"role":r.get::<_,String>(1)?,"at":r.get::<_,u64>(2)?,"text":r.get::<_,String>(3)?})))?;
            rows.collect()
        };
        match read() {
            Ok(hits) => {
                // Always identify which exchange actually opened this thread,
                // separate from matches and neighbours of the search term.
                let opening=(||->rusqlite::Result<Vec<Value>>{
                    let mut q=db.prepare_cached("SELECT mid,role,at,substr(body,1,220) FROM messages
                        WHERE thread=?1 AND at<=?2 AND role IN ('user','assistant') AND origin!='proactive'
                        ORDER BY seq LIMIT 2")?;
                    let rows=q.query_map(params![id,cutoff.min(i64::MAX as u64)],|r|
                        Ok(json!({"id":r.get::<_,String>(0)?,"role":r.get::<_,String>(1)?,"at":r.get::<_,u64>(2)?,"text":r.get::<_,String>(3)?,"ordinal":"opening"})))?;
                    rows.collect()
                })().unwrap_or_default();
                let matched = !hits.is_empty();
                let mut all = opening;
                for v in hits {
                    if !all.iter().any(|s| s["id"] == v["id"]) {
                        all.push(v)
                    }
                }
                json!({"found":!all.is_empty(),"matched":matched,"messages":all,"kind":"conversation",
                  "status":if matched{"ok"}else if all.is_empty(){"no_match"}else{"partial"}})
            }
            Err(_) => json!({"found":false,"error":"대화 조회 실패"}),
        }
    }
    fn messages(db: &Connection, id: &str, before: i64) -> rusqlite::Result<Vec<Value>> {
        let mut stmt=db.prepare_cached("SELECT mid,at,role,body,origin,run,detail!='',seq FROM messages WHERE thread=?1 AND seq<?2 ORDER BY seq DESC LIMIT 81")?;
        let rows=stmt.query_map(params![id,before],|r|{
            let origin:String=r.get(4)?;
            Ok(json!({"id":r.get::<_,String>(0)?,"at":r.get::<_,u64>(1)?,"role":r.get::<_,String>(2)?,"content":r.get::<_,String>(3)?,"proactive":origin=="proactive","origin":origin,"run":r.get::<_,String>(5)?,"hasDetail":r.get::<_,bool>(6)?,"cursor":r.get::<_,i64>(7)?}))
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
            journal_note(&tx, sid, id, "candidate").map_err(|e| e.to_string())?;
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
                    remove_thread_records(&tx, id)?;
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
                        let detail = bounded_detail(m["detail"].as_str().unwrap_or(""));
                        let added=tx.execute("INSERT OR IGNORE INTO messages(thread,mid,at,role,body,origin,run,detail) VALUES(?,?,?,?,?,?,?,?)",
                            params![id,uid,m["at"].as_u64().unwrap_or_else(now),role,content,origin,m["run"].as_str().unwrap_or(""),detail])?;
                        if added > 0 {
                            write_message(&tx, id, m, content, tx.last_insert_rowid())?;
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
                        if op == "candidate" {
                            if let Some(message) = data["message"].as_str() {
                                if tx.execute("INSERT INTO note_links(mid,message_id) SELECT ?,mid FROM messages
                                    WHERE mid=? AND thread=? AND origin='chat' AND role='user' AND body=?",
                                    params![key,message,current,text])?!=1 {return Err(rusqlite::Error::InvalidQuery)}
                            }
                        }
                        journal_note(&tx, &current, key, op)?;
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
                        journal_note(&tx, &current, mid, op)?;
                    }
                }
                "detail" if current == id => {
                    return tx.query_row(
                        "SELECT detail FROM messages WHERE thread=? AND mid=?",
                        params![id, data["message"].as_str().unwrap_or("")],
                        |r| Ok(json!(r.get::<_, String>(0)?)),
                    );
                }
                "open" | "list" => {}
                _ => return Err(rusqlite::Error::InvalidQuery),
            }
            let active: String =
                tx.query_row("SELECT id FROM threads WHERE active=1", [], |r| r.get(0))?;
            let page = data["page"].as_str().unwrap_or("threads");
            let before = data["before"].as_i64().unwrap_or(i64::MAX);
            let title: String =
                tx.query_row("SELECT title FROM threads WHERE id=?", [&active], |r| {
                    r.get(0)
                })?;
            let mut out = json!({"id":active,"title":title,"next":null});
            if matches!(op, "select" | "new" | "open") || (op == "list" && page == "messages") {
                let mut items = Self::messages(&tx, &active, before)?;
                if items.len() > 80 {
                    items.truncate(80);
                    out["next"] = items[79]["cursor"].clone();
                }
                items.reverse();
                out["messages"] = json!(items);
            } else if op == "list" && page == "threads" {
                let mut a=tx.prepare("SELECT id,title,updated,(SELECT count(*) FROM messages WHERE thread=threads.id) FROM threads ORDER BY updated DESC,id LIMIT 81 OFFSET ?")?;
                let offset = data["offset"].as_u64().unwrap_or(0);
                let mut threads=a.query_map([offset],|r|Ok(json!({"id":r.get::<_,String>(0)?,"title":r.get::<_,String>(1)?,"updated":r.get::<_,u64>(2)?,"count":r.get::<_,i64>(3)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
                if threads.len() > 80 {
                    threads.pop();
                    out["next"] = json!(offset + 80)
                }
                out["threads"] = json!(threads);
            }
            if (op == "list" && page == "notes")
                || matches!(op, "note" | "candidate" | "edit" | "clear")
            {
                let offset = data["offset"].as_u64().unwrap_or(0);
                let mut b=tx.prepare("SELECT id,body,at,origin,approved,version FROM memories ORDER BY at DESC,id DESC LIMIT 81 OFFSET ?")?;
                let mut notes=b.query_map([offset],|r|Ok(json!({"id":r.get::<_,i64>(0)?,"text":r.get::<_,String>(1)?,"at":r.get::<_,u64>(2)?,"origin":r.get::<_,String>(3)?,"approved":r.get::<_,bool>(4)?,"version":r.get::<_,u32>(5)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
                if notes.len() > 80 {
                    notes.pop();
                    out["next"] = json!(offset + 80)
                }
                out["notes"] = json!(notes);
                let mut c =
                    tx.prepare("SELECT mid,op,at FROM memory_log ORDER BY seq DESC LIMIT 100")?;
                out["log"]=json!(c.query_map([],|r|Ok(json!({"mid":r.get::<_,i64>(0)?,"op":r.get::<_,String>(1)?,"at":r.get::<_,u64>(2)?})))?.collect::<rusqlite::Result<Vec<_>>>()?);
            }
            Ok(out)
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
    visual: State<'_, crate::visual_sensing::VisualSensingState>,
    op: String,
    data: Value,
) -> Result<Value, String> {
    if op == "export_jsonl" {
        let sid = data["id"].as_str().unwrap_or_default();
        let section = data["page"].as_str().unwrap_or_default();
        let rows = if section == "session" {
            memory.export_records(sid)?
        } else {
            journal.export_records(sid, section)?
        };
        return memory.export_jsonl(sid, section, &rows);
    }
    let mut out = journal.execute(&op, &data)?;
    if matches!(op.as_str(), "open" | "select" | "new") {
        let sid = out["id"].as_str().unwrap();
        let restored = memory.activate(sid)?;
        out["restored"] = json!(restored);
    }
    if op == "list" && data["page"] == "session" {
        let p = memory.log_page(
            data["before"].as_i64().unwrap_or(i64::MAX),
            data["filter"].as_str().unwrap_or(""),
        )?;
        let available = visual.available_assets();
        let mut p = p;
        for event in p["events"].as_array_mut().into_iter().flatten() {
            let assets=event["related"].as_array().into_iter().flatten().filter_map(|e|e["data"]["assetId"].as_str())
                .map(|id|json!({"id":id,"state":if available.contains(id){"available"}else{"unavailable"}})).collect::<Vec<_>>();
            event["assets"] = json!(assets);
        }
        for k in ["events", "runs", "next"] {
            out[k] = p[k].clone()
        }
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
    fn receipt_details_are_parseable_even_with_sensitive_payload_or_many_refs() {
        let id = "evt-2fa41e27-ee46-4f57-be95-678890d9bf46";
        let detail=bounded_detail(&json!({"도구":[{"이름":"test","상태":"returned","근거":vec![id;200],"결과":"카드번호 4111 1111 1111 1111"}]}).to_string());
        let v: Value = serde_json::from_str(&detail).unwrap();
        assert_eq!(v["도구"][0]["근거"][0], id);
        assert!(!detail.contains("4111"));
        assert!(detail.chars().count() <= 4096);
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
        assert_eq!(h["messages"][1]["hasDetail"], true);
        assert_eq!(
            j.execute("detail", &json!({"id":first,"message":"a1"}))
                .unwrap(),
            "도구 결과"
        );
        assert_eq!(
            j.past_chat(first.as_str().unwrap(), "첫 응답", i64::MAX as u64)["found"],
            true
        );
        j.execute("edit", &json!({"mid":id,"text":"짧게"})).unwrap();
        assert_eq!(j.notes(""), vec!["짧게"]);
        j.execute("forget", &json!({"mid":id})).unwrap();
        assert!(j.notes("").is_empty());
        assert!(j
            .execute("note", &json!({"text":"4111 1111 1111 1111"}))
            .is_err());
    }
    #[test]
    fn common_messages_and_approval_are_isolated_and_forget_removes_copies() {
        let dir = temp_dir("record-export");
        let j = Journal::open(&dir).unwrap();
        let thread = j.execute("open", &json!({})).unwrap();
        let id = thread["id"].as_str().unwrap();
        j.execute(
            "append",
            &json!({"id":id,"items":[
              {"id":"m1","turnId":"turn-A","role":"user","content":"표시등 요약 먼저"},
              {"id":"m2","turnId":"turn-A","role":"assistant","content":"네","refs":["evt-result"]}
            ]}),
        )
        .unwrap();
        assert!(j.propose(id, "m1", "표시등 요약").unwrap());
        let messages = j.export_records(id, "messages").unwrap();
        assert_eq!(messages[1]["refs"][0], "evt-result");
        assert_eq!(messages[0]["data"]["turnId"], messages[1]["data"]["turnId"]);
        assert!(j.export_records(id, "notes").unwrap().is_empty());
        let notes = j.execute("list", &json!({"page":"notes"})).unwrap();
        let mid = &notes["notes"][0]["id"];
        j.execute("approve", &json!({"mid":mid})).unwrap();
        assert_eq!(j.notes("표시등"), vec!["표시등 요약"]);
        assert!(j.notes("다른 단어").is_empty());
        let active = j.export_records(id, "notes").unwrap();
        assert_eq!(active[0]["data"]["decision"], "approved");
        crate::memory_store::record_tests::dump("journal", &[messages, active].concat());
        j.execute("forget", &json!({"mid":mid})).unwrap();
        assert!(j.export_records(id, "notes").unwrap().is_empty());
        j.execute("clear", &json!({"id":id})).unwrap();
        let db = j.0.lock().unwrap();
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM memory_records WHERE instr(body,'표시등')>0",
                [],
                |r| r.get::<_, u32>(0)
            )
            .unwrap(),
            0
        );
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
        let miss = view.retrieve("speech", "다른 단어", scope.range(), 10);
        assert_eq!(miss["status"], "no_match");
        assert_eq!(miss["evidence"], json!([]));
        let r = view.retrieve("speech", "실험", scope.range(), 10);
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
