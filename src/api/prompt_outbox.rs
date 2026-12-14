//! 提示词提交 outbox（至少一次提交 + 幂等）。
//!
//! 前端带 `client_request_id` 调 `/api/agent/{id}/start` 时，这里先落一条记录，
//! 再启动 Claude。同一个 ID 的重复请求直接返回原结果，不重复写用户消息/启动进程。
//!
//! 文件：`<数据目录>/prompt_outbox.json`。服务启动时 `recover()` 把上次进程
//! 留下的 pending/submitting 标记为 failed（避免 UI 永远显示“提交中”）。

use serde::{Deserialize, Serialize};
use std::io::Write;
use std::sync::{Mutex, OnceLock};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutboxItem {
    pub prompt_id: String,
    pub client_request_id: String,
    pub session_id: String,
    pub content: String,
    #[serde(default)]
    pub display_content: Option<String>,
    pub status: String,
    #[serde(default)]
    pub attempts: u32,
    #[serde(default)]
    pub last_error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Default, Serialize, Deserialize)]
struct Store {
    #[serde(default)]
    items: Vec<OutboxItem>,
}

static STORE: OnceLock<Mutex<Store>> = OnceLock::new();

fn path() -> std::path::PathBuf {
    crate::cc_web_dir().join("prompt_outbox.json")
}

fn store() -> &'static Mutex<Store> {
    STORE.get_or_init(|| {
        let store = std::fs::read_to_string(path())
            .ok()
            .and_then(|text| serde_json::from_str::<Store>(&text).ok())
            .unwrap_or_default();
        Mutex::new(store)
    })
}

fn persist(store: &Store) {
    let path = path();
    let temp = path.with_extension("json.tmp");
    let Ok(text) = serde_json::to_string_pretty(store) else {
        return;
    };
    if let Ok(mut file) = std::fs::File::create(&temp) {
        if file.write_all(text.as_bytes()).is_ok() {
            let _ = std::fs::rename(temp, path);
        }
    }
}

pub enum Begin {
    New(String),
    Duplicate(OutboxItem),
}

/// 登记一次提交；同一个 client_request_id 已有非 failed 记录时返回 Duplicate。
pub fn begin(
    client_request_id: &str,
    session_id: &str,
    content: &str,
    display_content: Option<&str>,
) -> Begin {
    let mut store = store().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(existing) = store
        .items
        .iter()
        .find(|item| item.client_request_id == client_request_id && item.status != "failed")
    {
        return Begin::Duplicate(existing.clone());
    }
    let now = chrono::Utc::now().to_rfc3339();
    let prompt_id = uuid::Uuid::new_v4().to_string();
    store.items.push(OutboxItem {
        prompt_id: prompt_id.clone(),
        client_request_id: client_request_id.to_string(),
        session_id: session_id.to_string(),
        content: content.to_string(),
        display_content: display_content.map(str::to_string),
        status: "pending".to_string(),
        attempts: 0,
        last_error: None,
        created_at: now.clone(),
        updated_at: now,
    });
    // 只保留最近 500 条，避免无限增长。
    if store.items.len() > 500 {
        let drain = store.items.len() - 500;
        store.items.drain(0..drain);
    }
    persist(&store);
    Begin::New(prompt_id)
}

pub fn mark(
    client_request_id: Option<&str>,
    status: &str,
    error: Option<String>,
) {
    let Some(client_request_id) = client_request_id else {
        return;
    };
    let mut store = store().lock().unwrap_or_else(|e| e.into_inner());
    let now = chrono::Utc::now().to_rfc3339();
    for item in store
        .items
        .iter_mut()
        .filter(|item| item.client_request_id == client_request_id)
    {
        item.status = status.to_string();
        item.updated_at = now.clone();
        if status == "submitting" {
            item.attempts += 1;
        }
        if error.is_some() {
            item.last_error = error.clone();
        }
    }
    persist(&store);
}

/// 按会话标记未完成项（中止时用）。
pub fn mark_session(session_id: &str, status: &str, error: Option<String>) {
    let mut store = store().lock().unwrap_or_else(|e| e.into_inner());
    let now = chrono::Utc::now().to_rfc3339();
    for item in store
        .items
        .iter_mut()
        .filter(|item| item.session_id == session_id && !matches!(item.status.as_str(), "completed" | "failed"))
    {
        item.status = status.to_string();
        item.updated_at = now.clone();
        item.last_error = error.clone();
    }
    persist(&store);
}

/// 服务启动时调用：上次进程留下的 pending/submitting 不会再执行，标记为 failed。
pub fn recover() -> usize {
    let mut store = store().lock().unwrap_or_else(|e| e.into_inner());
    let now = chrono::Utc::now().to_rfc3339();
    let mut recovered = 0;
    for item in store.items.iter_mut() {
        if item.status == "pending" || item.status == "submitting" {
            item.status = "failed".to_string();
            item.last_error = Some("客户端进程重启，任务未完成，请重新发送".to_string());
            item.updated_at = now.clone();
            recovered += 1;
        }
    }
    if recovered > 0 {
        persist(&store);
    }
    recovered
}
