---
name: pptx
description: "Thiết kế mới, chỉnh sửa theo template, tái cấu trúc và kiểm định bài thuyết trình 16:9 (.pptx, .potx) bằng doc__outline_to_pptx, DeckCraft MCP và doc__pptx_inventory."
allowed-tools: [doc__outline_to_pptx, doc__pptx_inventory, doc__ooxml_validate, doc__ooxml_read_part, doc__extract_text, deck__*, image__render_svg, file__inspect, file__list_dir, file__read_chunk, file__write_text]
argument-hint: "<đường dẫn .pptx/.potx hoặc chủ đề bài thuyết trình cần tạo>"
tags: [pptx, potx, slides, presentation, thuyet-trinh, trinh-chieu, deckcraft, ooxml]
version: 2.3.0
enabled: true
source-origin: "Anthropic claude-skills/pptx (EAA v2.3.0 adapted)"
---

# Thiết kế, Chỉnh sửa Template & Kiểm định PPTX (16:9)

## 1. Phân luồng Công cụ Theo Tác vụ (Builder-First)
- **Tạo bài thuyết trình `.pptx` mới (Mặc định số 1 — 1 bước)**: Gọi **`doc__outline_to_pptx`** (`{output_path: "<workspace>/deck.pptx", theme, title, subtitle, author, footer, slides: [...]}` hoặc `markdown` / `outline_path`). Công cụ biên dịch tức thì file `.pptx` 16:9 (`960 x 540 pt`) chuẩn OOXML với bảng màu/font nhất quán, 7 bố cục đa dạng, bullet `<a:buChar>` thật, bảng `<a:tbl>` căn phải cột số, ảnh/SVG nhúng, speaker notes và **tự động tách slide chống tràn** (giữ body `>= 14pt`).
- ** Tinh chỉnh / Biểu đồ gốc / Xem trước bằng DeckCraft (`deck__*`)**: Chỉ mở DeckCraft (`deck__open_presentation {path}` → chỉnh sửa / thêm `deck__insert_chart` → `deck__save_presentation {path}` → `deck__render_slide {slide}`) sau khi đã có file `.pptx` trên đĩa, hoặc khi sửa bài `.pptx`/`.potx` có sẵn.
- **Đọc & Kiểm tra**: `doc__pptx_inventory {path, include_notes: true}` (cấu trúc + `qa`) và `doc__extract_text {path}` (không dùng `file__read_chunk` trên `.pptx`).

## 2. Tư duy Thiết kế, Bảng màu, Bố cục & Typography (Chuẩn Anthropic)
- **Cấu trúc Kim tự tháp & 1 thông điệp/slide**: Thông điệp cốt lõi mở đầu → tổng quan → các phần phân tích (kèm số liệu/bảng/hình) → kết luận & hành động (~1.5–2 phút/slide; thuyết minh chi tiết đưa vào `notes`, không nhồi chữ lên slide).
- **Bảng màu 60-30-10 & Tương phản Sandwich**: Chọn preset hợp chủ đề (`midnight_executive`, `forest_moss`, `warm_terracotta`, `ocean_teal`, `charcoal_minimal`, `cherry_editorial`) hoặc bộ màu 6 ký tự hex (không `#`, không 8 ký tự alpha). Dùng nền tối cho slide `title` + `section`, nền sáng `#FFFFFF` cho slide nội dung (tránh xanh dương mặc định và nền kem `F5F5DC`/`FFF8E1`).
- **Đa dạng hóa 7 Layout (Cấm lặp 1 kiểu gạch đầu dòng)**: Phối hợp `title` (bìa), `section` (chuyển phần), `big_number` (con số `54–64pt` + bối cảnh), `title_and_content` (thẻ nội dung + `callout`), `two_column` (so sánh 2 cột), `table` (bảng dữ liệu thật), `quote` (nhận định/thơ + `attribution`), `image_with_caption` (ảnh hoặc đồ họa SVG render qua `image__render_svg` / `svg` + chú thích).
- **Typography An toàn & Chống tràn**: Chỉ dùng font an toàn khớp độ rộng QA (`Cambria`, `Calibri`, `Arial`, `Times New Roman`, `Courier New` — **CẤM `Aptos`**). Title `36–44pt` bold (**không dấu chấm cuối**, giữ cố định vị trí giữa các slide cùng khung), Header cột `20–24pt` bold, Body `14–16pt` (**sàn cứng `14pt`** — dài hơn phải cắt gọn chữ hoặc tách slide, không thu nhỏ `< 14pt`), Caption `10.5–12pt` (`>= 10pt`). Căn trái đoạn văn & danh sách; lề `>= 36 pt`, khe hở khối `22–36 pt`.
- **Chống lối mòn AI & Bullet thủ công**: **CẤM** kẻ gạch dưới tiêu đề, **CẤM** thanh màu/viền đơn một cạnh (accent stripe/sidebar bar), **CẤM** gõ `- ` hoặc `• ` thủ công đầu dòng `bullets`/`body`. Với số liệu hoặc thơ luật chặt (thất ngôn bát cú), khóa **1 bản chuẩn duy nhất** đã kiểm chứng vần/niêm/đối/số liệu trước khi tạo slide.

## 3. Quy tắc DeckCraft MCP & Sửa Template Sẵn Có
- **Kỷ luật lệnh DeckCraft**: Slide 0-based, tọa độ `pt` trên khung `960x540` (`y` hướng xuống). Gọi `deck__list_commands` tối đa **`<= 1` lần/lượt**. Trong `deck__batch {commands}` **BỎ QUA `keepGoing`** (`deckcraft-cli` không có `--keepGoing`). **CẤM** truyền ID ảo vào `deck__run_command` (`command.list`, `app.info`, `batch`, `file.inspect`, `slide.render` — ID thật là `commands.list`, `file.info`, `document.inspect` [chỉ khi đã mở deck], `slide.inspect`, `slide.notes`, `format.bullets`, `text.set {cell}`). Luôn **Save-Early** bằng `deck__save_presentation`.
- **Sửa Template (`.pptx`/`.potx`)**: (1) `doc__pptx_inventory` + `deck__render_slide` khảo sát layout; (2) Nhân bản/xóa/sắp xếp slide **trước** khi thay chữ; (3) Xóa trọn nhóm hình+chữ của slot thừa và xóa sạch mọi placeholder (`[TODO]`, `<<...>>`, `{{...}}`, `lorem`, `xxx`).

## 4. Cổng Kiểm định Bắt buộc 3 Bước (QA Gate)
1. **File QA**: `file__inspect {path}` (`size > 0`) + `doc__ooxml_validate {path}` (`valid: true`, `errors: []`).
2. **Semantic Inventory QA**: `doc__pptx_inventory {path, include_notes: true}` phải đạt **`qa.status == "ok"`** (`manualBulletPrefixCount == 0`, `unresolvedPlaceholderCount == 0`, `emptySlideCount == 0`, `overflowRiskCount == 0`, `isBulletOnlyDeck == false`).
3. **Visual QA**: Nếu DeckCraft khả dụng, gọi `deck__open_presentation` + `deck__render_slide` kiểm tra trực quan không đè chữ, không tràn khung và độ tương phản sắc nét.
