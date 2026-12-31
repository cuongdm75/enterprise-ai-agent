---
name: cad-floorplan-drafting
description: "Thiết kế mặt bằng kiến trúc 2D (.dxf/.dwg/.svg/.png/.pdf) và mô hình khối 3D (.sc/.step/.stl/.glb/.png) từ yêu cầu tự nhiên tiếng Việt/Anh bằng trình dựng tham số xác định `doc__floorplan_to_dxf` và `doc__floorplan_to_solid` trên cùng một `FloorplanManifest` v1 (`units: \"mm\"`). Kích hoạt khi người dùng yêu cầu vẽ nhà, mặt bằng tầng, chia phòng, bố trí cầu thang, bản vẽ CAD kiến trúc hoặc phối cảnh 3D nhà ở."
allowed-tools: [doc__floorplan_to_dxf, doc__floorplan_to_solid, doc__dxf_qto, cad__execute, cad__render, cad__save, cad__open, cad__inspect_drawing, cad__query_entities, cad__find_text, solid__run_script, solid__screenshot, solid__call_command, solid__measure, file__inspect, file__write_text, file__read_chunk]
argument-hint: "<kích thước khu đất, số tầng, danh sách phòng, vị trí cầu thang, định dạng xuất 2D/3D>"
tags: [cad, floorplan, architecture, dxf, dwg, svg, 3d, solidcraft, cadcraft, nha-o, mat-bang, cau-thang, ve-nha]
version: 1.0.0
enabled: true
source-origin: "enterprise-ai-agent native Phase 2 drafting skill"
---

# CAD Architectural Floorplan Drafting (2D DXF/SVG/PNG & 3D SolidCraft)

## 1. Quy trình chuẩn 1–3 lượt (Ưu tiên trình dựng tham số xác định)

1. **Dựng `FloorplanManifest` v1 (`units: "mm"`)** từ yêu cầu của người dùng:
   - Quy đổi mọi kích thước mét sang **millimet** (`8x24m` → `width: 8000, length: 24000`).
   - Bảo đảm các phòng trong cùng 1 tầng **không chồng lấn** (được chung biên tường), nằm gọn trong vùng xây dựng `[0..width, setback_front..length-setback_back]`.
   - **Cầu thang** nối 2 tầng phải dùng **cùng tọa độ `bounds`** trong `aligned_floors` (`risers * riser_mm ≈ floor.height_mm`, ví dụ `18 × 183 ≈ 3300 mm`, `tread_mm: 280`). **Ràng buộc cầu thang gọn**: chiều dài cạnh lớn `<= 5500 mm`, tỷ lệ dài/rộng `<= 3.5` (mẫu cầu thang chữ U điển hình `2200 × 3600..4200 mm`) — không kéo giãn cầu thang dọc cả sảnh/phòng.
   - **Bắt buộc cửa nội thất cho phòng kín**: mọi phòng kín (`Phòng ngủ`, `WC`, `Nhà vệ sinh`, `Phòng tắm`, `toilet`, `Kho`, `bathroom`, `closet`, v.v.) **BẮT BUỘC** có ít nhất 1 ô mở `door` nối ra sảnh/hành lang hoặc không gian liền kề trong `room.openings` (tránh phòng kín không có lối vào).
   - Mọi ô mở (`door`/`window`) phải nằm gọn trong chiều dài cạnh tường chủ (`offset_mm + width_mm <= edge_len`).
2. **Xuất bản vẽ 2D (1 bước) — `doc__floorplan_to_dxf`**:
   - **Lưu trực tiếp tại thư mục gốc của project workspace đang hoạt động** (ví dụ `output_path: "house.dxf"`, **KHÔNG** tạo thư mục con lồng nhau như `dxf/` hay `output/`) để `manifest.json` và các tệp `.dxf`/`.png`/`.svg`/`.pdf` luôn đồng bộ ngay tại gốc workspace cho các lượt chỉnh sửa Turn-2.
   - Truyền `manifest` (theo đúng schema của công cụ) và `output_path` ngay tại gốc `<workspace>` (không truyền `output_dir` lồng thư mục con).
   - Tự động sinh `manifest.json` + ASCII DXF chuẩn hóa layer `PLOT`, `T{n}-WALL-EXT`, `T{n}-WALL-INT`, `T{n}-DOOR`, `T{n}-WINDOW`, `T{n}-STAIR`, `T{n}-HATCH`, `T{n}-ROOM`, `T{n}-TEXT`, `T{n}-DIM`, block `DOOR_<W>`/`WIN_<W>` có thuộc tính (`WIDTH_MM`, `HEIGHT_MM`, `FLOOR`), nét cung mở cửa, bậc cầu thang chữ U tách quanh chiếu nghỉ, font TrueType `VN` (`Arial` + `--fontfallback "Arial,Segoe UI,Noto Sans,DejaVu Sans"`), `dimstyle` `ARCH_MM` đúng tỷ lệ mm, và tự xuất `.png` (nền trắng), `.svg`, `.pdf`, `.dwg` khi có `cadcraft-cli`.
   - **Mặc định bật bộ bản vẽ thi công (`include_cd_views: true`)**: ngoài mặt bằng từng tầng, builder tự động sinh thêm lưới trục kết cấu & chuỗi dim trục (`A-GRID`, `T{n}-DIM`), ký hiệu cửa `D1..Dn`/`W1..Wn` & đường cắt `A—A` (`A-ANNO-SYMB`), **Mặt đứng chính** `MẶT ĐỨNG CHÍNH` (`A-ELEV`), **Mặt cắt dọc** `MẶT CẮT A-A` đi qua cầu thang (`A-SECT`), **Bảng thống kê cửa đi/cửa sổ & Bảng thống kê diện tích phòng** đồng bộ 1–1 (`A-SCHED`), và **Khung bản vẽ + Khung tên kiến trúc** (`A-TITLE`) — giữ nguyên độ sạch số liệu cho `doc__dxf_qto` (`arch_qto`). Chỉ truyền `include_cd_views: false` khi người dùng yêu cầu riêng mặt bằng trơn.
3. **Xuất mô hình 3D (tùy chọn, cùng manifest) — `doc__floorplan_to_solid`**:
   - Khi người dùng yêu cầu 3D / phối cảnh / `.step` / `.stl` / `.glb`, gọi `doc__floorplan_to_solid` với **cùng `FloorplanManifest` v1** để sinh script SolidCraft (`solid.box` `corner`/`targets`, tường có ô cửa, sàn, mái, vật liệu màu) và kết xuất ảnh isometric `.png` cùng `.sc`/`.step`/`.stl`/`.glb`.
4. **Chỉnh sửa cục bộ & kiểm chứng**:
   - **CHỈ dùng `cad__execute` JSON** (ví dụ thêm đồ nội thất, chú thích nhỏ) — **KHÔNG dùng `cad__script`** (trạng thái prompt tương tác rất dễ lỗi).
   - **KHÔNG gọi `cad__new_drawing` đè bản vẽ đang có** và **TUYỆT ĐỐI KHÔNG gọi `cad__save` để ghi đè** các tệp ASCII `.dxf`/`.dwg` do `doc__floorplan_to_dxf` sinh ra (tránh lỗi DXF nhị phân không phải UTF-8/ASCII và sinh tệp `pre_reset_*.dxf` rỗng). Khi cần đổi bố trí (ví dụ "dời cầu thang sang trái"), hãy **cập nhật `manifest` rồi gọi lại `doc__floorplan_to_dxf`**.
   - Trước khi kết luận hoàn thành: **kiểm tra tệp xuất tồn tại** (`file__inspect`), **đối chiếu ảnh `.png`** (đủ tầng, đủ tên phòng có dấu tiếng Việt rõ nét, cầu thang thẳng trục, kích thước `8000`/`24000`, không chồng lấn chữ/hình) và tùy chọn tự kiểm bằng `doc__dxf_qto`.
   - **Dừng đúng lúc (2D & 3D)**: ngay khi `doc__floorplan_to_dxf` (2D) và/hoặc `doc__floorplan_to_solid` (3D, đã xuất `.sc` và `*_iso.png`) thành công và `file__inspect` xác nhận tệp tồn tại, **DỪNG ngay và trình bày tóm tắt kết quả cuối cùng** — **KHÔNG** chạy vòng lặp tinh chỉnh sau dựng bằng `cad__execute`, `solid__call_command`, `solid__batch` hay `cad__new_drawing` (dễ chạm trần `max_steps` và làm hỏng tệp xuất).

## 2. Mẫu chuẩn nhà ống 2 tầng 8×24m (`FloorplanManifest` v1)

Bố trí mẫu không chồng lấn (vùng xây dựng `8000 × 18000 mm = 144 m²/tầng`, sân trước `4m`, sân sau `2m`, cầu thang chữ U bên phải thẳng trục T1–T2):

```json
{
  "schema_version": 1,
  "units": "mm",
  "plot": { "width": 8000, "length": 24000, "setback_front": 4000, "setback_back": 2000 },
  "walls": { "ext_mm": 220, "int_mm": 110, "slab_mm": 200 },
  "defaults_applied": [
    "setback_front=4000mm",
    "setback_back=2000mm",
    "floor_height=3300mm",
    "stair_type=U_right_18_risers"
  ],
  "floors": [
    {
      "id": "F1", "level": 1, "elevation_mm": 0, "height_mm": 3300, "offset_x_mm": 0,
      "rooms": [
        {
          "id": "living_room", "name": "Phòng khách", "bounds": [0, 4000, 8000, 10000],
          "openings": [
            { "kind": "door", "wall": "south", "offset_mm": 2800, "width_mm": 1800, "height_mm": 2200, "sill_mm": 0 },
            { "kind": "window", "wall": "south", "offset_mm": 5200, "width_mm": 1800, "height_mm": 1400, "sill_mm": 900 }
          ]
        },
        { "id": "hall_f1", "name": "Sảnh T1", "bounds": [0, 10000, 5800, 14000], "openings": [] },
        { "id": "stair_f1", "name": "Cầu thang", "bounds": [5800, 10000, 8000, 14000], "openings": [] },
        {
          "id": "kitchen", "name": "Phòng bếp", "bounds": [0, 14000, 8000, 19600],
          "openings": [
            { "kind": "window", "wall": "east", "offset_mm": 1800, "width_mm": 1600, "height_mm": 1200, "sill_mm": 1000 }
          ]
        },
        {
          "id": "wc_f1", "name": "WC T1", "bounds": [0, 19600, 3200, 22000],
          "openings": [
            { "kind": "door", "wall": "south", "offset_mm": 1000, "width_mm": 800, "height_mm": 2100, "sill_mm": 0 }
          ]
        },
        {
          "id": "utility_f1", "name": "Sân giặt phơi", "bounds": [3200, 19600, 8000, 22000],
          "openings": [
            { "kind": "door", "wall": "north", "offset_mm": 2000, "width_mm": 900, "height_mm": 2200, "sill_mm": 0 }
          ]
        }
      ]
    },
    {
      "id": "F2", "level": 2, "elevation_mm": 3300, "height_mm": 3300, "offset_x_mm": 12000,
      "rooms": [
        { "id": "balcony_f2", "name": "Ban công", "bounds": [0, 4000, 8000, 5600], "openings": [] },
        {
          "id": "bedroom_1", "name": "Phòng ngủ 1", "bounds": [0, 5600, 8000, 10000],
          "openings": [
            { "kind": "door", "wall": "south", "offset_mm": 3200, "width_mm": 1200, "height_mm": 2200, "sill_mm": 0 },
            { "kind": "window", "wall": "south", "offset_mm": 5200, "width_mm": 1600, "height_mm": 1400, "sill_mm": 900 }
          ]
        },
        { "id": "hall_f2", "name": "Sảnh T2", "bounds": [0, 10000, 5800, 14000], "openings": [] },
        { "id": "stair_f2", "name": "Cầu thang", "bounds": [5800, 10000, 8000, 14000], "openings": [] },
        {
          "id": "bedroom_2", "name": "Phòng ngủ 2", "bounds": [0, 14000, 8000, 19600],
          "openings": [
            { "kind": "door", "wall": "south", "offset_mm": 2400, "width_mm": 900, "height_mm": 2100, "sill_mm": 0 },
            { "kind": "window", "wall": "east", "offset_mm": 1800, "width_mm": 1600, "height_mm": 1400, "sill_mm": 900 }
          ]
        },
        {
          "id": "wc_f2", "name": "WC T2", "bounds": [0, 19600, 3200, 22000],
          "openings": [
            { "kind": "door", "wall": "south", "offset_mm": 1000, "width_mm": 800, "height_mm": 2100, "sill_mm": 0 }
          ]
        },
        { "id": "terrace_f2", "name": "Sân sau T2", "bounds": [3200, 19600, 8000, 22000], "openings": [] }
      ]
    }
  ],
  "stairs": [
    {
      "id": "main_stair", "type": "U", "side": "right",
      "bounds": [5800, 10000, 8000, 14000],
      "aligned_floors": [1, 2],
      "risers": 18, "tread_mm": 280, "riser_mm": 183
    }
  ],
  "roof": { "kind": "flat_slab", "overhang_mm": 600, "thickness_mm": 200 },
  "cad_handles": {},
  "solid_ref": {},
  "last_edit_delta": null
}
```

## 3. Lưu ý kỹ thuật bắt buộc

- **Schema check**: luôn khớp tên khóa chính xác theo JSON schema trả về của `doc__floorplan_to_dxf` / `doc__floorplan_to_solid` (nếu có trường lỗi validate, sửa đúng 1 trường và gọi lại — không reset bản vẽ).
- **Quy ước góc CADCraft**: JSON `execute` dùng **độ**, JSON `query_entities` trả **radian**.
- **Giới hạn sandbox MCP & thư mục gốc**: mọi đường dẫn đọc/ghi CADCraft/SolidCraft phải nằm trong `<workspace>` (mặc định dưới `D:\EAA`), và lưu mọi tệp xuất (`.dxf`, `.png`, `.svg`, `.pdf`, `.sc`, `.solid.json`, `manifest.json`) **trực tiếp tại thư mục gốc của project workspace đang hoạt động** (không đặt vào thư mục con như `dxf/`) để `manifest.json` không bị lệch khi chạy chỉnh sửa lượt sau (Turn-2).
- **Tiếng Việt chuẩn dấu**: không dùng font stroke mặc định của CAD; trình dựng `doc__floorplan_to_dxf` tự gắn style `VN` (`Arial`) + `--fontfallback`.
- **Công bố mặc định**: nếu người dùng không nêu khoảng lùi, chiều cao tầng, hay kiểu cầu thang, áp dụng mặc định hợp lý và liệt kê rõ trong `defaults_applied` lẫn câu trả lời cuối.
