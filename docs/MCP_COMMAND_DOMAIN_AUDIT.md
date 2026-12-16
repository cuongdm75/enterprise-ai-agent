# Craft MCP Command Indexing, Domain Partitioning & Routing Audit (R1 / R2 / R3)

**Scope**: Architecture, root-cause audit, domain partitioning design, runtime context-bounding controls, and measured before-vs-after benchmarks across `mcp-router`, `agent-types`, `agent-mcp`, `agent-harness`, `agent-runtime`, `agent-cli`, and `eval-suite`.

---

## 1. R1 — Current-State Audit & Root Causes

### 1.1. Bundled & External Craft MCP Command Inventory

1. **Tier-1 Tool Catalog (`crates/mcp-router/assets/craft_tools_catalog.json` — `240,893` bytes; `crates/mcp-router/src/craft_catalog.rs`)**:
   - Embeds **188** top-level MCP tool specs across **10** bundled Craft apps (`word`: 19, `grid`: 22, `deck`: 25, `mail`: 21, `note`: 10, `pdf`: 17, `cad`: 12, `fig`: 25, `photo`: 20, `film`: 17), enriched by `crates/mcp-router/assets/craft_tool_overrides.toml` (`65,418` bytes; **188** overrides) via `bundled_craft_tools` / `ToolRegistry::bundled_craft_registry`.
2. **Tier-2 Subtool / Command / Function Catalog (`crates/mcp-router/assets/craft_subtools_catalog.zip` — `386,869` bytes compressed / `2,861,236` bytes uncompressed `craft_subtools_catalog.json`; `crates/mcp-router/src/subtool_index.rs`)**:
   - Embeds **5,802** internal entries (`5,062 Command` + `516 Function` + `224 CompactTool`) across the same **10** bundled Craft apps, tagged with **1,009** distinct exact raw `category` strings (**982** case-insensitive / **1,132** summed per server):

| App (`server_id`) | Tier-1 Tools | Tier-2 Subtools (`Command` / `Function` / `CompactTool`) | Parent Execution / Discovery Tools | Raw Categories (Exact) | Raw Catalog JSON (Est. Tokens) |
|---|---:|---:|---|---:|---:|
| `photo` | 20 | **961** (961 / 0 / 0) | `photo__command_run`, `photo__command_list` | 92 | `566,103` B (`141,434` tok) |
| `grid` | 22 | **907** (391 / 516 / 0) | `grid__execute_command`, `grid__evaluate_formula`, `grid__list_commands`, `grid__list_functions` | 128 | `440,510` B (`110,108` tok) |
| `film` | 17 | **748** (748 / 0 / 0) | `film__command_run`, `film__command_list` | 77 | `356,515` B (`89,112` tok) |
| `fig` | 25 | **716** (716 / 0 / 0) | `fig__run_command`, `fig__list_commands` | 82 | `371,837` B (`92,912` tok) |
| `word` | 19 | **685** (685 / 0 / 0) | `word__execute`, `word__list_commands` | 157 | `339,955` B (`84,856` tok) |
| `cad` | 12 | **483** (483 / 0 / 0) | `cad__execute`, `cad__list_commands` | 335 | `245,883` B (`61,456` tok) |
| `pdf` | 17 | **462** (238 / 0 / 224) | `pdf__command_run`, `pdf__tool_call`, `pdf__command_list`, `pdf__tool_search` | 46 | `244,448` B (`61,080` tok) |
| `mail` | 21 | **436** (436 / 0 / 0) | `mail__execute`, `mail__list_commands` | 85 | `251,661` B (`62,818` tok) |
| `deck` | 25 | **331** (331 / 0 / 0) | `deck__run_command`, `deck__list_commands` | 108 | `161,511` B (`40,364` tok) |
| `note` | 10 | **73** (73 / 0 / 0) | `note__execute`, `note__list_commands` | 22 | `32,666` B (`8,167` tok) |
| **Total** | **188** | **5,802** (5,062 / 516 / 224) | — | 1,132 sum (**1,009** global) | `3,011,089` B (`752,307` tok) |

3. **Non-Bundled Craft & External Servers**:
   - `AppDomain` (`crates/mcp-router/src/domain.rs`) defines **12** canonical domains (adding `Solid` and `Vector`).
   - `crates/mcp-router/src/catalog_fixtures.rs` (`build_mock_catalog`) provides **126** deterministic mock tools covering all **12** `AppDomain`s.
   - `crates/craft-installer/craft-manifest.toml` declares `solid`, `vector`, `skylark`, `zalo`, plus 10 `extra_apps` (`light`, `effect`, `ani`, `design`, `sound`, `texture`, `material`, `craft-anything`, `stencil`, `loop`) downloaded at runtime (0 bundled entries prior to live `sync_tools` / capability warmup).

### 1.2. Command-Serving Pipeline & Root Causes (`RC-1`..`RC-4`)

The end-to-end command-serving pipeline runs: `AgentRuntime::open` (`tools_index.bin` + `subtools_index.bin` + `McpCapabilityCache`) → `Harness::run_job` / `SwarmOrchestrator` → `select_turn_tools_with_cache_for_servers` + `<relevant_subtools>` + `<cached_mcp_capabilities>` → `execute_meta_tool_with_subtools_for_servers` or runtime MCP discovery (`*_list_commands`, `*_command_list`, `*_list_functions`, `pdf__tool_search`, `craft__craft_call_tool`) → `process_tool_success*` → `offload_large_payload_with_token_limit`.

Four root causes (`RC-1`..`RC-4`) caused near-full command lists to leak or dump into LLM context:

1. **`RC-1` — Monolithic Flat Tier-2 Index & Full-Index Memory/Scan Coupling**:
   - All **5,802** entries were stored in one flat `subtools_index.bin` (`2,329,227` B in v2; `50.959 ms` debug load) with **1,009** unnormalized raw UI ribbon categories (`"Home › Font"`, `"Type > OpenType > Stylistic Sets"`), no per-domain shards, and global `raw_scores` allocation across all 5,802 entries before filtering.
   - `Harness::run_job` deep-cloned the entire `SubtoolIndex` (`Arc::new(guard.clone())`) per job.
2. **`RC-2` — Unbounded Runtime `*_list_commands` / `*_command_list` / `grid__list_functions` / `pdf__tool_search` Dumps**:
   - Legacy `compact_list_commands_output` (`crates/agent-harness/src/context.rs`) stripped UI metadata (`label`, `location`, `mutates`, `shortcut`) **but emitted every command** (`73`–`961` lines; up to `141,948` B / `35,453` tok for `photo`), exceeding `max_tool_result_bytes` (`8,192` B) and `max_tool_result_tokens` (`1,500` tok) on **9 of 10** apps and forcing scratch offload + extra `scratch__read_chunk` turns.
   - Legacy `is_list_commands_tool` / `is_raw_command_discovery_tool` (`context.rs`) and `is_command_discovery_tool` (`crates/agent-mcp/src/lib.rs`) missed `grid__list_functions` (`516` functions), `pdf__tool_search` (`224` compact tools, `129,575` B raw JSON), `*_command_list` (`agent-mcp`), `craft__craft_call_tool`-wrapped discovery calls, and non-JSON plain text.
3. **`RC-3` — `McpCapabilityCache` Blind Alphabetical Command Slicing**:
   - `McpSupervisor::warm_server_capabilities` (`crates/agent-mcp/src/lib.rs`) populated `CachedServerCapabilities.commands` (`BTreeMap<String, String>` in `crates/agent-mcp/src/capability_cache.rs`).
   - `format_compact_digest` concatenated commands alphabetically and sliced at `900` chars (`<cached_mcp_capabilities>` in `agent-harness/src/lib.rs`), surfacing only ~5–32 `a*` commands with zero task relevance.
4. **`RC-4` — Multi-Domain Drops, Empty `activate_app_domain` Subtools, Swarm Bypass & Broad Edit Fallback**:
   - `Harness::run_job` set `primary_domain_hint` only when `domain_hints.len() == 1`, dropping `strict_domain_filter` on multi-domain prompts (`word` + `grid`).
   - `activate_app_domain` (`crates/mcp-router/src/meta_tools.rs`) returned `subtool_matches: Vec::new()`, withholding Tier-2 command IDs and prompting LLMs to invoke `*_list_commands`.
   - `SwarmOrchestrator` (`crates/agent-harness/src/swarm.rs`) bypassed `mcp-router` entirely, calling `list_all_tools_lenient` + `toolset::select_toolset` without `SubtoolIndex`, meta-tool dispatch, or `StickyToolTracker`.
   - `edit_artifact_in_chat` (`crates/agent-runtime/src/runtime.rs`) routed via `route_chat_servers`, dragging in 4–6 fallback role-pack servers on generic edit instructions even when `artifact_server` was known from the file extension.

---

## 2. R2 — Two-Level Domain Partitioning Architecture

### 2.1. Two-Level Taxonomy (100% Coverage, Zero Omitted Commands)

1. **Level 1 — Application Domain (`AppDomain`, `crates/mcp-router/src/domain.rs`)**:
   - Partitions Craft tools and Tier-2 subtools into **12** canonical domains (`Word`, `Excel`/`grid`, `PowerPoint`/`deck`, `AutoCad`/`cad`, `Pdf`, `Fig`, `Photo`, `Vector`, `Film`, `Solid`, `Mail`, `Note`), covering **100%** of the **188** Tier-1 tools and **100%** of the **5,802** Tier-2 subtools (`entries.iter().all(|e| e.domain.is_some())`).
   - External/business and non-`AppDomain` runtime servers (`jira`, `erp`, `zalo`, `custom_erp`, `extra_apps`) map to isolated `custom_shards` keyed by normalized `server_id`.
2. **Level 2 — Functional Sub-Domain (`SubtoolSubdomain`, `crates/mcp-router/src/subdomain.rs`)**:
   - `classify_subdomain(domain, server_id, subtool_id, category, kind)` deterministically maps all **1,009** noisy raw categories into **68** canonical `snake_case` functional sub-domains across all **12** `AppDomain`s (4–9 per bundled app, 3 each for `Solid` and `Vector`; `GENERAL_SUBDOMAIN = "general"` reserved strictly for unknown/custom external servers):
     - **`word` (685, 6)**: `text_editing`, `formatting_styles`, `tables_insert`, `page_layout`, `review_references`, `file_export`
     - **`excel` / `grid` (907, 9)**: `cells_ranges`, `formulas_math_trig`, `formulas_stats_financial`, `formulas_lookup_text_logic`, `formulas_eng_info_compat`, `tables_pivot_data`, `charts_insert`, `layout_view_review`, `file_workbook`
     - **`powerpoint` / `deck` (331, 6)**: `slides_sections`, `shapes_text`, `tables_media`, `animations_transitions`, `design_theme`, `review_file`
     - **`pdf` (462, 6)**: `document_lifecycle`, `pages_bookmarks`, `text_ocr`, `forms_annotations`, `security_redaction`, `accessibility_measure`
     - **`autocad` / `cad` (483, 6)**: `drawing_geometry`, `modify_edit`, `layers_blocks_styles`, `annotation_dimension`, `viewport_layout`, `file_inspect`
     - **`fig` (716, 6)**: `frames_boards_layout`, `vectors_shapes`, `text_styles`, `components_variables`, `prototype_collab`, `file_view_tools`
     - **`photo` (961, 7)**: `layers_masks`, `filters_effects`, `color_adjustments`, `typography`, `canvas_transform`, `paint_retouch`, `file_document_view`
     - **`film` (748, 6)**: `timeline_clips`, `graphics_masks`, `captions_audio`, `effects_transitions`, `project_media`, `file_export`
     - **`mail` (436, 6)**: `mailbox_messages`, `compose_send`, `calendar_tasks`, `contacts_people`, `sync_rules_account`, `view_file`
     - **`note` (73, 4)**: `notebooks_pages`, `search_tags_tasks`, `media_ink`, `export_backup_settings`
     - **`solid` (3)** & **`vector` (3)**: `model_assembly`, `inspection_bom`, `export_mesh`; `vector_paths`, `styling_brand`, `export_raster`
   - Verified invariant (`bundled_188_tools_and_5802_subtools_100pct_domain_and_subdomain_coverage`): 100% of 5,802 subtools classify into non-empty non-`general` sub-domains within their owning `AppDomain`, with max single sub-domain size `<= 260` entries.

### 2.2. Sharded Memory Layout, Disk Persistence & Backward Compatibility

- **Zero-Duplication `Arc<SubtoolDomainShard>` (`crates/mcp-router/src/subtool_index.rs`)**:
  - `SubtoolIndex` stores `shards: BTreeMap<AppDomain, Arc<SubtoolDomainShard>>`, `custom_shards: BTreeMap<String, Arc<SubtoolDomainShard>>`, and `shard_offsets: Vec<ShardOffset>` (`total_len`). Each `SubtoolDomainShard` isolates its own `entries`, `by_subdomain`, `by_server`, `by_exact_id` / `exact_id_sorted` (FNV-1a hashes), `postings` / `postings_arena` + `postings_slices`, `idf`, `doc_lens`, and `avg_doc_len`.
  - `SubtoolIndex::get(index)` resolves in `O(log S)` via `shard_offsets.partition_point`; `Clone` copies only `Arc` pointers (`O(12)` ref-count bumps) so `Harness::run_job` and `SwarmOrchestrator` keep all shards available for cross-domain meta-tools while Turn-1 retrieval touches only active domain shards.
- **Partitioned Disk Layout (`DataPaths::subtools_dir()` in `crates/agent-types/src/lib.rs`)**:
  - `<root>/subtools/<domain>.bin` and `<root>/subtools/custom_<server>.bin` (magic `EAASUBD\0`, `SUBTOOL_INDEX_VERSION = 3`).
  - `<root>/subtools/manifest.bin` (`SubtoolShardManifest`, magic `EAASUBM\0`, v3).
  - `SubtoolIndex::save_sharded` writes atomically (`sync_all` + `rename`) and prunes stale `.bin` files; `load_sharded`, `load_sharded_for_domains`, `load_sharded_for_servers`, `snapshot_for_servers`, `list_subdomains`, and `browse_subdomain` expose shard-scoped reads.
- **Frozen v1 / v2 / v3 Compatibility & Live Sync Ingestion**:
  - `SubtoolIndex::load_bincode` (`EAASUBT\0`) supports frozen `SubtoolIndexV1` / `SubtoolEntryV1` positional `bincode` migration (v1), `decode_subtool_index_v2` (v2), and `decode_subtool_index_v3` (v3), auto-populating `subdomain` via `classify_subdomain`.
  - `AgentRuntime::open` (`load_or_seed_subtool_index` + `reconcile_subtool_index`) prefers valid `<root>/subtools/manifest.bin`, falls back to `subtools_index.bin` (auto-materializing `<root>/subtools/`), or seeds bundled Craft apps.
  - `AgentRuntime::sync_tools_with_options` writes both `<target_dir>/subtools_index.bin` and `<target_dir>/subtools/` (respecting `--output <custom_path>`), and ingests cached or live-probed `list_commands`/`command_list`/`list_functions` commands (`subtool_seeds_from_commands`) for non-bundled Craft apps (`solid`, `vector`, `extra_apps`) and custom/external servers. `agent-cli` (`load_diagnose_subtool_index`, `load_optional_subtool_index`) follows the same `subtools/`-first precedence.

---

## 3. R3 — Production Selection, Routing & Context Limits

### 3.1. Enforced Budgets & Context Limits

| Surface | Code Location & Symbols | Enforced Limit (Commands / Tools) | Enforced Payload Budget |
|---|---|---|---|
| Active Tier-1 tools per turn | `agent-harness/src/lib.rs` (`clamped_dynamic_tool_limit`), `swarm.rs`, `mcp-router/src/minify.rs` | `dynamic_tool_limit` default **`12`** (clamped **`10..=15`**) | Minified schemas (`enable_schema_minification = true`) |
| `<relevant_subtools>` block | `agent-harness/src/{lib,swarm}.rs`, `mcp-router/src/subtool_index.rs` (`format_relevant_subtools_block`) | `top_k = 6` | **`<= 1,200` chars** (~300 tokens), scoped to active `domains` + `servers` |
| `search_available_tools` (`MetaToolOutput`) | `mcp-router/src/meta_tools.rs` (`SearchAvailableToolsArgs`, `enforce_meta_tool_output_budget`) | `limit` default `8`, clamped **`1..=15`**; `subtool_matches <= 8` (`<= 12` with `domain` + `subdomain`) | **`<= 4,000` bytes** (`MAX_META_TOOL_OUTPUT_BYTES`) via progressive trimming |
| `activate_app_domain` (`MetaToolOutput`) | `mcp-router/src/meta_tools.rs` (`ActivateAppDomainArgs`) | `<= 10` Tier-1 tools + `<= 12` `available_subdomains` + `<= 6` `subtool_matches` | **`<= 4,000` bytes** (`MAX_META_TOOL_OUTPUT_BYTES`) |
| Runtime discovery compaction (`*_list_commands`, `*_command_list`, `*_list_functions`, `pdf__tool_search`, `craft__craft_call_tool`, plain text) | `agent-harness/src/context.rs` (`compact_list_commands_scoped`, `unwrap_discovery_tool_call`), `lib.rs` (`process_tool_success_scoped`), `guard.rs` (`DiscoveryLoopGuard`) | **`<= 24`** commands/lines (**`<= 32`** with explicit `query`/`filter`/`category`/`subdomain`) | **`<= 2,400` bytes** (`SCOPED_LIST_COMMANDS_MAX_BYTES`); excess summarized as `Sub-domains:` counts + `search_available_tools` hint |
| `<cached_mcp_capabilities>` digest | `agent-mcp/src/capability_cache.rs` (`MAX_DIGEST_CHARS_PER_SERVER`, `format_compact_digest`) | Tool list + prefix-grouped command counts (0 raw command dumps) | **`<= 400` chars per active server** (self-contained in `agent-mcp`, zero `mcp-router` dep) |

### 3.2. Multi-Domain Scoping, Swarm Wiring & Artifact Narrowing

- **Multi-Domain `SubtoolSearchOptions::domains` & `subdomain`**: `SubtoolSearchOptions` (`crates/mcp-router/src/subtool_index.rs`) accepts `domains: Vec<AppDomain>` (merged with `domain`) and `subdomain: Option<String>`. `Harness::run_job` (`build_turn_retrieval_context_multi`) and `SwarmOrchestrator` pass all active `domain_hints` with `strict_domain_filter: !domain_hints.is_empty()` so multi-app prompts (`word` + `grid`) remain strictly confined to those domain shards.
- **Discovery Loop Guard Alignment**: `DiscoveryLoopGuard` (`crates/agent-harness/src/guard.rs`, `discovery_server_key`, cap `3`/server/turn) and `agent-mcp/src/lib.rs` (`is_command_discovery_tool`) now cover `*_list_commands`, `*_command_list`, `*_list_functions`, `craft__craft_call_tool`-wrapped discovery calls, and unfiltered `*_tool_search {}`, while exempting parameterized `*_tool_search` (`query`/`category`/`name`/`subdomain`, etc.). Legacy `compact_list_commands_output` / `process_tool_success_with_token_limit` signatures remain intact for backward compatibility.
- **`SwarmOrchestrator` Router Integration**: `AgentRuntime::create_swarm_run` (`crates/agent-runtime/src/runtime.rs`) wires `.with_tool_registry(Arc::clone(&self.tool_registry))` and `.with_subtool_index(Arc::clone(&self.subtool_index))` into `SwarmOrchestrator` (`crates/agent-harness/src/swarm.rs`). Workers use `select_turn_tools_with_cache_for_servers` (cap `10..=15`), `inject_worker_dynamic_builtins`, `<relevant_subtools>` (`<= 1,200` chars), `is_meta_tool` dispatch, `StickyToolTracker`, `DiscoveryLoopGuard`, and `process_tool_success_scoped`, falling back cleanly to legacy `list_all_tools_lenient` + `toolset::select_toolset` when `dynamic_routing_enabled == false` or `tool_registry` is `None`/empty.
- **`edit_artifact_in_chat` Narrowing**: `resolve_edit_artifact_servers` (`crates/agent-runtime/src/runtime.rs`) uses `decompose_user_request` + `artifact_server` instead of `route_chat_servers`, narrowing single-artifact edits (e.g. `.docx` with `"Sửa lại tiêu đề"`) strictly to `["word"]` while leaving `intent.rs` (`route_chat_servers` and `solid`/`vector` `KEYWORD_RULES`) unchanged.

---

## 4. Measured Before-vs-After Benchmarks & Verification

All timings below were recorded under the Cargo **`test` profile (`unoptimized + debuginfo`)** on `d:\enterprise-ai-agent`. Tokens use `agent_harness::context::estimate_text_tokens` and `estimate_tools_tokens`.

### 4.1. Discovery Payload & Full Turn Prompt Context (Before vs After)

Measured via `cargo test -p eval-suite --test domain_partition_benchmarks -- --nocapture --test-threads=1` (`before_vs_after_discovery_payload_and_prompt_context_benchmarks`):

| App (`server_id`) | Baseline Cmds -> After Cmds (Reduction) | Baseline Bytes -> After Bytes | Baseline Tokens -> After Tokens (Reduction) |
|---|---:|---:|---:|
| `word` (`word__list_commands`) | `685` -> `23` (**96.6%**) | `57,864` B -> `2,292` B | `14,461` -> `573` (**96.0%**) |
| `grid` (`grid__list_commands` + `list_functions`) | `907` -> `23` (**97.5%**) | `60,313` B -> `2,397` B | `15,069` -> `599` (**96.0%**) |
| `deck` (`deck__list_commands`) | `331` -> `24` (**92.7%**) | `29,521` B -> `1,822` B | `7,370` -> `455` (**93.8%**) |
| `mail` (`mail__list_commands`) | `436` -> `24` (**94.5%**) | `42,086` B -> `2,057` B | `10,518` -> `515` (**95.1%**) |
| `note` (`note__list_commands`) | `73` -> `24` (**67.1%**) | `2,315` B -> `1,001` B | `579` -> `251` (**56.6%**) |
| `pdf` (`pdf__command_list` + `pdf__tool_search`)* | `462` -> `23` (**95.0%**) | `129,575` B -> `2,360` B | `32,361` -> `590` (**98.2%**) |
| `cad` (`cad__list_commands`) | `483` -> `24` (**95.0%**) | `50,686` B -> `2,124` B | `12,661` -> `531` (**95.8%**) |
| `fig` (`fig__list_commands`) | `716` -> `24` (**96.6%**) | `74,225` B -> `2,316` B | `18,545` -> `579` (**96.9%**) |
| `photo` (`photo__command_list`) | `961` -> `21` (**97.8%**) | `141,948` B -> `2,353` B | `35,453` -> `588` (**98.3%**) |
| `film` (`film__command_list`) | `748` -> `24` (**96.8%**) | `50,044` B -> `1,806` B | `12,510` -> `452` (**96.4%**) |
| **TOTAL (10 Apps)** | **`5,802` -> `234` (96.0%)** | **`638,577` B -> `20,528` B** | **`159,527` -> `5,133` (96.8%)** |

*\*Note: At baseline, `pdf__tool_search` was unmatched by `compact_list_commands_output`, so all 462 PDF items passed through as `129,575` B (`32,361` tok); even if pre-compacted (`BASELINE.md`: `33,734` B / `8,434` tok), `2,360` B (`590` tok) is a **93.0%** token reduction.*

- **Full Turn Prompt Budget (Tier-1 Tools + Tier-2 Subtools/Discovery)**:
  - **Baseline**: `188` unminified Tier-1 tools + compacted `photo` dump = **`76,150` tokens**
  - **After**: `12` minified Tier-1 tools + `6` Tier-2 `<relevant_subtools>` = **`4,469` tokens** (**94.1% reduction**)

### 4.2. Index Size, Load Latency, Search Latency & Accuracy

Measured via `routing_benchmarks` (baseline v2) and `domain_partition_benchmarks` (`sharded_load_and_partitioned_search_latency_and_36plus_query_accuracy`, 30 single-domain + 2 `solid`/`vector` + 3 multi-domain + 3+ edge queries):

| Metric | Baseline (Monolithic) | After (Domain-Partitioned Shards) | Delta |
|---|---:|---:|---:|
| Tier-2 index file size | `2,329,227` B (v2 mono) / `2,539,879` B (v3 mono, `5,802` entries) | `451,625` B (`photo.bin`, `961` entries) | **-82.2%** vs v3 mono |
| Tier-2 load latency (5-iter warm avg, debug) | `50.959 ms` (v2) / `60.199 ms` (v3 mono) | `8.248 ms` (`load_sharded_for_domains([Photo])`) | **7.3x faster** (`-86.3%`) |
| Tier-2 search latency (30 queries, debug avg) | `5.465 ms` (unscoped global scan) | `1.851 ms` (partitioned shard search) | **3.0x faster** (`-66.1%`) |
| Top-1 domain purity & Recall@6 (30 queries) | `100.0%` purity (global on unambiguous queries) | **`100.0%` (`30/30`) purity**, **`100.0%` (`30/30`) Recall@6**, `0` cross-domain leaks | Zero leaks on single & multi-domain |

### 4.3. Verification Suite Commands & Outcomes

- **Pre-edit baseline (`cargo test --workspace --no-fail-fast`)**: `474` passed, `1` failed (`eval-suite` `routing_benchmarks::load_bincode_126_tools_under_5ms_after_warmup`: debug `7.928 ms` / `10.936 ms` vs hardcoded `5.0 ms` budget).
- **Benchmark suite (`cargo test -p eval-suite --test domain_partition_benchmarks -- --nocapture --test-threads=1`)**: **4 passed, 0 failed** (`8.38s`), verifying discovery compaction, prompt budget, sharded load/search latency, 30+5+3 accuracy/isolation, noisy wrapper/non-JSON edge cases, and zero-SQLite `subtools/` persistence.
- **E2E routing suite (`cargo test -p agent-harness --test domain_command_routing_e2e`)**: **6 passed, 0 failed** (`2.25s`), verifying 100% coverage of 188 tools + 5,802 subtools, `<400`-char capability cache prefix grouping, `<= 4,000` B meta-tool output budget, `<= 2,400` B discovery compaction + `craft__craft_call_tool` / non-JSON bounding, multi-domain Turn-1 scoping, and `SwarmOrchestrator` scoped routing + empty-registry fallback.
