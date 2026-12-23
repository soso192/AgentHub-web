use actix_web::{web, HttpResponse};
use crate::AppState;

pub async fn list_sessions(data: web::Data<AppState>) -> HttpResponse {
    let sessions = data.sessions.read().unwrap_or_else(|e| e.into_inner());
    let streaming = data.streaming_sessions.read().unwrap_or_else(|e| e.into_inner());
    // 年结助手等专用画像会话有独立页签，不在普通聊天会话列表里展示。
    let mut session_list: Vec<serde_json::Value> = sessions
        .iter()
        .filter(|(_, session)| session.profile.is_none())
        .map(|(id, session)| {
        serde_json::json!({
            "id": id,
            "assistant": session.assistant,
            "cwd": session.cwd,
            "model": session.model,
            "messageCount": session.messages.len(),
            "firstMessage": session.messages.first().map(|m| m.content.clone()).unwrap_or_default(),
            "name": session.name.clone(),
            "created": session.created_at.to_rfc3339(),
            "modified": session.updated_at.to_rfc3339(),
            "isStreaming": streaming.contains(id),
            // 本会话对应的 claude 会话 id。前端靠它判断"同一个 claude 会话是否已经有 cc-web 会话了"，
            // 避免每次点「继续会话」都新建一个副本（见 app.js 的 resumeSessionFromUrl）。
            "agent_session_id": session.agent_session_id,
        })
    })
    .collect();

    // Sort by modified time, newest first
    session_list.sort_by(|a, b| {
        let a_time = a.get("modified").and_then(|v| v.as_str()).unwrap_or("");
        let b_time = b.get("modified").and_then(|v| v.as_str()).unwrap_or("");
        b_time.cmp(a_time)
    });

    HttpResponse::Ok().json(serde_json::json!({
        "sessions": session_list
    }))
}

pub async fn get_session(
    data: web::Data<AppState>,
    path: web::Path<String>,
) -> HttpResponse {
    let session_id = path.into_inner();
    let sessions = data.sessions.read().unwrap();

    if let Some(session) = sessions.get(&session_id) {
        // Build messages array, potentially with streaming state injected
        let mut messages = session.messages.clone();
        
        // Check if there's active streaming state for this session.
        // 必须同时确认会话仍在执行：result 之后可能残留一份 streaming_state，
        // 如果只看缓存，刷新时会一直显示 "(streaming...)"。
        let is_streaming = data.streaming_sessions.read().unwrap().contains(&session_id);
        let streaming_state = data.streaming_state.read().unwrap();
        if is_streaming {
        if let Some(state) = streaming_state.get(&session_id) {
            // If the last message is from assistant, update it with streaming state
            if let Some(last_msg) = messages.last_mut() {
                if last_msg.role == "assistant" {
                    last_msg.content = if state.final_result.is_empty() {
                        "(streaming...)".to_string()
                    } else {
                        state.final_result.clone()
                    };
                    last_msg.content_blocks = if state.content_blocks.is_empty() {
                        None
                    } else {
                        Some(state.content_blocks.clone())
                    };
                } else {
                    // Add a new assistant message from streaming state
                    messages.push(crate::models::Message {
                        role: "assistant".to_string(),
                        content: if state.final_result.is_empty() {
                            "(streaming...)".to_string()
                        } else {
                            state.final_result.clone()
                        },
                        timestamp: state.last_updated.timestamp_millis(),
                        content_blocks: if state.content_blocks.is_empty() {
                            None
                        } else {
                            Some(state.content_blocks.clone())
                        },
                        assistant: Some(state.assistant_name.clone()),
                        display_content: None,
                    });
                }
            }
        }
        }

        HttpResponse::Ok().json(serde_json::json!({
            "sessionId": session.id,
            "assistant": session.assistant,
            "cwd": session.cwd,
            "model": session.model,
            "name": session.name.clone(),
            "messages": messages,
            "created": session.created_at.to_rfc3339(),
            "modified": session.updated_at.to_rfc3339(),
            "agent_session_id": session.agent_session_id.clone(),
            "artifact_dir": session.artifact_dir.clone(),
        }))
    } else {
        HttpResponse::NotFound().json(serde_json::json!({
            "error": "Session not found"
        }))
    }
}

#[derive(serde::Deserialize)]
pub struct RenameSessionRequest {
    #[serde(default)]
    pub name: Option<String>,
}

/// PATCH /api/sessions/{id}/name —— 修改会话名称（存 sessions.json 的 name 字段）。
/// name 为空表示恢复默认（列表改回显示 firstMessage）。
pub async fn rename_session(
    data: web::Data<AppState>,
    path: web::Path<String>,
    body: web::Json<RenameSessionRequest>,
) -> HttpResponse {
    let session_id = path.into_inner();
    let name = body.name.as_deref().unwrap_or("").trim().to_string();
    if name.chars().count() > 100 {
        return HttpResponse::BadRequest().json(serde_json::json!({
            "error": "会话名称不能超过 100 个字符"
        }));
    }
    let mut sessions = data.sessions.write().unwrap_or_else(|e| e.into_inner());
    if let Some(session) = sessions.get_mut(&session_id) {
        session.name = if name.is_empty() { None } else { Some(name) };
    } else {
        return HttpResponse::NotFound().json(serde_json::json!({
            "error": "Session not found"
        }));
    }
    crate::save_sessions_to_disk(&sessions);
    HttpResponse::Ok().json(serde_json::json!({ "ok": true }))
}

pub async fn delete_session(
    data: web::Data<AppState>,
    path: web::Path<String>,
) -> HttpResponse {
    let session_id = path.into_inner();
    let mut sessions = data.sessions.write().unwrap();

    if let Some(session) = sessions.remove(&session_id) {
        crate::save_sessions_to_disk(&sessions);
        drop(sessions);
        // Remove from the appropriate assistant (handle-based, no registry write lock)
        let registry = data.registry.read().unwrap();
        if let Some(handle) = registry.get_handle(&session.assistant) {
            let assistant = handle.read().unwrap();
            assistant.delete_session(&session_id);
        }
        HttpResponse::Ok().json(serde_json::json!({ "ok": true }))
    } else {
        HttpResponse::NotFound().json(serde_json::json!({
            "error": "Session not found"
        }))
    }
}
