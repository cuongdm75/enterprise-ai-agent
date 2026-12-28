use agent_types::ToolSpec;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Per-item snippet budget for compact `research__web_search` Markdown output.
const MAX_SEARCH_SNIPPET_CHARS: usize = 500;
/// Total character budget for compact `research__web_search` Markdown output.
const MAX_SEARCH_TOTAL_CHARS: usize = 12_000;
/// Per-page Markdown content budget for compact `research__web_read_urls` output.
const MAX_PAGE_MARKDOWN_CHARS: usize = 4_000;
/// Total character budget for compact `research__web_read_urls` output.
const MAX_READ_TOTAL_CHARS: usize = 24_000;
/// Maximum number of search results rendered in compact Markdown.
const MAX_RENDERED_SEARCH_RESULTS: usize = 20;

/// Optional filter parameters forwarded from `research__web_search`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSearchOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub include_domains: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude_domains: Vec<String>,
}

impl WebSearchOptions {
    pub fn is_empty(&self) -> bool {
        self.days.is_none()
            && self.topic.is_none()
            && self.language.is_none()
            && self.include_domains.is_empty()
            && self.exclude_domains.is_empty()
    }
}

/// Runtime-backed executor for native `research__*` web search, URL fetch,
/// and deep research orchestration tools.
#[async_trait]
pub trait ResearchToolExecutor: Send + Sync {
    async fn web_search(&self, queries: Vec<String>, max_results: u8) -> Result<String, String>;

    /// Optional filtered web search hook. Defaults to `web_search` for backwards
    /// compatibility with existing executors that do not yet support filters.
    async fn web_search_with_options(
        &self,
        queries: Vec<String>,
        max_results: u8,
        options: WebSearchOptions,
    ) -> Result<String, String> {
        let _ = options;
        self.web_search(queries, max_results).await
    }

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

    // Unambiguously web-targeted phrases always activate research tools.
    const EXPLICIT_ONLINE_CUES: &[&str] = &[
        "web search",
        "deep research",
        "web research",
        "research online",
        "search the web",
        "search the internet",
        "search internet",
        "search online",
        "find online",
        "look up online",
        "browse the web",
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
        "tìm hiểu trên mạng",
        "tim hieu tren mang",
        "trên web",
        "tren web",
        "trên mạng",
        "tren mang",
        "trên internet",
        "tren internet",
    ];
    if EXPLICIT_ONLINE_CUES.iter().any(|cue| lower.contains(cue)) {
        return true;
    }

    // Local-scope guards prevent false positives when the user explicitly
    // references local files, code, repos, Zalo, CAD, or scoped Office/PDF docs.
    const LOCAL_SCOPE_GUARDS: &[&str] = &[
        "trong file",
        "trong tep",
        "trong tệp",
        "file này",
        "file nay",
        "tệp này",
        "tep nay",
        "hai file",
        "2 file",
        "cục bộ",
        "cuc bo",
        "trong tai lieu",
        "trong tài liệu",
        "tài liệu này",
        "tai lieu nay",
        "trong workspace",
        "trong thu muc",
        "trong thư mục",
        "trong ma nguon",
        "trong mã nguồn",
        "mã nguồn",
        "ma nguon",
        "source code",
        "trong codebase",
        "trong repo",
        "repo này",
        "repo nay",
        "trong bảng tính",
        "trong bang tinh",
        "bảng tính",
        "bang tinh",
        "trong excel",
        "trong csv",
        "trong word",
        "trong slide",
        "trong powerpoint",
        "trong pdf",
        "file pdf",
        "pdf này",
        "pdf nay",
        "bản vẽ",
        "ban ve",
        "file cad",
        "trong cad",
        "autocad",
        "zalo",
        "tin nhắn",
        "tin nhan",
        "in codebase",
        "this codebase",
        "in repo",
        "in the repo",
        "in this repo",
        "this repo",
        "local repo",
        "my repo",
        "local file",
        "local files",
        "local code",
        "local folder",
        "local pdf",
        "in local",
        "my code",
        "my files",
        "my document",
        "my pdf",
        "attached file",
        "uploaded file",
        "this file",
        "two files",
        "these files",
        "in the file",
        "in this file",
        "in workspace",
        "in this workspace",
        "in folder",
        "in this folder",
        "in excel",
        "in csv",
        "in spreadsheet",
        "in the spreadsheet",
        "in word",
        "in slide",
        "in powerpoint",
        "in pdf",
        "in the pdf",
        "this pdf",
        "in cad",
        "in the document",
        "this document",
        "cargo.toml",
        "package.json",
        "tsconfig",
    ];
    if LOCAL_SCOPE_GUARDS.iter().any(|g| lower.contains(g))
        || contains_ascii_word(&lower, "dwg")
        || contains_ascii_word(&lower, "dxf")
    {
        return false;
    }

    const RESEARCH_CUES: &[&str] = &[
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
        "search for information",
        "find information",
        "look up information",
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

    if SEARCH_VERBS.iter().any(|v| lower.contains(v))
        && LIVE_OR_WORLD_TARGETS.iter().any(|t| lower.contains(t))
    {
        return true;
    }

    // Implicit live-fact / external-synthesis cues (VN & EN) that don't always
    // include an explicit "search" verb.
    const IMPLICIT_LIVE_FACT_PHRASES: &[&str] = &[
        // Vietnamese market / weather / news / recency / comparison / entity queries
        "giá vàng",
        "gia vang",
        "tỷ giá",
        "ty gia",
        "tỉ giá",
        "ti gia",
        "lãi suất",
        "lai suat",
        "dầu brent",
        "dau brent",
        "giá dầu",
        "gia dau",
        "giá xăng",
        "gia xang",
        "giá bitcoin",
        "gia bitcoin",
        "giá btc",
        "gia btc",
        "giá cổ phiếu",
        "gia co phieu",
        "chứng khoán",
        "chung khoan",
        "vn-index",
        "vnindex",
        "lạm phát",
        "lam phat",
        "thời tiết",
        "thoi tiet",
        "tin tức",
        "tin tuc",
        "bản tin",
        "ban tin",
        "mới nhất",
        "moi nhat",
        "hôm nay",
        "hom nay",
        "so sánh",
        "so sanh",
        "phiên bản mới",
        "phien ban moi",
        "bản cập nhật mới",
        "ban cap nhat moi",
        "tổng thống",
        "tong thong",
        "thủ tướng",
        "thu tuong",
        // English market / weather / news / recency / comparison / entity queries
        "brent crude",
        "stock price",
        "gold price",
        "oil price",
        "exchange rate",
        "interest rate",
        "inflation rate",
        "weather forecast",
        "breaking news",
        "release notes",
        "new version",
        "latest version",
        "market cap",
        "who is",
        "right now",
        "as of today",
    ];
    if IMPLICIT_LIVE_FACT_PHRASES
        .iter()
        .any(|cue| lower.contains(cue))
    {
        return true;
    }

    if contains_word(&lower, "ai là") || contains_word(&lower, "ai la") {
        return true;
    }

    const IMPLICIT_LIVE_FACT_WORDS: &[&str] = &[
        "latest",
        "weather",
        "news",
        "price",
        "prices",
        "compare",
        "versus",
        "vs",
        "ceo",
        "cfo",
        "cto",
        "cpi",
        "gdp",
        "today",
    ];
    if IMPLICIT_LIVE_FACT_WORDS
        .iter()
        .any(|w| contains_ascii_word(&lower, w))
    {
        return true;
    }

    // "current" is noisy in local dev prompts ("fix current bug"), so pair it
    // with live-fact / external nouns.
    if contains_ascii_word(&lower, "current") {
        const CURRENT_TARGETS: &[&str] = &[
            "price",
            "prices",
            "rate",
            "rates",
            "weather",
            "news",
            "version",
            "ceo",
            "cfo",
            "cto",
            "president",
            "leader",
            "market",
            "stock",
            "gold",
            "oil",
            "brent",
            "exchange",
            "interest",
            "inflation",
            "status",
            "score",
            "population",
        ];
        if CURRENT_TARGETS
            .iter()
            .any(|t| contains_ascii_word(&lower, t))
        {
            return true;
        }
    }

    false
}

/// Compact `ToolSpec` definitions for `research.web`.
pub fn research_tool_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "research__web_search".to_string(),
            description: "Search the web autonomously via configured providers (Ollama/Tavily/Exa/Brave/SearXNG/RSS/Wikipedia/hidden browser) with URL deduplication and compact citation-ready Markdown output.".to_string(),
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
                    },
                    "days": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": 3650,
                        "description": "Optional recency filter in days (e.g., 1 for today, 7 for past week, 30 for past month)"
                    },
                    "topic": {
                        "type": "string",
                        "enum": ["general", "news", "finance"],
                        "description": "Optional search topic focus ('general', 'news', or 'finance')"
                    },
                    "language": {
                        "type": "string",
                        "description": "Optional preferred result language code (e.g., 'vi', 'en')"
                    },
                    "include_domains": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional domain allowlist to restrict results (e.g., ['reuters.com', 'gov.vn'])"
                    },
                    "exclude_domains": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional domain denylist to exclude from results"
                    }
                },
                "required": ["queries"]
            }),
        },
        ToolSpec {
            name: "research__web_read_urls".to_string(),
            description: "Fetch and extract clean Markdown from specific http(s) URLs with SSRF protection (accepts raw or Markdown-wrapped URLs), returning compact citation-ready Markdown and optionally saving into workspace Knowledge Base.".to_string(),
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

/// Validates tool arguments, sanitizes inputs (including Markdown-wrapped URLs),
/// dispatches to `executor`, and formats recognized JSON results into compact,
/// citation-ready Markdown with classified error categories.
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
            let options = parse_web_search_options(args)?;
            let raw = executor
                .web_search_with_options(queries, max_results, options)
                .await
                .map_err(|err| format_research_error(&err))?;
            Ok(format_web_search_output(&raw))
        }
        "web_read_urls" => {
            let raw_urls = parse_string_list_aliases(args, &["urls", "url"])?;
            let urls: Vec<String> = raw_urls
                .into_iter()
                .map(|u| unwrap_url_input(&u))
                .filter(|u| !u.is_empty())
                .collect();
            if urls.is_empty() {
                return Err(format_research_error(
                    "invalid URL: `urls` must contain at least one non-empty URL",
                ));
            }
            let save_to_workspace = args
                .get("save_to_workspace")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let raw = executor
                .web_read_urls(urls, save_to_workspace)
                .await
                .map_err(|err| format_research_error(&err))?;
            Ok(format_web_read_urls_output(&raw))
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
            executor
                .deep_research(topic, depth, export_format)
                .await
                .map_err(|err| format_research_error(&err))
        }
        other => Err(format!("ERROR: unknown research tool `{other}`")),
    }
}

/// Defensively unwraps Markdown-wrapped or punctuation-padded URLs produced by
/// LLMs (e.g., `[https://example.com](https://example.com)`, `[Label](https://...)`,
/// `<https://...>`, `` `https://...` ``, trailing commas/periods/unmatched `)`).
pub fn unwrap_url_input(raw: &str) -> String {
    unwrap_url_input_depth(raw, 0)
}

fn unwrap_url_input_depth(raw: &str, depth: u8) -> String {
    if depth >= 8 {
        return raw.trim().to_string();
    }
    let mut s = raw.trim().to_string();
    if s.is_empty() {
        return s;
    }

    for _ in 0..8 {
        let prev = s.clone();
        s = s.trim().to_string();

        // Strip matching outer bold markers (`**...**`).
        if s.len() > 4 && s.starts_with("**") && s.ends_with("**") {
            s = s[2..s.len() - 2].trim().to_string();
            continue;
        }
        // Strip matching outer quotes or backticks.
        for delim in ['`', '"', '\''] {
            if s.len() >= 2 && s.starts_with(delim) && s.ends_with(delim) {
                s = s[1..s.len() - 1].trim().to_string();
                break;
            }
        }
        if s != prev {
            continue;
        }
        // Angle-bracket autolink: `<https://example.com>`
        if s.starts_with('<') && s.ends_with('>') && s.len() > 2 {
            let inner = s[1..s.len() - 1].trim();
            if looks_like_http_url(inner) {
                s = inner.to_string();
                continue;
            }
        }
        // Markdown link: `[label](https://example.com/path_(1) "title")` (including nested links)
        if let Some(target) = extract_markdown_link_target(&s, depth + 1) {
            s = target;
            continue;
        }
        // Bare bracketed URL: `[https://example.com]`
        if s.starts_with('[') && s.ends_with(']') && s.len() > 2 {
            let inner = s[1..s.len() - 1].trim();
            if looks_like_http_url(inner) {
                s = inner.to_string();
                continue;
            }
        }
        // Outer parens wrapping an entire URL: `(https://example.com)`
        if s.starts_with('(') && s.ends_with(')') && s.len() > 2 {
            let inner = s[1..s.len() - 1].trim();
            if looks_like_http_url(inner) && parens_balanced(inner) {
                s = inner.to_string();
                continue;
            }
        }

        // Trim trailing prose punctuation & unmatched closing delimiters.
        let trimmed = trim_trailing_unmatched_delimiters(&s);
        if trimmed.len() != s.len() {
            s = trimmed.to_string();
        }

        if s == prev {
            break;
        }
    }

    s.trim().to_string()
}

/// Classifies a research error string into an actionable category:
/// `SSRF`, `Invalid URL`, `CAPTCHA/Challenge`, `Proxy`, `TLS`, `Timeout`, `HTTP`, or `Unknown`.
pub fn classify_research_error(raw: &str) -> &'static str {
    let lower = raw.to_ascii_lowercase();

    if contains_any(
        &lower,
        &[
            "ssrf",
            "blocked range",
            "loopback",
            "private ip",
            "disallowed ip",
            "link-local",
            "metadata endpoint",
        ],
    ) {
        return "SSRF";
    }

    if contains_any(
        &lower,
        &[
            "invalid url",
            "relative url without a base",
            "unsupported scheme",
            "missing host",
            "empty url",
            "url parse",
            "malformed url",
        ],
    ) {
        return "Invalid URL";
    }

    if contains_any(
        &lower,
        &[
            "captcha",
            "challenge",
            "turnstile",
            "anomaly-modal",
            "anomaly modal",
            "recaptcha",
            "hcaptcha",
            "cloudflare",
            "/sorry/index",
            "anti-bot",
            "bot check",
            "bot block",
            "enablejs",
            "http 202",
            "status 202",
            "status=202",
        ],
    ) {
        return "CAPTCHA/Challenge";
    }

    if contains_any(&lower, &["proxy", "407", "tunnel error", "proxyconnect"]) {
        return "Proxy";
    }

    if contains_any(
        &lower,
        &[
            "tls",
            "ssl",
            "certificate",
            "x509",
            "handshake",
            "webpki",
            "unknownissuer",
            "invalidcertificate",
            "schannel",
        ],
    ) {
        return "TLS";
    }

    if contains_any(&lower, &["timed out", "timeout", "deadline", "elapsed"]) {
        return "Timeout";
    }

    if contains_any(
        &lower,
        &[
            "http ",
            "http/",
            "status 3",
            "status 4",
            "status 5",
            "connection reset",
            "connection refused",
            "error sending request",
            "error decoding response body",
            "unexpectedeof",
            "unsupported content type",
            "dns",
            "bad gateway",
            "service unavailable",
            "not found",
            "forbidden",
            "unauthorized",
            "too many requests",
            "401",
            "403",
            "404",
            "429",
            "500",
            "502",
            "503",
            "504",
        ],
    ) {
        return "HTTP";
    }

    "Unknown"
}

fn error_category_hint(category: &str) -> &'static str {
    match category {
        "TLS" => "Check OS root certificates, corporate SSL inspection CA, or retry another source.",
        "Proxy" => "Check HTTP(S)_PROXY/NO_PROXY settings and proxy credentials.",
        "CAPTCHA/Challenge" => "Target blocked automated access; try another source or search query.",
        "Timeout" => "Server was slow or stalled; retry once or pick an alternate source.",
        "SSRF" => "URL resolved to a blocked private/loopback address and was refused for safety.",
        "Invalid URL" => "Provide a plain absolute http:// or https:// URL without Markdown wrappers.",
        "HTTP" => "Upstream returned an HTTP/network error; try an alternate URL or query.",
        _ => "Check query or URL and retry.",
    }
}

fn format_research_error(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix("ERROR:")
        .map(str::trim)
        .unwrap_or(trimmed);
    let category = classify_research_error(stripped);
    let concise = truncate_chars(stripped, 400);
    format!(
        "ERROR [{category}]: {concise} — {}",
        error_category_hint(category)
    )
}

fn format_web_search_output(raw: &str) -> String {
    let Ok(value) = serde_json::from_str::<Value>(raw) else {
        return cap_total_chars(raw, MAX_SEARCH_TOTAL_CHARS);
    };
    let Some(obj) = value.as_object() else {
        return cap_total_chars(raw, MAX_SEARCH_TOTAL_CHARS);
    };
    let Some(results) = obj.get("results").and_then(Value::as_array) else {
        return cap_total_chars(raw, MAX_SEARCH_TOTAL_CHARS);
    };

    let shown = results.len().min(MAX_RENDERED_SEARCH_RESULTS);
    let mut out = String::new();
    let mut header = format!("Web search results ({shown}");
    if results.len() > shown {
        header.push_str(&format!(" of {}", results.len()));
    }
    if let Some(provider) = obj
        .get("telemetry")
        .and_then(|t| t.get("provider_id").or_else(|| t.get("provider")))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        header.push_str(&format!(", provider: {provider}"));
    }
    if obj
        .get("telemetry")
        .and_then(|t| t.get("fallback_used"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        header.push_str(", fallback used");
    }
    header.push_str("):\n");
    out.push_str(&header);

    if results.is_empty() {
        out.push_str("No results returned.\n");
    } else {
        for (idx, item) in results.iter().take(shown).enumerate() {
            let title = item
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("Untitled");
            let url = item
                .get("url")
                .or_else(|| item.get("canonical_url"))
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let published = item
                .get("published_at")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let mut entry = format!("[{}] {} — {}", idx + 1, collapse_ws(title), url);
            if let Some(date) = published {
                entry.push_str(&format!(" ({date})"));
            }
            entry.push('\n');

            let snippet_src = item
                .get("snippet")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    item.get("content")
                        .or_else(|| item.get("raw_content"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                });
            if let Some(snippet) = snippet_src {
                let compact = truncate_chars(&collapse_ws(snippet), MAX_SEARCH_SNIPPET_CHARS);
                entry.push_str(&format!("    {compact}\n"));
            }

            if out.chars().count() + entry.chars().count() > MAX_SEARCH_TOTAL_CHARS {
                out.push_str(&format!(
                    "...[truncated remaining {} result(s)]\n",
                    results.len() - idx
                ));
                break;
            }
            out.push_str(&entry);
        }
    }

    if let Some(warnings) = obj.get("warnings").and_then(Value::as_array)
        && !warnings.is_empty()
    {
        out.push_str("\nWarnings:\n");
        for w in warnings.iter().take(6) {
            if let Some(msg) = w.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                let cat = classify_research_error(msg);
                let line = format!("- [{cat}] {}\n", truncate_chars(msg, 240));
                if out.chars().count() + line.chars().count() > MAX_SEARCH_TOTAL_CHARS {
                    break;
                }
                out.push_str(&line);
            }
        }
    }

    out.trim_end().to_string()
}

fn format_web_read_urls_output(raw: &str) -> String {
    let Ok(value) = serde_json::from_str::<Value>(raw) else {
        return cap_total_chars(raw, MAX_READ_TOTAL_CHARS);
    };
    let Some(obj) = value.as_object() else {
        return cap_total_chars(raw, MAX_READ_TOTAL_CHARS);
    };

    let docs = obj
        .get("documents")
        .or_else(|| obj.get("pages"))
        .and_then(Value::as_array);
    let errors = obj.get("errors").and_then(Value::as_array);
    if docs.is_none() && errors.is_none() {
        return cap_total_chars(raw, MAX_READ_TOTAL_CHARS);
    }

    let doc_count = docs.map_or(0, Vec::len);
    let err_count = errors.map_or(0, Vec::len);
    let mut out = format!("Read URLs ({doc_count} ok, {err_count} failed):\n");

    if let Some(items) = docs {
        for (idx, doc) in items.iter().enumerate() {
            let url = doc
                .get("final_url")
                .or_else(|| doc.get("finalUrl"))
                .or_else(|| doc.get("url"))
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let title = doc
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    doc.get("domain")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                })
                .unwrap_or(url);
            let saved = doc
                .get("saved_to_workspace")
                .or_else(|| doc.get("savedToWorkspace"))
                .and_then(Value::as_bool)
                .unwrap_or(false);

            let mut section = if saved {
                format!("\n[{}] {} — {} [saved]\n", idx + 1, collapse_ws(title), url)
            } else {
                format!("\n[{}] {} — {}\n", idx + 1, collapse_ws(title), url)
            };

            let body = doc
                .get("markdown")
                .or_else(|| doc.get("content"))
                .or_else(|| doc.get("text"))
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if !body.is_empty() {
                let remaining = MAX_READ_TOTAL_CHARS
                    .saturating_sub(out.chars().count() + section.chars().count() + 64);
                let budget = MAX_PAGE_MARKDOWN_CHARS.min(remaining);
                if budget == 0 {
                    out.push_str(&format!(
                        "\n...[truncated remaining {} page(s) to fit context budget]\n",
                        items.len() - idx
                    ));
                    break;
                }
                let excerpt = truncate_with_notice(body, budget);
                section.push_str(&excerpt);
                section.push('\n');
            }
            out.push_str(&section);
        }
    }

    if let Some(errs) = errors
        && !errs.is_empty()
    {
        out.push_str("\nErrors:\n");
        for err in errs {
            let url = err
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            let msg = err
                .get("error")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("unknown error");
            let cat = classify_research_error(msg);
            let line = format!(
                "- [{cat}] {url}: {} ({})\n",
                truncate_chars(msg, 280),
                error_category_hint(cat)
            );
            if out.chars().count() + line.chars().count() > MAX_READ_TOTAL_CHARS {
                out.push_str("...[truncated remaining errors]\n");
                break;
            }
            out.push_str(&line);
        }
    }

    out.trim_end().to_string()
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

fn contains_word(haystack: &str, phrase: &str) -> bool {
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(phrase) {
        let abs = start + pos;
        let before_ok = haystack[..abs]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric() && c != '_');
        let after_idx = abs + phrase.len();
        let after_ok = haystack[after_idx..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric() && c != '_');
        if before_ok && after_ok {
            return true;
        }
        start = abs + phrase.len();
    }
    false
}

fn contains_ascii_word(haystack: &str, word: &str) -> bool {
    contains_word(haystack, word)
}

fn looks_like_http_url(s: &str) -> bool {
    let lower = s.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

fn balance_delta(s: &str, open: char, close: char) -> isize {
    let mut depth = 0isize;
    for ch in s.chars() {
        if ch == open {
            depth += 1;
        } else if ch == close {
            depth -= 1;
        }
    }
    depth
}

fn paren_balance(s: &str) -> isize {
    balance_delta(s, '(', ')')
}

fn bracket_balance(s: &str) -> isize {
    balance_delta(s, '[', ']')
}

fn brace_balance(s: &str) -> isize {
    balance_delta(s, '{', '}')
}

fn angle_balance(s: &str) -> isize {
    balance_delta(s, '<', '>')
}

/// Trims trailing prose punctuation and unmatched closing delimiters (`)`, `]`,
/// `}`, `>`, `` ` ``, `"`, `'`). Shared by `unwrap_url_input_depth` and
/// `policy::collect_wrapped_ssrf_candidates` to preserve fail-closed parity.
pub(crate) fn trim_trailing_unmatched_delimiters(s: &str) -> &str {
    let mut trimmed = s;
    while let Some(last) = trimmed.chars().last() {
        let trim_char = match last {
            '.' | ',' | ';' | ':' | '!' | '?' | '…' => true,
            ')' => paren_balance(trimmed) < 0,
            ']' => bracket_balance(trimmed) < 0,
            '}' => brace_balance(trimmed) < 0,
            '>' => angle_balance(trimmed) < 0,
            '`' | '"' | '\'' => trimmed.chars().filter(|&c| c == last).count() % 2 == 1,
            _ => false,
        };
        if trim_char {
            trimmed = &trimmed[..trimmed.len() - last.len_utf8()];
        } else {
            break;
        }
    }
    trimmed
}

fn parens_balanced(s: &str) -> bool {
    let mut depth = 0isize;
    for ch in s.chars() {
        if ch == '(' {
            depth += 1;
        } else if ch == ')' {
            depth -= 1;
            if depth < 0 {
                return false;
            }
        }
    }
    depth == 0
}

/// Splits a Markdown link `[label](target)` with balanced nested brackets/parens
/// and optional trailing prose punctuation, returning `(label, raw_target_inner)`.
pub(crate) fn extract_markdown_link_parts(s: &str) -> Option<(&str, &str)> {
    if !s.starts_with('[') {
        return None;
    }
    let mut bracket_depth = 0usize;
    let mut close_bracket = None;
    for (idx, ch) in s.char_indices() {
        match ch {
            '[' => bracket_depth += 1,
            ']' => {
                bracket_depth -= 1;
                if bracket_depth == 0 {
                    close_bracket = Some(idx);
                    break;
                }
            }
            _ => {}
        }
    }
    let close_bracket = close_bracket?;
    let after_bracket = &s[close_bracket + 1..];
    if !after_bracket.starts_with('(') {
        return None;
    }
    let label = &s[1..close_bracket];
    let rest = &after_bracket[1..];
    // Walk `rest` tracking balanced parentheses to find the matching `)`.
    let mut paren_depth = 1usize;
    let mut close_paren = None;
    for (idx, ch) in rest.char_indices() {
        match ch {
            '(' => paren_depth += 1,
            ')' => {
                paren_depth -= 1;
                if paren_depth == 0 {
                    close_paren = Some(idx);
                    break;
                }
            }
            _ => {}
        }
    }
    let close_paren = close_paren?;
    // Ensure nothing unexpected trails after the closing `)` besides prose punctuation.
    let trailing = rest[close_paren + 1..].trim();
    if !trailing
        .chars()
        .all(|c| matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | '…'))
    {
        return None;
    }
    Some((label, rest[..close_paren].trim()))
}

/// Strips a trailing quoted Markdown link title (e.g., ` "Title"` or ` 'Title'`)
/// at bracket/paren/angle depth 0, while keeping unquoted extra tokens intact so
/// SSRF validation fails closed on injected URLs.
pub(crate) fn strip_markdown_link_title(inner: &str) -> &str {
    let trimmed = inner.trim();
    let mut bracket_depth = 0usize;
    let mut paren_depth = 0usize;
    let mut angle_depth = 0usize;
    for (idx, ch) in trimmed.char_indices() {
        match ch {
            '[' => bracket_depth += 1,
            ']' => bracket_depth = bracket_depth.saturating_sub(1),
            '(' => paren_depth += 1,
            ')' => paren_depth = paren_depth.saturating_sub(1),
            '<' => angle_depth += 1,
            '>' => angle_depth = angle_depth.saturating_sub(1),
            c if c.is_whitespace() && bracket_depth == 0 && paren_depth == 0 && angle_depth == 0 => {
                let tail = trimmed[idx..].trim();
                if (tail.starts_with('"') && tail.ends_with('"') && tail.len() >= 2)
                    || (tail.starts_with('\'') && tail.ends_with('\'') && tail.len() >= 2)
                {
                    return trimmed[..idx].trim();
                }
                return trimmed;
            }
            _ => {}
        }
    }
    trimmed
}

fn extract_markdown_link_target(s: &str, depth: u8) -> Option<String> {
    let (_label, inner) = extract_markdown_link_parts(s)?;
    let candidate = strip_markdown_link_title(inner);
    let target = unwrap_url_input_depth(candidate, depth);
    if looks_like_http_url(&target) {
        Some(target)
    } else {
        None
    }
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut iter = s.chars();
    let collected: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{collected}…")
    } else {
        collected
    }
}

fn truncate_with_notice(s: &str, max_chars: usize) -> String {
    let total = s.chars().count();
    if total <= max_chars {
        return s.to_string();
    }
    let head: String = s.chars().take(max_chars).collect();
    format!("{head}\n...[truncated from {total} chars]")
}

fn cap_total_chars(s: &str, max_chars: usize) -> String {
    truncate_with_notice(s, max_chars)
}

fn parse_web_search_options(args: &Value) -> Result<WebSearchOptions, String> {
    let days = match args.get("days") {
        None | Some(Value::Null) => None,
        Some(v) => {
            let n = v
                .as_u64()
                .filter(|&n| n >= 1)
                .ok_or_else(|| "ERROR: `days` must be a positive integer".to_string())?;
            Some(n.clamp(1, 3650) as u32)
        }
    };
    let topic = args
        .get("topic")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let language = args
        .get("language")
        .and_then(Value::as_str)
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    let include_domains = parse_optional_domain_list(args, "include_domains");
    let exclude_domains = parse_optional_domain_list(args, "exclude_domains");

    Ok(WebSearchOptions {
        days,
        topic,
        language,
        include_domains,
        exclude_domains,
    })
}

fn parse_optional_domain_list(args: &Value, field: &str) -> Vec<String> {
    let Some(val) = args.get(field) else {
        return Vec::new();
    };
    let raw_items: Vec<&str> = if let Some(arr) = val.as_array() {
        arr.iter().filter_map(Value::as_str).collect()
    } else if let Some(single) = val.as_str() {
        single.split(',').collect()
    } else {
        Vec::new()
    };
    let mut out = Vec::new();
    for item in raw_items {
        let unwrapped = unwrap_url_input(item);
        let lower = unwrapped.to_ascii_lowercase();
        let host = lower
            .strip_prefix("https://")
            .or_else(|| lower.strip_prefix("http://"))
            .unwrap_or(&lower)
            .split('/')
            .next()
            .unwrap_or("")
            .trim()
            .trim_end_matches('.');
        if !host.is_empty() && !out.iter().any(|existing: &String| existing == host) {
            out.push(host.to_string());
        }
    }
    out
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

    #[test]
    fn implicit_live_fact_activation_and_local_scope_guards() {
        let empty: Vec<String> = Vec::new();

        // Implicit Vietnamese live-fact / external-synthesis questions
        for q in [
            "Giá vàng SJC hôm nay bao nhiêu?",
            "Tỷ giá USD/VND mới nhất",
            "Lãi suất Fed hiện tại",
            "Giá dầu Brent đang là bao nhiêu?",
            "Thời tiết Hà Nội cuối tuần",
            "Tin tức công nghệ nổi bật",
            "Phiên bản mới của Rust có gì?",
            "Ai là CEO của OpenAI?",
            "So sánh iPhone 16 và Galaxy S25",
            "So sánh lai suat tiet kiem cac ngan hang",
        ] {
            assert!(
                should_activate_research_tools(&empty, &empty, q),
                "expected VN implicit activation for: {q}"
            );
        }

        // Implicit English live-fact / external-synthesis questions
        for q in [
            "What is the latest Rust release?",
            "Current gold price",
            "Current Fed interest rate",
            "Weather in Ho Chi Minh City",
            "Compare Rust vs Go",
            "Who is the CEO of NVIDIA?",
            "Breaking tech news today",
            "Claude vs Gemini benchmarks",
        ] {
            assert!(
                should_activate_research_tools(&empty, &empty, q),
                "expected EN implicit activation for: {q}"
            );
        }

        // Local-scope guards must suppress activation even when live-fact words appear
        for q in [
            "Tóm tắt tin nhắn Zalo hôm nay",
            "Kiểm tra bản vẽ CAD phiên bản mới",
            "So sánh 2 file PDF trong thư mục",
            "So sánh giá vàng trong Excel",
            "Compare v1 vs v2 in this repo",
            "Check current price in the spreadsheet",
            "Check weather data in local file",
            "What is the latest version in Cargo.toml?",
            "So sánh 2 bản vẽ DWG",
            "Tóm tắt nội dung file PDF này",
            "Compare latest changes in my repo",
        ] {
            assert!(
                !should_activate_research_tools(&empty, &empty, q),
                "expected local-scope guard to block: {q}"
            );
        }

        // Non-research / ambiguous substrings should not falsely trigger
        for q in [
            "Fix the current bug in parser",
            "Explain how Rust lifetimes work",
            "Khai là gì trong ngữ cảnh này?",
            "Notes for devs meeting",
        ] {
            assert!(
                !should_activate_research_tools(&empty, &empty, q),
                "expected no activation for: {q}"
            );
        }
    }

    #[tokio::test]
    async fn unwraps_markdown_urls_before_executor_call() {
        use std::sync::Mutex;

        struct CaptureUrlsExec {
            urls: Mutex<Vec<String>>,
        }

        #[async_trait]
        impl ResearchToolExecutor for CaptureUrlsExec {
            async fn web_search(
                &self,
                _queries: Vec<String>,
                _max_results: u8,
            ) -> Result<String, String> {
                Ok("{}".to_string())
            }

            async fn web_read_urls(
                &self,
                urls: Vec<String>,
                _save_to_workspace: bool,
            ) -> Result<String, String> {
                *self.urls.lock().unwrap() = urls;
                Ok(json!({ "documents": [], "errors": [] }).to_string())
            }

            async fn deep_research(
                &self,
                _topic: String,
                _depth: String,
                _export_format: Option<String>,
            ) -> Result<String, String> {
                Ok("{}".to_string())
            }
        }

        assert_eq!(
            unwrap_url_input("[https://www.federalreserve.gov/monetarypolicy/openmarket.htm](https://www.federalreserve.gov/monetarypolicy/openmarket.htm)"),
            "https://www.federalreserve.gov/monetarypolicy/openmarket.htm"
        );
        assert_eq!(
            unwrap_url_input("[Brent Oil](https://tradingeconomics.com/commodity/brent-crude-oil \"Title\")."),
            "https://tradingeconomics.com/commodity/brent-crude-oil"
        );
        assert_eq!(
            unwrap_url_input("[Wiki](https://en.wikipedia.org/wiki/Rust_(programming_language))"),
            "https://en.wikipedia.org/wiki/Rust_(programming_language)"
        );
        assert_eq!(
            unwrap_url_input("<https://example.com/feed.xml>, "),
            "https://example.com/feed.xml"
        );
        assert_eq!(
            unwrap_url_input("**[Docs](https://example.com/docs)**"),
            "https://example.com/docs"
        );
        assert_eq!(
            unwrap_url_input("https://en.wikipedia.org/wiki/Rust_(programming_language)."),
            "https://en.wikipedia.org/wiki/Rust_(programming_language)"
        );
        assert_eq!(
            unwrap_url_input("`https://example.com/a`)."),
            "https://example.com/a"
        );
        assert_eq!(
            unwrap_url_input("\"https://example.com/quoted\","),
            "https://example.com/quoted"
        );
        assert_eq!(
            unwrap_url_input("`https://example.com/bt`."),
            "https://example.com/bt"
        );

        let exec = CaptureUrlsExec {
            urls: Mutex::new(Vec::new()),
        };
        execute_research_tool(
            &exec,
            "research__web_read_urls",
            &json!({
                "urls": [
                    "[https://www.federalreserve.gov/monetarypolicy/openmarket.htm](https://www.federalreserve.gov/monetarypolicy/openmarket.htm)",
                    "[Brent](https://tradingeconomics.com/commodity/brent-crude-oil)",
                    "<https://example.com/news>;"
                ]
            }),
        )
        .await
        .expect("unwrapped urls ok");

        let captured = exec.urls.lock().unwrap().clone();
        assert_eq!(
            captured,
            vec![
                "https://www.federalreserve.gov/monetarypolicy/openmarket.htm",
                "https://tradingeconomics.com/commodity/brent-crude-oil",
                "https://example.com/news",
            ]
        );
    }

    #[tokio::test]
    async fn search_schema_exposes_and_forwards_filter_options() {
        use std::sync::Mutex;

        let specs = research_tool_specs();
        let search_spec = specs
            .iter()
            .find(|s| s.name == "research__web_search")
            .expect("web_search spec present");
        let props = search_spec
            .input_schema
            .get("properties")
            .and_then(Value::as_object)
            .expect("properties object");
        for field in [
            "days",
            "topic",
            "language",
            "include_domains",
            "exclude_domains",
        ] {
            assert!(
                props.contains_key(field),
                "missing schema property `{field}` on research__web_search"
            );
        }

        struct CaptureOptionsExec {
            captured: Mutex<Option<(Vec<String>, u8, WebSearchOptions)>>,
        }

        #[async_trait]
        impl ResearchToolExecutor for CaptureOptionsExec {
            async fn web_search(
                &self,
                _queries: Vec<String>,
                _max_results: u8,
            ) -> Result<String, String> {
                Err("should invoke web_search_with_options".to_string())
            }

            async fn web_search_with_options(
                &self,
                queries: Vec<String>,
                max_results: u8,
                options: WebSearchOptions,
            ) -> Result<String, String> {
                *self.captured.lock().unwrap() = Some((queries, max_results, options));
                Ok(json!({ "results": [] }).to_string())
            }

            async fn web_read_urls(
                &self,
                _urls: Vec<String>,
                _save_to_workspace: bool,
            ) -> Result<String, String> {
                Ok("{}".to_string())
            }

            async fn deep_research(
                &self,
                _topic: String,
                _depth: String,
                _export_format: Option<String>,
            ) -> Result<String, String> {
                Ok("{}".to_string())
            }
        }

        let exec = CaptureOptionsExec {
            captured: Mutex::new(None),
        };
        execute_research_tool(
            &exec,
            "research__web_search",
            &json!({
                "queries": ["giá vàng SJC"],
                "max_results": 7,
                "days": 3,
                "topic": "News",
                "language": "VI",
                "include_domains": ["https://vnexpress.net/kinh-doanh", "tuoitre.vn", "vnexpress.net"],
                "exclude_domains": "spam.example, https://ads.example/"
            }),
        )
        .await
        .expect("filtered search ok");

        let (queries, max_results, opts) = exec.captured.lock().unwrap().clone().expect("captured");
        assert_eq!(queries, vec!["giá vàng SJC"]);
        assert_eq!(max_results, 7);
        assert_eq!(opts.days, Some(3));
        assert_eq!(opts.topic.as_deref(), Some("news"));
        assert_eq!(opts.language.as_deref(), Some("vi"));
        assert_eq!(opts.include_domains, vec!["vnexpress.net", "tuoitre.vn"]);
        assert_eq!(opts.exclude_domains, vec!["spam.example", "ads.example"]);

        let bad_days = execute_research_tool(
            &exec,
            "research__web_search",
            &json!({ "queries": ["test"], "days": 0 }),
        )
        .await;
        assert!(bad_days.is_err());
    }

    #[tokio::test]
    async fn formats_compact_markdown_truncates_and_classifies_errors() {
        assert_eq!(
            classify_research_error("TLS handshake failed: UnknownIssuer certificate"),
            "TLS"
        );
        assert_eq!(
            classify_research_error("HTTP 407 Proxy Authentication Required"),
            "Proxy"
        );
        assert_eq!(
            classify_research_error("Bing returned an anti-bot challenge (cf-turnstile)"),
            "CAPTCHA/Challenge"
        );
        assert_eq!(
            classify_research_error("DuckDuckGo failed: HTTP 202 anomaly-modal"),
            "CAPTCHA/Challenge"
        );
        assert_eq!(
            classify_research_error("Request timed out after 10s"),
            "Timeout"
        );
        assert_eq!(
            classify_research_error("SSRF blocked: IP ::1 falls within blocked range (loopback)"),
            "SSRF"
        );
        assert_eq!(
            classify_research_error("invalid URL: [x](x): relative URL without a base"),
            "Invalid URL"
        );
        assert_eq!(
            classify_research_error("HTTP transport error: connection reset by peer"),
            "HTTP"
        );

        let long_vn_snippet = "Giá vàng hôm nay tăng mạnh. ".repeat(60);
        let search_json = json!({
            "results": [
                {
                    "title": "Báo Mới",
                    "url": "https://example.vn/gia-vang",
                    "snippet": long_vn_snippet,
                    "published_at": "2026-12-28"
                },
                {
                    "title": "Fallback Content",
                    "url": "https://example.org/oil",
                    "snippet": "",
                    "content": "Brent crude trades near $74 per barrel."
                }
            ],
            "telemetry": {
                "provider_id": "ollama_web_search",
                "fallback_used": true
            },
            "warnings": [
                "DuckDuckGo returned an anti-bot challenge (anomaly-modal)"
            ]
        })
        .to_string();

        let search_md = format_web_search_output(&search_json);
        assert!(search_md.contains("[1] Báo Mới — https://example.vn/gia-vang (2026-12-28)"));
        assert!(search_md.contains("[2] Fallback Content — https://example.org/oil"));
        assert!(search_md.contains("Brent crude trades near $74 per barrel."));
        assert!(search_md.contains("[CAPTCHA/Challenge]"));
        assert!(search_md.contains("…"));
        assert!(search_md.chars().count() < 1500);

        let huge_page = "Nội dung báo cáo dài tiếng Việt. ".repeat(400);
        let read_json = json!({
            "documents": [
                {
                    "title": "Fed Policy",
                    "final_url": "https://www.federalreserve.gov/monetarypolicy/openmarket.htm",
                    "markdown": huge_page,
                    "saved_to_workspace": true
                }
            ],
            "errors": [
                {
                    "url": "https://fred.stlouisfed.org/series/DGS10",
                    "error": "request timed out after 10s"
                }
            ]
        })
        .to_string();

        let read_md = format_web_read_urls_output(&read_json);
        assert!(read_md.contains(
            "[1] Fed Policy — https://www.federalreserve.gov/monetarypolicy/openmarket.htm [saved]"
        ));
        assert!(read_md.contains("...[truncated from "));
        assert!(read_md.contains("- [Timeout] https://fred.stlouisfed.org/series/DGS10"));
        assert!(read_md.chars().count() < MAX_PAGE_MARKDOWN_CHARS + 600);

        struct FailingExec;

        #[async_trait]
        impl ResearchToolExecutor for FailingExec {
            async fn web_search(
                &self,
                _queries: Vec<String>,
                _max_results: u8,
            ) -> Result<String, String> {
                Err("TLS certificate verify failed: UnknownIssuer".to_string())
            }

            async fn web_read_urls(
                &self,
                _urls: Vec<String>,
                _save_to_workspace: bool,
            ) -> Result<String, String> {
                Err("SSRF blocked: loopback ::1".to_string())
            }

            async fn deep_research(
                &self,
                _topic: String,
                _depth: String,
                _export_format: Option<String>,
            ) -> Result<String, String> {
                Err("deadline elapsed".to_string())
            }
        }

        let err_search = execute_research_tool(
            &FailingExec,
            "research__web_search",
            &json!({ "queries": ["test"] }),
        )
        .await
        .unwrap_err();
        assert!(err_search.starts_with("ERROR [TLS]:"));

        let err_read = execute_research_tool(
            &FailingExec,
            "research__web_read_urls",
            &json!({ "urls": ["https://127.0.0.1/secret"] }),
        )
        .await
        .unwrap_err();
        assert!(err_read.starts_with("ERROR [SSRF]:"));

        let err_deep = execute_research_tool(
            &FailingExec,
            "research__deep_research",
            &json!({ "topic": "test" }),
        )
        .await
        .unwrap_err();
        assert!(err_deep.starts_with("ERROR [Timeout]:"));
    }
}
