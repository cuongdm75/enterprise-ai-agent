---
name: docx
description: "Tạo, đọc, phân tích, chỉnh sửa và redline tài liệu Word (.docx, .dotx) bằng WordCraft MCP và bộ kiểm tra OOXML gốc. Kích hoạt khi xử lý báo cáo, hợp đồng, biên bản, thư, mẫu biểu hoặc tệp .docx."
allowed-tools: [word__*, doc__ooxml_validate, doc__ooxml_read_part, file__inspect, file__read_chunk]
argument-hint: "<đường dẫn .docx hoặc yêu cầu tạo tài liệu>"
tags: [docx, word, document, tai-lieu, hop-dong, redline, ooxml]
version: 2.0.0
enabled: true
source-origin: "ComposioHQ/awesome-claude-skills/document-skills (EAA-converted)"
---

# DOCX Creation, Editing & Redlining (WordCraft)

## 1. Decision Tree
- **Đọc / Phân tích `.docx`**: Dùng `file__inspect` để kiểm tra kích thước/loại tệp, `doc__ooxml_read_part {path}` để liệt kê hoặc đọc phần XML (`word/document.xml`, `word/comments.xml`, `word/header*.xml`), hoặc `word__open_document {path}` để thao tác qua WordCraft.
- **Tạo tài liệu mới**: `word__new_document` → xây dựng nội dung trực tiếp bằng `word__type_text`, `word__insert_table`, định dạng heading/style (hoặc `word__list_commands` + `word__execute` / `word__batch` cho lệnh nâng cao) → `word__save_document {path: "<workspace>/out.docx"}`.
- **Chỉnh sửa tài liệu có sẵn**: `word__open_document {path}` → sửa trực tiếp qua WordCraft MCP (giữ nguyên style/structure của mẫu gốc) → `word__save_document {path}`.
- **Redline / Tracked Changes & Comments**: Kiểm tra trước các run bị tách (`<w:r>`) qua `doc__ooxml_read_part`, thực hiện chỉnh sửa có theo dõi thay đổi qua lệnh WordCraft (`word__list_commands {query: "track"}` / `"comment"`) và xác minh bằng `doc__ooxml_validate {path, check_redlining: true}`.

## 2. Tiêu chuẩn Chiều sâu & Chất lượng Nội dung Báo cáo (Bắt buộc)
- **Tuyệt đối không viết sơ sài / khung rỗng**: Khi tạo báo cáo, phân tích, đề xuất hoặc tờ trình `.docx`, phải triển khai đầy đủ nội dung thực chất — không dừng ở vài gạch đầu dòng chung chung hay placeholder `[điền sau]`.
- **Cấu trúc chuẩn báo cáo chuyên nghiệp**:
  1. **Trang bìa / Tiêu đề & Thông tin tài liệu**: Tiêu đề chính, phụ đề, ngày lập, đơn vị/tác giả, phạm vi.
  2. **Tóm tắt điều hành (Executive Summary)**: Nêu rõ bối cảnh, 3–5 phát hiện/kết luận cốt lõi và khuyến nghị trọng tâm kèm số liệu.
  3. **Nội dung phân tích chi tiết (nhiều mục `Heading 1` / `Heading 2`)**: Mỗi mục có luận điểm rõ ràng, phân tích sâu, so sánh/đối chiếu và ít nhất 1 bảng tổng hợp dữ liệu (chỉ số, so sánh, rủi ro, lộ trình hoặc ngân sách) khi phù hợp.
  4. **Đánh giá rủi ro & Khuyến nghị hành động**: Bảng kế hoạch hành động gồm Hạng mục, Mức ưu tiên, Người/Đơn vị phụ trách, Thời hạn và KPI/Kết quả kỳ vọng.
- **Nhất quán dữ liệu**: Mọi con số, tên riêng, trích dẫn trong bảng và trong đoạn văn phải khớp nhau 100%.

## 3. Quy tắc Kỹ thuật & Định dạng Tài liệu
- **Khổ giấy & Lề**: Mặc định A4; khi cần US Letter dùng `12240 x 15840` DXA (`1440 DXA = 1 inch`). Chế độ ngang (Landscape) phải hoán đổi hướng trang hợp lệ.
- **Bảng biểu (Dual Widths & Shading)**: Thiết lập đồng bộ `columnWidths` cho bảng và độ rộng từng ô theo đơn vị DXA (tổng chiều rộng cột = chiều rộng bảng; tránh dùng phần trăm vì dễ lỗi khi mở lại). Dùng nền ô dạng `clear` với màu fill rõ ràng, không dùng `solid` (dễ render thành nền đen).
- **Danh sách & Ngắt dòng**: Tuyệt đối không chèn ký tự bullet thủ công (`•`) hay `\n` trong đoạn văn; dùng hệ thống numbering/bullet chuẩn và tách từng đoạn văn (`Paragraph`) riêng biệt.
- **Heading & Mục lục (TOC)**: Mỗi cấp heading (`Title`, `Heading 1`, `Heading 2`...) phải có font chữ, khoảng cách `before`/`after`, `keepNext` và `outlineLevel` đúng chuẩn để mục lục tự động nhận diện.
- **Đường kẻ & Tab căn phải**: Không dùng bảng 1 ô làm đường kẻ ngang (dùng border dưới của paragraph). Với dòng có dấu chấm dẫn (dot-leader) hoặc căn trái/phải cùng dòng, dùng Tab dừng căn phải (`PositionalTab`) thay vì gõ dấu `.` hoặc dấu cách thủ công.
- **Ngắt trang & Ảnh**: `PageBreak` phải nằm trong một đoạn văn riêng; ảnh chèn vào cần khai báo đúng định dạng (`png`, `jpg`, ...).

## 4. Kỷ luật Tracked Changes & Comments
- **Tracked Changes (`<w:ins>`, `<w:del>`)**: Mọi sửa đổi redline phải mang đủ `w:id`, `w:author`, `w:date`. Văn bản bị xóa bên trong `<w:del>` bắt buộc dùng `<w:delText>`, tuyệt đối không để `<w:t>` trong `<w:del>`.
- **Xóa đoạn văn**: Khi xóa cả đoạn, đặt `<w:del/>` đầu tiên trong `<w:pPr><w:rPr>` (đúng thứ tự schema) cùng `<w:del>` cho mọi run để khi Accept Changes đoạn văn biến mất sạch, không để lại dòng trống hay bullet rỗng.
- **Comments**: Đảm bảo cặp thẻ neo `<w:commentRangeStart w:id="..."/>`, `<w:commentRangeEnd w:id="..."/>` và `<w:commentReference w:id="..."/>` khớp ID với `word/comments.xml`.

## 5. Cổng Kiểm tra Bắt buộc (Mandatory QA Gate)
1. Luôn truyền `path` tường minh trong `<workspace>` khi gọi `word__save_document`. Nếu xuất `.md`, kiểm tra bằng `file__read_chunk` để đảm bảo có nội dung thật.
2. **Bắt buộc** chạy `doc__ooxml_validate {path, check_redlining: true|false}` trước khi hoàn tất:
   - Xác nhận ZIP hợp lệ, không có directory entry thừa (`*/`), đủ `[Content_Types].xml` và `word/document.xml`, XML/UTF-8 cân bằng thẻ, `.rels` trỏ đúng đích.
   - Nếu redline: kiểm tra `stats` (`insCount`, `delCount`, `tInsideDel`, `unmatchedCommentRanges` phải bằng `0`).
3. Nếu phát hiện lỗi trong `errors`/`warnings`, sửa lại tài liệu và chạy lại `doc__ooxml_validate` đến khi `valid: true`.
