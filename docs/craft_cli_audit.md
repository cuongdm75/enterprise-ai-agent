# Báo Cáo Kiểm Toán Môi Trường Craft / ArtCraft CLI & MCP

**Ngày kiểm toán**: 2026-12-15 *(cập nhật FilmCraft 0.21.1 & bổ sung EffectCraft 0.27.0 ngày 2026-12-27)*  
**Máy mục tiêu**: Windows x64 (`d:\enterprise-ai-agent`)  
**Phạm vi**: Khám phá toàn bộ binary `*-cli.exe` và MCP server thuộc hệ sinh thái Craft / ArtCraft trên máy (ưu tiên bộ công cụ Office: Word/DOCX, Excel/XLSX, PowerPoint/PPTX, PDF), kiểm chứng thực nghiệm `--version`, `--help`, `<subcommand> --help`, khả năng batch/stdin/JSON/schema, đối chiếu `tools/list` qua MCP stdio thực tế, và phân loại năng lực thực thi (`CLI-direct`, `CLI-batch`, `MCP-stateful`, `Hybrid`) phục vụ nâng cấp kiến trúc **Adaptive Hybrid MCP + Direct CLI**.

---

## 1. Tóm Tắt Điều Hành (Executive Summary)

1. **Tổng số ứng dụng Craft có `*-cli.exe` đã kiểm chứng**: **11 ứng dụng đã cài đặt trên máy** (đủ **4/4 ứng dụng Office trọng tâm**: `word`, `grid`, `deck`, `pdf`, cộng thêm `cad`, `fig`, `mail`, `note`, `photo`, `film`, và `craft-anything`), cùng **1 ứng dụng VFX mới kiểm chứng live từ bản portable** (**EffectCraft `0.27.0`**, chưa cài vào `installed.json`), **1 MCP aggregator** (`craft-ai-mcp.exe`) và **1 test mock server** (`mock-craft-mcp.exe`).
2. **Không có binary Craft nào nằm trong `PATH` hệ thống**: Toàn bộ binary phân tán ở **2 nguồn chính**:
   - **EAA-managed runtime** (`%LOCALAPPDATA%\EnterpriseAIAgent\data\apps\<app>\<version>\*-cli.exe`): Chứa **10 ứng dụng** đã cấu hình sẵn trong `%LOCALAPPDATA%\EnterpriseAIAgent\data\config.toml` và `data\apps\installed.json`. **Lưu ý quan trọng**: nhiều bản ở đây **mới hơn** hoặc là **bản fork chuyên biệt** so với `C:\Program Files\ArtCraft\` (`word 0.21.0` vs `0.20.2`, `mail 0.18.0` vs `0.16.0`, `pdf 0.23.1-vector.1` fork có `vectors`/`export-dxf` vs `0.23.2` upstream).
   - **ArtCraft Launcher / System install** (`C:\Program Files\ArtCraft\`, `C:\Program Files\MailCraft\`, `C:\Program Files\Craft Anything\`, `%LOCALAPPDATA%\Programs\ArtCraft\Launcher\`): Chứa 8 bộ cài desktop + CLI và `craft-ai-mcp.exe`.
3. **Phát hiện thực nghiệm cốt lõi về Stdin / Batch (tránh lỗi thiết kế cho `CliExecutor`)**:
   - Trong 4 ứng dụng Office, **CHỈ `wordcraft-cli` hỗ trợ pipe trực tiếp qua stdin (`run --script -`)** (đã kiểm chứng `exit 0`). Với media/VFX, cả **`filmcraft-cli` (`run -`)** lẫn **`effectcraft-cli` (`run --commands -`)** đều hỗ trợ stdin trực tiếp (đã kiểm chứng `exit 0`).
   - **`gridcraft-cli` (`run --script -`)**, **`deckcraft-cli` (`run --cmd-file -`)**, **`pdfcraft-cli` (`run --script -`)**, và **`figcraft-cli` (`run -`)** đều **KHÔNG hỗ trợ `-` làm stdin** — trả về `exit 1` với `os error 2: The system cannot find the file specified`. Do đó `CliExecutor` bắt buộc phải hỗ trợ chiến lược **Temp-File Batch** (ghi script tạm `.jsonl` / `.txt` / `.json` vào workspace scratch, truyền path, rồi dọn dẹp) bên cạnh stdin pipe cho `wordcraft-cli` và `filmcraft-cli`.
   - **`photocraft-cli`** cung cấp thêm chế độ **`serve`** (JSON-lines stateful daemon trên stdio hoặc `127.0.0.1:<PORT>`), hoạt động như một giao thức batch/RPC nhẹ thay thế MCP.
4. **Tính đồng nhất của Catalog & Schema**:
   - `pdfcraft-cli tools` xuất đầy đủ **224** JSON Schema (`input_schema`, `read_only`, `command`) — lý tưởng cho kiểm tra `jsonschema` trước khi chạy.
   - `word`, `grid`, `cad`, `fig`, `mail`, `photo`, `film`, `craft-anything` đều hỗ trợ `commands --json` (hoặc `commands` xuất JSON mặc định ở `cad`).
   - **Ngoại lệ cần lưu ý**: `deckcraft-cli commands` và `notecraft-cli commands` chỉ xuất **plain text** (bỏ qua `--json`), và `notecraft-cli --help` trả về **`exit 1`** (parser thủ công, chỉ in usage khi không truyền tham số).
5. **Ứng dụng chưa cài đặt (Missing vs Manifest)**: Trong `crates/craft-installer/craft-manifest.toml`, còn **4 app lõi** (`solid`, `vector`, `skylark`, `zalo`) và **9/10 `extra_apps`** (`light`, `effect`, `ani`, `design`, `sound`, `texture`, `material`, `stencil`, `loop`) chưa cài binary vào `%LOCALAPPDATA%\EnterpriseAIAgent\data\apps\` (mặc dù `LightCraft` và `EffectCraft` có thư mục cấu hình/dữ liệu tồn dư; riêng **EffectCraft `0.27.0`** đã tải và kiểm chứng live độc lập tại scratch, và manifest đã đồng bộ lên `0.27.0`).

---

## 2. Phạm Vi Tìm Kiếm & Bản Đồ Nguồn Binary

### 2.1. Các vị trí đã quét trên máy

| Khu vực quét | Đường dẫn cụ thể | Kết quả phát hiện |
|---|---|---|
| `PATH` hệ thống | 15 thư mục (`%USERPROFILE%\.cargo\bin`, `.local\bin`, `WindowsApps`, `Antigravity\bin`, `NodeJS`, `uv`, `MinGit`, ...) | **0** binary Craft `*-cli.exe` trong `PATH` (chỉ có Windows built-in `ActionsMcpHost.exe`, `ShellMcpServers.Packaging.exe`) |
| EAA Managed Apps | `C:\Users\cuong\AppData\Local\EnterpriseAIAgent\data\apps\` | **10** `*-cli.exe` (`word`, `grid`, `deck`, `pdf`, `cad`, `fig`, `mail`, `note`, `photo`, `film`) + `note\0.0.34\voice\whisper-cli.exe` + `installed.json` |
| EAA Tools & Data | `C:\Users\cuong\AppData\Local\EnterpriseAIAgent\tools\`, `data\config.toml` | `tools\pdfcraft\pdfcraft-cli.exe` (trùng bản `0.23.1-vector.1`), `data\config.toml` (khai báo 10 MCP server), `tools_index.bin`, `subtools_index.bin`, `routing_cache.bin` |
| Program Files | `C:\Program Files\ArtCraft\`, `C:\Program Files\MailCraft\`, `C:\Program Files\Craft Anything\` | **8** `*-cli.exe` (`word`, `grid`, `deck`, `pdf`, `cad`, `fig`, `mail`, `craft-anything`) kèm GUI `.exe` |
| LocalAppData Programs | `%LOCALAPPDATA%\Programs\ArtCraft\Launcher\`, `%LOCALAPPDATA%\Programs\DriveCraft\` | `craft-ai-mcp.exe`, `artcraft-launcher.exe`; `drivecraft.exe` + `rclone.exe` (không có CLI/MCP riêng) |
| LocalAppData EAA Install | `%LOCALAPPDATA%\Enterprise AI Agent\` | `enterprise-desktop.exe`, `mock-craft-mcp.exe` |
| ArtCraft Launcher Metadata | `%LOCALAPPDATA%\ArtCraft Launcher\installed.json` | Danh sách 8 release MSI đã cài (`cadcraft`, `craft-anything`, `deckcraft`, `figcraft`, `gridcraft`, `mailcraft`, `pdfcraft`, `wordcraft`) |
| Sibling Repos & Workspace | `D:\pdfcraft\target\{debug,release}\`, `D:\enterprise-ai-agent\` | `D:\pdfcraft\target\release\pdfcraft-cli.exe` (`0.23.1` dev build), `crates\craft-installer\craft-manifest.toml`, `docs\MCP_COMMAND_DOMAIN_AUDIT.md`, `config.example.toml` |
| Agent MCP Configs | `%USERPROFILE%\.gemini\config\mcp_config.json`, `%USERPROFILE%\.gemini\antigravity\mcp_config.json` | `.gemini\config\mcp_config.json` đăng ký `craft-anything` (`C:\Program Files\Craft Anything\craft-anything-cli.exe mcp`) và `extendlm` |
| AppData Roaming / Local | `%APPDATA%\*Craft*`, `%LOCALAPPDATA%\*Craft*` | Thư mục dữ liệu/config của 10+ app; ghi nhận tồn dư `LightCraft\ui.json`, `EffectCraft\` dù binary chưa cài |

---

## 3. Bảng Tổng Hợp Toàn Bộ Binary Đã Phát Hiện

### 3.1. Bộ 4 Ứng Dụng Office Trọng Tâm (Ưu tiên hàng đầu)

| App (`server_id`) | Domain đề xuất | Đường dẫn chuẩn (EAA Active) | Phiên bản (`--version`) | Kích thước (bytes) | Mtime | Bản trùng lặp / Khác biệt phiên bản trên máy |
|---|---|---|---|---:|---|---|
| **WordCraft** (`word`) | `office.document` | `C:\Users\cuong\AppData\Local\EnterpriseAIAgent\data\apps\word\0.21.0\wordcraft-cli.exe` | `wordcraft-cli 0.21.0` | `120,789,360` | `2026-12-10 08:59:12` | `C:\Program Files\ArtCraft\WordCraft\wordcraft-cli.exe` (`0.20.2`, `119,067,504` B, mtime `2026-12-07 02:44:24`) — **cũ hơn** |
| **GridCraft** (`grid`) | `office.spreadsheet` | `C:\Users\cuong\AppData\Local\EnterpriseAIAgent\data\apps\grid\0.20.0\gridcraft-cli.exe` | `gridcraft-cli 0.20.0` | `27,043,696` | `2026-12-10 08:57:21` | `C:\Program Files\ArtCraft\GridCraft\gridcraft-cli.exe` (`0.20.0`, `27,043,696` B, mtime `2026-11-29 04:08:38`) — **trùng SHA256** |
| **DeckCraft** (`deck`) | `office.presentation` | `C:\Users\cuong\AppData\Local\EnterpriseAIAgent\data\apps\deck\0.20.0\deckcraft-cli.exe` | `deckcraft-cli 0.20.0` | `97,246,064` | `2026-12-10 08:53:47` | `C:\Program Files\ArtCraft\DeckCraft\deckcraft-cli.exe` (`0.20.0`, `97,246,064` B, mtime `2026-11-28 20:38:34`) — **trùng SHA256** |
| **PdfCraft** (`pdf`) | `office.pdf` | `C:\Users\cuong\AppData\Local\EnterpriseAIAgent\data\apps\pdf\0.23.1-vector.1\pdfcraft-cli.exe` | `pdfcraft-cli 0.23.1` *(fork `cuongdm75/pdfcraft`)* | `71,650,872` | `2026-12-10 08:57:53` | 1) `C:\Program Files\ArtCraft\PdfCraft\pdfcraft-cli.exe` (`0.23.2` upstream, `116,393,328` B, **thiếu** `vectors`/`export-dxf` & chỉ có `217` tools vs `224`)<br>2) `%LOCALAPPDATA%\EnterpriseAIAgent\tools\pdfcraft\pdfcraft-cli.exe` (`71,650,872` B)<br>3) `D:\pdfcraft\target\release\pdfcraft-cli.exe` (`71,650,872` B, dev build) |

### 3.2. Các Ứng Dụng Craft / ArtCraft & MCP Khác Đã Cài Đặt

| App (`server_id`) | Domain | Đường dẫn chuẩn (Active) | Phiên bản (`--version`) | Kích thước (bytes) | Mtime | Bản khác / Ghi chú |
|---|---|---|---|---:|---|---|
| **CADCraft** (`cad`) | `cad` | `%LOCALAPPDATA%\EnterpriseAIAgent\data\apps\cad\0.22.1\cadcraft-cli.exe` | `cadcraft-cli 0.22.1 (298515c6...)` | `81,547,112` | `2026-12-17 21:01:50` | Đi kèm `cadcraft.exe` (`140,086,128` B) + `portable.txt` (`cadcraft-cli` bỏ qua `portable.txt`, dùng `--config-dir`) |
| **FigCraft** (`fig`) | `fig` | `%LOCALAPPDATA%\EnterpriseAIAgent\data\apps\fig\0.20.0\figcraft-cli.exe` | `figcraft-cli 0.20.0` | `119,034,224` | `2026-12-10 08:55:49` | Trùng bản `C:\Program Files\ArtCraft\FigCraft\figcraft-cli.exe` |
| **MailCraft** (`mail`) | `mail` | `%LOCALAPPDATA%\EnterpriseAIAgent\data\apps\mail\0.18.0\mailcraft-cli.exe` | `mailcraft-cli 0.18.0` | `55,424,888` | `2026-12-14 18:18:43` | `C:\Program Files\MailCraft\mailcraft-cli.exe` là `0.16.0` (`44,769,792` B) — **cũ hơn** |
| **NoteCraft** (`note`) | `note` | `%LOCALAPPDATA%\EnterpriseAIAgent\data\apps\note\0.0.34\notecraft-cli.exe` | `notecraft-cli 0.0.34` | `11,590,480` | `2026-12-14 18:18:53` | Không có trong Program Files; đi kèm `voice\whisper-cli.exe` |
| **PhotoCraft** (`photo`) | `photo` | `%LOCALAPPDATA%\EnterpriseAIAgent\data\apps\photo\0.24.6\photocraft-cli.exe` | `photocraft-cli 0.24.6 (3d66f4ef4)` | `150,647,160` | `2026-12-14 19:32:29` | Không có trong Program Files; catalog lên **1,040** lệnh (tăng từ 961 bản bundled) |
| **FilmCraft** (`film`) | `film` | `%LOCALAPPDATA%\EnterpriseAIAgent\data\apps\film\0.21.1\filmcraft-cli.exe` | `filmcraft-cli 0.21.1` | `103,257,456` | `2026-12-10 13:23:08` | Không có trong Program Files |
| **Craft Anything** | `reverse-eng` | `C:\Program Files\Craft Anything\craft-anything-cli.exe` | `craft-anything-cli 0.6.1` | `39,992,704` | `2026-11-12 01:31:02` | Đăng ký trong `~/.gemini/config/mcp_config.json`, chưa có trong EAA `data\apps` |
| **ArtCraft MCP Hub** | `aggregator` | `%LOCALAPPDATA%\Programs\ArtCraft\Launcher\craft-ai-mcp.exe` | `0.1.0` *(qua MCP `initialize`; `--version` exit 1)* | `804,232` | `2026-11-30 14:07:04` | Chỉ nhận `--stdio`; expose 4 meta-tools (`craft_list_apps`, `craft_find_tools`, `craft_describe_tool`, `craft_call_tool`) |
| **Mock Craft MCP** | `test` | `%LOCALAPPDATA%\Enterprise AI Agent\mock-craft-mcp.exe` | *(internal test fixture)* | `4,467,673` | `2026-12-14 15:24:27` | Bản build debug/release tại `d:\enterprise-ai-agent\target\{debug,release}\mock-craft-mcp.exe` |

### 3.3. Ứng Dụng Trong `craft-manifest.toml` Chưa Cài Đặt Trên Máy

| Nhóm manifest | App (`binary_name`) | Trạng thái trên máy | Dấu vết cấu hình / thư mục tìm thấy |
|---|---|---|---|
| `[[apps]]` (Core) | `solid` (`solidcraft-cli.exe`), `vector` (`vectorcraft-cli.exe`), `skylark` (`Skylark.exe`), `zalo` (`ctdozlite.exe`) | **Chưa cài** | Chỉ khai báo trong `crates/craft-installer/craft-manifest.toml` |
| `[[extra_apps]]` | `effect` (`effectcraft-cli.exe`) | **Chưa cài vào `installed.json`** *(đã khảo sát live bản portable `v0.27.0`)* | Manifest đã đồng bộ lên **`v0.27.0`** (upstream `storytold/effectcraft`). Có dữ liệu tồn dư `%LOCALAPPDATA%\EffectCraft\`. |
| `[[extra_apps]]` | `light` (`lightcraft-cli.exe`) | **Chưa cài binary** | Có dữ liệu tồn dư `%APPDATA%\LightCraft\ui.json`, `%USERPROFILE%\Pictures\LightCraft Library` |
| `[[extra_apps]]` | `ani`, `design`, `sound`, `texture`, `material`, `stencil`, `loop` | **Chưa cài** | Chỉ khai báo trong `crates/craft-installer/craft-manifest.toml` |
| Khác (ngoài manifest) | `DriveCraft` (`%LOCALAPPDATA%\Programs\DriveCraft\drivecraft.exe`) | Đã cài GUI + `rclone.exe` | Không có `drivecraft-cli.exe` hay MCP server |

---

## 4. Chi Tiết Kiểm Toán Từng Binary CLI (Ưu Tiên 4 Ứng Dụng Office)

### 4.1. WordCraft — `wordcraft-cli.exe` (`0.21.0`)

- **Parser**: Custom parser (không dùng `clap` subcommand help; `<subcommand> --help` in lại toàn bộ top-level usage, `exit 0`).
- **Biến môi trường & Bảo mật**:
  - Mật khẩu file Word: `--password PASS`, `--password-file PATH`, hoặc `WORDCRAFT_PASSWORD`.
  - Khổ giấy chuẩn hóa đa máy: `WORDCRAFT_REGION=en-US` (tránh lệ thuộc `LC_PAPER`/locale).
- **Subcommands & Tham số**:

| Subcommand | Tham số bắt buộc | Tham số tùy chọn & Kiểu | Output / Exit Codes |
|---|---|---|---|
| `convert` | `<in>`, `<out>` | `[--markup]`, `[--update-fields]`, `[--strict]`, `[--format wordml2003\|flatopc]` | Hỗ trợ `docx, doc [read], pdf, odt, rtf, html, md, tex, txt, json, png, xml`. `--strict` (pdf/png) không ghi file và **exit 3** (JSON report trên stderr) nếu thiếu glyph/ảnh lỗi. |
| `info` | `<file>` | `[--password ...]` | JSON (pages, words, paragraphs, properties) |
| `text` | `<file>` | `[--password ...]` | Plain text |
| `inspect` | `<file>` | `[--password ...]` | JSON cấu trúc tài liệu |
| `render` | `<file>`, `<out.png>` | `[--page N]` (int), `[--scale S]` (float), `[--strict]` | PNG; `--strict` **exit 3** nếu thiếu glyph/ảnh lỗi |
| `run` | *(tối thiểu 1 trong `--script`/`--cmd`)* | `[--file F \| --template T]`, `[--script FILE\|-]`, `[--cmd 'id={json}' ...]`, `[--save OUT ...]`, `[--page N]`, `[--scale S]`, `[--print]`, `[--author NAME]` | **Batch chuẩn qua stdin (`--script -`) hoặc file JSON**: `{"file"?, "template"?, "commands": [{"command": id, "params"?: {...}} \| id, ...], "save"?: [OUT, ...]}`. Hỗ trợ lặp `--save` để xuất cả `.docx` và `.pdf` trong 1 lần chạy. |
| `commands` | — | `[--json]` | **685** lệnh JSON (`id, label, location, mutates, params, shortcut`, `182,503` B) |
| `validate` | `<file>` | `[--json]` | **Exit codes rõ ràng**: `0` pass, `1` fail, `2` incomplete, `3` usage/IO |
| `parity` | — | `[--markdown]` | Báo cáo parity tính năng |
| `zotero` | `<command>`, `<file>` | `[--cmd ...]`, `[--save OUT]`, `[--trace]`, `[--port P]` | Tương tác Zotero đang chạy |
| `mcp` | — | `[--automation-read-root DIR]`, `[--automation-write-root DIR]`, `[--headless]`, `[--when-closed launch\|headless\|error]`, `[--author NAME]` | MCP stdio (**19** tools). Headless bắt buộc cả read-root & write-root. |

- **Kiểm chứng thực nghiệm stdin**: `echo '{"commands":["file.new"]}' | wordcraft-cli run --script - --print` → **`exit 0`**, stdout: `file.new: {"anchor":...}`.

---

### 4.2. GridCraft — `gridcraft-cli.exe` (`0.20.0`)

- **Parser**: Custom parser (`<subcommand> --help` in lại top-level usage, `exit 0`).
- **Subcommands & Tham số**:

| Subcommand | Tham số bắt buộc | Tham số tùy chọn & Kiểu | Output / Exit Codes |
|---|---|---|---|
| `info` | `<file>` | `[--json]` | Sheets, used ranges, tables, charts, defined names |
| `convert` | `<in>`, `<out>` | `[--sheet NAME]` | `xlsx/csv/tsv/json/html/pdf` theo extension |
| `eval` | `<formula>` | `[--in FILE]`, `[--sheet S]`, `[--cell A1]`, `[--json]` | Tính công thức trực tiếp (stateless) |
| `cat` | `<file>` | `[--range A1:D20]`, `[--sheet S]`, `[--formulas]`, `[--csv]` | Đọc vùng dữ liệu / công thức |
| `check` | `<file-or-dir>...` | `[--json]`, `[--tolerance 1e-9]`, `[--max-report N]` | Oracle kiểm chứng cached-value & round-trip XLSX (**exit 1** nếu có sai lệch) |
| `run` | — | `[--in FILE \| --sample NAME]`, `[--cmd 'id={json}']...`, `[--script FILE.jsonl]`, `[--out FILE]`, `[--print RANGE]`, `[--quiet]` | Batch qua file `.jsonl` (`id={json}` hoặc `{"command":"id","params":{...}}`, bỏ qua dòng trống/`#`/`//`). **KHÔNG hỗ trợ `--script -`**. |
| `commands` | — | `[--json]`, `[--search X]` | **391** lệnh JSON (`id, label, menu, params, shortcut`, `105,334` B) |
| `functions` | — | `[--json]`, `[--search X]`, `[--category C]` | **516** hàm bảng tính JSON (`category, description, name, signature`, `94,037` B) |
| `sandbox-check` | — | `[--read PATH]...`, `[--exec PATH]...`, `[-- PROGRAM ARGS...]` | Kiểm tra khả năng sandbox của OS |
| `send` | `<port>`, `<method>` | `[json]` | Gửi lệnh trực tiếp tới GUI app đang mở `--control` |
| `mcp` | — | `[--connect PORT]`, `[--in FILE \| --sample NAME]` | MCP stdio (**22** tools). **Lưu ý**: Hiện **KHÔNG** có cờ `--automation-read-root` / `--automation-write-root` hay `--headless`! |

- **Kiểm chứng thực nghiệm stdin**: `gridcraft-cli run --script - --quiet` → **`exit 1`**, stderr: `gridcraft-cli: -: The system cannot find the file specified. (os error 2)`.

---

### 4.3. DeckCraft — `deckcraft-cli.exe` (`0.20.0`)

- **Parser**: Custom parser có hỗ trợ per-subcommand help (`deckcraft-cli <subcommand> --help` / `help <subcommand>`, `exit 0`).
- **Lưu ý quan trọng về Pipe/Signal**: Help ghi rõ: *"If an output reader closes early, `run`, `render`, `render-transition` and `convert` continue; their exit status reflects the work, not output delivery. Stop the process to cancel them."*
- **Subcommands & Tham số**:

| Subcommand | Tham số bắt buộc | Tham số tùy chọn & Kiểu | Output / Exit Codes |
|---|---|---|---|
| `info` | `<FILE>` | — | JSON (slides, layouts, theme fonts, sections, slide size) |
| `render` | `(FILE \| --sample)`, `<OUT>` | `[--slide N \| --all]`, `[--scale S]` (default 2 = 1920x1080), `[--edit]`, `[--transparent]` | PNG (với `--all`, `<OUT>` là thư mục xuất `slide-01.png`...) |
| `render-transition` | `<FILE>`, ... | — | Xuất các frame hiệu ứng chuyển slide ra PNG |
| `convert` | `<IN>`, `<OUT>` | — | `.deckcraft`, `.pptx`, `.pdf`, `.txt`, `.md`, `.png`, `.jpg`, `.gif` |
| `run` | — | `[--in FILE \| --sample]`, `[--cmd COMMAND[=PARAMS] \| --cmd-file FILE]...`, `[--save OUT]`, `[--export OUT [--export-params JSON]]`, `[--print]` | Batch qua `--cmd-file FILE` (UTF-8, tối đa **16 MiB/dòng** để nhúng media, chấp nhận CRLF & BOM, `#` comment; lặp & trộn với `--cmd` theo thứ tự). **KHÔNG hỗ trợ `--cmd-file -`**. |
| `commands` | — | `[FILTER]` | **331** lệnh dạng **plain text** (`36,689` B; **không có `--json`**) |
| `describe` | `<COMMAND>` | — | Mô tả chi tiết tham số và output của 1 lệnh |
| `app` | `<COMMAND> [PARAMS]` hoặc `--method <M> [PARAMS]` | `[--port PORT]` (default 7979) | Gửi 1 yêu cầu JSON tới DeckCraft GUI (`--control`) |
| `mcp` | — | `[--connect PORT]`, `[--sample]`, `[--automation-read-root DIR]...`, `[--automation-write-root DIR]...` | MCP stdio (**25** tools). Hỗ trợ **repeatable** read/write roots (xung đột với `--connect`). |

- **Kiểm chứng thực nghiệm stdin**: `deckcraft-cli run --cmd-file - --print` → **`exit 1`**, stderr: `deckcraft-cli: -: The system cannot find the file specified. (os error 2)`.

---

### 4.4. PdfCraft — `pdfcraft-cli.exe` (`0.23.1-vector.1` fork vs `0.23.2` upstream)

- **Parser**: Custom parser (`<subcommand> --help` in lại toàn bộ usage, `exit 0`).
- **Khác biệt giữa 2 bản cài trên máy**:
  - **EAA Active (`0.23.1-vector.1`, fork `cuongdm75/pdfcraft`)**: Có thêm 2 subcommand CAD/Vector là **`vectors`** và **`export-dxf`**, hỗ trợ **`--log FILE`**, **`--dry-run`** trong `batch`, **`--headless` / `--when-closed`** trong `mcp`, và expose **224** automation tools (`pdfcraft-cli tools`).
  - **Program Files (`0.23.2`, upstream `storytold/pdfcraft`)**: Không có `vectors` / `export-dxf`, chỉ có **217** automation tools.
- **Subcommands & Tham số (trên bản EAA Active `0.23.1-vector.1`)**:

| Subcommand | Tham số bắt buộc | Tham số tùy chọn & Kiểu | Output / Exit Codes |
|---|---|---|---|
| `info` | `<file.pdf>` | `[--password PW]` | JSON (kèm PDF/A, PDF/UA level) |
| `render` | `<file.pdf>`, `--page N`, `--out x.png` | `[--dpi 96]` | `.png`, `.jpg`, `.tif`, `.pam` |
| `text` | `<file.pdf>` | `[--page N]` | Text phân trang bằng form feed (`\f`) |
| `vectors` *(fork)* | `<file.pdf>` | `[--page N]`, `[--summary-only]`, `[--max-primitives N]`, `[--no-text]`, `[--password PW]` | JSON vector primitives & OCG layers |
| `export-dxf` *(fork)* | `<file.pdf>`, `--out path.dxf\|dir` | `[--pages 1,3-5]`, `[--units mm\|in]`, `[--scale F]`, `[--version r12\|r2000\|r2010\|r2018]`, `[--no-layers]`, `[--include-text]`, `[--password PW]` | ASCII DXF giữ nguyên OCG layers |
| `edit` | `<in.pdf>`, `--out out.pdf` | `[--rotate 1,3:90]`, `[--delete 2,4]`, `[--move 5:1]`, `[--insert-blank 1]`, `[--title T]`, `[--author A]`, `[--full]` | Chạy tuần tự theo thứ tự cờ |
| `combine` | `<a.pdf> <b.pdf> ...`, `--out combined.pdf` | — | Ghép nhiều PDF |
| `extract` | `<in.pdf>`, `--pages 1,3,5-8`, `--out out.pdf` | — | Trích trang theo đúng thứ tự chỉ định |
| `split` | `<in.pdf>`, `(--every N \| --before 3,7)` | `[--out-dir DIR]` | Tách PDF |
| `check` | `<files or dirs...>` | `[--timeout 20]`, `[--dpi 36]`, `[--json out.json]` | Kiểm tra lỗi render/parse hàng loạt |
| `audit` | `<file.pdf>` | `[--password PW]` | Phát hiện faux redactions (**exit != 0** khi phát hiện) |
| `batch` | `<files or dirs...>`, `--steps convert,ocr,optimize`, `--out-dir DIR` | `[--recursive]`, `[--root DIR]`, `[--stop-on-error]`, `[--ppi 150]`, `[--quality 60]`, `[--dpi 300]`, `[--language en]`, `[--ocr-all-pages]`, `[--log FILE]`, `[--dry-run]` | Xử lý pipeline hàng loạt trên thư mục |
| `tools` | — | — | **224** automation tools + **JSON Schema đầy đủ** (`341,011` B: `command, description, input_schema, name, read_only`) |
| `run` | `<tool> [key=value ...]` hoặc `--script steps.json` | `[--root DIR]`, `[--out image.png]`, `[--report]` | Batch qua file JSON array `[{"tool":"doc_open","args":{...}}, ...]`; `--report` in 1 JSON tổng hợp. **KHÔNG hỗ trợ `--script -`**. |
| `mcp` | — | `[--root DIR]`, `[--compact]`, `[--automation-read-root DIR]`, `[--automation-write-root DIR]`, `[--headless]`, `[--when-closed launch\|headless\|error]` | MCP stdio (**17** tools với `--compact`, **224** tools khi không `--compact`). **Lưu ý OCR (`ocr_status`)**: engine `ocrs` tích hợp **chỉ hỗ trợ tiếng Anh (`en`)**; máy chưa cài Tesseract `vie` nên bản vẽ scan tiếng Việt phải kết xuất `page_render` + Vision LLM + HITL (không dùng `ocrs` EN-only cho BOQ). |
| `ui` | `--control PORT`, `(--control-token-file FILE \| --control-token TOKEN)`, `<method>` | `[key=value ...]`, `[--out shot.png]` | Điều khiển GUI PdfCraft |

- **Kiểm chứng thực nghiệm stdin**: `pdfcraft-cli run --script - --report` → **`exit 1`**, stderr: `pdfcraft-cli: -: The system cannot find the file specified. (os error 2)`.

---

### 4.5. CADCraft — `cadcraft-cli.exe` (`0.22.1`)

- **Domain đề xuất**: `cad.drawing`
- **Parser**: `clap` chuẩn (`-h`/`--help`, subcommand help đầy đủ). Biến môi trường: `CADCRAFT_CONFIG_DIR`, `CADCRAFT_FONTALT`, `CADCRAFT_FONTFALLBACK`. **8 subcommands**: `info`, `convert`, `run`, `commands`, `mcp`, `perf`, `sample`, `roundtrip`.
- **Lưu ý PDF / Font / Đơn vị**: Đọc vector PDF trang 1 (`info`/`convert`/`run`; `execute pdfimport` hỗ trợ `page`). Không đọc SHX font (dùng TTF hệ thống qua `--fontalt` / `--fontfallback`). Mặc định `new_drawing`/`run` dùng hệ **imperial** nếu không truyền `metric: true`/`--metric` (`INSUNITS=4` mm).

| Subcommand | Tham số bắt buộc | Tham số tùy chọn & Kiểu | Output / Ghi chú |
|---|---|---|---|
| `info` | `<FILE>` (`dxf, dwg, svg, svgz`, hoặc trang 1 PDF vector) | `[--compact]` | JSON tóm tắt bản vẽ (1 dòng với `--compact`); báo `skipped`/`readNotes` |
| `convert` | `<IN>`, `<OUT>` (`dxf, dwg, dwt, svg, png, pdf`) | `[--window x0,y0,x1,y1]`, `[--view extents\|current]`, `[--in-place]`, `[--config-dir DIR]`, `[--fontalt F]`, `[--fontfallback F]` | Render mặc định PNG 2400×1600 |
| `run` | — *(mở `[FILE]...` hoặc tạo bản vẽ mới)* | `[--sample]`, `[--metric]`, `[--script <TEXT>]`, `[--script-file <F.scr>]`, `[--cmd 'id {json}']`, `[--save OUT]`, `[--export OUT]`, `[--window ...]`, `[--view ...]`, `[--in-place]`, `[--config-dir DIR]`, `[--fontalt F]`, `[--fontfallback F]` | Mỗi `--cmd` in 1 dòng JSONL (hỗ trợ `"{last}"` handle chaining). **Không hỗ trợ stdin `-`** (`run --script-file -` → `exit 1`, `os error 2`); dùng temp-file `.scr` hoặc `--script TEXT` / repeatable `--cmd`. |
| `commands` | — | `[FILTER]`, `[--compact]` | **495** lệnh **JSON mặc định** (`aliases, enabled, id, interactive, label, menu, params, shortcut`, `179,291` B) |
| `roundtrip` | `[FILE\|FOLDER]` *(mặc định `$CADCRAFT_CORPUS_DIR`)* | `[--out DIR]`, `[--keep-saved]`, `[--same-format]`, `[--no-census]`, `[--tolerance T]` (default `0.000001`) | Kiểm chứng lưu/mở lại DXF/DWG, xuất `report.md` và `report.json` |
| `sample` | `<bracket\|floorplan>`, `<OUT>` | `[--config-dir DIR]`, `[--fontalt F]`, `[--fontfallback F]` | Xuất bản vẽ mẫu (`dxf, dwg, dwt, svg, png, pdf`) |
| `perf` | `[N\|FILE]` | — | Benchmark engine tổng hợp (mặc định 200,000 entity) hoặc display-list zoom |
| `mcp` | — | `[--connect HOST:PORT]` *(deprecated)*, `[--headless]`, `[--when-closed launch\|headless\|error]`, `[--lazy]`, `[--launch]`, `[--automation-read-root DIR]` *(repeatable, headless only)*, `[--automation-write-root DIR]` *(repeatable, headless only)*, `[--config-dir DIR]`, `[--fontalt F]`, `[--fontfallback F]` | MCP stdio (**13 headless** tools incl. `agent_folders`, `6,523` B schema / ~`1,631` tok; **+3 GUI tools** `screenshot`, `ui_inspect`, `ui_click` khi gắn cửa sổ `cadcraft.exe` qua Launcher/AI agents) |

---

### 4.6. FigCraft — `figcraft-cli.exe` (`0.20.0`)

- **Domain đề xuất**: `design.ui`
- **Parser**: `clap` chuẩn. Exit codes rõ ràng: `0` success, `1` command failed / diff mismatch / `--strict` fail, `2` usage error, `128+sig` signal. Cờ global `--no-system-fonts` (`FIGCRAFT_NO_SYSTEM_FONTS=1`) cho render deterministic.
- **Định dạng hỗ trợ**: `.figcraft`, `.penpot`, `.json`, `.fig`, `.sketch`, `.xd`, `.svg`, `.png/.jpg/.webp/.gif/.bmp`, camera RAW (`.dng/.cr2/.nef/.arw/...`).
- **Subcommands & Tham số**:

| Subcommand | Tham số bắt buộc | Tham số tùy chọn & Kiểu | Output / Ghi chú |
|---|---|---|---|
| `info` | `<FILE>` | `[--json]`, `[--automation-read-root DIR]...`, `[--automation-write-root DIR]...` | Pages, node counts, top-level frames, styles/variables/images |
| `diff` | `<A>`, `<B>` | `[--json]`, `[--automation-read-root DIR]...` | So sánh cấu trúc 2 file thiết kế (**exit 1** nếu khác số lượng) |
| `export` | `--out <OUT>`, `<FILE>` | `[--format png\|jpg\|svg\|webp\|pdf\|xml\|fig\|penpot]`, `[--scale N]`, `[--page NAME]`, `[--node ID\|NAME]`, `[--bleed LEN]`, `[--crop-marks]`, `[--bleed-marks]`, `[--cmyk]`, `[--vd-compat]`, `[--strict]`, `[--layout flat\|flutter\|ios\|android]` | Xuất asset hàng loạt theo layout Flutter/iOS/Android trong 1 lệnh |
| `convert` | `<IN>`, `<OUT>` | `[--in-place]`, `[--strict]`, `[--automation-read-root/write-root DIR]...` | Chuyển đổi theo extension |
| `render` | `--out <OUT.png>`, `<FILE>` | `[--scale N]`, `[--page NAME]` | Render toàn trang ra PNG/JPG/WebP |
| `run` | `<SCRIPT.json\|SCRIPT.jsonl>` | `[--in FILE]`, `[--out FILE]`, `[--in-place]`, `[--strict]`, `[--automation-read-root/write-root DIR]...` | Chạy mảng JSON hoặc JSONL `{"command":id,"params":{...}}` như **1 all-or-nothing undo step**, in 1 dòng JSON/bước. **Test `run -` thất bại (`exit 1`, os error 2)** → bắt buộc temp-file. |
| `commands` | — | `[--json]`, `[--filter TEXT]` | **716** lệnh JSON (`id, label, menu, params, shortcut, undoable`, `231,776` B) |
| `plugin` / `connect` / `perf` | — | — | Publish plugin / Code Connect component mappings / benchmark |
| `mcp` | — | `[--headless]`, `[--when-closed launch\|headless\|error]`, `[--timeout S]`, `[--automation-allow-server URL]...`, `[--automation-read-root DIR]...`, `[--automation-write-root DIR]...` | MCP stdio (**25** tools, **`48,518` B schema / ~`12,129` tok** — nặng nhất trong 11 app!) |

---

### 4.7. MailCraft — `mailcraft-cli.exe` (`0.18.0` EAA vs `0.16.0` Program Files)

- **Domain đề xuất**: `comm.mail`
- **Parser**: Custom parser. Biến môi trường nhạy cảm: `MAILCRAFT_PASSWORD`, `MAILCRAFT_PST_PASSWORD`, `MAILCRAFT_ACCESS_TOKEN`, `MAILCRAFT_MS_CLIENT_ID`, `MAILCRAFT_CLIENT_SECRET`.
- **File-lock lưu ý**: Hộp thư dùng lock file (vd `%APPDATA%\MailCraft\mailbox.mailcraft.lock`), cần `FileLockHandoff` khi xen kẽ CLI và MCP.
- **Subcommands & Tham số**:

| Subcommand | Tham số bắt buộc | Tham số tùy chọn & Kiểu | Output / Ghi chú |
|---|---|---|---|
| `info` / `folders` | `<mailbox>` | — | JSON tài khoản, cây thư mục và số lượng thư |
| `list` | `<mailbox>` | `[--folder FOLDER]`, `[--query Q]`, `[--limit N]` | JSON danh sách thư mới nhất (hỗ trợ tên folder đa ngôn ngữ hoặc path `Inbox/Projects`) |
| `show` | `<mailbox>`, `<id>` | — | JSON toàn bộ nội dung 1 email |
| `import` | `<mailbox>`, `<file>...` | `[--folder FOLDER]` | Import `.eml`, `.mbox`, `.ics`, `.vcf` và lưu mailbox |
| `import-pst` | `<mailbox>`, `<file.pst>` | `[--dry-run]`, `[--under PATH]` | Import mail/contacts/calendar/tasks/notes từ `.pst` (idempotent, trả JSON report) |
| `export` / `convert` | `<mailbox\|in>`, `<out>` | `[--folder FOLDER]`, `[--id N]` | Chuyển đổi/xuất `.mailcraft`, `.mbox`, `.eml`, `.ics`, `.vcf` |
| `run` | `--cmd 'id={json}'` | `[--file F \| --sample]`, `[--cmd ...]`, `[--save OUT]`, `[--print]` | Hỗ trợ lặp `--cmd`, **không có `--script`** |
| `sync` / `detect` | `<mailbox>` / `<address>` | `[--account EMAIL]` / `[--offline]` | Đồng bộ IMAP/SMTP hoặc tự động phát hiện máy chủ mail qua DNS |
| `commands` / `parity` | — | `[--json]` / `[--markdown]` | **436** lệnh JSON (`agent, id, label, location, mutates, needs, params, shortcut`, `224,457` B) |
| `mcp` | — | `[--connect HOST:PORT \| --file F \| --sample]`, `[--files DIR]`, `[--allow send,delete,accounts,mailbox,settings,input]` | MCP stdio (**21** tools, `11,461` B schema / ~`2,865` tok). Headless mặc định từ chối `send`/`delete`/`accounts` nếu không cấp `--allow` — khớp tự nhiên với HITL policy. |

---

### 4.8. NoteCraft — `notecraft-cli.exe` (`0.0.34`)

- **Domain đề xuất**: `knowledge.note`
- **Parser**: Custom parser tối giản. **Cảnh báo dị biệt**: `notecraft-cli --help` và `notecraft-cli help` đều trả **`exit 1`** (`error: unknown command`). Chỉ khi gọi **không tham số** (`notecraft-cli`) mới in 1 dòng usage và trả `exit 0`. Đi kèm `voice\whisper-cli.exe` trong cùng thư mục cài đặt.
- **Subcommands & Tham số**:

| Subcommand | Tham số bắt buộc | Tham số tùy chọn & Kiểu | Output / Ghi chú |
|---|---|---|---|
| `commands` | — | *(bỏ qua `--json`)* | **73** lệnh **plain text** (mô tả required/optional params theo từng dòng) |
| `run` | `<ID>`, `[key=value ...]` | `[--notebooks FOLDER]` | Chạy 1 lệnh đơn lẻ (không có `--script` hay multi-`--cmd`) |
| `tree` / `check` / `search` | `—` / `<NOTEBOOK>` / `<TEXT>` | `[--notebooks FOLDER]` | Duyệt cây sổ tay, kiểm tra toàn vẹn, tìm kiếm toàn văn |
| `import` | `onenote [SOURCE]` hoặc `joplin <SOURCE.jex>` | `[--notebooks FOLDER]` | Import sổ tay từ OneNote / Joplin |
| `open` / `sample` | `<PATH>` / — | `[--connect PORT]` | Mở đường dẫn trong NoteCraft GUI / tạo sổ tay mẫu |
| `mcp` | — | `[--connect PORT]`, `[--notebooks FOLDER]` | MCP stdio (**10** tools, `4,400` B schema / ~`1,100` tok) |

---

### 4.9. PhotoCraft — `photocraft-cli.exe` (`0.24.6`)

- **Domain đề xuất**: `media.photo`
- **Parser**: `clap` chuẩn (subcommand help đầy đủ). Hỗ trợ cờ `--gpu` / `--no-gpu` (`PHOTOCRAFT_GPU`) và `--approve-high-memory` cho PSD/PSB lớn.
- **Subcommands & Tham số**:

| Subcommand | Tham số bắt buộc | Tham số tùy chọn & Kiểu | Output / Ghi chú |
|---|---|---|---|
| `info` | `<FILE>` | `[--compact]`, `[--detail]`, `[--approve-high-memory]` | JSON kích thước, color mode, bit depth, cây layer (kèm text run & layer effects với `--detail`) |
| `convert` | `<IN>`, `<OUT>` | `[--in-place]`, `[--format EXT]`, `[--quality 1-100]`, `[--pdf-dpi]`, `[--pdf-pages]`, `[--pdf-editable]`, `[--tiff-layers/compression/transparency/pyramid]`, `[--tga-bits]`, `[--dpx-bits]`, `[--dds-compression/mipmaps]` | Hỗ trợ `.pcraft, .psd, .png, .jpg, .tif, .webp, .exr, .tga, .dpx, .dds, .pdf` |
| `run` | `<FILE \| --new JSON>`, `<--cmd ID \| --out FILE>` | `[--cmd ID]...`, `[--params JSON]...`, `[--out FILE]`, `[--in-place]`, `[--gpu\|--no-gpu]`, *(các cờ format giống `convert`)* | Lặp `--cmd`/`--params` theo thứ tự, in JSON kết quả từng lệnh |
| `batch` | `--actions <FILE>`, `--in <DIR>`, `--out <DIR>` | `[--action NAME]`, `[--in-place]`, `[--recursive]`, `[--naming TEMPLATE]`, `[--start-serial N]`, `[--stop-on-error]`, `[--error-log FILE]` | Chạy file `actions.json`, droplet hoặc Photoshop `.atn` trên toàn thư mục ảnh |
| `droplet` | `<DROPLET>`, `<FILES/DIRS...>` | — | Chạy droplet đã đóng gói |
| `commands` | — | `[ID]`, `[--json]`, `[--filter TEXT]` | **1,040** lệnh JSON (`477,686` B — tăng 79 lệnh so với bản bundled 961!) |
| `serve` | — | `[--port PORT]` (`PHOTOCRAFT_CONTROL_PORT`), `[--gpu\|--no-gpu]` | **Stateful JSON-lines daemon qua stdio** (`{"id","method","params"}` — **đã test `rc=0`**; hỗ trợ `engine.execute`, `doc.*`, `batch`, `jobs.*`, `session.list`). Không cần schema MCP! |
| `mcp` | — | `[--headless]`, `[--when-closed]`, `[--bridge]`, `[--automation-read-root DIR]...` (repeatable), `[--automation-write-root DIR]` | MCP stdio (**20** tools, **`26,519` B schema / ~`6,630` tok**) |

---

### 4.10. FilmCraft — `filmcraft-cli.exe` (`0.21.1`)

- **Domain đề xuất**: `media.video`
- **Nguồn & Trạng thái release**: `%LOCALAPPDATA%\EnterpriseAIAgent\data\apps\film\0.21.1\filmcraft-cli.exe` (`103,257,456` B; kèm GUI `filmcraft.exe`, `143,834,992` B, portable install). Upstream `storytold/filmcraft` stable mới nhất: **`v0.21.1`** (`cuongdm75/filmcraft` trả 404; có nightly mới hơn).
- **Parser**: Custom parser (`<subcommand> --help` in cùng usage gốc, exit `0`). Exit codes: `0` success, `1` command failed hoặc export/render gặp offline media khi không có `--allow-offline`, `2` usage error.
- **Tùy chọn global**: `--project <p.fcproj>`, `--demo`, `--save` (có cơ chế **file-lock tuần tự** khi nhiều run cùng ghi 1 project), `--save-as <p.fcproj>`, `--bridge <127.0.0.1:PORT>`, `--data-dir <dir>`, `--keep-going`, `--compact`.
- **Hệ tọa độ, Thời gian & Project format**:
  - **Timebase**: **`254016000000` ticks/giây** (khớp Adobe Premiere Pro; chia chẵn cho 24/25/30/48/50/60/23.976/29.97/59.94 fps và 44.1/48/96 kHz). Một số lệnh (vd `effects.setInterpolation`, `effects.deleteKeyframe`) yêu cầu `mediaTime` theo ticks.
  - **Tọa độ**: Gốc `(0, 0)` ở góc trên-trái, `+X` sang phải, `+Y` xuống dưới (sequence 1280×720 có tâm mặc định `[640.0, 360.0]`).
  - **Định dạng `.fcproj`**: UTF-8 JSON (`schema_version: 19`). Lưu ý: `file.saveAs` ghi đè `project.name` theo filename stem.
- **Catalog đã kiểm chứng**:
  - **748 lệnh / 44 namespaces** (`graphics`: 83, `timeline`: 58, `clip`: 57, `file`: 57, `sequence`: 51, `project`: 40, `edit`: 39, `multicam`: 35, `markers`: 33, `script`: 29, `trim`: 24, `captions`: 23, `mixer`: 20, `export`: 19, `media`: 17, `effects`: 16, ...).
  - **304 effects/transitions**: 131 video effects, 58 audio effects, 112 video transitions, 3 audio transitions. Intrinsic clip effects cố định: `motion` (index 0), `opacity` (index 1), `time_remap` (index 2); hiệu ứng thêm bắt đầu từ index `3`. **Lưu ý ID**: Color Grading là **`lumetri`** (không phải `color_grading`), Track Matte Key là **`track_matte`**, Loudness Meter là **`loudness_radar`**.
  - **45 export presets / 19 formats**: có `h264`, `prores` (đến `4444xq` hỗ trợ alpha), `dnxhr`, `apv`, `mjpeg`, `mxf-op1a`, `mxf-opatom`, `png`, `tiff`, `bmp`, `jpg`, `tga`, `dpx`, `exr`, `gif`, `wav`, `aiff`, `aac`, `mp3`, `flac`. Trên host hiện tại **`hevc` và `av1` báo `available: false`**.
  - **Hạn chế quan trọng**: từ chối `.mogrt` (chỉ nhận 8 template `.fcgt` built-in); TTS mặc định chỉ `en-US` robotic (`basic-female`/`basic-male`); `render`/`export` in thống kê thời gian ra `stderr` kể cả khi exit `0` (cẩn thận khi dùng `2>&1` trong PowerShell); thiếu tham số ở một số lệnh (vd `file.newBin`) tự tạo giá trị mặc định thay vì báo lỗi.

| Subcommand | Tham số bắt buộc | Tham số tùy chọn & Kiểu | Output / Ghi chú |
|---|---|---|---|
| `exec` | `<id>` | `[key=value ...]` hoặc `'<json params>'` | Chạy 1 lệnh engine, in JSON (hỗ trợ `seconds=`, `frame=`, `timecode=`, ticks = `254016000000`/s) |
| `run` | `<script.jsonl \| ->` | *(global `--project`, `--save`, `--save-as`, `--keep-going`, `--compact`)* | **Hỗ trợ stdin `-` trực tiếp** (**đã test `rc=0`**), JSONL `{"id","params"}`/dòng (`#` comment ok). Tự chờ `file.exportMedia` hoàn tất trước bước tiếp theo trừ `"wait": false`. |
| `commands` / `describe` | — / `<id>` | `[filter]`, `[--json]` | **748** lệnh JSON / **44** namespaces (`214,503` B raw) + `describe <id>` chi tiết |
| `inspect` | — | `[project\|sequence]` | JSON cây project / sequence đang mở |
| `import` | `<file>...` | — | Import media vào project |
| `export` | `<out>` (hoặc `--list-presets [query]`) | `[--preset name]`, `[--format f]`, `[--range r]`, `[--start s --end s]`, `[--settings json]`, `[--gpu-rendering auto\|off]`, `[--scale f]`, `[--quality 0-100]`, `[--no-audio]`, `[--queue]`, `[--allow-offline]` | Export video/audio headless (45 preset; `hevc`/`av1` `available: false` trên host) |
| `render` | `--seconds S`, `--out f.png` | `[--scale 0.5]`, `[--allow-offline]` | Render 1 frame PNG kiểm chứng trực quan (~53–67 ms @ scale 0.5) |
| `probe` / `bench-decode` | `<media>` | `[--image-sequence]` / `[--frames N]` | JSON metadata media (MXF/Ogg/BWF/image sequence) |
| `mcp` | — | **Chỉ hỗ trợ**: `--bridge <127.0.0.1:PORT>`, `--demo`, `--data-dir <dir>`, `--project <p.fcproj>` | MCP stdio (**17** tools: 9 headless + 8 live-GUI `ui_*`; `10,391` B compressed schema / ~`2,598` tok; 2 resources `filmcraft://document`, `filmcraft://commands`, 0 prompts). **KHÔNG chấp nhận** `--headless`, `--compact`, `--automation-read-root`, `--automation-write-root`, `--save`, `--save-as`, `--keep-going` (**exit 2 ngay lập tức!**). |

---

### 4.11. Craft Anything — `craft-anything-cli.exe` (`0.6.1`)

- **Domain đề xuất**: `re.craft_anything` *(điều tra phần mềm, reverse engineering, phân tích binary/web/mobile)*
- **Parser**: `clap` chuẩn. Global options: `--format json|jsonl|md|text|csv|tsv` (hoặc `--output-format`), `--json`, `--project <*.cany>` (lưu bền vững evidence ledger, memory, journal), `--allow-run`, `--deep`, `--clean-room`.
- **Đặc điểm nổi bật**: **Toàn bộ 323 tool** thuộc **17 toolsets** (`core`: 37, `native`: 55, `formats`: 36, `projects`: 29, `adb`: 24, `browser`: 22, `setup`: 20, `application`: 17, `runtime`: 14, `apple`: 14, `android`: 14, `javascript`: 11, `frida`: 9, `managed`: 8, `build`: 6, `java`: 6, `database`: 1) đều là **subcommand trực tiếp** trên CLI (`craft-anything-cli <tool> --help`).
- **Subcommands chính**: `triage <PATH>`, `report [PATH] [--html] [--out FILE] [--no-evidence]`, `commands [--json]` (**323** tools, `131,166` B), `capabilities`, `chat`, `rebuild`, `setup`, `doctor`, `uninstall`, `ai`, `mcp` (**39** tools mặc định, **`42,574` B schema / ~`10,643` tok** — nặng thứ 2 toàn bộ suite; dùng `list_toolsets`/`enable_toolset` để mở thêm toolset động).

---

### 4.12. EffectCraft — `effectcraft-cli.exe` (`0.27.0` live survey & manifest)

- **Domain đề xuất**: `media.effect` *(VFX, motion graphics, compositing, keyframe/easing, animated titles/overlays)*
- **Trạng thái cài đặt & manifest**:
  - **Chưa cài** vào `%LOCALAPPDATA%\EnterpriseAIAgent\data\apps\installed.json`.
  - `crates/craft-installer/craft-manifest.toml` khai báo `effect` trong **`[[extra_apps]]`** ở **`v0.27.0`** (đồng bộ với upstream `storytold/effectcraft` `v0.27.0`).
  - Upstream **`storytold/effectcraft` mới nhất là `v0.27.0`** (phát hành `2026-12-20`, asset `effectcraft-0.27.0-windows-x64-portable.zip`, SHA-256 `304bb6a717a4776baaa6aebe8356d669fae64ba3e029f831bec70584c08bcb23`, đã kiểm chứng live; binary `effectcraft-cli.exe` `154,856,824` B).
- **Parser**: Custom parser (`<subcommand> --help` in cùng usage gốc, exit `0`). Target addressing: `<comp>` (id/name/`-`), `<layer>` (id/`#n`/name).
- **Global flags**: `--project F.ecproj | --demo | --empty`, `--save | --save-as F`, `--bridge PORT`, `--json`, `--gpu` (mặc định CPU software compositor nếu không truyền `--gpu`).
- **Catalog & Parity đã kiểm chứng**:
  - Engine tự báo cáo (`app.capabilities`): ~91% feature breadth / ~45% ready for real work so với After Effects 2026 26.5 (stage alpha).
  - **13 CLI subcommands** (`info`, `commands`, `exec`, `run`, `props`, `get`, `set`, `render-frame`, `render`, `bench`, `script`, `replay`, `mcp`). **Lưu ý**: `describe` và `serve` bị từ chối với **exit `2`** (dùng MCP `describe_command` hoặc `exec command.describe`).
  - **770 commands / 58 namespaces** (top: `layer`: 126, `view`: 79, `file`: 66, `keys`: 37, `comp`: 33, `edit`: 27, `effect`: 25, `track`: 22, `essential`: 22, `renderQueue`: 21, `camera`: 20, `prop`: 18, `mask`: 18, `time`: 17, `roto`: 14, `text`: 14, ...).
  - **308 effects đã đăng ký** (100% hỗ trợ 32-bpc float, 280 GPU-accelerated; 21 nhóm như Color Correction 40, Distort 39, Generate 26, Stylize 25, Simulation 18, Blur & Sharpen 16, Keying 12, ...).
  - **Pure Rust (Zero FFmpeg)**: hỗ trợ H.264, ProRes, HEVC, VP9, AV1, AAC, Opus.
- **Định dạng file, Hệ tọa độ & Alpha Interop**:
  - Project/templates: `.ecproj` (JSON đọc được), `.ecprojx`, `.ectemplate` (Essential Graphics), `.aep`/`.aepx`, `.json`/`.lottie`.
  - Timeline interchange: `.xml`, `.fcpxml`, `.otio`, `.edl`, `.aaf`, `.omf` (`file.importTimeline` / `file.exportTimeline`).
  - Tọa độ 2D/3D: gốc `(0, 0)` trên-trái, `+X` phải, `+Y` xuống (`640×360` có tâm `[320.0, 180.0, 0.0]`); Scale theo `%`, Opacity `0.0–100.0`, màu `#hex` hoặc `[r,g,b,a]` `0.0–1.0`.
  - **Thời gian (PITFALL quan trọng)**: đơn vị float giây; **`prop.set` và `prop.addKey` mặc định `timeBase: "layer"`**, trong khi `prop.get` và `render-frame` dùng **comp seconds** — luôn truyền `"timeBase": "comp"` cho layer bị trim/offset!
  - **Alpha interop sang FilmCraft**: `ProRes` (`--prores 4444` hoặc `4444xq` + `--channels rgba`, `.mov`), `WebM` (`--webm-codec vp9 --channels rgba`), `PngSequence` / `TiffSequence` / `ExrSequence` / `TargaSequence` (`--channels rgba`), `Uncompressed` `.mov`, `Gif`.
- **Quirk & Pitfall thực nghiệm trên Windows**:
  - **Không truyền `--compact` vào `mcp`** → **exit `2`** (`unknown option '--compact'`).
  - `--headless` không được kết hợp với `--when-closed` hoặc `--bridge` (exit `2`).
  - Khi bật `--automation-read-root` / `--automation-write-root`, tool `run_script` (`script.run`) bị vô hiệu hóa (`isError: true`); dùng các tool có cấu trúc (`execute_command`, `batch`, `set_property`, `add_keyframe`, `add_effect`).
  - **Windows cleanup warning quirk**: mọi lệnh `render` in cảnh báo không fatal `WARN [render-queue] effectcraft_export::out::storage: Could not retire ...\.effectcraft-cleanup-XXXXXX: Access is denied. (os error 5)` và để lại thư mục rỗng `.effectcraft-cleanup-*` (consumer đọc image sequence phải lọc `*.png`, không đếm mù entry trong thư mục).
  - `allowMissing` mặc định `false` trên CLI/MCP (fail-closed exit `1` nếu thiếu footage/effect).

| Subcommand | Tham số bắt buộc | Tham số tùy chọn & Kiểu | Output / Ghi chú |
|---|---|---|---|
| `info` | — | *(global `--project/--demo/--empty/--json`)* | Tóm tắt project + engine |
| `commands` | — | `[--filter TEXT]`, `[--enabled]` | **770** lệnh / **58** namespaces |
| `exec` | `<command-id>` | `[--params JSON]` (`exec --list`) | Chạy 1 lệnh; unknown command → exit `1` |
| `run` | `<id> <json>...` \| `--args-file F` \| `--commands FILE\|-` | *(global `--project/--save/--save-as`)* | **Hỗ trợ stdin `--commands -`** (JSON array hoặc JSONL, tối đa 64 MiB / 100,000 bước, đã test `rc=0`) |
| `props` / `get` / `set` | `<comp> <layer> [<path> [<value>]]` | `[--flat]`, `[--time S]`, `[--expression E]` | Đọc/ghi thuộc tính & expression |
| `render-frame` | — | `[--comp C]`, `[--time S \| --frame N]`, `[--max-side PX \| --scale K]`, `[--out F.png]`, `[--transparent]` | Render PNG preview (opaque ~92 ms, overlay trong suốt ~20 ms) |
| `render` | `--out FILE` (hoặc `--queue`) | `[--comp C]`, `[--format F]`, `[--start S]`, `[--end S]`, `[--work-area]`, `[--fps N]`, `[--resolution ...]`, `[--quality best\|draft]`, `[--channels rgb\|rgba]`, `[--prores PROFILE]`, `[--webm-codec vp9\|av1]`, `[--exr-compression C]`, `[--exr-depth half\|float]`, `[--template T.ectemplate --values V.json]`, `[--allow-missing]`, `[--allow-missing-effects]` | Export H.264/HEVC/AV1/ProRes 4444 RGBA/WebM VP9 RGBA/PNG-TIFF-EXR-TGA sequence/GIF/WAV |
| `bench` | — | `[--comp C]`, `[--time S]`, `[--scale K]`, `[--n N]`, `[--play N]`, `[--gpu [--adv3d]]` \| `--ops` \| `--roto` | Benchmark render / ops / roto |
| `script` | `FILE.jsx [F.ecproj]` \| `--eval CODE` | — | ExtendScript-style JS (chỉ CLI / MCP không sandbox) |
| `replay` | `SCRIPT.jsonl` | `[--keep-going]` | Replay kịch bản headless |
| `mcp` | — | **`--headless`**, `--when-closed launch\|headless\|error` *(không kèm `--headless`)*, `--autosave`, `--automation-read-root DIR` *(lặp được)*, `--automation-write-root DIR` *(lặp được khi `--headless`)*, `--bridge PORT` *(deprecated)* | MCP stdio (**28** tools; `30,416` B catalog schema / ~`7,500` tok; `43,993` B raw pretty JSON-RPC). **KHÔNG chấp nhận `--compact` (exit `2`)**. |

---

## 5. Ma Trận So Sánh Khả Năng Batch / Stdin / JSON / Schema & Sandbox

| Ứng dụng | Stdin Pipe (`-`) | Batch File Script | Multi-`--cmd` | Output JSON / JSONL | Introspection Schema | Sandbox Root Flags trên CLI / MCP |
|---|---|---|---|---|---|---|
| **WordCraft** | **Có** (`run --script -`) — *verified `rc=0`* | **Có** (`--script FILE.json`) | **Có** (`--cmd 'id={json}'`) | `info`, `inspect`, `validate --json`, `commands --json` | `commands --json` (685 lệnh, có `mutates` & `params`) | MCP: `--automation-read-root`, `--automation-write-root` (đơn), `--headless` |
| **GridCraft** | **Không** (`rc=1`, os error 2) | **Có** (`--script FILE.jsonl`) | **Có** (`--cmd 'id={json}'`) | `info --json`, `eval --json`, `check --json`, `commands/functions --json` | `commands --json` (391) + `functions --json` (516) | CLI: `sandbox-check`. MCP: **Không có root flags** |
| **DeckCraft** | **Không** (`rc=1`, os error 2) | **Có** (`--cmd-file FILE`, ≤16 MiB/dòng) | **Có** (`--cmd 'id={json}'`) | `info` (JSON); `run --print` | `commands` (331, text) + `describe <cmd>` | MCP: **Repeatable** `--automation-read-root` & `--automation-write-root` |
| **PdfCraft** | **Không** (`rc=1`, os error 2) | **Có** (`run --script steps.json --report`, `batch`) | Không (1 tool/lệnh trừ `--script`) | `info`, `vectors`, `check --json`, `run --report`, `tools` | **`tools` (224 full JSON Schema + `read_only`)** | CLI `run`/`batch`: `--root DIR`. MCP: `--root`, `--automation-read-root`, `--automation-write-root`, `--headless`, `--compact` |
| **CADCraft** | **Không** (`rc=1`, os error 2) | **Có** (`--script-file F.scr`, `--script TEXT`) | **Có** (`--cmd 'id {json}'` → JSONL) | `info --compact`, `commands` (JSON) | `commands` (483, JSON) | MCP: `--automation-read-root`, `--automation-write-root` |
| **FigCraft** | **Không** (`rc=1`, os error 2) | **Có** (`run SCRIPT.json\|jsonl` — atomic undo) | Không | `info/diff/commands --json`, `run` (JSONL) | `commands --json` (716, có `undoable`) | **Cả CLI & MCP**: Repeatable `--automation-read-root` & `--automation-write-root` |
| **MailCraft** | **Không** | Không | **Có** (`--cmd 'id={json}'`) | `info`, `folders`, `list`, `show`, `import-pst`, `commands --json` | `commands --json` (436, có `mutates`, `agent`) | MCP: `--files DIR`, `--allow CLASS,...` |
| **NoteCraft** | **Không** | Không | Không | Không có `--json` | `commands` (73, plain text) | `--notebooks FOLDER` |
| **PhotoCraft** | **Có** qua `serve` (JSON-lines stdio) — *verified `rc=0`* | **Có** (`batch --actions FILE`) | **Có** (`--cmd` + `--params`) | `info`, `run`, `commands --json`, `serve` (JSONL) | `commands --json` (1,040) | MCP: Repeatable `--automation-read-root`, đơn `--automation-write-root`, `--headless` |
| **FilmCraft** | **Có** (`run -`) — *verified `rc=0`* | **Có** (`run script.jsonl`) | Không (`exec` đơn) | `exec`, `describe`, `inspect`, `probe`, `commands --json`, `--compact` | `commands --json` (748) + `describe` | MCP: chỉ `--bridge`, `--demo`, `--data-dir`, `--project` (**KHÔNG** nhận `--headless`/`--compact`/root flags — exit `2`); CLI có file-lock khi `--save` |
| **EffectCraft** *(0.27.0 portable)* | **Có** (`run --commands -`) — *verified `rc=0`* | **Có** (`run --commands FILE`, `replay SCRIPT.jsonl`, `run --args-file`) | **Có** (`run <id> <json>...`) | `info`, `props`/`get`, `commands`, `exec` (JSON) | `commands` (770) + MCP `describe_command` *(CLI `describe` exit `2`)* | MCP: `--headless`, repeatable `--automation-read-root` & `--automation-write-root` (vô hiệu hóa `script.run`), `--autosave`; **KHÔNG** nhận `--compact` (exit `2`) |
| **Craft Anything** | **Không** | Qua `--project *.cany` | 1 tool/lệnh | Global `--format json\|jsonl` | `commands --json` (323) + `<tool> --help` | `--clean-room`, `--deep`, `--allow-run` |

---

## 6. Kiểm Toán MCP Server, Chi Phí Schema & Quy Tắc Điều Phối Toàn Bộ 12 Ứng Dụng

Toàn bộ **14 MCP server** (10 app trong `config.toml` + `pdf` full mode + `effect` v0.27.0 portable + `craft-anything` + `craft-ai-mcp`) đã được kiểm chứng trực tiếp bằng JSON-RPC `initialize` → `notifications/initialized` → `tools/list` qua stdio.

### 6.1. Bảng Đối Chiếu MCP `tools/list` vs CLI Command Parity (Cả 12 App)

| App (`server_id`) | Domain Scope | MCP Tools (`tools/list`) | Raw MCP Schema (Bytes / Est. Tokens) | CLI Catalog (Commands / Functions / Tools) | Danh sách MCP Tools cốt lõi |
|---|---|---:|---:|---:|---|
| **`word`** | `office.document` | 19 | `11,796` B (~`2,949` tok) | **685** commands | `list_commands`, `execute`, `batch`, `insert_table`, `new/open/save_document`, `type/select/get_text`, `inspect_document`, `render_page`, `ui_inspect`, `click`, `key`, `screenshot` |
| **`grid`** | `office.spreadsheet` | 22 | `22,163` B (~`5,540` tok) | **907** (`391` cmd + `516` fn) | `execute_command`, `list_commands`, `list_functions`, `inspect_workbook`, `read/write_range`, `set/get_cell`, `evaluate_formula`, `format_range`, `insert_chart`, `create_table`, `sort_range`, `filter`, `undo/redo` |
| **`deck`** | `office.presentation` | 25 | `16,988` B (~`4,247` tok) | **331** commands | `list_commands`, `run_command`, `batch`, `new/open/save_presentation`, `export`, `inspect_document/slide`, `render_slide`, `add_slide/shape/text_box`, `insert_picture/table/chart`, `pointer`, `key`, `call_app` |
| **`pdf`** | `office.pdf` | 17 (`--compact`) / 224 (full) | `16,767` B (~`4,191` tok) / `287,215` B (~`71,803` tok) | **224** tools + 15 CLI subcmds | `doc_open/info/save/close`, `page_render`, `text_extract/find`, `doc_combine/split`, `edit_undo`, `command_list/run/batch`, `doc_inspect`, `render_preview`, `tool_search`, `tool_call` |
| **`cad`** | `cad.drawing` | 13 *(headless)* + 3 *(GUI)* | `6,523` B (~`1,631` tok) | **495** commands | `command_line`, `script`, `execute`, `list_commands`, `inspect_drawing`, `query_entities`, `render`, `find_text`, `new_drawing`, `open`, `save`, `cancel`, `agent_folders` *(+ live GUI: `screenshot`, `ui_inspect`, `ui_click`)* |
| **`fig`** | `design.ui` | 25 | **`48,518` B (~`12,129` tok)** | **716** commands | `list_commands`, `run_command`, `batch`, `create_node`, `set_properties`, `inspect_document`, `get_node`, `design_context`, `export_assets`, `compare_design`, `component_mappings`, `sync_mappings`, `undo/redo`, `wait_for_changes` |
| **`mail`** | `comm.mail` | 21 | `11,461` B (~`2,865` tok) | **436** commands | `list_commands`, `execute`, `batch`, `open/save/inspect_mailbox`, `import_file`, `list_folders/messages/events/contacts/tasks`, `read_message`, `save_attachment`, `send_message`, `ui_inspect` |
| **`note`** | `knowledge.note` | 10 | `4,400` B (~`1,100` tok) | **73** commands | `list_commands`, `execute`, `tree`, `search`, `read_page`, `write_page`, `new_notebook`, `new_node`, `check`, `open` |
| **`photo`** | `media.photo` | 20 | **`26,519` B (~`6,630` tok)** | **1,040** commands | `command_batch/list/run`, `doc_new/open/save/close/inspect/place/select`, `doc_export`, `doc_export_layers/data_sets`, `doc_import_data_sets`, `doc_replace_smart_object`, `jobs_list/cancel`, `render_preview`, `session_list` |
| **`film`** | `media.video` | 17 | `10,391` B *(compact)* / `10,954` B (~`2,738` tok) | **748** commands (44 ns) | `command_batch/list/run`, `doc_inspect`, `project_inspect`, `sequence_inspect`, `media_import`, `render_frame/preview`, `ui_click/control/drag/elements/inspect/key/screenshot/type` |
| **`effect`** *(v0.27.0 portable)* | `media.effect` | 28 | **`30,416` B** *(catalog)* / `43,993` B raw (~`7,500` tok) | **770** commands (58 ns) + 308 effects | `list_commands/command_list`, `describe_command`, `execute_command/command_run`, `batch/command_batch`, `run_script`, `get_project/doc_inspect`, `get_comp/layer/property`, `set_property`, `add_keyframe`, `add_effect`, `list_effects/fonts`, `get_state`, `render_frame/preview`, `open/save_project`, `undo/redo/history`, `script_ui`, `agent_folders` |
| **`craft-anything`** | `re.craft_anything` | 39 *(default)* | **`42,574` B (~`10,643` tok)** | **323** tools (17 toolsets) | `core_target_open/close/triage`, `core_evidence_*`, `core_hypothesis_*`, `core_finding_*`, `core_report_write/save`, `native_function_study`, `rebuild_check`, `list_toolsets`, `enable_toolset` |
| **TỔNG (12 App)** | — | **255** *(compact)* / **462** *(full)* | **`248,601` B** *(~`62,149` tok)* *(compact)* | **6,736** entries | — |

### 6.2. Anti-Pattern MCP Đa Lượt Tốn Token & Quy Tắc Rút Gọn Về 1-Shot CLI (Toàn Bộ 12 App)

Bảng dưới đây chỉ rõ các mẫu gọi MCP lặp lại gây lãng phí lớn nhất (do mỗi lượt đều trả thêm schema + lịch sử hội thoại + round-trip JSON-RPC) và quy tắc điều phối tối ưu tương ứng cho từng ứng dụng:

| App | Anti-Pattern MCP Đa Lượt Cần Loại Bỏ | Rút Gọn Về 1-Shot CLI Direct / CLI Batch | Khi Nào Dùng MCP Stateful (`DynamicMcpManager`) |
|---|---|---|---|
| **`word`** | `new_document` → 15–30× (`execute`/`type_text`/`insert_table`) → `save_document` → `save_document(pdf)` → `render_page` (~20–35 lượt) | **`CLI-batch (stdin)`**: `wordcraft-cli run --script - --save out.docx --save out.pdf` + **`CLI-direct`**: `info`/`inspect`/`convert`/`render`/`validate --json` | Chỉnh sửa tinh cục bộ theo caret/selection (`select_text`, `type_text`), hoặc điều khiển cửa sổ WordCraft đang mở (`ui_inspect`, `click`, `key`). |
| **`grid`** | `open_workbook` → `inspect_workbook` → 10–40× (`set_cell`/`write_range`/`format_range`/`insert_chart`) → `save_workbook` | **`CLI-batch (temp-file)`**: `gridcraft-cli run --in F --script tmp.jsonl --out F` + **`CLI-direct`**: `info --json`, `cat --csv`, `eval --json`, `convert`, `check --json` | Tương tác đọc-tính-sửa đa bước cần `undo`/`redo`, `select` vùng động hoặc bridge cửa sổ GUI (`list_windows`). |
| **`deck`** | `new_presentation` → N× (`add_slide` + `add_shape` + `add_text_box` + `set_text` + `run_command`) → `save_presentation` → `export` → `render_slide` (~25–45 lượt) | **`CLI-batch (temp-file)`**: `deckcraft-cli run --cmd-file tmp.txt --save out.deckcraft --export out.pptx` + **`CLI-direct`**: `info`, `convert`, `render --all` | Tinh chỉnh trực quan từng shape đang chọn (`select`, `pointer`, `key`) hoặc cầu nối `call_app` vào DeckCraft GUI. |
| **`pdf`** | `doc_open` → `doc_info` → `text_extract` → N× `command_run`/`tool_call` → `doc_save` → `page_render` → `doc_close` (giữ file-lock suốt phiên!) | **`CLI-direct`**: `info`, `text`, `render`, `vectors`, `export-dxf`, `edit`, `combine`, `extract`, `split`, `audit`, `check`, `batch`<br>**`CLI-batch (temp-file)`**: `run --script tmp.json --root DIR --report` | Cần giữ PDF lớn đã giải mã trong RAM qua nhiều lượt truy vấn/xem trước (`render_preview`), `edit_undo`, hoặc `ui_*` trên cửa sổ đang mở. |
| **`cad`** | `new_drawing`/`open` → 15–60× (`execute`/`command_line` vẽ từng line/layer/block/dim) → `save` → `render` | **`CLI-batch (temp-file)`**: `cadcraft-cli run [F] --script-file tmp.scr --save out.dxf --export out.png` (hoặc `--cmd`) + **`CLI-direct`**: `info --compact`, `convert`, `roundtrip` | Truy vấn đối tượng động (`query_entities`, `find_text`) kết hợp sửa từng phần tử và cầu nối `--connect` tới CADCraft GUI. |
| **`fig`** | Nạp **48.5 KB (~12.1k tok)** MCP schema chỉ để gọi `open_file` → N× (`create_node`/`set_properties`) → `save_file` → `export_assets` | **`CLI-batch (temp-file)`**: `figcraft-cli run tmp.jsonl --in F --out F` (**atomic all-or-nothing undo!**) + **`CLI-direct`**: `info --json`, `diff --json`, `export --layout flutter\|ios\|android`, `render`, `convert` | Cần đọc `design_context` / `get_node` tương tác, `component_mappings`/`sync_mappings`, `wait_for_changes`, hoặc `undo`/`redo` trên GUI. |
| **`mail`** | `open_mailbox` → `list_folders` → `list_messages` → N× `read_message` → `import_file` → `save_mailbox` | **`CLI-direct`**: `info`, `folders`, `list --query`, `show`, `import`, `import-pst --dry-run`, `export`, `convert`, `detect`, `sync` (100% stateless JSON) | **Bắt buộc MCP** cho `send_message` / xóa vĩnh viễn / sửa account (tận dụng cơ chế `--allow` + HITL approval) hoặc điều khiển GUI. |
| **`note`** | `open` → `tree` → `search` → `check` → `new_notebook` | **`CLI-direct`**: `tree`, `search`, `check`, `import onenote\|joplin`, `run ID key=value` | **Ưu tiên MCP** cho đọc/ghi nội dung trang (`read_page`, `write_page`) và tạo cấu trúc lồng nhau nhiều bước vì CLI không có `--json` hay `--script`. |
| **`photo`** | Nạp **26.5 KB (~6.6k tok)** MCP schema để gọi `doc_open` → 10–20× `command_run` (layer/filter/resize) → `doc_export` → `doc_close` | **`CLI-direct` / Multi-`--cmd`**: `photocraft-cli convert`, `info --compact`, `run <F> --cmd ... --params ... --out <OUT>`, `batch --actions tmp.json --in DIR --out DIR`<br>**`CLI-batch (stdio daemon)`**: `photocraft-cli serve` (JSONL stateful không tốn MCP schema!) | Điều khiển cửa sổ PhotoCraft đang mở, quản lý `jobs_list`/`jobs_cancel` hoặc `render_preview` tương tác nhiều lượt. |
| **`film`** | `project_inspect` → `media_import` → 15–30× `command_run` (razor/trim/caption/audio/effect) → `render_frame` → `export` | **`CLI-batch (stdin)`**: `filmcraft-cli --project P run - --save` (pipe JSONL trực tiếp + file-lock an toàn) + **`CLI-direct`**: `probe`, `inspect`, `import`, `render`, `export` | Tương tác timeline trực tiếp trên GUI qua `--bridge` (`ui_click`, `ui_drag`, `ui_inspect`, `render_preview`). |
| **`effect`** | Nạp ~30 KB schema MCP để gọi `open_project` → 15–30× `execute_command`/`set_property`/`add_keyframe` → `save_project` | **`CLI-batch (stdin)`**: `effectcraft-cli --project P.ecproj run --commands - --save-as P.ecproj` (JSON array/JSONL tới 64 MiB) + **`CLI-direct`**: `props`, `get`, `set`, `render-frame`, `render` (`--format prores --prores 4444 --channels rgba`) | Chỉnh sửa motion/keyframe đa bước cần `undo`/`redo`/`history`, `describe_command`, hoặc giữ state comp lớn qua `render_preview` (`--headless` + root flags). |
| **`craft-anything`** | Nạp **42.6 KB (~10.6k tok)** MCP schema chỉ để triage file và xuất báo cáo | **`CLI-direct` + Project State (`*.cany`)**: `craft-anything-cli --project P.cany --json triage <PATH>`, `craft-anything-cli --project P.cany --json <tool_name> ...`, `report --html --out report.html` | Phiên điều tra tương tác sâu cần giữ session/target mở lâu (`core_person_ask`, `core_action_approve`, bật động `enable_toolset` cho `frida`/`adb`/`browser`). |

### 6.3. Tổng Hợp Phân Loại Năng Lực Thực Thi (`ExecutionMode`)

- **`CLI-direct`** (ưu tiên cao nhất — 0 RAM thường trực, 0 schema MCP): Mọi thao tác `info`, `inspect`, `text`, `cat`, `eval`, `convert`, `render`, `validate`, `check`, `diff`, `audit`, `vectors`, `export-dxf`, `edit`/`combine`/`extract`/`split`, `probe`, `folders`/`list`/`show`/`import-pst`, `triage`/`report`.
- **`CLI-batch (stdin)`**: `wordcraft-cli run --script -`, `filmcraft-cli run -`, `effectcraft-cli run --commands -`, và `photocraft-cli serve` (JSON-lines stdio daemon).
- **`CLI-batch (temp-file)`**: `gridcraft-cli run --script tmp.jsonl`, `deckcraft-cli run --cmd-file tmp.txt`, `pdfcraft-cli run --script tmp.json --report` (và `batch`), `figcraft-cli run tmp.jsonl` (atomic undo), `cadcraft-cli run --script-file tmp.scr`, `photocraft-cli batch --actions tmp.json`.
- **`MCP-stateful`**: Thao tác cần giữ trạng thái RAM/selection/caret/undo stack nhiều lượt, tác vụ có side-effect cần HITL (`mail__send_message`), đọc/ghi trang `note` (`read_page`/`write_page`), hoặc bridge tương tác cửa sổ GUI (`ui_*`, `pointer`, `click`, `key`, `wait_for_changes`). Quản lý bởi `DynamicMcpManager` với `idle_ttl` (mặc định `300s`) và `FileLockHandoff`.
- **`Hybrid`**: Quy trình phức hợp dựng khung/chuyển đổi/kiểm chứng bằng `CLI-batch` + `CLI-direct` và chỉ bật `MCP-stateful` khi cần tinh chỉnh cục bộ hoặc tương tác đa lượt.

---

## 7. Khuyến Nghị Tích Hợp Cho 5 Giai Đoạn Nâng Cấp Kiến Trúc

1. **Ưu tiên đường dẫn EAA-managed khi khám phá (`AppDiscoveryWatcher`)**:
   - Quét theo thứ tự ưu tiên: (1) `%LOCALAPPDATA%\EnterpriseAIAgent\data\apps\<app>\<semver>\*-cli.exe` (ưu tiên semver mới nhất hoặc cấu hình `installed.json`), (2) `C:\Program Files\ArtCraft\*`, `C:\Program Files\MailCraft\`, `C:\Program Files\Craft Anything\`, (3) `PATH`.
   - **Cảnh báo phiên bản PdfCraft**: Không được để `0.23.2` trong `Program Files` ghi đè `0.23.1-vector.1` trong EAA `data\apps`, vì bản fork có thêm `vectors`, `export-dxf` và 7 automation tools (`224` vs `217`). Cần so sánh capability/hash chứ không chỉ semver thuần túy.
2. **Xử lý dị biệt Introspection trong `sync-tools`**:
   - Với `pdfcraft-cli`: ưu tiên `pdfcraft-cli tools` (có sẵn JSON Schema `input_schema` + cờ `read_only`).
   - Với `word`, `grid`, `cad`, `fig`, `mail`, `photo`, `film`, `craft-anything`: dùng `commands --json` (riêng `cad` dùng `commands`, `grid` thêm `functions --json`).
   - Với `deckcraft-cli` và `notecraft-cli`: cần parser text riêng cho `commands` (hoặc lấy schema từ MCP `tools/list`), và **không gọi `notecraft-cli --help`** (trả `exit 1`; gọi không tham số hoặc `notecraft-cli --version`).
3. **Thiết kế `CliExecutor` an toàn trên Windows**:
   - Áp dụng ma trận batch ở Mục 5: chỉ pipe stdin cho `word` (`run --script -`), `film` (`run -`), và `effect` (`run --commands -`); tự động tạo temp-file trong workspace `.scratch/` cho `grid`, `deck`, `pdf`, `fig`, `cad`.
   - **Cờ MCP riêng biệt cho FilmCraft / EffectCraft**: KHÔNG truyền `--headless`, `--compact`, `--automation-read-root`, hoặc `--automation-write-root` cho `filmcraft-cli mcp` (exit `2`); KHÔNG truyền `--compact` cho `effectcraft-cli mcp` (exit `2`), nhưng nên dùng `--headless` + `--automation-read-root`/`--automation-write-root` cho `effect`.
   - **Sequence reader & manifest**: `effect` trong `craft-manifest.toml` đã đồng bộ lên `0.27.0` (`storytold/effectcraft`); lọc `*.png` khi đọc image sequence từ EffectCraft để né thư mục rỗng `.effectcraft-cleanup-*` trên Windows.
   - Áp dụng **file-lock handoff**: trước khi chạy `CliExecutor` ghi vào `<target_file>`, nếu `DynamicMcpManager` đang giữ server mở file đó (đặc biệt `word`, `grid`, `deck`, `pdf`, `mail` với `mailbox.mailcraft.lock`), phải gọi `save`/`close` hoặc shutdown server idle trước khi CLI ghi đè.
   - Chú ý `gridcraft-cli mcp` chưa hỗ trợ `--automation-read-root` / `--automation-write-root` — tầng Policy/Preflight của EAA cần tự kiểm soát đường dẫn file cho `grid` (cũng như khi chạy `CliExecutor` cho mọi app ngoại trừ `figcraft-cli` và `pdfcraft-cli --root`).
4. **Cân nhắc cập nhật `photo` trong bundled subtool index**:
   - `photocraft-cli 0.24.6` hiện có **1,040** lệnh (tăng 79 lệnh so với con số `961` trong `craft_subtools_catalog.zip` được ghi nhận ở `docs/MCP_COMMAND_DOMAIN_AUDIT.md`). Cơ chế live introspection theo `mtime`/`sha256` binary sẽ tự động bắt kịp phần chênh lệch này.
