use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

use agent_harness::builtin::execute_doc_tool_with_workspace;
use agent_harness::doc_tools::execute_doc_tool;
use agent_harness::policy::PolicyEngine;
use agent_harness::skills::parse_skill_markdown;
use agent_harness::verifier::verify_files;
use agent_types::PermissionTier;
use serde_json::{Value, json};
use tempfile::TempDir;
use zip::ZipArchive;

fn quality_samples_xlsx_dir() -> PathBuf {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let repo_root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .unwrap_or(manifest_dir);
    repo_root.join("target").join("quality-samples").join("xlsx")
}

fn assert_clean_xlsx_deliverable(path: &Path, min_formulas: u64, required_snippets: &[&str]) {
    assert!(path.is_file(), "expected sample file at {}", path.display());
    let meta = fs::metadata(path).unwrap();
    assert!(
        meta.len() > 2_500,
        "expected non-trivial .xlsx (>2.5KB), got {} bytes at {}",
        meta.len(),
        path.display()
    );

    // 1. OOXML structural & relationship validation
    let val: Value = serde_json::from_str(
        &execute_doc_tool("doc__ooxml_validate", &json!({ "path": path }), 32_768).unwrap(),
    )
    .unwrap();
    assert_eq!(val["valid"], true, "doc__ooxml_validate failed for {}: {val}", path.display());
    assert!(
        val["errors"].as_array().unwrap().is_empty(),
        "unexpected ooxml errors: {val}"
    );
    assert!(
        val["warnings"].as_array().unwrap().is_empty(),
        "unexpected ooxml warnings: {val}"
    );

    // 2. Extended XLSX audit (0 formula errors, 0 uncached formulas, 0 empty sheets, 0 numbers-as-text, 0 placeholders)
    let audit: Value = serde_json::from_str(
        &execute_doc_tool("doc__xlsx_audit", &json!({ "path": path }), 32_768).unwrap(),
    )
    .unwrap();
    assert_eq!(audit["status"], "success", "doc__xlsx_audit failed for {}: {audit}", path.display());
    assert_eq!(audit["totalErrors"], 0, "formula errors in {}: {audit}", path.display());
    assert_eq!(audit["uncachedFormulas"], 0, "uncached formulas in {}: {audit}", path.display());
    assert_eq!(audit["emptySheets"], 0, "empty sheets in {}: {audit}", path.display());
    assert_eq!(
        audit["numbersStoredAsText"], 0,
        "numbers stored as text in {}: {audit}",
        path.display()
    );
    assert_eq!(
        audit["unresolvedPlaceholders"], 0,
        "unresolved placeholders in {}: {audit}",
        path.display()
    );
    assert!(
        audit["warnings"].as_array().unwrap().is_empty(),
        "unexpected audit warnings in {}: {audit}",
        path.display()
    );
    assert!(
        audit["totalFormulas"].as_u64().unwrap() >= min_formulas,
        "expected >= {min_formulas} formulas in {}, got {}",
        path.display(),
        audit["totalFormulas"]
    );

    // 3. Deterministic harness file verifier
    let issues = verify_files(&[path.to_string_lossy().to_string()]);
    assert!(
        issues.is_empty(),
        "verify_files reported issues for {}: {issues:?}",
        path.display()
    );

    // 4. Plain-text extraction verifies Vietnamese diacritics + precomputed cached totals
    let ext: Value = serde_json::from_str(
        &execute_doc_tool(
            "doc__extract_text",
            &json!({ "path": path, "max_chars": 64_000 }),
            64_000,
        )
        .unwrap(),
    )
    .unwrap();
    let content = ext["content"].as_str().unwrap();
    for snippet in required_snippets {
        assert!(
            content.contains(snippet),
            "extracted text of {} missing `{snippet}`:\n{content}",
            path.display()
        );
    }
}

#[test]
fn generate_deterministic_quality_xlsx_samples_and_verify_all_ooxml_invariants() {
    let out_dir = quality_samples_xlsx_dir();
    fs::create_dir_all(&out_dir).unwrap();

    // =========================================================================
    // Sample 1: 3-Sheet Corporate Financial Forecast & Valuation Model (VN/EN)
    // =========================================================================
    let sample_1 = out_dir.join("01_mo_hinh_tai_chinh_3_nam_vietnam.xlsx");
    // Sheet 1 ("Giả định & Đầu vào"): title (row 1) + subtitle (row 2) + header (row 3) -> rows[0] is row 4
    //   B4 = 0.145 (Rev growth), B5 = 0.38 (Gross margin), B6 = 0.185 (SG&A %), B7 = 0.20 (CIT tax), B8 = 0.105 (WACC)
    // Sheet 2 ("Kết quả Kinh doanh"): title (row 1) + subtitle (row 2) + header (row 3) -> rows[0] is row 4
    //   Row 4: Doanh thu thuần
    //   Row 5: Giá vốn hàng bán
    //   Row 6: Lợi nhuận gộp (=C4-C5)
    //   Row 7: Biên lợi nhuận gộp (=IF(C4=0,0,C6/C4))
    //   Row 8: Chi phí BH & QLDN (=ROUND(C4*'Giả định & Đầu vào'!$B$6, 2))
    //   Row 9: Lợi nhuận trước thuế EBT (=C6-C8)
    //   Row 10: Thuế TNDN (=IF(C9>0, ROUND(C9*'Giả định & Đầu vào'!$B$7, 2), 0))
    //   Row 11: Lợi nhuận sau thuế NPAT (=C9-C10)
    //   Row 12: Biên lợi nhuận ròng (=IF(C4=0,0,C11/C4))
    // Sheet 3 ("Độ nhạy & Định giá"): title (row 1) + header (row 2) -> rows[0] is row 3
    let res1 = execute_doc_tool_with_workspace(
        Some(&out_dir),
        "doc__spec_to_xlsx",
        &json!({
            "output_path": "01_mo_hinh_tai_chinh_3_nam_vietnam.xlsx",
            "spec": {
                "title": "Mô hình Dự phóng Tài chính & Định giá Doanh nghiệp 2025-2028",
                "author": "EAA Financial Engineering",
                "table_style": "financial",
                "font_name": "Arial",
                "font_size_pt": 10,
                "sheets": [
                    {
                        "name": "Giả định & Đầu vào",
                        "title": "BẢNG GIẢ ĐỊNH VĨ MÔ & ĐỘNG LỰC TĂNG TRƯỞNG (2025–2028)",
                        "subtitle": "Mã màu chuẩn: Xanh dương = Input | Đen = Công thức nội bộ | Xanh lá = Liên kết chéo | Nền vàng = Giả định trọng yếu",
                        "tab_color": "#1B365D",
                        "columns": [
                            { "header": "Tham số Mô hình", "width": 34 },
                            { "header": "Giá trị", "width": 16, "number_format": "percent" },
                            { "header": "Ngày hiệu lực", "width": 15, "number_format": "date" },
                            { "header": "Nguồn tham chiếu & Cơ sở (Source)", "width": 46 }
                        ],
                        "rows": [
                            [
                                "Tốc độ tăng trưởng doanh thu/năm",
                                { "value": 0.145, "role": "assumption" },
                                "2026-12-22",
                                "Source: Báo cáo Thường niên FY2025, tr.48 & Kế hoạch ĐHĐCĐ"
                            ],
                            [
                                "Biên lợi nhuận gộp mục tiêu",
                                { "value": 0.38, "role": "assumption" },
                                "2026-12-22",
                                "Source: BCTC Kiểm toán FY2025 — Thuyết minh số 24"
                            ],
                            [
                                "Tỷ lệ chi phí Bán hàng & QLDN / Doanh thu",
                                { "value": 0.185, "role": "assumption" },
                                "2026-12-22",
                                "Source: Trung bình lịch sử giai đoạn 2023–2025"
                            ],
                            [
                                "Thuế suất Thuế TNDN phổ thông",
                                { "value": 0.20, "role": "input" },
                                "2026-12-22",
                                "Source: Luật Thuế TNDN hiện hành tại Việt Nam (20%)"
                            ],
                            [
                                "Chi phí sử dụng vốn bình quân (WACC)",
                                { "value": 0.105, "role": "assumption" },
                                "2026-12-22",
                                "Source: Lãi suất TPCP 10Y + Phần bù rủi ro vốn cổ phần"
                            ],
                            [
                                "Vốn đầu tư ban đầu dự án mở rộng (Tỷ VNĐ)",
                                { "value": -420.0, "role": "input", "number_format": "decimal" },
                                "2026-01-01",
                                "Source: Nghị quyết HĐQT số 18/2025/NQ-HĐQT (CAPEX GĐ1)"
                            ]
                        ]
                    },
                    {
                        "name": "Kết quả Kinh doanh",
                        "title": "DỰ PHÓNG BÁO CÁO KẾT QUẢ KINH DOANH (ĐƠN VỊ: TỶ VNĐ)",
                        "subtitle": "Giai đoạn 2025A – 2028F | Mọi chỉ tiêu dự phóng tính tự động từ sheet Giả định & Đầu vào",
                        "tab_color": "#0F766E",
                        "freeze_cols": 1,
                        "columns": [
                            { "header": "Khoản mục (Tỷ VNĐ)", "width": 34 },
                            { "header": "2025", "width": 15, "number_format": "decimal" },
                            { "header": "2026", "width": 15, "number_format": "decimal" },
                            { "header": "2027", "width": 15, "number_format": "decimal" },
                            { "header": "2028", "width": 15, "number_format": "decimal" },
                            { "header": "Cộng 4 Năm", "width": 17, "number_format": "decimal" },
                            { "header": "Tăng trưởng 25-28", "width": 17, "number_format": "percent" }
                        ],
                        "rows": [
                            [
                                "Doanh thu thuần",
                                1250.0,
                                "=ROUND(B4*(1+'Giả định & Đầu vào'!$B$4), 2)",
                                "=ROUND(C4*(1+'Giả định & Đầu vào'!$B$4), 2)",
                                "=ROUND(D4*(1+'Giả định & Đầu vào'!$B$4), 2)",
                                "=SUM(B4:E4)",
                                "=IFERROR((E4-B4)/B4, 0)"
                            ],
                            [
                                "Giá vốn hàng bán (COGS)",
                                "=ROUND(B4*(1-'Giả định & Đầu vào'!$B$5), 2)",
                                "=ROUND(C4*(1-'Giả định & Đầu vào'!$B$5), 2)",
                                "=ROUND(D4*(1-'Giả định & Đầu vào'!$B$5), 2)",
                                "=ROUND(E4*(1-'Giả định & Đầu vào'!$B$5), 2)",
                                "=SUM(B5:E5)",
                                "=IFERROR((E5-B5)/B5, 0)"
                            ],
                            [
                                { "value": "Lợi nhuận gộp", "role": "total" },
                                { "formula": "=B4-B5", "role": "total" },
                                { "formula": "=C4-C5", "role": "total" },
                                { "formula": "=D4-D5", "role": "total" },
                                { "formula": "=E4-E5", "role": "total" },
                                { "formula": "=SUM(B6:E6)", "role": "total" },
                                { "formula": "=IFERROR((E6-B6)/B6, 0)", "role": "total", "number_format": "percent" }
                            ],
                            [
                                "Biên lợi nhuận gộp (%)",
                                { "formula": "=IF(B4=0, 0, B6/B4)", "number_format": "percent" },
                                { "formula": "=IF(C4=0, 0, C6/C4)", "number_format": "percent" },
                                { "formula": "=IF(D4=0, 0, D6/D4)", "number_format": "percent" },
                                { "formula": "=IF(E4=0, 0, E6/E4)", "number_format": "percent" },
                                { "formula": "=IF(F4=0, 0, F6/F4)", "number_format": "percent" },
                                { "formula": "=E7-B7", "number_format": "percent" }
                            ],
                            [
                                "Chi phí Bán hàng & QLDN (SG&A)",
                                "=ROUND(B4*'Giả định & Đầu vào'!$B$6, 2)",
                                "=ROUND(C4*'Giả định & Đầu vào'!$B$6, 2)",
                                "=ROUND(D4*'Giả định & Đầu vào'!$B$6, 2)",
                                "=ROUND(E4*'Giả định & Đầu vào'!$B$6, 2)",
                                "=SUM(B8:E8)",
                                "=IFERROR((E8-B8)/B8, 0)"
                            ],
                            [
                                "Lợi nhuận trước thuế (EBT)",
                                "=B6-B8",
                                "=C6-C8",
                                "=D6-D8",
                                "=E6-E8",
                                "=SUM(B9:E9)",
                                "=IFERROR((E9-B9)/B9, 0)"
                            ],
                            [
                                "Chi phí Thuế TNDN (20%)",
                                "=IF(B9>0, ROUND(B9*'Giả định & Đầu vào'!$B$7, 2), 0)",
                                "=IF(C9>0, ROUND(C9*'Giả định & Đầu vào'!$B$7, 2), 0)",
                                "=IF(D9>0, ROUND(D9*'Giả định & Đầu vào'!$B$7, 2), 0)",
                                "=IF(E9>0, ROUND(E9*'Giả định & Đầu vào'!$B$7, 2), 0)",
                                "=SUM(B10:E10)",
                                "=IFERROR((E10-B10)/B10, 0)"
                            ],
                            [
                                "Tổng cộng Lợi nhuận sau thuế (NPAT)",
                                "=B9-B10",
                                "=C9-C10",
                                "=D9-D10",
                                "=E9-E10",
                                "=SUM(B11:E11)",
                                "=IFERROR((E11-B11)/B11, 0)"
                            ],
                            [
                                "Biên lợi nhuận ròng (%)",
                                { "formula": "=IF(B4=0, 0, B11/B4)", "number_format": "percent" },
                                { "formula": "=IF(C4=0, 0, C11/C4)", "number_format": "percent" },
                                { "formula": "=IF(D4=0, 0, D11/D4)", "number_format": "percent" },
                                { "formula": "=IF(E4=0, 0, E11/E4)", "number_format": "percent" },
                                { "formula": "=IF(F4=0, 0, F11/F4)", "number_format": "percent" },
                                { "formula": "=E12-B12", "number_format": "percent" }
                            ]
                        ]
                    },
                    {
                        "name": "Độ nhạy & Định giá",
                        "title": "PHÂN TÍCH DÒNG TIỀN DỰ ÁN (NPV / IRR) & KỊCH BẢN ĐỊNH GIÁ",
                        "tab_color": "#334155",
                        "columns": [
                            { "header": "Kịch bản / Chỉ tiêu", "width": 30 },
                            { "header": "CF0 (2025)", "width": 14, "number_format": "decimal" },
                            { "header": "CF1 (2026)", "width": 14, "number_format": "decimal" },
                            { "header": "CF2 (2027)", "width": 14, "number_format": "decimal" },
                            { "header": "CF3 (2028)", "width": 14, "number_format": "decimal" },
                            { "header": "NPV (Tỷ VNĐ)", "width": 16, "number_format": "decimal" },
                            { "header": "IRR (%)", "width": 13, "number_format": "percent" },
                            { "header": "EV/EBITDA", "width": 13, "number_format": "multiple" }
                        ],
                        "rows": [
                            [
                                "Kịch bản Cơ sở (Base)",
                                "='Giả định & Đầu vào'!$B$9",
                                "='Kết quả Kinh doanh'!C11",
                                "='Kết quả Kinh doanh'!D11",
                                "='Kết quả Kinh doanh'!E11",
                                "=ROUND(B3 + NPV('Giả định & Đầu vào'!$B$8, C3:E3), 2)",
                                "=IRR(B3:E3)",
                                8.5
                            ],
                            [
                                "Kịch bản Tích cực (Bull +15%)",
                                "='Giả định & Đầu vào'!$B$9",
                                "=ROUND(C3*1.15, 2)",
                                "=ROUND(D3*1.15, 2)",
                                "=ROUND(E3*1.15, 2)",
                                "=ROUND(B4 + NPV('Giả định & Đầu vào'!$B$8, C4:E4), 2)",
                                "=IRR(B4:E4)",
                                10.2
                            ],
                            [
                                "Kịch bản Thận trọng (Bear -15%)",
                                "='Giả định & Đầu vào'!$B$9",
                                "=ROUND(C3*0.85, 2)",
                                "=ROUND(D3*0.85, 2)",
                                "=ROUND(E3*0.85, 2)",
                                "=ROUND(B5 + NPV('Giả định & Đầu vào'!$B$8, C5:E5), 2)",
                                "=IRR(B5:E5)",
                                6.8
                            ],
                            [
                                "Tra cứu NPV Kịch bản Cơ sở (INDEX/MATCH)",
                                null,
                                null,
                                null,
                                null,
                                "=INDEX(F3:F5, MATCH(\"Kịch bản Cơ sở (Base)\", A3:A5, 0))",
                                "=INDEX(G3:G5, MATCH(\"Kịch bản Cơ sở (Base)\", A3:A5, 0))",
                                "=AVERAGE(H3:H5)"
                            ]
                        ]
                    }
                ]
            }
        }),
        65_536,
    )
    .unwrap();
    let rep1: Value = serde_json::from_str(&res1).unwrap();
    assert_eq!(rep1["ok"], true);
    assert_eq!(rep1["sheet_count"], 3);
    assert_clean_xlsx_deliverable(
        &sample_1,
        35,
        &[
            "Giả định & Đầu vào",
            "Kết quả Kinh doanh",
            "Độ nhạy & Định giá",
            "1431.25", // 2026 Revenue = 1250 * 1.145
            "6196.43", // 4-year total revenue
            "966.65",  // 4-year total NPAT
            "208.39",  // Base-case NPV (and INDEX/MATCH lookup)
        ],
    );

    // =========================================================================
    // Sample 2: 3-Month World Oil Price Statistics & Monthly Rollup (Jobs 3d2c317c / 75983ac4)
    // =========================================================================
    let sample_2 = out_dir.join("02_thong_ke_gia_dau_3_thang_swot.xlsx");
    // Sheet 1 ("Dữ liệu Giá Dầu 3T"): title (row 1) + header (row 2) -> 13 weekly rows at rows 3..=15, summary at rows 16..=18
    // Sheet 2 ("Tổng hợp Tháng & Dự báo"): title (row 1) + header (row 2) -> monthly rows 3..=5, average row 6
    let res2 = execute_doc_tool_with_workspace(
        Some(&out_dir),
        "doc__spec_to_xlsx",
        &json!({
            "output_path": "02_thong_ke_gia_dau_3_thang_swot.xlsx",
            "spec": {
                "title": "Thống kê Diễn biến Giá Dầu Thế giới 3 Tháng (Q4/2026)",
                "table_style": "navy",
                "sheets": [
                    {
                        "name": "Dữ liệu Giá Dầu 3T",
                        "title": "THỐNG KÊ GIÁ DẦU WTI & BRENT THEO TUẦN (THÁNG 10 – THÁNG 12/2026)",
                        "columns": [
                            { "header": "Tuần", "width": 10, "align": "center" },
                            { "header": "Ngày chốt phiên", "width": 16, "number_format": "date" },
                            { "header": "Tháng", "width": 12, "align": "center" },
                            { "header": "WTI ($/bbl)", "width": 15, "number_format": "currency2" },
                            { "header": "Brent ($/bbl)", "width": 15, "number_format": "currency2" },
                            { "header": "Spread Brent-WTI ($)", "width": 20, "number_format": "currency2" },
                            { "header": "Biến động WTI (%)", "width": 18, "number_format": "percent2" }
                        ],
                        "rows": [
                            ["W01", "2026-10-02", "2026-10", 74.20, 78.10, "=E3-D3", 0.0],
                            ["W02", "2026-10-09", "2026-10", 75.85, 79.90, "=E4-D4", "=IFERROR((D4-D3)/D3, 0)"],
                            ["W03", "2026-10-16", "2026-10", 73.90, 77.80, "=E5-D5", "=IFERROR((D5-D4)/D4, 0)"],
                            ["W04", "2026-10-23", "2026-10", 76.40, 80.55, "=E6-D6", "=IFERROR((D6-D5)/D5, 0)"],
                            ["W05", "2026-10-30", "2026-10", 77.15, 81.30, "=E7-D7", "=IFERROR((D7-D6)/D6, 0)"],
                            ["W06", "2026-11-06", "2026-11", 78.60, 82.75, "=E8-D8", "=IFERROR((D8-D7)/D7, 0)"],
                            ["W07", "2026-11-13", "2026-11", 77.95, 82.10, "=E9-D9", "=IFERROR((D9-D8)/D8, 0)"],
                            ["W08", "2026-11-20", "2026-11", 79.40, 83.65, "=E10-D10", "=IFERROR((D10-D9)/D9, 0)"],
                            ["W09", "2026-11-27", "2026-11", 80.10, 84.30, "=E11-D11", "=IFERROR((D11-D10)/D10, 0)"],
                            ["W10", "2026-12-04", "2026-12", 80.85, 85.05, "=E12-D12", "=IFERROR((D12-D11)/D11, 0)"],
                            ["W11", "2026-12-11", "2026-12", 81.25, 85.60, "=E13-D13", "=IFERROR((D13-D12)/D12, 0)"],
                            ["W12", "2026-12-18", "2026-12", 82.10, 86.45, "=E14-D14", "=IFERROR((D14-D13)/D13, 0)"],
                            ["W13", "2026-12-21", "2026-12", 81.73, 86.05, "=E15-D15", "=IFERROR((D15-D14)/D14, 0)"],
                            [
                                { "value": "Trung bình 13 tuần", "role": "total" },
                                "",
                                "Q4/2026",
                                { "formula": "=ROUND(AVERAGE(D3:D15), 2)", "role": "total" },
                                { "formula": "=ROUND(AVERAGE(E3:E15), 2)", "role": "total" },
                                { "formula": "=ROUND(AVERAGE(F3:F15), 2)", "role": "total" },
                                { "formula": "=IFERROR((D15-D3)/D3, 0)", "role": "total" }
                            ],
                            [
                                "Đỉnh cao nhất (MAX)",
                                "",
                                "Q4/2026",
                                "=MAX(D3:D15)",
                                "=MAX(E3:E15)",
                                "=MAX(F3:F15)",
                                "=MAX(G3:G15)"
                            ],
                            [
                                "Đáy thấp nhất (MIN)",
                                "",
                                "Q4/2026",
                                "=MIN(D3:D15)",
                                "=MIN(E3:E15)",
                                "=MIN(F3:F15)",
                                "=MIN(G3:G15)"
                            ]
                        ]
                    },
                    {
                        "name": "Tổng hợp Tháng & Dự báo",
                        "title": "TỔNG HỢP GIÁ TRUNG BÌNH THEO THÁNG & KỊCH BẢN Q1/2027",
                        "table_style": "teal",
                        "columns": [
                            { "header": "Kỳ thống kê", "width": 18 },
                            { "header": "Số phiên tuần", "width": 15, "number_format": "integer" },
                            { "header": "WTI TB ($/bbl)", "width": 17, "number_format": "currency2" },
                            { "header": "Brent TB ($/bbl)", "width": 17, "number_format": "currency2" },
                            { "header": "Spread TB ($/bbl)", "width": 18, "number_format": "currency2" },
                            { "header": "Nhận định xu hướng", "width": 38 }
                        ],
                        "rows": [
                            [
                                "2026-10",
                                "=COUNTIF('Dữ liệu Giá Dầu 3T'!$C$3:$C$15, A3)",
                                "=ROUND(AVERAGEIF('Dữ liệu Giá Dầu 3T'!$C$3:$C$15, A3, 'Dữ liệu Giá Dầu 3T'!$D$3:$D$15), 2)",
                                "=ROUND(AVERAGEIF('Dữ liệu Giá Dầu 3T'!$C$3:$C$15, A3, 'Dữ liệu Giá Dầu 3T'!$E$3:$E$15), 2)",
                                "=D3-C3",
                                "Tích lũy vùng đáy 74–77 USD/thùng"
                            ],
                            [
                                "2026-11",
                                "=COUNTIF('Dữ liệu Giá Dầu 3T'!$C$3:$C$15, A4)",
                                "=ROUND(AVERAGEIF('Dữ liệu Giá Dầu 3T'!$C$3:$C$15, A4, 'Dữ liệu Giá Dầu 3T'!$D$3:$D$15), 2)",
                                "=ROUND(AVERAGEIF('Dữ liệu Giá Dầu 3T'!$C$3:$C$15, A4, 'Dữ liệu Giá Dầu 3T'!$E$3:$E$15), 2)",
                                "=D4-C4",
                                "Phục hồi nhờ OPEC+ gia hạn cắt giảm sản lượng"
                            ],
                            [
                                "2026-12",
                                "=COUNTIF('Dữ liệu Giá Dầu 3T'!$C$3:$C$15, A5)",
                                "=ROUND(AVERAGEIF('Dữ liệu Giá Dầu 3T'!$C$3:$C$15, A5, 'Dữ liệu Giá Dầu 3T'!$D$3:$D$15), 2)",
                                "=ROUND(AVERAGEIF('Dữ liệu Giá Dầu 3T'!$C$3:$C$15, A5, 'Dữ liệu Giá Dầu 3T'!$E$3:$E$15), 2)",
                                "=D5-C5",
                                "Kiểm định vùng kháng cự 82–86 USD/thùng mùa đông"
                            ],
                            [
                                "Tổng cộng / Bình quân Quý",
                                "=SUM(B3:B5)",
                                "=ROUND(AVERAGE(C3:C5), 2)",
                                "=ROUND(AVERAGE(D3:D5), 2)",
                                "=D6-C6",
                                "Xu hướng tăng ổn định +10.15% trong Q4/2026"
                            ]
                        ]
                    }
                ]
            }
        }),
        65_536,
    )
    .unwrap();
    let rep2: Value = serde_json::from_str(&res2).unwrap();
    assert_eq!(rep2["ok"], true);
    assert_clean_xlsx_deliverable(
        &sample_2,
        40,
        &[
            "Dữ liệu Giá Dầu 3T",
            "Tổng hợp Tháng & Dự báo",
            "75.5",   // Oct 2026 WTI average = (74.2+75.85+73.9+76.4+77.15)/5 = 75.5
            "81.48",  // Dec 2026 WTI average = (80.85+81.25+82.1+81.73)/4 = 81.4825 -> 81.48
        ],
    );

    // =========================================================================
    // Sample 3: Engineering Equipment Takeoff & BOQ Budget (Jobs 47ec7f9c / 59860d49)
    // =========================================================================
    let sample_3 = out_dir.join("03_boq_du_toan_thiet_bi_ky_thuat.xlsx");
    // Sheet 1 ("BOQ Thiết bị Chính"): title (row 1) + header (row 2) -> 8 items at rows 3..=10,
    //   Row 11: Cộng trước thuế (=SUM(G3:G10)), Row 12: Thuế VAT 8%, Row 13: GRAND TOTAL
    // Sheet 2 ("Tổng hợp Nhóm Thiết bị"): title (row 1) + header (row 2) -> 3 groups rows 3..=5, Total row 6
    let res3 = execute_doc_tool_with_workspace(
        Some(&out_dir),
        "doc__spec_to_xlsx",
        &json!({
            "output_path": "03_boq_du_toan_thiet_bi_ky_thuat.xlsx",
            "spec": {
                "title": "Bảng Bóc tách Khối lượng & Dự toán Thiết bị Kỹ thuật (BOQ/QTO)",
                "table_style": "slate",
                "sheets": [
                    {
                        "name": "BOQ Thiết bị Chính",
                        "title": "BẢNG BÓC TÁCH KHỐI LƯỢNG & DỰ TOÁN THIẾT BỊ TRẠM BƠM (BẢN VẼ 68023O00)",
                        "columns": [
                            { "header": "STT", "width": 8, "align": "center", "number_format": "integer" },
                            { "header": "Mã hiệu", "width": 16 },
                            { "header": "Hạng mục & Quy cách Kỹ thuật", "width": 38 },
                            { "header": "Nhóm", "width": 16 },
                            { "header": "ĐVT", "width": 10, "align": "center" },
                            { "header": "Khối lượng", "width": 13, "number_format": "decimal" },
                            { "header": "Đơn giá (VNĐ)", "width": 18, "number_format": "vnd" },
                            { "header": "Thành tiền (VNĐ)", "width": 22, "number_format": "vnd" },
                            { "header": "Tỷ trọng (%)", "width": 14, "number_format": "percent" }
                        ],
                        "rows": [
                            [1, "PMP-101A", "Bơm ly tâm trục ngang Q=180m3/h, H=45m, 37kW", "Thiết bị động lực", "Bộ", 2, 185000000, "=F3*G3", "=IF($H$11=0, 0, H3/$H$11)"],
                            [2, "VLV-201", "Van cổng mặt bích DN200 PN16 thân gang dẻo", "Van & Phụ kiện", "Cái", 6, 14500000, "=F4*G4", "=IF($H$11=0, 0, H4/$H$11)"],
                            [3, "VLV-202", "Van một chiều lá lật DN200 PN16 chống va", "Van & Phụ kiện", "Cái", 2, 19800000, "=F5*G5", "=IF($H$11=0, 0, H5/$H$11)"],
                            [4, "PIP-301", "Ống thép đúc tiêu chuẩn ASTM A106 Gr.B DN200", "Đường ống", "Mét", 84.5, 1650000, "=F6*G6", "=IF($H$11=0, 0, H6/$H$11)"],
                            [5, "PIP-302", "Bích thép hàn cổ ANSI B16.5 Class 150 DN200", "Đường ống", "Cái", 24, 980000, "=F7*G7", "=IF($H$11=0, 0, H7/$H$11)"],
                            [6, "INS-401", "Đồng hồ đo lưu lượng điện từ DN200 IP68", "Đo lường & ĐK", "Bộ", 2, 46000000, "=F8*G8", "=IF($H$11=0, 0, H8/$H$11)"],
                            [7, "INS-402", "Cảm biến áp suất 0–16 bar ngõ ra 4–20mA HART", "Đo lường & ĐK", "Bộ", 4, 8900000, "=F9*G9", "=IF($H$11=0, 0, H9/$H$11)"],
                            [8, "PNL-501", "Tủ điện điều khiển biến tần 2x37kW PLC + HMI", "Đo lường & ĐK", "Tủ", 1, 215000000, "=F10*G10", "=IF($H$11=0, 0, H10/$H$11)"],
                            [
                                { "value": "", "role": "total" },
                                { "value": "SUBTOTAL", "role": "total" },
                                { "value": "Cộng giá trị thiết bị trước thuế", "role": "total" },
                                { "value": "", "role": "total" },
                                { "value": "", "role": "total" },
                                { "formula": "=SUM(F3:F10)", "role": "total" },
                                { "value": "", "role": "total" },
                                { "formula": "=SUM(H3:H10)", "role": "total" },
                                { "formula": "=SUM(I3:I10)", "role": "total" }
                            ],
                            [
                                "",
                                "VAT-08",
                                "Thuế Giá trị Gia tăng (VAT 8%)",
                                "",
                                "",
                                "",
                                { "value": 0.08, "number_format": "percent", "role": "input" },
                                "=ROUND(H11*G12, 0)",
                                ""
                            ],
                            [
                                { "value": "", "role": "total" },
                                { "value": "GRAND_TOTAL", "role": "total" },
                                { "value": "TỔNG CỘNG DỰ TOÁN SAU THUẾ (GRAND TOTAL)", "role": "total" },
                                { "value": "", "role": "total" },
                                { "value": "", "role": "total" },
                                { "value": "", "role": "total" },
                                { "value": "", "role": "total" },
                                { "formula": "=H11+H12", "role": "total" },
                                { "value": 1.0, "role": "total", "number_format": "percent" }
                            ]
                        ]
                    },
                    {
                        "name": "Tổng hợp Nhóm Thiết bị",
                        "title": "TỔNG HỢP CHI PHÍ THEO NHÓM HẠNG MỤC KỸ THUẬT",
                        "table_style": "forest",
                        "columns": [
                            { "header": "Nhóm Hạng mục", "width": 26 },
                            { "header": "Số dòng BOQ", "width": 15, "number_format": "integer" },
                            { "header": "Giá trị trước thuế (VNĐ)", "width": 24, "number_format": "vnd" },
                            { "header": "Tỷ trọng (%)", "width": 15, "number_format": "percent" }
                        ],
                        "rows": [
                            [
                                "Thiết bị động lực",
                                "=COUNTIF('BOQ Thiết bị Chính'!$D$3:$D$10, A3)",
                                "=SUMIF('BOQ Thiết bị Chính'!$D$3:$D$10, A3, 'BOQ Thiết bị Chính'!$H$3:$H$10)",
                                "=IF($C$7=0, 0, C3/$C$7)"
                            ],
                            [
                                "Van & Phụ kiện",
                                "=COUNTIF('BOQ Thiết bị Chính'!$D$3:$D$10, A4)",
                                "=SUMIF('BOQ Thiết bị Chính'!$D$3:$D$10, A4, 'BOQ Thiết bị Chính'!$H$3:$H$10)",
                                "=IF($C$7=0, 0, C4/$C$7)"
                            ],
                            [
                                "Đường ống",
                                "=COUNTIF('BOQ Thiết bị Chính'!$D$3:$D$10, A5)",
                                "=SUMIF('BOQ Thiết bị Chính'!$D$3:$D$10, A5, 'BOQ Thiết bị Chính'!$H$3:$H$10)",
                                "=IF($C$7=0, 0, C5/$C$7)"
                            ],
                            [
                                "Đo lường & ĐK",
                                "=COUNTIF('BOQ Thiết bị Chính'!$D$3:$D$10, A6)",
                                "=SUMIF('BOQ Thiết bị Chính'!$D$3:$D$10, A6, 'BOQ Thiết bị Chính'!$H$3:$H$10)",
                                "=IF($C$7=0, 0, C6/$C$7)"
                            ],
                            [
                                "Tổng cộng toàn trạm",
                                "=SUM(B3:B6)",
                                "=SUM(C3:C6)",
                                "=SUM(D3:D6)"
                            ]
                        ]
                    }
                ]
            }
        }),
        65_536,
    )
    .unwrap();
    let rep3: Value = serde_json::from_str(&res3).unwrap();
    assert_eq!(rep3["ok"], true);
    assert_clean_xlsx_deliverable(
        &sample_3,
        30,
        &[
            "BOQ Thiết bị Chính",
            "Tổng hợp Nhóm Thiết bị",
            "1002145000",
            "80171600",
            "1082316600",
        ],
    );

    // Confirm exact subtotal & grand total in Sample 3 via doc__extract_text
    let ext3: Value = serde_json::from_str(
        &execute_doc_tool("doc__extract_text", &json!({ "path": sample_3 }), 32_768).unwrap(),
    )
    .unwrap();
    let body3 = ext3["content"].as_str().unwrap();
    // 370_000_000 + 87_000_000 + 39_600_000 + 139_425_000 + 23_520_000 + 92_000_000 + 35_600_000 + 215_000_000 = 1_002_145_000
    // VAT 8% = 80_171_600 -> GRAND TOTAL = 1_082_316_600
    assert!(body3.contains("1002145000"), "missing subtotal 1002145000:\n{body3}");
    assert!(body3.contains("80171600"), "missing VAT 80171600:\n{body3}");
    assert!(body3.contains("1082316600"), "missing GRAND TOTAL 1082316600:\n{body3}");

    // Verify cell G12 (VAT 8% = 0.08 inside VND column G) uses explicit percentage numFmt `0.0%`, not VND `₫`
    let mut z3 = ZipArchive::new(File::open(&sample_3).unwrap()).unwrap();
    let mut sh3_xml = String::new();
    z3.by_name("xl/worksheets/sheet1.xml")
        .unwrap()
        .read_to_string(&mut sh3_xml)
        .unwrap();
    let mut st3_xml = String::new();
    z3.by_name("xl/styles.xml")
        .unwrap()
        .read_to_string(&mut st3_xml)
        .unwrap();
    let g12_pos = sh3_xml.find("<c r=\"G12\" s=\"").expect("G12 cell with style");
    let after_s = &sh3_xml[g12_pos + "<c r=\"G12\" s=\"".len()..];
    let xf_idx: usize = after_s[..after_s.find('"').unwrap()].parse().unwrap();
    let cell_xfs_sec = st3_xml
        .split("<cellXfs")
        .nth(1)
        .unwrap()
        .split("</cellXfs>")
        .next()
        .unwrap();
    let xf_tags: Vec<&str> = cell_xfs_sec.split("<xf ").skip(1).collect();
    let g12_xf = xf_tags[xf_idx];
    let nf_after = &g12_xf[g12_xf.find("numFmtId=\"").unwrap() + "numFmtId=\"".len()..];
    let g12_num_fmt_id = &nf_after[..nf_after.find('"').unwrap()];
    let expected_nf_tag = format!("<numFmt numFmtId=\"{g12_num_fmt_id}\" formatCode=\"0.0%\"/>");
    assert!(
        st3_xml.contains(&expected_nf_tag),
        "expected G12 style index {xf_idx} (numFmtId={g12_num_fmt_id}) to map to `0.0%`, styles.xml:\n{st3_xml}"
    );

    // =========================================================================
    // Sample 4: Direct CSV -> Styled XLSX Conversion (`csv_path`)
    // =========================================================================
    let tmp = TempDir::new().unwrap();
    let csv_src = tmp.path().join("equipment_inventory.csv");
    fs::write(
        &csv_src,
        "Mã vật tư,Tên vật tư,Năm SX,Ngày nhập,Số lượng,Đơn giá USD,Thành tiền USD\n\
         00105,Cảm biến nhiệt độ PT100,2026,2026-12-10,12,145.50,=E2*F2\n\
         00208,Bộ chuyển đổi tín hiệu 4-20mA,2026,2026-12-15,8,210.00,=E3*F3\n\
         ,Tổng cộng,,,=SUM(E2:E3),,=SUM(G2:G3)\n",
    )
    .unwrap();
    let sample_4 = out_dir.join("04_chuyen_doi_csv_danh_muc_vat_tu.xlsx");
    let res4 = execute_doc_tool_with_workspace(
        Some(&out_dir),
        "doc__spec_to_xlsx",
        &json!({
            "csv_path": csv_src.to_string_lossy(),
            "output_path": "04_chuyen_doi_csv_danh_muc_vat_tu.xlsx",
            "title": "Danh mục Vật tư Nhập kho",
            "table_style": "minimal"
        }),
        32_768,
    )
    .unwrap();
    let rep4: Value = serde_json::from_str(&res4).unwrap();
    assert_eq!(rep4["ok"], true);
    assert_clean_xlsx_deliverable(&sample_4, 4, &["00105", "3426"]); // 12*145.5 + 8*210 = 1746 + 1680 = 3426

    // Inspect XML of Sample 4 to verify leading-zero code "00105" and year "2026" stayed shared strings while numbers stayed numeric
    let mut z4 = ZipArchive::new(File::open(&sample_4).unwrap()).unwrap();
    let mut sst4 = String::new();
    z4.by_name("xl/sharedStrings.xml")
        .unwrap()
        .read_to_string(&mut sst4)
        .unwrap();
    assert!(sst4.contains("<t>00105</t>"));
    assert!(sst4.contains("<t>2026</t>"));
    assert!(!sst4.contains("<t>145.5</t>"));
}

#[test]
fn upgraded_xlsx_skill_v230_fits_context_cap_and_maps_anthropic_rules_to_eaa_tools() {
    let skill_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../skills/document-skills/xlsx/SKILL.md");
    let raw = fs::read_to_string(&skill_path).unwrap();
    let (fm, body) = parse_skill_markdown(&raw, Some("xlsx")).unwrap();

    assert_eq!(fm.name, "xlsx");
    assert_eq!(fm.version, "2.3.0");
    assert!(fm.enabled);
    assert!(fm.allowed_tools.iter().any(|t| t == "doc__spec_to_xlsx"));
    assert!(fm.allowed_tools.iter().any(|t| t == "doc__xlsx_audit"));

    let body_chars = body.trim().chars().count();
    assert!(
        body_chars < 3_800,
        "xlsx SKILL.md body must stay under 3,800 chars (MAX_SINGLE_SKILL_BODY_CHARS = 4,000), got {body_chars}"
    );

    // Must contain core Anthropic modeling & EAA anti-hallucination guidance
    for required in [
        "doc__spec_to_xlsx",
        "doc__xlsx_audit",
        "doc__ooxml_validate",
        "doc__extract_text",
        "#0000FF",
        "#008000",
        "Source:",
        "XLOOKUP",
        "INDEX",
        "unlock_raw_craft_tools",
        "numbersStoredAsText",
    ] {
        assert!(body.contains(required), "xlsx SKILL.md missing `{required}`");
    }

    // Must NOT leak non-existent Python/LibreOffice scripts into EAA prompt
    for banned_python in ["openpyxl", "recalc.py", "pip install", "soffice"] {
        assert!(
            !body.contains(banned_python),
            "xlsx SKILL.md must not reference unavailable tool `{banned_python}`"
        );
    }

    // Policy classifies doc__spec_to_xlsx as DraftWrite
    let policy = PolicyEngine::new(BTreeMap::new(), BTreeMap::new());
    assert_eq!(policy.classify("doc__spec_to_xlsx"), PermissionTier::DraftWrite);
}
