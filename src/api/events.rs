//! 页面级全局 SSE：一个页面/标签页只建一条 `/api/events` 连接，
//! 通过订阅集合接收多个会话的事件。
//!
//! 事件同时保留会话内序号（`session_seq`）和全局序号（`seq`）：
//! - `seq` 写入 SSE `id:`，浏览器重连时自动带 `Last-Event-ID`，用于全局补播；
//! - `session_seq` 与会话事件日志中的序号一致，前端按会话分发/去重。
//!
//! 全局事件日志位于 `<数据目录>/event_logs/global.jsonl`，超过大小上限时
//! 只保留最近若干条；日志过旧无法补播时发送 `resync`，由前端重新拉取会话状态。

use actix_web::{web, HttpRequest, HttpResponse};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};
use tokio::sync::broadcast;

const MAX_LOG_BYTES: u64 = 8 * 1024 * 1024;
const KEEP_LINES: usize = 2000;
const BROADCAST_CAPACITY: usize = 4096;

struct ClientEntry {
    token: u64,
    /// 前端订阅集合的版本号；旧请求晚到时不覆盖新集合。
    revision: u64,
    sessions: HashSet<String>,
}

struct Hub {
    tx: broadcast::Sender<Value>,
    seq: AtomicU64,
    next_token: AtomicU64,
    clients: RwLock<HashMap<String, ClientEntry>>,
    /// 串行化“分配 seq -> 写日志 -> 广播”，保证三者的顺序一致。
    publish_lock: Mutex<()>,
    log_lock: Mutex<()>,
}

static HUB: OnceLock<Hub> = OnceLock::new();

fn hub() -> &'static Hub {
    HUB.get_or_init(|| Hub {
        tx: broadcast::channel(BROADCAST_CAPACITY).0,
        // 进程重启后全局 seq 必须接着日志里的最大值，否则浏览器带来的
        // Last-Event-ID 会比新事件还大，导致新事件被当成重复丢弃。
        seq: AtomicU64::new(read_max_seq()),
        next_token: AtomicU64::new(0),
        clients: RwLock::new(HashMap::new()),
        publish_lock: Mutex::new(()),
        log_lock: Mutex::new(()),
    })
}

fn log_path() -> PathBuf {
    crate::cc_web_dir()
        .join("event_logs")
        .join("global.jsonl")
}

fn read_max_seq() -> u64 {
    let path = log_path();
    let Ok(file) = std::fs::File::open(&path) else {
        return 0;
    };
    let mut max_seq = 0;
    for line in std::io::BufReader::new(file).lines().map_while(Result::ok) {
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let Some(seq) = value.get("seq").and_then(Value::as_u64) {
            max_seq = max_seq.max(seq);
        }
    }
    max_seq
}

fn append_log(payload: &Value) {
    let path = log_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let guard = hub().log_lock.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    else {
        return;
    };
    let line = payload.to_string();
    if file.write_all(line.as_bytes()).is_err() || file.write_all(b"\n").is_err() {
        return;
    }
    let _ = file.flush();
    drop(file);

    if std::fs::metadata(&path)
        .map(|meta| meta.len() > MAX_LOG_BYTES)
        .unwrap_or(false)
    {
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
    drop(guard);
}

/// 把一个已分配会话内序号的事件发布到全局流。
///
/// `event` 会复制一份，`seq` 改成全局序号，`session_seq` 保留会话内序号；
/// 原有字段（type/content/...）保持不变，前端可以直接按原结构处理。
pub fn publish_global(session_id: &str, session_seq: u64, event: &Value) {
    let hub = hub();
    let _guard = hub
        .publish_lock
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let seq = hub.seq.fetch_add(1, Ordering::SeqCst) + 1;
    let mut payload = event.clone();
    if let Some(object) = payload.as_object_mut() {
        object.insert("seq".to_string(), json!(seq));
        object.insert("session_id".to_string(), json!(session_id));
        object.insert("session_seq".to_string(), json!(session_seq));
    } else {
        payload = json!({
            "seq": seq,
            "session_id": session_id,
            "session_seq": session_seq,
            "type": "event",
            "data": event,
        });
    }
    append_log(&payload);
    let event_type = payload
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    if matches!(event_type, "start" | "stream_end" | "error" | "queued") {
        log::info!(
            "[global-sse] publish session={} session_seq={} global_seq={} type={}",
            session_id,
            session_seq,
            seq,
            event_type
        );
    } else {
        log::debug!(
            "[global-sse] publish session={} session_seq={} global_seq={} type={}",
            session_id,
            session_seq,
            seq,
            event_type
        );
    }
    let _ = hub.tx.send(payload);
}

fn register_client(client_id: &str, requested: HashSet<String>) -> u64 {
    let hub = hub();
    let token = hub.next_token.fetch_add(1, Ordering::SeqCst) + 1;
    let mut clients = hub.clients.write().unwrap_or_else(|e| e.into_inner());
    let existing = clients.get(client_id);
    let sessions = if requested.is_empty() {
        // 先 POST 订阅、后建 SSE 时保留已登记的集合。
        existing
            .map(|entry| entry.sessions.clone())
            .unwrap_or_default()
    } else {
        requested
    };
    // 重连时保留已有 revision，防止旧连接迟到的 POST 把新集合覆盖回去。
    let revision = existing.map(|entry| entry.revision).unwrap_or(0);
    clients.insert(
        client_id.to_string(),
        ClientEntry {
            token,
            revision,
            sessions,
        },
    );
    token
}

fn set_sessions(client_id: &str, sessions: HashSet<String>, revision: u64) {
    let hub = hub();
    let mut clients = hub.clients.write().unwrap_or_else(|e| e.into_inner());
    if let Some(entry) = clients.get_mut(client_id) {
        if revision < entry.revision {
            log::warn!(
                "[global-sse] ignore stale subscriptions client={} revision={} < current={}",
                client_id,
                revision,
                entry.revision
            );
            return;
        }
        entry.sessions = sessions;
        entry.revision = revision;
    } else {
        let token = hub.next_token.fetch_add(1, Ordering::SeqCst) + 1;
        clients.insert(
            client_id.to_string(),
            ClientEntry {
                token,
                revision,
                sessions,
            },
        );
    }
}

fn sessions_for(client_id: &str) -> HashSet<String> {
    hub()
        .clients
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(client_id)
        .map(|entry| entry.sessions.clone())
        .unwrap_or_default()
}

fn is_subscribed(client_id: &str, session_id: &str) -> bool {
    hub()
        .clients
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(client_id)
        .map(|entry| entry.sessions.contains(session_id))
        .unwrap_or(false)
}

fn remove_client(client_id: &str, token: u64) {
    let mut clients = hub()
        .clients
        .write()
        .unwrap_or_else(|e| e.into_inner());
    // 同一个 client_id 可能已经重连出新连接；只允许旧连接清理自己那一代。
    if clients
        .get(client_id)
        .map(|entry| entry.token == token)
        .unwrap_or(false)
    {
        clients.remove(client_id);
    }
}

struct ClientCleanup {
    client_id: String,
    token: u64,
}

impl Drop for ClientCleanup {
    fn drop(&mut self) {
        log::info!(
            "[global-sse] disconnect client={} token={}",
            self.client_id,
            self.token
        );
        remove_client(&self.client_id, self.token);
    }
}

fn parse_sessions(raw: Option<&str>) -> HashSet<String> {
    raw.unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .collect()
}

fn read_after(after: u64, sessions: &HashSet<String>) -> Result<Vec<Value>, bool> {
    let path = log_path();
    let Ok(file) = std::fs::File::open(&path) else {
        return if after == 0 { Ok(Vec::new()) } else { Err(true) };
    };
    let _guard = hub().log_lock.lock().unwrap_or_else(|e| e.into_inner());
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
        if seq <= after {
            continue;
        }
        let session_id = value
            .get("session_id")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if sessions.contains(session_id) {
            events.push(value);
        }
    }
    // 客户端带来的 Last-Event-ID 比日志最早一条还旧：中间事件已经被清理。
    if after > 0 && min_seq != u64::MAX && after < min_seq.saturating_sub(1) {
        return Err(true);
    }
    Ok(events)
}

#[derive(Deserialize)]
pub struct GlobalEventsQuery {
    pub client_id: Option<String>,
    pub sessions: Option<String>,
    pub after: Option<u64>,
}

pub async fn events(
    req: HttpRequest,
    query: web::Query<GlobalEventsQuery>,
) -> HttpResponse {
    let client_id = query
        .client_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or_default()
        .to_string();
    if client_id.is_empty() {
        return HttpResponse::BadRequest().json(json!({
            "success": false,
            "error": "client_id is required"
        }));
    }

    let requested = parse_sessions(query.sessions.as_deref());
    let token = register_client(&client_id, requested);
    let initial_sessions = sessions_for(&client_id);
    let header_after = req
        .headers()
        .get("Last-Event-ID")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok());
    let mut after = header_after.or(query.after).unwrap_or(0);
    // 进程重启/日志被清理后，客户端可能带着比当前更大的全局序号。
    // 此时从 0 开始补播，并明确通知前端重置本地序号。
    let mut reset_seq = false;
    if after > hub().seq.load(Ordering::SeqCst) {
        after = 0;
        reset_seq = true;
    }

    // 先订阅广播，再读历史；两者之间产生的事件会留在 rx 里，靠 seq 去重。
    let mut rx = hub().tx.subscribe();
    let replay = read_after(after, &initial_sessions);
    let resync = reset_seq || replay.is_err();
    // 日志过旧时没有补播，告诉前端把本地序号抬到当前值；
    // 序号回退（进程重启/日志被删）时则重置为 0，随后会补播当前日志。
    let resync_last_seq = if reset_seq {
        0
    } else {
        hub().seq.load(Ordering::SeqCst)
    };
    let replay_events = replay.unwrap_or_default();
    log::info!(
        "[global-sse] connect client={} sessions={} after={} replay={} resync={}",
        client_id,
        initial_sessions.len(),
        after,
        replay_events.len(),
        resync
    );
    let client_id_clone = client_id.clone();
    let cleanup = ClientCleanup {
        client_id: client_id.clone(),
        token,
    };

    let stream = async_stream::stream! {
        // 连接结束（客户端断开/服务端关闭）时清理订阅；token 防止旧连接
        // 把同一 client_id 的新连接登记删掉。
        let _cleanup = cleanup;
        yield Ok::<_, actix_web::Error>(actix_web::web::Bytes::from(format!(
            "data: {}\n\n",
            json!({"type": "connected", "client_id": client_id_clone})
        )));

        if resync {
            yield Ok::<_, actix_web::Error>(actix_web::web::Bytes::from(format!(
                "data: {}\n\n",
                json!({
                    "type": "resync",
                    "need_full_reload": true,
                    "lastSeq": resync_last_seq,
                })
            )));
        }

        let mut last_sent = after;
        for event in replay_events {
            let Some(seq) = event.get("seq").and_then(Value::as_u64) else {
                continue;
            };
            if seq <= last_sent {
                continue;
            }
            last_sent = seq;
            yield Ok::<_, actix_web::Error>(actix_web::web::Bytes::from(format!(
                "id: {}\ndata: {}\n\n",
                seq,
                event
            )));
        }

        let mut heartbeat = tokio::time::interval(std::time::Duration::from_secs(15));
        heartbeat.tick().await;
        loop {
            tokio::select! {
                msg = rx.recv() => {
                    match msg {
                        Ok(event) => {
                            let session_id = event
                                .get("session_id")
                                .and_then(Value::as_str)
                                .unwrap_or_default();
                            if !is_subscribed(&client_id, session_id) {
                                continue;
                            }
                            let Some(seq) = event.get("seq").and_then(Value::as_u64) else {
                                continue;
                            };
                            if seq <= last_sent {
                                continue;
                            }
                            last_sent = seq;
                            yield Ok::<_, actix_web::Error>(actix_web::web::Bytes::from(format!(
                                "id: {}\ndata: {}\n\n",
                                seq,
                                event
                            )));
                        }
                        Err(broadcast::error::RecvError::Lagged(dropped)) => {
                            log::warn!(
                                "[global-sse] client={} lagged, dropped {} events",
                                client_id,
                                dropped
                            );
                            yield Ok::<_, actix_web::Error>(actix_web::web::Bytes::from(
                                format!(
                                    "data: {}\n\n",
                                    json!({
                                        "type": "resync",
                                        "need_full_reload": true,
                                        "dropped": dropped,
                                    })
                                )
                            ));
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
                _ = heartbeat.tick() => {
                    yield Ok::<_, actix_web::Error>(actix_web::web::Bytes::from(
                        "data: {\"type\":\"heartbeat\"}\n\n".to_string()
                    ));
                }
            }
        }
    };

    HttpResponse::Ok()
        .insert_header(("Content-Type", "text/event-stream"))
        .insert_header(("Cache-Control", "no-cache"))
        .insert_header(("Connection", "keep-alive"))
        .insert_header(("X-Accel-Buffering", "no"))
        .streaming(stream)
}

#[derive(Deserialize)]
pub struct SubscriptionsRequest {
    pub client_id: String,
    #[serde(default)]
    pub sessions: Vec<String>,
    /// 前端单调递增的订阅版本，旧请求晚到时不覆盖新集合。
    #[serde(default)]
    pub revision: u64,
}

pub async fn subscriptions(body: web::Json<SubscriptionsRequest>) -> HttpResponse {
    let client_id = body.client_id.trim();
    if client_id.is_empty() {
        return HttpResponse::BadRequest().json(json!({
            "success": false,
            "error": "client_id is required"
        }));
    }
    let sessions: HashSet<String> = body
        .sessions
        .iter()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .collect();
    let count = sessions.len();
    log::info!(
        "[global-sse] subscriptions client={} revision={} sessions={}",
        client_id,
        body.revision,
        count
    );
    set_sessions(client_id, sessions, body.revision);
    HttpResponse::Ok().json(json!({
        "success": true,
        "sessions": count,
        "revision": body.revision
    }))
}
