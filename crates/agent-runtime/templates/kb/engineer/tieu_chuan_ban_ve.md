# Tiêu chuẩn bản vẽ kỹ thuật (CAD)

## 1. Khung tên (Title Block)
- Mọi bản vẽ phải có đầy đủ 6 trường không để trống: `drawing_no`, `project`, `scale`, `units`, `author`, `revision`.
- Đơn vị đo bắt buộc: `mm`.
- Tỷ lệ chuẩn cho phép: `1:50`, `1:100`, `1:200`, `1:500`.

## 2. Quy chuẩn đặt tên Layer
- Layer kiến trúc bắt đầu bằng `A-` (ví dụ: `A-WALL`, `A-DOOR`, `A-ANNO`, `A-DIM`).
- Layer kết cấu bắt đầu bằng `S-` (ví dụ: `S-COLUMN`, `S-BEAM`).
- Layer cơ điện MEP bắt đầu bằng `M-`.
- Layer hệ thống điện bắt đầu bằng `E-`.
- Mọi đối tượng (`BLOCK`, `LINE`, `TEXT`, `DIM`) phải nằm trên layer đã khai báo.

## 3. Ghi chú bản vẽ
- Không được để sót ghi chú tạm hoặc placeholder chưa xử lý trên bản vẽ phát hành.
