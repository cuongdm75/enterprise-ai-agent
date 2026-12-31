---
name: cad-drafting-cd-standards
description: "Chuẩn dựng/biên tập bản vẽ kiến trúc 2D trên CADCraft 0.22.1 (Model Space 1:1 metric vs Paper Space/Viewports, Layer ByLayer, Block/Xref không explode, dim chuỗi & annotative, draw order, purge/audit) và tổ chức, kiểm tra chéo hồ sơ bản vẽ thi công (BVTC: Mặt bằng ↔ Mặt đứng ↔ Mặt cắt ↔ Bảng thống kê cửa/phòng)."
allowed-tools: [doc__floorplan_to_dxf, doc__dxf_qto, doc__spec_to_xlsx, doc__markdown_to_docx, cad__new_drawing, cad__open, cad__inspect_drawing, cad__query_entities, cad__find_text, cad__execute, cad__command_line, cad__render, cad__save, ask_user_clarification, file__inspect, file__read_chunk, file__write_text]
argument-hint: "<tệp .dxf/.dwg hoặc yêu cầu chuẩn hóa bản vẽ 2D / hồ sơ bản vẽ thi công>"
tags: [cad, cadcraft, autocad, drafting, construction-documents, bvtc, layout, viewport, paper-space, layer, block, xref, dimension, schedule, mat-dung, mat-cat, ho-so-thi-cong]
version: "1.0.0"
enabled: true
source-origin: "Adapted from skilldb.dev/skills/architecture-cad-skills (autocad-fundamentals, construction-documents) for CADCraft 0.22.1"
---

# CADCraft 2D Drafting & Construction Documents (BVTC) Standards

> Adapted from `skilldb.dev/skills/architecture-cad-skills` (`autocad-fundamentals`, `construction-documents`) for CADCraft 0.22.1 and TCVN 5671 / ISO 128 workflows.

## 1. Ranh giới với Deterministic Builders & `cad-audit-discipline`

- **Ưu tiên builder xác định**: Khi thiết kế mới mặt bằng nhà kèm mặt đứng, mặt cắt và bảng thống kê, gọi `doc__floorplan_to_dxf` (mặc định `include_cd_views: true`) trước. **KHÔNG** gọi `cad__save` ghi đè tệp ASCII `.dxf` sinh ra từ builder và **KHÔNG** chạy vòng lặp `cad__script` sau dựng.
- **Phạm vi skill này**: Dùng `cad-drafting-cd-standards` khi biên tập, chuẩn hóa layer/layout/viewport, dọn tệp DWG/DXF ngoài hoặc rà soát tính đầy đủ của bộ hồ sơ BVTC qua `cad__*`. (`cad-audit-discipline` vẫn phụ trách đối soát QTO/MEP, đánh số mạch điện và IFC PDF.)

## 2. Kỷ luật dựng bản vẽ 2D trên CADCraft 0.22.1 (Metric `mm`)

- **Tỷ lệ 1:1 & đơn vị metric**: Luôn tạo bản vẽ mới bằng `cad__new_drawing {metric: true}` (`$INSUNITS = 4`, `mm`). Vẽ toàn bộ hình học 1:1 trong Model Space; **tuyệt đối không** thu phóng hình học để vừa khung giấy.
- **Paper Space & Viewport đa tỷ lệ**: Trình bày bản in trong Paper Space qua `layout.new`, `layout.set`, `mview`, `viewport.set`, `vplayer` (đóng băng layer theo từng viewport), `mspace`/`pspace`.
- **Quản trị Layer (`ByLayer`)**: Gán màu, kiểu nét và bề dày nét theo `ByLayer` (không vẽ hình học chính lên layer `0`). Dùng `layfrz` thay cho `layoff`; lưu/khôi phục trạng thái hiển thị bằng `layerstate.save`/`layerstate.restore`. Tiền tố chuẩn: `A-GRID`, `A-ELEV`, `A-SECT`, `A-ANNO-SYMB`, `A-SCHED`, `A-TITLE`, `T{n}-WALL-EXT/INT`, `T{n}-DOOR`, `T{n}-WINDOW`, `T{n}-DIM`.
- **Block & Xref**: Tạo block cho đối tượng lặp lại (`block`/`insert`/`wblock`/`blocks.dynamic`); tham chiếu bản vẽ bộ môn khác bằng `xref`/`xclip` (chế độ *overlay*). **CẤM `explode`** block và dimension vì làm mất tính tham số/liên kết.
- **Kích thước & Chú thích**: Cấu hình `dimstyle` trước khi ghi kích thước; dùng chuỗi liên tục `dimbaseline`/`dimcontinue`; căn chỉnh ghi chú bằng `mleader`/`mleaderalign`; quản lý tỷ lệ annotative bằng `objectscale`/`annoreset` và kiểm tra `ltscale`.
- **Thứ tự nét & Vệ sinh tệp**: Chạy `hatchtoback`, `texttofront`, đặt `wipeout` sau nhãn/keynote để tránh đè nét; chạy `purge` + `audit` trước khi phát hành. Kiểm tra phân cấp nét in bằng `cad__render {background: "white", plot_style: "monochrome.ctb", width: 1600}` (nét cắt đậm `0.35 mm`, nét thấy vừa `0.18–0.25 mm`, hatch/trục mảnh `0.09–0.13 mm`).
- **Giới hạn CADCraft 0.22.1**: Không có `ETRANSMIT` hay `Sheet Set Manager`; đóng gói rõ mọi tệp DXF/DWG/PDF/PNG/SVG ngay trong `<workspace>`.

## 3. Tổ chức & Kiểm tra chéo hồ sơ BVTC

- **Trình tự bản vẽ chuẩn** (TCVN 5671 / ISO 128; dùng AIA/NCS khi được yêu cầu): Bìa & Danh mục (`KT-00`) → Tổng mặt bằng → Mặt bằng các tầng (mặt cắt `1.2–1.5 m` trên sàn hoàn thiện) → Mặt bằng trần phản chiếu → Mặt bằng mái → Mặt đứng → Mặt cắt công trình/tường → Mặt bằng phóng to (WC, thang, bếp, hộp kỹ thuật) → Chi tiết cấu tạo.
- **Chuỗi kích thước chuẩn**: Lớp ngoài cùng *trục – trục* → lớp giữa *trục – mép tường* → lớp trong *bề rộng/tim ô mở cửa*.
- **Đối soát 1–1 trước phát hành**:
  - Mọi tên phòng, diện tích, ký hiệu cửa đi (`D1..Dn`) và cửa sổ (`W1..Wn`) trên mặt bằng phải khớp tuyệt đối với Bảng thống kê cửa và hoàn thiện.
  - Mọi dấu cắt `A-A`, mũi tên mặt đứng và callout chi tiết phải có bản vẽ đích tương ứng (0 ký hiệu mồ côi).
  - Xuất danh mục/bảng thống kê riêng bằng `doc__spec_to_xlsx` hoặc biên bản rà soát bằng `doc__markdown_to_docx` khi người dùng yêu cầu.
