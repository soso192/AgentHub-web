//! 年结助手：单一固定会话，供开发版/实施版的「年结助手」页签使用。

use actix_web::{web, HttpResponse};
use chrono::Utc;
use crate::ai::year_end as config;
use crate::models::Session;
use crate::AppState;

/// 找到（没有则创建）年结助手唯一会话。
///
/// 会话记录里 `profile == "year_end"` 作为标识；内容持久化在 sessions.json，
/// 重启后继续复用同一个上下文（Claude 侧通过 agent_session_id 恢复）。
pub fn ensure_session(data: &AppState) -> Result<String, String> {
    {
        let sessions = data.sessions.read().unwrap_or_else(|e| e.into_inner());
        if let Some((id, _)) = sessions
            .iter()
            .find(|(_, session)| session.profile.as_deref() == Some(config::PROFILE))
        {
            return Ok(id.clone());
        }
    }

    let cwd = config::ensure_workspace()?.to_string_lossy().to_string();
    let model = {
        let registry = data.registry.read().unwrap_or_else(|e| e.into_inner());
        registry
            .get_handle("claude")
            .map(|handle| handle.read().unwrap_or_else(|e| e.into_inner()).default_model().to_string())
            .unwrap_or_default()
    };
    let session_id = uuid::Uuid::new_v4().to_string();
    let now = Utc::now();
    let session = Session {
        id: session_id.clone(),
        assistant: "claude".to_string(),
        cwd,
        model,
        messages: Vec::new(),
        created_at: now,
        updated_at: now,
        history_context: None,
        name: Some(config::SESSION_NAME.to_string()),
        agent_session_id: None,
        history_already_sent: false,
        artifact_dir: None,
        profile: Some(config::PROFILE.to_string()),
    };

    // 二次检查，避免并发请求各创建一个会话。
    let mut sessions = data.sessions.write().unwrap_or_else(|e| e.into_inner());
    if let Some((id, _)) = sessions
        .iter()
        .find(|(_, existing)| existing.profile.as_deref() == Some(config::PROFILE))
    {
        return Ok(id.clone());
    }
    sessions.insert(session_id.clone(), session);
    crate::save_sessions_to_disk(&sessions);
    drop(sessions);

    let (tx, _) = tokio::sync::broadcast::channel::<String>(1024);
    data.events_tx.write().unwrap_or_else(|e| e.into_inner()).insert(session_id.clone(), tx);
    log::info!("[year-end] created assistant session={}", session_id);
    Ok(session_id)
}

/// GET /api/year-end/session —— 获取（必要时创建）年结助手唯一会话。
pub async fn get_session(data: web::Data<AppState>) -> HttpResponse {
    match ensure_session(&data) {
        Ok(session_id) => HttpResponse::Ok().json(serde_json::json!({
            "success": true,
            "sessionId": session_id,
            "name": config::SESSION_NAME,
            "kb": {
                "server": config::MCP_SERVER_NAME,
                "url": config::MCP_URL
            }
        })),
        Err(error) => {
            log::error!("[year-end] ensure session failed: {}", error);
            HttpResponse::InternalServerError().json(serde_json::json!({
                "success": false,
                "error": error
            }))
        }
    }
}

fn kill_pid(pid: u32) {
    #[cfg(target_os = "windows")]
    {
        use std::process::Command;
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .output();
    }
    #[cfg(not(target_os = "windows"))]
    {
        unsafe {
            libc::kill(pid as i32, libc::SIGTERM);
        }
    }
}

/// POST /api/year-end/reset —— 清空当前年结对话，仍复用同一个会话记录。
pub async fn reset(data: web::Data<AppState>) -> HttpResponse {
    let session_id = match ensure_session(&data) {
        Ok(id) => id,
        Err(error) => {
            return HttpResponse::InternalServerError().json(serde_json::json!({
                "success": false,
                "error": error
            }))
        }
    };

    let pid = data
        .running_pids
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&session_id);
    let was_running = pid.is_some()
        || data
            .streaming_sessions
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .contains(&session_id);
    if let Some(pid) = pid {
        kill_pid(pid);
    }
    data.streaming_sessions
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&session_id);
    data.streaming_state
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&session_id);

    // 杀掉常驻 Claude 进程并清空 Claude 会话 id；下一轮从全新会话开始。
    {
        let registry = data.registry.read().unwrap_or_else(|e| e.into_inner());
        if let Some(handle) = registry.get_handle("claude") {
            handle
                .read()
                .unwrap_or_else(|e| e.into_inner())
                .delete_session(&session_id);
        }
    }

    {
        let mut sessions = data.sessions.write().unwrap_or_else(|e| e.into_inner());
        if let Some(session) = sessions.get_mut(&session_id) {
            session.messages.clear();
            session.agent_session_id = None;
            session.history_context = None;
            session.history_already_sent = false;
            session.updated_at = Utc::now();
        }
        crate::save_sessions_to_disk(&sessions);
    }

    if was_running {
        crate::api::prompt_outbox::mark_session(&session_id, "failed", Some("已清空对话".to_string()));
        let tx = data
            .events_tx
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&session_id)
            .cloned();
        crate::api::event_store::publish(
            &session_id,
            tx.as_ref(),
            serde_json::json!({"type": "stream_end"}),
        );
    }
    crate::api::event_store::set_status(&session_id, "idle", None);
    log::info!("[year-end] reset session={}", session_id);
    HttpResponse::Ok().json(serde_json::json!({
        "success": true,
        "sessionId": session_id
    }))
}
