---
name: pptx
description: "Thiết kế mới, chỉnh sửa theo template, tái cấu trúc và kiểm tra bài thuyết trình (.pptx, .potx) bằng DeckCraft MCP và công cụ inventory/validate OOXML gốc."
allowed-tools: [deck__*, doc__pptx_inventory, doc__ooxml_validate, doc__ooxml_read_part, file__inspect, file__read_chunk]
argument-hint: "<đường dẫn .pptx/.potx hoặc chủ đề slide cần tạo>"
tags: [pptx, potx, slides, presentation, thuyet-trinh, deckcraft, ooxml]
version: 2.0.0
enabled: true
source-origin: "ComposioHQ/awesome-claude-skills/document-skills (EAA-converted)"
---

# PPTX Design, Template Editing & QA (DeckCraft)

## 1. Hệ tọa độ & Vòng đời DeckCraft
- **Hệ tọa độ**: Điểm ảnh point (`pt`), gốc trên-trái, **trục y hướng xuống**, slide 16:9 mặc định **`960 x 540 pt`**. Chỉ số slide **0-based** (`deck__go_to_slide`, `deck__inspect_slide`, `deck__render_slide`).
- **Tạo mới / Chỉnh sửa**: `deck__new_presentation` (hoặc `deck__open_presentation {path}`) → `deck__add_slide` / `deck__add_shape` / `deck__add_text_box` / `deck__set_text` / `deck__insert_picture` / `deck__insert_table` / `deck__insert_chart` → `deck__run_command` / `deck__batch` (xem danh sách bằng `deck__list_commands`) → `deck__save_presentation {path: "<workspace>/out.pptx"}` (giữ `.potx` nếu đầu vào là `.potx`, hoặc dùng `deck__export` để xuất PDF/ảnh).

## 2. Cấu trúc Nội dung & Bố cục Chuyên nghiệp
- **Một thông điệp / slide (1 message/slide)** theo **cấu trúc kim tự tháp**: thông điệp chính ở đầu → tóm tắt điều hành → từng phần nội dung → kết luận & bước tiếp theo. Định lượng ~1.5–2 phút/slide cho bài thuyết trình trực tiếp; pre-read cần tự kể trọn mạch logic.
- **Bảng màu theo ngữ cảnh (60-30-10)**: Chọn bảng màu gắn với chủ đề (tránh xanh dương mặc định hay nền kem/beige `F5F5DC`/`FFF8E1`). Một màu chủ đạo chiếm 60–70% trọng lượng thị giác, 1–2 tông phụ và 1 màu nhấn sắc nét; tương phản đậm (nền tối cho slide mở/kết, nền sáng cho nội dung hoặc đồng bộ tối toàn bộ).
- **Motif nhất quán & Tránh lỗi AI-slop**: Chọn 1 motif tinh tế (icon trong vòng tròn màu, bo góc ảnh) xuyên suốt. **TUYỆT ĐỐI KHÔNG** kẻ vạch nhấn dưới tiêu đề, không thêm thanh màu/viền một cạnh (accent stripe/sidebar bar) trang trí vô nghĩa.
- **Bố cục đa dạng (không xếp chồng dọc đơn điệu)**: Luôn kết hợp yếu tố thị giác (biểu đồ gốc, bảng, icon, ảnh, stat callout lớn 60–72pt). Dùng bố cục **2 cột**, lưới 2x2/2x3, comparison columns, timeline ngang hoặc chart/table toàn slide kèm nhận xét — không lặp lại cùng 1 layout liên tiếp, không làm slide chỉ có gạch đầu dòng.
- **Typography & Khoảng thở**: Dùng font an toàn (`Arial`, `Calibri`, `Cambria`, `Times New Roman`, `Courier New` — **tránh `Aptos`**). Tiêu đề `36–44pt` bold (không đặt dấu chấm cuối tiêu đề), header phần `20–24pt`, body `14–16pt` (sàn tối thiểu `14pt`), chú thích `10–12pt` (sàn `10pt`). Lề tối thiểu `0.5"` (`36 pt`), khoảng cách khối `0.3–0.5"` (`22–36 pt`), căn trái nội dung văn bản, giữ `margin: 0` trên text box cần căn thẳng hàng; ghi chú diễn giả đặt vào speaker notes, không đặt trên slide.

## 3. Quy trình Sửa Template & Bài Có Sẵn
1. **Khảo sát trước**: Gọi `doc__pptx_inventory {path, include_notes: true}` để lấy thứ tự slide, theme fonts/colors, danh sách placeholder, tọa độ bbox (`pt`), text/style, bảng/biểu đồ và notes; kết hợp `deck__render_slide` để xem layout mẫu.
2. **Sửa cấu trúc TRƯỚC sửa nội dung**: Thực hiện toàn bộ việc nhân bản, xóa, sắp xếp lại thứ tự slide trước khi thay text/dữ liệu.
3. **Dọn sạch slot thừa**: Nếu mẫu có 4 ô mà chỉ dùng 3, phải xóa trọn nhóm hình + chữ của ô thứ 4, không chỉ xóa chữ. Loại bỏ hoàn toàn placeholder sót (`xxx`, `lorem`, `TODO`, `[insert`). Không dùng ký tự `•` thủ công trong đoạn văn.

## 4. Cổng Kiểm tra Bắt buộc (Content + File + Visual QA)
1. **File QA**: Chạy `doc__ooxml_validate {path}` xác nhận ZIP/XML/relationships/slide-count hợp lệ.
2. **Content QA**: Chạy `doc__pptx_inventory {path, include_notes: true}` rà soát đủ nội dung, đúng thứ tự, không sót placeholder mẫu.
3. **Visual QA**: Gọi `deck__render_slide` kiểm tra từng slide vừa tạo/sửa: không tràn chữ, không đè hình, footer không va nội dung, giữ lề `>= 36 pt`, tương phản cao và vị trí tiêu đề/nhãn biểu đồ đồng nhất giữa các slide.
