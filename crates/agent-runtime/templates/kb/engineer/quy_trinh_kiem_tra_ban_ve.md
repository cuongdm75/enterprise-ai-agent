# Quy trình kiểm tra bản vẽ & Bóc tách khối lượng (SOP)

1. Nạp bản vẽ đầu vào vào `CADCraft` và chạy `cad__check_drawing_standards` để phát hiện lỗi khung tên, layer sai tiền tố, layer chưa khai báo và ghi chú sót.
2. Chạy `cad__extract_quantities` để thống kê số lượng block và tổng chiều dài tường trên layer `A-WALL` (quy đổi từ `mm` sang `m`).
3. Đối chiếu bảng đơn giá chuẩn để lập bảng tính `khoi_luong_du_toan.csv` qua `GridCraft` (`grid__write_sheet`).
4. Xuất biên bản kiểm tra bản vẽ `ban_ve_review.md` qua `CADCraft` (`cad__write_markup`) liệt kê rõ mã lỗi, vị trí và kết luận.
