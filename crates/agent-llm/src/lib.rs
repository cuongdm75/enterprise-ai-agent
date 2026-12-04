use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_types::{LlmConfig, Message, MessageRole, ToolCall, ToolSpec};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum LlmError {
    #[error("http request error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("api error ({status}): {body}")]
    Api { status: u16, body: String },
    #[error("json parse error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("missing API key for Ollama Cloud (set OLLAMA_API_KEY)")]
    MissingApiKey,
    #[error("scripted provider exhausted all responses")]
    ScriptExhausted,
}

pub type Result<T> = std::result::Result<T, LlmError>;

#[derive(Debug, Clone)]
pub struct ChatRequest {
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
}

#[derive(Debug, Clone, Default)]
pub struct TokenUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

#[derive(Debug, Clone)]
pub struct ChatResponse {
    pub content: String,
    pub tool_calls: Vec<ToolCall>,
    pub usage: TokenUsage,
}

#[async_trait]
pub trait LlmProvider: Send + Sync {
    async fn chat(&self, req: ChatRequest) -> Result<ChatResponse>;
    fn model_name(&self) -> &str;
}

pub struct OllamaProvider {
    client: reqwest::Client,
    base_url: String,
    model: String,
    api_key: Option<String>,
}

impl OllamaProvider {
    pub fn from_config(cfg: &LlmConfig, api_key: Option<String>) -> Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(cfg.timeout_secs))
            .build()?;
        Ok(Self {
            client,
            base_url: cfg.base_url.trim_end_matches('/').to_string(),
            model: cfg.model.clone(),
            api_key,
        })
    }

    pub fn from_env(cfg: &LlmConfig) -> Result<Self> {
        let key = std::env::var("OLLAMA_API_KEY").ok().filter(|s| !s.is_empty());
        Self::from_config(cfg, key)
    }

    fn requires_api_key(&self) -> bool {
        let lower = self.base_url.to_ascii_lowercase();
        !(lower.contains("localhost") || lower.contains("127.0.0.1"))
    }
}

#[async_trait]
impl LlmProvider for OllamaProvider {
    fn model_name(&self) -> &str {
        &self.model
    }

    async fn chat(&self, req: ChatRequest) -> Result<ChatResponse> {
        if self.requires_api_key() && self.api_key.is_none() {
            return Err(LlmError::MissingApiKey);
        }

        let url = format!("{}/api/chat", self.base_url);
        let payload = build_ollama_payload(&self.model, &req.messages, &req.tools);

        let mut builder = self.client.post(&url).json(&payload);
        if let Some(ref key) = self.api_key {
            builder = builder.bearer_auth(key);
        }

        let resp = builder.send().await?;
        let status = resp.status();
        let body = resp.text().await?;
        if !status.is_success() {
            return Err(LlmError::Api {
                status: status.as_u16(),
                body,
            });
        }

        parse_ollama_response(&body)
    }
}

pub fn build_ollama_payload(model: &str, messages: &[Message], tools: &[ToolSpec]) -> Value {
    let ollama_messages: Vec<Value> = messages
        .iter()
        .map(|m| {
            let role = match m.role {
                MessageRole::System => "system",
                MessageRole::User => "user",
                MessageRole::Assistant => "assistant",
                MessageRole::Tool => "tool",
            };
            let mut obj = json!({
                "role": role,
                "content": m.content,
            });
            if !m.tool_calls.is_empty() {
                let tcs: Vec<Value> = m
                    .tool_calls
                    .iter()
                    .map(|tc| {
                        json!({
                            "function": {
                                "name": tc.name,
                                "arguments": tc.arguments,
                            }
                        })
                    })
                    .collect();
                if !m.images.is_empty() {
                obj["images"] = Value::Array(
                    m.images.iter().map(|img| Value::String(img.clone())).collect(),
                );
            }
            obj["tool_calls"] = Value::Array(tcs);
            }
            if let Some(ref tn) = m.tool_name {
                if !m.images.is_empty() {
                obj["images"] = Value::Array(
                    m.images.iter().map(|img| Value::String(img.clone())).collect(),
                );
            }
            obj["tool_name"] = Value::String(tn.clone());
            }
            if !m.images.is_empty() {
                obj["images"] = Value::Array(
                    m.images.iter().map(|img| Value::String(img.clone())).collect(),
                );
            }
            obj
        })
        .collect();

    let ollama_tools: Vec<Value> = tools
        .iter()
        .map(|t| {
            json!({
                "type": "function",
                "function": {
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.input_schema,
                }
            })
        })
        .collect();

    let mut body = json!({
        "model": model,
        "messages": ollama_messages,
        "stream": false,
    });
    if !ollama_tools.is_empty() {
        body["tools"] = Value::Array(ollama_tools);
    }
    body
}

#[derive(Debug, Deserialize)]
struct OllamaRawResponse {
    message: OllamaRawMessage,
    #[serde(default)]
    prompt_eval_count: Option<u64>,
    #[serde(default)]
    eval_count: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct OllamaRawMessage {
    #[serde(default)]
    content: String,
    #[serde(default)]
    tool_calls: Vec<OllamaRawToolCall>,
}

#[derive(Debug, Deserialize)]
struct OllamaRawToolCall {
    #[serde(default)]
    id: Option<String>,
    function: OllamaRawFunction,
}

#[derive(Debug, Deserialize)]
struct OllamaRawFunction {
    name: String,
    #[serde(default)]
    arguments: Value,
}

pub fn parse_ollama_response(raw_json: &str) -> Result<ChatResponse> {
    let parsed: OllamaRawResponse = serde_json::from_str(raw_json)?;
    let mut tool_calls = Vec::with_capacity(parsed.message.tool_calls.len());

    for tc in parsed.message.tool_calls {
        let args = match tc.function.arguments {
            Value::String(s) => serde_json::from_str(&s).unwrap_or(Value::String(s)),
            other => other,
        };
        tool_calls.push(ToolCall {
            id: tc.id,
            name: tc.function.name,
            arguments: args,
        });
    }

    Ok(ChatResponse {
        content: parsed.message.content,
        tool_calls,
        usage: TokenUsage {
            prompt_tokens: parsed.prompt_eval_count.unwrap_or(0),
            completion_tokens: parsed.eval_count.unwrap_or(0),
        },
    })
}

/// Deterministic provider for tests and offline verification.
#[derive(Clone)]
pub struct ScriptedProvider {
    model: String,
    responses: Arc<Mutex<VecDeque<ChatResponse>>>,
    recorded_requests: Arc<Mutex<Vec<ChatRequest>>>,
}

impl ScriptedProvider {
    pub fn new(responses: Vec<ChatResponse>) -> Self {
        Self {
            model: "scripted-m1".to_string(),
            responses: Arc::new(Mutex::new(VecDeque::from(responses))),
            recorded_requests: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn recorded_requests(&self) -> Vec<ChatRequest> {
        self.recorded_requests
            .lock()
            .expect("scripted requests mutex poisoned")
            .clone()
    }
}

#[async_trait]
impl LlmProvider for ScriptedProvider {
    fn model_name(&self) -> &str {
        &self.model
    }

    async fn chat(&self, req: ChatRequest) -> Result<ChatResponse> {
        self.recorded_requests
            .lock()
            .expect("scripted requests mutex poisoned")
            .push(req);
        let mut q = self
            .responses
            .lock()
            .expect("scripted responses mutex poisoned");
        q.pop_front().ok_or(LlmError::ScriptExhausted)
    }
}

/// Build deterministic scripted responses for Flow 1 (`pdf -> grid -> word`) inside `workspace` for `input_file`.
pub fn scripted_pdf_grid_word_responses(input_file: &str, workspace: &str) -> Vec<ChatResponse> {
    let ws = std::path::Path::new(workspace);
    let csv_out = ws.join("quote_summary.csv").to_string_lossy().to_string();
    let md_out = ws.join("quote_report.md").to_string_lossy().to_string();

    let parsed_rows: Vec<Value> = std::fs::read_to_string(input_file)
        .ok()
        .map(|content| {
            content
                .lines()
                .filter_map(|line| {
                    let t = line.trim();
                    if t.is_empty()
                        || t.starts_with('#')
                        || t.eq_ignore_ascii_case("item,qty,price")
                    {
                        return None;
                    }
                    let parts: Vec<&str> = t.split(',').map(|s| s.trim()).collect();
                    if parts.len() == 3
                        && let (Ok(qty), Ok(price)) =
                            (parts[1].parse::<f64>(), parts[2].parse::<f64>())
                    {
                        Some(json!({
                            "item": parts[0],
                            "qty": qty,
                            "price": price,
                        }))
                    } else {
                        None
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    let rows = if parsed_rows.is_empty() {
        vec![
            json!({ "item": "Server License", "qty": 2, "price": 1500.0 }),
            json!({ "item": "Setup Service", "qty": 1, "price": 800.0 }),
            json!({ "item": "Annual Support", "qty": 3, "price": 300.0 }),
        ]
    } else {
        parsed_rows
    };
    let row_count = rows.len();

    vec![
        ChatResponse {
            content: "Step 1: Extracting table rows from PDF input.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("call_1".to_string()),
                name: "pdf__extract_tables".to_string(),
                arguments: json!({ "path": input_file }),
            }],
            usage: TokenUsage {
                prompt_tokens: 120,
                completion_tokens: 35,
            },
        },
        ChatResponse {
            content: "Step 2: Writing calculated spreadsheet via GridCraft.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("call_2".to_string()),
                name: "grid__write_sheet".to_string(),
                arguments: json!({
                    "output": csv_out,
                    "rows": rows,
                }),
            }],
            usage: TokenUsage {
                prompt_tokens: 180,
                completion_tokens: 55,
            },
        },
        ChatResponse {
            content: "Step 3: Generating executive WordCraft report.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("call_3".to_string()),
                name: "word__write_report".to_string(),
                arguments: json!({
                    "output": md_out,
                    "title": "Bao cao Du toan & Bao gia",
                    "summary": format!("Da tong hop day du {row_count} hang muc tu tai lieu PDF dau vao va tinh toan bang GridCraft."),
                    "table_path": csv_out
                }),
            }],
            usage: TokenUsage {
                prompt_tokens: 220,
                completion_tokens: 60,
            },
        },
        ChatResponse {
            content: "Hoan thanh luong PDF -> Grid -> Word. Da tao quote_summary.csv va quote_report.md.".to_string(),
            tool_calls: Vec::new(),
            usage: TokenUsage {
                prompt_tokens: 250,
                completion_tokens: 30,
            },
        },
    ]
}

/// Build deterministic scripted responses for Flow 2 (`mail -> board task -> draft -> send approval`).
pub fn scripted_mail_triage_responses(message_json: &Value, workspace: &str) -> Vec<ChatResponse> {
    let from = message_json
        .get("from")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown@example.com");
    let subject = message_json
        .get("subject")
        .and_then(|v| v.as_str())
        .unwrap_or("Không có tiêu đề");
    let body = message_json
        .get("body")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let attachments: Vec<String> = message_json
        .get("attachments")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();

    let combined = format!("{subject} {body}").to_lowercase();
    let assignee = if combined.contains("báo giá")
        || combined.contains("bao gia")
        || combined.contains("quote")
    {
        "Phòng Kinh doanh – Nguyễn Văn An"
    } else if combined.contains("thanh toán")
        || combined.contains("thanh toan")
        || combined.contains("hóa đơn")
        || combined.contains("hoa don")
        || combined.contains("invoice")
    {
        "Phòng Kế toán – Trần Thị Bình"
    } else if combined.contains("lỗi")
        || combined.contains("loi")
        || combined.contains("sự cố")
        || combined.contains("su co")
        || combined.contains("kỹ thuật")
        || combined.contains("ky thuat")
    {
        "Phòng IT – Lê Minh Cường"
    } else {
        "Trưởng phòng Điều phối"
    };

    let priority = if combined.contains("gấp")
        || combined.contains("khẩn")
        || combined.contains("urgent")
        || combined.contains("cần trước")
    {
        "high"
    } else {
        "normal"
    };

    let due = if combined.contains("2026-12-15") || combined.contains("15/12") {
        Some("2026-12-15")
    } else {
        None
    };

    let draft_out = std::path::Path::new(workspace)
        .join("reply_draft.md")
        .to_string_lossy()
        .to_string();

    let mut task_args = json!({
        "title": format!("Xử lý email: {subject}"),
        "assignee": assignee,
        "priority": priority,
        "summary": format!("Email từ {from}. Nội dung chính: {}", body.chars().take(180).collect::<String>()),
        "attachments": attachments,
    });
    if let Some(d) = due
        && let Some(obj) = task_args.as_object_mut()
    {
        obj.insert("due".to_string(), json!(d));
    }

    let reply_subject = format!("Re: {subject}");
    let reply_body = format!(
        "Kính gửi {from},\n\nChúng tôi đã tiếp nhận yêu cầu \"{subject}\" và chuyển tới {assignee} xử lý theo quy trình.\n\nTrân trọng,\nEnterprise AI Agent"
    );

    vec![
        ChatResponse {
            content: "Bước 1: Tạo thẻ giao việc đề xuất trên Control Board theo Ma trận phân công.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("mail_tc_1".to_string()),
                name: "board__create_task".to_string(),
                arguments: task_args,
            }],
            usage: TokenUsage {
                prompt_tokens: 140,
                completion_tokens: 45,
            },
        },
        ChatResponse {
            content: "Bước 2: Soạn bản nháp email phản hồi trong workspace.".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("mail_tc_2".to_string()),
                name: "mail__save_draft".to_string(),
                arguments: json!({
                    "output": draft_out,
                    "to": from,
                    "subject": reply_subject,
                    "body": reply_body,
                }),
            }],
            usage: TokenUsage {
                prompt_tokens: 180,
                completion_tokens: 45,
            },
        },
        ChatResponse {
            content: "Bước 3: Đề xuất gửi email phản hồi (chờ quản lý phê duyệt Tier 3).".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("mail_tc_3".to_string()),
                name: "mail__send".to_string(),
                arguments: json!({
                    "to": from,
                    "subject": reply_subject,
                    "body": reply_body,
                }),
            }],
            usage: TokenUsage {
                prompt_tokens: 210,
                completion_tokens: 40,
            },
        },
        ChatResponse {
            content: "Đã hoàn tất giao việc và gửi email phản hồi sau khi được phê duyệt.".to_string(),
            tool_calls: Vec::new(),
            usage: TokenUsage {
                prompt_tokens: 240,
                completion_tokens: 25,
            },
        },
    ]
}

pub fn scripted_resume_finish() -> Vec<ChatResponse> {
    vec![ChatResponse {
        content: "Đã hoàn tất tác vụ sau khi phê duyệt.".to_string(),
        tool_calls: Vec::new(),
        usage: TokenUsage {
            prompt_tokens: 50,
            completion_tokens: 15,
        },
    }]
}

pub fn scripted_chat_echo(text: &str) -> Vec<ChatResponse> {
    vec![ChatResponse {
        content: format!(
            "(Chế độ offline) Đã nhận yêu cầu: \"{text}\". Để thực thi bằng AI thật, hãy cấu hình Ollama Cloud / Local Ollama trong phần Cài đặt."
        ),
        tool_calls: Vec::new(),
        usage: TokenUsage {
            prompt_tokens: 30,
            completion_tokens: 30,
        },
    }]
}

/// Deterministic scripted responses for the demo Business MCP (`jira`) flow.
pub fn scripted_business_mcp_responses(prompt: &str) -> Vec<ChatResponse> {
    let summary = if prompt.trim().is_empty() {
        "Yêu cầu mới từ Business MCP Flow".to_string()
    } else {
        prompt.lines().next().unwrap_or("Yêu cầu mới").chars().take(80).collect()
    };
    vec![
        ChatResponse {
            content: "Bước 1: Tra cứu các ticket hiện có trên Jira (Tier 1 ReadOnly).".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("biz_tc_1".to_string()),
                name: "jira__search_issues".to_string(),
                arguments: json!({ "query": "" }),
            }],
            usage: TokenUsage {
                prompt_tokens: 90,
                completion_tokens: 25,
            },
        },
        ChatResponse {
            content: "Bước 2: Đề xuất tạo ticket Jira mới (Tier 3 ExternalSideEffect - chờ phê duyệt).".to_string(),
            tool_calls: vec![ToolCall {
                id: Some("biz_tc_2".to_string()),
                name: "jira__create_issue".to_string(),
                arguments: json!({
                    "project": "PROJ",
                    "summary": summary,
                    "assignee": "Nguyễn Văn An",
                    "priority": "high"
                }),
            }],
            usage: TokenUsage {
                prompt_tokens: 130,
                completion_tokens: 35,
            },
        },
        ChatResponse {
            content: "Đã tạo ticket Jira thành công sau khi được quản lý phê duyệt.".to_string(),
            tool_calls: Vec::new(),
            usage: TokenUsage {
                prompt_tokens: 160,
                completion_tokens: 20,
            },
        },
    ]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderPingResult {
    pub model: String,
    pub reply: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ollama_response_with_tool_calls() {
        let sample = r#"{
            "model": "gpt-oss:120b",
            "message": {
                "role": "assistant",
                "content": "Calling extract",
                "tool_calls": [
                    {
                        "id": "tc_1",
                        "function": {
                            "name": "pdf__extract_tables",
                            "arguments": {
                                "path": "quote.pdf"
                            }
                        }
                    }
                ]
            },
            "done": true,
            "prompt_eval_count": 42,
            "eval_count": 15
        }"#;

        let parsed = parse_ollama_response(sample).unwrap();
        assert_eq!(parsed.content, "Calling extract");
        assert_eq!(parsed.tool_calls.len(), 1);
        assert_eq!(parsed.tool_calls[0].name, "pdf__extract_tables");
        assert_eq!(parsed.tool_calls[0].arguments["path"], "quote.pdf");
        assert_eq!(parsed.usage.prompt_tokens, 42);
        assert_eq!(parsed.usage.completion_tokens, 15);
    }

    #[tokio::test]
    async fn ollama_cloud_live_smoke() {
        let Ok(key) = std::env::var("OLLAMA_API_KEY") else {
            eprintln!("skipped: OLLAMA_API_KEY not set");
            return;
        };
        if key.trim().is_empty() {
            eprintln!("skipped: OLLAMA_API_KEY is empty");
            return;
        }
        let cfg = LlmConfig::default();
        let provider = OllamaProvider::from_config(&cfg, Some(key)).unwrap();
        let resp = provider
            .chat(ChatRequest {
                messages: vec![Message::user("Reply with single word: OK")],
                tools: Vec::new(),
            })
            .await
            .expect("Ollama Cloud live ping should succeed when key is valid");
        assert!(!resp.content.is_empty());
    }
}
