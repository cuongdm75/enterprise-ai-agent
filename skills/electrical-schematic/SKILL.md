---
name: electrical-schematic
description: "Thiết kế sơ đồ nguyên lý điện 2D (.dxf/.svg/.png) chuẩn IEC 60617 từ yêu cầu tự nhiên tiếng Việt/Anh bằng trình dựng tham số xác định `doc__electrical_to_dxf` trên `ElectricalSpec` v1, hỗ trợ cả sơ đồ đơn tuyến tủ điện (`mode: \"sld\"`) và sơ đồ mạch điều khiển/khởi động động cơ (`mode: \"control\"`). Kích hoạt khi người dùng yêu cầu vẽ SLD, tủ MSB/DB, chọn MCCB/MCB/RCBO/ACB, mạch khởi động DOL, hoặc bảng thống kê phụ tải/lộ ra."
allowed-tools: [doc__electrical_to_dxf, ask_user_clarification, cad__render, cad__inspect_drawing, file__inspect, file__read_chunk, file__write_text]
argument-hint: "<chế độ sld|control, điện áp hệ thống, tủ nguồn, danh sách lộ ra/rungs, khổ giấy A3>"
tags: [cad, electrical, sld, schematic, iec-60617, control, dol, msb, mccb, mcb, dxf, svg, png, tu-dien]
version: "1.0.0"
enabled: true
source-origin: "enterprise-ai-agent native electrical schematic skill"
---

# Electrical Schematic Drafting — IEC 60617 (`doc__electrical_to_dxf`)

## 1. Quy trình chuẩn 1–2 lượt (Deterministic Builder)

1. **Làm rõ thông số thiếu (tối đa 1 vòng `ask_user_clarification`)**:
   - Chỉ hỏi khi thiếu chế độ (`sld` vs `control`), điện áp hệ thống, nguồn cấp đầu vào hoặc danh sách lộ/tải chính — luôn kèm `default` hợp lý (ví dụ `"3P+N+PE 380/220V 50Hz"`, `"A3"`, `"IEC 60617"`).
   - Công bố rõ mọi giả định mặc định (cáp, Icu, độ nhạy dòng rò) trong câu trả lời cuối.
2. **Dựng `ElectricalSpec` v1 và gọi `doc__electrical_to_dxf`**:
   - Tham số công cụ:
     - `spec`: đối tượng JSON khớp `ElectricalSpec` v1 bên dưới.
     - `output_path`: mặc định `"electrical.dxf"` (lưu **trực tiếp tại thư mục gốc `<workspace>`**, KHÔNG tạo thư mục con lồng nhau như `dxf/` hay `output/`).
     - `export_formats`: mặc định `["png", "svg"]`.
     - `render_exports`: bật xuất ảnh/SVG để kiểm tra trực quan.
3. **Kiểm chứng & DỪNG NGAY (STOP IMMEDIATELY)**:
   - Gọi `file__inspect` xác nhận `.dxf` và các tệp xuất (`.png`/`.svg`) tồn tại, kích thước `> 0`. Có thể kiểm tra nhanh bằng `cad__inspect_drawing` hoặc `cad__render` khi cần.
   - **DỪNG NGAY LẬP TỨC (STOP IMMEDIATELY)** ngay sau khi `doc__electrical_to_dxf` + `file__inspect` thành công và trình bày tóm tắt kết quả cuối cùng.
   - **CẤM TUYỆT ĐỐI**:
     - **KHÔNG** gọi `cad__save` để ghi đè tệp ASCII `.dxf` do `doc__electrical_to_dxf` sinh ra.
     - **KHÔNG** chạy vòng lặp tinh chỉnh sau dựng bằng `cad__execute`, `solid__call_command`, hay `solid__batch`. Khi cần thay đổi lộ ra, thiết bị đóng cắt hoặc rung điều khiển, cập nhật `ElectricalSpec` v1 rồi gọi lại `doc__electrical_to_dxf`.

## 2. Schema `ElectricalSpec` v1

| Trường | Bắt buộc | Giá trị / Kiểu dữ liệu |
| --- | :---: | --- |
| `schema_version` | Có | `1` |
| `mode` | Có | `"sld"` (đơn tuyến tủ điện) \| `"control"` (mạch điều khiển ladder/rung) |
| `title` | Có | Tên bản vẽ |
| `drawing_no` | Có | Mã bản vẽ (ví dụ `"EL-SLD-01"`, `"EL-CTL-01"`) |
| `sheet` | Tùy chọn | `"A3"` (mặc định) |
| `standard` | Tùy chọn | `"IEC 60617"` |
| `system_voltage` | Tùy chọn | Ví dụ `"3P+N+PE 380/220V 50Hz"` |
| `panel_name` | Tùy chọn | Ví dụ `"MSB-01"` |
| `incoming` | Cho `sld` | `{ source_kind?, tag?, label?, breaker_kind?, breaker_tag?, rating_a?, breaking_ka?, poles?, has_metering?, has_spd?, busbar_spec? }` |
| `feeders[]` | Cho `sld` | `{ tag, name, breaker_kind, rating_a, poles?, curve_or_ka?, residual_ma?, starter?, cable?, load_kind?, power_kw?, current_a?, phase? }` |
| `rungs[]` | Cho `control` | `{ number, label, contacts: [{ tag, kind }], coil?: { tag, kind, label? }, parallel_contacts?: [...] }` |
| `show_schedule` | Tùy chọn | `true` (xuất bảng thống kê lộ ra / thiết bị) |

**Giá trị enum chuẩn**:
- `breaker_kind`: `acb`, `mccb`, `mcb`, `rccb`, `rcbo`, `fuse`
- `load_kind`: `motor`, `lighting`, `socket`, `hvac`, `panel`, `load`

## 3. Mẫu chuẩn A: Sơ đồ đơn tuyến tủ MSB 3 pha (`mode: "sld"`)

```json
{
  "schema_version": 1,
  "mode": "sld",
  "title": "Sơ đồ đơn tuyến tủ điện tổng MSB-01",
  "drawing_no": "EL-SLD-01",
  "sheet": "A3",
  "standard": "IEC 60617",
  "system_voltage": "3P+N+PE 380/220V 50Hz",
  "panel_name": "MSB-01",
  "incoming": {
    "source_kind": "transformer",
    "tag": "TR-01",
    "label": "MBA 1000kVA 22/0.4kV Dyn11",
    "breaker_kind": "acb",
    "breaker_tag": "QF0",
    "rating_a": 1600,
    "breaking_ka": 65,
    "poles": "4P",
    "has_metering": true,
    "has_spd": true,
    "busbar_spec": "Cu 3x(100x10) + N + PE"
  },
  "feeders": [
    {
      "tag": "QF1",
      "name": "Bơm cấp nước chính P-101",
      "breaker_kind": "mccb",
      "rating_a": 100,
      "poles": "3P",
      "curve_or_ka": "36kA",
      "starter": "DOL",
      "cable": "Cu/XLPE/PVC 4x25mm2",
      "load_kind": "motor",
      "power_kw": 30,
      "current_a": 58,
      "phase": "3P"
    },
    {
      "tag": "QF2",
      "name": "Cụm điều hòa Chiller HVAC-01",
      "breaker_kind": "mccb",
      "rating_a": 160,
      "poles": "3P",
      "curve_or_ka": "36kA",
      "cable": "Cu/XLPE/PVC 4x50mm2",
      "load_kind": "hvac",
      "power_kw": 55,
      "current_a": 104,
      "phase": "3P"
    },
    {
      "tag": "QF3",
      "name": "Tủ phân phối tầng 1 DB-01",
      "breaker_kind": "mccb",
      "rating_a": 63,
      "poles": "4P",
      "curve_or_ka": "25kA",
      "cable": "Cu/XLPE/PVC 4x16+E16mm2",
      "load_kind": "panel",
      "power_kw": 22,
      "current_a": 42,
      "phase": "3P+N"
    },
    {
      "tag": "QF4",
      "name": "Chiếu sáng xưởng",
      "breaker_kind": "mcb",
      "rating_a": 20,
      "poles": "1P+N",
      "curve_or_ka": "C6kA",
      "cable": "Cu/PVC 2x2.5+E2.5mm2",
      "load_kind": "lighting",
      "power_kw": 3.0,
      "current_a": 13.6,
      "phase": "L1"
    },
    {
      "tag": "QF5",
      "name": "Ổ cắm khu vực bảo trì",
      "breaker_kind": "rcbo",
      "rating_a": 20,
      "poles": "1P+N",
      "curve_or_ka": "C6kA",
      "residual_ma": 30,
      "cable": "Cu/PVC 2x4.0+E4.0mm2",
      "load_kind": "socket",
      "power_kw": 3.5,
      "current_a": 15.9,
      "phase": "L2"
    }
  ],
  "show_schedule": true
}
```

## 4. Mẫu chuẩn B: Mạch điều khiển khởi động trực tiếp DOL (`mode: "control"`)

```json
{
  "schema_version": 1,
  "mode": "control",
  "title": "Mạch điều khiển khởi động trực tiếp DOL - Bơm P-101",
  "drawing_no": "EL-CTL-01",
  "sheet": "A3",
  "standard": "IEC 60617",
  "system_voltage": "220VAC 50Hz (Control)",
  "panel_name": "MCC-P101",
  "rungs": [
    {
      "number": 1,
      "label": "Khởi động / Dừng động cơ (tự giữ KM1)",
      "contacts": [
        { "tag": "F1", "kind": "nc" },
        { "tag": "S0", "kind": "nc" },
        { "tag": "S1", "kind": "no" }
      ],
      "parallel_contacts": [
        { "tag": "KM1", "kind": "no" }
      ],
      "coil": { "tag": "KM1", "kind": "contactor", "label": "Cuộn hút khởi động từ" }
    },
    {
      "number": 2,
      "label": "Đèn báo chạy (RUN)",
      "contacts": [
        { "tag": "KM1", "kind": "no" }
      ],
      "coil": { "tag": "H1", "kind": "lamp", "label": "RUN (Xanh)" }
    },
    {
      "number": 3,
      "label": "Đèn báo dừng (STOP)",
      "contacts": [
        { "tag": "KM1", "kind": "nc" }
      ],
      "coil": { "tag": "H2", "kind": "lamp", "label": "STOP (Đỏ)" }
    },
    {
      "number": 4,
      "label": "Đèn báo quá tải (TRIP)",
      "contacts": [
        { "tag": "F1", "kind": "no" }
      ],
      "coil": { "tag": "H3", "kind": "lamp", "label": "TRIP (Vàng)" }
    }
  ],
  "show_schedule": true
}
```

## 5. Lưu ý kỹ thuật

- **Giới hạn sandbox MCP**: mọi đường dẫn đọc/ghi phải nằm trực tiếp trong `<workspace>`.
- **Validation**: nếu `doc__electrical_to_dxf` báo lỗi trường schema, sửa đúng trường đó rồi gọi lại ngay — không đổi sang vẽ tay từng nét.
- **Nhất quán đơn vị & ký hiệu**: luôn ghi rõ `rating_a`, `breaking_ka`/`curve_or_ka`, và `residual_ma` (khi dùng `rccb`/`rcbo`).
