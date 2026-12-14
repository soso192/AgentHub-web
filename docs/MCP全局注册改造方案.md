# MCP 全局注册改造方案（最终版）

> 日期：2026-12-12
> 状态：已实施（macOS 产物仍需 CI 重建；`assets-v1` 的 Windows 产物需重新发布）
> 涉及仓库：
> - **cc-web**：`D:\project\AgentHub-web-shishi-desktop`
> - **桌面壳**：`D:\project\cc-web-desktop`

---

## 0. 目标与已确认决策

| 项 | 决定 |
|---|---|
| MCP 加载方式 | 桌面壳把 3 个 MCP 写入 `~/.claude.json` 顶层 `mcpServers` |
| cc-web 参数注入 | **彻底删除**，包括 `--mcp-config`、`--strict-mcp-config` 及相关代码 |
| 同名冲突 | 直接覆盖整个 server 对象 |
| 同步频率 | 首次注册 + 每次启动按 hash 幂等同步 |
| Rust 兜底 | 不做 |
| CI 门禁 | 不添加 |
| 二进制验收 | **必须做**（旧产物仍含注入逻辑） |

目标 MCP 列表（名称必须保持不变，提示词按名字引用）：

| 名称 | 类型 | 用途 |
|---|---|---|
| `java_compiler_mcp` | stdio | Java 编译、补丁生成/应用、前端构建 |
| `patch_source` | HTTP | 产品（标品）源码检索 |
| `fbip82_graph` | HTTP | FBIP/NCCloud 数据库表关系图谱 |

---

# 第一部分：cc-web 仓库改动

## 1.1 `src/ai/claude.rs`

### 删除字段与初始化

删除 `ClaudeAssistant` 的字段（当前 43-44 行）：

```rust
/// cc-web 自带的 MCP 配置（解析后的绝对路径），None 表示没配 → 不加 --mcp-config
mcp_config_path: Option<String>,
```

删除 `with_runtime_cache()` 中这段（当前 93-102 行）：

```rust
let mcp_config_path = super::mcp_config::resolve_mcp_config()
    .map(|path| path.to_string_lossy().to_string());
if mcp_config_path.is_some() { ... }
```

删除构造体初始化中的 `mcp_config_path,`（当前 108 行）。

### 删除 `mcp_flags()` 方法

删除整个方法（当前 120-145 行），包括 `--strict-mcp-config` 的环境变量判断。

### 删除 5 处调用

| 当前行 | 删除内容 |
|---|---|
| 376 | `args.extend(self.mcp_flags(&runtime));` |
| 785 | `args.extend(self.mcp_flags(&runtime));` |
| 1078 | `let mcp_flags = self.mcp_flags(&runtime);` |
| 1089 | `args.extend(mcp_flags);` |
| 1202 | `let mcp_flags = self.mcp_flags(&runtime);` |
| 1217 | `args.extend(mcp_flags);` |
| 1279 | `let mcp_flags = self.mcp_flags(&runtime);` |
| 1303 | `args.extend(mcp_flags);` |

> 1078/1089、1202/1217、1279/1303 是成对出现的，行号会随删除移动，按内容匹配。

### 更新过期文案

`claude.rs:983` 当前写着“已限制并发会话并启用严格 MCP 配置”，删除 MCP 相关表述，改成只描述并发限制。

## 1.2 `src/ai/mod.rs`

删除：

```rust
pub mod mcp_config;
```

## 1.3 `src/ai/mcp_config.rs`

**整文件删除**，包括内联 `#[cfg(test)]` 测试。

## 1.4 `src/ai/claude_runtime.rs`（彻底删干净）

按“删干净”原则，`strict_mcp_config` 能力位也删除：

| 位置 | 改动 |
|---|---|
| `243-245` | 删除 `pub strict_mcp_config: bool` 字段及注释 |
| `293` | 删除 `"strict_mcp_config": caps.strict_mcp_config,` |
| `923` | 删除 `strict_mcp_config: text.contains("--strict-mcp-config"),` |

删完后 `Capabilities` 里不再有任何 MCP 相关字段。

## 1.5 `src/api/update.rs`

| 位置 | 改动 |
|---|---|
| 文件头 9-15 行注释 | 删除“否则 MCP 静默不加载”的描述 |
| 306 行 | 删除 `rem ---- 5) restart via start.bat (it sets CC_WEB_MCP_CONFIG itself) ----`，改为普通重启注释 |
| 314 行 | 删除 `rem same as start.bat: without it MCP silently will not load` |
| 315 行 | 删除 `set "CC_WEB_MCP_CONFIG=%DIR%mcp-servers.json"` |

## 1.6 源码残留检查（人工确认，不进门禁）

```bash
grep -rn -- "--mcp-config\|--strict-mcp-config" src/
```

预期：**无输出**。

再检查这些符号：

```bash
grep -rn "mcp_flags\|mcp_config_path\|resolve_mcp_config\|mcp_config::\|CC_WEB_MCP_CONFIG\|CC_WEB_USE_CCWEB_MCP\|CC_WEB_STRICT_MCP_CONFIG\|CC_WEB_DISABLE_MCP\|strict_mcp_config" src/
```

预期：**无输出**。

## 1.7 配置与文档

| 文件 | 改动 |
|---|---|
| `mcp-servers.example.json` | 重写 `_comment` / `_comment_paths`：说明这是随包源配置，由桌面壳启动时注册进 `~/.claude.json`；相对路径以 payload/runtime 为基准解析 |
| `docs/开发版使用手册.md:54` | 删除 `mcp-servers.resolved.json`，改为说明 MCP 写入 `~/.claude.json` |
| `docs/实施版使用手册.md:52` | 同上 |

> `mcp-servers.json` 本身继续保留在 payload 中，作为注册用的源文件，不删。

---

# 第二部分：桌面壳仓库改动

文件：`cc-web-desktop/src/main.js`

## 2.1 新增常量

放在 `SKILL_NAMES` 附近：

```js
const CLAUDE_GLOBAL_CONFIG = path.join(os.homedir(), '.claude.json');
const MCP_STATE_FILE = () => path.join(app.getPath('userData'), 'mcp-managed.json');
```

`os`、`path`、`fs` 在 `main.js` 顶部已经引入。

## 2.2 新增工具函数

放在 `installSkills()` 附近：

```js
/* ── MCP 全局注册（替代旧的 --mcp-config 注入）── */

function looksLikePath(value) {
  if (value.startsWith('-')) return false;
  if (value.startsWith('.') || value.includes('/') || value.includes('\\')) return true;
  const name = value.split(/[\\/]/).pop();
  const dot = name.lastIndexOf('.');
  return dot > 0 && dot < name.length - 1;
}

function resolvePathLike(value, base) {
  if (path.isAbsolute(value)) return value;
  if (!looksLikePath(value)) return value;
  return path.resolve(base, value);
}

function resolveServerPaths(server, base) {
  const out = JSON.parse(JSON.stringify(server));
  for (const key of ['command', 'cwd']) {
    if (typeof out[key] === 'string') out[key] = resolvePathLike(out[key], base);
  }
  if (Array.isArray(out.args)) {
    out.args = out.args.map((arg) =>
      typeof arg === 'string' ? resolvePathLike(arg, base) : arg
    );
  }
  return out;
}

function stableStringify(value) {
  if (value === null || typeof value !== 'object') return JSON.stringify(value);
  if (Array.isArray(value)) return `[${value.map(stableStringify).join(',')}]`;
  const keys = Object.keys(value).sort();
  return `{${keys.map((k) => `${JSON.stringify(k)}:${stableStringify(value[k])}`).join(',')}}`;
}

function readJsonSafe(file) {
  try { return JSON.parse(fs.readFileSync(file, 'utf8')); } catch { return null; }
}

function backupOnce(file) {
  const bak = `${file}.ccweb-backup`;
  try {
    if (fs.existsSync(file) && !fs.existsSync(bak)) {
      fs.copyFileSync(file, bak);
      log(`mcp: 已备份 ${file} → ${bak}`);
    }
  } catch (error) {
    log(`mcp: 备份失败（继续）: ${error.message}`);
  }
}

function atomicWriteJson(file, value) {
  const tmp = `${file}.ccweb-tmp`;
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(tmp, `${JSON.stringify(value, null, 2)}\n`);
  let lastError;
  for (let attempt = 1; attempt <= 6; attempt += 1) {
    try {
      fs.renameSync(tmp, file);
      return;
    } catch (error) {
      lastError = error;
      sleepSync(200 * attempt); // Windows 文件占用时退避重试
    }
  }
  try { fs.rmSync(tmp, { force: true }); } catch { /* ignore */ }
  throw lastError;
}
```

## 2.3 新增注册主函数

```js
function installMcpServers(payload) {
  try {
    const src = path.join(payload, 'mcp-servers.json');
    if (!fs.existsSync(src)) {
      log('mcp: 随包 mcp-servers.json 不存在，跳过');
      return;
    }

    const doc = JSON.parse(fs.readFileSync(src, 'utf8'));
    const servers = doc && doc.mcpServers;
    if (!servers || !Object.keys(servers).length) {
      log('mcp: mcpServers 为空，跳过');
      return;
    }

    // 1) 相对路径解析成绝对路径
    const desired = {};
    for (const [name, server] of Object.entries(servers)) {
      desired[name] = resolveServerPaths(server, payload);
    }
    const names = Object.keys(desired).sort();
    const bundleHash = require('crypto')
      .createHash('sha256')
      .update(stableStringify(desired))
      .digest('hex');

    // 2) 读状态与全局配置
    const state = readJsonSafe(MCP_STATE_FILE()) || {};
    const cfg = fs.existsSync(CLAUDE_GLOBAL_CONFIG)
      ? readJsonSafe(CLAUDE_GLOBAL_CONFIG)
      : {};
    if (!cfg || typeof cfg !== 'object') {
      log(`mcp: 解析 ${CLAUDE_GLOBAL_CONFIG} 失败，跳过`);
      return;
    }
    cfg.mcpServers = cfg.mcpServers || {};

    // 3) 幂等：hash 未变且条目都在 → 不碰文件
    const allPresent = names.every((n) => cfg.mcpServers[n]);
    if (state.schemaVersion === 1 && state.bundleHash === bundleHash && allPresent) {
      log(`mcp: 已是最新（${names.length} 个，hash 未变），跳过`);
      return;
    }

    // 4) 直接覆盖随包同名 server，其它 server 保留
    let changed = false;
    for (const name of names) {
      if (stableStringify(cfg.mcpServers[name]) !== stableStringify(desired[name])) {
        cfg.mcpServers[name] = desired[name];
        changed = true;
      }
    }

    // 5) 落盘
    if (changed) {
      backupOnce(CLAUDE_GLOBAL_CONFIG);
      atomicWriteJson(CLAUDE_GLOBAL_CONFIG, cfg);
      log(`mcp: 已注册/更新 ${names.length} 个 server → ${CLAUDE_GLOBAL_CONFIG}`);
    } else {
      log('mcp: 全局配置已包含最新内容，仅更新状态');
    }

    atomicWriteJson(MCP_STATE_FILE(), {
      schemaVersion: 1,
      bundleHash,
      names,
      target: CLAUDE_GLOBAL_CONFIG,
      updatedAt: new Date().toISOString(),
    });
  } catch (error) {
    log(`mcp: 注册失败（不影响启动）: ${error.message}`);
  }
}
```

## 2.4 接入 `boot()`

当前 `boot()`（约 1335 行）：

```js
runtimeDir = resolveRuntimeDir();
...
installSkills(runtimeDir);
```

改为：

```js
installSkills(runtimeDir);
installMcpServers(runtimeDir);   // ← 新增
```

位置必须在 `spawnServer(runtimeDir)` 之前。这样：

- 首次启动：完成注册后再起 cc-web；
- 已有实例：壳仍会执行注册。

## 2.5 删除旧的 env 注入

`spawnServer()` 中（当前 332-336 行）：

```js
const mcpConfig = path.join(payload, 'mcp-servers.json');
const env = {
  ...process.env,
  CC_WEB_MCP_CONFIG: mcpConfig,
  CC_WEB_SHELL: '1',
};
```

改为：

```js
const env = {
  ...process.env,
  CC_WEB_SHELL: '1',
};
```

同步更新文件头注释（当前第 10 行）里关于 `CC_WEB_MCP_CONFIG` 的说明。

## 2.6 桌面壳文档

`cc-web-desktop/README.md`：

- 删除第 417 行 `CC_WEB_MCP_CONFIG` 环境变量说明；
- 新增说明：启动时把 `runtime/mcp-servers.json` 注册到 `~/.claude.json` 的 `mcpServers`，同名覆盖，写前备份为 `~/.claude.json.ccweb-backup`。

---

# 第三部分：运行时行为定义

## 3.1 首次注册

- 判断依据：`<userData>/mcp-managed.json` 不存在。
- 行为：解析随包配置 → 覆盖写入 `~/.claude.json` → 写状态文件。

## 3.2 每次启动幂等

- 计算解析后配置的 SHA-256（键排序，保证稳定）。
- 若 `state.bundleHash === 当前 hash` 且 3 个名字都在 `~/.claude.json` → **不读改写全局文件**。
- 否则执行覆盖合并；deep-equal 无变化时只更新状态文件。

## 3.3 同名覆盖

- 随包同名 server **整体替换**。
- 不删除用户自己添加的其它 server。
- 副作用：用户手工加在 `patch_source.headers` 里的 token 会在注册/更新时被清掉。私有部署应把 token 写进随包 `mcp-servers.json`。

## 3.4 状态文件

`<userData>/mcp-managed.json`：

```json
{
  "schemaVersion": 1,
  "bundleHash": "…",
  "names": ["fbip82_graph", "java_compiler_mcp", "patch_source"],
  "target": "C:\\Users\\<user>\\.claude.json",
  "updatedAt": "2026-12-12T…"
}
```

## 3.5 失败处理

- `mcp-servers.json` 不存在 / JSON 坏 / `~/.claude.json` 解析失败 / 写盘失败：**只记日志，不阻断启动**。
- 写盘使用临时文件 + rename，Windows 占用时重试 6 次。

---

# 第四部分：二进制重建与验收（重点）

## 4.1 为什么必须重建

源码删干净后，仓库里已有的旧二进制仍包含 `--mcp-config` 逻辑：

```text
AgentHub-web-shishi-desktop/
  cc-web-dev.exe
  cc-web-implCon.exe
  cc-web-macos-dev
  cc-web-macos-implCon
  target/release/cc-web.exe
cc-web-desktop/
  payload/cc-web.exe
  ci-assets/cc-web-dev-macos-x64 / arm64
  ci-assets/cc-web-implCon-macos-x64 / arm64
```

而且**旧 cc-web 即使不设 `CC_WEB_MCP_CONFIG` 也会注入**：旧 `source_path()` 会回退读取 `%APPDATA%\CC-Web-Dev\runtime\mcp-servers.json`。

所以必须：**新壳 + 新 cc-web 同版本发布**。

## 4.2 本地构建

```bash
cd D:/project/AgentHub-web-shishi-desktop

# 开发版
cargo build --release
cp target/release/cc-web.exe cc-web-dev.exe

# 实施版
cargo build --release --features implCon
cp target/release/cc-web.exe cc-web-implCon.exe
```

macOS 两个产物在 CI 上构建：

```bash
cargo build --release --target aarch64-apple-darwin
cargo build --release --target x86_64-apple-darwin
cargo build --release --features implCon --target aarch64-apple-darwin
cargo build --release --features implCon --target x86_64-apple-darwin
```

## 4.3 需要替换 / 重新发布的产物

| 产物 | 处理 |
|---|---|
| `cc-web-dev.exe` | 用新构建替换 |
| `cc-web-implCon.exe` | 用新构建替换 |
| `cc-web-macos-dev`、`cc-web-macos-implCon` | 用新构建替换 |
| `target/release/cc-web.exe` | 重新构建即可 |
| `cc-web-desktop/payload/cc-web.exe` | 由新壳打包流程覆盖，不要手复用旧文件 |
| `cc-web-desktop/ci-assets/cc-web-*-macos-*` | 用新构建替换 |
| Release `assets-v1` 中的 `cc-web-dev-win-x64.exe`、`cc-web-implCon-win-x64.exe` | 重新上传 |

桌面壳 CI（`build-desktop.yml`）是从 `assets-v1` 下载 Windows 二进制，所以**必须先把新的 Windows 产物发布到该 release**，否则打出来的安装包还是旧的。

## 4.4 二进制验收命令

构建后逐个检查：

```bash
# 期望输出 0
grep -a -o -- "--mcp-config" cc-web-dev.exe | wc -l
grep -a -o -- "--strict-mcp-config" cc-web-dev.exe | wc -l
grep -a -o -- "--mcp-config" cc-web-implCon.exe | wc -l
grep -a -o -- "--strict-mcp-config" cc-web-implCon.exe | wc -l
```

macOS 产物：

```bash
grep -a -o -- "--mcp-config" cc-web-macos-dev | wc -l
grep -a -o -- "--mcp-config" cc-web-macos-implCon | wc -l
```

安装包里的 `cc-web.exe` 也检查一次。

## 4.5 运行时验收

1. 启动桌面壳，起一个聊天。
2. 查看 claude 进程命令行：

```powershell
Get-CimInstance Win32_Process |
  Where-Object { $_.Name -like 'claude*' } |
  Select-Object -ExpandProperty CommandLine
```

预期：**没有** `--mcp-config` / `--strict-mcp-config`。

3. 检查全局配置：

```bash
cat ~/.claude.json | python -c "import json,sys; print(json.dumps(json.load(sys.stdin).get('mcpServers',{}),ensure_ascii=False,indent=2))"
```

预期：3 个 server，`java_compiler_mcp.command` 是绝对路径。

4. 检查 CLI 能识别：

```bash
claude mcp list
```

预期：3 个 server 均可见。

5. 检查不再生成 resolved 文件：

```bash
rm -f ~/.cc-web-dev/mcp-servers.resolved.json
# 重启壳后确认文件未重新出现
```

## 4.6 全局注册验收

| 场景 | 预期 |
|---|---|
| 删除 `mcp-managed.json` 后首次启动 | `~/.claude.json` 写入 3 个 server，日志“已注册/更新 3 个” |
| 第二次启动 | 日志“hash 未变，跳过”，`~/.claude.json` mtime 不变 |
| 手工加 `my_mcp` 后启动 | `my_mcp` 保留 |
| 修改 runtime `mcp-servers.json` 后启动 | 3 个条目更新，`my_mcp` 保留 |
| 手工删掉 `patch_source` 后启动 | 3 个条目重新注册 |
| 安装目录变化后启动 | 绝对路径更新（hash 变化） |

---

# 第五部分：风险与已知行为

| 项 | 说明 |
|---|---|
| 全局常驻 | 机器上所有 Claude Code 会话都会加载这 3 个 MCP；stdio 的 `java_compiler_mcp.exe` 按会话拉起 |
| 直接覆盖 | 用户手工加的 `headers`/`env` 会被清掉 |
| 双版本 | Dev / ImplCon 共用 `~/.claude.json`，后启动的版本覆盖同名 server |
| 并发写 | Claude 会话可能同时写 `~/.claude.json`；rename 重试 + 备份兜底，仍有极低概率丢并发修改 |
| 直接跑 exe | 不经桌面壳不会注册（本方案明确不做兜底） |
| 项目 `.mcp.json` | 去掉参数后 Claude Code 仍会自动加载项目级 MCP；这不是参数注入，无法也不应屏蔽 |
| 格式变化 | `JSON.stringify(..., 2)` 会重排 `~/.claude.json` 格式，首次写入前已备份 |

---

# 第六部分：实施顺序

1. **cc-web**：删除 `claude.rs` 注入代码 → 删 `mcp_config.rs` → 删 `mod.rs` 声明 → 删 `claude_runtime.rs` 能力位 → 改 `update.rs`。
2. **cc-web**：更新 `mcp-servers.example.json` 与两份使用手册。
3. **桌面壳**：新增 `installMcpServers` 及工具函数 → 接入 `boot()` → 删 `CC_WEB_MCP_CONFIG` → 改 README。
4. **编译验证**：开发版、实施版各构建一次，确保无编译错误、源码 grep 零命中。
5. **重建产物**：替换本地 exe、macOS 产物，重新发布 `assets-v1` 的 Windows 产物。
6. **桌面壳打包**：重新生成安装包，确认安装包内 cc-web 二进制已无 MCP 参数。
7. **按第四部分验收**。

---

# 实施记录（2026-12-12）

## 已完成

- **cc-web 源码**
  - `src/ai/claude.rs`：删除 `mcp_config_path` 字段、`mcp_flags()`、5 处调用；更新 OOM 文案。
  - `src/ai/mcp_config.rs`：整文件删除。
  - `src/ai/mod.rs`：移除 `pub mod mcp_config;`。
  - `src/ai/claude_runtime.rs`：移除 `strict_mcp_config` 字段、序列化与探测。
  - `src/api/update.rs`：重启脚本不再设置 `CC_WEB_MCP_CONFIG`。
  - `src/main.rs`：补齐测试 `AppState` 初始化里缺失的 `claude_slots`（原有编译问题）。
  - `mcp-servers.example.json`、开发版/实施版手册、部署手册、实现方案文档：改为全局注册口径。
- **桌面壳**
  - `src/main.js`：新增 `installMcpServers()`、路径解析、hash、备份、原子写工具；`boot()` 中接入；`spawnServer()` 不再注入 `CC_WEB_MCP_CONFIG`。
  - `README.md`：新增“注册方式”说明，删除旧环境变量说明。
- **二进制**
  - `cc-web-dev.exe`、`cc-web-implCon.exe`：已用新源码重建。
  - `cc-web-desktop/payload/cc-web.exe`：已替换为新的开发版二进制。
  - 二进制检查：两个 Windows 产物中 `--mcp-config` / `--strict-mcp-config` 均 0 命中。
- **验证**
  - `cargo check`、`cargo check --features implCon` 通过。
  - `cargo test --no-run` 通过。
  - 隔离测试 `installMcpServers()`：首次注册、绝对路径解析、用户条目保留、二次启动不写盘、配置变更同步、删除后重新注册均通过。
  - 源码残留检查：`src/` 内 `--mcp-config`、`--strict-mcp-config`、`mcp_flags`、`strict_mcp_config` 等均无命中。

## 待完成

- macOS 四个产物（dev/implCon × x64/arm64）需在 CI 重建，并替换 `cc-web-desktop/ci-assets/cc-web-*-macos-*`。
- Release `assets-v1` 中的 Windows 产物需重新上传，桌面壳 CI 才能打进新二进制。
- 实际启动桌面壳，按第四部分做一次端到端验收。
