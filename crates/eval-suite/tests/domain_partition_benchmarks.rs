use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;
use std::time::Instant;

use agent_harness::context::{
    compact_list_commands_output, compact_list_commands_scoped, estimate_text_tokens,
    estimate_tools_tokens,
};
use eval_suite::collect_files_recursive;
use mcp_router::{
    AppDomain, HybridRetriever, StickyToolTracker, SubtoolIndex, SubtoolKind,
    SubtoolSearchOptions, SubtoolSeed, ToolRegistry, build_mock_catalog, bundled_craft_seeds,
    bundled_craft_subtools, classify_subdomain, default_embedder, format_relevant_subtools_block,
    select_turn_tools_with_cache_for_servers,
};
use serde_json::{Value, json};
use tempfile::TempDir;

struct SubtoolBenchmarkCase {
    query: &'static str,
    domain: AppDomain,
    expected_server: &'static str,
    expected_subdomain: &'static str,
    expected_subtools: &'static [&'static str],
}

fn representative_subtool_queries() -> Vec<SubtoolBenchmarkCase> {
    vec![
        // 1. Word (3 distinct sub-domains)
        SubtoolBenchmarkCase {
            query: "Tìm kiếm và thay thế văn bản find and replace trong tài liệu .docx",
            domain: AppDomain::Word,
            expected_server: "word",
            expected_subdomain: "text_editing",
            expected_subtools: &["edit.findReplace", "edit.replace", "edit.replaceAll"],
        },
        SubtoolBenchmarkCase {
            query: "Chèn bảng dữ liệu insert table vào tài liệu Word",
            domain: AppDomain::Word,
            expected_server: "word",
            expected_subdomain: "tables_insert",
            expected_subtools: &["insert.table"],
        },
        SubtoolBenchmarkCase {
            query: "Căn lề khổ giấy page margins setup trong Word .docx",
            domain: AppDomain::Word,
            expected_server: "word",
            expected_subdomain: "page_layout",
            expected_subtools: &["layout.margins"],
        },
        // 2. Excel / Grid (3 distinct sub-domains incl. formula function)
        SubtoolBenchmarkCase {
            query: "Tính hàm VLOOKUP tra cứu bảng Excel formula function",
            domain: AppDomain::Excel,
            expected_server: "grid",
            expected_subdomain: "formulas_lookup_text_logic",
            expected_subtools: &["VLOOKUP"],
        },
        SubtoolBenchmarkCase {
            query: "Tạo biểu đồ insert chart từ vùng dữ liệu bảng tính Excel",
            domain: AppDomain::Excel,
            expected_server: "grid",
            expected_subdomain: "charts_insert",
            expected_subtools: &["insert.chart", "insert.recommendedCharts", "chart.set"],
        },
        SubtoolBenchmarkCase {
            query: "Tạo bảng tổng hợp pivotTable summarize data trong trang tính Excel",
            domain: AppDomain::Excel,
            expected_server: "grid",
            expected_subdomain: "tables_pivot_data",
            expected_subtools: &["insert.pivotTable", "table.summarizePivot"],
        },
        // 3. PowerPoint / Deck (3 distinct sub-domains)
        SubtoolBenchmarkCase {
            query: "Thêm slide mới new slide vào bài thuyết trình .pptx",
            domain: AppDomain::PowerPoint,
            expected_server: "deck",
            expected_subdomain: "slides_sections",
            expected_subtools: &["slide.new", "slide.duplicate"],
        },
        SubtoolBenchmarkCase {
            query: "Thêm hiệu ứng animation add transition cho slide PowerPoint",
            domain: AppDomain::PowerPoint,
            expected_server: "deck",
            expected_subdomain: "animations_transitions",
            expected_subtools: &["animation.add", "animation.set", "transition.set"],
        },
        SubtoolBenchmarkCase {
            query: "Chèn biểu đồ chart vào trang chiếu slide .pptx",
            domain: AppDomain::PowerPoint,
            expected_server: "deck",
            expected_subdomain: "tables_media",
            expected_subtools: &["insert.chart", "chart.type"],
        },
        // 4. PDF (3 distinct sub-domains)
        SubtoolBenchmarkCase {
            query: "Nhận dạng chữ OCR recognize text từ tài liệu PDF scan",
            domain: AppDomain::Pdf,
            expected_server: "pdf",
            expected_subdomain: "text_ocr",
            expected_subtools: &["ocr_recognize", "ocr_words"],
        },
        SubtoolBenchmarkCase {
            query: "Che mờ thông tin nhạy cảm redact mark apply watermark trên PDF",
            domain: AppDomain::Pdf,
            expected_server: "pdf",
            expected_subdomain: "security_redaction",
            expected_subtools: &["redact_mark", "redact_apply", "doc_watermark"],
        },
        SubtoolBenchmarkCase {
            query: "Xuất trang PDF sang file DXF export_dxf",
            domain: AppDomain::Pdf,
            expected_server: "pdf",
            expected_subdomain: "document_lifecycle",
            expected_subtools: &["doc_export_dxf"],
        },
        // 5. AutoCAD / CAD (3 distinct sub-domains)
        SubtoolBenchmarkCase {
            query: "Vẽ đường tròn circle và đường đa tuyến polyline pline trong bản vẽ .dwg",
            domain: AppDomain::AutoCad,
            expected_server: "cad",
            expected_subdomain: "drawing_geometry",
            expected_subtools: &["pline", "circle"],
        },
        SubtoolBenchmarkCase {
            query: "Tạo mới layer và thiết lập thuộc tính layer trong AutoCAD",
            domain: AppDomain::AutoCad,
            expected_server: "cad",
            expected_subdomain: "layers_blocks_styles",
            expected_subtools: &["layer.new", "layer", "layer.set"],
        },
        SubtoolBenchmarkCase {
            query: "Đo kích thước dimension qdim trên bản vẽ kỹ thuật CAD",
            domain: AppDomain::AutoCad,
            expected_server: "cad",
            expected_subdomain: "annotation_dimension",
            expected_subtools: &["dim", "qdim"],
        },
        // 6. Fig / Figma (3 distinct sub-domains)
        SubtoolBenchmarkCase {
            query: "Tạo khung frame mới create frame thiết kế giao diện .fig",
            domain: AppDomain::Fig,
            expected_server: "fig",
            expected_subdomain: "frames_boards_layout",
            expected_subtools: &["frame.create"],
        },
        SubtoolBenchmarkCase {
            query: "Tạo component create component set trong Figma",
            domain: AppDomain::Fig,
            expected_server: "fig",
            expected_subdomain: "components_variables",
            expected_subtools: &["component.create", "component.createSet"],
        },
        SubtoolBenchmarkCase {
            query: "In đậm chữ text bold và căn lề trái alignLeft trong Figma",
            domain: AppDomain::Fig,
            expected_server: "fig",
            expected_subdomain: "text_styles",
            expected_subtools: &["text.bold", "text.alignLeft", "text.italic"],
        },
        // 7. Photo (3 distinct sub-domains)
        SubtoolBenchmarkCase {
            query: "Làm mờ ảnh gaussian blur filter trên banner",
            domain: AppDomain::Photo,
            expected_server: "photo",
            expected_subdomain: "filters_effects",
            expected_subtools: &["filter.blur.gaussianBlur", "filter.blur.blur"],
        },
        SubtoolBenchmarkCase {
            query: "Cắt ảnh image crop theo khung hình chữ nhật",
            domain: AppDomain::Photo,
            expected_server: "photo",
            expected_subdomain: "canvas_transform",
            expected_subtools: &["image.crop", "image.perspectiveCrop"],
        },
        SubtoolBenchmarkCase {
            query: "Tạo layer mới hoặc clipping mask trong trình chỉnh ảnh Photo",
            domain: AppDomain::Photo,
            expected_server: "photo",
            expected_subdomain: "layers_masks",
            expected_subtools: &["layer.new.layer", "layer.createClippingMask"],
        },
        // 8. Film (3 distinct sub-domains)
        SubtoolBenchmarkCase {
            query: "Thêm track phụ đề captions newTrack vào timeline video",
            domain: AppDomain::Film,
            expected_server: "film",
            expected_subdomain: "captions_audio",
            expected_subtools: &["captions.newTrack", "captions.setTrack"],
        },
        SubtoolBenchmarkCase {
            query: "Cắt ngắn đoạn clip trim edit trên timeline video",
            domain: AppDomain::Film,
            expected_server: "film",
            expected_subdomain: "timeline_clips",
            expected_subtools: &["trim.edit", "timeline.trim"],
        },
        SubtoolBenchmarkCase {
            query: "Xuất dự án video export EDL interchange từ Film",
            domain: AppDomain::Film,
            expected_server: "film",
            expected_subdomain: "file_export",
            expected_subtools: &["file.exportEdl", "file.exportInterchange"],
        },
        // 9. Mail (3 distinct sub-domains)
        SubtoolBenchmarkCase {
            query: "Gửi email compose send message tới người nhận",
            domain: AppDomain::Mail,
            expected_server: "mail",
            expected_subdomain: "compose_send",
            expected_subtools: &["compose.send"],
        },
        SubtoolBenchmarkCase {
            query: "Xóa thư email delete hoặc đánh dấu đã đọc mark read trong Mail",
            domain: AppDomain::Mail,
            expected_server: "mail",
            expected_subdomain: "mailbox_messages",
            expected_subtools: &["mail.delete", "mail.deletePermanently", "mail.markShownRead"],
        },
        SubtoolBenchmarkCase {
            query: "Tạo lịch hẹn calendar new appointment trong Mail",
            domain: AppDomain::Mail,
            expected_server: "mail",
            expected_subdomain: "calendar_tasks",
            expected_subtools: &["calendar.new", "view.calendar"],
        },
        // 10. Note (3 distinct sub-domains)
        SubtoolBenchmarkCase {
            query: "Tạo sổ ghi chú notebook create mới",
            domain: AppDomain::Note,
            expected_server: "note",
            expected_subdomain: "notebooks_pages",
            expected_subtools: &["notebook.create"],
        },
        SubtoolBenchmarkCase {
            query: "Tìm kiếm nội dung ghi chú search query hoặc tìm theo thẻ tags",
            domain: AppDomain::Note,
            expected_server: "note",
            expected_subdomain: "search_tags_tasks",
            expected_subtools: &["search.query", "tags.find"],
        },
        SubtoolBenchmarkCase {
            query: "Chuẩn bị xuất sổ tay ghi chú export prepare portable",
            domain: AppDomain::Note,
            expected_server: "note",
            expected_subdomain: "export_backup_settings",
            expected_subtools: &["export.prepare", "export.write"],
        },
    ]
}

fn build_discovery_payload_for_app(seeds: &[&SubtoolSeed], include_non_commands: bool) -> (String, String, usize) {
    let mut items = Vec::new();
    let mut server = String::new();
    let mut raw_tool = String::new();
    for s in seeds {
        if !include_non_commands && s.kind != SubtoolKind::Command {
            continue;
        }
        if server.is_empty() {
            server = s.server_id.clone();
            raw_tool = match s.kind {
                SubtoolKind::Function => "list_functions".to_string(),
                SubtoolKind::CompactTool => "tool_search".to_string(),
                SubtoolKind::Command => {
                    if matches!(s.server_id.as_str(), "pdf" | "photo" | "film") {
                        "command_list".to_string()
                    } else {
                        "list_commands".to_string()
                    }
                }
            };
        }
        items.push(json!({
            "id": s.subtool_id,
            "category": s.category,
            "label": s.title,
            "description": s.description,
            "params": s.params_compact,
            "location": s.category,
            "mutates": s.is_destructive,
        }));
    }
    let tool_name = format!("{server}__{raw_tool}");
    let payload = json!({
        "total": items.len(),
        "commands": items,
    })
    .to_string();
    (tool_name, payload, items.len())
}

#[test]
fn sharded_subtool_index_zero_sqlite_and_100pct_coverage() {
    let subtools = bundled_craft_subtools().expect("bundled_craft_subtools should build");
    assert_eq!(subtools.len(), 9638, "expected exact 9,638 bundled subtools");

    let tmp = TempDir::new().unwrap();
    let sharded_dir = tmp.path().join("subtools");
    subtools.save_sharded(&sharded_dir).unwrap();

    // Zero SQLite files under sharded TempDir
    let files = collect_files_recursive(tmp.path()).unwrap();
    assert!(
        files.iter().any(|p| p.file_name().and_then(|n| n.to_str()) == Some("manifest.bin")),
        "expected manifest.bin in sharded directory"
    );
    for f in &files {
        let lower = f.to_string_lossy().to_ascii_lowercase();
        assert!(!lower.ends_with(".db") && !lower.contains("sqlite"), "unexpected sqlite file: {lower}");
    }

    // Reload full sharded index and verify 100% coverage & zero collapsed subdomains
    let reloaded = SubtoolIndex::load_sharded(&sharded_dir).unwrap();
    assert_eq!(reloaded.len(), 9638);

    for i in 0..reloaded.len() {
        let entry = reloaded.get(i).expect("contiguous global shard offset index");
        assert!(entry.domain.is_some(), "missing AppDomain for {}:{}", entry.server_id, entry.subtool_id);
        assert!(!entry.subdomain.is_empty(), "empty subdomain for {}:{}", entry.server_id, entry.subtool_id);
        assert_ne!(entry.subdomain, "general", "bundled craft entry fell back to general: {}:{}", entry.server_id, entry.subtool_id);
    }

    for srv in [
        "word", "grid", "deck", "mail", "note", "pdf", "cad", "fig", "photo", "film", "effect",
    ] {
        let dom = AppDomain::from_server_id(srv).unwrap();
        let summaries = reloaded.list_subdomains(Some(dom), &[srv.to_string()]);
        assert!(summaries.len() >= 4, "expected >=4 functional subdomains for {srv}, got {}", summaries.len());
        let max_bucket = summaries.iter().map(|s| s.count).max().unwrap_or(0);
        let total: usize = summaries.iter().map(|s| s.count).sum();
        assert!(
            max_bucket < total,
            "app {srv} collapsed into a single subdomain ({max_bucket}/{total})"
        );
    }
}

#[test]
fn before_vs_after_discovery_payload_and_prompt_context_benchmarks() {
    let seeds = bundled_craft_seeds().unwrap();
    let subtools = SubtoolIndex::build_from_seeds(seeds.clone());
    let embedder = default_embedder();
    let tier1_reg = ToolRegistry::bundled_craft_registry(embedder.as_ref()).unwrap();

    let mut by_app: BTreeMap<&str, Vec<&SubtoolSeed>> = BTreeMap::new();
    for s in &seeds {
        by_app.entry(s.server_id.as_str()).or_default().push(s);
    }

    let app_queries: &[(&str, &str)] = &[
        ("word", "Chèn bảng dữ liệu và căn lề trang .docx"),
        ("grid", "Tính hàm VLOOKUP và tạo biểu đồ .xlsx"),
        ("deck", "Thêm slide mới và hiệu ứng animation .pptx"),
        ("mail", "Gửi email và lưu tệp đính kèm"),
        ("note", "Tìm kiếm ghi chú theo thẻ tags"),
        ("pdf", "Nhận dạng chữ OCR và che mờ redact PDF"),
        ("cad", "Vẽ polyline và quản lý layer bản vẽ .dwg"),
        ("fig", "Tạo frame và component trong Figma"),
        ("photo", "Làm mờ gaussian blur và cắt ảnh"),
        ("film", "Thêm phụ đề captions và cắt clip video"),
    ];

    let mut total_base_cmds = 0usize;
    let mut total_after_cmds = 0usize;
    let mut total_base_bytes = 0usize;
    let mut total_after_bytes = 0usize;
    let mut total_base_tokens = 0usize;
    let mut total_after_tokens = 0usize;

    println!("\n=== BENCHMARK METRIC 1 & 2: DISCOVERY RESPONSE (BEFORE vs AFTER) ===");
    println!(
        "{:<6} | {:>10} -> {:<8} ({:>6}) | {:>10} -> {:<8} | {:>9} -> {:<8} ({:>6})",
        "App", "BaseCmds", "AfterCmd", "CmdRed", "BaseBytes", "AfterB", "BaseTok", "AfterTok", "TokRed"
    );

    for (app, query) in app_queries {
        let app_seeds = &by_app[app];
        let (tool_name, raw_payload, item_count) = build_discovery_payload_for_app(app_seeds, true);

        // Baseline: `compact_list_commands_output` (only matched `*_list_commands` / `*_command_list`;
        // `pdf__tool_search` and `grid__list_functions` fell through uncompacted at baseline)
        let base_compacted = compact_list_commands_output(&tool_name, &raw_payload)
            .unwrap_or_else(|| raw_payload.clone());
        let base_cmds = item_count;
        let base_bytes = base_compacted.len();
        let base_tokens = estimate_text_tokens(&base_compacted);

        // After: `compact_list_commands_scoped`
        let after_compacted = compact_list_commands_scoped(
            &tool_name,
            &json!({}),
            &raw_payload,
            query,
            Some(&subtools),
        )
        .expect("compact_list_commands_scoped must compact all discovery tools");
        let after_cmds = after_compacted
            .lines()
            .filter(|l| {
                !l.is_empty()
                    && !l.contains("commands:")
                    && !l.starts_with("Showing ")
            })
            .count();
        let after_bytes = after_compacted.len();
        let after_tokens = estimate_text_tokens(&after_compacted);

        assert!(
            after_cmds <= 24,
            "expected <= 24 inline commands for {app}, got {after_cmds}"
        );
        assert!(
            after_bytes <= 2_400,
            "expected <= 2,400 bytes for {app}, got {after_bytes}"
        );
        assert!(
            after_tokens <= 650,
            "expected <= 650 tokens for {app}, got {after_tokens}"
        );
        if base_cmds >= 300 {
            let tok_reduction = 1.0 - (after_tokens as f64 / base_tokens as f64);
            assert!(
                tok_reduction >= 0.85,
                "expected >= 85% token reduction on large app {app}, got {:.2}%",
                tok_reduction * 100.0
            );
        }

        let cmd_red = (1.0 - (after_cmds as f64 / base_cmds as f64)) * 100.0;
        let tok_red = (1.0 - (after_tokens as f64 / base_tokens as f64)) * 100.0;
        println!(
            "{:<6} | {:>10} -> {:<8} ({:>5.1}%) | {:>10} -> {:<8} | {:>9} -> {:<8} ({:>5.1}%)",
            app, base_cmds, after_cmds, cmd_red, base_bytes, after_bytes, base_tokens, after_tokens, tok_red
        );

        total_base_cmds += base_cmds;
        total_after_cmds += after_cmds;
        total_base_bytes += base_bytes;
        total_after_bytes += after_bytes;
        total_base_tokens += base_tokens;
        total_after_tokens += after_tokens;
    }

    let overall_cmd_red = 1.0 - (total_after_cmds as f64 / total_base_cmds as f64);
    let overall_tok_red = 1.0 - (total_after_tokens as f64 / total_base_tokens as f64);
    println!(
        "TOTAL  | {:>10} -> {:<8} ({:>5.1}%) | {:>10} -> {:<8} | {:>9} -> {:<8} ({:>5.1}%)",
        total_base_cmds,
        total_after_cmds,
        overall_cmd_red * 100.0,
        total_base_bytes,
        total_after_bytes,
        total_base_tokens,
        total_after_tokens,
        overall_tok_red * 100.0
    );
    assert!(
        overall_cmd_red >= 0.95,
        "expected >= 95% overall discovery command count reduction, got {:.2}%",
        overall_cmd_red * 100.0
    );
    assert!(
        overall_tok_red >= 0.90,
        "expected >= 90% overall discovery token reduction, got {:.2}%",
        overall_tok_red * 100.0
    );

    // Full Turn Prompt Context Comparison:
    // Baseline: 310 unminified Tier-1 tools + compacted Photo list_commands dump
    // After: <= 12 minified Tier-1 tools + <= 6 Tier-2 <relevant_subtools> block
    let all_tier1_specs: Vec<_> = tier1_reg
        .entries
        .iter()
        .filter_map(|e| tier1_reg.to_tool_spec_by_name(&e.full_name).ok())
        .collect();
    assert_eq!(all_tier1_specs.len(), 310);
    let (_, photo_raw, _) = build_discovery_payload_for_app(&by_app["photo"], true);
    let photo_base_dump = compact_list_commands_output("photo__command_list", &photo_raw).unwrap();
    let baseline_turn_tokens =
        estimate_tools_tokens(&all_tier1_specs) + estimate_text_tokens(&photo_base_dump);

    let retriever = HybridRetriever::new(Arc::new(tier1_reg.clone()), embedder);
    let sticky = StickyToolTracker::new(5);
    let all_servers: Vec<String> = app_queries.iter().map(|(s, _)| (*s).to_string()).collect();
    let turn_sel = select_turn_tools_with_cache_for_servers(
        &tier1_reg,
        &retriever,
        &sticky,
        "Làm mờ ảnh gaussian blur trên banner",
        &[AppDomain::Photo],
        Some(&all_servers),
        12,
        None,
        false,
    )
    .unwrap();
    let subtool_hits = subtools.search(
        "Làm mờ ảnh gaussian blur trên banner",
        &SubtoolSearchOptions {
            top_k: 6,
            domain: Some(AppDomain::Photo),
            domains: vec![AppDomain::Photo],
            subdomain: None,
            servers: all_servers,
            strict_domain_filter: true,
            include_destructive: true,
        },
    );
    let subtools_block = format_relevant_subtools_block(&subtool_hits, 1_200);
    assert!(turn_sel.tools.len() <= 12);
    assert!(subtool_hits.len() <= 6);
    assert!(subtools_block.len() <= 1_200);

    let after_turn_tokens =
        estimate_tools_tokens(&turn_sel.tools) + estimate_text_tokens(&subtools_block);
    let turn_tok_red = 1.0 - (after_turn_tokens as f64 / baseline_turn_tokens as f64);
    println!(
        "\n=== FULL TURN PROMPT BUDGET (Tier-1 Tools + Subtools/Discovery) ===\nBaseline: {} Tier-1 tools + full dump = {} tokens\nAfter:    {} Tier-1 tools + {} Tier-2 subtools = {} tokens ({:.1}% reduction)",
        all_tier1_specs.len(),
        baseline_turn_tokens,
        turn_sel.tools.len(),
        subtool_hits.len(),
        after_turn_tokens,
        turn_tok_red * 100.0
    );
    assert!(
        turn_tok_red >= 0.75,
        "expected >= 75% full turn token reduction, got {:.2}%",
        turn_tok_red * 100.0
    );
}

#[test]
fn sharded_load_and_partitioned_search_latency_and_36plus_query_accuracy() {
    let subtools = bundled_craft_subtools().unwrap();
    let tmp = TempDir::new().unwrap();
    let mono_path = tmp.path().join("subtools_index.bin");
    let sharded_dir = tmp.path().join("subtools");
    subtools.save_bincode(&mono_path).unwrap();
    subtools.save_sharded(&sharded_dir).unwrap();

    // Warm up OS cache before load latency measurements
    let _ = SubtoolIndex::load_bincode(&mono_path).unwrap();
    let _ = SubtoolIndex::load_sharded_for_domains(&sharded_dir, &[AppDomain::Photo]).unwrap();

    let mut mono_ns = 0u128;
    let mut shard_ns = 0u128;
    for _ in 0..5 {
        let t0 = Instant::now();
        let m = SubtoolIndex::load_bincode(&mono_path).unwrap();
        mono_ns += t0.elapsed().as_nanos();
        assert_eq!(m.len(), 9638);

        let t1 = Instant::now();
        let s = SubtoolIndex::load_sharded_for_domains(&sharded_dir, &[AppDomain::Photo]).unwrap();
        shard_ns += t1.elapsed().as_nanos();
        assert_eq!(s.len(), 961);
    }
    let mono_load_ms = (mono_ns as f64) / 5.0 / 1_000_000.0;
    let shard_load_ms = (shard_ns as f64) / 5.0 / 1_000_000.0;
    let photo_shard_bytes = fs::metadata(sharded_dir.join("photo.bin")).unwrap().len();
    let mono_bytes = fs::metadata(&mono_path).unwrap().len();

    println!(
        "\n=== BENCHMARK METRIC 3: INDEX SIZE & LOAD LATENCY ===\nMonolithic subtools_index.bin: {} bytes, load_avg = {:.3} ms (9638 entries)\nSharded photo.bin:             {} bytes, load_avg = {:.3} ms (961 entries, {:.1}% smaller)",
        mono_bytes,
        mono_load_ms,
        photo_shard_bytes,
        shard_load_ms,
        (1.0 - (photo_shard_bytes as f64 / mono_bytes as f64)) * 100.0
    );
    assert!(
        shard_load_ms < mono_load_ms,
        "expected single-domain sharded load ({shard_load_ms:.3}ms) faster than monolithic load ({mono_load_ms:.3}ms)"
    );

    // Warm up search
    let _ = subtools.search("warmup gaussian blur", &SubtoolSearchOptions::default());

    let cases = representative_subtool_queries();
    assert_eq!(cases.len(), 30);

    let mut global_ns = 0u128;
    let mut partitioned_ns = 0u128;
    let mut global_purity_hits = 0usize;
    let mut partitioned_purity_hits = 0usize;
    let mut recall_at_6 = 0usize;
    let mut misses = Vec::new();

    for case in &cases {
        // Unscoped global search (baseline behavior)
        let tg = Instant::now();
        let global_hits = subtools.search(
            case.query,
            &SubtoolSearchOptions {
                top_k: 6,
                domain: None,
                domains: Vec::new(),
                subdomain: None,
                servers: Vec::new(),
                strict_domain_filter: false,
                include_destructive: true,
            },
        );
        global_ns += tg.elapsed().as_nanos();
        if global_hits.first().is_some_and(|h| h.domain == Some(case.domain)) {
            global_purity_hits += 1;
        }

        // Domain-partitioned shard search
        let tp = Instant::now();
        let part_hits = subtools.search(
            case.query,
            &SubtoolSearchOptions {
                top_k: 6,
                domain: Some(case.domain),
                domains: vec![case.domain],
                subdomain: None,
                servers: vec![case.expected_server.to_string()],
                strict_domain_filter: true,
                include_destructive: true,
            },
        );
        partitioned_ns += tp.elapsed().as_nanos();

        assert!(
            !part_hits.is_empty(),
            "expected hits for domain {:?} query `{}`",
            case.domain,
            case.query
        );
        assert!(
            part_hits.iter().all(|h| h.domain == Some(case.domain) && h.server_id == case.expected_server),
            "cross-domain leak in partitioned search for `{}`: {:?}",
            case.query,
            part_hits
        );
        if part_hits[0].domain == Some(case.domain) {
            partitioned_purity_hits += 1;
        }
        assert!(
            part_hits.iter().any(|h| h.subdomain == case.expected_subdomain),
            "expected subdomain `{}` among top-6 hits for `{}`; got {:?}",
            case.expected_subdomain,
            case.query,
            part_hits.iter().map(|h| (&h.subtool_id, &h.subdomain)).collect::<Vec<_>>()
        );

        let hit_ids: Vec<&str> = part_hits.iter().map(|h| h.subtool_id.as_str()).collect();
        if case.expected_subtools.iter().any(|exp| hit_ids.contains(exp)) {
            recall_at_6 += 1;
        } else {
            misses.push((case.query, case.expected_subtools, hit_ids.iter().map(|s| s.to_string()).collect::<Vec<_>>()));
        }
    }

    // 2 solid & vector queries (domain inference + Tier-1 mock routing + subdomain classification)
    let embedder = default_embedder();
    let mock_reg = Arc::new(ToolRegistry::build_from_tools(build_mock_catalog(), embedder.as_ref()).unwrap());
    let mock_ret = HybridRetriever::new(mock_reg, embedder);
    for (q, dom, exp_tool, exp_sub) in [
        ("Tính thể tích khối lượng mass properties mô hình 3D assembly.step", AppDomain::Solid, "solid__mass_properties", "inspection_bom"),
        ("Thực hiện boolean path union trên file logo.svg", AppDomain::Vector, "vector__boolean_op", "vector_paths"),
    ] {
        let inferred = AppDomain::infer_from_query(q);
        assert!(inferred.contains(&dom), "expected {dom:?} inferred for `{q}`, got {inferred:?}");
        let hits = mock_ret.search_for_servers(q, &[dom], None, 4).unwrap();
        assert!(hits.iter().any(|h| h.full_name == exp_tool));
        assert!(hits.iter().all(|h| h.domain == Some(dom)));
        let sub = classify_subdomain(Some(dom), dom.canonical_server_id(), exp_tool.split_once("__").unwrap().1, "", SubtoolKind::Command);
        assert_eq!(sub, exp_sub);
    }

    // 3 multi-domain queries (`word+grid`, `pdf+cad`, `photo+deck`) — 0 leaks outside the 2 requested domains
    let multi_cases: &[(&str, &[AppDomain], &[&str])] = &[
        (
            "Chèn bảng và tính hàm VLOOKUP vào báo cáo .docx và bảng tính .xlsx",
            &[AppDomain::Word, AppDomain::Excel],
            &["word", "grid"],
        ),
        (
            "Xuất bản vẽ DXF từ file PDF sang layer bản vẽ AutoCAD .dwg",
            &[AppDomain::Pdf, AppDomain::AutoCad],
            &["pdf", "cad"],
        ),
        (
            "Làm mờ ảnh gaussian blur và chèn biểu đồ vào slide .pptx",
            &[AppDomain::Photo, AppDomain::PowerPoint],
            &["photo", "deck"],
        ),
    ];
    for (q, allowed_doms, allowed_srvs) in multi_cases {
        let hits = subtools.search(
            q,
            &SubtoolSearchOptions {
                top_k: 6,
                domain: None,
                domains: allowed_doms.to_vec(),
                subdomain: None,
                servers: allowed_srvs.iter().map(|s| (*s).to_string()).collect(),
                strict_domain_filter: true,
                include_destructive: true,
            },
        );
        assert!(!hits.is_empty(), "expected multi-domain hits for `{q}`");
        for h in &hits {
            assert!(
                h.domain.is_some_and(|d| allowed_doms.contains(&d)),
                "cross-domain leak in multi-domain query `{q}`: {:?}",
                h
            );
        }
    }

    let global_avg_ms = (global_ns as f64) / (cases.len() as f64) / 1_000_000.0;
    let part_avg_ms = (partitioned_ns as f64) / (cases.len() as f64) / 1_000_000.0;
    let recall_pct = (recall_at_6 as f64 / cases.len() as f64) * 100.0;
    let part_purity_pct = (partitioned_purity_hits as f64 / cases.len() as f64) * 100.0;
    let global_purity_pct = (global_purity_hits as f64 / cases.len() as f64) * 100.0;

    println!(
        "\n=== BENCHMARK METRIC 3 & 4: SEARCH LATENCY, PURITY & RECALL (30+5+3 Queries) ===\nGlobal unscoped search avg:    {:.3} ms | Top-1 domain purity: {:.1}% ({}/{})\nPartitioned shard search avg:  {:.3} ms | Top-1 domain purity: {:.1}% ({}/{}), Recall@6: {:.1}% ({}/{})",
        global_avg_ms,
        global_purity_pct,
        global_purity_hits,
        cases.len(),
        part_avg_ms,
        part_purity_pct,
        partitioned_purity_hits,
        cases.len(),
        recall_pct,
        recall_at_6,
        cases.len()
    );

    let search_budget_ms = if cfg!(debug_assertions) { 5.0 } else { 1.0 };
    assert!(
        part_avg_ms < search_budget_ms,
        "partitioned search avg {part_avg_ms:.3}ms exceeded {search_budget_ms}ms budget"
    );
    assert_eq!(partitioned_purity_hits, cases.len(), "expected 100% top-1 domain purity");
    assert!(
        recall_pct >= 95.0,
        "expected Recall@6 >= 95%, got {recall_pct:.1}% ({recall_at_6}/{}); misses={misses:?}",
        cases.len()
    );
}

#[test]
fn noisy_edge_and_wrapper_discovery_benchmarks() {
    let seeds = bundled_craft_seeds().unwrap();
    let subtools = SubtoolIndex::build_from_seeds(seeds.clone());
    let mut by_app: BTreeMap<&str, Vec<&SubtoolSeed>> = BTreeMap::new();
    for s in &seeds {
        by_app.entry(s.server_id.as_str()).or_default().push(s);
    }

    // 1. word__list_commands {}, photo__command_list {}, grid__list_functions {}, pdf__tool_search {}
    for (app, tool_name, include_all) in [
        ("word", "word__list_commands", false),
        ("photo", "photo__command_list", false),
        ("grid", "grid__list_functions", true),
        ("pdf", "pdf__tool_search", true),
    ] {
        let filtered_seeds: Vec<&SubtoolSeed> = by_app[app]
            .iter()
            .copied()
            .filter(|s| {
                if tool_name == "grid__list_functions" {
                    s.kind == SubtoolKind::Function
                } else if tool_name == "pdf__tool_search" {
                    s.kind == SubtoolKind::CompactTool
                } else {
                    include_all || s.kind == SubtoolKind::Command
                }
            })
            .collect();
        let items: Vec<Value> = filtered_seeds
            .iter()
            .map(|s| {
                json!({
                    "id": s.subtool_id,
                    "category": s.category,
                    "label": s.title,
                    "params": s.params_compact,
                })
            })
            .collect();
        let raw = json!({ "total": items.len(), "commands": items }).to_string();
        let out = compact_list_commands_scoped(tool_name, &json!({}), &raw, "", Some(&subtools))
            .expect("discovery tool should compact");
        assert!(out.len() <= 2_400, "{tool_name} exceeded 2,400B: {}", out.len());
        assert!(out.contains("Sub-domains:"), "{tool_name} missing Sub-domains summary: {out}");
    }

    // 2. craft__craft_call_tool wrapper unwrapping with PhotoCraft + command_list + query
    let (_, photo_raw, _) = build_discovery_payload_for_app(&by_app["photo"], true);
    let wrapped_out = compact_list_commands_scoped(
        "craft__craft_call_tool",
        &json!({
            "app": "PhotoCraft",
            "tool": "command_list",
            "args": { "query": "blur" }
        }),
        &photo_raw,
        "làm mờ ảnh",
        Some(&subtools),
    )
    .expect("craft__craft_call_tool wrapper must unwrap and compact");
    assert!(wrapped_out.len() <= 2_400);
    assert!(wrapped_out.contains("photo"), "expected photo server tag: {wrapped_out}");
    assert!(wrapped_out.to_ascii_lowercase().contains("blur"), "expected blur command prioritized: {wrapped_out}");

    // 3. Non-JSON / malformed 200-line discovery payload bounding
    let noisy_plain: String = (0..200)
        .map(|i| format!("cmd.noisy_{i:03} - some arbitrary unformatted help line {i}"))
        .collect::<Vec<_>>()
        .join("\n");
    let plain_out = compact_list_commands_scoped(
        "cad__list_commands",
        &json!({}),
        &noisy_plain,
        "draw polyline",
        Some(&subtools),
    )
    .expect("non-JSON discovery output must still be bounded");
    assert!(plain_out.len() <= 2_400, "non-JSON output exceeded 2,400B: {}", plain_out.len());
    assert!(plain_out.lines().count() <= 28, "expected <= 24 items + header/footer, got {}", plain_out.lines().count());

    // 4. Empty / unknown domain & unknown subdomain fallback
    let empty_dom = subtools.search(
        "blur",
        &SubtoolSearchOptions {
            top_k: 6,
            domain: Some(AppDomain::WebResearch),
            domains: vec![AppDomain::WebResearch],
            strict_domain_filter: true,
            ..Default::default()
        },
    );
    assert!(empty_dom.is_empty(), "strict domain filter on unindexed WebResearch should return empty");

    let bad_sub = subtools.search(
        "blur",
        &SubtoolSearchOptions {
            top_k: 6,
            domain: Some(AppDomain::Photo),
            subdomain: Some("nonexistent_subdomain_xyz".to_string()),
            strict_domain_filter: true,
            ..Default::default()
        },
    );
    assert!(bad_sub.is_empty(), "unknown subdomain filter should safely return empty");

    // 5. VN/EN disambiguation ("mờ" blur vs "mở" open, "biểu đồ" chart)
    let blur_hits = subtools.search(
        "làm mờ ảnh",
        &SubtoolSearchOptions {
            top_k: 6,
            domain: Some(AppDomain::Photo),
            strict_domain_filter: true,
            ..Default::default()
        },
    );
    assert!(
        blur_hits.iter().any(|h| h.subtool_id.to_ascii_lowercase().contains("blur")),
        "expected blur match for 'làm mờ ảnh', got {blur_hits:?}"
    );
    let chart_hits = subtools.search(
        "vẽ biểu đồ",
        &SubtoolSearchOptions {
            top_k: 6,
            domain: Some(AppDomain::Excel),
            strict_domain_filter: true,
            ..Default::default()
        },
    );
    assert!(
        chart_hits.iter().any(|h| h.subtool_id.to_ascii_lowercase().contains("chart")),
        "expected chart match for 'vẽ biểu đồ', got {chart_hits:?}"
    );
}
