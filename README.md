# Enterprise AI Agent (Milestone 1 — Headless Core)

Một bộ phần mềm điều phối AI đa nền tảng viết bằng Rust, kết nối qua chuẩn MCP với hệ sinh thái ứng dụng văn phòng & kỹ thuật **Craft Apps** (ở M1 dùng bộ giả lập `mock-craft-mcp`), tích hợp sẵn bộ **Agent Harness** đầy đủ (durable SQLite state, snapshot rollback, policy 3 cấp, sandbox workspace, knowledge FTS5, loop detector và structural verifier).

## Cấu trúc Cargo Workspace

- `crates/agent-types`: Định nghĩa dữ liệu dùng chung (`Job`, `JobStatus`, `Step`, `PermissionTier`, `Approval`, `FlowDefinition`, `AppConfig`).
- `crates/agent-llm`: Trait `LlmProvider`, `OllamaProvider` (hỗ trợ **Ollama Cloud** và Ollama local), và `ScriptedProvider` phục vụ test offline.
- `crates/agent-mcp`: `McpTransport` trait, `StdioMcpClient` (JSON-RPC 2.0 newline-delimited qua stdio) và `McpSupervisor` (lazy spawn, timeout, auto-restart khi crash, idle shutdown, giới hạn `MAX_ACTIVE_TOOLS = 40`).
  - *Ghi chú thiết kế:* M1 tự viết client stdio gọn nhẹ sau trait `McpTransport` để tránh biến động API của `rmcp`; sẽ nâng cấp lên `rmcp` ở M3 khi hỗ trợ Streamable HTTP/SSE và OAuth.
- `crates/agent-storage`: SQLite WAL (`jobs`, `job_steps`, `approvals`, `snapshots`, `tasks`) và `BLAKE3` + `zstd` SnapshotStore để rollback nguyên trạng từng byte.
- `crates/agent-knowledge`: Lập chỉ mục thư mục `.md`/`.txt` vào SQLite FTS5 theo heading và truy vấn kèm citation (M3 sẽ bổ sung `sqlite-vec`).
- `crates/agent-harness`: Vòng chạy bền bỉ `Harness::run_job`, `PolicyEngine` 3 cấp (tự động chuẩn hóa mọi đường dẫn tương đối vào trong workspace trước khi snapshot và gọi MCP), `LoopDetector`, `StructuralVerifier` và ghi trace JSONL.
- `crates/craft-installer`: Tải và kiểm chứng SHA-256 cho Craft Apps hoàn toàn trong user-space (không cần quyền Admin/Root).
- `crates/mock-craft-mcp`: Binary giả lập MCP server cho `pdf`, `grid`, `word`, `mail`.
- `crates/agent-cli`: Binary CLI `eaa`.

## Cấu hình & Thư mục Dữ liệu User-Space

- Thư mục dữ liệu mặc định (user-space, không cần quyền Admin/Root):
  - Windows: `%LOCALAPPDATA%\EnterpriseAIAgent\data`
  - macOS: `~/Library/Application Support/EnterpriseAIAgent`
  - Linux: `~/.local/share/enterpriseaiagent`
- Model mặc định trên **Ollama Cloud** (`https://ollama.com/api/chat`): **`gpt-oss:120b`** (dự phòng nhanh: **`deepseek-v4.1-flash`**).
- Mọi tham số đường dẫn tương đối do LLM trả về (`path`, `output`, `file`, `table_path`) đều được `PolicyEngine` kiểm tra sandbox và chuẩn hóa về đường dẫn tuyệt đối bên trong `--workspace` trước khi thực thi.

## Chạy thử với Ollama Cloud

1. Thiết lập biến môi trường `OLLAMA_API_KEY`:
   - PowerShell (User env):
     ```powershell
     [Environment]::SetEnvironmentVariable('OLLAMA_API_KEY', 'your_ollama_cloud_api_key', 'User')
     $env:OLLAMA_API_KEY = [Environment]::GetEnvironmentVariable('OLLAMA_API_KEY', 'User')
     ```
   - bash/zsh:
     ```bash
     export OLLAMA_API_KEY="your_ollama_cloud_api_key"
     ```
2. Khởi tạo thư mục dữ liệu user-space và kiểm tra kết nối:
   ```powershell
   cargo run -p agent-cli -- init
   cargo run -p agent-cli -- llm ping
   ```
3. Nạp tri thức mẫu và chạy Luồng 1 (`PDF -> Grid -> Word`):
   - Với **Ollama Cloud**:
     ```powershell
     cargo run -p agent-cli -- knowledge index samples/kb
     cargo run -p agent-cli -- run --flow flows/pdf-grid-word.toml --input samples/quote.pdf.txt --workspace .\demo-ws --llm ollama
     ```
   - Với **ScriptedProvider** (offline, không cần API key):
     ```powershell
     cargo build --workspace
     .\target\debug\eaa.exe run --flow flows/pdf-grid-word.toml --input samples/quote.pdf.txt --workspace .\demo-ws --llm scripted
     ```

## Chạy Eval với Ollama

- Chạy offline (`scripted`, mặc định):
  ```powershell
  .\target\debug\eaa.exe eval evals/
  ```
- Chạy đánh giá với LLM thật trên **Ollama Cloud**:
  ```powershell
  .\target\debug\eaa.exe eval evals/ --llm ollama
  ```

## Giới hạn của Milestone 1

- Sử dụng `mock-craft-mcp` để giả lập các app `PdfCraft`, `GridCraft`, `WordCraft`, `MailCraft`.
- Chưa có giao diện Desktop Tauri v2, Control Board và Visual Flow Designer (thuộc M2–M3).
- `agent-knowledge` mới hỗ trợ FTS5 (BM25), chưa có vector embedding (`sqlite-vec` ở M3).
