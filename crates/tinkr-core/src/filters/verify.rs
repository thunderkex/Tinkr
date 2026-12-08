use regex::Regex;
use std::sync::LazyLock;

static CRIT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?ix)
        (?:^|[^a-zA-Z0-9])(error|errors|fail|failed|failure|failures|panic|panicked|exception|traceback|fatal|denied|
           cannot|unable|segfault|timeout|timed\ out|warning|warn|assertion|aborted|abort|refused|
           unresolved|undefined|conflict|rejected|not\ found|no\ such|critical|anomaly|corrupt|
           invalid|oom|oomkilled|crashloopbackoff|unauthorized|forbidden|unexpected|mismatch|broken|
           deadlock)(?:$|[^a-zA-Z0-9])
        | \bE\d{4}\b
        | ^\s*at\s+\S+.*:\d+
        | ^\s*File\s+".*",\ line\ \d+
        | ✗ | ✘ | ❌
        "#,
    )
    .unwrap()
});

static STRUCT_FAIL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?x)
        (?i:"?(?:ok|success|succeeded|healthy|passed|valid)"?\s*[:=]\s*false\b)
        | (?i:"?(?:isError|is_error|failed|has_error|has_errors|crashed|timed_out)"?\s*[:=]\s*true\b)
        | (?i:"?(?:exit_code|exitcode|return_code|returncode|exit_status)"?\s*[:=]\s*-?[1-9]\d*\b)
        | (?i:\bexit\s+code\s*[:=]?\s*-?[1-9]\d*\b)
        | HTTP/\d(?:\.\d)?\s+[45]\d{2}\b
        | (?i:\b(?:http_)?(?:status(?:_code)?|code)\s*[:=]\s*[45]\d{2}\b)
        | "\s+[45]\d{2}\s+\d+
        | \bSQLSTATE\[?[0-9A-Z]{5}\]?
        | \bORA-\d{4,5}\b
        | \bPG::[A-Z]\w+
        | \bSQLITE_(?:ERROR|BUSY|LOCKED|CORRUPT|CONSTRAINT|FULL|CANTOPEN|READONLY|MISUSE|NOMEM|IOERR)\b
        | \bSIG(?:SEGV|ABRT|KILL|BUS|FPE|ILL|TRAP|SYS|PIPE|TERM|ALRM|XCPU|XFSZ)\b
        | (?i:\b(?:segmentation\s+fault|stack\s+overflow|bus\s+error|core\s+dumped)\b)
        | (?i:^\s*(?:Caused\ by:|Traceback\ \(most\ recent\ call\ last\):|During\ handling\ of\ the\ above\ exception|The\ above\ exception\ was\ the\ direct\ cause|stack\s+backtrace:|goroutine\s+\d+\s+\[))
        "#,
    )
    .unwrap()
});

pub fn is_conflict_marker(l: &str) -> bool {
    let t = l.trim_end();
    t.starts_with("<<<<<<<")
        || t.starts_with(">>>>>>>")
        || t.starts_with("|||||||")
        || t == "======="
}

pub fn is_structured_failure_line(l: &str) -> bool {
    is_conflict_marker(l) || STRUCT_FAIL.is_match(l)
}

static FILE_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:[A-Za-z]:)?[\w./\\@-]+\.\w{1,6}:\d+(?::\d+)?").unwrap());

static PASS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(\.\.\. ok$|\bPASSED\b|^\s*PASS\b|--- PASS|^\s*ok\s+\S+|✓|✔|^\s*test .* \.\.\. ok)",
    )
    .unwrap()
});

static GREP_LINE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(.+?):(\d+):(?:\d+:)?(.*)$").unwrap());

pub fn is_pass_line(l: &str) -> bool {
    PASS.is_match(l) && !l.contains("FAILED") && !l.to_lowercase().contains("fail")
}

pub fn is_critical(l: &str) -> bool {
    if l.trim().is_empty() || is_pass_line(l) {
        return false;
    }
    CRIT.is_match(l) || is_structured_failure_line(l)
}

pub fn critical_lines(text: &str) -> Vec<&str> {
    let mut v: Vec<&str> = text
        .lines()
        .filter(|l| is_critical(l))
        .map(str::trim)
        .collect();
    v.sort_unstable();
    v.dedup();
    v
}

fn normalize_table_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for ch in s.chars() {
        if ch.is_ascii_whitespace() || matches!(ch, '|' | '\u{2502}' | '\u{2551}') {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

fn present(out: &str, out_table_norm: &std::cell::OnceCell<String>, line: &str) -> bool {
    if out.contains(line) {
        return true;
    }
    if let Some(c) = GREP_LINE.captures(line) {
        let (file, n, text) = (&c[1], &c[2], c[3].trim());
        return out.contains(file) && out.contains(&format!("{n}: {text}"));
    }
    static GAP: LazyLock<Regex> = LazyLock::new(|| Regex::new(r" {2,}").unwrap());
    let squeezed = GAP.replace_all(line, "\t");
    if squeezed != line && out.contains(squeezed.as_ref()) {
        return true;
    }
    if line.contains('|') || line.contains('\u{2502}') || line.contains("  ") {
        let norm_line = normalize_table_ws(line);
        if !norm_line.is_empty() {
            let norm_out = out_table_norm.get_or_init(|| normalize_table_ws(out));
            if norm_out.contains(&norm_line) {
                return true;
            }
        }
    }
    false
}

pub fn verify(orig: &str, out: &str, exit_code: i32) -> Result<(), Vec<String>> {
    let out_table_norm = std::cell::OnceCell::new();
    let mut missing: Vec<String> = Vec::new();
    for l in critical_lines(orig) {
        if !present(out, &out_table_norm, l) {
            missing.push(l.to_string());
        }
    }
    for m in FILE_LINE.find_iter(orig) {
        let s = m.as_str();
        if !out.contains(s) {
            let (file, rest) = s.rsplit_once(':').unwrap_or((s, ""));
            let file = file
                .rsplit_once(':')
                .filter(|(_, n)| n.chars().all(|c| c.is_ascii_digit()))
                .map(|(f, _)| f)
                .unwrap_or(file);
            let _ = rest;
            let line_no = s
                .split(':')
                .find(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
                .unwrap_or("");
            if !(out.contains(file) && out.contains(&format!("{line_no}: ")))
                && (exit_code != 0 || orig.lines().any(|l| l.contains(s) && is_critical(l)))
            {
                missing.push(s.to_string());
            }
        }
    }
    if exit_code != 0 {
        if let Some(last) = orig.lines().rev().map(str::trim).find(|l| !l.is_empty()) {
            if !present(out, &out_table_norm, last) {
                missing.push(last.to_string());
            }
        }
    }
    if missing.is_empty() {
        Ok(())
    } else {
        Err(missing)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passing_lines_are_not_critical_but_failures_are() {
        assert!(!is_critical("test parser::error_handling ... ok"));
        assert!(is_critical("test parser::x ... FAILED"));
        assert!(is_critical("error[E0308]: mismatched types"));
    }

    #[test]
    fn detects_dropped_error_and_final_line() {
        let orig = "a\nerror: boom\nsrc/x.rs:12 bad\nlast words\n";
        assert!(verify(orig, "a\nerror: boom\nsrc/x.rs:12 bad\nlast words\n", 1).is_ok());
        assert!(verify(orig, "a\nsrc/x.rs:12 bad\nlast words\n", 1).is_err());
        assert!(verify(orig, "a\nerror: boom\nsrc/x.rs:12 bad\n", 1).is_err());
    }

    #[test]
    fn grouped_grep_form_counts_as_present() {
        let orig = "src/a.rs:12:panic: oops\n";
        let out = "src/a.rs\n  12: panic: oops\n";
        assert!(verify(orig, out, 0).is_ok());
        assert!(verify(orig, "nothing\n", 0).is_err());
    }

    #[test]
    fn detects_structured_failures_signals_db_http_and_conflicts() {
        for line in [
            r#"{"ok": false, "id": 1}"#,
            r#"success: false"#,
            r#"{"isError": true}"#,
            r#"exit_code: 2"#,
            r#"exit code 137"#,
            r#"HTTP/1.1 503 Service Unavailable"#,
            r#"status_code: 404"#,
            r#"GET /v1/users" 502 128"#,
            r#"SQLSTATE[23505]: unique violation"#,
            r#"ORA-01017: invalid username/password"#,
            r#"PG::UndefinedTable: relation missing"#,
            r#"SQLITE_BUSY: database is locked"#,
            r#"Process exited with SIGSEGV"#,
            r#"<<<<<<< HEAD"#,
            r#"======="#,
            r#">>>>>>> feature/auth"#,
            r#"Caused by: connection reset"#,
            r#"Traceback (most recent call last):"#,
        ] {
            assert!(is_critical(line), "expected critical: {line}");
        }

        assert!(!is_critical(r#"{"id": 404, "ok": true, "exit_code": 0}"#));
        assert!(!is_critical("================ test session starts ================"));
        assert!(!is_critical("test parser::error_handling ... ok"));
    }
}
