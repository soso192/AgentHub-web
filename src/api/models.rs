use actix_web::{web, HttpResponse, HttpRequest};
use std::collections::HashMap;
use crate::models::{ModelsResponse, ModelInfo, DefaultModel};
use crate::AppState;

/// Get available models, optionally filtered by assistant name.
///
/// Each AI assistant (Claude, Pi, Codex) has its own set of supported models.
/// This endpoint returns the model list for a specific assistant, or the
/// default assistant if no query parameter is provided.
///
/// # Query Parameters
/// - `assistant` (optional): The assistant name to filter by (e.g. "pi", "claude")
///
/// # Examples
/// - `GET /api/models`                → models from the default assistant (Claude)
/// - `GET /api/models?assistant=pi`   → models from the Pi Agent
/// - `GET /api/models?assistant=codex`→ models from Codex
pub async fn get_models(data: web::Data<AppState>, req: HttpRequest) -> HttpResponse {
    // Parse the `assistant` query parameter manually.
    // We avoid pulling in a full query-string crate for this single parameter.
    let assistant_name = req.query_string()
        .split('&')
        .find_map(|p| {
            let mut parts = p.splitn(2, '=');
            if parts.next()? == "assistant" {
                parts.next().map(|v| v.to_string())
            } else {
                None
            }
        });

    // Look up the assistant handle by name, or fall back to the default.
    let handle = {
        let registry = data.registry.read().unwrap();
        match assistant_name {
            Some(ref name) => registry.get_handle(name),
            None => registry.get_default_handle(),
        }
    };
    let handle = match handle {
        Some(h) => h,
        None => return HttpResponse::BadRequest().json(serde_json::json!({"error": "Assistant not found"})),
    };
    let assistant = handle.read().unwrap();

    // Query the assistant for its supported models and default model.
    let models_list = assistant.available_models();
    let default_model_id = assistant.default_model().to_string();
    let provider = assistant.name().to_string();  // e.g. "claude", "pi", "codex"
    
    // Build the response: a HashMap of id→name, a detailed model list,
    // and the default model info.
    let mut models = HashMap::new();
    let model_list: Vec<ModelInfo> = models_list.iter().map(|m| {
        models.insert(m.id.clone(), m.name.clone());
        ModelInfo {
            id: m.id.clone(),
            name: m.name.clone(),
            provider: m.provider.clone(),
        }
    }).collect();

    let response = ModelsResponse {
        models,
        model_list,
        default_model: DefaultModel {
            provider,
            model_id: default_model_id,
        },
    };

    HttpResponse::Ok().json(response)
}

fn claude_runtime_response(
    result: Result<crate::ai::claude_runtime::ClaudeRuntime, crate::ai::claude_runtime::RuntimeError>,
) -> HttpResponse {
    match result {
        Ok(runtime) => HttpResponse::Ok().json(serde_json::json!({
            "success": true,
            "runtime": runtime.diagnostics(),
        })),
        Err(error) => HttpResponse::Ok().json(serde_json::json!({
            "success": false,
            "error": error.diagnostics(),
        })),
    }
}

/// GET /api/claude/runtime
///
/// 返回当前 Claude Code 探测结果（路径、版本、来源、启动方式、Git Bash、模型、
/// 能力、警告）。命中缓存时不会 spawn 子进程。
pub async fn get_claude_runtime(data: web::Data<AppState>) -> HttpResponse {
    let cache = data.claude_runtime.clone();
    let result = tokio::task::spawn_blocking(move || cache.get_or_detect())
        .await
        .unwrap_or_else(|error| {
            Err(crate::ai::claude_runtime::RuntimeError {
                code: "CLAUDE_DETECT_PANIC".to_string(),
                message: format!("Claude Code 探测任务异常：{error}"),
                path: None,
                remediation: "请重试；若持续失败请查看 cc-web 日志".to_string(),
                attempts: Vec::new(),
            })
        });
    claude_runtime_response(result)
}

/// POST /api/claude/runtime/refresh
///
/// 强制重新探测并更新缓存：安装/升级 Claude Code 后调用，不需要重启客户端。
pub async fn refresh_claude_runtime(data: web::Data<AppState>) -> HttpResponse {
    let cache = data.claude_runtime.clone();
    let result = tokio::task::spawn_blocking(move || cache.refresh())
        .await
        .unwrap_or_else(|error| {
            Err(crate::ai::claude_runtime::RuntimeError {
                code: "CLAUDE_DETECT_PANIC".to_string(),
                message: format!("Claude Code 探测任务异常：{error}"),
                path: None,
                remediation: "请重试；若持续失败请查看 cc-web 日志".to_string(),
                attempts: Vec::new(),
            })
        });
    claude_runtime_response(result)
}

/// List all registered assistants with availability status
pub async fn list_assistants(data: web::Data<AppState>) -> HttpResponse {
    let registry = data.registry.read().unwrap();
    let assistants = registry.list_available().await;

    HttpResponse::Ok().json(serde_json::json!({
        "assistants": assistants
    }))
}
