---
name: arch-qto
description: "Đọc hiểu bản vẽ kiến trúc hiện có (.dxf/.dwg/.pdf) và bóc tách khối lượng xác định bằng `doc__dxf_qto` (`arch_qto` summary: đếm cửa đi/cửa sổ từ block + nhận diện heuristic cung mở cửa, diện tích tường ròng trừ ô mở, diện tích trần/sàn từng phòng và phân tầng). Kích hoạt khi người dùng yêu cầu đọc bản vẽ nhà, thống kê cửa/tường/trần/sàn, tính diện tích phòng, bóc tách khối lượng kiến trúc hoặc kiểm tra file DXF/DWG/PDF."
allowed-tools: [doc__dxf_qto, ask_user_clarification, cad__open, cad__inspect_drawing, cad__query_entities, cad__find_text, cad__render, cad__execute, cad__agent_folders, pdf__doc_open, pdf__doc_info, pdf__text_extract, pdf__page_render, pdf__tool_search, pdf__tool_call, pdf__doc_close, doc__spec_to_xlsx, doc__markdown_to_docx, doc__xlsx_audit, doc__ooxml_validate, grid__new_workbook, grid__write_range, grid__set_cell, grid__save_workbook, file__inspect, file__list_dir, file__read_chunk, file__write_text]
argument-hint: "<đường dẫn .dxf/.dwg/.pdf và hạng mục cần bóc tách (cửa, tường, trần, sàn)>"
tags: [cad, qto, arch-qto, boc-tach, khoi-luong, dxf, dwg, pdf, cua-di, cua-so, tuong, tran, san, kien-truc]
version: 1.0.0
enabled: true
source-origin: "enterprise-ai-agent native Phase 4 architectural QTO skill"
---

# Architectural Drawing Reading & Deterministic QTO (`arch-qto`)

## 1. Quy trình chuẩn 4 bước (Cấm LLM tự nhẩm số liệu)

1. **Phân loại & kiểm tra đơn vị đầu vào**:
   - Xác định tệp bằng `file__list_dir` / `file__inspect` (tối đa 1 lần).
   - **Nếu là `.pdf`**: mở bằng `pdf__doc_open` → `pdf__tool_search {query:"vectors dxf"}` → `pdf__tool_call {name:"doc_extract_vectors", arguments:{doc, summary_only:true}}`.
     - **PDF vector** (`polylines > 0`): xuất `doc_export_dxf {preserve_layers:true, include_text:true}` rồi đóng PDF và bóc tách trên DXF.
     - **PDF scan tiếng Việt** (`polylines == 0`, `skipped_images > 0`): **KHÔNG dùng `ocrs` mặc định (EN-only)** cho BOQ; dùng `pdf__page_render` + Vision LLM + xác nhận người dùng.
   - **Nếu là `.dxf`/`.dwg`**: mở bằng `cad__open {path}` (dùng `cad__agent_folders` nếu nghi ngờ sandbox), kiểm tra `getvar INSUNITS`.
2. **Làm rõ tham số thiếu qua `ask_user_clarification` (tối đa 2 vòng)**:
   - Gọi **`ask_user_clarification`** khi thiếu:
     - `wall_height_mm` (chiều cao tường tầng, mặc định hợp lý **`3300` mm**),
     - đơn vị bản vẽ (`INSUNITS == 0`, mặc định hỏi `mm` vs `m`),
     - tỷ lệ tham chiếu 2 điểm đối với bản vẽ xuất từ PDF vector.
   - Luôn cung cấp `default` an toàn để người dùng có thể bấm *"Bạn tự chọn hợp lý"*.
3. **Bóc tách xác định bằng `doc__dxf_qto`**:
   - Gọi **`doc__dxf_qto { path, space: "model", wall_height_mm: <mm> }`** (mọi tổng chiều dài, diện tích, đếm cửa và trừ ô mở **phải lấy từ JSON trả về**, không tự nhẩm).
   - Đọc đồng thời:
     - Các trường chuẩn: chiều dài theo layer, diện tích polyline đóng (`excluded_open_polylines_from_area`), `HATCH` (mẫu hatch & diện tích theo layer), `TEXT`/`MTEXT`/`DIMENSION` kèm tọa độ.
     - Khối **`arch_qto`**:
       - **Đếm cửa đi / cửa sổ**: ưu tiên `source: "block"` (`DOOR_*`/`WIN_*`, đọc thuộc tính `WIDTH_MM`/`HEIGHT_MM`/`FLOOR`), bổ sung `source: "heuristic_arc"` (cặp cung + đường cánh cửa trên bản vẽ ngoài chưa đóng block).
       - **Diện tích tường**: `gross_wall_area_m2` (`wall_length_m * height_m`), `opening_deduction_m2` (`Σ width_m * height_m`), và **`net_wall_area_m2`**, đi kèm `wall_surface_basis = "two_sided_face"` và `estimated_wall_centerline_m`. Lưu ý **`wall_length_m` là tổng chu vi mặt tường hai bên** (~`2 × estimated_wall_centerline_m`), nên việc `wall_length_m ≈ 2 × estimated_wall_centerline_m` là **đúng thiết kế**, KHÔNG phải sai lệch cần điều tra lại.
       - **Diện tích trần / sàn theo phòng**: ghép point-in-polygon giữa nhãn `TEXT`/`MTEXT` và polyline đóng (`T{n}-ROOM` hoặc polyline đóng `>= 1.0 m²`).
       - **Phân tầng**: tự nhóm theo tiền tố `T1-`/`T2-`/`F1-`/`F2-` hoặc cụm bbox X khi bản vẽ không có tiền tố chuẩn.
4. **Đối chiếu & Xuất báo cáo**:
   - **Bản vẽ không chuẩn hóa (external DXF)**:
     - Luôn tách bạch dòng có `source: "block"` (chính xác) và `source: "heuristic_arc"` (cần kỹ sư kiểm tra lại).
     - **Chống đếm trùng block lồng nhau**: đối chiếu `blocks.top_level` vs `blocks.nested` — tuyệt đối không cộng gộp block con trong cụm block cha.
     - Dùng `cad__find_text` (`limit <= 50`) và `cad__query_entities` (luôn lọc `layer` + `type` + `limit <= 50`) để kiểm chứng phòng thiếu nhãn hoặc layer tiếng Việt tự đặt (`KT-TUONG`, `CUA-DI`, v.v.).
   - **Dừng sớm khi đủ số liệu `doc__dxf_qto`**: ngay khi `doc__dxf_qto` trả về số liệu hợp lệ (`arch_qto` phòng, cửa đi/cửa sổ, `net_wall_area_m2`, `ceiling_area_m2`, `wall_surface_basis`, `estimated_wall_centerline_m`), **KHÔNG** lặp thêm `cad__query_entities` / `read_temp_slice` / `grid__new_workbook` — trình bày chính xác các chỉ số đó ngay (chỉ tạo `.xlsx`/`.md` khi người dùng yêu cầu và giữ số bước dưới xa `max_steps`).
   - Kết xuất 1 ảnh kiểm tra `cad__render {background:"white", plot_style:"monochrome.ctb", width:1600}` (khi cần kiểm tra trực quan).
   - Khi người dùng yêu cầu xuất tệp: tạo bảng tính `<workspace>/khoi_luong_kien_truc.xlsx` bằng **`doc__spec_to_xlsx`** (3 sheet `Input`, `Detail`, `Summary` có công thức `=` và `GRAND_TOTAL`, kiểm toán qua `doc__xlsx_audit` + `doc__ooxml_validate`) và báo cáo `<workspace>/arch_qto_report.md` (hoặc `.docx` qua `doc__markdown_to_docx`).

## 2. Quy tắc an toàn & chống lỗi

- **Quy ước tường hai mặt (`wall_surface_basis = "two_sided_face"`)**: `wall_length_m` tính tổng hai mặt tường, xấp xỉ `2 × estimated_wall_centerline_m`; luôn nêu rõ cả hai trường và không coi tỷ lệ `2×` là lỗi.
- **Không lặp quá `max_steps`**: khi `doc__dxf_qto` đã trả về kết quả hợp lệ, không gọi lặp `cad__query_entities` / `read_temp_slice` / `grid__new_workbook`.
- **Không nhẩm toán**: mọi con số diện tích/tổng cửa phải khớp 100% với đầu ra `doc__dxf_qto` và công thức Excel.
- **Không tính diện tích polyline hở**: luôn nêu rõ cảnh báo `excluded_open_polylines_from_area` nếu tồn tại.
- **Không dùng `cad__script`**: chỉ đọc/đối chiếu bằng `doc__dxf_qto`, `cad__find_text`, `cad__query_entities`, `cad__render`.
- **Giới hạn sandbox MCP**: giữ đường dẫn tệp trong `<workspace>` (mặc định dưới `D:\EAA`).
- **Tự kiểm cuối**: chạy `file__inspect` xác nhận mọi tệp xuất đều tồn tại và `size > 0` trước khi khai `completed`.
