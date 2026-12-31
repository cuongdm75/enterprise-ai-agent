---
name: mep-qto
description: "Bóc tách khối lượng cơ điện (MEP QTO) và lập bảng BOQ 5 sheet có công thức động từ bản vẽ DXF/DWG/PDF: cấp thoát nước, chữa cháy NFPA 13, HVAC/SMACNA, điện 3D/ELV/báo cháy/chống sét. Dùng khi người dùng yêu cầu bóc tách MEP, HVAC, ống gió, PPR/PVC, PCCC, điện nhẹ, phụ kiện, hao hụt, lập BOQ 5 tab hoặc checklist TAB/bàn giao."
allowed-tools: [doc__dxf_qto, ask_user_clarification, doc__spec_to_xlsx, doc__xlsx_audit, doc__ooxml_validate]
argument-hint: "<đường dẫn .dxf/.dwg/.pdf và hệ MEP cần bóc tách (Cấp thoát nước, PCCC, HVAC, Điện/ELV)>"
tags: [mep, mep-qto, qto, boq, hvac, smacna, plumbing, firefighting, nfpa, ppr, pvc, electrical, elv, duct, boc-tach, co-dien, khoi-luong, ong-gio, cap-thoat-nuoc, pccc, dien-nhe, bao-chay, chong-set, phu-kien, hao-hut, tab]
version: "1.0.0"
enabled: true
source-origin: "wabdelgilil/cad-design-ai-skills"
---

# MEP Quantity Takeoff & 5-Tab BOQ (`mep-qto`)

> Thích nghi từ `wabdelgilil/cad-design-ai-skills` (MIT, © 2026 Waleed Abdelgilil & Contributors).

## 1. Quy tắc gốc & Tham số

- Đo 2D bằng `doc__dxf_qto` (cấm tự nhẩm); lấy diện tích sàn/phòng từ `arch-qto` cho `Space_Breakdown`.
- Hỏi `ask_user_clarification` trước khi giả định: cao độ tầng/trục đứng, phạm vi hệ MEP, tiêu chuẩn (`TCVN/QCVN` vs `IEC/NFPA/SBC`), hao hụt riêng, tiền tệ (KL hay đơn giá), quy cách gói (cấm mặc định SAR/BS 1363/cuộn 91.44m).

## 2. 6 trụ cột MEP QTO

1. **3D thực**: trục đứng + nhánh rơi = 30–50% chiều dài — tách riêng `Vertical Risers`. Rơi tường mặc định: lavabo/chậu +0.6m, sen +1.0–1.2m, bình nóng lạnh +1.4–1.6m, két WC +0.4m.
2. **Ma trận không gian**: cấm nhân mù tầng điển hình (`Σ Model_i×WC_i + Phụ trợ`).
3. **Hệ sinh thái TB**: WC/lavabo/bình nóng lạnh gồm van góc, dây cấp, co ren đồng, P-trap/xi phông, van T&P/CB 20A.
4. **Suy dẫn phụ kiện**: luôn tính co/tê/măng sông/hộp âm/quang treo/keo ẩn.
5. **Tách `Net | Waste% | Procurement`**: `=ROUND(Net*(1+Waste%),0)`. Hao hụt: nhựa 10%, thép 7–10%, cáp 10–12%, ống gió 12–15%, phụ kiện 10%, sứ VS 5–10%, van 5%, vật tư phụ 10–15%.
6. **Truy vết**: ghi bản vẽ/layer/block/công thức; khử trùng `top_level` vs `nested`.

## 3. Công thức suy dẫn

- **Cấp thoát nước & PCCC (NFPA 13/14/20)**:
  - PPR PN20: co90 `L/2`, co45 `L/6`, tê đều `phòng_ướt×3`, tê thu `TB×0.7`, măng sông `L/4`, côn thu `trục×tầng×2`.
  - PVC Cl.4/5: co4" `WC+trục×2`, co2" `lavabo×3+ga×2+AC×2`, tê Y `phòng_ướt×2+mái`, thông tắc chân trục & khớp giãn nở `=trục`, nón thông hơi mái.
  - Treo đỡ: 4"@1.2m, 2"@1.0m, trục @2.0m, kẹp PPR @1.0m, ty ren `H4+H2`. Vật tư phụ: keo `PK/65`, primer `keo/2`, cao su non `ren/2.5`.
  - PCCC: sprinkler 12–18m² (68°C), ống đứng 4"/6" Sch40 + cuộn 30m + van 2.5", ZCVA/tầng, bơm E+D+J (dầu 8h), FM-200/Novec.
- **HVAC / SMACNA**: `S=2*(W+H)*L` (Ga24 ≤750, Ga22 ≤1350, Ga20 ≤2100, Ga18 >2100mm); bảo ôn +15%, tiêu âm 3–5m, cổ bạt; VCD, FD 72°C, MSD. ACH: WC/bếp 10–15, hầm xe 6/10, tạo áp thang 25–50 Pa. Nước ngưng 25–32mm PVC+Armaflex 9mm+P-trap; đồng ACR.
- **Điện 3D & ELV**: dây `(L_ngang+rơi+homerun)*1.10*N_ruột` (kiểm CPC theo TCVN/IEC). LED dây: 1 driver/7–10m. Hộp âm GI: 1/công tắc, ổ cắm, hộp sâu 20A/45A. Ống luồn/100m: 35 măng sông, 125 kẹp (@0.8m), 25 BESA, 1 lon 250ml/50m. Cáp SWA: +3m đầu cuối, 2 đầu cáp, 8 cos, giá đỡ `L/1.2+1`, chống cháy 2h. ELV: Cat6A `(L+3m rack+0.5m ổ)×1.05` (thùng 305m); FA (khói R=7.5m/80m², nhiệt 58°C, MCP ≤30m, FP200 ≤1500m); tiếp địa (cọc 5/8"-3/4", MEB); LPS (IEC 62305 lưới 10×10/20×20m, dây thoát sét 10–20m).

## 4. BOQ 5 sheet & Quy đổi gói

Xuất qua `doc__spec_to_xlsx` (công thức `=`, kiểm `doc__xlsx_audit` + `doc__ooxml_validate`):
1. `Executive_Summary`: tổng theo hệ, vật tư/nhân công, thành tiền.
2. `Space_Breakdown`: tầng, phòng, diện tích (`arch-qto`), số thiết bị.
3. `Fixtures_Specs_Rates`: mã (`E-MAT-01`/`M-MAT-01`), thông số, `Net | Waste% | Procurement`, đơn giá.
4. `Networks_3D_Risers`: Ngang, `Vertical Risers`, Rơi tường, `Net | Waste% | Procurement`.
5. `Fittings_Supports_Consumables`: phụ kiện, treo đỡ, hộp âm, vật tư phụ, quy tắc suy dẫn.

- **Đơn giá gói**: `=Pkg_Price/Pkg_Qty` (vd. PPR 4m, PVC 6m, ống điện 3m, Cat6 305m, đồng 15m, hộp âm 100) — hỏi xác nhận trước khi áp dụng.
- **Vệ sinh hồ sơ**: bỏ emoji và chuỗi nội bộ; dùng mã kỹ thuật chính thức, đánh dấu ô nhập liệu.

## 5. TAB, Kiểm thử & Bàn giao Checklist

- **Thử nghiệm**: áp lực cấp 10–15 bar/24h; thoát cột 3m/khói; Megger ≥1 MΩ; tiếp địa 1–5 Ω; trip RCD; CFM/Amps HVAC.
- **Bàn giao**: As-Built, O&M, bảo hành, vật tư dự phòng 2 năm.
