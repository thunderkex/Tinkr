use serde_json::{json, Value};
use std::time::Instant;
use tinkr_core::{
    adapters,
    compress::{self, PayloadKind},
    filters::{self, Ctx, Decision},
    hook::{self, Agent, Permissions},
    mcp,
    provider::Provider,
    recall::RecallStore,
    tokenizer::{self, TokenizerKind},
};

fn measure_cli(
    name: &str,
    cmd: &str,
    exit_code: i32,
    raw: &str,
    needles: &[&str],
    store: &RecallStore,
) -> (u64, u64, i64) {
    let ctx = Ctx {
        recall: Some(store),
        unicode: false,
        tokenizer: TokenizerKind::Exact,
    };
    let out = filters::process(cmd, exit_code, raw.as_bytes(), &ctx);
    assert!(
        matches!(out.decision, Decision::Compressed { .. }),
        "{name} was not compressed: {:?} (before={})",
        out.decision,
        out.before
    );
    let txt = String::from_utf8_lossy(&out.output);
    for n in needles {
        assert!(txt.contains(n), "{name} lost needle '{n}':\n{txt}");
    }
    let net = (out.before as i64) - (out.after as i64);
    let pct = net as f64 * 100.0 / out.before as f64;
    println!("MATRIX|cli|{name}|{}|{}|{:+}|{:.1}%|100%", out.before, out.after, net, pct);
    (out.before, out.after, net)
}

fn measure_payload(
    name: &str,
    expected_kind: PayloadKind,
    raw: &str,
    needles: &[&str],
    store: &RecallStore,
) -> (u64, u64, i64) {
    let c = compress::compress_tool_result(raw, TokenizerKind::Exact, Some(store), false)
        .unwrap_or_else(|| panic!("{name} did not compress"));
    assert_eq!(c.kind, expected_kind, "{name} kind mismatch");
    for n in needles {
        assert!(c.text.contains(n), "{name} lost needle '{n}':\n{}", c.text);
    }
    let net = (c.before as i64) - (c.after as i64);
    let pct = net as f64 * 100.0 / c.before as f64;
    println!("MATRIX|payload|{name}|{}|{}|{:+}|{:.1}%|100%", c.before, c.after, net, pct);
    (c.before, c.after, net)
}

#[test]
fn cross_context_golden_matrix_and_honest_passthroughs() {
    let dir = tempfile::tempdir().unwrap();
    let store = RecallStore::open(dir.path()).unwrap();

    let mut psql = String::from(
        " id | service  | status  | message\n----+----------+---------+------------------------------\n",
    );
    for i in 0..80 {
        if i == 41 {
            psql.push_str(
                " 41 | billing  | DEGRADED| SQLSTATE[40P01] deadlock detected\n",
            );
        } else {
            psql.push_str(&format!(
                " {i:<2} | worker_{i:<1} | healthy | steady heartbeat batch ok\n"
            ));
        }
    }
    psql.push_str("(80 rows)\n");
    measure_cli(
        "psql-box-table",
        "psql -c 'SELECT * FROM jobs'",
        0,
        &psql,
        &["SQLSTATE[40P01]", "deadlock detected", "(80 rows)"],
        &store,
    );

    let mut tsv = String::from("id\tregion\tstatus\tlatency_ms\n");
    for i in 0..90 {
        if i == 52 {
            tsv.push_str("52\teu-west\tTIMEOUT\t9840\n");
        } else {
            tsv.push_str(&format!("{i}\tus-east\tok\t12\n"));
        }
    }
    measure_payload(
        "tsv-table",
        PayloadKind::Table,
        &tsv,
        &["TIMEOUT", "9840"],
        &store,
    );

    let mut md_tbl = String::from("| pod | phase | restarts |\n| --- | --- | --- |\n");
    for i in 0..80 {
        if i == 37 {
            md_tbl.push_str("| auth-7d9 | CrashLoopBackOff | 14 |\n");
        } else {
            md_tbl.push_str(&format!("| api-{i:02} | Running | 0 |\n"));
        }
    }
    measure_payload(
        "markdown-pipe-table",
        PayloadKind::Table,
        &md_tbl,
        &["CrashLoopBackOff", "auth-7d9"],
        &store,
    );

    let b64 = "MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8A".repeat(25) + "==";
    let mut k8s = format!(
        "apiVersion: v1\nkind: List\nmetadata:\n  managedFields:\n    - manager: kubectl\n      operation: Apply\n      apiVersion: v1\n      time: '2026-12-01T00:00:00Z'\n      fieldsType: FieldsV1\n  caBundle: {b64}\nitems:\n"
    );
    for i in 0..70 {
        if i == 33 {
            k8s.push_str("  - name: svc-payments\n    status: CrashLoopBackOff\n    replicas: 0\n");
        } else {
            k8s.push_str(&format!(
                "  - name: svc-worker-{i:02}\n    status: Running\n    replicas: 3\n"
            ));
        }
    }
    measure_payload(
        "yaml-k8s-manifest",
        PayloadKind::Yaml,
        &k8s,
        &["svc-payments", "CrashLoopBackOff", "base64 omitted"],
        &store,
    );

    let mut stdout_log = String::new();
    for i in 0..100 {
        stdout_log.push_str(&format!(
            "2026-12-01T10:00:{:02}Z DEBUG worker tick {i} ok\n",
            i % 60
        ));
    }
    stdout_log.push_str("2026-12-01T10:02:00Z ERROR envelope_needle at src/api.rs:77\n");
    let mut nodes = serde_json::Map::new();
    for i in 0..50 {
        if i == 24 {
            nodes.insert(
                format!("node_{i:02}"),
                json!({"ok": false, "exit_code": 2, "status_code": 503}),
            );
        } else {
            nodes.insert(
                format!("node_{i:02}"),
                json!({"ok": true, "exit_code": 0, "status_code": 200, "zone": "us-east-1a"}),
            );
        }
    }
    let api_env = serde_json::to_string_pretty(&json!({
        "request_id": "req-991",
        "stdout": stdout_log,
        "nodes": Value::Object(nodes),
        "screenshot": format!("data:image/png;base64,{b64}"),
    }))
    .unwrap();
    measure_payload(
        "nested-json-envelope",
        PayloadKind::Json,
        &api_env,
        &["envelope_needle", "node_24", "503", "base64 omitted"],
        &store,
    );

    let mut rag_md = String::from(
        "---\nsource: docs/auth.md\n---\n\n# Token Refresh\n\n> [!IMPORTANT]\n> Always check [revocation](https://internal.example/revoke) before issuing tokens.\n\n",
    );
    for i in 0..80 {
        rag_md.push_str(&format!(
            "Routine health check probe {i} returned status 200 within SLA bounds.\n"
        ));
    }
    rag_md.push_str("\n## Failure Modes\n\nError: signature mismatch triggers HTTP/1.1 401\n");
    measure_payload(
        "markdown-rag-doc",
        PayloadKind::Markdown,
        &rag_md,
        &[
            "source: docs/auth.md",
            "# Token Refresh",
            "> [!IMPORTANT]",
            "https://internal.example/revoke",
            "HTTP/1.1 401",
        ],
        &store,
    );

    let html_doc = format!(
        "<!DOCTYPE html><html><head><style>{}</style><script>{}</script></head><body><h1>Status</h1><p>ORA-01017: invalid credentials</p></body></html>",
        ".row { display: flex; padding: 4px; }\n".repeat(150),
        "window.__hydrate = function() { return 1; };\n".repeat(150)
    );
    measure_payload(
        "html-doc",
        PayloadKind::Html,
        &html_doc,
        &["ORA-01017: invalid credentials"],
        &store,
    );

    let mut trace_log = String::new();
    for i in 0..100 {
        trace_log.push_str(&format!(
            "2026-12-01T10:00:{:02}Z INFO req_ok id={i}\n",
            i % 60
        ));
        if i == 50 {
            trace_log.push_str("thread 'main' panicked at src/worker.rs:144:5:\n");
            trace_log.push_str("  0: worker::run_job\n");
            trace_log.push_str("  1: runtime::enter\n");
            trace_log.push_str("Caused by:\n");
            trace_log.push_str("  Traceback (most recent call last):\n");
            trace_log.push_str("    File \"/app/jobs.py\", line 88, in dispatch\n");
            trace_log.push_str("  SIGSEGV: segmentation fault\n");
        }
    }
    measure_payload(
        "multi-frame-stack-trace",
        PayloadKind::Logs,
        &trace_log,
        &[
            "worker::run_job",
            "runtime::enter",
            "Caused by:",
            "jobs.py\", line 88",
            "SIGSEGV",
        ],
        &store,
    );

    let mut ps_ft = String::from("Name               Status    CPU\n----               ------    ---\n");
    for i in 0..70 {
        if i == 30 {
            ps_ft.push_str("spooler            Stopped   0\n");
        } else {
            ps_ft.push_str(&format!("svc_host_{i:02}        Running   1\n"));
        }
    }
    measure_payload(
        "pwsh-format-table",
        PayloadKind::Table,
        &ps_ft,
        &["spooler", "Stopped"],
        &store,
    );

    let mut ps_fl = String::new();
    for i in 0..35 {
        if i == 17 {
            ps_fl.push_str("Name   : bad-pod\nState  : Failed\nCode   : 137\n\n");
        } else {
            ps_fl.push_str(&format!(
                "Name   : pod-{i:02}\nState  : Running\nCode   : 0\n\n"
            ));
        }
    }
    measure_payload(
        "pwsh-format-list",
        PayloadKind::Table,
        &ps_fl,
        &["bad-pod", "Failed"],
        &store,
    );

    let mut tf_out = String::new();
    for i in 0..80 {
        tf_out.push_str(&format!(
            "aws_s3_bucket.bucket_{i:02}: Refreshing state... [id=b-{i}]\n"
        ));
    }
    tf_out.push_str("Error: creating S3 Bucket (tf_needle_conflict): BucketAlreadyExists\n");
    measure_cli(
        "uv-run-terraform-plan",
        "uv run --frozen terraform plan | Out-String",
        1,
        &tf_out,
        &["tf_needle_conflict"],
        &store,
    );

    let mut py_wrap = String::new();
    for i in 0..80 {
        py_wrap.push_str(&format!("tests/test_x.py::test_ok_{i:02} PASSED\n"));
    }
    py_wrap.push_str("tests/test_x.py::test_wrap_needle FAILED\n");
    measure_cli(
        "poetry-run-pytest",
        "poetry run pytest -q 2>/dev/null",
        1,
        &py_wrap,
        &["test_wrap_needle"],
        &store,
    );

    let mut file_v1 = String::new();
    for i in 1..=220 {
        file_v1.push_str(&format!("pub fn f_{i:03}() -> u64 {{ {i} }}\n"));
    }
    let file_v1_edit = file_v1.replace("pub fn f_100() -> u64 { 100 }", "pub fn f_100() -> u64 { 777 }");
    let mut pg_dump = String::new();
    for i in 0..90 {
        pg_dump.push_str(&format!("public.table_{i:02}: id bigint, body text\n"));
    }
    let proxy_req = json!({
        "model": "claude-sonnet-4-5",
        "messages": [
            {
                "role": "assistant",
                "content": [
                    { "type": "tool_use", "id": "r1", "name": "read_file", "input": { "path": "src/m.rs" } },
                    { "type": "tool_use", "id": "p1", "name": "mcp__postgres__list_tables", "input": { "schema": "public" } }
                ]
            },
            {
                "role": "user",
                "content": [
                    { "type": "tool_result", "tool_use_id": "r1", "content": file_v1 },
                    { "type": "tool_result", "tool_use_id": "p1", "content": pg_dump }
                ]
            },
            {
                "role": "assistant",
                "content": [
                    {
                        "type": "tool_use",
                        "id": "e1",
                        "name": "edit_file",
                        "input": {
                            "path": "src/m.rs",
                            "old_string": "pub fn f_100() -> u64 { 100 }",
                            "new_string": "pub fn f_100() -> u64 { 777 }"
                        }
                    },
                    { "type": "tool_use", "id": "r2", "name": "read_file", "input": { "path": "src/m.rs" } },
                    { "type": "tool_use", "id": "p2", "name": "mcp__postgres__list_tables", "input": { "schema": "public" } }
                ]
            },
            {
                "role": "user",
                "content": [
                    { "type": "tool_result", "tool_use_id": "r2", "content": file_v1_edit },
                    { "type": "tool_result", "tool_use_id": "p2", "content": pg_dump }
                ]
            }
        ]
    });
    let tr = adapters::transform_request(
        Provider::Anthropic,
        "/v1/messages",
        &serde_json::to_vec(&proxy_req).unwrap(),
        Some(&store),
        false,
    );
    assert!(tr.modified);
    let net_proxy = (tr.before as i64) - (tr.after as i64);
    println!(
        "MATRIX|proxy|multi-turn-edit-and-mcp-dedup|{}|{}|{:+}|{:.1}%|100%",
        tr.before,
        tr.after,
        net_proxy,
        net_proxy as f64 * 100.0 / tr.before as f64
    );

    let mcp_req = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "tinkr_compress", "arguments": { "text": psql } }
    });
    let mcp_resp = mcp::handle_request(&mcp_req, &store, false).unwrap();
    let mcp_txt = mcp_resp["result"]["content"][0]["text"].as_str().unwrap();
    assert!(mcp_txt.contains("SQLSTATE[40P01]") && mcp_txt.contains("[tinkr:"));

    let small = "short output line\n".repeat(5);
    let small_tok = tokenizer::count(&small, TokenizerKind::Exact).tokens;
    assert!(small_tok < 200);
    assert!(compress::compress_tool_result(&small, TokenizerKind::Exact, Some(&store), false).is_none());
    println!("MATRIX|passthrough|small-lt-200-tok|{small_tok}|{small_tok}|0|0.0%|100%");

    let unique_prose: String = (0..60)
        .map(|i| format!("Distinct sentence number {i} covering unique identifier uuid_{i}_alpha.\n"))
        .collect();
    let uniq_tok = tokenizer::count(&unique_prose, TokenizerKind::Exact).tokens;
    assert!(compress::compress_tool_result(&unique_prose, TokenizerKind::Exact, Some(&store), false).is_none());
    println!("MATRIX|passthrough|unique-prose-lt-15pct|{uniq_tok}|{uniq_tok}|0|0.0%|100%");

    let mut bin = vec![b'x'; 2000];
    bin[10] = 0;
    let ctx = Ctx {
        recall: Some(&store),
        unicode: false,
        tokenizer: TokenizerKind::Exact,
    };
    let bin_out = filters::process("cat blob.bin", 0, &bin, &ctx);
    assert!(matches!(bin_out.decision, Decision::Passthrough("binary")));
    assert_eq!(bin_out.output, bin);
}

#[test]
fn hook_p95_latency_under_10ms_across_diverse_commands() {
    let perms = Permissions::default();
    let cmds = [
        "git status",
        "C:\\Program Files\\Git\\cmd\\git.exe diff",
        "uv run --frozen eslint src/",
        "Get-Content src/lib.rs | Select-Object -First 40",
        "kubectl -n prod get pods | Format-Table",
        "terraform show 2>/dev/null",
        "gh pr list",
        "aws s3 ls s3://my-bucket",
        "sed -n '1,80p' src/main.rs",
        "gcloud compute instances list",
    ];
    let payloads: Vec<String> = cmds
        .iter()
        .map(|c| {
            json!({
                "hook_event_name": "PreToolUse",
                "tool_name": "Bash",
                "tool_input": { "command": c }
            })
            .to_string()
        })
        .collect();

    let mut samples_us = Vec::with_capacity(200);
    for i in 0..200 {
        let p = &payloads[i % payloads.len()];
        let t0 = Instant::now();
        let out = hook::handle(Agent::Claude, p, "tinkr", &perms);
        let dt = t0.elapsed().as_micros();
        assert!(out.is_some(), "expected hook rewrite for {}", cmds[i % cmds.len()]);
        samples_us.push(dt);
    }
    samples_us.sort_unstable();
    let p95 = samples_us[(samples_us.len() * 95) / 100];
    println!("HOOK_LATENCY_US|p50={}|p95={p95}|max={}", samples_us[100], samples_us[199]);
    assert!(p95 < 10_000, "hook p95 {p95} us >= 10ms");
}
