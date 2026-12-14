//! 代码审查结果导出为 Excel（.xlsx）。
//!
//! 输入是 `code_reviews.json` 里的一条审查记录（前端定义的 JSON 结构）。
//! 输出两张表：审查概要、问题清单。执行信息、行为影响、未覆盖文件不再导出。

use rust_xlsxwriter::{Color, Format, FormatAlign, FormatBorder, Workbook};
use serde_json::Value;

const NAVY: Color = Color::RGB(0x1F4E78);
const GREY: Color = Color::RGB(0xF2F2F2);
const WHITE: Color = Color::White;

fn s<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn num(value: &Value, key: &str) -> f64 {
    value.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

fn path_num(value: &Value, path: &[&str]) -> f64 {
    let mut current = value;
    for key in path {
        current = match current.get(*key) {
            Some(next) => next,
            None => return 0.0,
        };
    }
    current.as_f64().unwrap_or(0.0)
}

fn arr<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value
        .get(key)
        .and_then(Value::as_array)
        .map(|items| items.as_slice())
        .unwrap_or(&[])
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push_str("…");
    out
}

fn severity_cn(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "critical" | "严重" => "严重",
        "high" | "高" => "高",
        "low" | "低" => "低",
        _ => "中",
    }
}

fn severity_fill(level: &str) -> Color {
    match level {
        "严重" => Color::RGB(0xFFC7CE),
        "高" => Color::RGB(0xFFD9A0),
        "低" => Color::RGB(0xE2EFDA),
        _ => Color::RGB(0xFFF2CC),
    }
}

fn severity_font_color(level: &str) -> Color {
    match level {
        "严重" => Color::RGB(0x9C0006),
        "高" => Color::RGB(0x9C5700),
        "低" => Color::RGB(0x375623),
        _ => Color::RGB(0x7F6000),
    }
}

fn base_formats() -> (Format, Format, Format, Format, Format, Format) {
    let title = Format::new()
        .set_bold()
        .set_font_size(18.0)
        .set_font_color(WHITE)
        .set_background_color(NAVY)
        .set_align(FormatAlign::Left)
        .set_indent(1);
    let subtitle = Format::new()
        .set_font_size(10.0)
        .set_font_color(Color::RGB(0x595959))
        .set_align(FormatAlign::Left)
        .set_indent(1);
    let section = Format::new()
        .set_bold()
        .set_font_size(11.0)
        .set_font_color(NAVY);
    let label = Format::new()
        .set_bold()
        .set_font_size(10.0)
        .set_background_color(GREY)
        .set_border(FormatBorder::Thin)
        .set_align(FormatAlign::Left)
        .set_indent(1);
    let value = Format::new()
        .set_font_size(10.0)
        .set_border(FormatBorder::Thin)
        .set_align(FormatAlign::Left)
        .set_text_wrap()
        .set_indent(1);
    let header = Format::new()
        .set_bold()
        .set_font_size(10.0)
        .set_font_color(WHITE)
        .set_background_color(NAVY)
        .set_border(FormatBorder::Thin)
        .set_align(FormatAlign::Center)
        .set_text_wrap();
    (title, subtitle, section, label, value, header)
}

fn body_format() -> Format {
    Format::new()
        .set_font_size(10.0)
        .set_border(FormatBorder::Thin)
        .set_align(FormatAlign::Left)
        .set_text_wrap()
}

fn center_format() -> Format {
    Format::new()
        .set_font_size(10.0)
        .set_border(FormatBorder::Thin)
        .set_align(FormatAlign::Center)
        .set_text_wrap()
}

fn widths(ws: &mut rust_xlsxwriter::Worksheet, values: &[f64]) -> Result<(), String> {
    for (index, width) in values.iter().enumerate() {
        ws.set_column_width(index as u16, *width)
            .map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn title_block(
    ws: &mut rust_xlsxwriter::Worksheet,
    title: &str,
    subtitle: &str,
    last_col: u16,
) -> Result<(), String> {
    let (title_fmt, subtitle_fmt, ..) = base_formats();
    ws.merge_range(0, 0, 0, last_col, title, &title_fmt)
        .map_err(|e| e.to_string())?;
    ws.set_row_height(0, 38.0).map_err(|e| e.to_string())?;
    ws.merge_range(1, 0, 1, last_col, subtitle, &subtitle_fmt)
        .map_err(|e| e.to_string())?;
    ws.set_row_height(1, 20.0).map_err(|e| e.to_string())?;
    Ok(())
}

fn kv_row(
    ws: &mut rust_xlsxwriter::Worksheet,
    row: u32,
    pairs: &[(&str, String)],
) -> Result<(), String> {
    let (_, _, _, label_fmt, value_fmt, _) = base_formats();
    let mut col: u16 = 0;
    for (label, value) in pairs {
        ws.write_string_with_format(row, col, *label, &label_fmt)
            .map_err(|e| e.to_string())?;
        ws.write_string_with_format(row, col + 1, clip(value, 32000), &value_fmt)
            .map_err(|e| e.to_string())?;
        col += 2;
    }
    ws.set_row_height(row, 24.0).map_err(|e| e.to_string())?;
    Ok(())
}

pub fn build(run: &Value) -> Result<Vec<u8>, String> {
    let mut workbook = Workbook::new();
    overview(&mut workbook, run)?;
    issues(&mut workbook, run)?;
    workbook.save_to_buffer().map_err(|e| e.to_string())
}

fn overview(workbook: &mut Workbook, run: &Value) -> Result<(), String> {
    let ws = workbook.add_worksheet();
    ws.set_name("审查概要").map_err(|e| e.to_string())?;
    let _ = ws.set_tab_color(NAVY);
    widths(ws, &[16.0, 26.0, 16.0, 26.0, 16.0, 26.0])?;
    title_block(
        ws,
        "代码审查报告",
        "智能开发平台 · 代码审查节点",
        5,
    )?;
    let (_, _, section_fmt, _, _, _) = base_formats();
    ws.merge_range(3, 0, 3, 5, "一、审查对象", &section_fmt)
        .map_err(|e| e.to_string())?;
    let target_type = match s(run, "target_type") {
        "workspace" => "工作区改动",
        "commit" => "单次提交",
        "commits" => "多次提交",
        "range" => "提交范围",
        "directory" => "目录",
        "patch" => "补丁包",
        other => other,
    };
    let range = {
        let from = s(run, "from_ref");
        let to = s(run, "to_ref");
        if !from.is_empty() || !to.is_empty() {
            format!("{from}..{to}")
        } else {
            s(run, "commit").to_string()
        }
    };
    kv_row(
        ws,
        4,
        &[
            ("工程名称", s(run, "project_name").to_string()),
            ("产品/版本", format!("{} {}", s(run, "product"), s(run, "version")).trim().to_string()),
        ],
    )?;
    kv_row(
        ws,
        5,
        &[
            ("审查对象", target_type.to_string()),
            ("范围/提交", range),
        ],
    )?;
    kv_row(
        ws,
        6,
        &[
            ("审查时间", s(run, "created_at").to_string()),
            ("发起人", s(run, "created_by").to_string()),
        ],
    )?;
    kv_row(
        ws,
        7,
        &[("会话标识", s(run, "session_name").to_string())],
    )?;

    ws.merge_range(9, 0, 9, 5, "二、审查结论", &section_fmt)
        .map_err(|e| e.to_string())?;
    let (_, _, _, _, value_fmt, header_fmt) = base_formats();
    let comments = arr(run, "comments").len();
    let total_files = path_num(run, &["summary", "total_files"]);
    let reviewed = path_num(run, &["summary", "reviewed_files"]);
    let skipped = path_num(run, &["summary", "skipped_files"]);
    // 兼容 0.95 / 95 / 100 / "95%"；统一成 0..1 后再乘 100。
    let coverage = run
        .get("summary")
        .and_then(|summary| summary.get("coverage_rate"))
        .and_then(crate::api::code_review::normalize_coverage)
        .or_else(|| {
            let total = path_num(run, &["summary", "total_files"]);
            let reviewed = path_num(run, &["summary", "reviewed_files"]);
            if total > 0.0 {
                Some((reviewed / total).clamp(0.0, 1.0))
            } else {
                None
            }
        })
        .unwrap_or(0.0);
    let headers = ["文件总数", "已审查", "未覆盖", "覆盖率", "问题总数", "结论"];
    for (index, header) in headers.iter().enumerate() {
        ws.write_string_with_format(10, index as u16, *header, &header_fmt)
            .map_err(|e| e.to_string())?;
    }
    let values = [
        total_files,
        reviewed,
        skipped,
        coverage * 100.0,
        comments as f64,
        path_num(run, &["summary", "score"]),
    ];
    for (index, value) in values.iter().enumerate() {
        if index == 3 {
            // 覆盖率单独写百分比文本，避免先写数字又被覆盖。
            continue;
        }
        let cell = if index == 5 {
            ws.write_string_with_format(
                11,
                index as u16,
                if *value > 0.0 { "" } else { "" },
                &value_fmt,
            )
        } else {
            ws.write_number_with_format(11, index as u16, *value, &value_fmt)
        };
        cell.map_err(|e| e.to_string())?;
    }
    // 覆盖率单独格式化成百分比文本，避免读者误读成 1。
    ws.write_string_with_format(
        11,
        3,
        format!("{:.1}%", coverage * 100.0),
        &value_fmt,
    )
    .map_err(|e| e.to_string())?;
    let conclusion = s(run, "conclusion");
    let conclusion = if conclusion.is_empty() {
        if comments == 0 {
            "未发现需要报告的问题".to_string()
        } else {
            format!("发现 {comments} 条问题，请结合问题清单复核")
        }
    } else {
        conclusion.to_string()
    };
    ws.write_string_with_format(11, 5, clip(&conclusion, 100), &value_fmt)
        .map_err(|e| e.to_string())?;

    ws.merge_range(13, 0, 13, 5, "三、问题级别分布", &section_fmt)
        .map_err(|e| e.to_string())?;
    let counts = run
        .get("summary")
        .and_then(|v| v.get("counts"))
        .unwrap_or(&Value::Null);
    for (index, (label, key)) in [
        ("严重", "critical"),
        ("高", "high"),
        ("中", "medium"),
        ("低", "low"),
    ]
    .iter()
    .enumerate()
    {
        let fmt = Format::new()
            .set_bold()
            .set_font_size(10.0)
            .set_background_color(severity_fill(label))
            .set_font_color(severity_font_color(label))
            .set_border(FormatBorder::Thin)
            .set_align(FormatAlign::Center);
        ws.write_string_with_format(14, index as u16, *label, &fmt)
            .map_err(|e| e.to_string())?;
        ws.write_number_with_format(
            15,
            index as u16,
            path_num(counts, &[key]),
            &center_format(),
        )
        .map_err(|e| e.to_string())?;
    }

    ws.merge_range(17, 0, 17, 5, "四、总体说明", &section_fmt)
        .map_err(|e| e.to_string())?;
    ws.merge_range(18, 0, 20, 5, &clip(&conclusion, 2000), &value_fmt)
        .map_err(|e| e.to_string())?;

    let note_fmt = Format::new()
        .set_font_size(9.0)
        .set_font_color(Color::RGB(0x808080))
        .set_align(FormatAlign::Left)
        .set_text_wrap()
        .set_indent(1);
    ws.merge_range(
        22,
        0,
        22,
        5,
        "本工作簿由代码审查节点自动生成，问题清单见下一张工作表。",
        &note_fmt,
    )
    .map_err(|e| e.to_string())?;
    Ok(())
}

fn scan_date(run: &Value) -> String {
    let raw = if !s(run, "finished_at").is_empty() {
        s(run, "finished_at")
    } else {
        s(run, "created_at")
    };
    raw.chars().take(10).collect()
}

fn commit_author(run: &Value, comment: &Value) -> String {
    if let Some(author) = comment.get("author").and_then(Value::as_str) {
        if !author.trim().is_empty() {
            return author.trim().to_string();
        }
    }
    let commit_hash = s(comment, "commit");
    if !commit_hash.is_empty() {
        for commit in arr(run, "commits") {
            let hash = s(commit, "hash");
            let short = s(commit, "short");
            if hash == commit_hash || short == commit_hash || hash.starts_with(commit_hash) {
                let author = s(commit, "author");
                if !author.trim().is_empty() {
                    return author.to_string();
                }
            }
        }
    }
    "—".to_string()
}

fn issues(workbook: &mut Workbook, run: &Value) -> Result<(), String> {
    let ws = workbook.add_worksheet();
    ws.set_name("问题清单").map_err(|e| e.to_string())?;
    let _ = ws.set_tab_color(Color::RGB(0xC00000));
    widths(
        ws,
        &[
            6.0, 8.0, 14.0, 46.0, 8.0, 8.0, 12.0, 14.0, 12.0, 46.0, 42.0, 38.0, 9.0,
        ],
    )?;
    title_block(
        ws,
        "问题清单",
        "按级别从高到低排列；文件路径为相对工程根目录的路径",
        12,
    )?;
    let (_, _, _, _, _, header_fmt) = base_formats();
    let headers = [
        "序号", "级别", "分类", "文件路径", "起始行", "结束行", "提交人", "来源提交",
        "扫描日期", "问题说明", "修改建议", "原代码", "置信度",
    ];
    for (index, header) in headers.iter().enumerate() {
        ws.write_string_with_format(2, index as u16, *header, &header_fmt)
            .map_err(|e| e.to_string())?;
    }
    let comments = arr(run, "comments");
    let mut row: u32 = 3;
    if comments.is_empty() {
        ws.merge_range(3, 0, 3, 12, "未发现需要报告的问题", &body_format())
            .map_err(|e| e.to_string())?;
        return Ok(());
    }
    let body = body_format();
    let center = center_format();
    let scan = scan_date(run);
    for comment in comments {
        let level = severity_cn(s(comment, "severity"));
        let level_fmt = Format::new()
            .set_bold()
            .set_font_size(10.0)
            .set_background_color(severity_fill(level))
            .set_font_color(severity_font_color(level))
            .set_border(FormatBorder::Thin)
            .set_align(FormatAlign::Center);
        ws.write_number_with_format(row, 0, (row - 2) as f64, &center)
            .map_err(|e| e.to_string())?;
        ws.write_string_with_format(row, 1, level, &level_fmt)
            .map_err(|e| e.to_string())?;
        ws.write_string_with_format(row, 2, clip(s(comment, "category"), 32000), &body)
            .map_err(|e| e.to_string())?;
        ws.write_string_with_format(row, 3, clip(s(comment, "path"), 32000), &body)
            .map_err(|e| e.to_string())?;
        for (col, key) in [(4u16, "start_line"), (5, "end_line")] {
            let value = num(comment, key);
            if value > 0.0 {
                ws.write_number_with_format(row, col, value, &center)
                    .map_err(|e| e.to_string())?;
            }
        }
        let author = commit_author(run, comment);
        ws.write_string_with_format(row, 6, clip(&author, 32000), &center)
            .map_err(|e| e.to_string())?;
        ws.write_string_with_format(row, 7, clip(s(comment, "commit"), 32000), &center)
            .map_err(|e| e.to_string())?;
        ws.write_string_with_format(row, 8, clip(&scan, 32000), &center)
            .map_err(|e| e.to_string())?;
        for (col, key) in [
            (9u16, "content"),
            (10, "suggestion_code"),
            (11, "existing_code"),
        ] {
            ws.write_string_with_format(row, col, clip(s(comment, key), 32000), &body)
                .map_err(|e| e.to_string())?;
        }
        let confidence = num(comment, "confidence");
        if confidence > 0.0 {
            ws.write_number_with_format(row, 12, confidence, &center)
                .map_err(|e| e.to_string())?;
        }
        ws.set_row_height(row, 54.0).map_err(|e| e.to_string())?;
        row += 1;
    }
    ws.autofilter(2, 0, row - 1, 12)
        .map_err(|e| e.to_string())?;
    ws.set_freeze_panes(3, 0).map_err(|e| e.to_string())?;
    Ok(())
}

