//! 会话导出 / 导入（.ccwebsession.zip）。
//!
//! 不经过 patch_search，只在 cc-web 本机读写：
//! - 导出：manifest.json + messages.json + 可选 attachments/ + 可选 artifacts/；
//! - 导入：校验 ZIP → 新建会话 → 复制消息 → 解压附件/产物 → 保存 sessions.json。
//!
//! 导出始终包含完整 `content`（内部提示词），不提供关闭选项；界面只展示 display_content。

use actix_multipart::Multipart;
use actix_web::{web, HttpRequest, HttpResponse};
use futures::StreamExt;
use serde::Deserialize;
use serde_json::{json, Value};
use std::io::{Cursor, Read, Write};
use std::path::{Component, Path, PathBuf};
use uuid::Uuid;

use crate::models::{ContentBlock, Message, Session};
use crate::AppState;

const MAX_PACKAGE_BYTES: u64 = 500 * 1024 * 1024;
const MAX_UNPACKED_BYTES: u64 = 500 * 1024 * 1024;
const MAX_FILES: usize = 10_000;
const MAX_TEXT_FIELD: usize = 16 * 1024;

#[derive(Deserialize)]
pub struct ExportQuery {
    pub include_tool_results: Option<String>,
    pub include_attachments: Option<String>,
    pub include_artifacts: Option<String>,
    pub artifact_dir: Option<String>,
}

fn truthy(value: &Option<String>, default: bool) -> bool {
    match value.as_deref().map(str::trim) {
        Some("1") | Some("true") | Some("yes") => true,
        Some("0") | Some("false") | Some("no") => false,
        _ => default,
    }
}

fn local_only(req: &HttpRequest) -> Result<(), HttpResponse> {
    if std::env::var("CCWEB_ALLOW_REMOTE_TRANSFER").ok().as_deref() == Some("1") {
        return Ok(());
    }
    let loopback = req
        .peer_addr()
        .map(|addr| addr.ip().is_loopback())
        .unwrap_or(false);
    if !loopback {
        return Err(HttpResponse::Forbidden().json(json!({
            "success": false,
            "error": "会话导出/导入只允许本机请求"
        })));
    }
    // 同源校验：浏览器跨源调用时 Host 与 Origin 不一致，直接拒绝。
    if let (Some(origin), Some(host)) = (
        req.headers().get("Origin").and_then(|v| v.to_str().ok()),
        req.headers().get("Host").and_then(|v| v.to_str().ok()),
    ) {
        let origin_host = origin
            .split_once("://")
            .map(|(_, rest)| rest.split('/').next().unwrap_or(rest))
            .unwrap_or(origin);
        if !origin_host.eq_ignore_ascii_case(host) {
            return Err(HttpResponse::Forbidden().json(json!({
                "success": false,
                "error": "跨源请求不允许导出/导入会话"
            })));
        }
    }
    Ok(())
}

fn is_safe_rel(rel: &Path) -> bool {
    !rel.as_os_str().is_empty()
        && rel
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
}

fn collect_files(
    root: &Path,
    current: &Path,
    files: &mut Vec<(PathBuf, u64)>,
    total: &mut u64,
) -> Result<(), String> {
    let entries = std::fs::read_dir(current).map_err(|e| format!("读取目录失败：{e}"))?;
    for entry in entries.flatten() {
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path)
            .map_err(|e| format!("读取文件信息失败：{e}"))?;
        if meta.file_type().is_symlink() {
            return Err(format!("产物目录包含符号链接，已拒绝：{}", path.display()));
        }
        if meta.is_dir() {
            collect_files(root, &path, files, total)?;
        } else if meta.is_file() {
            let canonical = path
                .canonicalize()
                .map_err(|e| format!("解析产物路径失败：{e}"))?;
            if !canonical.starts_with(root) {
                return Err("产物路径越过了允许的目录".to_string());
            }
            *total = total.saturating_add(meta.len());
            if *total > MAX_PACKAGE_BYTES {
                return Err("产物总大小超过 500MB 限制".to_string());
            }
            files.push((canonical, meta.len()));
            if files.len() > MAX_FILES {
                return Err("产物文件数超过 10000 限制".to_string());
            }
        }
    }
    Ok(())
}

fn allowed_artifact_root(session_cwd: &str, artifact: &Path) -> bool {
    let allowed = [
        crate::cc_web_dir().join("temp"),
        crate::cc_web_dir().join("imported"),
    ];
    if let Ok(cwd) = Path::new(session_cwd).canonicalize() {
        if artifact.starts_with(&cwd) {
            return true;
        }
    }
    allowed.iter().any(|root| {
        root.canonicalize()
            .map(|canonical| artifact.starts_with(canonical))
            .unwrap_or(false)
    })
}

fn filtered_messages(messages: &[Message], include_tools: bool) -> Vec<Message> {
    let mut out = messages.to_vec();
    if !include_tools {
        for message in &mut out {
            if let Some(blocks) = &mut message.content_blocks {
                blocks.retain(|block| {
                    !matches!(block, ContentBlock::ToolUse { .. } | ContentBlock::ToolResult { .. })
                });
            }
        }
    }
    out
}

/// GET /api/sessions/{id}/export
pub async fn export_session(
    data: web::Data<AppState>,
    path: web::Path<String>,
    query: web::Query<ExportQuery>,
    req: HttpRequest,
) -> HttpResponse {
    if let Err(response) = local_only(&req) {
        return response;
    }
    let session_id = path.into_inner();
    let session = match data.sessions.read() {
        Ok(sessions) => match sessions.get(&session_id).cloned() {
            Some(session) => session,
            None => {
                return HttpResponse::NotFound().json(json!({ "success": false, "error": "会话不存在" }))
            }
        },
        Err(_) => {
            return HttpResponse::InternalServerError()
                .json(json!({ "success": false, "error": "读取会话失败" }))
        }
    };

    let include_tools = truthy(&query.include_tool_results, true);
    let include_attachments = truthy(&query.include_attachments, false);
    let include_artifacts = truthy(&query.include_artifacts, false);
    let artifact_dir = query
        .artifact_dir
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);

    let mut artifact_files: Vec<(PathBuf, u64)> = Vec::new();
    let mut artifact_root: Option<PathBuf> = None;
    if include_artifacts {
        let Some(requested) = artifact_dir else {
            return HttpResponse::BadRequest().json(json!({
                "success": false,
                "error": "勾选产物时必须提供 artifact_dir"
            }));
        };
        let canonical = match requested.canonicalize() {
            Ok(path) if path.is_dir() => path,
            _ => {
                return HttpResponse::BadRequest().json(json!({
                    "success": false,
                    "error": "产物目录不存在或不是目录"
                }))
            }
        };
        if !allowed_artifact_root(&session.cwd, &canonical) {
            return HttpResponse::Forbidden().json(json!({
                "success": false,
                "error": "产物目录不在允许范围内（只允许数据目录 temp/imported 或会话工作目录）"
            }));
        }
        let mut total = 0u64;
        if let Err(error) = collect_files(&canonical, &canonical, &mut artifact_files, &mut total) {
            return HttpResponse::BadRequest().json(json!({ "success": false, "error": error }));
        }
        artifact_root = Some(canonical);
    }

    let mut attachment_files: Vec<(PathBuf, u64)> = Vec::new();
    if include_attachments {
        let dir = Path::new(&session.cwd).join("attachments");
        if dir.is_dir() {
            let mut total = 0u64;
            if let Err(error) = collect_files(&dir, &dir, &mut attachment_files, &mut total) {
                return HttpResponse::BadRequest().json(json!({ "success": false, "error": error }));
            }
        }
    }

    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    let mut add_file = |name: &str, bytes: &[u8]| -> Result<(), String> {
        zip.start_file(name, options)
            .map_err(|e| format!("写入 ZIP 失败：{e}"))?;
        zip.write_all(bytes).map_err(|e| format!("写入 ZIP 失败：{e}"))
    };

    let messages = filtered_messages(&session.messages, include_tools);
    let messages_json = serde_json::to_vec_pretty(&messages).unwrap_or_else(|_| b"[]".to_vec());
    let artifacts_json = match (&artifact_root, artifact_files.len()) {
        (Some(root), count) => {
            let total: u64 = artifact_files.iter().map(|(_, size)| *size).sum();
            json!({
                "included": true,
                "root_name": root.file_name().and_then(|v| v.to_str()).unwrap_or("artifacts"),
                "source_path": root.to_string_lossy(),
                "file_count": count,
                "total_size": total,
                "zip_prefix": format!("artifacts/{}", root.file_name().and_then(|v| v.to_str()).unwrap_or("artifacts")),
            })
        }
        _ => json!({ "included": false }),
    };
    let manifest = json!({
        "format": "ccweb-session",
        "format_version": 1,
        "exported_at": chrono::Utc::now().to_rfc3339(),
        "source": {
            "edition": crate::api::update::EDITION,
            "app_version": env!("CARGO_PKG_VERSION"),
            "assistant": session.assistant,
            "model": session.model,
        },
        "session": {
            "name": session.name,
            "source_cwd": session.cwd,
            "created_at": session.created_at.to_rfc3339(),
            "updated_at": session.updated_at.to_rfc3339(),
            "message_count": session.messages.len(),
        },
        "options": {
            "include_tool_results": include_tools,
            "include_attachments": include_attachments,
            "include_artifacts": include_artifacts,
            "includes_internal_prompts": true,
        },
        "artifacts": artifacts_json,
    });
    let manifest_json = serde_json::to_vec_pretty(&manifest).unwrap_or_default();
    if let Err(error) = add_file("manifest.json", &manifest_json)
        .and_then(|_| add_file("messages.json", &messages_json))
    {
        return HttpResponse::InternalServerError().json(json!({ "success": false, "error": error }));
    }

    let attach_root = Path::new(&session.cwd).join("attachments");
    for (path, _) in &attachment_files {
        if let Ok(rel) = path.strip_prefix(&attach_root) {
            if let Ok(bytes) = std::fs::read(path) {
                let name = format!("attachments/{}", rel.to_string_lossy().replace('\\', "/"));
                if let Err(error) = add_file(&name, &bytes) {
                    return HttpResponse::InternalServerError()
                        .json(json!({ "success": false, "error": error }));
                }
            }
        }
    }
    if let (Some(root), true) = (&artifact_root, include_artifacts) {
        for (path, _) in &artifact_files {
            if let Ok(rel) = path.strip_prefix(root) {
                if let Ok(bytes) = std::fs::read(path) {
                    let name = format!(
                        "artifacts/{}/{}",
                        root.file_name().and_then(|v| v.to_str()).unwrap_or("artifacts"),
                        rel.to_string_lossy().replace('\\', "/")
                    );
                    if let Err(error) = add_file(&name, &bytes) {
                        return HttpResponse::InternalServerError()
                            .json(json!({ "success": false, "error": error }));
                    }
                }
            }
        }
    }

    let cursor = match zip.finish() {
        Ok(cursor) => cursor,
        Err(error) => {
            return HttpResponse::InternalServerError()
                .json(json!({ "success": false, "error": format!("生成会话包失败：{error}") }))
        }
    };
    let bytes = cursor.into_inner();
    let file_name = format!("{}.ccwebsession.zip", session_id);
    HttpResponse::Ok()
        .content_type("application/zip")
        .insert_header(("Content-Disposition", format!("attachment; filename=\"{file_name}\"")))
        .body(bytes)
}

fn safe_member<R: Read + ?Sized>(entry: &zip::read::ZipFile<'_, R>) -> Option<PathBuf> {
    let enclosed = entry.enclosed_name()?;
    if is_safe_rel(&enclosed) {
        Some(enclosed)
    } else {
        None
    }
}

fn unique_dir(base: &Path) -> PathBuf {
    if !base.exists() {
        return base.to_path_buf();
    }
    let name = base.file_name().and_then(|v| v.to_str()).unwrap_or("artifacts");
    for index in 2..10_000 {
        let candidate = base.with_file_name(format!("{name}-{index}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    base.to_path_buf()
}

fn unique_file(base: &Path) -> PathBuf {
    if !base.exists() {
        return base.to_path_buf();
    }
    let name = base.file_name().and_then(|v| v.to_str()).unwrap_or("file");
    let parent = base.parent().unwrap_or_else(|| Path::new("."));
    for index in 2..10_000 {
        let candidate = parent.join(format!("{name}-{index}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    base.to_path_buf()
}

/// POST /api/sessions/import （multipart: file / cwd / assistant）
pub async fn import_session(
    mut payload: Multipart,
    data: web::Data<AppState>,
    req: HttpRequest,
) -> HttpResponse {
    if let Err(response) = local_only(&req) {
        return response;
    }
    let mut package: Option<Vec<u8>> = None;
    let mut cwd = String::new();
    let mut assistant = String::new();
    while let Some(item) = payload.next().await {
        let mut field = match item {
            Ok(field) => field,
            Err(error) => {
                return HttpResponse::BadRequest()
                    .json(json!({ "success": false, "error": format!("读取上传失败：{error}") }))
            }
        };
        let name = field.name().unwrap_or("").to_string();
        match name.as_str() {
            "file" => {
                let mut bytes = Vec::new();
                while let Some(chunk) = field.next().await {
                    let chunk = match chunk {
                        Ok(chunk) => chunk,
                        Err(error) => {
                            return HttpResponse::BadRequest().json(json!({
                                "success": false,
                                "error": format!("读取会话包失败：{error}")
                            }))
                        }
                    };
                    if bytes.len() as u64 + chunk.len() as u64 > MAX_PACKAGE_BYTES {
                        return HttpResponse::PayloadTooLarge().json(json!({
                            "success": false,
                            "error": "会话包超过 500MB 限制"
                        }));
                    }
                    bytes.extend_from_slice(&chunk);
                }
                package = Some(bytes);
            }
            "cwd" | "assistant" => {
                let mut bytes = Vec::new();
                while let Some(chunk) = field.next().await {
                    let chunk = match chunk {
                        Ok(chunk) => chunk,
                        Err(_) => break,
                    };
                    if bytes.len() + chunk.len() > MAX_TEXT_FIELD {
                        return HttpResponse::BadRequest()
                            .json(json!({ "success": false, "error": "表单字段过长" }));
                    }
                    bytes.extend_from_slice(&chunk);
                }
                let text = String::from_utf8_lossy(&bytes).trim().to_string();
                if name == "cwd" {
                    cwd = text;
                } else {
                    assistant = text;
                }
            }
            _ => while field.next().await.is_some() {},
        }
    }

    let Some(package) = package else {
        return HttpResponse::BadRequest().json(json!({ "success": false, "error": "缺少会话包文件" }));
    };
    if cwd.trim().is_empty() {
        return HttpResponse::BadRequest().json(json!({ "success": false, "error": "请填写本机工作目录" }));
    }
    let cwd = cwd.trim().to_string();
    let cwd_path = PathBuf::from(&cwd);
    if let Err(error) = std::fs::create_dir_all(&cwd_path) {
        return HttpResponse::BadRequest()
            .json(json!({ "success": false, "error": format!("创建工作目录失败：{error}") }));
    }

    let mut archive = match zip::ZipArchive::new(Cursor::new(package)) {
        Ok(archive) => archive,
        Err(error) => {
            return HttpResponse::BadRequest()
                .json(json!({ "success": false, "error": format!("不是有效的会话包：{error}") }))
        }
    };

    let mut total_size = 0u64;
    let entry_count = archive.len();
    for index in 0..entry_count {
        let entry = match archive.by_index(index) {
            Ok(entry) => entry,
            Err(error) => {
                return HttpResponse::BadRequest()
                    .json(json!({ "success": false, "error": format!("读取会话包失败：{error}") }))
            }
        };
        if safe_member(&entry).is_none() {
            return HttpResponse::BadRequest()
                .json(json!({ "success": false, "error": "会话包包含非法路径" }));
        }
        total_size = total_size.saturating_add(entry.size());
        if total_size > MAX_UNPACKED_BYTES || entry_count > MAX_FILES {
            return HttpResponse::PayloadTooLarge().json(json!({
                "success": false,
                "error": "会话包解压后超过大小/文件数限制"
            }));
        }
    }

    let mut manifest: Value = Value::Null;
    let mut messages_raw = Vec::new();
    for index in 0..entry_count {
        let mut entry = match archive.by_index(index) {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let Some(rel) = safe_member(&entry) else { continue };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if rel_str == "manifest.json" {
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).ok();
            manifest = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        } else if rel_str == "messages.json" {
            entry.read_to_end(&mut messages_raw).ok();
        }
    }
    if manifest.get("format").and_then(Value::as_str) != Some("ccweb-session")
        || manifest.get("format_version").and_then(Value::as_i64) != Some(1)
    {
        return HttpResponse::BadRequest().json(json!({
            "success": false,
            "error": "会话包格式或版本不受支持"
        }));
    }
    let messages: Vec<Message> = match serde_json::from_slice(&messages_raw) {
        Ok(messages) => messages,
        Err(error) => {
            return HttpResponse::BadRequest().json(json!({
                "success": false,
                "error": format!("messages.json 结构错误：{error}")
            }))
        }
    };
    if messages.len() > MAX_FILES {
        return HttpResponse::BadRequest().json(json!({ "success": false, "error": "消息数量超出限制" }));
    }

    let root_name = manifest
        .get("artifacts")
        .and_then(|v| v.get("included"))
        .and_then(Value::as_bool)
        .unwrap_or(false)
        .then(|| {
            manifest
                .get("artifacts")
                .and_then(|v| v.get("root_name"))
                .and_then(Value::as_str)
                .map(|value| value.to_string())
        })
        .flatten()
        .unwrap_or_else(|| "artifacts".to_string());
    let root_name = safe_component(&root_name);

    let session_id = Uuid::new_v4().to_string();
    let artifact_target = unique_dir(&cwd_path.join("artifacts").join(&root_name));
    let attachment_dir = cwd_path.join("attachments");
    std::fs::create_dir_all(&artifact_target).ok();
    std::fs::create_dir_all(&attachment_dir).ok();
    let mut imported_artifact = false;
    let mut imported_attachments = false;

    for index in 0..entry_count {
        let mut entry = match archive.by_index(index) {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        let Some(rel) = safe_member(&entry) else { continue };
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if rel_str == "manifest.json" || rel_str == "messages.json" {
            continue;
        }
        let target = if let Some(rest) = rel_str.strip_prefix("artifacts/") {
            let rest = rest
                .strip_prefix(&format!("{root_name}/"))
                .unwrap_or(rest);
            let rest_path = Path::new(rest);
            if !is_safe_rel(rest_path) {
                continue;
            }
            imported_artifact = true;
            artifact_target.join(rest_path)
        } else if let Some(rest) = rel_str.strip_prefix("attachments/") {
            let rest_path = Path::new(rest);
            if !is_safe_rel(rest_path) {
                continue;
            }
            imported_attachments = true;
            unique_file(&attachment_dir.join(rest_path))
        } else {
            continue;
        };
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        let mut out = match std::fs::File::create(&target) {
            Ok(file) => file,
            Err(error) => {
                return HttpResponse::InternalServerError().json(json!({
                    "success": false,
                    "error": format!("写入导入文件失败：{error}")
                }))
            }
        };
        if let Err(error) = std::io::copy(&mut entry, &mut out) {
            return HttpResponse::InternalServerError().json(json!({
                "success": false,
                "error": format!("写入导入文件失败：{error}")
            }));
        }
    }

    let source = manifest.get("source").cloned().unwrap_or(Value::Null);
    let session_meta = manifest.get("session").cloned().unwrap_or(Value::Null);
    let source_cwd = session_meta.get("source_cwd").and_then(Value::as_str).unwrap_or("");
    let name = session_meta
        .get("name")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(|value| value.to_string())
        .unwrap_or_else(|| "导入会话".to_string());
    let source_assistant = source
        .get("assistant")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or("claude");
    let assistant = if assistant.trim().is_empty() {
        source_assistant.to_string()
    } else {
        assistant.trim().to_string()
    };
    let notice = format!(
        "本会话由其他用户导入。\n原始工作目录：{}\n如需继续，请使用当前工作目录：{}",
        if source_cwd.is_empty() { "（未知）" } else { source_cwd },
        cwd
    );
    let mut imported_messages = vec![Message {
        role: "assistant".to_string(),
        content: notice,
        timestamp: chrono::Utc::now().timestamp_millis(),
        content_blocks: None,
        assistant: None,
        display_content: Some("会话导入说明".to_string()),
    }];
    imported_messages.extend(messages);

    let now = chrono::Utc::now();
    let session = Session {
        id: session_id.clone(),
        assistant: assistant.clone(),
        cwd: cwd.clone(),
        model: manifest
            .get("source")
            .and_then(|v| v.get("model"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        messages: imported_messages,
        created_at: now,
        updated_at: now,
        history_context: None,
        name: Some(name),
        agent_session_id: None,
        history_already_sent: false,
        artifact_dir: if imported_artifact {
            Some(artifact_target.to_string_lossy().into_owned())
        } else {
            None
        },
        profile: None,
    };

    {
        let mut sessions = data.sessions.write().unwrap_or_else(|e| e.into_inner());
        sessions.insert(session_id.clone(), session);
        crate::save_sessions_to_disk(&sessions);
    }

    HttpResponse::Ok().json(json!({
        "success": true,
        "sessionId": session_id,
        "artifact_dir": if imported_artifact {
            Value::String(artifact_target.to_string_lossy().into_owned())
        } else {
            Value::Null
        },
        "has_attachments": imported_attachments,
    }))
}

fn safe_component(value: &str) -> String {
    let sanitized: String = value
        .chars()
        .map(|ch| match ch {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' | '.' => ch,
            _ => '_',
        })
        .collect();
    let trimmed = sanitized.trim_matches('.').trim();
    if trimmed.is_empty() {
        "artifacts".to_string()
    } else {
        trimmed.to_string()
    }
}
