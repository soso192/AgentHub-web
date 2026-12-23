use serde::{Deserialize, Serialize};
use chrono::{DateTime, Utc};

fn is_false(b: &bool) -> bool { !b }

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub id: String,
    pub assistant: String,
    pub cwd: String,
    pub model: String,
    pub messages: Vec<Message>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// Context from previous assistant, injected into first message after switch
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history_context: Option<String>,
    /// 用户自定义的会话名称（左侧会话列表显示用）；None 时显示 firstMessage
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Agent's native session ID for session continuity (Claude --resume / Pi --session)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_session_id: Option<String>,
    /// Flag: history context was already sent to the new assistant via stream_session during switch.
    /// When true, start_prompt should NOT prepend auto_history on the first user message.
    #[serde(default, skip_serializing_if = "is_false")]
    pub history_already_sent: bool,
    /// 导入会话的产物目录（打开产物所在位置用）；普通任务仍按 node_run/workflow 推导。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_dir: Option<String>,
    /// 专用助手画像（如 year_end 年结助手）；普通会话为空。
    /// 决定启动 Claude 时是否附加专用 system prompt / MCP 配置。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub role: String,
    pub content: String,
    pub timestamp: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_blocks: Option<Vec<ContentBlock>>,
    /// Which assistant generated this message (for correct labeling after switching)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assistant: Option<String>,
    /// 用户消息在界面上展示的短文本（表单问题描述）；content 仍保存完整提示词。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_content: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ContentBlock {
    #[serde(rename = "text")]
    Text { text: String },
    #[serde(rename = "thinking")]
    Thinking { thinking: String },
    #[serde(rename = "tool_use")]
    ToolUse { id: String, name: String, input: serde_json::Value },
    #[serde(rename = "tool_result")]
    ToolResult { tool_use_id: String, content: String },
}

#[derive(Debug, Deserialize)]
pub struct NewSessionRequest {
    pub cwd: String,
    pub message: Option<String>,
    pub model: Option<String>,
    pub assistant: Option<String>,
    /// Native agent session id (e.g. Claude's session_id) to resume on the first message.
    #[serde(default)]
    pub resume_session_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct StartPromptRequest {
    pub message: String,
    /// 仅用于聊天页展示；没有时前端退回显示 content。
    #[serde(default)]
    pub display_content: Option<String>,
    /// 前端生成的幂等键；网络重试/重复提交时后端只执行一次。
    #[serde(default)]
    pub client_request_id: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct CommandRequest {
    #[serde(rename = "type")]
    pub cmd_type: String,
    pub message: Option<String>,
    pub model: Option<String>,
    #[serde(default)]
    pub content_blocks: Option<Vec<ContentBlock>>,
}

#[derive(Debug, Deserialize)]
pub struct SwitchAssistantRequest {
    pub assistant: String,
    pub model: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ModelsResponse {
    pub models: std::collections::HashMap<String, String>,
    pub model_list: Vec<ModelInfo>,
    pub default_model: DefaultModel,
}

#[derive(Debug, Serialize)]
pub struct ModelInfo {
    pub id: String,
    pub name: String,
    pub provider: String,
}

#[derive(Debug, Serialize)]
pub struct DefaultModel {
    pub provider: String,
    pub model_id: String,
}
