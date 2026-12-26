# Session 17 — Release CI/CD, Local Windows Install & Full E2E Verification Report

**Date**: 2026-12-26  
**Repository**: `https://github.com/cuongdm75/enterprise-ai-agent.git`  
**Host**: Windows (Intel Core Ultra 5 225H, 14 logical cores, 15.4 GB RAM, Intel Arc 130T 8GB, **Ollama not installed**)  
**Default Mode**: Web LLM (`$0`) preserved as default; no forced Ollama.  
**Secrets Hygiene**: Zero API keys, tokens, or credentials printed or recorded in this report.

---

## 1. CI/CD, Release & Local Installation Summary

### 1.1 Pre-Push Verification & Commit
- Working tree pre-push diff: only `Cargo.lock` (+2 lines from Session 14: `eval-suite` in `agent-cli`, `serde` in `eval-suite`) and `HANDOFF.md` (+164/-3 lines recording Sessions 11–16).
- Local pre-push checks:
  - `$env:OLLAMA_API_KEY=""; cargo check --workspace -j 1` → **exit 0** (`3.06s`)
  - `npm run build` (`tsc --noEmit && vite build` in `apps/enterprise-desktop`) → **exit 0** (`2.26s`, `64` modules; `dist/index.html` `0.50 kB`, `index-DyYQJgjA.css` `95.93 kB`, `index-Csb1IZL1.js` `553.39 kB`)
- Release commit pushed to `origin/main` (no `[skip release]`): **`9aed6ede7aa5caf75f4f769557e4da63251239fe`** (`ef5cef1..9aed6ed`, 27 commits including Sessions 11–16).

### 1.2 GitHub Actions Workflow (`Desktop Release (Windows / macOS / Linux)`)
- **Run ID**: `51937511285`  
- **Overall Status**: **SUCCESS (100% green on first run — 0 CI failures, 0 hotfix pushes needed)**  
- **Total Wall Duration**: `22m 56s` (`2026-12-26T10:54:30Z` → `2026-12-26T11:17:17Z`)

| Job | Runner | Result | Duration |
| :--- | :--- | :---: | ---: |
| `rust-checks` | `ubuntu-22.04` | **PASS** | `8m 0s` |
| `prepare-release` | `ubuntu-22.04` | **PASS** | `5s` |
| `build-desktop` (`--bundles nsis`) | `windows-latest` | **PASS** | `13m 57s` |
| `build-desktop` (`--bundles appimage`) | `ubuntu-22.04` | **PASS** | `11m 54s` |
| `build-desktop` (`--bundles dmg`) | `macos-latest` | **PASS** | `11m 25s` |
| `publish-release` | `ubuntu-22.04` | **PASS** | `23s` |

> Non-blocking CI annotation only: GitHub Actions warned that `actions/checkout@v4`, `actions/setup-node@v4`, and `actions/upload-artifact@v4` target Node.js 20 and are running under forced Node.js 24.

### 1.3 Published Release & Local Windows Install
- **Release Tag**: **`v0.4.10`** (`https://github.com/cuongdm75/enterprise-ai-agent/releases/tag/v0.4.10`)
- **Assets**: `Enterprise.AI.Agent_0.4.10_x64-setup.exe`, `Enterprise.AI.Agent_0.4.10_aarch64.dmg`, `Enterprise.AI.Agent_0.4.10_amd64.AppImage`, `checksums-sha256.txt`
- **Downloaded Installer**: `C:\Users\cuong\Downloads\eaa-release\Enterprise.AI.Agent_0.4.10_x64-setup.exe` (`14,629,384` bytes)
- **SHA-256 Verification**:
  - Expected (`checksums-sha256.txt`): `6683199c71763d655fe74ad5e2cb35409f7872db25f628a10ed606a8a3557159`
  - Computed (`Get-FileHash`): `6683199C71763D655FE74AD5E2CB35409F7872DB25F628A10ED606A8A3557159` (**EXACT MATCH**)
- **Pre-Install Backup**: Stopped running `enterprise-desktop` (PID `23600`) and backed up `eaa_system.db` (+ `-wal`/`-shm`), `eaa_knowledge.db` (+ `-wal`/`-shm`), `config.toml`, `tool_overrides.toml`, and `skills\.seeded_versions.json` to `C:\Users\cuong\AppData\Local\EnterpriseAIAgent\data\backups\session17-pre-install-20261226-181801`.
- **Silent Install & Launch Verification**:
  - NSIS `/S` exit code: **`0`**
  - Installed binary: `C:\Users\cuong\AppData\Local\Enterprise AI Agent\enterprise-desktop.exe` (`63,786,496` bytes, `LastWriteTime: 2026-12-26 18:15:38`, `FileVersion: 0.4.10`, `ProductVersion: 0.4.10`)
  - Uninstall registry: `DisplayName: Enterprise AI Agent`, `DisplayVersion: 0.4.10`
  - Startup stability: Window `'Enterprise AI Agent'` mounted cleanly with zero stderr/console errors (`~339 MB` working set), `web-gemini` WebView became ready in `~4.2s–4.9s` (zero ACL block), and Craft Apps auto-updater cleanly upgraded `DeckCraft 0.20.0 -> 0.21.0` and `NoteCraft 0.0.42 -> 0.0.43`.
  - Skills seeding integrity: `.seeded_versions.json` preserved (`docx: 2.3.0`, `pdf: 2.2.0`, `pptx: 2.3.0`, `xlsx: 2.3.0`); all 8 custom skills (`brand-guidelines`, `cad-equipment-takeoff-pipeline`, `canvas-design`, `doc-coauthoring`, `frontend-design`, `internal-comms`, `slack-gif-creator`, `swarm-quality-checklist`) intact; `.backups\` intact.
  - Release CLI built locally: `d:\enterprise-ai-agent\target\release\eaa.exe` and `mock-craft-mcp.exe` (`21m 39s` initial build; `7m 38s` rebuild after P1 CLI fix).

---

## 2. E2E & Full Feature Matrix

### 2.1 Group A — Web LLM (`$0`: `web/gemini-default` on installed `v0.4.10` Desktop App)

| Check | Status | Duration / Tokens | Evidence / Details |
| :--- | :---: | :--- | :--- |
| WebView2 Bridge & ACL Handshake (`gemini_web`) | **PASS** | `~4.2–4.9s` ready | `creating isolated WebView window provider="gemini_web" label="web-gemini"`, `status: "connected"`, `chatgpt_web`/`claude_web`: `disconnected`. Zero Tauri remote-origin ACL blocks. |
| **A1** Live Chat & **Transparent Model Attribution** | **PARTIAL** | `39.53s` / `in=1,195`, `out=173`, `$0.0` | **Attribution PASSED 100%**: `web/gemini-default` hit `STREAM_START_TIMEOUT` (15s) and fell back to `ollama-fallback` (`gpt-oss:120b`); assistant truthfully answered *"gpt-oss:120b trên nhà cung cấp ollama-fallback"* (NO `"GPT-4 Turbo"` hallucination!). DB `chat_logs` recorded exact `effective_provider`, `effective_model`, `requested_route`, `fallback_reason`. UI displayed amber badge `Fallback: web/gemini-default → gpt-oss:120b` ([05_webllm_chat_attribution.png](file:///D:/EAA/session17-e2e/screenshots/05_webllm_chat_attribution.png)). **Stream capture FAILED (P0)** — see Section 3. |
| **A2** Live Swarm `.docx` Creation | **FAIL** *(partial output)* | `>362s` (still executing at 6 min) / `in=61,712`, `out=3,952` | `chat_sessions` linkage **PASS** (`job_id=17170af4-3810-42ee-9e06-4b60c6e6da43` visible in sidebar `Sessions (38)`). Saved `D:\EAA\20261226-112245-swarm-a9821bfa\bao_cao_webllm_q4_2026.docx` (`6,522` B, `13` paras, **`0` tables**, `829` chars, `0` placeholders) + `validation_report.md` (`1,630` B). **Two defects found**: (1) repeated `STREAM_START_TIMEOUT` + circuit-breaker reset loop burned ~35s/turn; (2) Orchestrator omitted prompt's concrete figures when delegating to `Word Report Generator`, causing generic prose without the requested 3-row table. |

### 2.2 Group B — API LLM (Gateway Routes & Live Tool-Calling)

| Check | Status | Duration / Tokens | Evidence / Details |
| :--- | :---: | :--- | :--- |
| API Key Presence (names only, no values) | **INFO** | — | `OLLAMA_API_KEY`: **SET**; `OPENAI_API_KEY`, `GEMINI_API_KEY`, `ANTHROPIC_API_KEY`, `OPENROUTER_API_KEY`, `DEEPSEEK_API_KEY`: **UNSET**. |
| `eaa llm routes --json` (on unmodified prod `config.toml`) | **FAIL → FIXED (PASS)** | `<1s` | Originally failed with `web session transport not configured for web route 'web/gemini-default'`. Fixed in `crates/agent-runtime/src/llm.rs` (unit test + rebuilt `eaa.exe`). Re-verified exit `0` returning `ollama-primary`, `ollama-fallback`, `ollama-vision`. |
| `eaa llm ping` (live Ollama Cloud API) | **PASS** | `3,474ms` (pre-fix temp cfg) / **exit 0** (post-fix unmodified cfg) | `Model: deepseek-v4.1-flash`, `Reply: pong`. |
| Live Tool-Calling Flow (`eaa chat --llm gateway`) | **PASS** | `9.265s` / `in=23,813`, `out=2,572`, `cost_usd=0.0` | Job `06b5dcd8-21a5-487b-81f9-c42954a12abe`: `doc__markdown_to_docx` (`21ms`), `doc__ooxml_validate` (`4ms`), `doc__extract_text` (`6ms`) — all `ok`. Output `D:\EAA\session17-e2e\apillm\20261226-112033-chat-aeda30d3\bao_cao_van_hanh_q4_2026.docx` (`8,067` B, `12` XML parts, `bodyParagraphs=14`, `bodyTables=2`, `bodyChars=2,242`, **0 placeholders**, exact unit prices inside `.docx`). DB `job_steps` + `chat_logs` recorded exact `ollama-primary` / `deepseek-v4.1-flash` attribution. |
| Guided Decoding (`response_format`) & Fallback Chain | **PASS** | `0.18s` (offline HTTP E2E) | `llm-gateway --test guided_decoding_e2e` (**4/4**), `--test gateway_http_e2e` (**8/8**), `--test web_account_e2e` (**5/5**). |

### 2.3 Full System Feature Matrix (Phase 4)

| # | Subsystem | Status | Duration | Evidence / Artifact |
| :-: | :--- | :---: | ---: | :--- |
| 1 | **System 1 Pre-MCP Command Guard** | **PASS** | `9.93s` | `mcp-router` `command_guard` (**14/14**) + `agent-harness --test command_guard_e2e` (**2/2**). Confirmed all 4 required forbidden calls blocked pre-MCP (`0` dispatches, `<= 3` suggestions): `grid__write_range` `"sheet"`, `word__new_document` `template: null`, `pdf__extract_tables` on `.pdf`, `photo__execute`. |
| 2 | **Context Engineering & Sub-Agent Isolation** | **PASS** | `7.58s` | `context_engineering_e2e` (**3/3**) + `swarm_isolation_e2e` (**4/4**). Static prefix hash invariant across turns/compaction; early compaction `<= 68%` + `state_artifact.json`; Save-Early checkpoint; Swarm DAG token reduction **`71.9%`** (`6,053 -> 1,700` tokens). *(See P1 A2 finding on preserving prompt data payloads during delegation.)* |
| 3 | **0-Token QA Gate & Offline Benchmark** | **PASS** *(baseline note)* | `4.55s` + CLI | `zero_token_qa_gate_e2e` (**4/4**: rejects stub/placeholder `.docx` even at mock `95/100`, rejects `.xlsx` formula errors & empty `.pptx`/`.pdf`/`.svg`). `eaa eval-local --mode offline --suite all --json` exit `0` ([eval_local_report.json](file:///D:/EAA/session17-e2e/eval_local_report.json)): `sqlite_tool_table_count: 0`, `schema_compliance_rate: 0.7333`, `valid_subcommand_rate: 0.7333`, `first_try_tool_success: 0.4545`, `placeholder_leak_rate: 0.0769`, `avg_tokens_per_task: 1030.23`, `p95_latency_ms: 150.28`, `fallback_rate: 0.0385`, `task_pass_rate: 0.2308` (3/13 — includes 3 expected adversarial negatives `adv-01..03` plus legacy scripted fixtures calling hidden Tier-3 raw tools without `unlock_raw_craft_tools`). |
| 4 | **MCP Security & Sandboxing** | **PASS** | `9.67s` | `agent-mcp --test security_sandbox_e2e` (**3/3**: HTTP MCP rug-pull schema pin blocks dispatch, env scrubbing sandbox runner, Path Jail blocks traversal/verbatim/symlink escape) + `agent-harness --test security_taint_sandbox_e2e` (**7/7**: taint sources, SSRF guard, forced HITL even under `SystemOnly`, mail/web/pdf taint isolation). |
| 5 | **Skill-Improver Hardening** | **PASS** | `4.25s` | `skill_improver_guard_e2e` (**7/7**: blocks `>3,800` chars, duplicate sections/proposals, unknown tools, `pypdf`/`reportlab`/`pip install`; built-in skills remain `pending` even with `auto_apply`; atomic `.backups/` snapshots). Live `data\skills\.backups\` verified with 7 snapshots. |
| 6 | **Trace-to-LoRA Exporter** (on real prod `eaa_system.db`) | **PASS** | `<2s` | Dry-run & real export both exit `0`: `exported_records=3`, `skipped_failed_qa=29`, `skipped_placeholder_leak=0`, `skipped_no_tool_calls=10`, **`redactions_applied=14`**. Output: [training_export.jsonl](file:///D:/EAA/session17-e2e/export/training_export.jsonl) (`14,764` B, 3 lines). Python regex audit confirmed **0** `C:\Users\` paths, **0** `sk-`/`ghp_` tokens, **0** raw emails, **0** placeholder leaks. |
| 7a | **Desktop UI — Local Readiness Probe** | **PASS** | Live CDP | Detects `Intel(R) Core(TM) Ultra 5 225H` (14 cores), `15.4 GB` RAM (`1.2–1.4 GB` free during probe), `Intel(R) Arc(TM) 130T GPU (8GB)`, Ollama `not_installed`, llama.cpp/vLLM `not_running`, recommends **`web_llm` (`$0`)** ([07_settings_readiness_loaded.png](file:///D:/EAA/session17-e2e/screenshots/07_settings_readiness_loaded.png)). |
| 7b | **Knowledge RAG & Dual-DB Isolation** | **PASS** *(legacy schema note)* | Live CLI + `2.11s` | Isolated CLI `knowledge index` + `knowledge search` (`D:\EAA\session17-temp-data\kb-test`) returned exact hit for `energy_policy_q4_2026.md` (`exit=0`). `eval-suite --test sqlite_isolation` (**1/1**): `Storage` + `DocumentsRagStore` have **0** `"tool"` objects. Prod `eaa_knowledge.db` (`16` tables, `0` `"tool"` objects) & fresh `eaa_knowledge.db` (`16` tables, `0` `"tool"` objects). *Honest note*: `AgentRuntime::open` (both prod and fresh `eaa_system.db`) still carries `24` tables including legacy pre-Session-1 `mcp_tools` and `tool_embeddings` (Session 15 tables `mcp_schema_pins` and `security_audit_events` have 0 `"tool"` substring). |
| 7c | **Control Board / Flows / HITL & Rollback / Self-Tuning / `.eaa-opt`** | **PASS** | `25.06s` + `11.69s` | `enterprise-desktop --test desktop_state_commands` (**12/12**: HITL approval + snapshot rollback restoring file, self-tuning approve/hot-reload/revert, `.eaa-opt` export/preview/import merge/replace/undo) + `eval-suite --test session10_optimization_pack_e2e` (**1/1**). Live v0.4.10 CDP screenshots: [01_copilot_chat.png](file:///D:/EAA/session17-e2e/screenshots/01_copilot_chat.png), [02_control_board.png](file:///D:/EAA/session17-e2e/screenshots/02_control_board.png), [04_settings_readiness.png](file:///D:/EAA/session17-e2e/screenshots/04_settings_readiness.png). Live `export_optimization_pack` (`17,248` B, 192 tool rules, 40 hints) + `preview_optimization_pack` (`sha256Verified: true`, `exact_match`). |

---

## 3. Real Bugs, Regressions & Bottlenecks Discovered

| Severity | ID | Area | Observed Behavior & Root Cause | Status |
| :---: | :-: | :--- | :--- | :---: |
| **P0** | S17-01 | `web_adapters.toml` / `web_bridge.js` (`gemini_web`) | **100% of live `web/gemini-default` turns failed with `STREAM_START_TIMEOUT` (15s)**. Error trace: `[send=click; path=/app; post_paths=/_/BardChatUi/data/batchexecute,/_/BardChatUi/data/batchexecute,/g/collect,/g/collect,/log]`. No `StreamGenerate` RPC was captured after clicking send on `gemini.google.com/app`, forcing every turn to fall back to `ollama-fallback` (`gpt-oss:120b`) after ~35s. | **OPEN** (needs live WebView2 network/DOM capture on `gemini.google.com/app`) |
| **P1** | S17-02 | `agent-runtime/src/llm.rs` (`build_gateway_uncached`) | `eaa llm routes --json` and `eaa llm ping` crashed on unmodified production `config.toml` containing `web/gemini-default`: `web session transport not configured for web route 'web/gemini-default'`. | **FIXED & VERIFIED** in Session 17 (local commit; unit test + release `eaa.exe` verified exit `0` on unmodified `config.toml`) |
| **P1** | S17-03 | `llm-gateway/src/router.rs:530` + `web_transport.rs` | **Infinite circuit-breaker reset loop on WebView recovery**: Every WebView reload called `reset_route_circuit` → `r.record_success()`, clearing consecutive failure count (`reset_count=5`) and keeping `circuit_opened=false`. Under S17-01, Swarm wasted ~35s on every single turn (`>6 min` wall time). | **OPEN** |
| **P1** | S17-04 | `agent-harness/src/swarm.rs` (context isolation) | In A2 Swarm, `Orchestrator` delegated `"Tạo file bao_cao_webllm_q4_2026.docx theo mẫu yêu cầu"` without copying the prompt's explicit numeric dataset & table spec into the worker brief. `Word Report Generator` produced a placeholder-free but data-empty `.docx` (`bodyTables=0`, `829` chars of generic text). | **OPEN** |
| **P2** | S17-05 | `enterprise-desktop` `get_llm_gateway_status` | Route `web/gemini-default` reported `baseUrl: "https://ollama.com"` and `hasApiKey: true` (inherited fallback fields from `cfg.llm.base_url` / env key). | **OPEN** |
| **P2** | S17-06 | `agent-runtime/src/local_readiness.rs` | Windows WMI `AdapterRAM` 32-bit cap reports `Intel(R) Arc(TM) 130T GPU (8GB)` as `vramMb: 2047` / `vramGb: 2` (recommendation `web_llm` was still correct). | **OPEN** |
| **P2** | S17-07 | `eval-suite/src/local_benchmark.rs` & legacy suites | Scripted `bfcl-01..06`, `bfcl-08` call hidden Tier-3 raw tools without `unlock_raw_craft_tools`, lowering offline `task_pass_rate` to `0.2308` (3/13 incl. 3 adversarial negatives). | **OPEN** |
| **P2** | S17-08 | `agent-runtime` / `eaa_system.db` | Legacy `mcp_tools` and `tool_embeddings` tables are still created on `AgentRuntime::open` (fresh DB has 24 tables incl. those 2 legacy tables; `eaa_knowledge.db` has 0 `"tool"` objects). | **OPEN** (low risk) |
| **P2** | S17-09 | `apps/enterprise-desktop` / `doc__extract_text` | Legacy `SWOT_Report.docx` preview showed raw Word field instruction `TOC \o "1-3" \h \z \u`. Minor: in API LLM A1 chat summary text, unit-price prose swapped `DO`/`RON95` order (`22.500 - 21.000`), though the `.docx` itself was mathematically accurate. | **OPEN** |

---

## 4. Phase 5 Roadmap (Pragmatic Next Steps)

Prioritized for **Web LLM (`$0`) UX**, **stability on 15.4 GB RAM hardware**, and **document/Swarm output quality**:

1. **P0 — Fix `gemini_web` Live Send/Stream Interception (`S17-01`)**:
   - Inspect real `gemini.google.com/app` submission RPCs & send-button DOM in WebView2 (check whether the editor uses `Enter` vs `click`, or whether responses arrive via a renamed endpoint / `batchexecute` payload rather than `StreamGenerate`).
   - Add a live-bridge diagnostic dump (redacted URLs/status only, no cookies/content) when `STREAM_START_TIMEOUT` fires so adapter updates in `web_adapters.toml` can be verified without guessing.
2. **P1 — Half-Open Circuit Breaker & Retry Budget for WebView Recovery (`S17-03`)**:
   - Do **not** call `record_success()` unconditionally on WebView page-load `ready`! Transition circuit breaker to **half-open** (reset only after a real first-token response arrives). Cap automatic session recovery per job so broken Web LLM routes fail over in `<15s` instead of burning `35s × N` turns.
3. **P1 — Preserve Explicit Data/Tables in Swarm Worker Briefs (`S17-04`)**:
   - Update `build_isolated_worker_prompt` / Orchestrator delegation contract so numeric tables, target filenames, required metrics, and user-provided facts are passed verbatim (as a compact `<required_facts>` block) while still stripping raw dumps/blobs (`~70%` token savings preserved).
   - Add a lightweight QA check comparing prompt-provided numeric literals against extracted `.docx`/`.xlsx` text so data-empty reports like A2 (`0` tables, `0` numbers) fail the 0-token QA gate before approval.
4. **P2 — Polish Web Route Status, Arc VRAM Reporting & Memory Headroom (`S17-05`, `S17-06`)**:
   - Emit `baseUrl: null` / `hasApiKey: false` (or `authKind: "web_session"`) for `WebAccount` routes in `get_llm_gateway_status`.
   - Prefer DXGI / registry `HardwareInformation.qwMemorySize` (64-bit) over 32-bit WMI `AdapterRAM` on Windows.
   - Monitor free RAM (`1.2–1.4 GB` free during probe with Craft/WebView2 open); add lazy WebView unloading for idle disconnected web tabs to keep footprint tight on 15.4 GB laptops.
5. **P2 — Align Offline Benchmark Fixtures & Clean Legacy Tables (`S17-07`, `S17-08`)**:
   - Update `eval-suite/src/local_benchmark.rs` scripted fixtures to use atomic `doc__*` tools or `unlock_raw_craft_tools`, and split adversarial negative tasks (`adv-01..03`) into a separate expected-reject pass metric.
   - Plan a safe deprecation pass for legacy `mcp_tools`/`tool_embeddings` table creation in `AgentRuntime::open` once confirmed unused across all desktop flows.
6. **Release Follow-Up**: Ship `v0.4.11` after P0 `S17-01` + P1 `S17-03`/`S17-04` fixes land (which will also ship the Session 17 P1 CLI fix `S17-02` to cross-platform installers).
