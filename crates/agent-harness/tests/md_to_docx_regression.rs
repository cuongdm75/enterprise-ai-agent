use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use agent_harness::builtin::{execute_doc_tool_with_workspace, execute_file_tool_with_workspace};
use agent_harness::doc_tools::execute_doc_tool;
use agent_harness::policy::{PolicyDecision, PolicyEngine};
use agent_harness::verifier::verify_files;
use agent_types::PermissionTier;
use serde_json::{Value, json};
use tempfile::TempDir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

const RICH_MARKDOWN_FIXTURE: &str = r#"# BÁO CÁO PHÂN TÍCH THỊ TRƯỜNG CHỨNG KHOÁN VIỆT NAM – TUẦN 14–21/12/2026

> **Lưu ý phương pháp:** Toàn bộ số liệu dưới đây được tổng hợp từ *nguồn công bố chính thức* (CafeF, VnEconomy, NHNN) và đã đối chiếu chéo.

## 1. Tóm tắt điều hành

Phiên giao dịch ngày 21/12/2026 ghi nhận **VN-Index giảm gần 25 điểm**, đưa chỉ số tiến sát ngưỡng hỗ trợ kỹ thuật *1.625 điểm* trong bối cảnh ***áp lực bán ròng tập trung tại nhóm bluechip***.

- **Chỉ số chính**: Lực cản tăng dần từ tuần 14–18/12 trước khi điều chỉnh mạnh đầu tuần 21/12.
  - Vùng kiểm định cầu ngắn hạn: `1.625` điểm.
  - Kháng cự gần nhất: `1.680` điểm.
- **Dòng vốn ngoại**: Một mã vốn hóa lớn ghi nhận lực bán ròng vượt **500 tỷ đồng** trong phiên.
- **Vĩ mô trong nước**: Tỷ giá liên ngân hàng tăng trở lại nhưng vẫn *thấp hơn đầu năm*; thu nhập bình quân vượt 10 triệu đồng/tháng.

## 2. Diễn biến thị trường và bảng số liệu

| Chỉ tiêu | Giá trị ghi nhận | Xu hướng tuần | Nguồn tham chiếu |
| :--- | ---: | :---: | :--- |
| **VN-Index (phiên 21/12)** | -25 điểm | Điều chỉnh | [CafeF](https://cafef.vn) |
| **Ngưỡng kiểm định kỹ thuật** | 1.625 điểm | Hỗ trợ | *VnEconomy* |
| **Bán ròng bluechip tiêu biểu** | -500 tỷ VNĐ | Khối ngoại bán | CafeF & sàn HOSE |
| **Tỷ giá liên ngân hàng** | Tăng trở lại | Thấp hơn đầu năm | VnEconomy |

## 3. Các yếu tố vĩ mô và tác động

### 3.1. Tỷ giá & Chính sách tiền tệ

Tỷ giá USD tự do duy trì thấp hơn giá niêm yết tại ngân hàng thương mại. Thuế quan không còn là yếu tố chi phối chính tâm lý ngắn hạn.

### 3.2. Yếu tố khu vực & quốc tế

Xuất khẩu công nghệ của Malaysia tăng trưởng mạnh, tạo *tín hiệu tích cực gián tiếp* cho chu kỳ công nghệ & xuất khẩu khu vực Đông Nam Á.

## 4. Rủi ro chính và kịch bản hành động

1. **Kịch bản cơ sở (60%)**: VN-Index giữ vững vùng `1.625` điểm và tích lũy thanh khoản thấp.
2. **Kịch bản thận trọng (40%)**: Áp lực bán ròng khối ngoại kéo dài khiến chỉ số lùi sâu hơn, cần quản trị tỷ lệ đòn bẩy chặt chẽ.

| Mức ưu tiên | Hành động khuyến nghị | Đối tượng áp dụng | KPI theo dõi |
| :---: | :--- | :--- | ---: |
| **Cao** | Giữ tỷ trọng tiền mặt tối thiểu 30% | Nhà đầu tư ngắn hạn | VN-Index >= 1.625 |
| **Trung bình** | Giải ngân từng phần nhóm đầu ngành | Nhà đầu tư trung hạn | Khối ngoại < 200 tỷ |

## 5. Quy tắc giám sát định lượng

```
IF vn_index < 1625 AND foreign_net_sell > 500_000_000_000:
    reduce_margin_exposure(target_equity_ratio=0.50)
```

---

## 6. Phụ lục nguồn tham chiếu

- [CafeF – Diễn biến VN-Index phiên 21/12/2026](https://cafef.vn/vn-index-21-12-2026.chn) (21/12/2026)
- [VnEconomy – Cập nhật tỷ giá & vĩ mô tuần 3 tháng 12](https://vneconomy.vn/ty-gia-21-12-2026.htm) (21/12/2026)
"#;

const LONG_EXECUTIVE_REPORT_MD: &str = r#"# BÁO CÁO CHIẾN LƯỢC VĨ MÔ & THỊ TRƯỜNG VỐN VIỆT NAM QUÝ IV/2026

> **Nhận định điều hành:** Áp lực tỷ giá và lãi suất quốc tế hạ nhiệt về cuối quý IV/2026 mở ra dư địa điều hành linh hoạt cho Ngân hàng Nhà nước, trong khi tăng trưởng lợi nhuận nhóm Ngân hàng – Công nghệ – Hạ tầng dẫn dắt chu kỳ định giá năm 2027.

## 1. Tóm tắt điều hành (Executive Summary)

Báo cáo tổng hợp diễn biến **Dầu thô Brent/WTI, Vàng quốc tế & SJC, Tỷ giá USD/VND, Lãi suất Fed (FOMC)** và tác động định lượng đến thị trường chứng khoán Việt Nam tính đến ngày **22/12/2026**:

- **Năng lượng hạ nhiệt ổn định CPI**: Giá dầu WTI giao dịch quanh **81,73 USD/thùng** và Brent ở mức **85,40 USD/thùng**, giảm 4,8% so với đỉnh quý III, giúp chi phí logistics và nguyên liệu đầu vào ngành sản xuất duy trì trong vùng kiểm soát.
- **Chính sách tiền tệ Fed & Tỷ giá**: Cục Dự trữ Liên bang Mỹ (Fed) duy trì biên độ lãi suất điều hành **4,00% – 4,25%**; tỷ giá liên ngân hàng USD/VND ổn định tại **25.410 VND/USD**, thu hẹp chênh lệch với thị trường tự do.
- **Vàng neo vùng đỉnh lịch sử**: Giá vàng giao ngay đạt **3.627,36 USD/oz** do nhu cầu dự trữ của các ngân hàng trung ương mới nổi, phản ánh tâm lý phòng vệ rủi ro địa chính trị toàn cầu.
- **Thị trường cổ phiếu nội địa**: VN-Index kiểm định thành công ngưỡng hỗ trợ **1.625 điểm** và hồi phục lên **1.638,5 điểm** với thanh khoản khớp lệnh bình quân đạt **21.450 tỷ đồng/phiên**.

## 2. Tổng hợp chỉ báo vĩ mô quốc tế & trong nước

### 2.1. Bảng đối chiếu chỉ số thị trường chủ chốt

| Chỉ tiêu vĩ mô / Tài sản | Giá trị ngày 22/12/2026 | Biến động tháng (%) | Biến động YoY (%) | Nguồn công bố |
| :--- | --- | --- | --- | :--- |
| **Dầu thô WTI (NYMEX)** | 81,73 USD/thùng | -2,15% | +3,40% | [EIA Energy](https://www.eia.gov) |
| **Dầu thô Brent (ICE)** | 85,40 USD/thùng | -1,85% | +3,95% | [Bloomberg Markets](https://www.bloomberg.com) |
| **Vàng giao ngay (XAU/USD)** | 3.627,36 USD/oz | +4,12% | +24,80% | [World Gold Council](https://www.gold.org) |
| **Tỷ giá trung tâm USD/VND** | 24.315 VND/USD | +0,18% | +1,65% | [Ngân hàng Nhà nước](https://www.sbv.gov.vn) |
| **Tỷ giá NHTM (Vietcombank)** | 25.410 VND/USD | +0,24% | +2,10% | Vietcombank Treasury |
| **Lãi suất điều hành Fed (FFR)** | 4,00% – 4,25% | -0,25% | -1,00% | Federal Reserve FOMC |
| **Lợi suất TPCP Việt Nam 10Y** | 2,86%/năm | +0,06% | +0,32% | HNX Bond Market |

### 2.2. Đánh giá kênh truyền dẫn vĩ mô vào Việt Nam

1. **Kênh chi phí nhập khẩu & Lạm phát (CPI)**: Với quy mô nhập khẩu xăng dầu và chất dẻo nguyên liệu lớn, vùng giá dầu Brent 82–86 USD/thùng giúp CPI bình quân năm 2026 của Việt Nam giữ ở mức **3,42%**, thấp hơn trần mục tiêu 4,0%–4,5% của Quốc hội.
2. **Kênh dòng vốn FDI & Chi phí vay ngoại tệ**: Việc Fed hạ tổng cộng 100 điểm cơ bản trong chu kỳ 2025–2026 kéo lãi suất vay USD doanh nghiệp giảm xuống vùng **5,6%–6,2%/năm**, hỗ trợ trực tiếp các doanh nghiệp hạ tầng năng lượng và hàng không có dư nợ ngoại tệ.
3. **Kênh thanh khoản hệ thống ngân hàng**: Tăng trưởng tín dụng toàn hệ thống tính đến 20/12/2026 ước đạt **14,8%**, tập trung vào sản xuất chế biến, xuất khẩu công nghệ và đầu tư công trọng điểm.

## 3. Phân tích SWOT thị trường vốn Việt Nam giai đoạn Q1/2027

| Nhóm phân tích | Nội dung đánh giá trọng tâm | Mức độ tác động |
| :--- | :--- | :---: |
| **Strengths (Điểm mạnh)** | - Tăng trưởng GDP năm 2026 ước đạt 6,85%, dẫn đầu khu vực ASEAN.<br>- Định giá P/E dự phóng 2027 của VN-Index ở mức 11,8 lần, chiết khấu 18% so với trung bình 5 năm.<br>- Hạ tầng giao dịch KRX vận hành ổn định, nâng năng lực thanh khoản cho lộ trình nâng hạng FTSE Emerging. | Rất tích cực |
| **Weaknesses (Điểm yếu)** | - Tỷ trọng nhà đầu tư cá nhân chiếm 82% giá trị giao dịch khiến biến động ngắn hạn nhạy cảm với tin đồn.<br>- Nguồn cung cổ phiếu niêm yết mới thuộc nhóm sản xuất công nghệ cao còn hạn chế. | Trung bình |
| **Opportunities (Cơ hội)** | - Dòng vốn ETF ngoại dự kiến đảo chiều mua ròng 600–900 triệu USD khi chênh lệch lãi suất USD-VND thu hẹp.<br>- Giải ngân đầu tư công năm 2027 tăng tốc tại các dự án cao tốc Bắc – Nam, sân bay Long Thành và lưới điện 500kV. | Cao |
| **Threats (Rủi ro)** | - Biến động chính sách thương mại & thuế quan chuỗi cung ứng toàn cầu.<br>- Rủi ro địa chính trị Trung Đông có thể đẩy giá cước vận tải biển tăng đột biến trong ngắn hạn. | Cần giám sát |

## 4. Phân bổ danh mục đầu tư khuyến nghị & ngân sách

### 4.1. Cơ cấu phân bổ tài sản mục tiêu Q1/2027

| Nhóm ngành / Tài sản | Tỷ trọng khuyến nghị (%) | Quy mô giải ngân (Tỷ VNĐ) | P/E dự phóng 2027 | Tăng trưởng EPS kỳ vọng |
| :--- | --- | --- | --- | --- |
| **Ngân hàng thương mại đầu ngành** | 32,0% | 160,0 | 8,9x | +18,5% |
| **Công nghệ thông tin & Bán dẫn** | 22,0% | 110,0 | 19,4x | +24,0% |
| **Khu công nghiệp & Logistics cảng** | 18,0% | 90,0 | 13,2x | +16,2% |
| **Năng lượng & Hạ tầng đầu tư công** | 13,0% | 65,0 | 12,1x | +15,0% |
| **Trái phiếu doanh nghiệp AAA & Tiền gửi** | 15,0% | 75,0 | — | +5,8% |
| **Tổng cộng** | 100,0% | 500,0 | 12,4x | +17,1% |

### 4.2. Nguyên tắc quản trị rủi ro định lượng

> **Kỷ luật danh mục:** Duy trì tỷ lệ tiền mặt và tài sản thu nhập cố định tối thiểu **15%**; kích hoạt cơ chế hạ đòn bẩy tự động nếu tỷ giá USD/VND vượt mốc **25.850** hoặc giá dầu Brent đóng cửa trên **94,0 USD/thùng** trong 3 phiên liên tiếp.

## 5. Rủi ro trọng yếu & Kế hoạch hành động

| Hạng mục hành động | Ưu tiên | Đơn vị phụ trách | Hạn hoàn thành | KPI nghiệm thu |
| :--- | :---: | :--- | :---: | :--- |
| Tái cơ cấu danh mục sang nhóm Ngân hàng & Công nghệ | Cao | Khối Quản lý Danh mục | 10/01/2027 | Hoàn tất giải ngân 270 tỷ VNĐ đúng vùng giá mục tiêu |
| Phòng vệ rủi ro tỷ giá kỳ hạn (FX Forward 3M) | Cao | Ban Nguồn vốn & FX | 15/01/2027 | Bảo hiểm >= 70% nghĩa vụ thanh toán USD quý I/2027 |
| Kiểm định sức chịu đựng thanh khoản (Stress Test) | Trung bình | Khối Quản trị Rủi ro | 20/01/2027 | Báo cáo VaR 99% duy trì dưới ngưỡng 3,5% NAV |
| Đánh giá định kỳ danh mục đầu tư công & KCN | Trung bình | Bộ phận Phân tích Ngành | 31/01/2027 | Cập nhật tiến độ giải ngân 12 dự án trọng điểm |

### 5.1. Thứ tự ưu tiên triển khai giải ngân Q1/2027

1. **Giải ngân nhóm Ngân hàng thương mại đầu ngành**: Ưu tiên tích lũy trước kỳ công bố kết quả kinh doanh kiểm toán năm 2026 với biên NIM phục hồi lên 3,65%.
2. **Gia tăng tỷ trọng Công nghệ thông tin & Bán dẫn**: Tập trung doanh nghiệp xuất khẩu phần mềm thị trường Nhật Bản – Hoa Kỳ có tăng trưởng backlog trên 25%/năm.
3. **Khóa lợi suất Trái phiếu AAA & phòng vệ FX**: Duy trì đệm thanh khoản tối thiểu 15% NAV để chủ động trước các nhịp rung lắc vĩ mô quốc tế.

## 6. Phụ lục nguồn dữ liệu đối soát

- [Ngân hàng Nhà nước Việt Nam – Thông cáo điều hành tỷ giá & thị trường mở tháng 12/2026](https://www.sbv.gov.vn)
- [Cơ quan Thông tin Năng lượng Hoa Kỳ (EIA) – Short-Term Energy Outlook 12/2026](https://www.eia.gov)
- [Hội đồng Vàng Thế giới (WGC) – Gold Demand Trends Q4/2026](https://www.gold.org)
"#;

fn create_styled_template_with_skeleton_body(path: &Path) {
    let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/>
  <Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>
  <Override PartName="/word/header1.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.header+xml"/>
  <Override PartName="/word/footer1.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.footer+xml"/>
</Types>"#;

    let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;

    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="header1.xml"/>
  <Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/footer" Target="footer1.xml"/>
</Relationships>"#;

    let styles_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:ascii="Palatino Linotype" w:hAnsi="Palatino Linotype" w:cs="Palatino Linotype"/><w:sz w:val="24"/></w:rPr></w:rPrDefault></w:docDefaults>
  <w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>
  <w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:rPr><w:b/><w:color w:val="8B0000"/></w:rPr></w:style>
  <w:style w:type="paragraph" w:styleId="Heading2"><w:name w:val="heading 2"/><w:rPr><w:b/><w:color w:val="003366"/></w:rPr></w:style>
  <w:style w:type="paragraph" w:styleId="Heading3"><w:name w:val="heading 3"/><w:rPr><w:b/></w:rPr></w:style>
  <w:style w:type="table" w:styleId="TableGrid"><w:name w:val="Table Grid"/></w:style>
</w:styles>"#;

    let header_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:p><w:r><w:t>CORPORATE CONFIDENTIAL HEADER</w:t></w:r></w:p>
</w:hdr>"#;

    let footer_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:ftr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:p><w:r><w:t>Corporate Footer Page 1</w:t></w:r></w:p>
</w:ftr>"#;

    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <w:body>
    <w:p><w:pPr><w:pStyle w:val="Heading1"/></w:pPr><w:r><w:t>SKELETON_PLACEHOLDER_HEADER</w:t></w:r></w:p>
    <w:p><w:r><w:t>chưa có dữ liệu công bố — &lt;&lt;Giá WTI Tháng 9&gt;&gt;</w:t></w:r></w:p>
    <w:p><w:r><w:t>Nguồn 1: Tiêu đề bài – ngày đăng DD/MM/YYYY</w:t></w:r></w:p>
    <w:sectPr>
      <w:headerReference w:type="default" r:id="rId2"/>
      <w:footerReference w:type="default" r:id="rId3"/>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1134" w:right="1134" w:bottom="1134" w:left="1134" w:header="720" w:footer="720" w:gutter="0"/>
    </w:sectPr>
  </w:body>
</w:document>"#;

    let file = File::create(path).unwrap();
    let mut zip = ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    for (name, content) in [
        ("[Content_Types].xml", content_types),
        ("_rels/.rels", root_rels),
        ("word/_rels/document.xml.rels", doc_rels),
        ("word/styles.xml", styles_xml),
        ("word/header1.xml", header_xml),
        ("word/footer1.xml", footer_xml),
        ("word/document.xml", doc_xml),
    ] {
        zip.start_file(name, opts).unwrap();
        zip.write_all(content.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
}

/// Builds a realistic `.dotx` corporate contract template whose placeholder tokens are split
/// across multiple `<w:r w:rsidR="...">` runs, `<w:proofErr/>` spellcheck markers, and
/// `<w:noBreakHyphen/>` tags across header, body paragraphs, table cells, and footer.
fn create_fragmented_contract_dotx_template(path: &Path) {
    let content_types = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types">
  <Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/>
  <Default Extension="xml" ContentType="application/xml"/>
  <Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.template.main+xml"/>
  <Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/>
  <Override PartName="/word/header1.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.header+xml"/>
  <Override PartName="/word/footer1.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.footer+xml"/>
</Types>"#;

    let root_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/>
</Relationships>"#;

    let doc_rels = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles" Target="styles.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/header" Target="header1.xml"/>
  <Relationship Id="rId3" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/footer" Target="footer1.xml"/>
</Relationships>"#;

    let styles_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:ascii="Times New Roman" w:hAnsi="Times New Roman" w:cs="Times New Roman" w:eastAsia="Times New Roman"/><w:sz w:val="26"/><w:szCs w:val="26"/><w:lang w:val="vi-VN"/></w:rPr></w:rPrDefault></w:docDefaults>
  <w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/></w:style>
  <w:style w:type="paragraph" w:styleId="Heading1"><w:name w:val="heading 1"/><w:pPr><w:keepNext/><w:spacing w:before="240" w:after="120"/><w:outlineLvl w:val="0"/></w:pPr><w:rPr><w:b/><w:color w:val="1F3864"/><w:sz w:val="32"/></w:rPr></w:style>
  <w:style w:type="paragraph" w:styleId="Heading2"><w:name w:val="heading 2"/><w:pPr><w:keepNext/><w:spacing w:before="200" w:after="80"/><w:outlineLvl w:val="1"/></w:pPr><w:rPr><w:b/><w:color w:val="2F5496"/><w:sz w:val="28"/></w:rPr></w:style>
  <w:style w:type="table" w:styleId="TableGrid"><w:name w:val="Table Grid"/></w:style>
</w:styles>"#;

    // Header splits `{{SO_HOP_DONG}}` across 3 runs + proofErr
    let header_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:hdr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:p>
    <w:pPr><w:pBdr><w:bottom w:val="single" w:sz="4" w:space="4" w:color="CBD5E1"/></w:pBdr><w:jc w:val="right"/></w:pPr>
    <w:r w:rsidR="0010"><w:rPr><w:b/><w:color w:val="475569"/><w:sz w:val="20"/></w:rPr><w:t xml:space="preserve">HỢP ĐỒNG DỊCH VỤ SỐ: {{SO_</w:t></w:r>
    <w:proofErr w:type="spellStart"/>
    <w:r w:rsidR="0011"><w:rPr><w:b/><w:color w:val="475569"/><w:sz w:val="20"/></w:rPr><w:t>HOP_</w:t></w:r>
    <w:proofErr w:type="spellEnd"/>
    <w:r w:rsidR="0012"><w:rPr><w:b/><w:color w:val="475569"/><w:sz w:val="20"/></w:rPr><w:t>DONG}}</w:t></w:r>
  </w:p>
</w:hdr>"#;

    let footer_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:ftr xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">
  <w:p>
    <w:pPr><w:pBdr><w:top w:val="single" w:sz="4" w:space="4" w:color="CBD5E1"/></w:pBdr><w:tabs><w:tab w:val="right" w:pos="9026"/></w:tabs></w:pPr>
    <w:r><w:rPr><w:color w:val="64748B"/><w:sz w:val="20"/></w:rPr><w:t xml:space="preserve">Bảo mật — Đối tác: {{</w:t></w:r>
    <w:r><w:rPr><w:color w:val="64748B"/><w:sz w:val="20"/></w:rPr><w:t>TEN_KHACH_HANG}}</w:t></w:r>
    <w:r><w:rPr><w:color w:val="64748B"/><w:sz w:val="20"/></w:rPr><w:tab/></w:r>
    <w:r><w:rPr><w:color w:val="64748B"/><w:sz w:val="20"/></w:rPr><w:t xml:space="preserve">Trang </w:t></w:r>
    <w:fldSimple w:instr=" PAGE "><w:r><w:t>1</w:t></w:r></w:fldSimple>
    <w:r><w:rPr><w:color w:val="64748B"/><w:sz w:val="20"/></w:rPr><w:t xml:space="preserve"> / </w:t></w:r>
    <w:fldSimple w:instr=" NUMPAGES "><w:r><w:t>1</w:t></w:r></w:fldSimple>
  </w:p>
</w:ftr>"#;

    let doc_xml = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <w:body>
    <w:p><w:pPr><w:pStyle w:val="Heading1"/><w:jc w:val="center"/></w:pPr><w:r><w:t>CỘNG HÒA XÃ HỘI CHỦ NGHĨA VIỆT NAM</w:t></w:r></w:p>
    <w:p><w:pPr><w:jc w:val="center"/></w:pPr><w:r><w:rPr><w:b/></w:rPr><w:t>Độc lập – Tự do – Hạnh phúc</w:t></w:r></w:p>
    <w:p><w:pPr><w:pStyle w:val="Heading1"/><w:jc w:val="center"/></w:pPr><w:r><w:t>HỢP ĐỒNG TRIỂN KHAI HỆ THỐNG AI DOANH NGHIỆP</w:t></w:r></w:p>
    <w:p>
      <w:pPr><w:jc w:val="center"/></w:pPr>
      <w:r><w:rPr><w:i/></w:rPr><w:t xml:space="preserve">Số: </w:t></w:r>
      <w:r><w:rPr><w:b/></w:rPr><w:t>{{SO_</w:t></w:r>
      <w:r><w:rPr><w:b/></w:rPr><w:t>HOP_DONG}}</w:t></w:r>
      <w:r><w:rPr><w:i/></w:rPr><w:t xml:space="preserve"> — Ký ngày </w:t></w:r>
      <w:r><w:rPr><w:b/></w:rPr><w:t>&lt;&lt;NGAY</w:t><w:noBreakHyphen/><w:t>KY&gt;&gt;</w:t></w:r>
    </w:p>
    <w:p><w:pPr><w:pStyle w:val="Heading2"/></w:pPr><w:r><w:t>ĐIỀU 1. THÔNG TIN CÁC BÊN THAM GIA HỢP ĐỒNG</w:t></w:r></w:p>
    <w:p>
      <w:r><w:rPr><w:b/></w:rPr><w:t xml:space="preserve">BÊN A (Khách hàng): </w:t></w:r>
      <w:r w:rsidR="00A1"><w:rPr><w:b/><w:color w:val="1F3864"/></w:rPr><w:t>{{TEN_</w:t></w:r>
      <w:proofErr w:type="spellStart"/>
      <w:r w:rsidR="00A2"><w:rPr><w:b/><w:color w:val="1F3864"/></w:rPr><w:t>KHACH_</w:t></w:r>
      <w:proofErr w:type="spellEnd"/>
      <w:r w:rsidR="00A3"><w:rPr><w:b/><w:color w:val="1F3864"/></w:rPr><w:t>HANG}}</w:t></w:r>
    </w:p>
    <w:p>
      <w:r><w:t xml:space="preserve">Đại diện hợp pháp: </w:t></w:r>
      <w:r><w:rPr><w:b/></w:rPr><w:t>[NGUOI_</w:t></w:r>
      <w:r><w:rPr><w:b/></w:rPr><w:t>DAI_DIEN]</w:t></w:r>
      <w:r><w:t xml:space="preserve"> — Địa chỉ trụ sở: </w:t></w:r>
      <w:r><w:t>{{DIA_CHI_KHACH_HANG}}</w:t></w:r>
    </w:p>
    <w:p>
      <w:r><w:rPr><w:b/></w:rPr><w:t xml:space="preserve">BÊN B (Đơn vị cung cấp): </w:t></w:r>
      <w:r><w:t>CÔNG TY CỔ PHẦN GIẢI PHÁP ENTERPRISE AI VIỆT NAM</w:t></w:r>
    </w:p>
    <w:p><w:pPr><w:pStyle w:val="Heading2"/></w:pPr><w:r><w:t>ĐIỀU 2. PHẠM VI CÔNG VIỆC &amp; GIÁ TRỊ THANH TOÁN</w:t></w:r></w:p>
    <w:tbl>
      <w:tblPr>
        <w:tblStyle w:val="TableGrid"/>
        <w:tblW w:w="9026" w:type="dxa"/>
        <w:tblBorders>
          <w:top w:val="single" w:sz="8" w:space="0" w:color="1F3864"/>
          <w:left w:val="single" w:sz="4" w:space="0" w:color="CBD5E1"/>
          <w:bottom w:val="single" w:sz="8" w:space="0" w:color="1F3864"/>
          <w:right w:val="single" w:sz="4" w:space="0" w:color="CBD5E1"/>
          <w:insideH w:val="single" w:sz="4" w:space="0" w:color="CBD5E1"/>
          <w:insideV w:val="single" w:sz="4" w:space="0" w:color="CBD5E1"/>
        </w:tblBorders>
        <w:tblLayout w:type="fixed"/>
      </w:tblPr>
      <w:tblGrid><w:gridCol w:w="4826"/><w:gridCol w:w="2000"/><w:gridCol w:w="2200"/></w:tblGrid>
      <w:tr>
        <w:trPr><w:tblHeader/></w:trPr>
        <w:tc><w:tcPr><w:tcW w:w="4826" w:type="dxa"/><w:shd w:val="clear" w:color="auto" w:fill="1F3864"/></w:tcPr><w:p><w:r><w:rPr><w:b/><w:color w:val="FFFFFF"/></w:rPr><w:t>Hạng mục triển khai</w:t></w:r></w:p></w:tc>
        <w:tc><w:tcPr><w:tcW w:w="2000" w:type="dxa"/><w:shd w:val="clear" w:color="auto" w:fill="1F3864"/></w:tcPr><w:p><w:pPr><w:jc w:val="center"/></w:pPr><w:r><w:rPr><w:b/><w:color w:val="FFFFFF"/></w:rPr><w:t>Thời hạn</w:t></w:r></w:p></w:tc>
        <w:tc><w:tcPr><w:tcW w:w="2200" w:type="dxa"/><w:shd w:val="clear" w:color="auto" w:fill="1F3864"/></w:tcPr><w:p><w:pPr><w:jc w:val="right"/></w:pPr><w:r><w:rPr><w:b/><w:color w:val="FFFFFF"/></w:rPr><w:t>Thành tiền (VNĐ)</w:t></w:r></w:p></w:tc>
      </w:tr>
      <w:tr>
        <w:tc><w:tcPr><w:tcW w:w="4826" w:type="dxa"/></w:tcPr><w:p><w:r><w:t>{{HANG_MUC_CHINH}}</w:t></w:r></w:p></w:tc>
        <w:tc><w:tcPr><w:tcW w:w="2000" w:type="dxa"/></w:tcPr><w:p><w:pPr><w:jc w:val="center"/></w:pPr><w:r><w:t>{{THOI_HAN_TRIEN_KHAI}}</w:t></w:r></w:p></w:tc>
        <w:tc><w:tcPr><w:tcW w:w="2200" w:type="dxa"/></w:tcPr><w:p><w:pPr><w:jc w:val="right"/></w:pPr><w:r><w:rPr><w:b/></w:rPr><w:t>${GIA_</w:t></w:r><w:r><w:rPr><w:b/></w:rPr><w:t>TRI_HD}</w:t></w:r></w:p></w:tc>
      </w:tr>
    </w:tbl>
    <w:p><w:pPr><w:spacing w:before="120" w:after="120"/></w:pPr><w:r><w:t xml:space="preserve">Điều khoản thanh toán: </w:t></w:r><w:r><w:t>{{DIEU_KHOAN_THANH_TOAN}}</w:t></w:r></w:p>
    <w:sectPr>
      <w:headerReference w:type="default" r:id="rId2"/>
      <w:footerReference w:type="default" r:id="rId3"/>
      <w:pgSz w:w="11906" w:h="16838"/>
      <w:pgMar w:top="1440" w:right="1440" w:bottom="1440" w:left="1440" w:header="720" w:footer="720" w:gutter="0"/>
    </w:sectPr>
  </w:body>
</w:document>"#;

    let file = File::create(path).unwrap();
    let mut zip = ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
    for (name, content) in [
        ("[Content_Types].xml", content_types),
        ("_rels/.rels", root_rels),
        ("word/_rels/document.xml.rels", doc_rels),
        ("word/styles.xml", styles_xml),
        ("word/header1.xml", header_xml),
        ("word/footer1.xml", footer_xml),
        ("word/document.xml", doc_xml),
    ] {
        zip.start_file(name, opts).unwrap();
        zip.write_all(content.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
}

#[test]
fn converts_rich_markdown_fixture_preserving_all_sections_headings_lists_tables_and_inline_styles()
{
    let tmp = TempDir::new().unwrap();
    let md_path = tmp.path().join("ghi_chu_nghien_cuu_thi_truong.md");
    fs::write(&md_path, RICH_MARKDOWN_FIXTURE).unwrap();

    let out_docx = tmp.path().join("Bao_cao_phan_tich_TTCK.docx");
    let raw_res = execute_doc_tool_with_workspace(
        Some(tmp.path()),
        "doc__markdown_to_docx",
        &json!({
            "markdown_path": "ghi_chu_nghien_cuu_thi_truong.md",
            "output_path": "Bao_cao_phan_tich_TTCK.docx",
            "header_text": "BÁO CÁO PHÂN TÍCH THỊ TRƯỜNG CHỨNG KHOÁN VIỆT NAM",
            "footer_page_numbers": true
        }),
        32_768,
    )
    .unwrap();

    let res: Value = serde_json::from_str(&raw_res).unwrap();
    assert_eq!(res["ok"], true);
    assert_eq!(res["used_template"], false);
    assert_eq!(res["headings"].as_u64().unwrap(), 9);
    assert_eq!(res["tables"].as_u64().unwrap(), 2);
    assert_eq!(res["list_items"].as_u64().unwrap(), 9);
    assert_eq!(res["code_blocks"].as_u64().unwrap(), 1);
    assert_eq!(res["blockquotes"].as_u64().unwrap(), 1);
    assert_eq!(res["hyperlinks"].as_u64().unwrap(), 3);

    let val: Value = serde_json::from_str(
        &execute_doc_tool(
            "doc__ooxml_validate",
            &json!({ "path": out_docx, "check_redlining": false }),
            16_384,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(val["valid"], true, "doc__ooxml_validate failed: {val}");
    assert_eq!(val["errors"].as_array().unwrap().len(), 0);
    assert_eq!(val["warnings"].as_array().unwrap().len(), 0);
    assert_eq!(val["stats"]["bodyTables"].as_u64().unwrap(), 2);
    assert!(val["stats"]["bodyChars"].as_u64().unwrap() > 1_000);

    let issues = verify_files(&[out_docx.to_string_lossy().to_string()]);
    assert!(issues.is_empty(), "verify_files reported issues: {issues:?}");

    let ext: Value = serde_json::from_str(
        &execute_doc_tool(
            "doc__extract_text",
            &json!({ "path": out_docx, "max_chars": 64_000 }),
            64_000,
        )
        .unwrap(),
    )
    .unwrap();
    let body_text = ext["content"].as_str().unwrap();
    for required_section in [
        "BÁO CÁO PHÂN TÍCH THỊ TRƯỜNG CHỨNG KHOÁN VIỆT NAM – TUẦN 14–21/12/2026",
        "Lưu ý phương pháp:",
        "1. Tóm tắt điều hành",
        "VN-Index giảm gần 25 điểm",
        "1.625",
        "500 tỷ đồng",
        "2. Diễn biến thị trường và bảng số liệu",
        "-500 tỷ VNĐ",
        "CafeF & sàn HOSE",
        "3. Các yếu tố vĩ mô và tác động",
        "3.1. Tỷ giá & Chính sách tiền tệ",
        "3.2. Yếu tố khu vực & quốc tế",
        "Xuất khẩu công nghệ của Malaysia tăng trưởng mạnh",
        "4. Rủi ro chính và kịch bản hành động",
        "Kịch bản cơ sở (60%)",
        "Kịch bản thận trọng (40%)",
        "Giữ tỷ trọng tiền mặt tối thiểu 30%",
        "5. Quy tắc giám sát định lượng",
        "reduce_margin_exposure(target_equity_ratio=0.50)",
        "6. Phụ lục nguồn tham chiếu",
        "VnEconomy – Cập nhật tỷ giá & vĩ mô tuần 3 tháng 12",
    ] {
        assert!(
            body_text.contains(required_section),
            "DOCX body missing expected content `{required_section}`:\n{body_text}"
        );
    }

    let mut archive = ZipArchive::new(File::open(&out_docx).unwrap()).unwrap();
    let mut doc_xml = String::new();
    archive
        .by_name("word/document.xml")
        .unwrap()
        .read_to_string(&mut doc_xml)
        .unwrap();
    assert!(doc_xml.contains("w:pStyle w:val=\"Heading1\""));
    assert!(doc_xml.contains("w:pStyle w:val=\"Heading2\""));
    assert!(doc_xml.contains("w:pStyle w:val=\"Heading3\""));
    assert!(doc_xml.contains("<w:numPr>"));
    assert!(doc_xml.contains("<w:tbl>"));
    assert!(doc_xml.contains("<w:b/>"));
    assert!(doc_xml.contains("<w:i/>"));
}

#[test]
fn template_docx_used_strictly_as_styling_replaces_skeleton_body_with_full_markdown() {
    let tmp = TempDir::new().unwrap();
    let tpl_path = tmp.path().join("template.docx");
    create_styled_template_with_skeleton_body(&tpl_path);

    let md_path = tmp.path().join("report.md");
    fs::write(&md_path, RICH_MARKDOWN_FIXTURE).unwrap();

    let out_docx = tmp.path().join("styled_report.docx");
    let raw_res = execute_doc_tool_with_workspace(
        Some(tmp.path()),
        "doc__markdown_to_docx",
        &json!({
            "markdown_path": "report.md",
            "output_path": "styled_report.docx",
            "template_path": "template.docx"
        }),
        32_768,
    )
    .unwrap();
    let res: Value = serde_json::from_str(&raw_res).unwrap();
    assert_eq!(res["ok"], true);
    assert_eq!(res["used_template"], true);

    let val: Value = serde_json::from_str(
        &execute_doc_tool(
            "doc__ooxml_validate",
            &json!({ "path": out_docx, "check_redlining": false }),
            16_384,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(val["valid"], true, "template-styled docx invalid: {val}");
    assert_eq!(val["errors"].as_array().unwrap().len(), 0);
    assert_eq!(val["warnings"].as_array().unwrap().len(), 0);

    let issues = verify_files(&[out_docx.to_string_lossy().to_string()]);
    assert!(issues.is_empty(), "verify_files reported issues: {issues:?}");

    let mut archive = ZipArchive::new(File::open(&out_docx).unwrap()).unwrap();
    let mut styles_xml = String::new();
    archive
        .by_name("word/styles.xml")
        .unwrap()
        .read_to_string(&mut styles_xml)
        .unwrap();
    let mut header_xml = String::new();
    archive
        .by_name("word/header1.xml")
        .unwrap()
        .read_to_string(&mut header_xml)
        .unwrap();
    let mut footer_xml = String::new();
    archive
        .by_name("word/footer1.xml")
        .unwrap()
        .read_to_string(&mut footer_xml)
        .unwrap();
    let mut doc_xml = String::new();
    archive
        .by_name("word/document.xml")
        .unwrap()
        .read_to_string(&mut doc_xml)
        .unwrap();

    assert!(styles_xml.contains("Palatino Linotype"));
    assert!(styles_xml.contains("8B0000"));
    assert!(header_xml.contains("CORPORATE CONFIDENTIAL HEADER"));
    assert!(footer_xml.contains("Corporate Footer Page 1"));
    assert!(doc_xml.contains("w:headerReference"));
    assert!(doc_xml.contains("w:footerReference"));
    assert!(doc_xml.contains("w:top=\"1134\""));

    for leaked in [
        "SKELETON_PLACEHOLDER_HEADER",
        "chưa có dữ liệu công bố",
        "Giá WTI Tháng 9",
        "Tiêu đề bài – ngày đăng DD/MM/YYYY",
    ] {
        assert!(
            !doc_xml.contains(leaked),
            "template skeleton text `{leaked}` leaked into output document.xml"
        );
    }

    let ext: Value = serde_json::from_str(
        &execute_doc_tool(
            "doc__extract_text",
            &json!({ "path": out_docx, "max_chars": 64_000 }),
            64_000,
        )
        .unwrap(),
    )
    .unwrap();
    let body_text = ext["content"].as_str().unwrap();
    for section in [
        "1. Tóm tắt điều hành",
        "2. Diễn biến thị trường và bảng số liệu",
        "3. Các yếu tố vĩ mô và tác động",
        "4. Rủi ro chính và kịch bản hành động",
        "5. Quy tắc giám sát định lượng",
        "6. Phụ lục nguồn tham chiếu",
    ] {
        assert!(
            body_text.contains(section),
            "template-styled output missing section `{section}`"
        );
    }
}

#[test]
fn verifier_catches_skeleton_placeholder_and_empty_body_in_deflated_docx() {
    let tmp = TempDir::new().unwrap();

    let skeleton_docx = tmp.path().join("skeleton.docx");
    create_styled_template_with_skeleton_body(&skeleton_docx);
    let skeleton_issues = verify_files(&[skeleton_docx.to_string_lossy().to_string()]);
    assert!(
        !skeleton_issues.is_empty(),
        "verifier must reject deflated .docx containing unresolved <<...>> / skeleton placeholders"
    );

    let empty_body_docx = tmp.path().join("empty_body.docx");
    {
        let file = File::create(&empty_body_docx).unwrap();
        let mut zip = ZipWriter::new(file);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        zip.start_file("[Content_Types].xml", opts).unwrap();
        zip.write_all(
            b"<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"/>",
        )
        .unwrap();
        zip.start_file("word/document.xml", opts).unwrap();
        zip.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body><w:p/><w:sectPr/></w:body></w:document>"#,
        )
        .unwrap();
        zip.finish().unwrap();
    }
    let empty_issues = verify_files(&[empty_body_docx.to_string_lossy().to_string()]);
    assert!(
        empty_issues
            .iter()
            .any(|i| i.message.contains("body is empty")),
        "verifier must reject deflated .docx with empty body, got: {empty_issues:?}"
    );
}

#[test]
fn policy_classifies_doc_markdown_to_docx_as_draft_write_with_workspace_guard() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    let outside = tmp.path().join("outside");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&outside).unwrap();

    let policy = PolicyEngine::new(BTreeMap::new(), BTreeMap::new());
    assert_eq!(
        policy.classify("doc__markdown_to_docx"),
        PermissionTier::DraftWrite
    );

    let ok_args = json!({
        "markdown_path": ws.join("notes.md").to_string_lossy(),
        "output_path": ws.join("report.docx").to_string_lossy(),
    });
    let (decision_ok, _) = policy
        .evaluate("doc__markdown_to_docx", &ok_args, &ws, None, false)
        .unwrap();
    assert!(
        matches!(decision_ok, PolicyDecision::SnapshotThenAllow { .. }),
        "expected SnapshotThenAllow inside workspace, got: {decision_ok:?}"
    );

    let bad_args = json!({
        "markdown_path": ws.join("notes.md").to_string_lossy(),
        "output_path": outside.join("escape.docx").to_string_lossy(),
    });
    let err = policy
        .evaluate("doc__markdown_to_docx", &bad_args, &ws, None, false)
        .expect_err("expected sandbox violation error outside workspace");
    assert!(
        err.contains("sandbox violation") || err.contains("outside workspace"),
        "unexpected error: {err}"
    );
}

#[test]
fn long_document_auto_generates_toc_bookmarks_hyperlinks_and_first_page_footer() {
    let tmp = TempDir::new().unwrap();
    let out_docx = tmp.path().join("reports/long_macro_report.docx");

    let raw_res = execute_doc_tool_with_workspace(
        Some(tmp.path()),
        "doc__markdown_to_docx",
        &json!({
            "markdown": LONG_EXECUTIVE_REPORT_MD,
            "output_path": "reports/long_macro_report.docx",
            "title": "Báo cáo Chiến lược Vĩ mô & Thị trường Vốn Việt Nam Q4/2026",
            "subtitle": "Ngày phát hành: 22/12/2026 | Đơn vị: Khối Nghiên cứu Chiến lược EAA",
            "header_text": "BÁO CÁO CHIẾN LƯỢC VĨ MÔ & THỊ TRƯỜNG VỐN VIỆT NAM Q4/2026",
            "footer_text": "Khối Nghiên cứu Chiến lược EAA — Lưu hành nội bộ",
            "footer_page_numbers": true
        }),
        65_536,
    )
    .unwrap();

    let res: Value = serde_json::from_str(&raw_res).unwrap();
    assert_eq!(res["ok"], true);
    assert!(
        res["toc_entries"].as_u64().unwrap() >= 8,
        "expected automatic TOC entries on long multi-section report: {res}"
    );
    assert!(res["hyperlinks"].as_u64().unwrap() >= 4);

    let val: Value = serde_json::from_str(
        &execute_doc_tool(
            "doc__ooxml_validate",
            &json!({ "path": out_docx, "check_redlining": false }),
            16_384,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(val["valid"], true, "ooxml_validate failed: {val}");
    assert_eq!(val["errors"].as_array().unwrap().len(), 0);
    assert_eq!(val["warnings"].as_array().unwrap().len(), 0);
    assert!(verify_files(&[out_docx.to_string_lossy().to_string()]).is_empty());

    let mut archive = ZipArchive::new(File::open(&out_docx).unwrap()).unwrap();
    let mut doc_xml = String::new();
    archive
        .by_name("word/document.xml")
        .unwrap()
        .read_to_string(&mut doc_xml)
        .unwrap();
    let mut settings_xml = String::new();
    archive
        .by_name("word/settings.xml")
        .unwrap()
        .read_to_string(&mut settings_xml)
        .unwrap();
    let mut rels_xml = String::new();
    archive
        .by_name("word/_rels/document.xml.rels")
        .unwrap()
        .read_to_string(&mut rels_xml)
        .unwrap();
    let mut footer_xml = String::new();
    archive
        .by_name("word/footer1.xml")
        .unwrap()
        .read_to_string(&mut footer_xml)
        .unwrap();

    assert!(doc_xml.contains("Table of Contents"));
    assert!(doc_xml.contains("MỤC LỤC"));
    assert!(doc_xml.contains("TOC \\o &quot;1-3&quot; \\h \\z \\u"));
    assert!(doc_xml.contains("w:leader=\"dot\" w:pos=\"9026\""));
    assert!(doc_xml.contains("w:bookmarkStart w:id=\"2\" w:name=\"_Toc1002\""));
    assert!(doc_xml.contains("w:hyperlink w:anchor=\"_Toc1002\""));
    assert!(doc_xml.contains("w:footerReference w:type=\"first\" r:id=\"rId7\""));
    assert!(doc_xml.contains("w:footerReference w:type=\"default\" r:id=\"rId7\""));
    assert!(settings_xml.contains("<w:updateFields w:val=\"true\"/>"));
    assert!(rels_xml.contains("Target=\"https://www.sbv.gov.vn\" TargetMode=\"External\""));
    assert!(footer_xml.contains("Khối Nghiên cứu Chiến lược EAA"));
    assert!(footer_xml.contains(" PAGE "));
    assert!(footer_xml.contains(" NUMPAGES "));
}

#[test]
fn template_fill_mode_coalesces_split_runs_across_body_tables_header_footer_and_dotx() {
    let tmp = TempDir::new().unwrap();
    let tpl_path = tmp.path().join("contract_template.dotx");
    create_fragmented_contract_dotx_template(&tpl_path);

    // 1. Missing placeholder must fail closed without creating an incomplete .docx
    let incomplete_out = tmp.path().join("incomplete_contract.docx");
    let err = execute_doc_tool_with_workspace(
        Some(tmp.path()),
        "doc__markdown_to_docx",
        &json!({
            "template_path": "contract_template.dotx",
            "output_path": "incomplete_contract.docx",
            "placeholders": {
                "SO_HOP_DONG": "HĐ-2026/12-EAA-09"
            }
        }),
        32_768,
    )
    .expect_err("expected missing placeholders in template to fail");
    assert!(err.contains("unresolved placeholder"), "unexpected err: {err}");
    assert!(!incomplete_out.exists());

    // 2. Full placeholder map fills header, body, table cells, and footer cleanly
    let filled_out = tmp.path().join("contracts/Hop_dong_EAA_FPT.docx");
    let raw_res = execute_doc_tool_with_workspace(
        Some(tmp.path()),
        "doc__markdown_to_docx",
        &json!({
            "template_path": "contract_template.dotx",
            "output_path": "contracts/Hop_dong_EAA_FPT.docx",
            "placeholders": {
                "SO_HOP_DONG": "HĐ-2026/12-EAA-09",
                "NGAY-KY": "22/12/2026",
                "TEN_KHACH_HANG": "CÔNG TY CỔ PHẦN FPT",
                "NGUOI_DAI_DIEN": "Ông Nguyễn Văn Khoa – Tổng Giám đốc",
                "DIA_CHI_KHACH_HANG": "Số 10 Phạm Văn Bạch, Cầu Giấy, Hà Nội",
                "HANG_MUC_CHINH": "Bản quyền & Triển khai nền tảng Enterprise AI Agent cho 500 người dùng",
                "THOI_HAN_TRIEN_KHAI": "90 ngày làm việc",
                "GIA_TRI_HD": "2.450.000.000",
                "DIEU_KHOAN_THANH_TOAN": "Tạm ứng 30% sau ký kết, 40% khi UAT, 30% khi nghiệm thu chính thức."
            }
        }),
        32_768,
    )
    .unwrap();

    let res: Value = serde_json::from_str(&raw_res).unwrap();
    assert_eq!(res["ok"], true);
    assert_eq!(res["mode"], "template_fill");
    assert_eq!(res["parts_modified"].as_u64().unwrap(), 3);
    assert!(res["placeholders_replaced"].as_u64().unwrap() >= 10);

    let val: Value = serde_json::from_str(
        &execute_doc_tool(
            "doc__ooxml_validate",
            &json!({ "path": filled_out, "check_redlining": false }),
            16_384,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(val["valid"], true, "filled contract invalid: {val}");
    assert!(verify_files(&[filled_out.to_string_lossy().to_string()]).is_empty());

    let mut archive = ZipArchive::new(File::open(&filled_out).unwrap()).unwrap();
    let mut ct_xml = String::new();
    archive
        .by_name("[Content_Types].xml")
        .unwrap()
        .read_to_string(&mut ct_xml)
        .unwrap();
    assert!(ct_xml.contains("wordprocessingml.document.main+xml"));
    assert!(!ct_xml.contains("wordprocessingml.template.main+xml"));

    let mut hdr_xml = String::new();
    archive
        .by_name("word/header1.xml")
        .unwrap()
        .read_to_string(&mut hdr_xml)
        .unwrap();
    assert!(hdr_xml.contains("HĐ-2026/12-EAA-09"));
    assert!(!hdr_xml.contains("SO_"));

    let ext: Value = serde_json::from_str(
        &execute_doc_tool(
            "doc__extract_text",
            &json!({ "path": filled_out, "max_chars": 32_000 }),
            32_000,
        )
        .unwrap(),
    )
    .unwrap();
    let body = ext["content"].as_str().unwrap();
    for expected in [
        "HĐ-2026/12-EAA-09",
        "22/12/2026",
        "CÔNG TY CỔ PHẦN FPT",
        "Ông Nguyễn Văn Khoa – Tổng Giám đốc",
        "2.450.000.000",
    ] {
        assert!(body.contains(expected), "missing `{expected}` in {body}");
    }
}

#[test]
fn rejects_skeleton_and_unresolved_placeholders_before_writing_docx() {
    let tmp = TempDir::new().unwrap();

    for (idx, stub_md) in [
        "# Báo cáo dầu\n\n1. Giá dầu Brent: [Giá] USD/bbl\n",
        "# Báo cáo tuần\n\nNguồn 1: CafeF – ngày đăng DD/MM/YYYY\n",
        "# Báo cáo TTCK\n\n## 1. Tóm tắt điều hành\nchưa có dữ liệu công bố\n",
        "# Báo cáo kinh tế (Ngày 22-12-2026 – Dữ liệu mẫu – Vui lòng cập nhật giá thực tế)\n",
        "# Báo cáo quý\n\nDự báo WTI: <<Giá WTI Tháng 9>> USD/thùng\n",
        "# Hợp đồng\n\nKính gửi {{TEN_DOANH_NGHIEP}},\n",
    ]
    .into_iter()
    .enumerate()
    {
        let out_name = format!("stub_{idx}.docx");
        let err = execute_doc_tool_with_workspace(
            Some(tmp.path()),
            "doc__markdown_to_docx",
            &json!({
                "markdown": stub_md,
                "output_path": out_name
            }),
            16_384,
        )
        .expect_err("expected stub markdown to be rejected");
        assert!(
            err.contains("unresolved placeholder or skeleton text"),
            "unexpected error for case #{idx}: {err}"
        );
        assert!(
            !tmp.path().join(&out_name).exists(),
            "stub file {out_name} must not exist on disk"
        );

        let write_name = format!("write_stub_{idx}.docx");
        assert!(
            execute_file_tool_with_workspace(
                Some(tmp.path()),
                "file__write_text",
                &json!({
                    "path": write_name,
                    "content": stub_md
                }),
                16_384,
            )
            .is_err()
        );
        assert!(!tmp.path().join(&write_name).exists());
    }
}

#[test]
fn recovers_llm_markdown_quirks_escaped_newlines_fenced_tables_bare_headings_and_numeric_alignment()
{
    let tmp = TempDir::new().unwrap();
    let quirky_llm_md = concat!(
        "BÁO CÁO ĐỐI SOÁT DANH MỤC ĐẦU TƯ NĂNG LƯỢNG QUÝ IV/2026\n\n",
        "1. Đánh giá tổng hợp\n\n",
        "Strengths (Điểm mạnh):\\n- Biên lợi nhuận lọc hóa dầu cải thiện 14,2% YoY.\\n- Dòng tiền hoạt động dương 4.850 tỷ đồng.\n\n",
        "1.1 Chi tiết danh mục tài sản\n\n",
        "```markdown\n",
        "| Danh mục tài sản | Trọng số (%) | Giá trị ròng (Tỷ VNĐ) | Ghi chú hành động |\n",
        "| --- | --- | --- | --- |\n",
        "| Điện khí LNG Nhơn Trạch | 45,0% | 1.350,0 | - Vận hành thương mại đúng tiến độ<br>- Hợp đồng PPA cố định |\n",
        "| Điện gió ngoài khơi Nam Bộ | 35,0% | 1.050,0 | - Hoàn tất đấu nối trạm 220kV<br>- Hệ số công suất đạt 41% |\n",
        "| Hạ tầng kho cảng LPG | 20,0% | 600,0 | • Công suất khai thác đạt 92%\\n• Đã khóa hợp đồng thuê 5 năm |\n",
        "| Tổng cộng | 100,0% | 3.000,0 | Danh mục đạt chuẩn IRR >= 13,8% |\n",
        "```\n"
    );

    let out_docx = tmp.path().join("quirky_recovered.docx");
    let raw_res = execute_doc_tool_with_workspace(
        Some(tmp.path()),
        "doc__markdown_to_docx",
        &json!({
            "markdown": quirky_llm_md,
            "output_path": "quirky_recovered.docx"
        }),
        32_768,
    )
    .unwrap();
    let res: Value = serde_json::from_str(&raw_res).unwrap();
    assert_eq!(res["ok"], true);
    assert_eq!(res["headings"].as_u64().unwrap(), 3);
    assert_eq!(res["tables"].as_u64().unwrap(), 1);
    assert_eq!(res["code_blocks"].as_u64().unwrap(), 0);
    assert_eq!(res["list_items"].as_u64().unwrap(), 2);

    let mut archive = ZipArchive::new(File::open(&out_docx).unwrap()).unwrap();
    let mut doc_xml = String::new();
    archive
        .by_name("word/document.xml")
        .unwrap()
        .read_to_string(&mut doc_xml)
        .unwrap();

    assert!(doc_xml.contains("w:pStyle w:val=\"Heading1\""));
    assert!(doc_xml.contains("w:pStyle w:val=\"Heading2\""));
    assert!(doc_xml.contains("w:pStyle w:val=\"Heading3\""));
    assert!(doc_xml.contains("<w:jc w:val=\"right\"/>"));
    assert!(doc_xml.contains("w:fill=\"E8EEF7\"")); // Bold highlighted Tổng cộng row
    assert!(!doc_xml.contains("\\n-"));
}

#[test]
fn separated_ordered_lists_emit_distinct_num_ids_with_start_override_one() {
    let tmp = TempDir::new().unwrap();
    let md = r#"# BÁO CÁO KỊCH BẢN & KHUYẾN NGHỊ ĐẦU TƯ

## 1. Kịch bản thị trường

1. **Kịch bản cơ sở (60%)**: VN-Index tích lũy quanh 1.635 điểm.
   - Dòng tiền nội duy trì trên 20.000 tỷ đồng/phiên.
   - Tỷ giá liên ngân hàng ổn định quanh 25.410 VND/USD.
2. **Kịch bản tích cực (25%)**: Bứt phá vùng 1.680 điểm nhờ khối ngoại mua ròng.
3. **Kịch bản thận trọng (15%)**: Kiểm định lại mốc hỗ trợ 1.600 điểm.

## 2. Khuyến nghị hành động

1. **Quản trị đòn bẩy**: Duy trì tỷ lệ margin dưới 30% NAV.
2. **Cơ cấu danh mục**: Ưu tiên nhóm Ngân hàng và Công nghệ đầu ngành.
3. **Theo dõi biến số vĩ mô**: Giám sát lợi suất DXY và giá dầu Brent hàng tuần.
"#;

    let extract_ordered_paragraph_num_ids = |doc_xml: &str, needle: &str| -> u32 {
        let pos = doc_xml
            .find(needle)
            .unwrap_or_else(|| panic!("missing `{needle}` in document.xml"));
        let p_start = doc_xml[..pos]
            .rfind("<w:p>")
            .expect("enclosing <w:p> for list item");
        let p_slice = &doc_xml[p_start..pos];
        let num_pat = "<w:numId w:val=\"";
        let n_start = p_slice
            .find(num_pat)
            .expect("<w:numId> inside ordered list item")
            + num_pat.len();
        let n_end = p_slice[n_start..].find('"').unwrap();
        p_slice[n_start..n_start + n_end].parse::<u32>().unwrap()
    };

    // 1. Standalone generation
    let out_standalone = tmp.path().join("ordered_lists_standalone.docx");
    let raw_res = execute_doc_tool_with_workspace(
        Some(tmp.path()),
        "doc__markdown_to_docx",
        &json!({
            "markdown": md,
            "output_path": "ordered_lists_standalone.docx"
        }),
        32_768,
    )
    .unwrap();
    let res: Value = serde_json::from_str(&raw_res).unwrap();
    assert_eq!(res["ok"], true);
    assert_eq!(res["list_items"].as_u64().unwrap(), 8);

    let val: Value = serde_json::from_str(
        &execute_doc_tool(
            "doc__ooxml_validate",
            &json!({ "path": out_standalone, "check_redlining": false }),
            16_384,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(val["valid"], true, "ooxml_validate failed: {val}");
    assert_eq!(val["errors"].as_array().unwrap().len(), 0);
    assert_eq!(val["warnings"].as_array().unwrap().len(), 0);

    let mut archive = ZipArchive::new(File::open(&out_standalone).unwrap()).unwrap();
    let mut doc_xml = String::new();
    archive
        .by_name("word/document.xml")
        .unwrap()
        .read_to_string(&mut doc_xml)
        .unwrap();
    let mut num_xml = String::new();
    archive
        .by_name("word/numbering.xml")
        .unwrap()
        .read_to_string(&mut num_xml)
        .unwrap();

    let list1_item1 = extract_ordered_paragraph_num_ids(&doc_xml, "Kịch bản cơ sở");
    let list1_item2 = extract_ordered_paragraph_num_ids(&doc_xml, "Kịch bản tích cực");
    let list1_item3 = extract_ordered_paragraph_num_ids(&doc_xml, "Kịch bản thận trọng");
    assert_eq!(
        list1_item1, list1_item2,
        "nested unordered sub-bullets must not break parent ordered list numId"
    );
    assert_eq!(list1_item2, list1_item3);

    let list2_item1 = extract_ordered_paragraph_num_ids(&doc_xml, "Quản trị đòn bẩy");
    let list2_item2 = extract_ordered_paragraph_num_ids(&doc_xml, "Cơ cấu danh mục");
    let list2_item3 = extract_ordered_paragraph_num_ids(&doc_xml, "Theo dõi biến số vĩ mô");
    assert_eq!(list2_item1, list2_item2);
    assert_eq!(list2_item2, list2_item3);
    assert_ne!(
        list1_item1, list2_item1,
        "separated top-level `1.` ordered lists must get distinct w:numId instances"
    );

    for num_id in [list1_item1, list2_item1] {
        let expected_num = format!(
            "<w:num w:numId=\"{num_id}\"><w:abstractNumId w:val=\"2\"/><w:lvlOverride w:ilvl=\"0\"><w:startOverride w:val=\"1\"/></w:lvlOverride></w:num>"
        );
        assert!(
            num_xml.contains(&expected_num),
            "numbering.xml missing startOverride=1 definition for numId={num_id}:\n{num_xml}"
        );
    }

    // 2. Template-styled generation (appending onto an existing template numbering.xml)
    let out_from_tpl = tmp.path().join("ordered_lists_from_tpl.docx");
    execute_doc_tool_with_workspace(
        Some(tmp.path()),
        "doc__markdown_to_docx",
        &json!({
            "markdown": md,
            "template_path": "ordered_lists_standalone.docx",
            "output_path": "ordered_lists_from_tpl.docx"
        }),
        32_768,
    )
    .unwrap();
    let tpl_val: Value = serde_json::from_str(
        &execute_doc_tool(
            "doc__ooxml_validate",
            &json!({ "path": out_from_tpl, "check_redlining": false }),
            16_384,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(tpl_val["valid"], true, "template ooxml_validate failed: {tpl_val}");
    assert_eq!(tpl_val["warnings"].as_array().unwrap().len(), 0);

    let mut tpl_archive = ZipArchive::new(File::open(&out_from_tpl).unwrap()).unwrap();
    let mut tpl_doc_xml = String::new();
    tpl_archive
        .by_name("word/document.xml")
        .unwrap()
        .read_to_string(&mut tpl_doc_xml)
        .unwrap();
    let mut tpl_num_xml = String::new();
    tpl_archive
        .by_name("word/numbering.xml")
        .unwrap()
        .read_to_string(&mut tpl_num_xml)
        .unwrap();
    let tpl_l1 = extract_ordered_paragraph_num_ids(&tpl_doc_xml, "Kịch bản cơ sở");
    let tpl_l2 = extract_ordered_paragraph_num_ids(&tpl_doc_xml, "Quản trị đòn bẩy");
    assert_ne!(tpl_l1, tpl_l2);
    assert!(tpl_num_xml.contains(&format!("<w:num w:numId=\"{tpl_l1}\">")));
    assert!(tpl_num_xml.contains(&format!("<w:num w:numId=\"{tpl_l2}\">")));
}

#[test]
fn generates_deterministic_quality_samples_for_verifier_inspection() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let workspace_root = manifest_dir
        .parent()
        .and_then(Path::parent)
        .expect("workspace root");
    let samples_dir = workspace_root
        .join("target")
        .join("quality-samples")
        .join("docx");
    fs::create_dir_all(&samples_dir).unwrap();

    let tmp_tpl = TempDir::new().unwrap();

    // Sample 1: Full multi-chapter Vietnamese Macro & Equity Strategy Report with Auto-TOC,
    // 3 rich financial tables (auto right-aligned numeric columns & Tổng cộng row), callouts,
    // external clickable hyperlinks, running header, and Page 1..N footer with page numbers.
    let sample_1 = samples_dir.join("01_Bao_cao_Vi_mo_TTCK_Viet_Nam_Q4_2026.docx");
    let res_1: Value = serde_json::from_str(
        &execute_doc_tool_with_workspace(
            Some(&samples_dir),
            "doc__markdown_to_docx",
            &json!({
                "markdown": LONG_EXECUTIVE_REPORT_MD,
                "output_path": "01_Bao_cao_Vi_mo_TTCK_Viet_Nam_Q4_2026.docx",
                "title": "Báo cáo Chiến lược Vĩ mô & Thị trường Vốn Việt Nam Quý IV/2026",
                "subtitle": "Ngày lập: 22/12/2026 | Đơn vị: Khối Phân tích & Chiến lược Đầu tư EAA | Mã báo cáo: EAA-MACRO-2026Q4",
                "header_text": "BÁO CÁO CHIẾN LƯỢC VĨ MÔ & THỊ TRƯỜNG VỐN VIỆT NAM QUÝ IV/2026",
                "footer_text": "Enterprise AI Agent — Khối Nghiên cứu Chiến lược",
                "footer_page_numbers": true,
                "toc": "auto"
            }),
            65_536,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(res_1["ok"], true);
    assert!(res_1["toc_entries"].as_u64().unwrap() >= 8);
    assert_eq!(res_1["tables"].as_u64().unwrap(), 4);

    // Sample 2: Corporate IT Services Contract filled from a fragmented-run `.dotx` template
    // (`template_mode: "fill"`) across header, clauses, table cells, and footer.
    let contract_tpl = tmp_tpl.path().join("enterprise_contract.dotx");
    create_fragmented_contract_dotx_template(&contract_tpl);
    let sample_2 = samples_dir.join("02_Hop_dong_Dich_vu_CNTT_Filled_Template.docx");
    let res_2: Value = serde_json::from_str(
        &execute_doc_tool_with_workspace(
            Some(&samples_dir),
            "doc__markdown_to_docx",
            &json!({
                "template_path": contract_tpl.to_string_lossy(),
                "template_mode": "fill",
                "output_path": "02_Hop_dong_Dich_vu_CNTT_Filled_Template.docx",
                "placeholders": {
                    "SO_HOP_DONG": "HĐ-2026/12-EAA-108",
                    "NGAY-KY": "22/12/2026",
                    "TEN_KHACH_HANG": "NGÂN HÀNG THƯƠNG MẠI CỔ PHẦN NGOẠI THƯƠNG VIỆT NAM (VIETCOMBANK)",
                    "NGUOI_DAI_DIEN": "Ông Lê Quang Minh – Phó Tổng Giám đốc phụ trách Khối Công nghệ",
                    "DIA_CHI_KHACH_HANG": "Số 198 Trần Quang Khải, Quận Hoàn Kiếm, Thành phố Hà Nội",
                    "HANG_MUC_CHINH": "Triển khai hệ thống Quản trị Tài liệu Thông minh & Tự động hóa Báo cáo EAA v2.3",
                    "THOI_HAN_TRIEN_KHAI": "120 ngày kể từ ngày hiệu lực",
                    "GIA_TRI_HD": "3.850.000.000",
                    "DIEU_KHOAN_THANH_TOAN": "Đợt 1 tạm ứng 30% (1.155.000.000 VNĐ); Đợt 2 nghiệm thu UAT 40% (1.540.000.000 VNĐ); Đợt 3 nghiệm thu Golive 30% (1.155.000.000 VNĐ)."
                }
            }),
            65_536,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(res_2["ok"], true);
    assert_eq!(res_2["mode"], "template_fill");

    // Sample 3: Template-styled Executive Report (`template_mode: "style"`) with header/footer
    // placeholder substitution + complete Markdown replacement of template skeleton body.
    let styled_tpl = tmp_tpl.path().join("branded_report_template.docx");
    {
        let mut archive_in =
            ZipArchive::new(File::open(&contract_tpl).unwrap()).unwrap();
        let file_out = File::create(&styled_tpl).unwrap();
        let mut zip_out = ZipWriter::new(file_out);
        let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        for i in 0..archive_in.len() {
            let mut e = archive_in.by_index(i).unwrap();
            let name = e.name().to_string();
            let mut buf = Vec::new();
            e.read_to_end(&mut buf).unwrap();
            if name == "word/header1.xml" {
                let s = String::from_utf8(buf)
                    .unwrap()
                    .replace("HỢP ĐỒNG DỊCH VỤ SỐ:", "BÁO CÁO ĐẦU TƯ — MÃ:");
                buf = s.into_bytes();
            }
            zip_out.start_file(&name, opts).unwrap();
            zip_out.write_all(&buf).unwrap();
        }
        zip_out.finish().unwrap();
    }
    let sample_3 = samples_dir.join("03_Bao_cao_Dau_tu_Styled_From_Template.docx");
    let res_3: Value = serde_json::from_str(
        &execute_doc_tool_with_workspace(
            Some(&samples_dir),
            "doc__markdown_to_docx",
            &json!({
                "markdown": RICH_MARKDOWN_FIXTURE,
                "template_path": styled_tpl.to_string_lossy(),
                "template_mode": "style",
                "output_path": "03_Bao_cao_Dau_tu_Styled_From_Template.docx",
                "placeholders": {
                    "SO_HOP_DONG": "BC-TTCK-2026W51",
                    "TEN_KHACH_HANG": "Hội đồng Đầu tư Quỹ Tăng trưởng Việt Nam"
                }
            }),
            65_536,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(res_3["ok"], true);
    assert_eq!(res_3["used_template"], true);
    assert!(res_3["placeholders_replaced"].as_u64().unwrap() >= 2);

    // Sample 4: Landscape A4 Wide Engineering QTO & Portfolio Reconciliation Report with `[TOC]`
    let landscape_qto_md = r#"# BIÊN BẢN ĐỐI SOÁT KHỐI LƯỢNG THIẾT BỊ & DỰ TOÁN HẠ TẦNG NHÀ MÁY ĐIỆN KHÍ

[TOC]

## 1. Phạm vi hồ sơ bản vẽ & cơ sở đối soát

Hồ sơ bóc tách khối lượng (QTO) được đối chiếu trực tiếp giữa bản vẽ thiết kế kỹ thuật `68023o00.dwg` (tỷ lệ 1:100, đơn vị `mm`), danh mục thiết bị cơ điện `equipment_inventory.csv` và định mức đơn giá thiết bị quý IV/2026.

## 2. Bảng tổng hợp khối lượng & dự toán chi tiết (Landscape A4)

| Mã hiệu | Hạng mục thiết bị & Vật tư | Thông số kỹ thuật chính | ĐVT | Khối lượng | Đơn giá (Triệu VNĐ) | Thành tiền (Triệu VNĐ) |
| :--- | :--- | :--- | :---: | --- | --- | --- |
| **TB-01** | Máy biến áp lực 220/22kV | - Công suất định mức 125 MVA<br>- Làm mát ONAN/ONAF, tiêu chuẩn IEC 60076 | Bộ | 2 | 42.500,0 | 85.000,0 |
| **TB-02** | Hệ thống tủ đóng cắt GIS 220kV | - Cấu hình thanh cái kép 8 ngăn lộ<br>- Cách điện khí SF6 kín hoàn toàn | Hệ | 1 | 64.800,0 | 64.800,0 |
| **TB-03** | Tuyến cáp ngầm cao thế XLPE 220kV | - Tiết diện ruột đồng 1200 mm2<br>- Vỏ chống thấm dọc & màn chắn đồng | Mét | 1.450 | 18,4 | 26.680,0 |
| **TB-04** | Hệ thống điều khiển & rơ-le bảo vệ SCADA | - Giao thức IEC 61850 dự phòng kép<br>- Đồng bộ thời gian GPS chính xác 1 micro-giây | Hệ | 1 | 14.920,0 | 14.920,0 |
| **Tổng cộng** | **Toàn bộ gói thầu thiết bị trạm 220kV** | **Đã bao gồm chi phí thử nghiệm & hiệu chỉnh tại hiện trường** | — | — | — | **191.400,0** |

## 3. Kết luận nghiệm thu kỹ thuật & kiến nghị

1. **Độ khớp bản vẽ CAD – bảng BOQ**: 100% mã hiệu thiết bị trên mặt bằng `Layout_220kV` khớp tọa độ lắp đặt và thông số công suất với bảng dự toán (tổng cộng **191.400,0 triệu VNĐ**).
2. **Kiến nghị triển khai**: Phê duyệt hồ sơ mời thầu gói thiết bị trạm biến áp 220kV trước ngày **05/01/2027** để kịp tiến độ đóng điện quý III/2027.
"#;
    let sample_4 = samples_dir.join("04_Bang_Doi_soat_QTO_Landscape_A4.docx");
    let res_4: Value = serde_json::from_str(
        &execute_doc_tool_with_workspace(
            Some(&samples_dir),
            "doc__markdown_to_docx",
            &json!({
                "markdown": landscape_qto_md,
                "output_path": "04_Bang_Doi_soat_QTO_Landscape_A4.docx",
                "title": "Biên bản Đối soát Khối lượng Thiết bị & Dự toán Trạm 220kV",
                "subtitle": "Hồ sơ kỹ thuật: 68023o00.dwg | Ngày đối soát: 22/12/2026 | Ban Quản lý Dự án Năng lượng",
                "header_text": "BIÊN BẢN ĐỐI SOÁT KHỐI LƯỢNG QTO & DỰ TOÁN TRẠM 220KV",
                "footer_text": "Ban Quản lý Dự án Năng lượng — Hồ sơ Nghiệm thu QTO",
                "footer_page_numbers": true,
                "page_size": "A4",
                "orientation": "landscape"
            }),
            65_536,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(res_4["ok"], true);
    assert_eq!(res_4["toc_entries"].as_u64().unwrap(), 3);

    // Every generated sample must pass OOXML validation (0 errors, 0 warnings), verify_files,
    // and non-empty Vietnamese text extraction.
    for sample_path in [&sample_1, &sample_2, &sample_3, &sample_4] {
        assert!(sample_path.is_file(), "missing sample {}", sample_path.display());
        let meta = fs::metadata(sample_path).unwrap();
        assert!(meta.len() > 3_500, "sample unexpectedly small: {}", sample_path.display());

        let val: Value = serde_json::from_str(
            &execute_doc_tool(
                "doc__ooxml_validate",
                &json!({ "path": sample_path, "check_redlining": true }),
                16_384,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(val["valid"], true, "sample failed ooxml_validate {}: {val}", sample_path.display());
        assert_eq!(val["errors"].as_array().unwrap().len(), 0);
        assert_eq!(val["warnings"].as_array().unwrap().len(), 0);

        let v_issues = verify_files(&[sample_path.to_string_lossy().to_string()]);
        assert!(v_issues.is_empty(), "verify_files failed on {}: {v_issues:?}", sample_path.display());

        let ext: Value = serde_json::from_str(
            &execute_doc_tool(
                "doc__extract_text",
                &json!({ "path": sample_path, "max_chars": 64_000 }),
                64_000,
            )
            .unwrap(),
        )
        .unwrap();
        assert!(ext["total_chars"].as_u64().unwrap() > 800);
    }
}
