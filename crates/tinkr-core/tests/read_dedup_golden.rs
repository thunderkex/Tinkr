use serde_json::{json, Value};
use tinkr_core::{
    adapters,
    filters::{self, Ctx, Decision},
    mcp,
    provider::Provider,
    recall::RecallStore,
    tokenizer::TokenizerKind,
};

fn sample_rust_file(override_line: Option<(usize, &str)>, crlf: bool) -> String {
    let sep = if crlf { "\r\n" } else { "\n" };
    let mut lines = Vec::with_capacity(260);
    lines.push("pub mod service {".to_string());
    for i in 1..=250 {
        if let Some((ln, custom)) = override_line {
            if i == ln {
                lines.push(custom.to_string());
                continue;
            }
        }
        lines.push(format!(
            "    pub fn compute_slot_{i:03}(seed: u64) -> u64 {{ seed.wrapping_add({i}) }}"
        ));
    }
    lines.push("}".to_string());
    lines.join(sep) + sep
}

#[test]
fn golden_mcp_shell_and_openai_read_dedup_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let store = RecallStore::open(&dir.path().join("recall")).unwrap();
    let fpath = dir.path().join("service.rs");

    let v1 = sample_rust_file(None, false);
    std::fs::write(&fpath, &v1).unwrap();

    let req1 = json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": { "name": "tinkr_read", "arguments": { "path": fpath.to_string_lossy() } }
    });
    let r1 = mcp::handle_request(&req1, &store, false).unwrap();
    assert_eq!(r1["result"]["content"][0]["text"].as_str().unwrap(), v1);

    let v1_crlf = sample_rust_file(None, true);
    std::fs::write(&fpath, &v1_crlf).unwrap();
    let r2 = mcp::handle_request(&req1, &store, false).unwrap();
    let r2_txt = r2["result"]["content"][0]["text"].as_str().unwrap();
    assert!(r2_txt.contains("unchanged since read #1 ["), "{r2_txt}");
    let recall_id = r2_txt
        .split("[tinkr:")
        .nth(1)
        .unwrap()
        .split([' ', '|'])
        .next()
        .unwrap();
    assert_eq!(store.get(recall_id).unwrap(), v1_crlf.as_bytes());

    let req_slice = json!({
        "jsonrpc": "2.0", "id": 3, "method": "tools/call",
        "params": {
            "name": "tinkr_read",
            "arguments": { "path": fpath.to_string_lossy(), "start_line": 40, "end_line": 110 }
        }
    });
    let r3 = mcp::handle_request(&req_slice, &store, false).unwrap();
    let r3_txt = r3["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        r3_txt.contains("unchanged lines 40..110 since read #1 ["),
        "{r3_txt}"
    );

    let v2 = sample_rust_file(
        Some((120, "    pub fn compute_slot_120(seed: u64) -> u64 { seed ^ 0xdead_beef /* golden_edit */ }")),
        false,
    );
    std::fs::write(&fpath, &v2).unwrap();
    let r4 = mcp::handle_request(&req1, &store, false).unwrap();
    let r4_txt = r4["result"]["content"][0]["text"].as_str().unwrap();
    assert!(r4_txt.contains("changed since read #1 ["), "{r4_txt}");
    assert!(r4_txt.contains("golden_edit"), "{r4_txt}");

    let ctx = Ctx {
        recall: Some(&store),
        unicode: false,
        tokenizer: TokenizerKind::Exact,
    };
    let cmd = format!("cat {}", fpath.to_string_lossy());
    let shell_out = filters::process(&cmd, 0, v2.as_bytes(), &ctx);
    assert!(matches!(shell_out.decision, Decision::Compressed { .. }));
    let shell_txt = String::from_utf8_lossy(&shell_out.output);
    assert!(shell_txt.contains("unchanged since read #"), "{shell_txt}");

    let oai_req = json!({
        "model": "gpt-5",
        "messages": [
            { "role": "system", "content": "Response style (Tinkr): active" },
            {
                "role": "assistant",
                "tool_calls": [{
                    "id": "call_1",
                    "type": "function",
                    "function": { "name": "read_file", "arguments": "{\"path\":\"src/mod.rs\"}" }
                }]
            },
            { "role": "tool", "tool_call_id": "call_1", "content": v1 },
            {
                "role": "assistant",
                "tool_calls": [{
                    "id": "call_2",
                    "type": "function",
                    "function": { "name": "read_file", "arguments": "{\"path\":\"src/mod.rs\"}" }
                }]
            },
            { "role": "tool", "tool_call_id": "call_2", "content": v2 }
        ]
    });
    let tr = adapters::transform_request(
        Provider::OpenAi,
        "/v1/chat/completions",
        &serde_json::to_vec(&oai_req).unwrap(),
        Some(&store),
        false,
    );
    assert!(tr.modified);
    let out_oai: Value = serde_json::from_slice(&tr.body).unwrap();
    assert_eq!(out_oai["messages"][2]["content"].as_str().unwrap(), v1);
    let tail_oai = out_oai["messages"][4]["content"].as_str().unwrap();
    assert!(tail_oai.contains("changed since read #1") && tail_oai.contains("golden_edit"));
}

#[test]
fn edit_aware_ranged_shell_reads_and_cross_tool_dedup_across_adapters() {
    let dir = tempfile::tempdir().unwrap();
    let store = RecallStore::open(&dir.path().join("recall")).unwrap();
    let v1 = sample_rust_file(None, false);
    let fpath = dir.path().join("ranged.rs");
    std::fs::write(&fpath, &v1).unwrap();

    let ctx = Ctx {
        recall: Some(&store),
        unicode: false,
        tokenizer: TokenizerKind::Exact,
    };
    let cat_cmd = format!("cat {}", fpath.to_string_lossy());
    let _ = filters::process(&cat_cmd, 0, v1.as_bytes(), &ctx);

    let slice_40_110: String = v1.lines().skip(39).take(71).collect::<Vec<_>>().join("\n");
    let sed_cmd = format!("sed -n '40,110p' {}", fpath.to_string_lossy());
    let sed_out = filters::process(&sed_cmd, 0, slice_40_110.as_bytes(), &ctx);
    assert!(matches!(sed_out.decision, Decision::Compressed { .. }));
    assert!(String::from_utf8_lossy(&sed_out.output).contains("unchanged lines 40..110"));

    let head_60: String = v1.lines().take(60).collect::<Vec<_>>().join("\n");
    let head_cmd = format!("head -n 60 {}", fpath.to_string_lossy());
    let head_out = filters::process(&head_cmd, 0, head_60.as_bytes(), &ctx);
    assert!(matches!(head_out.decision, Decision::Compressed { .. }));
    assert!(String::from_utf8_lossy(&head_out.output).contains("unchanged lines 1..60"));

    let gc_cmd = format!(
        "Get-Content {} | Select-Object -First 60",
        fpath.to_string_lossy()
    );
    let gc_out = filters::process(&gc_cmd, 0, head_60.as_bytes(), &ctx);
    assert!(matches!(gc_out.decision, Decision::Compressed { .. }));
    assert!(String::from_utf8_lossy(&gc_out.output).contains("unchanged lines 1..60"));

    let all_lines: Vec<&str> = v1.lines().collect();
    let tail_50: String = all_lines[all_lines.len() - 50..].join("\n");
    let tail_cmd = format!("tail -n 50 {}", fpath.to_string_lossy());
    let tail_out = filters::process(&tail_cmd, 0, tail_50.as_bytes(), &ctx);
    assert!(matches!(tail_out.decision, Decision::Compressed { .. }));
    assert!(String::from_utf8_lossy(&tail_out.output).contains("unchanged last 50 lines"));

    let gc_tail_cmd = format!("Get-Content {} -Tail 50", fpath.to_string_lossy());
    let gc_tail_out = filters::process(&gc_tail_cmd, 0, tail_50.as_bytes(), &ctx);
    assert!(matches!(gc_tail_out.decision, Decision::Compressed { .. }));
    assert!(String::from_utf8_lossy(&gc_tail_out.output).contains("unchanged last 50 lines"));

    let v1_edited = v1.replace(
        "compute_slot_120(seed: u64) -> u64 { seed.wrapping_add(120) }",
        "compute_slot_120(seed: u64) -> u64 { seed.wrapping_add(999) }",
    );
    let mut mcp_listing = String::new();
    for i in 0..80 {
        mcp_listing.push_str(&format!("table_{i:02}: id integer, payload text, created_at text\n"));
    }
    let anth_req = json!({
        "model": "claude-sonnet-4-5",
        "messages": [
            {
                "role": "assistant",
                "content": [
                    { "type": "tool_use", "id": "tu_r1", "name": "read_file", "input": { "path": "src/srv.rs" } },
                    { "type": "tool_use", "id": "tu_m1", "name": "list_tables", "input": { "db": "prod" } }
                ]
            },
            {
                "role": "user",
                "content": [
                    { "type": "tool_result", "tool_use_id": "tu_r1", "content": v1 },
                    { "type": "tool_result", "tool_use_id": "tu_m1", "content": mcp_listing }
                ]
            },
            {
                "role": "assistant",
                "content": [
                    {
                        "type": "tool_use",
                        "id": "tu_e1",
                        "name": "edit_file",
                        "input": {
                            "path": "src/srv.rs",
                            "old_string": "compute_slot_120(seed: u64) -> u64 { seed.wrapping_add(120) }",
                            "new_string": "compute_slot_120(seed: u64) -> u64 { seed.wrapping_add(999) }"
                        }
                    },
                    { "type": "tool_use", "id": "tu_r2", "name": "read_file", "input": { "path": "src/srv.rs" } },
                    { "type": "tool_use", "id": "tu_m2", "name": "list_tables", "input": { "db": "prod" } }
                ]
            },
            {
                "role": "user",
                "content": [
                    { "type": "tool_result", "tool_use_id": "tu_r2", "content": v1_edited },
                    { "type": "tool_result", "tool_use_id": "tu_m2", "content": mcp_listing }
                ]
            }
        ]
    });
    let anth_tr = adapters::transform_request(
        Provider::Anthropic,
        "/v1/messages",
        &serde_json::to_vec(&anth_req).unwrap(),
        Some(&store),
        false,
    );
    assert!(anth_tr.modified);
    let anth_out: Value = serde_json::from_slice(&anth_tr.body).unwrap();
    assert_eq!(anth_out["messages"][1]["content"][0]["content"], v1);
    assert_eq!(anth_out["messages"][1]["content"][1]["content"], mcp_listing);
    let r2_txt = anth_out["messages"][3]["content"][0]["content"].as_str().unwrap();
    assert!(r2_txt.contains("unchanged since agent edit #"), "{r2_txt}");
    let m2_txt = anth_out["messages"][3]["content"][1]["content"].as_str().unwrap();
    assert!(m2_txt.contains("unchanged tool output since call #"), "{m2_txt}");

    let resp_req = json!({
        "model": "gpt-5",
        "instructions": "Be helpful.",
        "input": [
            { "type": "function_call", "call_id": "fc1", "name": "read_file", "arguments": "{\"path\":\"src/a.rs\"}" },
            { "type": "function_call", "call_id": "fc2", "name": "get_schema", "arguments": "{\"table\":\"users\"}" },
            { "type": "function_call_output", "call_id": "fc1", "output": v1 },
            { "type": "function_call_output", "call_id": "fc2", "output": mcp_listing },
            { "type": "function_call", "call_id": "fc3", "name": "read_file", "arguments": "{\"path\":\"src/a.rs\"}" },
            { "type": "function_call", "call_id": "fc4", "name": "get_schema", "arguments": "{\"table\":\"users\"}" },
            { "type": "function_call_output", "call_id": "fc3", "output": v1 },
            { "type": "function_call_output", "call_id": "fc4", "output": mcp_listing }
        ]
    });
    let resp_tr = adapters::transform_request(
        Provider::OpenAi,
        "/v1/responses",
        &serde_json::to_vec(&resp_req).unwrap(),
        Some(&store),
        false,
    );
    let resp_out: Value = serde_json::from_slice(&resp_tr.body).unwrap();
    assert_eq!(resp_out["input"][2]["output"], v1);
    assert!(resp_out["input"][6]["output"]
        .as_str()
        .unwrap()
        .contains("unchanged since read #"));
    assert!(resp_out["input"][7]["output"]
        .as_str()
        .unwrap()
        .contains("unchanged tool output since call #"));

    let gem_req = json!({
        "systemInstruction": { "parts": [{ "text": "Sys" }] },
        "contents": [
            { "role": "model", "parts": [
                { "functionCall": { "name": "read_file", "args": { "path": "src/g.rs" } } },
                { "functionCall": { "name": "list_tables", "args": { "db": "main" } } }
            ]},
            { "role": "user", "parts": [
                { "functionResponse": { "name": "read_file", "response": { "output": v1 } } },
                { "functionResponse": { "name": "list_tables", "response": { "output": mcp_listing } } }
            ]},
            { "role": "model", "parts": [
                { "functionCall": { "name": "apply_patch", "args": { "patch": "*** Update File: src/g.rs\n@@\n-old\n+new" } } },
                { "functionCall": { "name": "read_file", "args": { "path": "src/g.rs" } } },
                { "functionCall": { "name": "list_tables", "args": { "db": "main" } } }
            ]},
            { "role": "user", "parts": [
                { "functionResponse": { "name": "apply_patch", "response": { "output": "ok" } } },
                { "functionResponse": { "name": "read_file", "response": { "output": v1_edited } } },
                { "functionResponse": { "name": "list_tables", "response": { "output": mcp_listing } } }
            ]}
        ]
    });
    let gem_tr = adapters::transform_request(
        Provider::Gemini,
        "/v1beta/models/gemini:generateContent",
        &serde_json::to_vec(&gem_req).unwrap(),
        Some(&store),
        false,
    );
    let gem_out: Value = serde_json::from_slice(&gem_tr.body).unwrap();
    let gem_read = gem_out["contents"][3]["parts"][1]["functionResponse"]["response"]["output"]
        .as_str()
        .unwrap();
    assert!(!gem_read.contains("unchanged since"), "{gem_read}");
    let gem_list = gem_out["contents"][3]["parts"][2]["functionResponse"]["response"]["output"]
        .as_str()
        .unwrap();
    assert!(gem_list.contains("unchanged tool output since call #"), "{gem_list}");
}
