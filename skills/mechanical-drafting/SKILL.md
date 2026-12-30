---
name: mechanical-drafting
description: "Thiết kế bản vẽ chế tạo cơ khí 2D chuẩn ISO 128 (đa hình chiếu, mặt cắt A-A, dung sai, độ nhám) bằng `doc__mechanical_to_dxf` và mô hình khối 3D (.sc/.step/.stl/.glb/*_iso.png) bằng `doc__mechanical_to_solid` trên cùng `MechanicalSpec` v1 (`units: \"mm\"`). Kích hoạt khi người dùng yêu cầu vẽ chi tiết cơ khí: mặt bích (flange), trục bậc (shaft), ke/giá đỡ (bracket), tấm (plate), bánh răng (gear) hoặc chi tiết tùy biến."
allowed-tools: [doc__mechanical_to_dxf, doc__mechanical_to_solid, ask_user_clarification, cad__render, solid__screenshot, solid__measure, file__inspect, file__read_chunk, file__write_text]
argument-hint: "<loại chi tiết flange|shaft|bracket|plate|gear|custom, kích thước mm, vật liệu, dung sai, xuất 2D/3D>"
tags: [cad, mechanical, iso-128, flange, shaft, bracket, gear, dxf, step, stl, glb, solidcraft, co-khi, mat-bich, truc-bac]
version: "1.0.0"
enabled: true
source-origin: "enterprise-ai-agent native mechanical drafting skill"
---

# Mechanical Part Drafting — ISO 128 2D & SolidCraft 3D

## 1. Quy trình chuẩn 1–2 lượt (Deterministic Builders, Shared Spec)

1. **Làm rõ thông số thiếu (tối đa 1 vòng `ask_user_clarification`)**:
   - Chỉ hỏi khi thiếu kích thước chính, vật liệu, hoặc kiểu chiếu/cấp dung sai — luôn kèm `default` hợp lý (`"SUS304"`, `"ISO 2768-mK"`, `"Ra 3.2"`, `"first_angle"`, `"A3"`).
   - Mọi kích thước phải ở đơn vị **millimet (`units: "mm"`)**.
2. **Dựng bản vẽ 2D và/hoặc mô hình 3D từ cùng `MechanicalSpec` v1**:
   - Truyền trực tiếp `spec` (object) hoặc `spec_path` (đường dẫn tệp `.json` tại gốc `<workspace>`).
   - **2D (`doc__mechanical_to_dxf`)**: sinh bản vẽ ISO 128 đa hình chiếu + mặt cắt A-A + khung tên, dung sai chung, độ nhám bề mặt, xuất `.dxf` (mặc định trực tiếp tại gốc `<workspace>`, KHÔNG tạo thư mục con lồng nhau) kèm `.png`/`.svg`.
   - **3D (`doc__mechanical_to_solid`)**: dùng **cùng `MechanicalSpec` v1** để sinh mô hình SolidCraft 3D `.sc`, `.step`, `.stl`, `.glb` và ảnh phối cảnh `*_iso.png`.
   - Khi người dùng yêu cầu cả 2D và 3D, có thể gọi lần lượt cả hai công cụ với cùng `spec`.
3. **Kiểm chứng & DỪNG NGAY (STOP IMMEDIATELY)**:
   - Gọi `file__inspect` xác nhận mọi tệp xuất (`.dxf`, `.png`, `.svg`, `.sc`, `.step`, `.stl`, `.glb`, `*_iso.png`) tồn tại và kích thước `> 0`. Có thể kiểm tra nhanh bằng `cad__render` / `solid__screenshot` / `solid__measure` nếu cần xác minh kích thước bao.
   - **DỪNG NGAY LẬP TỨC (STOP IMMEDIATELY)** ngay sau khi `doc__mechanical_to_dxf` / `doc__mechanical_to_solid` + `file__inspect` thành công và trình bày tóm tắt kết quả cuối cùng.
   - **CẤM TUYỆT ĐỐI**:
     - **KHÔNG** gọi `cad__save` để ghi đè tệp ASCII `.dxf` do `doc__mechanical_to_dxf` sinh ra.
     - **KHÔNG** chạy vòng lặp tinh chỉnh sau dựng bằng `cad__execute`, `solid__call_command`, hay `solid__batch`. Khi cần chỉnh kích thước, vật liệu hoặc dung sai, cập nhật `MechanicalSpec` v1 rồi gọi lại builder tương ứng.

## 2. Schema `MechanicalSpec` v1

| Trường | Bắt buộc | Giá trị / Kiểu dữ liệu |
| --- | :---: | --- |
| `schema_version` | Có | `1` |
| `units` | Có | `"mm"` |
| `title` | Có | Tên chi tiết (tiếng Việt/Anh) |
| `drawing_no` | Có | Mã bản vẽ (ví dụ `"ME-FLG-DN100"`) |
| `part_type` | Có | `"flange"` \| `"shaft"` \| `"bracket"` \| `"plate"` \| `"gear"` \| `"custom"` |
| `material` | Tùy chọn | Ví dụ `"SUS304"`, `"S45C"`, `"AISI 4140"` |
| `general_tolerance` | Tùy chọn | Ví dụ `"ISO 2768-mK"` |
| `surface_finish` | Tùy chọn | Ví dụ `"Ra 3.2"` |
| `projection` | Tùy chọn | `"first_angle"` (TCVN/ISO) \| `"third_angle"` |
| `sheet` | Tùy chọn | `"A3"` (mặc định) |
| `<part_type>` | Có | Typed payload tương ứng (`flange`, `shaft`, `bracket`, `plate`, `gear`, hoặc `custom`) |

## 3. Mẫu chuẩn A: Mặt bích SUS304 DN100 (`part_type: "flange"`)

```json
{
  "schema_version": 1,
  "units": "mm",
  "title": "Mặt bích cổ hàn DN100 PN16",
  "drawing_no": "ME-FLG-DN100",
  "part_type": "flange",
  "material": "SUS304",
  "general_tolerance": "ISO 2768-mK",
  "surface_finish": "Ra 3.2",
  "projection": "first_angle",
  "sheet": "A3",
  "flange": {
    "od": 220,
    "bore": 100,
    "thickness": 24,
    "hub_d": 135,
    "hub_h": 18,
    "pcd": 180,
    "bolt_count": 8,
    "bolt_hole_diameter": 18
  }
}
```

## 4. Mẫu chuẩn B: Trục bậc truyền động (`part_type: "shaft"`)

```json
{
  "schema_version": 1,
  "units": "mm",
  "title": "Trục bậc truyền động 3 cấp",
  "drawing_no": "ME-SHF-001",
  "part_type": "shaft",
  "material": "S45C",
  "general_tolerance": "ISO 2768-mK",
  "surface_finish": "Ra 1.6",
  "projection": "first_angle",
  "sheet": "A3",
  "shaft": {
    "segments": [
      { "length": 45, "diameter": 30, "label": "D1 (khớp nối)" },
      { "length": 35, "diameter": 40, "label": "D2 (ổ bi trái)" },
      { "length": 110, "diameter": 52, "label": "D3 (thân trục)" },
      { "length": 35, "diameter": 40, "label": "D4 (ổ bi phải)" },
      { "length": 40, "diameter": 30, "label": "D5 (đầu trục)" }
    ],
    "keyway": { "segment_index": 0, "width": 8, "depth": 4, "length": 32 },
    "chamfer_mm": 1.5
  }
}
```

## 5. Lưu ý kỹ thuật

- **Giới hạn sandbox MCP**: lưu tệp `.json`, `.dxf`, `.png`, `.svg`, `.sc`, `.step`, `.stl`, `.glb` trực tiếp tại gốc `<workspace>`.
- **Validation**: nếu builder báo lỗi trường trong typed payload (`flange`/`shaft`/`bracket`/`plate`/`gear`/`custom`), sửa đúng 1 trường theo schema trả về rồi gọi lại ngay.
- **Nhất quán 2D–3D**: khi bàn giao cả bản vẽ chế tạo và file CAD 3D, luôn đảm bảo dùng cùng một `MechanicalSpec` v1 (`spec_path`) để kích thước 2D/3D khớp tuyệt đối.
