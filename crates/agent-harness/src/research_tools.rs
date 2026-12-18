use agent_types::ToolSpec;
use async_trait::async_trait;
use serde_json::{Value, json};

/// Runtime-backed executor for native `research__*` web search, URL fetch,
/// and deep research orchestration tools.
#[async_trait]
pub trait ResearchToolExecutor: Send + Sync {
    async fn web_search(&self, queries: Vec<String>, max_results: u8) -> Result<String, String>;

    async fn web_read_urls(
        &self,
        urls: Vec<String>,
        save_to_workspace: bool,
    ) -> Result<String, String>;

    async fn deep_research(
        &self,
        topic: String,
        depth: String,
        export_format: Option<String>,
    ) -> Result<String, String>;
}

/// Returns `true` if `tool_name` is a native web research tool.
pub fn is_research_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "research__web_search"
            | "research__web_read_urls"
            | "research__deep_research"
            | "web_search"
            | "web_read_urls"
            | "deep_research"
    )
}

/// Returns `true` only when the current turn targets the `research.web` domain
/// (zero schema bloat on pure Office/Craft/local-file turns).
pub fn should_activate_research_tools(
    servers: &[String],
    mcp_servers: &[String],
    query: &str,
) -> bool {
    let explicit_server = servers.iter().chain(mcp_servers.iter()).any(|s| {
        let lower = s.trim().to_ascii_lowercase();
        lower == "research" || lower == "research.web"
    });
    if explicit_server {
        return true;
    }

    let lower = query.to_lowercase();
    if lower.contains("http://") || lower.contains("https://") {
        return true;
    }

    const RESEARCH_CUES: &[&str] = &[
        "web search",
        "deep research",
        "web research",
        "research online",
        "research about",
        "research on",
        "research về",
        "research ve",
        "run research",
        "do research",
        "tìm kiếm về",
        "tim kiem ve",
        "tra cứu về",
        "tra cuu ve",
        "search the web",
        "search the internet",
        "search internet",
        "search online",
        "search for information",
        "find information",
        "find online",
        "look up online",
        "look up information",
        "browse the web",
        "latest news",
        "current price",
        "fact check",
        "fact-check",
        "verify claim",
        "verify claims",
        "verify this claim",
        "verify the claim",
        "verify facts",
        "cross-verify",
        "cross verify",
        "cross-check",
        "synthesize findings",
        "tìm kiếm web",
        "tim kiem web",
        "tìm kiếm trên web",
        "tim kiem tren web",
        "tìm kiếm trên mạng",
        "tim kiem tren mang",
        "tìm trên mạng",
        "tim tren mang",
        "tìm trên internet",
        "tim tren internet",
        "tìm kiếm internet",
        "tim kiem internet",
        "truy cập internet",
        "truy cap internet",
        "tra cứu mạng",
        "tra cuu mang",
        "tra cứu internet",
        "tra cuu internet",
        "tra cứu trực tuyến",
        "tra cuu truc tuyen",
        "tìm kiếm trực tuyến",
        "tim kiem truc tuyen",
        "tìm kiếm thông tin",
        "tim kiem thong tin",
        "tìm thông tin",
        "tim thong tin",
        "tra cứu thông tin",
        "tra cuu thong tin",
        "nghiên cứu sâu",
        "nghien cuu sau",
        "nghiên cứu về",
        "nghien cuu ve",
        "tìm hiểu về",
        "tim hieu ve",
        "tổng hợp thông tin",
        "tong hop thong tin",
        "tổng hợp tin tức",
        "tong hop tin tuc",
        "tổng hợp nghiên cứu",
        "tong hop nghien cuu",
        "kiểm chứng",
        "kiem chung",
        "xác minh thông tin",
        "xac minh thong tin",
        "đối chiếu thông tin",
        "doi chieu thong tin",
        "kiểm tra thông tin",
        "kiem tra thong tin",
        "so sánh thị trường",
        "so sanh thi truong",
        "tin tức mới nhất",
        "tin tuc moi nhat",
        "thông tin mới nhất",
        "thong tin moi nhat",
        "tìm hiểu trên mạng",
        "tim hieu tren mang",
        "cập nhật thị trường",
        "cap nhat thi truong",
        "diễn biến thị trường",
        "dien bien thi truong",
        "giá cả thị trường",
        "gia ca thi truong",
    ];

    if RESEARCH_CUES.iter().any(|cue| lower.contains(cue)) {
        return true;
    }

    const LOCAL_SCOPE_GUARDS: &[&str] = &[
        "trong file",
        "trong tep",
        "trong tệp",
        "trong tai lieu",
        "trong tài liệu",
        "trong workspace",
        "trong thu muc",
        "trong thư mục",
        "trong ma nguon",
        "trong mã nguồn",
        "trong codebase",
        "trong bảng tính",
        "trong bang tinh",
        "trong excel",
        "trong word",
        "trong slide",
        "in codebase",
        "in the file",
        "in workspace",
        "in excel",
        "in word",
        "in the document",
    ];
    if LOCAL_SCOPE_GUARDS.iter().any(|g| lower.contains(g)) {
        return false;
    }

    if contains_ascii_word(&lower, "research")
        || lower.contains("nghiên cứu")
        || lower.contains("nghien cuu")
    {
        return true;
    }

    const SEARCH_VERBS: &[&str] = &[
        "tìm kiếm",
        "tim kiem",
        "tra cứu",
        "tra cuu",
        "tìm thông tin",
        "tim thong tin",
        "tìm hiểu",
        "tim hieu",
        "nghiên cứu",
        "nghien cuu",
        "tổng hợp",
        "tong hop",
        "xác minh",
        "xac minh",
        "kiểm tra",
        "kiem tra",
        "cập nhật",
        "cap nhat",
        "search",
        "research",
        "look up",
        "find",
        "verify",
        "investigate",
        "synthesize",
        "check latest",
    ];
    const LIVE_OR_WORLD_TARGETS: &[&str] = &[
        "internet",
        "online",
        "trực tuyến",
        "truc tuyen",
        "thế giới",
        "the gioi",
        "hôm nay",
        "hom nay",
        "hiện nay",
        "hien nay",
        "mới nhất",
        "moi nhat",
        "gần nhất",
        "gan nhat",
        "tin tức",
        "tin tuc",
        "thị trường",
        "thi truong",
        "thông tin",
        "thong tin",
        "số liệu",
        "so lieu",
        "nguồn",
        "nguon",
        "đúng hay sai",
        "dung hay sai",
        "chính xác",
        "chinh xac",
        "latest",
        "news",
        "today",
        "current",
        "information",
        "findings",
        "claims",
        "claim",
        "facts",
        "sources",
        "web",
    ];

    SEARCH_VERBS.iter().any(|v| lower.contains(v))
        && LIVE_OR_WORLD_TARGETS.iter().any(|t| lower.contains(t))
}

/// Compact `ToolSpec` definitions for `research.web`.
pub fn research_tool_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "research__web_search".to_string(),
            description: "Search the web autonomously via EAA's built-in hidden browser (no API key required) or configured providers (Tavily/Exa/Brave/SearXNG/DuckDuckGo) with URL deduplication.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "queries": {
                        "type": "array",
                        "items": { "type": "string" },
                        "minItems": 1,
                        "description": "1 to 5 search queries"
                    },
                    "max_results": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 20,
                        "description": "Maximum results per query (default: 5)"
                    }
                },
                "required": ["queries"]
            }),
        },
        ToolSpec {
            name: "research__web_read_urls".to_string(),
            description: "Fetch and extract clean Markdown from specific http(s) URLs with SSRF protection, optionally saving into workspace Knowledge Base.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "urls": {
                        "type": "array",
                        "items": { "type": "string" },
                        "minItems": 1,
                        "description": "List of http(s) URLs to read"
                    },
                    "save_to_workspace": {
                        "type": "boolean",
                        "description": "Persist extracted pages permanently in workspace KB (default: false)"
                    }
                },
                "required": ["urls"]
            }),
        },
        ToolSpec {
            name: "research__deep_research".to_string(),
            description: "Run multi-step deep web research: query decomposition, parallel search & SSRF-safe fetch, ephemeral RAG cross-verification, cited synthesis, and optional Office export.".to_string(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "topic": {
                        "type": "string",
                        "description": "Research question or topic"
                    },
                    "depth": {
                        "type": "string",
                        "enum": ["quick", "deep"],
                        "description": "Research depth ('quick' or 'deep', default: 'quick')"
                    },
                    "export_format": {
                        "type": "string",
                        "enum": ["docx", "xlsx", "pptx"],
                        "description": "Optional Office export format"
                    }
                },
                "required": ["topic"]
            }),
        },
    ]
}

/// Validates tool arguments and dispatches to `executor`.
pub async fn execute_research_tool(
    executor: &dyn ResearchToolExecutor,
    tool_name: &str,
    args: &Value,
) -> Result<String, String> {
    let canonical = tool_name
        .strip_prefix("research__")
        .unwrap_or(tool_name);

    match canonical {
        "web_search" => {
            let queries = parse_string_list_aliases(args, &["queries", "query"])?;
            let max_results = args
                .get("max_results")
                .and_then(|v| v.as_u64())
                .map(|n| n.clamp(1, 20) as u8)
                .unwrap_or(5);
            executor.web_search(queries, max_results).await
        }
        "web_read_urls" => {
            let urls = parse_string_list_aliases(args, &["urls", "url"])?;
            let save_to_workspace = args
                .get("save_to_workspace")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            executor.web_read_urls(urls, save_to_workspace).await
        }
        "deep_research" => {
            let topic = args
                .get("topic")
                .or_else(|| args.get("query"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "ERROR: `topic` must be a non-empty string".to_string())?
                .to_string();
            let depth = args
                .get("depth")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| s == "quick" || s == "deep")
                .unwrap_or_else(|| "quick".to_string());
            let export_format = args
                .get("export_format")
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty());
            if let Some(ref fmt) = export_format
                && !matches!(fmt.as_str(), "docx" | "xlsx" | "pptx")
            {
                return Err(format!(
                    "ERROR: unsupported export_format `{fmt}`; expected docx, xlsx, or pptx"
                ));
            }
            executor.deep_research(topic, depth, export_format).await
        }
        other => Err(format!("ERROR: unknown research tool `{other}`")),
    }
}

fn contains_ascii_word(haystack: &str, word: &str) -> bool {
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(word) {
        let abs = start + pos;
        let before_ok = haystack[..abs]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric() && c != '_');
        let after_idx = abs + word.len();
        let after_ok = haystack[after_idx..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric() && c != '_');
        if before_ok && after_ok {
            return true;
        }
        start = abs + word.len();
    }
    false
}

fn parse_string_list_aliases(args: &Value, fields: &[&str]) -> Result<Vec<String>, String> {
    let primary = fields.first().copied().unwrap_or("queries");
    for &field in fields {
        let Some(val) = args.get(field) else {
            continue;
        };
        if let Some(arr) = val.as_array() {
            let items: Vec<String> = arr
                .iter()
                .filter_map(|e| e.as_str().map(str::trim).filter(|s| !s.is_empty()))
                .map(str::to_string)
                .collect();
            if !items.is_empty() {
                return Ok(items);
            }
            return Err(format!(
                "ERROR: `{primary}` must contain at least one non-empty string"
            ));
        }
        if let Some(single) = val.as_str().map(str::trim) {
            if !single.is_empty() {
                return Ok(vec![single.to_string()]);
            }
            return Err(format!(
                "ERROR: `{primary}` must contain at least one non-empty string"
            ));
        }
    }
    Err(format!(
        "ERROR: `{primary}` must be a non-empty array of strings"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockResearchExec;

    #[async_trait]
    impl ResearchToolExecutor for MockResearchExec {
        async fn web_search(&self, queries: Vec<String>, max_results: u8) -> Result<String, String> {
            Ok(json!({ "queries": queries, "max_results": max_results }).to_string())
        }

        async fn web_read_urls(
            &self,
            urls: Vec<String>,
            save_to_workspace: bool,
        ) -> Result<String, String> {
            Ok(json!({ "urls": urls, "save_to_workspace": save_to_workspace }).to_string())
        }

        async fn deep_research(
            &self,
            topic: String,
            depth: String,
            export_format: Option<String>,
        ) -> Result<String, String> {
            Ok(json!({
                "topic": topic,
                "depth": depth,
                "export_format": export_format
            })
            .to_string())
        }
    }

    #[test]
    fn research_tools_do_not_activate_on_pure_office_turns() {
        let word = vec!["word".to_string()];
        let empty: Vec<String> = Vec::new();
        assert!(!should_activate_research_tools(
            &word,
            &word,
            "Soạn thảo báo cáo tài chính quý 4 bằng Word"
        ));
        assert!(!should_activate_research_tools(
            &empty,
            &empty,
            "Calculate budget totals in Excel"
        ));

        assert!(should_activate_research_tools(
            &vec!["research".to_string()],
            &empty,
            "Anything"
        ));
        assert!(should_activate_research_tools(
            &empty,
            &empty,
            "Read https://example.com/article"
        ));
        assert!(should_activate_research_tools(
            &empty,
            &empty,
            "Hãy nghiên cứu sâu về Rust async"
        ));
        assert!(should_activate_research_tools(
            &empty,
            &empty,
            "tìm kiếm thông tin về giá dầu mỏ thế giới trong 3 tháng gần nhất, viết báo cáo word"
        ));
        assert!(should_activate_research_tools(
            &empty,
            &empty,
            "Tra cứu tỷ giá USD hôm nay"
        ));
        assert!(should_activate_research_tools(
            &empty,
            &empty,
            "search latest Brent crude price"
        ));
        assert!(should_activate_research_tools(
            &empty,
            &empty,
            "Search for information about Rust 2026, synthesize findings, and verify the claims"
        ));
        assert!(should_activate_research_tools(
            &empty,
            &empty,
            "Hãy tìm hiểu về thị trường bán dẫn, tổng hợp thông tin và kiểm chứng số liệu"
        ));
        assert!(should_activate_research_tools(
            &empty,
            &empty,
            "Fact-check this claim about global EV sales"
        ));
        assert!(should_activate_research_tools(
            &empty,
            &empty,
            "Research Rust async runtimes"
        ));
        assert!(should_activate_research_tools(
            &empty,
            &empty,
            "Nghiên cứu AI agent"
        ));
        assert!(!should_activate_research_tools(
            &empty,
            &empty,
            "Tìm kiếm hàm main trong mã nguồn workspace"
        ));
        assert!(!should_activate_research_tools(
            &empty,
            &empty,
            "Kiểm tra cập nhật bảng tính trong file excel"
        ));
    }

    #[tokio::test]
    async fn dispatches_compact_research_tools() {
        let exec = MockResearchExec;
        let search_out = execute_research_tool(
            &exec,
            "research__web_search",
            &json!({ "queries": ["rust 2024"], "max_results": 8 }),
        )
        .await
        .expect("web_search ok");
        assert!(search_out.contains("rust 2024"));

        let read_out = execute_research_tool(
            &exec,
            "web_read_urls",
            &json!({ "urls": ["https://example.com"], "save_to_workspace": true }),
        )
        .await
        .expect("web_read_urls ok");
        assert!(read_out.contains("\"save_to_workspace\":true"));

        let deep_out = execute_research_tool(
            &exec,
            "research__deep_research",
            &json!({ "topic": "AI Agents", "depth": "deep", "export_format": "docx" }),
        )
        .await
        .expect("deep_research ok");
        assert!(deep_out.contains("\"depth\":\"deep\""));
        assert!(deep_out.contains("\"export_format\":\"docx\""));

        let bad = execute_research_tool(
            &exec,
            "research__deep_research",
            &json!({ "topic": "AI Agents", "export_format": "exe" }),
        )
        .await;
        assert!(bad.is_err());

        // Singular/string aliases used by smaller API or Web LLMs should still succeed.
        let singular_search = execute_research_tool(
            &exec,
            "research__web_search",
            &json!({ "query": "rust 2026" }),
        )
        .await
        .expect("singular query alias ok");
        assert!(singular_search.contains("rust 2026"));

        let string_urls = execute_research_tool(
            &exec,
            "research__web_read_urls",
            &json!({ "url": "https://example.org/doc" }),
        )
        .await
        .expect("singular url alias ok");
        assert!(string_urls.contains("https://example.org/doc"));

        let query_deep = execute_research_tool(
            &exec,
            "research__deep_research",
            &json!({ "query": "EV battery supply chain" }),
        )
        .await
        .expect("query alias for deep_research ok");
        assert!(query_deep.contains("EV battery supply chain"));
    }
}
