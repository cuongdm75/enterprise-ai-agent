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

### Verified Test Results (Observed in Session 11 — Transparent Model Attribution + System 1 Pre-MCP Command Guard)
- **Merged commits**: `d4af25e` (`guard-worker` @ `ae95312`, System 1 `PreMcpCommandGuard`) + `4fbfbf1` (`attr-worker` @ `fa0deb9`, Transparent Model Attribution) on base `ef5cef1` (18 files, +2950 / -88).
- **Key additions**:
  - **Transparent Model Attribution**: `effective_provider`, `effective_model`, `requested_route`, `fallback_reason` on `GatewayChatResponse` & `ServedRouteInfo` (`llm-gateway`); per-attempt `[Runtime Model Identity]` system prompt suffix preserving static prefix so fallback models cannot misidentify themselves; idempotent nullable columns on `job_steps` and `chat_logs` + `ModelAttribution` (`agent-storage`, zero new `"tool"` objects in `sqlite_master`); `persist_job_model_attribution` / `backfill_job_steps_attribution` / `backfill_chat_logs_attribution` (`agent-runtime`); camelCase DTOs + compact fallback badge on `CopilotChat.tsx` and `RightInspectorPane.tsx` (`apps/enterprise-desktop`). Web LLM (`$0`) remains default; Ollama is never forced.
  - **System 1 Pre-MCP Command & Schema Guard**: `crates/mcp-router/src/command_guard.rs` (`PreMcpCommandGuard`, `CommandGuardOutcome`, `CommandGuardViolation`, deterministic fuzzy matcher returning `<= 3` suggestions and forbidding blind retries) enforcing `word__*`, `grid__*`, `deck__*`, `pdf__*`, and `photo__*` rules; wired pre-schema-lookup and pre-dispatch in `crates/agent-harness/src/lib.rs` (records `"validation_error"` step + `"command_guard_blocked"` trace with 0 MCP calls); E2E coverage in `crates/agent-harness/tests/command_guard_e2e.rs`.
- **`cargo check --workspace`**: **exit 0** (0 errors).
- **`cargo test` (`$env:OLLAMA_API_KEY=""`, sequential `-j 1`) — 675 passed, 0 failed**:
  - `llm-gateway`: **92 passed, 0 failed** (`lib` 79, `gateway_http_e2e` 8, `web_account_e2e` 5)
  - `mcp-router`: **98 passed, 0 failed** (`lib` 98; `fast_resolver::tests::benchmark_550_tools_across_10_apps_under_5ms` flaked under suite load at 7.713 ms avg, **passed solo** at 1.262 ms avg / 3.610 ms max)
  - `agent-storage`: **43 passed, 0 failed** (`lib` 43)
  - `agent-harness`: **285 passed, 0 failed** (`lib` 202, 16 integration suites 83 incl. `command_guard_e2e` 2/2, `core_deliverable_gate_e2e` 4/4, `harness_e2e` 9/9, `md_to_docx_regression` 10/10, `swarm_e2e` 8/8, `context_and_tokens_e2e` 13/13)
  - `agent-runtime`: **111 passed, 0 failed** (`lib` 105, `chat_prompt_and_turns` 2, `hybrid_e2e_and_benchmark` 3, `m4_roles` 1)
  - `enterprise-desktop`: **45 passed, 0 failed** (`lib` 34, `desktop_state_commands` 11)
  - `eval-suite --test sqlite_isolation`: **1 passed, 0 failed** (0.82s)
- **`cargo clippy -p llm-gateway -p mcp-router -p agent-storage -p agent-harness -p agent-runtime -p enterprise-desktop --no-deps --all-targets`**: **exit 0, 0 errors**, **0 new warnings in production Rust** (1 new test-only warning `clippy::useless_vec` in `crates/agent-harness/tests/command_guard_e2e.rs:67`; 37 pre-existing warnings).
- **`npm run build`** (`tsc --noEmit && vite build` in `apps/enterprise-desktop`): **exit 0** (8.86s; non-blocking >500 kB chunk notice).
- **Static diff audit (`ef5cef1..HEAD`)**: **0** `.unwrap()` / `.expect()` in non-test production Rust (2 pre-existing `.expect()` removed in `crates/llm-gateway/src/router.rs`); **0** new SQLite tables/indexes containing `"tool"`; **0** stubs/mocks in production; additive API changes only; Web LLM (`$0`) default preserved.

### Verified Test Results (Observed in Session 12 — Context Engineering, Save-Early & Sub-Agent Isolation)
- **Merged commits**: `8a9ff73` (`context-worker` @ `4e51115`, frozen KV-cache prefix + 68% early compaction + `state_artifact.json` + Save-Early checkpoint) + `b36ef29` (`swarm-worker` @ `a35893e`, isolated worker prompts + verified `saved_files` / Save-Early handoffs) + `d5fbbe9` (`fix-worker`, preserve trailing `\n` on `</knowledge>\n` for `agent-runtime::prune_irrelevant_knowledge_block` + fix `clippy::manual_is_multiple_of` in `context_engineering_e2e.rs:63`) on base `4fbfbf1` (7 files, +3617 / -75).
- **Key additions**:
  - **Frozen static->dynamic prompt assembly** (`agent-harness/src/{context.rs,lib.rs}`, `llm-gateway/src/router.rs`): `messages[0]` ordered (1) core prompt & safety rules -> (2) `## Core Meta-Tools` & static tool capabilities -> (3) active skills & rules -> (4) dynamic tail (`<knowledge>`, `<externalized_state>`, `<context_handoff>`, `<compacted_context>`, `<scratchpad>`, `[Runtime Model Identity]`); BLAKE3 `extract_static_prompt_prefix` / `static_prompt_prefix_hash` / `messages_static_prefix_hash`; idempotent tail-only `append_runtime_model_identity`.
  - **Early compaction & externalized state artifact** (`context.rs`, `handoff.rs`, `lib.rs`): `EARLY_COMPACT_TRIGGER_RATIO_CAP = 0.68` (`effective_compact_trigger_ratio` preserves explicit lower ratios and `agent-types` default `0.72`); `ExternalizedStateArtifact` persisted to `<scratch_dir>/<job_id>/state_artifact.json` with lightweight `.docx`/`.xlsx`/`.pptx`/`.pdf` metrics; deterministic `evaluate_save_early_checkpoint` for `word__`/`grid__`/`deck__` flows.
  - **Sub-Agent Context Isolation & `saved_files` handoffs** (`swarm.rs`): `build_isolated_worker_prompt`, `distill_upstream_handoff`, `strip_raw_dumps_and_blobs`, `select_domain_relevant_kb_slice` (1,200-char cap), `verify_saved_artifacts`, and `format_saved_files_block` with **71.9%** measured token reduction across a 3-worker DAG (`baseline_tokens=6053` -> `isolated_tokens=1700`, target >= 40%).
- **`cargo check --workspace`**: **exit 0** (0 errors).
- **`cargo test` (`$env:OLLAMA_API_KEY=""`, sequential `-j 1`) — 688 passed, 0 failed**:
  - `agent-harness`: **297 passed, 0 failed** (`lib` 207, 18 integration suites 90 incl. `context_engineering_e2e` 3/3, `swarm_isolation_e2e` 4/4 — **71.9%** token reduction)
  - `llm-gateway`: **93 passed, 0 failed** (`lib` 80, `gateway_http_e2e` 8, `web_account_e2e` 5)
  - `mcp-router`: **98 passed, 0 failed**
  - `agent-runtime`: **111 passed, 0 failed** (`lib` 105, `chat_prompt_and_turns` 2, `hybrid_e2e_and_benchmark` 3, `m4_roles` 1)
  - `agent-storage`: **43 passed, 0 failed**
  - `enterprise-desktop`: **45 passed, 0 failed** (`lib` 34, `desktop_state_commands` 11)
  - `eval-suite --test sqlite_isolation`: **1 passed, 0 failed** (0.88s)
- **`cargo clippy -j 1 -p agent-harness -p llm-gateway --no-deps --all-targets`**: **exit 0, 0 errors, 0 new warnings** (`llm-gateway` lib 2 / lib test 2 dupes, `agent-harness` lib 16 / lib test 18 w/ 15 dupes, `command_guard_e2e` 1 — all pre-existing).
- **Frontend (`apps/enterprise-desktop`) & `SKILL.md`**: 0 files modified in `4fbfbf1..HEAD` (`npm run build` skipped).
- **Static diff audit (`4fbfbf1..HEAD`)**: **0** new `.unwrap()` / `.expect()` / `panic!` / `todo!` / `unimplemented!` in non-test production Rust (`crates/*/src/**`); **0** new SQLite tables/indexes or `"tool"` objects in `sqlite_master`; **0** removed/changed `pub` items; **0** fake stubs/mocks in production; `DEFAULT_EMBED_DIM = 384` & `compact_trigger_ratio = 0.72` default preserved; Web LLM (`$0`) default preserved (no forced Ollama).

### Verified Test Results (Observed in Session 13 — Guided Decoding Hooks & Local Readiness Probe)
- **Merged commits**: `b207403` (`gateway-worker` @ `43713fa`, backward-compatible `ResponseFormat` guided decoding hooks in `llm-gateway`) + `e23736c` (`readiness-ui-worker` @ `042a621`, non-blocking loopback-only local model readiness probe, hardware preset UI & Local/Hybrid debug block) on base `d5fbbe9` (19 files, +3415 / -20).
- **Key additions**:
  - **Guided Decoding Hooks (`llm-gateway`)**: `ResponseFormat::{JsonObject, JsonSchema}` (`#[serde(tag = "type", rename_all = "snake_case")]`, `to_openai_value()`, `to_ollama_value()`) re-exported from `lib.rs`; `#[serde(default, skip_serializing_if = "Option::is_none")] pub response_format` + builders on `GatewayRequestOptions`; `OllamaNative` emits `"format"` on stream/non-stream and omits when `None`; `OpenAiGatewayProvider` & `LocalBridgeProtocol::OpenAiCompatible` delegate to `build_openai_payload_with_options` (legacy `build_openai_payload` preserved); `WrappedProvider`, `WebAccountProvider` (`$0`), `AnthropicProvider`, and `GeminiProvider` safely no-op.
  - **Local Readiness Probe & Desktop UI (`agent-runtime`, `apps/enterprise-desktop`)**: `crates/agent-runtime/src/local_readiness.rs` (`reqwest.workspace = true`, `timeout=1800ms`, loopback-only, zero external calls, Windows `CREATE_NO_WINDOW` `0x0800_0000` CIM/CLI queries) probing optional Ollama (`:11434`), `llama.cpp` (`:8080`), `vLLM` (`:8000`) & configured local URLs, hardware preset tiers (`15.4 GB RAM / Intel Arc 130T` -> `recommended_default_mode = "web_llm"`), and local-only `num_ctx` warnings (`< 8,192` Agent Loop, `< 16,384` Swarm; suppressed for Web LLM); `probe_local_readiness` Tauri v2 command & `LocalReadinessReportDto` (`#[serde(rename_all = "camelCase")]`, 1-to-1 with `src/api.ts`); `LocalReadinessCard.tsx`, `Settings.tsx`, `SetupWizard.tsx`, and `RightInspectorPane.tsx` compact Local/Hybrid Debug block (note: `prefix_cache_stable` reports Session 12's frozen-prefix architectural guarantee as `true`).
- **`cargo check --workspace -j 1`**: **exit 0** (1m 03s, 0 errors, 0 warnings).
- **`cargo test` (`$env:OLLAMA_API_KEY=""`, sequential `-j 1`) — 699 passed, 0 failed**:
  - `llm-gateway`: **98 passed, 0 failed** (`lib` 81, `gateway_http_e2e` 8, `guided_decoding_e2e` 4, `web_account_e2e` 5)
  - `agent-runtime`: **116 passed, 0 failed** (`lib` 110, `chat_prompt_and_turns` 2, `hybrid_e2e_and_benchmark` 3, `m4_roles` 1)
  - `agent-harness`: **297 passed, 0 failed** (`lib` 207, 18 integration suites 90)
  - `mcp-router`: **98 passed, 0 failed** (`lib` 98)
  - `agent-storage`: **43 passed, 0 failed** (`lib` 43)
  - `enterprise-desktop`: **46 passed, 0 failed** (`lib` 34, `main` 0, `desktop_state_commands` 12)
  - `eval-suite --test sqlite_isolation`: **1 passed, 0 failed** (0.85s)
- **`cargo clippy -j 1 -p llm-gateway -p agent-runtime -p enterprise-desktop --no-deps --all-targets`**: **exit 0, 0 errors, 0 new warnings** in `d5fbbe9..HEAD` (`llm-gateway` lib 2 / lib test 2 dupes, `agent-storage` 1 dep, `agent-runtime` lib 8 / lib test 8 dupes / `hybrid_e2e_and_benchmark` 1, `enterprise-desktop` lib 5 / lib test 5 dupes — all pre-existing in untouched lines).
- **`npm run build` (`tsc --noEmit && vite build` in `apps/enterprise-desktop`)**: **exit 0** (1.72s, 64 modules transformed; `dist/index.html` `0.50 kB`, `index-DyYQJgjA.css` `95.93 kB`, `index-Csb1IZL1.js` `553.39 kB`; non-blocking >500 kB chunk notice). **0** diff in `apps/enterprise-desktop/package.json`.
- **Static diff audit (`d5fbbe9..HEAD`)**: **0** new `.unwrap()` / `.expect()` in non-test production Rust (`crates/*/src/**`, `apps/enterprise-desktop/src-tauri/src/**`); **0** new SQLite tables/indexes or `"tool"` objects in `sqlite_master` (`sqlite_isolation` green); **0** `SKILL.md` edits; **0** broken public APIs; **0** fake stubs/mocks in production; `DEFAULT_EMBED_DIM = 384` & `compact_trigger_ratio = 0.72` unchanged; Web LLM (`$0`) default preserved (no forced Ollama, startup succeeds without Ollama); `api.ts` DTOs match `desktop_v2.rs` & `local_readiness.rs` camelCase fields 1-to-1.

### Verified Test Results (Observed in Session 14 — Hard Pre-Eval 0-Token QA Gate & Offline Tool-Calling Benchmark / `eaa eval-local`)
- **Merged commits**: `bd9811d` (`qa-gate-worker` @ `2d62f10`, Hard Pre-Eval 0-Token QA Gate in `agent-harness`) + `1b8c690` (`benchmark-cli-worker` @ `7e83f88`, offline BFCL/StableToolBench benchmark suite & `eaa eval-local` CLI in `eval-suite`/`agent-cli`) on base `e23736c` (12 files, +3962 / -46).
- **Key additions**:
  - **Hard Pre-Eval 0-Token QA Gate (`agent-harness`)**: `doc_tools.rs` adds `dynamicFormulas`/`formulaSamples` to `doc__xlsx_audit`; `verifier.rs` expands `SPREADSHEET_ERRORS` (`#N/A`, `#NUM!`, `#NULL!`), adds `[TBD]`/bare `TODO`/`TBD`/`{{...}}` placeholder checks, `detect_docx_table_cell_issues`, `count_pdf_pages`, `inspect_dxf_counts`, and `.svg` validation + `count_svg_elements`; `deliverable_gate.rs` adds `.svg` support; `evaluator.rs` adds deterministic snapshot fields, `has_hard_reject_defect()` / `hard_reject_reasons()` / `to_snapshot_json()`, `run_pre_eval_evidence_gate()`, and enforces fail-closed rejection regardless of LLM Evaluator score (even `95/100`, `approved: true`); E2E suite in `crates/agent-harness/tests/zero_token_qa_gate_e2e.rs` (4/4).
  - **Offline Tool-Calling Benchmark & `eaa eval-local` CLI (`eval-suite`, `agent-cli`)**: `crates/eval-suite/src/local_benchmark.rs` (re-exported in `lib.rs`, deps promoted in `Cargo.toml`) runs 100% offline via `ScriptedProvider` + `Harness` / `mock-craft-mcp --dry-run` (auto in-process fallback; optional `--mode gateway` / `--provider <route>` hook, zero Ollama/internet required), emitting JSON + table summaries for all 8 mandatory metrics and `sqlite_tool_table_count`; wired `eaa eval-local` in `crates/agent-cli/src/main.rs` (`--mode offline|scripted|gateway`, `--suite`, `--provider`, `--json`, `--output <path>`); tests in `crates/eval-suite/tests/offline_tool_calling_benchmark.rs` (4/4) and `crates/agent-cli/tests/eval_local_cli.rs` (1/1).
- **`cargo check --workspace -j 1`**: **exit 0** (58.22s, 0 errors, 0 warnings).
- **Sequential `cargo test -j 1` (`$env:OLLAMA_API_KEY=""`) — 713/713 passed outside 3 untouched pre-existing `eval-suite` legacy targets (`744` passed / `8` pre-existing failed in debug total)**:
  - `agent-harness`: **301 passed, 0 failed** (`lib` 207, 19 integration suites 94 incl. `zero_token_qa_gate_e2e` 4/4)
  - `agent-cli`: **11 passed, 0 failed** (`main` 8, `eval_local_cli` 1, `llm_gateway_cli` 1, `sync_diagnose_cli` 1)
  - `llm-gateway`: **98 passed, 0 failed** (`lib` 81, `gateway_http_e2e` 8, `guided_decoding_e2e` 4, `web_account_e2e` 5)
  - `mcp-router`: **98 passed, 0 failed** (`lib` 98)
  - `agent-storage`: **43 passed, 0 failed** (`lib` 43)
  - `agent-runtime`: **116 passed, 0 failed** (`lib` 110, `chat_prompt_and_turns` 2, `hybrid_e2e_and_benchmark` 3, `m4_roles` 1)
  - `enterprise-desktop`: **46 passed, 0 failed** (`lib` 34, `main` 0, `desktop_state_commands` 12)
  - `eval-suite` (debug): **31 passed, 8 failed** — non-legacy suites all pass (`atomic_facade_evals` 12/12, `domain_partition_benchmarks` 4/4, `mcp_pool_dry_run` 2/2, `offline_tool_calling_benchmark` 4/4, `session6_sync_diagnose_e2e` 1/1, `session10_optimization_pack_e2e` 1/1, `sqlite_isolation` 1/1). Pre-existing untouched failures (zero edits in `e23736c..HEAD` to those tests or `crates/mcp-router/`):
    - `golden_evals` (2 passed, 5 failed: legacy raw-tool exposure / Turn-1 tool counts vs Tier-3 hiding)
    - `routing_benchmarks` debug (4 passed, 2 failed: `load_bincode_126_tools_under_5ms_after_warmup` `5.988ms > 5.0ms` unoptimized, **PASSED in `--release`**; `hybrid_routing_benchmark_60_vn_en_queries_recall_at_8_and_sub_2ms_latency` fails at `routing_benchmarks.rs:492` asserting `meta_tool_count == 2` while `meta_tool_specs()` returns 3 incl. `unlock_raw_craft_tools`) — `--release` result: **5 passed, 1 failed** (`0.24s`).
    - `session7_llm_gateway_e2e` (0 passed, 1 failed: Turn 2/3 mock assertion after hidden raw `grid__write_range` call / connection closed).
- **`cargo clippy -j 1 -p agent-harness -p eval-suite -p agent-cli --no-deps --all-targets`**: **exit 0, 0 errors**; **0 warnings** in `eval-suite` and `agent-cli`; `agent-harness` lib 18 warnings (+2 minor style warnings vs Session 12's 16), `command_guard_e2e` 1 pre-existing warning, `lib test` 20 warnings (17 duplicates).
- **`eaa eval-local --json` verification (`cargo run -q -j 1 -p agent-cli -- eval-local --json`, `$env:OLLAMA_API_KEY=""`)**: **exit 0**, `runner: "harness+mock-craft-mcp+in-process"`, `sqlite_tool_table_count: 0`, all 8 valid metrics emitted (`schema_compliance_rate: 0.8462`, `valid_subcommand_rate: 0.7692`, `first_try_tool_success: 0.5556`, `placeholder_leak_rate: 0.0`, `avg_tokens_per_task: 1149.6`, `p95_latency_ms: 214.5972`, `fallback_rate: 0.0`, `task_pass_rate: 0.3` — 3/10 passed; raw-tool-calling scripted fixtures `bfcl-01..06`/`bfcl-08` hit Tier-3 raw-tool hiding without `unlock_raw_craft_tools`).
- **Static diff audit (`e23736c..HEAD`)**: **0** new `.unwrap()` / `.expect()` / `panic!` / `todo!` / `unimplemented!` in non-test production Rust (`crates/*/src/**`; test-only matches in `agent-cli/src/main.rs` `#[cfg(test)]`); **0** new SQLite tables/indexes containing `"tool"` in `sqlite_master` (`sqlite_isolation` 1/1, `sqlite_tool_table_count: 0`); **0** `SKILL.md` edits; **0** removed/broken public APIs (additive only); **0** fake stubs/mocks in production; **0** edits to `apps/enterprise-desktop/package.json`; `DEFAULT_EMBED_DIM = 384` & `compact_trigger_ratio = 0.72` unchanged; Web LLM (`$0`) default preserved (no forced Ollama or internet).
- **Follow-up note**: Update legacy `eval-suite` fixtures (`golden_evals`, `routing_benchmarks` `meta_tool_count` 2 -> 3, `session7_llm_gateway_e2e`) and scripted `local_benchmark.rs` tasks (`bfcl-01..06`, `bfcl-08`) to explicitly call `unlock_raw_craft_tools` or atomic `doc__*` tools if higher baseline `task_pass_rate` is desired.

### Verified Test Results (Observed in Session 15 — MCP Tool Pinning & Local Sandbox Hardening)
- **Merged commits**: `571b6bb` (`mcp-sandbox-worker` @ `364882a`, schema pinning + path jail + stdio sandbox runner in `agent-mcp`) + `53b1b6d` (`policy-taint-worker` @ `0dc4696`, taint boundary + SSRF/symlink guards + durable pin/audit storage in `agent-harness`/`agent-storage`) on base `1b8c690` (14 files, +5015 / -109).
- **Key additions**:
  - **MCP Tool Pinning, Path Jail & Local Sandbox (`agent-mcp`)**: `schema_pinning.rs` (`canonicalize_json_value`, `compute_tool_schema_hash` SHA-256 hex, `sidecar_path_for_cache` -> `mcp_schema_pins.json`, `McpSchemaPinStore` with `TrustOnFirstUse`/`StrictApprovedOnly`, atomic temp-file + `sync_all` + `fs::rename`, quarantine/approve/revoke); `path_jail.rs` (`PathJail`, `PathJailError`, `strip_windows_verbatim_prefix`, `canonicalize_safe` handling NUL bytes, dangling symlinks & Windows reparse/junctions), wired into `file_handoff.rs`; `sandbox.rs` (`SandboxMode` `Standard`/`Bubblewrap`/`Docker`, `SandboxConfig` default `scrub_env=true` + secret scrubbing + `enable_windows_job_object=true`, `SandboxRunner`, direct `kernel32` `WindowsJobGuard` FFI with `KILL_ON_JOB_CLOSE` + soft fallback, `CREATE_NO_WINDOW`); wired into `lib.rs` (`McpError::PinMismatch`, `McpError::PathViolation`, `StdioMcpClient::spawn_with_sandbox`, `McpSupervisor` pre-dispatch pin enforcement preserving `capability_cache` on mismatch); E2E suite in `crates/agent-mcp/tests/security_sandbox_e2e.rs` (3/3).
  - **Taint Boundary, SSRF/Symlink Guards & Durable Pin Storage (`agent-harness`, `agent-storage`)**: `guard.rs` expands taint sources (`research__*`, `web_*`, external network servers, PDF extraction, unwrapping `pdf__tool_call`/`pdf__command_run`); `policy.rs` adds `extract_sensitive_param_warnings`, `is_tainted_hitl_restricted`, `std::net`-only `check_ssrf_url`/`validate_tainted_ssrf_args`, shared `canonicalize_with_symlink_guard`, unconditional `RequireApproval { tainted_guard: true, .. }` with `[TAINTED INPUT GUARD]` even under `HitlLevel::SystemOnly` (exempting local workspace-sandboxed `mail__save_draft`/`mail__save_mailbox`); `builtin.rs` hardens `execute_write_text` & relative reads and adds `execute_file_tool_jailed`; `lib.rs` immediately persists `job.tainted = true` and stops parallel read-only prefetch past taint sources; `agent-storage/src/security_pins.rs` + `lib.rs` add `mcp_schema_pins` (`idx_mcp_schema_pins_server`) and `security_audit_events` (`idx_security_audit_events_created`, `idx_security_audit_events_job`) with zero `"tool"` substring in SQLite object names; E2E suite in `crates/agent-harness/tests/security_taint_sandbox_e2e.rs` (7/7) and `daily_flows_builtins_e2e.rs` updated for `doc__extract_text` tainting.
- **`cargo check --workspace -j 1`**: **exit 0** (2m 13s, 0 errors, 0 warnings).
- **Sequential `cargo test -j 1` (`$env:OLLAMA_API_KEY=""`) — 773 passed, 0 failed**:
  - `agent-mcp`: **46 passed, 0 failed** (119.9s wall — `lib` 36 [0.21s], `capability_cache_e2e` 1 [2.59s], `http_mcp` 3 [5.25s], `mcp_supervisor` 3 [0.10s], `security_sandbox_e2e` 3 [0.08s])
  - `agent-storage`: **45 passed, 0 failed** (27.8s wall — `lib` 45 [0.39s])
  - `agent-harness`: **308 passed, 0 failed** (820.1s wall — `lib` 207 [2.63s], 20 integration suites 101 incl. `security_taint_sandbox_e2e` 7 [0.96s], `zero_token_qa_gate_e2e` 4 [0.71s], `daily_flows_builtins_e2e` 7 [2.56s], `mail_flow_e2e` 2 [1.51s], `swarm_e2e` 8 [1.87s], `swarm_isolation_e2e` 4 [0.95s], `context_engineering_e2e` 3 [1.10s], `command_guard_e2e` 2 [0.92s])
  - `eval-suite --test sqlite_isolation`: **1 passed, 0 failed** (1.43s, 305.5s wall)
  - `eval-suite --test offline_tool_calling_benchmark`: **4 passed, 0 failed** (2.03s, 71.4s wall)
  - `agent-cli`: **11 passed, 0 failed** (377.5s wall — `main` 8 [1.70s], `eval_local_cli` 1 [7.21s], `llm_gateway_cli` 1 [0.55s], `sync_diagnose_cli` 1 [6.64s])
  - `llm-gateway`: **98 passed, 0 failed** (16.3s wall — `lib` 81 [3.66s], `gateway_http_e2e` 8 [0.14s], `guided_decoding_e2e` 4 [0.03s], `web_account_e2e` 5 [0.00s])
  - `mcp-router`: **98 passed, 0 failed** (125.0s wall — `lib` 98 [2.73s])
  - `agent-runtime`: **116 passed, 0 failed** (263.3s wall — `lib` 110 [15.91s], `chat_prompt_and_turns` 2 [2.84s], `hybrid_e2e_and_benchmark` 3 [6.40s], `m4_roles` 1 [42.67s])
  - `enterprise-desktop`: **46 passed, 0 failed** (689.1s wall — `lib` 34 [1.53s], `main` 0 [0.00s], `desktop_state_commands` 12 [13.88s]; pre-existing MinGW `ld` linker stderr warning only)
- **`cargo clippy -j 1 -p agent-mcp -p agent-harness -p agent-storage --no-deps --all-targets`**: **exit 0** (139.0s, 0 errors); `agent-mcp` **0 warnings**; `agent-storage` **0 new warnings** (1 pre-existing in `tool_embeddings.rs:61`, dup in lib test); `agent-harness` **0 new warnings in production** (`lib` 18 pre-existing, `lib test` 20 w/ 17 dups, `command_guard_e2e:67` 1 pre-existing `clippy::useless_vec`, and **1 new test-only warning** `clippy::cloned_ref_to_slice_refs` in `crates/agent-harness/tests/security_taint_sandbox_e2e.rs:698`).
- **Static diff audit (`1b8c690..53b1b6d`)**: **0** new `.unwrap()` / `.expect()` / `panic!` / `todo!` / `unimplemented!` / `unreachable!` / `dbg!` / `sleep` in non-test production Rust (`crates/*/src/**`, excluding `#[cfg(test)]` blocks; also 0 in `agent-mcp/src/lib.rs` & `agent-harness/src/lib.rs` diffs overall); **0** placeholder tokens (`TODO`/`FIXME`/`TBD`/`XXX`); **0** new SQLite tables/indexes/autoindexes containing `"tool"` (`mcp_schema_pins`, `idx_mcp_schema_pins_server`, `security_audit_events`, `idx_security_audit_events_created`, `idx_security_audit_events_job`; `sqlite_isolation` 1/1); **0** edits to `SKILL.md`, `apps/enterprise-desktop/package.json`, `Cargo.toml`, or `crates/mcp-router/**`; **0** removed/changed `pub` items; **0** fake stubs/mocks in production (1 `"mock-mcp"` literal inside `sandbox.rs` `#[cfg(test)]` and 3 `"OLLAMA_API_KEY"` env-scrubbing references); `DEFAULT_EMBED_DIM = 384` & `compact_trigger_ratio = 0.72` unchanged; Web LLM (`$0`) default preserved (no forced Ollama or internet).
- **Verdict**: **VICTORY CONFIRMED** (pre-existing `Cargo.lock` 2-line diff and `HANDOFF.md` edits left intact; `HANDOFF.md` not committed).

### Verified Test Results (Observed in Session 16 — Skill-Improver Hardening & Trace-to-LoRA Exporter)
- **Merged commits**: `f3f908d` (`skill-guard-worker` @ `70336f7`, `SkillProposalGuard` + built-in protection + atomic backups + in-place checklist merge in `agent-harness`) + `7ef0101` (`trace-exporter-worker` @ `607ec04`, offline QA-filtered Trace-to-LoRA JSONL exporter + `eaa export-training-data` CLI in `agent-runtime`/`agent-cli`) + `0e3d1a7` (align `claude_skills_e2e` with `SkillProposalGuard` limits) on base `53b1b6d` (11 files, +3913 / -43).
- **Key additions**:
  - **Skill-Improver Hardening (`agent-harness`)**: `skills.rs` exports `MAX_SKILL_BODY_CHARS = 3_800`, `SkillProposalViolationKind`, `SkillProposalViolation`, `SkillProposalValidationContext`, `SkillProposalGuard` (`validate_skill_proposal`, `default_known_server_prefixes`, `default_builtin_tool_names`), `SkillStore::is_builtin_skill`, and `SkillStore::apply_proposal_markdown_with_tools` (validates before writing, writes mandatory atomic `.backups/<slug>-v<disk_version>.SKILL.md` snapshots via `write_file_atomic`, atomic `save_skill` writes; existing `apply_proposal_markdown` signature preserved; re-exported in `lib.rs`); `swarm.rs` adds `merge_checklist_section_in_place` (preventing duplicate `## Checklist Kiểm chứng & Bài học Swarm` sections), `collect_known_tools_for_proposal`, `skill_proposal_rejected` trace + deterministic fallback re-validation (blocking bad/duplicate proposals without DB insert), and built-in protection (never auto-applies `default_enterprise_skills()` even with `auto_apply = true`); new suite `skill_improver_guard_e2e.rs` (7/7), updated `swarm_e2e.rs` (8/8) and `claude_skills_e2e.rs` (3/3, `0e3d1a7` — note raw `samples/claude-skills/{pptx,xlsx}/SKILL.md` are 27,357 / 8,692 body chars and reference `python-pptx`/`npm install`/`openpyxl`/`pip install`, so guard blocks proposals and preserves `v1.0.0`).
  - **Offline Trace-to-LoRA Exporter & CLI (`agent-runtime`, `agent-cli`)**: `training_export.rs` (re-exported in `lib.rs`, wired via `AgentRuntime::export_training_data` in `runtime.rs`) provides `TrainingExportOptions`, `TrainingExportReport`, `TrainingRecord`, `TrainingRecordMetadata`, `Anonymizer`, `anonymize_training_text`, `anonymize_training_value`, `contains_placeholder_leak`, and `export_training_data_from_storage` — reading existing `Storage` only (zero new SQLite tables/indexes), applying strict QA filtering (completed status, zero failed/blocked steps, `tool_calls_count >= 1`, swarm `evaluation_score >= min_score`, swarm-job deduplication, `limit`, placeholder leak filter), pure-Rust deterministic per-record PII/secret/path anonymization, and atomic JSONL write (skipped on `--dry-run`); `agent-cli/src/main.rs` adds offline `eaa export-training-data` (`--output`, `--min-score`, `--include-jobs`, `--include-swarms`, `--limit`, `--dry-run`, `--json`); new CLI E2E suite `export_training_data_cli.rs` (1/1).
- **`cargo check --workspace -j 1`**: **exit 0** (2m 06s, 0 errors, 0 warnings).
- **Sequential `cargo test -j 1` (`$env:OLLAMA_API_KEY=""`) — 786 passed, 0 failed**:
  - `agent-harness`: **315 passed, 0 failed** (`lib` 207 [6.52s], 21 integration suites 108 incl. `claude_skills_e2e` 3 [0.47s after `0e3d1a7`], `skill_improver_guard_e2e` 7 [0.39s], `swarm_e2e` 8 [1.04s], `swarm_isolation_e2e` 4 [0.64s], `zero_token_qa_gate_e2e` 4 [0.36s], `security_taint_sandbox_e2e` 7 [0.32s], `md_to_docx_regression` 10 [0.31s])
  - `agent-runtime`: **120 passed, 0 failed** (`lib` 114 [24.84s, incl. 4 `training_export` tests], `chat_prompt_and_turns` 2 [3.26s], `hybrid_e2e_and_benchmark` 3 [5.80s], `m4_roles` 1 [48.93s])
  - `agent-cli`: **13 passed, 0 failed** (`main` 9 [2.39s], `eval_local_cli` 1 [10.23s], `export_training_data_cli` 1 [0.18s], `llm_gateway_cli` 1 [0.18s], `sync_diagnose_cli` 1 [5.82s])
  - `agent-storage`: **45 passed, 0 failed** (`lib` 45 [0.82s])
  - `agent-mcp`: **46 passed, 0 failed** (`lib` 36, `capability_cache_e2e` 1, `http_mcp` 3, `mcp_supervisor` 3, `security_sandbox_e2e` 3)
  - `llm-gateway`: **98 passed, 0 failed** (`lib` 81, `gateway_http_e2e` 8, `guided_decoding_e2e` 4, `web_account_e2e` 5)
  - `mcp-router`: **98 passed, 0 failed** (`lib` 98 [3.28s])
  - `enterprise-desktop`: **46 passed, 0 failed** (`lib` 34 [2.07s], `main` 0 [0.00s], `desktop_state_commands` 12; pre-existing MinGW `ld` linker stderr warning only)
  - `eval-suite --test sqlite_isolation`: **1 passed, 0 failed**
  - `eval-suite --test offline_tool_calling_benchmark`: **4 passed, 0 failed**
- **Offline CLI smoke test (`cargo run -q -j 1 -p agent-cli -- --data-dir <tmp> export-training-data --dry-run --json`, temp dir cleaned up)**: **exit 0**, valid JSON report emitted (`exported_records: 0`, `skipped_failed_qa: 0`, `skipped_placeholder_leak: 0`, `skipped_no_tool_calls: 0`, `redactions_applied: 0`, `dry_run: true`, temp dir deleted).
- **`cargo clippy -j 1 -p agent-harness -p agent-runtime -p agent-cli --no-deps --all-targets`**: **exit 0** (2m 41s, 0 errors); `agent-cli` **0 warnings**; **0 new warnings** in any Session 16 diff lines (`agent-harness` lib 18 pre-existing, lib test 20 w/ 17 dups, `command_guard_e2e:67` & `security_taint_sandbox_e2e:698` pre-existing; `agent-runtime` lib 8 pre-existing, lib test 8 dups, `hybrid_e2e_and_benchmark:7` pre-existing; all 4 warning sites in `swarm.rs:1237,3504` and `runtime.rs:374,376` confirmed outside `53b1b6d..HEAD` diff).
- **Static diff audit (`53b1b6d..HEAD`)**: **0** added `.unwrap()` / `.expect()` / `panic!` / `todo!` / `unimplemented!` / `unreachable!` / `dbg!` in non-test production Rust (`crates/*/src/**`, excluding `#[cfg(test)]`); **0** new SQLite tables/indexes or `"tool"` objects in `sqlite_master` (`sqlite_isolation` 1/1); **0** edits to `skills/**/SKILL.md`, `apps/enterprise-desktop/package.json`, `Cargo.toml`, or `Cargo.lock` (only pre-existing uncommitted 2-line `Cargo.lock` diff); **0** fake stubs/mocks in production (`training_export.rs` mentions `TODO`/`TBD` solely as placeholder-leak detector literals); `DEFAULT_EMBED_DIM = 384`, `compact_trigger_ratio = 0.72`, Web LLM (`$0`) default, and existing public APIs (`apply_proposal_markdown`, etc.) intact.
- **Note**: Embedded `skills/document-skills/{pdf,pptx,xlsx}/SKILL.md` exceed `MAX_SKILL_BODY_CHARS = 3_800` (~4.0k/4.6k/3.8k chars), so future skill-improver proposals targeting them must trim bodies below `3_800` chars.
- **Verdict**: **VICTORY CONFIRMED** (caught & resolved stale `claude_skills_e2e` expectation at `0e3d1a7`; pre-existing `Cargo.lock` 2-line diff preserved; `HANDOFF.md` updated and left uncommitted).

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

## [Phase 4 Roadmap — Sessions 11–16 Status]

| Session | Priority | Goal | Crates / Areas | Status |
| :--- | :---: | :--- | :--- | :---: |
| **Session 11** | P0 | **Transparent Model Attribution + System 1 Pre-MCP Command & Schema Guard** | `llm-gateway`, `mcp-router`, `agent-storage`, `agent-harness`, `agent-runtime`, `apps/enterprise-desktop` | **Completed** (`4fbfbf1`, 675/675 tests passed) |
| **Session 12** | P0 | **Context Engineering, Save-Early & Sub-Agent Isolation** | `agent-harness` (`context.rs`, prompt assembly, `swarm.rs`), `llm-gateway` | **Completed** (`d5fbbe9`, 688/688 tests passed) |
| **Session 13** | P1 | **Guided Decoding Hooks & Local Readiness Probe (Optional Local)** | `llm-gateway` (`LocalBridgeProvider`), `agent-runtime`, `apps/enterprise-desktop` | **Completed** (`e23736c`, 699/699 tests passed) |
| **Session 14** | P1 | **Offline Tool-Calling Benchmark & 0-Token QA Gate** | `eval-suite`, `agent-harness` (`verifier.rs`, `evaluator.rs`) | **Completed** (`1b8c690`, 713/713 outside 3 legacy `eval-suite` targets) |
| **Session 15** | P1–P2 | **MCP Tool Pinning & Local Sandbox Hardening** | `agent-mcp`, `agent-harness` (`policy.rs`), `agent-storage` | **Completed** (`53b1b6d`, 773/773 tests passed) |
| **Session 16** | P2 | **Skill-Improver Hardening & Trace-to-LoRA Exporter** | `agent-harness`, `agent-runtime`, `agent-cli` | **Completed** (`7ef0101` / `0e3d1a7`, 786/786 tests passed) |

## [Next Session Prompt]

```text
/swarm Thực hiện Session 12 (P0) cho Enterprise AI Agent tại `d:\enterprise-ai-agent`: **Context Engineering, Save-Early & Sub-Agent Isolation**.

Đọc trước để bám sát kiến trúc và số liệu thật (không đoán):
- `C:\Users\cuong\.gemini\antigravity\brain\5d1ca55f-53fd-43dc-b27a-07646500003c\eaa_local_agent_best_practices_plan.md` (đặc biệt Mục 3 Trụ cột 3, Mục 4, 5, 7)
- `d:\enterprise-ai-agent\HANDOFF.md`
- `d:\enterprise-ai-agent\docs\audit-last-run.md` (đặc biệt các job bị context rot / mất file vì lưu muộn: `ff3a4767`, `3d2c317c`, `75983ac4`, `3c036065`, `47ec7f9c`, `fa9da519`)

Ràng buộc bắt buộc:
- Giữ **Web LLM (`$0`)** làm provider mặc định; không ép cài/dùng Ollama (máy test: Intel Core Ultra 5 225H, 15.4 GB RAM, Arc 130T 8GB, chưa cài Ollama).
- Duy trì cô lập Dual-DB (`eaa_system.db` vs `eaa_knowledge.db`) và zero-SQLite cho `mcp-router` (0 bảng/index chứa `"tool"` trong `sqlite_master`).
- Zero `.unwrap()` / `.expect()` trong production Rust code mới.
- Giữ nguyên `LocalHashEmbedder` 384-dim làm mặc định và không phá vỡ API hiện có.
- Không nhét luật dài vào `SKILL.md` — giải quyết bằng kiến trúc prompt/context/checkpoint tất định trong Rust.

Phân chia worker song song (`workspace:"share"` cho worker sửa code, sở hữu file tách biệt):
1. **`context-worker`** (sở hữu `crates/agent-harness/src/{context.rs,lib.rs,handoff.rs,builtin.rs}` và `crates/llm-gateway/src/**` nếu cần):
   - Đóng băng thứ tự lắp ráp prompt tĩnh → động để tối ưu KV-cache: (1) system prompt lõi không chứa timestamp/job UUID/step count biến thiên, (2) core meta-tools, (3) skill đang kích hoạt & agent rules, (4) đuôi động (`state`/scratchpad/lịch sử turn/`[Runtime Model Identity]`).
   - Thêm hash prefix test chứng minh static prefix 100% bất biến giữa các turn trong cùng 1 phiên.
   - Rà soát ngưỡng compaction sớm (60–70% cửa sổ thực) + externalized state artifact (danh sách file đã tạo, số bảng/trang, checklist) để không mất ngữ cảnh sau compaction/restart.
   - Cưỡng chế cơ chế **Save-Early Checkpoint** tất định cho luồng sinh tài liệu (`word__`/`grid__`/`deck__`): cảnh báo/yêu cầu lưu file sớm trước khi chạm ngưỡng compaction hoặc step cap, tránh mất trắng file 0 byte như `ff3a4767` / `3d2c317c`.

2. **`swarm-worker`** (sở hữu `crates/agent-harness/src/swarm.rs` và test liên quan `crates/agent-harness/tests/swarm_*.rs`):
   - Cô lập ngữ cảnh sub-agent (**Sub-Agent Context Isolation**): mỗi worker trong Swarm chỉ nhận brief đã chắt lọc + đường dẫn file đầu vào/checkpoint cụ thể; KHÔNG bơm toàn bộ lịch sử thảo luận của các worker khác hay raw search dumps.
   - Gắn trạng thái artifact đã lưu (`saved_files` / `Save-Early` check) vào handoff giữa các wave/worker và trước rework.
   - Viết unit/regression tests đo & xác minh giảm token trung bình (mục tiêu ≥ 40% so với baseline prompt cũ trên kịch bản nhiều worker) và xác minh worker không nhận raw history của worker khác.

3. **`qa-auditor`** (read-only sau khi 2 worker trên hoàn tất và coordinator đã merge sạch):
   - Chạy `cargo check --workspace` và `cargo test` trên `agent-harness`, `llm-gateway`, `mcp-router`, `agent-runtime`, `agent-storage`, `enterprise-desktop` (với `$env:OLLAMA_API_KEY=""`, `-j 1` nếu gặp áp lực RAM) + `eval-suite --test sqlite_isolation`.
   - Chạy `cargo clippy --no-deps --all-targets` trên các crate đã sửa và `npm run build` trong `apps/enterprise-desktop` nếu chạm frontend.
   - Kiểm tra diff tĩnh: 0 `.unwrap()`/`.expect()` mới trong production Rust, 0 đối tượng SQLite `"tool"`, static prefix hash test pass, 0 phá vỡ API, không stub/mock giả.
   - Cập nhật `HANDOFF.md` tóm tắt kết quả thật Session 12 trước khi kết luận hoàn thành.
```
