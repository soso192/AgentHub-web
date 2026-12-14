//! 代码审查节点的本机运行记录（`~/.cc-web-dev/code_reviews.json`）。
//!
//! 与 `api::node_runs` 一样，审查记录整体以 JSON 对象保存，后端不解释业务字段；
//! 唯一的例外是导出 Excel 时读取固定字段（见 `xlsx.rs`）。
//!
//! 审查本身跑在普通聊天会话里：本模块只负责记录、预览、提交列表和报告导出，
//! 会话的创建/发送/中止/落盘仍复用 `api::agent` 与 `api::sessions`。

pub mod handlers;
pub mod xlsx;

pub use handlers::*;

use serde_json::{json, Value};

/// 覆盖率统一成 0..1。
///
/// 不同模型/历史记录里可能是 `0.95`、`95`、`100`、`"95%"`；直接 `* 100` 会得到
/// 9500%/10000%。这里统一归一化，无法解析时返回 `None`。
pub fn normalize_coverage(value: &Value) -> Option<f64> {
    let raw = if let Some(number) = value.as_f64() {
        number
    } else if let Some(text) = value.as_str() {
        let text = text.trim().trim_end_matches('%').trim();
        if text.is_empty() {
            return None;
        }
        text.parse::<f64>().ok()?
    } else {
        return None;
    };
    if !raw.is_finite() {
        return None;
    }
    let ratio = if raw > 1.0 { raw / 100.0 } else { raw };
    Some(ratio.clamp(0.0, 1.0))
}

/// 规范化 `run.summary.coverage_rate`；缺失时用已审查/文件总数推导。
pub fn normalize_summary_coverage(run: &mut Value) {
    let Some(summary) = run.get_mut("summary").and_then(Value::as_object_mut) else {
        return;
    };
    let mut ratio = summary.get("coverage_rate").and_then(normalize_coverage);
    if ratio.is_none() {
        let total = summary
            .get("total_files")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        let reviewed = summary
            .get("reviewed_files")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        if total > 0.0 {
            ratio = Some((reviewed / total).clamp(0.0, 1.0));
        }
    }
    if let Some(ratio) = ratio {
        summary.insert("coverage_rate".to_string(), json!(ratio));
    }
}
