---
name: docx
description: "Tạo, đọc, phân tích, chỉnh sửa và redline tài liệu Word (.docx, .dotx) bằng WordCraft MCP và bộ kiểm tra nội dung/OOXML gốc. Kích hoạt khi xử lý báo cáo, hợp đồng, biên bản, thư, mẫu biểu hoặc tệp .docx."
allowed-tools: [doc__markdown_to_docx, file__write_text, word__*, doc__extract_text, doc__ooxml_validate, doc__ooxml_read_part, file__inspect, file__list_dir, file__read_chunk]
argument-hint: "<đường dẫn .docx hoặc yêu cầu tạo tài liệu>"
tags: [docx, word, document, tai-lieu, hop-dong, redline, ooxml]
version: 2.3.0
enabled: true
source-origin: "ComposioHQ/awesome-claude-skills/document-skills (EAA-converted)"
---

# DOCX Creation, Editing & Redlining (WordCraft)

## 1. Vòng đời & Lựa chọn Công cụ (Bắt buộc)
- **Tạo mới báo cáo / tài liệu `.docx` (Ưu tiên số 1 — Markdown → `doc__markdown_to_docx`)**:
  1. Soạn đầy đủ nội dung theo chuẩn Markdown phân cấp nghiêm ngặt (Mục 2).
  2. Gọi **`doc__markdown_to_docx {markdown (hoặc markdown_path), output_path: "<workspace>/ten_file.docx", title, header_text, footer_page_numbers: true, template_path?}`** để xuất 1 bước ra OOXML `.docx` chuẩn (font Times New Roman 13pt, A4, Heading màu có đường kẻ nhấn, căn đều hai bên, bảng có header tô nền & cột số căn phải, header chạy từ trang 2, footer `Trang X / Y`). Nếu không thấy `doc__markdown_to_docx`, có thể ghi trực tiếp bằng `file__write_text {path: "<workspace>/ten_file.docx", content: "<markdown>"}` (tự động chuyển sang OOXML).
- **Chỉnh sửa `.docx` sẵn có / Chèn ảnh / Tracked Changes / Comments**: Mở tệp bằng `word__open_document {path}` → sửa qua `word__batch`/`word__execute` → lưu bằng `word__save_document {doc, path: "<workspace>/out.docx"}`. **CẤM** `word__new_document` ghi đè khung rỗng lên dữ liệu cũ; **CẤM** `template: null` / `doc: null`; giữ số nguyên `id`; `word__list_commands` `<= 2` lần; bỏ `keepGoing`; **CẤM** đưa `word__save_document`, `file.saveDocument`, `word.saveDocument`, `view.header`, `header.set`, `footer.set` vào `word__batch`/`word__execute`.
- **Đọc `.docx`**: `file__inspect` xem kích thước, **`doc__extract_text {path}`** đọc văn bản + bảng (**CẤM** `file__read_chunk` trên `.docx`), `doc__ooxml_read_part {path, part?}` đọc XML (`word/document.xml`, `word/header*.xml`, `word/footer*.xml`, `word/comments.xml`).

## 2. Cấu trúc Markdown & Chiều sâu Báo cáo (Bắt buộc)
- **Phân cấp tiêu đề chuẩn**: Bắt đầu bằng **1 dòng `# TIÊU ĐỀ CHÍNH`**, tiếp theo là dòng metadata (`**Ngày lập:** ... | **Đơn vị:** ...`), sau đó dùng **`## 1. Tóm tắt điều hành`**, **`## 2. ...`**, **`### 2.1 ...`**. **CẤM** viết tiêu đề đánh số trần (`1. Tổng quan`) thiếu `##`.
- **Trình bày trực quan**:
  - **Tóm tắt điều hành**: 3–5 gạch đầu dòng có số liệu định lượng cụ thể.
  - **Bảng GFM chuẩn**: `| Cột 1 | Số liệu | Nguồn |` với dòng căn lề (`| :--- | ---: | :--- |` để căn phải cột số).
  - **Hộp nhận định**: dùng blockquote `> **Nhận định:** ...` hoặc `> **Lưu ý:** ...`.
  - **Mục kết**: `## Rủi ro & Kế hoạch hành động` kèm bảng `Hạng mục | Ưu tiên | Phụ trách | Hạn | KPI`.
- **Cấm khung rỗng / dữ liệu mẫu / placeholder**: Đưa đủ số liệu và phân tích thực chất từ nguồn nghiên cứu / `.md`/`.csv`. Cấm để `Dữ liệu mẫu`, `Vui lòng cập nhật`, `chưa có dữ liệu công bố`, `[Giá]`, `[điền sau]`, `<<...>>`, `DD/MM/YYYY`, `TODO`, `...`. Số liệu văn bản và bảng khớp 100%.

## 3. Quy tắc Kỹ thuật WordCraft
- **Thoát bảng sau `word__insert_table` (Bắt buộc)**: Điền bảng xong, con trỏ vẫn ở ô cuối. **Bắt buộc** gọi `caret.docEnd` + `text.newParagraph` qua `word__batch`/`word__execute` trước `Heading`/đoạn văn mới để các chương sau không bị nhốt vào ô bảng!
- **Header / Footer**: Dùng `insert.header {text}` (hoặc `insert.createHeader` → gõ chữ → `insert.closeHeader` về `body`) và `insert.pageNumber {position: "bottom", align: "center", format: "x of y"}` / `insert.footer {text}`.
- **Định dạng**: Mặc định khổ A4 (`11906 x 16838` DXA); khi cần US Letter mới dùng `12240 x 15840` DXA (`1440 DXA = 1 inch`). Đồng bộ `columnWidths` theo DXA, nền ô `clear` (cấm `solid` đen). **CẤM** gõ `•`, `- ` thủ công hay nhồi `\n` nhiều dòng vào 1 đoạn / 1 ô bảng; tách `Paragraph` riêng với bullet/numbering chuẩn. `Heading 1/2` có `keepNext` + `outlineLevel`; kẻ ngang bằng bottom border; căn trái-phải bằng `PositionalTab`; `PageBreak` ở đoạn riêng.

## 4. Tracked Changes & Comments
- `<w:ins>` / `<w:del>` đủ `w:id`, `w:author`, `w:date`; trong `<w:del>` dùng `<w:delText>` (cấm `<w:t>`). Xóa cả đoạn: đặt `<w:del/>` đầu `<w:pPr><w:rPr>`. `commentRangeStart` / `commentRangeEnd` / `commentReference` khớp ID với `word/comments.xml`.

## 5. Cổng Kiểm tra Bắt buộc 2 Tầng (OOXML + Nội dung Thực)
1. `file__inspect {path}` xác nhận tệp trong `<workspace>` có `size > 0` (`.md` đọc qua `file__read_chunk`).
2. **Tầng 1 — Cấu trúc (`doc__ooxml_validate {path, check_redlining: true|false}`)**: Đạt `valid: true` (0 lỗi ZIP/XML/`.rels`; redline: `tInsideDel = 0`, `unmatchedCommentRanges = 0`). *`valid: true` chưa chứng minh đủ nội dung!*
3. **Tầng 2 — Nội dung (`doc__extract_text {path}`)**: **Bắt buộc** đọc lại `.docx` sau lưu (và `doc__ooxml_read_part` `word/header1.xml`, `word/footer1.xml` khi có header/footer) xác nhận: (a) đủ chương mục, bảng số liệu khớp nguồn (không phải khung < 1.500 ký tự), (b) **0 placeholder** (`chưa có dữ liệu`, `[Giá]`, `<<`, `TODO`), (c) `Heading` ngoài bảng. Nếu lỗi, mở qua `word__open_document {path}`, sửa, lưu và kiểm tra lại đủ 2 tầng.
