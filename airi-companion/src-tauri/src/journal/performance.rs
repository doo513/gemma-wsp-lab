//! Opt-in host-only measurements. No live app, model, extension or real user data.
use super::*;
use crate::{companion::Scope, memory_store::StoredEventRecord};
use std::{fs, hint::black_box, time::Instant};

fn measurement(label: &str, n: usize, mut micros: Vec<u128>, bytes: usize) {
    micros.sort_unstable();
    let runs = micros.len();
    println!(
        "AIRI_PERF {}",
        json!({"name":label,"rows":n,"samples":runs,"bytes":bytes,
        "p50_us":micros[(runs-1)/2],"p95_us":micros[(95*runs).div_ceil(100)-1],"max_us":micros[runs-1]})
    );
}

fn probe<T>(label: &str, n: usize, mut f: impl FnMut() -> T) {
    black_box(f());
    let times = (0..31)
        .map(|_| {
            let start = Instant::now();
            drop(black_box(f()));
            start.elapsed().as_micros()
        })
        .collect();
    measurement(label, n, times, 0);
}

#[test]
#[ignore = "opt-in release measurement, creates synthetic local SQLite stores"]
fn growing_thread_and_evidence() {
    let dir = std::env::temp_dir().join(format!("airi-perf-{}-{}", std::process::id(), now()));
    fs::create_dir(&dir).unwrap();
    {
        let j = Journal::open(&dir).unwrap();
        let id = j.execute("open", &json!({})).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let scope = Scope {
            session: id.clone(),
            media_key: "video:sample".into(),
            episode: "run-one".into(),
            generation: 1,
            ..Default::default()
        };
        let media = MemoryStore::new(dir.join("memory"));
        media.activate(&id).unwrap();
        let row = |i: usize| StoredEventRecord {
            event_id: format!("id-{i}"),
            session_id: id.clone(),
            source: "browser_dom".into(),
            observed_at_ms: now(),
            interpreted_at_ms: Some(now()),
            app_or_url: scope.storage_key(),
            media_position_ms: Some(1000 * i as u64),
            playback_gen: Some(1),
            event_type: "caption".into(),
            summary: if i == 0 {
                "최초의 원문 표본".into()
            } else {
                format!("정보를 표현하는 방법과 학습 과정의 설명입니다. There are two possible states of each switch. {i}")
            },
            uncertainty_note: None,
            evidence: vec![format!("caption-{i}")],
            status: "observed".into(),
            superseded_by: None,
        };
        let mut times = Vec::new();
        for i in 0..4097 {
            let e = row(i);
            let start = Instant::now();
            assert!(media.append_event(e));
            times.push(start.elapsed().as_micros());
            let n = i + 1;
            if [100, 1000, 4096].contains(&n) {
                probe("snapshot", n, || media.read_view(&scope));
                let view = media.read_view(&scope);
                probe("speech_keyword", n, || {
                    view.retrieve("speech", "표현하는 방법", None, 10)
                });
                probe("speech_interval", n, || {
                    view.retrieve("speech", "", Some((0, 15999)), 10)
                });
                let hit = view.retrieve("speech", "", Some((0, 999)), 10);
                assert_eq!(hit["found"], true);
            }
        }
        assert!(!media.status().degraded_ram_only);
        measurement("append_event", 4097, times, 0);
        let first = || {
            media
                .read_view(&scope)
                .retrieve("speech", "", Some((0, 999)), 10)["found"]
                .clone()
        };
        let in_ram = first();
        assert_eq!(in_ram, true);
        let disk = Connection::open(dir.join("memory").join(format!("{id}.sqlite3"))).unwrap();
        let disk_count: i64 = disk
            .query_row(
                "SELECT count(*) FROM events WHERE json_extract(body,'$.eventId')='id-0'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(disk_count, 1);
        drop(disk);
        media.activate(&id).unwrap();
        println!(
            "AIRI_PERF {}",
            json!({"name":"oldest_at_4097","on_disk":disk_count,"before_reopen":in_ram,"after_reopen":first()})
        );
        assert_eq!(first(), true);
        probe("session_reopen", 4097, || media.activate(&id).unwrap());
        for i in 4097..20000 {
            assert!(media.append_event(row(i)));
        }
        assert!(!media.status().degraded_ram_only);
        media.activate(&id).unwrap();
        assert_eq!(first(), true);
        let view = media.read_view(&scope);
        assert_eq!(
            view.retrieve("speech", "최초의 원문", None, 10)["evidence"][0]["id"],
            "id-0"
        );
        assert_eq!(
            view.retrieve("speech", "", Some((19999000, 19999999)), 10)["found"],
            true
        );
        println!(
            "AIRI_PERF {}",
            json!({"name":"oldest_and_latest_at_20000","after_reopen":true,"rows":20000})
        );
        probe("speech_keyword", 20000, || {
            view.retrieve("speech", "표현하는 방법", None, 10)
        });
        probe("speech_interval", 20000, || {
            view.retrieve("speech", "", Some((0, 15999)), 10)
        });

        // Only setup is batched. Call the actual journal and serialization path below.
        let mut last = 0;
        for n in [100, 1000, 10000] {
            let items:Vec<_>=(last..n).map(|i|json!({"id":format!("m{i}"),"at":i+1,
                "content":"테스트 메시지입니다. ".repeat(8),"role":if i%2==0{"user"}else{"assistant"},
                "detail":if i%2==0{String::new()}else{"x".repeat(1024)}})).collect();
            j.execute("append", &json!({"id":id,"items":items}))
                .unwrap();
            last = n;
            let list = || {
                let mut page = j.execute("list", &json!({"page":"session"})).unwrap();
                page["events"] = media.log_page(i64::MAX, "").unwrap();
                assert_eq!(page["events"]["events"].as_array().unwrap().len(), 80);
                serde_json::to_vec(&page).unwrap()
            };
            let size = list().len();
            let mut times = vec![];
            for _ in 0..31 {
                let start = Instant::now();
                drop(black_box(list()));
                times.push(start.elapsed().as_micros());
            }
            measurement("library_session_first_page_20000", n, times, size);
            probe("conversation_miss", n, || {
                j.past_chat(&id, "absent", i64::MAX as u64)
            });
            probe("messages_only", n, || {
                let db = j.0.lock().unwrap();
                let items = Journal::messages(&db, &id, i64::MAX).unwrap();
                assert!(items.len() <= 81);
                serde_json::to_vec(&items).unwrap()
            });
        }
    }
    // This process created this exact leaf exclusively. Keep other temp files intact.
    fs::remove_dir_all(&dir).unwrap();
}
