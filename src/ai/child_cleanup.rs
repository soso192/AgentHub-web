//! 启动时清理上一次 cc-web 遗留的 Claude 子进程。
//!
//! Windows 下父进程退出不会自动杀掉子进程；用户重启 cc-web（或 cc-web 崩溃）
//! 后，上一轮 7 个 Claude + MCP 进程还在跑，新一轮再开 7 个就会叠加，
//! 表现为 `os error 1455` / Bun segfault。
//!
//! 这里只杀命令行里同时带 `--print`、`--output-format stream-json`、
//! `--permission-mode bypassPermissions` 的进程——这些是 cc-web 自己启动的
//! 非交互 Claude；手动打开的 `claude` 交互进程不会被误杀。

#[cfg(windows)]
pub fn cleanup_orphan_claude() {
    use std::process::Command;

    let script = r#"
$all = @(Get-CimInstance Win32_Process)
$alive = @{}
foreach ($p in $all) { $alive[[int]$p.ProcessId] = $true }
# 只清理父进程已经不存在的孤儿进程；另一个仍在运行的 cc-web 实例
# （例如开发版 3030 与实施版 3031）的子进程不能被误杀。
$procs = $all | Where-Object {
  $_.CommandLine -and
  $_.CommandLine -like '*--print*' -and
  $_.CommandLine -like '*--output-format*stream-json*' -and
  $_.CommandLine -like '*--permission-mode*bypassPermissions*' -and
  (-not $alive.ContainsKey([int]$_.ParentProcessId))
}
$count = 0
foreach ($p in $procs) {
  try {
    Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue
    $count++
  } catch {}
}
Write-Output $count
"#;

    match Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output()
    {
        Ok(output) => {
            let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
            log::info!(
                "[cleanup] startup orphan Claude cleanup finished, killed={}",
                if text.is_empty() { "0" } else { text.as_str() }
            );
        }
        Err(error) => {
            log::warn!("[cleanup] failed to run startup cleanup: {}", error);
        }
    }
}

#[cfg(not(windows))]
pub fn cleanup_orphan_claude() {
    // Unix 下父进程退出通常由终端/系统处理；macOS 版不额外扫描，避免误杀。
}
