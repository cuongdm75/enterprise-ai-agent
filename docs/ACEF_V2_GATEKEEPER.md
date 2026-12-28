# ACEF v2.0 Gatekeeper for Enterprise AI Agent (EAA)

ACEF v2.0 is EAA's automated, secretless, two-stage PR and merge gatekeeper. It prevents recurring historical regressions and enforces EAA's internal architectural, IPC, security, and artifact-quality contracts before any change lands on `main`.

---

## 1. Two-Stage Gate Architecture

Configured in `.github/workflows/acef-eval.yml` (runs on `pull_request` and `push` to `main`, strictly secretless with `OLLAMA_API_KEY=""`):

1. **Stage 1 — EAA Architectural & Regression Contract Gate (`eaa-contract-gate`)**
   - `node --test apps/enterprise-desktop/src-tauri/assets/web_bridge.test.mjs`: WebLLM bridge stream/timeout/stop-label regression suite.
   - `cargo test -p eval-suite --test acef_contract_gate`: Fast static + cross-platform contract suite enforcing workspace DAG isolation, Tauri v2 remote-origin ACLs, Frontend↔Backend IPC command parity, min-window parity, Swarm `scope_job_id` propagation, Flow `tainted_input` parity, `SKILL.md` hygiene, and Windows path parsing on Linux CI.
   - `cargo test -p eval-suite --test sqlite_isolation --test golden_evals --test atomic_facade_evals --test domain_partition_benchmarks --test offline_tool_calling_benchmark`: SQLite isolation, golden offline harness flows, and routing/tool-calling benchmarks.
   - `cargo test -p agent-harness --test core_deliverable_gate_e2e --test evaluator_rubric_e2e` and `cargo test -p agent-mcp --test security_sandbox_e2e`: 0-token deliverable QA gate, deterministic pre-eval hard-reject gate, and OS/env sandbox boundaries.

2. **Stage 2 — ACEF v2.0 Live Offline Capability Gate (`acef-eval-gate`)**
   - Builds `eaa` (`agent-cli`) and `mock-craft-mcp` from the PR checkout.
   - Runs `eaa eval-local --mode offline --acef-out .acef-live-runs --artifacts-out .acef-live-artifacts` to emit live, non-synthetic `AgentEvalSubmission` JSON + real workspace files on disk.
   - Verifies standalone `cuongdm75/acef-eval` SHA-256 rubric & 40-task suite checksums (`acef-eval checksums --verify` and `acef-eval validate`).
   - Executes a **single-pass** `acef-eval score` enforcing:
     - `--strict --reject-synthetic --require-tokens-reported --runtime offline-deterministic`
     - `--artifacts-dir ../.acef-live-artifacts` (on-disk OOXML/CSV/SVG/SRT/placeholder/formula-error verification)
     - `--max-critical-fails 0` and pillar minimums (`P1 >= 70`, `P2 >= 75`, `P3 >= 70`, `P4 >= 70`)
     - Optional `--baseline ../eval-baselines/main.json --fail-on-regression --noise-margin 3.0 --max-token-increase-pct 30`
     - Single-pass multi-format export (`--also-json`, `--also-junit`, `--also-sarif`) from the exact verified score pass.

---

## 2. The 11 Historical EAA Failure Classes Gated by ACEF v2.0

| # | Failure Class | Root Cause / Historical Pattern | Automated Gatekeeper Enforcement |
|---|---|---|---|
| 1 | **Cross-Platform Path & OS Parsing Drift** | `Path::file_stem()` / `is_absolute()` on Windows paths (`C:\...`) under Linux CI; `.exe` discovery; `\\?\` & `C:rel` escapes (`1537952`, `a12b894`, `676438e`). | `acef_contract_gate::cross_platform_windows_path_parsing_invariants` + `security_sandbox_e2e`. |
| 2 | **Tauri v2 Remote-Origin ACL & Hidden WebView Lifecycle** | Remote origins silently drop `invoke()` without a matching `InlinedPlugin` in `build.rs` + `capabilities/*.json`; hidden WebViews blocked app exit (`9fb9e3e`, `8d09fb9`, `676438e`). | `acef_contract_gate::tauri_v2_remote_origin_acl_and_inlined_plugin_contract`. |
| 3 | **Security Boundary Regressions** | Blocklist env scrubbing, unjailed native paths, taint HITL bypass, missing SHA-256 download checks, `tainted_input` drift (`364882a`, `676438e`, `faaa613`, `3d7a4cb`). | `security_sandbox_e2e`, `acef_contract_gate::flow_tainted_input_parity_and_skill_hygiene`, ACEF P3 >= 70 & critical-fail = 0. |
| 4 | **False Completions, Stubs & Inflated Evaluator Scores** | `doc__ooxml_validate` only checked ZIP syntax; LLM Evaluator approved 0-file / `[TBD]` / `chưa có dữ liệu` stubs or table-trapped chapters (`cafd463`, `2d62f10`, `S17-04`). | `core_deliverable_gate_e2e`, `evaluator_rubric_e2e`, ACEF on-disk `artifact_verifier` (OOXML, Excel `#REF!`/`#DIV/0!`, placeholders). |
| 5 | **Craft MCP Schema / Subcommand / CLI Flag Hallucinations** | Hallucinated tool args, stdin `-` sent to temp-file-only CLIs, unsupported CLI flags (`d4af25e`, `3d7a4cb`). | `offline_tool_calling_benchmark`, `atomic_facade_evals`, ACEF `PreMcpCommandGuard` checks. |
| 6 | **Context Explosion & Eval Fixture Drift** | Unbounded `*_list_commands` dumps (up to 141 KB); stale `eval-suite` fixtures when routing/meta-tools evolved (`faaa613`, `32aee67`). | `golden_evals`, `domain_partition_benchmarks`, `offline_tool_calling_benchmark` on every PR. |
| 7 | **WebLLM Bridge Streaming, Circuit Breaker & Model Attribution** | 60s GET rotation timeouts, VI stop label miss, half-open breaker reset on reload, NULL `chat_logs` attribution (`72b6a69`, `572e065`, `7e5ba89`, `bea612d`, `83b9d29`). | `web_bridge.test.mjs`, `acef_contract_gate::swarm_spawned_workers_are_scoped_with_job_id`, `session7_llm_gateway_e2e`. |
| 8 | **Dual-DB Isolation & KB Embedder Consistency** | Risk of MCP tool tables leaking into `eaa_system.db` / `eaa_knowledge.db`, or CRUD/repair embedder mismatch (`3d7a4cb`, `32aee67`). | `sqlite_isolation` (zero `"tool"` objects in SQLite) + `agent-knowledge --test crud_and_search`. |
| 9 | **Skill-Improver Self-Corruption & Seeding Drift** | Duplicate `## Checklist` appends (4x), body bloat, Python `pypdf`/`reportlab` leak into `pdf/SKILL.md` (`70336f7`, `a23efd6`). | `acef_contract_gate::flow_tainted_input_parity_and_skill_hygiene` + `skill_improver_guard_e2e`. |
| 10 | **Desktop UI Layout, Settings State & DTO/IPC Parity** | Missing `invoke()` handlers, min-window drift (`1024x680`), `circuitOpen` DTO drift, 32-bit WMI VRAM cap (`83b9d29`, `0989e3d`, `5190000`). | `acef_contract_gate::{frontend_backend_tauri_ipc_command_parity, desktop_min_window_size_parity_between_conf_and_rust}`. |
| 11 | **Workspace Hygiene & Secretless CI** | `.unwrap()`/`.expect()` in prod code, ambient `OLLAMA_API_KEY` breaking offline tests, PII/secret leakage in traces/exports. | `OLLAMA_API_KEY=""` in CI, ACEF secrets/PII output scanner, zero-unwrap prod review policy. |

---

## 3. Internal Contract & Boundary Matrix

| Boundary / Interface | Canonical Files | Invariants Enforced |
|---|---|---|
| **Workspace Crate DAG** | `Cargo.toml`, `crates/*/Cargo.toml` | Zero `tauri*` dependencies in any non-desktop crate (`crates/*`). Desktop bridges inject via traits (`WebSessionTransport`, `HiddenBrowserBackend`). |
| **Desktop IPC & Window Lifecycle** | `apps/enterprise-desktop/src/api.ts`, `src-tauri/src/lib.rs`, `src-tauri/tauri.conf.json` | 100% of `invoke()` calls in `api.ts` exist in `tauri::generate_handler![]`; `minWidth`/`minHeight` (`1024x680`) match `MAIN_WINDOW_MIN_*`; secondary WebViews destroyed on `CloseRequested`. |
| **Tauri v2 Remote-Origin ACL** | `src-tauri/capabilities/{default,web-providers,research-browser}.json`, `src-tauri/build.rs` | `research-browser.json` grants ONLY `research-bridge:default`; `web-providers.json` restricts hosts to ChatGPT/Claude/Gemini and grants only `core:default` + `web-bridge:default`; every remote plugin maps to an `InlinedPlugin` in `build.rs`. |
| **MCP Pool, PathJail & Sandbox** | `crates/agent-mcp/src/{lib,path_jail,schema_pinning,sandbox,http}.rs` | `<server>__<tool>` naming; `16 MiB` frame cap; `BASELINE_ENV_ALLOWLIST` env scrubbing; SHA-256 schema pinning; blocks `\\?\`, `C:rel`, symlinks, Docker `--mount` CSV injection. |
| **Swarm Scoping & Attribution** | `crates/llm-gateway/src/router.rs`, `crates/agent-harness/src/swarm.rs`, `crates/agent-runtime/src/runtime.rs` | Every spawned worker task wraps with `llm_gateway::scope_job_id(...)`; `apply_model_attribution_to_job` backfills both `job_steps` and all matching `chat_sessions`/`chat_logs`. |
| **Dual SQLite Isolation** | `crates/agent-storage/src/lib.rs`, `crates/eval-suite/tests/sqlite_isolation.rs` | `eaa_system.db` (WAL, `foreign_keys=ON`, `busy_timeout=5000`) isolated from `eaa_knowledge.db`; zero MCP tool-index tables in SQLite (`tools_index.bin` stays binary/external). |
| **Deliverable & Pre-Eval Gate** | `crates/agent-harness/src/{deliverable_gate,evaluator}.rs` | Promised Office/PDF/CAD/SVG deliverables must exist non-empty on disk and pass `verify_files`; `EvaluationEvidencePacket::has_hard_reject_defect()` blocks LLM approval on stubs/corrupt files. |

---

## 4. Local Pre-Push Commands

Run these before pushing a PR to catch contract or capability regressions locally (PowerShell):

```powershell
$env:OLLAMA_API_KEY = ""

# 1. Fast architectural & regression contract gate
cargo test -p eval-suite --test acef_contract_gate

# 2. Core offline EAA regression & security gates
cargo build -p mock-craft-mcp
cargo test -p eval-suite --test sqlite_isolation --test golden_evals --test atomic_facade_evals --test domain_partition_benchmarks --test offline_tool_calling_benchmark
cargo test -p agent-harness --test core_deliverable_gate_e2e --test evaluator_rubric_e2e
cargo test -p agent-mcp --test security_sandbox_e2e
node --test apps/enterprise-desktop/src-tauri/assets/web_bridge.test.mjs

# 3. Live offline ACEF export + standalone scorer (if d:\acef-eval is checked out locally)
cargo build -p agent-cli
.\target\debug\eaa.exe eval-local --mode offline --acef-out .acef-live-runs --artifacts-out .acef-live-artifacts
```
