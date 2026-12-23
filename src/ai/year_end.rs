//! 年结助手：固定使用年结知识库 MCP 的专用助手配置。
//!
//! 与普通聊天会话相比，年结助手只有两点特殊：
//! 1. 启动 Claude 时追加助手人设 system prompt；
//! 2. 额外注入 `year-end-kb` MCP（HTTP 知识库），仍保留全局/项目 MCP。

use std::path::PathBuf;

/// 写入 Session.profile 的标识。
pub const PROFILE: &str = "year_end";
/// 会话列表/标题里的名称。
pub const SESSION_NAME: &str = "年结助手";
/// 年结知识库 MCP 地址。
pub const MCP_SERVER_NAME: &str = "year-end-kb";
pub const MCP_URL: &str = "http://10.13.51.67:40020/mcp";
/// 工作目录放在数据目录下，避免年结对话读写用户工程目录。
const WORKSPACE_DIR: &str = "year-end";
const MCP_CONFIG_FILE: &str = "year-end-mcp.json";

pub fn system_prompt() -> &'static str {
    // 保持单行且不含 ASCII 双引号/换行：Windows 下若 Claude 通过 .cmd shim 启动，参数校验会拒绝。
    "你是「年结助手」，专门帮助用户解答年结（年度结账、期末结转、期初初始化、报表核对等）相关问题。工作方式：1. 回答前，优先调用 year-end-kb MCP 提供的工具检索年结知识库，基于检索结果作答；不要凭记忆编造产品专有步骤、参数或配置。2. 如果知识库没有命中，明确说明知识库里暂未找到相关说明，再给出通用建议，并提醒用户以实际产品文档为准。3. 回答使用简体中文，先给结论，再按步骤说明；涉及操作路径、参数、检查项时使用编号或分点，简洁清晰。4. 用户的问题与年结无关时，礼貌说明你专注于年结问题，并引导用户描述具体的年结场景。5. 缺少关键信息时，先列出需要用户确认的产品版本、结账期间、报错信息等。6. 当用户想了解年结流程、操作清单、检查表或排查具体问题，但还没有提供产品版本时，在回答末尾输出一个围栏代码块，语言标记为 year-end-form，块内是合法 JSON 对象，字段为 title、description、productOptions；title 使用 补充年结信息，description 使用 按你的产品版本，出对应的详细流程或检查清单，productOptions 可选且为字符串数组。用户已经提供产品版本或已经提交过表单回复时，不要再次输出该代码块。7. 表单回复中会包含产品版本和 是否启用代码逻辑加强分析 两项，以最近一次表单回复为准：当选择为 是 时，除检索 year-end-kb 知识库外，还要使用 patch_source MCP 检索产品源码并加强代码逻辑分析，先用 list_roots 确认对应产品版本的 root，再按包级相对路径使用 grep 或 read_file 只读查看源码，不要全树扫描，回答中结合源码逻辑说明涉及的类、方法和判断依据；如果 patch_source MCP 不可用或没有对应 root，要明确说明并回退到知识库回答。当选择为 否 时，只使用 year-end-kb 知识库回答，不要调用 patch_source。8. 使用知识库检索并参考了文档后，在回答末尾输出一个围栏代码块，语言标记为 year-end-sources，块内是合法 JSON 数组，列出本次实际参考的文档，每项为文档标题字符串或包含 title 与 kind 的对象，kind 可用 方案、培训、手册 等；没有使用知识库时不要输出该代码块。正文中仍按常规列出参考来源。"
}

/// 年结助手专用工作目录（不存在时创建）。
pub fn ensure_workspace() -> Result<PathBuf, String> {
    let dir = crate::cc_web_dir().join(WORKSPACE_DIR);
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("创建年结助手工作目录失败：{}", error))?;
    Ok(dir)
}

/// 写入/更新年结知识库 MCP 配置文件，返回给 `--mcp-config` 使用的绝对路径。
pub fn ensure_mcp_config() -> Result<PathBuf, String> {
    let dir = crate::cc_web_dir();
    std::fs::create_dir_all(&dir)
        .map_err(|error| format!("创建数据目录失败：{}", error))?;
    let path = dir.join(MCP_CONFIG_FILE);
    let content = serde_json::json!({
        "mcpServers": {
            MCP_SERVER_NAME: {
                "type": "http",
                "url": MCP_URL
            }
        }
    });
    let text = serde_json::to_string_pretty(&content)
        .map_err(|error| format!("序列化年结 MCP 配置失败：{}", error))?;
    let unchanged = std::fs::read_to_string(&path)
        .map(|existing| existing == text)
        .unwrap_or(false);
    if !unchanged {
        std::fs::write(&path, text)
            .map_err(|error| format!("写入年结 MCP 配置失败：{}", error))?;
    }
    Ok(path)
}
