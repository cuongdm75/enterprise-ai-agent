---
name: pdf
description: "Đọc, trích xuất bảng/vector, gộp, tách, OCR, ký số, xuất DXF và điền biểu mẫu PDF (cả AcroForm lẫn PDF scan) bằng PdfCraft MCP và bộ kiểm tra bbox gốc."
allowed-tools: [pdf__*, doc__pdf_check_bboxes, file__inspect, file__list_dir, file__read_chunk]
argument-hint: "<đường dẫn .pdf và tác vụ (trích xuất, điền form, OCR, xuất DXF...)>"
tags: [pdf, form, ocr, extract, dxf, bieu-mau, tai-lieu]
version: 2.1.0
enabled: true
source-origin: "ComposioHQ/awesome-claude-skills/document-skills (EAA-converted)"
---

# PDF Processing & Form Filling (PdfCraft)

## 1. Chế độ `--compact`, Tham số Chuẩn & Vòng đời 1-based
- **Không đọc nhị phân như văn bản**: **CẤM** gọi `file__read_chunk`, `doc__extract_text` hoặc tool mock `pdf__extract_tables` trên `.pdf` thật (lỗi UTF-8). Bắt đầu bằng `pdf__doc_open {path}` → nhận `doc` ID; chỉ số trang/đối tượng **1-based**. Nếu MCP khởi động lại báo `no open document with id`, gọi lại `pdf__doc_open {path}` lấy ID mới.
- **Schema tham số nghiêm ngặt**:
  - `pdf__text_extract {doc, pages?, format?}`: `format` chỉ nhận **`"text"` hoặc `"html"`** (**CẤM** `"plain"`).
  - `pdf__doc_info {doc}`: chỉ nhận `{doc}` (**CẤM** `include_pages`).
  - `pdf__page_render {doc, page, dpi?, hide_added_text?, hide_text_block?}`: **KHÔNG có tham số `path`**. Muốn xuất trang ra tệp ảnh trên đĩa, dùng `pdf__tool_call {name: "doc_export_images", arguments: {doc, folder: "<workspace>/pages", dpi: 150}}`.
- **Tra cứu & Vòng đời**: Gọi `pdf__tool_search {query, category}` hoặc `{name}` `<= 2` lần (không lặp từ khóa), thực thi qua `pdf__tool_call {name, arguments}`. Khi sửa đổi, lưu bằng `pdf__doc_save {doc, path: "<workspace>/out.pdf"}` và đóng bằng `pdf__doc_close {doc}`.

## 2. PDF Scan (OCR Fast-Path) & Pipeline PDF → CAD (DXF / DWG)
- **Chống lặp `pdf__render_preview` trên PDF Scan**: Khi `pdf__text_extract` trả về rỗng trên PDF scan, **CẤM** lặp `pdf__render_preview` / `pdf__page_render` từng trang (tràn `max_steps = 25` hoặc lỗi HTTP 400 trên model không hỗ trợ ảnh!). Chạy **1 lần** `pdf__tool_call {name: "ocr_recognize", arguments: {doc, output_mode: "searchable", skip_text_pages: false}}`, rồi đọc văn bản qua `pdf__text_extract {doc, format: "text"}` (payload lớn đẩy ra scratch thì đọc bằng `read_temp_slice`, không dùng `file__read_chunk`). Chỉ render 1–3 trang chính khi model hỗ trợ vision.
- **Pipeline 2 bước PDF → DXF → DWG**: PdfCraft không xuất trực tiếp `.dwg` (đừng lặp `pdf__tool_search {query: "dwg"}`). Quy trình: (1) Kiểm tra vector bằng `doc_extract_vectors {doc, page, summary_only: true}` và xuất DXF qua `pdf__tool_call {name: "doc_export_dxf", arguments: {doc, path: "<workspace>/dxf", pages, units: "mm", preserve_layers: true, include_text: true}}`; (2) Nếu có server `cad`, mở `.dxf` bằng `cad__open {path}`, kiểm tra qua `cad__inspect_drawing` và lưu `.dwg` bằng `cad__save {path: "<workspace>/out.dwg"}`.
- **Gộp, Tách, Redact & Ký tự**: `pdf__doc_combine {paths, out}`, `pdf__doc_split {doc, out_dir}`, `redact_mark` → `redact_apply`. Tránh ký tự Unicode chỉ số (`₀₁₂`, `⁰¹²`).

## 3. Quy trình Điền Biểu mẫu PDF (2 Nhánh)
**Bước 0**: `pdf__doc_open {path}` → `pdf__tool_call {name: "form_fields", arguments: {doc}}`. Có AcroForm → **Nhánh A**; PDF phẳng/scan → **Nhánh B**.
- **Nhánh A (AcroForm)**: Lấy `field_id`, `page`, `rect`, `type`, `checked_value` / `radio_options` / `choice_options`; điền bằng `pdf__tool_call {name: "form_fill", arguments: {doc, ...}}` → `pdf__doc_save {doc, path}`.
- **Nhánh B (Flat / Scan Bounding Boxes)**: (1) Xác định `label_bounding_box` và `entry_bounding_box` (checkbox chỉ bao ô `□`, không trùm chữ "Yes/No"); (2) **Bắt buộc** chạy `doc__pdf_check_bboxes {fields, page_width?, page_height?}` đến khi `status: "ok"` (0 lỗi lật hộp, tràn trang, giao cắt hoặc `height < font_size`); (3) Tra `pdf__tool_search {query: "annotation"}` và chèn text / `"X"` qua `pdf__tool_call` → `pdf__doc_save {doc, path}`.

## 4. Cổng Kiểm tra Bắt buộc (Mandatory QA Gate)
1. Gọi `file__inspect {path}` cho mọi tệp đầu ra (`.pdf`, `.dxf`, `.dwg`, `.md`/`.csv`) xác nhận tồn tại trong `<workspace>` và `size > 0`.
2. Với PDF đã sửa/điền form/OCR: đọc kiểm chứng bằng `pdf__text_extract {doc, format: "text"}` hoặc `form_fields` (kèm `pdf__render_preview` trang sửa khi model hỗ trợ vision), rồi `pdf__doc_close {doc}`.
