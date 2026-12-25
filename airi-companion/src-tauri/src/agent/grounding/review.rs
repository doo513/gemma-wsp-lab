//! A short, closed citation record per claim. Claims can survive a truncated
//! tail. A request for another tool is always parsed atomically.
use super::*;

fn choices(values: &[String]) -> String {
    values
        .iter()
        .map(|v| json!(v).to_string())
        .collect::<Vec<_>>()
        .join(" | ")
}
fn grammar(ids: &[String], groups: &[Vec<String>], tools: &[&str]) -> String {
    let entries = if groups.is_empty() && ids.len() == 1 {
        "claim".to_owned()
    } else if groups.is_empty() {
        format!(
            "claim (\"\\n\" claim){{0,{}}}",
            ids.len().saturating_sub(1).min(1)
        )
    } else {
        groups
            .iter()
            .map(|ids| format!("(\"-\" | ({}) line)", choices(ids)))
            .collect::<Vec<_>>()
            .join(" \"\\n\" ")
    };
    let extra = if tools.is_empty() {
        String::new()
    } else {
        let allowed = choices(&tools.iter().map(|x| x.to_string()).collect::<Vec<_>>());
        format!(r##" | "+" ({allowed}) " " [^#\x00-\x1F]{{0,36}} "#""##)
    };
    let width = if groups.len() >= 3 { 50 } else { 78 };
    format!(
        r##"root ::= "?" | {entries}{extra}
claim ::= ({}) line
line ::= " " [^#\x00-\x1F]{{1,{width}}} "#""##,
        choices(ids)
    )
}

fn parse(
    raw: &str,
    finished: bool,
    ids: &[String],
    groups: &[Vec<String>],
    tools: &[&str],
) -> Value {
    let raw = raw.trim();
    if raw == "?" {
        return json!({"claims":[],"missing":true});
    }
    if let Some(arg) = raw.strip_prefix('+') {
        if finished && !arg.contains('\n') {
            if let Some((tool, q)) = arg.strip_suffix('#').and_then(|v| v.split_once(' ')) {
                if tools.contains(&tool) && !q.contains('#') && q.chars().count() <= 36 {
                    return json!({"claims":[],"missing":true,"followup":[{"action":tool,"query":q.trim()}]});
                }
            }
        }
        return json!({"claims":[],"missing":true,"invalid_format":true});
    }
    let mut claims = Vec::new();
    let mut missing = !finished;
    for (i, line) in raw.lines().enumerate() {
        if line.trim() == "-" {
            missing = true;
            continue;
        }
        let Some((key, text)) = line
            .trim()
            .strip_suffix('#')
            .and_then(|v| v.split_once(' '))
        else {
            missing = true;
            break;
        };
        let options = if groups.is_empty() {
            ids
        } else if let Some(g) = groups.get(i) {
            g
        } else {
            missing = true;
            break;
        };
        if !options.iter().any(|k| k == key)
            || text.trim().is_empty()
            || text.contains('#')
            || !quality::complete_line(text, if groups.len() >= 3 { 50 } else { 78 })
        {
            missing = true;
            continue;
        }
        claims.push(json!({"ref":key,"text":text.trim()}));
    }
    let bad = claims.is_empty() && raw != "-";
    json!({"claims":claims,"missing":missing||(!groups.is_empty()&&claims.len()!=groups.len()),"invalid_format":bad})
}

pub(super) async fn answer(
    cost: &mut Cost,
    sources: &Sources<'_>,
    settings: &AppSettings,
    messages: &[Value],
    ids: &[String],
    groups: &[Vec<String>],
    tools: &[&str],
) -> Result<Value, String> {
    let mut req = body(settings, PromptMode::Chat, 0, messages, &[]);
    let limit = if groups.is_empty() {
        if ids.len() == 1 {
            96
        } else {
            148
        }
    } else {
        (groups.len() * 60 + 16).min(256)
    };
    req["max_tokens"] = json!(limit);
    req["stream"] = json!(false);
    req["grammar"] = json!(grammar(ids, groups, tools));
    req.as_object_mut().unwrap().remove("repeat_penalty");
    let start = Instant::now();
    let result = complete(sources.state, settings, req).await?;
    let (tokens, hit) = stats(&result);
    let count = result["usage"]["completion_tokens"].as_u64().unwrap_or(0);
    let elapsed = start.elapsed().as_millis() as u64;
    cost.elapsed.push(elapsed);
    cost.output += count;
    cost.tokens += tokens;
    cost.cached += hit;
    let msg = &result["choices"][0];
    let parsed = parse(
        msg["message"]["content"].as_str().unwrap_or(""),
        msg["finish_reason"] == "stop",
        ids,
        groups,
        tools,
    );
    trace(
        sources.state,
        json!({"kind":"read_inference","run":sources.scope.episode,"lane":0,"stage":"review",
        "attempt":1,"inputTokens":tokens,"cachedTokens":hit,"outputTokens":count,"limit":limit,
        "finish":msg["finish_reason"],"parsed":parsed["invalid_format"]!=true,"elapsedMs":elapsed}),
    );
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_replies_never_execute_partial_calls_or_reassign_citations() {
        let ids = vec!["S1".into(), "S2".into()];
        let groups = vec![vec!["S1".into()], vec!["S2".into()]];
        let old = parse("S1 A#\nS2 unfinished", false, &ids, &groups, &[]);
        assert_eq!(old["claims"].as_array().unwrap().len(), 1);
        assert_eq!(old["missing"], true);
        assert_eq!(
            parse("S2 switched#", true, &ids, &groups, &[])["claims"],
            json!([])
        );
        assert!(
            parse("+query_memory x#", false, &ids, &[], &["query_memory"])
                .get("followup")
                .is_none()
        );
        assert_eq!(
            parse("+query_memory x#", true, &ids, &[], &["query_memory"])["followup"][0]["query"],
            "x"
        );
    }
}
