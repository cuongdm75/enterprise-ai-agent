# Enterprise AI Agent (EAA) — Architecture & Hardening Handoff

## [Current Architecture — Dual-DB, Web LLM, Research Agent & P0–P3 Hardening]

Beyond Sessions 1–10, EAA has evolved into a 16-crate Rust workspace + Tauri v2 desktop application with the following core subsystems:

- **Dual-DB SQLite Architecture (`agent-storage` + `agent-knowledge`)**:
  - **`<root>/eaa_system.db`** (`agent-storage::Storage`): WAL-mode system database storing `jobs` (indexed via `idx_jobs_created_at` and `idx_jobs_source_updated`), `job_steps`, `approvals`, `snapshots`, `tasks`, `chat_sessions`, `chat_logs` (transactional `append_chat_log`), `task_checkpoints`, `routing_proposals`, `swarm_runs`, `swarm_agents`, `swarm_messages`, `skill_proposals`, `installed_apps`, `mcp_tools`, and `tool_embeddings`. Exposes lightweight `Storage::list_job_summaries()` (excluding `messages_json` and batching task/approval counts in one query) and atomic temp-file + rename rollback (`restore_job` / `restore_job_best_effort`).
  - **`<root>/eaa_knowledge.db`** (`agent-knowledge::KnowledgeStore`): Isolated WAL-mode personal & ephemeral research RAG database powered by `sqlite-vec` (`chunks_vec`) + FTS5 (`chunks_fts`) + `workspaces` / `documents` / `document_chunks` / `indexing_queue`, completely separated from `eaa_system.db`.
  - **Hybrid Search & Ingestion Hardening (`agent-knowledge`)**:
    - `ingest_web_document` binds the target `workspace_id` into `chunks_vec` (preventing cross-workspace leakage).
    - `CraftDocumentIngestor` executes Craft CLIs (`wordcraft-cli`, `gridcraft-cli`, `deckcraft-cli`, `pdfcraft-cli`) with concurrent stdout/stderr draining, a 120s wall-clock timeout, and Windows `CREATE_NO_WINDOW` (`0x0800_0000`).
    - `HybridSearchEngine` supports configurable `min_vec_sim` (`0.25` default for semantic embedders, `0.08` for hash fallback) and `min_rrf_score` cutoffs, tightened top-N `build_hybrid_fts_query`, unlocked `score_workspace_topk` (releasing the DB mutex before cosine scans), and single-query `WHERE c.id IN (...)` batch metadata hydration.
    - `search_with_budget` enforces a 3-chunks-per-document cap and trims boundary overlap between same-document chunks; `index_dir_in_workspace` shares `compute_chunk_content_hash` with `chunker.rs`.
- **Multi-Model & Web Account LLM Gateway (`llm-gateway`)**:
  - Supports OpenAI-compatible, Anthropic Messages, Google Gemini, `LocalBridgeProvider`, and `WebAccountProvider` (bridged via Tauri WebView in `apps/enterprise-desktop`).
- **Autonomous Deep Research (`research-agent` + `agent-runtime::research_service`)**:
  - Web search & synthesis via hidden WebView2 / headless browser backends, indexing ephemeral sources into `ephemeral_research` workspace in `eaa_knowledge.db` with TTL expiry and promotion to permanent workspaces.
- **Craft App Installer (`craft-installer`)**:
  - Atomic, file-locked `installed.json` updates (`save_registry` / `update_registry`), `ChecksumPolicy::RequireSha256` default (enforced when manifest provides hashes), `MAX_EXTRACTED_ARCHIVE_BYTES` (1 GiB) zip-bomb cap via `Read::take`, streaming downloads to temp files with `tokio::task::spawn_blocking` extraction, and a shared static `OnceLock<reqwest::Client>`.
- **Swarm & Desktop UI (`agent-harness`, `apps/enterprise-desktop`)**:
  - Multi-agent Swarm orchestration with inline chat UI, HITL approval/rollback, 1-click self-tuning (`routing_proposals` + `overrides_history/`), and `.eaa-opt` Optimization Packs.

## [Post-Audit Reliability & Quality Fixes (v2.2.0 Integration)]

Five targeted fixes addressing root causes identified in the forensic last-run audit ([`docs/audit-last-run.md`](docs/audit-last-run.md)):

1. **Upgraded Document Skills (`v2.2.0`), Version-Aware Seeding, TOML Flows & Forensic Audit (`swarm-skills` @ `b064a4a`, merged `6742abe`, plus version-aware seeding upgrade)**:
   - **Root causes**: XML-valid stub `.docx` outputs passing QA without body checks, WordCraft table-caret entrapment (`caret.docEnd` omitted), late-save wipeouts under compaction/step caps, Craft MCP schema/subcommand hallucinations (`grid__write_range` `"sheet"` arg, `pdf__extract_tables` on binary PDFs, 29x `pdf__render_preview` loops instead of `ocr_recognize`), and unnecessary `keepGoing` CLI batch fallbacks.
   - **Key files**: `docs/audit-last-run.md`, `skills/document-skills/{README.md,docx/SKILL.md,xlsx/SKILL.md,pdf/SKILL.md,pptx/SKILL.md}` (`v2.2.0`), `crates/agent-harness/src/skills.rs`, `flows/{pdf-grid-word,mail-triage,cad-qto,media-brief-review,meeting-notes-actions,doc-to-deck}.toml`.
   - **Rollout gap (`data\skills` seeding) — RESOLVED**: `SkillStore::ensure_seeded_defaults()` (`crates/agent-harness/src/skills.rs`) now tracks handled built-in releases in `<skills_dir>/.seeded_versions.json` (written atomically via temp file + rename, ignored by `has_any_skill_files()` and `list_skills()`). On existing installs, built-in skills present on disk with `disk_version < embedded_version` (via `compare_semver`) are backed up to `<skills_dir>/.backups/<slug>-v<disk_version>.SKILL.md` and upgraded in place while preserving `enabled: false` and `disable-model-invocation: true`; custom skills, user-saved/imported overrides (`save_skill`), higher disk versions, and user-deleted built-ins are never overwritten or resurrected.
2. **Deterministic Markdown-to-DOCX Conversion, Template Styling & Body QA (`swarm-docx` @ `76cf4dc`, merged `cafd463`)**:
   - **Root causes**: Multi-step WordCraft editing frequently left skeleton/empty `.docx` bodies, trapped sections inside table cells, or failed to overwrite template placeholder text, while `doc__ooxml_validate` did not inspect body text completeness.
   - **Key files**: `crates/agent-harness/src/md_to_docx.rs`, `crates/agent-harness/src/doc_tools.rs` (`doc__markdown_to_docx`, `bodyParagraphs`/`bodyTables`/`bodyChars` QA metrics), `crates/agent-harness/src/verifier.rs`, `crates/agent-harness/src/app_guides.rs`, `crates/agent-harness/src/builtin.rs`, `crates/agent-harness/src/policy.rs`, `crates/agent-harness/tests/md_to_docx_regression.rs`, `crates/agent-runtime/src/{artifacts.rs,runtime.rs}`, `apps/enterprise-desktop/src-tauri/src/{commands.rs,lib.rs}`, `apps/enterprise-desktop/src/{api.ts,components/ArtifactPreviewPanel.tsx}`.
3. **Evidence-Backed Evaluator Rubric, Hard Score Caps & Fail-Closed JSON Parsing (`swarm-evaluator` @ `d0cc833`, merged `eb15501`)**:
   - **Root causes**: Swarm Evaluator awarded inflated scores (`85`–`95/100`) on 672-char placeholder stubs or zero deliverables without inspecting extracted artifact text, accepted prose/malformed JSON leniently, and missed stale downstream rework dependencies.
   - **Key files**: `crates/agent-harness/src/evaluator.rs`, `crates/agent-harness/src/swarm.rs`, `crates/agent-harness/src/doc_tools.rs`, `crates/agent-harness/tests/evaluator_rubric_e2e.rs`.
4. **Swarm ↔ `chat_sessions` Linking, Legacy Backfill & Follow-Up Routing (`swarm-swarmchat` @ `52a453a`, merged `c054110`)**:
   - **Root causes**: `0/23` historical `swarm_runs` had linked `chat_sessions` rows (`chat_sessions.job_id` was `NULL`), swarm transcripts were missing from `chat_logs`, and follow-up messages could not seamlessly continue inside an existing swarm conversation.
   - **Key files**: `crates/agent-storage/src/{chat_logs.rs,lib.rs,swarm_store.rs}`, `crates/agent-types/src/swarm.rs`, `crates/agent-harness/src/swarm.rs`, `crates/agent-harness/tests/swarm_e2e.rs`, `crates/agent-runtime/src/runtime.rs`, `crates/agent-cli/src/main.rs`, `apps/enterprise-desktop/src-tauri/src/{commands.rs,desktop_v2.rs}`, `apps/enterprise-desktop/src/{api.ts,pages/CopilotChat.tsx,pages/ControlBoard.tsx}`.
5. **WebLLM Bridge ACL, Gemini XHR Stream Interception, Queue Starvation Fix, Wave Serialization & Job-Scoped Fallback Telemetry (`swarm-webllm` @ `4c9b1a9`, merged `2b5fa27`)**:
   - **Root causes**: Tauri v2 remote-origin ACL silently blocked `on_web_bridge_event` / `on_web_stream_chunk` invokes on `gemini.google.com`/`chatgpt.com`/`claude.ai` (causing 15s–123s ready timeouts and silent fallback to `ollama-fallback`); stale `[[llm.models]]` entries re-routed Swarm workers to API models (`deepseek-v4.1-flash`); concurrent Swarm waves starved `WebAccountProvider` deadlines and thrashed `sync_state` prefix hashes; fallback telemetry lacked `job_id` scoping.
   - **Key files**: `apps/enterprise-desktop/src-tauri/{build.rs,capabilities/web-providers.json,assets/web_bridge.js,src/web_transport.rs,src/lib.rs,src/state.rs,src/desktop_v2.rs}`, `apps/enterprise-desktop/src/{api.ts,pages/CopilotChat.tsx}`, `crates/llm-gateway/src/{web_provider.rs,router.rs,types.rs,lib.rs}`, `crates/agent-harness/src/{lib.rs,swarm.rs}`, `crates/agent-runtime/src/{llm.rs,runtime.rs,lib.rs}`.

## [Completed Sessions]

Sessions 1–10 have been implemented across the EAA Rust workspace (`llm-gateway`, `mcp-router`, `agent-mcp`, `agent-storage`, `agent-knowledge`, `agent-harness`, `agent-runtime`, `agent-cli`, `agent-types`, `eval-suite`) and the Tauri v2 desktop application (`apps/enterprise-desktop`), with zero SQLite usage for MCP tool indexing/caching, zero `.unwrap()`/`.expect()` in Session 8–10 non-test Rust code, and full end-to-end verification.

### Session Summary by Crate
- **Session 1 — `mcp-router` Core (`ToolRegistry`, `HybridRetriever`, `StickyToolTracker`, `PreflightValidator`) & `agent-mcp` (`McpConnectionPool`)**:
  - Built zero-DB binary tool index (`tools_index.bin`, magic `EAATIDX\0`, version `1`) with hot/cold separation so cold JSON `input_schema` payloads are only parsed when selected for an active turn.
  - Implemented 384-dim `LocalHashEmbedder` (with Vietnamese diacritic folding + bilingual domain synonyms) and optional ONNX `FastEmbedder` (`--features onnx-fastembed`), plus `HybridRetriever` (`0.7 * cosine + 0.3 * bm25_exact_norm`), 2 discovery meta-tools (`search_available_tools`, `activate_app_domain`), `StickyToolTracker`, `PreflightValidator`, and `build_mock_catalog()` (126 tools across 12 `AppDomain` variants).
  - Implemented `McpConnectionPool` (`McpSupervisor` alias) with lazy stdio/HTTP/SSE spawning, `--dry-run` validation support in `mock-craft-mcp`, `health_check` / `health_check_all`, crash respawn tracking, and `shutdown_idle` / `start_idle_reaper`.
  - Added CLI subcommands `eaa sync-tools` and `eaa mcp sync-tools` via `AgentRuntime::sync_tools`.
- **Session 2 — `mcp-router` `SemanticRoutingCache` (`routing_cache.rs`) & `agent-knowledge` (`documents_rag.rs`)**:
  - Implemented `SemanticRoutingCache` (`EAARTC\0\0`, version `1`, `DEFAULT_CACHE_SIMILARITY = 0.92`, `DEFAULT_CACHE_CAPACITY = 256`) with cosine similarity lookup, exact `Option<AppDomain>` isolation, LRU eviction, and atomic bincode `save_bincode` / `load_bincode`.
  - Added `HybridRetriever::search_with_cache` and `select_turn_tools_with_cache`, and wired `Harness` to consult, update, and persist `routing_cache.bin`.
  - Scoped `agent_knowledge::documents_rag` (`DocumentsRagStore`, `index_documents_dir`, `search_documents`, `search_documents_with_budget`) strictly to personal/enterprise documents (`knowledge_chunks`, `knowledge_fts`, `knowledge_embeddings`) with zero MCP tool tables in SQLite.
- **Session 3 — Schema Minification (`minify.rs`) & Large-Output Spill (`context.rs`, `builtin.rs`)**:
  - Implemented `minify_json_schema`, `minify_tool_spec`, and `minify_tool_specs` stripping `$schema`, `$id`, `title`, `examples`, `$comment`, and empty descriptions while collapsing description whitespace and preserving JSON Schema validation keywords (`enum`, `const`, `default`, `required`, `properties`, `$defs`, `items`, `oneOf`/`anyOf`/`allOf`).
  - Implemented `offload_large_payload_with_token_limit` (default `max_tool_result_tokens = 1500`, `max_tool_result_bytes = 8192`) generating structured JSON/plain-text summaries that instruct `read_temp_slice` (alias for `scratch__read_chunk`, supporting `start`/`length` and `offset`/`max_bytes` or `start_line`/`max_lines`).
  - Enforced the dynamic tool budget guard (`req.tools.len() <= dynamic_tool_limit`, keeping the 2 meta-tools pinned at `0..2`).
- **Session 4 — Task Checkpoints & Recovery (`agent-storage`, `agent-types`, `agent-harness`)**:
  - Added `task_checkpoints` table and `idx_task_checkpoints_task` index in `Storage::migrate()` (verified zero `"tool"` substring in `sqlite_master` object names), plus `ExecutionPlan`, `TaskCheckpoint`, `NewTaskCheckpoint`, and CRUD methods on `Storage`.
  - Added `commit_execution_plan` tool (`plan_tool_spec`, `parse_commit_execution_plan`), automatic checkpoint persistence per tool step, on `handoff::perform_context_handoff` (`handoff_state_json`), and on terminal/pause transitions.
  - Implemented `Harness::resume_from_checkpoint(&self, job_id: &str, flow: Option<&FlowDefinition>) -> Result<Job>` restoring `committed_plan`, `temp_files`, `active_session_tools` into `StickyToolTracker`, and missing `<context_handoff>` prompt context.
- **Session 5 — Evaluation Suite & Documentation (`eval-suite`, `HANDOFF.md`)**:
  - Expanded `golden_evals.rs` to 7 golden E2E tests (`golden_1` through `golden_7` covering `commit_execution_plan` + disconnect + `resume_from_checkpoint`, and >1500-token payload spill + `read_temp_slice` + context rollover `<context_handoff>`).
  - Expanded `routing_benchmarks.rs` with `< 5ms` `ToolRegistry::load_bincode` (126 tools after warmup), `SemanticRoutingCache` roundtrip/cosine/domain-isolation/zero-SQLite test, and `minify_tool_specs` size-reduction + `jsonschema` validity test.
  - Updated `sqlite_isolation.rs` to verify `task_checkpoints` & `idx_task_checkpoints_task` alongside `chat_logs` & `knowledge_*` with zero `"tool"` objects in `sqlite_master` and zero SQLite files alongside `tools_index.bin` and `routing_cache.bin`.
- **Session 6 — Real App Sync, Routing Diagnostics & Metadata Overrides (`mcp-router`, `agent-types`, `agent-runtime`, `agent-cli`, `eval-suite`, `samples/`)**:
  - Added `ToolOverrides` / `ToolOverride` (`crates/mcp-router/src/overrides.rs`) and `RouterError::Toml` (`crates/mcp-router/src/error.rs`) to patch descriptions, tags, `domain`, `is_core`, and `is_destructive` from `tool_overrides.toml` before embedding (`ToolRegistry::build_from_tools_with_overrides`, `ToolIndexer::with_overrides`, `SyncResult::overrides_applied`).
  - Added `diagnose_routing` and `format_diagnostic_table` (`crates/mcp-router/src/diagnostics.rs`) reporting top-K `semantic_score`, `keyword_score`, `domain_bonus`, `total_score`, `matched_terms`, vague-description warnings, and cross-domain near-tie collision warnings.
  - Added `AppsSyncConfig` (`crates/agent-runtime/src/apps_config.rs`), `DataPaths::tool_overrides_path()`, `AgentRuntime::sync_tools_with_options`, and `SyncToolsReport::overrides_applied`.
  - Extended `eaa sync-tools` / `eaa mcp sync-tools` with `--config`, `--overrides`, and `--output`, added `eaa diagnose-routing` (`--top-k`, `--domain`, `--index`, `--json`), added `samples/apps.example.toml` & `samples/tool_overrides.example.toml`, and added `crates/agent-cli/tests/sync_diagnose_cli.rs` + `crates/eval-suite/tests/session6_sync_diagnose_e2e.rs`.
- **Session 7 — Multi-Model LLM Gateway (`llm-gateway`, `agent-types`, `agent-storage`, `agent-harness`, `agent-runtime`, `agent-cli`, `eval-suite`, `samples/`)**:
  - Implemented `crates/llm-gateway` (`LlmGateway`, `LlmGatewayBuilder`, `RouteSummary`, `GatewayBackend`, `ProviderKind`) supporting OpenAI-compatible (`/v1/chat/completions`), Anthropic Messages (`/v1/messages`), Google Gemini (`/v1beta/models/{model}:generateContent` / `:streamGenerateContent?alt=sse`), and `LocalBridgeProvider` (`OllamaNative`, `OpenAiCompatible`, `WrappedProvider`), with normalized tool calling, chunk-safe SSE/NDJSON streaming (`SseParser`, `NdjsonParser`), retry/fallback routing (`RetryPolicy`, `FallbackPolicy`), USD pricing catalog (`PricingCatalog`, `estimate_cost_usd`), and thread-safe `UsageLedger`.
  - Added `#[serde(default)]` `GatewayConfig`, `GatewayRouteConfig`, `GatewayRetryConfig`, and `GatewayPricingOverride` on `AppConfig::gateway` (`crates/agent-types/src/lib.rs`) without breaking Stage 1 `LlmConfig` struct literals, plus `Storage::add_job_cost` (`crates/agent-storage/src/lib.rs`) with zero schema changes.
  - Wired `llm_gateway::estimate_cost_usd` and `Storage::add_job_cost` into `Harness::run_job` (`crates/agent-harness/src/lib.rs`), keeping `job.cost_usd == 0.0` for scripted/local models.
  - Added `build_gateway` and `build_gateway_with_override` in `agent-runtime` (`llm.rs`, `lib.rs`, `runtime.rs`), extended `resolve_provider_api_key`, updated `build_provider` / `build_provider_for_profile` / `build_provider_for_model_name` / `check_vision_status` while preserving `scripted`, `ollama`, and `openai` defaults, and included `guard.gateway` in `AgentRuntime::update_config` change detection.
  - Extended `LlmMode` (`Openai`, `Anthropic`, `Gemini`, `LocalBridge`, `Gateway`) and added `eaa llm routes [--json]` (`LlmCmd::Routes`) in `crates/agent-cli/src/main.rs`, plus `samples/llm_gateway.example.toml`, `crates/agent-cli/tests/llm_gateway_cli.rs`, `crates/llm-gateway/tests/gateway_http_e2e.rs`, and `crates/eval-suite/tests/session7_llm_gateway_e2e.rs`.
- **Session 8 — `apps/enterprise-desktop` (Tauri v2 Desktop UI) & Human-in-the-Loop Approval/Rollback (`agent-mcp`, `agent-storage`, `agent-runtime`, `apps/enterprise-desktop`)**:
  - Added additive runtime/storage/MCP hooks: `McpTransport::process_id` & `McpSupervisor::server_pids` (`crates/agent-mcp/src/lib.rs`), `Storage::list_latest_task_checkpoints` (`crates/agent-storage/src/task_checkpoints.rs`), and `AgentRuntime::resume_from_checkpoint` (`crates/agent-runtime/src/runtime.rs`).
  - Added `AppState` and `AgentStreamEvent` (`"agent://stream"`) in `apps/enterprise-desktop/src-tauri/src/state.rs`, implemented 12 `*_impl` helpers + `#[tauri::command]` wrappers in `apps/enterprise-desktop/src-tauri/src/desktop_v2.rs`, removed both `.expect()` calls in `src/lib.rs`, and preserved all existing `State<'_, AppRuntime>` commands (`commands.rs`).
  - Added integration suite `apps/enterprise-desktop/src-tauri/tests/desktop_state_commands.rs` covering live streaming, destructive `RequireApproval` + snapshots + approve/rollback file restoration, tool sync/list/diagnose/process inspection with zero SQLite `"tool"` tables, LLM gateway status + route switching, and checkpoint listing + resume.
  - Built the 3-pane React/TypeScript desktop frontend (`apps/enterprise-desktop/src/api.ts`, `pages/CopilotChat.tsx`, `styles.css`, and components `HitlApprovalModal.tsx`, `ExecutionPlanTracker.tsx`, `RightInspectorPane.tsx`) with zero new npm dependencies.
- **Session 9 — One-Click Self-Tuning Loop (`agent-types`, `mcp-router`, `agent-storage`, `agent-harness`, `agent-runtime`, `apps/enterprise-desktop`, `eval-suite`)**:
  - Added `DataPaths::overrides_history_dir()` (`crates/agent-types/src/lib.rs`), `RouterError::TomlSer` (`crates/mcp-router/src/error.rs`), and `ToolOverrides::{to_toml_string, save_to_path, merge_improvement}` (`crates/mcp-router/src/overrides.rs`) with atomic temp-file + `sync_all` + `rename` writes and case-insensitive tag/description deduplication.
  - Added `routing_proposals` SQLite table + `idx_routing_proposals_status` and `idx_routing_proposals_job` indexes in `Storage::migrate()` (`crates/agent-storage/src/lib.rs`), plus `RoutingProposalStatus`, `FrictionSignalKind`, `RoutingProposal`, `NewRoutingProposal`, and `insert_routing_proposal` / `upsert_pending_routing_proposal` / `get_routing_proposal` / `list_routing_proposals` / `list_routing_proposals_for_job` / `update_routing_proposal_status` (`crates/agent-storage/src/routing_proposals.rs`).
  - Implemented `FrictionTracker` & deterministic synthesis (`crates/agent-harness/src/friction.rs`) wired into `Harness::run_job` covering `RetrievalMiss` (0.88), `ValidationRetry` (0.82), and `UserCorrection` (0.91) with `friction_detected` traces and best-effort proposal persistence.
  - Implemented `SelfTuningEngine` (`crates/agent-runtime/src/self_tuning.rs`, `DEFAULT_SUGGESTION_CONFIDENCE_THRESHOLD = 0.70`) and `AgentRuntime` hooks (`analyze_job_for_improvements`, `list_improvement_proposals`, `apply_improvement_proposal`, `reject_improvement_proposal`, `revert_last_improvement`, `optimization_history_count`) with chronological `<epoch_ms_16>_<seq_06>/` backups under `overrides_history/`, `ToolRegistry::build_from_tools_with_overrides` hot-swap, and `SemanticRoutingCache` warming.
  - Added `AgentStreamEvent::OptimizationSuggested`, 4 Tauri v2 commands (`list_improvement_proposals`, `approve_improvement_proposal`, `reject_improvement_proposal`, `revert_last_improvement`), inline non-coder 1-click optimization cards in `CopilotChat.tsx`, and the `"Learned Optimizations"` card with **Undo Last Optimization** in `RightInspectorPane.tsx`, plus `session9_one_click_self_tuning_approve_hot_reload_and_revert` and `sqlite_isolation` coverage.
- **Session 10 — Optimization Pack Export/Import (`.eaa-opt`) (`mcp-router`, `agent-runtime`, `apps/enterprise-desktop`, `eval-suite`)**:
  - Added deflate ZIP `.eaa-opt` format (`crates/mcp-router/src/optimization_pack.rs`, `RouterError::{OptimizationPack, Zip}` in `error.rs`, `sha2` + `zip` in `Cargo.toml`) bundling `manifest.json` (`OPTIMIZATION_PACK_MAGIC = "eaa-optimization-pack"`, `OPTIMIZATION_PACK_FORMAT_VERSION = 1`), `tool_overrides.toml`, and `routing_hints.json` (`PortableRoutingMetadata` / `PortableRoutingHint` stripped of local float vectors) with `sha256_hex` payload verification, path-traversal & `MAX_ARCHIVE_ENTRY_BYTES` (`16 MiB`) guards, `embedder_fingerprint` / `EmbedderCompatibility`, `MergeMode` (`Merge`, `Replace`), `ToolOverrides::delta_against`, `merge_tool_overrides`, and plain-language `compute_pack_diff`.
  - Implemented runtime orchestration (`crates/agent-runtime/src/optimization_pack.rs`, `self_tuning.rs`, `runtime.rs`, `lib.rs`) exposing `ExportPackOptions`, `ExportOptimizationPackReport`, `PreviewOptimizationPackReport`, `ImportOptimizationPackReport`, and `AgentRuntime::{export_optimization_pack, preview_optimization_pack, import_optimization_pack}` with read-only tamper verification before snapshots, `overrides_history/` backup creation for `revert_last_improvement()`, `ToolRegistry` hot-swap, and `SemanticRoutingCache` warming via local re-embedding.
  - Added 3 Tauri v2 commands (`export_optimization_pack`, `preview_optimization_pack`, `import_optimization_pack`) and camelCase DTOs (`ExportOptimizationPackDto`, `PreviewOptimizationPackDto`, `ImportOptimizationPackDto`, `PackToolDiffItemDto`) in `apps/enterprise-desktop/src-tauri/src/{desktop_v2.rs,lib.rs}`, matching TypeScript bindings in `src/api.ts`, and non-coder Export Pack + Import/Preview modals in `src/components/RightInspectorPane.tsx` & `src/styles.css` using `@tauri-apps/plugin-dialog` (zero new npm deps, zero raw JSON/TOML in UI), plus `desktop_state_commands::session10_optimization_pack_export_preview_import_merge_replace_and_undo` and `crates/eval-suite/tests/session10_optimization_pack_e2e.rs`.

### Verified Test Results (Observed in Session 5)
- `cargo test -p agent-types`: **6 passed, 0 failed**
- `cargo test -p agent-storage`: **17 passed, 0 failed**
- `cargo test -p agent-knowledge`: **6 passed, 0 failed**
- `cargo test -p agent-mcp`: **22 passed, 0 failed** (15 unit, 1 `capability_cache_e2e`, 3 `http_mcp`, 3 `mcp_supervisor`)
- `cargo test -p mcp-router`: **26 passed, 0 failed**
- `cargo test -p agent-cli`: **1 passed, 0 failed**
- `cargo test -p agent-harness`: **129 passed, 0 failed** (90 unit, 3 `claude_skills_e2e`, 13 `context_and_tokens_e2e`, 3 `dynamic_router_e2e`, 7 `harness_e2e`, 3 `m3_e2e`, 3 `m4_e2e`, 2 `mail_flow_e2e`, 5 `swarm_e2e`)
- `cargo test -p eval-suite`: **15 passed, 0 failed** (7 `golden_evals`, 2 `mcp_pool_dry_run`, 5 `routing_benchmarks`, 1 `sqlite_isolation`)
- `cargo clippy -p eval-suite --no-deps --all-targets`: **0 errors** (0 warnings in `eval-suite`; 2 pre-existing warnings in `agent-harness/src/lib.rs`)

### Verified Test Results (Observed in Session 6)
- `cargo build -p mock-craft-mcp`: **ok**
- `cargo test -p agent-types -p mcp-router -p agent-runtime -p agent-cli -p eval-suite -p agent-harness -p agent-mcp -p agent-storage -p agent-knowledge`: **277 passed, 0 failed, 0 ignored**:
  - `agent-types`: **6 passed, 0 failed**
  - `agent-storage`: **17 passed, 0 failed**
  - `agent-knowledge`: **6 passed, 0 failed**
  - `agent-mcp`: **22 passed, 0 failed** (15 unit, 1 `capability_cache_e2e`, 3 `http_mcp`, 3 `mcp_supervisor`)
  - `mcp-router`: **32 passed, 0 failed**
  - `agent-runtime`: **46 passed, 0 failed** (43 unit, 2 `chat_prompt_and_turns`, 1 `m4_roles`)
  - `agent-cli`: **3 passed, 0 failed** (2 unit, 1 `sync_diagnose_cli`)
  - `agent-harness`: **129 passed, 0 failed** (90 unit, 3 `claude_skills_e2e`, 13 `context_and_tokens_e2e`, 3 `dynamic_router_e2e`, 7 `harness_e2e`, 3 `m3_e2e`, 3 `m4_e2e`, 2 `mail_flow_e2e`, 5 `swarm_e2e`)
  - `eval-suite`: **16 passed, 0 failed** (0 unit, 7 `golden_evals`, 2 `mcp_pool_dry_run`, 5 `routing_benchmarks`, 1 `session6_sync_diagnose_e2e`, 1 `sqlite_isolation`)
- `cargo clippy -p mcp-router -p agent-runtime -p agent-cli -p eval-suite --no-deps --all-targets`: **0 errors**, **0 warnings** in Session 6 crates/files (1 pre-existing `clippy::needless_bool` warning in `crates/agent-runtime/src/intent.rs:931`)
- `cargo check -p enterprise-desktop`: **ok** (0 warnings, 0 errors)
- Static checks: zero `.unwrap()`/`.expect()` in Session 6 non-test code; zero `"tool"` objects in SQLite `sqlite_master`; Stage 1 APIs preserved.

### Verified Test Results (Observed in Session 7)
- `cargo build -p mock-craft-mcp`: **ok** (`0.20s`)
- `cargo test` across 11 crates (**325 total tests**): **320/320** non-benchmark tests passed + **5/5** `routing_benchmarks --release` passed (`0.04s`); in debug (`unoptimized`), **324/325** passed (`load_bincode_126_tools_under_5ms_after_warmup` ran at `5.815ms > 5.0ms` debug budget):
  - `llm-gateway`: **30 passed, 0 failed** (23 unit, 7 `gateway_http_e2e`)
  - `agent-types`: **7 passed, 0 failed** (unit)
  - `agent-llm`: **10 passed, 0 failed** with `$env:OLLAMA_API_KEY=""` (9 offline unit + `ollama_cloud_live_smoke` skipped cleanly; with ambient `OLLAMA_API_KEY` set, pre-existing live smoke `tests::ollama_cloud_live_smoke` failed connecting to `https://ollama.com/api/chat` with OS error 10054 ConnectionReset)
  - `agent-storage`: **18 passed, 0 failed** (unit)
  - `agent-knowledge`: **6 passed, 0 failed** (unit)
  - `agent-mcp`: **22 passed, 0 failed** (15 unit, 1 `capability_cache_e2e`, 3 `http_mcp`, 3 `mcp_supervisor`)
  - `mcp-router`: **32 passed, 0 failed** (unit)
  - `agent-harness`: **129 passed, 0 failed** (90 unit, 3 `claude_skills_e2e`, 13 `context_and_tokens_e2e`, 3 `dynamic_router_e2e`, 7 `harness_e2e`, 3 `m3_e2e`, 3 `m4_e2e`, 2 `mail_flow_e2e`, 5 `swarm_e2e`)
  - `agent-runtime`: **49 passed, 0 failed** (46 unit, 2 `chat_prompt_and_turns`, 1 `m4_roles`)
  - `agent-cli`: **5 passed, 0 failed** (3 unit, 1 `llm_gateway_cli`, 1 `sync_diagnose_cli`)
  - `eval-suite`: **17 total** — `golden_evals` (**7 passed**), `mcp_pool_dry_run` (**2 passed**), `session6_sync_diagnose_e2e` (**1 passed**), `session7_llm_gateway_e2e` (**1 passed**), `sqlite_isolation` (**1 passed**), `routing_benchmarks` (**5 passed in `--release`**, 4 passed / 1 debug timing failure unoptimized)
- `cargo clippy -p llm-gateway -p agent-types -p agent-llm -p agent-harness -p agent-runtime -p agent-cli -p eval-suite --no-deps --all-targets`: **0 errors**, **0 warnings** in Session 7 files (`llm-gateway`, `agent-llm`, `agent-cli`, `eval-suite` all 0 warnings; pre-existing warnings only in `agent-types/src/lib.rs:794`, `agent-harness/src/lib.rs:568,3815`, `agent-runtime/src/intent.rs:931`)
- `cargo check -p enterprise-desktop`: **ok** (`0.78s`, 0 errors, 0 warnings)
- Static checks: zero `.unwrap()`/`.expect()` in Session 7 non-test code (`crates/llm-gateway/src/**` and Session 7 additions/edits); zero `"tool"` objects in SQLite `sqlite_master`; Stage 1 APIs (`agent-llm`, `LlmConfig`) & `LocalHashEmbedder` / `mcp-router` defaults preserved.

### Verified Test Results (Observed in Session 8)
- `cargo build -p mock-craft-mcp`: **ok** (exit 0)
- `cargo test -p agent-mcp -p agent-storage -p agent-runtime -p agent-harness -p llm-gateway -p mcp-router -p enterprise-desktop -p eval-suite --no-fail-fast` (with `$env:OLLAMA_API_KEY=""`): **301/301** non-benchmark tests passed + **5/5** `routing_benchmarks --release` passed (`0.04s`) = **306/306 passed** (in unoptimized debug, `load_bincode_126_tools_under_5ms_after_warmup` ran at `6.743ms > 5.0ms` budget):
  - `agent-mcp`: **23 passed, 0 failed** (16 unit, 1 `capability_cache_e2e`, 3 `http_mcp`, 3 `mcp_supervisor`)
  - `agent-storage`: **19 passed, 0 failed** (unit)
  - `agent-runtime`: **50 passed, 0 failed** (47 unit, 2 `chat_prompt_and_turns`, 1 `m4_roles`)
  - `agent-harness`: **129 passed, 0 failed** (90 unit, 3 `claude_skills_e2e`, 13 `context_and_tokens_e2e`, 3 `dynamic_router_e2e`, 7 `harness_e2e`, 3 `m3_e2e`, 3 `m4_e2e`, 2 `mail_flow_e2e`, 5 `swarm_e2e`)
  - `llm-gateway`: **30 passed, 0 failed** (23 unit, 7 `gateway_http_e2e`)
  - `mcp-router`: **32 passed, 0 failed** (unit)
  - `enterprise-desktop`: **6 passed, 0 failed** (1 unit in `src/lib.rs`, 5 integration in `tests/desktop_state_commands.rs`)
  - `eval-suite`: **17 total** — `golden_evals` (**7 passed**), `mcp_pool_dry_run` (**2 passed**), `session6_sync_diagnose_e2e` (**1 passed**), `session7_llm_gateway_e2e` (**1 passed**), `sqlite_isolation` (**1 passed**), `routing_benchmarks` (**5 passed in `--release`**, 4 passed / 1 debug timing failure unoptimized)
- `cargo clippy -p agent-mcp -p agent-storage -p agent-runtime -p enterprise-desktop --no-deps --all-targets`: **exit 0, 0 errors**, **0 warnings** in `agent-storage` and `enterprise-desktop` (2 pre-existing warnings: `clippy::type_complexity` in `crates/agent-mcp/src/lib.rs:741` and `clippy::needless_bool` in `crates/agent-runtime/src/intent.rs:931`)
- `cargo check -p enterprise-desktop`: **ok** (`0.70s`, 0 errors, 0 warnings)
- `npm run build` (`tsc --noEmit && vite build`) in `D:\enterprise-ai-agent\apps\enterprise-desktop`: **exit 0** (54 modules transformed, `dist/index.html` `0.50 kB`, `dist/assets/index-DxBNDZQG.css` `51.68 kB`, `dist/assets/index-BM0a3koa.js` `398.98 kB`, built in `1.13s`)
- Static checks: 0 `.unwrap(` / `.expect(` matches in `apps/enterprise-desktop/src-tauri/src/**` and Session 8 non-test crate additions; 0 new npm dependencies in `apps/enterprise-desktop/package.json`; zero `"tool"` objects in SQLite `sqlite_master`; Stage 1, Session 6, and Session 7 public APIs preserved.

### Verified Test Results (Observed in Session 9)
- `cargo build -p mock-craft-mcp`: **ok** (`0.56s`, exit 0)
- `cargo test -p agent-types -p mcp-router -p agent-storage -p agent-harness -p agent-runtime -p agent-mcp -p llm-gateway -p agent-knowledge -p agent-cli -p enterprise-desktop -p eval-suite --no-fail-fast` (with `$env:OLLAMA_API_KEY=""`): **341/341** non-benchmark tests passed + **5/5** `routing_benchmarks --release` passed (`0.06s`) = **346/346 passed** (in unoptimized debug, `load_bincode_126_tools_under_5ms_after_warmup` ran at `7.946ms > 5.0ms` budget):
  - `agent-types`: **8 passed, 0 failed** (`lib`)
  - `mcp-router`: **34 passed, 0 failed** (`lib`)
  - `agent-storage`: **23 passed, 0 failed** (`lib`)
  - `agent-harness`: **134 passed, 0 failed** (95 `lib`, 3 `claude_skills_e2e`, 13 `context_and_tokens_e2e`, 3 `dynamic_router_e2e`, 7 `harness_e2e`, 3 `m3_e2e`, 3 `m4_e2e`, 2 `mail_flow_e2e`, 5 `swarm_e2e`)
  - `agent-runtime`: **54 passed, 0 failed** (51 `lib`, 2 `chat_prompt_and_turns`, 1 `m4_roles`)
  - `agent-mcp`: **23 passed, 0 failed** (16 `lib`, 1 `capability_cache_e2e`, 3 `http_mcp`, 3 `mcp_supervisor`)
  - `llm-gateway`: **30 passed, 0 failed** (23 `lib`, 7 `gateway_http_e2e`)
  - `agent-knowledge`: **6 passed, 0 failed** (`lib`)
  - `agent-cli`: **5 passed, 0 failed** (3 `main`, 1 `llm_gateway_cli`, 1 `sync_diagnose_cli`)
  - `enterprise-desktop`: **8 passed, 0 failed** (2 `lib`, 0 `main`, 6 `desktop_state_commands`)
  - `eval-suite`: **17 total** — `golden_evals` (**7 passed**), `mcp_pool_dry_run` (**2 passed**), `session6_sync_diagnose_e2e` (**1 passed**), `session7_llm_gateway_e2e` (**1 passed**), `sqlite_isolation` (**1 passed**), `routing_benchmarks` (**5 passed in `--release`**, 4 passed / 1 debug timing failure unoptimized)
- `cargo clippy -p agent-types -p mcp-router -p agent-storage -p agent-harness -p agent-runtime -p enterprise-desktop -p eval-suite --no-deps --all-targets`: **exit 0, 0 errors**, **0 warnings** in Session 9 files (4 pre-existing warnings: `agent-types/src/lib.rs:794`, `agent-runtime/src/intent.rs:931`, `agent-harness/src/lib.rs:569,3858`)
- `cargo check -p enterprise-desktop`: **ok** (`25.32s`, exit 0)
- `npm run build` (`tsc --noEmit && vite build`) in `D:\enterprise-ai-agent\apps\enterprise-desktop`: **exit 0** (54 modules transformed, `dist/index.html` `0.50 kB`, `index-CNMkdGED.css` `53.50 kB`, `index-D-GIVTGc.js` `406.84 kB`, built in `1.48s`)
- Static checks: 0 non-test `.unwrap(` / `.expect(` matches across all 8 Session 9 Rust files (`agent-types/src/lib.rs`, `mcp-router/src/overrides.rs`, `agent-storage/src/routing_proposals.rs`, `agent-harness/src/friction.rs`, `agent-runtime/src/self_tuning.rs`, `enterprise-desktop/src-tauri/src/{state.rs,desktop_v2.rs,lib.rs}`); 0 new dependencies in `apps/enterprise-desktop/package.json`; `sqlite_isolation` verified `routing_proposals`, `idx_routing_proposals_status`, `idx_routing_proposals_job` in `sqlite_master` with zero `"tool"` substring; `human_readable_summary` sanitization & UI cards expose zero raw JSON/TOML; `apps/enterprise-desktop/src/api.ts` matches `state.rs`, `desktop_v2.rs`, and `lib.rs` field-for-field.

### Verified Test Results (Observed in Session 10)
- `cargo build -p mock-craft-mcp`: **ok** (exit 0)
- `cargo test -p agent-types -p mcp-router -p agent-storage -p agent-harness -p agent-runtime -p agent-mcp -p llm-gateway -p agent-knowledge -p agent-cli -p enterprise-desktop -p eval-suite --no-fail-fast` (with `$env:OLLAMA_API_KEY=""`): **354 passed, 1 failed in unoptimized debug** (`eval-suite` `routing_benchmarks::load_bincode_126_tools_under_5ms_after_warmup` ran at `11.928ms > 5.0ms` budget) + **5/5** `routing_benchmarks --release` passed (`0.06s`, exit 0):
  - `agent-cli`: **5 passed, 0 failed**
  - `agent-harness`: **134 passed, 0 failed**
  - `agent-knowledge`: **6 passed, 0 failed**
  - `agent-mcp`: **23 passed, 0 failed**
  - `agent-runtime`: **57 passed, 0 failed**
  - `agent-storage`: **23 passed, 0 failed**
  - `agent-types`: **8 passed, 0 failed**
  - `enterprise-desktop`: **9 passed, 0 failed** (2 `lib`, 7 `desktop_state_commands` including `session10_optimization_pack_export_preview_import_merge_replace_and_undo`)
  - `llm-gateway`: **30 passed, 0 failed**
  - `mcp-router`: **42 passed, 0 failed**
  - `eval-suite`: **17/18 in debug** (`routing_benchmarks` **5/5 passed in `--release`**; includes `sqlite_isolation` **1/1** and `session10_optimization_pack_e2e` **1/1**)
- `cargo clippy -p mcp-router -p agent-runtime -p enterprise-desktop -p eval-suite --no-deps --all-targets`: **exit 0, 0 errors**, **0 warnings** in Session 10 files (1 pre-existing `clippy::needless_bool` warning in `crates/agent-runtime/src/intent.rs:931`)
- `cargo check -p enterprise-desktop`: **exit 0, 0 errors**
- `npm run build` (`tsc --noEmit && vite build`) in `D:\enterprise-ai-agent\apps\enterprise-desktop`: **exit 0** (54 modules transformed)
- Forensic static checks: zero `.unwrap(` / `.expect(` in Session 10 non-test Rust (`crates/mcp-router/src/{error.rs,optimization_pack.rs}`, `crates/agent-runtime/src/{self_tuning.rs,optimization_pack.rs}` + Session 10 `runtime.rs` methods, `apps/enterprise-desktop/src-tauri/src/{desktop_v2.rs,lib.rs}`); zero diff in `apps/enterprise-desktop/package.json`; zero raw JSON/TOML in `RightInspectorPane.tsx` Export/Import/Preview UI; exact TS↔Rust command & DTO parity across `api.ts`, `desktop_v2.rs`, and `lib.rs`; `sqlite_isolation` & `session10_optimization_pack_e2e` pass with zero `"tool"` substring in `sqlite_master`; `LocalHashEmbedder` 384-dim `default_embedder()` (`DEFAULT_EMBED_DIM = 384`) preserved.

## [Phase 2 Roadmap — Sessions 6–8 (Completed)]

- **Session 6 — Real App Sync, Routing Diagnostics & Metadata Overrides (Completed)**:
  - `AppsSyncConfig` (`crates/agent-runtime/src/apps_config.rs`) parsing `apps.toml` (`[apps.*]`, `[servers.*]`, `[mcp.servers.*]` fallback) with relative `overrides` and command path resolution.
  - `ToolOverrides` (`crates/mcp-router/src/overrides.rs`) loading `tool_overrides.toml` (`[tools."<server>__<tool>"]` / `[overrides."..."]`) to patch descriptions, tags, domain, `is_core`, and `is_destructive` prior to embedding in `tools_index.bin`.
  - Routing diagnostics (`crates/mcp-router/src/diagnostics.rs`: `diagnose_routing`, `format_diagnostic_table`) and CLI commands (`eaa sync-tools --config <apps.toml> [--overrides <path>] [--output <path>]`, `eaa diagnose-routing <prompt> [--top-k 15] [--domain <app>] [--index <path>] [--json]`) with sample configs in `samples/`.
- **Session 7 — `crates/llm-gateway` Multi-Model Gateway (Completed)**:
  - Unified multi-provider LLM gateway crate supporting OpenAI-compatible (`/v1/chat/completions`), Anthropic Messages API (`/v1/messages`), Google Gemini API (`generateContent` / `streamGenerateContent`), and `LocalBridgeProvider`, with normalized streaming/tool-calling, retry/fallback routing, `PricingCatalog` / `UsageLedger` accounting, and full `agent-harness` / `agent-runtime` / `agent-cli` wiring.
- **Session 8 — `apps/enterprise-desktop` (Tauri v2 Desktop UI) & Human-in-the-Loop Approval/Rollback (Completed)**:
  - Wired `AppState`, `"agent://stream"` live event watcher, and 12 Tauri v2 commands into `apps/enterprise-desktop/src-tauri` alongside a 3-pane React/TypeScript frontend (`CopilotChat.tsx`, `HitlApprovalModal.tsx`, `ExecutionPlanTracker.tsx`, `RightInspectorPane.tsx`) exposing tool-sync status, routing diagnostics, MCP process status, LLM gateway switching/telemetry, checkpoint recovery, and interactive HITL approval/snapshot rollback controls.

## [Phase 3 Roadmap — Sessions 9–10 (Completed)]

- **Session 9 — One-Click Self-Tuning Loop (Completed)**:
  - Persisted routing friction signals and deduplicated improvement proposals (`routing_proposals` SQLite table with `idx_routing_proposals_status` and `idx_routing_proposals_job` in `agent-storage`, preserving zero `"tool"` substring in `sqlite_master` object names).
  - Added atomic `tool_overrides.toml` serialization/persistence and case-insensitive metadata merging (`ToolOverrides::to_toml_string`, `save_to_path`, `merge_improvement` in `mcp-router`) backed by chronological rollback snapshots under `DataPaths::overrides_history_dir()` (`<root>/overrides_history/<epoch_ms_16>_<seq_06>/`, `agent-types`).
  - Wired friction signal detection (`agent-harness/src/friction.rs`), self-tuning analysis/apply/revert (`agent-runtime/src/self_tuning.rs`), live `optimizationSuggested` stream events & 4 Tauri commands (`desktop_v2.rs`), and non-coder 1-click optimization cards + Learned Optimizations inspector (`CopilotChat.tsx`, `RightInspectorPane.tsx`).
- **Session 10 — Optimization Pack Export/Import `.eaa-opt` (Completed)**:
  - Packaged learned `tool_overrides.toml` rules and vector-free `PortableRoutingMetadata` / `PortableRoutingHint` entries into deflate `.eaa-opt` ZIP archives with `sha256_hex` manifest verification, `embedder_fingerprint` compatibility assessment, plain-language pre-apply diff preview, `MergeMode::Merge`/`Replace` import backed by `overrides_history/` snapshots + `revert_last_improvement()`, local `SemanticRoutingCache` warming, and non-coder Export/Import + Preview modals in `RightInspectorPane.tsx`.

## [Architecture & Interfaces]

### Crates & Core Types
- **`llm-gateway`** (`crates/llm-gateway/src/`):
  - `types.rs`: `ProviderKind` (`OpenAiCompatible`, `Anthropic`, `Gemini`, `LocalBridge`, `Ollama`), `GatewayError` (+ `From<GatewayError> for agent_llm::LlmError`), `GatewayProviderConfig`, `RetryPolicy`, `FallbackPolicy`, `StreamEvent`, `UsageStats`, `NormalizedChatResponse`, `GatewayChatResponse`, `GatewayRequestOptions`.
  - `providers/` (`mod.rs`, `openai.rs`, `anthropic.rs`, `gemini.rs`, `local_bridge.rs`): `GatewayBackend` trait, `OpenAiGatewayProvider`, `AnthropicProvider`, `GeminiProvider`, `LocalBridgeProvider` (`LocalBridgeProtocol`: `OllamaNative`, `OpenAiCompatible`, `WrappedProvider`), shared `send_request_with_retry`.
  - `normalize.rs`: `compact_json_schema`, `strip_code_fences`, `strip_trailing_commas`, `normalize_tool_arguments`, `extract_inline_tool_calls`, `SseParser`, `NdjsonParser`, `check_payload_size`, `is_local_url`, `uses_max_completion_tokens`, `detect_image_media_type`.
  - `accounting.rs`: `ModelPricing`, `PricingCatalog`, `estimate_cost_usd`, `UsageLedger`, `UsageLedgerSnapshot`, `CallRecord`, `ProviderUsageSummary`.
  - `router.rs`: `LlmGateway`, `LlmGatewayBuilder`, `RouteSummary`, `impl LlmProvider for LlmGateway`.
- **`mcp-router`** (`crates/mcp-router/src/`):
  - `ToolRegistry` (`registry.rs`): `build_from_tools`, `build_from_tools_with_overrides`, `save_bincode`, `load_bincode`, `to_tool_spec_by_name`, `index_of`, `len`; `ToolIndexer::with_overrides`, `SyncResult { overrides_applied, .. }`; constants `INDEX_MAGIC`, `INDEX_VERSION`.
  - `overrides` (`overrides.rs`): `ToolOverride`, `ToolOverrides` (`from_toml_str`, `load_from_path`, `to_toml_string`, `save_to_path`, `merge_improvement`, `is_empty`, `len`, `get`, `count_matching`; supports `[tools."<server>__<tool>"]` and `[overrides."..."]`).
  - `diagnostics` (`diagnostics.rs`): `RoutingDiagnosticRow`, `RoutingDiagnosticReport`, `diagnose_routing`, `format_diagnostic_table`.
  - `error` (`error.rs`): `RouterError::Toml(#[from] toml::de::Error)`, `RouterError::TomlSer(#[from] toml::ser::Error)`, `RouterError::OptimizationPack(String)`, `RouterError::Zip(#[from] zip::result::ZipError)`.
  - `optimization_pack` (`optimization_pack.rs`): constants `OPTIMIZATION_PACK_MAGIC` (`"eaa-optimization-pack"`), `OPTIMIZATION_PACK_FORMAT_VERSION` (`1`), `MANIFEST_ENTRY_NAME` (`"manifest.json"`), `OVERRIDES_ENTRY_NAME` (`"tool_overrides.toml"`), `ROUTING_HINTS_ENTRY_NAME` (`"routing_hints.json"`), `MAX_ARCHIVE_ENTRY_BYTES` (`16 * 1024 * 1024`); `sha256_hex`, `embedder_fingerprint`, `embedder_fingerprint_from_parts`, `EmbedderCompatibility` (`ExactMatch`, `CompatibleReembedRequired`, `Unknown`), `MergeMode` (`Merge`, `Replace`), `ToolDiffKind` (`Added`, `Updated`, `Removed`, `Unchanged`), `PortableRoutingHint`, `PortableRoutingMetadata`, `OptimizationPackManifest`, `ToolOverrideDiffItem`, `OptimizationPackDiff`, `OptimizationPack` (`build`, `write_to_bytes`, `write_to_path`, `read_from_bytes`, `read_from_path`, `check_embedder_compatibility`), `ToolOverrides::delta_against`, `merge_tool_overrides`, `compute_pack_diff`.
  - `Embedder` (`embedder.rs`): `LocalHashEmbedder` (384-dim default via `default_embedder()`), `FastEmbedder` (`#[cfg(feature = "onnx-fastembed")]`), `fold_vietnamese_ascii`, `cosine_similarity`.
  - `HybridRetriever` (`retriever.rs`): `search`, `search_with_cache`, `search_with_options`, `RetrieveOptions`, `RetrievedTool`.
  - `SemanticRoutingCache` (`routing_cache.rs`): `RoutingCacheEntry`, `DEFAULT_CACHE_SIMILARITY` (`0.92`), `DEFAULT_CACHE_CAPACITY` (`256`), `ROUTING_CACHE_MAGIC` (`b"EAARTC\0\0"`), `ROUTING_CACHE_VERSION` (`1`), `lookup`, `lookup_default`, `record`, `save_bincode`, `load_bincode`.
  - `minify` (`minify.rs`): `minify_json_schema`, `minify_tool_spec`, `minify_tool_specs`.
  - `sticky` (`sticky.rs`): `StickyToolTracker`, `TurnToolSelection`, `select_turn_tools`, `select_turn_tools_with_minification`, `select_turn_tools_with_cache`.
  - `meta_tools` (`meta_tools.rs`): `META_TOOL_SEARCH` (`"search_available_tools"`), `META_TOOL_ACTIVATE` (`"activate_app_domain"`), `execute_meta_tool`, `meta_tool_specs`.
  - `validator` (`validator.rs`): `PreflightValidator`, `ValidationOutcome`, `ValidationFeedback`, `format_mcp_execution_error`.
- **`agent-mcp`** (`crates/agent-mcp/src/`):
  - `McpConnectionPool` (`pub type McpConnectionPool = McpSupervisor;` in `lib.rs`): `new`, `call_tool`, `list_tools_ephemeral`, `health_check`, `health_check_all`, `server_pids`, `shutdown_idle`, `start_idle_reaper`, `running_servers`, `shutdown_all`. `McpTransport::process_id` implemented on `StdioMcpClient`.
- **`agent-storage`** (`crates/agent-storage/src/`):
  - `Storage` (`lib.rs`, `chat_logs.rs`, `task_checkpoints.rs`, `routing_proposals.rs`):
    - SQLite tables: `chat_logs` (`idx_chat_logs_session`), `task_checkpoints` (`idx_task_checkpoints_task`), `routing_proposals` (`idx_routing_proposals_status`, `idx_routing_proposals_job`), plus `jobs`, `job_steps`, `approvals`, `snapshots`, `tasks`, `mail_seen`, `swarm_runs`, `swarm_agents`, `swarm_messages`, `skill_proposals`.
    - `ExecutionPlan { task_summary, steps, target_domains }`, `TaskCheckpoint`, `NewTaskCheckpoint`, `RoutingProposalStatus` (`Pending`, `Approved`, `Rejected`, `Reverted`), `FrictionSignalKind` (`RetrievalMiss`, `ValidationRetry`, `UserCorrection`), `RoutingProposal`, `NewRoutingProposal`.
    - Methods: `save_task_checkpoint`, `get_latest_task_checkpoint`, `list_task_checkpoints`, `list_latest_task_checkpoints`, `delete_task_checkpoints`, `append_chat_log`, `list_chat_logs`, `list_tool_audit_logs`, `delete_chat_logs`, `insert_routing_proposal`, `upsert_pending_routing_proposal`, `get_routing_proposal`, `list_routing_proposals`, `list_routing_proposals_for_job`, `update_routing_proposal_status`, `add_job_cost`, `with_conn`.
- **`agent-knowledge`** (`crates/agent-knowledge/src/`):
  - `documents_rag` (`documents_rag.rs`): `DocumentsRagStore` (`KnowledgeStore` alias), `DocumentRagHit` (`KnowledgeHit` alias), `index_documents_dir`, `search_documents`, `search_documents_with_budget` over SQLite tables `knowledge_chunks`, `knowledge_fts`, `knowledge_embeddings` (strictly isolated from MCP tool indexing).
- **`agent-harness`** (`crates/agent-harness/src/`):
  - `Harness` (`lib.rs`): `create_job`, `run_job`, `resume_from_checkpoint`, `approve_job`, `reject_job`, `cancel_job`, `with_tool_registry`, `with_embedder`.
  - `friction.rs`: `FrictionEvent`, `FrictionTracker`, `UserCorrectionMatch`, `detect_user_correction`, `detect_user_correction_at`, `extract_clean_tags`, `build_human_readable_summary`, `build_append_description`, `synthesize_deterministic_proposal`, `sanitize_plain_text`, `contains_raw_json_or_toml`.
  - `context.rs`: `offload_large_payload_with_token_limit`, `offload_large_payload`, `ContextManager`, `estimate_text_tokens`.
  - `builtin.rs`: `read_temp_slice_tool_spec` (`"read_temp_slice"`), `plan_tool_spec` (`"commit_execution_plan"`), `parse_commit_execution_plan`, `execute_scratch_tool`.
  - `handoff.rs`: `HandoffCheckpoint`, `perform_context_handoff`.
- **`agent-types`** (`crates/agent-types/src/`):
  - `GatewayConfig`, `GatewayRouteConfig`, `GatewayRetryConfig`, `GatewayPricingOverride` (`#[serde(default)]`, `AppConfig::gateway`).
  - `HarnessConfig`: `max_tool_result_tokens` (default `1500`), `max_tool_result_bytes` (default `8192`), `enable_schema_minification` (default `true`), `enable_semantic_routing_cache` (default `true`), `dynamic_routing_enabled` (default `true`), `dynamic_tool_limit` (default `12`), `sticky_turn_window` (default `5`), `enable_preflight_validation` (default `true`), `context_window_tokens` (default `32_768`), `compact_trigger_ratio` (default `0.72`).
  - `DataPaths`: `tools_index_path` (`tools_index.bin`), `db_path` (`state.db`), `routing_cache_path()` (`routing_cache.bin`), `tool_overrides_path()` (`tool_overrides.toml`), `overrides_history_dir()` (`overrides_history`).
- **`agent-cli`** (`crates/agent-cli/src/main.rs`) & **`agent-runtime`** (`crates/agent-runtime/src/runtime.rs`, `llm.rs`, `apps_config.rs`, `self_tuning.rs`, `optimization_pack.rs`):
  - `llm.rs`: `build_gateway`, `build_gateway_with_override`, extended `resolve_provider_api_key`, gateway-aware `build_provider`, `build_provider_for_profile`, `build_provider_for_model_name`, `check_vision_status`.
  - `AppsSyncConfig` (`apps_config.rs`): `from_toml_str`, `load_from_path`, `enabled_servers()` supporting `[apps.<id>]`, `[servers.<id>]` alias, `[mcp.servers.<id>]` fallback, and relative `overrides`/command resolution.
  - `self_tuning.rs`: `DEFAULT_SUGGESTION_CONFIDENCE_THRESHOLD` (`0.70`), `OverrideSnapshotMeta`, `ApplyImprovementReport`, `RevertImprovementReport`, `SelfTuningEngine` (`analyze_job`, `apply_improvement_proposal`, `revert_last_improvement`, chronological `<epoch_ms_16>_<seq_06>` backups under `overrides_history/`, `SemanticRoutingCache` warming, `ToolRegistry` hot-swap).
  - `optimization_pack.rs`: `ExportPackOptions`, `ExportOptimizationPackReport`, `PreviewOptimizationPackReport`, `ImportOptimizationPackReport`, and `SelfTuningEngine::{export_optimization_pack, preview_optimization_pack, import_optimization_pack}` (sanitized plain-language summaries & hints, pure read-only verification on preview/before-snapshot import, `overrides_history/` snapshot creation, and local re-embedding into `routing_cache.bin`).
  - `AgentRuntime`: `sync_tools` (preserved, delegates to `sync_tools_with_options`), `sync_tools_with_options(servers_filter, apps_config_path, overrides_path, output_index_path)`, `SyncToolsReport { overrides_applied, .. }`, `resume_from_checkpoint(&self, job_id: &str)`, `self_tuning_engine`, `analyze_job_for_improvements`, `list_improvement_proposals`, `apply_improvement_proposal`, `reject_improvement_proposal`, `revert_last_improvement`, `optimization_history_count`, `export_optimization_pack`, `preview_optimization_pack`, `import_optimization_pack`, `update_config` diffing `guard.gateway`.
  - CLI subcommands: `eaa llm routes [--json]`, `eaa llm ping`, `--llm {scripted|ollama|openai|anthropic|gemini|local-bridge|gateway}`, `eaa sync-tools [--server <id>...] [--config <apps.toml>] [--overrides <tool_overrides.toml>] [--output <path>]`, `eaa mcp sync-tools ...`, and `eaa diagnose-routing <prompt> [--top-k 15] [--domain <alias>] [--index <path>] [--json]`.
  - Sample configs: `samples/apps.example.toml`, `samples/tool_overrides.example.toml`, and `samples/llm_gateway.example.toml`.
- **`apps/enterprise-desktop`** (`src-tauri/src/` & `src/`):
  - `state.rs`: `AGENT_STREAM_EVENT` (`"agent://stream"`), `TOOLS_SYNCED_EVENT` (`"tools-synced"`), `AppState { runtime, stream_tx, usage_ledger, active_route_id }` (managed alongside `Arc<AgentRuntime>` in `lib.rs` so all existing `State<'_, AppRuntime>` commands remain intact), and `AgentStreamEvent` (`#[serde(tag = "kind", rename_all = "camelCase")]`: `Thought`, `PlanCommitted`, `ToolCall`, `TokenUsage`, `CheckpointProgress`, `RequireApproval`, `StatusChanged`, `OptimizationSuggested`).
  - `desktop_v2.rs`: 12 Session 8 Tauri commands (`send_message`, `get_session_history`, `approve_destructive_action`, `rollback_snapshot`, `list_synced_tools`, `diagnose_tool_routing`, `inspect_mcp_processes`, `sync_mcp_tools`, `get_llm_gateway_status`, `switch_llm_route`, `list_task_checkpoints`, `resume_task_checkpoint`) + 4 Session 9 self-tuning Tauri commands (`list_improvement_proposals`, `approve_improvement_proposal`, `reject_improvement_proposal`, `revert_last_improvement`) + 3 Session 10 Optimization Pack Tauri commands (`export_optimization_pack`, `preview_optimization_pack`, `import_optimization_pack`) backed by `*_impl` testable helpers, `WatchCursor::seen_proposal_ids` + post-completion `analyze_job_for_improvements` proposal emission, 150ms event-stream watcher + final flush, `ToolRegistry::load_bincode` reload without SQLite tool tables, `agent_storage::normalize_absolute_path`, and defensive OS memory inspection (`tasklist` on Windows / `/proc/<pid>/status` on Linux).
  - 3-Pane Desktop Frontend (`src/api.ts`, `src/pages/CopilotChat.tsx`, `src/styles.css`, `src/components/HitlApprovalModal.tsx`, `src/components/ExecutionPlanTracker.tsx`, `src/components/RightInspectorPane.tsx`): responsive 260px left Sessions/Checkpoints pane (with one-click `resumeTaskCheckpoint`), `1fr` center streaming chat + `ExecutionPlanTracker` + inline non-coder 1-click self-tuning optimization cards (`"Đề xuất tự tối ưu 1 chạm"`) + inline/modal `HitlApprovalModal` (approve/reject & snapshot rollback) + `ArtifactPreviewPanel`, and 310px `RightInspectorPane` (MCP Apps & `tools_index.bin`/`routing_cache.bin` + `diagnoseToolRouting` + LLM Gateway route switcher & live token/cost telemetry + `"Learned Optimizations"` card with Approve/Dismiss, **Undo Last Optimization**, **Export Pack**, and **Import Pack** opening non-coder Export & Preview/Import modals).

### Binary & Database Artifact Paths (`DataPaths::from_root(<root>)`)
- `<root>/tools_index.bin` — Bincode MCP tool index (`EAATIDX\0`)
- `<root>/routing_cache.bin` — Bincode semantic routing cache (`EAARTC\0\0`)
- `<root>/tool_overrides.toml` — Optional default per-tool metadata override file auto-detected by `AgentRuntime::sync_tools_with_options` when `--overrides` and `apps.toml` `overrides` are omitted
- `<root>/overrides_history/<epoch_ms_16>_<seq_06>/` — Chronological self-tuning rollback snapshots (`snapshot_meta.json` + prior `tool_overrides.toml`, `routing_cache.bin`, `tools_index.bin`) managed by `SelfTuningEngine`
- `<root>/eaa_system.db` — SQLite WAL system database (`jobs`, `job_steps`, `approvals`, `snapshots`, `tasks`, `chat_sessions`, `chat_logs`, `task_checkpoints`, `routing_proposals`, `swarm_*`, `installed_apps`, `mcp_tools`, `tool_embeddings`; legacy `state.db` is auto-migrated with `.pre_split.bak` backup)
- `<root>/eaa_knowledge.db` — SQLite WAL + `sqlite-vec` + FTS5 knowledge database (`workspaces`, `documents`, `document_chunks`, `chunks_fts`, `chunks_vec`, `indexing_queue`)
- `<root>/scratch/<job_id>/` — Offloaded large tool payloads (`step_<n>.txt`) and context handoff checkpoints (`handoff_<n>.json`)
- `<user-chosen>.eaa-opt` — Shareable deflate ZIP Optimization Pack (`manifest.json`, `tool_overrides.toml`, `routing_hints.json`) with SHA-256 payload digests and `embedder_fingerprint` metadata

## [Known Issues / Edge Cases]

1. **`onnx-fastembed` vs Default `LocalHashEmbedder`**:
   - `mcp-router` compiles by default with `LocalHashEmbedder` (zero network/model downloads, deterministic 384-dim embeddings). `FastEmbedder` is gated behind `--features onnx-fastembed` (or `onnx-fastembed-bundled`) in `crates/mcp-router/Cargo.toml` and requires ONNX Runtime + HuggingFace model download (`fastembed` `ort-load-dynamic` unless bundled).
2. **Windows Path Canonicalization (`\\?\` Verbatim Prefixes)**:
   - `agent_storage::normalize_absolute_path` uses `dunce::canonicalize` to avoid Windows `\\?\` verbatim path mismatches when validating scratch and workspace sandbox paths (`read_temp_slice` / `scratch__read_chunk` / `file__*`). Any new path checks on Windows must continue using `normalize_absolute_path` rather than raw `std::fs::canonicalize`.
3. **Checkpoint Scope vs Dynamic `ToolRegistry` Filtering**:
   - `Harness::run_job` restores `active_session_tools_json` from `task_checkpoints` into `StickyToolTracker` only for tool names still present in the loaded `ToolRegistry` (`reg.index_of(t).is_some()`). If a tool is removed or renamed before `sync-tools`, stale names are skipped on resume rather than failing recovery.
4. **Debug vs `--release` Benchmark Timing (`eval-suite`)**:
   - `routing_benchmarks::load_bincode_126_tools_under_5ms_after_warmup` can exceed its 5.0ms budget in unoptimized debug builds while passing cleanly in `--release`.
5. **Override Precedence, Relative Command Paths & Windows TOML Escaping**:
   - `AgentRuntime::sync_tools_with_options` resolves overrides in precedence order: explicit `--overrides` (`overrides_path`) > `apps.toml` `overrides` field > `<data_dir>/tool_overrides.toml` (only if the file exists). When `servers_filter` is set with `apps_config_path = None` (partial-server merge), existing `append_description` suffixes are stripped before re-applying overrides to prevent duplicate concatenation.
   - `AppsSyncConfig::load_from_path` resolves relative `command` paths against `path.parent()` only when `command` contains `/`, `\`, or starts with `.` (leaving bare binary names like `mock-craft-mcp` on `PATH` untouched). On Windows, absolute paths inside TOML basic strings must be escaped (e.g. via `serde_json::to_string`) or use forward slashes.
6. **Built-in Skill Rollout Gap (`data\skills` vs. Embedded `v2.2.0` Skills) — Resolved**:
   - Resolved via version-aware built-in seeding in `SkillStore::ensure_seeded_defaults()` (`crates/agent-harness/src/skills.rs`) backed by `<skills_dir>/.seeded_versions.json` and `.backups/`. Existing populated `data\skills` directories automatically upgrade stale built-in skills (`docx`, `pdf`, `pptx`, `xlsx` → `v2.2.0`) on startup without clobbering custom skills, `save_skill`/imported overrides, or resurrecting deleted built-ins.

## [Next Session Prompt]

```text
Read D:\enterprise-ai-agent\HANDOFF.md first.
Verify `cargo test --workspace` passes (with `$env:OLLAMA_API_KEY=""` for offline runs) and `npm run build` in `apps/enterprise-desktop` succeeds before making changes.
Maintain Dual-DB isolation (`eaa_system.db` vs `eaa_knowledge.db`), zero `.unwrap()`/`.expect()` in non-test Rust code, atomic file writes/rollbacks, and `LocalHashEmbedder` 384-dim defaults.
```
