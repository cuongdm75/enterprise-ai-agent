# Enterprise AI Agent (Milestone 2 — Desktop App, Control Board & Mail Triage)

Một bộ phần mềm điều phối AI đa nền tảng viết bằng Rust + Tauri v2, kết nối qua chuẩn MCP với hệ sinh thái ứng dụng văn phòng & kỹ thuật **Craft Apps** (hiện giả lập qua sidecar `mock-craft-mcp`), tích hợp sẵn bộ **Agent Harness** đầy đủ (durable SQLite state, snapshot rollback, policy 3 cấp, sandbox workspace, knowledge FTS5, loop detector, structural verifier và Prompt Injection Guard).

## Cấu trúc Cargo Workspace

- `crates/agent-types`: Định nghĩa dữ liệu dùng chung (`Job`, `JobStatus`, `Step`, `PermissionTier`, `Approval`, `FlowDefinition`, `AppConfig`).
- `crates/agent-llm`: Trait `LlmProvider`, `OllamaProvider` (hỗ trợ **Ollama Cloud** và Ollama local), và `ScriptedProvider` phục vụ test offline.
- `crates/agent-mcp`: `McpTransport` trait, `StdioMcpClient` (JSON-RPC 2.0 newline-delimited qua stdio) và `McpSupervisor` (lazy spawn, timeout, auto-restart khi crash, idle shutdown, giới hạn `MAX_ACTIVE_TOOLS = 40`).
  - *Ghi chú thiết kế:* M1 tự viết client stdio gọn nhẹ sau trait `McpTransport` để tránh biến động API của `rmcp`; sẽ nâng cấp lên `rmcp` ở M3 khi hỗ trợ Streamable HTTP/SSE và OAuth.
- `crates/agent-storage`: SQLite WAL (`jobs`, `job_steps`, `approvals`, `snapshots`, `tasks`) và `BLAKE3` + `zstd` SnapshotStore để rollback nguyên trạng từng byte.
- `crates/agent-knowledge`: Lập chỉ mục thư mục `.md`/`.txt` vào SQLite FTS5 theo heading và truy vấn kèm citation (M3 sẽ bổ sung `sqlite-vec`).
- `crates/agent-harness`: Vòng chạy bền bỉ `Harness::run_job`, `PolicyEngine` 3 cấp (tự động chuẩn hóa mọi đường dẫn tương đối vào trong workspace trước khi snapshot và gọi MCP), `LoopDetector`, `StructuralVerifier` và ghi trace JSONL.
- `crates/craft-installer`: Tải và kiểm chứng SHA-256 cho Craft Apps hoàn toàn trong user-space (không cần quyền Admin/Root).
- `crates/agent-runtime`: Tầng dịch vụ dùng chung giữa CLI và Desktop App (quản lý config, Role Packs, built-in flows, Keychain API key, MailCraft polling, lifecycle job).
- `crates/mock-craft-mcp`: Binary giả lập MCP server cho `pdf`, `grid`, `word`, `mail`.
- `crates/agent-cli`: Binary CLI `eaa`.
- `apps/enterprise-desktop`: Ứng dụng Desktop **Tauri v2 + React + TypeScript** (Setup Wizard, Control Board, Copilot Chat, Source of Knowledge, Craft App Manager, Settings).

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

## Milestone 2 — Desktop App, Setup Wizard, Control Board & Luồng 2

### Chạy & đóng gói Desktop App (`apps/enterprise-desktop`)

1. Cài đặt frontend dependencies (chỉ cần khi dev/build từ source):
   ```powershell
   cd apps/enterprise-desktop
   npm install
   ```
2. Chạy chế độ phát triển (tự build sidecar `mock-craft-mcp` và mở cửa sổ Tauri):
   ```powershell
   npm run tauri dev
   ```
3. Đóng gói bộ cài Windows user-space (NSIS per-user, không cần quyền Admin):
   ```powershell
   npx tauri build --bundles nsis
   ```
   File cài đặt xuất ra tại `target/release/bundle/nsis/Enterprise AI Agent_0.2.0_x64-setup.exe`.

### Các tính năng chính trong Milestone 2

- **Role-based Setup Wizard (4 bước):** Chọn vai trò (`Office`, `Engineer`, `Designer`, `Manager`), kích hoạt Craft Apps tương ứng, cấu hình **Ollama Cloud** / Local Ollama / Offline Scripted (API key lưu trong **OS Keychain** qua `keyring`, không ghi plain-text vào `config.toml`), và gắn thư mục *Source of Knowledge*.
- **Control Board 5 cột:** `Đang chờ` | `AI đang chạy` | `Chờ duyệt` | `Đã giao việc` | `Hoàn thành / Lỗi`; xem trích dẫn SOP, sửa người phụ trách thẻ giao việc, mở file kết quả, **Approve**, **Yêu cầu sửa lại (Reject & Rollback)**, hoặc **Rollback 1 chạm**.
- **Luồng 2 (`MailCraft -> Giao việc`, `flows/mail-triage.toml`):** Đọc hộp thư `MailCraft`, đối chiếu `samples/kb/ma_tran_phan_cong.md`, tạo thẻ giao việc (`board__create_task`, trạng thái `proposed` → `assigned`/`rejected`), soạn bản nháp `reply_draft.md`, và dừng ở Human Gate trước `mail__send`.
  - Thử nhanh qua CLI:
    ```powershell
    .\target\debug\eaa.exe knowledge index samples/kb
    .\target\debug\eaa.exe mail check --llm scripted
    .\target\debug\eaa.exe tasks
    .\target\debug\eaa.exe approve <job_id> --llm scripted
    ```
- **Prompt Injection Guard:** Dữ liệu từ `mail__read_inbox` / `mail__get_message` tự động đánh dấu `tainted = true` và bọc `<untrusted_data>`; khi tới Human Gate Tier 3, hệ thống quét các mẫu injection tiếng Việt & tiếng Anh (`detect_injection`) và hiển thị cảnh báo đỏ trên Control Board.
- **Copilot Chat & Command Palette (`Ctrl+Space`):** Hội thoại trực tiếp và phím tắt mở nhanh từ mọi màn hình.
- **Đóng gói đa nền tảng CI:** Cấu hình tại `.github/workflows/desktop-release.yml` cho Windows (`.exe` NSIS), macOS (`.dmg`), và Linux (`.AppImage`).

## Giới hạn của Milestone 2

- Sử dụng sidecar `mock-craft-mcp` để giả lập 4 app văn phòng (`PdfCraft`, `GridCraft`, `WordCraft`, `MailCraft`); các app mở rộng (`CADCraft`, `SolidCraft`, `PhotoCraft`, `VectorCraft`, `FilmCraft`, `DeckCraft`, `NoteCraft`) hiển thị *Sắp hỗ trợ* (thuộc M4).
- Nút `Pause/Resume` job đang chạy, Visual Flow Designer kéo-thả (`agent-flows`), External Business MCP và `sqlite-vec` thuộc phạm vi Milestone 3.
