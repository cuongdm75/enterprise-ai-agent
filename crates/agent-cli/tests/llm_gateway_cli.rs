use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use serde_json::Value;
use tempfile::TempDir;

fn read_http_request(stream: &mut std::net::TcpStream) -> String {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut header_end = None;
    let mut content_length = 0usize;

    loop {
        let n = stream.read(&mut chunk).expect("read from mock socket");
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
        if header_end.is_none()
            && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
        {
            header_end = Some(pos + 4);
            let headers = String::from_utf8_lossy(&buf[..pos + 4]);
            for line in headers.lines() {
                if let Some((name, val)) = line.split_once(':')
                    && name.trim().eq_ignore_ascii_case("content-length")
                {
                    content_length = val.trim().parse::<usize>().unwrap_or(0);
                }
            }
        }
        if let Some(end) = header_end
            && buf.len() >= end + content_length
        {
            break;
        }
    }

    String::from_utf8_lossy(&buf).into_owned()
}

fn spawn_mock_openai_ping_server(reply_text: &str) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock ping listener");
    let addr = listener.local_addr().expect("local addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_clone = Arc::clone(&hits);
    let reply = reply_text.to_string();

    thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            hits_clone.fetch_add(1, Ordering::SeqCst);
            let _req = read_http_request(&mut stream);
            let body = serde_json::json!({
                "id": "chatcmpl-ping-1",
                "object": "chat.completion",
                "model": "gpt-4o-mini",
                "choices": [{
                    "index": 0,
                    "message": {
                        "role": "assistant",
                        "content": reply
                    },
                    "finish_reason": "stop"
                }],
                "usage": {
                    "prompt_tokens": 12,
                    "completion_tokens": 4,
                    "total_tokens": 16
                }
            })
            .to_string();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(resp.as_bytes()).expect("write mock resp");
            stream.flush().ok();
        }
    });

    (format!("http://{addr}"), hits)
}

#[test]
fn eaa_llm_routes_json_and_eaa_llm_ping_with_gateway_config() {
    let eaa_bin = env!("CARGO_BIN_EXE_eaa");
    let temp = TempDir::new().unwrap();
    let data_dir = temp.path().join("data");
    fs::create_dir_all(&data_dir).unwrap();

    let (mock_url, mock_hits) = spawn_mock_openai_ping_server("pong from gateway mock");

    let config_toml = format!(
        r#"
[llm]
provider = "gateway"
model = "gpt-4o-mini"

[gateway]
enabled = true
primary_route = "openai-local-mock"
fallback_routes = ["anthropic-backup"]
fallback_on_context_length = true

[gateway.retry]
max_retries = 1
base_delay_ms = 5
max_delay_ms = 20

[[gateway.routes]]
id = "anthropic-backup"
provider = "anthropic"
base_url = "https://api.anthropic.com"
model = "claude-sonnet-4-20250514"
enabled = true

[[gateway.routes]]
id = "openai-local-mock"
provider = "openai"
base_url = "{mock_url}"
model = "gpt-4o-mini"
enabled = true

[gateway.pricing."gpt-4o-mini"]
input_per_million_usd = 0.25
output_per_million_usd = 1.00
cache_read_per_million_usd = 0.05
"#
    );
    fs::write(data_dir.join("config.toml"), config_toml).unwrap();

    // 1. `eaa llm routes --json`
    let routes_out = Command::new(eaa_bin)
        .args([
            "--data-dir",
            data_dir.to_string_lossy().as_ref(),
            "llm",
            "routes",
            "--json",
        ])
        .output()
        .expect("run eaa llm routes --json");
    let routes_stdout = String::from_utf8_lossy(&routes_out.stdout);
    let routes_stderr = String::from_utf8_lossy(&routes_out.stderr);
    assert!(
        routes_out.status.success(),
        "eaa llm routes --json failed:\nstdout:\n{routes_stdout}\nstderr:\n{routes_stderr}"
    );

    let report: Value = serde_json::from_str(&routes_stdout).expect("parse routes JSON");
    assert_eq!(report["gateway_enabled"], true);
    assert_eq!(report["primary_route"], "openai-local-mock");
    assert_eq!(report["fallback_routes"], serde_json::json!(["anthropic-backup"]));
    assert_eq!(report["fallback_on_context_length"], true);
    let routes = report["routes"].as_array().expect("routes array");
    assert_eq!(routes.len(), 2);
    assert_eq!(routes[0]["id"], "openai-local-mock");
    assert_eq!(routes[0]["kind"], "open_ai_compatible");
    assert_eq!(routes[0]["is_primary"], true);
    assert!((routes[0]["input_per_million_usd"].as_f64().unwrap() - 0.25).abs() < 1e-9);
    assert_eq!(routes[1]["id"], "anthropic-backup");
    assert_eq!(routes[1]["kind"], "anthropic");
    assert_eq!(routes[1]["is_primary"], false);

    // 2. `eaa llm ping` hits the configured gateway primary route
    let ping_out = Command::new(eaa_bin)
        .args([
            "--data-dir",
            data_dir.to_string_lossy().as_ref(),
            "llm",
            "ping",
        ])
        .output()
        .expect("run eaa llm ping");
    let ping_stdout = String::from_utf8_lossy(&ping_out.stdout);
    let ping_stderr = String::from_utf8_lossy(&ping_out.stderr);
    assert!(
        ping_out.status.success(),
        "eaa llm ping failed:\nstdout:\n{ping_stdout}\nstderr:\n{ping_stderr}"
    );
    assert!(
        ping_stdout.contains("Model: gpt-4o-mini"),
        "unexpected ping stdout:\n{ping_stdout}"
    );
    assert!(
        ping_stdout.contains("Reply: pong from gateway mock"),
        "unexpected ping stdout:\n{ping_stdout}"
    );
    assert_eq!(mock_hits.load(Ordering::SeqCst), 1);

    // 3. Verify `samples/llm_gateway.example.toml` works with `eaa llm routes --json`
    let manifest_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let sample_path = manifest_dir
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .join("samples")
        .join("llm_gateway.example.toml");
    let sample_data = temp.path().join("sample_data");
    fs::create_dir_all(&sample_data).unwrap();
    fs::copy(&sample_path, sample_data.join("config.toml")).unwrap();

    let sample_out = Command::new(eaa_bin)
        .args([
            "--data-dir",
            sample_data.to_string_lossy().as_ref(),
            "llm",
            "routes",
            "--json",
        ])
        .output()
        .expect("run eaa llm routes --json on sample config");
    assert!(
        sample_out.status.success(),
        "sample llm_gateway.example.toml routes failed:\n{}",
        String::from_utf8_lossy(&sample_out.stderr)
    );
    let sample_report: Value =
        serde_json::from_slice(&sample_out.stdout).expect("parse sample routes JSON");
    assert_eq!(sample_report["gateway_enabled"], true);
    assert_eq!(sample_report["primary_route"], "anthropic-primary");
    assert_eq!(
        sample_report["fallback_routes"],
        serde_json::json!(["openai-fallback", "gemini-fallback", "local-bridge"])
    );
    assert_eq!(sample_report["routes"].as_array().unwrap().len(), 4);
}
