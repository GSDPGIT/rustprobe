//! Declarative GitOps YAML / JSON configuration export & idempotent import
//! engine (v5.0 C12).
//!
//! Includes a self-contained, zero-dependency indentation-aware YAML serializer
//! and parser tailored to `serde_json::Value` so `hub/Cargo.toml` stays lean.

use std::collections::HashMap;

use anyhow::{anyhow, bail, Result};
use axum::extract::{Query, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::api::{answer, err, BodyResult, Shared};
use crate::auth::Admin;
use crate::db::{Db, Node, NodePatch, PingTask, PushMonitorInput};

#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct GitOpsConfig {
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme_config: Option<Map<String, Value>>,
    #[serde(default)]
    pub nodes: Vec<GitOpsNode>,
    #[serde(default)]
    pub ping_tasks: Vec<GitOpsPingTask>,
    #[serde(default)]
    pub domain_watches: Vec<GitOpsDomainWatch>,
    #[serde(default)]
    pub push_monitors: Vec<GitOpsPushMonitor>,
    #[serde(default)]
    pub status_pages: Vec<GitOpsStatusPage>,
}

/// Strictly allowlisted public appearance keys for sanitized theme export/import
/// (guarantees zero credentials, tokens, webhook URLs, or private IPs leak).
const ALLOWED_THEME_KEYS: &[&str] = &[
    "layout",
    "palette",
    "skin",
    "show_summary",
    "default_view",
    "show_billing",
    "card_show_routes",
    "card_show_unlocks",
    "target_currency",
    "probe_strip_bars",
    "push_strip_bars",
    "probe_placeholder_enabled",
    "probe_placeholder_title",
    "probe_placeholder_label",
    "probe_placeholder_color",
    "show_sla",
    "sla_style",
    "sla_strip_bars",
    "hover_enabled",
    "hover_show_latency",
    "hover_show_routes",
    "hover_show_unlocks",
    "hover_show_resources",
    "hover_show_hardware",
    "hover_show_traffic",
    "hover_show_containers",
    "hover_show_alerts",
    "hover_show_billing",
    "hover_show_tags",
    "notice",
    "wallpaper_url",
    "wallpaper_blur",
    "card_opacity",
    "custom_css",
];

fn valid_theme_wallpaper_url(raw: &str) -> bool {
    let u = raw.trim();
    if u.is_empty() {
        return true;
    }
    if u.len() > 1024 {
        return false;
    }
    if u.chars().any(|c| {
        c.is_control()
            || c.is_whitespace()
            || matches!(c, '"' | '\'' | '(' | ')' | '\\' | '@' | '<' | '>' | ';')
    }) {
        return false;
    }
    if let Some(rest) = u.strip_prefix("https://") {
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        return !host.is_empty() && !host.starts_with('.') && !host.ends_with('.');
    }
    u.starts_with('/') && !u.starts_with("//")
}

fn has_unsafe_custom_css(s: &str) -> bool {
    if s.len() > 16_384 || s.contains('<') || s.contains('\0') {
        return true;
    }
    let lower = s.to_ascii_lowercase();
    [
        "@import",
        "@charset",
        "javascript:",
        "vbscript:",
        "expression(",
        "-moz-binding",
        "behavior:",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn sanitize_theme_config(raw: &Map<String, Value>, strict: bool) -> Result<Map<String, Value>> {
    let mut out = Map::new();
    for (k, v) in raw {
        if !ALLOWED_THEME_KEYS.contains(&k.as_str()) {
            continue;
        }
        match v {
            Value::Bool(_) => {
                out.insert(k.clone(), v.clone());
            }
            Value::Number(n) => {
                if n.as_f64().is_some_and(f64::is_finite) {
                    out.insert(k.clone(), v.clone());
                } else if strict {
                    bail!("主题配置数值字段 {k} 非法");
                }
            }
            Value::String(s) => {
                if k == "wallpaper_url" {
                    if valid_theme_wallpaper_url(s) {
                        out.insert(k.clone(), Value::String(s.trim().to_owned()));
                    } else if strict {
                        bail!("主题壁纸 URL 不合法，仅支持 https:// 或站内相对路径");
                    }
                } else if k == "custom_css" {
                    if !has_unsafe_custom_css(s) {
                        out.insert(k.clone(), Value::String(s.clone()));
                    } else if strict {
                        bail!("自定义 CSS 超出 16 KiB 上限或包含禁用规则");
                    }
                } else if k == "notice" {
                    if s.len() <= 4096 && !s.contains('\0') {
                        out.insert(k.clone(), Value::String(s.clone()));
                    } else if strict {
                        bail!("站点公告长度超出 4 KiB 上限");
                    }
                } else if s.len() <= 256 && !s.chars().any(char::is_control) {
                    out.insert(k.clone(), Value::String(s.clone()));
                } else if strict {
                    bail!("主题配置字段 {k} 包含非法字符或超长");
                }
            }
            _ => {
                if strict {
                    bail!("主题配置字段 {k} 仅支持布尔、数值或字符串");
                }
            }
        }
    }
    Ok(out)
}

fn default_version() -> String {
    "5.0".into()
}
fn yes() -> bool {
    true
}
fn default_currency() -> String {
    "USD".into()
}
fn default_cycle() -> String {
    "monthly".into()
}
fn default_base() -> u32 {
    1024
}
fn default_mode() -> String {
    "sum".into()
}
fn default_day() -> u32 {
    1
}
fn default_tcp() -> String {
    "tcp".into()
}
fn default_interval() -> i64 {
    60
}
fn default_https_port() -> u16 {
    443
}
fn default_watch_interval() -> i64 {
    3600
}
fn default_alert_days() -> i64 {
    14
}
fn default_push_interval() -> i64 {
    300
}
fn default_push_grace() -> i64 {
    60
}
fn default_alert_after() -> i64 {
    3
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct GitOpsNode {
    pub name: String,
    #[serde(default)]
    pub group: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public: Option<bool>,
    #[serde(default)]
    pub price: f64,
    #[serde(default = "default_currency")]
    pub currency: String,
    #[serde(default = "default_cycle")]
    pub billing_cycle: String,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub public_remark: String,
    #[serde(default)]
    pub traffic_limit: i64,
    #[serde(default = "default_base")]
    pub traffic_base: u32,
    #[serde(default = "default_mode")]
    pub traffic_mode: String,
    #[serde(default = "default_day")]
    pub traffic_reset_day: u32,
    #[serde(default)]
    pub notify: bool,
    #[serde(default)]
    pub watch_targets: String,
    #[serde(default)]
    pub probe_extra: i64,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct GitOpsPingTask {
    pub name: String,
    pub target: String,
    #[serde(default = "default_tcp")]
    pub kind: String,
    #[serde(default = "default_interval")]
    pub interval: i64,
    #[serde(default)]
    pub auto_join: bool,
    #[serde(default)]
    pub expect_code: i64,
    #[serde(default)]
    pub expect_keyword: String,
    #[serde(default)]
    pub card_pin: bool,
    #[serde(default)]
    pub chain: String,
    #[serde(default)]
    pub nodes: Vec<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct GitOpsDomainWatch {
    pub name: String,
    pub domain: String,
    #[serde(default = "default_https_port")]
    pub port: u16,
    #[serde(default)]
    pub expect_dns: String,
    #[serde(default = "default_watch_interval", alias = "check_interval")]
    pub interval_secs: i64,
    #[serde(default = "default_alert_days")]
    pub alert_days: i64,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct GitOpsPushMonitor {
    pub name: String,
    #[serde(default)]
    pub group_name: String,
    #[serde(default = "default_push_interval", alias = "interval_s")]
    pub interval_secs: i64,
    #[serde(default = "default_push_grace", alias = "grace_s")]
    pub grace_secs: i64,
    #[serde(default = "yes")]
    pub notify: bool,
    #[serde(default)]
    pub public: bool,
    #[serde(default)]
    pub node_name: String,
    #[serde(default)]
    pub chain: String,
    #[serde(default = "default_alert_after")]
    pub alert_after: i64,
}

#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct GitOpsStatusPage {
    pub slug: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: String,
    #[serde(default)]
    pub logo_url: String,
    #[serde(default)]
    pub groups: String,
    #[serde(default)]
    pub nodes: Vec<String>,
    #[serde(default)]
    pub show_hardware: bool,
    #[serde(default = "yes")]
    pub show_matrix: bool,
    #[serde(default)]
    pub custom_domain: String,
}

// ---- Pure-Rust YAML Serializer & Parser ----

fn needs_yaml_quotes(s: &str) -> bool {
    if s.is_empty() {
        return true;
    }
    if s.starts_with(' ') || s.ends_with(' ') {
        return true;
    }
    if matches!(
        s.to_ascii_lowercase().as_str(),
        "true" | "false" | "null" | "~" | "yes" | "no" | "on" | "off"
    ) {
        return true;
    }
    if s.parse::<i64>().is_ok() || s.parse::<f64>().is_ok() {
        return true;
    }
    s.chars().any(|c| {
        c.is_control()
            || matches!(
                c,
                ':' | '#'
                    | '"'
                    | '\''
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | ','
                    | '&'
                    | '*'
                    | '!'
                    | '|'
                    | '>'
                    | '%'
                    | '@'
                    | '`'
                    | '-'
                    | '?'
            )
    })
}

fn yaml_scalar(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => {
            if !needs_yaml_quotes(s) {
                s.clone()
            } else {
                let mut out = String::with_capacity(s.len() + 2);
                out.push('"');
                for ch in s.chars() {
                    match ch {
                        '"' => out.push_str("\\\""),
                        '\\' => out.push_str("\\\\"),
                        '\n' => out.push_str("\\n"),
                        '\r' => out.push_str("\\r"),
                        '\t' => out.push_str("\\t"),
                        c => out.push(c),
                    }
                }
                out.push('"');
                out
            }
        }
        Value::Array(_) => "[]".into(),
        Value::Object(_) => "{}".into(),
    }
}

fn write_yaml_value(out: &mut String, val: &Value, indent: usize) {
    let pad = " ".repeat(indent);
    match val {
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}\n");
                return;
            }
            for (k, v) in map {
                out.push_str(&pad);
                out.push_str(k);
                match v {
                    Value::Object(sub) if !sub.is_empty() => {
                        out.push_str(":\n");
                        write_yaml_value(out, v, indent + 2);
                    }
                    Value::Array(arr) if !arr.is_empty() => {
                        out.push_str(":\n");
                        write_yaml_value(out, v, indent + 2);
                    }
                    _ => {
                        out.push_str(": ");
                        out.push_str(&yaml_scalar(v));
                        out.push('\n');
                    }
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                match item {
                    Value::Object(map) if !map.is_empty() => {
                        let mut iter = map.iter();
                        if let Some((first_k, first_v)) = iter.next() {
                            out.push_str(&pad);
                            out.push_str("- ");
                            out.push_str(first_k);
                            match first_v {
                                Value::Object(s) if !s.is_empty() => {
                                    out.push_str(":\n");
                                    write_yaml_value(out, first_v, indent + 4);
                                }
                                Value::Array(a) if !a.is_empty() => {
                                    out.push_str(":\n");
                                    write_yaml_value(out, first_v, indent + 4);
                                }
                                _ => {
                                    out.push_str(": ");
                                    out.push_str(&yaml_scalar(first_v));
                                    out.push('\n');
                                }
                            }
                            let inner_pad = " ".repeat(indent + 2);
                            for (k, v) in iter {
                                out.push_str(&inner_pad);
                                out.push_str(k);
                                match v {
                                    Value::Object(s) if !s.is_empty() => {
                                        out.push_str(":\n");
                                        write_yaml_value(out, v, indent + 4);
                                    }
                                    Value::Array(a) if !a.is_empty() => {
                                        out.push_str(":\n");
                                        write_yaml_value(out, v, indent + 4);
                                    }
                                    _ => {
                                        out.push_str(": ");
                                        out.push_str(&yaml_scalar(v));
                                        out.push('\n');
                                    }
                                }
                            }
                        }
                    }
                    _ => {
                        out.push_str(&pad);
                        out.push_str("- ");
                        out.push_str(&yaml_scalar(item));
                        out.push('\n');
                    }
                }
            }
        }
        _ => {
            out.push_str(&yaml_scalar(val));
            out.push('\n');
        }
    }
}

pub fn to_yaml_string<T: Serialize>(value: &T) -> Result<String> {
    let json_val = serde_json::to_value(value)?;
    let mut out = String::from("# RustProbe v6.0 Declarative GitOps Configuration\n");
    write_yaml_value(&mut out, &json_val, 0);
    Ok(out)
}

#[derive(Debug, Clone)]
struct YamlLine {
    indent: usize,
    text: String,
}

fn strip_yaml_comment(raw: &str) -> String {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut out = String::with_capacity(raw.len());
    for (idx, ch) in raw.char_indices() {
        if escaped {
            escaped = false;
            out.push(ch);
            continue;
        }
        if in_double && ch == '\\' {
            escaped = true;
            out.push(ch);
            continue;
        }
        if ch == '\'' && !in_double {
            in_single = !in_single;
            out.push(ch);
            continue;
        }
        if ch == '"' && !in_single {
            in_double = !in_double;
            out.push(ch);
            continue;
        }
        if ch == '#' && !in_single && !in_double && (idx == 0 || raw[..idx].ends_with(char::is_whitespace)) {
            break;
        }
        out.push(ch);
    }
    out.trim_end().to_owned()
}

fn preprocess_yaml(input: &str) -> Result<Vec<YamlLine>> {
    let mut lines = Vec::new();
    for (line_no, raw) in input.lines().enumerate() {
        let cleaned = strip_yaml_comment(raw);
        let trimmed = cleaned.trim();
        if trimmed.is_empty() || trimmed == "---" || trimmed == "..." {
            continue;
        }
        let mut indent = 0usize;
        for b in cleaned.bytes() {
            if b == b' ' {
                indent += 1;
            } else if b == b'\t' {
                bail!("YAML 第 {} 行包含 Tab 缩进，请改用空格", line_no + 1);
            } else {
                break;
            }
        }
        lines.push(YamlLine { indent, text: cleaned[indent..].to_owned() });
    }
    Ok(lines)
}

fn split_key_value(line: &str) -> Option<(&str, &str)> {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let bytes = line.as_bytes();
    for (i, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if in_double && ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '\'' && !in_double {
            in_single = !in_single;
        } else if ch == '"' && !in_single {
            in_double = !in_double;
        } else if ch == ':' && !in_single && !in_double && (i + 1 == bytes.len() || bytes[i + 1] == b' ') {
            let key = line[..i].trim();
            let val = line[i + 1..].trim();
            if !key.is_empty() {
                return Some((key, val));
            }
        }
    }
    None
}

fn unquote_yaml_str(s: &str) -> Result<String> {
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        let inner = &s[1..s.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            if c == '\\' {
                match chars.next() {
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => bail!("unterminated escape in YAML string"),
                }
            } else {
                out.push(c);
            }
        }
        return Ok(out);
    }
    if s.len() >= 2 && s.starts_with('\'') && s.ends_with('\'') {
        return Ok(s[1..s.len() - 1].replace("''", "'"));
    }
    Ok(s.to_owned())
}

fn parse_yaml_scalar(raw: &str, depth: usize) -> Result<Value> {
    if depth > 32 {
        bail!("YAML 嵌套层级过深");
    }
    let s = raw.trim();
    if s == "[]" {
        return Ok(Value::Array(Vec::new()));
    }
    if s == "{}" {
        return Ok(Value::Object(Map::new()));
    }
    if s.starts_with('[') && s.ends_with(']') {
        let inner = s[1..s.len() - 1].trim();
        if inner.is_empty() {
            return Ok(Value::Array(Vec::new()));
        }
        let mut items = Vec::new();
        let mut cur = String::new();
        let mut in_q = false;
        let mut q_char = '\0';
        for ch in inner.chars() {
            if in_q {
                cur.push(ch);
                if ch == q_char {
                    in_q = false;
                }
            } else if ch == '"' || ch == '\'' {
                in_q = true;
                q_char = ch;
                cur.push(ch);
            } else if ch == ',' {
                items.push(parse_yaml_scalar(cur.trim(), depth + 1)?);
                cur.clear();
            } else {
                cur.push(ch);
            }
        }
        if !cur.trim().is_empty() {
            items.push(parse_yaml_scalar(cur.trim(), depth + 1)?);
        }
        return Ok(Value::Array(items));
    }
    if (s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')) {
        return Ok(Value::String(unquote_yaml_str(s)?));
    }
    match s {
        "null" | "~" | "" => return Ok(Value::Null),
        "true" => return Ok(Value::Bool(true)),
        "false" => return Ok(Value::Bool(false)),
        _ => {}
    }
    if let Ok(i) = s.parse::<i64>() {
        return Ok(Value::Number(i.into()));
    }
    if let Ok(f) = s.parse::<f64>() {
        if let Some(n) = serde_json::Number::from_f64(f) {
            return Ok(Value::Number(n));
        }
    }
    Ok(Value::String(s.to_owned()))
}

fn parse_yaml_block(lines: &[YamlLine], pos: &mut usize, min_indent: usize, depth: usize) -> Result<Value> {
    if depth > 32 {
        bail!("YAML 嵌套层级过深");
    }
    if *pos >= lines.len() || lines[*pos].indent < min_indent {
        return Ok(Value::Null);
    }
    let block_indent = lines[*pos].indent;
    if lines[*pos].text == "-" || lines[*pos].text.starts_with("- ") {
        let mut arr = Vec::new();
        while *pos < lines.len() && lines[*pos].indent == block_indent {
            let line = &lines[*pos].text;
            if line == "-" {
                *pos += 1;
                arr.push(parse_yaml_block(lines, pos, block_indent + 1, depth + 1)?);
            } else if let Some(rest) = line.strip_prefix("- ") {
                let rest = rest.trim();
                if let Some((k, v)) = split_key_value(rest) {
                    let key = unquote_yaml_str(k)?;
                    let mut map = Map::new();
                    *pos += 1;
                    let val = if v.is_empty() {
                        parse_yaml_block(lines, pos, block_indent + 2, depth + 1)?
                    } else {
                        parse_yaml_scalar(v, depth + 1)?
                    };
                    map.insert(key, val);
                    while *pos < lines.len() && lines[*pos].indent > block_indent {
                        let sub_indent = lines[*pos].indent;
                        let sub_text = lines[*pos].text.clone();
                        let Some((sk, sv)) = split_key_value(&sub_text) else {
                            bail!("YAML 列表对象字段格式错误: {sub_text}");
                        };
                        let skey = unquote_yaml_str(sk)?;
                        *pos += 1;
                        let sval = if sv.is_empty() {
                            parse_yaml_block(lines, pos, sub_indent + 1, depth + 1)?
                        } else {
                            parse_yaml_scalar(sv, depth + 1)?
                        };
                        map.insert(skey, sval);
                    }
                    arr.push(Value::Object(map));
                } else {
                    *pos += 1;
                    arr.push(parse_yaml_scalar(rest, depth + 1)?);
                }
            } else {
                break;
            }
        }
        Ok(Value::Array(arr))
    } else {
        let mut map = Map::new();
        while *pos < lines.len() && lines[*pos].indent == block_indent {
            let line = lines[*pos].text.clone();
            if line == "-" || line.starts_with("- ") {
                break;
            }
            let Some((k, v)) = split_key_value(&line) else {
                bail!("YAML 键值对格式错误: {line}");
            };
            let key = unquote_yaml_str(k)?;
            *pos += 1;
            let val = if v.is_empty() {
                parse_yaml_block(lines, pos, block_indent + 1, depth + 1)?
            } else {
                parse_yaml_scalar(v, depth + 1)?
            };
            map.insert(key, val);
        }
        Ok(Value::Object(map))
    }
}

pub fn parse_yaml_or_json(format_hint: &str, content: &str) -> Result<GitOpsConfig> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        bail!("配置内容不能为空");
    }
    if format_hint.eq_ignore_ascii_case("json") || trimmed.starts_with('{') {
        let cfg: GitOpsConfig = serde_json::from_str(trimmed).map_err(|e| anyhow!("JSON 解析失败: {e}"))?;
        return Ok(cfg);
    }
    let lines = preprocess_yaml(trimmed)?;
    if lines.is_empty() {
        return Ok(GitOpsConfig::default());
    }
    let mut pos = 0usize;
    let val = parse_yaml_block(&lines, &mut pos, 0, 0)?;
    serde_json::from_value(val).map_err(|e| anyhow!("YAML 结构校验失败: {e}"))
}

// ---- Export / Import Engine ----

pub fn build_export_config(app: &Shared) -> Result<GitOpsConfig> {
    let nodes = app.db.nodes()?;
    let id_to_name: HashMap<i64, String> = nodes.iter().map(|n| (n.id, n.name.clone())).collect();

    let git_nodes = nodes
        .iter()
        .map(|n| GitOpsNode {
            name: n.name.clone(),
            group: n.group.clone(),
            public: Some(n.public),
            price: n.price,
            currency: n.currency.clone(),
            billing_cycle: n.billing_cycle.clone(),
            expires_at: n.expires_at.clone(),
            public_remark: n.public_remark.clone(),
            traffic_limit: n.traffic_limit,
            traffic_base: n.traffic_base,
            traffic_mode: n.traffic_mode.clone(),
            traffic_reset_day: n.traffic_reset_day,
            notify: n.notify,
            watch_targets: n.watch_targets.clone(),
            probe_extra: n.probe_extra,
        })
        .collect();

    let ping_tasks = app
        .db
        .ping_tasks()?
        .into_iter()
        .map(|t| GitOpsPingTask {
            name: t.name,
            target: t.target,
            kind: t.kind,
            interval: t.interval,
            auto_join: t.auto_join,
            expect_code: t.expect_code,
            expect_keyword: t.expect_keyword,
            card_pin: t.card_pin,
            chain: t.chain,
            nodes: t.nodes.into_iter().filter_map(|nid| id_to_name.get(&nid).cloned()).collect(),
        })
        .collect();

    let domain_watches = app
        .db
        .domain_watches()?
        .into_iter()
        .map(|w| GitOpsDomainWatch {
            name: w.name,
            domain: w.domain,
            port: w.port,
            expect_dns: w.expect_dns,
            interval_secs: w.interval_secs,
            alert_days: w.alert_days,
        })
        .collect();

    let push_monitors = app
        .db
        .push_monitors(false)?
        .into_iter()
        .map(|p| GitOpsPushMonitor {
            name: p.name,
            group_name: p.group_name,
            interval_secs: p.interval_secs,
            grace_secs: p.grace_secs,
            notify: p.notify,
            public: p.public,
            node_name: p.node_id.and_then(|nid| id_to_name.get(&nid).cloned()).unwrap_or_default(),
            chain: p.chain,
            alert_after: p.alert_after,
        })
        .collect();

    let status_pages = app
        .db
        .status_pages()?
        .into_iter()
        .map(|sp| GitOpsStatusPage {
            slug: sp.slug,
            title: sp.title,
            subtitle: sp.subtitle,
            logo_url: sp.logo_url,
            groups: sp.groups,
            nodes: sp.node_ids.into_iter().filter_map(|nid| id_to_name.get(&nid).cloned()).collect(),
            show_hardware: sp.show_hardware,
            show_matrix: sp.show_matrix,
            custom_domain: sp.custom_domain,
        })
        .collect();

    let active_theme = app
        .db
        .get("theme")
        .filter(|s| !s.is_empty() && crate::frontend::valid_short(s))
        .unwrap_or_else(|| "default".into());
    let theme_config = app
        .db
        .lookup(&format!("theme_config:{active_theme}"))?
        .and_then(|raw| serde_json::from_str::<Map<String, Value>>(&raw).ok())
        .and_then(|map| sanitize_theme_config(&map, false).ok())
        .filter(|clean| !clean.is_empty());

    Ok(GitOpsConfig {
        version: "5.0".into(),
        theme_config,
        nodes: git_nodes,
        ping_tasks,
        domain_watches,
        push_monitors,
        status_pages,
    })
}

pub fn apply_gitops_config(app: &Shared, cfg: GitOpsConfig) -> Result<serde_json::Value> {
    if cfg.nodes.len() > 500
        || cfg.ping_tasks.len() > 256
        || cfg.domain_watches.len() > 128
        || cfg.push_monitors.len() > 128
        || cfg.status_pages.len() > 32
    {
        bail!("GitOps 配置条目数量超出安全上限");
    }

    let has_ping_tasks = !cfg.ping_tasks.is_empty();
    let active_theme = app
        .db
        .get("theme")
        .filter(|s| !s.is_empty() && crate::frontend::valid_short(s))
        .unwrap_or_else(|| "default".into());
    let mut changed_nodes = Vec::new();
    let result = app.db.apply_configuration(|tx| {
        let mut name_to_node_id = config_ids(tx, "node", "name")?;

        let mut applied_nodes = 0usize;
        for gn in cfg.nodes {
            let name = gn.name.trim().to_owned();
            if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
                bail!("节点名称不合法: {name}");
            }
            if !gn.price.is_finite() || gn.price < 0.0 {
                bail!("节点 {name} 的价格必须为非负有限数值");
            }
            let mut patch = NodePatch {
                name: Some(name.clone()),
                public: gn.public,
                price: Some(gn.price),
                currency: Some(gn.currency),
                billing_cycle: Some(gn.billing_cycle),
                expires_at: Some(gn.expires_at),
                public_remark: Some(gn.public_remark),
                traffic_limit: Some(gn.traffic_limit),
                traffic_base: Some(gn.traffic_base),
                traffic_mode: Some(gn.traffic_mode),
                traffic_reset_day: Some(gn.traffic_reset_day),
                notify: Some(gn.notify),
                group: Some(gn.group),
                watch_targets: Some(gn.watch_targets),
                probe_extra: Some(gn.probe_extra),
                ..Default::default()
            };
            if let Some(msg) = crate::api::patch_error(&mut patch) {
                bail!("节点 {name} 配置不合法: {msg}");
            }
            let id = if let Some(&id) = name_to_node_id.get(&name) {
                id
            } else {
                let tok = crate::auth::random_token();
                let id = app.db.insert_node(
                    tx,
                    &Node { name: name.clone(), public: false, ..Default::default() },
                    &tok,
                )?;
                name_to_node_id.insert(name.clone(), id);
                id
            };
            if !Db::update_nodes_in(tx, &[id], &patch)? {
                bail!("GitOps 节点更新失败");
            }
            changed_nodes.push(id);
            applied_nodes += 1;
        }

        let mut existing_tasks = config_ids(tx, "ping_task", "name")?;
        let mut applied_pings = 0usize;
        for pt in cfg.ping_tasks {
            let name = pt.name.trim().to_owned();
            if name.is_empty() || name.chars().count() > 64 {
                bail!("探测任务名称不合法");
            }
            let kind = pt.kind.trim().to_ascii_lowercase();
            if !matches!(kind.as_str(), "tcp" | "icmp" | "http") {
                bail!("探测任务 {name} 类型不合法: {kind}");
            }
            if !crate::api::valid_probe_target(&kind, pt.target.trim()) {
                bail!("探测任务 {name} 目标地址不合法或指向非公网地址: {}", pt.target);
            }
            let chain = pt.chain.trim().to_owned();
            if chain.chars().count() > 200 || chain.chars().any(char::is_control) {
                bail!("探测任务 {name} 链路说明不合法");
            }
            let interval = pt.interval.clamp(5, 3600);
            let node_ids: Vec<i64> = pt
                .nodes
                .iter()
                .map(|n| name_to_node_id.get(n.trim()).copied().ok_or_else(|| anyhow!("未知节点：{n}")))
                .collect::<Result<_>>()?;
            let existing_id = existing_tasks.get(&name).copied().unwrap_or(0);
            let assigned = Db::save_ping_task_in(
                tx,
                &PingTask {
                    id: existing_id,
                    name: name.clone(),
                    target: pt.target.trim().to_owned(),
                    interval,
                    nodes: node_ids,
                    auto_join: pt.auto_join,
                    kind,
                    expect_code: pt.expect_code.clamp(0, 599),
                    expect_keyword: pt.expect_keyword,
                    card_pin: pt.card_pin,
                    chain,
                    ..Default::default()
                },
            )?;
            existing_tasks.insert(name, assigned);
            applied_pings += 1;
        }

        let mut existing_watches = config_ids(tx, "domain_watch", "name")?;
        let mut applied_watches = 0usize;
        for dw in cfg.domain_watches {
            let input = crate::netdiag::validate_domain_watch(crate::netdiag::DomainWatchBody {
                name: dw.name,
                domain: dw.domain,
                port: dw.port,
                expect_dns: dw.expect_dns,
                interval_secs: dw.interval_secs,
                alert_days: dw.alert_days,
            })
            .map_err(|msg| anyhow!("域名监控配置不合法: {msg}"))?;
            if let Some(&id) = existing_watches.get(&input.name) {
                Db::update_domain_watch_in(tx, id, &input)?;
            } else {
                let id = Db::create_domain_watch_in(tx, &input)?;
                existing_watches.insert(input.name, id);
            }
            applied_watches += 1;
        }

        let mut existing_pms = config_ids(tx, "push_monitor", "name")?;
        let mut applied_pms = 0usize;
        for pm in cfg.push_monitors {
            let name = pm.name.trim().to_owned();
            if name.is_empty() || name.chars().count() > 64 {
                bail!("被动心跳监控名称不合法");
            }
            let chain = pm.chain.trim().to_owned();
            if chain.chars().count() > 200 || chain.chars().any(char::is_control) {
                bail!("被动心跳监控 {name} 链路说明不合法");
            }
            let node_id = if pm.node_name.trim().is_empty() {
                None
            } else {
                Some(
                    name_to_node_id
                        .get(pm.node_name.trim())
                        .copied()
                        .ok_or_else(|| anyhow!("未知节点：{}", pm.node_name))?,
                )
            };
            let input = PushMonitorInput {
                name: name.clone(),
                group_name: pm.group_name.trim().to_owned(),
                interval_secs: pm.interval_secs.clamp(15, 30 * 86_400),
                grace_secs: pm.grace_secs.clamp(5, 86_400),
                notify: pm.notify,
                public: pm.public,
                node_id,
                chain,
                alert_after: pm.alert_after.clamp(1, 20),
            };
            if let Some(&id) = existing_pms.get(&name) {
                Db::update_push_monitor_in(tx, id, &input)?;
            } else {
                let id = app.db.create_push_monitor_in(tx, &input)?.0;
                existing_pms.insert(name, id);
            }
            applied_pms += 1;
        }

        let mut existing_sps = config_ids(tx, "status_page", "slug")?;
        let mut applied_sps = 0usize;
        for sp in cfg.status_pages {
            let node_ids: Vec<i64> = sp
                .nodes
                .iter()
                .map(|n| name_to_node_id.get(n.trim()).copied().ok_or_else(|| anyhow!("未知节点：{n}")))
                .collect::<Result<_>>()?;
            let input = crate::api::validate_status_page(crate::api::StatusPageBody {
                slug: sp.slug,
                title: sp.title,
                subtitle: sp.subtitle,
                logo_url: sp.logo_url,
                custom_domain: sp.custom_domain,
                groups: Some(sp.groups),
                node_ids: Some(node_ids),
                show_hardware: sp.show_hardware,
                show_matrix: sp.show_matrix,
            })
            .map_err(|msg| anyhow!("状态页配置不合法: {msg}"))?;
            if !input.custom_domain.is_empty() {
                crate::netdiag::validate_watch_domain(&input.custom_domain)?;
            }
            if let Some(&id) = existing_sps.get(&input.slug) {
                Db::update_status_page_in(tx, id, &input)?;
            } else {
                let id = Db::create_status_page_in(tx, &input)?;
                existing_sps.insert(input.slug, id);
            }
            applied_sps += 1;
        }

        let applied_theme = if let Some(raw_theme) = cfg.theme_config {
            let clean = sanitize_theme_config(&raw_theme, true)?;
            let key = format!("theme_config:{active_theme}");
            let serialized = Value::Object(clean).to_string();
            tx.execute(
                "INSERT INTO setting (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
                rusqlite::params![key, serialized],
            )?;
            1usize
        } else {
            0usize
        };

        Ok(serde_json::json!({
            "nodes": applied_nodes,
            "ping_tasks": applied_pings,
            "domain_watches": applied_watches,
            "push_monitors": applied_pms,
            "status_pages": applied_sps,
            "theme_config": applied_theme,
        }))
    })?;
    if !changed_nodes.is_empty() {
        crate::agent_ws::push_node_config(app, &changed_nodes);
    }
    if has_ping_tasks {
        crate::agent_ws::push_ping_tasks(app, None);
    }
    app.bust_snapshot();
    Ok(result)
}

fn config_ids(tx: &rusqlite::Transaction<'_>, table: &str, key: &str) -> Result<HashMap<String, i64>> {
    // Table and key are constants chosen by the importer.
    let mut query = tx.prepare(&format!("SELECT {key}, id FROM {table} ORDER BY id"))?;
    let rows = query.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))?;
    let mut ids = HashMap::new();
    for row in rows {
        let (name, id) = row?;
        if ids.insert(name.clone(), id).is_some() {
            bail!("现有配置名称不唯一，无法安全匹配 {table}：{name}");
        }
    }
    Ok(ids)
}

// ---- HTTP Handlers ----

#[derive(Deserialize, Default)]
pub struct ExportQuery {
    #[serde(default)]
    pub format: String,
}

pub async fn export_gitops(_: Admin, State(app): State<Shared>, Query(q): Query<ExportQuery>) -> Response {
    let cfg = match build_export_config(&app) {
        Ok(c) => c,
        Err(e) => return err(e),
    };
    if q.format.eq_ignore_ascii_case("json") {
        let body = serde_json::to_string_pretty(&cfg).unwrap_or_default();
        (
            [
                (header::CONTENT_TYPE, "application/json; charset=utf-8"),
                (header::CONTENT_DISPOSITION, "attachment; filename=\"rustprobe-gitops.json\""),
            ],
            body,
        )
            .into_response()
    } else {
        match to_yaml_string(&cfg) {
            Ok(yaml) => (
                [
                    (header::CONTENT_TYPE, "text/yaml; charset=utf-8"),
                    (header::CONTENT_DISPOSITION, "attachment; filename=\"rustprobe-gitops.yaml\""),
                ],
                yaml,
            )
                .into_response(),
            Err(e) => err(e),
        }
    }
}

#[derive(Deserialize)]
pub struct ImportGitOpsBody {
    #[serde(default)]
    pub format: String,
    pub content: String,
}

pub async fn import_gitops(
    _: Admin,
    State(app): State<Shared>,
    body: BodyResult<ImportGitOpsBody>,
) -> Response {
    let Json(b) = match body {
        Ok(v) => v,
        Err(e) => return answer(StatusCode::BAD_REQUEST, e.body_text()),
    };
    if b.content.len() > 512 * 1024 {
        return answer(StatusCode::BAD_REQUEST, "GitOps 配置文件体积超过 512 KiB 上限");
    }
    let cfg = match parse_yaml_or_json(&b.format, &b.content) {
        Ok(c) => c,
        Err(e) => return answer(StatusCode::BAD_REQUEST, e.to_string()),
    };
    match apply_gitops_config(&app, cfg) {
        Ok(applied) => Json(serde_json::json!({ "ok": true, "applied": applied })).into_response(),
        Err(e) if e.downcast_ref::<rusqlite::Error>().is_some() => err(e),
        Err(e) => answer(StatusCode::BAD_REQUEST, e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_import_leaves_existing_privacy_and_nodes_intact() {
        let db = Db::open(":memory:").unwrap();
        let app = std::sync::Arc::new(crate::App::for_test(db));
        let existing = app
            .db
            .create_node(&Node { name: "private".into(), public: false, ..Default::default() }, "token")
            .unwrap();
        let cfg: GitOpsConfig = serde_json::from_value(serde_json::json!({
            "nodes": [{"name":"private"}, {"name":"second"}],
            "domain_watches": [{"name":"invalid", "domain":"localhost"}]
        }))
        .unwrap();
        assert!(apply_gitops_config(&app, cfg).is_err());
        assert_eq!(app.db.nodes().unwrap().len(), 1);
        assert!(!app.db.node(existing).unwrap().unwrap().public);
        let cfg: GitOpsConfig =
            serde_json::from_value(serde_json::json!({ "nodes": [{"name":"private"}, {"name":"second"}] }))
                .unwrap();
        apply_gitops_config(&app, cfg).unwrap();
        assert!(app.db.nodes().unwrap().iter().all(|node| !node.public));
    }

    #[test]
    fn pure_rust_yaml_round_trips_declarative_gitops_config() {
        let mut sample_theme = Map::new();
        sample_theme.insert("layout".into(), Value::String("s317".into()));
        sample_theme.insert("wallpaper_blur".into(), Value::Number(12.into()));
        sample_theme.insert("show_billing".into(), Value::Bool(true));
        sample_theme.insert("custom_css".into(), Value::String(".surface { border-radius: 12px; }\n.card { opacity: 0.95; }".into()));
        let sample = GitOpsConfig {
            version: "5.0".into(),
            theme_config: Some(sample_theme),
            nodes: vec![GitOpsNode {
                name: "HK-Edge-01".into(),
                group: "APAC: Prime".into(),
                public: Some(true),
                price: 9.9,
                currency: "USD".into(),
                billing_cycle: "monthly".into(),
                expires_at: Some("2027-06-01".into()),
                public_remark: "CN2 GIA #1".into(),
                traffic_limit: 1_099_511_627_776,
                traffic_base: 1024,
                traffic_mode: "sum".into(),
                traffic_reset_day: 1,
                notify: true,
                watch_targets: "systemd:nginx,port:443".into(),
                probe_extra: 15,
            }],
            ping_tasks: vec![GitOpsPingTask {
                name: "Cloudflare Anycast".into(),
                target: "1.1.1.1:443".into(),
                kind: "tcp".into(),
                interval: 60,
                auto_join: true,
                expect_code: 0,
                expect_keyword: String::new(),
                card_pin: true,
                chain: "HK -> CF".into(),
                nodes: vec!["HK-Edge-01".into()],
            }],
            domain_watches: vec![GitOpsDomainWatch {
                name: "Main Domain".into(),
                domain: "status.example.com".into(),
                port: 443,
                expect_dns: "93.184.216.34".into(),
                interval_secs: 3600,
                alert_days: 14,
            }],
            push_monitors: vec![GitOpsPushMonitor {
                name: "Nightly Restic".into(),
                group_name: "Backup".into(),
                interval_secs: 86400,
                grace_secs: 600,
                notify: true,
                public: false,
                node_name: String::new(),
                chain: String::new(),
                alert_after: 3,
            }],
            status_pages: vec![GitOpsStatusPage {
                slug: "apac-core".into(),
                title: "APAC Core Status".into(),
                subtitle: "24/7 Edge SLA".into(),
                logo_url: String::new(),
                groups: "APAC: Prime".into(),
                nodes: vec!["HK-Edge-01".into()],
                show_hardware: false,
                show_matrix: true,
                custom_domain: "status.example.com".into(),
            }],
        };

        let yaml = to_yaml_string(&sample).unwrap();
        let decoded = parse_yaml_or_json("yaml", &yaml).unwrap();
        assert_eq!(decoded.nodes.len(), 1);
        assert_eq!(decoded.nodes[0].name, "HK-Edge-01");
        assert_eq!(decoded.nodes[0].group, "APAC: Prime");
        assert_eq!(decoded.nodes[0].public_remark, "CN2 GIA #1");
        assert_eq!(decoded.nodes[0].probe_extra, 15);
        assert_eq!(decoded.ping_tasks[0].nodes, vec!["HK-Edge-01".to_owned()]);
        assert_eq!(decoded.domain_watches[0].domain, "status.example.com");
        assert_eq!(decoded.push_monitors[0].interval_secs, 86400);
        assert_eq!(decoded.status_pages[0].custom_domain, "status.example.com");
        let tc = decoded.theme_config.expect("theme_config should round-trip in YAML");
        assert_eq!(tc.get("layout"), Some(&Value::String("s317".into())));
        assert_eq!(tc.get("show_billing"), Some(&Value::Bool(true)));
        assert_eq!(
            tc.get("custom_css"),
            Some(&Value::String(".surface { border-radius: 12px; }\n.card { opacity: 0.95; }".into()))
        );
    }

    #[test]
    fn gitops_theme_config_sanitizes_secrets_and_rejects_xss() {
        let db = Db::open(":memory:").unwrap();
        let app = std::sync::Arc::new(crate::App::for_test(db));

        // Unknown / secret keys are stripped on export & import
        app.db
            .set(
                "theme_config:default",
                r#"{"layout":"s317","card_opacity":0.88,"api_token":"leaked","password":"secret"}"#,
            )
            .unwrap();
        let exported = build_export_config(&app).unwrap();
        let tc = exported.theme_config.expect("sanitized theme_config present");
        assert_eq!(tc.get("layout"), Some(&Value::String("s317".into())));
        assert!(tc.get("api_token").is_none());
        assert!(tc.get("password").is_none());

        // Reject dangerous wallpaper URLs & unsafe custom_css rules
        for bad in [
            serde_json::json!({ "theme_config": { "wallpaper_url": "javascript:alert(1)" } }),
            serde_json::json!({ "theme_config": { "wallpaper_url": "https://good.example@evil.example/bg.jpg" } }),
            serde_json::json!({ "theme_config": { "wallpaper_url": "//evil.example.com/bg.jpg" } }),
            serde_json::json!({ "theme_config": { "custom_css": "</style><script>alert(1)</script>" } }),
            serde_json::json!({ "theme_config": { "custom_css": "@import url('https://evil.example/x.css');" } }),
        ] {
            let cfg: GitOpsConfig = serde_json::from_value(bad).unwrap();
            assert!(apply_gitops_config(&app, cfg).is_err());
        }

        // Valid theme_config applies cleanly and strips non-allowlisted keys
        let valid_cfg: GitOpsConfig = serde_json::from_value(serde_json::json!({
            "theme_config": {
                "layout": "s309",
                "wallpaper_url": "https://cdn.example.com/bg.webp",
                "secret_token": "must-drop"
            }
        }))
        .unwrap();
        let res = apply_gitops_config(&app, valid_cfg).unwrap();
        assert_eq!(res.get("theme_config"), Some(&Value::Number(1.into())));
        let stored: Map<String, Value> =
            serde_json::from_str(&app.db.lookup("theme_config:default").unwrap().unwrap()).unwrap();
        assert_eq!(stored.get("layout"), Some(&Value::String("s309".into())));
        assert!(stored.get("secret_token").is_none());
    }

    #[test]
    fn gitops_rejects_dangerous_logo_url_bad_price_and_invalid_domain_watch() {
        let db = Db::open(":memory:").unwrap();
        let app = std::sync::Arc::new(crate::App::for_test(db));

        for bad_logo in [
            "javascript:alert(1)",
            "data:image/svg+xml;base64,PHN2Zz4=",
            "//evil.example.com/logo.png",
            "https://example.com/bad\nlogo.png",
        ] {
            let cfg = GitOpsConfig {
                status_pages: vec![GitOpsStatusPage {
                    slug: "bad-logo".into(),
                    title: "Bad Logo".into(),
                    subtitle: String::new(),
                    logo_url: bad_logo.into(),
                    groups: String::new(),
                    nodes: Vec::new(),
                    show_hardware: false,
                    show_matrix: true,
                    custom_domain: String::new(),
                }],
                ..Default::default()
            };
            assert!(apply_gitops_config(&app, cfg).is_err(), "logo_url should be rejected: {bad_logo}");
        }

        for bad_price in [f64::NAN, f64::INFINITY, -1.0] {
            let mut cfg: GitOpsConfig =
                serde_json::from_value(serde_json::json!({ "nodes": [{"name": "n1"}] })).unwrap();
            cfg.nodes[0].price = bad_price;
            assert!(apply_gitops_config(&app, cfg).is_err(), "price should be rejected: {bad_price}");
        }

        let empty_watch_name: GitOpsConfig = serde_json::from_value(serde_json::json!({
            "domain_watches": [{"name": "   ", "domain": "example.com"}]
        }))
        .unwrap();
        assert!(apply_gitops_config(&app, empty_watch_name).is_err());

        let private_expect_dns: GitOpsConfig = serde_json::from_value(serde_json::json!({
            "domain_watches": [{"name": "Main", "domain": "example.com", "expect_dns": "127.0.0.1"}]
        }))
        .unwrap();
        assert!(apply_gitops_config(&app, private_expect_dns).is_err());
    }

    #[test]
    fn yaml_parser_rejects_deeply_nested_inline_arrays() {
        let nested = format!("nodes: {}{}", "[".repeat(48), "]".repeat(48));
        assert!(parse_yaml_or_json("yaml", &nested).is_err());
    }
}
