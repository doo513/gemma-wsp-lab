use super::*;

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct PersonalMemory {
    revision: u64,
    rules: Vec<Value>,
    watches: Vec<Value>,
    feedback: std::collections::BTreeMap<String, i32>,
}

fn is_notice(message: &StoredMessage) -> bool {
    message
        .id
        .as_deref()
        .is_some_and(|id| id.starts_with("notice:"))
}

// A stale renderer snapshot can arrive after the native outbox has committed a message.
pub(super) fn merge_notices(
    mut incoming: Vec<StoredMessage>,
    stored: &[StoredMessage],
) -> Vec<StoredMessage> {
    let mut seen = std::collections::HashSet::new();
    incoming.retain(|message| {
        !is_notice(message)
            || (seen.insert(message.id.clone())
                && stored
                    .iter()
                    .any(|old| old.id == message.id && is_notice(old)))
    });
    for (index, notice) in stored.iter().enumerate().filter(|(_, m)| is_notice(m)) {
        if let Some(existing) = incoming.iter_mut().find(|m| m.id == notice.id) {
            *existing = notice.clone();
        } else {
            incoming.insert(index.min(incoming.len()), notice.clone());
        }
    }
    incoming
}

#[tauri::command]
pub fn session_personal_memory(
    state: State<AppState>,
    sessions: State<ChatSessions>,
    session_id: String,
) -> Result<PersonalMemory, String> {
    let _guard = sessions.0.lock().unwrap();
    Ok(session(&directory(&state), &session_id)?.personal)
}

#[tauri::command]
pub fn other_session_preferences(
    state: State<AppState>,
    sessions: State<ChatSessions>,
    session_id: String,
) -> Result<Value, String> {
    let _guard = sessions.0.lock().unwrap();
    let mut rules = Vec::new();
    let mut feedback = std::collections::BTreeMap::<String, i32>::new();
    for entry in fs::read_dir(directory(&state)).map_err(|e| e.to_string())? {
        let file = entry.map_err(|e| e.to_string())?.path();
        if !file
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("session-") && n.ends_with(".json"))
        {
            continue;
        }
        let Some(record) = read::<ChatSession>(&file)? else {
            continue;
        };
        if record.meta.session_id == session_id {
            continue;
        }
        rules.extend(
            record
                .personal
                .rules
                .into_iter()
                .filter(|rule| rule["scope"] == "global"),
        );
        for (key, value) in record.personal.feedback {
            let entry = feedback.entry(key).or_default();
            *entry = entry.saturating_add(value);
        }
    }
    Ok(json!({ "rules": rules, "feedback": feedback }))
}

#[tauri::command]
pub fn save_personal_memory(
    state: State<AppState>,
    sessions: State<ChatSessions>,
    session_id: String,
    mut memory: PersonalMemory,
) -> Result<PersonalMemory, String> {
    let _guard = sessions.0.lock().unwrap();
    let root = directory(&state);
    let mut record = session(&root, &session_id)?;
    if record.personal.revision != memory.revision {
        return Err("memory_revision_conflict".into());
    }
    if serde_json::to_vec(&memory)
        .map_err(|e| e.to_string())?
        .len()
        > 8 * 1024 * 1024
    {
        return Err("이 대화의 기억 저장 한도에 도달했습니다.".into());
    }
    for watch in &memory.watches {
        if watch["status"] == "delivered"
            && !record
                .personal
                .watches
                .iter()
                .any(|w| w["id"] == watch["id"] && w["status"] == "delivered")
        {
            return Err("전달 확인은 대화에 알림을 저장할 때만 가능합니다.".into());
        }
    }
    memory.revision += 1;
    record.personal = memory.clone();
    write_json(&path(&root, &session_id)?, &record)?;
    Ok(memory)
}

fn deliver(record: &mut ChatSession, watch_id: &str) -> Result<Option<StoredMessage>, String> {
    let id = format!("notice:{watch_id}");
    if record.messages.iter().any(|m| m.id.as_ref() == Some(&id)) {
        return Ok(None);
    }
    let watch = record
        .personal
        .watches
        .iter_mut()
        .find(|w| w["id"] == watch_id)
        .ok_or("알림을 찾을 수 없습니다.")?;
    if watch["status"] != "confirmed" {
        return Ok(None);
    }
    let text = watch["message"]
        .as_str()
        .filter(|text| !text.trim().is_empty())
        .ok_or("확인한 알림 메시지가 없습니다.")?;
    let mut proof = watch["proof"].clone();
    let event_id = proof["eventId"].as_str().map(str::to_owned);
    if proof["sessionId"] == record.meta.session_id {
        if let Some(event_id) = event_id {
            proof["conversationEventId"] = json!(event_id);
        }
    }
    let sources = if proof["recordId"].is_string() || proof["conversationEventId"].is_string() {
        vec![proof]
    } else {
        Vec::new()
    };
    let message = StoredMessage {
        reply_inputs: None,
        chat: ChatMessage {
            role: "assistant".into(),
            content: json!(text),
        },
        id: Some(id),
        sources,
        activity: None,
    };
    watch["status"] = json!("delivered");
    watch["deliveredAt"] = json!(current_unix_ms());
    record.personal.revision += 1;
    record.meta.updated_at = current_unix_ms();
    record.messages.push(message.clone());
    Ok(Some(message))
}

#[tauri::command]
pub fn deliver_session_notice(
    state: State<AppState>,
    sessions: State<ChatSessions>,
    session_id: String,
    watch_id: String,
) -> Result<Value, String> {
    let _guard = sessions.0.lock().unwrap();
    let root = directory(&state);
    let mut record = session(&root, &session_id)?;
    let message = deliver(&mut record, &watch_id)?;
    if message.is_some() {
        write_json(&path(&root, &session_id)?, &record)?;
    }
    // Return the canonical saved message on retry after a lost IPC response.
    let id = format!("notice:{watch_id}");
    let saved = record.messages.iter().find(|m| m.id.as_ref() == Some(&id));
    Ok(json!({"message":saved,"memory":record.personal}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn delivery_and_status_survive_restart_and_stale_chat_saves() {
        let mut record = new_session("conversation".into(), vec![]);
        record
            .personal
            .watches
            .push(json!({"id":"w","status":"waiting"}));
        assert!(deliver(&mut record, "w").unwrap().is_none());
        record.personal.watches[0] =
            json!({"id":"w","status":"confirmed","message":"완료","proof":{"at":12}});
        assert!(deliver(&mut record, "w").unwrap().is_some());
        let mut loaded: ChatSession =
            serde_json::from_slice(&serde_json::to_vec(&record).unwrap()).unwrap();
        assert!(deliver(&mut loaded, "w").unwrap().is_none());
        assert_eq!(loaded.personal.watches[0]["status"], "delivered");
        assert_eq!(merge_notices(vec![], &loaded.messages).len(), 1);
        assert_eq!(
            merge_notices(loaded.messages.clone(), &loaded.messages).len(),
            1
        );
    }
}
