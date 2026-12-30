---
name: pid-drafting
description: "Thiết kế sơ đồ công nghệ P&ID 2D (.dxf/.svg/.png) chuẩn ISA-5.1 / ISO 10628 từ yêu cầu tự nhiên tiếng Việt/Anh bằng trình dựng tham số xác định `doc__pid_to_dxf` trên `PidSpec` v1. Kích hoạt khi người dùng yêu cầu vẽ P&ID, lưu đồ đường ống và thiết bị đo, bố trí bơm/bồn/thiết bị trao đổi nhiệt, van điều khiển, vòng lặp điều khiển (FIC/PIC/TIC/LIC) hoặc bảng thống kê thiết bị/van/dụng cụ đo."
allowed-tools: [doc__pid_to_dxf, ask_user_clarification, cad__render, cad__inspect_drawing, file__inspect, file__read_chunk, file__write_text]
argument-hint: "<danh sách thiết bị, tuyến ống, van, vòng lặp thiết bị đo (ISA-5.1), khổ giấy A4/A3/A2>"
tags: [cad, pid, piping, instrumentation, isa-5.1, iso-10628, dxf, svg, png, bom-nhiet, cong-nghe]
version: "1.0.0"
enabled: true
source-origin: "enterprise-ai-agent native P&ID drafting skill"
---

# P&ID Drafting — ISA-5.1 / ISO 10628 (`doc__pid_to_dxf`)

## 1. Quy trình chuẩn 1–2 lượt (Deterministic Builder)

1. **Làm rõ thông số thiếu (tối đa 1 vòng `ask_user_clarification`)**:
   - Chỉ hỏi khi thiếu dữ kiện cốt lõi (loại thiết bị chính, cấu hình bơm dự phòng A/B, vòng điều khiển chính hoặc khổ giấy) — luôn kèm giá trị `default` hợp lý để người dùng chọn nhanh.
   - Ghi rõ các giả định mặc định trong phần tóm tắt cuối cùng.
2. **Dựng `PidSpec` v1 và gọi `doc__pid_to_dxf`**:
   - Tham số công cụ:
     - `spec`: đối tượng JSON khớp `PidSpec` v1 bên dưới.
     - `output_path`: mặc định `"pid.dxf"` (lưu **trực tiếp tại thư mục gốc `<workspace>`**, KHÔNG tạo thư mục con lồng nhau như `dxf/` hay `output/`).
     - `export_formats`: mặc định `["png", "svg"]`.
     - `render_exports`: bật xuất ảnh/SVG để kiểm tra trực quan.
   - **Auto-layout thông minh**: **bỏ trống `x` / `y`** trên thiết bị, van và dụng cụ đo để trình dựng tự động xếp hàng ngang theo dòng công nghệ, bố trí bơm song song gọn gàng (ví dụ `P-101A` / `P-101B`), chèn van inline đúng tuyến ống và đặt bóng ISA (instrument bubble) không chồng lấn. Chỉ truyền `x`/`y` khi người dùng chỉ định tọa độ cụ thể.
3. **Kiểm chứng & DỪNG NGAY (STOP IMMEDIATELY)**:
   - Gọi `file__inspect` xác nhận `.dxf` và các tệp xuất (`.png`/`.svg`) tồn tại, kích thước `> 0`. Có thể kiểm tra nhanh bằng `cad__inspect_drawing` hoặc `cad__render` nếu cần.
   - **DỪNG NGAY LẬP TỨC (STOP IMMEDIATELY)** ngay sau khi `doc__pid_to_dxf` + `file__inspect` thành công và trả tóm tắt kết quả cuối cùng.
   - **CẤM TUYỆT ĐỐI**:
     - **KHÔNG** gọi `cad__save` để ghi đè tệp ASCII `.dxf` do `doc__pid_to_dxf` sinh ra.
     - **KHÔNG** chạy vòng lặp tinh chỉnh sau dựng bằng `cad__execute`, `solid__call_command`, hay `solid__batch`. Khi cần sửa sơ đồ (thêm van, đổi tag, đổi khổ giấy), cập nhật `PidSpec` v1 rồi gọi lại `doc__pid_to_dxf`.

## 2. Schema `PidSpec` v1

| Trường | Bắt buộc | Giá trị / Kiểu dữ liệu |
| --- | :---: | --- |
| `schema_version` | Có | `1` |
| `title` | Có | Tên bản vẽ (tiếng Việt/Anh) |
| `drawing_no` | Có | Mã bản vẽ (ví dụ `"PID-101"`) |
| `sheet` | Tùy chọn | `"A3"` (mặc định) \| `"A2"` \| `"A4"` |
| `standard` | Tùy chọn | `"ISA-5.1 / ISO 10628"` |
| `revision` | Tùy chọn | Ví dụ `"A"` hoặc `"0"` |
| `equipment[]` | Có | `{ tag, kind, name?, label?, x?, y? }` — `kind`: `tank`, `vessel_vertical`, `vessel_horizontal`, `pump`, `compressor`, `heat_exchanger`, `column`, `filter`, `reactor`, `mixer` |
| `valves[]` | Tùy chọn | `{ tag, kind, line_tag?, on_line?, x?, y? }` — `kind`: `gate`, `globe`, `ball`, `butterfly`, `check`, `control`, `psv`, `three_way` |
| `instruments[]` | Tùy chọn | `{ tag, function, loop_id, mounting?, attached_to?, target_valve?, x?, y? }` — `mounting`: `field`, `local_panel`, `dcs`, `sis` |
| `lines[]` | Có | `{ tag, from, to, line_class?, size?, spec?, signal? }` — `line_class`: `process`, `utility`, `signal_electric`, `signal_pneumatic` |
| `show_schedule` | Tùy chọn | `true` (xuất bảng thống kê thiết bị / van / dụng cụ đo) |

## 3. Mẫu chuẩn: Bơm song song + Trao đổi nhiệt + Vòng `FIC-101` / `FCV-101` / `PI-101`

Ví dụ bỏ qua `x`/`y` để auto-layout tự xếp bơm `P-101A`/`P-101B` song song, van inline trên tuyến ống và bóng ISA không chồng lấn:

```json
{
  "schema_version": 1,
  "title": "Hệ thống bơm cấp liệu và trao đổi nhiệt",
  "drawing_no": "PID-101",
  "sheet": "A3",
  "standard": "ISA-5.1 / ISO 10628",
  "revision": "0",
  "equipment": [
    { "tag": "T-101", "kind": "tank", "name": "Bồn cấp liệu" },
    { "tag": "P-101A", "kind": "pump", "name": "Bơm cấp liệu A" },
    { "tag": "P-101B", "kind": "pump", "name": "Bơm cấp liệu B (dự phòng)" },
    { "tag": "E-101", "kind": "heat_exchanger", "name": "Bộ trao đổi nhiệt" }
  ],
  "valves": [
    { "tag": "HV-101A", "kind": "gate", "line_tag": "100-P-101-A1" },
    { "tag": "CV-101A", "kind": "check", "line_tag": "100-P-102-A1" },
    { "tag": "FCV-101", "kind": "control", "line_tag": "100-P-103-A1" },
    { "tag": "PSV-101", "kind": "psv", "line_tag": "100-P-102-A1" }
  ],
  "instruments": [
    { "tag": "FT-101", "function": "FT", "loop_id": "101", "mounting": "field", "attached_to": "100-P-103-A1" },
    { "tag": "FIC-101", "function": "FIC", "loop_id": "101", "mounting": "dcs", "target_valve": "FCV-101" },
    { "tag": "PI-101", "function": "PI", "loop_id": "101", "mounting": "field", "attached_to": "100-P-102-A1" }
  ],
  "lines": [
    { "tag": "100-P-101-A1", "from": "T-101", "to": "P-101A", "line_class": "process", "size": "DN100", "spec": "CS150" },
    { "tag": "100-P-101B-A1", "from": "T-101", "to": "P-101B", "line_class": "process", "size": "DN100", "spec": "CS150" },
    { "tag": "100-P-102-A1", "from": "P-101A", "to": "E-101", "line_class": "process", "size": "DN100", "spec": "CS150" },
    { "tag": "100-P-102B-A1", "from": "P-101B", "to": "E-101", "line_class": "process", "size": "DN100", "spec": "CS150" },
    { "tag": "100-P-103-A1", "from": "E-101", "to": "OUT-101", "line_class": "process", "size": "DN100", "spec": "CS150" },
    { "tag": "50-CW-101-A1", "from": "CW-IN", "to": "E-101", "line_class": "utility", "size": "DN50", "spec": "CW" },
    { "tag": "SIG-101-E", "from": "FT-101", "to": "FIC-101", "line_class": "signal_electric", "signal": "4-20mA" },
    { "tag": "SIG-101-P", "from": "FIC-101", "to": "FCV-101", "line_class": "signal_pneumatic", "signal": "3-15psi" }
  ],
  "show_schedule": true
}
```

## 4. Lưu ý kỹ thuật

- **Tag nhất quán**: `valves[].line_tag` (hoặc `on_line`), `instruments[].attached_to`, và `instruments[].target_valve` phải khớp đúng `tag` đã khai báo trong `lines[]`/`valves[]`.
- **Giới hạn sandbox MCP**: mọi đường dẫn đọc/ghi phải nằm trực tiếp trong `<workspace>`.
- **Validation**: nếu `doc__pid_to_dxf` báo lỗi trường schema, sửa đúng trường đó rồi gọi lại ngay — không đổi sang vẽ thủ công.
