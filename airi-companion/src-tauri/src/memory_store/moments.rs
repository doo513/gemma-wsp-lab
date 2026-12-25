//! Derived, query-local time groups. Inputs have already been cut to one
//! immutable scope. No second log to retain, evict or repair on correction.
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};

pub(crate) fn attach(data: &mut Value) {
    let Some(rows) = data["evidence"].as_array() else {
        return;
    };
    let gaps: Vec<_> = data["gaps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|g| g["atMs"].as_u64())
        .collect();
    let mut ordered: Vec<_> = rows
        .iter()
        .enumerate()
        .take(24)
        .filter_map(|(i, r)| {
            let kind = r["kind"].as_str()?;
            if !matches!(
                kind,
                "asr" | "caption" | "speech_summary" | "frame" | "observation" | "page_summary"
            ) {
                return None;
            }
            Some((r["atMs"].as_u64()?, i))
        })
        .collect();
    if ordered.is_empty() {
        return;
    }
    ordered.sort_unstable();
    let mut groups = Vec::new();
    let mut marks = Vec::new();
    let mut rest = ordered.as_slice();
    while let Some(&(start, _)) = rest.first() {
        let n = rest
            .iter()
            .take_while(|(t, _)| *t - start <= 3000 && !gaps.iter().any(|g| start < *g && *g <= *t))
            .count();
        let group = &rest[..n];
        rest = &rest[n..];
        let mut members = vec![];
        let mut origins = HashSet::new();
        let mut fields = BTreeMap::new();
        let mut conflict = HashSet::new();
        let mut uncertain = 0;
        for &(t, i) in group {
            let row = &rows[i];
            let kind = &row["kind"];
            let weak = row["status"] == "uncertain" || kind == "asr" || row["basis"] == "uncertain";
            uncertain += usize::from(weak);
            if matches!(kind.as_str(), Some("frame" | "caption" | "asr")) {
                if let Some(id) = row["id"].as_str() {
                    origins.insert(id);
                }
            } else {
                origins.extend(
                    row["refs"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str),
                );
            }
            members.push(json!({"id":row["id"],"atMs":t,"kind":kind}));
            for attr in row["attributes"].as_array().into_iter().flatten() {
                if let (Some(subject), Some(field), Some(value)) = (
                    attr["entity"].as_str(),
                    attr["field"].as_str(),
                    attr["value"].as_str(),
                ) {
                    // Values at different instants can be a legitimate transition.
                    if let Some((old, j)) = fields.get(&(t, subject, field)) {
                        if *old != value {
                            conflict.insert(i);
                            conflict.insert(*j);
                        }
                    } else {
                        fields.insert((t, subject, field), (value, i));
                    }
                }
            }
        }
        let mut ids = origins.into_iter().collect::<Vec<_>>();
        ids.sort_unstable();
        let status = if !conflict.is_empty() {
            "conflict"
        } else if uncertain == n {
            "uncertain"
        } else if uncertain > 0 {
            "mixed"
        } else {
            "observed"
        };
        let index = groups.len();
        for &(_, i) in group {
            marks.push((i, index, conflict.contains(&i)));
        }
        groups.push(json!({"startMs":start,"endMs":group[n-1].0,"members":members,"originalIds":ids,"status":status}));
    }
    for (i, index, conflict) in marks {
        data["evidence"][i]["moment"] = json!(index);
        if conflict {
            data["evidence"][i]["status"] = json!("conflict");
        }
    }
    data["moments"] = json!(groups);
}

#[test]
fn separate_clocks_gaps_conflicts_and_untrusted_sources() {
    let mut x = json!({"gaps":[{"atMs":1200}],"evidence":[
        {"id":"a","atMs":1000,"kind":"observation","refs":["frame-a"],"attributes":[{"entity":"x","field":"n","value":"1"}]},
        {"id":"b","atMs":1000,"kind":"observation","refs":["frame-b"],"attributes":[{"entity":"x","field":"n","value":"2"}]},
        {"id":"c","atMs":1100,"kind":"caption"},
        {"id":"d","atMs":1200,"kind":"asr"},
        {"id":"e","atMs":1220,"kind":"speech_summary","refs":["d"]},
        {"id":"private","atMs":1200,"kind":"chat"},
        {"id":"viewer","atMs":1200,"kind":"audience"},
        {"id":"f","atMs":5200,"kind":"frame"}]});
    attach(&mut x);
    assert_eq!(x["moments"].as_array().unwrap().len(), 3);
    assert_eq!(x["moments"][0]["status"], "conflict");
    assert_eq!(x["evidence"][1]["status"], "conflict");
    assert_eq!(x["moments"][1]["originalIds"], json!(["d"]));
    assert!(!x["moments"].to_string().contains("viewer"));
    assert!(!x["moments"].to_string().contains("private"));
}
