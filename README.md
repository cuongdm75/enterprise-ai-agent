# Enterprise AI Agent (EAA)

**Enterprise AI Agent (EAA)** — phiên bản cơ sở **`0.4.0`** (tự động tăng bản vá qua CI/CD; repository: [`cuongdm75/enterprise-ai-agent`](https://github.com/cuongdm75/enterprise-ai-agent)) — là nền tảng điều phối AI doanh nghiệp đa nền tảng được xây dựng bằng **Rust + Tauri v2 + React (TypeScript)**.

EAA được thiết kế để chạy hoàn toàn trong **user-space** (không yêu cầu quyền Administrator/Root). Người dùng cuối chỉ cần cài đặt **duy nhất một phần mềm là EAA** — toàn bộ hệ sinh thái **Craft Apps** (bao gồm cả máy chủ MCP CLI và giao diện GUI đi kèm trong gói phát hành) cùng các **External Business MCPs** được EAA tự động tải bản mới nhất, kiểm chứng SHA-256, cấu hình và cập nhật trực tiếp ngay bên trong ứng dụng.

---

## Mục lục

1. [Giới thiệu EAA & Kiến trúc hệ thống](#1-giới-thiệu-eaa--kiến-trúc-hệ-thống)
2. [Cơ chế Manifest, Fork cá nhân & Tự động cập nhật khi khởi động](#2-cơ-chế-manifest-fork-cá-nhân--tự-động-cập-nhật-khi-khởi-động)
3. [Hệ sinh thái ArtCraft đã Fork & Tích hợp (22 Repositories)](#3-hệ-sinh-thái-artcraft-đã-fork--tích-hợp-22-repositories)
4. [Toàn bộ tính năng của EAA](#4-toàn-bộ-tính-năng-của-eaa)
5. [Hướng dẫn cài đặt, build từ mã nguồn & Bảng lệnh CLI `eaa`](#5-hướng-dẫn-cài-đặt-build-từ-mã-nguồn--bảng-lệnh-cli-eaa)
6. [Đồng bộ Fork với Upstream & Cấu hình `manifest_url` nội bộ](#6-đồng-bộ-fork-với-upstream--cấu-hình-manifest_url-nội-bộ)
7. [Tự động cập nhật EAA & Quy trình CI/CD Auto-Release](#7-tự-động-cập-nhật-eaa--quy-trình-cicd-auto-release)
8. [Giấy phép (License)](#8-giấy-phép-license)

---

## 1. Giới thiệu EAA & Kiến trúc hệ thống

### Triết lý cài đặt 1 chạm trong User-Space

- **Không cần quyền Admin / Root:** Trên Windows, bộ cài đặt NSIS đóng gói ở chế độ `currentUser` (`apps/enterprise-desktop/src-tauri/tauri.conf.json`). Toàn bộ dữ liệu cấu hình, cơ sở dữ liệu, snapshot, tri thức và các Craft Apps đều nằm gọn trong thư mục dữ liệu người dùng:
  - **Windows:** `%LOCALAPPDATA%\EnterpriseAIAgent\data`
  - **macOS:** `~/Library/Application Support/EnterpriseAIAgent`
  - **Linux:** `~/.local/share/enterpriseaiagent`
- **Chỉ cần cài duy nhất EAA:** Người dùng không cần tải thủ công từng ứng dụng văn phòng/kỹ thuật rời rạc. Thông qua **Setup Wizard**, tab **Craft Apps**, lệnh CLI `eaa apps` hoặc cơ chế tự động kiểm tra cập nhật khi khởi động, EAA tự phân giải bản phát hành mới nhất, xác thực chữ ký băm **SHA-256**, giải nén cả **CLI MCP** lẫn **GUI** vào `apps/<app>/<version>/` và tự động gắn vào cấu hình MCP.

### Cấu trúc Cargo Workspace (Rust + Tauri v2 + React)

| Thành phần | Vai trò |
|---|---|
| `crates/agent-types` | Kiểu dữ liệu dùng chung (`Job`, `JobStatus`, `PermissionTier`, `FlowGraph`, `McpServerConfig`, `AppConfig`, `CraftConfig`, `EaaUpdateConfig`, `SkillDocument`, `SwarmRun`). |
| `crates/agent-llm` | Trait `LlmProvider`, `OllamaProvider` (hỗ trợ **Ollama Cloud** mặc định `gpt-oss:120b` / dự phòng `deepseek-v4.1-flash`, Ollama local, và Vision `images`) cùng `ScriptedProvider` phục vụ kiểm thử offline. |
| `crates/llm-gateway` | Gateway định tuyến LLM đa nhà cung cấp (API + Web Account providers, streaming `thoughtDelta`, chuẩn hóa & theo dõi quota/token). |
| `crates/agent-mcp` | `McpTransport` (`StdioMcpClient`, `HttpMcpClient` hỗ trợ Streamable HTTP, SSE, Bearer/API Key và OAuth 2.0 PKCE) và `McpSupervisor` (lazy spawn, timeout theo server, auto-restart, idle shutdown). |
| `crates/mcp-router` | Bộ định tuyến & tối ưu danh mục MCP tools (`fast_resolver`, `subtool_index`, `optimization_pack`, `diagnostics`). |
| `crates/research-agent` | Tác nhân tìm kiếm & nghiên cứu web chuyên sâu (`deep_research`, trích xuất nguồn & đọc URL). |
| `crates/agent-storage` | Lưu trữ bền bỉ SQLite WAL (`jobs`, `job_steps`, `approvals`, `snapshots`, `tasks`, `mail_seen`, `swarms`), `SnapshotStore` dùng hàm băm **BLAKE3 + nén zstd**, và lưu trữ bí mật an toàn trong OS Keychain (`keyring`). |
| `crates/agent-knowledge` | Hybrid RAG kết hợp SQLite FTS5 BM25 + vector embedding 256 chiều trộn qua Reciprocal Rank Fusion (RRF), lọc theo nhãn và trích dẫn nguồn (`citation`). |
| `crates/agent-flows` | Trình biên dịch DAG (`validate_graph` kiểm tra chu trình bằng Kahn topological sort, `compile_graph`, `extract_triggers`), `FlowStore` (Export/Import JSON & YAML) và 7 flow mẫu tích hợp sẵn. |
| `crates/agent-harness` | Vòng chạy bền bỉ `Harness::run_job`, `PolicyEngine`, `LoopDetector`, `ContextManager`, `StructuralVerifier`, `VisualVerifier`, `DomainVerifier`, `Prompt Injection Guard`, `Swarm` orchestrator và trace JSONL. |
| `crates/craft-installer` | Phân giải bản phát hành không giới hạn GitHub API rate limit (`resolve_latest_release`), kiểm chứng SHA-256, giải nén an toàn `.zip`/`.tar.gz`/`.tgz`/binary rời trong user-space và dọn dẹp phiên bản cũ. |
| `crates/agent-runtime` | Tầng dịch vụ dùng chung giữa CLI và Desktop App (`AgentRuntime`, Role Packs, Knowledge Templates, Intent Router, MailCraft polling, quản lý Rules/Skills/Flows/Swarm/Cập nhật Craft Apps). |
| `crates/mock-craft-mcp` | MCP server giả lập phục vụ kiểm thử & demo (stdio cho Craft Apps và `--http-bind` / `--sse` / `--api-key` cho Jira/ERP demo). |
| `crates/agent-cli` | Binary dòng lệnh `eaa`. |
| `apps/enterprise-desktop` | Ứng dụng Desktop **Tauri v2 + React + TypeScript** (`v0.4.0+`) với các phân hệ giao diện, Setup Wizard 4 bước và cơ chế tự kiểm tra/cập nhật EAA (`self_updater.rs`, `EaaUpdateNotice.tsx`). |

---

## 2. Cơ chế Manifest, Fork cá nhân & Tự động cập nhật khi khởi động

### 2.1. Manifest tích hợp sẵn & Tùy chọn `manifest_url` doanh nghiệp

- **Manifest tích hợp sẵn (`crates/craft-installer/craft-manifest.toml`):** Đóng gói trực tiếp trong binary thông qua `AppManifest::bundled()`, định nghĩa đầy đủ:
  - **12 Craft Apps cốt lõi (`[[apps]]`):** `word`, `grid`, `deck`, `pdf`, `mail`, `note`, `cad`, `solid`, `photo`, `vector`, `fig`, `film`.
  - **10 ứng dụng ArtCraft Suite mở rộng (`[[extra_apps]]`):** `light`, `effect`, `ani`, `design`, `sound`, `texture`, `material`, `craft-anything`, `stencil`, `loop`.
  - Mỗi entry gồm `app`, `display_name`, `version`, `repo` (fork cá nhân `cuongdm75/*`), `upstream_repo`, `asset_stem`, `mcp_args = ["mcp"]`, và bảng `targets.{windows,macos,linux}` chứa URL, SHA-256 và `binary_name`.
- **Tùy chọn `manifest_url` nội bộ:** Doanh nghiệp có thể trỏ `[craft].manifest_url` trong `config.toml` (hoặc nhập trực tiếp trong tab **Cài đặt**) tới tệp manifest TOML/JSON nội bộ để ghi đè nguồn phân phối hoặc kiểm soát phiên bản phê duyệt nội bộ. Khi để trống, EAA tự động dùng `AppManifest::bundled()`.

### 2.2. Cơ chế Fork-first -> Fallback Upstream & Tuyến không giới hạn Rate Limit

Khi cài đặt hoặc kiểm tra cập nhật một Craft App (`resolve_latest_release`), `craft-installer` thực hiện theo chuỗi ưu tiên chặt chẽ:

1. **Ưu tiên Fork cá nhân (`source_kind = "fork"`):** Thử phân giải từ `entry.repo` (`cuongdm75/<repo>`).
2. **Fallback Upstream chính thức (`source_kind = "upstream"`):** Nếu repo fork chưa phát hành release hoặc không tìm thấy bản phát hành, tự động chuyển sang `entry.upstream_repo` (ví dụ `storytold/*`, `UCSLabs/mailcraft`, `AlienTechSoftware/notecraft`, `tangency-labs/solidcraft`).
3. **Fallback Manifest tĩnh (`source_kind = "manifest"`):** Nếu cả hai tuyến mạng trên đều không khả dụng, sử dụng trực tiếp URL và SHA-256 đã ghim trong `targets.<os>` của manifest.

**Quy trình kiểm tra & tải tối ưu (không chạm giới hạn GitHub API rate limit):**
- **Tuyến chính (Quota-free):** Gửi yêu cầu `GET https://github.com/{repo}/releases/latest` (timeout `10s`, theo dõi redirect) để lấy tag phát hành mới nhất từ URL `/releases/tag/<tag>`. Sau đó tải `https://github.com/{repo}/releases/download/{tag}/SHA256SUMS.txt` để lấy danh sách tệp và mã băm SHA-256 chính thức.
- **Chọn gói cài đặt tối ưu (`select_best_asset`):** Tự động khớp tên gói (không phân biệt hoa/thường cho các trường hợp như `NoteCraft` / `SolidCraft`) theo hệ điều hành và kiến trúc CPU:
  - **Windows (`x86_64` / `aarch64`):** Ưu tiên `*-windows-x64-portable.zip` (chứa **cả CLI MCP lẫn GUI**), sau đó đến `*-cli-*-windows-x64.zip`, `*windows*x64*.zip`, rồi `*windows*x64*.exe`.
  - **macOS:** Ưu tiên `*-cli-*-macos-universal.zip`, tiếp đến `*-cli-*-macos-{arch}.zip`.
  - **Linux:** Ưu tiên `*-linux-{arch}.tar.gz`, tiếp đến `*-cli-*-linux-{arch}.tar.gz` (tự động loại bỏ `.asc`, `.sig`, `.zsync`, `server`, `web`, `symbols`, `pdb`).
- **Tuyến dự phòng (Secondary route):** Nếu repo chỉ có bản prerelease hoặc chưa xuất `SHA256SUMS.txt`, tự động chuyển sang `https://api.github.com/repos/{repo}/releases?per_page=5` (hỗ trợ `GITHUB_TOKEN` nếu biến môi trường được thiết lập) và đọc trường `digest` (`sha256:...`).
- **Kiểm chứng SHA-256 & Giải nén an toàn:**
  - Đối chiếu SHA-256 của tệp tải về với `SHA256SUMS.txt` / sidecar / manifest.
  - Hỗ trợ giải nén `.zip`, `.tar.gz`/`.tgz` và tệp binary rời với kiểm tra chống **zip-slip / path-traversal** (chặn `..`, đường dẫn gốc, symlink thoát khỏi thư mục đích).
  - Giải nén vào thư mục staging tạm, làm phẳng thư mục gốc đơn nếu có để **cả binary CLI MCP (`*-cli.exe` / `*-cli`) và tệp thực thi GUI đi kèm (`*.exe`, thư viện/tài nguyên)** nằm gọn trong `apps/<app>/<version>/`, cấp quyền thực thi `0o755` trên Unix và chuyển đổi nguyên tử (atomic rename).

### 2.3. Tự động kiểm tra và cập nhật khi khởi động (`auto_update_on_startup`)

- Trong `config.toml` mục `[craft]`, tùy chọn `auto_update_on_startup` mặc định là **`true`** (có thể bật/tắt bằng checkbox trong tab **Cài đặt**).
- Khi EAA Desktop khởi động, một tác vụ nền sẽ kiểm tra đồng thời phiên bản mới nhất của hệ sinh thái Craft Apps (tối đa 6 kết nối song song) và phát sự kiện `apps-update-status` lên giao diện:
  - Nếu `auto_update_on_startup = true`, EAA tự động tải và nâng cấp các Craft Apps **đã cài đặt** khi có bản mới hơn (`is_newer_version`), đồng bộ lại cấu hình MCP trong `config.toml`, làm mới `McpSupervisor` và dọn dẹp phiên bản cũ (`cleanup_old_versions`).
  - Nếu `auto_update_on_startup = false`, EAA chỉ kiểm tra và thông báo banner trên giao diện để người dùng chủ động bấm cập nhật trong tab **Craft Apps**.

---

## 3. Hệ sinh thái ArtCraft đã Fork & Tích hợp (22 Repositories)

Toàn bộ 22 kho mã nguồn thuộc hệ sinh thái ArtCraft & Community đã được fork về tài khoản [`cuongdm75`](https://github.com/cuongdm75).

### 3.1. Bảng 12 Craft Apps cốt lõi (`[[apps]]`)

| Tên App | Mã App | Vai trò trong EAA | Tag mới nhất | Repo Fork (`cuongdm75/*`) | Repo Upstream |
|---|---|---|---|---|---|
| **WordCraft** | `word` | Soạn thảo văn bản, báo cáo chuyên nghiệp `.docx` / `.md` | `v0.20.1` | [`cuongdm75/wordcraft`](https://github.com/cuongdm75/wordcraft) | [`storytold/wordcraft`](https://github.com/storytold/wordcraft) |
| **GridCraft** | `grid` | Bảng tính thông minh, công thức Excel & dự toán `.xlsx` / `.csv` | `v0.20.0` | [`cuongdm75/gridcraft`](https://github.com/cuongdm75/gridcraft) | [`storytold/gridcraft`](https://github.com/storytold/gridcraft) |
| **DeckCraft** | `deck` | Tạo và trình bày slide thuyết trình `.pptx` | `v0.20.0` | [`cuongdm75/deckcraft`](https://github.com/cuongdm75/deckcraft) | [`storytold/deckcraft`](https://github.com/storytold/deckcraft) |
| **PdfCraft** | `pdf` | Đọc, trích xuất bảng, OCR, render trang & xử lý tệp `.pdf` | `v0.23.2` | [`cuongdm75/pdfcraft`](https://github.com/cuongdm75/pdfcraft) | [`storytold/pdfcraft`](https://github.com/storytold/pdfcraft) |
| **MailCraft** | `mail` | Đọc hộp thư, phân loại email tự động & soạn/gửi thư (duyệt Tier 3) | `v0.16.0` | [`cuongdm75/mailcraft`](https://github.com/cuongdm75/mailcraft) | [`UCSLabs/mailcraft`](https://github.com/UCSLabs/mailcraft) |
| **NoteCraft** | `note` | Ghi chú, tổng hợp biên bản họp & quản lý action items | `v0.0.30` | [`cuongdm75/notecraft`](https://github.com/cuongdm75/notecraft) | [`AlienTechSoftware/notecraft`](https://github.com/AlienTechSoftware/notecraft) |
| **CADCraft** | `cad` | Kiểm tra bản vẽ kỹ thuật 2D, layer, kích thước & bóc tách khối lượng | `v0.21.0` | [`cuongdm75/cadcraft`](https://github.com/cuongdm75/cadcraft) | [`storytold/cadcraft`](https://github.com/storytold/cadcraft) |
| **SolidCraft** | `solid` | Thiết kế mô hình 3D, kiểm tra va chạm hình học & xuất BOM | `v0.56.0` | [`cuongdm75/solidcraft`](https://github.com/cuongdm75/solidcraft) | [`tangency-labs/solidcraft`](https://github.com/tangency-labs/solidcraft) |
| **PhotoCraft** | `photo` | Chỉnh sửa ảnh, xử lý tài nguyên media & kiểm tra bảng màu | `v0.24.1` | [`cuongdm75/photocraft`](https://github.com/cuongdm75/photocraft) | [`storytold/photocraft`](https://github.com/storytold/photocraft) |
| **VectorCraft** | `vector` | Thiết kế đồ họa vector & xuất/kiểm chứng `.svg` | `v0.25.2` | [`cuongdm75/vectorcraft`](https://github.com/cuongdm75/vectorcraft) | [`storytold/vectorcraft`](https://github.com/storytold/vectorcraft) |
| **FigCraft** | `fig` | Thiết kế giao diện UI/UX, wireframe & prototype | `v0.19.0` | [`cuongdm75/figcraft`](https://github.com/cuongdm75/figcraft) | [`storytold/figcraft`](https://github.com/storytold/figcraft) |
| **FilmCraft** | `film` | Biên tập video, xử lý media & tạo phụ đề chuẩn `.srt` | `v0.21.0` | [`cuongdm75/filmcraft`](https://github.com/cuongdm75/filmcraft) | [`storytold/filmcraft`](https://github.com/storytold/filmcraft) |

> **Phân bổ theo Role Packs (`crates/agent-runtime/src/roles.rs`):**
> - **Văn phòng / Hành chính / Tài chính (`office`):** `word`, `grid`, `deck`, `pdf`, `mail`, `note`
> - **Kỹ sư thiết kế (`engineer`):** `cad`, `solid`, `pdf`, `grid`, `mail` *(các app nặng có timeout mặc định `120s`)*
> - **Designer / Media / Marketing (`designer`):** `photo`, `vector`, `fig`, `film`, `deck`, `mail`
> - **Quản lý / Điều phối (`manager`):** `mail`, `word`, `grid`, `pdf`

### 3.2. Danh sách 10 ứng dụng ArtCraft Suite mở rộng (`[[extra_apps]]`)

| Tên App | Mã App | Phiên bản trong Manifest | Repo Fork (`cuongdm75/*`) | Repo Upstream |
|---|---|---|---|---|
| **LightCraft** | `light` | `0.22.0` | [`cuongdm75/lightcraft`](https://github.com/cuongdm75/lightcraft) | [`storytold/lightcraft`](https://github.com/storytold/lightcraft) |
| **EffectCraft** | `effect` | `0.26.0` | [`cuongdm75/effectcraft`](https://github.com/cuongdm75/effectcraft) | [`storytold/effectcraft`](https://github.com/storytold/effectcraft) |
| **AniCraft** | `ani` | `0.3.0` | [`cuongdm75/anicraft`](https://github.com/cuongdm75/anicraft) | [`storytold/anicraft`](https://github.com/storytold/anicraft) |
| **DesignCraft** | `design` | `0.22.0` | [`cuongdm75/designcraft`](https://github.com/cuongdm75/designcraft) | [`storytold/designcraft`](https://github.com/storytold/designcraft) |
| **SoundCraft** | `sound` | `0.21.0` | [`cuongdm75/soundcraft`](https://github.com/cuongdm75/soundcraft) | [`storytold/soundcraft`](https://github.com/storytold/soundcraft) |
| **TextureCraft** | `texture` | `0.6.1` | [`cuongdm75/texturecraft`](https://github.com/cuongdm75/texturecraft) | [`storytold/texturecraft`](https://github.com/storytold/texturecraft) |
| **MaterialCraft** | `material` | `0.4.1` | [`cuongdm75/materialcraft`](https://github.com/cuongdm75/materialcraft) | [`storytold/materialcraft`](https://github.com/storytold/materialcraft) |
| **Craft Anything** | `craft-anything` | `0.6.1` | [`cuongdm75/craft-anything`](https://github.com/cuongdm75/craft-anything) | [`storytold/craft-anything`](https://github.com/storytold/craft-anything) |
| **StencilCraft** | `stencil` | `0.1.0` *(chờ release)* | [`cuongdm75/stencilcraft`](https://github.com/cuongdm75/stencilcraft) | [`storytold/stencilcraft`](https://github.com/storytold/stencilcraft) |
| **LoopCraft** | `loop` | `0.1.0` *(chờ release)* | [`cuongdm75/loopcraft`](https://github.com/cuongdm75/loopcraft) | [`storytold/loopcraft`](https://github.com/storytold/loopcraft) |

---

## 4. Toàn bộ tính năng của EAA

1. **Setup Wizard 4 bước (`SetupWizard.tsx`):**
   - Chọn vai trò công việc (`office`, `engineer`, `designer`, `manager`) -> tự động tải và cài đặt nhóm Craft Apps tương ứng -> cấu hình LLM (**Ollama Cloud**, **Ollama Local** hoặc **Scripted** kèm nút kiểm tra kết nối `Ping`) -> chọn thư mục Knowledge và tự động nạp sẵn các tài liệu quy chuẩn tiếng Việt theo vai trò (`sop_quote.md`, `tieu_chuan_ban_ve.md`, `don_gia_vat_tu.md`, `brand_guideline.md`, `quy_chuan_phu_de_video.md`, v.v.).
2. **Control Board (`ControlBoard.tsx`):**
   - Bảng Kanban theo dõi toàn bộ Job (`Queued`, `Planning`, `Executing`, `Paused`, `WaitingApproval`, `Verifying`, `Completed`, `Failed`, `Cancelled`, `RolledBack`) và Tasks.
   - Điều khiển Job theo thời gian thực: **Pause**, **Resume**, **Cancel**, **Retry**, **Rollback** và phê duyệt/từ chối yêu cầu hành động nhạy cảm Tier 3 (`Approve` / `Reject`).
   - Xem trực tiếp **Artifact Preview** (kèm gallery ảnh PNG render từ `.previews/`) và nút mở artifact sang Copilot Chat để chỉnh sửa tiếp.
3. **Multi-Agent Swarm (`swarm.rs`, `SwarmTopologyView.tsx`):**
   - Lập kế hoạch đa tác nhân, phân rã nhiệm vụ và điều phối nhiều agent thực thi song song, trực quan hóa topology trực tiếp trên Control Board (hiển thị badge model `🤖 <model>` trên từng agent node).
   - Tích hợp vòng đánh giá & sửa lại (`max_rework`), hỗ trợ kích hoạt kỹ năng (`--skill`), định tuyến đa model theo vai trò và đề xuất cải tiến kỹ năng tự động sau khi chạy xong (`SkillImprovementProposal`).
4. **Visual Flow Designer (`FlowDesigner.tsx`, `agent-flows`):**
   - Trình thiết kế luồng công việc kéo-thả gồm 6 nhóm node: `Trigger`, `Knowledge`, `Craft Action`, `Business MCP`, `Logic & AI`, `Human Gate`.
   - Kiểm tra đồ thị có hướng không chu trình (DAG) bằng thuật toán **Kahn topological sort**, hỗ trợ trigger `Manual`, `File Watcher`, `Mail`, `Cron`, Export/Import **JSON & YAML**, và 7 flow mẫu tích hợp sẵn: `pdf-grid-word`, `mail-triage`, `business-jira-triage`, `cad-qto`, `media-brief-review`, `meeting-notes-actions`, `doc-to-deck`.
5. **Copilot Chat & Command Palette (`CopilotChat.tsx`, `intent.rs`):**
   - Giao diện trò chuyện điều phối trực tiếp Craft Apps, hỗ trợ Command Palette nhanh qua phím tắt **`Ctrl+K`** hoặc **`Ctrl+Space`**.
   - **Intent Router** tự động phân tích ngữ cảnh câu lệnh để chỉ nạp đúng tập MCP server cần thiết (giữ số tool gọn trong giới hạn, tránh tràn ngữ cảnh), hỗ trợ chuyển đổi phiên hội thoại thành **Flow mẫu** chỉ với một nút bấm.
6. **Hybrid RAG Knowledge (`KnowledgePage.tsx`, `agent-knowledge`):**
   - Lập chỉ mục tệp `.md` và `.txt` cục bộ, kết hợp tìm kiếm từ khóa **SQLite FTS5 BM25** và **vector embedding 256 chiều** qua công thức **Reciprocal Rank Fusion (RRF)**.
   - Gắn nhãn phân loại (`SOP`, `Policy`, `Template`, `Pricing`, `Technical Standard`) và trả về trích dẫn chính xác (`<tệp> > <tiêu đề mục>`).
7. **Claude-compatible Skills & Agent Rules (`SkillsPage.tsx`, `AgentRulesPage.tsx`):**
   - **Kỹ năng (Skills):** Tương thích định dạng Markdown kèm YAML frontmatter (`SKILL.md`), hỗ trợ khớp kỹ năng tự động có chuẩn hóa dấu tiếng Việt (`fold_vietnamese_ascii`) và trường `model:` để chỉ định model ưu tiên cho từng kỹ năng.
   - **Quy tắc Agent (Agent Rules):** Thiết lập quy chuẩn bắt buộc theo phạm vi `general` hoặc từng Craft App (`word`, `grid`, `deck`, `pdf`, `mail`, `note`, `cad`, `solid`, `photo`, v.v.).
8. **External Business MCPs (`BusinessMcps.tsx`, `agent-mcp`):**
   - Kết nối tới các hệ thống nghiệp vụ bên ngoài (Jira, ERP, CRM...) qua **Stdio**, **Streamable HTTP** hoặc **SSE**.
   - Hỗ trợ xác thực **Bearer Token**, **API Key** và **OAuth 2.0 PKCE**; toàn bộ token/API key được lưu bảo mật trong **OS Keychain** (`keyring`).
   - Tự động khám phá danh sách tool, gạt quyền từng tool (`ReadOnly` | `DraftWrite` | `ExternalSideEffect` | `Disabled`), và hỗ trợ bật **Mock Jira MCP (Demo)** 1 chạm.
9. **Visual & Domain Verifiers (`verifier.rs`, `visual_verifier.rs`, `domain_verifier.rs`):**
   - **Structural Verifier:** Kiểm tra cấu trúc tệp Office/PDF (`.docx`, `.xlsx`, `.pptx`, `.pdf`), phát hiện lỗi công thức bảng tính (`#REF!`, `#DIV/0!`, `#VALUE!`, `#NAME?`), chỗ trống chưa điền (`[TODO]`, `{{`) và bảng Markdown rỗng.
   - **Visual Verifier:** Tự động render artifact ra ảnh PNG `800x600` trong `<workspace>/.previews/` để kiểm tra tràn dòng, vỡ bảng và tùy chọn gửi tới Vision LLM (`vision_model`).
   - **Domain Verifier (0-token):** Kiểm chứng tức thì tệp `.svg` (thẻ root, `viewBox`, text rỗng, phát hiện tràn chữ theo hệ số `0.6`), `.srt` (thứ tự cue, timecode, chống chồng lấn và giới hạn `<= 42` ký tự/dòng), `.csv` dự toán và `.csv` BOM.
10. **Snapshot Rollback, Policy 3 cấp (+ Disabled) & Prompt Injection Guard (`policy.rs`, `guard.rs`):**
    - **Snapshot Rollback:** Trước mọi thao tác ghi (`DraftWrite`), tạo snapshot nội dung tệp bằng hàm băm **BLAKE3** + nén **zstd** để có thể khôi phục nguyên trạng toàn bộ workspace theo `job_id`.
    - **Policy 3 cấp (+ Disabled):** `ReadOnly` (cho phép đọc), `DraftWrite` (chụp snapshot rồi ghi trong sandbox workspace), `ExternalSideEffect` (Tier 3 — tạm dừng chờ người dùng duyệt, bắt buộc cho `mail__send` và các write tools của Business MCP), và `Disabled` (loại bỏ tool trước khi gửi cho LLM). Đọc file ngoài workspace mặc định bị tắt (`allow_external_read = false`).
    - **Prompt Injection Guard & Chống lặp:** Đánh dấu luồng dữ liệu ngoại lai không tin cậy (`tainted`: email đọc từ MailCraft hoặc dữ liệu đọc từ Business MCP), nhận diện mẫu injection tiếng Anh/tiếng Việt, chặn leo thang hành động nhạy cảm, tự động nén ngữ cảnh (`ContextManager`) và ngắt vòng lặp tool (`LoopDetector`).

### 4.1. Đa Model LLM (tối đa 3 model) & Ghi đè `model:` trong `SKILL.md`

- **Cấu hình tối đa 3 Model bổ trợ trong tab Cài đặt (`Settings.tsx`):**
  - EAA cho phép khai báo từ **1 đến 3 hồ sơ model (`models`)** với các trường `label`, `model`, `role` (`reasoning` | `vision` | `fast` | `coding` | `general`), `strengths` và `supportsVision`:
    - **Slot 1 — Suy luận sâu (`reasoning`):** ví dụ `gpt-oss:120b` làm model chính cho Orchestrator, lập kế hoạch và xử lý logic phức tạp.
    - **Slot 2 — Đọc ảnh & bản vẽ (`vision`):** ví dụ `gemma4:31b` (bật `supportsVision`) dùng cho đọc ảnh, bản vẽ PDF/CAD và `VisualVerifier`.
    - **Slot 3 — Tốc độ cao (`fast`):** ví dụ `deepseek-v4.1-flash` dùng cho phân loại nhanh, tóm tắt hoặc định dạng đầu ra.
  - Khi chạy **Multi-Agent Swarm**, Planner/Orchestrator tự động chọn model phù hợp cho từng Worker Subagent và hiển thị trực tiếp badge `🤖 <model>` trên sơ đồ topology.
- **Ghi đè model theo từng kỹ năng (`model:` trong `SKILL.md`):**
  - Trong YAML frontmatter của `SKILL.md` (hoặc mục **Model ưu tiên (`model`)** ở tab **Skills**), có thể chỉ định tên model cụ thể (ví dụ `gemma4:31b`, `gpt-oss:120b`) hoặc alias vai trò (`reasoning`, `vision`, `fast`).
  - Khi Skill được kích hoạt, giá trị `model:` của Skill sẽ được ưu tiên **ghi đè model mặc định** của Orchestrator/Chat cho tác vụ hoặc Worker Subagent sử dụng Skill đó.

---

## 5. Hướng dẫn cài đặt, build từ mã nguồn & Bảng lệnh CLI `eaa`

### 5.1. Dành cho người dùng cuối

1. Tải gói cài đặt mới nhất từ mục **Releases** của repository (hoặc artifact của workflow CI):
   - **Windows:** tệp cài đặt `.exe` (NSIS per-user — cài đặt trực tiếp vào thư mục người dùng, **không hỏi quyền Admin**).
   - **macOS:** tệp ảnh đĩa `.dmg`.
   - **Linux:** tệp thực thi `.AppImage`.
2. Mở **Enterprise AI Agent**, hoàn tất **Setup Wizard**:
   - Chọn vai trò của bạn để EAA tự động tải các Craft Apps cần thiết (cả CLI MCP và GUI).
   - Nếu dùng **Ollama Cloud** (`https://ollama.com`, model mặc định `gpt-oss:120b`), nhập `OLLAMA_API_KEY` (hoặc đặt biến môi trường `OLLAMA_API_KEY`). Nếu dùng **Ollama Local**, chọn `http://localhost:11434`.
3. Từ các lần mở sau, EAA tự động kiểm tra và cập nhật Craft Apps ngay khi khởi động (khi `auto_update_on_startup = true`), hoặc bạn có thể chủ động kiểm tra/cập nhật bất kỳ lúc nào trong tab **Craft Apps**.

### 5.2. Build & Chạy từ mã nguồn (Windows / macOS / Linux)

**Yêu cầu môi trường:**
- **Rust** toolchain ổn định (hỗ trợ Rust edition `2024`).
- **Node.js 22+** và `npm`.
- **Linux (Ubuntu/Debian):** cần cài thêm thư viện hệ thống cho Tauri v2 / WebKitGTK:
  ```bash
  sudo apt-get update
  sudo apt-get install -y libwebkit2gtk-4.1-dev libappindicator3-dev librsvg2-dev patchelf libdbus-1-dev pkg-config
  ```

**1. Kiểm thử & build Rust workspace:**
```powershell
cargo test --workspace
cargo build --workspace
```

**2. Chạy ứng dụng Desktop (chế độ phát triển):**
```powershell
cd apps/enterprise-desktop
npm install
npm run build
npm run tauri dev
```

**3. Đóng gói bộ cài đặt Desktop (User-Space):**
```powershell
cd apps/enterprise-desktop
# Windows (NSIS currentUser):
npx tauri build --bundles nsis
# macOS:
npx tauri build --bundles dmg
# Linux:
npx tauri build --bundles appimage
```

### 5.3. Bảng lệnh CLI `eaa`

Tất cả lệnh đều hỗ trợ cờ toàn cục `--data-dir <PATH>` để chỉ định thư mục dữ liệu user-space tùy chỉnh.

#### Quản lý Craft Apps (`eaa apps`)

| Lệnh | Mô tả |
|---|---|
| `eaa apps list` | Liệt kê toàn bộ Craft Apps kèm trạng thái cài đặt, phiên bản hiện tại, phiên bản mới nhất và nguồn repo (`fork` / `upstream` / `manifest`). |
| `eaa apps install <app>` | Tải bản mới nhất từ fork/upstream theo manifest cấu hình, kiểm chứng SHA-256 và cài đặt `<app>` (cả CLI MCP lẫn GUI). |
| `eaa apps install --manifest <path\|url> <app>` | Cài đặt `<app>` từ tệp manifest cục bộ, URL manifest hoặc đường dẫn binary cục bộ chỉ định thủ công. |
| `eaa apps check-updates` | Kiểm tra đồng thời phiên bản mới nhất cho toàn bộ Craft Apps (qua `releases/latest` + `SHA256SUMS.txt`). |
| `eaa apps update` | Tự động cập nhật tất cả Craft Apps đã cài đặt lên phiên bản mới nhất và dọn dẹp phiên bản cũ. |
| `eaa apps update <app>` | Cập nhật riêng một Craft App `<app>` lên phiên bản mới nhất. |
| `eaa apps install-role <roles...>` | Cài đặt toàn bộ Craft Apps và nạp Knowledge Templates cho một hoặc nhiều vai trò (`office`, `engineer`, `designer`, `manager`). |

#### Khởi tạo, LLM, Knowledge & Chat

| Lệnh | Mô tả |
|---|---|
| `eaa init` | Khởi tạo thư mục dữ liệu user-space, database SQLite và tệp `config.toml` mặc định. |
| `eaa llm ping` | Kiểm tra kết nối tới LLM provider đang cấu hình (Ollama Cloud hoặc Ollama Local). |
| `eaa knowledge index <dir>` | Lập chỉ mục các tài liệu `.md` và `.txt` trong `<dir>` vào Hybrid RAG Knowledge Base. |
| `eaa knowledge search <query> [--limit N]` | Tìm kiếm tri thức kèm trích dẫn nguồn (mặc định `--limit 3`). |
| `eaa chat "<prompt>" [--input <file>] [--llm ollama\|scripted]` | Gửi yêu cầu Copilot Chat một lượt (tự động định tuyến Craft Apps & Skills tối giản). |
| `eaa mail check [--llm ollama\|scripted]` | Kiểm tra hộp thư MailCraft, phân loại email mới và tạo task trên Control Board. |

#### Quản lý Flows, Jobs, Approvals, Business MCPs, Skills, Swarm & Eval

| Lệnh | Mô tả |
|---|---|
| `eaa flows list` | Liệt kê tất cả Visual DAG Flows (tích hợp sẵn và tùy chỉnh). |
| `eaa flows validate <file>` | Kiểm tra hợp lệ (không chu trình DAG) và biên dịch tệp Flow JSON/YAML. |
| `eaa flows run <flow_id> [--input <file>] [--prompt <text>] [--llm scripted\|ollama]` | Chạy một Flow theo ID (ví dụ `cad-qto`, `business-jira-triage`, `pdf-grid-word`). |
| `eaa run --flow <file> --input <file> --workspace <dir> [--llm ollama\|scripted]` | Chạy trực tiếp một tệp Flow vào workspace chỉ định. |
| `eaa jobs` / `eaa tasks` / `eaa show <job_id>` | Xem danh sách Jobs, danh sách Tasks trên Control Board hoặc chi tiết từng bước của một Job. |
| `eaa approve <job_id> [--note <text>] [--flow <file>] [--llm ...]` | Phê duyệt yêu cầu Tier 3 đang chờ và tiếp tục chạy Job. |
| `eaa reject <job_id> [--note <text>]` / `eaa rollback <job_id>` | Từ chối phê duyệt (kèm rollback) hoặc khôi phục toàn bộ thay đổi tệp của Job. |
| `eaa pause <job_id>` / `eaa resume <job_id>` / `eaa cancel <job_id>` | Tạm dừng, tiếp tục hoặc hủy một Job. |
| `eaa mcp list` / `eaa mcp test <server>` | Liệt kê các MCP servers (bao gồm Business MCPs) và kiểm tra kết nối/tool của server. |
| `eaa skills list` / `show <id>` / `add <file>` / `delete <id>` | Quản lý bộ kỹ năng Claude-compatible (`SKILL.md`). |
| `eaa swarm run "<prompt>" [--input <file>] [--max-rework N] [--skill <id>] [--auto-apply-skills] [--llm ...]` | Chạy điều phối Multi-Agent Swarm cho tác vụ phức tạp. |
| `eaa swarm list` / `eaa swarm show <swarm_id>` | Liệt kê các phiên Swarm đã chạy và xem chi tiết agent, thông điệp, đề xuất kỹ năng. |
| `eaa eval <dir> [--llm scripted\|ollama]` | Chạy bộ regression eval từ thư mục (ví dụ `evals/`). |

**Ví dụ nhanh:**
```powershell
.\target\debug\eaa.exe init
.\target\debug\eaa.exe apps install-role office engineer
.\target\debug\eaa.exe apps check-updates
.\target\debug\eaa.exe apps update
.\target\debug\eaa.exe flows run cad-qto --input samples/cad/nha_xuong_A.dwg.txt --llm scripted
.\target\debug\eaa.exe eval evals/ --llm scripted
```

---

## 6. Đồng bộ Fork với Upstream & Cấu hình `manifest_url` nội bộ

### 6.1. Đồng bộ toàn bộ 22 Fork về `cuongdm75/*` (`scripts/sync-artcraft-forks.ps1`)

Repository cung cấp sẵn script PowerShell [`scripts/sync-artcraft-forks.ps1`](scripts/sync-artcraft-forks.ps1) sử dụng GitHub CLI (`gh`) để đồng bộ đồng loạt cả **12 Craft Apps cốt lõi** và **10 ứng dụng mở rộng** từ upstream về các nhánh fork cá nhân.

**Yêu cầu:** Đã cài đặt [`gh`](https://cli.github.com/) và đăng nhập (`gh auth login`).

```powershell
# Kiểm tra thử (không thực thi sync):
.\scripts\sync-artcraft-forks.ps1 -DryRun

# Đồng bộ toàn bộ 22 repo fork thuộc tài khoản cuongdm75:
.\scripts\sync-artcraft-forks.ps1

# Hoặc đồng bộ cho tài khoản / organization khác:
.\scripts\sync-artcraft-forks.ps1 -Owner your-github-org
```

### 6.2. Cấu hình `manifest_url` nội bộ doanh nghiệp

Để triển khai tập trung trong mạng nội bộ doanh nghiệp (hoặc ghim phiên bản đã qua kiểm duyệt nội bộ):

1. Lưu trữ tệp manifest định dạng TOML (theo cấu trúc `crates/craft-installer/craft-manifest.toml`) hoặc JSON trên máy chủ nội bộ, ví dụ `https://intranet.company.local/craft-manifest.toml`.
2. Khai báo trong tab **Cài đặt** -> trường **Manifest URL** (và bật/tắt **Tự động kiểm tra và cập nhật Craft Apps khi khởi động EAA**), hoặc chỉnh trực tiếp trong `config.toml`:
   ```toml
   [craft]
   manifest_url = "https://intranet.company.local/craft-manifest.toml"
   auto_update_on_startup = true
   ```
3. Mỗi mục `[[apps]]` hoặc `[[extra_apps]]` trong manifest nội bộ có thể trỏ `repo` / `upstream_repo` về kho lưu trữ nội bộ hoặc URL tải trực tiếp trong `[apps.targets.windows|macos|linux]` kèm `sha256` để EAA kiểm chứng toàn vẹn trước khi giải nén.

---

## 7. Tự động cập nhật EAA & Quy trình CI/CD Auto-Release

### 7.1. Cơ chế tự động cập nhật EAA Desktop (`self_updater.rs`, `EaaUpdateNotice.tsx`)

Bên cạnh việc cập nhật hệ sinh thái Craft Apps, **EAA Desktop** còn tự động kiểm tra và cập nhật chính ứng dụng EAA từ GitHub Releases (`cuongdm75/enterprise-ai-agent`):

- **Kiểm tra nền & định kỳ:** Sau khi khởi động 4 giây (và lặp lại theo chu kỳ `check_interval_mins`, tối thiểu 15 phút), backend gọi GitHub Releases API (`/repos/{owner}/{repo}/releases/latest`) và so sánh SemVer (`compare_semver`) với phiên bản hiện tại.
- **Tải sẵn & xác thực SHA-256:** Khi `auto_download = true` (mặc định), EAA tự động chọn đúng bộ cài theo hệ điều hành (`select_platform_asset`: `.exe` NSIS trên Windows, `.AppImage` trên Linux, `.dmg` trên macOS), tải streaming kèm tiến trình (`eaa-update-status`) và kiểm tra mã băm **SHA-256** với tệp `checksums-sha256.txt` của release.
- **Thông báo changelog nhẹ & cài đặt 1 chạm:**
  - Banner `EaaUpdateNotice.tsx` hiển thị gọn nhẹ phiên bản mới (`vX.Y.Z -> vX.Y.W`), thanh tiến trình tải và 2–3 điểm nổi bật từ changelog kèm nút mở rộng xem chi tiết hoặc mở trang GitHub Release.
  - Người dùng có thể nhấn **Tải & Cập nhật**, **Cài đặt & Khởi động lại** (Windows chạy trình cài đặt `/S` và tự mở lại app; Linux hỗ trợ thay thế `AppImage`; macOS mở `.dmg`), **Để sau**, hoặc **Bỏ qua bản này**.
  - Sau khi nâng cấp thành công, lần mở app tiếp theo sẽ hiển thị toast chúc mừng phiên bản mới và cập nhật số phiên bản ở Sidebar.
- **Cấu hình trong `config.toml` & tab Cài đặt (`Chung & LLM`):**
  ```toml
  [eaa_update]
  enabled = true
  auto_download = true
  check_interval_mins = 60
  github_repo = "cuongdm75/enterprise-ai-agent"
  ```

### 7.2. Quy trình GitHub Actions tự build Release khi commit lên `main` (`.github/workflows/desktop-release.yml`)

Mỗi khi push commit mới lên nhánh `main` (hoặc đẩy tag `v*` / chạy thủ công `workflow_dispatch`):

1. **`rust-checks`:** Build frontend và chạy toàn bộ `cargo test --workspace --exclude eval-suite` trên Ubuntu 22.04.
2. **`prepare-release`:** Nếu commit message không chứa `[skip release]`, tự động đọc `major.minor` từ `apps/enterprise-desktop/src-tauri/tauri.conf.json`, tìm tag `v<major>.<minor>.*` mới nhất để tính phiên bản SemVer tiếp theo (`v<major>.<minor>.<next_patch>`), đồng thời trích xuất changelog ngắn gọn từ lịch sử commit kể từ tag trước.
3. **`build-desktop`:** Đồng bộ phiên bản phát hành tạm thời trong working tree của runner (`tauri.conf.json`, `package.json`, `Cargo.toml`) và build song song cho 3 nền tảng: **Windows** (`.exe` NSIS), **macOS** (`.dmg`) và **Linux** (`.AppImage`).
4. **`publish-release`:** Gom tất cả artifact từ 3 nền tảng, sinh tệp `checksums-sha256.txt` và phát hành GitHub Release mới nhất (`make_latest: true`) kèm release notes gọn nhẹ.

---

## 8. Giấy phép (License)

Dự án **Enterprise AI Agent (EAA)** được phát hành theo mô hình **giấy phép kép (Dual License)**, khớp với khai báo `license = "MIT OR Apache-2.0"` trong [`Cargo.toml`](Cargo.toml). Bạn có thể lựa chọn sử dụng mã nguồn theo một trong hai giấy phép sau:

- **MIT License** — xem toàn văn tại [`LICENSE-MIT`](LICENSE-MIT)
- **Apache License, Version 2.0** — xem toàn văn tại [`LICENSE-APACHE`](LICENSE-APACHE)

> **Lưu ý về các ứng dụng tích hợp:** Các ứng dụng thuộc hệ sinh thái **Craft Apps / ArtCraft Suite** và các thư viện/MCP bên ngoài do EAA tải về tuân theo giấy phép riêng tại từng kho lưu trữ gốc tương ứng.
