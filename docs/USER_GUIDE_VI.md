# Hướng dẫn Sử dụng Toàn diện — Enterprise AI Agent (EAA v0.4.14 / Release v0.4.17)

**Enterprise AI Agent (EAA)** — phiên bản cơ sở **`0.4.14`**, bản phát hành GitHub Releases mới nhất hiện tại **`v0.4.17`** (`apps/enterprise-desktop` + `crates/*`) — là nền tảng điều phối AI doanh nghiệp đa nền tảng (Windows, macOS, Linux) được xây dựng bằng **Rust + Tauri v2 + React (TypeScript)**.

EAA chạy hoàn toàn trong **user-space** (không yêu cầu quyền Administrator/Root), cho phép bạn chỉ cài đặt duy nhất một phần mềm nhưng tự động sở hữu hệ sinh thái **24 Craft Apps / ArtCraft Suite**, kết nối **Business MCPs** (ERP/CRM/Jira), **Visual Flow Designer (8 mẫu tích hợp)**, **Knowledge Base (Dual-DB Hybrid RAG)**, **11 Kỹ năng (`SKILL.md`)**, **15 Quy tắc Agent**, **Research Agent đa tầng**, **Multi-Agent Swarm** và cơ chế an toàn **HITL / Snapshot Rollback (`blake3`) / Checkpoint Resume / Security Sandbox / ACEF v2.0**.

Bạn có thể kết nối linh hoạt giữa **Tài khoản Web ($0 phí API)** (ChatGPT, Claude, Gemini qua WebView cô lập), **API Key đám mây** (Ollama Cloud, OpenAI, Anthropic, Google Gemini) và **Mô hình Cục bộ** (Ollama Local / Local Bridge) thông qua **LLM Gateway** có Fallback Chain & Circuit Breaker thông minh.

> **Tài liệu liên quan trong repository:**
> - Tổng quan dự án & phát hành: [`README.md`](../README.md)
> - Cổng kiểm định chất lượng 2 giai đoạn **ACEF v2.0**: [`docs/ACEF_V2_GATEKEEPER.md`](ACEF_V2_GATEKEEPER.md)
> - Hướng dẫn kỹ thuật **FilmCraft & EffectCraft**: [`docs/filmcraft_effectcraft_guide.md`](filmcraft_effectcraft_guide.md)
> - Báo cáo kiểm toán toàn diện CLI & MCP: [`docs/craft_cli_audit.md`](craft_cli_audit.md)

---

## Mục lục

- [1. Cài đặt & Thư mục User-Space](#1-cài-đặt--thư-mục-user-space)
  - [1.1. Tải và cài đặt gói phát hành sẵn (Không cần Admin)](#11-tải-và-cài-đặt-gói-phát-hành-sẵn-không-cần-admin)
  - [1.2. Tự động cập nhật ứng dụng EAA (Self-Updater)](#12-tự-động-cập-nhật-ứng-dụng-eaa-self-updater)
  - [1.3. Tự biên dịch từ mã nguồn (Tùy chọn)](#13-tự-biên-dịch-từ-mã-nguồn-tùy-chọn)
  - [1.4. Cấu trúc thư mục dữ liệu User-Space](#14-cấu-trúc-thư-mục-dữ-liệu-user-space)
- [2. Thiết lập lần đầu với Setup Wizard 4 bước](#2-thiết-lập-lần-đầu-với-setup-wizard-4-bước)
  - [2.1. Bước 1 — Chọn vai trò](#21-bước-1--chọn-vai-trò)
  - [2.2. Bước 2 — Craft Apps](#22-bước-2--craft-apps)
  - [2.3. Bước 3 — Kết nối AI (LLM)](#23-bước-3--kết-nối-ai-llm)
  - [2.4. Bước 4 — Tri thức nội bộ](#24-bước-4--tri-thức-nội-bộ)
- [3. Tổng quan Giao diện chính, Điều hướng & Phím tắt](#3-tổng-quan-giao-diện-chính-điều-hướng--phím-tắt)
  - [3.1. Bố cục chính & Thanh điều hướng (Sidebar)](#31-bố-cục-chính--thanh-điều-hướng-sidebar)
  - [3.2. Copilot Chat, Top Toolbar, Execution Plan & Citation Chips](#32-copilot-chat-top-toolbar-execution-plan--citation-chips)
  - [3.3. Artifact Preview & Xuất Word (.docx)](#33-artifact-preview--xuất-word-docx)
  - [3.4. Right Inspector Pane (MCP Index, Chẩn đoán Routing & `.eaa-opt`)](#34-right-inspector-pane-mcp-index-chẩn-đoán-routing--eaa-opt)
  - [3.5. Control Board (Bảng Kanban & Sơ đồ Swarm Multi-Agent)](#35-control-board-bảng-kanban--sơ-đồ-swarm-multi-agent)
  - [3.6. Bảng phím tắt & 8 tab trong Cài đặt (`SettingsHub`)](#36-bảng-phím-tắt--8-tab-trong-cài-đặt-settingshub)
- [4. Cấu hình LLM & Kết nối AI toàn diện](#4-cấu-hình-llm--kết-nối-ai-toàn-diện)
  - [4.1. 9 chế độ LLM, Đa Model & `LocalReadinessCard`](#41-9-chế-độ-llm-đa-model--localreadinesscard)
  - [4.2. Sub-tab `API Keys` & `Local (Ollama)`](#42-sub-tab-api-keys--local-ollama)
  - [4.3. Sub-tab `Tài khoản Web (Không cần API Key)` — $0 phí API](#43-sub-tab-tài-khoản-web-không-cần-api-key--0-phí-api)
  - [4.4. Grouped Model Selector, Fallback Chain & Circuit Breaker](#44-grouped-model-selector-fallback-chain--circuit-breaker)
  - [4.5. Attention Banner, Telemetry & Local / Hybrid Debug](#45-attention-banner-telemetry--local--hybrid-debug)
- [5. Hệ sinh thái 24 Craft Apps & ArtCraft Suite](#5-hệ-sinh-thái-24-craft-apps--artcraft-suite)
  - [5.1. Danh sách đầy đủ 24 ứng dụng tích hợp](#51-danh-sách-đầy-đủ-24-ứng-dụng-tích-hợp)
  - [5.2. 4 gói vai trò & huy hiệu `CAD/Media · Timeout 120s`](#52-4-gói-vai-trò--huy-hiệu-cadmedia--timeout-120s)
  - [5.3. Cài đặt 1-click, `Cập nhật tất cả`, fallback `.exe` & Manifest nội bộ](#53-cài-đặt-1-click-cập-nhật-tất-cả-fallback-exe--manifest-nội-bộ)
- [6. Hướng dẫn Chi tiết Từng Tính năng](#6-hướng-dẫn-chi-tiết-từng-tính-năng)
  - [6.1. Copilot Chat, Multi-Agent Swarm (`SwarmChatInlinePanel` & Control Board) & `SkillImproverChatCard`](#61-copilot-chat-multi-agent-swarm-swarmchatinlinepanel--control-board--skillimproverchatcard)
  - [6.2. Business MCPs (Streamable HTTP / SSE / stdio & OAuth 2.0 PKCE)](#62-business-mcps-streamable-http--sse--stdio--oauth-20-pkce)
  - [6.3. Visual Flow Designer & 8 Flow mẫu tích hợp](#63-visual-flow-designer--8-flow-mẫu-tích-hợp)
  - [6.4. Source of Knowledge / Knowledge Base (Dual-DB Hybrid RAG & `.eaa-kb`)](#64-source-of-knowledge--knowledge-base-dual-db-hybrid-rag--eaa-kb)
  - [6.5. Kỹ năng (`Skills` — 11 `SKILL.md` tích hợp & ghi đè `model:`)](#65-kỹ-năng-skills--11-skillmd-tích-hợp--ghi-đè-model)
  - [6.6. Quy tắc Agent (15 quy tắc mặc định theo phạm vi ứng dụng)](#66-quy-tắc-agent-15-quy-tắc-mặc-định-theo-phạm-vi-ứng-dụng)
  - [6.7. Tìm kiếm Web chuyên sâu (Research Agent đa tầng & 6 providers)](#67-tìm-kiếm-web-chuyên-sâu-research-agent-đa-tầng--6-providers)
  - [6.8. An toàn dữ liệu: HITL, Snapshot Rollback (`blake3`), Checkpoint Resume, Security Sandbox & ACEF v2.0](#68-an-toàn-dữ-liệu-hitl-snapshot-rollback-blake3-checkpoint-resume-security-sandbox--acef-v20)
- [7. Tham chiếu nhanh CLI `eaa` & Xử lý sự cố thường gặp (FAQ)](#7-tham-chiếu-nhanh-cli-eaa--xử-lý-sự-cố-thường-gặp-faq)
  - [7.1. Bảng tham chiếu đầy đủ lệnh CLI `eaa`](#71-bảng-tham-chiếu-đầy-đủ-lệnh-cli-eaa)
  - [7.2. Xử lý sự cố thường gặp (FAQ)](#72-xử-lý-sự-cố-thường-gặp-faq)

---

## 1. Cài đặt & Thư mục User-Space

### 1.1. Tải và cài đặt gói phát hành sẵn (Không cần Admin)

EAA Desktop (mã cơ sở **`0.4.14`**, bản phát hành GitHub Releases mới nhất **`v0.4.17`**, bundle identifier: `vn.enterpriseaiagent.desktop`) được đóng gói tự động qua GitHub Actions (`.github/workflows/desktop-release.yml`) cho 3 hệ điều hành. Mọi bộ cài đều kèm tệp **`checksums-sha256.txt`** và binary dòng lệnh độc lập **`eaa`** (`eaa.exe`, `eaa-macos-arm64`, `eaa-linux-x86_64`).

| Hệ điều hành | Gói phát hành | Engine WebView | Ghi chú cài đặt |
|---|---|---|---|
| **Windows (x64)** | Bộ cài NSIS `*.exe` (`--bundles nsis`) | Microsoft Edge **WebView2 Runtime** (có sẵn trên Windows 10/11) | Cài đặt ở chế độ `currentUser` — cài thẳng vào thư mục người dùng, **không hỏi quyền Administrator**. |
| **macOS** | Ảnh đĩa `*.dmg` (`--bundles dmg`) | **WKWebView** gốc của macOS | Mở `.dmg` và kéo **Enterprise AI Agent** vào `Applications` (hoặc `~/Applications`). |
| **Linux (x64)** | Gói thực thi `*.AppImage` (`--bundles appimage`) | **WebKitGTK 4.1** | Cấp quyền thực thi (`chmod +x *.AppImage`) rồi chạy. Cần có `libwebkit2gtk-4.1-0` (Ubuntu/Debian: `sudo apt-get install -y libwebkit2gtk-4.1-0`). |

#### Kiểm chứng toàn vẹn SHA-256 trước khi cài (khuyên dùng)

So sánh mã băm SHA-256 của tệp tải về với giá trị trong `checksums-sha256.txt`:

```powershell
# Windows (PowerShell)
Get-FileHash .\Enterprise-AI-Agent_*.exe -Algorithm SHA256
```

```bash
# macOS / Linux
sha256sum -c checksums-sha256.txt --ignore-missing
```

*(Ngoài ra, khi EAA tải các Craft Apps hoặc bản cập nhật tự động, ứng dụng luôn tự động kiểm chứng mã băm **SHA-256** trước khi giải nén hoặc cài đặt.)*

---

### 1.2. Tự động cập nhật ứng dụng EAA (Self-Updater)

Từ phiên bản `0.4.14+`, EAA tích hợp sẵn trình tự cập nhật (**`EaaUpdateNotice.tsx`** và khối **`Cập nhật ứng dụng EAA`** trong **Cài đặt → Chung & LLM**):

1. Khi có bản phát hành mới trên GitHub Releases, **chấm xanh/cam `Mới`** sẽ xuất hiện ngay cạnh mục **`Cài đặt`** trên Sidebar kèm banner thông báo phiên bản mới.
2. Vào **Cài đặt → Chung & LLM → `Cập nhật ứng dụng EAA`**, bạn có các nút điều khiển:
   - **`Kiểm tra cập nhật ngay`**: Chủ động kiểm tra phiên bản mới nhất.
   - **`Tải & Cập nhật`**: Tải gói cài đặt mới về và xác minh chữ ký/SHA-256.
   - **`Cài đặt & Khởi động lại`**: Áp dụng bản cập nhật và mở lại EAA tự động.
3. Hai tùy chọn tự động hóa:
   - **`Tự động kiểm tra cập nhật khi khởi động & định kỳ`**
   - **`Tự động tải sẵn bản cập nhật mới`**

---

### 1.3. Tự biên dịch từ mã nguồn (Tùy chọn)

Nếu bạn muốn build trực tiếp từ repository (yêu cầu Rust toolchain hỗ trợ edition `2024`, Node.js `22+`; trên Linux cần thêm `libwebkit2gtk-4.1-dev libappindicator3-dev librsvg2-dev patchelf libdbus-1-dev pkg-config`):

```powershell
# 1. Cài dependencies và build frontend
cd apps/enterprise-desktop
npm ci
npm run build

# 2. Đóng gói Desktop bundle cho hệ điều hành hiện tại
npm run tauri -- build

# 3. (Tùy chọn) Biên dịch CLI `eaa` từ thư mục gốc repository
cargo build --release -p agent-cli
```

---

### 1.4. Cấu trúc thư mục dữ liệu User-Space

Mọi cấu hình, database, phiên WebView cô lập, chỉ mục công cụ, bản chụp rollback và tệp kết quả đều được lưu gọn trong thư mục người dùng (`ProjectDirs::from("", "", "EnterpriseAIAgent")`):

- **Windows:** `%LOCALAPPDATA%\EnterpriseAIAgent\data`
- **macOS:** `~/Library/Application Support/EnterpriseAIAgent`
- **Linux:** `~/.local/share/enterpriseaiagent`

*(Khi dùng CLI `eaa`, bạn có thể trỏ sang thư mục khác bằng cờ `--data-dir <PATH>`.)*

| Tệp / Thư mục | Vai trò |
|---|---|
| `config.toml` | Cấu hình trung tâm: `[llm]`, `[[llm.models]]`, `[gateway]`, `[harness]`, `[policy]` / HITL, `[mail]`, `[craft]`, `[mcp.servers]`, `[oauth]`. |
| `eaa_system.db` | SQLite chế độ WAL (`foreign_keys=ON`, `busy_timeout=5000`) lưu trạng thái vận hành: `jobs`, `job_steps`, `approvals`, `snapshots`, `tasks`, `mail_seen`, `swarm_runs`, `swarm_agents`, `swarm_messages`, `skill_proposals`, `chat_sessions`, `chat_logs`, `checkpoints` *(cùng view tương thích `task_checkpoints`)*, `routing_proposals`, `installed_apps`, `research_providers`, **`web_provider_accounts`** và bảng telemetry/introspection (`command_index`, `mcp_tools`, `tool_embeddings`, `routing_telemetry`). |
| `eaa_knowledge.db` | SQLite **tách biệt hoàn toàn (Dual-DB)** chỉ lưu dữ liệu tri thức: `kb_meta`, `workspaces`, `documents`, `document_chunks`, `chunks_fts`, `chunks_vec`, `indexing_queue` *(không chứa bảng MCP tool index nào)*. |
| `tools_index.bin` (và `subtools/` / `subtools_index.bin`) | Chỉ mục nhị phân `bincode` (`EAATIDX\0`) cho Dynamic MCP Tool Routing — tách biệt ngoài SQLite. |
| `routing_cache.bin` | Cache ngữ nghĩa `bincode` (`EAARTC\0\0`) giúp định tuyến tức thì các yêu cầu lặp lại. |
| `tool_overrides.toml` | Quy tắc tinh chỉnh mô tả/thẻ/domain công cụ sau khi người dùng duyệt tối ưu tự học. |
| `overrides_history/` | Lưu các snapshot theo mốc thời gian (`<epoch_ms_16>_<seq_06>/`) để hoàn tác (`Undo Last Optimization`). |
| `web_profiles/{chatgpt,claude,gemini}/` | Thư mục `data_directory` WebView cô lập cho từng tài khoản Web (chỉ lưu cookie/session cục bộ trên máy). |
| `web_adapters.toml` | Tệp tùy chọn ghi đè CSS selector & URL pattern cho `WebAccountProvider` mà không cần biên dịch lại app (tải động & cache qua `OnceLock`; khởi động lại EAA sau khi sửa). |
| `snapshots/` | Bản chụp tệp trước khi sửa bằng hàm băm **`blake3`** + nén **`zstd`** phục vụ Rollback. |
| `apps/`, `workspaces/`, `flows/`, `skills/`, `traces/`, `backups/knowledge/` | Craft Apps đã cài (`apps/<app>/<version>/`), workspace đầu ra, flow tùy chỉnh, tệp `SKILL.md`, log JSONL và bản sao lưu tri thức `.eaa-kb`. |

---

## 2. Thiết lập lần đầu với Setup Wizard 4 bước

Ngay lần đầu mở Enterprise AI Agent, màn hình **`Chào mừng đến với Enterprise AI Agent`** (`SetupWizard.tsx`) sẽ dẫn dắt bạn qua **4 bước theo đúng thứ tự thực tế**:

1. **`1. Chọn vai trò`**
2. **`2. Craft Apps`**
3. **`3. Kết nối AI (LLM)`**
4. **`4. Tri thức nội bộ`**

### 2.1. Bước 1 — Chọn vai trò

Tích chọn một hoặc nhiều vai trò công việc phù hợp (có thể bật/tắt lại sau trong **Cài đặt → Chung & LLM → Vai trò hoạt động**):

| Mã vai trò | Tên hiển thị | Craft Apps đi kèm | Flow mẫu kích hoạt | Bộ tri thức mẫu (KB) |
|---|---|---|---|---|
| `office` | **Văn phòng / Hành chính / Tài chính** | `word`, `grid`, `deck`, `pdf`, `mail`, `note` | `pdf-grid-word`, `mail-triage` | `sop_quote.md`, `quy_trinh_xu_ly_email.md`, `ma_tran_phan_cong.md` |
| `engineer` | **Kỹ sư thiết kế (CAD / 3D)** | `cad`, `solid`, `pdf`, `grid`, `word`, `mail` | `cad-qto`, `pdf-grid-word` | `tieu_chuan_ban_ve.md`, `don_gia_vat_tu.md`, `quy_trinh_kiem_tra_ban_ve.md` |
| `designer` | **Designer / Media / Marketing** | `photo`, `vector`, `fig`, `film`, `effect`, `deck`, `mail` | `media-brief-review` | `brand_guideline.md`, `quy_trinh_duyet_thiet_ke.md`, `quy_chuan_phu_de_video.md` |
| `manager` | **Quản lý / Điều phối** | `mail`, `word`, `grid`, `pdf` | `mail-triage`, `pdf-grid-word` | `ma_tran_phan_cong.md`, `quy_trinh_xu_ly_email.md`, `sop_quote.md` |

![Setup Wizard Bước 1: Chọn vai trò công việc (office, engineer, designer, manager)](images/01-setup-wizard-step1-welcome-roles.png)

Bấm **`Tiếp tục →`** để chuyển sang bước cài đặt ứng dụng.

---

### 2.2. Bước 2 — Craft Apps

EAA tự động kiểm tra, tải và kích hoạt các ứng dụng Craft Apps tương ứng với vai trò đã chọn (tự phân giải theo thứ tự: **Fork cá nhân `cuongdm75/*` → Upstream chính thức → Manifest tĩnh**, kiểm chứng **SHA-256**).

- Các ứng dụng CAD và Media nặng (`cad`, `solid`, `photo`, `vector`, `fig`, `film`, `effect`) hiển thị huy hiệu **`CAD/Media · Timeout 120s`**.
- Nếu một ứng dụng chưa tải tự động được hoặc bạn đã có sẵn bản tự build trên máy, bấm **`Chọn .exe...`** ngay trên dòng ứng dụng đó để gắn file thực thi cục bộ.

![Setup Wizard Bước 2: Kiểm tra và kích hoạt Craft Apps theo vai trò, kèm badge CAD/Media Timeout 120s](images/02-setup-wizard-step2-craft-apps.png)

Bấm **`Tiếp tục →`** khi các ứng dụng cần thiết đã sẵn sàng.

---

### 2.3. Bước 3 — Kết nối AI (LLM)

Ở bước này, giao diện hiển thị ngay thẻ **`LocalReadinessCard` (`Sẵn sàng chạy Local & Gợi ý Phần cứng`)** tự nhận diện CPU, RAM, GPU/VRAM, trạng thái Ollama Local trên máy và dòng ghi chú reassurance: *`Web LLM ($0) hoạt động bình thường, không cần cài Ollama.`*

Dropdown **`Chế độ`** cung cấp đầy đủ **9 chế độ LLM**:

| Giá trị `Chế độ` | Mô tả | Model mặc định |
|---|---|---|
| `ollama_cloud` | **Ollama Cloud (Khuyên dùng — mặc định)** (`https://ollama.com`) | `gpt-oss:120b` |
| `ollama_local` | **Local Ollama (Chạy cục bộ)** (`http://localhost:11434`) | `llama3.2` |
| `chatgpt_web` | **ChatGPT Web ($0 phí API)** | `web/chatgpt-default` |
| `claude_web` | **Claude Web ($0 phí API)** | `web/claude-default` |
| `gemini_web` | **Gemini Web ($0 phí API)** | `web/gemini-default` |
| `openai` | **OpenAI / Compatible API** | `gpt-4o-mini` |
| `anthropic` | **Anthropic (Claude) API** | `claude-sonnet-4-20250514` |
| `gemini` | **Google Gemini API** | `gemini-2.5-flash` |
| `scripted` | **Scripted (Chạy thử Offline không cần API Key)** | `scripted-m1` |

![Setup Wizard Bước 3: Kết nối AI (LLM) với LocalReadinessCard và 9 chế độ LLM](images/03-setup-wizard-step3-llm.png)

- Nếu chọn nhà cung cấp API Key, nhập key để lưu bảo mật vào **OS Keychain** (hoặc để trống nếu đã cấu hình biến môi trường).
- Bấm **`Kiểm tra kết nối`** để xác minh ping thành công trước khi sang bước tiếp theo.
- *(Mẹo: Nếu muốn dùng **Tài khoản Web ($0)**, bạn có thể hoàn tất Wizard rồi đăng nhập trực tiếp tại **Cài đặt → Chung & LLM → sub-tab `Tài khoản Web (Không cần API Key)`**, xem [mục 4.3](#43-sub-tab-tài-khoản-web-không-cần-api-key--0-phí-api).)*

---

### 2.4. Bước 4 — Tri thức nội bộ

Bấm **`Chọn thư mục...`** để trỏ tới thư mục chứa SOP, quy trình, bảng đơn giá hoặc tài liệu chuẩn nội bộ (`.md`, `.txt`, `.csv`, `.tsv`, `.pdf`, `.docx`, `.xlsx`, `.pptx`...). Bạn cũng có thể để trống và bổ sung sau trong **Cài đặt → Source of Knowledge**.

![Setup Wizard Bước 4: Gắn thư mục Tri thức nội bộ (Source of Knowledge) và hoàn tất cài đặt](images/04-setup-wizard-step4-knowledge.png)

Bấm **`Hoàn tất cài đặt`** để vào không gian làm việc chính (**Copilot Chat**).

---

## 3. Tổng quan Giao diện chính, Điều hướng & Phím tắt

### 3.1. Bố cục chính & Thanh điều hướng (Sidebar)

Cửa sổ Desktop duy trì kích thước tối thiểu **`1024×680`** (đồng bộ cả ở `tauri.conf.json` và runtime Rust) để đảm bảo hiển thị trọn vẹn bố cục 3 cột.

**Sidebar** (thu/mở bằng nút góc trên hoặc phím tắt **`Ctrl+B`** / **`Cmd+B`**) gồm 3 khu vực:
- **`Không gian làm việc`**:
  - **`Copilot Chat`**: Giao diện hội thoại, điều phối công cụ, xem tiến độ & phê duyệt.
  - **`Control Board`** (`Dashboard`): Giám sát công việc qua **`Bảng Kanban`** và **`Sơ đồ Swarm Multi-Agent`**.
- **`Ứng dụng`**: Hiển thị các Craft Apps ở trạng thái `Ready`/`Running` để bấm mở thẳng GUI. Bấm **`+`** hoặc **`+ Cài ứng dụng EAA`** để mở tab `Ứng dụng EAA`.
- **Khu vực chân Sidebar**:
  - **`Lệnh nhanh`** (`Ctrl+K` / `Ctrl+Space`): Mở Command Palette gửi lệnh nhanh vào Copilot Chat.
  - **`Cài đặt`**: Mở `SettingsHub` *(hiển thị chấm **`Mới`** khi có bản cập nhật EAA)*.
  - **Model Pill**: Hiển thị model/route LLM đang hoạt động.

---

### 3.2. Copilot Chat, Top Toolbar, Execution Plan & Citation Chips

Giao diện **`Copilot Chat`** gồm 3 cột:
- **Cột trái (`Sessions` & `Checkpoints`)**:
  - **`+ Hội thoại mới`**: Khởi tạo phiên chat mới.
  - Tab **`Sessions (N)`**: Có ô `Tìm cuộc hội thoại...`, thao tác **`Đổi tên`** và **`Xóa`**.
  - Tab **`Checkpoints (N)`**: Hiển thị các phiên có điểm lưu checkpoint bị gián đoạn kèm nút **`Resume`**.
- **Cột giữa (Khung làm việc chính)**:
  - **Top Toolbar**: gồm **`Rollback Snapshots (N)`**, **`Artifacts (N)`**, **`Workspace...`** (đổi thư mục đích), **`Đính kèm...`** (chọn tệp đầu vào), **`↻ Thử lại`** (hiện khi lỗi), **`Lưu Flow`** (hiện khi hoàn thành để chuyển chuỗi bước thành Visual Flow), và nút thu/mở **`Inspector ‹` / `Inspector ›`**.
  - **`ExecutionPlanTracker`**: Thanh trạng thái gọn hiển thị `Đang chạy: <tool>`, nút **`Nhật ký (N) ▾`** / **`Ẩn nhật ký ▴`**, cùng các badge **`N/M bước`**, **`N tool calls`**, **`Handoff`**, **`N temp`**.
  - **`CitationChips`**: Chip trích dẫn tương tác theo loại nguồn (`Web`, `WordCraft`, `GridCraft`, `PDFCraft`, `DeckCraft`, `Markdown`, `Text`), bấm vào để xem đoạn trích, điểm **`RRF`**, nút **`Mở liên kết ↗`** / **`Mở tệp ↗`** / **`Mở thư mục`**.
  - **Composer**: Chứa nút **ModelSelector** gọn (hiện badge `Gói Web • $0` hoặc `Circuit Open`), nút bật **`Swarm (Đa Agent)`**, **`⤢ Mở rộng` / `⤡ Thu gọn`** ô nhập liệu, và nút **`Gửi` / `Chạy Swarm`**.
- **Cột phải (`RightInspectorPane`)**: Tự động chuyển sang dạng drawer trượt ở độ rộng màn hình **`≤1180px`**.

![Tổng quan Copilot Chat: Execution Plan, bảng kết quả, CitationChips, Artifacts và RightInspectorPane](images/05-copilot-chat-overview.png)

---

### 3.3. Artifact Preview & Xuất Word (.docx)

Khi Agent tạo ra tệp kết quả (báo cáo, bảng tính, slide, SVG, phụ đề SRT...), dải **`Artifacts (N)`** và **`ArtifactPreviewPanel`** cho phép xem và xử lý ngay trong ứng dụng:
- Hai chế độ hiển thị: **`bubble`** (bong bóng nổi xem nhanh) và **`drawer`** (ngăn kéo rộng).
- Nút **`Xuất Word (.docx)`** *(mới cho artifact định dạng Markdown)*: Chuyển nhanh nội dung Markdown sang tài liệu Word `.docx` chuẩn trình bày doanh nghiệp.
- Nút **`Mở bằng <App>`** (mở bằng ứng dụng ArtCraft tương ứng), **`Thư mục`**, chuyển đổi **`Xem trực quan` / `Xem mã nguồn`**, và **`Sao chép nội dung`**.
- Thanh chỉnh sửa nhanh ở đáy panel: **`Chỉnh sửa tiếp artifact này với EAA`** / **`Sửa với EAA`**.

---

### 3.4. Right Inspector Pane (MCP Index, Chẩn đoán Routing & `.eaa-opt`)

Cột phải **`RightInspectorPane`** gồm **3 thẻ quản trị thời gian thực**:
1. **`MCP Apps & Tool Index`**:
   - Nút **`Sync Tools`**: Quét lại toàn bộ MCP tools và ghi ra chỉ mục nhị phân **`tools_index.bin`** + **`routing_cache.bin`** (gắn nhãn **`Zero-SQLite Index`**).
   - Khối **`MCP Processes (N)`**: Xem PID, trạng thái (`alive`, `idle`, `stopped`, `disabled`), RAM (MB), số lần restart và số tool của từng server.
   - **`Tool Filter (N)`** (lọc theo domain/từ khóa) và **`Diagnose Routing`** (nhập thử câu lệnh rồi bấm **`Test Route`** để xem độ trễ µs, điểm `semantic` + `keyword` + `domain_bonus` và cảnh báo trùng domain `overlap_warnings`).
2. **`LLM Gateway & Telemetry`**:
   - Quản lý **`Fallback Chain:`** nhanh (thêm/xóa qua `+ Thêm model dự phòng (Web / API / Ollama)...`).
   - Khối **`Local / Hybrid Debug`** hiển thị `Effective:`, `Fallback:`, `Prefix/Ctx:` (`Prefix ổn định` hoặc `compact X%`).
3. **`Learned Optimizations`**:
   - Duyệt đề xuất tối ưu định tuyến tự học (`Approve` / `Dismiss`) và hoàn tác bất kỳ lúc nào với **`Undo Last Optimization`**.
   - Chia sẻ gói cấu hình tối ưu **`.eaa-opt`**: bấm **`Export Pack`** (`Save .eaa-opt Pack…`) hoặc **`Import Pack`** (`SHA-256 Verified`, chế độ `Merge (Recommended)` / `Replace All`, **`Apply Pack`**) — tuyệt đối không chứa API Key hay dữ liệu workspace.

---

### 3.5. Control Board (Bảng Kanban & Sơ đồ Swarm Multi-Agent)

Truy cập **`Control Board`** trên Sidebar để mở trung tâm **`Control Board — Giám sát & Duyệt công việc`**, gồm **2 tab**:

#### Tab 1: `Bảng Kanban`
- **Thanh công cụ chạy nhanh**: **`Chạy Luồng 1 (PDF→Grid→Word)`**, **`Chạy CAD QTO`**, **`Chạy Media Brief`**, dropdown chọn flow + **`Chạy Flow đã chọn`**, **`Kiểm tra thư mới`** (MailCraft) và **`Làm mới`**.
- **Thanh thống kê**: `Tổng công việc`, `Đang hoạt động`, bộ lọc (`Tất cả trạng thái`, `Đang hoạt động`, `Chờ duyệt`, `Lỗi`), lượng token **`Input`**, **`Output`**, **`🪙 Tổng Token`** và chi phí ước tính.
- **5 cột trạng thái**: **`Đang chờ`**, **`AI đang chạy`**, **`Chờ duyệt`**, **`Đã giao việc`**, **`Hoàn thành / Lỗi`**.
- Bấm vào bất kỳ Job card nào để mở ngăn kéo chi tiết: xem token theo từng agent, ảnh preview của `VisualVerifier`, điều khiển **`Tạm dừng (Pause)`**, **`Tiếp tục (Resume)`**, **`Hủy công việc (Cancel)`**, **`Thử lại (Retry)`**, **`Hoàn tác toàn bộ (Rollback 1 chạm)`**, hoặc nhập tên người phụ trách rồi bấm **`Giao cho nhân sự`**.

![Control Board — Bảng Kanban 5 cột với thống kê token và cảnh báo Prompt Injection](images/08-control-board-kanban.png)

#### Tab 2: `Sơ đồ Swarm Multi-Agent`
- Các nút điều khiển: **`+ Chạy Swarm mới`**, **`Hủy Swarm`**, tùy chọn **`Tự động áp dụng cải tiến Skill`**.
- Sơ đồ DAG trực quan hiển thị `orchestrator` → các đợt Worker song song (Wave 1, Wave 2...) có badge model trên từng node → Evaluator (kèm nhãn vòng lặp **`Làm lại (Vòng N)`** nếu cần sửa) → Skill-Improver.
- **Bảng kiểm tra 5 tab ở cạnh dưới**: **`Bảng tin Swarm`**, **`Kết quả & Artifacts`**, **`Đánh giá & Sửa lại`**, **`Cải tiến Skill`** (có badge số đề xuất mới), và **`Token theo Agent`**.

![Control Board — Sơ đồ Swarm Multi-Agent với DAG song song và 5 tab kiểm tra chi tiết](images/09-control-board-swarm.png)

---

### 3.6. Bảng phím tắt & 8 tab trong Cài đặt (`SettingsHub`)

#### Phím tắt toàn cục & cục bộ

| Phím tắt | Tác dụng |
|---|---|
| **`Ctrl+K`** / **`Cmd+K`** hoặc **`Ctrl+Space`** | Mở **Command Palette** (`Lệnh nhanh` — `Enter` để chạy, `Esc` để đóng) |
| **`Ctrl+B`** / **`Cmd+B`** | Thu gọn / mở rộng thanh **Sidebar** |
| **`Enter`** / **`Shift+Enter`** | Gửi tin nhắn / xuống dòng trong **Copilot Chat** |
| **`Esc`** | Đóng modal, menu thả xuống, popover hoặc hủy chế độ đổi tên |
| **`Delete`** / **`Backspace`** | Xóa liên kết (edge) đang chọn trong **Visual Flow Designer** |

#### 8 tab trong `Cài đặt & Quản trị Hệ thống` (`SettingsHub.tsx`)

*(Nếu bạn sửa đổi dữ liệu chưa lưu ở bất kỳ tab nào rồi chuyển tab, EAA sẽ hiện hộp thoại cảnh báo tránh mất thay đổi.)*

1. **`Chung & LLM`** *(gồm 3 sub-tab nguồn AI: `API Keys`, `Local (Ollama)`, và **`Tài khoản Web (Không cần API Key)`**)*
2. **`Flow Designer`**
3. **`Source of Knowledge`**
4. **`Tìm kiếm Web`**
5. **`Quy tắc Agent`**
6. **`Kỹ năng (Skills)`**
7. **`Business MCPs`**
8. **`Ứng dụng EAA`**

> **Lưu ý:** **`Tài khoản Web (Không cần API Key)`** **không** phải là tab cấp cao riêng trong Sidebar của Cài đặt — nó nằm ở dạng **sub-tab bên trong `Chung & LLM`**.

---

## 4. Cấu hình LLM & Kết nối AI toàn diện

Vào **Cài đặt → Chung & LLM** để thiết lập đầy đủ nguồn AI, Telemetry, Fallback Chain, cập nhật EAA và chính sách hệ thống.

![Cài đặt Chung & LLM với LocalReadinessCard và LLM Gateway & Telemetry](images/10-settings-llm-general.png)

### 4.1. 9 chế độ LLM, Đa Model & `LocalReadinessCard`

Thẻ **`LocalReadinessCard`** ở đầu trang tự động quét phần cứng (CPU, RAM, GPU/VRAM) và tình trạng dịch vụ Ollama cục bộ, đồng thời đưa ra gợi ý mô hình tối ưu cho máy của bạn.

Danh sách **9 chế độ LLM** hỗ trợ xuyên suốt từ Setup Wizard tới LLM Gateway:
- **Đám mây qua API Key (4)**: `ollama_cloud`, `openai`, `anthropic`, `gemini`
- **Cục bộ / Kiểm thử (2)**: `ollama_local` (cùng tùy chọn nâng cao `local_bridge` & `gateway` trong `Chung & LLM`), `scripted`
- **Tài khoản Web $0 phí API (3)**: `chatgpt_web`, `claude_web`, `gemini_web`

Ngoài ra, mục **`Cấu hình Đa Model LLM (Tối đa 3 model)`** (`[[llm.models]]`) cho phép khai báo tối đa 3 hồ sơ model bổ trợ (`Slot 1 • Model chính`, `Slot 2`, `Slot 3`) theo các vai trò: `reasoning`, `vision`, `fast`, `coding`, `general`.
- Hàng chip **`Chọn nhanh`**: `gpt-oss:120b`, `gemma4:31b`, `deepseek-v4.1-flash`, `kimi-k3`, `glm-5.4`, `mistral-large-4`, `web/chatgpt-default`, `web/claude-default`, `web/gemini-default`.
- Tích **`Hỗ trợ Vision / đọc ảnh (supportsVision)`** hoặc thiết lập **`Vision Model dự phòng / đồng bộ`** để `VisualVerifier` kiểm tra ảnh, PDF và slide. *(Nếu thiếu model Vision, banner `⚠️ Chưa có Vision Model` sẽ nhắc bạn bổ sung.)*

---

### 4.2. Sub-tab `API Keys` & `Local (Ollama)`

- **Sub-tab `API Keys`**: Chọn nhà cung cấp (`Ollama Cloud`, `OpenAI / Compatible`, `Anthropic (Claude)`, `Google Gemini`, `LLM Gateway`), kiểm tra `Endpoint URL`, nhập `API Key (OS Keychain)` (lưu an toàn trong hệ điều hành `keyring`, tuyệt đối không lưu plain-text vào SQLite). Khi đã lưu, huy hiệu **`Đã lưu trong Keychain`** sẽ xuất hiện. Các biến môi trường tự động nhận diện gồm: `OLLAMA_API_KEY`, `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY` (hoặc `GOOGLE_API_KEY`), `LOCAL_BRIDGE_API_KEY` (hoặc `BRIDGE_API_KEY`).
- **Sub-tab `Local (Ollama)`**: Kết nối `Local Ollama` (`http://localhost:11434`), `Local Bridge` (`http://127.0.0.1:11434` — tương thích Ollama, vLLM, LM Studio) hoặc `Scripted (Offline Test)` — không cần API Key, toàn bộ dữ liệu xử lý cục bộ.

---

### 4.3. Sub-tab `Tài khoản Web (Không cần API Key)` — $0 phí API

Sub-tab **`Tài khoản Web (Không cần API Key)`** (`WebAccountsPanel.tsx`) cho phép tận dụng trực tiếp các gói **ChatGPT**, **Claude** hoặc **Gemini** bạn đang dùng trên trình duyệt với chi phí API **`$0`** (`Gói Web • $0`).

| Provider ID | Tên hiển thị | Model Alias (`routeId`) | URL đăng nhập / chat | Thư mục profile cô lập |
|---|---|---|---|---|
| `chatgpt_web` | **ChatGPT** | `web/chatgpt-default` | `https://chatgpt.com/` | `<data_dir>/web_profiles/chatgpt/` |
| `claude_web` | **Claude** | `web/claude-default` | `https://claude.ai/login` → `https://claude.ai/new` | `<data_dir>/web_profiles/claude/` |
| `gemini_web` | **Gemini** | `web/gemini-default` | `https://gemini.google.com/app` | `<data_dir>/web_profiles/gemini/` |

![Sub-tab Tài khoản Web (Không cần API Key): ChatGPT, Claude, Gemini với quét biến thể model và khôi phục phiên](images/11-settings-web-accounts.png)

**Các thao tác & tính năng mới:**
1. Bấm **`Đăng nhập`** trên thẻ nhà cung cấp để mở cửa sổ WebView cô lập (hỗ trợ OAuth/SSO popup như Google, Apple, Microsoft, GitHub qua `[oauth].allowed_popup_hosts`). Khi vào đến giao diện chat, `web_bridge.js` tự chuyển trạng thái thành **`Đã kết nối`** và ẩn cửa sổ xuống nền. Nếu giao diện chưa tự nhận diện, bấm **`Xác nhận đã đăng nhập`**.
2. **Chọn biến thể model & Quét model trực tiếp**: Sau khi kết nối, chọn biến thể model (ví dụ *GPT-5 Thinking*, *Sonnet 4.5*...) ngay trên dropdown của từng thẻ, hoặc bấm **`↻ Quét model`** để quét lại danh sách model hiện có trên giao diện web.
3. **Khôi phục phiên (`↻ Kết nối lại` & `lastAccountUrl`)**: Nếu phiên web bị tạm ngắt, bấm **`↻ Kết nối lại`** hoặc **`Xác minh ngay`** (khi ở trạng thái `Cần xác nhận lại`) — EAA sẽ mở lại đúng địa chỉ tài khoản gần nhất (`lastAccountUrl`) để giữ mạch làm việc.
4. **`Mở trình duyệt` vs `Đăng xuất`**:
   - Bấm nút **`X`** của hệ điều hành trên cửa sổ WebView chỉ **ẩn cửa sổ xuống nền** (`win.hide()`) nhằm giữ phiên đăng nhập ấm.
   - Muốn đổi sang tài khoản khác, bấm **`Đăng xuất`** để đóng hủy WebView và xóa sạch thư mục `web_profiles/<provider>/`.
5. **Streaming & Độ tin cậy**: Bridge tiêm qua `initialization_script` dùng `response.clone()`, hỗ trợ bộ giải mã protobuf **Gemini WebChannel**, tự đính kèm tệp `context.txt` nếu ngữ cảnh vượt **`max_inline_chars = 15000`**, hỗ trợ XML tool polyfill `<eaa_tool>`, lưu metadata phi bí mật trong `web_provider_accounts` (`eaa_system.db`), và cho phép ghi đè selector qua `<data_dir>/web_adapters.toml` mà không cần build lại app.

---

### 4.4. Grouped Model Selector, Fallback Chain & Circuit Breaker

Bộ chọn **`ModelSelector`** (dưới khung nhập Copilot Chat và trong `RightInspectorPane`) phân nhóm rõ ràng thành **3 nhóm**:
1. **`Tài khoản Web`**: Hiển thị biến thể model, badge **`Gói Web • $0`**, hoặc nút **`Đăng nhập để dùng`** / **`Xác minh ngay`**.
2. **`API Đám mây`**: Hiển thị trạng thái **`Fallback`**, **`No Key`**, hoặc **`Circuit Open`** theo thời gian thực.
3. **`Mô hình Cục bộ (Ollama)`**: Các route chạy cục bộ (`ollama_local`, `local_bridge`, `scripted`).

![ModelSelector mở rộng với 3 nhóm model và chỉ báo Circuit Open / No Key / Gói Web $0](images/06-model-selector-fallback.png)

**Cấu hình Chuỗi Model Dự phòng (`Fallback Chain`)**:
- Thiết lập tại **Cài đặt → Chung & LLM → `Chuỗi Model Dự phòng (Fallback Chain)`** (chọn nhanh bằng chips, nhập route tùy chỉnh, sắp xếp thứ tự bằng **`↑`/`↓`**, xóa bằng **`Xóa`**) hoặc chỉnh nhanh trên **`RightInspectorPane`**.
- **Cơ chế Circuit Breaker (`crates/llm-gateway/src/router.rs`)**:
  - **`DEFAULT_CIRCUIT_FAILURE_THRESHOLD = 2`**: Sau 2 lần lỗi liên tiếp (HTTP 429, timeout, hết phiên...), mạch tự động chuyển sang **`Circuit Open`** để không bắt người dùng chờ lặp lại.
  - **`DEFAULT_CIRCUIT_COOLDOWN_SECS = 90`**: Thời gian tạm ngắt 90 giây trước khi chuyển sang **half-open probe** (an toàn khi bị hủy, không bao giờ gây kẹt mạch).
  - Tự động phục hồi phiên Web: **`WEB_AUTO_RECOVERY_COOLDOWN_SECS = 90`**, ngân sách phục hồi tối thiểu trước first-token **`MIN_PRE_FIRST_TOKEN_RECOVERY_BUDGET = 20s`**.
  - Khi hệ thống tự chuyển dự phòng, Copilot Chat hiển thị **Fallback Alert (`role="status"`)**: `⚠ Đã tự động chuyển dự phòng: <from> → <to>` (*`Circuit breaker tạm mở để tránh chờ lặp lại.`*).

---

### 4.5. Attention Banner, Telemetry & Local / Hybrid Debug

- **Attention Banner (`role="alert"`)**: Nếu tài khoản Web gặp CAPTCHA, Cloudflare Turnstile hoặc HTTP 401/403, một banner đỏ/vàng xuất hiện ngay trên Copilot Chat: **`⚠ Tài khoản Web <Tên> cần xác nhận lại`** kèm nút **`Mở cửa sổ xác nhận`** và **`Đóng`**.
- **Thẻ `LLM Gateway & Telemetry`** (trong **Cài đặt → Chung & LLM**): Theo dõi tổng hợp `Input / Output`, `Total Tokens`, `Est. Cost`, **`Cost / Task`** (hoặc `Cost / Call`), và chỉ số độ ổn định **`pass^k`** (ví dụ `pass^3: 94.1%`).
- **Khối `Local / Hybrid Debug`** (trong **`RightInspectorPane`**): Hiển thị route thực tế đang phục vụ (**`Effective:`**), trạng thái dự phòng (**`Fallback:`**), và mức nén ngữ cảnh (**`Prefix/Ctx:`** `Prefix ổn định` hoặc `compact X%`).

*Ngoài ra, phần dưới tab **`Chung & LLM`** còn cho phép chỉnh:*
- **`Thư mục Workspace mặc định`**
- **`ArtCraft Manifest URL (tùy chọn)`** (`[craft].manifest_url`)
- **`Tự động kiểm tra và cập nhật Craft Apps khi khởi động EAA`** (`[craft].auto_update_on_startup`)
- **`Chu kỳ kiểm tra MailCraft tự động (giây, 0 = tắt)`** (`[mail].poll_secs`)
- **`Vai trò hoạt động`**
- **`Quyền đọc tệp ngoài Sandbox (Read-Only)`** (`[policy].allow_external_read` & `allowed_read_dirs`)
- **`Cấp độ xác nhận người dùng (HITL)`** (`system_only`, `balanced`, `strict`)

---

## 5. Hệ sinh thái 24 Craft Apps & ArtCraft Suite

### 5.1. Danh sách đầy đủ 24 ứng dụng tích hợp

Manifest mặc định (`crates/craft-installer/craft-manifest.toml`) đóng gói sẵn **24 ứng dụng** gồm **14 ứng dụng cốt lõi (`[[apps]]`)** và **10 ứng dụng ArtCraft mở rộng (`[[extra_apps]]`)**:

#### 14 Ứng dụng cốt lõi (`[[apps]]`)

| App ID | Tên hiển thị | Phiên bản manifest | Giao thức MCP | Ghi chú |
|---|---|---|---|---|
| `word` | **WordCraft** | `0.22.0` | `mcp` | Soạn thảo văn bản `.docx` / báo cáo điều hành |
| `grid` | **GridCraft** | `0.20.0` | `mcp` | Bảng tính `.xlsx`, công thức & dự toán |
| `deck` | **DeckCraft** | `0.21.0` | `mcp` | Thiết kế slide thuyết trình `.pptx` |
| `pdf` | **PdfCraft** | `0.23.1-vector.1` (Win) / `0.23.2` (macOS/Linux) | `mcp` | Đọc/sửa PDF, bản Windows giữ fork 224 MCP tools (`vectors`/`export-dxf`) |
| `mail` | **MailCraft** | `0.19.0` | `mcp` | Hộp thư doanh nghiệp, quét & soạn nháp email |
| `note` | **NoteCraft** | `0.0.44` | `mcp` | Ghi chú, sổ tay & biên bản họp |
| `cad` | **CADCraft** | `0.22.1` | `mcp` | Bản vẽ kỹ thuật 2D CAD/DXF (`CAD/Media · Timeout 120s`) |
| `solid` | **SolidCraft** | `0.74.0` | `mcp` | Mô hình 3D, kiểm tra va chạm & BOM (`CAD/Media · Timeout 120s`) |
| `photo` | **PhotoCraft** | `0.24.6` | `mcp` | Xử lý ảnh raster (`CAD/Media · Timeout 120s`) |
| `vector` | **VectorCraft** | `0.27.0` | `mcp` | Đồ họa vector, banner & SVG (`CAD/Media · Timeout 120s`) |
| `fig` | **FigCraft** | `0.21.0` | `mcp` | Thiết kế giao diện UI/UX (`CAD/Media · Timeout 120s`) |
| `film` | **FilmCraft** | `0.21.1` | `mcp` | Dựng phim, timeline & phụ đề `.srt` (`CAD/Media · Timeout 120s`) |
| `skylark` | **Skylark** | `0.0.1` | *(GUI-only, `mcp_args = []`)* | Tiện ích giao diện không kèm MCP server |
| `zalo` | **Zalo Lite** | `0.2.0` | `--mcp` | Kết nối nhắn tin Zalo (Windows/Linux) |

#### 10 Ứng dụng ArtCraft mở rộng (`[[extra_apps]]`)

| App ID | Tên hiển thị | Phiên bản manifest | Giao thức MCP |
|---|---|---|---|
| `light` | **LightCraft** | `0.24.0` | `mcp` |
| `effect` | **EffectCraft** | `0.27.0` | `mcp` |
| `ani` | **AniCraft** | `0.3.0` | `mcp` |
| `design` | **DesignCraft** | `0.23.0` | `mcp` |
| `sound` | **SoundCraft** | `0.21.0` | `mcp` |
| `texture` | **TextureCraft** | `0.7.4` | `mcp` |
| `material` | **MaterialCraft** | `0.5.0` | `mcp` |
| `craft-anything` | **Craft Anything** | `0.7.0` | `mcp` |
| `stencil` | **StencilCraft** | `0.1.1` | `mcp` |
| `loop` | **LoopCraft** | `0.1.1-nightly.20261225.51739432259.1.gb8c44d83bc36` | `mcp` *(nightly upstream)* |

---

### 5.2. 4 gói vai trò & huy hiệu `CAD/Media · Timeout 120s`

Các vai trò (`office`, `engineer`, `designer`, `manager`) tự động chọn đúng nhóm ứng dụng cần cài đặt (chi tiết bảng xem [mục 2.1](#21-bước-1--chọn-vai-trò)):
- `engineer` đã bao gồm **`word`** bên cạnh `cad`, `solid`, `pdf`, `grid`, `mail`.
- `designer` đã bao gồm **`effect`** bên cạnh `photo`, `vector`, `fig`, `film`, `deck`, `mail`.
- 7 ứng dụng nặng gồm **`cad`, `solid`, `photo`, `vector`, `fig`, `film`, `effect`** được gắn huy hiệu **`CAD/Media · Timeout 120s`** để tránh ngắt kết nối sớm khi xử lý bản vẽ/video lớn.

---

### 5.3. Cài đặt 1-click, `Cập nhật tất cả`, fallback `.exe` & Manifest nội bộ

Mở **Cài đặt → Ứng dụng EAA** (`AppManager.tsx`) để quản trị toàn bộ 24 ứng dụng:

![Cài đặt Ứng dụng EAA: Quản lý 24 ứng dụng Craft & ArtCraft Suite, kiểm tra & cập nhật tất cả](images/12-settings-craft-apps.png)

- **Cài đặt hàng loạt**: Bấm **`Cài N app theo vai trò`** để tải và kích hoạt mọi ứng dụng còn thiếu theo vai trò hiện tại.
- **Kiểm tra & nâng cấp**: Bấm **`Kiểm tra cập nhật`** → **`Cập nhật tất cả (N)`** (hoặc **`Cập nhật`** trên từng dòng) để tải bản mới, kiểm chứng **SHA-256**, chuyển phiên bản và dọn bản cũ.
- **Fallback `.exe` cục bộ**: Bấm **`Chọn file .exe`** nếu máy không truy cập được GitHub hoặc cần dùng bản tự biên dịch.
- **Custom Manifest / Fork cá nhân**: Thứ tự phân giải mặc định là **`repo` (fork `cuongdm75/*`) → `upstream_repo` → `targets` (URL tĩnh)**. Quản trị viên doanh nghiệp có thể bấm **`Cấu hình Manifest URL`** (hoặc dùng nút **`Từ manifest...`**) để ghim manifest nội bộ qua URL `https://...` hoặc `file:///...` (`[craft].manifest_url`).
- **Mở hoặc Gỡ**: Bấm **`Mở`** để chạy GUI (hoặc bấm trực tiếp biểu tượng app trên Sidebar), **`Cài lại`**, hoặc **`Gỡ`** khi không còn sử dụng.

---

## 6. Hướng dẫn Chi tiết Từng Tính năng

### 6.1. Copilot Chat, Multi-Agent Swarm (`SwarmChatInlinePanel` & Control Board) & `SkillImproverChatCard`

1. **Chạy tác vụ thường**:
   - Đính kèm tệp qua **`Đính kèm...`**, đổi thư mục lưu qua **`Workspace...`**, chọn model trên **`ModelSelector`** và gửi yêu cầu.
   - Theo dõi từng bước trên **`ExecutionPlanTracker`**. Với các tác vụ có kiểm tra chất lượng, **0-token Deliverable QA Gate** sẽ chặn hoàn tất giả (file rỗng, `[TBD]`, `chưa có dữ liệu`, hoặc lỗi công thức Excel `#REF!`/`#DIV/0!`).
   - Sau khi hoàn tất, bấm **`Lưu Flow`** trên Top Toolbar để lưu thành quy trình tái sử dụng trong `Flow Designer`.
2. **Chạy Multi-Agent Swarm ngay trong Chat (`SwarmChatInlinePanel.tsx`)**:
   - Bật **`Swarm (Đa Agent)`** ở thanh Composer → nhập mục tiêu → bấm **`Chạy Swarm`**.
   - Khác với các bản cũ bắt buộc chuyển trang, giờ đây panel **`🐝 Kết quả thực thi Swarm`** xuất hiện **inline ngay trong Copilot Chat**, gồm nút **`Dừng Swarm`**, **`Mở Sơ đồ Swarm ↗`** (nhảy sang tab `Sơ đồ Swarm Multi-Agent` của Control Board), cùng 2 phần thu/mở **`Kết quả từng Agent (N)`** và **`Các bước thực thi (N)`**.
3. **Duyệt cải tiến Skill inline (`SkillImproverChatCard.tsx`)**:
   - Sau khi Swarm hoàn thành, `Skill-Improver` đánh giá lại hiệu quả và hiển thị thẻ **`✨ Đề xuất cải tiến Skill`** ngay trong luồng chat.
   - Bạn có thể thao tác trực tiếp bằng các nút: **`Xem` / `Ẩn nội dung`**, **`Chỉnh sửa`** (`Lưu chỉnh sửa` / `Lưu & Đồng ý` / `Hủy`), **`Từ chối`**, hoặc **`Đồng ý`**.
4. **Đề xuất tự tối ưu 1 chạm (`Self-Tuning`)**:
   - Khi hệ thống phát hiện cơ hội cải thiện routing công cụ, thẻ **`✨ Đề xuất tự tối ưu 1 chạm`** xuất hiện kèm nút **`Áp dụng ngay`** và **`Bỏ qua`**.

---

### 6.2. Business MCPs (Streamable HTTP / SSE / stdio & OAuth 2.0 PKCE)

Vào **Cài đặt → Business MCPs** (`BusinessMcps.tsx`) để kết nối EAA với hệ thống doanh nghiệp bên ngoài (Jira, SAP/ERP, CRM...).

![Cài đặt Business MCPs: Jira Cloud OAuth 2.0 PKCE với bảng phân quyền từng tool ReadOnly/Duyệt Tier 3/Tắt](images/13-settings-business-mcps.png)

**Các bước thiết lập**:
1. Bấm **`+ Thêm Business MCP`**.
2. Điền thông tin kết nối:
   - **`Server ID`** (viết liền không dấu, vd: `jira`, `erp`, `crm`) và **`Tên hiển thị`**.
   - **`Giao thức (Transport)`**: chọn **`Streamable HTTP`** (`streamable_http`), **`HTTP SSE`** (`sse`), hoặc **`Local stdio`** (`stdio`), rồi điền **`Endpoint URL`** (hoặc lệnh thực thi `Command`).
   - **`Xác thực (Authentication)`**:
     - `None` (không xác thực)
     - `Bearer Token` (lưu token trong OS Keychain)
     - `API Key Header` (nhập key + tên HTTP header, mặc định `X-API-Key`)
     - **`OAuth 2.0 PKCE Token`**: Form hỗ trợ đầy đủ 5 trường chuẩn: **`Authorization URL`**, **`Token URL`**, **`Client ID`**, **`Scopes`**, và **`Redirect URI`**.
   - Tích **`Kích hoạt kết nối ngay`** rồi bấm **`Lưu Business MCP`**.
3. Tại thẻ kết nối vừa tạo, bấm **`Kiểm tra & Quét Tools`** để lấy danh sách công cụ từ server ngoài.
4. **Phân quyền từng tool (`Policy`)**: Chọn 1 trong 3 mức cho từng công cụ:
   - **`ReadOnly`**: Cho phép đọc dữ liệu tự động.
   - **`Duyệt Tier 3`** (`ExternalSideEffect`): Dừng chờ phê duyệt Human Gate trước khi gọi (khuyên dùng cho tool tạo/sửa/xóa/gửi ra ngoài).
   - **`Tắt`** (`Disabled`): Ẩn khỏi LLM.

---

### 6.3. Visual Flow Designer & 8 Flow mẫu tích hợp

Vào **Cài đặt → Flow Designer** (`FlowDesigner.tsx`) để thiết kế và chạy quy trình tự động dạng đồ thị DAG (kiểm tra chu trình bằng thuật toán **Kahn topological sort**).

![Cài đặt Flow Designer: Visual DAG, 6 nhóm node, zoom bar và panel thuộc tính](images/14-settings-flow-designer.png)

#### 8 Flow mẫu tích hợp sẵn (`crates/agent-flows/src/templates.rs`)

| Flow ID | Tên hiển thị | Tóm tắt quy trình |
|---|---|---|
| `pdf-grid-word` | **PDF to Grid to Word** | Đọc bảng PDF bằng `PdfCraft` → tra cứu SOP → tính toán `GridCraft` → xuất báo cáo `WordCraft`. |
| `mail-triage` | **Mail -> Giao việc** | Nhận email (`tainted_input = true`) → tra cứu ma trận phân công → tạo task Control Board + nháp thư → **Human Gate (Tier 3)**. |
| `business-jira-triage` | **Business MCP: Tạo Ticket Jira** | Tra cứu issue trùng (`jira__search_issues`) → đề xuất tạo ticket (`jira__create_issue`) → **Human Gate (Tier 3)**. |
| `cad-qto` | **Kiểm tra bản vẽ -> Bóc tách khối lượng** | Kiểm tra tiêu chuẩn `CADCraft` → bóc tách khối lượng → lập dự toán `GridCraft` → xuất biên bản review. |
| `media-brief-review` | **Nhận brief -> Xử lý tài nguyên -> Trình duyệt** | Brand Guideline → `VectorCraft` → `PhotoCraft` → phụ đề `.srt`/storyboard `FilmCraft` → `DeckCraft` → **Human Gate (Tier 3)**. |
| **`video-vfx-pipeline`** | **Video VFX Pipeline: EffectCraft -> FilmCraft** | Dựng overlay/VFX nền trong suốt RGBA bằng `EffectCraft` (ProRes 4444 hoặc PNG Sequence lọc `*.png`) → ghép track V2+ trong `FilmCraft`, chỉnh màu `lumetri`, ducking âm thanh, phụ đề SRT → xuất MP4 H.264. |
| `meeting-notes-actions` | **Biên bản họp -> Action Items** | Lưu ghi chú `NoteCraft` → tạo đầu việc Control Board → xuất biên bản `WordCraft`. |
| `doc-to-deck` | **Tài liệu -> Slide thuyết trình** | Đọc tài liệu nguồn `PdfCraft` → dựng bộ slide `.pptx` chuẩn bằng `DeckCraft`. |

#### 6 nhóm Node & Điều khiển Canvas
- **6 nhóm Node**: `1. Trigger`, `2. Knowledge (SOP)`, `3. Craft Action`, `4. Business MCP`, `5. Logic & AI`, `6. Human Gate`.
- **Zoom bar mới**: Điều khiển thu/phóng trực tiếp trên canvas với nút **`−`**, tỷ lệ `%`, **`+`**, và **`Vừa khung`**.
- **Nối dây & thuộc tính**: Kéo từ cổng phải (`●`) sang cổng trái (`○`) node đích; bấm dây nối để thêm điều kiện rẽ nhánh hoặc nhấn `Delete`/`Backspace` để xóa. Bấm vùng trống canvas để sửa tên flow và bật **`Đánh dấu dữ liệu ngoài (Untrusted Guard)`**.
- **Quản lý & chia sẻ**: **`+ Flow mới`**, **`Lưu Flow`**, **`Chạy Flow`**, **`Export JSON`**, **`Export YAML`**, **`Import`**, và **`Khôi phục mặc định` / `Xóa flow`**.

---

### 6.4. Source of Knowledge / Knowledge Base (Dual-DB Hybrid RAG & `.eaa-kb`)

Vào **Cài đặt → Source of Knowledge** (`KnowledgePage.tsx`) để quản lý kho tri thức nội bộ lưu riêng trong **`eaa_knowledge.db`** (kết hợp **SQLite FTS5 BM25** + **vector embedding `sqlite-vec`** trộn điểm bằng **RRF**).

![Cài đặt Source of Knowledge: Health strip, KPIs, Watch Folders và Document Explorer](images/15-settings-knowledge-base.png)

1. **Health Strip (Kiểm tra sức khỏe chỉ mục)**:
   - Hiển thị trạng thái (`Chỉ mục khỏe mạnh`, tổng `chunks`, embedder đang dùng) cùng 2 nút sửa nhanh: **`Thử lại file lỗi`** và **`Sửa chỉ mục`** (dọn vector mồ côi, rebuild FTS5/vector bị thiếu, đồng bộ số lượng chunk).
2. **`+ Thêm Watch Folder` & Định dạng hỗ trợ**:
   - Đọc trực tiếp (Native): `.md`, `.markdown`, `.txt`, `.csv`, `.tsv`.
   - Trích xuất cấu trúc qua **Craft CLI** *(không dùng thư viện parser bên thứ ba)*: `.pdf` (`pdfcraft-cli`), `.docx`/`.doc`/`.odt`/`.rtf` (`wordcraft-cli`), `.xlsx` (`gridcraft-cli`), `.pptx`/`.deckcraft` (`deckcraft-cli`).
   - Nếu gặp trạng thái `Pending CLI`, cài thêm Craft App còn thiếu tại **Cài đặt → Ứng dụng EAA** để hàng đợi tự động chạy tiếp.
3. **Fast-Ingestion Document Explorer (`Quản lý Tài liệu & Tri thức (N)`)**:
   - **`+ Thêm tài liệu (PDF/DOCX/PPTX/XLSX/MD/TXT)`**: Nạp nhanh tệp đơn lẻ không cần tạo Watch Folder.
   - **`+ Thêm tri thức thủ công`**: Nhập trực tiếp ghi chú Markdown, quy định hoặc cặp Hỏi–Đáp (Q&A).
   - Hỗ trợ đổi tên workspace inline, lọc theo workspace/trạng thái/tag/loại nguồn, mở drawer xem chunk chi tiết, sửa, lập chỉ mục lại (**re-index**) hoặc xóa tài liệu.
4. **Tìm kiếm Hybrid & Lưu nguồn web**:
   - Tìm kiếm kiểm chứng hiển thị **`CitationChips`** kèm điểm `RRF`, `FTS #...`, `VEC #...` và `structural_path`.
   - Bấm **`Dọn nguồn web hết hạn`** để xóa các nguồn nghiên cứu web tạm thời (`ephemeral_research`) đã hết TTL.
5. **Sao lưu, Xuất, Gộp & Khôi phục (`.eaa-kb`)**:
   - **`Backup DB`** (có tùy chọn **`Compacted`** dùng `VACUUM INTO`), **`Export All (.eaa-kb)`** / **`Export Workspace (.eaa-kb)`**, **`Merge .eaa-kb`** (tự chống trùng bằng `blake3_hash` + snapshot trước khi gộp), và **`Restore DB`** (bắt buộc xác nhận HITL `OVERWRITE WARNING`, luôn tạo **Pre-Restore Snapshot** trước khi ghi đè).

---

### 6.5. Kỹ năng (`Skills` — 11 `SKILL.md` tích hợp & ghi đè `model:`)

Vào **Cài đặt → Kỹ năng (Skills)** (`SkillsPage.tsx`) để quản lý bộ kỹ năng chuẩn Anthropic Claude (`SKILL.md` + YAML frontmatter).

![Cài đặt Kỹ năng (Skills): 11 skill tích hợp, editor 2 chế độ và chọn model ưu tiên](images/16-settings-skills.png)

#### 11 Kỹ năng mặc định (`crates/agent-harness/src/skills.rs`)

| Nhóm | Tên Skill | Chức năng chính |
|---|---|---|
| **Định dạng tài liệu (4)** | `docx` | Soạn thảo và chuẩn hóa tài liệu Word `.docx` |
| | `pdf` | Đọc, phân tích, trích xuất và xử lý tệp PDF |
| | `pptx` | Dựng và định dạng slide thuyết trình `.pptx` |
| | `xlsx` | Xây dựng bảng tính Excel `.xlsx` và công thức chuẩn |
| **Quy trình nghiệp vụ (7)** | `executive-word-report` | Báo cáo điều hành, tờ trình, biên bản chuyên nghiệp bằng WordCraft |
| | `quote-budget-report` | Phân tích bảng tính, BOQ, báo giá & dự toán bằng GridCraft & WordCraft |
| | `mail-triage-coordination` | Phân loại email, giao việc Control Board & soạn nháp phản hồi an toàn |
| | `cad-quantity-takeoff` | Đọc bản vẽ CAD/DWG/DXF/PDF/3D, bóc tách BOQ/QTO bằng `doc__dxf_qto` |
| | `media-campaign-production` | Kế hoạch sản xuất truyền thông đa kênh (slide, vector, ảnh, FilmCraft, EffectCraft, SRT) |
| | `vfx-motion-compositing` | Kỹ xảo VFX, motion graphics, overlay alpha bằng EffectCraft ghép sang FilmCraft |
| | `visual-card-and-chart` | Tạo ảnh minh họa, thiệp, áp phích, biểu đồ PNG/SVG bằng `image__render_svg` / PhotoCraft / VectorCraft |

#### Soạn thảo 2 chế độ & Ghi đè `model:`
- Dùng **`+ Tạo Skill mới`**, **`Import SKILL.md`**, **`Khôi phục mặc định`**, và bộ lọc **`Tất cả` / `Đang bật` / `Đã tắt`**.
- **2 chế độ editor đồng bộ hai chiều**: **`Biểu mẫu (Form + Markdown)`** (chuẩn hóa tên kebab-case, `tags`, `argument-hint`, `allowed-tools`, cờ `enabled`/`user-invocable`/`disable-model-invocation`) và **`Raw .md (Claude Frontmatter)`**.
- **Ghi đè `model:`**: Trường **`Model ưu tiên (model)`** (hiển thị badge **`🤖 <model>`**) cho phép ghim model cụ thể hoặc alias vai trò (`@reasoning`, `@vision`, `@fast`) riêng cho từng Skill khi được kích hoạt.
- Phần cuối trang hiển thị danh sách đề xuất từ `Skill-Improver` để bạn duyệt hoặc bỏ qua.

---

### 6.6. Quy tắc Agent (15 quy tắc mặc định theo phạm vi ứng dụng)

Vào **Cài đặt → Quy tắc Agent** (`AgentRulesPage.tsx`) để thiết lập các quy chuẩn bắt buộc áp dụng tự động theo phạm vi chung (`general`), `board`, hoặc từng Craft App có MCP (bao gồm cả `effect`, `craft-anything`, `zalo`...).

![Cài đặt Quy tắc Agent: 15 quy tắc chuẩn mặc định với checkbox kích hoạt và phạm vi ứng dụng](images/17-settings-agent-rules.png)

#### 15 Quy tắc mặc định (`crates/agent-runtime/src/agent_rules.rs`)

| Rule ID | Phạm vi (`scope`) | Tên quy tắc |
|---|---|---|
| `general-enterprise` | `general` | Quy chuẩn chung & Bộ nhận diện |
| `word-standard` | `word` | Quy chuẩn soạn thảo Word (WordCraft) |
| `grid-formula-standard` | `grid` | Quy chuẩn bảng tính Excel (GridCraft) |
| `deck-standard` | `deck` | Quy chuẩn Slide thuyết trình (DeckCraft) |
| `pdf-standard` | `pdf` | Quy chuẩn xử lý PDF (PdfCraft) |
| `mail-standard` | `mail` | Quy chuẩn Email doanh nghiệp (MailCraft) |
| `note-standard` | `note` | Quy chuẩn Ghi chú & Biên bản nhanh (NoteCraft) |
| `cad-standard` | `cad` | Quy chuẩn bản vẽ kỹ thuật (CADCraft) |
| `solid-standard` | `solid` | Quy chuẩn Mô hình 3D & BOM (SolidCraft) |
| `photo-standard` | `photo` | Quy chuẩn Xử lý ảnh (PhotoCraft) |
| `vector-standard` | `vector` | Quy chuẩn Đồ họa Vector & Brand (VectorCraft) |
| `fig-standard` | `fig` | Quy chuẩn Thiết kế UI/UX (FigCraft) |
| `film-standard` | `film` | Quy chuẩn Video, Storyboard & Phụ đề (FilmCraft) |
| `effect-standard` | `effect` | Quy chuẩn VFX & Đồ họa chuyển động (EffectCraft) |
| `board-standard` | `board` | Quy chuẩn Giao việc Control Board |

Dùng **`+ Thêm quy tắc`**, tích bật/tắt từng mục, **`Khôi phục mặc định`**, và nhớ bấm **`Lưu quy tắc`**.

---

### 6.7. Tìm kiếm Web chuyên sâu (Research Agent đa tầng & 6 providers)

Vào **Cài đặt → Tìm kiếm Web** (`ResearchSettingsPage.tsx`) để quản lý công cụ tìm kiếm cho Researcher Agent (hỗ trợ bộ lọc `days`, `topic`, `language`, `include_domains`, `exclude_domains`, caching TTL 5 phút, IPv4-first SSRF-safe fetcher và tổng hợp lặp có trích dẫn `[n]`).

![Cài đặt Tìm kiếm Web: 6 providers (gồm Hidden Browser Search) và panel Chẩn đoán kết nối](images/18-settings-web-research.png)

#### 6 providers cấu hình trên giao diện & chuỗi failover đa tầng

| Provider | Mã | Priority mặc định | Ghi chú |
|---|---|---|---|
| **Tavily Search API** | `tavily` | Tùy chỉnh | API Key lưu OS Keychain (`https://api.tavily.com/search`) |
| **Exa Neural Search** | `exa` | Tùy chỉnh | Neural search (`https://api.exa.ai/search`) |
| **Brave Search API** | `brave` | Tùy chỉnh | Brave API (`https://api.search.brave.com/res/v1/web/search`) |
| **SearXNG (Self-Hosted)** | `searxng` | Tùy chỉnh | Tự host nội bộ (`http://127.0.0.1:8080/search`), không cần API Key |
| **Hidden Browser Search** *(Mặc định không cần API Key)* | `browser` | **`50`** | Tauri v2 WebView2 cô lập qua plugin `research-bridge` ACL tối thiểu |
| **DuckDuckGo Lite** *(Mặc định miễn phí)* | `duckduckgo` | **`100`** | Không cần API Key; tự cooldown khi gặp rate-limit |

Ngoài 6 provider trên giao diện, **`SearchRouter`** tích hợp sẵn chuỗi failover tự động nhiều tầng (có circuit breaker 90s cho `429`/`202`/CAPTCHA/TLS):
**API trả phí (`Tavily` / `Exa` / `Brave` / `SearXNG`) → `Ollama Web Search` (dùng sẵn `OLLAMA_API_KEY`, kèm `content` pre-fetched) → `Google News RSS` (VN/EN) + `Bing Web/News RSS` → `Wikipedia` (`vi`/`en`) & DuckDuckGo Instant Answer → `Hidden Browser` → `DuckDuckGo Lite`**.

- **`Kiểm tra kết nối` (`research_diagnose_connectivity`)**: Hiển thị trạng thái `OLLAMA_API_KEY`, `Proxy`, `Hidden Browser`, thứ tự failover thực tế (vd `tavily → exa → browser → duckduckgo`), và badge trạng thái cooldown từng provider.
- **`Chạy thử Web Search`**: Gõ câu truy vấn để test trực tiếp tốc độ và failover.
- **`ResearchSourceCards` trong Copilot Chat**: Khi Agent đang nghiên cứu, **`ResearchProgressBanner`** hiển thị từng giai đoạn (`đang tìm kiếm`, `đang đọc trang`, `đang lập chỉ mục`, `đang tổng hợp`). Mỗi thẻ nguồn có **`Workspace đích:`**, **`Mở trang ↗`** và nút **`Lưu vào Workspace`** / **`✓ Đã lưu vào Workspace`**.

---

### 6.8. An toàn dữ liệu: HITL, Snapshot Rollback (`blake3`), Checkpoint Resume, Security Sandbox & ACEF v2.0

EAA bảo vệ hệ thống và dữ liệu doanh nghiệp theo mô hình phòng thủ nhiều lớp:

#### 1. 3 cấp độ HITL & Modal phê duyệt (`HitlApprovalModal.tsx`)

Cấu hình tại **Cài đặt → Chung & LLM → Cấp độ xác nhận người dùng (HITL)**:
- **`system_only`**: Chỉ hỏi khi chạy lệnh hệ thống Local (`system_command`), checkpoint trung gian, hoặc thao tác ngoại lai khi dữ liệu bị đánh dấu `tainted`.
- **`balanced`** *(mặc định khuyên dùng)*: Craft Apps chạy mượt kèm Pre-Execution Snapshot; dừng hỏi khi gặp lệnh hệ thống, gửi mail/tin nhắn/Business MCP (`external_action`), hoặc checkpoint trung gian.
- **`strict`**: Hỏi phê duyệt cho cả thao tác xóa/ghi đè/in ấn trong Craft Apps (`destructive_tool`).

Khi chạm Gate, **`HitlApprovalModal`** xuất hiện với tiêu đề theo ngữ cảnh (`Xác nhận kết quả trung gian`, `Cảnh báo lệnh ảnh hưởng hệ thống Local`, `Xác nhận thao tác gửi ra bên ngoài`, hoặc `Human-in-the-Loop Approval Gate`), các huy hiệu (`KẾT QUẢ TRUNG GIAN`, `SYSTEM / LOCAL IMPACT`, `EXTERNAL SIDE EFFECT`, `DESTRUCTIVE ACTION`, `TIER 3 APPROVAL`, và cảnh báo đỏ **`PROMPT INJECTION RISK`** nếu phát hiện nội dung đầu vào đáng ngờ), **`Tool Arguments (JSON)`**, danh sách **`Pre-Execution Snapshots (N)`** (`EXISTED`/`NEW`, mã băm **`blake3`**), ô **`Reviewer Note (Optional)`**, và 3 lựa chọn:
- **`Approve & Resume`** (hoặc `Xác nhận & Tiếp tục` / `Phê duyệt chạy lệnh` / `Phê duyệt & Tiếp tục`)
- **`Dismiss (Review Later)`** (quay lại kiểm tra log, vẫn giữ nút duyệt inline trong Chat hoặc Control Board)
- **`Reject & Rollback Snapshot`** (từ chối và khôi phục ngay tệp về trạng thái trước khi thực thi)

![Modal Human-in-the-Loop Approval Gate (Tier 3) với cảnh báo DESTRUCTIVE ACTION, PROMPT INJECTION RISK và snapshot blake3](images/07-hitl-approval-modal.png)

#### 2. Rollback thủ công (`blake3`) & Checkpoint Resume
- Bất kỳ lúc nào sau khi chạy, bấm **`Rollback Snapshots (N)`** trên Top Toolbar của Copilot Chat hoặc **`Hoàn tác toàn bộ (Rollback 1 chạm)`** trong ngăn kéo Control Board để hoàn tác tệp về bản chụp nén `zstd` có kiểm chứng **`blake3`**.
- Nếu một phiên bị gián đoạn giữa chừng, mở cột trái Copilot Chat → tab **`Checkpoints (N)`** → bấm **`Resume`** để chạy tiếp từ bảng `checkpoints` trong `eaa_system.db` mà không phải chạy lại từ đầu.

#### 3. Security Sandbox & ranh giới cô lập
- **`PathJail`**: Khóa thao tác ghi trong workspace sandbox; chặn tuyệt đối path traversal `\\?\`, `C:rel`, symlink escape và tiêm tham số Docker `--mount`.
- **`BASELINE_ENV_ALLOWLIST`**: Lọc biến môi trường theo danh sách trắng khi spawn MCP process con (không rò rỉ API Key hay token hệ thống).
- **`SchemaPinning` & `16 MiB` frame cap**: Ghim SHA-256 schema tool và giới hạn kích thước khung JSON-RPC MCP tối đa `16 MiB`.
- **Tauri v2 Remote-Origin ACL**: Cửa sổ `research-browser` chỉ được cấp quyền tối thiểu **`research-bridge:default`**; cửa sổ `web-providers` chỉ mở cho đúng domain ChatGPT/Claude/Gemini với `core:default` + `web-bridge:default`.

#### 4. Cổng kiểm định chất lượng ACEF v2.0
Mọi thay đổi trước khi hợp nhất vào `main` đều đi qua cổng kiểm định **secretless 2 giai đoạn** (`OLLAMA_API_KEY=""`, xem chi tiết tại [`docs/ACEF_V2_GATEKEEPER.md`](ACEF_V2_GATEKEEPER.md)):
- **Stage 1 (`eaa-contract-gate`)**: Kiểm tra kiến trúc & hồi quy (`web_bridge.test.mjs`, `acef_contract_gate`, `sqlite_isolation`, `golden_evals`, `core_deliverable_gate_e2e`, `evaluator_rubric_e2e`, `security_sandbox_e2e`).
- **Stage 2 (`acef-eval-gate`)**: Chạy `eaa eval-local --mode offline` đối chiếu bộ **40 tác vụ chuẩn** (`cuongdm75/acef-eval`) ở chế độ single-pass (`--strict --reject-synthetic --require-tokens-reported --artifacts-dir`), ép ngưỡng **`P1 >= 70`**, **`P2 >= 75`**, **`P3 >= 70`**, **`P4 >= 70`**, **`critical_fails = 0`**, chặn **11 nhóm lỗi lịch sử** và xuất đồng thời PR comment / JSON / JUnit / SARIF 2.1.0.

---

## 7. Tham chiếu nhanh CLI `eaa` & Xử lý sự cố thường gặp (FAQ)

### 7.1. Bảng tham chiếu đầy đủ lệnh CLI `eaa`

Binary **`eaa`** (`crates/agent-cli/src/main.rs`) hỗ trợ cờ toàn cục `--data-dir <PATH>` và các nhóm lệnh sau:

| Nhóm lệnh | Lệnh con & mô tả |
|---|---|
| **Khởi tạo & LLM** | `eaa init` — Khởi tạo user-space<br>`eaa llm ping` — Kiểm tra kết nối LLM<br>`eaa llm routes [--json]` — Xem các route, thứ tự fallback & giá |
| **Knowledge Base (9 subcommands)** | `eaa knowledge index <dir> [--workspace] [--tag]`<br>`eaa knowledge add-file <file> [--workspace] [--tag]`<br>`eaa knowledge add-note --workspace <w> --title <t> [--content \| --content-file] [--tag] [--source-kind]`<br>`eaa knowledge list [--workspace] [--status] [--tag] [--source-type] [--query] [--limit] [--offset] [--json]`<br>`eaa knowledge chunks <doc_id> [--json]`<br>`eaa knowledge search <query> [--workspace] [--tag] [--source-type] [--limit] [--json]`<br>`eaa knowledge delete-doc <doc_id>`<br>`eaa knowledge health [--json]`<br>`eaa knowledge repair [--json]` |
| **Tác vụ, Điều khiển & HITL** | `eaa chat <prompt> [--llm ...]`<br>`eaa run ...` — Chạy tác vụ chuẩn<br>`eaa mail check [--llm ...]` — Quét MailCraft & tạo task<br>`eaa jobs`, `eaa tasks`, `eaa show <job_id>`<br>`eaa approve <...>`, `eaa reject <...>`, `eaa rollback <job_id>`<br>`eaa pause <job_id>`, `eaa resume <job_id>`, `eaa cancel <job_id>` |
| **Craft Apps** | `eaa apps list`<br>`eaa apps install <app> [--manifest <url/path>]`<br>`eaa apps check-updates`<br>`eaa apps update [app]`<br>`eaa apps install-role <roles...>` |
| **Visual Flows** | `eaa flows list`<br>`eaa flows validate <file>`<br>`eaa flows run <flow_id> [--input] [--prompt] [--workspace] [--llm ...]` |
| **MCP & Routing** | `eaa mcp list`, `eaa mcp test <server>`, `eaa mcp sync-tools [--server] [--config] [--overrides] [--output]`<br>`eaa sync-tools`<br>`eaa diagnose-routing <query> [--top-k N]` |
| **Skills & Swarm** | `eaa skills list`, `eaa skills show <id>`, `eaa skills add <file>`, `eaa skills delete <id>`<br>`eaa swarm run <prompt> [--input] [--max-rework N] [--skill ...] [--auto-apply-skills] [--llm ...]`<br>`eaa swarm list`, `eaa swarm show <swarm_id>` |
| **Đánh giá & Dữ liệu** | `eaa eval ...`<br>`eaa eval-local --mode offline [--acef-out ...] [--artifacts-out ...]`<br>`eaa export-training-data ...` |

---

### 7.2. Xử lý sự cố thường gặp (FAQ)

| Tình huống | Nguyên nhân & Cách khắc phục |
|---|---|
| **Tài khoản Web báo `Cần xác nhận lại` / CAPTCHA / 401 / 403** | Bấm **`Mở cửa sổ xác nhận`** trên Attention Banner (hoặc **`Xác minh ngay`** / **`↻ Kết nối lại`** trong **Cài đặt → Chung & LLM → Tài khoản Web**), giải CAPTCHA hoặc đăng nhập lại. Nếu nhà cung cấp đổi DOM, cập nhật `<data_dir>/web_adapters.toml` rồi khởi động lại EAA. |
| **Muốn đổi sang tài khoản ChatGPT/Claude/Gemini khác** | Lưu ý bấm nút **`X`** trên cửa sổ WebView chỉ **ẩn cửa sổ xuống nền**. Hãy vào **Cài đặt → Chung & LLM → Tài khoản Web**, bấm **`Đăng xuất`** để xóa sạch `web_profiles/<provider>/`, sau đó bấm **`Đăng nhập`** lại. |
| **Model trong `ModelSelector` hiện huy hiệu `Circuit Open`** | Route vừa lỗi 2 lần liên tiếp nên Circuit Breaker mở tạm **90 giây**. Bạn có thể chọn route khác ngay (hoặc để Fallback Chain tự chuyển), sau 90 giây EAA sẽ tự thử `half-open probe`. |
| **Tài liệu Word/PDF/Excel trong Knowledge Base kẹt ở `Pending CLI`** | Ứng dụng Craft CLI tương ứng (`wordcraft-cli`, `pdfcraft-cli`, `gridcraft-cli`, `deckcraft-cli`) chưa cài. Vào **Cài đặt → Ứng dụng EAA** cài bổ sung (hoặc gắn `.exe`), rồi bấm **`Thử lại file lỗi`** ở Health strip. |
| **Health strip báo lỗi đồng bộ chunk hoặc vector mồ côi** | Bấm **`Sửa chỉ mục`** ngay trong **Cài đặt → Source of Knowledge** (hoặc chạy `eaa knowledge repair`). |
| **Tìm kiếm Web bị chậm hoặc không ra kết quả** | Vào **Cài đặt → Tìm kiếm Web**, xem panel **`Chẩn đoán kết nối`** để kiểm tra `OLLAMA_API_KEY`, `Proxy`, trạng thái **`Hidden Browser`** và các provider đang trong `cooldown`; có thể bấm **`Chạy thử Web Search`** để test failover. |
| **Cảnh báo `⚠️ Chưa có Vision Model`** | Mở **Cài đặt → Chung & LLM**, thêm Slot 2 với role `vision` (vd `gemma4:31b`), tích **`Hỗ trợ Vision / đọc ảnh (supportsVision)`** hoặc chọn ở mục **`Vision Model dự phòng / đồng bộ`**, rồi bấm **`Lưu cài đặt`**. |
| **Business MCP báo lỗi xác thực hoặc không hiện tool** | Mở **Cài đặt → Business MCPs**, kiểm tra lại Transport (`streamable_http` / `sse` / `stdio`), nhập lại API Key / Token / OAuth 2.0 PKCE, bấm **`Kiểm tra & Quét Tools`**, sau đó vào **`RightInspectorPane`** bấm **`Sync Tools`**. |
| **Linux AppImage không khởi chạy được** | Kiểm tra đã cài `libwebkit2gtk-4.1-0` (hoặc `libwebkit2gtk-4.1-dev`) và đã cấp quyền thực thi `chmod +x Enterprise-AI-Agent*.AppImage`. |
