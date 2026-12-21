---
name: xlsx
description: "Tạo, chỉnh sửa, phân tích và kiểm toán bảng tính Excel (.xlsx, .xlsm, .csv, .tsv) với công thức động và chuẩn mô hình tài chính bằng GridCraft MCP và doc__xlsx_audit."
allowed-tools: [grid__*, doc__extract_text, doc__xlsx_audit, doc__ooxml_validate, doc__ooxml_read_part, file__inspect, file__list_dir, file__read_chunk]
argument-hint: "<đường dẫn .xlsx/.csv hoặc yêu cầu lập bảng/mô hình tài chính>"
tags: [xlsx, excel, spreadsheet, bang-tinh, tai-chinh, gridcraft, formula]
version: 2.1.0
enabled: true
source-origin: "ComposioHQ/awesome-claude-skills/document-skills (EAA-converted)"
---

# XLSX Modeling, Formatting & Audit (GridCraft)

## 1. Tham số GridCraft, Ký hiệu A1 & Kỷ luật Lưu Sớm (Save-Early)
- **`grid__write_range` KHÔNG có tham số `"sheet"`**: Schema chỉ nhận `{range, values, doc?, parse?}` — truyền khóa `"sheet"` sẽ lỗi (`'sheet' was unexpected`). Muốn ghi vào sheet cụ thể, bắt buộc gộp tên sheet vào `range` theo chuẩn A1: `"Summary!A1:E12"` hoặc `"'Assumptions Inputs'!A1:D20"` (tên có khoảng trắng/ký tự đặc biệt **phải bọc nháy đơn**). Ngược lại, `grid__read_range` có hỗ trợ `sheet`.
- **Kiểu `values` & Công thức động**: `values` là mảng 2 chiều chứa **giá trị nguyên thủy** (`string | number | boolean | null` — cấm lồng mảng con vào ô). Chuỗi bắt đầu bằng `=` là công thức động (`=SUM(B2:B9)` — **luôn dùng công thức, không điền số tính tay**). Không đặt dấu gạch ngang dài (`–`), ngoặc cong (`’`, `“”`) hay câu mô tả sau dấu `=`; với văn bản thuần bắt đầu bằng `=`, `+`, `-`, truyền `parse: false`.
- **Quản lý Sheet & ID Workbook**: Dùng đúng `doc` ID từ `grid__new_workbook` / `grid__open_workbook {path}` (hoặc bỏ trống `doc` cho workbook đang mở — **CẤM đoán `doc: 0`**). Lệnh sheet thật trong `grid__execute_command`: `home.insertSheet {name}`, `sheet.rename {sheet?, name}`, `sheet.activate {sheet}`, `home.deleteSheet {sheet?}` (**CẤM đoán** `sheet.insert`, `insert.sheet`, `workbook.new`, `sheet.list`). Gọi `grid__list_commands <= 2` lần.
- **Lưu sớm & Đường dẫn**: Gọi `grid__save_workbook {path: "<workspace>/out.xlsx"}` (hoặc `.csv`) ngay sau khi dựng cấu trúc sheet và sau mỗi bảng chính; ghi trực tiếp vào `<workspace>/` (không ghi vào thư mục con `outputs/` chưa tồn tại gây `os error 3`).

## 2. Chuẩn Mô hình Tài chính & Định dạng Số
Khi sửa tệp có sẵn, **ưu tiên tuyệt đối quy ước gốc của tệp** (chỉ ghi ô input được phép, bảo toàn công thức gốc). Với mô hình mới:
- **Mã màu**: Xanh dương `#0000FF` (input cứng/kịch bản), Đen `#000000` (công thức cùng sheet), Xanh lá `#008000` (liên kết chéo sheet `='Inputs'!$B$5`), Đỏ `#FF0000` (liên kết ngoài), Nền vàng `#FFFF00` (giả định trọng yếu).
- **`number_format` bắt buộc**: Tiền tệ `$#,##0;($#,##0);"-"` (ghi rõ đơn vị ở tiêu đề); Phần trăm `0.0%` (**lưu thập phân** `0.15` → `15.0%`); Hệ số `0.0x`; Năm dạng chuỗi `"2026"`.
- **Cấu trúc sạch**: Tách riêng ô giả định kèm `Source:` và tham chiếu bằng công thức (`=B5*(1+$B$6)`); giữ công thức đồng nhất theo hàng; bọc bảo vệ mẫu số 0 (`IFERROR` / `IF(den=0, 0, ...)`); chỉ ghi ô trên-trái của vùng merge; biểu đồ bật đủ tiêu đề và trục.

## 3. Tính tương thích Công thức
- **Dùng hàm chuẩn Excel 2007+**: `SUMIFS`, `INDEX`/`MATCH`, `IFERROR`, `SUMPRODUCT`, `ROUND`, `COUNTIFS`.
- **CẤM hàm spill hiện đại**: Không dùng `XLOOKUP`, `XMATCH`, `SORT`, `FILTER`, `UNIQUE`, `SEQUENCE` (dễ lỗi `#NAME?` — dùng `INDEX`/`MATCH` thay `XLOOKUP`).

## 4. Cổng Kiểm toán Bắt buộc 3 Bước (Top-Level EAA Tools)
> **Phân biệt rõ**: `doc__xlsx_audit`, `doc__ooxml_validate`, `doc__extract_text` là **native tool cấp cao của EAA** — gọi trực tiếp, **CẤM** truyền `"doc__xlsx_audit"` làm `command` trong `grid__execute_command`!
1. Thử 2–3 công thức đầu qua `grid__evaluate_formula`; lưu bằng `grid__save_workbook {path}` và xác nhận tệp khác rỗng qua `file__inspect {path}`.
2. **Bắt buộc** chạy `doc__xlsx_audit {path}`: đạt `status === "success"`, `totalErrors === 0` (0 lỗi `#REF!`, `#DIV/0!`, `#VALUE!`, `#NAME?`, `#N/A`, `#NUM!`, `#NULL!`), `uncachedFormulas === 0`, 0 hàm spill bị cấm.
3. Chạy `doc__ooxml_validate {path}` (`valid: true`) và đọc kiểm chứng bằng `doc__extract_text {path, max_chars: 4000}` (hoặc `grid__read_range` dòng tổng) để xác nhận đủ các sheet, dữ liệu chi tiết và `GRAND TOTAL` thực tế trên đĩa.
