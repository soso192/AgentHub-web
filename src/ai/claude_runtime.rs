//! Claude Code 运行时统一解析器。
//!
//! 目标：无论 cc-web 从终端、桌面、安装包还是 Windows 快捷方式启动，都用同一套逻辑
//! 找到 Claude Code，并让环境检查页与实际会话使用同一份探测结果。
//!
//! 解析顺序：
//! 1. 显式配置 `CCWEB_CLAUDE_CMD` / `CLAUDE_CMD`
//! 2. 随包 `<exe 目录>/tools/claude/`
//! 3. 原生安装 `~/.local/bin/claude`、`~/.claude/local/claude`、Windows 原生安装目录
//! 4. 包管理器 npm / nvm / fnm / Volta / pnpm / Homebrew
//! 5. PATH（Windows `where claude`，Unix `which claude`）
//! 6. 登录 shell（仅 Unix，`zsh -lc 'command -v claude'`，2s 超时）
//!
//! 每个候选都要通过：存在性 → `--version`（超时）→ SemVer 解析 → 最低版本 →
//! 首次 `--help` 能力探测。失败不改变系统设置，只返回结构化错误。

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// 最低支持的 Claude Code 版本（方案首版暂定 2.0.0）。
pub const MIN_CLAUDE_VERSION: Version = Version {
    major: 2,
    minor: 0,
    patch: 0,
};

const VERSION_TIMEOUT: Duration = Duration::from_secs(5);
const HELP_TIMEOUT: Duration = Duration::from_secs(5);
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(3);
#[cfg(unix)]
const LOGIN_SHELL_TIMEOUT: Duration = Duration::from_secs(2);
// 随包 OCR 只服务代码审查；实施版不编译相关探测。
#[cfg(not(feature = "implCon"))]
const OCR_TIMEOUT: Duration = Duration::from_secs(3);

/// 成功探测结果的缓存时间。
pub const SUCCESS_TTL: Duration = Duration::from_secs(600);
/// 失败结果的缓存时间：比成功短，安装/升级后能较快自愈。
pub const ERROR_TTL: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
}

impl Version {
    /// 从任意文本中提取第一个 SemVer（如 `2.1.330 (Claude Code)`）。
    pub fn parse(text: &str) -> Option<Self> {
        let bytes = text.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if !bytes[i].is_ascii_digit() {
                i += 1;
                continue;
            }
            let start = i;
            let mut dots = 0u32;
            let mut j = i;
            while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == b'.') {
                if bytes[j] == b'.' {
                    dots += 1;
                }
                j += 1;
            }
            if dots >= 2 {
                let raw = text[start..j].trim_end_matches('.');
                let mut parts = raw.split('.');
                let major = parts.next().and_then(|v| v.parse::<u64>().ok());
                let minor = parts.next().and_then(|v| v.parse::<u64>().ok());
                let patch = parts.next().and_then(|v| v.parse::<u64>().ok());
                if let (Some(major), Some(minor), Some(patch)) = (major, minor, patch) {
                    return Some(Self { major, minor, patch });
                }
            }
            i = j.max(i + 1);
        }
        None
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeSource {
    Env,
    Bundled,
    NativeInstaller,
    NpmGlobal,
    NodeModules,
    VersionManager,
    PathLookup,
    LoginShell,
}

impl RuntimeSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Env => "env",
            Self::Bundled => "bundled",
            Self::NativeInstaller => "native_installer",
            Self::NpmGlobal => "npm_global",
            Self::NodeModules => "node_modules",
            Self::VersionManager => "version_manager",
            Self::PathLookup => "path_lookup",
            Self::LoginShell => "login_shell",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Env => "环境变量",
            Self::Bundled => "随包",
            Self::NativeInstaller => "原生安装",
            Self::NpmGlobal => "npm 全局",
            Self::NodeModules => "node_modules",
            Self::VersionManager => "版本管理器",
            Self::PathLookup => "PATH",
            Self::LoginShell => "登录 shell",
        }
    }
}

#[derive(Debug, Clone)]
pub enum LaunchSpec {
    Executable(PathBuf),
    NodeScript { node: PathBuf, script: PathBuf },
    CmdShim(PathBuf),
}

impl LaunchSpec {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Executable(_) => "executable",
            Self::NodeScript { .. } => "node_script",
            Self::CmdShim(_) => "cmd_shim",
        }
    }

    pub fn kind_label(&self) -> &'static str {
        match self {
            Self::Executable(_) => "原生 exe",
            Self::NodeScript { .. } => "node script",
            Self::CmdShim(_) => "cmd shim",
        }
    }

    pub fn display(&self) -> String {
        match self {
            Self::Executable(path) => path.display().to_string(),
            Self::NodeScript { script, .. } => format!("node {}", script.display()),
            Self::CmdShim(path) => path.display().to_string(),
        }
    }

    /// 构造可执行命令。所有参数通过 `Command::arg` 传入；只有 Windows `.cmd` shim
    /// 需要拼一整行给 `cmd.exe /D /S /C ""<路径>" <参数>"`，此时逐项校验危险字符。
    pub fn command(&self, args: &[String]) -> Result<Command, String> {
        match self {
            Self::Executable(path) => {
                let mut cmd = Command::new(path);
                cmd.args(args);
                Ok(cmd)
            }
            Self::NodeScript { node, script } => {
                let mut cmd = Command::new(node);
                cmd.arg(script).args(args);
                Ok(cmd)
            }
            Self::CmdShim(path) => cmd_shim_command(path, args),
        }
    }
}

#[cfg(windows)]
fn cmd_shim_command(path: &Path, args: &[String]) -> Result<Command, String> {
    use std::os::windows::process::CommandExt;

    if !path.is_absolute() {
        return Err(format!("cmd shim 必须使用绝对路径：{}", path.display()));
    }
    let path_text = path.to_string_lossy();
    if path_text
        .chars()
        .any(|c| matches!(c, '&' | '|' | '<' | '>' | '^' | '%' | '"' | '\r' | '\n'))
    {
        return Err(format!(
            "cmd shim 路径包含危险字符（& | < > ^ % 引号或换行）：{}",
            path.display()
        ));
    }
    // cmd /S /C ""<路径>" <参数>"
    let mut line = String::from("\"\"");
    line.push_str(&path_text);
    line.push('"');
    for arg in args {
        line.push(' ');
        line.push_str(&quote_cmd_arg(arg)?);
    }
    line.push('"');

    let mut cmd = Command::new("cmd.exe");
    cmd.arg("/D").arg("/S").arg("/C");
    cmd.raw_arg(line);
    Ok(cmd)
}

#[cfg(not(windows))]
fn cmd_shim_command(path: &Path, args: &[String]) -> Result<Command, String> {
    let mut cmd = Command::new(path);
    cmd.args(args);
    Ok(cmd)
}

#[cfg(windows)]
fn quote_cmd_arg(arg: &str) -> Result<String, String> {
    if arg
        .chars()
        .any(|c| matches!(c, '&' | '|' | '<' | '>' | '^' | '%' | '"' | '\r' | '\n'))
    {
        return Err(format!("参数包含 cmd 危险字符，拒绝启动：{arg}"));
    }
    if arg.chars().any(|c| c.is_whitespace()) {
        Ok(format!("\"{arg}\""))
    } else {
        Ok(arg.to_string())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub print: bool,
    pub stream_json: bool,
    pub permission_mode: bool,
    pub resume: bool,
    /// 支持 `--input-format stream-json`，可复用常驻进程发送多轮消息。
    pub stream_json_input: bool,
}

#[derive(Debug, Clone)]
pub struct ClaudeRuntime {
    pub launch: LaunchSpec,
    pub path: PathBuf,
    pub version: Option<Version>,
    pub version_output: String,
    pub source: RuntimeSource,
    pub git_bash: Option<PathBuf>,
    pub model_hint: Option<String>,
    pub capabilities: Capabilities,
    pub detected_at: Instant,
    pub warnings: Vec<String>,
    /// 校验通过后需要前置到 PATH 的随包 OCR 目录。
    pub bundled_ocr: Option<PathBuf>,
}

impl ClaudeRuntime {
    /// 供 `/api/claude/runtime` 与环境检查页使用的诊断快照。
    pub fn diagnostics(&self) -> serde_json::Value {
        let caps = &self.capabilities;
        serde_json::json!({
            "ok": true,
            "status": if self.warnings.is_empty() { "ok" } else { "warning" },
            "path": self.path.display().to_string(),
            "display": self.launch.display(),
            "version": self.version.map(|v| v.to_string()),
            "version_raw": self.version_output.clone(),
            "source": self.source.as_str(),
            "source_label": self.source.label(),
            "launch": self.launch.kind(),
            "launch_label": self.launch.kind_label(),
            "git_bash": self.git_bash.as_ref().map(|p| p.display().to_string()),
            "model": self.model_hint.clone(),
            "model_display": self
                .model_hint
                .clone()
                .filter(|m| !m.trim().is_empty() && !m.eq_ignore_ascii_case("unknown"))
                .unwrap_or_else(|| "默认（CLI）".to_string()),
            "capabilities": {
                "print": caps.print,
                "stream_json": caps.stream_json,
                "permission_mode": caps.permission_mode,
                "resume": caps.resume,
                "stream_json_input": caps.stream_json_input,
            },
            "warnings": self.warnings.clone(),
            "bundled_ocr": self.bundled_ocr.as_ref().map(|p| p.display().to_string()),
            "detected_age_seconds": self.detected_at.elapsed().as_secs(),
        })
    }
}

#[derive(Debug, Clone)]
pub struct RuntimeError {
    pub code: String,
    pub message: String,
    pub path: Option<String>,
    pub remediation: String,
    pub attempts: Vec<String>,
}

impl RuntimeError {
    pub fn diagnostics(&self) -> serde_json::Value {
        serde_json::json!({
            "ok": false,
            "status": "error",
            "code": self.code,
            "message": self.message,
            "path": self.path,
            "remediation": self.remediation,
            "attempts": self.attempts,
        })
    }
}

struct Candidate {
    path: PathBuf,
    source: RuntimeSource,
}

struct CandidateFailure {
    code: &'static str,
    message: String,
    version: Option<Version>,
}

impl CandidateFailure {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            version: None,
        }
    }
}

struct CommandOutput {
    success: bool,
    timed_out: bool,
    stdout: String,
    stderr: String,
}

fn run_command_timeout(mut cmd: Command, timeout: Duration) -> Option<CommandOutput> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().ok()?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Some(CommandOutput {
                        success: false,
                        timed_out: true,
                        stdout: String::new(),
                        stderr: String::new(),
                    });
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let output = child.wait_with_output().ok()?;
    Some(CommandOutput {
        success: output.status.success(),
        timed_out: false,
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    })
}

fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or("").trim().to_string()
}

fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.to_path_buf()))
}

fn push_candidate(out: &mut Vec<Candidate>, path: PathBuf, source: RuntimeSource) {
    if out.iter().any(|c| paths_equal(&c.path, &path)) {
        return;
    }
    out.push(Candidate { path, source });
}

#[cfg(windows)]
fn paths_equal(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
}

#[cfg(not(windows))]
fn paths_equal(a: &Path, b: &Path) -> bool {
    a == b
}

/// 向目录追加 claude 的平台候选文件名。
/// Windows 默认 `.cmd` 优先，其次 `.exe`、`.bat`、裸名；可切回原生优先。
fn push_dir_variants(out: &mut Vec<Candidate>, dir: &Path, source: RuntimeSource) {
    #[cfg(windows)]
    let names = ["claude.exe", "claude.cmd", "claude.bat", "claude"];
    #[cfg(not(windows))]
    let names = ["claude"];

    for name in names {
        push_candidate(out, dir.join(name), source);
    }
}

fn is_path_with_separator(value: &str) -> bool {
    value.contains('\\') || value.contains('/')
}

fn which_in_path(name: &str) -> Option<PathBuf> {
    let path_var = std::env::var_os("PATH")?;
    #[cfg(windows)]
    let exts: &[&str] = &[".exe", ".cmd", ".bat", ""];
    #[cfg(not(windows))]
    let exts: &[&str] = &[""];

    for dir in std::env::split_paths(&path_var) {
        for ext in exts {
            let candidate = dir.join(format!("{name}{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// 把用户给的字符串变成真实文件路径：带分隔符必须是文件；裸命令名走 PATH 查找。
fn resolve_raw_path(raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = PathBuf::from(trimmed);
    if path.is_file() {
        #[cfg(windows)]
        {
            // npm/nvm 的 claude 壳脚本不能直接 spawn，同目录的 .cmd 才是入口。
            if path.extension().is_none() {
                let cmd = path.with_extension("cmd");
                if cmd.is_file() {
                    return Some(cmd);
                }
            }
        }
        return Some(path);
    }
    if is_path_with_separator(trimmed) {
        return None;
    }
    which_in_path(trimmed)
}

fn operating_system_lookup_all() -> Vec<PathBuf> {
    #[cfg(windows)]
    let cmd = {
        let mut c = Command::new("where");
        c.arg("claude");
        c
    };
    #[cfg(not(windows))]
    let cmd = {
        let mut c = Command::new("which");
        c.arg("claude");
        c
    };

    let Some(output) = run_command_timeout(cmd, LOOKUP_TIMEOUT) else {
        return Vec::new();
    };
    if !output.success {
        return Vec::new();
    }
    let mut paths: Vec<PathBuf> = output
        .stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .collect();
    // Windows 上 `where claude` 会同时返回无扩展名 shim（npm 的 shell 脚本）、
    // claude.cmd 和 Bun 的 claude.exe。默认优先 Node 的 .cmd；需要原生 exe 时
    // 设 CCWEB_CLAUDE_PREFER_NATIVE=1。
    #[cfg(windows)]
    paths.sort_by_key(|path| {
        let ext = path
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        match ext.as_str() {
            "exe" => 0,
            "cmd" => 1,
            "bat" => 2,
            _ => 3,
        }
    });
    paths
}

#[cfg(unix)]
fn login_shell_lookup() -> Option<PathBuf> {
    for shell in ["zsh", "bash"] {
        let mut cmd = Command::new(shell);
        cmd.arg("-lc").arg("command -v claude");
        let Some(output) = run_command_timeout(cmd, LOGIN_SHELL_TIMEOUT) else {
            continue;
        };
        if !output.success {
            continue;
        }
        for line in output.stdout.lines() {
            let path = PathBuf::from(line.trim());
            if path.is_absolute() && path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

#[cfg(not(unix))]
fn login_shell_lookup() -> Option<PathBuf> {
    None
}

fn gather_candidates() -> (Vec<Candidate>, Vec<String>) {
    let mut out: Vec<Candidate> = Vec::new();
    let mut warnings: Vec<String> = Vec::new();

    // 1. 显式配置：必须存在且可执行；无效值记录警告后继续。
    for key in ["CCWEB_CLAUDE_CMD", "CLAUDE_CMD"] {
        if let Ok(value) = std::env::var(key) {
            if value.trim().is_empty() {
                continue;
            }
            match resolve_raw_path(&value) {
                Some(path) => push_candidate(&mut out, path, RuntimeSource::Env),
                None => warnings.push(format!(
                    "{key} 指向的 {} 不存在或不可执行，已忽略",
                    value.trim()
                )),
            }
        }
    }

    // 2. 随包运行时。
    if let Some(dir) = exe_dir() {
        push_dir_variants(&mut out, &dir.join("tools").join("claude"), RuntimeSource::Bundled);
    }

    // 3. 原生安装。
    if let Some(home) = dirs::home_dir() {
        let local_bin = home.join(".local").join("bin");
        push_dir_variants(&mut out, &local_bin, RuntimeSource::NativeInstaller);
        let claude_local = home.join(".claude").join("local");
        push_dir_variants(&mut out, &claude_local, RuntimeSource::NativeInstaller);
        #[cfg(windows)]
        {
            push_candidate(
                &mut out,
                home.join("AppData")
                    .join("Local")
                    .join("Programs")
                    .join("claude")
                    .join("claude.exe"),
                RuntimeSource::NativeInstaller,
            );
        }
    }

    // 4. 包管理器。
    if let Some(home) = dirs::home_dir() {
        // `home` 只在 Unix 分支使用；Windows 分支通过 APPDATA 推导。
        let _ = &home;
        #[cfg(windows)]
        {
            if let Ok(appdata) = std::env::var("APPDATA") {
                push_dir_variants(
                    &mut out,
                    &PathBuf::from(appdata).join("npm"),
                    RuntimeSource::NpmGlobal,
                );
            }
            // npm 全局 node_modules：node cli.js
            if let Ok(appdata) = std::env::var("APPDATA") {
                let cli = PathBuf::from(appdata)
                    .join("npm")
                    .join("node_modules")
                    .join("@anthropic-ai")
                    .join("claude-code")
                    .join("cli.js");
                push_candidate(&mut out, cli, RuntimeSource::NodeModules);
            }
        }
        #[cfg(not(windows))]
        {
            for dir in [
                home.join(".npm-global").join("bin"),
                PathBuf::from("/usr/local/bin"),
                PathBuf::from("/opt/homebrew/bin"),
            ] {
                push_dir_variants(&mut out, &dir, RuntimeSource::NpmGlobal);
            }
            for base in [
                home.join(".npm-global").join("lib").join("node_modules"),
                PathBuf::from("/usr/local/lib/node_modules"),
                PathBuf::from("/opt/homebrew/lib/node_modules"),
            ] {
                push_candidate(
                    &mut out,
                    base.join("@anthropic-ai").join("claude-code").join("cli.js"),
                    RuntimeSource::NodeModules,
                );
            }
        }
    }

    // nvm
    if let Ok(nvm_bin) = std::env::var("NVM_BIN") {
        if !nvm_bin.trim().is_empty() {
            push_dir_variants(&mut out, &PathBuf::from(nvm_bin), RuntimeSource::VersionManager);
        }
    }
    if let Ok(nvm_dir) = std::env::var("NVM_DIR") {
        let nvm_dir = PathBuf::from(nvm_dir);
        #[cfg(unix)]
        {
            push_dir_variants(
                &mut out,
                &nvm_dir.join("current").join("bin"),
                RuntimeSource::VersionManager,
            );
            if let Ok(entries) = std::fs::read_dir(nvm_dir.join("versions").join("node")) {
                for entry in entries.flatten() {
                    push_dir_variants(
                        &mut out,
                        &entry.path().join("bin"),
                        RuntimeSource::VersionManager,
                    );
                }
            }
        }
        #[cfg(windows)]
        {
            push_dir_variants(&mut out, &nvm_dir, RuntimeSource::VersionManager);
            if let Ok(entries) = std::fs::read_dir(&nvm_dir) {
                for entry in entries.flatten() {
                    if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                        push_dir_variants(
                            &mut out,
                            &entry.path(),
                            RuntimeSource::VersionManager,
                        );
                    }
                }
            }
        }
    }

    // fnm
    for key in ["FNM_MULTISHELL_PATH", "FNM_DIR"] {
        if let Ok(value) = std::env::var(key) {
            if !value.trim().is_empty() {
                push_dir_variants(
                    &mut out,
                    &PathBuf::from(value),
                    RuntimeSource::VersionManager,
                );
            }
        }
    }

    // Volta
    if let Ok(volta_home) = std::env::var("VOLTA_HOME") {
        if !volta_home.trim().is_empty() {
            push_dir_variants(
                &mut out,
                &PathBuf::from(volta_home).join("bin"),
                RuntimeSource::VersionManager,
            );
        }
    }

    // pnpm
    if let Ok(pnpm_home) = std::env::var("PNPM_HOME") {
        if !pnpm_home.trim().is_empty() {
            push_dir_variants(
                &mut out,
                &PathBuf::from(pnpm_home),
                RuntimeSource::VersionManager,
            );
        }
    }

    // 5. PATH：先加 `where claude` 的全部结果（优先 .exe/.cmd），再兜底扫描 PATH 目录。
    for path in operating_system_lookup_all() {
        push_candidate(&mut out, path, RuntimeSource::PathLookup);
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            #[cfg(windows)]
            let names = ["claude.exe", "claude.cmd", "claude.bat", "claude"];
            #[cfg(not(windows))]
            let names = ["claude"];
            for name in names {
                let path = dir.join(name);
                if path.is_file() {
                    push_candidate(&mut out, path, RuntimeSource::PathLookup);
                }
            }
        }
    }

    // 6. 登录 shell 兜底。
    if let Some(path) = login_shell_lookup() {
        push_candidate(&mut out, path, RuntimeSource::LoginShell);
    }

    (out, warnings)
}

fn classify_launch(path: &Path) -> LaunchSpec {
    let ext = path
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "cmd" | "bat" => LaunchSpec::CmdShim(path.to_path_buf()),
        "js" | "mjs" | "cjs" => LaunchSpec::NodeScript {
            node: PathBuf::from("node"),
            script: path.to_path_buf(),
        },
        _ => LaunchSpec::Executable(path.to_path_buf()),
    }
}

fn validate_candidate(candidate: &Candidate) -> Result<ClaudeRuntime, CandidateFailure> {
    let path = &candidate.path;
    if !path.is_file() {
        return Err(CandidateFailure::new(
            "CLAUDE_PATH_INVALID",
            format!("{} 不存在或不是文件", path.display()),
        ));
    }

    let launch = classify_launch(path);
    if matches!(launch, LaunchSpec::CmdShim(_)) && cfg!(windows) {
        let text = path.to_string_lossy();
        if !path.is_absolute()
            || text
                .chars()
                .any(|c| matches!(c, '&' | '|' | '<' | '>' | '^' | '%' | '"' | '\r' | '\n'))
        {
            return Err(CandidateFailure::new(
                "CLAUDE_CMD_PATH_UNSAFE",
                format!("cmd shim 路径不安全或不是绝对路径：{}", path.display()),
            ));
        }
    }

    let version_args = vec!["--version".to_string()];
    let cmd = launch
        .command(&version_args)
        .map_err(|e| CandidateFailure::new("CLAUDE_LAUNCH_FAILED", e))?;
    let Some(output) = run_command_timeout(cmd, VERSION_TIMEOUT) else {
        return Err(CandidateFailure::new(
            "CLAUDE_LAUNCH_FAILED",
            format!("{} 无法启动", path.display()),
        ));
    };
    if output.timed_out {
        return Err(CandidateFailure::new(
            "CLAUDE_VERSION_TIMEOUT",
            format!("{} --version 超过 {}s 未返回", path.display(), VERSION_TIMEOUT.as_secs()),
        ));
    }
    if !output.success {
        let detail = first_line(if output.stderr.trim().is_empty() {
            &output.stdout
        } else {
            &output.stderr
        });
        return Err(CandidateFailure::new(
            "CLAUDE_VERSION_FAILED",
            format!(
                "{} --version 退出异常{}",
                path.display(),
                if detail.is_empty() {
                    String::new()
                } else {
                    format!("：{detail}")
                }
            ),
        ));
    }

    let version_output = {
        let text = if output.stdout.trim().is_empty() {
            output.stderr.trim()
        } else {
            output.stdout.trim()
        };
        text.lines().next().unwrap_or("").trim().to_string()
    };
    let Some(version) = Version::parse(&version_output) else {
        return Err(CandidateFailure::new(
            "CLAUDE_VERSION_UNPARSABLE",
            format!(
                "{} 的版本输出无法解析：{}",
                path.display(),
                if version_output.is_empty() {
                    "(空)"
                } else {
                    version_output.as_str()
                }
            ),
        ));
    };
    if version < MIN_CLAUDE_VERSION {
        let mut failure = CandidateFailure::new(
            "CLAUDE_VERSION_TOO_OLD",
            format!(
                "Claude Code {} 低于最低要求 {}（{}）",
                version,
                MIN_CLAUDE_VERSION,
                path.display()
            ),
        );
        failure.version = Some(version);
        return Err(failure);
    }

    let mut warnings: Vec<String> = Vec::new();
    let capabilities = detect_capabilities(&launch, &mut warnings);
    if !capabilities.print || !capabilities.stream_json {
        return Err(CandidateFailure::new(
            "CLAUDE_CAPABILITY_MISSING",
            format!(
                "{} 缺少关键参数（--print / --output-format stream-json），请升级 Claude Code",
                path.display()
            ),
        ));
    }

    Ok(ClaudeRuntime {
        launch,
        path: path.to_path_buf(),
        version: Some(version),
        version_output,
        source: candidate.source,
        git_bash: detect_git_bash(),
        model_hint: detect_model_hint(),
        capabilities,
        detected_at: Instant::now(),
        warnings,
        bundled_ocr: bundled_ocr_for_current_edition(),
    })
}

#[cfg(not(feature = "implCon"))]
fn bundled_ocr_for_current_edition() -> Option<PathBuf> {
    detect_bundled_ocr()
}

/// 实施版不包含代码审查，也就不需要随包 OCR。
#[cfg(feature = "implCon")]
fn bundled_ocr_for_current_edition() -> Option<PathBuf> {
    None
}

fn detect_capabilities(launch: &LaunchSpec, warnings: &mut Vec<String>) -> Capabilities {
    let args = vec!["--help".to_string()];
    let Ok(cmd) = launch.command(&args) else {
        warnings.push("无法构造 --help 探测命令，能力未校验".to_string());
        return Capabilities::default();
    };
    let Some(output) = run_command_timeout(cmd, HELP_TIMEOUT) else {
        warnings.push("执行 --help 失败，能力未校验".to_string());
        return Capabilities::default();
    };
    if output.timed_out {
        warnings.push(format!(
            "执行 --help 超过 {}s 未返回，能力未校验",
            HELP_TIMEOUT.as_secs()
        ));
        return Capabilities::default();
    }
    let text = format!("{}\n{}", output.stdout, output.stderr).to_lowercase();
    let capabilities = Capabilities {
        print: text.contains("--print"),
        stream_json: text.contains("--output-format") && text.contains("stream-json"),
        permission_mode: text.contains("--permission-mode"),
        resume: text.contains("--resume"),
        stream_json_input: text.contains("--input-format") && text.contains("stream-json"),
    };
    if !capabilities.permission_mode {
        warnings.push("Claude Code 不支持 --permission-mode，权限模式可能不生效".to_string());
    }
    if !capabilities.resume {
        warnings.push("Claude Code 不支持 --resume，会话恢复可能不可用".to_string());
    }
    capabilities
}

fn detect_model_hint() -> Option<String> {
    // 1. 平台显式配置
    for key in ["CCWEB_CLAUDE_MODEL", "ANTHROPIC_MODEL"] {
        if let Ok(value) = std::env::var(key) {
            let value = value.trim().to_string();
            if !value.is_empty() && !value.eq_ignore_ascii_case("unknown") {
                return Some(value);
            }
        }
    }
    // 2/3. ~/.claude/settings.json 的 env.ANTHROPIC_MODEL / model
    let settings_path = dirs::home_dir()?.join(".claude").join("settings.json");
    let content = std::fs::read_to_string(settings_path).ok()?;
    let settings: serde_json::Value = serde_json::from_str(&content).ok()?;
    settings
        .get("env")
        .and_then(|env| env.get("ANTHROPIC_MODEL"))
        .and_then(|value| value.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(String::from)
        .or_else(|| {
            settings
                .get("model")
                .and_then(|value| value.as_str())
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(String::from)
        })
}

/// 校验随包 OCR：只有 `tools/ocr/ocr(.exe) version` 能成功执行才注入 PATH。
#[cfg(not(feature = "implCon"))]
fn detect_bundled_ocr() -> Option<PathBuf> {
    let dir = exe_dir()?.join("tools").join("ocr");
    let bin = dir.join(if cfg!(windows) { "ocr.exe" } else { "ocr" });
    if !bin.is_file() {
        return None;
    }
    let mut cmd = Command::new(&bin);
    cmd.arg("version");
    match run_command_timeout(cmd, OCR_TIMEOUT) {
        Some(output) if output.success && !output.timed_out => {
            log::info!("[claude] 随包 OCR 校验通过：{}", bin.display());
            Some(dir)
        }
        Some(output) if output.timed_out => {
            log::warn!(
                "[claude] 随包 OCR 不可用：{} version 超时，未注入 PATH",
                bin.display()
            );
            None
        }
        _ => {
            log::warn!(
                "[claude] 随包 OCR 不可用：{} 执行 version 失败，未注入 PATH",
                bin.display()
            );
            None
        }
    }
}

/// 查找 Git Bash（仅 Windows 返回路径）。
///
/// 顺序：`CLAUDE_CODE_GIT_BASH_PATH` → PATH（含从 `Git\cmd\git.exe` 反推安装根目录）
/// → `where git` → 常见安装目录。显式排除 WSL 与 Windows Store 的 bash.exe。
#[cfg(windows)]
pub fn detect_git_bash() -> Option<PathBuf> {
    fn git_bash_in_root(root: &Path) -> Option<PathBuf> {
        for rel in [r"bin\bash.exe", r"usr\bin\bash.exe"] {
            let candidate = root.join(rel);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
        None
    }

    fn is_wsl_or_store(path: &Path) -> bool {
        let lowered = path.to_string_lossy().to_lowercase();
        lowered.contains(r"\windows\system32\") || lowered.contains(r"\windowsapps\")
    }

    fn from_git_exe(git_exe: &Path) -> Option<PathBuf> {
        let mut current = git_exe.parent();
        for _ in 0..4 {
            let dir = current?;
            if let Some(found) = git_bash_in_root(dir) {
                return Some(found);
            }
            current = dir.parent();
        }
        None
    }

    if let Ok(value) = std::env::var("CLAUDE_CODE_GIT_BASH_PATH") {
        let value = value.trim();
        if !value.is_empty() {
            let path = Path::new(value);
            if path.is_file() && !is_wsl_or_store(path) {
                return Some(path.to_path_buf());
            }
        }
    }

    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let direct = dir.join("bash.exe");
            if direct.is_file() && !is_wsl_or_store(&direct) {
                return Some(direct);
            }
            let git_exe = dir.join("git.exe");
            if git_exe.is_file() {
                if let Some(found) = from_git_exe(&git_exe) {
                    return Some(found);
                }
            }
            if let Some(found) = git_bash_in_root(&dir) {
                return Some(found);
            }
        }
    }

    let mut where_cmd = Command::new("where");
    where_cmd.arg("git");
    if let Some(output) = run_command_timeout(where_cmd, LOOKUP_TIMEOUT) {
        if output.success {
            for line in output.stdout.lines() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                if let Some(found) = from_git_exe(Path::new(line)) {
                    return Some(found);
                }
            }
        }
    }

    let mut roots: Vec<PathBuf> = Vec::new();
    for key in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
        if let Ok(value) = std::env::var(key) {
            if !value.trim().is_empty() {
                let base = PathBuf::from(value);
                roots.push(base.join("Git"));
                if key == "LOCALAPPDATA" {
                    roots.push(base.join("Programs").join("Git"));
                }
            }
        }
    }
    roots.push(PathBuf::from(r"C:\Git"));
    roots.into_iter().find_map(|root| git_bash_in_root(&root))
}

#[cfg(not(windows))]
pub fn detect_git_bash() -> Option<PathBuf> {
    None
}

/// 统一解析入口（不做缓存）。
pub fn detect() -> Result<ClaudeRuntime, RuntimeError> {
    let (candidates, gather_warnings) = gather_candidates();
    let mut attempts: Vec<String> = Vec::new();
    let mut too_old: Option<(Version, String)> = None;
    let mut capability_missing: Option<String> = None;

    for candidate in &candidates {
        match validate_candidate(candidate) {
            Ok(mut runtime) => {
                runtime
                    .warnings
                    .extend(gather_warnings.iter().cloned());
                return Ok(runtime);
            }
            Err(failure) => {
                if failure.code == "CLAUDE_VERSION_TOO_OLD" {
                    if too_old.is_none() {
                        if let Some(version) = failure.version {
                            too_old = Some((version, candidate.path.display().to_string()));
                        }
                    }
                } else if failure.code == "CLAUDE_CAPABILITY_MISSING" && capability_missing.is_none() {
                    capability_missing = Some(candidate.path.display().to_string());
                }
                attempts.push(format!(
                    "{}（{}）：{}",
                    candidate.path.display(),
                    candidate.source.label(),
                    failure.message
                ));
            }
        }
    }

    let remediation = "请安装或升级 Claude Code（https://claude.com/claude-code），\
也可以用环境变量 CCWEB_CLAUDE_CMD 指定可执行文件的绝对路径";

    if let Some((version, path)) = too_old {
        return Err(RuntimeError {
            code: "CLAUDE_VERSION_TOO_OLD".to_string(),
            message: format!("Claude Code {version} 低于最低要求 {MIN_CLAUDE_VERSION}（{path}）"),
            path: Some(path),
            remediation: "请升级 Claude Code 到 2.0.0 以上，或用 CCWEB_CLAUDE_CMD 指定新版本路径"
                .to_string(),
            attempts,
        });
    }
    if let Some(path) = capability_missing {
        return Err(RuntimeError {
            code: "CLAUDE_CAPABILITY_MISSING".to_string(),
            message: format!(
                "Claude Code 缺少关键参数（--print / --output-format stream-json）：{path}"
            ),
            path: Some(path),
            remediation: "请升级到支持 --print 与 stream-json 的版本".to_string(),
            attempts,
        });
    }

    Err(RuntimeError {
        code: "CLAUDE_NOT_FOUND".to_string(),
        message: "未找到可用的 Claude Code CLI".to_string(),
        path: None,
        remediation: remediation.to_string(),
        attempts,
    })
}

/// 运行时缓存：成功结果 10 分钟，失败结果 30 秒；支持强制刷新。
pub struct ClaudeRuntimeCache {
    entry: Mutex<Option<(Result<ClaudeRuntime, RuntimeError>, Instant)>>,
}

impl Default for ClaudeRuntimeCache {
    fn default() -> Self {
        Self::new()
    }
}

impl ClaudeRuntimeCache {
    pub fn new() -> Self {
        Self {
            entry: Mutex::new(None),
        }
    }

    pub fn get_or_detect(&self) -> Result<ClaudeRuntime, RuntimeError> {
        let mut guard = self.entry.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((outcome, at)) = guard.as_ref() {
            let ttl = if outcome.is_ok() { SUCCESS_TTL } else { ERROR_TTL };
            if at.elapsed() < ttl {
                return outcome.clone();
            }
        }
        let outcome = detect();
        *guard = Some((outcome.clone(), Instant::now()));
        outcome
    }

    /// 强制重新探测并更新缓存。
    pub fn refresh(&self) -> Result<ClaudeRuntime, RuntimeError> {
        let mut guard = self.entry.lock().unwrap_or_else(|e| e.into_inner());
        let outcome = detect();
        *guard = Some((outcome.clone(), Instant::now()));
        outcome
    }

    /// 只读当前缓存（不触发探测），过期返回 None。
    pub fn peek(&self) -> Option<Result<ClaudeRuntime, RuntimeError>> {
        let guard = self.entry.lock().unwrap_or_else(|e| e.into_inner());
        let (outcome, at) = guard.as_ref()?;
        let ttl = if outcome.is_ok() { SUCCESS_TTL } else { ERROR_TTL };
        if at.elapsed() < ttl {
            Some(outcome.clone())
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandPurpose {
    Chat,
    Dev,
    Review,
}

pub fn permission_mode(purpose: CommandPurpose) -> &'static str {
    match purpose {
        CommandPurpose::Chat | CommandPurpose::Dev => "bypassPermissions",
        CommandPurpose::Review => "plan",
    }
}

/// 统一命令构造：启动方式、工作目录、Git Bash、随包 OCR、NO_COLOR 都在这里设置。
///
/// `purpose == Review` 且调用方没有显式给 `--permission-mode` 时，追加只读的计划模式。
pub fn build_claude_command(
    runtime: &ClaudeRuntime,
    purpose: CommandPurpose,
    cwd: &Path,
    args: &[String],
    extra_env: &[(String, String)],
) -> Result<Command, String> {
    let mut final_args = args.to_vec();
    if purpose == CommandPurpose::Review
        && !final_args.iter().any(|value| value == "--permission-mode")
    {
        final_args.push("--permission-mode".to_string());
        final_args.push(permission_mode(purpose).to_string());
    }

    let mut cmd = runtime.launch.command(&final_args)?;
    cmd.current_dir(cwd);
    cmd.env("NO_COLOR", "1");

    // 只有确实找到真实路径才设 CLAUDE_CODE_GIT_BASH_PATH。
    if let Some(git_bash) = &runtime.git_bash {
        cmd.env("CLAUDE_CODE_GIT_BASH_PATH", git_bash);
    }

    // 随包 OCR 只在校验通过后前置到 PATH，不覆盖系统已有工具。
    if let Some(ocr_dir) = &runtime.bundled_ocr {
        let current = std::env::var_os("PATH").unwrap_or_default();
        let mut paths = vec![ocr_dir.clone()];
        paths.extend(std::env::split_paths(&current));
        if let Ok(joined) = std::env::join_paths(paths) {
            cmd.env("PATH", joined);
        }
    }

    for (key, value) in extra_env {
        cmd.env(key, value);
    }

    // Unix 下给 Claude 设置独立进程组（pgid == pid），其拉起的 stdio MCP 子进程
    // 会继承同一进程组；回收进程时可按进程组一次性杀掉 Claude 及其子进程。
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }

    Ok(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_semver_from_version_output() {
        assert_eq!(
            Version::parse("2.1.330 (Claude Code)"),
            Some(Version {
                major: 2,
                minor: 1,
                patch: 330
            })
        );
        assert_eq!(
            Version::parse("Claude Code v1.0.0"),
            Some(Version {
                major: 1,
                minor: 0,
                patch: 0
            })
        );
        assert_eq!(Version::parse("no version here"), None);
    }

    #[test]
    fn compares_versions() {
        let min = Version {
            major: 2,
            minor: 0,
            patch: 0,
        };
        let old = Version {
            major: 1,
            minor: 9,
            patch: 99,
        };
        let new = Version {
            major: 2,
            minor: 1,
            patch: 0,
        };
        assert!(old < min);
        assert!(new >= min);
    }

    /// 真实探测本机 Claude Code（会 spawn 子进程），用
    /// `cargo test --release --bin cc-web detects_local_runtime -- --ignored --nocapture` 运行。
    #[test]
    #[ignore = "spawns the real Claude Code CLI"]
    fn detects_local_runtime() {
        let runtime = detect().expect("应当能探测到本机 Claude Code");
        println!("{}", runtime.diagnostics());
        assert!(runtime.version.expect("version should be parsed") >= MIN_CLAUDE_VERSION);
        assert!(runtime.capabilities.print);
        assert!(runtime.capabilities.stream_json);
    }

    #[cfg(windows)]
    #[test]
    fn rejects_cmd_injection_arguments() {
        assert!(quote_cmd_arg("--model").is_ok());
        assert!(quote_cmd_arg("C:\\Program Files\\x").is_ok());
        assert!(quote_cmd_arg("a&b").is_err());
        assert!(quote_cmd_arg("a|b").is_err());
        assert!(quote_cmd_arg("a>b").is_err());
        assert!(quote_cmd_arg("a^b").is_err());
        assert!(quote_cmd_arg("a%b").is_err());
    }
}
