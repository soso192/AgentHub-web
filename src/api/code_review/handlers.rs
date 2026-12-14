use actix_web::{web, HttpResponse};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::{save_code_reviews_to_disk_async, AppState};

fn ok(data: Value) -> HttpResponse {
    HttpResponse::Ok().json(json!({ "code": 0, "data": data }))
}

fn host_name() -> String {
    for key in ["COMPUTERNAME", "HOSTNAME"] {
        if let Ok(v) = std::env::var(key) {
            let v = v.trim().to_string();
            if !v.is_empty() {
                return v;
            }
        }
    }
    "unknown".to_string()
}

fn valid_run_id(run_id: &str) -> bool {
    !run_id.is_empty()
        && run_id.len() <= 128
        && run_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn value_str<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

/// GET /api/code-review/runs
pub async fn list_runs(data: web::Data<AppState>) -> HttpResponse {
    let mut runs: Vec<Value> = data
        .code_reviews
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .cloned()
        .collect();
    runs.sort_by(|a, b| {
        value_str(b, "created_at")
            .cmp(value_str(a, "created_at"))
            .then_with(|| value_str(b, "id").cmp(value_str(a, "id")))
    });
    HttpResponse::Ok().json(json!({
        "code": 0,
        "data": runs,
        "host": host_name(),
    }))
}

/// GET /api/code-review/runs/{id}
pub async fn get_run(id: web::Path<String>, data: web::Data<AppState>) -> HttpResponse {
    let run = data
        .code_reviews
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(&id.into_inner())
        .cloned();
    match run {
        Some(run) => ok(run),
        None => HttpResponse::NotFound().json(json!({ "error": "审查记录不存在" })),
    }
}

/// PUT /api/code-review/runs/{id} —— 整对象 upsert。
pub async fn put_run(
    id: web::Path<String>,
    body: web::Json<Value>,
    data: web::Data<AppState>,
) -> HttpResponse {
    let id = id.into_inner();
    if !valid_run_id(&id) {
        return HttpResponse::BadRequest().json(json!({ "error": "审查标识不合法" }));
    }
    let mut run = body.into_inner();
    if !run.is_object() {
        return HttpResponse::BadRequest().json(json!({ "error": "审查记录必须是 JSON 对象" }));
    }
    run["id"] = Value::String(id.clone());
    data.code_reviews
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id, run);
    save_code_reviews_to_disk_async(&data);
    ok(Value::Null)
}

/// DELETE /api/code-review/runs/{id}
pub async fn delete_run(id: web::Path<String>, data: web::Data<AppState>) -> HttpResponse {
    let removed = data
        .code_reviews
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&id.into_inner())
        .is_some();
    if removed {
        save_code_reviews_to_disk_async(&data);
    }
    ok(json!({ "deleted": if removed { 1 } else { 0 } }))
}

#[derive(Deserialize)]
pub struct FinalizeRequest {
    #[serde(default)]
    pub report: Value,
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

/// POST /api/code-review/runs/{id}/finalize
///
/// 前端在会话结束后从最后一条回复里取 `<review-report>` JSON，交给这里归档。
/// 结构校验和 Excel 导出都在本机完成；即使解析失败，记录和会话仍然保留。
pub async fn finalize(
    id: web::Path<String>,
    body: web::Json<FinalizeRequest>,
    data: web::Data<AppState>,
) -> HttpResponse {
    let id = id.into_inner();
    let mut run = match data
        .code_reviews
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(&id)
        .cloned()
    {
        Some(run) => run,
        None => return HttpResponse::NotFound().json(json!({ "error": "审查记录不存在" })),
    };

    if let Some(error) = body.error.as_deref() {
        run["status"] = Value::String("failed".into());
        run["error"] = Value::String(error.to_string());
    } else if body.report.is_object() {
        let report = &body.report;
        for key in [
            "summary",
            "comments",
            "skipped",
            "behavior_changes",
            "execution",
            "conclusion",
        ] {
            if let Some(value) = report.get(key) {
                run[key] = value.clone();
            }
        }
        run["report"] = report.clone();
        run["status"] = Value::String(
            body.status
                .clone()
                .unwrap_or_else(|| "completed".to_string()),
        );
        // comments 存在但 summary 缺失时，补一份最小统计，Excel 导出仍然可用。
        if run.get("summary").map(|v| v.is_null()).unwrap_or(true) {
            if let Some(comments) = report.get("comments").and_then(Value::as_array) {
                let mut counts = json!({ "critical": 0, "high": 0, "medium": 0, "low": 0 });
                for comment in comments {
                    let severity = comment
                        .get("severity")
                        .and_then(Value::as_str)
                        .unwrap_or("medium");
                    let key = match severity {
                        "critical" | "严重" => "critical",
                        "high" | "高" => "high",
                        "low" | "低" => "low",
                        _ => "medium",
                    };
                    let next = counts.get(key).and_then(Value::as_i64).unwrap_or(0) + 1;
                    counts[key] = json!(next);
                }
                run["summary"] = json!({
                    "total_files": report.get("summary").and_then(|s| s.get("total_files")).cloned().unwrap_or(Value::Null),
                    "reviewed_files": report.get("summary").and_then(|s| s.get("reviewed_files")).cloned().unwrap_or(Value::Null),
                    "skipped_files": report.get("skipped").and_then(Value::as_array).map(|v| v.len()).unwrap_or(0),
                    "coverage_rate": report.get("summary").and_then(|s| s.get("coverage_rate")).cloned().unwrap_or(Value::Null),
                    "counts": counts,
                });
            }
        }
    } else {
        run["status"] = Value::String("failed".into());
        run["error"] = Value::String("未找到结构化审查报告".into());
    }

    // 模型可能返回 100 / "95%" / 0.95；统一存成 0..1，前端和 Excel 才能一致地乘 100。
    crate::api::code_review::normalize_summary_coverage(&mut run);

    run["finished_at"] = Value::String(chrono::Utc::now().to_rfc3339());
    run["updated_at"] = Value::String(chrono::Utc::now().to_rfc3339());

    // 审查结束即生成 Excel，路径写回记录；用户点“导出 Excel”时优先返回这份文件。
    if let Ok(bytes) = crate::api::code_review::xlsx::build(&run) {
        let dir = crate::cc_web_dir().join("code_reviews").join(&id);
        if std::fs::create_dir_all(&dir).is_ok() {
            let path = dir.join("report.xlsx");
            if std::fs::write(&path, bytes).is_ok() {
                run["report_xlsx_path"] = Value::String(path.to_string_lossy().to_string());
            }
        }
    }

    data.code_reviews
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id, run.clone());
    save_code_reviews_to_disk_async(&data);
    ok(run)
}

/// GET /api/code-review/runs/{id}/session —— 只读会话快照，供详情页“会话记录”使用。
pub async fn get_session(id: web::Path<String>, data: web::Data<AppState>) -> HttpResponse {
    let session_id = {
        let runs = data
            .code_reviews
            .read()
            .unwrap_or_else(|e| e.into_inner());
        runs.get(&id.into_inner())
            .and_then(|run| run.get("session_id"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    if session_id.is_empty() {
        return HttpResponse::NotFound().json(json!({ "error": "该审查没有关联会话" }));
    }
    let sessions = data.sessions.read().unwrap_or_else(|e| e.into_inner());
    match sessions.get(&session_id) {
        Some(session) => HttpResponse::Ok().json(json!({
            "sessionId": session.id.clone(),
            "assistant": session.assistant.clone(),
            "cwd": session.cwd.clone(),
            "model": session.model.clone(),
            "name": session.name.clone(),
            "messages": session.messages.clone(),
            "created": session.created_at.to_rfc3339(),
            "modified": session.updated_at.to_rfc3339(),
        })),
        None => HttpResponse::NotFound().json(json!({ "error": "会话不存在或已被删除" })),
    }
}

/// POST /api/code-review/runs/{id}/cancel
pub async fn cancel(id: web::Path<String>, data: web::Data<AppState>) -> HttpResponse {
    let id = id.into_inner();
    let session_id = {
        let runs = data
            .code_reviews
            .read()
            .unwrap_or_else(|e| e.into_inner());
        runs.get(&id)
            .and_then(|run| run.get("session_id"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    if session_id.is_empty() {
        return HttpResponse::BadRequest().json(json!({ "error": "该审查没有关联会话" }));
    }
    let _ = crate::api::agent::abort_session(
        data.clone(),
        web::Path::from(session_id),
    )
    .await;
    let mut run = match data
        .code_reviews
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(&id)
        .cloned()
    {
        Some(run) => run,
        None => return HttpResponse::NotFound().json(json!({ "error": "审查记录不存在" })),
    };
    run["status"] = Value::String("cancelled".into());
    run["updated_at"] = Value::String(chrono::Utc::now().to_rfc3339());
    data.code_reviews
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id, run.clone());
    save_code_reviews_to_disk_async(&data);
    ok(run)
}

/// GET /api/code-review/runs/{id}/report.xlsx
pub async fn report_xlsx(id: web::Path<String>, data: web::Data<AppState>) -> HttpResponse {
    let run = data
        .code_reviews
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(&id.into_inner())
        .cloned();
    let Some(run) = run else {
        return HttpResponse::NotFound().json(json!({ "error": "审查记录不存在" }));
    };
    // 每次下载都按当前模板重新生成，避免历史记录继续返回旧版（五张表）文件。
    match crate::api::code_review::xlsx::build(&run) {
        Ok(bytes) => HttpResponse::Ok()
            .content_type("application/vnd.openxmlformats-officedocument.spreadsheetml.sheet")
            .insert_header((
                "Content-Disposition",
                format!("attachment; filename=\"code-review-{}.xlsx\"", run.get("id").and_then(Value::as_str).unwrap_or("report")),
            ))
            .body(bytes),
        Err(err) => HttpResponse::InternalServerError().json(json!({ "error": err })),
    }
}

#[derive(Deserialize)]
pub struct CommitsQuery {
    pub dir: String,
    #[serde(default)]
    pub limit: Option<usize>,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default)]
    pub keyword: Option<String>,
    #[serde(default)]
    pub since: Option<String>,
    #[serde(default)]
    pub until: Option<String>,
}

/// GET /api/code-review/git/commits?dir=...&limit=...
pub async fn git_commits(query: web::Query<CommitsQuery>) -> HttpResponse {
    let dir = query.dir.trim().to_string();
    if dir.is_empty() {
        return HttpResponse::BadRequest().json(json!({ "error": "dir is required" }));
    }
    let limit = query.limit.unwrap_or(100).clamp(1, 500);
    let author = query.author.clone().unwrap_or_default();
    let keyword = query.keyword.clone().unwrap_or_default();
    let since = query.since.clone().unwrap_or_default();
    let until = query.until.clone().unwrap_or_default();
    let result = web::block(move || -> Result<Vec<Value>, String> {
        let mut command = Command::new("git");
        command
            .arg("-C")
            .arg(&dir)
            .arg("log")
            .arg("-n")
            .arg(limit.to_string())
            .arg("--date=iso-strict")
            .arg("--pretty=format:%H%x1f%h%x1f%an%x1f%ad%x1f%s%x1f%P%x1e");
        if !author.trim().is_empty() {
            command.arg(format!("--author={}", author.trim()));
        }
        if !keyword.trim().is_empty() {
            command.arg(format!("--grep={}", keyword.trim()));
        }
        if !since.trim().is_empty() {
            command.arg(format!("--since={}", since.trim()));
        }
        if !until.trim().is_empty() {
            command.arg(format!("--until={}", until.trim()));
        }
        let output = command
            .output()
            .map_err(|e| format!("执行 git 失败: {e}"))?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let mut commits = Vec::new();
        for record in text.split('\u{1e}') {
            let record = record.trim();
            if record.is_empty() {
                continue;
            }
            let parts: Vec<&str> = record.split('\u{1f}').collect();
            if parts.len() < 5 {
                continue;
            }
            let parents_raw = parts.get(5).copied().unwrap_or("");
            let parents: Vec<&str> = parents_raw.split_whitespace().collect();
            commits.push(json!({
                "hash": parts[0],
                "short": parts[1],
                "author": parts[2],
                "date": parts[3],
                "subject": parts[4],
                "parents": parents,
                "is_merge": parents.len() > 1,
            }));
        }
        Ok(commits)
    })
    .await;

    match result {
        Ok(Ok(commits)) => HttpResponse::Ok().json(json!({ "commits": commits })),
        Ok(Err(err)) => HttpResponse::BadRequest().json(json!({ "error": err })),
        Err(err) => HttpResponse::InternalServerError().json(json!({ "error": format!("{err}") })),
    }
}

#[derive(Deserialize)]
pub struct PreviewRequest {
    pub dir: String,
    #[serde(default)]
    pub excludes: Option<String>,
}

/// POST /api/code-review/preview —— 只做文件清单预览，不调用模型。
pub async fn preview(body: web::Json<PreviewRequest>, data: web::Data<AppState>) -> HttpResponse {
    let dir = body.dir.trim().to_string();
    if dir.is_empty() {
        return HttpResponse::BadRequest().json(json!({ "error": "dir is required" }));
    }
    if !Path::new(&dir).is_dir() {
        return HttpResponse::BadRequest().json(json!({ "error": "目录不存在或不可读" }));
    }
    let excludes: Vec<String> = body
        .excludes
        .as_deref()
        .unwrap_or("")
        .split(',')
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let result = web::block(move || count_files(Path::new(&dir), &excludes)).await;
    let _ = data;
    match result {
        Ok((count, files, truncated)) => {
            HttpResponse::Ok().json(json!({ "count": count, "files": files, "truncated": truncated }))
        }
        Err(err) => HttpResponse::InternalServerError().json(json!({ "error": format!("{err}") })),
    }
}

const SKIP_DIRS: &[&str] = &[
    ".git", ".svn", ".hg", "node_modules", "target", "build", "dist", "out", "bin", "obj",
    "vendor", ".idea", ".vscode", "__pycache__", ".venv", "venv", ".gradle", ".next",
];

const ALLOWED_EXTS: &[&str] = &[
    "java", "xml", "properties", "sql", "js", "jsx", "ts", "tsx", "vue", "py", "go", "c",
    "cc", "cpp", "h", "hpp", "cs", "kt", "kts", "scala", "rs", "php", "rb", "sh", "bash",
    "yml", "yaml", "json", "html", "htm", "css", "scss", "jsp", "jspx", "ftl", "md",
];

fn count_files(root: &Path, excludes: &[String]) -> (usize, Vec<String>, bool) {
    let mut stack: Vec<PathBuf> = vec![root.to_path_buf()];
    let mut files: Vec<String> = Vec::new();
    let mut truncated = false;
    let mut count = 0usize;
    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        for entry in entries.flatten() {
            if count >= 5000 {
                truncated = true;
                break;
            }
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().to_string();
            let lower = name.to_lowercase();
            if lower.starts_with('.') && lower != "." {
                continue;
            }
            let rel = path
                .strip_prefix(root)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_else(|_| name.clone());
            let rel_lower = rel.to_lowercase();
            if excludes.iter().any(|pattern| rel_lower.contains(pattern)) {
                continue;
            }
            if path.is_dir() {
                if SKIP_DIRS.iter().any(|d| lower == *d) {
                    continue;
                }
                stack.push(path);
                continue;
            }
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_lowercase())
                .unwrap_or_default();
            if !ALLOWED_EXTS.iter().any(|e| ext == *e) {
                continue;
            }
            if path.metadata().map(|m| m.len() > 2 * 1024 * 1024).unwrap_or(false) {
                continue;
            }
            count += 1;
            if files.len() < 200 {
                files.push(rel);
            }
        }
        if count >= 5000 {
            truncated = true;
            break;
        }
    }
    (count, files, truncated)
}


#[derive(Deserialize)]
pub struct TagsQuery {
    pub dir: String,
}

/// GET /api/code-review/git/tags?dir=... —— 供“自某个 tag 之后”选择基线。
pub async fn git_tags(query: web::Query<TagsQuery>) -> HttpResponse {
    let dir = query.dir.trim().to_string();
    if dir.is_empty() {
        return HttpResponse::BadRequest().json(json!({ "error": "dir is required" }));
    }
    let result = web::block(move || -> Result<Vec<String>, String> {
        let output = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["tag", "--sort=-creatordate"])
            .output()
            .map_err(|e| format!("执行 git 失败: {e}"))?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
        }
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .take(200)
            .map(str::to_string)
            .collect())
    })
    .await;
    match result {
        Ok(Ok(tags)) => HttpResponse::Ok().json(json!({ "tags": tags })),
        Ok(Err(err)) => HttpResponse::BadRequest().json(json!({ "error": err })),
        Err(err) => HttpResponse::InternalServerError().json(json!({ "error": format!("{err}") })),
    }
}

#[derive(Deserialize)]
pub struct ScopeRequest {
    pub dir: String,
    pub kind: String,
    #[serde(default)]
    pub commits: Vec<String>,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub requirement: String,
    #[serde(default)]
    pub since_tag: String,
    #[serde(default)]
    pub from_ref: String,
    #[serde(default)]
    pub to_ref: String,
    #[serde(default)]
    pub pr_url: String,
    #[serde(default)]
    pub since: Option<String>,
    #[serde(default)]
    pub until: Option<String>,
    #[serde(default)]
    pub excludes: Option<String>,
    /// 最近 N 天（recent 模式）
    #[serde(default)]
    pub recent_days: Option<u32>,
    /// 目录 + 时间模式下的子目录前缀
    #[serde(default)]
    pub path_prefix: String,
    /// 指定文件 / 通配符（files 模式）
    #[serde(default)]
    pub patterns: Vec<String>,
    /// 只审查这些扩展名，逗号分隔；空表示按语言白名单
    #[serde(default)]
    pub extensions: String,
    /// 变更类型过滤：A 新增 / M 修改 / D 删除 / R 重命名；空表示全部
    #[serde(default)]
    pub change_filter: String,
    /// 预设：dependency / database / config_deploy / security / risky
    #[serde(default)]
    pub preset: String,
    /// 时间范围/最近 N 天是否包含未提交的工作区改动
    #[serde(default)]
    pub include_working: bool,
}

fn parse_csv(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(|item| item.trim().to_lowercase())
        .filter(|item| !item.is_empty())
        .collect()
}

fn parse_excludes(value: Option<&str>) -> Vec<String> {
    parse_csv(value.unwrap_or(""))
}

fn extension_ok(rel: &str, extensions: &[String], preset: &str) -> bool {
    let ext = Path::new(rel)
        .extension()
        .and_then(|value| value.to_str())
        .map(|value| value.to_lowercase())
        .unwrap_or_default();
    if !extensions.is_empty() {
        return extensions.iter().any(|allowed| *allowed == ext);
    }
    // 预设可能包含 pom.xml/requirements.txt/Cargo.lock 等非代码文件，不再套语言白名单。
    if !preset.is_empty() {
        return true;
    }
    ALLOWED_EXTS.iter().any(|allowed| *allowed == ext)
}

fn preset_ok(rel: &str, preset: &str) -> bool {
    let lower = rel.to_lowercase();
    let name = Path::new(rel)
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_lowercase();
    let ext = Path::new(rel)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_lowercase();
    let dependency = matches!(
        name.as_str(),
        "pom.xml"
            | "build.gradle"
            | "build.gradle.kts"
            | "settings.gradle"
            | "package.json"
            | "package-lock.json"
            | "pnpm-lock.yaml"
            | "yarn.lock"
            | "requirements.txt"
            | "poetry.lock"
            | "pyproject.toml"
            | "go.mod"
            | "go.sum"
            | "cargo.toml"
            | "cargo.lock"
    );
    let database = ext == "sql"
        || lower.contains("migration")
        || lower.contains("/db/")
        || lower.contains("schema");
    let config_deploy = matches!(
        ext.as_str(),
        "properties" | "xml" | "yml" | "yaml" | "conf" | "ini" | "sh" | "bat" | "cmd"
    ) || lower.contains("/bin/")
        || lower.contains("deploy")
        || lower.contains("dockerfile");
    let security = lower.contains("auth")
        || lower.contains("login")
        || lower.contains("security")
        || lower.contains("permission")
        || lower.contains("token")
        || lower.contains("session")
        || lower.contains("upload")
        || lower.contains("password")
        || lower.contains("sql");
    match preset {
        "" => true,
        "dependency" => dependency,
        "database" => database,
        "config_deploy" => config_deploy,
        "security" => security,
        "risky" => dependency || database || config_deploy || security,
        _ => true,
    }
}

fn change_ok(status: &str, change_filter: &str) -> bool {
    if change_filter.is_empty() {
        return true;
    }
    let wanted = change_filter.to_uppercase();
    status
        .chars()
        .next()
        .map(|ch| ch.to_ascii_uppercase().to_string() == wanted)
        .unwrap_or(false)
}

fn add_scope_entries(
    text: &str,
    excludes: &[String],
    extensions: &[String],
    preset: &str,
    change_filter: &str,
    path_prefix: &str,
    files: &mut Vec<String>,
    seen: &mut HashSet<String>,
    truncated: &mut bool,
) {
    let prefix = path_prefix.trim().replace('\\', "/").to_lowercase();
    for line in text.lines() {
        let raw = line.trim();
        if raw.is_empty()
            || raw.starts_with("diff --git")
            || raw.starts_with("@@")
            || raw.starts_with("--- a/")
            || raw.starts_with("Index:")
            || raw.starts_with("Binary files")
        {
            continue;
        }
        let parts: Vec<&str> = raw.split('\t').collect();
        let (status, rel) = if parts.len() >= 2
            && parts[0]
                .chars()
                .next()
                .map(|ch| ch.is_ascii_uppercase())
                .unwrap_or(false)
        {
            (parts[0], *parts.last().unwrap_or(&""))
        } else if let Some(rest) = raw.strip_prefix("+++ b/") {
            ("", rest)
        } else {
            ("", raw)
        };
        let rel = rel.trim().trim_start_matches("+++ b/").trim_start_matches("--- a/");
        if rel.is_empty() {
            continue;
        }
        let lower = rel.to_lowercase();
        if !prefix.is_empty() && !lower.starts_with(&prefix) {
            continue;
        }
        if excludes.iter().any(|pattern| lower.contains(pattern)) {
            continue;
        }
        if !extension_ok(rel, extensions, preset) || !preset_ok(rel, preset) {
            continue;
        }
        if !change_ok(status, change_filter) {
            continue;
        }
        if seen.insert(rel.to_string()) {
            files.push(rel.to_string());
            if files.len() >= 5000 {
                *truncated = true;
                return;
            }
        }
    }
}

fn git_text(dir: &str, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|error| format!("执行 git 失败: {error}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&output.stdout).to_string())
}

fn commit_json(dir: &str, hash: &str) -> Option<Value> {
    let text = git_text(
        dir,
        &[
            "show",
            "-s",
            "--date=iso-strict",
            "--pretty=format:%H%x1f%h%x1f%an%x1f%ad%x1f%s",
            hash,
        ],
    )
    .ok()?;
    let parts: Vec<&str> = text.trim().split('\u{1f}').collect();
    if parts.len() < 5 {
        return None;
    }
    Some(json!({
        "hash": parts[0],
        "short": parts[1],
        "author": parts[2],
        "date": parts[3],
        "subject": parts[4],
    }))
}

fn glob_match(pattern: &str, text: &str) -> bool {
    fn go(pattern: &[char], text: &[char]) -> bool {
        if pattern.is_empty() {
            return text.is_empty();
        }
        if pattern[0] == '*' {
            if pattern.get(1) == Some(&'*') {
                return go(&pattern[2..], text)
                    || (!text.is_empty() && go(pattern, &text[1..]));
            }
            return go(&pattern[1..], text)
                || (!text.is_empty() && text[0] != '/' && go(pattern, &text[1..]));
        }
        if text.is_empty() {
            return false;
        }
        if pattern[0] == '?' {
            return go(&pattern[1..], &text[1..]);
        }
        pattern[0] == text[0] && go(&pattern[1..], &text[1..])
    }
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    go(&pattern, &text)
}

fn path_matches(rel: &str, patterns: &[String]) -> bool {
    if patterns.is_empty() {
        return true;
    }
    patterns.iter().any(|pattern| {
        glob_match(pattern, rel)
            || rel.starts_with(pattern.trim_end_matches('/'))
            || rel.contains(pattern)
    })
}

fn collect_files_scope(
    dir: &str,
    patterns: &[String],
    excludes: &[String],
    extensions: &[String],
    preset: &str,
    change_filter: &str,
    files: &mut Vec<String>,
    seen: &mut HashSet<String>,
    truncated: &mut bool,
) -> Result<(), String> {
    if patterns.is_empty() {
        return Err("请填写文件路径或通配符，例如 src/**/*.java、**/*.sql".to_string());
    }
    let text = git_text(dir, &["ls-files", "--cached", "--others", "--exclude-standard"])?;
    for rel in text.lines().map(str::trim).filter(|value| !value.is_empty()) {
        if !path_matches(rel, patterns) {
            continue;
        }
        add_scope_entries(
            rel,
            excludes,
            extensions,
            preset,
            change_filter,
            "",
            files,
            seen,
            truncated,
        );
    }
    Ok(())
}

fn resolve_scope(body: ScopeRequest) -> Result<Value, String> {
    let dir = body.dir.trim().to_string();
    if dir.is_empty() || !Path::new(&dir).is_dir() {
        return Err("目录不存在或不可读".to_string());
    }
    let excludes = parse_excludes(body.excludes.as_deref());
    let extensions = parse_csv(&body.extensions);
    let preset = body.preset.trim().to_lowercase();
    let change_filter = body.change_filter.trim().to_uppercase();
    let mut files: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut commits: Vec<Value> = Vec::new();
    let mut base_ref = body.from_ref.trim().to_string();
    let mut head_ref = body.to_ref.trim().to_string();
    let mut description = String::new();
    let mut patch_path: Option<String> = None;
    let mut warnings: Vec<String> = Vec::new();
    let mut truncated = false;

    let add = |text: &str,
               files: &mut Vec<String>,
               seen: &mut HashSet<String>,
               truncated: &mut bool| {
        add_scope_entries(
            text,
            &excludes,
            &extensions,
            &preset,
            &change_filter,
            &body.path_prefix,
            files,
            seen,
            truncated,
        );
    };

    match body.kind.as_str() {
        "workspace" | "staged" | "unstaged" | "untracked" => {
            let mut sections = 0;
            if body.kind == "workspace" || body.kind == "unstaged" {
                if let Ok(text) = git_text(&dir, &["diff", "--name-status"]) {
                    add(&text, &mut files, &mut seen, &mut truncated);
                    sections += 1;
                }
            }
            if body.kind == "workspace" || body.kind == "staged" {
                if let Ok(text) = git_text(&dir, &["diff", "--cached", "--name-status"]) {
                    add(&text, &mut files, &mut seen, &mut truncated);
                    sections += 1;
                }
            }
            if body.kind == "workspace" || body.kind == "untracked" {
                if let Ok(text) = git_text(&dir, &["ls-files", "--others", "--exclude-standard"]) {
                    for rel in text.lines().map(str::trim).filter(|value| !value.is_empty()) {
                        add(
                            &format!("A\t{rel}"),
                            &mut files,
                            &mut seen,
                            &mut truncated,
                        );
                    }
                    sections += 1;
                }
            }
            if sections == 0 {
                warnings.push("没有读取到对应的改动".to_string());
            }
            description = match body.kind.as_str() {
                "staged" => "已暂存改动".to_string(),
                "unstaged" => "未暂存改动".to_string(),
                "untracked" => "未跟踪文件".to_string(),
                _ => "工作区改动（未暂存 + 已暂存 + 未跟踪）".to_string(),
            };
        }
        "time_range" | "recent" | "directory_time" => {
            let mut since = body.since.clone().unwrap_or_default();
            if body.kind == "recent" || since.trim().is_empty() {
                if let Some(days) = body.recent_days {
                    let days = days.clamp(1, 365);
                    since = (chrono::Utc::now() - chrono::Duration::days(days as i64)).to_rfc3339();
                }
            }
            let until = body.until.clone().unwrap_or_default();
            let mut args: Vec<String> = vec![
                "log".to_string(),
                "--name-status".to_string(),
                "--pretty=format:".to_string(),
                "--max-count=1000".to_string(),
            ];
            if !since.trim().is_empty() {
                args.push(format!("--since={}", since.trim()));
            }
            if !until.trim().is_empty() {
                args.push(format!("--until={}", until.trim()));
            }
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            let text = git_text(&dir, &refs)?;
            add(&text, &mut files, &mut seen, &mut truncated);
            if body.include_working {
                if let Ok(text) = git_text(&dir, &["diff", "--name-status"]) {
                    add(&text, &mut files, &mut seen, &mut truncated);
                }
                if let Ok(text) = git_text(&dir, &["diff", "--cached", "--name-status"]) {
                    add(&text, &mut files, &mut seen, &mut truncated);
                }
            }
            description = if body.kind == "recent" {
                format!("最近 {} 天改动", body.recent_days.unwrap_or(7))
            } else if body.kind == "directory_time" {
                format!(
                    "目录 {} + 时间范围 {} ~ {}",
                    body.path_prefix.trim(),
                    if since.is_empty() { "最早" } else { &since },
                    if until.is_empty() { "现在" } else { &until }
                )
            } else {
                format!(
                    "时间范围 {} ~ {}",
                    if since.is_empty() { "最早" } else { &since },
                    if until.is_empty() { "现在" } else { &until }
                )
            };
        }
        "branch" => {
            if base_ref.is_empty() {
                return Err("请填写基线分支，例如 main / develop".to_string());
            }
            let merge_base = git_text(&dir, &["merge-base", &base_ref, "HEAD"])?
                .trim()
                .to_string();
            base_ref = merge_base.clone();
            head_ref = "HEAD".to_string();
            let range = format!("{merge_base}..HEAD");
            let text = git_text(&dir, &["diff", "--name-status", &range])?;
            add(&text, &mut files, &mut seen, &mut truncated);
            description = format!("分支对比：{}...HEAD", body.from_ref.trim());
        }
        "files" => {
            collect_files_scope(
                &dir,
                &body.patterns,
                &excludes,
                &extensions,
                &preset,
                &change_filter,
                &mut files,
                &mut seen,
                &mut truncated,
            )?;
            description = format!("指定文件/通配符（{} 条规则）", body.patterns.len());
        }
        "commits" => {
            let hashes: Vec<String> = body
                .commits
                .iter()
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
                .take(100)
                .collect();
            if hashes.is_empty() {
                return Err("请至少选择一个提交".to_string());
            }
            for hash in &hashes {
                if let Some(info) = commit_json(&dir, hash) {
                    commits.push(info);
                }
                let text = git_text(
                    &dir,
                    &["show", "--name-status", "--pretty=format:", hash],
                )
                .unwrap_or_default();
                add(&text, &mut files, &mut seen, &mut truncated);
            }
            description = format!("多提交审查（{} 个提交）", hashes.len());
        }
        "author" | "requirement" => {
            let mut args: Vec<String> = vec![
                "log".to_string(),
                "--format=%H".to_string(),
                "--max-count=200".to_string(),
            ];
            if !body.author.trim().is_empty() {
                args.push(format!("--author={}", body.author.trim()));
            }
            if !body.requirement.trim().is_empty() {
                args.push(format!("--grep={}", body.requirement.trim()));
            }
            if let Some(since) = body.since.as_deref().filter(|v| !v.trim().is_empty()) {
                args.push(format!("--since={}", since.trim()));
            }
            if let Some(until) = body.until.as_deref().filter(|v| !v.trim().is_empty()) {
                args.push(format!("--until={}", until.trim()));
            }
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            let hashes = git_text(&dir, &refs)?;
            let hashes: Vec<&str> = hashes
                .lines()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .collect();
            if hashes.is_empty() {
                warnings.push("按条件没有匹配到提交".to_string());
            }
            for hash in hashes.iter().take(100) {
                if let Some(info) = commit_json(&dir, hash) {
                    commits.push(info);
                }
                let text = git_text(
                    &dir,
                    &["show", "--name-status", "--pretty=format:", hash],
                )
                .unwrap_or_default();
                add(&text, &mut files, &mut seen, &mut truncated);
            }
            description = if body.kind == "author" {
                format!("按作者审查：{}（{} 个提交）", body.author, hashes.len())
            } else {
                format!("按需求号审查：{}（{} 个提交）", body.requirement, hashes.len())
            };
        }
        "since_tag" => {
            if body.since_tag.trim().is_empty() {
                return Err("请选择起始 tag".to_string());
            }
            base_ref = body.since_tag.trim().to_string();
            head_ref = if head_ref.is_empty() { "HEAD".to_string() } else { head_ref };
            let range = format!("{}..{}", base_ref, head_ref);
            let text = git_text(&dir, &["diff", "--name-status", &range])?;
            add(&text, &mut files, &mut seen, &mut truncated);
            description = format!("自 tag {} 之后到 {}", base_ref, head_ref);
        }
        "range" | "compare" => {
            if base_ref.is_empty() {
                return Err("请选择起始引用".to_string());
            }
            if head_ref.is_empty() {
                head_ref = "HEAD".to_string();
            }
            let range = format!("{}..{}", base_ref, head_ref);
            let text = git_text(&dir, &["diff", "--name-status", &range])?;
            add(&text, &mut files, &mut seen, &mut truncated);
            description = if body.kind == "compare" {
                format!("对比两次审查：{}..{}", base_ref, head_ref)
            } else {
                format!("提交范围：{}..{}", base_ref, head_ref)
            };
        }
        "pr" => {
            let url = body.pr_url.trim();
            if url.is_empty() {
                return Err("请填写 PR/MR 链接".to_string());
            }
            let mut last_error = String::new();
            let mut patch = None;
            for (program, args) in [
                ("gh", vec!["pr", "diff", url]),
                ("glab", vec!["mr", "diff", url]),
            ] {
                match Command::new(program).args(&args).output() {
                    Ok(output) if output.status.success() => {
                        patch = Some(String::from_utf8_lossy(&output.stdout).to_string());
                        break;
                    }
                    Ok(output) => {
                        last_error = String::from_utf8_lossy(&output.stderr).trim().to_string();
                    }
                    Err(error) => {
                        last_error = format!("{program}: {error}");
                    }
                }
            }
            let Some(patch) = patch else {
                return Err(format!(
                    "无法读取 PR/MR diff：{last_error}。请安装并登录 gh 或 glab，或改用提交范围。"
                ));
            };
            add(&patch, &mut files, &mut seen, &mut truncated);
            let dir_path = crate::cc_web_dir().join("temp").join("code_review");
            std::fs::create_dir_all(&dir_path).map_err(|e| e.to_string())?;
            let path = dir_path.join(format!("{}.patch", uuid::Uuid::new_v4()));
            std::fs::write(&path, patch).map_err(|e| e.to_string())?;
            patch_path = Some(path.to_string_lossy().into_owned());
            description = format!("PR/MR：{url}");
        }
        other => return Err(format!("不支持的审查范围：{other}")),
    }

    if truncated {
        warnings.push("文件数超过 5000，已截断；请缩小范围或增加排除规则".to_string());
    }
    files.sort();
    let file_count = files.len();
    let commit_count = commits.len();
    let estimated_batches = if file_count == 0 { 0 } else { (file_count + 39) / 40 };
    Ok(json!({
        "files": files,
        "commits": commits,
        "base_ref": base_ref,
        "head_ref": head_ref,
        "description": description,
        "patch_path": patch_path,
        "warnings": warnings,
        "counts": {
            "files": file_count,
            "commits": commit_count,
            "estimated_batches": estimated_batches,
        }
    }))
}

/// POST /api/code-review/scope —— 解析多提交/作者/需求号/tag/两次审查/PR 的文件范围。
pub async fn scope(body: web::Json<ScopeRequest>) -> HttpResponse {
    let request = body.into_inner();
    let result = web::block(move || resolve_scope(request)).await;
    match result {
        Ok(Ok(data)) => HttpResponse::Ok().json(json!({ "success": true, "data": data })),
        Ok(Err(error)) => HttpResponse::BadRequest().json(json!({ "success": false, "error": error })),
        Err(error) => HttpResponse::InternalServerError().json(json!({
            "success": false,
            "error": format!("{error}")
        })),
    }
}
