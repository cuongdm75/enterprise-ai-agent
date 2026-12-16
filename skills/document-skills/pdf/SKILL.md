---
name: pdf
description: "Đọc, trích xuất bảng/vector, gộp, tách, OCR, ký số, xuất DXF và điền biểu mẫu PDF (cả AcroForm lẫn PDF scan) bằng PdfCraft MCP và bộ kiểm tra bbox gốc."
allowed-tools: [pdf__*, doc__pdf_check_bboxes, file__inspect, file__read_chunk]
argument-hint: "<đường dẫn .pdf và tác vụ (trích xuất, điền form, OCR, xuất DXF...)>"
tags: [pdf, form, ocr, extract, dxf, bieu-mau, tai-lieu]
version: 2.0.0
enabled: true
source-origin: "ComposioHQ/awesome-claude-skills/document-skills (EAA-converted)"
---

# PDF Processing & Form Filling (PdfCraft)

## 1. Chế độ `--compact` & Vòng đời 1-based
- **Chỉ số 1-based**: Số trang, dòng, đoạn, ảnh, comment và `path` bookmark (`[2, 1]`) trong PdfCraft đều đánh số từ **1**.
- **Tìm và gọi công cụ mở rộng**: PdfCraft cung cấp 224 công cụ qua cổng gọn nhẹ: gọi `pdf__tool_search {query, category}` (hoặc `{name}` để xem schema đầy đủ), sau đó thực thi qua `pdf__tool_call {name, arguments}` (ví dụ: `form_fields`, `form_fill`, `ocr_recognize`, `redact_mark`, `redact_apply`, `bookmark_add`, `doc_extract_vectors`, `doc_export_dxf`, `accessibility_check`, `sign_document`). Hoặc dùng `pdf__command_list` + `pdf__command_run`.
- **Vòng đời bắt buộc**:
  1. `pdf__doc_open {path}` → nhận `doc` ID.
  2. Đọc/chỉnh sửa/xuất (mọi thay đổi chỉ nằm trên bộ nhớ tạm cho tới khi lưu).
  3. `pdf__doc_save {doc, path: "<workspace>/out.pdf"}` → ghi ra tệp đích trong workspace.
  4. `pdf__doc_close {doc}` → giải phóng tài nguyên.

## 2. Các tác vụ PDF cốt lõi
- **Đọc & Trích xuất**: `pdf__doc_info`, `pdf__doc_inspect`, `pdf__text_extract`, `pdf__text_find`, `pdf__render_preview` / `pdf__page_render`.
- **Gộp, Tách & Bảo mật**: `pdf__doc_combine {paths, out}`, `pdf__doc_split {doc, out_dir}`; ẩn thông tin nhạy cảm bằng `redact_mark` → `redact_apply`; OCR tài liệu scan bằng `ocr_recognize`.
- **Vector / CAD DXF**: Kiểm tra đối tượng vector & lớp OCG bằng `doc_extract_vectors {doc, page, summary_only: true}`, xuất sang DXF bằng `doc_export_dxf {doc, path: "<workspace>/dxf", pages, units: "mm", preserve_layers: true, include_text: true}`.
- **Ký tự chỉ số**: Không dùng ký tự Unicode subscript/superscript (`₀₁₂`, `⁰¹²`) khi chèn text vì font chuẩn dễ hiển thị thành ô vuông đen; hãy định vị/cỡ chữ nhỏ thủ công.

## 3. Quy trình Điền Biểu mẫu PDF (2 Nhánh)
**Bước 0 — Kiểm tra trường điền sẵn**: Mở tệp bằng `pdf__doc_open`, gọi `pdf__tool_call {name: "form_fields", arguments: {doc}}`.
- Nếu có trường AcroForm → đi theo **Nhánh A**.
- Nếu không có trường (PDF phẳng / scan) → đi theo **Nhánh B**.

### Nhánh A: Biểu mẫu có trường điền sẵn (AcroForm)
1. Ghi nhận `field_id`, `page`, `rect`, `type` (`text`, `checkbox`, `radio_group`, `choice`), cùng `checked_value` / `radio_options` / `choice_options`.
2. Render trang bằng `pdf__page_render` / `pdf__render_preview` để đối chiếu ngữ cảnh từng trường trên ảnh trang.
3. Gọi `pdf__tool_call {name: "form_fill", arguments: {doc, ...}}` với đúng `field_id` và giá trị hợp lệ (checkbox dùng đúng `checked_value`, radio dùng đúng `value` trong `radio_options`).
4. Lưu (`pdf__doc_save`), render kiểm tra lại (`pdf__render_preview`), rồi `pdf__doc_close`.

### Nhánh B: Biểu mẫu phẳng / Scan (Annotation Bounding Boxes)
1. **Phân tích trực quan**: Gọi `pdf__page_render` cho từng trang. Xác định rõ `label_bounding_box` (nhãn) và `entry_bounding_box` (vùng nhập: ngay cạnh nhãn, trên dòng kẻ, bên trong ô). Với checkbox, `entry_bounding_box` chỉ bao đúng ô vuông `□`, không trùm lên chữ "Yes/No".
2. **Kiểm tra giao cắt bắt buộc**: Gọi `doc__pdf_check_bboxes {fields, page_width?, page_height?}` với mảng các trường gồm `page_number`, `field_label`, `label_bounding_box: [l, t, r, b]`, `entry_bounding_box: [l, t, r, b]`, `font_size`.
   - Công cụ sẽ báo lỗi nếu hộp bị lật ngược, vượt khổ trang, nhãn đè vùng nhập, hai vùng nhập đè nhau, hoặc chiều cao hộp nhỏ hơn `font_size` gây cắt chữ.
   - **Phải chỉnh tọa độ và gọi lại `doc__pdf_check_bboxes` đến khi `status: "ok"`**.
3. **Điền annotation & Kiểm tra ảnh**: Tìm công cụ chèn annotation qua `pdf__tool_search {query: "annotation"}` và điền qua `pdf__tool_call` (dùng `"X"` cho checkbox).
4. **QA cuối**: `pdf__doc_save` → `pdf__render_preview` để kiểm tra bằng mắt xem chữ nằm gọn trong ô, không đè dòng kẻ/nhãn → `pdf__doc_close`.
