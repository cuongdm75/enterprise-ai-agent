---
name: arch-design-review
description: "Rà soát thiết kế kiến trúc trước khi xuất CAD/3D: kiểm tra quy chuẩn xây dựng, thoát nạn PCCC và tiếp cận người khuyết tật (mặc định QCVN 06/01/10/04 cho VN, linh hoạt IBC/ADA khi quốc tế), hợp lý kết cấu sơ bộ (lưới cột, truyền tải, chiều cao dầm L/12–L/16 phối hợp MEP), thiết kế thụ động thích nghi khí hậu nhiệt đới ẩm VN và kỷ luật LOD 100→300 cho mô hình 3D SolidCraft."
allowed-tools: [ask_user_clarification, doc__floorplan_to_dxf, doc__floorplan_to_solid, doc__dxf_qto, cad__inspect_drawing, cad__find_text, cad__render, solid__measure, doc__markdown_to_docx, doc__spec_to_xlsx, file__inspect, file__write_text]
argument-hint: "<ý tưởng thiết kế, khu đất, số tầng, công năng hoặc bản vẽ cần rà soát quy chuẩn/kết cấu/khí hậu>"
tags: [architecture, concept, schematic, design-review, building-codes, qcvn, pccc, egress, accessibility, structural, load-path, passive-design, tropical, lod, 3d, solidcraft, thiet-ke-kien-truc, quy-chuan, ket-cau, thong-gio]
version: "1.0.0"
enabled: true
source-origin: "Adapted from skilldb.dev/skills/architecture-cad-skills (building-codes, structural-basics, sustainable-design) for EAA VN/ISO workflow"
---

# Architectural Design Review (Codes, Structure, Passive Climate & 3D LOD)

> Adapted from `skilldb.dev/skills/architecture-cad-skills` (`building-codes`, `structural-basics`, `sustainable-design`) for Vietnamese/ISO metric workflows.

## 1. Cổng kiểm tra Ý tưởng → 3D → BVTC

- Thực hiện rà soát **TRƯỚC khi khóa `FloorplanManifest` v1** (`doc__floorplan_to_dxf` / `doc__floorplan_to_solid`) hoặc khi thẩm tra bản vẽ kiến trúc hiện hữu.
- **Không áp cứng hệ Anh/Mỹ** (`feet`, `inches`, `PSF`, `kBtu/sqft`) vào dự án Việt Nam. Nếu chưa rõ phạm vi pháp lý, gọi `ask_user_clarification` (tối đa 1 vòng, kèm `default` an toàn) để chốt chuẩn áp dụng (**`QCVN/TCVN`** mặc định vs **`IBC/ADA`** cho dự án quốc tế).

## 2. Quy chuẩn xây dựng, PCCC & Tiếp cận (Tham số hóa theo vùng)

- **Chỉ tiêu quy hoạch & công năng** (`QCVN 01` / quy hoạch địa phương): chốt sớm loại công trình, khoảng lùi trước/sau/bên, mật độ xây dựng, hệ số sử dụng đất, tầng cao và bậc chịu lửa trước khi triển khai chi tiết.
- **Thoát nạn & PCCC** (`QCVN 06` tại VN; `IBC Ch. 10` khi quốc tế): kiểm tra tải lượng người, số lối thoát nạn tối thiểu (tối thiểu 2 lối với công trình đông người/nhiều tầng thương mại), khoảng cách thoát nạn, chiều dài hành lang cụt, bề rộng thông thủy thang bộ và chiều mở cửa thuận chiều thoát nạn.
- **Tiếp cận người khuyết tật** (`QCVN 10` tại VN; `ADA` khi quốc tế): tuyến tiếp cận từ ngoài đường vào sảnh chính, bề rộng cửa thông thủy (`>= 900 mm` khuyến nghị; `>= 815 mm` tối thiểu ADA), hành lang (`>= 1200 mm` công cộng; `>= 915 mm` tối thiểu), độ dốc ram (`<= 1:12`), và vòng quay xe lăn (`Ø 1500 mm`) trong WC tiếp cận.

## 3. Hợp lý kết cấu sơ bộ & Phối hợp MEP

- **Giới hạn trách nhiệm**: chỉ kiểm tra định hướng kiến trúc sơ bộ; tính toán tiết diện và an toàn chịu lực cuối cùng thuộc kỹ sư kết cấu có chứng chỉ.
- **Lưới cột & truyền tải**: căn cột thẳng trục từ mái xuống móng trên lưới đều (nhà ở BTCT điển hình nhịp `3.5–5.5 m`; văn phòng/thương mại `6.0–8.0 m`). Hạn chế dầm chuyển, tránh tầng mềm (soft story) ở tầng trệt, bố trí vách cứng/lõi thang đối xứng để giảm xoắn khi có gió/động đất.
- **Ước lượng chiều cao dầm BTCT & thông thủy**: dùng quy tắc sơ bộ **`h_dầm ≈ L / 12` đến `L / 16`** (`mm`). Phải trừ sẵn chiều cao dầm + khoảng đi ống gió/thoát nước MEP + trần giả **TRƯỚC** khi chốt `floor.height_mm` (nhà ở điển hình `3300–3600 mm`; thương mại `3800–4500 mm`).
- **Tính linh hoạt & chồng ghép**: hạn chế tường ngăn chịu lực bên trong khi cần cải tạo không gian mở sau này; kiểm tra chồng lớp kiến trúc – kết cấu – MEP khi review.

## 4. Thiết kế thụ động thích nghi khí hậu & Kỷ luật LOD 3D

- **Thứ tự ưu tiên bền vững**: **1. Giải pháp thụ động giảm nhu cầu năng lượng → 2. Hệ cơ điện hiệu suất cao đúng tải → 3. Năng lượng tái tạo tại chỗ (sẵn sàng mái pin mặt trời PV)**.
- **Thích nghi khí hậu (quan trọng)**:
  - **Nhiệt đới nóng ẩm VN (ưu tiên làm mát)**: mở hướng chính đón gió mát **Nam / Đông Nam**, giảm/che nắng gắt **hướng Tây** bằng ô văng sâu, lam chắn nắng, ban công; tối đa thông gió chéo và giếng trời/sân trong đối lưu; tỷ lệ cửa sổ/tường (WWR) tham khảo `25–40%`.
  - **Khí hậu lạnh (chỉ khi ngoài VN)**: mới ưu tiên tăng kính hướng Nam để thu nhiệt mặt trời thụ động.
- **Khối 3D & LOD (`doc__floorplan_to_solid` / SolidCraft)**: phân nhóm mô hình theo *Site / Structure / Envelope / Interiors*; tuân thủ cấp độ chi tiết theo giai đoạn (**LOD 100** khối tích → **LOD 200** tường/ô mở sơ bộ → **LOD 300** hình học BVTC, tránh dựng phào chỉ sớm); ảnh phối cảnh/isometric phải trung thực tỷ lệ, giữ phương đứng thẳng và luôn đi kèm mặt bằng có kích thước.
