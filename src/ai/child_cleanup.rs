//! 启动时清理上一次 cc-web 遗留的 Claude / MCP 子进程。
//!
//! Windows 下父进程退出不会自动杀掉子进程；用户重启 cc-web（或 cc-web 崩溃）
//! 后，上一轮 7 个 Claude + MCP 进程还在跑，新一轮再开 7 个就会叠加，
//! 表现为 `os error 1455` / Bun segfault。
//!
//! 这里只杀命令行里同时带 `--print`、`--output-format stream-json`、
//! `--permission-mode bypassPermissions` 的进程——这些是 cc-web 自己启动的
//! 非交互 Claude；手动打开的 `claude` 交互进程不会被误杀。
//!
//! 每个 Claude 进程会按 MCP 配置拉起 `java_compiler_mcp`（stdio MCP）子进程，
//! 因此清理 Claude 时要连同其子进程树一起回收，并对父进程已退出的孤儿 MCP
//! 进程做兜底清理。

#[cfg(windows)]
pub fn cleanup_orphan_claude() {
    use std::process::Command;

    // 两阶段：
    // 1) 清理父进程已不存在的孤儿 Claude 进程树（taskkill /T 连带杀掉其 MCP 子进程）；
    // 2) 重新查询进程表，兜底清理父进程已退出的孤儿 java_compiler_mcp.exe。
    // 仍在运行的 cc-web 实例（如开发版 3030 与实施版 3031 并存）的子进程
    // 父进程还在，不会被误杀。
    let script = r#"
$all = @(Get-CimInstance Win32_Process)
$alive = @{}
foreach ($p in $all) { $alive[[int]$p.ProcessId] = $true }
$claudeProcs = @($all | Where-Object {
  $_.CommandLine -and
  $_.CommandLine -like '*--print*' -and
  $_.CommandLine -like '*--output-format*stream-json*' -and
  $_.CommandLine -like '*--permission-mode*bypassPermissions*' -and
  (-not $alive.ContainsKey([int]$_.ParentProcessId))
})
$claudeKilled = 0
foreach ($p in $claudeProcs) {
  try {
    & "$env:SystemRoot\System32\taskkill.exe" /F /T /PID $p.ProcessId *> $null
    $claudeKilled++
  } catch {}
}
$after = @(Get-CimInstance Win32_Process)
$alive2 = @{}
foreach ($p in $after) { $alive2[[int]$p.ProcessId] = $true }
$mcpProcs = @($after | Where-Object {
  $_.Name -eq 'java_compiler_mcp.exe' -and
  (-not $alive2.ContainsKey([int]$_.ParentProcessId))
})
$mcpKilled = 0
foreach ($p in $mcpProcs) {
  try {
    Stop-Process -Id $p.ProcessId -Force -ErrorAction SilentlyContinue
    $mcpKilled++
  } catch {}
}
Write-Output "$claudeKilled $mcpKilled"
"#;

    match Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .output()
    {
        Ok(output) => {
            let text = String::from_utf8_lossy(&output.stdout);
            let mut parts = text.split_whitespace();
            let claude_killed = parts.next().unwrap_or("0");
            let mcp_killed = parts.next().unwrap_or("0");
            log::info!(
                "[cleanup] startup orphan cleanup finished, claude_killed={}, mcp_killed={}",
                claude_killed,
                mcp_killed
            );
        }
        Err(error) => {
            log::warn!("[cleanup] failed to run startup cleanup: {}", error);
        }
    }
}

#[cfg(not(windows))]
pub fn cleanup_orphan_claude() {
    #[cfg(unix)]
    {
        use std::collections::{HashMap, HashSet, VecDeque};

        let output = match std::process::Command::new("ps")
            .args(["-axo", "pid=,ppid=,command="])
            .output()
        {
            Ok(output) if output.status.success() => output,
            Ok(output) => {
                log::warn!(
                    "[cleanup] ps exited with status {:?}, skip orphan cleanup",
                    output.status.code()
                );
                return;
            }
            Err(error) => {
                log::warn!("[cleanup] failed to run ps: {}", error);
                return;
            }
        };

        // 解析进程表：pid -> (ppid, command)
        let text = String::from_utf8_lossy(&output.stdout);
        let mut procs: HashMap<i32, (i32, String)> = HashMap::new();
        for line in text.lines() {
            let mut parts = line.trim_start().split_whitespace();
            let Some(pid) = parts.next().and_then(|value| value.parse::<i32>().ok()) else {
                continue;
            };
            let Some(ppid) = parts.next().and_then(|value| value.parse::<i32>().ok()) else {
                continue;
            };
            let command = parts.collect::<Vec<_>>().join(" ");
            procs.insert(pid, (ppid, command));
        }

        let my_pid = std::process::id() as i32;
        let alive: HashSet<i32> = procs.keys().copied().collect();
        // Unix 下父进程退出后会被重新挂到 init/launchd（ppid == 1）；
        // 父进程不在进程表里或 ppid == 1 都视为孤儿。
        let is_orphan_parent = |ppid: i32| ppid == 1 || !alive.contains(&ppid);

        let mut children: HashMap<i32, Vec<i32>> = HashMap::new();
        for (&pid, &(ppid, _)) in &procs {
            children.entry(ppid).or_default().push(pid);
        }

        // 1) 孤儿 Claude 根进程（命令行符合 cc-web 启动的非交互 Claude）
        let mut roots: Vec<i32> = Vec::new();
        for (&pid, &(ppid, ref command)) in &procs {
            if pid == my_pid {
                continue;
            }
            if command.contains("--print")
                && command.contains("--output-format")
                && command.contains("stream-json")
                && command.contains("--permission-mode")
                && command.contains("bypassPermissions")
                && is_orphan_parent(ppid)
            {
                roots.push(pid);
            }
        }

        // 2) 收集孤儿 Claude 的整棵后代子树（含其拉起的 MCP 子进程）
        let mut kill_set: HashSet<i32> = HashSet::new();
        let mut queue: VecDeque<i32> = VecDeque::new();
        for &pid in &roots {
            if kill_set.insert(pid) {
                queue.push_back(pid);
            }
        }
        while let Some(pid) = queue.pop_front() {
            if let Some(kids) = children.get(&pid) {
                for &kid in kids {
                    if kid == my_pid {
                        continue;
                    }
                    if kill_set.insert(kid) {
                        queue.push_back(kid);
                    }
                }
            }
        }

        // 3) 兜底：父进程已退出的孤儿 java_compiler_mcp 进程
        for (&pid, &(ppid, ref command)) in &procs {
            if pid == my_pid {
                continue;
            }
            let exe = command.split_whitespace().next().unwrap_or("");
            let name = std::path::Path::new(exe)
                .file_name()
                .and_then(|value| value.to_str())
                .unwrap_or("");
            if (name == "java_compiler_mcp" || name == "java_compiler_mcp.exe")
                && is_orphan_parent(ppid)
            {
                kill_set.insert(pid);
            }
        }

        let mut killed = 0usize;
        for pid in &kill_set {
            if unsafe { libc::kill(*pid, libc::SIGKILL) } == 0 {
                killed += 1;
            }
        }
        // 对孤儿 Claude 根进程再按进程组兜底一次（pgid == pid）。
        for pid in &roots {
            unsafe {
                libc::kill(-(*pid), libc::SIGKILL);
            }
        }
        log::info!(
            "[cleanup] startup orphan cleanup finished, killed={}",
            killed
        );
    }
    #[cfg(not(unix))]
    {
        // 其他非 Windows 平台不做扫描，避免误杀。
    }
}
