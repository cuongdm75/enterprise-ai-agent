---
name: xlsx
description: "Tạo, chỉnh sửa, phân tích và kiểm toán bảng tính Excel (.xlsx, .xlsm, .csv, .tsv) với công thức động và chuẩn mô hình tài chính bằng GridCraft MCP và doc__xlsx_audit."
allowed-tools: [grid__*, doc__xlsx_audit, doc__ooxml_validate, doc__ooxml_read_part, file__inspect, file__read_chunk]
argument-hint: "<đường dẫn .xlsx/.csv hoặc yêu cầu lập bảng/mô hình tài chính>"
tags: [xlsx, excel, spreadsheet, bang-tinh, tai-chinh, gridcraft, formula]
version: 2.0.0
enabled: true
source-origin: "ComposioHQ/awesome-claude-skills/document-skills (EAA-converted)"
---

# XLSX Modeling, Formatting & Audit (GridCraft)

## 1. Quy trình GridCraft MCP & Ký hiệu A1
- **Tọa độ A1**: Dùng `"B2"`, `"A1:D10"`, `"Sheet2!A1:B3"`. Tên sheet có khoảng trắng **bắt buộc bọc nháy đơn** (`'Assumptions Inputs'!$B$5`), nếu không sẽ lỗi `#VALUE!`.
- **Vòng đời chuẩn**: `grid__new_workbook` (hoặc `grid__open_workbook {path}`) → `grid__write_range` / `grid__set_cell` / `grid__format_range` / `grid__create_table` / `grid__insert_chart` / `grid__sort_range` / `grid__filter` → `grid__evaluate_formula` / `grid__inspect_workbook` → `grid__save_workbook {path: "<workspace>/out.xlsx"}` (hoặc `.csv`, hoặc `grid__execute_command` `file.exportPdf`). Các lệnh nâng cao dùng `grid__list_commands` + `grid__execute_command`.
- **Công thức động**: Chuỗi bắt đầu bằng `=` trong `grid__write_range` / `grid__set_cell` là công thức động. **Tuyệt đối dùng công thức (`=SUM(B2:B9)`), không điền kết quả tính sẵn bằng tay**; bảng phải tự tính lại khi thay đổi đầu vào.

## 2. Chuẩn Mô hình Tài chính & Định dạng Số
Trừ khi người dùng yêu cầu khác hoặc tệp mẫu đang dùng quy ước riêng (khi sửa tệp có sẵn, **quy ước của tệp gốc luôn được ưu tiên tuyệt đối** — chỉ ghi vào các ô input đã đánh dấu và giữ nguyên toàn bộ công thức sẵn có):
- **Quy ước màu chữ & nền**:
  - **Xanh dương (`#0000FF`)**: Giá trị nhập cứng (hardcoded inputs) và biến số kịch bản.
  - **Đen (`#000000`)**: Công thức và liên kết trong cùng sheet.
  - **Xanh lá (`#008000`)**: Liên kết sang sheet khác (`='Assumptions'!$B$5`).
  - **Đỏ (`#FF0000`)**: Liên kết tới tệp/workbook ngoài.
  - **Nền vàng (`#FFFF00`)**: Các giả định trọng yếu hoặc ô chờ người dùng nhập.
- **Định dạng số (`number_format`) bắt buộc** (mỗi ô công thức mới đều phải gán `number_format` tường minh):
  - Tiền tệ: `$#,##0;($#,##0);"-"` (số âm trong ngoặc đơn, số 0 hiển thị `-`; ghi rõ đơn vị ở tiêu đề như `Revenue ($mm)`).
  - Phần trăm: `0.0%` và **lưu dưới dạng thập phân** (`0.15` → `15.0%`; tránh lưu `15` thành `1500.0%`).
  - Hệ số định giá: `0.0x`. Năm: lưu dạng text (`"2024"`, không để `2,024`).
- **Cấu trúc mô hình sạch**:
  - Mọi giả định đặt ở ô riêng có nhãn rõ ràng và tham chiếu bằng công thức (`=B5*(1+$B$6)`, không viết `=B5*1.05`), kèm chú thích nguồn dữ liệu (`Source: ...`) ở ô bên cạnh hoặc comment.
  - Giữ công thức đồng nhất theo từng hàng dự báo; luôn bọc bảo vệ mẫu số có thể bằng 0 (`IFERROR` / `IF(den=0, 0, ...)`).
  - Nếu tạo workbook mẫu để người dùng nhập liệu, kèm bảng chú giải ngắn và 1 dòng ví dụ mẫu; **không** thêm dòng ví dụ khi sửa tệp có sẵn.
  - Với ô gộp (merged cells), chỉ ghi vào ô neo trên-trái. Biểu đồ mới phải bật rõ tiêu đề, trục và tắt chồng chéo legend/title.

## 3. Tính tương thích Công thức
- **Ưu tiên hàm chuẩn Excel 2007+**: `SUMIFS`, `INDEX`/`MATCH`, `IFERROR`, `SUMPRODUCT`, `ROUND`, `COUNTIFS` (không cần tiền tố, chạy ổn định trên mọi công cụ).
- **CẤM dùng hàm spill hiện đại không tương thích**: Không dùng `XLOOKUP`, `XMATCH`, `SORT`, `FILTER`, `UNIQUE`, `SEQUENCE` (dễ lỗi `#NAME?` hoặc mất mảng spill khi mở trên phần mềm khác — hãy dùng `INDEX`/`MATCH` thay `XLOOKUP`).

## 4. Cổng Kiểm toán Bắt buộc (Mandatory Audit Gate)
1. Kiểm tra thử 2–3 công thức đầu bằng `grid__evaluate_formula` để chắc chắn đúng hàng/cột trước khi nhân rộng toàn bảng.
2. **Bắt buộc** chạy `doc__xlsx_audit {path}` sau khi lưu `.xlsx`:
   - Kiểm tra `status === "success"` và `totalErrors === 0` (không còn `#REF!`, `#DIV/0!`, `#VALUE!`, `#NAME?`, `#N/A`, `#NUM!`, `#NULL!`).
   - Rà `warnings` để đảm bảo không có hàm spill bị cấm (`XLOOKUP`/`FILTER`/`UNIQUE`/`SORT`), liên kết ngoài lỗi, hay công thức chưa có giá trị cache (`uncachedFormulas`).
3. Chạy `doc__ooxml_validate {path}` xác nhận cấu trúc ZIP/OOXML hoàn chỉnh trước khi báo cáo kết quả.
