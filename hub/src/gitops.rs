//! Declarative GitOps YAML / JSON configuration export & idempotent import
//! engine (v5.0 C12).
//!
//! Includes a self-contained, zero-dependency indentation-aware YAML serializer
//! and parser tailored to `serde_json::Value` so `hub/Cargo.toml` stays lean.

use crate::api::endpoint::*;
use std::collections::{hash_map::Entry, HashMap, HashSet};

use anyhow::{anyhow, bail, Result};
use serde_json::Map;

use crate::api::{bad, err, reply, BodyResult, Shared};
use crate::auth::Admin;
use crate::db::{defaults, editor_input, Db, GitOpsPushCheck, Node, NodePatch, PingTask, PushCheckInput, StatusPageRow};
pub use crate::db::DomainWatchInput as GitOpsDomainWatch;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "snake_case")]
pub struct GitOpsConfig {
    #[serde(default = "default_version", rename = "version")]
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme_config: Option<Map<String, Value>>,
    pub nodes: Vec<GitOpsNode>,
    pub ping_tasks: Vec<GitOpsPingTask>,
    pub domain_watches: Vec<GitOpsDomainWatch>,
    pub push_checks: Vec<GitOpsPushCheck>,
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
    let url = raw.trim();
    let invalid = |c: char| {
        c.is_control() || c.is_whitespace() || matches!(c, '"' | '\'' | '(' | ')' | '\\' | '@' | '<' | '>' | ';')
    };
    match url.strip_prefix("https://") {
        _ if url.len() > 1024 || url.chars().any(invalid) => false,
        Some(rest) => {
            let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
            !host.is_empty() && !host.starts_with('.') && !host.ends_with('.')
        }
        None => url.is_empty() || (url.starts_with('/') && !url.starts_with("//")),
    }
}

fn strip_css_comments(input: &str) -> String {
    let mut cleaned = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(open) = rest.find("/*") {
        cleaned.push_str(&rest[..open]);
        match rest[open + 2..].find("*/") {
            Some(close) => rest = &rest[open + 2 + close + 2..],
            None => return cleaned,
        }
    }
    cleaned.push_str(rest);
    cleaned
}

fn has_unsafe_custom_css(s: &str) -> bool {
    const FORBIDDEN: &[&str] = &[
        "@import", "@charset", "@namespace", "javascript:", "vbscript:", "expression(",
        "-moz-binding", "behavior:", "image-set(", "-webkit-image-set(", "cross-fade(",
        "-webkit-cross-fade(", "src(", "image(",
    ];
    let violates_policy = || {
        let lower = strip_css_comments(s).to_ascii_lowercase();
        FORBIDDEN.iter().any(|needle| lower.contains(needle))
    };
    s.len() > 16_384 || s.contains(['<', '\0']) || violates_policy()
}

// Consume owned values on both export and import. Unknown keys are ignored;
// invalid known values are skipped only when reading existing configuration.
pub(crate) fn sanitize_theme_config_with_extra(
    raw: Map<String, Value>,
    strict: bool,
    extra_keys: &HashSet<String>,
) -> Result<Map<String, Value>> {
    let mut clean = Map::new();
    for (key, mut value) in raw {
        let is_builtin = ALLOWED_THEME_KEYS.contains(&key.as_str());
        let is_extra = !is_builtin && extra_keys.contains(key.as_str());
        if is_builtin || is_extra {
            let invalid = match &mut value {
                Value::Bool(_) => None,
                Value::Number(n) => (!n.as_f64().is_some_and(f64::is_finite))
                    .then(|| format!("主题配置数值字段 {key} 非法")),
                Value::String(text) => {
                    let lower_key = key.to_ascii_lowercase();
                    let is_url_ext = is_extra
                        && (lower_key == "url"
                            || lower_key.ends_with("url")
                            || lower_key.ends_with("link")
                            || lower_key.ends_with("href"));
                    let is_css_ext = is_extra
                        && (lower_key == "css"
                            || lower_key.ends_with("css")
                            || lower_key.ends_with("style"));
                    if key == "wallpaper_url" || is_url_ext {
                        crate::api::trim(text);
                        (!valid_theme_wallpaper_url(text)).then(|| format!("主题链接字段 {key} 不合法，仅支持 https:// 或站内相对路径"))
                    } else if key == "custom_css" || is_css_ext {
                        has_unsafe_custom_css(text).then(|| format!("自定义样式字段 {key} 超出 16 KiB 上限或包含禁用规则"))
                    } else if is_extra {
                        let bad_ctrl = text.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'));
                        (text.len() > 4096 || bad_ctrl || text.contains(['<', '>', '\0']))
                            .then(|| format!("主题扩展文本字段 {key} 超出 4 KiB 上限或包含禁用 HTML/控制字符"))
                    } else if key == "notice" {
                        (text.len() > 4096 || text.contains('\0')).then(|| "站点公告长度超出 4 KiB 上限".into())
                    } else {
                        (text.len() > 256 || text.chars().any(char::is_control))
                            .then(|| format!("主题配置字段 {key} 包含非法字符或超长"))
                    }
                }
                _ => Some(format!("主题配置字段 {key} 仅支持布尔、数值或字符串")),
            };
            match invalid {
                Some(msg) if strict => bail!(msg),
                Some(_) => {}
                None => { clean.insert(key, value); }
            }
        }
    }
    Ok(clean)
}

fn default_version() -> String {
    "5.0".into()
}
fn default_interval() -> i64 {
    60
}

// One allowlist governs exported values and the patch applied on import.
// Visibility is tri-state: an omitted flag must preserve a private node.
macro_rules! node_settings {
    ($($field:ident: $ty:ty $(= $fallback:literal)?,)+) => {
        editor_input! {
            GitOpsNode + Serialize {
                required { name: String, }
                optional {
                    group: String,
                    public: Option<bool> [skip_serializing_if = "Option::is_none"],
                    $($field: $ty $(= $fallback)?,)+
                }
            }
        }

        impl From<Node> for GitOpsNode {
            fn from(node: Node) -> Self {
                let row = Self {
                    name: node.name,
                    group: node.group,
                    public: Some(node.public),
                    $($field: node.$field,)+
                };
                row
            }
        }

        impl GitOpsNode {
            fn into_patch(self, name: String) -> NodePatch {
                let mut patch = NodePatch::default();
                patch.name = Some(name);
                patch.group = Some(self.group);
                patch.public = self.public;
                $(patch.$field = Some(self.$field);)+
                patch
            }
        }
    };
}

node_settings! {
    price: f64,
    currency: String = "defaults::currency",
    billing_cycle: String = "defaults::cycle",
    expires_at: Option<String>,
    public_remark: String,
    traffic_limit: i64,
    traffic_base: u32 = "defaults::base",
    traffic_mode: String = "defaults::mode",
    traffic_reset_day: u32 = "defaults::reset_day",
    notify: bool,
    watch_targets: String,
    probe_extra: i64,
}

// Export only configuration, resolving numeric links to portable node names.
// The declaration order also determines the YAML/JSON field order.
macro_rules! linked_config {
    ($name:ident from $ty:ty, $row:ident, $lookup:ident {
        required { $($key:ident: $key_ty:ty,)+ }
        $($field:ident: $kind:ty $(= $factory:literal)? $(=> $value:expr)?,)+
    }) => {
        editor_input! {
            $name + Serialize {
                required { $($key: $key_ty,)+ }
                optional { $($field: $kind $(= $factory)?,)+ }
            }
        }

        impl $name {
            fn export($row: $ty, $lookup: impl FnOnce(Vec<i64>) -> Vec<String>) -> Self {
                let exported = Self {
                    $($key: $row.$key,)+
                    $($field: linked_config!(@value $row.$field $(, $value)?),)+
                };
                exported
            }
        }
    };
    (@value $field:expr) => { $field };
    (@value $field:expr, $value:expr) => { $value };
}

linked_config! {
    GitOpsPingTask from PingTask, task, names {
        required {
            name: String,
            target: String,
        }
        kind: String = "defaults::protocol",
        interval: i64 = "default_interval",
        auto_join: bool,
        expect_code: i64,
        expect_keyword: String,
        card_pin: bool,
        chain: String,
        nodes: Vec<String> => names(task.nodes),
    }
}

linked_config! {
    GitOpsStatusPage from StatusPageRow, page, names {
        required {
            slug: String,
            title: String,
        }
        subtitle: String,
        logo_url: String,
        groups: String,
        nodes: Vec<String> => names(page.node_ids),
        show_hardware: bool,
        show_matrix: bool = "defaults::enabled",
        custom_domain: String,
    }
}

// ---- Pure-Rust YAML Serializer & Parser ----

fn needs_yaml_quotes(s: &str) -> bool {
    const SPECIAL: &str = ":#\"'[]{},&*!|>%@`-?";
    const RESERVED: [&str; 8] = ["true", "false", "null", "~", "yes", "no", "on", "off"];
    s.is_empty()
        || s.starts_with(' ')
        || s.ends_with(' ')
        || RESERVED.iter().any(|word| s.eq_ignore_ascii_case(word))
        || s.parse::<i64>().is_ok()
        || s.parse::<f64>().is_ok()
        || s.chars().any(|ch| ch.is_control() || SPECIAL.contains(ch))
}

fn yaml_scalar(v: &Value) -> String {
    match v {
        Value::Null => "null".into(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => match needs_yaml_quotes(s) {
            false => s.clone(),
            true => {
                let mut quoted = String::with_capacity(s.len() + 2);
                quoted.push('"');
                for ch in s.chars() {
                    match ch {
                        '"' => quoted.push_str("\\\""),
                        '\\' => quoted.push_str("\\\\"),
                        '\n' => quoted.push_str("\\n"),
                        '\r' => quoted.push_str("\\r"),
                        '\t' => quoted.push_str("\\t"),
                        c => quoted.push(c),
                    }
                }
                quoted.push('"');
                quoted
            }
        },
        Value::Array(_) => "[]".into(),
        Value::Object(_) => "{}".into(),
    }
}

// A list object uses "- " in place of the first two spaces only on its
// first property. Every property then has the same child indentation.
fn write_fields(out: &mut String, fields: &Map<String, Value>, pad: &str, list: bool) {
    let indent = pad.len() + if list { 4 } else { 2 };
    for (index, (key, value)) in fields.iter().enumerate() {
        out.push_str(pad);
        if list {
            out.push_str(if index == 0 { "- " } else { "  " });
        }
        out.push_str(key);
        let nested = value.as_array().is_some_and(|a| !a.is_empty())
            || value.as_object().is_some_and(|m| !m.is_empty());
        match nested {
            true => {
                out.push_str(":\n");
                write_yaml_value(out, value, indent);
            }
            false => {
                out.push_str(": ");
                out.push_str(&yaml_scalar(value));
                out.push('\n');
            }
        }
    }
}

fn write_yaml_value(out: &mut String, val: &Value, indent: usize) {
    let pad = " ".repeat(indent);
    match val {
        Value::Object(fields) if !fields.is_empty() => write_fields(out, fields, &pad, false),
        Value::Array(items) => {
            for item in items {
                if let Some(fields) = item.as_object().filter(|m| !m.is_empty()) {
                    write_fields(out, fields, &pad, true);
                } else {
                    out.push_str(&pad);
                    out.push_str("- ");
                    out.push_str(&yaml_scalar(item));
                    out.push('\n');
                }
            }
        }
        scalar => {
            out.push_str(&yaml_scalar(scalar));
            out.push('\n');
        }
    }
}

pub fn to_yaml_string<T: Serialize>(value: &T) -> Result<String> {
    let json_val = serde_json::to_value(value)?;
    let mut doc = String::from("# RustProbe v6.0 Declarative GitOps Configuration\n");
    write_yaml_value(&mut doc, &json_val, 0);
    Ok(doc)
}

#[derive(Clone, Copy)]
struct YamlLine<'a> {
    indent: usize,
    text: &'a str,
}

// Both key separators and comments ignore quoted text. Only double-quoted
// strings interpret a backslash as escaping the following character.
fn separator(line: &str, token: char, accepts: impl Fn(usize) -> bool) -> Option<usize> {
    let mut quote = None;
    let mut chars = line.char_indices();
    while let Some((offset, ch)) = chars.next() {
        match quote {
            Some('"') if ch == '\\' => {
                chars.next();
            }
            Some(end) if ch == end => quote = None,
            None if matches!(ch, '\'' | '"') => quote = Some(ch),
            None if ch == token && accepts(offset) => return Some(offset),
            _other => {}
        }
    }
    None
}

fn preprocess_yaml(input: &str) -> Result<Vec<YamlLine<'_>>> {
    let mut lines = Vec::new();
    for (index, raw) in input.lines().enumerate() {
        let end = separator(raw, '#', |i| i == 0 || raw[..i].ends_with(char::is_whitespace));
        let clean = raw[..end.unwrap_or(raw.len())].trim_end();
        if !matches!(clean.trim(), "" | "---" | "...") {
            let text = clean.trim_start_matches(' ');
            if text.starts_with('\t') {
                bail!("YAML 第 {} 行包含 Tab 缩进，请改用空格", index + 1);
            }
            lines.push(YamlLine { text, indent: clean.len() - text.len() });
        }
    }
    Ok(lines)
}

fn split_key_value(line: &str) -> Option<(&str, &str)> {
    let colon = separator(line, ':', |i| {
        matches!(line.as_bytes().get(i + 1), None | Some(b' ')) && !line[..i].trim().is_empty()
    })?;
    Some((line[..colon].trim(), line[colon + 1..].trim()))
}

fn unquote_yaml_str(s: &str) -> Result<String> {
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        let inner = &s[1..s.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => match chars.next() {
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
                },
                plain => out.push(plain),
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
    match s {
        "null" | "~" | "" => Ok(Value::Null),
        "true" | "false" => Ok(Value::Bool(s == "true")),
        "{}" => Ok(Value::Object(Map::new())),
        _ if s.starts_with('[') && s.ends_with(']') => {
            // Borrow each item from the input. An interior empty field is
            // null; the optional final comma does not create another item.
            let list = s[1..s.len() - 1].trim();
            let mut quote = None;
            let mut start = 0;
            let mut items = Vec::new();
            for (pos, ch) in list.char_indices() {
                match (quote, ch) {
                    (None, '"' | '\'') => quote = Some(ch),
                    (Some(end), c) if end == c => quote = None,
                    (None, ',') => {
                        items.push(parse_yaml_scalar(&list[start..pos], depth + 1)?);
                        start = pos + 1;
                    }
                    _other => {}
                }
            }
            if start < list.len() {
                items.push(parse_yaml_scalar(&list[start..], depth + 1)?);
            }
            Ok(Value::Array(items))
        }
        _ if s.starts_with(['"', '\'']) => unquote_yaml_str(s).map(Value::String),
        plain => {
            let number = plain.parse::<i64>().ok().map(serde_json::Number::from)
                .or_else(|| plain.parse::<f64>().ok().and_then(serde_json::Number::from_f64));
            Ok(number.map_or_else(|| Value::String(plain.to_owned()), Value::Number))
        }
    }
}

struct YamlCursor<'a>(&'a [YamlLine<'a>]);

impl YamlCursor<'_> {
    fn field(&mut self, pair: (&str, &str), child: usize, depth: usize) -> Result<(String, Value)> {
        let key = unquote_yaml_str(pair.0)?;
        let value = match pair.1 {
            "" => self.block(child, depth + 1)?,
            raw => parse_yaml_scalar(raw, depth + 1)?,
        };
        Ok((key, value))
    }

    fn item(&mut self, raw: &str, indent: usize, depth: usize) -> Result<Value> {
        let rest = raw[1..].trim();
        if raw == "-" {
            return self.block(indent + 1, depth + 1);
        }
        let Some(first) = split_key_value(rest) else {
            return parse_yaml_scalar(rest, depth + 1);
        };
        let mut fields = Map::new();
        let (key, value) = self.field(first, indent + 2, depth)?;
        fields.insert(key, value);
        while let Some(&line) = self.0.first().filter(|l| l.indent > indent) {
            let pair = split_key_value(line.text)
                .ok_or_else(|| anyhow!("YAML 列表对象字段格式错误: {}", line.text))?;
            self.0 = &self.0[1..];
            let (key, value) = self.field(pair, line.indent + 1, depth)?;
            fields.insert(key, value);
        }
        Ok(Value::Object(fields))
    }

    fn block(&mut self, minimum: usize, depth: usize) -> Result<Value> {
        if depth > 32 {
            bail!("YAML 嵌套层级过深");
        }
        let Some(&first) = self.0.first().filter(|l| l.indent >= minimum) else {
            return Ok(Value::Null);
        };
        let is_item = |s: &str| s == "-" || s.starts_with("- ");
        let list = is_item(first.text);
        let mut fields = Map::new();
        let mut items = Vec::new();
        while let Some(&line) = self.0.first().filter(|l| l.indent == first.indent && is_item(l.text) == list)
        {
            self.0 = &self.0[1..];
            match list {
                true => items.push(self.item(line.text, line.indent, depth)?),
                false => {
                    let pair =
                        split_key_value(line.text).ok_or_else(|| anyhow!("YAML 键值对格式错误: {}", line.text))?;
                    let (key, value) = self.field(pair, line.indent + 1, depth)?;
                    fields.insert(key, value);
                }
            }
        }
        Ok(if list { Value::Array(items) } else { Value::Object(fields) })
    }
}

// Earlier exports used a different heartbeat section name. Identify the
// collection by the fields emitted by the exporter, never by an arbitrary
// unknown array. Reject ambiguous input rather than discarding any checks.
fn decode_config(mut data: Value) -> Result<GitOpsConfig> {
    if let Some(fields) = data.as_object_mut() {
        let mut alternatives = fields.keys()
            .filter(|key| key.starts_with("push_") && key.as_str() != "push_checks");
        if let Some(name) = alternatives.next().cloned() {
            if alternatives.next().is_some() || fields.contains_key("push_checks") {
                bail!("心跳配置重复，请只保留 push_checks");
            }
            let rows = fields.remove(&name).unwrap_or_default();
            let is_export = rows.as_array().is_some_and(|items| items.iter().all(|item| {
                item["name"].is_string() && item["interval_secs"].is_i64() && item["grace_secs"].is_i64()
            }));
            if !is_export {
                bail!("请核对心跳配置，并使用 push_checks 字段");
            }
            fields.insert("push_checks".to_owned(), rows);
        }
    }
    Ok(serde_json::from_value(data)?)
}

pub fn parse_yaml_or_json(format_hint: &str, content: &str) -> Result<GitOpsConfig> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        bail!("配置内容不能为空");
    }
    if format_hint.eq_ignore_ascii_case("json") || trimmed.starts_with('{') {
        let data = serde_json::from_str(trimmed).map_err(|e| anyhow!("JSON 解析失败: {e}"))?;
        return decode_config(data);
    }
    let lines = preprocess_yaml(trimmed)?;
    if lines.is_empty() {
        return Ok(GitOpsConfig::default());
    }
    let mut cursor = YamlCursor(&lines);
    let val = cursor.block(0, 0)?;
    if let Some(extra) = cursor.0.first() {
        bail!("YAML 根级存在无法解析的剩余行（缩进或结构错误）: {}", extra.text);
    }
    decode_config(val).map_err(|e| anyhow!("YAML 结构校验失败: {e}"))
}

// ---- Export / Import Engine ----

fn active_theme_name(db: &Db) -> String {
    db.get("theme")
        .filter(|name| crate::frontend::valid_short(name))
        .unwrap_or_else(|| "default".into())
}

impl From<crate::db::DomainWatchRow> for GitOpsDomainWatch {
    fn from(row: crate::db::DomainWatchRow) -> Self {
        let crate::db::DomainWatchRow { name, domain, port, expect_dns, interval_secs, alert_days, .. } = row;
        Self { name, domain, port, expect_dns, interval_secs, alert_days }
    }
}

#[cfg(test)]
fn build_export_config(db: &Db) -> Result<GitOpsConfig> {
    build_export_config_with_extra(db, &HashSet::new())
}

fn build_export_config_with_extra(db: &Db, extra_keys: &HashSet<String>) -> Result<GitOpsConfig> {
    let fleet = db.nodes()?;
    let names: HashMap<_, _> = fleet.iter().map(|node| (node.id, &node.name)).collect();
    let lookup = |id: i64| names.get(&id).copied().cloned();
    let linked = |ids: Vec<i64>| ids.into_iter().filter_map(lookup).collect();
    let checks = db.push_checks(false)?;
    let mut check_name_counts: HashMap<&str, usize> = HashMap::new();
    for row in &checks {
        *check_name_counts.entry(row.name.as_str()).or_insert(0) += 1;
    }
    if let Some((&dup, _)) = check_name_counts.iter().find(|(_, &count)| count > 1) {
        bail!("被动心跳名称「{dup}」存在重复，请先重命名后再导出 GitOps");
    }
    let check_names: HashMap<i64, &str> = checks.iter().map(|row| (row.id, row.name.as_str())).collect();
    let tasks = db.ping_tasks()?;
    let mut ping_tasks = Vec::with_capacity(tasks.len());
    for mut task in tasks {
        if let Some(id) = task.chain.trim().strip_prefix("push:").and_then(|s| s.trim().parse::<i64>().ok()) {
            let Some(&check_name) = check_names.get(&id) else {
                bail!("探测任务「{}」引用了不存在的被动心跳 ID {}", task.name, id);
            };
            task.chain = format!("push-name:{check_name}");
        }
        ping_tasks.push(GitOpsPingTask::export(task, linked));
    }
    let domain_watches = db.domain_watches()?.into_iter().map(GitOpsDomainWatch::from).collect();
    let push_checks: Vec<_> = checks
        .into_iter()
        .map(|row| {
            let crate::db::PushCheckRow {
                name, group_name, interval_secs, grace_secs, notify, public, node_id: linked_node, chain, alert_after, ..
            } = row;
            GitOpsPushCheck {
                name, group_name, interval_secs, grace_secs, notify, public,
                node_name: linked_node.and_then(lookup).unwrap_or_default(),
                chain, alert_after,
            }
        })
        .collect::<Vec<_>>();
    let pages = db.status_pages()?;
    let status_pages = pages.into_iter().map(|page| GitOpsStatusPage::export(page, linked)).collect();
    drop(names);
    let git_nodes = fleet.into_iter().map(GitOpsNode::from).collect();
    let theme_key = format!("theme_config:{}", active_theme_name(db));
    let theme_config = db.get(&theme_key)
        .and_then(|raw| serde_json::from_str::<Map<String, Value>>(&raw).ok())
        .and_then(|map| sanitize_theme_config_with_extra(map, false, extra_keys).ok())
        .filter(|clean| !clean.is_empty());

    Ok(GitOpsConfig {
        version: default_version(),
        theme_config,
        nodes: git_nodes,
        ping_tasks,
        domain_watches,
        push_checks,
        status_pages,
    })
}

pub fn apply_gitops_config(app: &Shared, cfg: GitOpsConfig) -> Result<serde_json::Value> {
    if cfg.nodes.len() > 500
        || cfg.ping_tasks.len() > 256
        || cfg.domain_watches.len() > 128
        || cfg.push_checks.len() > 128
        || cfg.status_pages.len() > 32
    {
        bail!("GitOps 配置条目数量超出安全上限");
    }

    let applied = serde_json::json!({
        "nodes": cfg.nodes.len(),
        "ping_tasks": cfg.ping_tasks.len(),
        "domain_watches": cfg.domain_watches.len(),
        "push_checks": cfg.push_checks.len(),
        "status_pages": cfg.status_pages.len(),
        "theme_config": usize::from(cfg.theme_config.is_some()),
    });
    let has_ping_tasks = !cfg.ping_tasks.is_empty();
    let active_theme = active_theme_name(&app.db);
    let mut changed_nodes = Vec::with_capacity(cfg.nodes.len());
    app.db.apply_configuration(|tx| {
        let mut name_to_node_id = config_ids(tx, "node", "name")?;

        for gn in cfg.nodes {
            let name = gn.name.trim().to_owned();
            if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
                bail!("节点名称不合法: {name}");
            }
            if !gn.price.is_finite() || gn.price < 0.0 {
                bail!("节点 {name} 的价格必须为非负有限数值");
            }
            let mut patch = gn.into_patch(name.clone());
            if let Err(msg) = crate::api::validate_patch(&mut patch) {
                bail!("节点 {name} 配置不合法: {msg}");
            }
            let id = match name_to_node_id.entry(name) {
                Entry::Occupied(row) => *row.get(),
                Entry::Vacant(row) => {
                    let node = Node { name: row.key().clone(), public: false, ..Node::default() };
                    *row.insert(app.db.insert_node(tx, &node, &crate::auth::random_token())?)
                }
            };
            if !Db::update_nodes_in(tx, &[id], &patch)? {
                bail!("GitOps 节点更新失败");
            }
            changed_nodes.push(id);
        }

        let resolve_node = |raw: &str| {
            name_to_node_id.get(raw.trim()).copied().ok_or_else(|| anyhow!("未知节点：{raw}"))
        };
        let resolve_all = |list: &[String]| list.iter().map(|n| resolve_node(n)).collect::<Result<Vec<_>>>();
        let mut existing_pms = config_ids(tx, "push_check", "name")?;
        let mut seen_pms = std::collections::HashSet::with_capacity(cfg.push_checks.len());
        for pm in cfg.push_checks {
            let name = import_name(&pm.name, "被动心跳监控", 80)?;
            anyhow::ensure!(seen_pms.insert(name.clone()), "GitOps 配置中存在重复的被动心跳监控名称：{name}");
            let chain = import_chain(&pm.chain, "被动心跳监控", &name)?;
            let linked_node = (!pm.node_name.trim().is_empty())
                .then(|| resolve_node(&pm.node_name))
                .transpose()?;
            let input = PushCheckInput {
                name,
                group_name: pm.group_name.trim().to_owned(),
                interval_secs: pm.interval_secs,
                grace_secs: pm.grace_secs,
                notify: pm.notify,
                public: pm.public,
                node_id: linked_node,
                chain,
                alert_after: pm.alert_after,
            }.bounded();
            upsert(&mut existing_pms, &input.name,
                |id| Db::update_push_check_in(tx, id, &input),
                || app.db.create_push_check_in(tx, &input).map(|(id, _)| id),
            )?;
        }

        let mut existing_tasks = config_ids(tx, "ping_task", "name")?;
        for pt in cfg.ping_tasks {
            let name = import_name(&pt.name, "探测任务", 64)?;
            let kind = pt.kind.trim().to_ascii_lowercase();
            if !matches!(kind.as_str(), "tcp" | "icmp" | "http") {
                bail!("探测任务 {name} 类型不合法: {kind}");
            }
            if !crate::api::valid_probe_target(&kind, pt.target.trim()) {
                bail!("探测任务 {name} 目标地址不合法或指向非公网地址: {}", pt.target);
            }
            let raw_chain = import_chain(&pt.chain, "探测任务", &name)?;
            let chain = match raw_chain.strip_prefix("push-name:") {
                Some(target_name) => {
                    let target_name = target_name.trim();
                    let pm_id = existing_pms.get(target_name).copied()
                        .ok_or_else(|| anyhow!("探测任务 {name} 引用了未知被动心跳监控：{target_name}"))?;
                    format!("push:{pm_id}")
                }
                None => raw_chain,
            };
            let node_ids = resolve_all(&pt.nodes)?;
            let existing_id = existing_tasks.get(&name).copied().unwrap_or(0);
            let task_row = PingTask {
                id: existing_id,
                name: name.clone(),
                target: pt.target.trim().to_owned(),
                interval: pt.interval.clamp(5, 3600),
                nodes: node_ids,
                auto_join: pt.auto_join,
                kind,
                expect_code: pt.expect_code.clamp(0, 599),
                expect_keyword: pt.expect_keyword,
                card_pin: pt.card_pin,
                chain,
                ..PingTask::default()
            };
            let assigned = Db::save_ping_task_in(tx, &task_row)?;
            existing_tasks.insert(name, assigned);
        }

        let mut existing_watches = config_ids(tx, "domain_watch", "name")?;
        for dw in cfg.domain_watches {
            let input = crate::netdiag::validate_domain_watch(dw)
                .map_err(|msg| anyhow!("域名监控配置不合法: {msg}"))?;
            upsert(&mut existing_watches, &input.name,
                |id| Db::update_domain_watch_in(tx, id, &input),
                || Db::create_domain_watch_in(tx, &input),
            )?;
        }

        let mut existing_sps = config_ids(tx, "status_page", "slug")?;
        for sp in cfg.status_pages {
            let node_ids = resolve_all(&sp.nodes)?;
            let input = crate::api::validate_status_page(crate::db::StatusPageInput {
                slug: sp.slug,
                title: sp.title,
                subtitle: sp.subtitle,
                logo_url: sp.logo_url,
                custom_domain: sp.custom_domain,
                base_revision: None,
                groups: Some(sp.groups),
                node_ids: Some(node_ids),
                show_hardware: sp.show_hardware,
                show_matrix: sp.show_matrix,
            })
            .map_err(|msg| anyhow!("状态页配置不合法: {msg}"))?;
            if !input.custom_domain.is_empty() {
                crate::netdiag::validate_watch_domain(&input.custom_domain)?;
            }
            upsert(&mut existing_sps, &input.slug,
                |id| Db::update_status_page_in(tx, id, &input),
                || Db::create_status_page_in(tx, &input),
            )?;
        }

        match cfg.theme_config {
            Some(raw) => {
                let extra = crate::frontend::installed_theme(app, &active_theme)
                    .ok()
                    .flatten()
                    .map(|theme| theme.extra_config_keys())
                    .unwrap_or_default();
                let clean = Value::Object(sanitize_theme_config_with_extra(raw, true, &extra)?);
                crate::db::put_setting(tx, &format!("theme_config:{active_theme}"), &clean.to_string())
            }
            None => Ok(()),
        }
    })?;
    if !changed_nodes.is_empty() {
        crate::agent_ws::push_node_config(app, &changed_nodes);
    }
    if has_ping_tasks {
        crate::agent_ws::push_ping_tasks(app, None);
    }
    app.bust_snapshot();
    Ok(applied)
}

fn import_name(raw: &str, kind: &str, max_len: usize) -> Result<String> {
    let name = raw.trim();
    anyhow::ensure!(!name.is_empty() && name.chars().count() <= max_len, "{kind}名称不合法");
    Ok(name.to_owned())
}

fn import_chain(raw: &str, kind: &str, name: &str) -> Result<String> {
    let chain = raw.trim();
    if chain.chars().count() > 200 || chain.chars().any(char::is_control) {
        bail!("{kind} {name} 链路说明不合法");
    }
    Ok(chain.to_owned())
}

// A repeated key in the same document updates the row created earlier
// in this transaction, not a second row with the same external name.
fn upsert(
    index: &mut HashMap<String, i64>,
    key: &str,
    update: impl FnOnce(i64) -> Result<bool>,
    insert: impl FnOnce() -> Result<i64>,
) -> anyhow::Result<()> {
    match index.get(key) {
        Some(&id) => update(id).map(drop),
        None => insert().map(|id| { index.insert(key.to_owned(), id); }),
    }
}

// Load existing records in ID order within each table, rejecting ambiguous names before
// applying any changes. Never use a last-write-wins map for stored records.
fn config_ids(tx: &rusqlite::Transaction<'_>, table: &str, key: &str) -> Result<HashMap<String, i64>> {
    let mut query = tx.prepare(&format!("SELECT {key}, id FROM {table} ORDER BY id"))?;
    let mut rows = query.query([])?;
    let mut ids = HashMap::new();
    while let Some(rec) = rows.next()? {
        let (name, id) = (rec.get::<_, String>(0)?, rec.get(1)?);
        match ids.entry(name) {
            Entry::Vacant(slot) => { slot.insert(id); }
            Entry::Occupied(slot) => bail!("现有配置名称不唯一，无法安全匹配 {table}：{}", slot.key()),
        }
    }
    Ok(ids)
}

// ---- HTTP Handlers ----

input_models! {
    pub(crate) ExportQuery + Default {
        format: String => (default),
    }
    pub(crate) ImportGitOpsBody {
        format: String => (default),
        content: String,
    }
}

impl ExportQuery {
    fn render(self, db: &Db, extra: &HashSet<String>) -> Result<(&'static str, &'static str, String)> {
        let snapshot = build_export_config_with_extra(db, extra)?;
        match self.format.as_str() {
            fmt if fmt.eq_ignore_ascii_case("json") => {
                let body = serde_json::to_string_pretty(&snapshot)?;
                Ok(("application/json; charset=utf-8", "rustprobe-gitops.json", body))
            }
            _ => to_yaml_string(&snapshot).map(|body| ("text/yaml; charset=utf-8", "rustprobe-gitops.yaml", body)),
        }
    }
}

pub async fn export_gitops(Admin(app): Admin, Query(query): Query<ExportQuery>) -> ApiResult {
    let active = active_theme_name(&app.db);
    let extra = crate::frontend::installed_theme(&app, &active)
        .ok()
        .flatten()
        .map(|theme| theme.extra_config_keys())
        .unwrap_or_default();
    let (mime, file, body) = app.db_task(move |db| query.render(db, &extra)).await.map_err(err)?;
    let disposition = format!("attachment; filename=\"{file}\"");
    let headers = [(header::CONTENT_TYPE, mime), (header::CONTENT_DISPOSITION, disposition.as_str())];
    Ok((headers, body).into_response())
}

pub async fn import_gitops(Admin(app): Admin, body: BodyResult<ImportGitOpsBody>) -> ApiResult<Json<Value>> {
    let input = reply::validated(body, |request| {
        (request.content.len() <= 512 * 1024)
            .then_some(request)
            .ok_or_else(|| bad("GitOps 配置文件体积超过 512 KiB 上限"))
    })?;
    let cfg = parse_yaml_or_json(&input.format, &input.content).map_err(|e| bad(&e.to_string()))?;
    apply_gitops_config(&app, cfg)
        .map(|applied| Json(json!({ "ok": true, "applied": applied })))
        .map_err(|e| match e.downcast_ref::<rusqlite::Error>() {
            Some(_) => err(e),
            None => bad(&e.to_string()),
        })
}

scenarios! {
    shared {
        fn config_fixture() -> Shared {
            std::sync::Arc::new(crate::App::for_test(Db::memory()))
        }
    }

    @check {
        legacy_heartbeat_exports_round_trip_without_duplicate_sections {
            let input = r#"{"push_jobs":[{"name":"daily","interval_secs":600,"grace_secs":60}]}"#;
            let cfg = parse_yaml_or_json("json", input)?;
            assert_eq!(cfg.push_checks[0].name, "daily");
            let yaml = to_yaml_string(&cfg)?;
            assert!(yaml.contains("push_checks:") && !yaml.contains("push_jobs:"));
            assert_eq!(parse_yaml_or_json("yaml", &yaml)?.push_checks[0].interval_secs, 600);
            assert!(parse_yaml_or_json("json", r#"{"push_jobs":[],"push_checks":[]}"#).is_err());
        }

        pure_rust_yaml_round_trips_declarative_gitops_config {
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
                    notify: defaults::enabled(),
                    watch_targets: "systemd:nginx,port:443".into(),
                    probe_extra: 15,
                }],
                ping_tasks: vec![GitOpsPingTask::export(
                    PingTask {
                        auto_join: defaults::enabled(),
                        chain: "HK -> CF".into(),
                        card_pin: true,
                        ..PingTask::fixture(1, "Cloudflare Anycast", "1.1.1.1:443", "tcp", 60)
                    },
                    |ids| {
                        assert_eq!(ids, [1]);
                        vec!["HK-Edge-01".into()]
                    },
                )],
                domain_watches: vec![GitOpsDomainWatch {
                    name: "Main Domain".into(),
                    domain: "status.example.com".into(),
                    port: 443,
                    expect_dns: "93.184.216.34".into(),
                    interval_secs: 3600,
                    alert_days: 14,
                }],
                push_checks: vec![GitOpsPushCheck {
                    name: "Nightly Restic".into(),
                    group_name: "Backup".into(),
                    interval_secs: 86400,
                    grace_secs: 600,
                    ..GitOpsPushCheck::default()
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

            let probe = &sample.ping_tasks[0];
            assert_eq!((probe.expect_code, probe.expect_keyword.as_str()), (0, ""));
            let job = &sample.push_checks[0];
            assert!(job.notify && !job.public && job.node_name.is_empty() && job.chain.is_empty());
            assert_eq!(job.alert_after, 3);
            let yaml = to_yaml_string(&sample)?;
            let decoded = parse_yaml_or_json("yaml", &yaml)?;
            assert_eq!(decoded.nodes.len(), 1);
            assert_eq!(decoded.nodes[0].name, "HK-Edge-01");
            assert_eq!(decoded.nodes[0].group, "APAC: Prime");
            assert_eq!(decoded.nodes[0].public_remark, "CN2 GIA #1");
            assert_eq!(decoded.nodes[0].probe_extra, 15);
            assert_eq!(decoded.ping_tasks[0].nodes, vec!["HK-Edge-01".to_owned()]);
            assert_eq!(decoded.domain_watches[0].domain, "status.example.com");
            assert_eq!(decoded.push_checks[0].interval_secs, 86400);
            assert_eq!(decoded.status_pages[0].custom_domain, "status.example.com");
            let tc = decoded.theme_config.expect("theme_config should round-trip in YAML");
            assert_eq!(tc.get("layout"), Some(&Value::String("s317".into())));
            assert_eq!(tc.get("show_billing"), Some(&Value::Bool(true)));
            let css_expected = Value::String(".surface { border-radius: 12px; }\n.card { opacity: 0.95; }".into());
            assert_eq!(tc.get("custom_css"), Some(&css_expected));
        }

        yaml_parser_rejects_deeply_nested_inline_arrays {
            let nested = format!("nodes: {}{}", "[".repeat(48), "]".repeat(48));
            assert!(parse_yaml_or_json("yaml", &nested).is_err());
        }
    }

    @check(app = config_fixture()) {
        failed_import_leaves_existing_privacy_and_nodes_intact {
            let existing = app.db.seed_node("private", false, "token");
            let cfg: GitOpsConfig = serde_json::from_value(serde_json::json!({
                "nodes": [{"name":"private"}, {"name":"second"}],
                "domain_watches": [{"name":"invalid", "domain":"localhost"}]
            }))?;
            assert!(apply_gitops_config(&app, cfg).is_err());
            assert_eq!(app.db.nodes()?.len(), 1);
            assert!(!app.db.node(existing)?.expect("existing node").public);
            let cfg: GitOpsConfig =
                serde_json::from_value(serde_json::json!({ "nodes": [{"name":"private"}, {"name":"second"}] }))?;
            apply_gitops_config(&app, cfg)?;
            assert!(app.db.nodes()?.iter().all(|node| !node.public));
        }

        gitops_theme_config_sanitizes_secrets_and_rejects_xss {

            // Unknown / secret keys are stripped on export & import
            let raw_theme = r#"{"layout":"s317","card_opacity":0.88,"api_token":"leaked","password":"secret"}"#;
            app.db.set("theme_config:default", raw_theme)?;
            let exported = build_export_config(&app.db)?;
            let tc = exported.theme_config.expect("sanitized theme_config present");
            assert_eq!(tc.get("layout"), Some(&Value::String("s317".into())));
            assert!(tc.get("api_token").is_none());
            assert!(tc.get("password").is_none());

            // Reject dangerous wallpaper URLs & unsafe custom_css rules
            let bad_cases = [
                serde_json::json!({ "theme_config": { "wallpaper_url": "javascript:alert(1)" } }),
                serde_json::json!({ "theme_config": { "wallpaper_url": "https://good.example@evil.example/bg.jpg" } }),
                serde_json::json!({ "theme_config": { "wallpaper_url": "//evil.example.com/bg.jpg" } }),
                serde_json::json!({ "theme_config": { "custom_css": "</style><script>alert(1)</script>" } }),
                serde_json::json!({ "theme_config": { "custom_css": "@import url('https://evil.example/x.css');" } }),
            ];
            for bad in bad_cases {
                let cfg: GitOpsConfig = serde_json::from_value(bad)?;
                assert!(apply_gitops_config(&app, cfg).is_err());
            }

            // Valid theme_config applies cleanly and strips non-allowlisted keys
            let valid_cfg: GitOpsConfig = serde_json::from_value(serde_json::json!({
                "theme_config": {
                    "layout": "s309",
                    "wallpaper_url": "https://cdn.example.com/bg.webp",
                    "secret_token": "must-drop"
                }
            }))?;
            let res = apply_gitops_config(&app, valid_cfg)?;
            assert_eq!(res.get("theme_config"), Some(&Value::Number(1.into())));
            let stored: Map<String, Value> =
                serde_json::from_str(&app.db.get("theme_config:default").expect("saved theme settings"))?;
            assert_eq!(stored.get("layout"), Some(&Value::String("s309".into())));
            assert!(stored.get("secret_token").is_none());
        }

        gitops_rejects_dangerous_logo_url_bad_price_and_invalid_domain_watch {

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
                        logo_url: bad_logo.into(),
                        show_matrix: true,
                        ..GitOpsStatusPage::default()
                    }],
                    ..GitOpsConfig::default()
                };
                assert!(apply_gitops_config(&app, cfg).is_err(), "logo_url should be rejected: {bad_logo}");
            }

            for bad_price in [f64::NAN, f64::INFINITY, -1.0] {
                let mut cfg: GitOpsConfig =
                    serde_json::from_value(serde_json::json!({ "nodes": [{"name": "n1"}] }))?;
                cfg.nodes[0].price = bad_price;
                assert!(apply_gitops_config(&app, cfg).is_err(), "price should be rejected: {bad_price}");
            }

            let empty_watch_name: GitOpsConfig = serde_json::from_value(serde_json::json!({
                "domain_watches": [{"name": "   ", "domain": "example.com"}]
            }))?;
            assert!(apply_gitops_config(&app, empty_watch_name).is_err());

            let private_expect_dns: GitOpsConfig = serde_json::from_value(serde_json::json!({
                "domain_watches": [{"name": "Main", "domain": "example.com", "expect_dns": "127.0.0.1"}]
            }))?;
            assert!(apply_gitops_config(&app, private_expect_dns).is_err());

            assert!(parse_yaml_or_json("yaml", "version: 1\n- stray-root-item").is_err());
        }

        gitops_remaps_push_relay_ids_across_databases {
            let mk_check = |name: &str, group: &str, notify_flag: bool| PushCheckInput {
                name: name.into(),
                group_name: group.into(),
                interval_secs: 60,
                grace_secs: 15,
                notify: notify_flag,
                public: false,
                node_id: None,
                chain: String::new(),
                alert_after: 1,
            };
            let (pm_id, _) = app.db.create_push_check(&mk_check("relay-target", "prod", true))?;
            let node_id = app.db.create_node(&Node {
                name: "relay-node".into(),
                currency: "USD".into(),
                billing_cycle: "monthly".into(),
                traffic_mode: "both".into(),
                traffic_reset_day: 1,
                ..Node::default()
            }, "tok-relay")?;
            let mut probe_spec = PingTask::fixture(node_id, "relay-probe", "1.1.1.1:443", "tcp", 60);
            probe_spec.chain = format!("push:{pm_id}");
            app.db.save_ping_task(&probe_spec)?;
            let exported = build_export_config(&app.db)?;
            assert_eq!(exported.ping_tasks[0].chain, "push-name:relay-target");

            let dest = config_fixture();
            let _offset = dest.db.create_push_check(&mk_check("other-check", "prod", false))?;
            apply_gitops_config(&dest, exported)?;
            let dest_checks = dest.db.push_checks(false)?;
            let target_id = dest_checks.iter().find(|c| c.name == "relay-target").expect("remapped check").id;
            assert_ne!(target_id, pm_id);
            let dest_tasks = dest.db.ping_tasks()?;
            assert_eq!(dest_tasks[0].chain, format!("push:{target_id}"));

            // 80-char push check name round-trips cleanly
            let long_name = "p".repeat(80);
            let mut long_cfg = GitOpsConfig {
                version: default_version(),
                push_checks: vec![GitOpsPushCheck {
                    name: long_name.clone(),
                    group_name: String::new(),
                    interval_secs: 60,
                    grace_secs: 15,
                    notify: false,
                    public: false,
                    node_name: String::new(),
                    chain: String::new(),
                    alert_after: 1,
                }],
                ..GitOpsConfig::default()
            };
            apply_gitops_config(&dest, long_cfg.clone())?;
            assert!(dest.db.push_checks(false)?.iter().any(|c| c.name == long_name));

            // Duplicate push_checks in import are rejected
            long_cfg.push_checks.push(long_cfg.push_checks[0].clone());
            assert!(apply_gitops_config(&dest, long_cfg).is_err());

            // Dangling push:<id> reference is rejected on export
            let mut dangling = PingTask::fixture(node_id, "dangling-relay", "1.1.1.1:443", "tcp", 60);
            dangling.chain = "push:999999".into();
            app.db.save_ping_task(&dangling)?;
            assert!(build_export_config(&app.db).is_err());

            // Duplicate push_check names in DB are rejected on export
            let dup_app = config_fixture();
            for _ in 0..2 {
                dup_app.db.create_push_check(&mk_check("dup-check", "", false))?;
            }
            assert!(build_export_config(&dup_app.db).is_err());
        }

        replaced_default_theme_keeps_declared_extension_keys_safely {
            // Built-in default theme exposes no extra keys beyond ALLOWED_THEME_KEYS
            let builtin = crate::frontend::installed_theme(&app, "default")?.expect("builtin default");
            assert!(builtin.extra_config_keys().is_empty());

            // Disk-replaced default theme manifest extracts only valid declared extension keys
            let replaced: crate::frontend::Theme = serde_json::from_value(serde_json::json!({
                "name": "Custom Default",
                "short": "default",
                "description": "",
                "version": "1.0.0",
                "author": "test",
                "url": "",
                "config": [
                    { "type": "title", "label": "Extra" },
                    { "key": "brand_badge", "type": "string" },
                    { "key": "hero_url", "type": "string" },
                    { "key": "accent_css", "type": "string" },
                    { "key": "bad key!", "type": "string" }
                ]
            }))?;
            let extra = replaced.extra_config_keys();
            assert!(extra.contains("brand_badge") && extra.contains("hero_url") && extra.contains("accent_css"));
            assert!(!extra.contains("bad key!"));

            let raw: Map<String, Value> = serde_json::from_value(serde_json::json!({
                "layout": "s317",
                "brand_badge": "Custom Studio",
                "hero_url": "https://cdn.example.com/hero.webp",
                "accent_css": ".hero { color: #10b981; }",
                "undeclared_key": "dropped"
            }))?;
            let clean = sanitize_theme_config_with_extra(raw, true, &extra)?;
            assert_eq!(clean.get("brand_badge").and_then(Value::as_str), Some("Custom Studio"));
            assert_eq!(clean.get("hero_url").and_then(Value::as_str), Some("https://cdn.example.com/hero.webp"));
            assert!(!clean.contains_key("undeclared_key"));

            // Declared URL / CSS / HTML-like extension keys still reject unsafe values (camelCase included)
            let bad_url: Map<String, Value> = serde_json::from_value(serde_json::json!({
                "hero_url": "javascript:alert(1)"
            }))?;
            assert!(sanitize_theme_config_with_extra(bad_url, true, &extra).is_err());

            let bad_css: Map<String, Value> = serde_json::from_value(serde_json::json!({
                "accent_css": "@import url(https://evil.example/x.css);"
            }))?;
            assert!(sanitize_theme_config_with_extra(bad_css, true, &extra).is_err());

            let bad_html: Map<String, Value> = serde_json::from_value(serde_json::json!({
                "brand_badge": "<script>alert(1)</script>"
            }))?;
            assert!(sanitize_theme_config_with_extra(bad_html, true, &extra).is_err());

            // End-to-end GitOps export -> import roundtrip preserves disk-replaced default theme extension keys
            let themes_root = crate::TempDir::new("gitops-replaced-default");
            let theme_dir = themes_root.0.join("default");
            std::fs::create_dir_all(theme_dir.join("dist"))?;
            std::fs::write(theme_dir.join("dist/index.html"), "<!doctype html>")?;
            std::fs::write(theme_dir.join("theme.json"), serde_json::json!({
                "name": "Replaced Default",
                "short": "default",
                "description": "",
                "version": "1.0.0",
                "author": "test",
                "url": "",
                "config": [
                    { "key": "brandBadge", "type": "string" },
                    { "key": "heroUrl", "type": "string" }
                ]
            }).to_string())?;

            let mut src_app = App::isolated();
            src_app.web.themes = themes_root.0.clone();
            src_app.db.set("theme_config:default", &serde_json::json!({
                "layout": "s317",
                "brandBadge": "Studio V1",
                "heroUrl": "https://cdn.example.com/bg.webp"
            }).to_string())?;
            let src_extra = crate::frontend::installed_theme(&src_app, "default")?.unwrap().extra_config_keys();
            let exported = build_export_config_with_extra(&src_app.db, &src_extra)?;
            assert_eq!(
                exported.theme_config.as_ref().and_then(|m| m.get("brandBadge")).and_then(Value::as_str),
                Some("Studio V1")
            );

            let mut dst_app = App::isolated();
            dst_app.web.themes = themes_root.0.clone();
            let dst_shared = std::sync::Arc::new(dst_app);
            apply_gitops_config(&dst_shared, exported)?;
            let stored: Map<String, Value> = serde_json::from_str(&dst_shared.db.get("theme_config:default").unwrap())?;
            assert_eq!(stored.get("brandBadge").and_then(Value::as_str), Some("Studio V1"));
            assert_eq!(stored.get("heroUrl").and_then(Value::as_str), Some("https://cdn.example.com/bg.webp"));
        }
    }
}
