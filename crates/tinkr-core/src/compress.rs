use crate::{
    defaults,
    filters::{kinds, verify},
    outliers,
    recall::{self, RecallStore},
    tokenizer::{self, TokenizerKind},
};
use regex::Regex;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayloadKind {
    Json,
    Jsonl,
    Html,
    Xml,
    Diff,
    Csv,
    Table,
    Logs,
    Markdown,
    Yaml,
    Code,
    Text,
}

static MD_TABLE_SEP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\|?\s*:?-{2,}:?\s*(?:\|\s*:?-{2,}:?\s*)+\|?\s*$").unwrap());
static PSQL_SEP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*-{2,}(?:\+-{2,})+\s*$").unwrap());
static ASCII_BOX_BORDER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*\+[-+=]+\+\s*$").unwrap());
static PS_FT_SEP: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*-{2,}(?:\s{2,}-{2,})+\s*$").unwrap());
static PS_FL_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[A-Za-z_][\w.-]{0,40}\s+:\s").unwrap());
static XML_TAG_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^<[A-Za-z_][\w:.-]*(?:\s|>|/>)").unwrap());
static MD_HEADING: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^#{1,6}\s+\S").unwrap());
static MD_LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\[[^\]]+\]\([^)]+\)").unwrap());
static YAML_KV: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*(?:-\s+)?[A-Za-z_][\w./-]*\s*:\s*(?:.*)?$").unwrap());
static TOML_HEADER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*\[\[?[A-Za-z0-9_.-]+\]?\]\s*$").unwrap());
static TOML_KV: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*[A-Za-z0-9_.-]+\s*=\s*.+$").unwrap());

fn is_unicode_box_border(l: &str) -> bool {
    let t = l.trim();
    !t.is_empty()
        && t.chars()
            .all(|c| matches!(c, '┌' | '┬' | '┐' | '├' | '┼' | '┤' | '└' | '┴' | '┘' | '─' | '═' | '╔' | '╦' | '╗' | '╠' | '╬' | '╣' | '╚' | '╩' | '╝' | ' '))
}

fn looks_like_table(lines: &[&str]) -> bool {
    let non_empty: Vec<&str> = lines
        .iter()
        .copied()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .collect();
    if non_empty.len() < 4 {
        return false;
    }
    let tabs: Vec<usize> = non_empty.iter().take(20).map(|l| l.matches('\t').count()).collect();
    if tabs.len() >= 5 && tabs[0] >= 2 && tabs.iter().all(|&c| c == tabs[0]) {
        return true;
    }
    if non_empty.iter().take(4).any(|l| MD_TABLE_SEP.is_match(l.trim()))
        && non_empty.iter().take(20).filter(|l| l.contains('|')).count() * 2 >= non_empty.len().min(20)
    {
        return true;
    }
    if non_empty.iter().take(6).any(|l| PSQL_SEP.is_match(l.trim()))
        && non_empty.iter().take(20).filter(|l| l.contains('|')).count() >= 4
    {
        return true;
    }
    let box_hits = non_empty
        .iter()
        .take(25)
        .filter(|l| {
            ASCII_BOX_BORDER.is_match(l)
                || PSQL_SEP.is_match(l)
                || is_unicode_box_border(l)
                || l.trim_start().starts_with('|')
                || l.trim_start().starts_with('\u{2502}')
        })
        .count();
    if box_hits >= 4 {
        return true;
    }
    if non_empty.len() >= 5 && non_empty.iter().take(6).any(|l| PS_FT_SEP.is_match(l)) {
        return true;
    }
    let fl_hits = non_empty
        .iter()
        .take(30)
        .filter(|l| PS_FL_LINE.is_match(l.trim_start()))
        .count();
    fl_hits >= 4 && lines.iter().take(40).any(|l| l.trim().is_empty())
}

fn looks_like_diff(t: &str) -> bool {
    if t.starts_with("diff --git ") || t.contains("\ndiff --git ") {
        return true;
    }
    let mut has_minus = false;
    let mut has_plus = false;
    let mut has_hunk = false;
    for l in t.lines().take(30) {
        if l.starts_with("--- ") {
            has_minus = true;
        } else if l.starts_with("+++ ") {
            has_plus = true;
        } else if l.starts_with("@@ ") {
            has_hunk = true;
        }
    }
    has_minus && has_plus && has_hunk
}

fn looks_like_markdown(lines: &[&str]) -> bool {
    let mut headings = 0usize;
    let mut callouts_or_links = 0usize;
    let mut fences = 0usize;
    let has_frontmatter = lines.first().is_some_and(|l| l.trim() == "---")
        && lines.iter().skip(1).take(30).any(|l| l.trim() == "---");
    for l in lines.iter().take(60) {
        let lt = l.trim_start();
        if MD_HEADING.is_match(lt) {
            headings += 1;
        } else if lt.starts_with("> [!") || MD_LINK.is_match(lt) {
            callouts_or_links += 1;
        } else if lt.starts_with("```") || lt.starts_with("~~~") {
            fences += 1;
        }
    }
    (has_frontmatter && (headings >= 1 || callouts_or_links >= 1))
        || headings >= 2
        || (headings >= 1 && (callouts_or_links >= 2 || fences >= 2))
        || callouts_or_links >= 3
}

fn looks_like_yaml_or_toml(lines: &[&str]) -> bool {
    let sample: Vec<&str> = lines
        .iter()
        .copied()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty() && !l.trim_start().starts_with('#'))
        .take(25)
        .collect();
    if sample.len() < 5 {
        return false;
    }
    let toml_hits = sample
        .iter()
        .filter(|l| TOML_HEADER.is_match(l) || TOML_KV.is_match(l))
        .count();
    if sample.iter().any(|l| TOML_HEADER.is_match(l)) && toml_hits * 2 >= sample.len() {
        return true;
    }
    let yaml_hits = sample
        .iter()
        .filter(|l| {
            let t = l.trim();
            t == "---"
                || t.starts_with("- ")
                || (YAML_KV.is_match(l) && !t.starts_with("http:") && !t.starts_with("https:"))
        })
        .count();
    yaml_hits * 5 >= sample.len() * 3
}

pub fn detect_kind(s: &str) -> PayloadKind {
    let t = s.trim();
    if ((t.starts_with('{') && t.ends_with('}')) || (t.starts_with('[') && t.ends_with(']')))
        && serde_json::from_str::<Value>(t).is_ok()
    {
        return PayloadKind::Json;
    }
    let lower: String = t.chars().take(512).collect::<String>().to_ascii_lowercase();
    if lower.contains("<!doctype html")
        || lower.contains("<html")
        || lower.contains("<head")
        || lower.contains("<body")
        || (lower.contains("<div") && lower.contains("</div>"))
    {
        return PayloadKind::Html;
    }
    let lines: Vec<&str> = t.lines().take(80).collect();
    if t.starts_with("<?xml")
        || (t.starts_with('<')
            && lines
                .iter()
                .take(25)
                .filter(|l| XML_TAG_LINE.is_match(l.trim_start()))
                .count()
                >= 5)
    {
        return PayloadKind::Xml;
    }
    if looks_like_diff(t) {
        return PayloadKind::Diff;
    }
    let non_empty_20: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| !l.trim().is_empty())
        .take(20)
        .collect();
    if non_empty_20.len() >= 5
        && non_empty_20.iter().all(|l| {
            let lt = l.trim();
            lt.starts_with('{') && lt.ends_with('}') && serde_json::from_str::<Value>(lt).is_ok()
        })
    {
        return PayloadKind::Jsonl;
    }
    if non_empty_20.len() >= 5 {
        let commas: Vec<usize> = non_empty_20.iter().map(|l| l.matches(',').count()).collect();
        if commas[0] >= 2 && commas.iter().all(|&c| c == commas[0]) {
            return PayloadKind::Csv;
        }
    }
    if looks_like_markdown(&lines) {
        return PayloadKind::Markdown;
    }
    if looks_like_table(&lines) {
        return PayloadKind::Table;
    }
    if outliers::looks_like_logs(t) {
        return PayloadKind::Logs;
    }
    if looks_like_yaml_or_toml(&lines) {
        return PayloadKind::Yaml;
    }
    if lines.len() >= 5 {
        let code_hits = lines
            .iter()
            .take(20)
            .filter(|l| {
                let lt = l.trim_start();
                lt.starts_with("fn ")
                    || lt.starts_with("pub ")
                    || lt.starts_with("def ")
                    || lt.starts_with("class ")
                    || lt.starts_with("function ")
                    || lt.starts_with("import ")
                    || lt.starts_with("const ")
                    || lt.ends_with('{')
                    || lt.ends_with(';')
            })
            .count();
        if code_hits * 3 >= lines.len().min(20) {
            return PayloadKind::Code;
        }
    }
    PayloadKind::Text
}

const MAX_JSON_DEPTH: usize = 64;
const MAX_INNER_COMPRESS_DEPTH: usize = 4;

fn elide_base64_or_data_uri(s: &str) -> Option<String> {
    if let Some(rest) = s.strip_prefix("data:") {
        if let Some((meta, payload)) = rest.split_once(";base64,") {
            if payload.len() >= 256 && !verify::is_critical(meta) {
                return Some(format!(
                    "[data:{meta};base64 omitted, {} bytes]",
                    payload.len()
                ));
            }
        }
    }
    if s.len() >= 512
        && !s.contains("://")
        && !s.starts_with('/')
        && !s.starts_with("C:\\")
        && !verify::is_critical(s)
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'-' | b'_'))
    {
        let mut has_upper = false;
        let mut has_lower = false;
        let mut has_digit = false;
        for b in s.bytes().take(256) {
            has_upper |= b.is_ascii_uppercase();
            has_lower |= b.is_ascii_lowercase();
            has_digit |= b.is_ascii_digit();
        }
        if (has_upper && has_lower && has_digit) || s.ends_with('=') {
            return Some(format!("[base64 omitted, {} bytes]", s.len()));
        }
    }
    None
}

fn compress_inner_string(s: &str, depth: usize) -> Option<String> {
    if depth >= MAX_INNER_COMPRESS_DEPTH || s.len() < 1200 {
        return None;
    }
    if let Some(elided) = elide_base64_or_data_uri(s) {
        return Some(elided);
    }
    let (_, cand) = compress_body_at_depth(s, 2, depth + 1)?;
    if cand.len() * 100 <= s.len() * 80 && verify_compressed(s, &cand, 0) {
        Some(cand)
    } else {
        None
    }
}

fn compact_json_map(
    map: &serde_json::Map<String, Value>,
    depth: usize,
) -> serde_json::Map<String, Value> {
    let mut out = serde_json::Map::new();
    for (k, val) in map {
        if !val.is_null() {
            out.insert(k.clone(), compact_json_value(val, depth + 1));
        }
    }
    if out.len() <= 12 {
        return out;
    }
    let entries: Vec<(String, Value)> = out.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let shapes: Vec<String> = entries
        .iter()
        .map(|(_, v)| outliers::json_value_shape(v, 0))
        .collect();
    let mut freq: HashMap<&str, usize> = HashMap::new();
    for shp in &shapes {
        *freq.entry(shp.as_str()).or_insert(0) += 1;
    }
    let max_freq = freq.values().copied().max().unwrap_or(0);
    if max_freq * 10 < entries.len() * 6 {
        return out;
    }
    let len = entries.len();
    let mut seen: HashSet<&str> = HashSet::new();
    let mut keep = vec![false; len];
    keep[0] = true;
    keep[len - 1] = true;
    for i in 0..len {
        let (ref k, ref v) = entries[i];
        let shp = shapes[i].as_str();
        if seen.insert(shp)
            || freq.get(shp).copied().unwrap_or(0) <= 3
            || outliers::json_kv_is_critical(k, v)
            || outliers::json_contains_critical(v)
        {
            keep[i] = true;
        }
    }
    let mut compact = serde_json::Map::new();
    let mut omitted = 0usize;
    for (i, (k, v)) in entries.into_iter().enumerate() {
        if keep[i] {
            compact.insert(k, v);
        } else {
            omitted += 1;
        }
    }
    if omitted > 0 {
        let note_key = if compact.contains_key("_omitted") {
            "_tinkr_omitted"
        } else {
            "_omitted"
        };
        compact.insert(
            note_key.to_string(),
            Value::String(format!("[{omitted} similar entries omitted]")),
        );
    }
    compact
}

fn compact_json_value(v: &Value, depth: usize) -> Value {
    if depth >= MAX_JSON_DEPTH {
        return v.clone();
    }
    match v {
        Value::Array(arr) if arr.len() > 12 => {
            Value::Array(outliers::compact_json_array(arr, depth, &compact_json_value))
        }
        Value::Array(arr) => Value::Array(
            arr.iter()
                .map(|x| compact_json_value(x, depth + 1))
                .collect(),
        ),
        Value::Object(map) => Value::Object(compact_json_map(map, depth)),
        Value::String(s) => {
            if let Some(elided) = elide_base64_or_data_uri(s) {
                Value::String(elided)
            } else if let Some(inner) = compress_inner_string(s, depth) {
                Value::String(inner)
            } else {
                v.clone()
            }
        }
        other => other.clone(),
    }
}

fn compress_json_at_depth(s: &str, depth: usize) -> Option<String> {
    let v: Value = serde_json::from_str(s).ok()?;
    let c = compact_json_value(&v, depth);
    serde_json::to_string(&c).ok()
}

fn compress_jsonl(s: &str) -> String {
    let compact_line = |l: &str| -> String {
        if let Ok(v) = serde_json::from_str::<Value>(l) {
            serde_json::to_string(&compact_json_value(&v, 0)).unwrap_or_else(|_| l.to_string())
        } else {
            l.to_string()
        }
    };
    outliers::compress_jsonl_preserving_outliers(s, compact_line)
}

static SCRIPT_STYLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?is)<script[^>]*>.*?</script>|<style[^>]*>.*?</style>|<svg[^>]*>.*?</svg>|<noscript[^>]*>.*?</noscript>").unwrap()
});
static TAGS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<[^>]+>").unwrap());
static WS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[ \t]{2,}").unwrap());

fn compress_html(s: &str) -> String {
    let no_scripts = SCRIPT_STYLE.replace_all(s, " ");
    let no_tags = TAGS.replace_all(&no_scripts, "\n");
    let lines: Vec<String> = no_tags
        .lines()
        .map(|l| WS.replace_all(l.trim(), " ").into_owned())
        .filter(|l| !l.is_empty())
        .collect();
    kinds::generic(&lines.join("\n"), true)
}

fn select_table_row_keeps(
    rows: &[Vec<String>],
    raw_lines: &[&str],
    head: usize,
    tail: usize,
) -> Vec<bool> {
    let n = rows.len();
    let mut keep = vec![false; n];
    if n <= head + tail + 4 {
        keep.fill(true);
        return keep;
    }
    for k in keep.iter_mut().take(head.min(n)) {
        *k = true;
    }
    for k in keep.iter_mut().skip(n.saturating_sub(tail)) {
        *k = true;
    }

    let mut lengths: Vec<usize> = raw_lines.iter().map(|l| l.len()).collect();
    lengths.sort_unstable();
    let med = lengths[lengths.len() / 2].max(1);
    let len_thresh = med.saturating_mul(3).max(160);

    let max_cols = rows.iter().map(Vec::len).max().unwrap_or(0).min(16);
    let mut col_freq: Vec<HashMap<&str, usize>> = vec![HashMap::new(); max_cols];
    for r in rows {
        for (c, cf) in col_freq.iter_mut().enumerate().take(max_cols) {
            if let Some(cell) = r.get(c) {
                *cf.entry(cell.trim()).or_insert(0) += 1;
            }
        }
    }
    let low_card: Vec<bool> = col_freq
        .iter()
        .map(|m| m.len() >= 2 && m.len() <= 10)
        .collect();

    for (i, r) in rows.iter().enumerate() {
        if verify::is_critical(raw_lines[i]) || raw_lines[i].len() > len_thresh {
            keep[i] = true;
            continue;
        }
        for (c, is_lc) in low_card.iter().enumerate().take(max_cols) {
            if *is_lc {
                if let Some(cell) = r.get(c) {
                    if col_freq[c].get(cell.trim()).copied().unwrap_or(0) <= 3 {
                        keep[i] = true;
                        break;
                    }
                }
            }
        }
    }
    keep
}

fn compress_delimited_rows(
    header_lines: Vec<String>,
    data_rows: &[&str],
    formatted_rows: &[String],
    cells: &[Vec<String>],
    footer_lines: Vec<String>,
    omit_fmt: impl Fn(usize) -> String,
) -> String {
    let keep = select_table_row_keeps(cells, data_rows, 8, 5);
    let mut out = header_lines;
    let mut omitted = 0usize;
    for (i, &k) in keep.iter().enumerate() {
        if k {
            if omitted > 0 {
                out.push(omit_fmt(omitted));
                omitted = 0;
            }
            out.push(formatted_rows[i].clone());
        } else {
            omitted += 1;
        }
    }
    if omitted > 0 {
        out.push(omit_fmt(omitted));
    }
    out.extend(footer_lines);
    out.join("\n")
}

fn compress_csv(s: &str) -> String {
    let lines: Vec<&str> = s.lines().filter(|l| !l.trim().is_empty()).collect();
    if lines.len() <= 20 {
        return s.to_string();
    }
    let data = &lines[1..];
    let cells: Vec<Vec<String>> = data
        .iter()
        .map(|l| l.split(',').map(|c| c.trim().to_string()).collect())
        .collect();
    let formatted: Vec<String> = data.iter().map(|l| l.trim_end().to_string()).collect();
    compress_delimited_rows(
        vec![lines[0].trim_end().to_string()],
        data,
        &formatted,
        &cells,
        vec![],
        |n| format!("[{n} rows omitted]"),
    )
}

fn normalize_pipe_row(l: &str) -> String {
    let stripped = l
        .trim()
        .trim_start_matches(['|', '\u{2502}'])
        .trim_end_matches(['|', '\u{2502}']);
    let cols: Vec<&str> = stripped
        .split(['|', '\u{2502}'])
        .map(str::trim)
        .collect();
    format!("| {} |", cols.join(" | "))
}

fn split_pipe_cells(l: &str) -> Vec<String> {
    l.trim()
        .trim_start_matches(['|', '\u{2502}'])
        .trim_end_matches(['|', '\u{2502}'])
        .split(['|', '\u{2502}'])
        .map(|c| c.trim().to_string())
        .collect()
}

fn compress_ps_format_list(s: &str) -> String {
    let mut blocks: Vec<Vec<&str>> = Vec::new();
    let mut cur: Vec<&str> = Vec::new();
    for l in s.lines() {
        let t = l.trim();
        if t.is_empty() {
            if !cur.is_empty() {
                blocks.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(t);
        }
    }
    if !cur.is_empty() {
        blocks.push(cur);
    }
    if blocks.len() <= 10 {
        return s.to_string();
    }

    let formatted_blocks: Vec<String> = blocks
        .iter()
        .map(|b| {
            b.iter()
                .map(|l| {
                    if let Some((k, v)) = l.split_once(':') {
                        format!("{} : {}", k.trim(), v.trim())
                    } else {
                        (*l).to_string()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n")
        })
        .collect();
    let joined_lines: Vec<&str> = formatted_blocks.iter().map(String::as_str).collect();
    let kv_cells: Vec<Vec<String>> = blocks
        .iter()
        .map(|b| {
            b.iter()
                .filter_map(|l| l.split_once(':').map(|(_, v)| v.trim().to_string()))
                .collect()
        })
        .collect();
    let keep = select_table_row_keeps(&kv_cells, &joined_lines, 5, 3);
    let mut out = Vec::new();
    let mut omitted = 0usize;
    for (i, &k) in keep.iter().enumerate() {
        if k {
            if omitted > 0 {
                out.push(format!("[{omitted} records omitted]"));
                omitted = 0;
            }
            out.push(formatted_blocks[i].clone());
        } else {
            omitted += 1;
        }
    }
    if omitted > 0 {
        out.push(format!("[{omitted} records omitted]"));
    }
    out.join("\n\n")
}

fn compress_table(s: &str) -> String {
    let raw_lines: Vec<&str> = s.lines().collect();
    let non_empty: Vec<&str> = raw_lines
        .iter()
        .copied()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .collect();
    if non_empty.is_empty() {
        return s.to_string();
    }

    let fl_hits = non_empty
        .iter()
        .take(30)
        .filter(|l| PS_FL_LINE.is_match(l.trim_start()))
        .count();
    if fl_hits >= 4 && !non_empty.iter().take(6).any(|l| PS_FT_SEP.is_match(l)) {
        return compress_ps_format_list(s);
    }

    let tabs: Vec<usize> = non_empty.iter().take(20).map(|l| l.matches('\t').count()).collect();
    if tabs.len() >= 5 && tabs[0] >= 2 && tabs.iter().all(|&c| c == tabs[0]) {
        let data = &non_empty[1..];
        let cells: Vec<Vec<String>> = data
            .iter()
            .map(|l| l.split('\t').map(|c| c.trim().to_string()).collect())
            .collect();
        let formatted: Vec<String> = data.iter().map(|l| l.trim_end().to_string()).collect();
        return compress_delimited_rows(
            vec![non_empty[0].trim_end().to_string()],
            data,
            &formatted,
            &cells,
            vec![],
            |n| format!("[{n} rows omitted]"),
        );
    }

    if let Some(sep_idx) = non_empty.iter().take(6).position(|l| PS_FT_SEP.is_match(l)) {
        if sep_idx >= 1 {
            static GAP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r" {2,}").unwrap());
            let header = vec![
                GAP.replace_all(non_empty[sep_idx - 1].trim(), "\t").into_owned(),
            ];
            let data = &non_empty[sep_idx + 1..];
            let cells: Vec<Vec<String>> = data
                .iter()
                .map(|l| GAP.split(l.trim()).map(|c| c.trim().to_string()).collect())
                .collect();
            let formatted: Vec<String> = data
                .iter()
                .map(|l| GAP.replace_all(l.trim(), "\t").into_owned())
                .collect();
            return compress_delimited_rows(
                header,
                data,
                &formatted,
                &cells,
                vec![],
                |n| format!("[{n} rows omitted]"),
            );
        }
    }

    static ROW_FOOTER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\(\d+\s+rows?\)$").unwrap());
    let mut footer: Vec<String> = Vec::new();
    let mut content: Vec<&str> = Vec::new();
    for &l in &non_empty {
        let lt = l.trim();
        if ASCII_BOX_BORDER.is_match(lt) || is_unicode_box_border(lt) {
            continue;
        }
        if ROW_FOOTER.is_match(lt) {
            footer.push(lt.to_string());
            continue;
        }
        content.push(l);
    }
    if content.len() < 3 {
        return s.to_string();
    }

    let mut header_lines: Vec<String> = Vec::new();
    let mut data_start = 1usize;
    let first_is_pipe = content[0].contains('|') || content[0].contains('\u{2502}');
    if first_is_pipe {
        header_lines.push(normalize_pipe_row(content[0]));
    } else {
        header_lines.push(content[0].trim().to_string());
    }
    if content.len() > 1
        && (MD_TABLE_SEP.is_match(content[1].trim()) || PSQL_SEP.is_match(content[1].trim()))
    {
        if MD_TABLE_SEP.is_match(content[1].trim()) {
            header_lines.push(content[1].trim().to_string());
        }
        data_start = 2;
    }

    let data: Vec<&str> = content[data_start..]
        .iter()
        .copied()
        .filter(|l| !MD_TABLE_SEP.is_match(l.trim()) && !PSQL_SEP.is_match(l.trim()))
        .collect();
    if data.is_empty() {
        return s.to_string();
    }
    let cells: Vec<Vec<String>> = data.iter().map(|l| split_pipe_cells(l)).collect();
    let formatted: Vec<String> = data
        .iter()
        .map(|l| {
            if l.contains('|') || l.contains('\u{2502}') {
                normalize_pipe_row(l)
            } else {
                l.trim().to_string()
            }
        })
        .collect();

    compress_delimited_rows(
        header_lines,
        &data,
        &formatted,
        &cells,
        footer,
        |n| format!("[{n} rows omitted]"),
    )
}

fn compress_diff(s: &str, level: u8) -> String {
    let lines: Vec<&str> = s.lines().collect();
    let mut out: Vec<String> = Vec::new();
    let keep_context = level < 3;
    let mut keep = vec![false; lines.len()];
    let mut in_hunk = false;
    let mut cur_lockfile: Option<String> = None;

    for (i, l) in lines.iter().enumerate() {
        if let Some(rest) = l.strip_prefix("diff --git ") {
            let path = rest
                .split_whitespace()
                .nth(1)
                .and_then(|b| b.strip_prefix("b/").or(Some(b)))
                .unwrap_or(rest);
            cur_lockfile = kinds::is_lockfile(path).then(|| path.to_string());
            keep[i] = true;
            in_hunk = false;
        } else if l.starts_with("--- ") || l.starts_with("+++ ") {
            if cur_lockfile.is_none() {
                if let Some(p) = l.strip_prefix("+++ b/").or_else(|| l.strip_prefix("+++ ")) {
                    if kinds::is_lockfile(p.trim()) {
                        cur_lockfile = Some(p.trim().to_string());
                    }
                }
            }
            keep[i] = true;
        } else if l.starts_with("@@") {
            keep[i] = cur_lockfile.is_none();
            in_hunk = true;
        } else if l.starts_with("rename ")
            || l.starts_with("new file")
            || l.starts_with("deleted file")
            || l.starts_with("Binary files")
        {
            keep[i] = true;
        } else if l.starts_with("index ") || l.starts_with("similarity ") {
        } else if in_hunk && (l.starts_with('+') || l.starts_with('-') || l.starts_with('\\')) {
            if cur_lockfile.is_none() || verify::is_critical(l) {
                keep[i] = true;
                if keep_context {
                    if i > 0 && !lines[i - 1].starts_with(['+', '-', '@']) {
                        keep[i - 1] = true;
                    }
                    if i + 1 < lines.len() && lines[i + 1].starts_with(' ') {
                        keep[i + 1] = true;
                    }
                }
            }
        } else if !in_hunk {
            keep[i] = true;
        }
    }

    let mut lock_omitted = 0usize;
    let mut lock_name: Option<String> = None;
    let flush_lock = |out: &mut Vec<String>, count: &mut usize, name: &Option<String>| {
        if *count > 0 {
            let fname = name.as_deref().unwrap_or("lockfile");
            out.push(format!("[{count} lockfile diff lines omitted in {fname}]"));
            *count = 0;
        }
    };
    for (i, l) in lines.iter().enumerate() {
        if let Some(rest) = l.strip_prefix("diff --git ") {
            flush_lock(&mut out, &mut lock_omitted, &lock_name);
            let path = rest
                .split_whitespace()
                .nth(1)
                .and_then(|b| b.strip_prefix("b/").or(Some(b)))
                .unwrap_or(rest);
            lock_name = kinds::is_lockfile(path).then(|| path.to_string());
        } else if let Some(p) = l.strip_prefix("+++ b/").or_else(|| l.strip_prefix("+++ ")) {
            if lock_name.is_none() && kinds::is_lockfile(p.trim()) {
                lock_name = Some(p.trim().to_string());
            }
        }
        if keep[i] {
            flush_lock(&mut out, &mut lock_omitted, &lock_name);
            out.push((*l).to_string());
        } else if lock_name.is_some()
            && (l.starts_with('+') || l.starts_with('-'))
            && !l.starts_with("--- ")
            && !l.starts_with("+++ ")
        {
            lock_omitted += 1;
        }
    }
    flush_lock(&mut out, &mut lock_omitted, &lock_name);
    out.join("\n")
}

fn compact_fenced_code_block(lines: &[&str]) -> Vec<String> {
    if lines.len() <= 80 {
        return lines.iter().map(|l| (*l).to_string()).collect();
    }
    let mut out: Vec<String> = lines[..20].iter().map(|l| (*l).to_string()).collect();
    let mid = &lines[20..lines.len() - 10];
    let mut omitted = 0usize;
    for l in mid {
        let t = l.trim_start();
        let keep = verify::is_critical(l)
            || t.starts_with("pub fn ")
            || t.starts_with("fn ")
            || t.starts_with("def ")
            || t.starts_with("class ")
            || t.starts_with("function ")
            || t.starts_with("export ");
        if keep {
            if omitted > 0 {
                out.push(format!("// ... [{omitted} lines omitted] ..."));
                omitted = 0;
            }
            out.push((*l).to_string());
        } else {
            omitted += 1;
        }
    }
    if omitted > 0 {
        out.push(format!("// ... [{omitted} lines omitted] ..."));
    }
    out.extend(lines[lines.len() - 10..].iter().map(|l| (*l).to_string()));
    out
}

fn compress_markdown(s: &str, level: u8) -> String {
    static HTML_COMMENT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)<!--.*?-->").unwrap());
    let cleaned = if s.contains("<!--") {
        let mut res = String::with_capacity(s.len());
        let mut last = 0usize;
        for m in HTML_COMMENT.find_iter(s) {
            res.push_str(&s[last..m.start()]);
            if verify::is_critical(m.as_str()) {
                res.push_str(m.as_str());
            }
            last = m.end();
        }
        res.push_str(&s[last..]);
        res
    } else {
        s.to_string()
    };

    let lines: Vec<&str> = cleaned.lines().collect();
    let mut out: Vec<String> = Vec::new();
    let mut i = 0usize;

    if lines.first().is_some_and(|l| l.trim() == "---") {
        if let Some(end_idx) = lines.iter().skip(1).position(|l| l.trim() == "---") {
            let end = end_idx + 1;
            for l in &lines[..=end] {
                out.push((*l).to_string());
            }
            i = end + 1;
        }
    }

    let mut prose_buf: Vec<&str> = Vec::new();
    let rarity = if level >= 3 { 1 } else { 2 };
    let flush_prose = |buf: &mut Vec<&str>, out: &mut Vec<String>| {
        if buf.is_empty() {
            return;
        }
        let joined = buf.join("\n");
        if buf.len() > 20 {
            let deduped = outliers::dedup_lines_with_rarity(&joined, rarity);
            out.push(deduped);
        } else {
            out.push(joined);
        }
        buf.clear();
    };

    while i < lines.len() {
        let l = lines[i];
        let lt = l.trim_start();
        if lt.starts_with("```") || lt.starts_with("~~~") {
            flush_prose(&mut prose_buf, &mut out);
            let fence = if lt.starts_with("```") { "```" } else { "~~~" };
            let start = i;
            i += 1;
            while i < lines.len() && !lines[i].trim_start().starts_with(fence) {
                i += 1;
            }
            let end = (i + 1).min(lines.len());
            out.push(lines[start].to_string());
            if end > start + 2 {
                out.extend(compact_fenced_code_block(&lines[start + 1..end - 1]));
            }
            if end > start + 1 && i < lines.len() {
                out.push(lines[end - 1].to_string());
            }
            i = end;
            continue;
        }
        if lt.contains('|')
            && i + 1 < lines.len()
            && MD_TABLE_SEP.is_match(lines[i + 1].trim())
        {
            flush_prose(&mut prose_buf, &mut out);
            let start = i;
            i += 2;
            while i < lines.len() && lines[i].contains('|') && !lines[i].trim().is_empty() {
                i += 1;
            }
            let tbl = lines[start..i].join("\n");
            out.push(compress_table(&tbl));
            continue;
        }
        if MD_HEADING.is_match(lt)
            || lt.starts_with("> [!")
            || MD_LINK.is_match(lt)
            || verify::is_critical(l)
        {
            flush_prose(&mut prose_buf, &mut out);
            out.push(l.trim_end().to_string());
            i += 1;
            continue;
        }
        prose_buf.push(l.trim_end());
        i += 1;
    }
    flush_prose(&mut prose_buf, &mut out);
    out.join("\n")
}

fn indent_of(l: &str) -> usize {
    l.bytes().take_while(|&b| b == b' ').count()
}

fn block_shape(block: &[String]) -> String {
    block
        .iter()
        .map(|l| {
            let t = l.trim();
            if let Some((k, v)) = t.split_once(':') {
                let kl = k.trim().to_ascii_lowercase();
                if matches!(
                    kl.as_str(),
                    "status"
                        | "state"
                        | "phase"
                        | "kind"
                        | "ok"
                        | "success"
                        | "healthy"
                        | "is_error"
                        | "iserror"
                        | "exit_code"
                        | "replicas"
                        | "level"
                        | "severity"
                        | "code"
                ) {
                    return format!("{kl}:{}", v.trim());
                }
            }
            outliers::line_shape(l)
        })
        .collect::<Vec<_>>()
        .join("|")
}

fn collapse_repeated_yaml_blocks(lines: Vec<String>) -> Vec<String> {
    let mut block_starts: Vec<usize> = Vec::new();
    let mut target_indent: Option<usize> = None;

    let toml_starts: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter_map(|(i, l)| TOML_HEADER.is_match(l).then_some(i))
        .collect();
    if toml_starts.len() > 12 {
        block_starts = toml_starts;
    } else {
        let mut by_indent: HashMap<usize, Vec<usize>> = HashMap::new();
        for (i, l) in lines.iter().enumerate() {
            let t = l.trim();
            if t.is_empty() || t.starts_with('#') || t == "---" {
                continue;
            }
            let ind = indent_of(l);
            let is_item_start = t.starts_with("- ")
                || (t.ends_with(':') && !t.starts_with("managedFields:"));
            if is_item_start {
                by_indent.entry(ind).or_default().push(i);
            }
        }
        if let Some((&ind, idxs)) = by_indent
            .iter()
            .filter(|(_, v)| v.len() > 12)
            .max_by_key(|(ind, v)| (v.len(), std::cmp::Reverse(*ind)))
        {
            target_indent = Some(ind);
            block_starts = idxs.clone();
        }
    }

    if block_starts.len() <= 12 {
        return lines;
    }

    let first_start = block_starts[0];
    let mut prefix: Vec<String> = lines[..first_start].to_vec();
    let mut blocks: Vec<(Vec<String>, bool)> = Vec::new();
    let mut suffix_start = lines.len();

    for (bi, &start) in block_starts.iter().enumerate() {
        let mut end = if bi + 1 < block_starts.len() {
            block_starts[bi + 1]
        } else {
            lines.len()
        };
        if let Some(ind) = target_indent {
            for (j, jl) in lines.iter().enumerate().take(end).skip(start + 1) {
                let lt = jl.trim();
                if !lt.is_empty() && !lt.starts_with('#') && indent_of(jl) < ind {
                    end = j;
                    if bi + 1 == block_starts.len() {
                        suffix_start = j;
                    }
                    break;
                }
            }
        }
        let slice = lines[start..end].to_vec();
        let crit = slice.iter().any(|l| verify::is_critical(l));
        blocks.push((slice, crit));
    }

    if blocks.len() <= 12 {
        return lines;
    }
    let shapes: Vec<String> = blocks.iter().map(|(b, _)| block_shape(b)).collect();
    let mut freq: HashMap<&str, usize> = HashMap::new();
    for shp in &shapes {
        *freq.entry(shp.as_str()).or_insert(0) += 1;
    }
    let mut seen: HashSet<&str> = HashSet::new();
    let mut keep = vec![false; blocks.len()];
    keep[0] = true;
    keep[blocks.len() - 1] = true;
    for i in 0..blocks.len() {
        let shp = shapes[i].as_str();
        if seen.insert(shp) || freq.get(shp).copied().unwrap_or(0) <= 3 || blocks[i].1 {
            keep[i] = true;
        }
    }

    let indent_pad = " ".repeat(target_indent.unwrap_or(0));
    let mut omitted = 0usize;
    for (i, (blk, _)) in blocks.into_iter().enumerate() {
        if keep[i] {
            if omitted > 0 {
                prefix.push(format!("{indent_pad}# ... [{omitted} similar blocks omitted]"));
                omitted = 0;
            }
            prefix.extend(blk);
        } else {
            omitted += 1;
        }
    }
    if omitted > 0 {
        prefix.push(format!("{indent_pad}# ... [{omitted} similar blocks omitted]"));
    }
    if suffix_start < lines.len() {
        prefix.extend(lines[suffix_start..].iter().cloned());
    }
    prefix
}

fn compress_yaml(s: &str, level: u8) -> String {
    let raw_lines: Vec<&str> = s.lines().collect();
    let strip_comments = raw_lines.len() > 40;
    let mut pre: Vec<String> = Vec::with_capacity(raw_lines.len());
    let mut i = 0usize;
    while i < raw_lines.len() {
        let l = raw_lines[i];
        let lt = l.trim();
        if strip_comments && lt.starts_with('#') && !verify::is_critical(lt) {
            i += 1;
            continue;
        }
        if lt == "managedFields:" {
            let base_ind = indent_of(l);
            let mut j = i + 1;
            let mut skipped = 0usize;
            while j < raw_lines.len() {
                let jl = raw_lines[j];
                if !jl.trim().is_empty() && indent_of(jl) <= base_ind {
                    break;
                }
                if !jl.trim().is_empty() {
                    skipped += 1;
                }
                j += 1;
            }
            if skipped >= 4 {
                pre.push(format!(
                    "{}managedFields: \"[{skipped} lines omitted]\"",
                    " ".repeat(base_ind)
                ));
                i = j;
                continue;
            }
        }
        if let Some((k, v)) = l.split_once(':') {
            let vt = v.trim().trim_matches(['"', '\'']);
            if let Some(elided) = elide_base64_or_data_uri(vt) {
                pre.push(format!("{k}: \"{elided}\""));
                i += 1;
                continue;
            }
        }
        pre.push(l.trim_end().to_string());
        i += 1;
    }
    let after_blocks = collapse_repeated_yaml_blocks(pre);
    if after_blocks.len() == raw_lines.len() && after_blocks.len() > 40 {
        let rarity = if level >= 3 { 1 } else { 3 };
        return outliers::dedup_lines_with_rarity(&after_blocks.join("\n"), rarity);
    }
    after_blocks.join("\n")
}

fn compress_xml(s: &str) -> String {
    static XML_COMMENT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)<!--.*?-->").unwrap());
    static XML_B64: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r">([A-Za-z0-9+/=_-]{512,})<").unwrap());
    static XML_OPEN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^<([A-Za-z_][\w:.-]*)(?:\s[^>]*)?(?:/?>|>.*)$").unwrap());

    let mut cleaned = String::with_capacity(s.len());
    let mut last = 0usize;
    for m in XML_COMMENT.find_iter(s) {
        cleaned.push_str(&s[last..m.start()]);
        if verify::is_critical(m.as_str()) {
            cleaned.push_str(m.as_str());
        }
        last = m.end();
    }
    cleaned.push_str(&s[last..]);

    let cleaned = XML_B64.replace_all(&cleaned, |caps: &regex::Captures| {
        let payload = &caps[1];
        if let Some(elided) = elide_base64_or_data_uri(payload) {
            format!(">{elided}<")
        } else {
            caps[0].to_string()
        }
    });

    let lines: Vec<&str> = cleaned.lines().map(str::trim_end).filter(|l| !l.trim().is_empty()).collect();
    if lines.len() <= 20 {
        return cleaned.into_owned();
    }
    let mut blocks: Vec<(Option<String>, Vec<String>, bool)> = Vec::new();
    let mut idx = 0usize;
    while idx < lines.len() {
        let lt = lines[idx].trim();
        if let Some(caps) = XML_OPEN.captures(lt) {
            let tag = caps[1].to_string();
            let close_tag = format!("</{tag}>");
            if lt.ends_with("/>") || lt.contains(&close_tag) {
                let crit = verify::is_critical(lt);
                blocks.push((Some(tag), vec![lines[idx].to_string()], crit));
                idx += 1;
                continue;
            }
            let start = idx;
            idx += 1;
            while idx < lines.len() && !lines[idx].trim().contains(&close_tag) {
                idx += 1;
            }
            let end = (idx + 1).min(lines.len());
            let slice: Vec<String> = lines[start..end].iter().map(|l| (*l).to_string()).collect();
            let crit = slice.iter().any(|l| verify::is_critical(l));
            blocks.push((Some(tag), slice, crit));
            idx = end;
            continue;
        }
        blocks.push((None, vec![lines[idx].to_string()], verify::is_critical(lt)));
        idx += 1;
    }

    let mut tag_counts: HashMap<String, usize> = HashMap::new();
    for (t, _, _) in &blocks {
        if let Some(tag) = t {
            *tag_counts.entry(tag.clone()).or_insert(0) += 1;
        }
    }
    let Some(dom_tag) = tag_counts
        .into_iter()
        .filter(|(_, c)| *c > 12)
        .max_by_key(|(_, c)| *c)
        .map(|(t, _)| t)
    else {
        return outliers::dedup_lines_preserving_outliers(&cleaned);
    };

    let mut dom_indices: Vec<usize> = Vec::new();
    for (bi, (t, _, _)) in blocks.iter().enumerate() {
        if t.as_deref() == Some(dom_tag.as_str()) {
            dom_indices.push(bi);
        }
    }
    let shapes: Vec<String> = dom_indices
        .iter()
        .map(|&bi| block_shape(&blocks[bi].1))
        .collect();
    let mut freq: HashMap<&str, usize> = HashMap::new();
    for shp in &shapes {
        *freq.entry(shp.as_str()).or_insert(0) += 1;
    }
    let mut seen: HashSet<&str> = HashSet::new();
    let mut dom_keep: HashSet<usize> = HashSet::new();
    dom_keep.insert(dom_indices[0]);
    dom_keep.insert(*dom_indices.last().unwrap());
    for (pos, &bi) in dom_indices.iter().enumerate() {
        let shp = shapes[pos].as_str();
        if seen.insert(shp) || freq.get(shp).copied().unwrap_or(0) <= 3 || blocks[bi].2 {
            dom_keep.insert(bi);
        }
    }

    let mut out = Vec::new();
    let mut omitted = 0usize;
    for (bi, (t, slice, _)) in blocks.into_iter().enumerate() {
        if t.as_deref() == Some(dom_tag.as_str()) && !dom_keep.contains(&bi) {
            omitted += 1;
        } else {
            if omitted > 0 {
                out.push(format!("<!-- [{omitted} similar <{dom_tag}> elements omitted] -->"));
                omitted = 0;
            }
            out.extend(slice);
        }
    }
    if omitted > 0 {
        out.push(format!("<!-- [{omitted} similar <{dom_tag}> elements omitted] -->"));
    }
    out.join("\n")
}

fn compress_logs(s: &str, level: u8) -> String {
    let rarity = if level >= 3 { 1 } else { 3 };
    outliers::dedup_lines_with_rarity(s, rarity)
}

fn compress_code(s: &str) -> String {
    let lines: Vec<&str> = s.lines().collect();
    if lines.len() <= 160 {
        return s.to_string();
    }
    let mut out: Vec<String> = lines[..60]
        .iter()
        .map(|l| l.trim_end().to_string())
        .collect();
    let mid = &lines[60..lines.len() - 40];
    let mut omitted = 0usize;
    for (idx, l) in mid.iter().enumerate() {
        let t = l.trim_start();
        let keep = verify::is_critical(l)
            || t.starts_with("pub fn ")
            || t.starts_with("pub async fn ")
            || t.starts_with("async fn ")
            || t.starts_with("fn ")
            || t.starts_with("pub struct ")
            || t.starts_with("struct ")
            || t.starts_with("pub enum ")
            || t.starts_with("enum ")
            || t.starts_with("pub trait ")
            || t.starts_with("trait ")
            || t.starts_with("pub const ")
            || t.starts_with("const ")
            || t.starts_with("pub static ")
            || t.starts_with("static ")
            || t.starts_with("pub type ")
            || t.starts_with("type ")
            || t.starts_with("pub mod ")
            || t.starts_with("mod ")
            || t.starts_with("pub(crate) ")
            || t.starts_with("impl ")
            || t.starts_with("def ")
            || t.starts_with("class ")
            || t.starts_with("interface ")
            || t.starts_with("export ");
        if keep {
            if omitted > 0 {
                out.push(format!("// ... [{omitted} lines omitted] ..."));
                omitted = 0;
            }
            out.push(format!("{}: {}", idx + 61, l.trim_end()));
        } else {
            omitted += 1;
        }
    }
    if omitted > 0 {
        out.push(format!("// ... [{omitted} lines omitted] ..."));
    }
    out.extend(
        lines[lines.len() - 40..]
            .iter()
            .map(|l| l.trim_end().to_string()),
    );
    out.join("\n")
}

pub struct CompressedPayload {
    pub text: String,
    pub before: u64,
    pub after: u64,
    pub recall_id: Option<String>,
    pub kind: PayloadKind,
}

fn collect_json_verify_info<'a>(
    v: &'a Value,
    text_buf: &mut String,
    crit_kvs: &mut Vec<(&'a str, &'a Value)>,
) {
    match v {
        Value::String(s) => {
            text_buf.push_str(s);
            text_buf.push('\n');
        }
        Value::Array(a) => {
            for x in a {
                collect_json_verify_info(x, text_buf, crit_kvs);
            }
        }
        Value::Object(m) => {
            for (k, val) in m {
                if outliers::json_kv_is_critical(k, val) {
                    crit_kvs.push((k.as_str(), val));
                }
                collect_json_verify_info(val, text_buf, crit_kvs);
            }
        }
        _ => {}
    }
}

fn check_orig_json_against_cand(
    orig: &Value,
    cand_text_buf: &str,
    cand_crit_kvs: &[(&str, &Value)],
) -> bool {
    match orig {
        Value::String(s) => {
            if !verify::is_critical(s) {
                return true;
            }
            if s.len() <= 512 {
                cand_text_buf.contains(s.as_str())
            } else {
                verify::critical_lines(s)
                    .into_iter()
                    .all(|cl| cand_text_buf.contains(cl))
            }
        }
        Value::Array(a) => a
            .iter()
            .all(|x| check_orig_json_against_cand(x, cand_text_buf, cand_crit_kvs)),
        Value::Object(m) => m.iter().all(|(k, val)| {
            if outliers::json_kv_is_critical(k, val)
                && !matches!(val, Value::String(s) if s.len() > 512)
                && !cand_crit_kvs.iter().any(|(ck, cv)| *ck == k && *cv == val)
            {
                return false;
            }
            check_orig_json_against_cand(val, cand_text_buf, cand_crit_kvs)
        }),
        _ => true,
    }
}

fn verify_json_value(orig: &Value, candidate_str: &str) -> bool {
    let Ok(cand_val) = serde_json::from_str::<Value>(candidate_str) else {
        return false;
    };
    let mut cand_text_buf = String::new();
    let mut cand_crit_kvs = Vec::new();
    collect_json_verify_info(&cand_val, &mut cand_text_buf, &mut cand_crit_kvs);
    check_orig_json_against_cand(orig, &cand_text_buf, &cand_crit_kvs)
}

fn verify_payload(kind: PayloadKind, orig: &str, candidate: &str, exit_code: i32) -> bool {
    match kind {
        PayloadKind::Json => {
            if let Ok(v) = serde_json::from_str::<Value>(orig) {
                verify_json_value(&v, candidate)
            } else {
                verify::verify(orig, candidate, exit_code).is_ok()
            }
        }
        PayloadKind::Jsonl => {
            let mut cand_parsed: Vec<Option<Value>> = Vec::new();
            let mut cand_text_buf = String::new();
            let mut cand_crit_kvs = Vec::new();
            for cl in candidate.lines() {
                if let Ok(cv) = serde_json::from_str::<Value>(cl) {
                    cand_parsed.push(Some(cv));
                } else {
                    cand_text_buf.push_str(cl);
                    cand_text_buf.push('\n');
                }
            }
            for cv in cand_parsed.iter().flatten() {
                collect_json_verify_info(cv, &mut cand_text_buf, &mut cand_crit_kvs);
            }
            orig.lines().all(|l| {
                if let Ok(v) = serde_json::from_str::<Value>(l) {
                    if !outliers::json_contains_critical(&v) {
                        return true;
                    }
                    check_orig_json_against_cand(&v, &cand_text_buf, &cand_crit_kvs)
                } else if !verify::is_critical(l) {
                    true
                } else {
                    candidate.contains(l.trim())
                }
            })
        }
        PayloadKind::Html => {
            let no_scripts = SCRIPT_STYLE.replace_all(orig, " ");
            let plain = TAGS.replace_all(&no_scripts, "\n");
            verify::verify(&plain, candidate, exit_code).is_ok()
        }
        _ => verify::verify(orig, candidate, exit_code).is_ok(),
    }
}

pub fn verify_compressed(orig: &str, candidate: &str, exit_code: i32) -> bool {
    let kind = detect_kind(orig);
    verify_payload(kind, orig, candidate, exit_code)
}

pub fn has_tinkr_marker(text: &str) -> bool {
    text.lines().rev().take(8).any(|l| {
        let t = l.trim();
        t.starts_with("[tinkr:") && t.ends_with("recall]")
    })
}

fn compress_body_at_depth(text: &str, level: u8, depth: usize) -> Option<(PayloadKind, String)> {
    let kind = detect_kind(text);
    let candidate = match kind {
        PayloadKind::Json => compress_json_at_depth(text, depth)?,
        PayloadKind::Jsonl => compress_jsonl(text),
        PayloadKind::Html => compress_html(text),
        PayloadKind::Xml => compress_xml(text),
        PayloadKind::Diff => compress_diff(text, level),
        PayloadKind::Csv => compress_csv(text),
        PayloadKind::Table => compress_table(text),
        PayloadKind::Logs => compress_logs(text, level),
        PayloadKind::Markdown => compress_markdown(text, level),
        PayloadKind::Yaml => compress_yaml(text, level),
        PayloadKind::Code => compress_code(text),
        PayloadKind::Text => kinds::generic(text, true),
    };
    if candidate == text {
        return None;
    }
    Some((kind, candidate))
}

pub fn compress_body(text: &str, level: u8) -> Option<(PayloadKind, String)> {
    let (kind, candidate) = compress_body_at_depth(text, level, 0)?;
    if !verify_payload(kind, text, &candidate, 0) {
        return None;
    }
    Some((kind, candidate))
}

pub fn compress_tool_result(
    text: &str,
    tok: TokenizerKind,
    recall: Option<&RecallStore>,
    unicode: bool,
) -> Option<CompressedPayload> {
    if has_tinkr_marker(text) || crate::overlap::has_foreign_marker(text.as_bytes(), &[]) {
        return None;
    }
    let before = tokenizer::count(text, tok).tokens;
    if before < defaults::MIN_PAYLOAD_TOKENS {
        return None;
    }
    let (kind, candidate) = compress_body(text, 2)?;
    let after = tokenizer::count(&candidate, tok).tokens;
    if !defaults::worth_it(before, after + 14) {
        return None;
    }
    let (id, final_text, final_after) = match recall {
        Some(store) => {
            let id = store.put(text.as_bytes()).ok()?;
            let m = recall::marker(&id, before, after, unicode);
            let t = format!("{}\n{m}", candidate.trim_end());
            let fa = tokenizer::count(&t, tok).tokens;
            (Some(id), t, fa)
        }
        None => (None, candidate, after),
    };
    if !defaults::worth_it(before, final_after) {
        return None;
    }
    Some(CompressedPayload {
        text: final_text,
        before,
        after: final_after,
        recall_id: id,
        kind,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compresses_json_html_csv_logs_code_and_preserves_needles() {
        let items: Vec<Value> = (0..100)
            .map(|i| {
                if i == 50 {
                    serde_json::json!({"id": i, "status": "error: needle_json_50", "extra": null})
                } else {
                    serde_json::json!({"id": i, "status": "ok", "extra": null, "pad": "some repetitive data here"})
                }
            })
            .collect();
        let json_str = serde_json::to_string_pretty(&items).unwrap();
        let res = compress_tool_result(&json_str, TokenizerKind::Exact, None, false).unwrap();
        assert_eq!(res.kind, PayloadKind::Json);
        assert!(res.text.contains("needle_json_50"));
        assert!(res.after < res.before / 2);

        let html = format!(
            "<!DOCTYPE html><html><head><style>{}</style><script>{}</script></head><body><p>Error: real_html_msg</p></body></html>",
            ".a { color: red; }\n".repeat(120),
            "console.log('noise');\n".repeat(120)
        );
        let res = compress_tool_result(&html, TokenizerKind::Exact, None, false).unwrap();
        assert_eq!(res.kind, PayloadKind::Html);
        assert!(res.text.contains("real_html_msg") && !res.text.contains("console.log"));

        let mut csv = String::from("id,name,status,msg\n");
        for i in 0..100 {
            if i == 55 {
                csv.push_str("55,svc,FAILED,error: disk_full_needle\n");
            } else {
                csv.push_str(&format!(
                    "{i},svc_{i},ok,normal operation completed cleanly\n"
                ));
            }
        }
        let res = compress_tool_result(&csv, TokenizerKind::Exact, None, false).unwrap();
        assert_eq!(res.kind, PayloadKind::Csv);
        assert!(res.text.contains("disk_full_needle"));

        let mut logs = String::new();
        for i in 0..120 {
            logs.push_str(&format!(
                "2026-11-23T10:00:{i:02}Z DEBUG worker tick processing item {i}\n"
            ));
            if i == 60 {
                logs.push_str("2026-11-23T10:01:00Z ERROR db connection refused at src/db.rs:42\n");
            }
        }
        let res = compress_tool_result(&logs, TokenizerKind::Exact, None, false).unwrap();
        assert_eq!(res.kind, PayloadKind::Logs);
        assert!(res.text.contains("db connection refused at src/db.rs:42"));

        let mut code = String::new();
        for i in 0..250 {
            if i == 120 {
                code.push_str("pub fn important_entry(x: i32) -> i32 {\n");
            } else {
                code.push_str(&format!("    let var_{i} = compute_step({i}, {i} + 1);\n"));
            }
        }
        let res = compress_tool_result(&code, TokenizerKind::Exact, None, false).unwrap();
        assert_eq!(res.kind, PayloadKind::Code);
        assert!(res.text.contains("important_entry"));
    }

    #[test]
    fn compresses_tables_deep_json_markdown_yaml_xml_and_diffs() {
        let mut sql_tbl = String::from("+----+----------+---------+------------------------------+\n| id | service  | status  | note                         |\n+----+----------+---------+------------------------------+\n");
        for i in 0..60 {
            if i == 33 {
                sql_tbl.push_str("| 33 | billing  | DEGRADED| SQLSTATE[08006] needle_sql   |\n");
            } else {
                sql_tbl.push_str(&format!("| {i:<2} | worker_{i:<1} | healthy | steady heartbeat ok          |\n"));
            }
        }
        sql_tbl.push_str("+----+----------+---------+------------------------------+\n(60 rows)\n");
        let r = compress_tool_result(&sql_tbl, TokenizerKind::Exact, None, false).unwrap();
        assert_eq!(r.kind, PayloadKind::Table);
        assert!(r.text.contains("needle_sql") && r.text.contains("(60 rows)"));

        let mut inner_log = String::new();
        for i in 0..80 {
            inner_log.push_str(&format!("2026-12-01T10:00:{:02}Z DEBUG step {i} ok\n", i % 60));
        }
        inner_log.push_str("2026-12-01T10:02:00Z ERROR embedded_stdout_needle at src/x.rs:9\n");
        let mut map = serde_json::Map::new();
        for i in 0..40 {
            if i == 19 {
                map.insert(format!("node_{i:02}"), serde_json::json!({"ok": false, "exit_code": 2, "region": "us"}));
            } else {
                map.insert(format!("node_{i:02}"), serde_json::json!({"ok": true, "exit_code": 0, "region": "us", "pad": "repetitive_cluster_status"}));
            }
        }
        let b64 = "AbCdEfGhIj0123456789+/".repeat(40) + "==";
        let deep = serde_json::json!({
            "stdout": inner_log,
            "nodes": Value::Object(map),
            "artifact": format!("data:image/png;base64,{b64}"),
        });
        let deep_s = serde_json::to_string_pretty(&deep).unwrap();
        let r = compress_tool_result(&deep_s, TokenizerKind::Exact, None, false).unwrap();
        assert_eq!(r.kind, PayloadKind::Json);
        assert!(r.text.contains("embedded_stdout_needle"));
        assert!(r.text.contains("node_19"));
        assert!(r.text.contains("base64 omitted"));

        let mut md = String::from("---\ntitle: Runbook\n---\n\n# Overview\n\n> [!WARNING]\n> Watch [alerts](https://example.com/alerts) carefully.\n\n| svc | state |\n| --- | --- |\n");
        for i in 0..50 {
            if i == 25 {
                md.push_str("| auth | degraded_md_needle |\n");
            } else {
                md.push_str(&format!("| svc_{i} | healthy |\n"));
            }
        }
        for i in 0..40 {
            md.push_str(&format!("Routine operational check step {i} completed normally.\n"));
        }
        let r = compress_tool_result(&md, TokenizerKind::Exact, None, false).unwrap();
        assert_eq!(r.kind, PayloadKind::Markdown);
        assert!(r.text.contains("title: Runbook") && r.text.contains("# Overview"));
        assert!(r.text.contains("> [!WARNING]") && r.text.contains("https://example.com/alerts"));
        assert!(r.text.contains("degraded_md_needle"));

        let mut diff = String::from("diff --git a/Cargo.lock b/Cargo.lock\nindex 111..222 100644\n--- a/Cargo.lock\n+++ b/Cargo.lock\n@@ -1,80 +1,80 @@\n");
        for i in 0..80 {
            diff.push_str(&format!("+version = \"0.1.{i}\"\n"));
        }
        diff.push_str("diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -10,3 +10,3 @@\n-let bug = true;\n+let bug = false; // diff_needle\n");
        let r = compress_tool_result(&diff, TokenizerKind::Exact, None, false).unwrap();
        assert_eq!(r.kind, PayloadKind::Diff);
        assert!(r.text.contains("lockfile diff lines omitted"));
        assert!(r.text.contains("diff_needle"));

        let mut xml = String::from("<?xml version=\"1.0\"?>\n<testsuite>\n");
        for i in 0..60 {
            if i == 29 {
                xml.push_str("  <testcase name=\"t_29\" status=\"failed\"><error>xml_needle_boom</error></testcase>\n");
            } else {
                xml.push_str(&format!("  <testcase name=\"t_{i}\" status=\"ok\" time=\"0.01\"/>\n"));
            }
        }
        xml.push_str("</testsuite>\n");
        let r = compress_tool_result(&xml, TokenizerKind::Exact, None, false).unwrap();
        assert_eq!(r.kind, PayloadKind::Xml);
        assert!(r.text.contains("xml_needle_boom"));
    }
}
