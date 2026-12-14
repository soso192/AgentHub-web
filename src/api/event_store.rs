//! 会话事件序号与持久化日志。
//!
//! 每次广播给 SSE 的事件在这里分配会话内单调递增的 `seq`，并追加到
//! `<数据目录>/event_logs/<session_id>.jsonl`。SSE 断线重连可带 `Last-Event-ID`，
//! 由 `/api/agent/{id}/events` 从这里补发；日志过旧时返回 `need_full_reload`。
//!
//! 同时维护每个会话的 `runStatus`（queued/running/completed/failed/aborted），
//! 供 `GET /api/agent/{id}/state` 判断是否真正结束。

use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::sync::{Mutex, OnceLock};
use tokio::sync::broadcast;

const MAX_LOG_BYTES: u64 = 4 * 1024 * 1024;
const KEEP_LINES: usize = 1000;

#[derive(Clone, Debug)]
pub struct RunStatus {
    pub status: String,
    pub last_seq: u64,
    pub last_event_at: String,
    pub finished_at: Option<String>,
    pub error: Option<String>,
}

impl Default for RunStatus {
    fn default() -> Self {
        Self {
            status: "idle".to_string(),
            last_seq: 0,
            last_event_at: String::new(),
            finished_at: None,
            error: None,
        }
    }
}

struct Inner {
    seq: HashMap<String, u64>,
    status: HashMap<String, RunStatus>,
}

static INNER: OnceLock<Mutex<Inner>> = OnceLock::new();

fn inner() -> &'static Mutex<Inner> {
    INNER.get_or_init(|| {
        Mutex::new(Inner {
            seq: HashMap::new(),
            status: HashMap::new(),
        })
    })
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339()
}

fn safe_name(session_id: &str) -> String {
    session_id
        .chars()
        .map(|ch| match ch {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' => ch,
            _ => '_',
        })
        .collect()
}

fn log_path(session_id: &str) -> std::path::PathBuf {
    crate::cc_web_dir()
        .join("event_logs")
        .join(format!("{}.jsonl", safe_name(session_id)))
}

fn append_line(session_id: &str, seq: u64, event: &Value) {
    let path = log_path(session_id);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let line = json!({ "seq": seq, "event": event }).to_string();
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    else {
        return;
    };
    if file.write_all(line.as_bytes()).is_err() || file.write_all(b"\n").is_err() {
        return;
    }
    let _ = file.flush();
    drop(file);

    // 简单保留策略：文件超过 4MB 时只保留最近 1000 条，避免无限增长。
    if std::fs::metadata(&path).map(|m| m.len() > MAX_LOG_BYTES).unwrap_or(false) {
        let Ok(file) = std::fs::File::open(&path) else {
            return;
        };
        let lines: Vec<String> = std::io::BufReader::new(file)
            .lines()
            .map_while(Result::ok)
            .collect();
        let keep = &lines[lines.len().saturating_sub(KEEP_LINES)..];
        let temp = path.with_extension("jsonl.tmp");
        if std::fs::write(&temp, keep.join("\n") + "\n").is_ok() {
            let _ = std::fs::rename(temp, &path);
        }
    }
}

/// 从会话事件日志里读已有的最大 seq。进程重启后内存里的 seq 会清空，
/// 但日志还在；不恢复的话新事件会从 1 重新编号，和旧 stream_end/seq 冲突。
fn read_log_max_seq(session_id: &str) -> u64 {
    use std::io::{Read, Seek, SeekFrom};

    let path = log_path(session_id);
    let Ok(mut file) = std::fs::File::open(&path) else {
        return 0;
    };
    let len = file.metadata().map(|meta| meta.len()).unwrap_or(0);
    if len == 0 {
        return 0;
    }

    // 只读日志尾部：seq 单调递增，最后一条可解析的 seq 就是最大值。
    // 正常情况 256KB 足够；遇到超大单行时逐步扩大，最坏才读完整文件（上限 4MB）。
    let mut read_size = len.min(256 * 1024);
    loop {
        let start = len.saturating_sub(read_size);
        if file.seek(SeekFrom::Start(start)).is_err() {
            return 0;
        }
        let mut bytes = Vec::with_capacity((len - start) as usize);
        if file.read_to_end(&mut bytes).is_err() {
            return 0;
        }
        let text = String::from_utf8_lossy(&bytes);
        let mut lines: Vec<&str> = text.lines().collect();
        // 从文件中间开始读时，第一行可能是半截，跳过。
        if start > 0 && !lines.is_empty() {
            lines.remove(0);
        }
        for line in lines.iter().rev() {
            let Ok(value) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if let Some(seq) = value.get("seq").and_then(Value::as_u64) {
                return seq;
            }
        }
        if start == 0 {
            return 0;
        }
        read_size = (read_size * 2).min(len);
    }
}

fn ensure_seq(inner: &mut Inner, session_id: &str) -> u64 {
    if let Some(seq) = inner.seq.get(session_id) {
        return *seq;
    }
    let seq = read_log_max_seq(session_id);
    inner.seq.insert(session_id.to_string(), seq);
    seq
}

/// 发布一个会话事件：分配 seq、写事件日志、更新状态、再广播给 SSE。
pub fn publish(
    session_id: &str,
    tx: Option<&broadcast::Sender<String>>,
    mut event: Value,
) -> u64 {
    let seq = {
        let mut inner = inner().lock().unwrap_or_else(|e| e.into_inner());
        let current = ensure_seq(&mut inner, session_id);
        let seq = current + 1;
        inner.seq.insert(session_id.to_string(), seq);
        let status = inner
            .status
            .entry(session_id.to_string())
            .or_default();
        status.last_seq = seq;
        status.last_event_at = now();
        if event.get("type").and_then(Value::as_str) == Some("error") {
            status.status = "failed".to_string();
            status.finished_at = Some(now());
            status.error = event
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_string);
        } else if event.get("type").and_then(Value::as_str) == Some("stream_end") {
            if status.status != "failed" {
                status.status = "completed".to_string();
            }
            status.finished_at = Some(now());
        }
        seq
    };
    event["seq"] = json!(seq);
    append_line(session_id, seq, &event);
    // 同一个事件再发一份到页面级全局流（多会话共用一个 /api/events）。
    crate::api::events::publish_global(session_id, seq, &event);
    crate::ai::streaming::send_event(tx, event);
    seq
}

pub fn set_status(session_id: &str, status: &str, error: Option<String>) {
    let mut inner = inner().lock().unwrap_or_else(|e| e.into_inner());
    let entry = inner.status.entry(session_id.to_string()).or_default();
    entry.status = status.to_string();
    entry.error = error;
    entry.last_event_at = now();
    if matches!(status, "completed" | "failed" | "aborted") {
        entry.finished_at = Some(now());
    }
}

pub fn set_running(session_id: &str) {
    set_status(session_id, "running", None);
}

pub fn status_json(session_id: &str) -> Value {
    let mut inner = inner().lock().unwrap_or_else(|e| e.into_inner());
    let log_seq = ensure_seq(&mut inner, session_id);
    let status = inner.status.get(session_id).cloned().unwrap_or_default();
    json!({
        "runStatus": status.status,
        "lastSeq": status.last_seq.max(log_seq),
        "lastEventAt": status.last_event_at,
        "finishedAt": status.finished_at,
        "error": status.error,
    })
}

pub fn last_seq(session_id: &str) -> u64 {
    let mut inner = inner().lock().unwrap_or_else(|e| e.into_inner());
    ensure_seq(&mut inner, session_id)
}

/// 读取 `seq > after` 的事件。`Err(true)` 表示日志过旧，需要整段重载会话。
pub fn read_after(session_id: &str, after: u64) -> Result<Vec<String>, bool> {
    let path = log_path(session_id);
    if !path.is_file() {
        return if after == 0 { Ok(Vec::new()) } else { Err(true) };
    }
    let Ok(file) = std::fs::File::open(&path) else {
        return if after == 0 { Ok(Vec::new()) } else { Err(true) };
    };
    let mut events = Vec::new();
    let mut min_seq = u64::MAX;
    for line in std::io::BufReader::new(file).lines().map_while(Result::ok) {
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(seq) = value.get("seq").and_then(Value::as_u64) else {
            continue;
        };
        min_seq = min_seq.min(seq);
        if seq > after {
            if let Some(event) = value.get("event") {
                events.push(event.to_string());
            }
        }
    }
    // 日志已经不包含 after 的后续起点：例如只保留了 501..1500，而客户端从 10 重连。
    if after > 0 && min_seq != u64::MAX && after < min_seq.saturating_sub(1) {
        return Err(true);
    }
    Ok(events)
}
