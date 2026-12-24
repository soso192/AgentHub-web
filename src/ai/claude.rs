use super::{AiAssistant, types::*};
use super::claude_runtime::{
    build_claude_command, ClaudeRuntime, ClaudeRuntimeCache, CommandPurpose,
};
use super::streaming::{self, StreamResult};
use async_trait::async_trait;
use std::collections::HashMap;
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::io::{BufRead, BufReader, Write};
use std::sync::{Arc, Mutex, RwLock};
use tokio::sync::broadcast;
use uuid::Uuid;

/// 传给 claude 的 --model 值：空串和占位值 "unknown"（~/.claude/settings.json 里
/// 没配 model/ANTHROPIC_MODEL 时 read_default_model 的兜底值）**不传 --model**，
/// 让 claude 按它自己的 settings.json env 默认值决定用哪个模型。
/// 传 `--model unknown` 会让 claude 启动即报"模型不存在"，整个执行直接失败。
fn claude_model_arg(model: &str) -> Option<&str> {
    let value = model.trim();
    if value.is_empty() || value.eq_ignore_ascii_case("unknown") {
        None
    } else {
        Some(value)
    }
}

/// 启动横幅用的模型显示名（unknown → 说明按 settings.json 默认走）
pub fn claude_model_display(model: &str) -> String {
    match claude_model_arg(model) {
        Some(value) => value.to_string(),
        None => "默认（CLI）".to_string(),
    }
}

/// Claude Code CLI assistant implementation
pub struct ClaudeAssistant {
    // 内部锁：create/delete/set 只锁这一小块，流式（stream_session）不碰它 →
    // 外层 handle 只需读锁（可共享），建会话与并发流式互不阻塞。
    sessions: RwLock<HashMap<String, ClaudeSession>>,
    default_model: String,
    /// Claude Code 的查找、版本/能力校验与缓存（与 AppState 共享）。
    runtime_cache: Arc<ClaudeRuntimeCache>,
    /// 常驻 Claude 进程：cc-web session_id → 进程。每轮复用，不再重复 spawn/--resume。
    /// 用 Arc 包一层，便于后台空闲回收线程共享同一张进程表。
    processes: Arc<Mutex<HashMap<String, Arc<Mutex<ClaudeProcess>>>>>,
}

struct ClaudeProcess {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    stderr: Arc<Mutex<String>>,
    agent_session_id: Option<String>,
    pid: u32,
    cwd: String,
    model: String,
    profile: Option<String>,
    turns: u64,
    last_used: std::time::Instant,
}

struct ClaudeSession {
    cwd: String,
    model: String,
}

impl Clone for ClaudeSession {
    fn clone(&self) -> Self {
        Self {
            cwd: self.cwd.clone(),
            model: self.model.clone(),
        }
    }
}

impl ClaudeAssistant {
    /// 与 AppState 共享同一份运行时缓存：环境检查页、`/api/claude/runtime`
    /// 与实际会话使用同一探测结果。
    pub fn with_runtime_cache(runtime_cache: Arc<ClaudeRuntimeCache>) -> Self {
        let runtime = runtime_cache.get_or_detect();
        let default_model = match &runtime {
            Ok(runtime) => runtime.model_hint.clone().unwrap_or_default(),
            Err(error) => {
                log::warn!(
                    "[claude] 未找到可用的 Claude Code CLI：{}（建议：{}）",
                    error.message,
                    error.remediation
                );
                String::new()
            }
        };

        let processes = Arc::new(Mutex::new(HashMap::new()));
        Self::spawn_idle_reaper(Arc::clone(&processes));

        Self {
            sessions: RwLock::new(HashMap::new()),
            default_model,
            runtime_cache,
            processes,
        }
    }

    /// 取当前运行时；错误信息带可操作建议，直接用于前端展示。
    fn runtime(&self) -> Result<ClaudeRuntime, String> {
        self.runtime_cache.get_or_detect().map_err(|error| {
            format!("{}（建议：{}）", error.message, error.remediation)
        })
    }

    /// 专用助手画像（如年结助手）的附加启动参数：
    /// 追加 system prompt，并注入对应的 MCP 配置（保留全局/项目 MCP）。
    fn append_profile_flags(&self, args: &mut Vec<String>, profile: Option<&str>) {
        if profile != Some(super::year_end::PROFILE) {
            return;
        }
        args.push("--append-system-prompt".to_string());
        args.push(super::year_end::system_prompt().to_string());
        match super::year_end::ensure_mcp_config() {
            Ok(path) => {
                args.push("--mcp-config".to_string());
                args.push(path.to_string_lossy().to_string());
            }
            Err(error) => {
                log::warn!("[claude] year-end MCP config unavailable: {}", error);
            }
        }
    }

    /// 默认模型已经在 Claude Code 的 settings.json 里，不再重复传 `--model`。
    /// 手动运行 `claude` 时也不传；这样避免 `unrecognized_model` 和不同运行时
    /// 对自定义模型字符串的解析差异。只有用户显式选了别的模型才传。
    fn pass_model_arg(&self, model: &str) -> Option<String> {
        let value = claude_model_arg(model)?;
        let default = self.default_model.trim();
        if !default.is_empty() && value.eq_ignore_ascii_case(default) {
            None
        } else {
            Some(value.to_string())
        }
    }

    /// 从 ~/.claude/settings.json 的环境变量中提取模型列表
    ///
    /// Claude 不像 Pi/Codex 那样有模型发现文件，但 settings.json 的 env 字段中
    /// 会记录用户配置的各层级模型（Haiku/Sonnet/Opus 以及自定义模型）。
    /// 收集这些模型作为可选列表。
    fn discover_models_from_settings() -> Option<Vec<ModelInfo>> {
        let settings_path = dirs::home_dir()?.join(".claude").join("settings.json");
        let content = std::fs::read_to_string(settings_path).ok()?;
        let settings: serde_json::Value = serde_json::from_str(&content).ok()?;

        let mut model_ids = Vec::new();

        // 从环境变量中收集各层级模型
        if let Some(env) = settings.get("env").and_then(|e| e.as_object()) {
            let keys = ["ANTHROPIC_MODEL", "ANTHROPIC_DEFAULT_SONNET_MODEL",
                        "ANTHROPIC_DEFAULT_OPUS_MODEL", "ANTHROPIC_DEFAULT_HAIKU_MODEL",
                        "ANTHROPIC_DEFAULT_SONNET_MODEL_NAME", "ANTHROPIC_DEFAULT_OPUS_MODEL_NAME"];
            for key in &keys {
                if let Some(val) = env.get(*key).and_then(|v| v.as_str()) {
                    let trimmed = val.trim();
                    if !trimmed.is_empty() && !model_ids.contains(&trimmed.to_string()) {
                        model_ids.push(trimmed.to_string());
                    }
                }
            }
        }

        // 从 model 字段读取层级名（如 "opus"），也作为一个选项
        if let Some(m) = settings.get("model").and_then(|m| m.as_str()) {
            let trimmed = m.trim();
            if !trimmed.is_empty() && !model_ids.contains(&trimmed.to_string()) {
                model_ids.push(trimmed.to_string());
            }
        }

        if model_ids.is_empty() { return None; }

        Some(model_ids.into_iter().map(|id| ModelInfo {
            id: id.clone(),
            name: id,
            provider: "anthropic".to_string(),
            max_tokens: Some(200000),
            supports_streaming: true,
            supports_tools: true,
        }).collect())
    }
}

/// 判断一条 assistant 文本消息是否只是「后台任务通知」到来后的短收尾语。
/// 判定规则：消息本身较短(<300 字符)，且其前一条非空消息是 user 的 <task-notification>。
fn is_trailing_ack(seq: &[(bool, bool, String)], idx: usize) -> bool {
    if seq[idx].2.trim().chars().count() >= 300 {
        return false;
    }
    let mut j = idx;
    while j > 0 {
        j -= 1;
        let (is_assistant, is_task_notification, text) = &seq[j];
        if text.trim().is_empty() {
            continue;
        }
        if *is_assistant {
            return false; // 前面是另一条 assistant 消息，不是针对后台通知的收尾
        }
        return *is_task_notification;
    }
    false
}

/// `claude --print` 只返回最后一次 assistant 文本消息。若会话中途启动过后台 Bash
/// （run_in_background），其 <task-notification> 会在主交付结果产出之后才注入会话，
/// claude 会追加一条短收尾语，导致 --print 拿到的是收尾而不是真正的主交付内容。
/// 这里读取本次运行对应的项目会话 jsonl，跳过这类收尾，返回最后一个实质结果。
fn read_substantive_result(cwd: &str) -> Option<String> {
    // cwd -> 会话目录 slug，如 D:\patch-patches -> D--patch-patches
    let mut normalized = cwd.to_string();
    if let Some(stripped) = normalized.strip_prefix(r"\\?\") {
        normalized = stripped.to_string();
    } else if let Some(stripped) = normalized.strip_prefix(r"\\.\") {
        normalized = stripped.to_string();
    }
    let slug: String = normalized.replace([':', '\\', '/'], "-");
    let project_dir = dirs::home_dir()?.join(".claude").join("projects").join(slug);
    let entries = std::fs::read_dir(project_dir).ok()?;
    let mut latest: Option<(std::time::SystemTime, std::path::PathBuf)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
            continue;
        }
        if let Ok(metadata) = entry.metadata() {
            if let Ok(modified) = metadata.modified() {
                if latest.as_ref().map_or(true, |(time, _)| modified > *time) {
                    latest = Some((modified, path));
                }
            }
        }
    }
    let (_, path) = latest?;
    let content = std::fs::read_to_string(path).ok()?;

    // 按顺序收集非空条目：(is_assistant, is_task_notification_user, text)
    let mut seq: Vec<(bool, bool, String)> = Vec::new();
    for line in content.lines() {
        let value: serde_json::Value = serde_json::from_str(line).ok()?;
        if value.get("type").and_then(|v| v.as_str()) != Some("user")
            && value.get("type").and_then(|v| v.as_str()) != Some("assistant") {
            continue;
        }
        let Some(message) = value.get("message") else { continue };
        let role = message.get("role").and_then(|v| v.as_str()).unwrap_or("");
        let content = message.get("content");
        if role == "assistant" {
            let mut text = String::new();
            if let Some(blocks) = content.and_then(|c| c.as_array()) {
                for block in blocks {
                    if block.get("type").and_then(|v| v.as_str()) == Some("text") {
                        if let Some(t) = block.get("text").and_then(|v| v.as_str()) {
                            text.push_str(t);
                        }
                    }
                }
            }
            if !text.trim().is_empty() {
                seq.push((true, false, text));
            }
        } else if role == "user" {
            let raw = match content {
                Some(serde_json::Value::String(s)) => s.clone(),
                Some(serde_json::Value::Array(blocks)) => {
                    let mut parts = Vec::new();
                    for block in blocks {
                        if block.get("type").and_then(|v| v.as_str()) == Some("tool_result") {
                            parts.push("__tool_result__".to_string());
                        } else if let Some(t) = block.get("text").and_then(|v| v.as_str()) {
                            parts.push(t.to_string());
                        }
                    }
                    parts.join("\n")
                }
                _ => String::new(),
            };
            if !raw.trim().is_empty() {
                let is_task_notification = raw.contains("<task-notification>");
                seq.push((false, is_task_notification, raw));
            }
        }
    }

    let mut idx = seq.len();
    while idx > 0 {
        idx -= 1;
        let (is_assistant, _, text) = &seq[idx];
        if !is_assistant || text.trim().is_empty() {
            continue;
        }
        if is_trailing_ack(&seq, idx) {
            continue;
        }
        return Some(text.trim().to_string());
    }
    None
}

impl ClaudeAssistant {
    fn persistent_mode_enabled(&self) -> bool {
        std::env::var("CCWEB_CLAUDE_MODE")
            .map(|value| value.trim().to_ascii_lowercase() != "oneshot")
            .unwrap_or(true)
    }

    /// 常驻 Claude 进程空闲回收阈值（秒），默认 30 分钟；`0` 表示关闭空闲回收。
    fn idle_timeout_secs() -> u64 {
        std::env::var("CCWEB_CLAUDE_IDLE_SECS")
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .unwrap_or(1800)
    }

    /// 最多保留的常驻 Claude 进程数，默认 8；`0` 表示不限制。
    fn max_persistent_claude() -> usize {
        std::env::var("CCWEB_MAX_PERSISTENT_CLAUDE")
            .ok()
            .and_then(|value| value.trim().parse::<usize>().ok())
            .unwrap_or(8)
    }

    /// 后台空闲回收线程：每 60 秒扫描一次常驻进程表，回收长时间没有一轮执行的进程。
    /// 正在执行中的进程（互斥锁被占用）会被跳过，不会误杀。
    fn spawn_idle_reaper(processes: Arc<Mutex<HashMap<String, Arc<Mutex<ClaudeProcess>>>>>) {
        let idle_secs = Self::idle_timeout_secs();
        let max_processes = Self::max_persistent_claude();
        log::info!(
            "[claude-proc] persistent pool config: idle_timeout={}s, max_processes={}",
            idle_secs,
            max_processes
        );
        if idle_secs == 0 {
            return;
        }
        let idle_timeout = std::time::Duration::from_secs(idle_secs);
        let spawn_result = std::thread::Builder::new()
            .name("claude-idle-reaper".to_string())
            .spawn(move || loop {
                std::thread::sleep(std::time::Duration::from_secs(60));
                let mut expired: Vec<(String, u32, Arc<Mutex<ClaudeProcess>>)> = Vec::new();
                {
                    let mut map = processes.lock().unwrap_or_else(|e| e.into_inner());
                    let keys: Vec<String> = map.keys().cloned().collect();
                    for key in keys {
                        let Some(entry) = map.get(&key).cloned() else {
                            continue;
                        };
                        let expired_pid = entry.try_lock().ok().and_then(|process| {
                            if process.last_used.elapsed() >= idle_timeout {
                                Some(process.pid)
                            } else {
                                None
                            }
                        });
                        if let Some(pid) = expired_pid {
                            map.remove(&key);
                            expired.push((key, pid, entry));
                        }
                    }
                }
                for (session_id, pid, entry) in expired {
                    log::info!(
                        "[claude-proc] idle reaper: kill idle session={}, pid={}, idle_timeout={}s",
                        session_id,
                        pid,
                        idle_secs
                    );
                    Self::kill_process(&entry);
                }
            });
        if let Err(error) = spawn_result {
            log::warn!("[claude-proc] failed to spawn idle reaper thread: {}", error);
        }
    }

    /// 常驻进程数达到上限时，按 LRU 淘汰最旧的空闲进程。
    /// 正在执行的进程会被跳过；如果剩余进程全部正在执行，则暂不淘汰，允许临时超过上限。
    fn evict_over_capacity(
        &self,
        processes: &mut HashMap<String, Arc<Mutex<ClaudeProcess>>>,
        incoming: &str,
    ) {
        let max_processes = Self::max_persistent_claude();
        if max_processes == 0 {
            return;
        }
        while processes.len() >= max_processes {
            let mut victim: Option<(String, u32, std::time::Instant, Arc<Mutex<ClaudeProcess>>)> =
                None;
            for (key, entry) in processes.iter() {
                if key == incoming {
                    continue;
                }
                let Ok(process) = entry.try_lock() else {
                    continue;
                };
                let last_used = process.last_used;
                let pid = process.pid;
                drop(process);
                if victim.as_ref().map_or(true, |(_, _, best, _)| last_used < *best) {
                    victim = Some((key.clone(), pid, last_used, Arc::clone(entry)));
                }
            }
            let Some((key, pid, _, entry)) = victim else {
                break;
            };
            processes.remove(&key);
            log::info!(
                "[claude-proc] evict LRU session={}, pid={} (max_processes={})",
                key,
                pid,
                max_processes
            );
            Self::kill_process(&entry);
        }
    }

    fn kill_process(process: &Arc<Mutex<ClaudeProcess>>) {
        if let Ok(process) = process.lock() {
            #[cfg(windows)]
            {
                use std::process::Command;
                let _ = Command::new("taskkill")
                    .args(["/F", "/T", "/PID", &process.pid.to_string()])
                    .output();
            }
            #[cfg(unix)]
            {
                // Unix 下按进程组杀：claude 由 build_claude_command 设置了独立进程组
                // （pgid == pid），其拉起的 stdio MCP 子进程继承同一进程组。
                // 负号表示向整个进程组发送信号，可连带回收 MCP 等子进程。
                let mut process = process;
                let pid = process.pid as libc::pid_t;
                unsafe {
                    libc::kill(-pid, libc::SIGKILL);
                }
                let _ = process.child.kill();
                let _ = process.child.wait();
            }
            #[cfg(not(any(windows, unix)))]
            {
                let mut process = process;
                let _ = process.child.kill();
            }
        }
    }

    /// 启动一个常驻 Claude 进程：`--print --input-format stream-json`。
    /// stdin 保持打开，后续每轮只写一条 user JSON，不再 spawn/--resume。
    fn spawn_persistent_process(
        &self,
        session_id: &str,
        cwd: &str,
        model: &str,
        resume: Option<&str>,
        profile: Option<&str>,
    ) -> Result<Arc<Mutex<ClaudeProcess>>, String> {
        let runtime = self.runtime()?;
        let mut args: Vec<String> = vec![
            "--print".to_string(),
            "--input-format".to_string(),
            "stream-json".to_string(),
            "--output-format".to_string(),
            "stream-json".to_string(),
            "--verbose".to_string(),
            "--replay-user-messages".to_string(),
            "--permission-mode".to_string(),
            "bypassPermissions".to_string(),
        ];
        if let Some(model_value) = self.pass_model_arg(model) {
            args.push("--model".to_string());
            args.push(model_value);
        }
        if let Some(resume_id) = resume {
            args.push("--resume".to_string());
            args.push(resume_id.to_string());
        }
        self.append_profile_flags(&mut args, profile);

        log::info!(
            "[claude-proc] spawn session={}, cwd={}, resume={:?}, profile={:?}, args={:?}",
            session_id,
            cwd,
            resume,
            profile,
            args
        );

        let mut cmd = build_claude_command(
            &runtime,
            CommandPurpose::Dev,
            std::path::Path::new(cwd),
            &args,
            &[],
        )?;
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut spawn_attempt = 0u32;
        let mut child = loop {
            match cmd.spawn() {
                Ok(child) => break child,
                Err(error) => {
                    let message = error.to_string();
                    let transient = message.contains("1455")
                        || message.contains("页面文件太小")
                        || message.contains("not enough memory")
                        || message.contains("insufficient memory");
                    if transient && spawn_attempt < 8 {
                        spawn_attempt += 1;
                        let delay_ms = 1000 * u64::from(spawn_attempt);
                        log::warn!(
                            "[claude-proc] spawn failed (attempt {}/8), session={}, retry in {}ms: {}",
                            spawn_attempt,
                            session_id,
                            delay_ms,
                            message
                        );
                        std::thread::sleep(std::time::Duration::from_millis(delay_ms));
                        continue;
                    }
                    return Err(format!("Failed to start Claude: {}", message));
                }
            }
        };

        let pid = child.id();
        log::info!("[claude-proc] spawned session={}, pid={}", session_id, pid);

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "claude stdin unavailable".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "claude stdout unavailable".to_string())?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| "claude stderr unavailable".to_string())?;

        let stderr_buf = Arc::new(Mutex::new(String::new()));
        let stderr_holder = Arc::clone(&stderr_buf);
        std::thread::spawn(move || {
            let reader = BufReader::new(stderr);
            for line in reader.lines().map_while(Result::ok) {
                log::warn!("[claude-proc][stderr] {}", line);
                if let Ok(mut text) = stderr_holder.lock() {
                    text.push_str(&line);
                    text.push('\n');
                    if text.len() > 64 * 1024 {
                        let keep = text.len().saturating_sub(64 * 1024);
                        text.drain(..keep);
                    }
                }
            }
        });

        Ok(Arc::new(Mutex::new(ClaudeProcess {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            stderr: stderr_buf,
            agent_session_id: None,
            pid,
            cwd: cwd.to_string(),
            model: model.to_string(),
            profile: profile.map(str::to_string),
            turns: 0,
            last_used: std::time::Instant::now(),
        })))
    }

    fn stream_session_persistent(
        &self,
        session_id: &str,
        cwd: &str,
        model: &str,
        message: &str,
        tx: Option<&broadcast::Sender<String>>,
        existing_agent_session_id: Option<&str>,
        pid_callback: Option<Box<dyn Fn(u32) + Send>>,
        on_result_callback: Option<Box<dyn Fn() + Send>>,
        profile: Option<&str>,
    ) -> StreamResult {
        log::info!(
            "[claude-proc] turn_start session={}, resume={:?}, prompt_chars={}",
            session_id,
            existing_agent_session_id,
            message.chars().count()
        );

        // 先在短锁里查找/清理旧进程；真正的 spawn 在锁外完成，
        // 避免一个进程的启动重试阻塞其他会话。
        let existing = {
            let mut processes = self.processes.lock().unwrap_or_else(|e| e.into_inner());
            let mut replace = false;
            if let Some(current) = processes.get(session_id) {
                if let Ok(mut process) = current.lock() {
                    let alive = process.child.try_wait().ok().flatten().is_none();
                    if !alive
                        || process.cwd != cwd
                        || process.model != model
                        || process.profile.as_deref() != profile
                    {
                        replace = true;
                    } else {
                        // 持有 map 锁期间刷新 last_used，避免刚要用到的常驻进程
                        // 被空闲回收线程判定过期回收。
                        process.last_used = std::time::Instant::now();
                    }
                } else {
                    replace = true;
                }
            }
            if replace {
                if let Some(old) = processes.remove(session_id) {
                    Self::kill_process(&old);
                }
            }
            processes.get(session_id).cloned()
        };

        let entry = if let Some(current) = existing {
            current
        } else {
            let spawned =
                match self.spawn_persistent_process(
                    session_id,
                    cwd,
                    model,
                    existing_agent_session_id,
                    profile,
                ) {
                    Ok(process) => process,
                    Err(error) => {
                        log::error!("[claude-proc] spawn failed session={}: {}", session_id, error);
                        crate::api::event_store::publish(session_id, tx, serde_json::json!({
                            "type": "error",
                            "message": error
                        }));
                        return StreamResult { agent_session_id: None, pid: None, result_sent: false };
                    }
                };
            let mut processes = self.processes.lock().unwrap_or_else(|e| e.into_inner());
            // 极端情况下另一个请求已插入进程，优先复用已有的。
            if let Some(current) = processes.get(session_id) {
                Self::kill_process(&spawned);
                current.clone()
            } else {
                self.evict_over_capacity(&mut processes, session_id);
                processes.insert(session_id.to_string(), spawned.clone());
                spawned
            }
        };

        let mut process = match entry.lock() {
            Ok(process) => process,
            Err(error) => {
                log::error!("[claude-proc] process lock poisoned session={}: {}", session_id, error);
                return StreamResult { agent_session_id: None, pid: None, result_sent: false };
            }
        };

        let pid = process.pid;
        if let Some(callback) = pid_callback {
            callback(pid);
        }

        let turn_session_id = process
            .agent_session_id
            .clone()
            .or_else(|| existing_agent_session_id.map(str::to_string))
            .unwrap_or_default();

        // Claude Code stream-json 输入协议：一行一个 JSON。
        // uuid 用于把本轮 result 和当前用户消息对应起来；后台任务可能在本轮
        // result 之后插入自己的 result，不能把它误判成本轮结束。
        let turn_uuid = Uuid::new_v4().to_string();
        let payload = serde_json::json!({
            "type": "user",
            "uuid": turn_uuid,
            "message": {
                "role": "user",
                "content": [{"type": "text", "text": message}]
            },
            "parent_tool_use_id": null,
            "session_id": turn_session_id
        });

        if let Err(error) = writeln!(process.stdin, "{}", payload).and_then(|_| process.stdin.flush()) {
            let detail = process
                .stderr
                .lock()
                .map(|text| text.clone())
                .unwrap_or_default();
            log::error!("[claude-proc] write stdin failed session={}: {}", session_id, error);
            drop(process);
            Self::kill_process(&entry);
            self.processes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(session_id);
            crate::api::event_store::publish(session_id, tx, serde_json::json!({
                "type": "error",
                "message": format!("Claude 常驻进程写入失败：{}（stderr: {}）", error, detail.trim())
            }));
            return StreamResult { agent_session_id: None, pid: Some(pid), result_sent: false };
        }

        let mut line_count = 0u64;
        let mut result_sent = false;
        let mut agent_session_id = process.agent_session_id.clone();
        let mut read_error: Option<String> = None;
        // --replay-user-messages 会回显一条 user 事件；某些 CLI 版本会用
        // 自己生成的 uuid 作为 result.user_message_uuid。把回显 uuid 也作为
        // 本轮匹配目标，避免结果被误判成后台任务而一直等不到 turn_end。
        let mut effective_result_uuid = turn_uuid.clone();
        let mut saw_any_result = false;

        loop {
            let mut line = String::new();
            match process.stdout.read_line(&mut line) {
                Ok(0) => {
                    log::warn!(
                        "[claude-proc] stdout EOF session={}, lines={}, turns={}",
                        session_id,
                        line_count,
                        process.turns
                    );
                    break;
                }
                Ok(_) => {
                    line_count += 1;
                    // 只处理属于本轮 user message 的 result；后台任务/上轮残留的
                    // result 的 user_message_uuid 不同，直接跳过，等本轮真正的 result。
                    if let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) {
                        let event_type = value.get("type").and_then(|v| v.as_str());
                        if event_type == Some("user")
                            && value.get("isReplay").and_then(|v| v.as_bool()) == Some(true)
                        {
                            if let Some(uuid) = value.get("uuid").and_then(|v| v.as_str()) {
                                effective_result_uuid = uuid.to_string();
                                log::debug!(
                                    "[claude-proc] replay uuid session={}, uuid={}",
                                    session_id,
                                    uuid
                                );
                            }
                        }
                        if event_type == Some("result") {
                            if let Some(result_uuid) = value
                                .get("user_message_uuid")
                                .and_then(|v| v.as_str())
                            {
                                if result_uuid != turn_uuid
                                    && result_uuid != effective_result_uuid
                                {
                                    if !saw_any_result {
                                        // 某些 CLI 版本会改写 result.user_message_uuid，
                                        // 第一条 result 仍然属于当前 turn；不能因为 uuid
                                        // 对不上就永久等待，否则前端一直“思考中”。
                                        log::warn!(
                                            "[claude-proc] first result uuid mismatch, treating as current turn session={}, uuid={}, expected={}/{}",
                                            session_id,
                                            result_uuid,
                                            turn_uuid,
                                            effective_result_uuid
                                        );
                                    } else {
                                        log::info!(
                                            "[claude-proc] ignore stale/background result session={}, uuid={}, expected={}/{}",
                                            session_id,
                                            result_uuid,
                                            turn_uuid,
                                            effective_result_uuid
                                        );
                                        continue;
                                    }
                                }
                                saw_any_result = true;
                            }
                        }
                    }
                    let (sid, sent) =
                        streaming::process_stream_line(&line, session_id, model, tx);
                    if let Some(sid) = sid {
                        agent_session_id = Some(sid.clone());
                        process.agent_session_id = Some(sid);
                    }
                    if sent {
                        result_sent = true;
                        log::info!(
                            "[claude-proc] result received session={}, lines={}, result_uuid={:?}",
                            session_id,
                            line_count,
                            serde_json::from_str::<serde_json::Value>(&line)
                                .ok()
                                .and_then(|value| value
                                    .get("user_message_uuid")
                                    .and_then(|v| v.as_str())
                                    .map(str::to_string))
                        );
                        if let Some(callback) = on_result_callback.as_ref() {
                            callback();
                        }
                        break;
                    }
                }
                Err(error) => {
                    read_error = Some(error.to_string());
                    log::error!("[claude-proc] read stdout failed session={}: {}", session_id, error);
                    break;
                }
            }
        }

        process.turns += 1;
        process.last_used = std::time::Instant::now();

        if !result_sent {
            let stderr_text = process
                .stderr
                .lock()
                .map(|text| text.clone())
                .unwrap_or_default();
            let detail = if let Some(error) = read_error {
                error
            } else if stderr_text.trim().is_empty() {
                "stdout EOF（stderr 无输出）".to_string()
            } else {
                stderr_text.chars().take(800).collect()
            };
            drop(process);
            Self::kill_process(&entry);
            self.processes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(session_id);
            crate::api::event_store::publish(session_id, tx, serde_json::json!({
                "type": "error",
                "message": format!("Claude 常驻进程异常退出：{}", detail.trim())
            }));
        }

        log::info!(
            "[claude-proc] turn_end session={}, lines={}, result_sent={}, agent_session_id={:?}",
            session_id,
            line_count,
            result_sent,
            agent_session_id
        );

        StreamResult {
            agent_session_id,
            pid: Some(pid),
            result_sent,
        }
    }
    fn stream_session_oneshot(
        &self,
        session_id: &str,
        cwd: &str,
        model: &str,
        message: &str,
        tx: Option<&broadcast::Sender<String>>,
        existing_agent_session_id: Option<&str>,
        pid_callback: Option<Box<dyn Fn(u32) + Send>>,
        on_result_callback: Option<Box<dyn Fn() + Send>>,
        profile: Option<&str>,
    ) -> StreamResult {
        log::info!("[claude] stream_session: session={}, model={}, resume={:?}", session_id, model, existing_agent_session_id);

        let mut args: Vec<String> = vec![
            "--print".to_string(),
            "--output-format".to_string(),
            "stream-json".to_string(),
            "--verbose".to_string(),
            "--permission-mode".to_string(),
            "bypassPermissions".to_string(),
        ];
        // 空/unknown 不传 --model（交给 claude 自己的 settings.json 默认值）
        if let Some(model_value) = self.pass_model_arg(model) {
            args.push("--model".to_string());
            args.push(model_value.to_string());
        }

        if let Some(resume_id) = existing_agent_session_id {
            args.push("--resume".to_string());
            args.push(resume_id.to_string());
        }
        self.append_profile_flags(&mut args, profile);

        let runtime = match self.runtime() {
            Ok(runtime) => runtime,
            Err(error) => {
                log::error!("[claude] runtime unavailable: {}", error);
                crate::api::event_store::publish(session_id, tx, serde_json::json!({
                    "type": "error",
                    "message": error
                }));
                return StreamResult { agent_session_id: None, pid: None, result_sent: false };
            }
        };
        log::info!(
            "[claude] runtime: path={}, source={}, launch={}",
            runtime.path.display(),
            runtime.source.as_str(),
            runtime.launch.display()
        );
        log::info!(
            "[claude] launching: session={}, cwd={}, prompt_chars={}, args={:?}",
            session_id,
            cwd,
            message.chars().count(),
            args
        );
        let mut cmd = match build_claude_command(
            &runtime,
            CommandPurpose::Dev,
            std::path::Path::new(cwd),
            &args,
            &[],
        ) {
            Ok(cmd) => cmd,
            Err(error) => {
                log::error!("[claude] failed to build command: {}", error);
                crate::api::event_store::publish(session_id, tx, serde_json::json!({
                    "type": "error",
                    "message": error
                }));
                return StreamResult { agent_session_id: None, pid: None, result_sent: false };
            }
        };
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        // Windows 在并发进程很多时会瞬时返回 os error 1455（页面文件/提交内存不足）。
        // 这不是永久错误：稍等片刻、等其他 Claude 进程退出/让出提交内存后重试，
        // 往往能成功；直接失败会让用户看到“启动即退出”。
        let mut spawn_attempt = 0u32;
        let mut child = loop {
            match cmd.spawn() {
                Ok(child) => break child,
                Err(error) => {
                    let message = error.to_string();
                    let transient = message.contains("1455")
                        || message.contains("页面文件太小")
                        || message.contains("not enough memory")
                        || message.contains("insufficient memory");
                    if transient && spawn_attempt < 8 {
                        spawn_attempt += 1;
                        let delay_ms = 1000 * u64::from(spawn_attempt);
                        log::warn!(
                            "[claude] spawn failed (attempt {}/8), session={}, retry in {}ms: {}",
                            spawn_attempt,
                            session_id,
                            delay_ms,
                            message
                        );
                        std::thread::sleep(std::time::Duration::from_millis(delay_ms));
                        continue;
                    }
                    log::error!(
                        "[claude] failed to spawn after {} attempts: {}",
                        spawn_attempt,
                        message
                    );
                    crate::api::event_store::publish(session_id, tx, serde_json::json!({
                        "type": "error",
                        "message": format!("Failed to start Claude: {}", message)
                    }));
                    return StreamResult { agent_session_id: None, pid: None, result_sent: false };
                }
            }
        };

        let pid = child.id();
        log::info!("[claude] process spawned, pid={}", pid);

        if let Some(ref callback) = pid_callback {
            callback(pid);
        }

        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(message.as_bytes());
            let _ = stdin.flush();
        }

        // stderr 单独起一个线程攒起来（最多 64KB）：claude 启动即失败时真正的报错
        // 都写在 stderr。以前只设了 Stdio::piped() 却从不读——管道没人消费，日志里
        // 只能看到"退出码 1、0 行输出"，等于把失败原因直接扔了。
        let stderr_holder: std::sync::Arc<std::sync::Mutex<String>> = std::sync::Arc::default();
        let stderr_thread = {
            let stderr = child.stderr.take().expect("stderr should be piped");
            let holder = std::sync::Arc::clone(&stderr_holder);
            std::thread::spawn(move || {
                use std::io::Read;
                let mut text = String::new();
                let _ = std::io::BufReader::new(stderr).take(64 * 1024).read_to_string(&mut text);
                if !text.trim().is_empty() {
                    *holder.lock().unwrap() = text.trim().to_string();
                }
            })
        };

        let stdout = child.stdout.take().expect("stdout should be piped");
        let reader = std::io::BufReader::new(stdout);
        use std::io::BufRead;

        let mut agent_session_id: Option<String> = None;
        let mut line_count = 0;
        let mut callback_called = false;
        // claude 的 API 级报错（system/api_error，如供应商被删后的 503）只出现在 stdout 事件流里；
        // 重试耗尽后它常常**不发 result 终态事件**直接退出——前端就永远收不到终态，
        // 智能开发这轮会被对账落成普通「待判定」，报错被吞。记下最后一次的报错文本，
        // 循环结束仍无终态时用它补发 error 事件（见循环后的兜底）。
        let mut last_api_error: Option<String> = None;

        for line in reader.lines() {
            let line = match line {
                Ok(l) => l,
                Err(e) => {
                    log::error!("[claude] read error: {}", e);
                    continue;
                }
            };
            line_count += 1;

            let (sid, result_sent) = streaming::process_stream_line(&line, session_id, model, tx);
            if let Some(sid) = sid {
                agent_session_id = Some(sid);
            }
            if result_sent && !callback_called {
                callback_called = true;
                if let Some(ref callback) = on_result_callback {
                    log::debug!("[claude] result sent, calling on_result_callback");
                    callback();
                }
            }
            if !result_sent && line.contains("\"api_error\"") {
                if let Ok(event) = serde_json::from_str::<serde_json::Value>(&line) {
                    let err = event.get("error");
                    let text = err
                        .and_then(|e| e.get("formatted")).and_then(|v| v.as_str())
                        .or_else(|| err.and_then(|e| e.get("message")).and_then(|v| v.as_str()))
                        .map(|s| s.to_string());
                    if let Some(t) = text {
                        last_api_error = Some(t);
                    }
                }
            }
        }

        let exit_status = child.wait();
        let exit_code = exit_status.as_ref().ok().and_then(|status| status.code());
        let exit_hex = exit_code
            .map(|code| format!("0x{:08X}", code as u32))
            .unwrap_or_else(|| "n/a".to_string());
        // 进程退出后 stderr 也到 EOF，攒下来的就是它退出的真正原因（如果有）
        let _ = stderr_thread.join();
        let stderr_snapshot = stderr_holder
            .lock()
            .map(|text| text.clone())
            .unwrap_or_default();
        log::info!(
            "[claude] stream loop ended, session={}, lines={}, exit={:?}, exit_code={:?}, exit_hex={}",
            session_id,
            line_count,
            exit_status,
            exit_code,
            exit_hex
        );
        if !stderr_snapshot.is_empty() {
            log::warn!("[claude] stderr: {}", stderr_snapshot);
        } else {
            log::debug!("[claude] stderr empty for session={}", session_id);
        }

        // Windows/Bun 内存耗尽时会以 0xC0000409 退出，或在 stderr 打印
        // JavaScriptCore MemoryExhaustion；这时即使已经输出过若干行，
        // 也要给前端一个明确终态，而不是让它停在 streaming。
        let oom_exit = exit_code.map(|code| code as u32) == Some(0xC0000409);
        let oom = oom_exit
            || stderr_snapshot.contains("MemoryExhaustion")
            || stderr_snapshot.contains("memory allocation");

        // 兜底终态：claude 从未发出终态事件（result/error）就退出时，补发一个 error 事件，
        // 否则前端收不到任何终态、页面永远停在"执行中"。三类触发：
        // 1) 流里见过 api_error（如网关 503，重试耗尽后 claude 常常不发 result 直接退）；
        // 2) 一行 stdout 都没有就退出 = 启动即失败，真实原因在 stderr（典型：
        //    CLAUDE_CODE_GIT_BASH_PATH 指向不存在的路径、未登录、参数不合法）；
        // 3) 内存耗尽（含已经输出过部分内容的情况）。
        // 正常完成（result 已发）不受影响；用户中断（taskkill）发生时通常已有输出，也不受影响。
        if !callback_called {
            let fallback_message: Option<String> = if let Some(err) = last_api_error {
                Some(format!("API Error: {}", err))
            } else if oom {
                let detail: String = stderr_snapshot.chars().take(800).collect();
                Some(format!(
                    "Claude 进程内存耗尽（exit code {} / {}）。已限制并发会话；详情：{}",
                    exit_code
                        .map(|code| code.to_string())
                        .unwrap_or_else(|| "unknown".to_string()),
                    exit_hex,
                    if detail.trim().is_empty() {
                        "(stderr 无输出)"
                    } else {
                        detail.trim()
                    }
                ))
            } else if line_count == 0 {
                let detail: String = if stderr_snapshot.trim().is_empty() {
                    "(stderr 无输出)".to_string()
                } else {
                    stderr_snapshot.chars().take(800).collect()
                };
                Some(format!(
                    "Claude 启动即退出（exit code {} / {}）：{}",
                    exit_code
                        .map(|code| code.to_string())
                        .unwrap_or_else(|| "unknown".to_string()),
                    exit_hex,
                    detail
                ))
            } else {
                None
            };

            if let Some(message) = fallback_message {
                log::warn!("[claude] exited without terminal event, emitting fallback error event");
                crate::api::event_store::publish(session_id, tx, serde_json::json!({
                    "type": "error",
                    "message": message
                }));
                if let Some(ref callback) = on_result_callback {
                    callback();
                }
            }
        }

        StreamResult { agent_session_id, pid: Some(pid), result_sent: false }
    }
}

#[async_trait]
impl AiAssistant for ClaudeAssistant {
    fn name(&self) -> &str {
        "claude"
    }

    fn display_name(&self) -> &str {
        "Claude Code"
    }

    fn available_models(&self) -> Vec<ModelInfo> {
        // 优先从 settings.json 的环境变量中读取模型列表
        if let Some(models) = ClaudeAssistant::discover_models_from_settings() {
            return models;
        }
        // 没有 settings.json 时不再用 "unknown" 占位；探测到的 model hint 作为唯一选项，
        // 取不到就返回空列表，前端展示「默认（CLI）」。
        let hint = self.default_model.trim();
        if hint.is_empty() || hint.eq_ignore_ascii_case("unknown") {
            Vec::new()
        } else {
            vec![ModelInfo {
                id: hint.to_string(),
                name: hint.to_string(),
                provider: "anthropic".to_string(),
                max_tokens: None,
                supports_streaming: true,
                supports_tools: true,
            }]
        }
    }

    async fn execute_once(&self, system_prompt: &str, user_prompt: &str, cwd: &str, model: Option<&str>) -> Result<String, String> {
        let (text, _) = self.execute_once_with_session(system_prompt, user_prompt, cwd, model).await?;
        Ok(text)
    }

    /// 与 execute_once 相同的一次性执行，但额外捕获本次 claude CLI 进程自身的
    /// `system/init` 事件里的 session_id，用于后续 `--resume`。
    /// 会话 id 来自本进程的 stream-json 输出，与工作目录下其他会话互不影响，无歧义。
    async fn execute_once_with_session(&self, system_prompt: &str, user_prompt: &str, cwd: &str, model: Option<&str>) -> Result<(String, Option<String>), String> {
        let prompt = format!("[System Prompt]\n{}\n\n[User Prompt]\n{}", system_prompt, user_prompt);
        let cwd_str = cwd.to_string();
        let cwd = std::path::PathBuf::from(cwd);
        if !cwd.is_dir() {
            return Err("working directory does not exist".to_string());
        }
        let selected_model = model.filter(|value| !value.trim().is_empty()).unwrap_or(&self.default_model).to_string();
        let model_arg = self.pass_model_arg(&selected_model);
        let runtime = self.runtime()?;
        tokio::task::spawn_blocking(move || {
            let mut args: Vec<String> = vec![
                "--print".to_string(), "--output-format".to_string(), "stream-json".to_string(),
                "--verbose".to_string(), "--permission-mode".to_string(), "bypassPermissions".to_string(),
            ];
            // 空/unknown/默认模型不传 --model（交给 claude 自己的 settings.json）
            if let Some(model_value) = model_arg {
                args.push("--model".to_string());
                args.push(model_value);
            }
            let mut cmd = build_claude_command(&runtime, CommandPurpose::Dev, &cwd, &args, &[])
                .map_err(|error| format!("failed to build Claude command: {}", error))?;
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let mut child = cmd.spawn().map_err(|error| format!("failed to start ClaudeCode: {}", error))?;
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(prompt.as_bytes()).map_err(|error| format!("failed to send prompt: {}", error))?;
            }
            // stderr 单独线程攒起来：claude 启动即失败时原因都在 stderr，不读就只能看到
            // "退出码 1、没有输出"（与 stream_session 同一个坑，这里一并修掉）
            let stderr_holder: std::sync::Arc<std::sync::Mutex<String>> = std::sync::Arc::default();
            let stderr_thread = {
                let stderr = child.stderr.take().expect("stderr should be piped");
                let holder = std::sync::Arc::clone(&stderr_holder);
                std::thread::spawn(move || {
                    use std::io::Read;
                    let mut text = String::new();
                    let _ = std::io::BufReader::new(stderr).take(64 * 1024).read_to_string(&mut text);
                    if !text.trim().is_empty() {
                        *holder.lock().unwrap() = text.trim().to_string();
                    }
                })
            };
            let stdout = child.stdout.take().expect("stdout should be piped");
            let reader = std::io::BufReader::new(stdout);
            use std::io::BufRead;

            let mut agent_session_id: Option<String> = None;
            let mut result_text: Option<String> = None;
            let mut error_text: Option<String> = None;

            for line in reader.lines() {
                let line = match line {
                    Ok(l) => l,
                    Err(_) => continue,
                };
                let event: serde_json::Value = match serde_json::from_str(&line) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                let event_type = event.get("type").and_then(|t| t.as_str()).unwrap_or("");
                let subtype = event.get("subtype").and_then(|s| s.as_str());
                match event_type {
                    "system" if subtype == Some("init") => {
                        if let Some(sid) = event.get("session_id").and_then(|s| s.as_str()) {
                            agent_session_id = Some(sid.to_string());
                            log::debug!("[claude] execute_once_with_session: session_id={}", sid);
                        }
                    }
                    "result" => {
                        let text = event.get("result").and_then(|r| r.as_str()).unwrap_or("");
                        let is_error = event.get("is_error").and_then(|e| e.as_bool()).unwrap_or(false);
                        if is_error {
                            error_text = Some(text.to_string());
                        } else {
                            result_text = Some(text.to_string());
                        }
                    }
                    _ => {}
                }
            }

            let _ = child.wait();
            let _ = stderr_thread.join();
            let stderr_note = stderr_holder.lock().map(|text| text.trim().to_string()).unwrap_or_default();

            if let Some(err) = error_text {
                return Err(if stderr_note.is_empty() { err } else { format!("{err}（stderr: {stderr_note}）") });
            }
            // result 事件为空时（如中途后台任务通知后的收尾语），退回读取会话 jsonl 的实质结果
            let result = result_text
                .filter(|text| !text.trim().is_empty())
                .map(|text| text.trim().to_string())
                .or_else(|| read_substantive_result(&cwd_str));
            match result {
                Some(text) => Ok((text, agent_session_id)),
                None => Err(if stderr_note.is_empty() {
                    "ClaudeCode produced no output".to_string()
                } else {
                    format!("ClaudeCode produced no output（stderr: {stderr_note}）")
                }),
            }
        }).await.map_err(|error| format!("task error: {}", error))?
    }

    fn default_model(&self) -> &str {
        &self.default_model
    }

    async fn create_session(&self, cwd: String, model: Option<String>) -> Result<String, String> {
        let session_id = Uuid::new_v4().to_string();
        let model = model.unwrap_or_else(|| self.default_model.clone());

        self.sessions.write().unwrap().insert(session_id.clone(), ClaudeSession {
            cwd,
            model,
        });

        Ok(session_id)
    }

    async fn send_message(&self, session_id: &str, message: &str) -> Result<AiResponse, String> {
        let session = self.sessions.read().unwrap().get(session_id)
            .cloned()
            .ok_or_else(|| "Session not found".to_string())?;

        let cwd = session.cwd.clone();
        let model = session.model.clone();
        let message = message.to_string();
        let model_arg = self.pass_model_arg(&model);
        let runtime = self.runtime()?;

        let result = tokio::task::spawn_blocking(move || {
            let mut args: Vec<String> = vec![
                "--print".to_string(),
                "--output-format".to_string(),
                "text".to_string(),
                "--permission-mode".to_string(),
                "bypassPermissions".to_string(),
            ];
            // 空/unknown/默认模型不传 --model（交给 claude 自己的 settings.json）
            if let Some(model_value) = model_arg {
                args.push("--model".to_string());
                args.push(model_value);
            }

            let cwd_path = std::path::Path::new(&cwd);
            let mut cmd = build_claude_command(&runtime, CommandPurpose::Chat, cwd_path, &args, &[])
                .map_err(|error| format!("Failed to build Claude command: {}", error))?;
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            let mut child = cmd.spawn()
                .map_err(|e| format!("Failed to start Claude: {}", e))?;

            if let Some(mut stdin) = child.stdin.take() {
                let msg = message.clone();
                std::thread::spawn(move || {
                    let _ = stdin.write_all(msg.as_bytes());
                });
            }

            let output = child.wait_with_output()
                .map_err(|e| format!("Claude process error: {}", e))?;

            if output.status.success() {
                String::from_utf8(output.stdout)
                    .map(|s| s.trim().to_string())
                    .map_err(|e| format!("Invalid UTF-8: {}", e))
            } else {
                let stderr = String::from_utf8_lossy(&output.stderr);
                Err(format!("Claude error: {}", stderr))
            }
        })
        .await
        .map_err(|e| format!("Task error: {}", e))?;

        let content = result?;

        Ok(AiResponse {
            content,
            model: session.model.clone(),
            usage: None,
            metadata: None,
        })
    }

    async fn send_message_streaming(
        &self,
        session_id: &str,
        message: &str,
        callback: Box<dyn Fn(AiEvent) + Send>,
    ) -> Result<(), String> {
        let session = self.sessions.read().unwrap().get(session_id)
            .cloned()
            .ok_or_else(|| "Session not found".to_string())?;

        let message = message.to_string();
        let cwd = session.cwd.clone();
        let model = session.model.clone();
        let model_arg = self.pass_model_arg(&model);
        let runtime = match self.runtime() {
            Ok(runtime) => runtime,
            Err(error) => return Err(error),
        };

        callback(AiEvent {
            event_type: "start".to_string(),
            data: AiEventData::Start {
                session_id: session_id.to_string(),
                model: model.clone(),
            },
        });

        tokio::task::spawn_blocking(move || {
            let mut args: Vec<String> = vec![
                "--print".to_string(),
                "--output-format".to_string(),
                "stream-json".to_string(),
                "--verbose".to_string(),
                "--permission-mode".to_string(),
                "bypassPermissions".to_string(),
            ];
            // 空/unknown/默认模型不传 --model（交给 claude 自己的 settings.json）
            if let Some(model_value) = model_arg {
                args.push("--model".to_string());
                args.push(model_value);
            }

            let cwd_path = std::path::Path::new(&cwd);
            let mut cmd = match build_claude_command(&runtime, CommandPurpose::Chat, cwd_path, &args, &[]) {
                Ok(cmd) => cmd,
                Err(error) => {
                    callback(AiEvent {
                        event_type: "error".to_string(),
                        data: AiEventData::Error {
                            message: format!("Failed to build Claude command: {}", error),
                        },
                    });
                    return;
                }
            };
            cmd.stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());

            let mut child = match cmd.spawn() {
                Ok(c) => c,
                Err(e) => {
                    callback(AiEvent {
                        event_type: "error".to_string(),
                        data: AiEventData::Error {
                            message: format!("Failed to start Claude: {}", e),
                        },
                    });
                    return;
                }
            };

            if let Some(mut stdin) = child.stdin.take() {
                let msg = message.clone();
                let _ = stdin.write_all(msg.as_bytes());
            }

            let stdout = child.stdout.take().expect("stdout should be piped");
            let reader = std::io::BufReader::new(stdout);
            use std::io::BufRead;

            for line in reader.lines() {
                let line = match line {
                    Ok(l) => l,
                    Err(e) => {
                        callback(AiEvent {
                            event_type: "error".to_string(),
                            data: AiEventData::Error {
                                message: format!("Read error: {}", e),
                            },
                        });
                        return;
                    }
                };

                let event: serde_json::Value = match serde_json::from_str(&line) {
                    Ok(v) => v,
                    Err(_) => continue,
                };

                let event_type = event.get("type").and_then(|t| t.as_str()).unwrap_or("");

                match event_type {
                    "assistant" => {
                        if let Some(message_obj) = event.get("message") {
                            if let Some(content_arr) = message_obj.get("content").and_then(|c| c.as_array()) {
                                for block in content_arr {
                                    let block_type = block.get("type").and_then(|t| t.as_str()).unwrap_or("");
                                    match block_type {
                                        "thinking" => {
                                            if let Some(thinking_text) = block.get("thinking").and_then(|t| t.as_str()) {
                                                callback(AiEvent {
                                                    event_type: "thinking".to_string(),
                                                    data: AiEventData::Thinking {
                                                        thinking: thinking_text.to_string(),
                                                    },
                                                });
                                            }
                                        }
                                        "tool_use" => {
                                            let id = block.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                                            let name = block.get("name").and_then(|v| v.as_str()).unwrap_or("unknown").to_string();
                                            let input = block.get("input").cloned().unwrap_or(serde_json::Value::Null);
                                            callback(AiEvent {
                                                event_type: "tool_call".to_string(),
                                                data: AiEventData::ToolCall { id, name, input },
                                            });
                                        }
                                        "text" => {
                                            if let Some(text) = block.get("text").and_then(|t| t.as_str()) {
                                                callback(AiEvent {
                                                    event_type: "chunk".to_string(),
                                                    data: AiEventData::Chunk {
                                                        content: text.to_string(),
                                                        accumulated: text.to_string(),
                                                    },
                                                });
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            }
                        }
                    }
                    "user" => {
                        if let Some(message_obj) = event.get("message") {
                            if let Some(content_arr) = message_obj.get("content").and_then(|c| c.as_array()) {
                                for block in content_arr {
                                    if block.get("type").and_then(|t| t.as_str()) == Some("tool_result") {
                                        let tool_use_id = block.get("tool_use_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                                        let content = block.get("content").map(|c| {
                                            if let Some(s) = c.as_str() { s.to_string() }
                                            else { c.to_string() }
                                        }).unwrap_or_default();
                                        callback(AiEvent {
                                            event_type: "tool_result".to_string(),
                                            data: AiEventData::ToolResult { id: tool_use_id, output: content },
                                        });
                                    }
                                }
                            }
                        }
                    }
                    "result" => {
                        let result_text = event.get("result").and_then(|r| r.as_str()).unwrap_or("");
                        let is_error = event.get("is_error").and_then(|e| e.as_bool()).unwrap_or(false);

                        if is_error {
                            callback(AiEvent {
                                event_type: "error".to_string(),
                                data: AiEventData::Error {
                                    message: result_text.to_string(),
                                },
                            });
                        } else {
                            callback(AiEvent {
                                event_type: "end".to_string(),
                                data: AiEventData::End {
                                    response: AiResponse {
                                        content: result_text.to_string(),
                                        model: model.clone(),
                                        usage: None,
                                        metadata: None,
                                    },
                                },
                            });
                        }
                    }
                    _ => {}
                }
            }

            let _ = child.wait();
        });

        Ok(())
    }

    fn set_model(&self, session_id: &str, model: &str) -> Result<(), String> {
        if let Some(session) = self.sessions.write().unwrap().get_mut(session_id) {
            session.model = model.to_string();
            Ok(())
        } else {
            Err("Session not found".to_string())
        }
    }

    fn get_model(&self, session_id: &str) -> Option<String> {
        self.sessions.read().unwrap().get(session_id).map(|s| s.model.clone())
    }

    fn delete_session(&self, session_id: &str) {
        self.sessions.write().unwrap().remove(session_id);
        if let Some(process) = self
            .processes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(session_id)
        {
            Self::kill_process(&process);
        }
    }

    fn stream_session(
        &self,
        session_id: &str,
        cwd: &str,
        model: &str,
        message: &str,
        tx: Option<&broadcast::Sender<String>>,
        existing_agent_session_id: Option<&str>,
        pid_callback: Option<Box<dyn Fn(u32) + Send>>,
        on_result_callback: Option<Box<dyn Fn() + Send>>,
    ) -> StreamResult {
        self.stream_session_profiled(
            session_id,
            cwd,
            model,
            message,
            tx,
            existing_agent_session_id,
            pid_callback,
            on_result_callback,
            None,
        )
    }

    fn stream_session_profiled(
        &self,
        session_id: &str,
        cwd: &str,
        model: &str,
        message: &str,
        tx: Option<&broadcast::Sender<String>>,
        existing_agent_session_id: Option<&str>,
        pid_callback: Option<Box<dyn Fn(u32) + Send>>,
        on_result_callback: Option<Box<dyn Fn() + Send>>,
        profile: Option<&str>,
    ) -> StreamResult {
        let supports_stream_input = self
            .runtime()
            .map(|runtime| runtime.capabilities.stream_json_input)
            .unwrap_or(false);
        if self.persistent_mode_enabled() && supports_stream_input {
            self.stream_session_persistent(
                session_id,
                cwd,
                model,
                message,
                tx,
                existing_agent_session_id,
                pid_callback,
                on_result_callback,
                profile,
            )
        } else {
            log::info!(
                "[claude-proc] fallback to oneshot session={}, persistent={}, stream_input={}, profile={:?}",
                session_id,
                self.persistent_mode_enabled(),
                supports_stream_input,
                profile
            );
            self.stream_session_oneshot(
                session_id,
                cwd,
                model,
                message,
                tx,
                existing_agent_session_id,
                pid_callback,
                on_result_callback,
                profile,
            )
        }
    }
    async fn is_available(&self) -> bool {
        self.runtime_cache.get_or_detect().is_ok()
    }

    async fn version(&self) -> Option<String> {
        self.runtime_cache
            .get_or_detect()
            .ok()
            .map(|runtime| runtime.version_output)
    }
}

impl Drop for ClaudeAssistant {
    fn drop(&mut self) {
        let processes = self
            .processes
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain()
            .collect::<Vec<_>>();
        for (_, process) in processes {
            Self::kill_process(&process);
        }
    }
}
