//! Indexed, durable media evidence. The RAM tail is for prompt assembly only.
//! The log, the time index, and the text index advance in a single transaction.
use super::*;
use rusqlite::{params, Connection, OptionalExtension, Transaction};

#[derive(Clone)]
pub(super) struct Bound {
    pub key: String,
    pub session: String,
    pub generation: u64,
    pub position: u64,
    pub seq: i64,
}

pub(super) fn open(path: &Path) -> rusqlite::Result<Connection> {
    let mut db = Connection::open(path)?;
    db.busy_timeout(Duration::from_secs(2))?;
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA wal_autocheckpoint=256; PRAGMA foreign_keys=ON;")?;
    let tx = db.transaction()?;
    tx.execute_batch("CREATE TABLE IF NOT EXISTS events(seq INTEGER PRIMARY KEY,body TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS checkpoint(id INTEGER PRIMARY KEY CHECK(id=1),body TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS timeline(seq INTEGER PRIMARY KEY,scope TEXT NOT NULL,gen INTEGER,kind TEXT,ms INTEGER,id TEXT);
        CREATE INDEX IF NOT EXISTS seek ON timeline(scope,gen,kind,ms,seq);
        CREATE INDEX IF NOT EXISTS by_run ON timeline(scope,seq);
        CREATE TABLE IF NOT EXISTS sample_points(seq INTEGER NOT NULL REFERENCES timeline(seq) ON DELETE CASCADE,
            ms INTEGER NOT NULL,PRIMARY KEY(seq,ms)) WITHOUT ROWID;
        CREATE TABLE IF NOT EXISTS corrections(id TEXT PRIMARY KEY,seq INTEGER,by_id TEXT);
        CREATE VIRTUAL TABLE IF NOT EXISTS evidence_fts USING fts5(text,content='',tokenize='unicode61');")?;
    // Import prior 0.3 databases exactly once and catch up if an older build
    // appended events between launches. Invalid legacy JSON is never indexed.
    records::install(&tx)?;
    tx.execute_batch("CREATE INDEX IF NOT EXISTS timeline_id ON timeline(id);")?;
    let indexed: i64 = tx.query_row("SELECT coalesce(max(seq),0) FROM timeline", [], |r| {
        r.get(0)
    })?;
    {
        let mut stmt = tx.prepare("SELECT seq,body FROM events WHERE seq>? ORDER BY seq")?;
        let mut rows = stmt.query([indexed])?;
        while let Some(row) = rows.next()? {
            index(&tx, row.get(0)?, &row.get::<_, String>(1)?)?;
        }
    }
    tx.commit()?;
    Ok(db)
}

pub(super) fn index(tx: &Transaction<'_>, seq: i64, line: &str) -> rusqlite::Result<()> {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return Ok(());
    };
    if v["kind"] == "supersede" {
        tx.execute(
            "INSERT OR IGNORE INTO corrections(id,seq,by_id) VALUES(?,?,?)",
            params![v["targetEventId"].as_str(), seq, v["supersededBy"].as_str()],
        )?;
        return Ok(());
    }
    let mut extra = String::new();
    if v["provenance"].is_object() {
        let fields = &v["provenance"];
        extra = format!(
            " {} {}",
            fields["ocr"].as_str().unwrap_or_default(),
            fields["attributes"]
        );
        if is_sensitive_memory_text("", &extra) {
            extra.clear()
        }
    }
    let points: Vec<u64> = v["capture"]["sampleTimesMs"]
        .as_array()
        .into_iter()
        .flatten()
        .take(4)
        .filter_map(Value::as_u64)
        .collect();
    let Ok(item) = serde_json::from_value::<StoredEventRecord>(v) else {
        return Ok(());
    };
    if is_sensitive_memory_text(&item.app_or_url, &item.summary) {
        return Ok(());
    }
    let kind = match (item.source.as_str(), item.event_type.as_str()) {
        ("media" | "browser_dom", "caption" | "asr") => "speech",
        ("media" | "browser_dom", "observation") => "observation",
        _ => "other",
    };
    if item.status == "superseded" {
        return Ok(());
    }
    tx.prepare_cached("INSERT INTO timeline(seq,scope,gen,kind,ms,id) VALUES(?,?,?,?,?,?)")?
        .execute(params![
            seq,
            item.app_or_url,
            item.playback_gen,
            kind,
            item.media_position_ms,
            item.event_id
        ])?;
    if kind == "observation" && points.len() == item.evidence.len() && points.len() > 1 {
        let mut put =
            tx.prepare_cached("INSERT OR IGNORE INTO sample_points(seq,ms) VALUES(?,?)")?;
        for ms in points.iter().skip(1) {
            put.execute(params![seq, ms])?;
        }
    }
    if kind != "other" {
        tx.prepare_cached("INSERT INTO evidence_fts(rowid,text) VALUES(?,?)")?
            .execute(params![seq, format!("{}{}", item.summary, extra)])?;
    }
    Ok(())
}

fn event(s: &str) -> Option<StoredEventRecord> {
    serde_json::from_str::<StoredEventRecord>(s)
        .ok()
        .filter(|e| !is_sensitive_memory_text(&e.app_or_url, &e.summary))
}

// A grouped observation is a set of exact sample points, never a continuous
// assertion about the intervening time. Limit the returned refs as well.
fn within_samples(v: &mut Value, start: u64, end: u64) -> bool {
    let Some(points) = v["capture"]["sampleTimesMs"].as_array() else {
        return true;
    };
    let Some(refs) = v["evidence"].as_array() else {
        return false;
    };
    if points.len() != refs.len() {
        return false;
    }
    let selected = points
        .iter()
        .zip(refs)
        .filter(|(ms, _)| ms.as_u64().is_some_and(|t| (start..=end).contains(&t)))
        .map(|(t, id)| (t.clone(), id.clone()))
        .collect::<Vec<_>>();
    if selected.is_empty() {
        return false;
    }
    v["mediaPositionMs"] = selected[0].0.clone();
    v["evidence"] = json!(selected.iter().map(|(_, id)| id).collect::<Vec<_>>());
    true
}

fn event_at(raw: &str, start: u64, end: u64) -> Option<StoredEventRecord> {
    if !raw.contains("\"sampleTimesMs\"") {
        return event(raw);
    }
    let mut v: Value = serde_json::from_str(raw).ok()?;
    if !within_samples(&mut v, start, end) {
        return None;
    }
    let e: StoredEventRecord = serde_json::from_value(v).ok()?;
    (!is_sensitive_memory_text(&e.app_or_url, &e.summary)).then_some(e)
}

pub(super) fn read(
    db: &Connection,
    b: &Bound,
    kind: &str,
    q: &str,
    range: Option<(u64, u64)>,
    limit: usize,
) -> rusqlite::Result<Value> {
    let (start, end) = range.unwrap_or((0, b.position));
    let end = end.min(b.position).min(i64::MAX as u64);
    let start = start.min(i64::MAX as u64);
    if start > end {
        return Ok(json!({"found":false,"status":"empty_range","evidence":[],"rangeMs":range}));
    }
    let cap = limit.clamp(1, 24);
    let base = " FROM timeline t JOIN events e ON t.seq=e.seq
         WHERE t.scope=?1 AND t.gen=?2 AND t.kind=?3 AND t.ms<=?5 AND (t.ms>=?4 OR (t.kind='speech' AND json_extract(e.body,'$.capture.endMs')>?4)
         OR (t.kind='observation' AND EXISTS(SELECT 1 FROM sample_points p WHERE p.seq=t.seq AND p.ms BETWEEN ?4 AND ?5)))
         AND t.seq<=?6 AND NOT EXISTS(SELECT 1 FROM corrections c WHERE c.id=t.id AND c.seq<=?6)";
    let mut channels = std::collections::HashMap::<String, String>::new();
    let mut collect = |tail: &str,
                       term: Option<&str>,
                       n: usize|
     -> rusqlite::Result<Vec<StoredEventRecord>> {
        let sql = if tail == "fts" {
            // Let the FTS cursor stop at the limit without materialising
            // every hit into an IN-list for a very common word.
            "SELECT e.body,json_extract(e.body,'$.capture.channel') FROM evidence_fts CROSS JOIN timeline t ON t.seq=evidence_fts.rowid
                 CROSS JOIN events e ON e.seq=t.seq WHERE evidence_fts MATCH ?8 AND t.scope=?1 AND t.gen=?2
                 AND t.kind=?3 AND t.ms<=?5 AND (t.ms>=?4 OR (t.kind='speech' AND json_extract(e.body,'$.capture.endMs')>?4)
         OR (t.kind='observation' AND EXISTS(SELECT 1 FROM sample_points p WHERE p.seq=t.seq AND p.ms BETWEEN ?4 AND ?5))) AND t.seq<=?6
                 AND NOT EXISTS(SELECT 1 FROM corrections c WHERE c.id=t.id AND c.seq<=?6)
                 ORDER BY evidence_fts.rowid DESC LIMIT ?7".into()
        } else {
            format!("SELECT e.body,json_extract(e.body,'$.capture.channel') {base} {tail} LIMIT ?7")
        };
        let mut stmt = db.prepare_cached(&sql)?;
        let mut rows = if let Some(word) = term {
            stmt.query(params![
                b.key,
                b.generation,
                kind,
                start,
                end,
                b.seq,
                n,
                word
            ])?
        } else {
            stmt.query(params![b.key, b.generation, kind, start, end, b.seq, n])?
        };
        let mut result = vec![];
        while let Some(r) = rows.next()? {
            if let Some(item) =
                event_at(&r.get::<_, String>(0)?, start, end).filter(|e| e.session_id == b.session)
            {
                if let Some(channel) = r.get::<_, Option<String>>(1)? {
                    channels.insert(item.event_id.clone(), channel);
                }
                result.push(item)
            }
        }
        Ok(result)
    };
    let mut result = Vec::new();
    let search = !q.trim().is_empty();
    let mut initial_matches = HashSet::<String>::new();
    let mut ranking = Vec::<Value>::new();
    let mut count = 0;
    if search {
        let mut terms: Vec<String> = q
            .split(|c: char| !c.is_alphanumeric())
            .filter(|t| {
                t.chars().count() > 1 || t.as_bytes().first().is_some_and(u8::is_ascii_digit)
            })
            .take(16)
            .map(|s| format!("\"{s}\""))
            .collect();
        terms.sort();
        terms.dedup();
        if !terms.is_empty() {
            // Restrict eligibility before limiting. A match from another run
            // must never crowd the requested run out of the candidate list.
            let tail = "fts";
            result = collect(tail, Some(&terms.join(" AND ")), 64)?;
            if result.is_empty() {
                let prefixes = terms.iter().map(|s| format!("{s}*")).collect::<Vec<_>>();
                result = collect(tail, Some(&prefixes.join(" AND ")), 64)?;
            }
            if result.is_empty() && terms.len() > 1 {
                // An exact hit for any generic word must not hide more
                // informative suffix variants in a different language.
                let prefixes = terms
                    .iter()
                    .filter(|s| {
                        let word = s.trim_matches('"');
                        !word.is_ascii()
                            || word.len() >= 3
                            || word
                                .bytes()
                                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
                    })
                    .map(|s| format!("{s}*"))
                    .collect::<Vec<_>>();
                // Reserve some candidates for each word. Otherwise one frequent
                // term can fill the entire reverse-chronological OR cursor.
                let keys = if prefixes.is_empty() {
                    &terms
                } else {
                    &prefixes
                };
                let mut seen = HashSet::new();
                let mut admit = |row: StoredEventRecord| {
                    if seen.insert(row.event_id.clone()) {
                        result.push(row)
                    }
                };
                for word in keys.iter().take(8) {
                    for row in collect(tail, Some(word), 48 / keys.len().clamp(1, 8))? {
                        admit(row);
                    }
                }
                for row in collect(tail, Some(&keys.join(" OR ")), 40)? {
                    admit(row);
                }
                // Expand an initialism only when the full adjacent phrase
                // occurs in this same, bounded set. Treat it as a candidate,
                // never as proof of what the initials mean. No term table.
                if kind == "observation" && range.is_none() && !result.is_empty() {
                    let words = q
                        .split(|c: char| !c.is_alphanumeric())
                        .filter(|s| !s.is_empty())
                        .take(16)
                        .collect::<Vec<_>>();
                    let mut codes = Vec::new();
                    for n in [3, 2] {
                        for group in words.windows(n) {
                            if !group
                                .iter()
                                .all(|w| w.len() >= 3 && w.bytes().all(|c| c.is_ascii_alphabetic()))
                            {
                                continue;
                            }
                            let phrase = group.join(" ").to_ascii_lowercase();
                            if !result
                                .iter()
                                .any(|e| e.summary.to_ascii_lowercase().contains(&phrase))
                            {
                                continue;
                            }
                            let code: String = group
                                .iter()
                                .map(|s| s.as_bytes()[0].to_ascii_uppercase() as char)
                                .collect();
                            if !codes.contains(&code) {
                                codes.push(code);
                            }
                        }
                    }
                    for code in codes.iter().take(3) {
                        for row in collect(tail, Some(&format!("\"{code}\"")), 8)? {
                            if initial_matches.len() >= 8 {
                                break;
                            }
                            if row
                                .summary
                                .split(|c: char| !c.is_alphanumeric())
                                .any(|s| s == code)
                                && seen.insert(row.event_id.clone())
                            {
                                initial_matches.insert(row.event_id.clone());
                                result.push(row);
                            }
                        }
                    }
                }
            }
        }
        if result.is_empty() {
            // Unicode substring fallback for terms that start mid-word.
            let literal = q.trim().to_lowercase();
            result = collect(
                "AND instr(lower(json_extract(e.body,'$.summary')),?8)>0 ORDER BY t.seq DESC",
                Some(&literal),
                32,
            )?;
        }
        let (tokens, grams) = extract_tokens_and_bigrams(q);
        // Prefer several discriminative matches over a single common word.
        // Frequencies are computed only over this question's bounded candidates.
        let docs = result
            .iter()
            .map(|r| r.summary.to_lowercase())
            .collect::<Vec<_>>();
        let weights = tokens
            .iter()
            .map(|term| {
                let df = docs
                    .iter()
                    .filter(|doc| doc.contains(term.as_str()))
                    .count();
                (term, 1.0 + ((docs.len() + 1) as f32 / (df + 1) as f32).ln())
            })
            .collect::<Vec<_>>();
        let mut scores = std::collections::HashMap::new();
        for e in &result {
            let body = e.summary.to_lowercase();
            let rare: f32 = weights
                .iter()
                .filter(|(word, _)| body.contains(word.as_str()))
                .map(|(_, weight)| *weight)
                .sum();
            let trust = if e.status == "uncertain" || e.event_type == "asr" {
                0.76
            } else {
                1.0
            };
            let literal = if body.contains(&q.trim().to_lowercase()) {
                1.5
            } else {
                0.
            };
            let hint = if initial_matches.contains(&e.event_id) {
                0.55
            } else {
                0.0
            };
            let score =
                (rare + literal + hint + hybrid_score(&tokens, &grams, &e.summary, 0.0)) * trust;
            scores.insert(e.event_id.clone(), (score * 1000.) as i32);
        }
        result.sort_by_key(|e| (std::cmp::Reverse(scores[&e.event_id]), e.media_position_ms));
        count = result.len();
        let mut seen = HashSet::new();
        // Preserve all exact-time reads. For a topic, repeated identical
        // states consume one slot rather than crowding out different facts.
        if range.is_none() {
            result.retain(|e| {
                seen.insert((
                    channels.get(&e.event_id).unwrap_or(&e.event_type).clone(),
                    e.summary
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" ")
                        .to_lowercase(),
                ))
            });
        }
        // In a general search many near-identical caption summaries can
        // displace the only matching visual observation (or vice versa).
        // Keep the best result, then diversify by capture channel and
        // presence of a standalone quantity and alternate lexical matches.
        // Never modify time-only reads.
        if kind == "observation" && range.is_none() && result.len() > 1 {
            let mut head = 0;
            for phase in 0..3 {
                if phase == 2 && initial_matches.is_empty() {
                    break;
                }
                let mut covered = HashSet::new();
                for i in 0..result.len() {
                    let row = &result[i];
                    if scores[&row.event_id] <= 0 || head == 7 {
                        break;
                    }
                    let channel = channels.get(&row.event_id).unwrap_or(&row.event_type);
                    let quantity = phase >= 1
                        && row
                            .summary
                            .split(|c: char| !c.is_alphanumeric())
                            .any(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()));
                    let acronym = phase == 2 && initial_matches.contains(&row.event_id);
                    if covered.insert((channel.clone(), quantity, acronym)) && i >= head {
                        result[head..=i].rotate_right(1);
                        head += 1;
                    }
                }
            }
        }
        ranking=result.iter().take(5).map(|e|json!({"id":e.event_id,"atMs":e.media_position_ms,"scoreMilli":scores[&e.event_id]})).collect();
        result.truncate(cap);
    } else {
        // Visit indexed time positions, not the entire log, for long ranges.
        result.extend(collect("ORDER BY t.ms,t.seq", None, cap * 2 + 1)?);
        if result.len() > cap * 2 {
            let first = result.first().unwrap().media_position_ms.unwrap();
            let last = collect("ORDER BY t.ms DESC,t.seq DESC", None, 1)?
                .first()
                .and_then(|e| e.media_position_ms)
                .unwrap_or(first);
            result.clear();
            let mut stmt = db.prepare_cached(&format!(
                "SELECT e.body {base} AND t.ms>=?7 ORDER BY t.ms,t.seq LIMIT 1"
            ))?;
            for i in 0..cap {
                let target = first
                    + (last.saturating_sub(first) as u128 * i as u128 / (cap - 1).max(1) as u128)
                        as u64;
                let line: Option<String> = stmt
                    .query_row(
                        params![b.key, b.generation, kind, start, end, b.seq, target],
                        |r| r.get(0),
                    )
                    .optional()?;
                if let Some(item) = line
                    .as_deref()
                    .and_then(|raw| event_at(raw, start, end))
                    .filter(|e| e.session_id == b.session)
                {
                    result.push(item)
                }
            }
        }
    }
    if !search {
        result.sort_by_key(|e| e.media_position_ms);
        result.dedup_by(|a, b| a.event_id == b.event_id);
        count = result.len();
    }
    if !search && kind == "speech" && range.is_some() {
        let mut unique: Vec<StoredEventRecord> = vec![];
        for e in result {
            if unique.last().is_some_and(|p| {
                p.event_type == "caption"
                    && e.event_type == "caption"
                    && p.media_position_ms
                        .unwrap()
                        .abs_diff(e.media_position_ms.unwrap())
                        <= 3500
                    && e.summary.len() > p.summary.len()
                    && e.summary.starts_with(&p.summary)
            }) {
                unique.pop();
            }
            unique.push(e)
        }
        result = unique;
    }
    let mut rows = Vec::new();
    for i in 0..result.len().min(cap) {
        let e = if result.len() <= cap {
            &result[i]
        } else {
            &result[i * (result.len() - 1) / (cap - 1).max(1)]
        };
        let mut hit = json!({"id":e.event_id,"atMs":e.media_position_ms,"at":format_clock_ms(e.media_position_ms.unwrap()),"kind":e.event_type,"text":e.summary,"source":e.source,"status":e.status,"refs":e.evidence});
        if initial_matches.contains(&e.event_id) {
            hit["match"] = json!("possible_initials");
        }
        // A legacy record can outlive its projection. Do not relabel a
        // missing speech projection as a visual observation.
        match channels.get(&e.event_id).map(String::as_str) {
            Some("speech_summary") => hit["kind"] = json!("speech_summary"),
            Some("page") => hit["kind"] = json!("page_summary"),
            _ => {}
        }
        if let Some(rec) = records::get(db, &e.event_id)? {
            if matches!(
                rec["data"]["channel"].as_str(),
                Some("speech_summary" | "page_summary")
            ) {
                hit["kind"] = rec["data"]["channel"].clone();
            }
            if let Some(basis) = rec.pointer("/data/basis") {
                hit["basis"] = basis.clone();
            }
            if let Some(stop) = rec.pointer("/time/position/endMs").and_then(Value::as_u64) {
                hit["endMs"] = json!(stop.min(end));
            }
            if let Some(axis) = rec.pointer("/time/position/axis") {
                hit["axis"] = axis.clone();
            }
            if let Some(basis) = rec.pointer("/time/position/basis") {
                hit["timeBasis"] = basis.clone();
            }
        }
        rows.push(hit);
    }
    let status = if !rows.is_empty() {
        "ok"
    } else if !exists(db, b, kind)? {
        "not_captured"
    } else if search {
        "no_match"
    } else {
        "empty_range"
    };
    Ok(
        json!({"found":!rows.is_empty(),"status":status,"rangeMs":range,"evidence":rows,"storage":"sqlite",
            "selection":if search{"match"}else{"time_sample"},"asOfSeq":b.seq,
            "retrieval":{"candidateCount":count,"top5":ranking},
            "gaps":gaps(db,b,Some((start,end)))?}),
    )
}

/// Source-scoped, keyset-paged event lookup. A miss is never replaced by
/// unrelated samples. Context neighbours are labelled as such, not matches.
pub(super) fn gaps(
    db: &Connection,
    b: &Bound,
    range: Option<(u64, u64)>,
) -> rusqlite::Result<Vec<Value>> {
    let (start, end) = range.unwrap_or((0, b.position));
    let mut q = db.prepare_cached(
        "SELECT t.ms,json_extract(r.body,'$.data.channel'),json_extract(r.body,'$.data.reason')
        FROM timeline t JOIN memory_records r ON t.seq=r.event_seq
        WHERE t.scope=? AND t.gen=? AND t.kind='other' AND t.ms BETWEEN ? AND ? AND t.seq<=?
          AND json_extract(r.body,'$.kind')='gap' ORDER BY t.ms DESC LIMIT 4",
    )?;
    let rows=q.query_map(params![b.key,b.generation,start.min(i64::MAX as u64),end.min(b.position).min(i64::MAX as u64),b.seq],
        |r|Ok(json!({"at":format_clock_ms(r.get(0)?),"atMs":r.get::<_,u64>(0)?,"channel":r.get::<_,String>(1)?,"reason":r.get::<_,String>(2)?})))?;
    rows.collect()
}

pub(super) fn explore(
    db: &Connection,
    b: &Bound,
    q: &str,
    range: Option<(u64, u64)>,
    before: Option<u64>,
    entities: bool,
) -> rusqlite::Result<Value> {
    let (start, end) = range.unwrap_or((0, b.position));
    let max = end.min(b.position).min(i64::MAX as u64);
    let cursor = before.unwrap_or(i64::MAX as u64).min(i64::MAX as u64);
    let terms = q
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| s.chars().count() > 1)
        .take(8)
        .map(|s| s.to_lowercase())
        .collect::<Vec<_>>();
    let terms = if terms.is_empty() && !q.trim().is_empty() {
        vec![q.trim().to_lowercase()]
    } else {
        terms
    };
    let mut stmt=db.prepare_cached("SELECT t.seq,e.body FROM timeline t JOIN events e ON e.seq=t.seq
        WHERE t.scope=?1 AND t.gen=?2 AND t.kind='observation' AND t.seq<=?3 AND t.seq<?4
        AND t.ms<=?6 AND (t.ms>=?5 OR EXISTS(SELECT 1 FROM sample_points p WHERE p.seq=t.seq AND p.ms BETWEEN ?5 AND ?6))
        AND NOT EXISTS(SELECT 1 FROM corrections c WHERE c.id=t.id AND c.seq<=?3)
        ORDER BY t.seq DESC LIMIT 513")?;
    let mut cursor_rows = stmt.query(params![
        b.key,
        b.generation,
        b.seq,
        cursor,
        start.min(i64::MAX as u64),
        max
    ])?;
    let mut bank = Vec::new();
    let mut hits = Vec::new();
    let mut next = None;
    while let Some(row) = cursor_rows.next()? {
        if bank.len() >= 512 || hits.len() >= 8 {
            next = Some(row.get::<_, i64>(0)? + 1);
            break;
        }
        let Ok(mut v) = serde_json::from_str::<Value>(&row.get::<_, String>(1)?) else {
            continue;
        };
        if !within_samples(&mut v, start, max)
            || v["sessionId"] != b.session
            || is_sensitive_memory_text("", v["summary"].as_str().unwrap_or(""))
        {
            continue;
        }
        let p = &v["provenance"];
        let attrs = p["attributes"].as_array().cloned().unwrap_or_default();
        let signals = p["regions"].as_array().cloned().unwrap_or_default();
        if entities && attrs.is_empty() && signals.is_empty() {
            continue;
        }
        let text =
            format!("{} {} {}", v["summary"], attrs_to_text(&attrs), p["ocr"]).to_lowercase();
        let hit = terms.is_empty() || terms.iter().any(|t| text.contains(t));
        if hit {
            hits.push(bank.len())
        }
        let Some(ms) = v["mediaPositionMs"].as_u64() else {
            continue;
        };
        let mut entry = json!({"id":v["eventId"],"at":format_clock_ms(ms),"ms":ms,"atMs":ms,"kind":"observation","status":v["status"],
            "text":v["summary"],"refs":v["evidence"],"match":hit,"attributes":attrs});
        match v["capture"]["channel"].as_str() {
            Some("speech_summary") => entry["kind"] = json!("speech_summary"),
            Some("page") => entry["kind"] = json!("page_summary"),
            _ => {}
        }
        if !signals.is_empty() {
            entry["regions"] = json!(signals)
        }
        if hit && !p["ocr"].is_null() {
            entry["ocrCandidate"] = p["ocr"].clone()
        }
        bank.push(entry);
    }
    let mut selected = std::collections::BTreeSet::new();
    for &i in &hits {
        selected.insert(i);
    }
    if !entities && !terms.is_empty() {
        for i in hits.iter().copied() {
            if selected.len() >= 12 {
                break;
            }
            if i > 0 {
                selected.insert(i - 1);
            }
            if i + 1 < bank.len() {
                selected.insert(i + 1);
            }
        }
    }
    let mut rows: Vec<_> = selected
        .into_iter()
        .filter_map(|i| bank.get(i).cloned())
        .collect();
    rows.sort_by_key(|v| v["ms"].as_u64());
    Ok(
        json!({"found":!hits.is_empty(),"evidence":rows,"nextBefore":next,
        "rangeMs":range,"gaps":gaps(db,b,range)?,"status":if hits.is_empty(){"no_match"}else{"ok"}}),
    )
}

fn attrs_to_text(items: &[Value]) -> String {
    items
        .iter()
        .map(|x| format!("{} {}", x["key"], x["value"]))
        .collect::<Vec<_>>()
        .join(" ")
}

fn exists(db: &Connection, b: &Bound, kind: &str) -> rusqlite::Result<bool> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM timeline t WHERE scope=? AND gen=? AND kind=? AND ms<=? AND seq<=? AND NOT EXISTS(SELECT 1 FROM corrections WHERE id=t.id AND seq<=?))",
    params![b.key,b.generation,kind,b.position.min(i64::MAX as u64),b.seq,b.seq],|r|r.get(0))
}

pub(super) fn page(db: &Connection, before: i64, run: &str) -> rusqlite::Result<Value> {
    let sql = if run.is_empty() {
        "SELECT t.seq,e.body FROM timeline t JOIN events e ON e.seq=t.seq WHERE t.seq<?1 AND ?2='' AND NOT EXISTS(SELECT 1 FROM corrections c WHERE c.id=t.id) ORDER BY t.seq DESC LIMIT 81"
    } else {
        "SELECT t.seq,e.body FROM timeline t JOIN events e ON e.seq=t.seq WHERE t.seq<?1 AND t.scope=?2 AND NOT EXISTS(SELECT 1 FROM corrections c WHERE c.id=t.id) ORDER BY t.seq DESC LIMIT 81"
    };
    let mut stmt = db.prepare_cached(sql)?;
    let mut iter = stmt.query(params![before, run])?;
    let mut items = Vec::new();
    let mut next = None;
    let mut cursor = 0i64;
    while let Some(r) = iter.next()? {
        if items.len() == 80 {
            next = Some(cursor);
            break;
        }
        cursor = r.get(0)?;
        if let Some(e) = event(&r.get::<_, String>(1)?) {
            let mut item = json!(&e);
            if let Some(rec) = records::get(db, &e.event_id)? {
                item["record"] = rec;
                item["related"] = json!(records::trace(db, &e.session_id, &e.event_id)?);
            } else {
                item["legacy"] = json!(true)
            }
            items.push(item)
        }
    }
    let mut runs = vec![];
    if before == i64::MAX {
        let mut stmt=db.prepare_cached("SELECT e.body FROM timeline t JOIN events e ON e.seq=t.seq WHERE t.kind='other' AND json_extract(e.body,'$.eventType')='start' ORDER BY t.seq DESC LIMIT 200")?;
        for row in stmt.query_map([], |r| r.get::<_, String>(0))? {
            if let Some(e) = event(&row?) {
                runs.push(e)
            }
        }
    }
    Ok(json!({"events":items,"runs":runs,"next":next}))
}
