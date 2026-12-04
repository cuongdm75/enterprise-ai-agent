# Enterprise AI Agent (Milestone 3 — Visual Flow Designer, Business MCPs & Visual Verifier)

Một bộ phần mềm điều phối AI đa nền tảng viết bằng Rust + Tauri v2, kết nối qua chuẩn MCP với hệ sinh thái ứng dụng văn phòng & kỹ thuật **Craft Apps** (hiện giả lập qua sidecar `mock-craft-mcp`) lẫn các **External Business MCPs** (Jira/ERP/CRM qua Streamable HTTP, SSE và stdio), tích hợp sẵn bộ **Agent Harness** đầy đủ (durable SQLite state, snapshot rollback, policy 3 cấp + Disabled, sandbox workspace, Hybrid RAG, loop detector, Structural + Visual PNG Verifier, và Prompt Injection Guard).

## Cấu trúc Cargo Workspace

- `crates/agent-types`: Định nghĩa dữ liệu dùng chung (`Job`, `JobStatus` gồm `Paused`/`Cancelled`, `PermissionTier` gồm `Disabled`, `FlowGraph`, `McpServerConfig` hỗ trợ HTTP/SSE/OAuth PKCE, `AppConfig`).
- `crates/agent-llm`: Trait `LlmProvider`, `OllamaProvider` (hỗ trợ **Ollama Cloud**, Ollama local và Vision `images`), và `ScriptedProvider` phục vụ test offline.
- `crates/agent-mcp`: `McpTransport` trait, `StdioMcpClient` (JSON-RPC 2.0 qua stdio), `HttpMcpClient` (Streamable HTTP & SSE + Bearer / API Key / OAuth 2.0 PKCE) và `McpSupervisor` (lazy spawn, timeout, auto-restart khi crash, idle shutdown, giới hạn `MAX_ACTIVE_TOOLS = 40`).
- `crates/agent-storage`: SQLite WAL (`jobs`, `job_steps`, `approvals`, `snapshots`, `tasks`, `mail_seen`), `BLAKE3` + `zstd` SnapshotStore, và lưu trữ secret an toàn trong OS Keychain (`keyring`).
- `crates/agent-knowledge`: Hybrid RAG kết hợp SQLite FTS5 BM25 + 256-dim vector embedding (`knowledge_embeddings`) với Reciprocal Rank Fusion (RRF), hỗ trợ nhãn phân loại (`SOP`, `Policy`, `Template`, `Pricing`, `Technical Standard`) và trích dẫn citation.
- `crates/agent-flows`: Trình biên dịch DAG (`validate_graph` kiểm tra chu trình bằng Kahn topological sort, `compile_graph`, `extract_triggers` cho Manual / File Watcher / Mail / Cron), `FlowStore` lưu override cục bộ và Export/Import JSON & YAML, cùng `flow_graph_from_job`.
- `crates/agent-harness`: Vòng chạy bền bỉ `Harness::run_job`, `PolicyEngine` (tự động chặn Tier 3 cho Business MCP write tools và lọc tool `Disabled`), `LoopDetector`, `StructuralVerifier`, `VisualVerifier` (render PNG 800x600 vào `.previews/` + kiểm tra layout bảng Markdown + tùy chọn Vision LLM), `pause_job`/`resume_job`/`cancel_job`/`retry_job`, và ghi trace JSONL.
- `crates/craft-installer`: Tải và kiểm chứng SHA-256 cho Craft Apps hoàn toàn trong user-space (không cần quyền Admin/Root).
- `crates/agent-runtime`: Tầng dịch vụ dùng chung giữa CLI và Desktop App (quản lý config, Role Packs, FlowStore, KeychainSecretResolver, Business MCP discovery/demo, MailCraft polling, trigger scheduler, lifecycle job).
- `crates/mock-craft-mcp`: Binary giả lập MCP server cho `pdf`, `grid`, `word`, `mail` (stdio) và `jira`/`erp` (hỗ trợ `--http-bind`, `--api-key`, `--sse`).
- `crates/agent-cli`: Binary CLI `eaa`.
- `apps/enterprise-desktop`: Ứng dụng Desktop **Tauri v2 + React + TypeScript** v0.3.0 (Setup Wizard, Control Board kèm Pause/Resume/Cancel/Retry & xem Preview PNG, **Visual Flow Designer** kéo-thả DAG, Copilot Chat kèm "Lưu thành Flow mẫu", Source of Knowledge Hybrid RAG, **External Business MCPs**, Craft App Manager, Settings).

## Cấu hình & Thư mục Dữ liệu User-Space

- Thư mục dữ liệu mặc định (user-space, không cần quyền Admin/Root):
  - Windows: `%LOCALAPPDATA%\EnterpriseAIAgent\data`
  - macOS: `~/Library/Application Support/EnterpriseAIAgent`
  - Linux: `~/.local/share/enterpriseaiagent`
- Model mặc định trên **Ollama Cloud** (`https://ollama.com/api/chat`): **`gpt-oss:120b`** (dự phòng nhanh: **`deepseek-v4.1-flash`**).

## Chạy thử & Kiểm chứng

### 1. Chạy toàn bộ test và Eval CLI
```powershell
cargo test --workspace
cargo build --workspace
.\target\debug\eaa.exe eval evals/ --llm scripted
```

### 2. Lệnh CLI mới trong Milestone 3
```powershell
.\target\debug\eaa.exe flows list
.\target\debug\eaa.exe flows run business-jira-triage --prompt "Tạo ticket kiểm tra hệ thống" --llm scripted
.\target\debug\eaa.exe mcp list
.\target\debug\eaa.exe mcp test jira
.\target\debug\eaa.exe pause <job_id>
.\target\debug\eaa.exe resume <job_id>
.\target\debug\eaa.exe cancel <job_id>
```

### 3. Chạy & đóng gói Desktop App (`apps/enterprise-desktop`)
```powershell
cd apps/enterprise-desktop
npm install
npm run build
npm run tauri dev
```
Đóng gói bộ cài Windows user-space (NSIS per-user, không cần quyền Admin):
```powershell
npx tauri build --bundles nsis
```

## Tính năng nổi bật Milestone 3

- **Visual Flow Designer kéo-thả (`FlowDesigner.tsx` + `agent-flows`):** Kéo-thả 6 nhóm node (`Trigger`, `Knowledge`, `Craft Action`, `Business MCP`, `Logic & AI`, `Human Gate`), nối dây có hướng (chặn chu trình DAG), chỉnh sửa trực tiếp Luồng 1 (`pdf-grid-word`) và Luồng 2 (`mail-triage`) không cần viết code, Export/Import JSON & YAML, và chuyển phiên Copilot Chat thành Flow mẫu chỉ bằng 1 bấm nút.
- **External Business MCPs (`BusinessMcps.tsx` + `agent-mcp`):** Kết nối hệ thống nghiệp vụ qua Streamable HTTP, SSE hoặc stdio với Bearer Token / API Key / OAuth 2.0 PKCE lưu trong OS Keychain; quét tool tự động, gạt quyền từng tool (`ReadOnly` | `Duyệt Tier 3` | `Tắt`), và nút khởi chạy **Mock Jira MCP (Demo)** 1 chạm.
- **Visual Verifier (`visual_verifier.rs`):** Tự động render preview PNG vào `<workspace>/.previews/` để kiểm tra tràn dòng/vỡ bảng (kèm tùy chọn Vision model) và hiển thị gallery xem preview trực tiếp trên Control Board.
- **Hybrid RAG (`agent-knowledge`):** Kết hợp SQLite FTS5 BM25 + 256-dim vector embedding (RRF) và lọc theo nhãn (`SOP`, `Policy`, `Template`, `Pricing`, `Technical Standard`).
- **Live Job Controls:** Nút `Pause`, `Resume`, `Cancel`, `Retry` trực tiếp trên Control Board và CLI.

## Tính năng nổi bật Milestone 4 (Role Packs mở rộng: CAD & Media)

- **Role Packs đầy đủ 12 Craft Apps (`roles.rs` + `mock-craft-mcp`):**
  - **Kỹ sư thiết kế (`engineer`):** `CADCraft` (12 tools), `SolidCraft` (8 tools), `PdfCraft`, `GridCraft`, `MailCraft`. Flow mẫu `cad-qto` (*Kiểm tra bản vẽ -> Bóc tách khối lượng*).
  - **Designer / Media / Marketing (`designer`):** `PhotoCraft` (12 tools), `VectorCraft` (8 tools), `FigCraft` (6 tools), `FilmCraft` (8 tools), `DeckCraft` (4 tools), `MailCraft`. Flow mẫu `media-brief-review` (*Nhận brief -> Xử lý tài nguyên -> Trình duyệt*).
  - Toàn bộ nhóm app nặng (`cad`, `solid`, `photo`, `vector`, `fig`, `film`) được cấu hình timeout mặc định `120s` theo từng server (`call_timeout_secs`).
- **Knowledge Templates theo vai trò (`role_templates.rs`):** Tự động nạp các bộ quy chuẩn tiếng Việt (`tieu_chuan_ban_ve.md`, `don_gia_vat_tu.md`, `quy_trinh_kiem_tra_ban_ve.md`, `brand_guideline.md`, `quy_trinh_duyet_thiet_ke.md`, `quy_chuan_phu_de_video.md`) khi hoàn tất Setup Wizard hoặc lưu vai trò trong Settings.
- **Domain Verifiers (`domain_verifier.rs`):** Kiểm chứng 0-token tự động cho `.svg` (thẻ root, `viewBox`, text rỗng, phát hiện tràn khung theo hệ số `0.6`), `.srt` (thứ tự cue, timecode, chống chồng lấn, giới hạn `<= 42` ký tự/dòng), `.csv` dự toán (`item,qty,price,total` & `GRAND_TOTAL`) và `.csv` BOM (`part,material,qty,mass_kg`).
- **Lazy Toolset (`toolset.rs`):** Lọc bỏ tool `Disabled` trước khi cắt ngưỡng `<= 40` tools/turn, luôn giữ slot cho `board__create_task`, ưu tiên các tool khai báo trong `flow.tool_tiers` và ghi log event `toolset_loaded` vào trace.
- **Intent Router (`intent.rs`):** Tự động chọn tập MCP servers phù hợp theo từ khóa trong Copilot Chat (rút gọn số lượng tool thay vì nạp tràn tất cả app).
- **Lệnh CLI mới trong Milestone 4:**
```powershell
.\target\debug\eaa.exe apps install-role engineer designer
.\target\debug\eaa.exe flows run cad-qto --input samples/cad/nha_xuong_A.dwg.txt --llm scripted
.\target\debug\eaa.exe eval evals/ --llm scripted
```
