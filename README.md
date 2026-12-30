# Enterprise AI Agent (EAA)

**Enterprise AI Agent (EAA)** — phiên bản cơ sở **`0.4.14`** (bản phát hành GitHub Releases mới nhất hiện tại: **`v0.4.17`**, tự động tăng bản vá SemVer qua CI/CD; repository: [`cuongdm75/enterprise-ai-agent`](https://github.com/cuongdm75/enterprise-ai-agent)) — là nền tảng điều phối AI doanh nghiệp đa nền tảng (Windows, macOS, Linux) được xây dựng bằng **Rust + Tauri v2 + React (TypeScript)**.

EAA chạy hoàn toàn trong **user-space** (không yêu cầu quyền Administrator/Root). Người dùng cuối chỉ cần cài đặt **duy nhất một phần mềm là EAA** — toàn bộ hệ sinh thái **24 ứng dụng Craft Apps / ArtCraft Suite & tiện ích** (cả máy chủ MCP CLI lẫn giao diện GUI) cùng các **External Business MCPs** được EAA tự động tải, kiểm chứng **SHA-256**, cấu hình và cập nhật trực tiếp bên trong ứng dụng.

Bạn có thể kết nối linh hoạt giữa **Tài khoản Web ($0 phí API)** (ChatGPT, Claude, Gemini qua WebView cô lập), **API Key đám mây** (Ollama Cloud, OpenAI, Anthropic, Google Gemini) và **Mô hình Cục bộ** (Ollama Local / Local Bridge) thông qua **LLM Gateway** có retry, fallback chain và circuit breaker.

> 📘 **Tài liệu hướng dẫn chi tiết:**
> - **Hướng dẫn sử dụng đầy đủ (kèm 18 ảnh minh họa giao diện):** [`docs/USER_GUIDE_VI.md`](docs/USER_GUIDE_VI.md) — từ cài đặt, Setup Wizard 4 bước, LLM & Tài khoản Web `$0`, 24 Craft Apps, Business MCPs, Multi-Agent Swarm, Flow Designer, Knowledge Base, Kỹ năng, Quy tắc Agent, Tìm kiếm Web, HITL đến CLI `eaa`.
> - Kiến trúc cổng kiểm định chất lượng 2 giai đoạn **ACEF v2.0**: [`docs/ACEF_V2_GATEKEEPER.md`](docs/ACEF_V2_GATEKEEPER.md)
> - Hướng dẫn kỹ thuật **FilmCraft & EffectCraft** (alpha-overlay interop, batch CLI, MCP tools): [`docs/filmcraft_effectcraft_guide.md`](docs/filmcraft_effectcraft_guide.md)
> - Báo cáo kiểm toán toàn diện CLI & MCP: [`docs/craft_cli_audit.md`](docs/craft_cli_audit.md)

---

## Mục lục

1. [Bắt đầu nhanh & Hướng dẫn cho Người sử dụng](#1-bắt-đầu-nhanh--hướng-dẫn-cho-người-sử-dụng)
   - [1.1. Cài đặt lần đầu & Setup Wizard 4 bước](#11-cài-đặt-lần-đầu--setup-wizard-4-bước)
   - [1.2. Tổng quan giao diện & Phím tắt](#12-tổng-quan-giao-diện--phím-tắt)
   - [1.3. Kết nối AI (3 cách) & Chuỗi dự phòng (Fallback Chain)](#13-kết-nối-ai-3-cách--chuỗi-dự-phòng-fallback-chain)
   - [1.4. Các tác vụ hằng ngày thường dùng](#14-các-tác-vụ-hằng-ngày-thường-dùng)
   - [1.5. An toàn dữ liệu: HITL, Snapshot Rollback & Checkpoint Resume](#15-an-toàn-dữ-liệu-hitl-snapshot-rollback--checkpoint-resume)
   - [1.6. Xử lý sự cố thường gặp (FAQ)](#16-xử-lý-sự-cố-thường-gặp-faq)
2. [Kiến trúc hệ thống & Cấu trúc Workspace](#2-kiến-trúc-hệ-thống--cấu-trúc-workspace)
3. [Cơ chế Manifest, Fork cá nhân & Tự động cập nhật](#3-cơ-chế-manifest-fork-cá-nhân--tự-động-cập-nhật)
4. [Hệ sinh thái Craft Apps & ArtCraft Suite (24 Ứng dụng)](#4-hệ-sinh-thái-craft-apps--artcraft-suite-24-ứng-dụng)
5. [Tổng hợp tính năng chính của EAA](#5-tổng-hợp-tính-năng-chính-của-eaa)
6. [Build từ mã nguồn & Bảng lệnh CLI `eaa`](#6-build-từ-mã-nguồn--bảng-lệnh-cli-eaa)
7. [Đồng bộ Fork & Cấu hình `manifest_url` nội bộ](#7-đồng-bộ-fork--cấu-hình-manifest_url-nội-bộ)
8. [Tự động cập nhật EAA, CI/CD Auto-Release & Cổng kiểm định ACEF v2.0](#8-tự-động-cập-nhật-eaa-cicd-auto-release--cổng-kiểm-định-acef-v20)
9. [Giấy phép (License)](#9-giấy-phép-license)

---

## 1. Bắt đầu nhanh & Hướng dẫn cho Người sử dụng

> 📖 Xem hướng dẫn chi tiết từng bước kèm **18 ảnh chụp màn hình minh họa** tại [**Hướng dẫn Sử dụng Toàn diện (`docs/USER_GUIDE_VI.md`)**](docs/USER_GUIDE_VI.md).

### 1.1. Cài đặt lần đầu & Setup Wizard 4 bước

1. **Tải bộ cài đặt mới nhất** từ mục **Releases** của repository (hiện tại là **`v0.4.17`**):
   - **Windows (x64):** tệp `*.exe` (NSIS chế độ `currentUser` — cài thẳng vào thư mục người dùng, **không hỏi quyền Admin**; dùng WebView2 có sẵn trên Windows 10/11).
   - **macOS:** tệp ảnh đĩa `*.dmg` (kéo **Enterprise AI Agent** vào `Applications`).
   - **Linux (x64):** tệp `*.AppImage` (chạy `chmod +x *.AppImage`; cần `libwebkit2gtk-4.1-0`).
   - **CLI độc lập & kiểm chứng:** mỗi bản release đều đính kèm thêm binary dòng lệnh `eaa` (`eaa.exe`, `eaa-macos-arm64`, `eaa-linux-x86_64`) và tệp `checksums-sha256.txt`.
2. **Hoàn tất Setup Wizard 4 bước** khi mở app lần đầu:
   - **Bước 1 — Chọn vai trò:** Tích chọn `office` (Văn phòng/Tài chính), `engineer` (CAD/3D), `designer` (Media/Marketing) hoặc `manager` (Quản lý).
   - **Bước 2 — Craft Apps:** EAA tự động tải và cấu hình các ứng dụng cần thiết theo vai trò (hoặc bấm **Chọn .exe...** nếu đã có sẵn file trên máy).
   - **Bước 3 — Kết nối AI (LLM):** Chọn **Ollama Cloud** (mặc định `https://ollama.com`, model `gpt-oss:120b`), **Local Ollama** (`http://localhost:11434`), hoặc **Scripted** (chạy thử offline). *(Nếu muốn dùng **Tài khoản Web $0** như ChatGPT/Claude/Gemini, bạn có thể bỏ qua bước nhập API Key rồi đăng nhập ở mục [1.3](#13-kết-nối-ai-3-cách--chuỗi-dự-phòng-fallback-chain).)*
   - **Bước 4 — Tri thức nội bộ:** Chọn thư mục chứa SOP, quy trình, đơn giá (hoặc để trống và thêm sau trong **Cài đặt → Source of Knowledge**), sau đó bấm **Hoàn tất cài đặt**.

**Thư mục dữ liệu User-Space** (mọi cấu hình, database, phiên WebView cô lập, snapshot và kết quả đầu ra đều nằm gọn tại đây):
- **Windows:** `%LOCALAPPDATA%\EnterpriseAIAgent\data`
- **macOS:** `~/Library/Application Support/EnterpriseAIAgent`
- **Linux:** `~/.local/share/enterpriseaiagent`

---

### 1.2. Tổng quan giao diện & Phím tắt

| Khu vực / Phím tắt | Chức năng |
|---|---|
| **`Copilot Chat`** | Giao diện 3 cột (kích thước cửa sổ tối thiểu `1024×680` được ép cả ở cấu hình lẫn runtime): **Sessions & Checkpoints** (trái) — **Khung chat theo trình tự thời gian, streaming `thoughtDelta` mượt mà, `ChatMarkdown`, kết quả Swarm inline & Artifact Preview** (giữa) — **RightInspectorPane** (phải: Sync Tools, chẩn đoán routing, telemetry & tối ưu tự học). |
| **`Control Board`** | Bảng Kanban theo dõi Job/Task theo thời gian thực (**Pause / Resume / Cancel / Retry / Rollback / Phê duyệt Tier 3**) và tab **Sơ đồ Swarm Multi-Agent**. |
| **Khu vực `Ứng dụng`** | Bấm trực tiếp vào biểu tượng Craft App (`Ready`/`Running`) trên Sidebar để mở GUI ứng dụng. Bấm **`+`** để cài thêm app. |
| **`Lệnh nhanh`** (`Ctrl+K` / `Ctrl+Space`) | Mở Command Palette ở bất kỳ màn hình nào để gõ lệnh và gửi thẳng vào Copilot Chat. |
| **Thu/mở Sidebar** (`Ctrl+B`) | Ẩn/hiện thanh điều hướng bên trái. |
| **`Cài đặt` (`SettingsHub`)** | Gồm **8 tab quản trị** (có cảnh báo bảo vệ thay đổi chưa lưu khi chuyển tab/sub-tab): **`Chung & LLM`** (kèm **`LocalReadinessCard`** tự nhận diện RAM/VRAM & Ollama Local), **`Flow Designer`**, **`Source of Knowledge`**, **`Tìm kiếm Web`**, **`Quy tắc Agent`**, **`Kỹ năng (Skills)`**, **`Business MCPs`**, **`Ứng dụng EAA`**. |

---

### 1.3. Kết nối AI (3 cách) & Chuỗi dự phòng (Fallback Chain)

Vào **Cài đặt → Chung & LLM**, bạn có 3 cách kết nối AI:

1. **Tài khoản Web (`$0` phí API — không cần API Key):**
   - Mở sub-tab **Tài khoản Web (Không cần API Key)** → bấm **Đăng nhập** trên thẻ **ChatGPT** (`web/chatgpt-default`), **Claude** (`web/claude-default`) hoặc **Gemini** (`web/gemini-default`).
   - Đăng nhập bình thường (hỗ trợ OAuth/SSO popup như Google, Apple, Microsoft, GitHub) trong cửa sổ WebView cô lập.
   - Khi vào đến giao diện chat, EAA tự chuyển trạng thái sang **Đã kết nối** và ẩn cửa sổ chạy nền.
   - Định tuyến chính xác từng provider (`ChatGPT`, `Claude`, `Gemini` không fallback nhầm sang provider khác), streaming ~60fps qua `web_bridge.js` (`16ms/128 ký tự`, hỗ trợ bộ giải mã protobuf **Gemini WebChannel** kèm xoay vòng GET 60s, nhãn dừng tiếng Việt và kiểm soát TTFT elapsed timeout), và dùng chung cho cả **Research Agent** (`WebSessionTransport` & route overrides).
   - *Lưu ý:* Bấm nút **`X`** trên cửa sổ WebView chỉ **ẩn xuống nền** để giữ phiên ấm. Muốn đổi tài khoản khác, bấm **Đăng xuất** ngay trong thẻ tài khoản Web để xóa sạch profile phiên cũ.
   - Nếu phiên hết hạn hoặc gặp CAPTCHA, EAA hiện **Attention Banner** phía trên Copilot Chat — bấm **Mở cửa sổ xác nhận** để hoàn tất rồi tiếp tục.
2. **API Keys / Đám mây:**
   - Chọn **Ollama Cloud**, **OpenAI / Compatible**, **Anthropic (Claude)**, **Google Gemini** hoặc **LLM Gateway** (`[gateway]`).
   - API Key được lưu bảo mật trong **OS Keychain** (`keyring`), hoặc tự nhận qua biến môi trường (`OLLAMA_API_KEY`, `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GEMINI_API_KEY` / `GOOGLE_API_KEY`).
   - Có thể cấu hình **tối đa 3 model bổ trợ (`[[llm.models]]`)**: Slot 1 `reasoning` (lập kế hoạch chính), Slot 2 `vision` (đọc ảnh/bản vẽ & `VisualVerifier`), Slot 3 `fast` (tóm tắt, phân loại nhanh).
3. **Mô hình Cục bộ (Local):**
   - Chọn **Local Ollama** (`http://localhost:11434`), **Local Bridge** (`http://127.0.0.1:11434` — Ollama/vLLM/LM Studio OpenAI-compatible) hoặc **Scripted** (test offline).

**Chuyển đổi nhanh & Chuỗi dự phòng (Fallback Chain):**
- Chọn model ngay dưới ô nhập liệu của **Copilot Chat** (hoặc trong **RightInspectorPane**) — menu **`ModelSelector`** chia rõ 3 nhóm (`Tài khoản Web`, `API Đám mây`, `Mô hình Cục bộ`) kèm chỉ báo **`circuitOpen`** thời gian thực.
- Thiết lập **Fallback Chain** trong **Cài đặt → Chung & LLM** (hoặc ngay trên **RightInspectorPane**) để EAA tự động chuyển sang route kế tiếp khi gặp Rate Limit (`HTTP 429`), hết phiên hoặc lỗi nhà cung cấp; LLM Gateway hỗ trợ **half-open circuit probe**, recovery budget và **LRU gateway cache**.

---

### 1.4. Các tác vụ hằng ngày thường dùng

- **Chat & Tạo tài liệu bằng Craft Apps:**
  1. Trong **Copilot Chat**, bấm **Đính kèm...** (nếu có file đầu vào) hoặc **Workspace...** (nếu muốn đổi thư mục lưu kết quả).
  2. Gõ yêu cầu bằng tiếng Việt/Anh (`Enter` để gửi, `Shift+Enter` để xuống dòng). EAA tự định tuyến đúng Craft App và tool tối giản cần thiết.
  3. Theo dõi tiến độ qua **`ExecutionPlanTracker`**; kết hợp các native Office/CAD builders (`md_to_docx`, `xlsx_builder`, `pptx_builder`, `doc__floorplan_to_dxf`, `doc__floorplan_to_solid`, `doc__dxf_qto` kèm `wall_surface_basis` / `estimated_wall_centerline_m`) cùng **0-token Deliverable QA Gate** chặn file rỗng, placeholder `[TBD]` hoặc lỗi công thức Excel (`#REF!`, `#DIV/0!`) trước khi hoàn tất; hỗ trợ **hỏi làm rõ có cấu trúc (`awaiting_input` / `eaa reply`)**, **dự án thiết kế đa phiên bền vững** (lưu revision, diff, forward-revert không mất lịch sử) và xem trước kết quả ngay trong **`ArtifactPreviewPanel`** (hoặc bấm `↗` mở bằng ứng dụng ArtCraft).
  4. Sau khi hoàn tất, bấm **Lưu Flow** để biến chuỗi bước vừa chạy thành quy trình tái sử dụng.
- **Chạy Multi-Agent Swarm (tác vụ phức tạp):**
  - Tích chọn **Chế độ Swarm (Đa Agent)** dưới ô chat → nhập mục tiêu → bấm **Chạy Swarm**. Kết quả tổng hợp hiển thị **inline ngay trong Copilot Chat**, đồng thời theo dõi topology trực tiếp tại **Control Board → Sơ đồ Swarm Multi-Agent**.
  - `Skill-Improver` chạy nền và hiển thị **action card** ngay trong chat (hoặc trong **Cài đặt → Kỹ năng**) để bạn duyệt áp dụng hoặc bỏ qua.
- **Tìm kiếm Web chuyên sâu (Research Agent — kiến trúc đa tầng kiểu Antigravity):**
  - Tự động nhận diện các câu hỏi cần dữ liệu trực tiếp / tổng hợp bên ngoài bằng tiếng Việt & Anh (giá vàng, tỷ giá, lãi suất, tin tức mới, so sánh...) trong khi vẫn giữ guard cho tác vụ thuần cục bộ; hỗ trợ bộ lọc `days`, `topic`, `language`, `include_domains`, `exclude_domains`.
  - **Thứ tự ưu tiên & failover tự động** (cấu hình thêm trong **Cài đặt → Tìm kiếm Web**): **API trả phí (`Tavily`, `Exa`, `Brave`, `SearXNG`) → `Ollama Web Search` (dùng sẵn `OLLAMA_API_KEY`, kèm `content` pre-fetched) → `Google News RSS` (VN/EN) + `Bing Web/News RSS` → `Wikipedia` (`vi`/`en`) & DuckDuckGo Instant Answer → `Hidden Browser` (WebView2 qua plugin Tauri v2 `research-bridge` tối thiểu quyền) → `DuckDuckGo Lite`**.
  - **`SearchRouter` được cache xuyên phiên** (`Semaphore` theo provider, **circuit breaker TTL 90s** cho `429`/`202`/CAPTCHA/TLS, **TTL query cache 5 phút**, **RRF fusion & domain diversity**).
  - **`SafeWebFetcher` chịu lỗi mạng**: ưu tiên **IPv4-first** (tránh lỗi reset IPv6 CloudFront), SSRF hỗ trợ proxy, tự gỡ bọc URL Markdown (`[url](url)`), trích xuất **`XML/RSS/Atom` → Markdown**, bật `allow_pdf_handoff`, và tự fallback sang Hidden Browser / `ollama.com/api/web_fetch` khi gặp `401`/`403`/`429`/`503`/tarpit.
  - **Tổng hợp lặp có trích dẫn (Iterative Multi-Step Synthesis):** phân rã truy vấn theo ngôn ngữ VN/EN, fast-path nội dung pre-fetched khỏi fetch trùng, **vòng lặp gap-analysis** (`1` vòng Quick / `2` vòng Deep), ngân sách bằng chứng `24–32` chunks × `1,200` ký tự, kiểm chứng trích dẫn `[n]` khớp `## Sources`, lưu thẳng vào Knowledge Base qua **`ResearchSourceCards`**, và chẩn đoán kết nối qua Tauri command `research_diagnose_connectivity`.
- **Nạp tri thức nội bộ (`Source of Knowledge`):**
  - Vào **Cài đặt → Source of Knowledge** → bấm **+ Thêm Watch Folder** để lập chỉ mục `.md`, `.txt`, `.csv`, `.tsv` (native) và `.pdf`, `.docx`/`.doc`/`.odt`/`.rtf`, `.xlsx`, `.pptx` (trích xuất qua Craft CLI).
  - Hỗ trợ **fast-ingestion CRUD** (thêm/xem/sửa/xóa mục tri thức nhanh), **Backup DB**, **Export / Merge / Restore `.eaa-kb`** (luôn tự tạo pre-restore snapshot trước khi ghi đè) và **Dọn nguồn web hết hạn**.
- **Thiết kế & Chạy Visual Flow (`Flow Designer`):**
  - Vào **Cài đặt → Flow Designer**, chọn một trong **8 flow mẫu** (`pdf-grid-word`, `mail-triage`, `business-jira-triage`, `cad-qto`, `media-brief-review`, `video-vfx-pipeline`, `meeting-notes-actions`, `doc-to-deck`) hoặc tạo flow mới, kéo-thả 6 nhóm node và bấm **Chạy Flow**.
- **Quản lý Kỹ năng, Quy tắc & Business MCPs:**
  - **Kỹ năng (`SKILL.md`):** **11 kỹ năng tích hợp** (7 workflow gồm cả `vfx-motion-compositing`, `media-campaign-production`, `cad-quantity-takeoff` + 4 định dạng `docx`/`xlsx`/`pptx`/`pdf`). Tạo mới, Import hoặc sửa trực tiếp Markdown/YAML frontmatter; hỗ trợ trường `model:` để ghi đè model ưu tiên cho từng kỹ năng.
  - **Quy tắc Agent:** **15 quy tắc mặc định** — quy chuẩn bắt buộc chung (`general`), `board`, hoặc riêng từng Craft App (`word`, `grid`, `deck`, `pdf`, `mail`, `note`, `cad`, `solid`, `photo`, `vector`, `fig`, `film`, `effect`).
  - **Business MCPs:** Kết nối Jira, ERP, CRM qua `Streamable HTTP`, `SSE` hoặc `stdio` (hỗ trợ `Bearer`, `API Key`, `OAuth 2.0 PKCE` lưu OS Keychain), gạt quyền từng tool (`ReadOnly` / `Duyệt Tier 3` / `Tắt`).
- **Tối ưu Routing tự học (`.eaa-opt`):**
  - Mở **`RightInspectorPane`** để **Sync Tools**, chạy **Diagnose Routing**, duyệt đề xuất tự tối ưu (**Approve** / **Undo Last Optimization**) hoặc **Export / Import Pack `.eaa-opt`** chia sẻ giữa các máy.

---

### 1.5. An toàn dữ liệu: HITL, Snapshot Rollback & Checkpoint Resume

Chọn **Cấp độ xác nhận người dùng (HITL)** trong **Cài đặt → Chung & LLM**:
- **`system_only`:** Chỉ tạm dừng hỏi khi chạy lệnh hệ thống/OS/process/registry, checkpoint trung gian, hoặc thao tác ngoại lai khi dữ liệu bị đánh dấu không tin cậy (`tainted`).
- **`balanced` *(mặc định khuyên dùng)*:** Các công cụ Craft Apps chạy mượt mà kèm Pre-Execution Snapshot; dừng hỏi khi có lệnh hệ thống, gửi email/tin nhắn/ghi dữ liệu Business MCP (`ExternalSideEffect`), hoặc checkpoint trung gian.
- **`strict`:** Hỏi phê duyệt cho cả các thao tác xóa/ghi đè/in ấn trong Craft Apps.

Khi dừng chờ duyệt, **`HitlApprovalModal`** hiển thị chi tiết tham số JSON, danh sách snapshot (BLAKE3 + zstd) và cảnh báo **`PROMPT INJECTION RISK`** (nếu có). Bạn có thể **Phê duyệt & Tiếp tục**, **Để sau**, hoặc **Từ chối & Rollback Snapshot**.
- **Rollback bất kỳ lúc nào:** Bấm **Rollback Snapshots** trong `Copilot Chat` hoặc **Hoàn tác toàn bộ** trên `Control Board`.
- **Khôi phục phiên gián đoạn:** Mở cột trái `Copilot Chat` → tab **Checkpoints** → bấm **Resume**.
- **MCP Security Sandbox & Cô lập Tauri v2:** Áp dụng **`PathJail`** (chặn đường dẫn thoát `\\?\`, `C:rel`, symlink escape), lọc biến môi trường theo danh sách cho phép (**`BASELINE_ENV_ALLOWLIST`**), **ghim chữ ký SHA-256 cho schema MCP (`SchemaPinning`)**, giới hạn kích thước khung **`16 MiB`**, và cấp quyền **ACL Tauri v2 tối thiểu** cho các cửa sổ remote-origin qua `web-bridge` và `research-bridge`.

---

### 1.6. Xử lý sự cố thường gặp (FAQ)

| Tình huống | Nguyên nhân & Cách khắc phục |
|---|---|
| **Tài khoản Web báo `Cần xác nhận lại` hoặc lỗi CAPTCHA / 401 / 403** | Bấm **Mở cửa sổ xác nhận** trên Attention Banner (hoặc **Xác minh ngay** trong **Cài đặt → Chung & LLM → Tài khoản Web**), giải CAPTCHA / đăng nhập lại. Nếu web đổi giao diện DOM, có thể cập nhật `<data_dir>/web_adapters.toml` mà không cần build lại app (khởi động lại EAA để áp dụng). |
| **Muốn đổi sang tài khoản ChatGPT / Claude / Gemini khác** | Bấm nút `X` chỉ ẩn cửa sổ WebView. Hãy vào **Cài đặt → Chung & LLM → Tài khoản Web** → bấm **Đăng xuất** để xóa `web_profiles/<provider>/`, rồi bấm **Đăng nhập** lại. |
| **Tài liệu trong Knowledge Base bị kẹt ở `Pending CLI`** | Craft CLI tương ứng (`wordcraft-cli`, `pdfcraft-cli`, `gridcraft-cli`, `deckcraft-cli`) chưa cài. Vào **Cài đặt → Ứng dụng EAA** và bấm **Cài bản mới nhất** (hoặc **Chọn file .exe**). |
| **Cảnh báo `Chưa có Vision Model`** | Thêm Slot 2 với vai trò `vision` (vd `gemma4:31b`) và tích **Hỗ trợ Vision / đọc ảnh** trong **Cài đặt → Chung & LLM**, sau đó bấm **Lưu cài đặt**. |
| **Business MCP báo lỗi xác thực hoặc không thấy tool** | Kiểm tra lại Transport, Endpoint và API Key/Token trong **Cài đặt → Business MCPs**, bấm **Kiểm tra & Quét Tools**, sau đó vào **`RightInspectorPane`** bấm **Sync Tools**. |
| **Tìm kiếm Web không kết nối / lỗi mạng doanh nghiệp** | Chạy chẩn đoán `research_diagnose_connectivity` (kiểm tra thứ tự route, trạng thái cooldown, proxy và biến môi trường `OLLAMA_API_KEY`). Nếu không có API key, EAA tự fallback sang **Google News RSS**, **Bing RSS**, **Wikipedia** và **Hidden Browser** (`research-bridge`). Với mạng sau proxy doanh nghiệp, khai báo `EAA_RESEARCH_PROXY` hoặc `HTTPS_PROXY`. |
| **Linux AppImage không mở được** | Cài `libwebkit2gtk-4.1-0` (`sudo apt-get install -y libwebkit2gtk-4.1-0`) và cấp quyền thực thi `chmod +x *.AppImage`. |

---

## 2. Kiến trúc hệ thống & Cấu trúc Workspace

EAA sử dụng kiến trúc **Dual-DB** tách biệt hoàn toàn dữ liệu vận hành (`eaa_system.db`) và kho tri thức (`eaa_knowledge.db`), kết hợp chỉ mục công cụ nhị phân zero-SQLite (`tools_index.bin`, `routing_cache.bin`).

| Thành phần | Vai trò |
|---|---|
| `crates/agent-types` | Kiểu dữ liệu dùng chung (`Job`, `JobStatus`, `PermissionTier`, `FlowGraph`, `McpServerConfig`, `AppConfig`, `CraftConfig`, `EaaUpdateConfig`, `SkillDocument`, `SwarmRun`). |
| `crates/agent-llm` | Trait `LlmProvider`, `OllamaProvider` (Ollama Cloud mặc định `gpt-oss:120b` / dự phòng `deepseek-v4.1-flash`, Ollama Local, Vision `images`), `OpenAiCompatibleProvider` (tái sử dụng connection pool) và `ScriptedProvider`. |
| `crates/llm-gateway` | Gateway định tuyến LLM đa nhà cung cấp (`openai`, `anthropic`, `gemini`, `ollama`, `openai_compatible`, `web_account`), retry, fallback routes, circuit breaker (kèm **half-open probe** & recovery budget), **LRU gateway cache**, **TTFT elapsed timeout**, prompt caching, zero-clone single-route dispatch, typed Anthropic SSE & zero-Vec SSE/NDJSON streaming, O(N) `StreamXmlToolParser`, `scope_job_id` attribution, `spawn_blocking` local embedding và theo dõi chi phí/token. |
| `crates/agent-mcp` | `McpTransport` (`StdioMcpClient`, `HttpMcpClient` dùng chung pool HTTP/SSE hỗ trợ Streamable HTTP, SSE, Bearer/API Key, OAuth 2.0 PKCE), **`PathJail`**, **`sandbox` (`BASELINE_ENV_ALLOWLIST`)**, **SHA-256 `schema_pinning`**, `file_handoff`, giới hạn khung `16 MiB`, `McpCapabilityCache` và `McpSupervisor` (lazy spawn, timeout theo server, auto-restart, idle shutdown). |
| `crates/mcp-router` | Bộ định tuyến & tối ưu danh mục MCP tools (**310** bundled Tier-1 tools / **15** apps: `cad`, `craft-anything`, `deck`, `effect`, `fig`, `film`, `grid`, `mail`, `note`, `pdf`, `photo`, `solid`, `vector`, `word`, `zalo`; **220** overrides song ngữ; **9,638** Tier-2 subtools; `fast_resolver`, `subtool_index`, `command_guard`, `sticky`, `retriever`, `optimization_pack` `.eaa-opt`, `diagnostics`) kèm cache `meta_tools`/`ToolRegistry` specs. |
| `crates/research-agent` | Research Agent đa tầng kiểu Antigravity: `http.rs` (pooled client, `rustls-tls-native-roots`, `system-proxy`, `charset`, `deflate`/`zstd`, giữ nguyên error chain `.source()`), search backends (`Tavily`, `Exa`, `Brave`, `SearXNG`, **`OllamaWebSearch`**, **`RssSearch`**, **`Wikipedia`/DDG IA**, `HiddenBrowser`, `DuckDuckGoLite`), `SearchRouter` (semaphore, circuit breaker TTL 90s, query cache 5 phút, RRF fusion), `SafeWebFetcher` (IPv4-first, proxy-aware SSRF, unwrap Markdown URL, XML/RSS/Atom → Markdown, `ollama_web_fetch` fallback) và `orchestrator.rs` (phân rã VN/EN, fast-path pre-fetched, vòng lặp gap-analysis, kiểm chứng trích dẫn `[n]`). |
| `crates/agent-storage` | Lưu trữ SQLite WAL `eaa_system.db` (`jobs`, `job_steps`, `approvals`, `snapshots`, `tasks`, `mail_seen`, `swarms`, `chat_sessions`, `chat_logs`, `checkpoints`, `web_provider_accounts`, `research_providers`, `routing_proposals`, telemetry) dùng `prepare_cached` & index cho các truy vấn nóng, `SnapshotStore` (**BLAKE3 + zstd**), và OS Keychain (`keyring`). |
| `crates/agent-knowledge` | Dual-DB Hybrid RAG riêng trong `eaa_knowledge.db`: **SQLite FTS5 BM25 + vector embedding 384 chiều (`sqlite-vec`)** trộn qua RRF, truy vấn `spawn_blocking`, cache O(1) theo `(mutation_epoch, data_version)`, Watch Folders, Craft CLI extraction và gói `.eaa-kb`. |
| `crates/agent-flows` | Trình biên dịch DAG (`validate_graph` kiểm tra chu trình bằng Kahn topological sort, `compile_graph`, `extract_triggers`), `FlowStore` (Export/Import JSON & YAML) và **8 flow mẫu tích hợp** (gồm `video-vfx-pipeline`). |
| `crates/agent-harness` | Vòng chạy bền bỉ `Harness::run_job`, `PolicyEngine` (`hitl_level`), `LoopDetector`, `ContextManager` (**KV-cache prompt prefix freeze**, early **68%** auto-compaction, **Save-Early checkpoint**, chunking & ước lượng token JSON zero-alloc), **`DeliverableGate`** (0-token pre-eval QA gate), `md_to_docx`/`xlsx_builder`/`pptx_builder`, `StructuralVerifier`, `VisualVerifier`, `DomainVerifier`, `Prompt Injection Guard`, `SkillProposalGuard`, `research_tools.rs`, `Swarm` orchestrator, trace JSONL, `spawn_blocking` cho fs/CPU/BLAKE3/render PNG và thực thi song song tool đọc & Vision LLM (`join_all`). |
| `crates/craft-installer` | Phân giải bản phát hành không chạm GitHub API rate limit (`resolve_latest_release`), kiểm chứng SHA-256, giải nén an toàn trong user-space và dọn dẹp phiên bản cũ. |
| `crates/agent-runtime` | Tầng dịch vụ dùng chung giữa CLI và Desktop App (`AgentRuntime`, Role Packs, Knowledge Templates, Intent Router, **`LocalReadiness`**, **`training_export.rs`** Trace-to-LoRA JSONL, **`research_service.rs`** cache `SearchRouter`/`SafeWebFetcher` + `diagnose_research_connectivity`, Swarm `job_id` attribution scoping, MailCraft polling, Rules/Skills/Flows/Swarm/Craft Apps). |
| `crates/eval-suite` | Bộ kiểm thử đánh giá & cổng hợp đồng kiến trúc (`acef_contract_gate`, `sqlite_isolation`, `golden_evals`, `atomic_facade_evals`, `domain_partition_benchmarks`, `offline_tool_calling_benchmark`, `session7_llm_gateway_e2e`, `session10_optimization_pack_e2e`). |
| `crates/mock-craft-mcp` | MCP server giả lập phục vụ kiểm thử & demo (stdio cho Craft Apps và `--http-bind` / `--sse` / `--api-key` cho Jira/ERP demo). |
| `crates/agent-cli` | Binary dòng lệnh `eaa` (gồm cả `eval-local` xuất submission ACEF v2.0 và `export-training-data`). |
| `apps/enterprise-desktop` | Ứng dụng Desktop **Tauri v2 + React + TypeScript** (`v0.4.14+`, release mới nhất `v0.4.17`), gồm `WebAccountProvider` (`web_adapters.toml`, `web_bridge.js`, Gemini WebChannel decoder), `hidden_browser.rs` (plugin `research-bridge` tối thiểu quyền, anti-throttle, SERP hydration), ép kích thước tối thiểu `1024×680`, `LocalReadinessCard`, `ChatMarkdown`, `CopilotChat` chronological & memoized, `SwarmTopologyView` throttled, non-blocking Tauri IPC & gom `ThoughtDelta`, `SettingsHub` 8 tab, Setup Wizard 4 bước và tự cập nhật EAA (`self_updater.rs`, `EaaUpdateNotice.tsx`). |

---

## 3. Cơ chế Manifest, Fork cá nhân & Tự động cập nhật

### 3.1. Manifest tích hợp sẵn & Tùy chọn `manifest_url` nội bộ

- **Manifest tích hợp sẵn (`crates/craft-installer/craft-manifest.toml`):** Đóng gói trực tiếp qua `AppManifest::bundled()`, định nghĩa đầy đủ **14 ứng dụng cốt lõi (`[[apps]]`)** và **10 ứng dụng ArtCraft Suite mở rộng (`[[extra_apps]]`)** = **24 ứng dụng**.
- **Tùy chọn `manifest_url` doanh nghiệp:** Khai báo `[craft].manifest_url` trong `config.toml` (hoặc nhập trực tiếp trong **Cài đặt → Chung & LLM**) để trỏ tới manifest TOML/JSON nội bộ.

### 3.2. Chuỗi ưu tiên Fork-first → Upstream → Manifest tĩnh

Khi cài đặt hoặc kiểm tra cập nhật (`resolve_latest_release`), `craft-installer` thực hiện:
1. **Ưu tiên Fork cá nhân (`source_kind = "fork"`):** Thử `entry.repo` (`cuongdm75/<repo>`).
2. **Fallback Upstream chính thức (`source_kind = "upstream"`):** Nếu fork chưa phát hành release, tự chuyển sang `entry.upstream_repo`.
3. **Fallback Manifest tĩnh (`source_kind = "manifest"`):** Nếu cả hai tuyến mạng không khả dụng, dùng URL và SHA-256 ghim trong `targets.<os>`.

**Tuyến tải tối ưu (Quota-free):**
- Đọc tag mới nhất qua `GET https://github.com/{repo}/releases/latest` (theo redirect `/releases/tag/<tag>`), sau đó tải `SHA256SUMS.txt`. Nếu repo chỉ có prerelease hoặc chưa có `SHA256SUMS.txt`, tự fallback sang GitHub API (`releases?per_page=5`, hỗ trợ `GITHUB_TOKEN`).
- Chọn gói cài đặt tốt nhất theo OS/CPU (Windows ưu tiên `*-portable.zip` chứa cả CLI MCP và GUI; macOS ưu tiên `*-macos-universal.zip`; Linux ưu tiên `*-linux-{arch}.tar.gz`).
- Kiểm chứng **SHA-256**, chống **zip-slip / path-traversal**, giải nén vào `apps/<app>/<version>/` theo cơ chế atomic rename.

### 3.3. Tự động kiểm tra và cập nhật khi khởi động (`auto_update_on_startup`)

Trong `config.toml` mục `[craft]`, `auto_update_on_startup` mặc định là **`true`**. Khi khởi động, EAA kiểm tra đồng thời (tối đa 6 kết nối song song) phiên bản mới nhất của các Craft Apps; nếu bật sẽ tự tải, nâng cấp, làm mới `McpSupervisor` và dọn dẹp phiên bản cũ (`cleanup_old_versions`).

---

## 4. Hệ sinh thái Craft Apps & ArtCraft Suite (24 Ứng dụng)

### 4.1. 14 Ứng dụng cốt lõi (`[[apps]]`)

| Tên App | Mã App | Vai trò trong EAA | Phiên bản Manifest | Repo Fork (`cuongdm75/*`) | Repo Upstream |
|---|---|---|---|---|---|
| **WordCraft** | `word` | Soạn thảo văn bản, báo cáo `.docx` / `.md` | `0.22.0` | [`cuongdm75/wordcraft`](https://github.com/cuongdm75/wordcraft) | [`storytold/wordcraft`](https://github.com/storytold/wordcraft) |
| **GridCraft** | `grid` | Bảng tính, công thức Excel & dự toán `.xlsx` / `.csv` | `0.20.0` | [`cuongdm75/gridcraft`](https://github.com/cuongdm75/gridcraft) | [`storytold/gridcraft`](https://github.com/storytold/gridcraft) |
| **DeckCraft** | `deck` | Tạo và trình bày slide thuyết trình `.pptx` | `0.21.0` | [`cuongdm75/deckcraft`](https://github.com/cuongdm75/deckcraft) | [`storytold/deckcraft`](https://github.com/storytold/deckcraft) |
| **PdfCraft** | `pdf` | Đọc, trích xuất bảng, OCR, render trang & xử lý `.pdf` *(Windows fork 224 MCP tools + `vectors/export-dxf`; macOS/Linux fallback upstream `0.23.2`)* | `0.23.1-vector.1` | [`cuongdm75/pdfcraft`](https://github.com/cuongdm75/pdfcraft) | [`storytold/pdfcraft`](https://github.com/storytold/pdfcraft) |
| **MailCraft** | `mail` | Đọc hộp thư, phân loại email & soạn/gửi thư (Tier 3) | `0.19.0` | [`cuongdm75/mailcraft`](https://github.com/cuongdm75/mailcraft) | [`UCSLabs/mailcraft`](https://github.com/UCSLabs/mailcraft) |
| **NoteCraft** | `note` | Ghi chú, tổng hợp biên bản họp & action items | `0.0.44` | [`cuongdm75/notecraft`](https://github.com/cuongdm75/notecraft) | [`AlienTechSoftware/notecraft`](https://github.com/AlienTechSoftware/notecraft) |
| **CADCraft** | `cad` | Kiểm tra bản vẽ kỹ thuật 2D, layer & bóc tách khối lượng | `0.22.1` | [`cuongdm75/cadcraft`](https://github.com/cuongdm75/cadcraft) | [`storytold/cadcraft`](https://github.com/storytold/cadcraft) |
| **SolidCraft** | `solid` | Mô hình 3D, kiểm tra va chạm hình học & xuất BOM | `0.74.0` | [`cuongdm75/solidcraft`](https://github.com/cuongdm75/solidcraft) | [`tangency-labs/solidcraft`](https://github.com/tangency-labs/solidcraft) |
| **PhotoCraft** | `photo` | Chỉnh sửa ảnh, xử lý media & kiểm tra bảng màu | `0.24.6` | [`cuongdm75/photocraft`](https://github.com/cuongdm75/photocraft) | [`storytold/photocraft`](https://github.com/storytold/photocraft) |
| **VectorCraft** | `vector` | Thiết kế đồ họa vector & xuất/kiểm chứng `.svg` | `0.27.0` | [`cuongdm75/vectorcraft`](https://github.com/cuongdm75/vectorcraft) | [`storytold/vectorcraft`](https://github.com/storytold/vectorcraft) |
| **FigCraft** | `fig` | Thiết kế giao diện UI/UX, wireframe & prototype | `0.21.0` | [`cuongdm75/figcraft`](https://github.com/cuongdm75/figcraft) | [`storytold/figcraft`](https://github.com/storytold/figcraft) |
| **FilmCraft** | `film` | Biên tập video NLE (cắt/ghép/nối video, transitions, màu `lumetri`, âm thanh/ducking, phụ đề `.srt`, xuất H.264/ProRes, liên thông alpha với EffectCraft) | `0.21.1` | [`cuongdm75/filmcraft`](https://github.com/cuongdm75/filmcraft) | [`storytold/filmcraft`](https://github.com/storytold/filmcraft) |
| **Skylark** | `skylark` | Tiện ích GUI đi kèm *(không có MCP)* | `0.0.1` | [`cuongdm75/Skylark`](https://github.com/cuongdm75/Skylark) | — |
| **Zalo Lite** | `zalo` | Nhắn tin / tích hợp Zalo (MCP `--mcp`) | `0.2.0` | [`cuongdm75/ctdozlite`](https://github.com/cuongdm75/ctdozlite) | [`ctdoteam1110/ctdozlite`](https://github.com/ctdoteam1110/ctdozlite) |

> **Phân bổ theo Role Packs (`crates/agent-runtime/src/roles.rs`):**
> - **Văn phòng / Hành chính / Tài chính (`office`):** `word`, `grid`, `deck`, `pdf`, `mail`, `note`
> - **Kỹ sư thiết kế (`engineer`):** `cad`, `solid`, `pdf`, `grid`, `word`, `mail` *(các app nặng có timeout mặc định `120s`)*
> - **Designer / Media / Marketing (`designer`):** `photo`, `vector`, `fig`, `film`, `effect`, `deck`, `mail`
> - **Quản lý / Điều phối (`manager`):** `mail`, `word`, `grid`, `pdf`

### 4.2. 10 Ứng dụng ArtCraft Suite mở rộng (`[[extra_apps]]`)

| Tên App | Mã App | Vai trò / Ghi chú | Phiên bản Manifest | Repo Fork (`cuongdm75/*`) | Repo Upstream |
|---|---|---|---|---|---|
| **LightCraft** | `light` | Chỉnh sáng & hậu kỳ ảnh RAW | `0.24.0` | [`cuongdm75/lightcraft`](https://github.com/cuongdm75/lightcraft) | [`storytold/lightcraft`](https://github.com/storytold/lightcraft) |
| **EffectCraft** | `effect` | VFX, motion graphics, keyframes, masks, **308 effects 32-bpc**, liên thông alpha-overlay với FilmCraft | `0.27.0` | [`cuongdm75/effectcraft`](https://github.com/cuongdm75/effectcraft) | [`storytold/effectcraft`](https://github.com/storytold/effectcraft) |
| **AniCraft** | `ani` | Hoạt hình 2D | `0.3.0` | [`cuongdm75/anicraft`](https://github.com/cuongdm75/anicraft) | [`storytold/anicraft`](https://github.com/storytold/anicraft) |
| **DesignCraft** | `design` | Dàn trang / xuất bản thiết kế | `0.23.0` | [`cuongdm75/designcraft`](https://github.com/cuongdm75/designcraft) | [`storytold/designcraft`](https://github.com/storytold/designcraft) |
| **SoundCraft** | `sound` | Biên tập & xử lý âm thanh | `0.21.0` | [`cuongdm75/soundcraft`](https://github.com/cuongdm75/soundcraft) | [`storytold/soundcraft`](https://github.com/storytold/soundcraft) |
| **TextureCraft** | `texture` | Tạo & chỉnh sửa texture 3D | `0.7.4` | [`cuongdm75/texturecraft`](https://github.com/cuongdm75/texturecraft) | [`storytold/texturecraft`](https://github.com/storytold/texturecraft) |
| **MaterialCraft** | `material` | Tạo & quản lý vật liệu PBR | `0.5.0` | [`cuongdm75/materialcraft`](https://github.com/cuongdm75/materialcraft) | [`storytold/materialcraft`](https://github.com/storytold/materialcraft) |
| **Craft Anything** | `craft-anything` | Điều tra & reverse engineering phần mềm | `0.7.0` | [`cuongdm75/craft-anything`](https://github.com/cuongdm75/craft-anything) | [`storytold/craft-anything`](https://github.com/storytold/craft-anything) |
| **StencilCraft** | `stencil` | Thiết kế mẫu stencil / in cắt | `0.1.1` | [`cuongdm75/stencilcraft`](https://github.com/cuongdm75/stencilcraft) | [`storytold/stencilcraft`](https://github.com/storytold/stencilcraft) |
| **LoopCraft** | `loop` | Tạo vòng lặp âm thanh / media | `0.1.1-nightly.*` | [`cuongdm75/loopcraft`](https://github.com/cuongdm75/loopcraft) | [`storytold/loopcraft`](https://github.com/storytold/loopcraft) |

---

## 5. Tổng hợp tính năng chính của EAA

1. **LLM Gateway & Tài khoản Web `$0`:** Định tuyến đa nhà cung cấp (`openai`, `anthropic`, `gemini`, `ollama`, `local_bridge`, `web_account`), fallback chain, circuit breaker, prompt caching, cost accounting, và đăng nhập trực tiếp ChatGPT/Claude/Gemini qua WebView cô lập (`web_adapters.toml` hot-load không cần build lại).
2. **Đa Model LLM (tối đa 3 slot) & ghi đè `model:` trong `SKILL.md`:** Kết hợp `reasoning`, `vision` và `fast`; giá trị `model:` trong `SKILL.md` ưu tiên ghi đè model mặc định khi kỹ năng được kích hoạt.
3. **Multi-Agent Swarm inline & Skill-Improver chạy nền:** Phân rã và điều phối nhiều agent song song (`Orchestrator → Worker Waves → Evaluator → Skill-Improver`), hiển thị kết quả inline trong Copilot Chat kèm action card duyệt cải tiến kỹ năng và sơ đồ topology trên Control Board.
4. **Research Agent đa tầng kiểu Antigravity:** Tìm kiếm & tổng hợp tự động qua chuỗi ưu tiên **API trả phí → `Ollama Web Search` → `Google News/Bing RSS` → `Wikipedia`/DDG IA → `Hidden Browser` (`research-bridge`) → `DDG Lite`**, kèm circuit breaker 90s, TTL cache 5 phút, RRF fusion, IPv4-first SSRF, trích xuất XML/RSS/Atom → Markdown, fallback `ollama_web_fetch`, vòng lặp gap-analysis và kiểm chứng trích dẫn `[n]`.
5. **Visual Flow Designer (DAG):** Kéo-thả 6 nhóm node, kiểm tra chu trình bằng Kahn topological sort, trigger `Manual` / `File Watcher` / `Mail` / `Cron`, Export/Import JSON & YAML, và **8 flow mẫu tích hợp** (gồm `video-vfx-pipeline`).
6. **Dual-DB Hybrid RAG (`eaa_knowledge.db`):** SQLite FTS5 BM25 + vector embedding 384 chiều (`sqlite-vec`) qua RRF, fast-ingestion CRUD, Watch Folders hỗ trợ trích xuất qua Craft CLI, sao lưu/xuất/gộp/khôi phục gói `.eaa-kb`.
7. **Dynamic MCP Tool Routing & Self-Tuning (`.eaa-opt`):** Danh mục bundled **310 Tier-1 tools / 15 apps**, **220 overrides song ngữ**, **9,638 Tier-2 subtools**, chỉ mục `bincode` zero-SQLite (`tools_index.bin`, `routing_cache.bin`), công cụ `Diagnose Routing`, đề xuất tự tối ưu 1 chạm (`Undo Last Optimization`) và chia sẻ gói `.eaa-opt`.
8. **Claude-compatible Skills & Agent Rules:** **11 kỹ năng tích hợp** chuẩn `SKILL.md` (YAML frontmatter, gồm `vfx-motion-compositing`), tự chuẩn hóa dấu tiếng Việt (`fold_vietnamese_ascii`) và **15 quy tắc mặc định** theo phạm vi `general`, `board`, hoặc từng Craft App (gồm `film` & `effect`).
9. **External Business MCPs:** Kết nối Stdio / Streamable HTTP / SSE với Bearer, API Key và OAuth 2.0 PKCE (lưu OS Keychain), gạt quyền từng tool.
10. **Visual, CAD QTO, Domain Verifiers & 0-token `DeliverableGate`:** Bóc tách khối lượng CAD xác định (`doc__dxf_qto`), native Office builders (`md_to_docx`, `xlsx_builder`, `pptx_builder`), `DeliverableGate` chặn stub/file rỗng/lỗi công thức Excel trước LLM Evaluator, `StructuralVerifier` (`.docx`/`.xlsx`/`.pptx`/`.pdf`), `VisualVerifier` (CAD/PDF render PNG + Vision LLM), và `DomainVerifier` 0-token (`.svg`, `.srt`, `.csv` dự toán/BOM).
11. **Tích hợp sâu FilmCraft & EffectCraft:** Phân định rõ NLE timeline (**FilmCraft `0.21.1`**) vs VFX/motion graphics (**EffectCraft `0.27.0`**), hỗ trợ batch stdin (`run - --save` / `run --commands -`), guard chặn cờ MCP sai/tool giả, và liên thông alpha-overlay (ProRes 4444 MOV / PNG Sequence RGBA / WebM VP9 RGBA). Xem [`docs/filmcraft_effectcraft_guide.md`](docs/filmcraft_effectcraft_guide.md).
12. **An toàn, Sandbox & Khôi phục:** 3 cấp `hitl_level` (`system_only`, `balanced`, `strict`), **`PathJail`**, env scrubbing (`BASELINE_ENV_ALLOWLIST`), **SHA-256 `SchemaPinning`**, giới hạn khung MCP `16 MiB`, Tauri v2 remote-origin ACL tối thiểu (`web-bridge`, `research-bridge`), Pre-Execution Snapshot (**BLAKE3 + zstd**), Rollback 1 chạm, Checkpoint Resume và **Prompt Injection Guard**.
13. **Hiệu năng & Độ mượt End-to-End (API & Web LLM + Craft MCP):** Tối ưu xuyên suốt từ backend tới UI — zero-clone dispatch, typed Anthropic SSE & zero-Vec streaming ở `llm-gateway`; streaming ~60fps qua `web_bridge.js`, Gemini WebChannel protobuf decoder, bỏ chọn model lặp & `std::sync::Mutex` ở `web_transport.rs`; cache schema/spec `meta_tools`/`ToolRegistry`, lazy `tool_is_safe_to_retry`, gom lưu warmup và HTTP/SSE pool ở Craft MCP/Router; SQLite WAL `prepare_cached` kèm index & cache RAG O(1); `spawn_blocking` cho fs/CPU/BLAKE3/render PNG và `join_all` song song trong Harness; cùng `CopilotChat` memoized, gom `ThoughtDelta` IPC và throttle `SwarmTopologyView` trên Desktop UI.
14. **Context Engineering tối ưu chi phí & bộ nhớ:** Đóng băng tiền tố prompt phục vụ **KV-cache**, auto-compaction sớm tại ngưỡng **68%** (`compact_trigger_ratio = 0.68`) và cơ chế **Save-Early checkpoint** bảo toàn trạng thái dài hạn.
15. **Trace-to-LoRA & Benchmark tự đánh giá (ACEF v2.0):** Xuất dữ liệu huấn luyện JSONL đã ẩn danh lọc theo điểm QA (`eaa export-training-data`), chạy benchmark offline chuẩn BFCL/StableToolBench (`eaa eval-local`), và bảo vệ chất lượng trên CI qua cổng kiểm định **ACEF v2.0** 2 giai đoạn.
16. **Bộ 5 trụ cột CAD 2D/3D, QTO, Làm rõ yêu cầu & Dự án đa phiên:** Sinh bản vẽ mặt bằng DXF tham số (`doc__floorplan_to_dxf`) và mô hình khối 3D Solid (`doc__floorplan_to_solid`); bóc tách khối lượng DXF (`doc__dxf_qto` chuẩn hóa `wall_surface_basis` và `estimated_wall_centerline_m`); luồng hỏi đáp làm rõ có cấu trúc (`awaiting_input` qua `ClarificationCard` hoặc `eaa reply`); và quản lý dự án thiết kế đa phiên bền vững (theo dõi `revisions`, `diff`, `rollback` kiểu forward-revert) cùng skill/flow chuyên dụng (`cad-floorplan-drafting`, `arch-qto` / `cad-qto`).
17. **Bộ công cụ bản vẽ kỹ thuật xác định (Deterministic Engineering Drawing Suite):**
    - **P&ID (ISA-5.1 / ISO 10628):** `doc__pid_to_dxf` + kỹ năng `pid-drafting` ([`skills/pid-drafting/SKILL.md`](skills/pid-drafting/SKILL.md)).
    - **Sơ đồ điện / SLD & mạch điều khiển (IEC 60617):** `doc__electrical_to_dxf` + kỹ năng `electrical-schematic` ([`skills/electrical-schematic/SKILL.md`](skills/electrical-schematic/SKILL.md)).
    - **Cơ khí 2D hình chiếu vuông góc + 3D SolidCraft (ISO 128):** `doc__mechanical_to_dxf` & `doc__mechanical_to_solid` + kỹ năng `mechanical-drafting` ([`skills/mechanical-drafting/SKILL.md`](skills/mechanical-drafting/SKILL.md)).
    - Các thành phần dùng chung — khung bản vẽ theo tỷ lệ khổ giấy (`A4`/`A3`/`A2`), khung tên ISO, ký hiệu phép chiếu, typography tiếng Việt (`VN`), ghi kích thước và bảng thống kê/schedule — được tập trung trong `crates/agent-harness/src/dxf_common.rs`.

---

## 6. Build từ mã nguồn & Bảng lệnh CLI `eaa`

### 6.1. Build & Chạy ứng dụng Desktop từ mã nguồn

**Yêu cầu môi trường:**
- **Rust** toolchain ổn định (hỗ trợ edition `2024`).
- **Node.js 22+** và `npm`.
- **Linux (Ubuntu/Debian):**
  ```bash
  sudo apt-get update
  sudo apt-get install -y libwebkit2gtk-4.1-dev libappindicator3-dev librsvg2-dev patchelf libdbus-1-dev pkg-config
  ```

```powershell
# 1. Kiểm thử & build Rust workspace (khớp CI; chạy eval-suite riêng bằng `cargo test -p eval-suite`)
cargo test --workspace --exclude eval-suite
cargo build --workspace

# 2. Chạy ứng dụng Desktop (dev)
cd apps/enterprise-desktop
npm install
npm run build
npm run tauri dev

# 3. Đóng gói bộ cài đặt Desktop (User-Space)
npx tauri build --bundles nsis      # Windows (currentUser)
npx tauri build --bundles dmg       # macOS
npx tauri build --bundles appimage  # Linux
```

### 6.2. Bảng lệnh CLI `eaa`

Tất cả lệnh đều hỗ trợ cờ toàn cục `--data-dir <PATH>`. Các lệnh hỗ trợ `--llm` nhận giá trị: `scripted`, `ollama`, `openai`, `anthropic`, `gemini`, `local-bridge`, `gateway`.

#### Quản lý Craft Apps (`eaa apps`)
| Lệnh | Mô tả |
|---|---|
| `eaa apps list` | Liệt kê 24 Craft Apps kèm trạng thái cài đặt, phiên bản và nguồn (`fork` / `upstream` / `manifest`). |
| `eaa apps install <app>` | Tải bản mới nhất từ fork/upstream, kiểm chứng SHA-256 và cài `<app>` (CLI MCP + GUI). |
| `eaa apps install --manifest <path\|url> <app>` | Cài `<app>` từ manifest cục bộ, URL manifest hoặc binary cục bộ. |
| `eaa apps check-updates` | Kiểm tra đồng thời phiên bản mới nhất cho toàn bộ Craft Apps. |
| `eaa apps update [app]` | Cập nhật tất cả Craft Apps đã cài (hoặc riêng `<app>`) và dọn phiên bản cũ. |
| `eaa apps install-role <roles...>` | Cài toàn bộ Craft Apps và nạp Knowledge Templates cho vai trò (`office`, `engineer`, `designer`, `manager`). |

#### LLM, Knowledge, Chat, Mail & Routing
| Lệnh | Mô tả |
|---|---|
| `eaa init` | Khởi tạo thư mục user-space, database và `config.toml` mặc định. |
| `eaa llm ping` | Kiểm tra kết nối tới LLM provider đang cấu hình. |
| `eaa llm routes [--json]` | Xem danh sách route của LLM Gateway, thứ tự fallback và bảng giá. |
| `eaa knowledge index <dir> [--workspace <ws>] [--tag <tag>]` | Lập chỉ mục tài liệu hỗ trợ (PDF/Office/MD/TXT/CSV) trong `<dir>` vào Hybrid RAG Knowledge Base. |
| `eaa knowledge add-file <file> [--workspace <ws>] [--tag <tag>]` | Nạp một tệp đơn lẻ vào Knowledge Base. |
| `eaa knowledge add-note --title <t> [--content <c> \| --content-file <f>] [--workspace <ws>] [--tag <tag>]` | Thêm ghi chú thủ công, Markdown hoặc mục Q&A vào Knowledge Base. |
| `eaa knowledge list [--workspace <ws>] [--status <s>] [--tag <t>] [--query <q>] [--json]` | Liệt kê các tài liệu đã lập chỉ mục trong Knowledge Base. |
| `eaa knowledge chunks <doc_id> [--json]` | Xem các đoạn (chunks) đã lưu cho một tài liệu. |
| `eaa knowledge search <query> [--workspace <ws>] [--tag <t>] [--limit N] [--json]` | Tìm kiếm tri thức Hybrid RRF (FTS5 + Vector) kèm trích dẫn nguồn. |
| `eaa knowledge delete-doc <doc_id>` | Xóa tài liệu cùng các chunk/vector liên quan khỏi Knowledge Base. |
| `eaa knowledge health [--json]` / `repair [--json]` | Chẩn đoán sức khỏe & tự sửa chỉ mục Knowledge Base (dọn vector mồ côi, dựng lại vector/FTS5 thiếu). |
| `eaa chat "<prompt>" [--input <file>] [--llm <mode>] [--project <id\|slug>] [--session <id>] [--auto-defaults] [--allow-pending]` | Gửi yêu cầu Copilot Chat (hỗ trợ tiếp nối dự án/phiên đa lượt, tự áp dụng mặc định an toàn khi gặp `awaiting_input`, hoặc trả mã `0` khi pending với `--allow-pending`). |
| `eaa reply <job_id> [--defaults] [--answers <json>] [--text <text>] [--llm <mode>] [--allow-pending]` | Trả lời câu hỏi làm rõ có cấu trúc cho job đang ở trạng thái `awaiting_input` và tiếp tục thực thi. |
| `eaa project create <slug> [--name <n>] [--domain <d>]` \| `list` \| `show <id>` \| `revisions <id>` \| `diff <id> <rev_a> <rev_b>` \| `rollback <id> <rev>` | Quản lý dự án thiết kế đa phiên bền vững (tạo, xem, duyệt lịch sử phiên bản, so sánh diff và khôi phục forward-revert). |
| `eaa mail check [--llm <mode>]` | Kiểm tra hộp thư MailCraft, phân loại email mới và tạo task. |
| `eaa sync-tools [--server ...] [--config ...] [--overrides ...] [--output ...]` | Quét MCP tools và xây dựng `tools_index.bin`. |
| `eaa diagnose-routing "<prompt>" [--top-k N] [--domain <d>] [--json]` | Chẩn đoán điểm hybrid tool routing và cảnh báo chồng lặp domain. |

**Mã thoát chuẩn của CLI (Exit Codes):** `0` = hoàn tất (hoặc đang chờ khi truyền `--allow-pending`), `1` = thất bại (`failed`), `2` = chờ tương tác (`awaiting_input` / `waiting_approval`), `3` = đã hủy hoặc đã rollback (`cancelled` / `rolled_back`).

#### Flows, Jobs, Approvals, MCP, Skills, Swarm, Eval & Training Data
| Lệnh | Mô tả |
|---|---|
| `eaa flows list` / `validate <file>` | Liệt kê flow hoặc kiểm tra DAG & biên dịch file Flow JSON/YAML/TOML. |
| `eaa flows run <flow_id> [--input <file>] [--prompt <text>] [--workspace <dir>] [--llm <mode>]` | Chạy một Flow theo ID (vd `arch-qto`, `cad-qto`, `pdf-grid-word`). |
| `eaa run --flow <file> --input <file> --workspace <dir> [--llm <mode>]` | Chạy trực tiếp một tệp Flow vào workspace chỉ định. |
| `eaa jobs` / `eaa tasks` / `eaa show <job_id>` | Xem danh sách Jobs, Tasks hoặc chi tiết một Job. |
| `eaa approve <job_id>` / `reject <job_id>` / `rollback <job_id>` | Phê duyệt Tier 3, từ chối kèm rollback hoặc khôi phục snapshot. |
| `eaa pause <job_id>` / `resume <job_id>` / `cancel <job_id>` | Tạm dừng, tiếp tục hoặc hủy Job. |
| `eaa mcp list` / `test <server>` / `sync-tools` | Liệt kê, kiểm tra kết nối MCP server hoặc đồng bộ `tools_index.bin`. |
| `eaa skills list` / `show <id>` / `add <file>` / `delete <id>` | Quản lý kỹ năng chuẩn `SKILL.md` (vd `cad-floorplan-drafting`, `arch-qto`, `pid-drafting`, `electrical-schematic`, `mechanical-drafting`; tương ứng các tool `doc__pid_to_dxf`, `doc__electrical_to_dxf`, `doc__mechanical_to_dxf`, `doc__mechanical_to_solid` dùng chung nền `dxf_common.rs`). |
| `eaa swarm run "<prompt>" [--input <file>] [--max-rework N] [--skill <id>] [--auto-apply-skills] [--llm <mode>]` | Chạy Multi-Agent Swarm (`list` / `show <swarm_id>` để xem lại). |
| `eaa eval <dir> [--llm <mode>] [--jobs N]` | Chạy bộ regression eval từ thư mục (vd `evals/`). |
| `eaa eval-local [--mode offline\|gateway] [--suite <name>] [--provider <p>] [--json] [--output <path>] [--acef-out <dir>] [--artifacts-out <dir>]` | Chạy benchmark tool-calling offline chuẩn BFCL/StableToolBench & xuất submission/artifacts cho ACEF v2.0. |
| `eaa export-training-data [--output <path>] [--min-score N] [--include-jobs] [--include-swarms] [--limit N] [--dry-run] [--json]` | Xuất trace JSONL đã lọc QA & ẩn danh (Trace-to-LoRA) từ Storage cục bộ. |

**Ví dụ nhanh:**
```powershell
eaa init
eaa apps install-role office engineer
eaa llm routes --json
eaa sync-tools
eaa diagnose-routing "xuất file Excel tổng hợp báo giá" --top-k 10
eaa flows run cad-qto --input samples/cad/nha_xuong_A.dwg.txt --llm scripted
eaa eval evals/ --llm scripted
eaa eval-local --mode offline --json
eaa export-training-data --dry-run
```

---

## 7. Đồng bộ Fork & Cấu hình `manifest_url` nội bộ

### 7.1. Đồng bộ fork từ upstream (`scripts/sync-artcraft-forks.ps1`)

Script PowerShell [`scripts/sync-artcraft-forks.ps1`](scripts/sync-artcraft-forks.ps1) dùng GitHub CLI (`gh`) để đồng bộ đồng loạt các repo fork (13 core gồm cả `zalo` + 10 extra = **23 repo**) về tài khoản `cuongdm75/*`.

**Yêu cầu:** Đã cài [`gh`](https://cli.github.com/) và đăng nhập (`gh auth login`).

```powershell
.\scripts\sync-artcraft-forks.ps1 -DryRun
.\scripts\sync-artcraft-forks.ps1
.\scripts\sync-artcraft-forks.ps1 -Owner your-github-org
```

### 7.2. Cấu hình `manifest_url` nội bộ doanh nghiệp

1. Lưu tệp manifest TOML/JSON (theo cấu trúc `crates/craft-installer/craft-manifest.toml`) trên máy chủ nội bộ.
2. Khai báo trong **Cài đặt → Chung & LLM** hoặc chỉnh trực tiếp trong `config.toml` (xem mẫu đầy đủ tại [`config.example.toml`](config.example.toml)):
   ```toml
   [craft]
   manifest_url = "https://intranet.company.local/craft-manifest.toml"
   auto_update_on_startup = true
   ```

---

## 8. Tự động cập nhật EAA, CI/CD Auto-Release & Cổng kiểm định ACEF v2.0

### 8.1. Tự động cập nhật EAA Desktop (`self_updater.rs`, `EaaUpdateNotice.tsx`)

Sau khi khởi động 4 giây (và lặp lại theo `check_interval_mins`, tối thiểu 15 phút), EAA tự kiểm tra GitHub Releases (`cuongdm75/enterprise-ai-agent`), tải sẵn bộ cài khi `auto_download = true`, xác thực **SHA-256** với `checksums-sha256.txt` và hiển thị banner `EaaUpdateNotice.tsx` gọn nhẹ kèm changelog để cài đặt 1 chạm.

```toml
[eaa_update]
enabled = true
auto_download = true
check_interval_mins = 60
github_repo = "cuongdm75/enterprise-ai-agent"
```

### 8.2. Quy trình GitHub Actions Release (`.github/workflows/desktop-release.yml`)

Mỗi khi push lên `main` (không chứa `[skip release]`), đẩy tag `v*` hoặc chạy thủ công `workflow_dispatch`:
1. **`rust-checks`:** Build frontend, chạy `node --test web_bridge.test.mjs`, pre-build `mock-craft-mcp`, chạy `OLLAMA_API_KEY="" cargo test --workspace --exclude eval-suite` và 6 bộ kiểm thử `eval-suite` phi hiệu năng (`atomic_facade_evals`, `sqlite_isolation`, `golden_evals`, `offline_tool_calling_benchmark`, `session7_llm_gateway_e2e`, `session10_optimization_pack_e2e`) trên Ubuntu 22.04.
2. **`prepare-release`:** Tự động tăng bản vá SemVer (`v<major>.<minor>.<next_patch>`) và trích xuất changelog từ lịch sử commit.
3. **`build-desktop`:** Build song song cho **Windows** (`.exe` NSIS), **macOS** (`.dmg`) và **Linux** (`.AppImage`), kèm binary CLI độc lập `eaa` (`cargo build --release -p agent-cli --locked`).
4. **`publish-release`:** Sinh `checksums-sha256.txt`, đính kèm ghi chú ký số Windows (`Authenticode: NotSigned`) và phát hành GitHub Release mới nhất.

### 8.3. Cổng kiểm định chất lượng tự động ACEF v2.0 (`.github/workflows/acef-eval.yml`)

Chạy hoàn toàn **secretless** (`OLLAMA_API_KEY=""`) trên mọi `pull_request` và `push` vào `main` qua 2 giai đoạn nghiêm ngặt (xem chi tiết tại [`docs/ACEF_V2_GATEKEEPER.md`](docs/ACEF_V2_GATEKEEPER.md)):
1. **`Stage 1 — eaa-contract-gate`:** Kiểm thử hợp đồng kiến trúc & hồi quy (`web_bridge.test.mjs`, `acef_contract_gate`, `sqlite_isolation`, `golden_evals`, `atomic_facade_evals`, `domain_partition_benchmarks`, `offline_tool_calling_benchmark`, `core_deliverable_gate_e2e`, `evaluator_rubric_e2e`, `security_sandbox_e2e`).
2. **`Stage 2 — acef-eval-gate`:** Chạy thực tế `eaa eval-local --mode offline`, kiểm chứng SHA-256 của bộ 40 tác vụ & rubric từ repo độc lập [`cuongdm75/acef-eval`](https://github.com/cuongdm75/acef-eval) (ghim commit bất biến), chấm điểm single-pass (`--strict --reject-synthetic --require-tokens-reported --artifacts-dir`, **P1 ≥ 70 / P2 ≥ 75 / P3 ≥ 70 / P4 ≥ 70**, critical fail = 0) và xuất báo cáo **PR comment, JSON, JUnit XML & SARIF 2.1.0**.

---

## 9. Giấy phép (License)

Dự án **Enterprise AI Agent (EAA)** được phát hành theo mô hình **giấy phép kép (Dual License)** khớp với `license = "MIT OR Apache-2.0"` trong [`Cargo.toml`](Cargo.toml):

- **MIT License** — xem [`LICENSE-MIT`](LICENSE-MIT)
- **Apache License, Version 2.0** — xem [`LICENSE-APACHE`](LICENSE-APACHE)

> **Lưu ý:** Các ứng dụng thuộc hệ sinh thái **Craft Apps / ArtCraft Suite** và các thư viện/MCP bên ngoài do EAA tải về tuân theo giấy phép riêng tại từng kho lưu trữ gốc tương ứng.
