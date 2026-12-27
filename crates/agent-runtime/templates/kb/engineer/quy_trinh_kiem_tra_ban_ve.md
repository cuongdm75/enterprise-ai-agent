# Quy trình kiểm tra bản vẽ & Bóc tách khối lượng (SOP — CADCraft 0.22.1 + PdfCraft 0.23.1-vector.1)

1. **Phân loại nguồn & mở bản vẽ (Triage)**:
   - Với **`.dxf`/`.dwg`**: Mở bằng `cad__open {path}` (dùng `cad__agent_folders` nếu cần xác nhận thư mục read/write). Kiểm tra đơn vị `getvar INSUNITS` (cảnh báo/xác nhận nếu `INSUNITS = 0`), sau đó rà soát tóm tắt qua `cad__inspect_drawing {entities: false}` và chữ/ghi chú bằng `cad__find_text` (giới hạn `limit <= 50`).
   - Với **`.pdf` kỹ thuật**: Mở qua `pdf__doc_open {path}` rồi dùng `pdf__tool_search` + `pdf__tool_call` gọi `doc_extract_vectors {summary_only: true}`.
     - Nếu là **PDF vector** (`polylines > 0`): xuất sang DXF bằng `doc_export_dxf {preserve_layers: true, include_text: true}`, hiệu chuẩn tỷ lệ 2 điểm (`measure_scale` / kích thước chuẩn), rồi mở DXF bằng `cad__open`.
     - Nếu là **PDF scan** (`polylines == 0`, `skipped_images > 0`): kết xuất ảnh `pdf__page_render` (150–300 DPI) → phân tích bằng **Vision LLM + xác nhận người dùng (HITL)**. **TUYỆT ĐỐI KHÔNG** dùng `ocrs` mặc định (chỉ hỗ trợ tiếng Anh) cho bóc tách tiếng Việt / số liệu BOQ.
2. **Kiểm tra tiêu chuẩn & bóc tách khối lượng xác định (Zero-Hallucination QTO)**:
   - Ưu tiên gọi **`doc__dxf_qto`** trực tiếp trên `.dxf`/`.dwg` (hoặc JSON từ `cad__query_entities` phân trang `limit <= 50`) với `space: "model"` để tính chính xác chiều dài (line/polyline bulge/arc), diện tích polyline **đóng** (tuyệt đối không tính diện tích polyline hở), và thống kê block theo `top_level` tách riêng `nested` (tránh đếm trùng van/phụ kiện nằm trong cụm skid).
   - Đối chiếu chéo với `cad__execute {command: "countlist", params: {space: "model", nested: false}}` / `nested: true`, khung tên, layer và ghi chú văn bản từ `cad__find_text`.
3. **Lập bảng khối lượng & dự toán (`.xlsx` / `.csv`)**:
   - Ưu tiên **`doc__spec_to_xlsx`** để dựng sổ cái 3 sheet (`Input`, `Detail`, `Summary`) có công thức động `=ROUND(...)`, `=SUMIF(...)`, `=SUM(...)` và dòng `GRAND TOTAL`; kiểm toán bằng `doc__xlsx_audit` + `doc__ooxml_validate`.
   - Nếu chỉnh sửa tương tác qua **GridCraft**: `grid__new_workbook` → `grid__write_range` (không truyền tham số `sheet`, dùng A1 `'Sheet1'!A1:F20`) / `grid__set_cell {cell, input}` (không dùng `value`) → `grid__save_workbook` ra `<workspace>/out/...xlsx` (hoặc `khoi_luong_du_toan.csv`).
4. **Kiểm tra trực quan & xuất biên bản review (`.md` / `.docx`)**:
   - Kết xuất ảnh đối chiếu bằng `cad__render {background: "white", plot_style: "monochrome.ctb", width: 1600}` (tránh nét cyan/vàng mờ trên nền trắng).
   - Xuất biên bản kiểm tra `ban_ve_review.md` hoặc thuyết minh Word chuẩn qua **`doc__markdown_to_docx`** (kiểm tra `doc__ooxml_validate`) liệt kê rõ nguồn dữ liệu, đơn vị, lỗi tiêu chuẩn, cảnh báo block lồng nhau/polyline hở và tổng khối lượng khớp 100% với bảng tính.
