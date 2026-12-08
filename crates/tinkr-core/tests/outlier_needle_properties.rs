use serde_json::{json, Value};
use tinkr_core::{
    compress,
    filters::{self, Ctx, Decision},
    recall::RecallStore,
    tokenizer::TokenizerKind,
};

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn range(&mut self, max: usize) -> usize {
        (self.next() as usize) % max.max(1)
    }
}

#[test]
fn property_random_needle_in_random_log_haystack_always_survives() {
    let dir = tempfile::tempdir().unwrap();
    let store = RecallStore::open(dir.path()).unwrap();
    let ctx = Ctx {
        recall: Some(&store),
        unicode: false,
        tokenizer: TokenizerKind::Exact,
    };
    let mut rng = Rng(0x2026_1125_cafe_babe);

    let templates = [
        ("INFO", "gateway request_completed route=/v1/items status=200"),
        ("DEBUG", "scheduler worker_heartbeat active_jobs=4 queue_lag_ms=2"),
        ("INFO", "cache lru_lookup bucket=session hit=true ttl_sec=300"),
    ];

    for trial in 0..150usize {
        let len = 120 + rng.range(240);
        let needle_pos = rng.range(len);
        let needle_token = format!("UNIQUE_OUTLIER_NEEDLE_{trial}_{:08x}", rng.next() as u32);
        let needle_kind = trial % 4;

        let mut lines = Vec::with_capacity(len);
        for i in 0..len {
            if i == needle_pos {
                let needle_line = match needle_kind {
                    0 => format!(
                        "2026-11-25T12:{:02}:{:02}Z INFO schema_cutover_applied marker={needle_token} shard=7",
                        i % 60,
                        (i * 3) % 60
                    ),
                    1 => format!(
                        "2026-11-25T12:{:02}:{:02}Z NOTICE leader_switched target={needle_token}",
                        i % 60,
                        (i * 3) % 60
                    ),
                    2 => format!(
                        "2026-11-25T12:{:02}:{:02}Z INFO payload_dump {needle_token} {}",
                        i % 60,
                        (i * 3) % 60,
                        "extra_context_segment ".repeat(14)
                    ),
                    _ => format!(
                        "2026-11-25T12:{:02}:{:02}Z WARN transient_spike code={needle_token}",
                        i % 60,
                        (i * 3) % 60
                    ),
                };
                lines.push(needle_line);
            } else {
                let (lvl, body) = templates[rng.range(templates.len())];
                lines.push(format!(
                    "2026-11-25T12:{:02}:{:02}Z {lvl} req_id={:06x} {body} seq={i}",
                    i % 60,
                    (i * 7) % 60,
                    rng.next() & 0xffffff
                ));
            }
        }
        let first_line = lines[0].clone();
        let last_line = lines[len - 1].clone();
        let raw = lines.join("\n") + "\n";

        let shell_out = filters::process("kubectl logs deploy/app", 0, raw.as_bytes(), &ctx);
        assert!(matches!(shell_out.decision, Decision::Compressed { .. }));
        let shell_txt = String::from_utf8_lossy(&shell_out.output);
        assert!(
            shell_txt.contains(&needle_token),
            "shell log filter lost needle on trial {trial} (pos={needle_pos}/{len}):\n{shell_txt}"
        );
        assert!(shell_txt.contains(&first_line), "lost first line on trial {trial}");
        assert!(shell_txt.contains(&last_line), "lost last line on trial {trial}");

        let proxy_out = compress::compress_tool_result(&raw, TokenizerKind::Exact, None, false)
            .expect("proxy log compressor must compress");
        assert!(
            proxy_out.text.contains(&needle_token),
            "proxy log compressor lost needle on trial {trial} (pos={needle_pos}/{len})"
        );
        assert!(proxy_out.text.contains(&first_line));
        assert!(proxy_out.text.contains(&last_line));
    }
}

#[test]
fn property_random_needle_in_random_json_and_jsonl_haystack_always_survives() {
    let mut rng = Rng(0x9988_7766_5544_3322);

    for trial in 0..100usize {
        let len = 60 + rng.range(120);
        let needle_pos = rng.range(len);
        let needle_token = format!("JSON_OUTLIER_{trial}_{:06x}", rng.next() & 0xffffff);
        let variant = trial % 4;

        let mut items: Vec<Value> = Vec::with_capacity(len);
        for i in 0..len {
            if i == needle_pos {
                let obj = match variant {
                    0 => json!({"id": i, "status": needle_token, "latency_ms": 15, "pad": "steady_state_record"}),
                    1 => json!({"id": i, "status": "ok", "latency_ms": 15, "pad": "steady_state_record", "custom_tag": needle_token}),
                    2 => json!({"id": i, "status": "ok", "latency_ms": needle_token, "pad": "steady_state_record"}),
                    _ => json!({"id": i, "status": "ok", "latency_ms": 15, "pad": "steady_state_record", "note": needle_token}),
                };
                items.push(obj);
            } else {
                items.push(json!({
                    "id": i,
                    "status": "ok",
                    "latency_ms": 10 + (rng.next() % 20),
                    "pad": "steady_state_record_repetitive_telemetry_filler",
                    "note": Value::Null
                }));
            }
        }

        let json_str = serde_json::to_string_pretty(&items).unwrap();
        let compressed_json =
            compress::compress_tool_result(&json_str, TokenizerKind::Exact, None, false)
                .expect("JSON array must compress");
        assert!(
            compressed_json.text.contains(&needle_token),
            "JSON array lost outlier needle on trial {trial} (variant={variant}, pos={needle_pos}/{len}):\n{}",
            compressed_json.text
        );
        assert!(compressed_json.text.contains("\"id\":0"));
        assert!(compressed_json.text.contains(&format!("\"id\":{}", len - 1)));

        let jsonl_str = items
            .iter()
            .map(|v| serde_json::to_string(v).unwrap())
            .collect::<Vec<_>>()
            .join("\n");
        let compressed_jsonl =
            compress::compress_tool_result(&jsonl_str, TokenizerKind::Exact, None, false)
                .expect("JSONL must compress");
        assert!(
            compressed_jsonl.text.contains(&needle_token),
            "JSONL lost outlier needle on trial {trial} (variant={variant}, pos={needle_pos}/{len})"
        );
    }
}

#[test]
fn property_structured_and_text_needles_survive_across_all_payload_kinds() {
    let mut rng = Rng(0x5151_2026_cafe_0001);

    for trial in 0..80usize {
        let len = 50 + rng.range(60);
        let pos = 10 + rng.range(len.saturating_sub(20));
        let tag = format!("STRUCT_NEEDLE_{trial}_{:06x}", rng.next() & 0xffffff);

        let structured_line = match trial % 9 {
            0 => format!("ok: false tag={tag}"),
            1 => format!("success: false tag={tag}"),
            2 => format!("isError: true tag={tag}"),
            3 => format!("exit_code: 2 tag={tag}"),
            4 => format!("HTTP/1.1 503 Service Unavailable tag={tag}"),
            5 => format!("SQLSTATE[40P01] deadlock tag={tag}"),
            6 => format!("ORA-01017 invalid login tag={tag}"),
            7 => format!("SIGSEGV segmentation fault tag={tag}"),
            _ => format!("<<<<<<< HEAD {tag}"),
        };

        let json_arr: Vec<Value> = (0..len)
            .map(|i| {
                if i == pos {
                    match trial % 4 {
                        0 => json!({"id": i, "ok": false, "tag": tag}),
                        1 => json!({"id": i, "isError": true, "tag": tag}),
                        2 => json!({"id": i, "exit_code": 7, "tag": tag}),
                        _ => json!({"id": i, "status_code": 502, "tag": tag}),
                    }
                } else {
                    json!({"id": i, "ok": true, "isError": false, "exit_code": 0, "status_code": 200, "pad": "repetitive_payload"})
                }
            })
            .collect();
        let json_s = serde_json::to_string_pretty(&json_arr).unwrap();
        let r = compress::compress_tool_result(&json_s, TokenizerKind::Exact, None, false)
            .expect("structured JSON must compress");
        assert!(r.text.contains(&tag), "JSON lost structured needle {trial}");

        let kind_idx = trial % 4;
        let table = match kind_idx {
            0 => {
                let mut s = String::from("id,svc,status,note\n");
                for i in 0..len {
                    if i == pos {
                        s.push_str(&format!("{i},api,ERR,{structured_line}\n"));
                    } else {
                        s.push_str(&format!("{i},worker,ok,steady heartbeat\n"));
                    }
                }
                s
            }
            1 => {
                let mut s = String::from("id\tsvc\tstatus\tnote\n");
                for i in 0..len {
                    if i == pos {
                        s.push_str(&format!("{i}\tapi\tERR\t{structured_line}\n"));
                    } else {
                        s.push_str(&format!("{i}\tworker\tok\tsteady heartbeat\n"));
                    }
                }
                s
            }
            2 => {
                let mut s = String::from("| id | svc | status | note |\n| --- | --- | --- | --- |\n");
                for i in 0..len {
                    if i == pos {
                        s.push_str(&format!("| {i} | api | ERR | {structured_line} |\n"));
                    } else {
                        s.push_str(&format!("| {i} | worker | ok | steady heartbeat |\n"));
                    }
                }
                s
            }
            _ => {
                let mut s = String::from(" id | svc | status | note\n----+-----+--------+------------------\n");
                for i in 0..len {
                    if i == pos {
                        s.push_str(&format!(" {i} | api | ERR | {structured_line}\n"));
                    } else {
                        s.push_str(&format!(" {i} | worker | ok | steady heartbeat\n"));
                    }
                }
                s
            }
        };
        let r = compress::compress_tool_result(&table, TokenizerKind::Exact, None, false)
            .expect("table must compress");
        assert!(r.text.contains(&tag), "table kind {kind_idx} lost needle {trial}");

        let mut yaml = String::from("items:\n");
        for i in 0..len {
            if i == pos {
                yaml.push_str(&format!("  - name: item_{i}\n    note: \"{structured_line}\"\n"));
            } else {
                yaml.push_str(&format!("  - name: item_{i}\n    note: healthy_steady\n"));
            }
        }
        let r = compress::compress_tool_result(&yaml, TokenizerKind::Exact, None, false)
            .expect("YAML must compress");
        assert!(r.text.contains(&tag), "YAML lost needle {trial}");

        let mut xml = String::from("<?xml version=\"1.0\"?>\n<rows>\n");
        for i in 0..len {
            if i == pos {
                xml.push_str(&format!("  <row id=\"{i}\">{structured_line}</row>\n"));
            } else {
                xml.push_str(&format!("  <row id=\"{i}\">steady_ok_record</row>\n"));
            }
        }
        xml.push_str("</rows>\n");
        let r = compress::compress_tool_result(&xml, TokenizerKind::Exact, None, false)
            .expect("XML must compress");
        assert!(r.text.contains(&tag), "XML lost needle {trial}");

        let mut md = String::from("# Report\n\n## Details\n\n");
        for i in 0..len {
            if i == pos {
                md.push_str(&format!("Alert: {structured_line}\n"));
            } else {
                md.push_str(&format!("Routine item {i} verified within SLA.\n"));
            }
        }
        let r = compress::compress_tool_result(&md, TokenizerKind::Exact, None, false)
            .expect("Markdown must compress");
        assert!(r.text.contains(&tag), "Markdown lost needle {trial}");

        let mut diff = String::from("diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,90 +1,90 @@\n");
        for i in 0..len {
            if i == pos {
                diff.push_str(&format!("+ // {structured_line}\n"));
            } else {
                diff.push_str(&format!("  let unchanged_{i} = step({i});\n"));
            }
        }
        let r = compress::compress_tool_result(&diff, TokenizerKind::Exact, None, false)
            .expect("Diff must compress");
        assert!(r.text.contains(&tag), "Diff lost needle {trial}");
    }
}
