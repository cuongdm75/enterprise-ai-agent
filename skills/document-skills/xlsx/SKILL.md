---
name: xlsx
description: "Tạo mới, chỉnh sửa, phân tích và kiểm toán bảng tính Excel (.xlsx, .xlsm, .csv, .tsv) chuẩn mô hình tài chính với công thức động không lỗi bằng doc__spec_to_xlsx, GridCraft MCP (grid__*) và doc__xlsx_audit."
allowed-tools: [doc__spec_to_xlsx, grid__*, doc__extract_text, doc__xlsx_audit, doc__ooxml_validate, doc__ooxml_read_part, file__write_text, file__inspect, file__list_dir, file__read_chunk]
argument-hint: "<đường dẫn .xlsx/.csv hoặc yêu cầu lập bảng/mô hình tài chính>"
tags: [xlsx, excel, spreadsheet, bang-tinh, tai-chinh, gridcraft, formula]
version: 2.3.0
enabled: true
source-origin: "ComposioHQ/awesome-claude-skills/document-skills (EAA-converted)"
---

# XLSX Financial Modeling & Audit (`doc__spec_to_xlsx` + GridCraft)

## 1. Công cụ & Vòng đời
- **Tạo mới `.xlsx` / `.csv` → `.xlsx` (Ưu tiên 1 — `doc__spec_to_xlsx`)**:
  - Gọi **`doc__spec_to_xlsx {output_path: "<workspace>/out.xlsx", spec: {title, table_style: "financial"|"navy", sheets: [{name, title?, columns: [{header, number_format?, width?}], rows: [...]}]}}`** (hoặc `spec_path` cho `.json`, `csv_path` cho `.csv`/`.tsv`).
  - Xuất 1 bước `.xlsx` đa sheet: số thực, ngày ISO `"2026-12-22"`, công thức `<f>` kèm `<v>` tính sẵn (`uncachedFormulas = 0`), header đậm tô nền, auto-fit cột, freeze panes, autofilter. *Tọa độ A1*: không banner → header hàng 1, `rows[0]` hàng 2; mỗi `title`/`subtitle` dịch bảng xuống 1 hàng.
- **Sửa `.xlsx` sẵn có / Biểu đồ (`grid__*`)**: `grid__open_workbook {path}` → giữ nguyên quy ước & công thức gốc (chỉ ghi ô input chỉ định, không thêm dòng ví dụ vào tệp sẵn có) → biểu đồ đủ tiêu đề, legend không đè plot, đủ trục X/Y → **lưu sớm** `grid__save_workbook {path: "<workspace>/out.xlsx"}`.
- **Đọc**: `doc__extract_text {path}` (**CẤM** `file__read_chunk` trên `.xlsx`) hoặc `grid__read_range {range, sheet?, formulas?: true}`.

## 2. Chuẩn Mô hình Tài chính & Định dạng (Anthropic Rules)
- **Đặc tả & Font**: Giữ đúng tên tab, tiêu đề cột, công thức yêu cầu; font `Arial` / `Times New Roman`.
- **Công thức động, CẤM số tính tay**: Ghi `"=SUM(B2:B9)"`, `"=B5*(1+$B$6)"`, `"=IF(B5=0, 0, C5/B5)"` nhất quán mọi kỳ.
- **Giả định & Nguồn (`Source:`)**: Tách ô giả định kèm `Source: BCTC FY2025, tr.45` (hoặc `Source: Đề bài`). Mẫu trống tạo mới cần chú giải ô nhập + 1 dòng ví dụ thực tế.
- **Mã màu (`table_style: "financial"` / `role`)**: Xanh dương `#0000FF` (`input`) · Đen `#000000` (`formula`) · Xanh lá `#008000` (`cross_sheet`, `='Giả định'!$B$5`) · Đỏ `#FF0000` (`external`) · Vàng `#FFF2CC`/`#FFFF00` (`assumption`).
- **`number_format`**: Tiền tệ `"currency"` (`$#,##0;($#,##0);"-"`) / `"vnd"` (`#,##0" ₫"`, nêu đơn vị ở header); Phần trăm `"percent"` (`0.0%`, **lưu thập phân** `0.15`); Hệ số `"multiple"` (`0.0"x"`); Số `"integer"`/`"decimal"`; Năm chuỗi `"2026"`; Ngày `"date"` (`yyyy-mm-dd`). **CẤM** placeholder (`[Giá]`, `<<...>>`, `chưa có dữ liệu`, `DD/MM/YYYY`, `TODO`).

## 3. Công thức & Chống Lỗi GridCraft
- **Excel 2007+**: Dùng `SUMIFS`, `COUNTIFS`, `AVERAGEIFS`, `INDEX`/`MATCH`, `IF`, `IFERROR`, `SUMPRODUCT`, `ROUND`, `NPV`, `IRR`, `PMT`. **CẤM** hàm spill (`XLOOKUP`, `XMATCH`, `SORT`, `SORTBY`, `FILTER`, `UNIQUE`, `SEQUENCE` — dùng `INDEX`/`MATCH`). Nháy đơn tên sheet có dấu cách: `='Giả định & Đầu vào'!$B$5`. Chỉ ghi ô trên-trái vùng `merges`.
- **`grid__*`**: `grid__write_range` **KHÔNG có `"sheet"`** (dùng `"'Sheet 1'!A1:F20"`), `values` 2D nguyên thủy (cấm 3D), cấm `–`/`’` sau `=` (`parse: false` cho chữ đầu `=`/`+`/`-`). **CẤM** `doc: 0` / `doc: null`. Lệnh thật: `home.insertSheet {name}`, `sheet.rename`, `sheet.activate`, `home.deleteSheet`, `home.numberFormat`, `home.autofitColumnWidth`, `insert.chart`, `file.saveAs` (**CẤM** `workbook.new`, `sheet.insert`, `insert.sheet`, `sheet.delete`, `sheet.list`, `commands.list`; `grid__list_commands <= 1` lần).

## 4. Cổng Kiểm toán 3 Bước (0 Lỗi Công thức)
> Gọi trực tiếp `doc__xlsx_audit`, `doc__ooxml_validate`, `doc__extract_text` (**CẤM** đặt trong `grid__execute_command`).
1. `file__inspect {path}` (`size_bytes > 0`); thử 2–3 công thức qua `grid__evaluate_formula` khi dùng `grid__*`.
2. **`doc__xlsx_audit {path}`**: `status === "success"`, `totalErrors === 0`, `uncachedFormulas === 0`, `emptySheets === 0`, `numbersStoredAsText === 0`, `unresolvedPlaceholders === 0`.
3. **`doc__ooxml_validate {path}`** (`valid: true`) + **`doc__extract_text {path, max_chars: 6000}`** đối chiếu các sheet và `GRAND TOTAL`.
