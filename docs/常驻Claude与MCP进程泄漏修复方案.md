# 常驻 Claude 与 MCP 进程泄漏修复方案

> 日期：2026-12-24
> 范围：仅 cc-web（`AgentHub-web-shishi-desktop`）

---

## 1. 现象

用户机器后台出现大量 `java_compiler_mcp.exe`（macOS 下为 `java_compiler_mcp`）进程，数量随着使用时间/会话数不断增长，重启、崩溃或长时间使用后不会自行减少。

## 2. 根因

### 2.1 `java_compiler_mcp` 由 Claude 按进程拉起

`java_compiler_mcp` 是 stdio MCP，由 `claude.exe` 启动时根据 MCP 配置拉起，**每个 `claude.exe` 对应一个 `java_compiler_mcp` 子进程**。全局 MCP 配置生效后，cc-web 启动的每个 Claude 进程都会加载它。

### 2.2 常驻 Claude 按会话保留，没有空闲回收

- cc-web 默认使用常驻模式（`CCWEB_CLAUDE_MODE` 未设为 `oneshot` 时启用），`processes: HashMap<session_id, ClaudeProcess>` 为每个会话保留一个 `claude.exe`。
- 进程只在以下情况释放：
  - 删除会话；
  - 同一会话下一轮 cwd / model / profile 变化时替换；
  - 进程写入失败、stdout EOF 或异常退出；
  - cc-web 正常退出（`Drop`）。
- `ClaudeProcess.last_used` 只写不读，**没有空闲超时回收**；
- `CCWEB_MAX_CONCURRENT_CLAUDE` 限制的是并发执行，不是常驻进程数量，默认不设时没有上限。
- 结果：用户打开过且未删除的会话越多，后台常驻的 `claude.exe` 和 `java_compiler_mcp.exe` 越多。

### 2.3 异常退出后留下孤儿 MCP 进程

正常路径下 Windows 的 `kill_process()` 使用 `taskkill /F /T /PID`，会连子进程树一起结束。

但以下路径不会：

1. cc-web 崩溃、被任务管理器强杀、断电等：`Drop` 不执行，`claude.exe` 和 `java_compiler_mcp.exe` 都残留；
2. 下次启动时 `cleanup_orphan_claude()` 只匹配孤儿 `claude` 进程，并且用的是 `Stop-Process -Force`，**只杀 claude 本身，不杀子进程**。杀完 claude 后，`java_compiler_mcp.exe` 的父进程消失，变成永久孤儿；
3. 清理逻辑不扫描 `java_compiler_mcp.exe`，没有兜底。

### 2.4 macOS 缺少清理

- `child_cleanup.rs` 在非 Windows 平台是空实现；
- `kill_process()` 在非 Windows 只 `child.kill()` 杀 `claude` 本身，不保证连带杀掉 MCP 子进程。

---

## 3. 修复方案

### 3.1 常驻进程空闲回收

文件：`src/ai/claude.rs`

- `ClaudeAssistant.processes` 改为 `Arc<Mutex<HashMap<...>>>`，便于后台线程共享。
- 新增环境变量配置：
  | 环境变量 | 默认值 | 说明 |
  |---|---|---|
  | `CCWEB_CLAUDE_IDLE_SECS` | `1800`（30 分钟） | 常驻进程空闲多久回收；`0` 表示关闭空闲回收 |
  | `CCWEB_MAX_PERSISTENT_CLAUDE` | `8` | 最多保留的常驻进程数；`0` 表示不限制 |
- 新增后台线程 `claude-idle-reaper`（`spawn_idle_reaper`）：
  - 每 60 秒扫描一次 `processes`；
  - 对每个条目 `try_lock` 进程互斥锁：
    - 能拿到锁说明当前没有正在执行的一轮；
    - `try_lock` 失败（正在流式执行）直接跳过，不会误杀；
  - 若 `last_used.elapsed() >= idle_timeout`：从 map 中移除并调用 `kill_process()`；
  - 日志：`[claude-proc] idle reaper: kill idle session=… pid=… idle_timeout=…s`。
- 会话下一轮发起时，如果原进程已被回收，会使用会话记录中的 `agent_session_id` 重新启动 Claude（`--resume`），上下文不受影响。
- 在 `stream_session_persistent()` 命中已有常驻进程时，**持有 map 锁期间**刷新 `process.last_used = Instant::now()`，避免与回收线程竞争导致刚要用就被回收。

### 3.2 常驻进程数量上限（LRU 淘汰）

文件：`src/ai/claude.rs`

- 新增 `evict_over_capacity(&self, map, incoming)`：
  - 当插入新常驻进程前 `map.len() >= max_processes` 时，遍历 map 找 **`try_lock` 可见且 `last_used` 最旧**的空闲进程淘汰；
  - 跳过正在执行的进程（`try_lock` 失败）和即将插入的 `incoming` 会话；
  - 如果剩余全部正在执行，则暂不淘汰，允许临时超过上限，避免中断任务；
  - 淘汰时从 map 移除并调用 `kill_process()`；
  - 日志：`[claude-proc] evict LRU session=… pid=… (max_processes=…)`。
- 在 `stream_session_persistent()` 插入新进程处调用 `self.evict_over_capacity(&mut processes, session_id)`。

### 3.3 启动清理：Windows 杀进程树并清理孤儿 MCP

文件：`src/ai/child_cleanup.rs`

Windows 分支 `cleanup_orphan_claude()` 改为两阶段：

1. **孤儿 Claude 进程树**：
   - 筛选条件保持不变：命令行包含 `--print`、`--output-format ... stream-json`、`--permission-mode bypassPermissions`，且 `ParentProcessId` 对应进程已不存在（避免误杀另一个仍在运行的 cc-web 实例的子进程）；
   - 将原来的：
     ```powershell
     Stop-Process -Id $p.ProcessId -Force
     ```
     改为：
     ```powershell
     & "$env:SystemRoot\System32\taskkill.exe" /F /T /PID $id *> $null
     ```
     通过 `/T` 连带杀掉该 Claude 的全部子进程（包括 `java_compiler_mcp.exe`）。
2. **孤儿 MCP 进程兜底**：
   - 重新查询 `Win32_Process`，找出 `Name -eq 'java_compiler_mcp.exe'` 且 `ParentProcessId` 已不存在的进程；
   - 用 `Stop-Process -Force` 清理（只杀父进程已死的孤儿，不影响仍在使用的 Claude 会话）；
   - 输出改为 `"<claude_killed> <mcp_killed>"`，Rust 日志更新为：
     ```text
     [cleanup] startup orphan cleanup finished, claude_killed=…, mcp_killed=…
     ```

### 3.4 macOS / Unix：进程组 + 清理逻辑

文件：`src/ai/claude_runtime.rs`、`src/ai/claude.rs`、`src/ai/child_cleanup.rs`

1. **给 Claude 设置独立进程组**（`claude_runtime.rs:build_claude_command`）：
   ```rust
   #[cfg(unix)]
   {
       use std::os::unix::process::CommandExt;
       cmd.process_group(0);
   }
   ```
   让每个 `claude` 进程拥有独立进程组（pgid == pid），其拉起的 stdio MCP 子进程继承同一个进程组。

2. **`kill_process()` 在 Unix 按进程组杀**（`claude.rs`）：
   ```rust
   let pid = process.pid as libc::pid_t;
   unsafe {
       libc::kill(-pid, libc::SIGKILL);
   }
   let _ = process.child.kill();
   ```
   这样删除会话、替换进程、正常退出（`Drop`）、空闲回收、LRU 淘汰时，能连带回收该 Claude 的全部子进程（含 MCP）。

3. **Unix 启动清理**（`child_cleanup.rs` 非 Windows 分支）：
   - 使用 `ps -axo pid=,ppid=,command=` 解析进程表；
   - 按原筛选条件找父进程已不存在的孤儿 `claude`，收集其整棵后代子树（含 MCP）；
   - 额外查找可执行文件名为 `java_compiler_mcp` 且父进程已不存在的孤儿；
   - 跳过 cc-web 自身 PID，统一 `libc::kill(pid, SIGKILL)`；对孤儿 Claude 根进程再尝试 `libc::kill(-pid, SIGKILL)` 按进程组兜底；
   - 日志：`[cleanup] startup orphan cleanup finished, killed=…`。

---

## 4. 改动文件清单

| 文件 | 改动 |
|---|---|
| `src/ai/claude.rs` | `processes` 改为 `Arc<Mutex<...>>`；新增 `CCWEB_CLAUDE_IDLE_SECS` / `CCWEB_MAX_PERSISTENT_CLAUDE` 配置；新增后台空闲回收线程；新增 LRU 淘汰；命中常驻进程时刷新 `last_used`；Unix `kill_process()` 按进程组杀 |
| `src/ai/claude_runtime.rs` | `build_claude_command()` 在 Unix 下设置 `process_group(0)` |
| `src/ai/child_cleanup.rs` | Windows 孤儿 Claude 改用 `taskkill /F /T`，并增加 `java_compiler_mcp.exe` 孤儿兜底清理；实现 Unix 孤儿清理（ps 解析 + 后代子树 + 孤儿 MCP） |

---

## 5. 行为变化与注意事项

- **默认行为**：常驻进程空闲 30 分钟自动回收，最多同时保留 8 个常驻 Claude 进程（空闲时按 LRU 淘汰）；正在执行中的进程不会被回收。
- **会话连续性**：被回收的会话下次发消息时会通过已保存的 `agent_session_id` 使用 `--resume` 重新拉起，不影响对话上下文。
- **可调参数**：
  - `CCWEB_CLAUDE_IDLE_SECS=0`：关闭空闲回收；
  - `CCWEB_MAX_PERSISTENT_CLAUDE=0`：不限制常驻数量；
  - 低内存机器可以调小这两个值。
- **不会误杀的进程**：
  - 手动打开的交互式 `claude` 不会被启动清理或空闲回收影响；
  - 启动清理只处理父进程已经不存在的孤儿进程；
  - 仍有父进程的 `java_compiler_mcp` 不会被按名字误杀。
- **日志变化**：
  - 启动时新增常驻池配置日志：
    ```text
    [claude-proc] persistent pool config: idle_timeout=1800s, max_processes=8
    ```
  - 启动清理日志：
    ```text
    [cleanup] startup orphan cleanup finished, claude_killed=0, mcp_killed=0
    ```
  - 空闲回收 / LRU 淘汰日志：
    ```text
    [claude-proc] idle reaper: kill idle session=…, pid=…, idle_timeout=1800s
    [claude-proc] evict LRU session=…, pid=… (max_processes=8)
    ```

---

## 6. 验证方法

### 6.1 编译检查

```bash
cargo check
cargo check --features implCon
cargo test --no-run
```

### 6.2 空闲回收验证（Windows / macOS）

1. 启动 cc-web，打开多个会话并发起对话，确认存在多个 `claude` 和对应的 `java_compiler_mcp`：
   ```powershell
   Get-CimInstance Win32_Process |
     Where-Object { $_.Name -in @('claude.exe','java_compiler_mcp.exe','cc-web.exe') } |
     Select-Object ProcessId, ParentProcessId, Name | Format-Table -AutoSize
   ```
2. 等待超过空闲阈值（临时可设 `CCWEB_CLAUDE_IDLE_SECS=120` 加速验证）。
3. 观察日志出现 `idle reaper: kill idle session=...`，进程数量下降；
4. 对已被回收的会话再发一条消息，确认仍能正常回复且上下文延续（走 `--resume`）。

### 6.3 数量上限验证

1. 设置 `CCWEB_MAX_PERSISTENT_CLAUDE=2` 启动 cc-web；
2. 依次打开 3 个不同会话并各发一条消息；
3. 确认常驻 Claude 进程数不超过 2，旧会话被淘汰时日志出现 `evict LRU session=...`；
4. 对第 1 个会话再发消息，确认能自动重新拉起并恢复上下文。

### 6.4 孤儿清理验证

Windows：

1. 启动 cc-web 与若干会话，记录 claude / `java_compiler_mcp.exe` 进程；
2. 强制结束 cc-web（模拟崩溃，例如任务管理器结束 `cc-web.exe`），确认 claude 和 `java_compiler_mcp.exe` 仍在；
3. 重新启动 cc-web，查看日志：
   ```text
   [cleanup] startup orphan cleanup finished, claude_killed=N, mcp_killed=M
   ```
4. 确认旧 claude 与孤儿 `java_compiler_mcp.exe` 已被清理。

macOS：

1. 同样强制结束 cc-web；
2. 重新启动后检查日志 `[cleanup] startup orphan cleanup finished, killed=N`；
3. 用 `pgrep -fl 'claude|java_compiler_mcp'` 确认没有 cc-web 遗留的孤儿进程。

### 6.5 删除会话 / 正常退出验证

- 删除一个有常驻 Claude 的会话，确认 `claude` 和 `java_compiler_mcp` 一起退出；
- 正常退出 cc-web，确认全部 claude / MCP 子进程被回收。

---

## 7. 遗留与后续

- 本修复只覆盖 cc-web 自身的进程生命周期与启动孤儿清理；不包含桌面壳的修改。
- `CCWEB_MAX_CONCURRENT_CLAUDE` 仍然是并发执行数量限制，与新增的 `CCWEB_MAX_PERSISTENT_CLAUDE`（常驻数量上限）相互独立。
- 若任务需要更激进地回收，可调小 `CCWEB_CLAUDE_IDLE_SECS` 或 `CCWEB_MAX_PERSISTENT_CLAUDE`。
