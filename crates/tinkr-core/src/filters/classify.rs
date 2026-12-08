use serde::Deserialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    GitStatus,
    GitLog,
    GitDiff,
    GitOther,
    ListDir,
    Find,
    FileRead,
    Grep,
    Test,
    Build,
    Docker,
    Kube,
    Generic,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::GitStatus => "git-status",
            Kind::GitLog => "git-log",
            Kind::GitDiff => "git-diff",
            Kind::GitOther => "git",
            Kind::ListDir => "ls",
            Kind::Find => "find",
            Kind::FileRead => "read",
            Kind::Grep => "grep",
            Kind::Test => "test",
            Kind::Build => "build",
            Kind::Docker => "docker",
            Kind::Kube => "kubectl",
            Kind::Generic => "generic",
        }
    }
    pub fn read_only(self) -> bool {
        matches!(
            self,
            Kind::GitStatus
                | Kind::GitLog
                | Kind::GitDiff
                | Kind::ListDir
                | Kind::Find
                | Kind::FileRead
                | Kind::Grep
        )
    }
}

fn has_win_exe_ext(w: &str) -> bool {
    let lower = w.to_ascii_lowercase();
    [".exe", ".cmd", ".bat", ".ps1", ".com"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

fn looks_like_win_abs_path(w: &str) -> bool {
    let b = w.as_bytes();
    (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/'))
        || w.starts_with("\\\\")
}

fn merge_unquoted_windows_exe(words: &mut Vec<String>) {
    if words.len() < 2 || !looks_like_win_abs_path(&words[0]) || has_win_exe_ext(&words[0]) {
        return;
    }
    let limit = words.len().min(7);
    for end in 1..limit {
        if has_win_exe_ext(&words[end]) {
            let merged = words[..=end].join(" ");
            words.splice(..=end, std::iter::once(merged));
            return;
        }
    }
}

fn is_safe_formatting_trailer(words: &[String]) -> bool {
    let Some(first) = words.first() else {
        return false;
    };
    let bin = base(first);
    let args = &words[1..];
    match bin.as_str() {
        "cat" => args
            .iter()
            .all(|a| matches!(a.as_str(), "-n" | "-b" | "-s" | "-T" | "-E" | "-A" | "-v")),
        "sort" => !args.iter().any(|a| {
            let l = a.to_ascii_lowercase();
            l == "-o" || l.starts_with("--output") || l.starts_with("--compress-program")
        }),
        "uniq" | "column" | "expand" | "unexpand" | "nl" | "fmt" | "fold" | "jq" => true,
        "yq" => !args
            .iter()
            .any(|a| a == "-i" || a == "--inplace" || a == "--in-place"),
        "out-string" | "format-table" | "ft" | "format-list" | "fl" | "format-wide" | "fw"
        | "sort-object" | "select-object" | "select" | "convertto-json" | "convertto-csv" => {
            true
        }
        _ => false,
    }
}

struct ParsedCmd {
    segments: Vec<Vec<String>>,
    trailers: Vec<Vec<String>>,
    shaped: bool,
}

fn parse_cmd(cmd: &str) -> ParsedCmd {
    let mut chains: Vec<Vec<Vec<String>>> = vec![vec![vec![]]];
    let mut cur = String::new();
    let mut have = false;
    let mut shaped = false;
    let mut q: Option<char> = None;
    let chars: Vec<char> = cmd.chars().collect();
    let mut i = 0;

    let flush_word = |chains: &mut Vec<Vec<Vec<String>>>, cur: &mut String, have: &mut bool| {
        if *have {
            if let Some(pipe) = chains.last_mut().and_then(|p| p.last_mut()) {
                pipe.push(std::mem::take(cur));
            }
            *have = false;
        }
    };

    while i < chars.len() {
        let c = chars[i];
        match q {
            Some(qc) => {
                if c == qc {
                    q = None;
                } else if c == '\\' && qc == '"' && chars.get(i + 1) == Some(&'"') {
                    i += 1;
                    cur.push(chars[i]);
                } else if qc == '"' && (c == '`' || (c == '$' && chars.get(i + 1) == Some(&'(')))
                {
                    shaped = true;
                } else {
                    cur.push(c);
                }
            }
            None => match c {
                '\'' | '"' => {
                    q = Some(c);
                    have = true;
                }
                '\n' | '\r' | '`' | '(' | ')' => shaped = true,
                '$' if matches!(chars.get(i + 1), Some('(' | '{')) => shaped = true,
                c if c.is_whitespace() => flush_word(&mut chains, &mut cur, &mut have),
                '|' => {
                    if chars.get(i + 1) == Some(&'|') {
                        flush_word(&mut chains, &mut cur, &mut have);
                        chains.push(vec![vec![]]);
                        i += 1;
                    } else {
                        flush_word(&mut chains, &mut cur, &mut have);
                        if let Some(pipe) = chains.last_mut() {
                            pipe.push(vec![]);
                        }
                    }
                }
                '>' => {
                    if cur == "2" && chars.get(i + 1) == Some(&'&') && chars.get(i + 2) == Some(&'1')
                    {
                        cur.clear();
                        have = false;
                        i += 2;
                    } else if cur == "2" {
                        let mut k = i + 1;
                        while k < chars.len() && chars[k].is_whitespace() {
                            k += 1;
                        }
                        let start = k;
                        while k < chars.len()
                            && !chars[k].is_whitespace()
                            && !matches!(chars[k], '|' | '&' | ';' | '>' | '<')
                        {
                            k += 1;
                        }
                        let target: String = chars[start..k].iter().collect();
                        if matches!(
                            target.to_ascii_lowercase().as_str(),
                            "/dev/null" | "$null" | "nul"
                        ) {
                            cur.clear();
                            have = false;
                            i = k.saturating_sub(1);
                        } else {
                            shaped = true;
                        }
                    } else {
                        shaped = true;
                    }
                }
                '<' => shaped = true,
                '&' => {
                    if chars.get(i + 1) == Some(&'&') {
                        flush_word(&mut chains, &mut cur, &mut have);
                        chains.push(vec![vec![]]);
                        i += 1;
                    } else if !have
                        && chains
                            .last()
                            .is_some_and(|p| p.last().is_some_and(Vec::is_empty))
                    {
                    } else {
                        shaped = true;
                    }
                }
                ';' => {
                    flush_word(&mut chains, &mut cur, &mut have);
                    chains.push(vec![vec![]]);
                }
                _ => {
                    cur.push(c);
                    have = true;
                }
            },
        }
        i += 1;
    }
    flush_word(&mut chains, &mut cur, &mut have);
    if q.is_some() {
        shaped = true;
    }

    let mut segments: Vec<Vec<String>> = Vec::new();
    let mut trailers: Vec<Vec<String>> = Vec::new();
    for mut pipe in chains {
        pipe.retain(|s| !s.is_empty());
        if pipe.is_empty() {
            continue;
        }
        let mut head = pipe.remove(0);
        merge_unquoted_windows_exe(&mut head);
        for tr in &pipe {
            if !is_safe_formatting_trailer(tr) {
                shaped = true;
            }
        }
        trailers.extend(pipe);
        segments.push(head);
    }

    ParsedCmd {
        segments,
        trailers,
        shaped,
    }
}

fn base(word: &str) -> String {
    let w = word
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(word)
        .to_lowercase();
    w.strip_suffix(".exe")
        .or_else(|| w.strip_suffix(".cmd"))
        .or_else(|| w.strip_suffix(".ps1"))
        .map(str::to_string)
        .unwrap_or(w)
}

fn is_shell_prelude(word: &str) -> bool {
    matches!(
        base(word).as_str(),
        "cd" | "pushd" | "popd" | "set-location" | "export" | "set"
    )
}

pub fn match_catalog(cmd: &str) -> Option<&'static super::catalog::CatalogRule> {
    let parsed = parse_cmd(cmd);
    if parsed.shaped || parsed.segments.is_empty() {
        return None;
    }
    let mut matched = None;
    for s in &parsed.segments {
        if is_shell_prelude(&s[0]) {
            continue;
        }
        matched = Some(super::catalog::match_words(s)?);
    }
    matched
}

pub fn is_segment_read_only(seg: &str) -> Option<bool> {
    let parsed = parse_cmd(seg);
    if parsed.shaped || parsed.segments.is_empty() {
        return None;
    }
    let mut ro = None;
    for s in &parsed.segments {
        if is_shell_prelude(&s[0]) {
            continue;
        }
        let (rule, crossed_exec) = super::catalog::match_words_with_boundary(s)?;
        ro = Some(if crossed_exec { false } else { rule.raw.read_only });
    }
    ro
}

pub fn profile_id_of(cmd: &str) -> &'static str {
    match_catalog(cmd)
        .map(|r| r.raw.id.as_str())
        .unwrap_or("generic")
}

pub fn classify(cmd: &str) -> Option<Kind> {
    match_catalog(cmd).map(|r| r.raw.kind)
}

pub fn first_word(cmd: &str) -> Option<String> {
    let parsed = parse_cmd(cmd);
    parsed.segments.last().and_then(|s| s.first()).map(|w| base(w))
}

pub fn command_segments(cmd: &str) -> Option<Vec<String>> {
    let parsed = parse_cmd(cmd);
    if parsed.shaped {
        return None;
    }
    Some(
        parsed
            .segments
            .into_iter()
            .filter(|s| !is_shell_prelude(&s[0]))
            .map(|s| s.join(" "))
            .collect(),
    )
}

pub fn pipe_trailers(cmd: &str) -> Option<Vec<Vec<String>>> {
    let parsed = parse_cmd(cmd);
    if parsed.shaped {
        return None;
    }
    Some(parsed.trailers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_commands_across_shells() {
        assert_eq!(classify("git status"), Some(Kind::GitStatus));
        assert_eq!(classify("git -C /x/y log --oneline"), Some(Kind::GitLog));
        assert_eq!(
            classify("C:\\Program Files\\Git\\cmd\\git.exe diff"),
            Some(Kind::GitDiff)
        );
        assert_eq!(
            classify("& \"C:\\Program Files\\Git\\cmd\\git.exe\" diff"),
            Some(Kind::GitDiff)
        );
        assert_eq!(
            classify("& C:\\Program Files\\Git\\cmd\\git.exe status"),
            Some(Kind::GitStatus)
        );
        assert_eq!(
            classify("\"C:\\Program Files\\Git\\cmd\\git.exe\" diff"),
            Some(Kind::GitDiff)
        );
        assert_eq!(classify("Get-ChildItem -Recurse"), Some(Kind::ListDir));
        assert_eq!(classify("dir /s"), Some(Kind::ListDir));
        assert_eq!(classify("type foo.txt"), Some(Kind::FileRead));
        assert_eq!(classify("Select-String -Path *.rs foo"), Some(Kind::Grep));
        assert_eq!(classify("cargo test --workspace"), Some(Kind::Test));
        assert_eq!(classify("cargo build --release 2>&1"), Some(Kind::Build));
        assert_eq!(classify("cargo test 2>/dev/null"), Some(Kind::Test));
        assert_eq!(classify("cargo test 2>$null"), Some(Kind::Test));
        assert_eq!(classify("cd sub && npm run build"), Some(Kind::Build));
        assert_eq!(classify("python -m pytest -x"), Some(Kind::Test));
        assert_eq!(classify("kubectl -n prod get pods"), Some(Kind::Kube));
        assert_eq!(classify("docker ps -a"), Some(Kind::Docker));
        assert_eq!(classify("docker build -t x ."), Some(Kind::Build));
        assert_eq!(classify("FOO=1 cargo check"), Some(Kind::Build));
        assert_eq!(
            classify("Get-Content src/lib.rs | Select-Object -First 40"),
            Some(Kind::FileRead)
        );
        assert_eq!(
            classify("kubectl get pods | Format-Table -AutoSize"),
            Some(Kind::Kube)
        );
        assert_eq!(
            classify("psql -c 'SELECT 1' | sort"),
            Some(Kind::Generic)
        );
    }

    #[test]
    fn leaves_shaped_or_unknown_commands_alone() {
        assert_eq!(classify("git log | head -5"), None);
        assert_eq!(classify("git log | wc -l"), None);
        assert_eq!(classify("git status | tee out.txt"), None);
        assert_eq!(classify("cargo test > out.txt"), None);
        assert_eq!(classify("cargo build &"), None);
        assert_eq!(classify("echo hi"), None);
        assert_eq!(classify("git push --force"), Some(Kind::GitOther));
        assert_eq!(classify("grep 'a|b' file"), Some(Kind::Grep));
        assert_eq!(classify("cargo test\nrm -rf x"), None);
        assert_eq!(classify("git"), None);
        assert_eq!(classify("sed -i 's/a/b/' file.txt"), None);
    }

    #[test]
    fn read_only_flag() {
        assert!(Kind::GitStatus.read_only());
        assert!(!Kind::Test.read_only());
        assert!(!Kind::GitOther.read_only());
        assert_eq!(
            is_segment_read_only("docker compose exec api pytest"),
            Some(false)
        );
        assert_eq!(is_segment_read_only("sudo git status"), Some(false));
        assert_eq!(is_segment_read_only("uv run pytest -q"), Some(false));
        assert_eq!(is_segment_read_only("uv run eslint src/"), Some(true));
        assert_eq!(is_segment_read_only("sed -n '1,50p' src/lib.rs"), Some(true));
    }
}
