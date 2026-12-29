use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::sync::Arc;
use std::time::Instant;

use eval_suite::collect_files_recursive;
use mcp_router::{
    AppDomain, DEFAULT_CACHE_SIMILARITY, HybridRetriever, INDEX_MAGIC, INDEX_VERSION,
    PreflightValidator, ROUTING_CACHE_MAGIC, ROUTING_CACHE_VERSION, SUBTOOL_INDEX_MAGIC,
    SUBTOOL_INDEX_VERSION, SemanticRoutingCache, StickyToolTracker, SubtoolIndex, SubtoolKind,
    SubtoolSearchOptions, ToolRegistry, build_mock_catalog, bundled_craft_subtools,
    default_embedder, format_relevant_subtools_block, meta_tool_specs, minify_tool_specs,
    select_turn_tools, META_TOOL_ACTIVATE, META_TOOL_SEARCH, META_TOOL_UNLOCK_RAW,
};
use serde_json::{Value, json};
use tempfile::TempDir;

struct BenchmarkCase {
    query: &'static str,
    expected_tools: &'static [&'static str],
    expected_domain: AppDomain,
}

fn benchmark_cases() -> Vec<BenchmarkCase> {
    vec![
        // 1. Word (.docx) - 5 queries (VN + EN)
        BenchmarkCase {
            query: "Đọc nội dung và tiêu đề trong file hop_dong_lao_dong.docx",
            expected_tools: &["word__read_document", "word__list_headings"],
            expected_domain: AppDomain::Word,
        },
        BenchmarkCase {
            query: "Create a new Word .docx contract document from report template",
            expected_tools: &["word__create_document"],
            expected_domain: AppDomain::Word,
        },
        BenchmarkCase {
            query: "Chèn bảng dữ liệu có tiêu đề và các dòng vào tài liệu .docx",
            expected_tools: &["word__insert_table"],
            expected_domain: AppDomain::Word,
        },
        BenchmarkCase {
            query: "Find and replace placeholder text inside Word document",
            expected_tools: &["word__replace_text"],
            expected_domain: AppDomain::Word,
        },
        BenchmarkCase {
            query: "Compare two Word documents base_path and revised_path for diffs",
            expected_tools: &["word__compare_documents"],
            expected_domain: AppDomain::Word,
        },
        // 2. Excel / Grid (.xlsx) - 6 queries (VN + EN)
        BenchmarkCase {
            query: "Ghi dữ liệu vào vùng ô A1:C10 trong bảng tính bao_cao_tai_chinh.xlsx",
            expected_tools: &["grid__write_range"],
            expected_domain: AppDomain::Excel,
        },
        BenchmarkCase {
            query: "Read cell values and formulas from A1 range in .xlsx spreadsheet",
            expected_tools: &["grid__read_range"],
            expected_domain: AppDomain::Excel,
        },
        BenchmarkCase {
            query: "Tính toán công thức evaluate formula trong trang tính Excel .xlsx",
            expected_tools: &["grid__evaluate_formula"],
            expected_domain: AppDomain::Excel,
        },
        BenchmarkCase {
            query: "Liệt kê các sheet trong workbook doanh_thu.xlsx",
            expected_tools: &["grid__list_sheets"],
            expected_domain: AppDomain::Excel,
        },
        BenchmarkCase {
            query: "Create bar or pie chart from Excel spreadsheet data range",
            expected_tools: &["grid__create_chart"],
            expected_domain: AppDomain::Excel,
        },
        BenchmarkCase {
            query: "Xuất bảng tính Excel worksheet sang file CSV",
            expected_tools: &["grid__export_csv"],
            expected_domain: AppDomain::Excel,
        },
        // 3. PowerPoint / Deck (.pptx) - 5 queries (VN + EN)
        BenchmarkCase {
            query: "Đọc nội dung các slide và ghi chú diễn giả từ file pitch_deck.pptx",
            expected_tools: &["deck__read_deck", "deck__export_outline"],
            expected_domain: AppDomain::PowerPoint,
        },
        BenchmarkCase {
            query: "Thêm một slide mới với bullet points vào bài thuyết trình .pptx",
            expected_tools: &["deck__add_slide"],
            expected_domain: AppDomain::PowerPoint,
        },
        BenchmarkCase {
            query: "Update speaker notes for slide index in PowerPoint presentation",
            expected_tools: &["deck__update_slide_notes"],
            expected_domain: AppDomain::PowerPoint,
        },
        BenchmarkCase {
            query: "Reorder slides inside a .pptx presentation deck",
            expected_tools: &["deck__reorder_slides"],
            expected_domain: AppDomain::PowerPoint,
        },
        BenchmarkCase {
            query: "Render PowerPoint slide preview image as PNG",
            expected_tools: &["deck__render_slide"],
            expected_domain: AppDomain::PowerPoint,
        },
        // 4. AutoCAD / CAD (.dwg / .dxf) - 6 queries (VN + EN)
        BenchmarkCase {
            query: "Kiểm tra danh sách các layer và màu sắc trong bản vẽ mat_bang_tang1.dwg",
            expected_tools: &["cad__list_layers"],
            expected_domain: AppDomain::AutoCad,
        },
        BenchmarkCase {
            query: "Vẽ đường polyline qua các tọa độ trên layer tường của file .dwg",
            expected_tools: &["cad__draw_polyline"],
            expected_domain: AppDomain::AutoCad,
        },
        BenchmarkCase {
            query: "Extract title block project drawing_no revision attributes from .dwg",
            expected_tools: &["cad__get_title_block"],
            expected_domain: AppDomain::AutoCad,
        },
        BenchmarkCase {
            query: "Audit CAD drawing standards for layers units scale xrefs in .dwg",
            expected_tools: &["cad__check_drawing_standards"],
            expected_domain: AppDomain::AutoCad,
        },
        BenchmarkCase {
            query: "Bóc tách khối lượng block và chiều dài tường từ bản vẽ CAD .dwg",
            expected_tools: &["cad__extract_quantities", "cad__measure_entities"],
            expected_domain: AppDomain::AutoCad,
        },
        BenchmarkCase {
            query: "Delete an unused CAD layer and its entities from drawing",
            expected_tools: &["cad__delete_layer"],
            expected_domain: AppDomain::AutoCad,
        },
        // 5. PDF (.pdf) - 6 queries (VN + EN)
        BenchmarkCase {
            query: "Trích xuất bảng dữ liệu từ các trang trong tài liệu hoa_don.pdf",
            expected_tools: &["pdf__extract_tables"],
            expected_domain: AppDomain::Pdf,
        },
        BenchmarkCase {
            query: "Che mờ thông tin nhạy cảm redact region trên trang PDF",
            expected_tools: &["pdf__redact_region"],
            expected_domain: AppDomain::Pdf,
        },
        BenchmarkCase {
            query: "Merge multiple PDF files into a single combined .pdf",
            expected_tools: &["pdf__merge_pdfs"],
            expected_domain: AppDomain::Pdf,
        },
        BenchmarkCase {
            query: "Chạy nhận dạng chữ OCR trên trang PDF scan tiếng Việt",
            expected_tools: &["pdf__ocr_page"],
            expected_domain: AppDomain::Pdf,
        },
        BenchmarkCase {
            query: "Extract plain text across start_page and end_page of a .pdf file",
            expected_tools: &["pdf__text_extract"],
            expected_domain: AppDomain::Pdf,
        },
        BenchmarkCase {
            query: "Apply diagonal text watermark to all pages of a PDF",
            expected_tools: &["pdf__add_watermark"],
            expected_domain: AppDomain::Pdf,
        },
        // 6. Fig / Figma (.fig) - 5 queries (VN + EN)
        BenchmarkCase {
            query: "Liệt kê các frame và artboard trong file thiết kế giao diện app.fig",
            expected_tools: &["fig__list_frames"],
            expected_domain: AppDomain::Fig,
        },
        BenchmarkCase {
            query: "Extract color typography spacing design tokens from .fig file",
            expected_tools: &["fig__get_design_tokens"],
            expected_domain: AppDomain::Fig,
        },
        BenchmarkCase {
            query: "Configure horizontal or vertical auto layout gap on Figma frame",
            expected_tools: &["fig__set_auto_layout"],
            expected_domain: AppDomain::Fig,
        },
        BenchmarkCase {
            query: "Inspect CSS Tailwind styles of a selected Figma node",
            expected_tools: &["fig__inspect_styles"],
            expected_domain: AppDomain::Fig,
        },
        BenchmarkCase {
            query: "Export Figma design nodes as SVG or PNG assets",
            expected_tools: &["fig__export_assets"],
            expected_domain: AppDomain::Fig,
        },
        // 7. Photo (.psd/.png/.jpg) - 5 queries (VN + EN)
        BenchmarkCase {
            query: "Cắt ảnh crop vùng chữ nhật từ file banner_san_pham.jpg",
            expected_tools: &["photo__crop_image"],
            expected_domain: AppDomain::Photo,
        },
        BenchmarkCase {
            query: "Thay đổi kích thước resize ảnh PNG giữ nguyên tỷ lệ",
            expected_tools: &["photo__resize_image"],
            expected_domain: AppDomain::Photo,
        },
        BenchmarkCase {
            query: "Tách nền remove background cho ảnh sản phẩm trong suốt",
            expected_tools: &["photo__remove_background"],
            expected_domain: AppDomain::Photo,
        },
        BenchmarkCase {
            query: "Apply blur sharpen or grayscale filter to photo",
            expected_tools: &["photo__apply_filter"],
            expected_domain: AppDomain::Photo,
        },
        BenchmarkCase {
            query: "Convert raster image format between PNG JPEG WebP and TIFF",
            expected_tools: &["photo__convert_format"],
            expected_domain: AppDomain::Photo,
        },
        // 8. Vector (.svg/.ai) - 5 queries (VN + EN)
        BenchmarkCase {
            query: "Đọc thông tin đường path và artboard từ file logo.svg",
            expected_tools: &["vector__read_svg"],
            expected_domain: AppDomain::Vector,
        },
        BenchmarkCase {
            query: "Perform union or subtract boolean path operation in SVG",
            expected_tools: &["vector__boolean_op"],
            expected_domain: AppDomain::Vector,
        },
        BenchmarkCase {
            query: "Vectorize trace bitmap raster image into SVG paths",
            expected_tools: &["vector__trace_bitmap"],
            expected_domain: AppDomain::Vector,
        },
        BenchmarkCase {
            query: "Optimize and minify redundant decimals in an .svg file",
            expected_tools: &["vector__optimize_svg"],
            expected_domain: AppDomain::Vector,
        },
        BenchmarkCase {
            query: "Export vector illustration to EPS or PDF print format",
            expected_tools: &["vector__export_eps"],
            expected_domain: AppDomain::Vector,
        },
        // 9. Film / Video (.mp4/.mov) - 5 queries (VN + EN)
        BenchmarkCase {
            query: "Cắt đoạn video trim clip từ giây bắt đầu đến kết thúc trong intro.mp4",
            expected_tools: &["film__trim_clip"],
            expected_domain: AppDomain::Film,
        },
        BenchmarkCase {
            query: "Ghép nối nhiều video clips liên tiếp concat clips thành một file mp4",
            expected_tools: &["film__concat_clips"],
            expected_domain: AppDomain::Film,
        },
        BenchmarkCase {
            query: "Burn or mux SRT subtitle track into video file",
            expected_tools: &["film__add_subtitles"],
            expected_domain: AppDomain::Film,
        },
        BenchmarkCase {
            query: "Mix background music or voiceover audio onto video",
            expected_tools: &["film__mix_audio"],
            expected_domain: AppDomain::Film,
        },
        BenchmarkCase {
            query: "Demux extract audio stream from .mp4 video to WAV or MP3",
            expected_tools: &["film__extract_audio"],
            expected_domain: AppDomain::Film,
        },
        // 10. Solid / 3D (.step/.stl) - 4 queries (VN + EN)
        BenchmarkCase {
            query: "Kiểm tra va chạm collision interference giữa các chi tiết trong file assembly.step",
            expected_tools: &["solid__check_interference"],
            expected_domain: AppDomain::Solid,
        },
        BenchmarkCase {
            query: "Tính thể tích diện tích bề mặt và khối lượng mass properties mô hình 3D .step",
            expected_tools: &["solid__mass_properties"],
            expected_domain: AppDomain::Solid,
        },
        BenchmarkCase {
            query: "Export Bill of Materials BOM from 3D solid assembly",
            expected_tools: &["solid__export_bom"],
            expected_domain: AppDomain::Solid,
        },
        BenchmarkCase {
            query: "Tessellate parametric STEP solid into STL or OBJ mesh",
            expected_tools: &["solid__export_mesh"],
            expected_domain: AppDomain::Solid,
        },
        // 11. Mail (.eml/.msg) - 4 queries (VN + EN)
        BenchmarkCase {
            query: "Tìm kiếm email theo từ khóa người gửi hoặc tiêu đề trong hộp thư",
            expected_tools: &["mail__search_emails"],
            expected_domain: AppDomain::Mail,
        },
        BenchmarkCase {
            query: "Tạo bản nháp email draft không gửi ra ngoài",
            expected_tools: &["mail__create_draft"],
            expected_domain: AppDomain::Mail,
        },
        BenchmarkCase {
            query: "Download email attachment to local workspace path",
            expected_tools: &["mail__download_attachment"],
            expected_domain: AppDomain::Mail,
        },
        BenchmarkCase {
            query: "Send email message with attachments to external recipients",
            expected_tools: &["mail__send_email"],
            expected_domain: AppDomain::Mail,
        },
        // 12. Note (.md) - 4 queries (VN + EN)
        BenchmarkCase {
            query: "Đọc nội dung ghi chú Markdown và frontmatter từ file meeting.md",
            expected_tools: &["note__read_note"],
            expected_domain: AppDomain::Note,
        },
        BenchmarkCase {
            query: "Tạo ghi chú Markdown mới với tiêu đề và thẻ tags",
            expected_tools: &["note__create_note"],
            expected_domain: AppDomain::Note,
        },
        BenchmarkCase {
            query: "Toggle Markdown task checklist item checked status in note",
            expected_tools: &["note__toggle_checklist_item"],
            expected_domain: AppDomain::Note,
        },
        BenchmarkCase {
            query: "Export Markdown note to standalone HTML output",
            expected_tools: &["note__export_html"],
            expected_domain: AppDomain::Note,
        },
    ]
}

#[test]
fn registry_136_tools_bincode_roundtrip_creates_zero_sqlite_files() {
    let catalog = build_mock_catalog();
    assert_eq!(catalog.len(), 136, "expected exactly 136 mock tools");

    let mut per_server: BTreeMap<String, usize> = BTreeMap::new();
    let mut domains = HashSet::new();
    for (server, _) in &catalog {
        *per_server.entry(server.clone()).or_insert(0) += 1;
        if let Some(d) = AppDomain::from_server_id(server) {
            domains.insert(d);
        }
    }
    assert_eq!(domains.len(), 13, "expected all 13 AppDomain variants");
    for expected_server in [
        "word", "grid", "deck", "cad", "pdf", "fig", "photo", "vector", "film", "effect", "solid",
        "mail", "note",
    ] {
        assert!(
            per_server.get(expected_server).copied().unwrap_or(0) >= 10,
            "missing or too few tools for server {expected_server}"
        );
    }

    let tmp = TempDir::new().unwrap();
    let index_path = tmp.path().join("tools_index.bin");

    let embedder = default_embedder();
    let registry = ToolRegistry::build_from_tools(catalog, embedder.as_ref()).unwrap();
    assert_eq!(registry.len(), 136);
    registry.save_bincode(&index_path).unwrap();

    // Assert binary header and zero SQLite/.db files anywhere under TempDir.
    let raw = fs::read(&index_path).unwrap();
    assert!(raw.len() > 12);
    assert_eq!(&raw[..8], INDEX_MAGIC);
    let version = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]);
    assert_eq!(version, INDEX_VERSION);

    let files = collect_files_recursive(tmp.path()).unwrap();
    assert_eq!(
        files,
        vec![index_path.clone()],
        "expected only tools_index.bin in TempDir, got {files:?}"
    );
    for f in &files {
        let name = f.to_string_lossy().to_ascii_lowercase();
        assert!(!name.ends_with(".db") && !name.contains("sqlite"));
    }

    // Round-trip reload and verify hot/cold schema materialization.
    let loaded = ToolRegistry::load_bincode(&index_path).unwrap();
    assert_eq!(loaded.len(), 136);
    assert_eq!(loaded.embedder_id, registry.embedder_id);
    assert_eq!(loaded.embedder_dim, 384);

    for entry in &registry.entries {
        let loaded_entry = loaded
            .get_entry(&entry.full_name)
            .expect("missing entry after roundtrip");
        assert_eq!(loaded_entry.server_id, entry.server_id);
        assert_eq!(loaded_entry.raw_name, entry.raw_name);
        assert_eq!(loaded_entry.domain, entry.domain);
        assert_eq!(loaded_entry.embedding.len(), 384);
    }

    let spec = loaded.to_tool_spec_by_name("cad__draw_polyline").unwrap();
    assert_eq!(spec.name, "cad__draw_polyline");
    assert!(spec.input_schema.get("properties").is_some());
}

#[test]
fn hybrid_routing_benchmark_60_vn_en_queries_recall_at_8_and_sub_2ms_latency() {
    let tmp = TempDir::new().unwrap();
    let index_path = tmp.path().join("tools_index.bin");

    let embedder = default_embedder();
    let registry = ToolRegistry::build_from_tools(build_mock_catalog(), embedder.as_ref()).unwrap();
    registry.save_bincode(&index_path).unwrap();
    let loaded = Arc::new(ToolRegistry::load_bincode(&index_path).unwrap());

    let retriever = HybridRetriever::new(Arc::clone(&loaded), Arc::clone(&embedder));
    let cases = benchmark_cases();
    assert!(cases.len() >= 55, "expected 55+ benchmark queries, got {}", cases.len());

    // Warm up allocator / caches once before measuring average query latency.
    let _ = retriever.search("warmup query xlsx", None, 8).unwrap();

    let mut hits_at_8 = 0usize;
    let mut misses = Vec::new();
    let mut total_elapsed_ns = 0u128;

    for case in &cases {
        if [".dwg", ".xlsx", ".docx", ".pptx", ".pdf"]
            .iter()
            .any(|ext| case.query.contains(ext))
        {
            let inferred = AppDomain::infer_from_query(case.query);
            assert!(
                inferred.contains(&case.expected_domain),
                "expected domain {:?} to be inferred from extension query {:?}, got {:?}",
                case.expected_domain,
                case.query,
                inferred
            );
        }

        let start = Instant::now();
        let results = retriever.search(case.query, None, 8).unwrap();
        total_elapsed_ns += start.elapsed().as_nanos();

        assert!(results.len() <= 8);
        let top_names: Vec<&str> = results.iter().map(|r| r.full_name.as_str()).collect();
        let matched = case
            .expected_tools
            .iter()
            .any(|exp| top_names.contains(exp));
        if matched {
            hits_at_8 += 1;
        } else {
            misses.push((case.query, case.expected_tools, top_names.iter().map(|s| s.to_string()).collect::<Vec<_>>()));
        }
    }

    let recall = hits_at_8 as f64 / cases.len() as f64;
    let avg_latency_ms = (total_elapsed_ns as f64) / (cases.len() as f64) / 1_000_000.0;

    assert!(
        recall >= 0.95,
        "recall@8 was {:.2}% ({}/{}) < 95%; misses: {misses:?}",
        recall * 100.0,
        hits_at_8,
        cases.len()
    );
    let search_budget_ms = if cfg!(debug_assertions) { 10.0 } else { 2.0 };
    assert!(
        avg_latency_ms < search_budget_ms,
        "average retrieval latency {avg_latency_ms:.3}ms exceeded {search_budget_ms}ms budget"
    );

    // Also verify select_turn_tools pins the 3 discovery/escape-hatch meta-tools
    // (`search_available_tools`, `activate_app_domain`, `unlock_raw_craft_tools`)
    // + sticky + retrieved <= limit.
    let mut tracker = StickyToolTracker::new(5);
    tracker.record_used("grid__read_range");
    let turn = select_turn_tools(
        &loaded,
        &retriever,
        &tracker,
        "Vẽ polyline trên bản vẽ floorplan.dwg",
        None,
        12,
    )
    .unwrap();
    assert_eq!(turn.meta_tool_count, 3);
    assert_eq!(turn.tools[0].name, META_TOOL_SEARCH);
    assert_eq!(turn.tools[1].name, META_TOOL_ACTIVATE);
    assert_eq!(turn.tools[2].name, META_TOOL_UNLOCK_RAW);
    assert!(turn.tools.len() <= 12);
    assert!(turn.tools.iter().any(|t| t.name == "grid__read_range"));
    assert!(turn.tools.iter().any(|t| t.name == "cad__draw_polyline"));
}

#[test]
fn load_bincode_136_tools_under_5ms_after_warmup() {
    let tmp = TempDir::new().unwrap();
    let index_path = tmp.path().join("tools_index.bin");

    let embedder = default_embedder();
    let registry = ToolRegistry::build_from_tools(build_mock_catalog(), embedder.as_ref()).unwrap();
    assert_eq!(registry.len(), 136);
    registry.save_bincode(&index_path).unwrap();

    // Warm up OS file cache & allocator once before timing.
    let warmup = ToolRegistry::load_bincode(&index_path).unwrap();
    assert_eq!(warmup.len(), 136);

    let mut total_ns = 0u128;
    for _ in 0..5 {
        let start = Instant::now();
        let loaded = ToolRegistry::load_bincode(&index_path).unwrap();
        total_ns += start.elapsed().as_nanos();
        assert_eq!(loaded.len(), 136);
    }

    let avg_ms = (total_ns as f64) / 5.0 / 1_000_000.0;
    let load_budget_ms = if cfg!(debug_assertions) { 100.0 } else { 5.0 };
    assert!(
        avg_ms < load_budget_ms,
        "ToolRegistry::load_bincode average {avg_ms:.3}ms exceeded {load_budget_ms}ms budget"
    );
}

#[test]
fn semantic_routing_cache_bincode_cosine_hit_domain_isolation_and_zero_sqlite() {
    let tmp = TempDir::new().unwrap();
    let cache_path = tmp.path().join("routing_cache.bin");

    let embedder = default_embedder();
    let registry =
        Arc::new(ToolRegistry::build_from_tools(build_mock_catalog(), embedder.as_ref()).unwrap());
    let retriever = HybridRetriever::new(Arc::clone(&registry), Arc::clone(&embedder));

    let mut cache = SemanticRoutingCache::new();
    let base_vec = embedder
        .embed_one("Ghi dữ liệu vào bảng tính bao_cao.xlsx")
        .unwrap();

    // 1. Cold miss
    assert_eq!(
        cache.lookup(&base_vec, Some(AppDomain::Excel), DEFAULT_CACHE_SIMILARITY),
        None
    );

    // 2. Record and persist via atomic bincode
    cache.record(
        base_vec.clone(),
        Some(AppDomain::Excel),
        vec!["grid__write_range".to_string(), "grid__read_range".to_string()],
    );
    cache.save_bincode(&cache_path).unwrap();

    // Verify magic header + zero SQLite files in TempDir
    let raw = fs::read(&cache_path).unwrap();
    assert!(raw.len() > 12);
    assert_eq!(&raw[..8], ROUTING_CACHE_MAGIC);
    let version = u32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]);
    assert_eq!(version, ROUTING_CACHE_VERSION);

    let files = collect_files_recursive(tmp.path()).unwrap();
    assert_eq!(files, vec![cache_path.clone()]);
    for f in &files {
        let lower = f.to_string_lossy().to_ascii_lowercase();
        assert!(!lower.ends_with(".db") && !lower.contains("sqlite"));
    }

    // 3. Reload bincode & verify cosine >= 0.92 hit and domain isolation
    let mut loaded_cache = SemanticRoutingCache::load_bincode(&cache_path).unwrap();

    // Slight perturbation keeping cosine similarity >= 0.92
    let mut near_vec = base_vec.clone();
    if let Some(first) = near_vec.first_mut() {
        *first += 0.05;
    }
    let norm: f32 = near_vec.iter().map(|x| x * x).sum::<f32>().sqrt();
    for x in &mut near_vec {
        *x /= norm;
    }

    let hit = loaded_cache.lookup(&near_vec, Some(AppDomain::Excel), DEFAULT_CACHE_SIMILARITY);
    assert_eq!(
        hit,
        Some(vec![
            "grid__write_range".to_string(),
            "grid__read_range".to_string()
        ])
    );

    // Domain isolation: same embedding under Word or None must miss
    assert_eq!(
        loaded_cache.lookup(&near_vec, Some(AppDomain::Word), DEFAULT_CACHE_SIMILARITY),
        None
    );
    assert_eq!(
        loaded_cache.lookup(&near_vec, None, DEFAULT_CACHE_SIMILARITY),
        None
    );

    // Also verify HybridRetriever::search_with_cache hits the cached Excel selection cleanly
    let retrieved = retriever
        .search_with_cache(
            "Ghi dữ liệu vào bảng tính bao_cao.xlsx",
            Some(AppDomain::Excel),
            4,
            Some(&mut loaded_cache),
        )
        .unwrap();
    assert_eq!(
        retrieved.iter().map(|t| t.full_name.as_str()).collect::<Vec<_>>(),
        vec!["grid__write_range", "grid__read_range"]
    );
}

fn assert_stripped_metadata_keys(val: &Value) {
    match val {
        Value::Object(map) => {
            for key in ["$schema", "$id", "title", "examples", "$comment"] {
                assert!(
                    !map.contains_key(key),
                    "unexpected unstripped metadata key `{key}` in schema: {val}"
                );
            }
            for (k, v) in map {
                if matches!(k.as_str(), "enum" | "const" | "default" | "required") {
                    continue;
                }
                if matches!(
                    k.as_str(),
                    "properties" | "patternProperties" | "$defs" | "definitions" | "dependentSchemas"
                ) {
                    if let Some(sub) = v.as_object() {
                        for sub_val in sub.values() {
                            assert_stripped_metadata_keys(sub_val);
                        }
                    }
                } else {
                    assert_stripped_metadata_keys(v);
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                assert_stripped_metadata_keys(item);
            }
        }
        _ => {}
    }
}

#[test]
fn minify_tool_specs_strips_metadata_shrinks_json_and_keeps_schemas_valid() {
    let mut specs = meta_tool_specs();
    specs.push(agent_types::ToolSpec {
        name: "cad__draw_polyline".to_string(),
        description: "  Draw   a   polyline   entity\n\tonto   a   CAD   layer.  ".to_string(),
        input_schema: json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/cad_draw_polyline.json",
            "title": "DrawPolylineArgs",
            "$comment": "Internal CAD schema metadata",
            "description": "   Polyline   arguments\n   with   constraints.  ",
            "examples": [{ "path": "a.dwg", "layer": "A-WALL", "points": [{"x": 0, "y": 0}] }],
            "type": "object",
            "properties": {
                "path": { "type": "string", "title": "Drawing Path" },
                "layer": { "type": "string", "examples": ["A-WALL"] },
                "points": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "title": "Point2D",
                        "$comment": "vertex",
                        "properties": {
                            "x": { "type": "number" },
                            "y": { "type": "number" }
                        },
                        "required": ["x", "y"]
                    }
                }
            },
            "required": ["path", "layer", "points"]
        }),
    });

    let embedder = default_embedder();
    let registry = ToolRegistry::build_from_tools(build_mock_catalog(), embedder.as_ref()).unwrap();
    for entry in &registry.entries {
        if let Ok(spec) = registry.to_tool_spec_by_name(&entry.full_name) {
            specs.push(spec);
        }
    }

    let minified = minify_tool_specs(&specs);
    assert_eq!(minified.len(), specs.len());

    let orig_bytes = serde_json::to_vec(&specs).unwrap().len();
    let mini_bytes = serde_json::to_vec(&minified).unwrap().len();
    assert!(
        mini_bytes < orig_bytes,
        "expected minified JSON bytes ({mini_bytes}) < original ({orig_bytes})"
    );

    let validator = PreflightValidator::new();
    for spec in &minified {
        assert_stripped_metadata_keys(&spec.input_schema);
        // PreflightValidator::compile_and_cache invokes `jsonschema::validator_for`.
        validator
            .compile_and_cache(&spec.name, &spec.input_schema)
            .unwrap_or_else(|e| panic!("minified schema failed jsonschema compilation for {}: {e}", spec.name));
    }

    let cad_min = minified
        .iter()
        .find(|s| s.name == "cad__draw_polyline")
        .unwrap();
    assert_eq!(
        cad_min.description,
        "Draw a polyline entity onto a CAD layer."
    );
}

#[test]
fn tier1_and_tier2_craft_index_load_and_search_latency_benchmarks() {
    let tmp = TempDir::new().unwrap();
    let tier1_path = tmp.path().join("tools_index.bin");
    let tier2_path = tmp.path().join("subtools_index.bin");

    // 1. Build & save Tier-1 (310 bundled Craft tools) and Tier-2 (9600+ Craft subtools).
    let embedder = default_embedder();
    let tier1 = ToolRegistry::bundled_craft_registry(embedder.as_ref()).unwrap();
    assert_eq!(tier1.len(), 310);
    tier1.save_bincode(&tier1_path).unwrap();

    let tier2 = bundled_craft_subtools().unwrap();
    assert!(
        tier2.len() >= 9600,
        "expected >= 9600 bundled Craft subtools, got {}",
        tier2.len()
    );
    tier2.save_bincode(&tier2_path).unwrap();

    let raw_t2 = fs::read(&tier2_path).unwrap();
    assert!(raw_t2.len() > 12);
    assert_eq!(&raw_t2[..8], SUBTOOL_INDEX_MAGIC);
    assert_eq!(
        u32::from_le_bytes([raw_t2[8], raw_t2[9], raw_t2[10], raw_t2[11]]),
        SUBTOOL_INDEX_VERSION
    );

    // Warm up OS file cache & allocator before timing loads.
    let _ = ToolRegistry::load_bincode(&tier1_path).unwrap();
    let _ = SubtoolIndex::load_bincode(&tier2_path).unwrap();

    let mut t1_load_ns = 0u128;
    let mut t2_load_ns = 0u128;
    for _ in 0..5 {
        let s1 = Instant::now();
        let loaded1 = ToolRegistry::load_bincode(&tier1_path).unwrap();
        t1_load_ns += s1.elapsed().as_nanos();
        assert_eq!(loaded1.len(), 310);

        let s2 = Instant::now();
        let loaded2 = SubtoolIndex::load_bincode(&tier2_path).unwrap();
        t2_load_ns += s2.elapsed().as_nanos();
        assert_eq!(loaded2.len(), tier2.len());
    }

    let t1_load_avg_ms = (t1_load_ns as f64) / 5.0 / 1_000_000.0;
    let t2_load_avg_ms = (t2_load_ns as f64) / 5.0 / 1_000_000.0;

    let tier1_load_budget_ms = if cfg!(debug_assertions) { 100.0 } else { 5.0 };
    let tier2_load_budget_ms = if cfg!(debug_assertions) { 150.0 } else { 15.0 };
    assert!(
        t1_load_avg_ms < tier1_load_budget_ms,
        "Tier-1 load average {t1_load_avg_ms:.3}ms exceeded {tier1_load_budget_ms}ms budget"
    );
    assert!(
        t2_load_avg_ms < tier2_load_budget_ms,
        "Tier-2 load average {t2_load_avg_ms:.3}ms exceeded {tier2_load_budget_ms}ms budget"
    );

    // 2. Benchmark Tier-1 search latency (domain-bucketed + global).
    let loaded_t1 = Arc::new(ToolRegistry::load_bincode(&tier1_path).unwrap());
    let retriever = HybridRetriever::new(loaded_t1, embedder);
    let _ = retriever.search("warmup query blur", Some(AppDomain::Photo), 8).unwrap();

    let tier1_queries: &[(&str, Option<AppDomain>)] = &[
        ("làm mờ ảnh poster", Some(AppDomain::Photo)),
        ("chèn bảng và căn lề văn bản", Some(AppDomain::Word)),
        ("tính tổng công thức vlookup", Some(AppDomain::Excel)),
        ("thêm slide thuyết trình biểu đồ", Some(AppDomain::PowerPoint)),
        ("vẽ đường tròn và layer cad", Some(AppDomain::AutoCad)),
        ("trích xuất vector xuất dxf pdf", Some(AppDomain::Pdf)),
        ("tạo khung frame và component figma", Some(AppDomain::Fig)),
        ("thêm phụ đề vào timeline video", Some(AppDomain::Film)),
        ("đọc hộp thư và tệp đính kèm", Some(AppDomain::Mail)),
        ("tạo ghi chú markdown mới", Some(AppDomain::Note)),
    ];

    let mut t1_search_ns = 0u128;
    for (q, dom) in tier1_queries {
        let start = Instant::now();
        let hits = retriever.search(q, *dom, 8).unwrap();
        t1_search_ns += start.elapsed().as_nanos();
        assert!(!hits.is_empty());
    }
    let t1_search_avg_ms = (t1_search_ns as f64) / (tier1_queries.len() as f64) / 1_000_000.0;
    let tier1_search_budget_ms = if cfg!(debug_assertions) { 5.0 } else { 0.5 };
    assert!(
        t1_search_avg_ms < tier1_search_budget_ms,
        "Tier-1 search average {t1_search_avg_ms:.3}ms exceeded {tier1_search_budget_ms}ms budget"
    );

    // 3. Benchmark Tier-2 subtool search latency & bilingual retrieval quality.
    let loaded_t2 = SubtoolIndex::load_bincode(&tier2_path).unwrap();
    let _ = loaded_t2.search("warmup blur", &SubtoolSearchOptions::default());

    let tier2_queries: &[(&str, Option<AppDomain>, &str)] = &[
        ("làm mờ gaussian blur ảnh", Some(AppDomain::Photo), "photo"),
        ("cắt ảnh crop image", Some(AppDomain::Photo), "photo"),
        ("căn lề khổ giấy page margins", Some(AppDomain::Word), "word"),
        ("tạo bảng table và căn giữa align center", Some(AppDomain::Word), "word"),
        ("tính hàm vlookup formula excel", Some(AppDomain::Excel), "grid"),
        ("thêm biểu đồ chart vào slide", Some(AppDomain::PowerPoint), "deck"),
        ("vẽ hình chữ nhật và đường tròn", Some(AppDomain::AutoCad), "cad"),
        ("trích xuất vector xuất dxf từ pdf", Some(AppDomain::Pdf), "pdf"),
        ("tạo frame và component figma", Some(AppDomain::Fig), "fig"),
        ("thêm phụ đề subtitle vào timeline", Some(AppDomain::Film), "film"),
        ("kiểm tra hộp thư mailbox và đính kèm", Some(AppDomain::Mail), "mail"),
        ("tạo ghi chú note mới", Some(AppDomain::Note), "note"),
    ];

    let mut t2_search_ns = 0u128;
    for (q, dom, expected_server) in tier2_queries {
        let start = Instant::now();
        let hits = loaded_t2.search(
            q,
            &SubtoolSearchOptions {
                top_k: 6,
                domain: *dom,
                ..Default::default()
            },
        );
        t2_search_ns += start.elapsed().as_nanos();
        assert!(!hits.is_empty(), "expected Tier-2 hits for `{q}`");
        assert_eq!(
            hits[0].server_id, *expected_server,
            "expected server `{expected_server}` for `{q}`, got {:?}",
            hits[0]
        );
    }

    let t2_search_avg_ms = (t2_search_ns as f64) / (tier2_queries.len() as f64) / 1_000_000.0;
    let tier2_search_budget_ms = if cfg!(debug_assertions) { 10.0 } else { 1.0 };
    assert!(
        t2_search_avg_ms < tier2_search_budget_ms,
        "Tier-2 search average {t2_search_avg_ms:.3}ms exceeded {tier2_search_budget_ms}ms budget"
    );

    // Formula vs Command cue verification on real 9600+ catalog.
    let formula_hits = loaded_t2.search(
        "hàm VLOOKUP tính tổng excel",
        &SubtoolSearchOptions {
            top_k: 6,
            domain: Some(AppDomain::Excel),
            ..Default::default()
        },
    );
    assert!(formula_hits.iter().any(|h| h.kind == SubtoolKind::Function && h.subtool_id == "VLOOKUP"));

    let block = format_relevant_subtools_block(&formula_hits, 1200);
    assert!(block.starts_with("<relevant_subtools>"));
    assert!(block.len() <= 1200);

    println!(
        "BENCHMARK_TIMINGS: tier1_load_avg_ms={t1_load_avg_ms:.3} tier1_search_avg_ms={t1_search_avg_ms:.3} tier2_load_avg_ms={t2_load_avg_ms:.3} tier2_search_avg_ms={t2_search_avg_ms:.3} subtool_count={} tier2_bytes={}",
        tier2.len(),
        raw_t2.len()
    );
}
