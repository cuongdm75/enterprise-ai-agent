# Hướng dẫn Sử dụng Toàn diện — Enterprise AI Agent (EAA Desktop v0.4.0)

**Enterprise AI Agent (EAA)** phiên bản **`0.4.0`** (`apps/enterprise-desktop` + `crates/*`) là nền tảng điều phối AI doanh nghiệp đa nền tảng (Windows, macOS, Linux) được xây dựng trên **Rust + Tauri v2 + React (TypeScript)**.

EAA hoạt động hoàn toàn trong **user-space** (không yêu cầu quyền Administrator/Root), cho phép bạn kết nối linh hoạt giữa **Tài khoản Web miễn phí phí API ($0)** (ChatGPT, Claude, Gemini qua WebView cô lập), **API Key đám mây** (Ollama Cloud, OpenAI, Anthropic, Gemini) và **Mô hình Cục bộ** (Ollama Local / Local Bridge), đồng thời điều phối các ứng dụng **Craft Apps**, **Business MCPs**, **Skills**, **Visual Flows**, **Knowledge Base (Dual-DB Hybrid RAG)** và cơ chế an toàn **HITL / Snapshot Rollback / Checkpoint Resume**.

---

## Mục lục

1. [Cài đặt cho Người dùng cuối & Thư mục User-Space](#1-cài-đặt-cho-người-dùng-cuối--thư-mục-user-space)
   - [1.1. Tải và cài đặt gói phát hành sẵn](#11-tải-và-cài-đặt-gói-phát-hành-sẵn)
   - [1.2. Tự biên dịch từ mã nguồn (Tùy chọn)](#12-tự-biên-dịch-từ-mã-nguồn-tùy-chọn)
   - [1.3. Cấu trúc thư mục dữ liệu User-Space](#13-cấu-trúc-thư-mục-dữ-liệu-user-space)
   - [1.4. Thiết lập lần đầu với Setup Wizard 4 bước](#14-thiết-lập-lần-đầu-với-setup-wizard-4-bước)
2. [Giao diện chính & Cài đặt Hệ thống Toàn diện (`SettingsHub`)](#2-giao-diện-chính--cài-đặt-hệ-thống-toàn-diện-settingshub)
   - [2.1. Tổng quan điều hướng & phím tắt](#21-tổng-quan-điều-hướng--phím-tắt)
   - [2.2. Cấu hình Nhà cung cấp AI (`Chung & LLM`)](#22-cấu-hình-nhà-cung-cấp-ai-chung--llm)
   - [2.3. Tài khoản Web (`WebAccountProvider` — Không cần API Key)](#23-tài-khoản-web-webaccountprovider--không-cần-api-key)
   - [2.4. Grouped Model Selector, Chuỗi Dự phòng (Fallback Chain) & Attention Banner](#24-grouped-model-selector-chuỗi-dự-phòng-fallback-chain--attention-banner)
   - [2.5. Các tùy chọn hệ thống khác trong `Chung & LLM`, `Tìm kiếm Web` & `Quy tắc Agent`](#25-các-tùy-chọn-hệ-thống-khác-trong-chung--llm-tìm-kiếm-web--quy-tắc-agent)
3. [Hướng dẫn Từng bước Các Tính năng Chính](#3-hướng-dẫn-từng-bước-các-tính-năng-chính)
   - [3.1. Copilot Chat, Command Palette & Multi-Agent Swarm (`Control Board`)](#31-copilot-chat-command-palette--multi-agent-swarm-control-board)
   - [3.2. MCP Servers: Craft Apps, Business MCPs & Dynamic Routing](#32-mcp-servers-craft-apps-business-mcps--dynamic-routing)
   - [3.3. Kỹ năng (`Skills` — Chuẩn `SKILL.md`)](#33-kỹ-năng-skills--chuẩn-skillmd)
   - [3.4. Visual Flow Designer & 7 Flow mẫu tích hợp](#34-visual-flow-designer--7-flow-mẫu-tích-hợp)
   - [3.5. Knowledge Base (`Dual-DB Hybrid RAG`, Watch Folders & `.eaa-kb`)](#35-knowledge-base-dual-db-hybrid-rag-watch-folders--eaa-kb)
   - [3.6. Phê duyệt HITL, Snapshot Rollback & Checkpoint Resume](#36-phê-duyệt-hitl-snapshot-rollback--checkpoint-resume)
4. [Tham chiếu nhanh CLI `eaa` & Xử lý Sự cố thường gặp](#4-tham-chiếu-nhanh-cli-eaa--xử-lý-sự-cố-thường-gặp)

---

## 1. Cài đặt cho Người dùng cuối & Thư mục User-Space

### 1.1. Tải và cài đặt gói phát hành sẵn

EAA Desktop `0.4.0` (bundle identifier: `vn.enterpriseaiagent.desktop`) được đóng gói qua GitHub Actions (`.github/workflows/desktop-release.yml`) cho 3 hệ điều hành:

| Hệ điều hành | Gói phát hành | Engine WebView | Ghi chú cài đặt |
|---|---|---|---|
| **Windows (x64)** | Bộ cài NSIS `*.exe` (`--bundles nsis`) | Microsoft Edge **WebView2 Runtime** (có sẵn trên Windows 10/11) | Cài đặt ở chế độ `currentUser` — cài thẳng vào thư mục người dùng, **không hỏi quyền Administrator**. |
| **macOS** | Ảnh đĩa `*.dmg` (`--bundles dmg`) | **WKWebView** gốc của macOS | Mở `.dmg` và kéo **Enterprise AI Agent** vào thư mục `Applications` (hoặc `~/Applications`). |
| **Linux (x64)** | Gói thực thi `*.AppImage` (`--bundles appimage`) | **WebKitGTK 4.1** | Cấp quyền thực thi (`chmod +x *.AppImage`) rồi chạy. Hệ thống cần có `libwebkit2gtk-4.1` (trên Ubuntu/Debian: `sudo apt-get install -y libwebkit2gtk-4.1-0`). |

### 1.2. Tự biên dịch từ mã nguồn (Tùy chọn)

Nếu bạn muốn build trực tiếp từ repository (yêu cầu Rust toolchain hỗ trợ edition `2024` và Node.js `22+`; trên Linux cần thêm `libwebkit2gtk-4.1-dev libappindicator3-dev librsvg2-dev patchelf libdbus-1-dev pkg-config`):

```powershell
# 1. Cài dependencies và kiểm tra/build frontend
cd apps/enterprise-desktop
npm ci
npm run build

# 2. Đóng gói Desktop bundle cho hệ điều hành hiện tại
npm run tauri -- build

# 3. (Tùy chọn) Biên dịch CLI `eaa` từ thư mục gốc repository
cargo build --release -p agent-cli
```

### 1.3. Cấu trúc thư mục dữ liệu User-Space

Mọi dữ liệu cấu hình, cơ sở dữ liệu, chỉ mục công cụ, phiên WebView cô lập và tệp kết quả đều được EAA quản lý trong thư mục dữ liệu cục bộ của người dùng (`crates/agent-runtime/src/paths.rs` & `DataPaths`):

- **Windows:** `%LOCALAPPDATA%\EnterpriseAIAgent\data`
- **macOS:** `~/Library/Application Support/EnterpriseAIAgent`
- **Linux:** `~/.local/share/enterpriseaiagent`

*(Khi dùng CLI `eaa`, bạn có thể trỏ sang thư mục khác bằng cờ `--data-dir <PATH>`.)*

Bên trong `<data_dir>` gồm các thành phần chính sau:

| Tệp / Thư mục | Vai trò |
|---|---|
| `config.toml` | Cấu hình trung tâm: `[llm]`, `[[llm.models]]`, `[gateway]`, `[harness]`, `[policy]` / HITL, `[mail]`, `[craft]`, `[mcp.servers]`. |
| `eaa_system.db` | SQLite chế độ WAL lưu trạng thái vận hành (`jobs`, `job_steps`, `approvals`, `snapshots`, `tasks`, `mail_seen`, `swarm_runs`, `swarm_agents`, `swarm_messages`, `skill_proposals`, `chat_sessions`, `chat_logs`, `checkpoints` *(cùng view tương thích `task_checkpoints`)*, `routing_proposals`, `installed_apps`, `research_providers`, **`web_provider_accounts`**) và các bảng introspection/telemetry Phase 2 (`command_index`, `mcp_tools`, `tool_embeddings`, `routing_telemetry`). |
| `eaa_knowledge.db` | SQLite **tách biệt hoàn toàn (Dual-DB)** chỉ lưu dữ liệu tri thức: `kb_meta`, `workspaces`, `documents`, `document_chunks`, `chunks_fts`, `chunks_vec`, `indexing_queue` *(hoàn toàn tách biệt, không chứa bảng MCP tool nào)*. |
| `tools_index.bin` (và `subtools/` / `subtools_index.bin`) | Chỉ mục/cache truy xuất nhanh định dạng nhị phân `bincode` (`EAATIDX\0` cùng các shard `subtools`) cho Dynamic MCP Tool Routing — không nằm trong `eaa_knowledge.db`. |
| `routing_cache.bin` | Cache ngữ nghĩa `bincode` (`EAARTC\0\0`) giúp định tuyến nhanh các câu lệnh lặp lại — không nằm trong `eaa_knowledge.db`. |
| `tool_overrides.toml` | Quy tắc tinh chỉnh mô tả/thẻ/domain công cụ được áp dụng khi đồng bộ MCP tools. |
| `overrides_history/` | Thư mục lưu các snapshot theo mốc thời gian (`<epoch_ms_16>_<seq_06>/`) để hoàn tác (`Undo Last Optimization`). |
| `web_profiles/{chatgpt,claude,gemini}/` | Thư mục `data_directory` WebView cô lập cho từng tài khoản Web (lưu cookie/session cục bộ trên máy). |
| `web_adapters.toml` | Tệp tùy chọn được tải động khi khởi động/lần đầu sử dụng (và cache trong phiên qua `OnceLock`) để ghi đè CSS selector và URL pattern cho `WebAccountProvider` mà không cần biên dịch lại; khởi động lại EAA nếu chỉnh sửa lúc app đang chạy. |
| `snapshots/` | Lưu bản chụp tệp trước khi sửa bằng hàm băm **BLAKE3** + nén **zstd** phục vụ Rollback. |
| `apps/`, `workspaces/`, `flows/`, `skills/`, `traces/`, `backups/knowledge/` | Chứa Craft Apps đã cài (`apps/<app>/<version>/`), workspace đầu ra, flow tùy chỉnh, tệp `SKILL.md`, log JSONL và bản sao lưu tri thức `.eaa-kb`. |

### 1.4. Thiết lập lần đầu với Setup Wizard 4 bước

Ngay lần đầu mở **Enterprise AI Agent**, màn hình **`Chào mừng đến với Enterprise AI Agent`** (`SetupWizard`) sẽ xuất hiện với 4 bước:

1. **`1. Chọn vai trò`**:
   - Tích chọn một hoặc nhiều vai trò công việc phù hợp:
     - **Văn phòng / Hành chính / Tài chính** (`office`): `word`, `grid`, `deck`, `pdf`, `mail`, `note`
     - **Kỹ sư thiết kế (CAD / 3D)** (`engineer`): `cad`, `solid`, `pdf`, `grid`, `mail` *(các app CAD/Media nặng có timeout mặc định 120s)*
     - **Designer / Media / Marketing** (`designer`): `photo`, `vector`, `fig`, `film`, `deck`, `mail`
     - **Quản lý / Điều phối** (`manager`): `mail`, `word`, `grid`, `pdf`
   - Bấm **`Tiếp tục →`**.
2. **`2. Craft Apps`**:
   - EAA tự động tải và kích hoạt các Craft Apps theo vai trò đã chọn (từ manifest fork-first → upstream → manifest).
   - Nếu một ứng dụng chưa tải được tự động hoặc bạn đã có sẵn binary trên máy, bấm **`Chọn .exe...`** ngay tại dòng ứng dụng đó để gắn file thực thi cục bộ.
   - Bấm **`Tiếp tục →`**.
3. **`3. Kết nối AI (LLM)`**:
   - Chọn **`Chế độ`**:
     - `Ollama Cloud (Khuyên dùng — mặc định)`: Endpoint `https://ollama.com`, model mặc định `gpt-oss:120b`. Nhập `API Key` (lưu an toàn vào **OS Keychain**, hoặc để trống nếu đã đặt biến môi trường `OLLAMA_API_KEY`).
     - `Local Ollama (Chạy cục bộ)`: Endpoint `http://localhost:11434`, model mặc định `llama3.2`.
     - `Scripted (Chạy thử Offline không cần API Key)`: model `scripted-m1` dùng để trải nghiệm/kiểm thử offline.
   - Bấm **`Kiểm tra kết nối`** để chạy ping kiểm chứng trước khi đi tiếp.
   - *(Lưu ý: Nếu bạn muốn dùng **Tài khoản Web ($0)** như ChatGPT, Claude, Gemini mà không có API Key, bạn có thể giữ `Scripted` hoặc bỏ qua nhập key ở bước này, hoàn tất Wizard rồi đăng nhập trực tiếp ở bước [2.3](#23-tài-khoản-web-webaccountprovider--không-cần-api-key).)*
4. **`4. Tri thức nội bộ`**:
   - Bấm **`Chọn thư mục...`** để trỏ tới thư mục chứa SOP, quy trình, đơn giá (`.md` / `.txt`...) hoặc để trống nếu thiết lập sau.
   - Bấm **`Hoàn tất cài đặt`** để vào không gian làm việc chính.

---

## 2. Giao diện chính & Cài đặt Hệ thống Toàn diện (`SettingsHub`)

### 2.1. Tổng quan điều hướng & phím tắt

Thanh điều hướng bên trái (**Sidebar**, có thể thu/mở bằng nút góc trên hoặc phím tắt **`Ctrl+B`**) gồm các khu vực:
- **Không gian làm việc**:
  - **`Copilot Chat`**: Giao diện trò chuyện, thực thi tác vụ với AI, xem tiến độ & phê duyệt.
  - **`Control Board`** (`Dashboard`): Bảng Kanban theo dõi Job/Task và **`Sơ đồ Swarm Multi-Agent`**.
- **Ứng dụng**: Liệt kê các Craft Apps ở trạng thái `Ready`/`Running` để bấm mở trực tiếp GUI, hoặc bấm dấu **`+`** / **`+ Cài ứng dụng EAA`** để mở tab cài đặt ứng dụng.
- **Khu vực dưới**:
  - **`Lệnh nhanh`** (**`Ctrl+K`** hoặc **`Ctrl+Space`**): Mở **Command Palette** để gõ lệnh nhanh gửi thẳng vào Copilot Chat.
  - **`Cài đặt`**: Mở **`Cài đặt & Quản trị Hệ thống`** (`SettingsHub`).
  - Thẻ hiển thị model LLM hiện hành ở chân Sidebar.

Khi vào **`Cài đặt`**, bạn sẽ thấy **8 tab quản trị**:
1. **`Chung & LLM`** — Cấu hình nhà cung cấp AI (API Keys / Local / Tài khoản Web), Đa Model, Fallback Chain, Workspace, HITL, Quyền đọc ngoài Sandbox.
2. **`Flow Designer`** — Trình thiết kế luồng tự động kéo-thả DAG và 7 flow mẫu.
3. **`Source of Knowledge`** — Quản lý Watch Folders, Hybrid RAG (`eaa_knowledge.db`), sao lưu/gộp/khôi phục `.eaa-kb`.
4. **`Tìm kiếm Web`** — Cấu hình công cụ tìm kiếm cho Researcher Agent (Tavily, Exa, Brave, SearXNG, DuckDuckGo Lite).
5. **`Quy tắc Agent`** — Bộ quy chuẩn bắt buộc theo phạm vi chung hoặc từng Craft App.
6. **`Kỹ năng (Skills)`** — Trình soạn thảo `SKILL.md` chuẩn Anthropic Claude và duyệt đề xuất cải tiến từ Swarm.
7. **`Business MCPs`** — Kết nối ERP / CRM / Jira bên ngoài và phân quyền từng tool.
8. **`Ứng dụng EAA`** — Quản lý cài đặt, cập nhật, gắn binary cục bộ cho 24 Craft Apps.

*(Nếu bạn sửa đổi dữ liệu chưa lưu ở một tab rồi chuyển tab, EAA sẽ hiện hộp thoại cảnh báo tránh mất thay đổi.)*

---

### 2.2. Cấu hình Nhà cung cấp AI (`Chung & LLM`)

Trong tab **`Chung & LLM`**, phần đầu là **3 sub-tab nguồn nhà cung cấp AI**:
- **`API Keys`**
- **`Local (Ollama)`**
- **`Tài khoản Web (Không cần API Key)`** *(xem chi tiết tại [mục 2.3](#23-tài-khoản-web-webaccountprovider--không-cần-api-key))*

#### A. Sub-tab `API Keys`

1. Chọn **`Nhà cung cấp LLM`** từ danh sách:
   - `Ollama Cloud` (`ollama_cloud`) — mặc định `https://ollama.com`
   - `Local Ollama` (`ollama_local`) — mặc định `http://localhost:11434`
   - `OpenAI / Compatible` (`openai`) — mặc định `https://api.openai.com`
   - `Anthropic (Claude)` (`anthropic`) — mặc định `https://api.anthropic.com`
   - `Google Gemini` (`gemini`) — mặc định `https://generativelanguage.googleapis.com`
   - `Local Bridge` (`local_bridge`) — mặc định `http://127.0.0.1:11434`
   - `LLM Gateway` (`gateway`) — dùng cấu hình multi-route `[gateway]` trong `config.toml`
   - `Scripted (Offline Test)` (`scripted`)
2. Kiểm tra **`Endpoint URL`** và nhập **`Model chính (Slot 1)`**.
3. **Cấu hình Đa Model LLM (Tối đa 3 model — `[[llm.models]]`)**:
   - Bấm **`+ Thêm Model (tối đa 3)`** để khai báo tối đa 3 hồ sơ model bổ trợ nhau (`Slot 1 • Model chính`, `Slot 2`, `Slot 3`).
   - Mỗi Slot có các trường:
     - **`Tên hiển thị (label)`** và **`Vai trò (role)`**: `reasoning` (Suy luận sâu & Lập kế hoạch), `vision` (Đọc ảnh, PDF & Visual Verifier), `fast` (Tốc độ cao, phân loại & tóm tắt), `coding` (Lập trình & Kỹ thuật), `general` (Đa năng).
     - **`Tên model (model)`**: Có hàng chip **`Chọn nhanh`** gồm: `gpt-oss:120b`, `gemma4:31b`, `deepseek-v4.1-flash`, `kimi-k3`, `glm-5.4`, `mistral-large-4`, `web/chatgpt-default`, `web/claude-default`, `web/gemini-default`.
     - **`Điểm mạnh để Orchestrator phân công (strengths)`**: Mô tả để Planner/Swarm chọn đúng model cho từng Subagent.
     - Checkbox **`Hỗ trợ Vision / đọc ảnh (supportsVision)`**.
4. **Vision Model dự phòng / đồng bộ**:
   - Tự đồng bộ với slot có `supportsVision` hoặc chọn nhanh từ các gợi ý Ollama Cloud Vision (`gemma4:31b`, `kimi-k3`, `glm-5.4`, `mistral-large-4`, `deepseek-v4.1-flash`). Nếu chưa có model Vision, banner cảnh báo `⚠️ Chưa có Vision Model` sẽ nhắc bạn bổ sung để `VisualVerifier` hoạt động.
5. **Lưu trữ bí mật (`API Key (OS Keychain)`)**:
   - Nhập key vào ô mật khẩu để lưu bảo mật trong **OS Keychain** (`keyring` của Windows/macOS/Linux; key không bao giờ lưu plain-text trong SQLite). Khi đã có key, huy hiệu **`Đã lưu trong Keychain`** sẽ xuất hiện.
   - EAA cũng tự nhận các biến môi trường tương ứng nếu bạn không nhập tay: `OLLAMA_API_KEY`, `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY` (hoặc `GOOGLE_API_KEY`), `LOCAL_BRIDGE_API_KEY` (hoặc `BRIDGE_API_KEY`).
6. Bấm **`Lưu cài đặt`** hoặc **`Kiểm tra kết nối LLM`** để lưu và chạy ping xác nhận.

#### B. Sub-tab `Local (Ollama)`

Dành cho mô hình chạy hoàn toàn nội bộ trên máy hoặc mạng LAN, không tốn phí và không cần API Key:
- `Local Ollama` (`ollama_local`): mặc định `http://localhost:11434`, ví dụ model `llama3.2`.
- `Local Bridge` (`local_bridge`): mặc định `http://127.0.0.1:11434` — kết nối tới Ollama, vLLM, LM Studio hoặc wrapper OpenAI-compatible nội bộ.
- `Scripted (Offline Test)` (`scripted`): chạy thử workflow không cần LLM thật.

---

### 2.3. Tài khoản Web (`WebAccountProvider` — Không cần API Key)

Tính năng **`WebAccountProvider`** cho phép bạn tận dụng trực tiếp các gói **ChatGPT**, **Claude** hoặc **Gemini** mà bạn đã đăng nhập trên web với chi phí API bằng **`$0`** (`Gói Web • $0`).

#### 3 nhà cung cấp Web tích hợp sẵn

| Provider ID | Tên hiển thị | Model Alias (`routeId`) | URL đăng nhập / chat | Gói hỗ trợ | Nhãn cửa sổ WebView | Thư mục Profile cô lập |
|---|---|---|---|---|---|---|
| `chatgpt_web` | **ChatGPT** | `web/chatgpt-default` | `https://chatgpt.com/` | Free / Plus / Pro | `web-chatgpt` | `<data_dir>/web_profiles/chatgpt/` |
| `claude_web` | **Claude** | `web/claude-default` | `https://claude.ai/login` → `https://claude.ai/new` | Free / Pro / Max | `web-claude` | `<data_dir>/web_profiles/claude/` |
| `gemini_web` | **Gemini** | `web/gemini-default` | `https://gemini.google.com/app` | Free / Advanced | `web-gemini` | `<data_dir>/web_profiles/gemini/` |

#### Quy trình đăng nhập & quản lý trên giao diện (`WebAccountsPanel`)

1. Mở **Cài đặt → Chung & LLM → Tài khoản Web (Không cần API Key)** *(hoặc bấm nút **`Kết nối nhanh ChatGPT / Claude / Gemini`** / các nút đăng nhập nhanh ngay trên card onboarding trong **Copilot Chat** khi chưa có API Key)*.
2. Tại thẻ của **ChatGPT**, **Claude** hoặc **Gemini**, bấm **`Đăng nhập`**.
3. Một cửa sổ trình duyệt cô lập (Tauri v2 native WebView) sẽ mở ra đúng trang đăng nhập của nhà cung cấp:
   - Bạn có thể đăng nhập bằng email/mật khẩu hoặc **OAuth/SSO popup** (Google, Apple, Microsoft, GitHub) như trình duyệt bình thường.
4. Khi bạn vào đến giao diện chat và ô nhập prompt xuất hiện:
   - `web_bridge.js` tự động phát hiện trạng thái `ready`, cập nhật trạng thái thẻ thành **`Đã kết nối`** (`connected`) và **tự động ẩn cửa sổ WebView chạy nền**.
   - Trong trường hợp giao diện web đổi bố cục hoặc chưa tự nhận diện, trạng thái là **`Đang chờ đăng nhập...`** (`logging_in`) — bạn có thể bấm **`Mở lại cửa sổ`** hoặc bấm **`Xác nhận đã đăng nhập`** thủ công.
5. Khi thẻ đã ở trạng thái **`Đã kết nối`**:
   - Hiển thị nhãn **`Gói Web • $0`**, alias model (`web/chatgpt-default`, `web/claude-default`, `web/gemini-default`), thời điểm **`Xác minh lúc`** và 2 nút:
     - **`Mở trình duyệt`**: Hiện lại cửa sổ WebView đang giữ phiên nền để xem hội thoại trực tiếp trên web hoặc xử lý thao tác thủ công.
     - **`Đăng xuất`**: Hủy luồng đang chạy (nếu có), đóng hủy cửa sổ WebView, **xóa sạch thư mục `web_profiles/<provider>/`** và đặt lại trạng thái về `Chưa kết nối` (`disconnected`).
   - **Lưu ý hành vi đóng cửa sổ (`X`)**: Khi tài khoản đang ở trạng thái **`Đã kết nối`**, nếu bạn bấm nút đóng (`X`) của hệ điều hành trên cửa sổ WebView, EAA sẽ **chặn đóng hẳn mà chỉ ẩn cửa sổ xuống nền** (`win.hide()`) nhằm giữ nguyên phiên đăng nhập ấm cho các tác vụ tiếp theo. Chỉ khi bạn bấm **`Đăng xuất`** thì phiên mới bị xóa hoàn toàn.

#### Kiến trúc, Bảo mật & Tùy biến kỹ thuật (`WebAccountProvider`)

- **Cô lập bằng Tauri v2 Native WebView**:
  - Sử dụng `WebviewWindowBuilder` gốc của Tauri v2 (WebView2 trên Windows, WKWebView trên macOS, WebKitGTK trên Linux) với `data_directory` riêng biệt cho từng provider tại `<data_dir>/web_profiles/{chatgpt,claude,gemini}/`.
  - Áp dụng tệp phân quyền `apps/enterprise-desktop/src-tauri/capabilities/web-providers.json`, giới hạn quyền IPC của các cửa sổ `web-chatgpt`, `web-claude`, `web-gemini` chỉ ở mức tối thiểu `core:default` và chỉ cho phép tải các tên miền của ChatGPT, Claude, Gemini.
- **Lưu trữ trạng thái trong `eaa_system.db`**:
  - Bảng **`web_provider_accounts`** trong `eaa_system.db` chỉ lưu metadata phi bí mật (`provider`, `status`, `display_name`, `last_verified_at`, `updated_at`).
  - **Không bao giờ** lưu mật khẩu hay cookie vào SQLite DB và **không bao giờ** chạm vào `eaa_knowledge.db`.
- **Hỗ trợ OAuth/SSO Popup (`on_new_window`)**:
  - Cấu hình `[oauth].allowed_popup_hosts` mặc định gồm: `accounts.google.com`, `appleid.apple.com`, `auth0.openai.com`, `auth.openai.com`, `login.microsoftonline.com`, `login.live.com`, `github.com`. Khi popup SSO mở ra, WebView gốc cho phép mở trong cùng `data_directory` để dùng chung cookie phiên đăng nhập.
- **Cơ chế Bridge (`web_bridge.js`) & Công cụ (`<eaa_tool>`)**:
  - `web_bridge.js` được tiêm tự động qua `initialization_script`, monkey-patch `window.fetch` bằng **`response.clone()`** để đọc luồng phản hồi (`chatgpt_sse`, `claude_sse`, `gemini_batch`) về Rust mà không làm hỏng giao diện web gốc.
  - Nếu prompt dài hơn **`max_inline_chars = 15000`** ký tự, bridge tự động đóng gói phần ngữ cảnh thành tệp đính kèm **`context.txt`** gửi lên ô chat web.
  - Hỗ trợ **XML tool polyfill** (`<eaa_tool>{"name": "...", "arguments": {...}}</eaa_tool>` — `web_tool_polyfill.rs`) và đồng bộ hội thoại tăng dần theo hash BLAKE3 (`is_new_chat = false` cho các lượt tool nối tiếp, `is_new_chat = true` khi rẽ nhánh mới) với mutex tuần tự theo từng tab và timeout mặc định **`120s`**.
- **Tùy biến selector không cần build lại app (`web_adapters.toml`)**:
  - Bản mặc định được nhúng sẵn từ `apps/enterprise-desktop/src-tauri/assets/web_adapters.toml`.
  - Nếu ChatGPT/Claude/Gemini thay đổi giao diện DOM hoặc URL endpoint, quản trị viên có thể đặt tệp **`<data_dir>/web_adapters.toml`** để tải động khi khởi động/lần đầu sử dụng (cache trong phiên qua `OnceLock<WebAdaptersConfig>`) các trường `input_selectors`, `send_button_selectors`, `new_chat_selectors`, `file_input_selectors`, `captcha_selectors`, `login_dom_selectors`, `login_url_patterns`, `stream_endpoint_patterns`, `stream_format`, `max_inline_chars` mà không cần biên dịch lại ứng dụng. *(Nếu chỉnh sửa tệp trong lúc EAA đang chạy, hãy khởi động lại ứng dụng để áp dụng; nếu file tùy chỉnh bị lỗi cú pháp TOML, EAA tự động fallback về bản mặc định an toàn.)*

---

### 2.4. Grouped Model Selector, Chuỗi Dự phòng (Fallback Chain) & Attention Banner

#### 1. Bộ chọn Model theo nhóm (`ModelSelector`)

Bộ chọn model xuất hiện ở **2 vị trí**:
- Thanh dưới ô nhập liệu của **`Copilot Chat`** (chế độ `compact`)
- Thẻ **`LLM Gateway & Telemetry`** trong **`RightInspectorPane`** (bên phải Copilot Chat)

Khi bấm mở menu, các route được chia rõ làm **3 nhóm**:
1. **`Tài khoản Web`**: Hiển thị 3 mục `ChatGPT` (`web/chatgpt-default`), `Claude` (`web/claude-default`), `Gemini` (`web/gemini-default`) kèm huy hiệu **`Gói Web • $0`** nếu đã kết nối, hoặc trạng thái `Chưa kết nối` / `Cần xác nhận lại` cùng nút **`Đăng nhập để dùng`** / **`Xác minh ngay`**.
2. **`API Đám mây`**: Các route từ API Key (`ollama_cloud`, `openai`, `anthropic`, `gemini`...).
3. **`Mô hình Cục bộ (Ollama)`**: Các route cục bộ (`ollama_local`, `local_bridge`, `scripted`).

Chỉ cần bấm vào một mục đã sẵn sàng để chuyển route ngay lập tức (`switch_llm_route`).

#### 2. Chuỗi Model Dự phòng (`Fallback Chain`)

Bạn có thể cấu hình **`Chuỗi Model Dự phòng (Fallback Chain)`** tại **2 nơi**:
- Trong **Cài đặt → Chung & LLM** (mục `Chuỗi Model Dự phòng (Fallback Chain)`):
  - Bấm các chip **`Thêm nhanh`**: `+ web/chatgpt-default`, `+ web/claude-default`, `+ web/gemini-default`, `+ ollama_cloud`, `+ openai`, `+ anthropic`, `+ gemini`, `+ ollama_local`, hoặc nhập route/model ID tùy chỉnh rồi bấm **`+ Thêm vào Fallback`**.
  - Sắp xếp thứ tự ưu tiên bằng nút **`↑`** / **`↓`** hoặc xóa bằng **`Xóa`**, sau đó bấm **`Lưu cài đặt`**.
- Hoặc thêm/xóa trực tiếp ngay trên **`RightInspectorPane`** (dropdown `+ Thêm model dự phòng (Web / API / Ollama)...`).

Khi route chính gặp **Rate Limit (HTTP 429)**, **hết phiên (`AuthenticationRequired`)** hoặc lỗi từ nhà cung cấp, `LlmGateway` sẽ tự động chuyển sang route kế tiếp trong `[gateway].fallback_routes`.

#### 3. Banner Cảnh báo Phiên Web (`Attention Banner`)

Nếu đang chạy mà phiên Web hết hạn (HTTP 401/403, chuyển hướng về trang login) hoặc gặp **CAPTCHA / Cloudflare Turnstile**:
- EAA tự động hiện lại cửa sổ WebView của nhà cung cấp đó, chuyển trạng thái thành **`Cần xác nhận lại`** (`requires_attention`), và phát sự kiện `web-provider-attention-needed`.
- Trong **Copilot Chat**, một **Attention Banner** (`⚠ Tài khoản Web <Tên> cần xác nhận lại`) xuất hiện ngay phía trên khung chat kèm nút **`Mở cửa sổ xác nhận`**. Hãy bấm nút đó, hoàn tất CAPTCHA hoặc đăng nhập lại trên cửa sổ WebView, sau đó tiếp tục công việc (hoặc chọn route dự phòng).

---

### 2.5. Các tùy chọn hệ thống khác trong `Chung & LLM`, `Tìm kiếm Web` & `Quy tắc Agent`

#### Trong tab `Chung & LLM` (`Settings.tsx`)

- **`Thư mục Workspace mặc định (nơi lưu tệp kết quả của Agent)`**: Trỏ tới thư mục riêng nếu không muốn dùng `<data_dir>/workspaces`.
- **`ArtCraft Manifest URL (tùy chọn)`**: URL `https://...` hoặc `file:///...` trỏ tới tệp manifest nội bộ doanh nghiệp (`[craft].manifest_url` trong `config.toml`) để ghim phiên bản Craft Apps đã kiểm duyệt.
- **`Tự động kiểm tra và cập nhật Craft Apps khi khởi động EAA`** (`[craft].auto_update_on_startup`, mặc định `true`): Tự kiểm tra tối đa 6 kết nối song song khi mở app; nếu bật sẽ tự nâng cấp các Craft Apps đã cài khi có phiên bản mới.
- **`Chu kỳ kiểm tra MailCraft tự động (giây, 0 = tắt)`** (`[mail].poll_secs`, mặc định `60`): Định kỳ quét hộp thư mới qua MailCraft khi ứng dụng đang mở.
- **`Vai trò hoạt động`**: Bật/tắt các vai trò `office`, `engineer`, `designer`, `manager`.
- **`Quyền đọc tệp ngoài Sandbox (Read-Only)`** (`[policy].allow_external_read` & `allowed_read_dirs`): Mặc định tắt (`false`). Khi bật, Agent được phép *chỉ đọc* ngoài thư mục workspace (có thể thêm danh sách thư mục whitelist qua `+ Thêm thư mục được phép đọc...`; thao tác ghi luôn bị khóa trong sandbox workspace).
- **`Cấp độ xác nhận người dùng (HITL)`** (`[policy].hitl_level`): Chọn `system_only`, `balanced` *(mặc định khuyên dùng)*, hoặc `strict`.

#### Tab `Tìm kiếm Web` (`ResearchSettingsPage.tsx`)

Cấu hình thứ tự ưu tiên (**Priority** nhỏ chạy trước; nếu lỗi tự failover), **TTL bộ nhớ tạm web (giờ)**, **Endpoint URL** và **API Key** (lưu OS Keychain) cho 5 nhà cung cấp:
- **Tavily Search API** (`tavily`, mặc định `https://api.tavily.com/search`)
- **Exa Neural Search** (`exa`, mặc định `https://api.exa.ai/search`)
- **Brave Search API** (`brave`, mặc định `https://api.search.brave.com/res/v1/web/search`)
- **SearXNG (Self-Hosted)** (`searxng`, mặc định `http://127.0.0.1:8080/search`, không cần API Key)
- **DuckDuckGo Lite (Mặc định miễn phí)** (`duckduckgo`, không cần API Key)

Bạn có thể nhập câu truy vấn vào khung **`Kiểm tra kết nối Web Search trực tiếp`** và bấm **`Chạy thử Web Search`** để kiểm chứng tốc độ và failover ngay tại chỗ.

#### Tab `Quy tắc Agent` (`AgentRulesPage.tsx`)

Cho phép tạo, bật/tắt (`Áp dụng quy tắc này`) hoặc khôi phục các quy tắc chỉ dẫn hệ thống bắt buộc (văn phong, định dạng, công thức, chuẩn thương hiệu...) theo phạm vi **`Chung (Mọi tác vụ)`** (`general`) hoặc gắn riêng cho từng Craft App (`word`, `grid`, `deck`, `pdf`, `mail`, `note`, `cad`, `solid`, `photo`, `vector`, `fig`, `film`, `zalo` — riêng `skylark` không có MCP nên không nằm trong danh sách này). Nhớ bấm **`Lưu quy tắc`** sau khi chỉnh sửa.

---

## 3. Hướng dẫn Từng bước Các Tính năng Chính

### 3.1. Copilot Chat, Command Palette & Multi-Agent Swarm (`Control Board`)

#### Sử dụng `Copilot Chat`

Giao diện `Copilot Chat` gồm **3 cột**:
- **Cột trái (`Sessions` & `Checkpoints`)**: Thu/mở bằng nút `‹` / `›`.
  - Tab **`Sessions`**: Bấm **`+ Hội thoại mới`**, tìm kiếm, **`Đổi tên`** hoặc **`Xóa`** cuộc hội thoại.
  - Tab **`Checkpoints`**: Xem các phiên có checkpoint đã lưu và bấm **`Resume`** để phục hồi phiên bị gián đoạn *(xem mục 3.6)*.
- **Cột giữa (Khung làm việc chính)**:
  1. Chọn mô hình từ **ModelSelector** ngay dưới khung nhập liệu (hỗ trợ cả Tài khoản Web `$0`, API Đám mây và Local Ollama).
  2. *(Tùy chọn)* Bấm **`Đính kèm...`** trên thanh công cụ để chọn tệp đầu vào (PDF, Word, Excel, CAD...), hoặc bấm **`Workspace...`** để đổi thư mục lưu kết quả.
  3. Nhập yêu cầu vào khung chat (bấm **`⤢ Mở rộng`** nếu prompt dài; **`Enter`** để gửi, **`Shift+Enter`** để xuống dòng).
  4. Trong khi Agent chạy:
     - **`ExecutionPlanTracker`** hiển thị từng bước kế hoạch (`commit_execution_plan`), tool đang chạy, thời gian trễ và trạng thái nén ngữ cảnh / handoff.
     - Nếu Agent tìm kiếm web, **`ResearchProgressBanner`** và **`ResearchSourceCards`** hiển thị các nguồn web tìm được (kèm nút lưu thẳng vào Workspace Knowledge Base).
     - Khi có kết quả tài liệu, dải **`Artifacts đã tạo`** và **`ArtifactPreviewPanel`** (bong bóng xem nhanh) cho phép xem trước file, mở bằng app ArtCraft tương ứng (`↗`), hoặc yêu cầu EAA chỉnh sửa tiếp artifact đó.
  5. Khi phiên chat hoàn thành (`completed`), bạn có thể bấm **`Lưu Flow`** trên thanh công cụ để chuyển toàn bộ chuỗi bước vừa chạy thành một Flow tái sử dụng trong `Flow Designer`.
- **Cột phải (`RightInspectorPane`)**: Thu/mở bằng nút **`Inspector ‹ / ›`** — quản lý MCP tools, chẩn đoán routing, gateway telemetry và tối ưu tự học.

#### Command Palette (`Ctrl+K` / `Ctrl+Space`)

Ở bất kỳ màn hình nào, nhấn **`Ctrl+K`** (hoặc **`Ctrl+Space`**, hoặc bấm **`Lệnh nhanh`** ở Sidebar) → nhập câu lệnh → nhấn **`Enter`** hoặc **`Chạy`**. EAA sẽ tạo phiên Copilot Chat mới và chuyển thẳng bạn tới màn hình theo dõi.

#### Chế độ Multi-Agent Swarm & `Control Board`

Để giao một bài toán phức tạp cho nhiều Agent phối hợp song song (**Orchestrator → Worker Waves → Evaluator → Skill-Improver**):

1. **Cách 1 — Từ `Copilot Chat`**: Tích chọn **`Chế độ Swarm (Đa Agent)`** ở thanh dưới ô nhập liệu → nhập mục tiêu → bấm **`Chạy Swarm`**. EAA sẽ khởi chạy Swarm và mở sang tab **`Sơ đồ Swarm Multi-Agent`**.
2. **Cách 2 — Từ `Control Board`**:
   - Vào **`Control Board`** trên Sidebar, chuyển sang tab **`Sơ đồ Swarm Multi-Agent`**.
   - Xem sơ đồ topology trực tiếp giữa Orchestrator, các đợt Worker Subagent (có hiển thị badge model `🤖 <model>` trên từng node), Evaluator (kèm vòng lặp **`Làm lại (Vòng N)`** nếu chưa đạt ngưỡng) và Skill-Improver.
   - Bấm vào từng node để kiểm tra tab **`Messages`**, **`Results`**, **`Evaluation`**, **`Skills`**, **`Tokens`**.
3. **Quản lý trên `Bảng Kanban` của `Control Board`**:
   - Theo dõi 5 cột: **`Đang chờ`**, **`AI đang chạy`**, **`Chờ duyệt`**, **`Đã giao việc`**, **`Hoàn thành / Lỗi`**.
   - Thanh công cụ hỗ trợ chạy nhanh: **`Chạy Luồng 1 (PDF→Grid→Word)`**, **`Chạy CAD QTO`**, **`Chạy Media Brief`**, chọn flow bất kỳ rồi bấm **`Chạy Flow đã chọn`**, hoặc **`Kiểm tra thư mới`** (MailCraft).
   - Bấm vào một Job card để mở ngăn kéo chi tiết: xem token theo từng agent, ảnh preview của `VisualVerifier`, điều khiển **`Tạm dừng (Pause)`**, **`Tiếp tục (Resume)`**, **`Hủy công việc (Cancel)`**, **`Thử lại (Retry)`**, **`Hoàn tác toàn bộ (Rollback 1 chạm)`**, hoặc nhập tên người phụ trách rồi bấm **`Giao cho nhân sự`** ở mục `Control Board Tasks`.

---

### 3.2. MCP Servers: Craft Apps, Business MCPs & Dynamic Routing

#### A. Quản lý Craft Apps (`Cài đặt → Ứng dụng EAA`)

EAA tích hợp sẵn manifest cho **24 ứng dụng** (`crates/craft-installer/craft-manifest.toml`):
- **14 ứng dụng cốt lõi (`[[apps]]`)**: `word` (WordCraft), `grid` (GridCraft), `deck` (DeckCraft), `pdf` (PdfCraft), `mail` (MailCraft), `note` (NoteCraft), `cad` (CADCraft), `solid` (SolidCraft), `photo` (PhotoCraft), `vector` (VectorCraft), `fig` (FigCraft), `film` (FilmCraft), `skylark` (Skylark — *tiện ích GUI, `mcpCapable: false`*), `zalo` (Zalo Lite — MCP `--mcp`).
- **10 ứng dụng ArtCraft mở rộng (`[[extra_apps]]`)**: `light` (LightCraft), `effect` (EffectCraft), `ani` (AniCraft), `design` (DesignCraft), `sound` (SoundCraft), `texture` (TextureCraft), `material` (MaterialCraft), `craft-anything` (Craft Anything), `stencil` (StencilCraft), `loop` (LoopCraft).

**Thao tác từng bước**:
1. Bấm **`Cài N app theo vai trò`** để cài hàng loạt ứng dụng còn thiếu theo vai trò của bạn, hoặc bấm **`Cài bản mới nhất`** ở từng dòng. EAA tự phân giải theo thứ tự **Fork cá nhân (`cuongdm75/*`) → Upstream chính thức → Manifest tĩnh**, kiểm chứng mã băm **SHA-256** và giải nén cả CLI MCP lẫn GUI vào `<data_dir>/apps/<app>/<version>/`.
2. Bấm **`Kiểm tra cập nhật`** và **`Cập nhật tất cả (N)`** (hoặc **`Cập nhật`** từng app) để nâng cấp và tự dọn phiên bản cũ.
3. Nếu cần dùng bản tự build trên máy, bấm **`Chọn file .exe`** để gắn binary cục bộ; hoặc bấm **`Cấu hình Manifest URL`** để nhập URL manifest nội bộ / cài từ tệp manifest cục bộ (`Từ manifest...`).
4. Bấm **`Mở`** (hoặc bấm trực tiếp biểu tượng app ở **Sidebar**) để mở giao diện GUI của Craft App.

#### B. Kết nối External Business MCPs (`Cài đặt → Business MCPs`)

Dùng để kết nối EAA với hệ thống doanh nghiệp bên ngoài (Jira, ERP, CRM, SAP...):

1. Bấm **`+ Thêm Business MCP`**.
2. Điền thông tin kết nối:
   - **`Server ID`**: viết liền không dấu (vd: `jira`, `erp`, `crm`).
   - **`Tên hiển thị`**: vd `Jira Cloud Nội bộ`.
   - **`Giao thức (Transport)`**: chọn `Streamable HTTP` (`streamable_http`), `HTTP SSE` (`sse`) hoặc `Local stdio` (`stdio`), rồi nhập **`Endpoint URL`** (hoặc **`Lệnh thực thi (Command)`**).
   - **`Xác thực (Authentication)`**: chọn `Không cần (None)` (`none`), `Bearer Token` (`bearer`), `API Key Header` (`api_key` — có thêm ô `Tên HTTP Header`, mặc định `X-API-Key`), hoặc `OAuth 2.0 PKCE Token` (`o_auth2_pkce`).
   - Nhập **`API Key / Token (Lưu vào OS Keychain)`** (nếu cần xác thực) và tích **`Kích hoạt kết nối ngay`**.
3. Bấm **`Lưu Business MCP`**.
4. Tại thẻ server vừa tạo, bấm **`Kiểm tra & Quét Tools`** để EAA kết nối và liệt kê toàn bộ tool từ server đó.
5. **Phân quyền từng tool (`Chính sách quyền (Policy)`)**: Ngay trên bảng tool hiển thị, bạn có 3 nút gạt cho mỗi tool:
   - **`ReadOnly`**: Cho phép Agent đọc dữ liệu tự do.
   - **`Duyệt Tier 3`** (`ExternalSideEffect`): Tạm dừng chờ người dùng phê duyệt trước khi thực thi (khuyên dùng cho các tool tạo/cập nhật/gửi dữ liệu ra hệ thống ngoài).
   - **`Tắt`** (`Disabled`): Ẩn tool khỏi LLM.

#### C. Inspector, Dynamic MCP Routing & Self-Tuning (`.eaa-opt`)

Trên **`RightInspectorPane`** (cột phải trong `Copilot Chat`):
1. **Đồng bộ & Giám sát Process (`MCP Apps & Tool Index`)**:
   - Bấm **`Sync Tools`** để quét lại toàn bộ MCP tools từ các server đang bật và ghi ra chỉ mục/cache truy xuất nhanh `bincode` (**`tools_index.bin`**, cùng sharded `subtools` và **`routing_cache.bin`**) — hoàn toàn không nằm trong `eaa_knowledge.db` (`eaa_knowledge.db` tách biệt và không chứa bảng MCP tool nào; dữ liệu introspection/telemetry được lưu tại `eaa_system.db`).
   - Theo dõi badge **`tools_index.bin`** (tổng số tools, dung lượng), **`routing_cache.bin`** (`Active` / `Cold`) và huy hiệu `Zero-SQLite Index` trên giao diện.
   - Khối **`MCP Processes (N)`** hiển thị trực tiếp trạng thái từng process (`alive`, `idle`, `stopped`, `disabled`), PID, RAM (MB), số lần restart và số tool đã sync.
2. **Lọc & Chẩn đoán Routing**:
   - Mở **`Tool Filter (N)`** để lọc nhanh theo domain hoặc từ khóa tên tool.
   - Mở **`Diagnose Routing`**, nhập thử một câu lệnh tiếng Việt/Anh (chọn `Auto domain` hoặc domain cụ thể) rồi bấm **`Test Route`** để kiểm tra độ trễ (µs), domain suy luận, điểm `semantic` + `keyword` + `domain_bonus` và cảnh báo trùng lặp domain (`overlap_warnings`).
3. **Tự tối ưu 1 chạm & Chia sẻ gói `.eaa-opt` (`Learned Optimizations`)**:
   - Khi Agent gặp khó khăn khi tìm tool hoặc bị người dùng sửa hướng (`FrictionTracker`), EAA đề xuất cải tiến ngay trên khung chat (**`✨ Đề xuất tự tối ưu 1 chạm`** → bấm **`Áp dụng ngay`** hoặc **`Bỏ qua`**) và trong khối **`Learned Optimizations`** (**`Approve`** / **`Dismiss`**).
   - Khi bấm **`Approve` / `Áp dụng ngay`**, EAA sao lưu `tool_overrides.toml` vào `overrides_history/`, cập nhật rule mới, hot-swap `ToolRegistry` và làm ấm `routing_cache.bin`. Bạn có thể hoàn tác bất kỳ lúc nào bằng nút **`Undo Last Optimization`**.
   - **Chia sẻ cấu hình giữa các máy (`.eaa-opt`)**:
     - Bấm **`Export Pack`** → đặt tên gói, mô tả, tác giả, chọn `Include learned routing shortcuts` → **`Save .eaa-opt Pack…`** để xuất tệp `.eaa-opt` (chỉ chứa rule routing đã học, tuyệt đối không xuất dữ liệu workspace hay API Key).
     - Bấm **`Import Pack`** → chọn tệp `.eaa-opt` → cửa sổ xem trước kiểm chứng **SHA-256 Verified**, mức tương thích embedder, cho chọn chế độ **`Merge (Recommended)`** hoặc **`Replace All`**, hiển thị danh sách thay đổi bằng ngôn ngữ dễ hiểu (`Added` / `Updated` / `Removed`) → bấm **`Apply Pack`** (tự tạo backup trước khi áp dụng để có thể Undo).

---

### 3.3. Kỹ năng (`Skills` — Chuẩn `SKILL.md`)

Kỹ năng chuẩn Anthropic Claude (`SKILL.md` với YAML frontmatter) giúp Agent tuân thủ quy trình chuyên môn đặc thù của doanh nghiệp.

**Cách sử dụng trong `Cài đặt → Kỹ năng (Skills)`**:
1. **Tạo mới hoặc Import**:
   - Bấm **`+ Tạo Skill mới`** để soạn từ đầu, hoặc bấm **`Import SKILL.md`** để nhập tệp `.md` có sẵn.
   - Nếu cần khôi phục bộ kỹ năng mẫu ban đầu, bấm **`Khôi phục mặc định`**.
2. **Chỉnh sửa ở 2 chế độ đồng bộ hai chiều**:
   - **`Biểu mẫu (Form + Markdown)`**: Điền các trường:
     - **`Tên Skill (name — kebab-case)`** *(bắt buộc, có nút `Chuẩn hóa` tự đổi sang kebab-case không dấu)* và **`Phiên bản (version)`**.
     - **`Model ưu tiên (model)`**: Có thể để `Mặc định hệ thống`, chọn một trong các model đã cấu hình, chọn nhanh chip model (`gpt-oss:120b`, `gemma4:31b`, `deepseek-v4.1-flash`) hoặc alias vai trò (`@reasoning`, `@vision`, `@fast`). Khi Skill được kích hoạt, trường `model:` này sẽ **ghi đè model mặc định** của Orchestrator/Chat cho tác vụ đó.
     - **`Mô tả kích hoạt (description)`**: Mô tả ngữ cảnh tiếng Việt/Anh để Router tự khớp khi bạn chat (EAA tự chuẩn hóa dấu tiếng Việt `fold_vietnamese_ascii`).
     - **`Thẻ phân loại (tags)`**, **`Gợi ý tham số (argument-hint)`** và **`Công cụ được phép (allowed-tools)`** (có hàng chip `Chọn nhanh`).
     - Các cờ: **`Đang bật (enabled)`**, **`Người dùng gọi trực tiếp (user-invocable)`**, **`Chặn Model tự gọi (disable-model-invocation)`**.
     - **`Nội dung hướng dẫn Markdown (SKILL.md Body)`**: Viết checklist, quy chuẩn, ví dụ mẫu.
   - **`Raw .md (Claude Frontmatter)`**: Chỉnh sửa trực tiếp mã Markdown thô kèm kiểm tra hợp lệ YAML frontmatter theo thời gian thực.
3. Bấm **`Lưu Skill`** (hoặc **`Copy SKILL.md`** / **`Xóa Skill`**).
4. **Duyệt đề xuất từ Swarm (`Skill-Improver`)**: Ở phần dưới trang, mục **`Đề xuất cải tiến Skill từ Agent theo dõi (Skill-Improver)`** hiển thị các đề xuất rút kinh nghiệm sau khi chạy Swarm. Bạn có thể bấm **`Xem nội dung đề xuất`**, **`Bỏ qua`** hoặc **`Áp dụng cải tiến`**.

---

### 3.4. Visual Flow Designer & 7 Flow mẫu tích hợp

Vào **`Cài đặt → Flow Designer`** để thiết kế hoặc chạy quy trình tự động dạng đồ thị có hướng không chu trình (DAG).

#### 7 Flow mẫu tích hợp sẵn (`crates/agent-flows/src/templates.rs`)

| Flow ID | Tên hiển thị | Mô tả quy trình |
|---|---|---|
| `pdf-grid-word` | **PDF to Grid to Word** | Đọc bảng từ PDF bằng `PdfCraft` → tra cứu SOP → tính toán bằng `GridCraft` → xuất báo cáo `WordCraft`. |
| `mail-triage` | **Mail -> Giao việc** | Nhận email từ `MailCraft` (đánh dấu `tainted_input = true`) → tra cứu ma trận phân công → tạo task trên Control Board + lưu nháp thư → dừng **Human Gate (Tier 3)** chờ duyệt gửi `mail__send`. |
| `business-jira-triage` | **Business MCP: Tạo Ticket Jira** | Tra cứu issue trùng trên Business MCP (`jira__search_issues`) → đề xuất tạo ticket (`jira__create_issue`) → dừng **Human Gate** chờ quản lý duyệt. |
| `cad-qto` | **Kiểm tra bản vẽ -> Bóc tách khối lượng** | Kiểm tra tiêu chuẩn bản vẽ `CADCraft` → bóc tách khối lượng → lập bảng dự toán `GridCraft` → xuất biên bản review. |
| `media-brief-review` | **Nhận brief -> Xử lý tài nguyên -> Trình duyệt** | Đọc brief + Brand Guideline → tạo banner SVG `VectorCraft` → resize `PhotoCraft` → tạo phụ đề `.srt` & storyboard `FilmCraft` → dựng slide `DeckCraft` → **Human Gate** chờ duyệt gửi khách hàng. |
| `meeting-notes-actions` | **Biên bản họp -> Action Items** | Chuẩn hóa ghi chú vào `NoteCraft` → tạo thẻ công việc trên Control Board → xuất biên bản `WordCraft`. |
| `doc-to-deck` | **Tài liệu -> Slide thuyết trình** | Đọc tài liệu nguồn bằng `PdfCraft` → dựng bộ slide `.pptx` chuẩn bằng `DeckCraft`. |

#### Thiết kế & Chạy Flow từng bước

1. Chọn một flow có sẵn ở dropdown hoặc bấm **`+ Flow mới`**.
2. **Thêm Node**: Kéo hoặc bấm vào **6 nhóm Node** ở bảng bên trái:
   - `1. Trigger` (hỗ trợ `Manual`, `File Watcher`, `Email mới (MailCraft)`, `Định kỳ (Cron)`)
   - `2. Knowledge (SOP)` (truy vấn RAG theo nhãn `ALL`, `SOP`, `Policy`, `Template`, `Pricing`, `Technical Standard`)
   - `3. Craft Action` (gọi tool của Craft App / `board`)
   - `4. Business MCP` (gọi tool của server ERP/CRM/Jira đã cấu hình)
   - `5. Logic & AI` (phân loại / rẽ nhánh điều kiện)
   - `6. Human Gate` (tạm dừng chờ duyệt trên Control Board / HITL Modal)
3. **Nối dây (Edges)**: Kéo từ chấm tròn bên phải (`●`) của node nguồn sang cổng vào (`○`) hoặc thân node đích (hoặc dùng dropdown **`Nối nhanh tới Node`** ở bảng thuộc tính bên phải). Bấm vào dây nối để nhập **`Điều kiện rẽ nhánh`** hoặc nhấn **`Delete`** / **`Xóa liên kết này`** để xóa.
4. **Chỉnh thuộc tính**: Chọn node để sửa `Nhãn Node`, `Mô tả / Lệnh cho AI`, `MCP Server`, `Tool ưu tiên (server__tool)`, `File kết quả kỳ vọng`. Bấm ra vùng trống canvas để chỉnh tên Flow, mô tả và checkbox **`Đánh dấu dữ liệu ngoài (Untrusted Guard)`**.
5. **Lưu & Kiểm tra DAG**: Bấm **`Lưu Flow`** — hệ thống kiểm tra đồ thị không chu trình bằng thuật toán **Kahn topological sort** trước khi lưu.
6. **Chạy & Chia sẻ**:
   - Bấm **`Chạy Flow`** (hệ thống tự mở hộp thoại chọn tệp đầu vào nếu Trigger cần file) và tự chuyển sang `Control Board` theo dõi.
   - Dùng **`Export JSON`**, **`Export YAML`** (kèm **`Sao chép / Lưu`** ra tệp) hoặc **`Import`** (dán JSON/YAML) để chia sẻ flow, và **`Khôi phục / Xóa`** để đưa flow mẫu về mặc định hoặc xóa flow tùy chỉnh.

---

### 3.5. Knowledge Base (`Dual-DB Hybrid RAG`, Watch Folders & `.eaa-kb`)

Vào **`Cài đặt → Source of Knowledge`** (`KnowledgePage`) để quản lý kho tri thức nội bộ.

#### Kiến trúc Dual-DB & Hybrid RAG

- Dữ liệu tri thức nằm riêng trong **`eaa_knowledge.db`** (tách biệt hoàn toàn khỏi `eaa_system.db` và hoàn toàn không chứa MCP tool index).
- Tìm kiếm kết hợp **SQLite FTS5 BM25** + **vector embedding 384 chiều (`sqlite-vec`, `local-hash-384`)** và trộn điểm bằng **Reciprocal Rank Fusion (RRF)**.

#### Các bước sử dụng

1. **Thêm `Watch Folder`**:
   - Nhập đường dẫn hoặc bấm **`Chọn thư mục...`**, đặt **`Tên Workspace`** (tùy chọn) → bấm **`+ Thêm Watch Folder`**.
   - **Định dạng hỗ trợ**:
     - Đọc trực tiếp (Native): `.md`, `.markdown`, `.txt`, `.csv`, `.tsv`.
     - Trích xuất cấu trúc bằng **Craft CLI** *(Zero-dependency, không dùng thư viện parser bên thứ ba)*: `.pdf` (`pdfcraft-cli`), `.docx`/`.doc`/`.odt`/`.rtf` (`wordcraft-cli`), `.xlsx` (`gridcraft-cli`), `.pptx`/`.deckcraft` (`deckcraft-cli`).
   - Theo dõi các thẻ thống kê trực tiếp: `Indexed (Đã xong)`, `Indexing (Đang chạy)`, `Pending CLI (Chờ cài App)`, `Failed (Lỗi)` và `Tổng tài liệu (chunks)`.
   - Nếu xuất hiện cảnh báo **`pending_cli`**, hãy vào **Cài đặt → Ứng dụng EAA** để cài đặt Craft App còn thiếu (`WordCraft`, `GridCraft`, `PDFCraft`, `DeckCraft`) — ngay khi cài xong, hàng đợi sẽ tự động tiếp tục lập chỉ mục.
2. **Tìm kiếm kiểm chứng (`Hybrid Search`)**:
   - Nhập câu truy vấn tiếng Việt (mã hợp đồng, điều khoản, số liệu bảng...), chọn phạm vi Workspace và số lượng (`Top 5 / 8 / 12 / 20`) → bấm **`Tìm kiếm`**.
   - Kết quả hiển thị **`Citation Chips`** (bấm để xem đoạn trích & đường dẫn tệp) cùng điểm chi tiết `RRF`, `FTS #...`, `VEC #...` và đường dẫn cấu trúc (`structural_path`).
3. **Nguồn Nghiên cứu Web & Dọn dẹp TTL**:
   - Trong `Copilot Chat`, khi Researcher Agent trả về `ResearchSourceCards`, bạn có thể lưu các trang web quan trọng vào Workspace vĩnh viễn (`kb_save_research_source`). Các nguồn tạm thời nằm trong workspace `ephemeral_research` (có gắn nhãn `Web Research tạm thời (TTL)`).
   - Bấm **`Dọn nguồn web hết hạn`** trên thanh công cụ `Knowledge Base` để xóa các nguồn tạm đã hết hạn TTL (giữ nguyên các nguồn đã lưu vĩnh viễn).
4. **Sao lưu, Xuất, Gộp & Khôi phục DB (`.eaa-kb`)**:
   - **`Backup DB`**: Sao lưu `eaa_knowledge.db` vào `<data_dir>/backups/knowledge/` kèm mã băm `blake3`. Tích chọn **`Compacted`** nếu muốn chạy `VACUUM INTO` để nén gọn dung lượng thay vì Live Online Backup.
   - **`Export All (.eaa-kb)`** / **`Export Workspace (.eaa-kb)`**: Xuất toàn bộ hoặc riêng một workspace ra gói di động `.eaa-kb`.
   - **`Merge .eaa-kb`**: Gộp gói `.eaa-kb` từ đồng nghiệp vào DB hiện tại; tự động chống trùng lặp theo `blake3_hash` và tự tạo pre-merge snapshot an toàn.
   - **`Restore DB`**: Mở hộp thoại xác nhận HITL **`Xác nhận Khôi phục Knowledge DB (.eaa-kb)`** (`OVERWRITE WARNING`) — bạn phải tích ô xác nhận hiểu rõ việc ghi đè `eaa_knowledge.db`, sau đó bấm **`Xác nhận Khôi phục DB`** (hệ thống luôn tạo **Pre-Restore Snapshot** trước khi ghi đè).

---

### 3.6. Phê duyệt HITL, Snapshot Rollback & Checkpoint Resume

EAA bảo vệ dữ liệu và hệ thống của bạn qua 3 lớp an toàn liên hoàn:

#### 1. 3 Cấp độ HITL & 4 Loại Gate

Thiết lập trong **Cài đặt → Chung & LLM → Cấp độ xác nhận người dùng (HITL)**:
- `system_only`: Chỉ hỏi khi chạy lệnh shell/OS/process/registry (`system_command`), checkpoint trung gian, hoặc thao tác ngoại lai khi dữ liệu bị đánh dấu không tin cậy (`tainted`).
- `balanced` *(mặc định khuyên dùng)*: Các công cụ Craft Apps chạy mượt mà kèm Pre-Execution Snapshot; dừng hỏi khi có lệnh hệ thống (`system_command`), gửi mail/tin nhắn/Business MCP (`external_action`), hoặc checkpoint trung gian (`intermediate_checkpoint`).
- `strict`: Hỏi phê duyệt cho cả các thao tác xóa/ghi đè/in ấn trong Craft Apps (`destructive_tool`).

Nếu đầu vào chứa nội dung ngoại lai (như email hoặc kết quả từ Business MCP) có dấu hiệu tấn công chèn lệnh, EAA sẽ gắn huy hiệu đỏ **`PROMPT INJECTION RISK`** để bạn kiểm tra kỹ trước khi duyệt.

#### 2. Phê duyệt hoặc Từ chối & Rollback khi Job tạm dừng (`waiting_approval`)

Khi tác vụ chạm Gate, cửa sổ **`HitlApprovalModal`** tự bật lên (với tiêu đề tương ứng: `Xác nhận kết quả trung gian`, `Cảnh báo lệnh ảnh hưởng hệ thống Local`, `Xác nhận thao tác gửi ra bên ngoài`, hoặc `Human-in-the-Loop Approval Gate`), hiển thị:
- Tên `Tool`, tóm tắt, **`Tool Arguments (JSON)`** (hoặc danh sách `Kết quả trung gian đã hoàn thành` + `Cần bạn xác nhận / lựa chọn` đối với checkpoint).
- **`Pre-Execution Snapshots (N)`**: Danh sách tệp đã chụp trước khi chạy (`EXISTED` / `NEW`, mã băm `blake3`, dung lượng nén zstd).
- Ô nhập **`Reviewer Note (Optional)`** / **`Phản hồi / Chỉ dẫn tiếp theo (Tùy chọn)`**.

Bạn có **3 lựa chọn**:
1. **Phê duyệt & Tiếp tục**: Bấm nút chính theo ngữ cảnh (`Xác nhận & Tiếp tục`, `Phê duyệt chạy lệnh`, `Phê duyệt & Tiếp tục`, hoặc `Approve & Resume`).
2. **`Dismiss (Review Later)`**: Đóng tạm modal để xem thêm nhật ký trên `Copilot Chat` (panel inline Human Gate có nút **`Mở HITL Modal & Snapshots`**, **`Approve & Thực thi`** / **`Xác nhận & Tiếp tục`** / **`Phê duyệt chạy lệnh`**, và **`Từ chối & Rollback`**) hoặc xử lý trên **`Control Board`** (cột `Chờ duyệt` → **`Approve & Thực thi`** / **`Yêu cầu sửa lại (Reject & Rollback)`**).
3. **`Reject & Rollback Snapshot`**: Từ chối hành động và tự động hoàn tác các tệp trong workspace về đúng trạng thái trước khi thực thi.

#### 3. Rollback thủ công sau khi chạy & Checkpoint Resume

- **Rollback bất kỳ lúc nào**: Ngay cả sau khi Job đã hoàn thành (`completed`), bạn vẫn có thể bấm **`Rollback Snapshots (N)`** trên thanh công cụ `Copilot Chat` hoặc **`Hoàn tác toàn bộ (Rollback 1 chạm)`** trong ngăn kéo chi tiết của `Control Board` để khôi phục nguyên trạng tệp.
- **Khôi phục phiên bị gián đoạn (`Checkpoint Resume`)**: Trong `Copilot Chat`, mở cột trái → chuyển sang tab **`Checkpoints`** → chọn phiên bị gián đoạn (hiển thị Step hiện tại, số tool đang dùng và nhãn `Handoff` nếu có) → bấm **`Resume`** để tiếp tục chạy tiếp từ bảng `checkpoints` (view tương thích `task_checkpoints`) trong `eaa_system.db` mà không phải chạy lại từ đầu.

---

## 4. Tham chiếu nhanh CLI `eaa` & Xử lý Sự cố thường gặp

### 4.1. Các lệnh CLI `eaa` cốt lõi

```powershell
# Khởi tạo user-space, cài Craft Apps theo vai trò & kiểm tra cập nhật
eaa init
eaa apps install-role office engineer
eaa apps check-updates
eaa apps update

# Kiểm tra LLM Gateway & đồng bộ / chẩn đoán MCP tools
eaa llm routes --json
eaa llm ping
eaa sync-tools
eaa diagnose-routing "xuất file Excel tổng hợp báo giá" --top-k 10

# Chạy Chat, Flow & Swarm
eaa chat "Dùng WordCraft soạn biên bản họp" --llm gateway
eaa flows list
eaa flows run pdf-grid-word --input samples/quote.pdf.txt --llm scripted
eaa swarm run "Phân tích báo cáo và tổng hợp slide" --max-rework 2
```

### 4.2. Xử lý sự cố thường gặp

| Tình huống | Nguyên nhân & Cách khắc phục |
|---|---|
| **Tài khoản Web hiện `Cần xác nhận lại` hoặc bị lỗi CAPTCHA/401/403** | Bấm **`Mở cửa sổ xác nhận`** trên Attention Banner (hoặc **`Xác minh ngay`** trong `Cài đặt → Tài khoản Web`), giải CAPTCHA / đăng nhập lại trong WebView. Nếu giao diện web mới thay đổi selector, có thể cập nhật `<data_dir>/web_adapters.toml` mà không cần cài lại app (khởi động lại EAA nếu sửa lúc app đang chạy). |
| **Muốn đăng nhập lại tài khoản Web khác (đổi tài khoản ChatGPT/Claude/Gemini)** | Lưu ý bấm nút `X` trên cửa sổ WebView chỉ ẩn cửa sổ để giữ phiên ấm. Hãy vào **Cài đặt → Chung & LLM → Tài khoản Web** và bấm **`Đăng xuất`** để xóa sạch `web_profiles/<provider>/`, sau đó bấm **`Đăng nhập`** lại. |
| **Tài liệu Word/PDF/Excel trong Knowledge Base bị kẹt ở `Pending CLI`** | Ứng dụng Craft CLI tương ứng (`wordcraft-cli`, `pdfcraft-cli`, `gridcraft-cli`, `deckcraft-cli`) chưa được cài. Mở **Cài đặt → Ứng dụng EAA**, bấm **`Cài bản mới nhất`** (hoặc **`Chọn file .exe`**), hệ thống sẽ tự động tiếp tục lập chỉ mục hàng đợi. |
| **Cảnh báo `⚠️ Chưa có Vision Model`** | Mở **Cài đặt → Chung & LLM**, thêm Slot 2 với role `vision` (vd `gemma4:31b`), tích `Hỗ trợ Vision / đọc ảnh (supportsVision)` hoặc chọn ở mục `Vision Model dự phòng / đồng bộ`, rồi bấm **`Lưu cài đặt`**. |
| **App không mở được trên Linux AppImage** | Kiểm tra đã cài `libwebkit2gtk-4.1-0` (hoặc `libwebkit2gtk-4.1-dev`) trên hệ thống và đã cấp quyền thực thi `chmod +x Enterprise-AI-Agent*.AppImage`. |
| **Business MCP báo lỗi xác thực hoặc không thấy tool** | Vào **Cài đặt → Business MCPs**, nhập lại API Key / Token vào OS Keychain, kiểm tra đúng Transport (`streamable_http` / `sse` / `stdio`), bấm **`Kiểm tra & Quét Tools`**, sau đó vào **`RightInspectorPane`** bấm **`Sync Tools`**. |
