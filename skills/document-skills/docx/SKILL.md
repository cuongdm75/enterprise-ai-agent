---
name: docx
description: "Tạo, đọc, phân tích, chỉnh sửa và redline tài liệu Word (.docx, .dotx) bằng WordCraft MCP và bộ kiểm tra nội dung/OOXML gốc. Kích hoạt khi xử lý báo cáo, hợp đồng, biên bản, thư, mẫu biểu hoặc tệp .docx."
allowed-tools: [word__*, doc__extract_text, doc__ooxml_validate, doc__ooxml_read_part, file__inspect, file__list_dir, file__read_chunk]
argument-hint: "<đường dẫn .docx hoặc yêu cầu tạo tài liệu>"
tags: [docx, word, document, tai-lieu, hop-dong, redline, ooxml]
version: 2.1.0
enabled: true
source-origin: "ComposioHQ/awesome-claude-skills/document-skills (EAA-converted)"
---

# DOCX Creation, Editing & Redlining (WordCraft)

## 1. Vòng đời, Tham số Chuẩn & Lưu Sớm (Save-Early)
- **Đọc `.docx`**: `file__inspect` xem kích thước, **`doc__extract_text {path}`** đọc văn bản + bảng (**CẤM** `file__read_chunk` trên `.docx`), `doc__ooxml_read_part {path, part?}` đọc XML (`word/document.xml`, `word/header*.xml`, `word/footer*.xml`, `word/comments.xml`), hoặc `word__open_document {path}`.
- **Tạo mới & Lưu sớm**: `word__new_document` với `{}` hoặc `{"template": "blank"}` (**CẤM** `template: null`) → lấy số nguyên `id`, truyền `doc: <id>` cho mọi lệnh sau (**CẤM** `doc: null`). Ngay sau tiêu đề + mục đầu, gọi `word__save_document {doc, path: "<workspace>/out.docx"}` chốt tệp trước khi nén ngữ cảnh (`Context compacted`), rồi lưu lại sau mỗi chương.
- **Sửa / Rework**: Mở tệp sẵn có qua `word__open_document {path}` — **CẤM** `word__new_document` ghi đè khung rỗng lên dữ liệu cũ.
- **Tra cứu & Lệnh cấm**: `word__list_commands` `<= 2` lần; bỏ `keepGoing` trong `word__batch`. **CẤM** nhét `word__save_document`, `file.saveDocument`, `word.saveDocument`, `view.header`, `header.set`, `footer.set` vào `word__batch`/`word__execute` — luôn lưu bằng `word__save_document {doc, path}`.

## 2. Chiều sâu & Chất lượng Báo cáo (Bắt buộc)
- **Cấm khung rỗng / placeholder**: Đưa đủ số liệu và phân tích thực chất từ nguồn nghiên cứu / tệp `.md`/`.csv`. Cấm để `chưa có dữ liệu công bố`, `[Giá]`, `[điền sau]`, `<<...>>`, `DD/MM/YYYY`, `TODO`, `...`.
- **Cấu trúc**: (1) Tiêu đề & metadata; (2) Tóm tắt điều hành (3–5 kết luận + số liệu); (3) Các chương phân tích (`Heading 1`/`Heading 2`) kèm bảng số liệu; (4) Rủi ro & Bảng hành động (Hạng mục, Ưu tiên, Phụ trách, Hạn, KPI). Số liệu văn bản và bảng khớp 100%.

## 3. Quy tắc Kỹ thuật WordCraft
- **Thoát bảng sau `word__insert_table` (Bắt buộc)**: Điền bảng xong, con trỏ vẫn ở ô cuối. **Bắt buộc** gọi `caret.docEnd` + `text.newParagraph` qua `word__batch`/`word__execute` trước `Heading` hay đoạn văn kế tiếp để các chương sau không bị nhốt vào ô bảng!
- **Header / Footer**: Dùng `insert.header {text}` (hoặc `insert.createHeader` → gõ chữ → `insert.closeHeader` về `body`) và `insert.pageNumber {position: "bottom", align: "center", format: "x of y"}` / `insert.footer {text}`.
- **Định dạng**: Khổ A4 (US Letter: `12240 x 15840` DXA, `1440 DXA = 1 inch`). Đồng bộ `columnWidths` theo DXA, nền ô `clear` (cấm `solid` đen). **CẤM** gõ `•`, `- ` thủ công hay nhồi `\n` nhiều dòng vào 1 đoạn / 1 ô bảng; tách `Paragraph` riêng với bullet/numbering chuẩn. `Heading 1/2` có `keepNext` + `outlineLevel`; kẻ ngang bằng bottom border; căn trái-phải bằng `PositionalTab`; `PageBreak` ở đoạn riêng.

## 4. Tracked Changes & Comments
- `<w:ins>` / `<w:del>` đủ `w:id`, `w:author`, `w:date`; trong `<w:del>` dùng `<w:delText>` (cấm `<w:t>`). Xóa cả đoạn: đặt `<w:del/>` đầu `<w:pPr><w:rPr>`. `commentRangeStart` / `commentRangeEnd` / `commentReference` khớp ID với `word/comments.xml`.

## 5. Cổng Kiểm tra Bắt buộc 2 Tầng (OOXML + Nội dung Thực)
1. `file__inspect {path}` xác nhận tệp trong `<workspace>` có `size > 0` (`.md` đọc bằng `file__read_chunk`).
2. **Tầng 1 — Cấu trúc (`doc__ooxml_validate {path, check_redlining: true|false}`)**: Đạt `valid: true` (0 lỗi ZIP/XML/`.rels`; redline: `tInsideDel = 0`, `unmatchedCommentRanges = 0`). *`valid: true` chưa chứng minh đủ nội dung!*
3. **Tầng 2 — Nội dung (`doc__extract_text {path}`)**: **Bắt buộc** đọc lại `.docx` sau lưu (và `doc__ooxml_read_part` cho `word/header1.xml`, `word/footer1.xml` khi có header/footer) xác nhận: (a) đủ chương mục, bảng số liệu khớp nguồn (không phải khung < 1.500 ký tự), (b) **0 placeholder** (`chưa có dữ liệu`, `[Giá]`, `<<`, `TODO`), (c) `Heading` nằm ngoài bảng. Nếu lỗi, mở qua `word__open_document {path}`, sửa, lưu và kiểm tra lại đủ 2 tầng.
