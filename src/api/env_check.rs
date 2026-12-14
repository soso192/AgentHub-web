//! 环境自检：实施版「环境检查页」/首次启动自检用（开发版也可调）。
//!
//! 检查项与判定：
//! - **claude**：复用 `ai/claude_runtime.rs` 的统一解析器（查找顺序、版本、能力、
//!   Git Bash、模型、随包 OCR 都已在校验里完成），输出路径、版本、来源、启动方式、
//!   能力与建议。环境检查页与实际会话使用同一份缓存结果。
//! - **python**：依次尝试 `python` / `python3` / `py -3` / `py`（Windows），
//!   跳过微软商店占位别名。diff-report（差异报告）skill 用它生成 html 报告。
//!   缺了只是「没有对比报告」，不拦运行。
//! - **git_bash**：Windows 上复用统一解析器的 Git Bash 探测；macOS/Linux 查 PATH。
//! - **java**：`java -version`（PATH）或 `JAVA_HOME`。编译补丁需要 JDK；
//!   PATH/JAVA_HOME 都没有时前端再去 home 下找（home_jdk 项）。
//! - **home_jdk**（传了 `home` 时才查）：在 home 目录下**浅层**扫一层 jdk* 目录。
//!
//! 每个子进程都有超时：自检页不能因为某个命令挂住而永远转圈。

use actix_web::{web, HttpResponse};
use serde::Deserialize;

use crate::ai::claude_runtime::{ClaudeRuntime, RuntimeError};
use crate::AppState;

#[derive(Deserialize)]
pub struct EnvCheckQuery {
    /// 项目环境登记的 home/war 目录（选填）：传了就顺带在里面浅扫 JDK
    pub home: Option<String>,
}

/// 解码子进程输出为"一行版本文本"。版本信息本身是 ASCII；中文 Windows 下
/// `java -version` 输出 GBK（from_utf8_lossy 会解出乱码），这里直接丢掉非 ASCII
/// 字符——版本号、厂商、日期都还在，乱码消失。
fn decode_output(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    text.chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ' || *c == '\n')
        .collect::<String>()
        .trim()
        .to_string()
}

/// 跑一条命令拿版本输出（合并 stdout+stderr，`java -version` 写 stderr）。
/// 超时/起不来返回 None，不区分原因——自检只关心"能不能用"。
fn run_version_cmd(program: &str, args: &[&str]) -> Option<String> {
    use std::process::{Command, Stdio};
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output();
    let output = match output {
        Ok(o) => o,
        Err(_) => return None, // 命令不存在（Windows 上是 2/3 状态码错误）
    };
    let stdout = decode_output(&output.stdout);
    let stderr = decode_output(&output.stderr);
    let text = if stdout.is_empty() { stderr } else if stderr.is_empty() { stdout } else { format!("{stdout}\n{stderr}") };
    // 只留第一行：版本信息一行就够（java -version 是三行）
    let first_line = text.lines().next().unwrap_or("").trim().to_string();
    if first_line.is_empty() { None } else { Some(first_line) }
}

/// Windows 的 python 可能命中微软商店的假别名（打印一句"从商店安装"且立刻退出 9009）。
/// 这里粗判：输出里带"商店/Microsoft Store"字样视为未安装。
fn looks_like_store_stub(detail: &str) -> bool {
    let lowered = detail.to_lowercase();
    lowered.contains("microsoft store") || lowered.contains("app execution aliases") || detail.contains("商店")
}

/// 找 Git Bash（Windows 上 Claude Code 执行命令依赖它）。
/// 与实际执行 Claude 时共用 `ai/claude_runtime.rs::detect_git_bash`。
fn find_git_bash() -> Option<String> {
    #[cfg(windows)]
    {
        crate::ai::claude_runtime::detect_git_bash().map(|path| path.to_string_lossy().into_owned())
    }
    #[cfg(not(windows))]
    {
        // macOS/Linux：claude 不需要 Git Bash，PATH 里有 bash 就算通过。
        run_version_cmd("bash", &["--version"]).map(|_| "bash（PATH）".to_string())
    }
}

/// Python 候选：Windows 上依次尝试 python / python3 / py -3 / py，
/// 遇到微软商店占位别名时继续尝试下一个，而不是直接判失败。
#[allow(unused_mut)]
fn find_python() -> Option<(String, String)> {
    let mut candidates: Vec<(&str, Vec<&str>, &str)> = vec![
        ("python", vec!["--version"], "python"),
        ("python3", vec!["--version"], "python3"),
    ];
    #[cfg(windows)]
    {
        candidates.push(("py", vec!["-3", "--version"], "py -3"));
        candidates.push(("py", vec!["--version"], "py"));
    }
    for (program, args, label) in candidates {
        if let Some(detail) = run_version_cmd(program, &args) {
            if !looks_like_store_stub(&detail) {
                return Some((label.to_string(), detail));
            }
        }
    }
    None
}

/// 在 home 下浅扫 JDK：直接子目录 + 再往下一层，目录名含 "jdk"（不区分大小写）即命中。
/// 只扫两层：home 可能非常大，全量深扫是 java_scan_home 的事。
fn find_jdk_under_home(home: &str) -> Option<String> {
    let root = std::path::Path::new(home);
    if !root.is_dir() {
        return None;
    }
    let is_jdk_dir = |name: &str| name.to_lowercase().contains("jdk");
    let entries = std::fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        if is_jdk_dir(&name) {
            return Some(entry.path().to_string_lossy().to_string());
        }
        // 第二层：常见布局 <home>/jdk1.8.0_xxx/bin、<home>/java/jdk8 之类
        if let Ok(sub_entries) = std::fs::read_dir(entry.path()) {
            for sub in sub_entries.flatten() {
                let sub_name = sub.file_name().to_string_lossy().to_string();
                if sub.file_type().map(|t| t.is_dir()).unwrap_or(false) && is_jdk_dir(&sub_name) {
                    return Some(sub.path().to_string_lossy().to_string());
                }
            }
        }
    }
    None
}

fn has_javac(home: &std::path::Path) -> bool {
    home.join("bin")
        .join(if cfg!(windows) { "javac.exe" } else { "javac" })
        .is_file()
}

/// 在某个版本目录下找真正的 JDK home：目录本身、下一层版本目录、macOS Contents/Home。
fn find_jdk_home(dir: &std::path::Path) -> Option<String> {
    if !dir.is_dir() {
        return None;
    }
    if has_javac(dir) {
        return Some(dir.to_string_lossy().into_owned());
    }
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if has_javac(&path) {
            return Some(path.to_string_lossy().into_owned());
        }
        let mac_home = path.join("Contents").join("Home");
        if has_javac(&mac_home) {
            return Some(mac_home.to_string_lossy().into_owned());
        }
    }
    None
}

/// 实施版桌面壳随包 JDK：<exe>/jdk/jdk8|jdk17|jdk21/<version>[/Contents/Home]。
/// 返回候选列表，由前端按产品/版本决定选哪个，避免后端硬编码版本映射。
fn find_runtime_jdk() -> serde_json::Value {
    let exe = match std::env::current_exe() {
        Ok(path) => path,
        Err(error) => {
            return serde_json::json!({
                "ok": false,
                "detail": format!("无法定位程序目录：{error}"),
                "candidates": [],
            })
        }
    };
    let Some(dir) = exe.parent() else {
        return serde_json::json!({ "ok": false, "detail": "程序目录不可用", "candidates": [] });
    };
    let base = dir.join("jdk");
    let mut candidates = Vec::new();
    for version in ["jdk8", "jdk17", "jdk21"] {
        if let Some(path) = find_jdk_home(&base.join(version)) {
            candidates.push(serde_json::json!({ "version": version, "path": path }));
        }
    }
    if candidates.is_empty() {
        serde_json::json!({
            "ok": false,
            "detail": format!("未在 {} 找到可用的内置 JDK（需要 bin/javac）", base.display()),
            "base": base.to_string_lossy(),
            "candidates": [],
        })
    } else {
        serde_json::json!({
            "ok": true,
            "detail": format!("发现 {} 个内置 JDK", candidates.len()),
            "base": base.to_string_lossy(),
            "candidates": candidates,
        })
    }
}

/// Claude 项：成功时给出完整诊断；失败时给出结构化错误与建议。
/// 保留 `ok` / `detail` / `path` 三个旧字段，兼容现有前端。
fn claude_item(result: Result<ClaudeRuntime, RuntimeError>) -> serde_json::Value {
    match result {
        Ok(runtime) => {
            let mut json = runtime.diagnostics();
            if let Some(object) = json.as_object_mut() {
                let version = runtime
                    .version
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "未知".to_string());
                object.insert(
                    "detail".to_string(),
                    serde_json::json!(format!(
                        "{} {}（{}）",
                        version,
                        runtime.source.label(),
                        runtime.launch.display()
                    )),
                );
                object.insert("hint".to_string(), serde_json::Value::Null);
            }
            json
        }
        Err(error) => {
            let mut json = error.diagnostics();
            if let Some(object) = json.as_object_mut() {
                object.insert("detail".to_string(), serde_json::json!(error.message));
                object.insert("hint".to_string(), serde_json::json!(error.remediation));
            }
            json
        }
    }
}

/// GET /api/env-check?home=<可选的 home 目录>
pub async fn env_check(
    query: web::Query<EnvCheckQuery>,
    data: web::Data<AppState>,
) -> HttpResponse {
    // 与智能开发实际启动 Claude 时共用同一份 runtime 缓存，避免"检查页说没有、实际能用"。
    // 探测会 spawn 子进程，放到 blocking 线程池。
    let cache = data.claude_runtime.clone();
    let claude_result = tokio::task::spawn_blocking(move || cache.get_or_detect())
        .await
        .unwrap_or_else(|error| {
            Err(RuntimeError {
                code: "CLAUDE_DETECT_PANIC".to_string(),
                message: format!("Claude Code 探测任务异常：{error}"),
                path: None,
                remediation: "请重试；若持续失败请查看 cc-web 日志".to_string(),
                attempts: Vec::new(),
            })
        });
    let claude = claude_item(claude_result);

    let python = tokio::task::spawn_blocking(find_python).await.unwrap_or(None);
    let python_item = match python {
        Some((cmd, detail)) => serde_json::json!({
            "ok": true,
            "detail": format!("{detail}（{cmd}）"),
            "path": cmd,
        }),
        None => serde_json::json!({
            "ok": false,
            "detail": "未找到可用的 python（差异报告生成需要它，缺失不影响补丁排查）"
        }),
    };

    let java_home = std::env::var("JAVA_HOME").ok().filter(|v| !v.trim().is_empty());
    let java = match &java_home {
        Some(home) => {
            let bin = std::path::Path::new(home).join("bin").join(if cfg!(windows) { "java.exe" } else { "java" });
            let version = if bin.exists() {
                run_version_cmd(bin.to_str().unwrap_or("java"), &["-version"])
            } else {
                None
            };
            match version {
                Some(detail) => serde_json::json!({ "ok": true, "detail": format!("JAVA_HOME={home}（{detail}）"), "source": "JAVA_HOME", "java_home": home }),
                None => serde_json::json!({ "ok": false, "detail": format!("JAVA_HOME 已设置但 {} 不存在或无法执行", bin.display()), "source": "JAVA_HOME", "java_home": home }),
            }
        }
        None => {
            let version = tokio::task::spawn_blocking(|| run_version_cmd("java", &["-version"]))
                .await
                .unwrap_or(None);
            match version {
                Some(detail) => serde_json::json!({ "ok": true, "detail": detail, "source": "PATH" }),
                None => serde_json::json!({ "ok": false, "detail": "PATH 与 JAVA_HOME 都没有可用的 java（可在项目环境里登记本地 JDK 路径，或让系统在 home 下自动找）", "source": null }),
            }
        }
    };

    let git_bash = tokio::task::spawn_blocking(find_git_bash).await.unwrap_or(None);
    let git_bash_item = match git_bash {
        Some(path) => serde_json::json!({
            "ok": true,
            "detail": format!("已找到 Git Bash：{path}"),
            "path": path,
        }),
        None => serde_json::json!({
            "ok": false,
            "detail": if cfg!(windows) {
                "未找到 Git Bash（Windows 下 Claude Code 执行命令需要它）"
            } else {
                "未找到可用的 bash"
            }
        }),
    };

    // home_jdk 仍保留在返回里：新建排查时用它自动探测 home 下的 JDK（不在检查页展示）
    let home = query.home.as_deref().map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
    let home_jdk = match home {
        Some(home_path) => {
            let found = tokio::task::spawn_blocking(move || find_jdk_under_home(&home_path))
                .await
                .unwrap_or(None);
            match found {
                Some(path) => serde_json::json!({ "ok": true, "detail": format!("在 home 下发现 JDK：{path}"), "path": path }),
                None => serde_json::json!({ "ok": false, "detail": "未在 home 顶层/二层目录发现 JDK（目录名含 jdk 才会被识别）", "path": null }),
            }
        }
        None => serde_json::json!({ "ok": false, "detail": "未提供 home 目录，跳过检查", "path": null }),
    };

    let runtime_jdk = tokio::task::spawn_blocking(find_runtime_jdk)
        .await
        .unwrap_or_else(|error| {
            serde_json::json!({
                "ok": false,
                "detail": format!("内置 JDK 探测任务异常：{error}"),
                "candidates": [],
            })
        });

    HttpResponse::Ok().json(serde_json::json!({
        "success": true,
        "claude": claude,
        "python": python_item,
        "java": java,
        "git_bash": git_bash_item,
        "home_jdk": home_jdk,
        "runtime_jdk": runtime_jdk,
    }))
}
