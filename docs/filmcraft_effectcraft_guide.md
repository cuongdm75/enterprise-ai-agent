# Hướng Dẫn Kỹ Thuật FilmCraft (`film`) & EffectCraft (`effect`)

> Tài liệu chuẩn hóa cho Enterprise AI Agent (`d:\enterprise-ai-agent`), dựa trên khảo sát live **`filmcraft-cli 0.21.1`** và **`effectcraft-cli 0.27.0`** (ngày 2026-12-27). Mọi ID tool và command dưới đây đều đã được kiểm chứng trực tiếp.

---

## 1. Phân Định Trách Nhiệm: FilmCraft vs EffectCraft

| Tiêu chí | **FilmCraft (`film`)** — `media.video` | **EffectCraft (`effect`)** — `media.effect` |
|---|---|---|
| **Vai trò chính** | **NLE Timeline** (biên tập video đa track, hậu kỳ & xuất bản) | **VFX & Motion Graphics** (compositing, hoạt ảnh theo keyframe) |
| **Khi nào chọn** | • Cắt, ghép, nối nhiều video clip (`timeline.place`, `timeline.razor`, `timeline.trim`)<br>• Transition dựng phim (`cross_dissolve`, `constant_power`)<br>• Trộn âm thanh, ducking (`essentialSound.generateDucking`, `mixer.*`)<br>• Phụ đề / SRT / transcript (`captions.*`, `transcript.*`)<br>• Chỉnh màu nhanh / LUT / scopes (`lumetri`, `lut.*`, `scopes.read`)<br>• Xuất MP4/H.264, MOV/ProRes, MXF, WAV cuối cùng (`file.exportMedia`) | • VFX, kỹ xảo, compositing đa lớp & track matte (`layer.setTrackMatte`, `mask.new`)<br>• Motion graphics, animated title, lower-third phức tạp<br>• Keyframe & easing / expression JS (`prop.addKey`, `keys.easyEase`, `prop.setExpression`)<br>• Chroma key, glow, particles, blur/distortion (`ec.stylize.glow`, 308 effects 32-bpc)<br>• Camera 3D, đèn, khối 3D cơ bản (`layer.newCamera`, `layer.newLight`, `layer.new3dPrimitive`)<br>• Xuất overlay trong suốt (RGBA) hoặc template `.ectemplate` / `.lottie` |
| **Project format** | `.fcproj` (UTF-8 JSON, `schema_version: 19`) | `.ecproj` (JSON đọc được), `.ecprojx`, `.ectemplate`, `.aep`/`.aepx`, `.lottie` |
| **Catalog đã kiểm chứng** | **17 MCP tools** · **748 commands / 44 namespaces** · **304 effects/transitions** · **45 export presets** | **28 MCP tools** · **770 commands / 58 namespaces** · **308 effects** (100% 32-bpc, 280 GPU) |
| **Đơn vị thời gian** | **`254016000000` ticks/giây** (hoặc `seconds`, `frame`, `timecode`; chú ý `mediaTime` yêu cầu ticks) | **Float giây** (`prop.set` & `prop.addKey` mặc định `timeBase: "layer"` — luôn truyền `"timeBase": "comp"` khi layer bị offset!) |
| **Hệ tọa độ** | Top-left `(0, 0)`, `+X` phải, `+Y` xuống (`1280×720` → tâm `[640, 360]`) | Top-left `(0, 0)`, `+X` phải, `+Y` xuống (`640×360` → tâm `[320, 180, 0]`) |
| **Trạng thái EAA hiện tại** | Core `[[apps]]` · Đã cài `v0.21.1` | `[[extra_apps]]` (manifest đã đồng bộ **`v0.27.0`** từ `storytold/effectcraft`) |

> **Quy tắc vàng**: Dựng câu chuyện, cắt ghép, âm thanh, phụ đề và xuất final **MP4** → **FilmCraft**. Tạo hiệu ứng chuyển động/VFX/overlay trong suốt → **EffectCraft**, rồi ghép lên track V2+ trong **FilmCraft**.

---

## 2. Cờ CLI & MCP Bắt Buộc Ghi Nhớ (Tránh Exit Code 2)

| Cờ / Tùy chọn | `filmcraft-cli mcp` (`0.21.1`) | `effectcraft-cli mcp` (`0.27.0`) |
|---|---|---|
| `--headless` | **Từ chối (exit `2`)** — headless là mặc định | **Hỗ trợ (khuyến nghị)** — không gắn vào GUI đang mở |
| `--compact` | **Từ chối (exit `2`)** | **Từ chối (exit `2`)** |
| `--automation-read-root DIR` | **Từ chối (exit `2`)** | **Hỗ trợ (lặp được)** — khóa quyền đọc, tắt `script.run` |
| `--automation-write-root DIR` | **Từ chối (exit `2`)** | **Hỗ trợ (lặp được khi kèm `--headless`)** |
| `--bridge` | `--bridge <127.0.0.1:PORT>` (live GUI) | `--bridge PORT` *(deprecated, xung đột `--headless`)* |
| `--project` / `--demo` / `--data-dir` | **Hỗ trợ** | Dùng `--when-closed`, `--autosave` (CLI global hỗ trợ `--project`/`--demo`/`--empty`) |
| `--save` / `--save-as` / `--keep-going` | **Từ chối trên `mcp` (exit `2`)** — chỉ dùng trên CLI `run` | Dùng trên CLI global, không trên `mcp` |

**Chuỗi `mcp_args` chuẩn đề xuất**:
- FilmCraft: `["mcp"]` *(hoặc `["mcp", "--project", "<p.fcproj>"]` / `["mcp", "--bridge", "127.0.0.1:PORT"]`)*
- EffectCraft: `["mcp", "--headless", "--automation-read-root", "<root>", "--automation-write-root", "<root>"]`

---

## 3. Mẫu Chạy Batch Qua CLI (Ưu Tiên Hơn MCP Đa Lượt)

### 3.1. FilmCraft — `filmcraft-cli run - --save` (stdin JSONL)
- Mỗi dòng 1 JSON `{"id": "...", "params": {...}}` (bỏ qua dòng `#` comment).
- `--save` có cơ chế **file-lock tuần tự** an toàn khi chạy song song.
- `file.exportMedia` tự chờ hoàn tất trước dòng tiếp theo (trừ khi đặt `"wait": false`).

```powershell
@'
{"id":"file.newProject","params":{"name":"Promo"}}
{"id":"file.newSequence","params":{"name":"Main","width":1280,"height":720,"fps":30}}
{"id":"file.newColorMatte","params":{"name":"BG","color":"#101828","seconds":3}}
{"id":"file.saveAs","params":{"path":"promo.fcproj"}}
'@ | filmcraft-cli run - --compact
```

Chỉnh sửa project có sẵn, xuất frame kiểm chứng và xuất MP4 H.264:
```powershell
filmcraft-cli --project promo.fcproj render --seconds 1.0 --out frame.png --scale 0.5
filmcraft-cli --project promo.fcproj export promo.mp4 --format h264 --start 0 --end 3 --scale 1.0
filmcraft-cli probe promo.mp4
```

**Exit codes FilmCraft**: `0` OK · `1` lỗi lệnh / thiếu sequence / gặp offline media không có `--allow-offline` · `2` sai cú pháp / sai cờ.

### 3.2. EffectCraft — `effectcraft-cli run --commands -` (stdin JSON array hoặc JSONL)
- Chấp nhận JSON array hoặc JSONL (`{"command": ID, "params": {...}}`, hỗ trợ alias `"id"`). Tối đa **64 MiB** / **100,000 bước**.
- Ngoài stdin, còn hỗ trợ `--commands FILE`, `--args-file F`, `replay SCRIPT.jsonl`, và lệnh nội bộ `engine.batch` (`"atomic": true` + tham chiếu ngược `"$1.layer"`).
- **Không** có subcommand `describe` hoặc `serve` (exit `2`) — dùng `exec command.describe` hoặc MCP `describe_command`.

```powershell
@'
{"command":"comp.new","params":{"name":"Overlay","width":1280,"height":720,"frameRate":30,"duration":3}}
{"command":"layer.newText","params":{"text":"LAUNCH 2026","size":72,"fill":"#FFFFFF"}}
{"command":"effect.apply","params":{"effect":"glow"}}
'@ | effectcraft-cli --empty run --commands - --save-as overlay.ecproj
```

Xuất preview trong suốt và render ProRes 4444 RGBA:
```powershell
effectcraft-cli --project overlay.ecproj render-frame --comp Overlay --time 0.5 --transparent --out preview.png
effectcraft-cli --project overlay.ecproj render --comp Overlay --format prores --prores 4444 --channels rgba --out overlay.mov
```

**Exit codes EffectCraft**: `0` OK · `1` unknown command / missing comp / `allowMissing=false` · `2` unknown subcommand hoặc cờ sai (`--compact`, `describe`, `serve`).

---

## 4. Bảng MCP Tools Đã Kiểm Chứng

### 4.1. FilmCraft (`film__*`) — **17 tools** (`10,391` B compressed)
| Tool | Tham số chính (`*` = bắt buộc) | Chức năng |
|---|---|---|
| `film__command_run` | `id*`, `params?` | Chạy 1 lệnh trong 748 lệnh engine |
| `film__command_batch` | `steps*` (`[{id, params?}]`), `stop_on_error?` | Chạy chuỗi lệnh batch |
| `film__command_list` | `enabled_only?`, `filter?` | Tra cứu danh mục lệnh |
| `film__doc_inspect` | — | Cây project + active sequence |
| `film__project_inspect` | — | Chỉ cây project |
| `film__sequence_inspect` | — | Chỉ active sequence |
| `film__media_import` | `paths*`, `bin?`, `image_sequence?` | Import file media / image sequence |
| `film__render_frame` | `max_side?` (960), `seconds?` | Render 1 frame PNG |
| `film__render_preview` | `max_side?` (960), `seconds?` | Render preview PNG (Program monitor khi `--bridge`) |
| `film__ui_click` / `ui_drag` / `ui_key` / `ui_type` | *(chế độ `--bridge`)* | Điều khiển GUI trực tiếp |
| `film__ui_control` / `ui_elements` / `ui_inspect` / `ui_screenshot` | *(chế độ `--bridge`)* | Kiểm tra trạng thái & chụp ảnh GUI |

*Resources*: `filmcraft://document`, `filmcraft://commands`.

### 4.2. EffectCraft (`effect__*`) — **28 tools** (`30,416` B, ~`7,500` tok)
| Tool | Tham số chính (`*` = bắt buộc) | Chức năng |
|---|---|---|
| `effect__execute_command` / `command_run` | `command`/`id*`, `params?` | Chạy 1 lệnh trong 770 lệnh engine |
| `effect__batch` / `command_batch` | `steps*`, `atomic?`, `label?` / `stop_on_error?` | Batch 1 bước undo (hỗ trợ atomic) |
| `effect__list_commands` / `command_list` | `compact?`, `enabled_only?`, `filter?`, `schemas?` | Tra cứu lệnh |
| `effect__describe_command` | `command`/`id` | Xem schema tham số chi tiết của 1 lệnh |
| `effect__run_script` | `code*`, `name?` | Chạy ExtendScript *(bị tắt khi đặt automation roots)* |
| `effect__get_project` / `doc_inspect` | — | Tổng quan project (+ active comp) |
| `effect__get_comp` / `get_layer` / `get_state` | `comp?`, `layer*`, `depth?`, `flat?`, `time?` | Kiểm tra cấu trúc comp / layer / trạng thái |
| `effect__get_property` / `set_property` | `comp?`, `layer*`, `path*`, `time?`, `timeBase?`, `value?`, `expression?` | Đọc/ghi thuộc tính & expression |
| `effect__add_keyframe` | `comp?`, `layer*`, `path*`, `time?`, `timeBase?`, `value?`, `interpolation?`, `keys?` | Thêm keyframe (nhớ `timeBase: "comp"`) |
| `effect__add_effect` / `list_effects` | `comp?`, `layer*`, `effect*`, `values?` / `compact?`, `filter?` | Gắn & liệt kê 308 hiệu ứng |
| `effect__list_fonts` | `query?`, `rescan?`, `variable?` | Tra cứu font hệ thống |
| `effect__render_frame` / `render_preview` | `comp?`, `time?`, `times?`, `columns?`, `labels?`, `max_side?`, `transparent?`, `path?`, `inline?` | Render preview PNG (hỗ trợ nền trong suốt & contact sheet) |
| `effect__open_project` / `save_project` | `demo?`, `new?`, `path?` | Mở/lưu `.ecproj` |
| `effect__undo` / `redo` / `history` | `expect?`, `steps?` / `goto?` | Quản lý lịch sử undo |
| `effect__script_ui` | `action?`, `result?`, `value?`, `widget?`, `window?` | Tương tác ScriptUI dialog |
| `effect__agent_folders` | — | Xem read/write roots đang có hiệu lực |

---

## 5. Các Quy Trình Lệnh Giá Trị Cao (Chỉ Dùng ID Đã Kiểm Chứng)

### 5.1. FilmCraft Workflows
- **Dựng & nối nhiều clip back-to-back**: `file.import` → `file.newSequence` → `timeline.place {"items":[id1,id2],"track":"V1","seconds":0}` (hoặc `clip.automateToSequence`).
- **Cắt & transition**: `timeline.razor {"seconds":1.0,"clip":10}` · `timeline.trim` · `timeline.delete` (`ripple: true`) · `sequence.applyVideoTransition` (mặc định `cross_dissolve`) · `sequence.applyAudioTransition` (mặc định `constant_power`).
- **Hiệu ứng & Color Grading**: `effects.apply` trước khi `effects.setParam`! Chỉ `motion` (0), `opacity` (1), `time_remap` (2) có sẵn; effect thêm bắt đầu từ index `3`. **Color Grading ID là `lumetri`** (dùng `lumetri.presets`, `lumetri.applyPreset`, `lumetri.setInputLut`, `lumetri.setLook`, `scopes.read`).
- **Keyframe**: `effects.setParam` kèm `"keyframe": true`, `effects.addKeyframe`, `effects.setInterpolation` (`linear|bezier|autoBezier|continuousBezier|hold|easeIn|easeOut`), `effects.setKeyframe` (nhớ một số lệnh nhận `mediaTime` theo ticks = `254016000000`/s).
- **Âm thanh & Ducking**: `clip.audioGain` · `essentialSound.setType` (`dialogue|music|sfx|ambience`) → `essentialSound.autoMatch` → `essentialSound.generateDucking` · `sequence.normalizeMixTrack`.
- **Phụ đề SRT & Transcript**: `captions.newTrack` (`Subtitle`) → `captions.add` / `captions.setText` / `captions.setTimes` / `captions.setStyle` → `captions.export` (`srt|vtt|scc|mcc|stl|ttml|dfxp`). Có thể tạo từ thoại bằng `transcript.generate` → `transcript.removePauses` / `transcript.removeFillers` → `transcript.createCaptions`.
- **Titles / Graphics nội bộ**: `graphics.newText`, `graphics.newShape`, `graphics.set`, `graphics.pin`, `graphics.upgradeCaption` hoặc 8 template `.fcgt` built-in (`builtin:lower-third-slab`, `builtin:lower-third-rule`, `builtin:title-centered`, `builtin:title-boxed`, `builtin:end-credits-roll`, `builtin:callout-pointer`, `builtin:callout-tag`, `builtin:ticker-crawl`). **Từ chối Adobe `.mogrt`**.
- **Xuất cuối**: `file.exportMedia` (hoặc CLI `export --format h264`). Lưu ý trên host Windows hiện tại: **`hevc` và `av1` báo `available: false`**, dùng `h264` cho MP4 delivery hoặc `prores` / `dnxhr` / `png` cho mezzanine/alpha.

### 5.2. EffectCraft Workflows
- **Motion Title / Lower-third trong suốt**: `comp.new` (không thêm background solid!) → `layer.newText` / `layer.newShape` → `prop.addKey` với **`"timeBase": "comp"`** → `keys.easyEase {"which":"both"}` → `effect.apply {"effect":"ec.stylize.glow"}` → `render-frame --transparent`.
- **Mask & Track Matte / Compositing**: `layer.addMask` hoặc `mask.new` (`vertices`, `inTangents`, `outTangents`, `closed`) → `layer.setMask` → `layer.setTrackMatte` (`kind: alpha|alphaInverted|luma|lumaInverted|preserve`) → `layer.setBlendMode` (38 blend modes).
- **3D Scene & Rig**: `layer.newCamera` (`oneNode|twoNode`) → `layer.newLight` (`Parallel|Spot|Point|Ambient|Environment`) → `layer.new3dPrimitive` (`cube|sphere|plane|torus|cone|cylinder` — tự chuyển `advanced3D`) → `layer.setParent` (`compensate`).
- **Expressions & Precomp**: `prop.setExpression` · `layer.precompose` (`mode: move|leave`) · `essential.addProperty` → `essential.exportTemplate` (`.ectemplate`).
- **Lottie / AEP Interop**: `file.importAep` / `file.exportAep` · `file.importLottie` / `file.exportLottie` (`includeExpressions`, `textAsShapes`).

---

## 6. Pipeline Liên Thông Alpha-Overlay: EffectCraft ↔ FilmCraft

```text
EffectCraft (Motion/VFX/Title — KHÔNG có solid background)
   ├── [Khuyến nghị mezzanine]  ProRes 4444 MOV  (--format prores --prores 4444 --channels rgba)
   ├── [Khuyến nghị frame-exact] PNG Sequence RGBA (--format png --channels rgba --out seq/frame_[####].png)
   └── [Nhẹ / Web]               WebM VP9 RGBA     (--format webm --webm-codec vp9 --channels rgba)
            │
            ▼
FilmCraft (NLE Timeline)
   ├── Import bằng film__media_import (hoặc image_sequence: true cho PNG sequence)
   ├── Đặt clip overlay lên track V2+ phía trên footage V1
   ├── Cắt ghép / audio ducking / lumetri / captions SRT
   └── Xuất final MP4 H.264 (file.exportMedia / filmcraft-cli export --format h264)
```

### Bảng chọn định dạng interop
| Định dạng | Cờ EffectCraft | Alpha | Audio | Dùng khi |
|---|---|---|---|---|
| **ProRes 4444 `.mov`** | `--format prores --prores 4444 --channels rgba` | Có | Có | **Tốt nhất** cho VFX/overlay chất lượng cao, 1 file duy nhất (FilmCraft cũng xuất được `Apple ProRes 4444 with Alpha`) |
| **PNG Sequence RGBA** | `--format png --channels rgba --out seq/frame_[####].png` | Có | Không | Cần độ chính xác từng frame hoặc tái tạo riêng lẻ. **Lưu ý Windows**: lọc `*.png` để bỏ qua thư mục rỗng `.effectcraft-cleanup-*` |
| **WebM VP9 RGBA** | `--format webm --webm-codec vp9 --channels rgba` | Có | Có | File nhỏ gọn hơn ProRes (~8× nhỏ hơn trong smoke test) |
| **Timeline XML / FCPXML / OTIO / EDL / AAF / OMF** | `file.exportTimeline` / `file.importTimeline` (`prerender: none\|unsupported\|all`) | — | — | Chuyển nhiều shot / round-trip timeline giữa EffectCraft và FilmCraft (`file.exportEdl`, `exportOtio`, `exportFcp7Xml`, `exportFcpxml`, `exportAaf`, `exportOmf`, `exportAle`) |

---

## 7. Danh Mục Lỗi Phổ Biến Cần Tránh

1. **FilmCraft MCP chết ngay (exit `2`)** nếu truyền `--headless`, `--compact`, `--automation-read-root`, hoặc `--automation-write-root`.
2. **EffectCraft MCP chết ngay (exit `2`)** nếu truyền `--compact`, hoặc ghép `--headless` với `--when-closed`/`--bridge`.
3. **Nền đặc nuốt kênh Alpha**: trong EffectCraft, `--transparent` **không** làm layer solid trong suốt — comp overlay phải **không** có background solid.
4. **Lệch keyframe trên EffectCraft**: `prop.set`/`prop.addKey` mặc định `timeBase: "layer"`, còn `prop.get`/`render-frame` dùng comp seconds → luôn chỉ định `"timeBase": "comp"`.
5. **Tên ID sai trên FilmCraft**: dùng `lumetri` (không phải `color_grading`), `track_matte`, `loudness_radar`. Gọi `effects.apply` trước khi `effects.setParam`.
6. **Thư mục `.effectcraft-cleanup-*` trên Windows**: lệnh `render` của EffectCraft in warning `Access is denied (os error 5)` và để lại thư mục rỗng — không làm fail exit code `0`, nhưng code đọc PNG sequence phải glob `*.png`.
7. **Offline/Missing media fail-closed (exit `1`)**: FilmCraft cần `--allow-offline` nếu cố tình render offline; EffectCraft CLI/MCP mặc định `allowMissing: false`.
8. **TTS FilmCraft chỉ hỗ trợ `en-US` cơ bản** (`basic-female`/`basic-male`); chưa có tiếng Việt tích hợp sẵn.
9. **`file.saveAs` trên FilmCraft ghi đè `project.name`** theo tên file (không kèm đuôi `.fcproj`).
10. **Stderr progress trên FilmCraft**: `render` và `export` ghi thống kê thời gian ra `stderr` ngay cả khi exit `0` — tránh `2>&1` trong PowerShell khi kiểm tra `$LASTEXITCODE`.
