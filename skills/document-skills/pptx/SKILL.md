---
name: pptx
description: "Thiết kế mới, chỉnh sửa theo template, tái cấu trúc và kiểm tra bài thuyết trình (.pptx, .potx) bằng DeckCraft MCP và công cụ inventory/validate OOXML gốc."
allowed-tools: [deck__*, doc__extract_text, doc__pptx_inventory, doc__ooxml_validate, doc__ooxml_read_part, file__inspect, file__list_dir, file__read_chunk]
argument-hint: "<đường dẫn .pptx/.potx hoặc chủ đề slide cần tạo>"
tags: [pptx, potx, slides, presentation, thuyet-trinh, deckcraft, ooxml]
version: 2.2.0
enabled: true
source-origin: "ComposioHQ/awesome-claude-skills/document-skills (EAA-converted)"
---

# PPTX Design, Template Editing & QA (DeckCraft)

## 1. Hệ tọa độ, Lệnh Chuẩn & Kỷ luật Lưu Sớm (Save-Early)
- **Tọa độ & Chỉ số**: Đơn vị point (`pt`), gốc trên-trái, **trục y hướng xuống**, slide 16:9 mặc định **`960 x 540 pt`**. Chỉ số slide **0-based** (`deck__go_to_slide`, `deck__inspect_slide`, `deck__render_slide`).
- **Ưu tiên Tool MCP Cấp cao**: Dùng `deck__new_presentation` (hoặc `deck__open_presentation {path}`) → `deck__add_slide` → `deck__add_shape` / `deck__add_text_box` / `deck__set_text` / `deck__insert_picture` / `deck__insert_table` / `deck__insert_chart` → `deck__save_presentation {path: "<workspace>/out.pptx"}` (giữ `.potx` nếu gốc là `.potx`; xuất PDF/ảnh qua `deck__export`).
- **Giới hạn tra cứu & Cấm lệnh ảo**: Gọi `deck__list_commands` tối đa **`<= 2` lần/lượt** (vượt 3 lần/lượt sẽ bị Policy chặn!). Trong `deck__batch` bỏ qua `keepGoing` (tránh lỗi CLI `--keepGoing`). **CẤM** gọi lệnh không tồn tại hoặc UI-only trong `deck__run_command`: `app.info`, `command.list`, `batch`, `file.inspect`, `slide.render` — phải dùng tool MCP tương ứng (`deck__inspect_document`, `deck__inspect_slide`, `deck__list_commands`, `deck__batch`, `deck__render_slide`), và chỉ gọi `deck__inspect_document` khi đã mở presentation!
- **Lưu sớm (Save-Early)**: Ngay khi dựng xong khung các slide chính, gọi `deck__save_presentation {path: "<workspace>/out.pptx"}` để chốt tệp trên đĩa trước khi tinh chỉnh chi tiết, rồi lưu đè lại khi hoàn tất.

## 2. Cấu trúc Nội dung, Độ chính xác & Bố cục Chuyên nghiệp
- **Một thông điệp / slide** theo **cấu trúc kim tự tháp**: thông điệp chính → tóm tắt điều hành → phân tích chi tiết → kết luận & hành động (~1.5–2 phút/slide).
- **Bảng màu 60-30-10 & Motif**: Chọn màu theo chủ đề (tránh xanh dương mặc định và nền kem `F5F5DC`/`FFF8E1`): 60–70% màu chủ đạo, 1–2 tông phụ, 1 màu nhấn tương phản cao. Giữ 1 motif nhất quán; **CẤM** kẻ vạch nhấn dưới tiêu đề hay thanh viền màu một cạnh (accent stripe/sidebar bar) vô nghĩa.
- **Bố cục đa dạng & Typography**: Kết hợp biểu đồ gốc, bảng, icon, ảnh, stat callout `60–72pt` trên bố cục 2 cột, lưới 2x2/2x3, timeline ngang (không lặp layout liên tiếp, không làm slide chỉ toàn gạch đầu dòng). Font an toàn (`Arial`, `Calibri`, `Cambria`, `Times New Roman`, `Courier New` — **tránh `Aptos`**); Title `36–44pt` bold (không dấu chấm cuối), Header `20–24pt`, Body `14–16pt` (`>= 14pt`), Caption `10–12pt` (`>= 10pt`); lề `>= 36 pt`, khoảng cách khối `22–36 pt`; thuyết minh dài đưa vào speaker notes.
- **Chính xác nội dung & Cấm bullet thủ công**: **CẤM** gõ tiền tố `- ` hoặc `• ` thủ công ở đầu dòng text box. Với số liệu hoặc văn bản có luật chặt (như thơ thất ngôn bát cú), chốt 1 bản chuẩn duy nhất đã kiểm chứng vần/luật/số liệu trước khi đưa lên slide — không tạo nhiều tệp nháp mâu thuẫn.

## 3. Quy trình Sửa Template & Bài Có Sẵn
1. **Khảo sát trước**: Chạy `doc__pptx_inventory {path, include_notes: true}` lấy thứ tự slide, theme, placeholder, bbox (`pt`), text/style, notes; kết hợp `deck__render_slide`.
2. **Sửa cấu trúc TRƯỚC sửa nội dung**: Nhân bản, xóa, đổi thứ tự slide xong mới thay text/dữ liệu.
3. **Dọn sạch slot thừa**: Mẫu có 4 ô chỉ dùng 3 thì xóa trọn nhóm hình + chữ ô thứ 4; xóa sạch placeholder (`xxx`, `lorem`, `TODO`, `[insert`, `<<...>>`).

## 4. Cổng Kiểm tra Bắt buộc 3 Bước (File + Content + Visual QA)
1. **File QA**: `file__inspect {path}` (`size > 0`) + `doc__ooxml_validate {path}` (`valid: true`).
2. **Content QA**: `doc__pptx_inventory {path, include_notes: true}` (hoặc `doc__extract_text {path}`) xác nhận đủ số slide, nội dung khớp nguồn chuẩn, **0 tiền tố `- `/`• ` thủ công**, **0 placeholder sót**.
3. **Visual QA**: `deck__render_slide` kiểm tra từng slide: không tràn khung, không đè chữ/hình/footer, lề `>= 36 pt` và tương phản rõ.
