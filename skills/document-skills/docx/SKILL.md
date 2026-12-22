---
name: docx
description: "Tạo, đọc, điền mẫu, chỉnh sửa và redline tài liệu Word (.docx, .dotx) bằng trình dựng OOXML `doc__markdown_to_docx`, WordCraft MCP và cổng kiểm tra 2 tầng. Kích hoạt khi xử lý báo cáo, hợp đồng, biên bản, tờ trình, thư, mẫu biểu hoặc tệp .docx."
allowed-tools: [doc__markdown_to_docx, file__write_text, word__*, doc__extract_text, doc__ooxml_validate, doc__ooxml_read_part, file__inspect, file__list_dir, file__read_chunk, scratch__read_chunk]
argument-hint: "<đường dẫn .docx/.dotx hoặc yêu cầu soạn tài liệu>"
tags: [docx, dotx, word, wordcraft, document, bao-cao, tai-lieu, hop-dong, bien-ban, to-trinh, redline, ooxml]
version: 2.3.0
enabled: true
source-origin: "ComposioHQ/awesome-claude-skills/document-skills (EAA-native v2.3.0)"
---

# DOCX Creation, Template Fill, Open-and-Polish & Redlining

## 1. Cây Quyết định Công cụ (Cấm Python / npm `docx-js` / `pandoc`)
1. **Tạo mới `.docx` (Mặc định số 1 — `doc__markdown_to_docx`)**:
   - Soạn Markdown phân cấp (Mục 2) đủ số liệu thật, xuất **1 bước**:
     `doc__markdown_to_docx {markdown|markdown_path, output_path:"<workspace>/out.docx", title?, subtitle?, header_text?, footer_text?, toc?:"auto"|true, page_size?:"A4"|"Letter", orientation?:"portrait"|"landscape", template_path?, placeholders?}`
   - Xuất OOXML: Times New Roman 13pt (`vi-VN`), A4 (`11906×16838` DXA), `Heading 1..6` (`keepNext`+`outlineLvl`), `<w:numPr>` (danh sách số mới tự reset về `1.`), bảng dual-DXA (header navy, cột số căn phải, `Tổng cộng` đậm), `<w:hyperlink>`, **`MỤC LỤC`** khi dài/`[TOC]` (số trang TOC dựng sẵn là ước lượng, tự cập nhật qua `updateFields` — cấm trích dẫn làm số trang xác thực), header trang 2+ & footer `Trang X / Y` mọi trang.
2. **Điền mẫu `.docx`/`.dotx`**:
   - **Placeholder**: `doc__markdown_to_docx {template_path, template_mode:"fill", placeholders:{"KEY":"..."}, output_path:"<workspace>/out.docx"}` (gộp `<w:r>`, thay `{{KEY}}`/`<<KEY>>`/`${KEY}`/`[KEY]` ở body/bảng/header/footer).
   - **Mượn style**: `template_path` + `markdown` (`template_mode:"style"`).
3. **WordCraft "Open-and-Polish" (Sửa `.docx`, ảnh/chart, Redline, PDF/PNG)**:
   - Mở `word__open_document {path}` (hoặc dựng `doc__markdown_to_docx` rồi mở). **CẤM** `word__new_document` đè tệp rework.
   - **Save-Early**: `word__save_document {doc, path:"<workspace>/out.docx"}` ngay đầu & sau mỗi `word__batch`.
   - **Tham số**: `doc` nguyên (cấm path/`null`/`keepGoing`); `word__list_commands <= 1`; **CẤM** đưa `word__save_document`, `file.saveDocument`, `word.saveDocument`, `view.header`, `header.set`, `footer.set` vào `word__batch`/`word__execute`.
4. **Đọc `.docx`**: `file__inspect`, **`doc__extract_text {path}`** (**CẤM** `file__read_chunk`), `doc__ooxml_read_part {path, part?}`.

## 2. Cấu trúc Nội dung & Cấm Placeholder
- **Phân cấp**: `# TIÊU ĐỀ`, metadata (`**Ngày lập:** ...` / `subtitle`), `## 1. Tóm tắt điều hành` (3–5 ý định lượng), `## 2. ...`, `### 2.1 ...` (cấm tiêu đề số trần thiếu `##`), `> **Nhận định:** ...`, bảng GFM (`| :--- | ---: |`), `## Rủi ro & Kế hoạch hành động` (`Hạng mục | Ưu tiên | Phụ trách | Hạn | KPI`).
- **Cấm placeholder**: `[Giá]`, `[Lãi suất]`, `[điền sau]`, `DD/MM/YYYY`, `chưa có dữ liệu công bố`, `Dữ liệu mẫu`, `Vui lòng cập nhật`, `<<...>>`, `{{...}}`, `${...}`, `TODO`. Số liệu chữ & bảng khớp 100%.

## 3. Chuẩn OOXML & Lệnh WordCraft 0.21.0
- **Thoát bảng**: Sau `word__insert_table`/`insert.table`, gọi `caret.docEnd {}` + `text.newParagraph {}` để tránh nhốt mục sau vào ô.
- **OOXML**: Bảng khớp `tblW`/`gridCol`/`tcW` (DXA), nền `clear` (cấm `solid`); `<w:numPr>` (cấm gõ `•`, `- `, `\n`); kẻ ngang bottom border; căn phải `para.tabs` dot-leader; `insert.pageBreak {}` đoạn riêng.
- **Lệnh**: `insert.header {text}`, `insert.footer {text}`, `insert.pageNumber {position:"bottom", align:"right", format:"x of y"}` (`insert.createHeader`→`insert.closeHeader {}`); `references.toc {levels:3, title:"MỤC LỤC"}`, `references.updateFields {all:true}`; `edit.replaceAll {text, with}`; `insert.picture {path}`, `insert.chart {type, data}`, `file.exportPdf {path}`, `file.exportPng {path, page:1}`.
- **Redline**: `file.setAuthor {name}`+`review.trackChanges {value:true}`, `review.compare {path}`, `select.text {text}`→`review.newComment {text}`. XML: `<w:ins>`/`<w:del>` đủ `w:id`/`w:author`/`w:date`; `<w:del>` dùng `<w:delText>` (cấm `<w:t>`); xóa đoạn đặt `<w:del/>` đầu `<w:pPr><w:rPr>`; `commentRangeStart`/`End`/`Reference` khớp `word/comments.xml`.

## 4. Cổng Kiểm tra 2 Tầng (Bắt buộc)
1. **Tầng 1**: `doc__ooxml_validate {path, check_redlining}` → `valid:true`, `errors:[]`, `warnings:[]`.
2. **Tầng 2**: `doc__extract_text {path}` (+ `doc__ooxml_read_part` header/footer) kiểm đủ mục, số liệu thật, **0 placeholder**, `Heading` ngoài bảng.
