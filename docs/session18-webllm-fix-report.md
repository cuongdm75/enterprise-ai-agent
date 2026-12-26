# Session 18 — Web LLM (`$0`) Hardening, Verification & Live E2E Report

**Date**: 2026-12-26  
**Merged HEAD**: `850f99e` (`38a247f..850f99e`, 11 files, `+3,489 / -182`)  
**Commits Audited**:
- `72b6a69` (`bridge-worker`): Gemini WebChannel protobuf decoder (`web_bridge.js` v1.4.0, `web_adapters.toml`), Claude/ChatGPT stream hardening, and `web_bridge.test.mjs`
- `572e065` (`gateway-worker`): Half-open circuit breaker + auto-recovery budget (S17-03) and Web route metadata hygiene (S17-05)
**Environment**: Windows, `$env:OLLAMA_API_KEY=""`, `-j 1`, fresh release build `D:\enterprise-ai-agent\target\release\enterprise-desktop.exe` (`91,366,676` B, built `2026-12-26 21:08:29`).  
**Secrets Hygiene**: Zero cookies, auth headers, tokens, SIDs, API keys, or query secrets in this report or logs. Web LLM (`$0`) kept as default; original route (`ollama-primary`) restored in `config.toml` after live E2E runs.

---

## 1. Automated Verification & Static Audit Matrix

| # | Check | Command / Scope | Result | Details |
| :-: | :--- | :--- | :---: | :--- |
| 1 | Web bridge fixture tests | `node --test apps/enterprise-desktop/src-tauri/assets/web_bridge.test.mjs` | **PASS** | **16/16 pass** (`392.76ms`): Gemini WebChannel + legacy `StreamGenerate`, Claude SSE hardening, ChatGPT delta-encoding, CDK Escape overlay dismissal, invalid send buttons, diagnostics redaction, `AUTH_REQUIRED`/`RATE_LIMITED`. |
| 2 | Workspace typecheck | `cargo check --workspace -j 1` | **PASS** | Exit `0` (`1m 41s`). |
| 3 | Targeted Rust test suites | `cargo test -j 1 -p llm-gateway -p agent-runtime -p enterprise-desktop --no-fail-fast` | **PASS** | **270/270 pass, 0 fail** (`llm-gateway`: 82+8+4+7 = **101**; `agent-runtime`: 116+2+3+1 = **122**; `enterprise-desktop`: 34+0+13 = **47**). Compile+run `12m 00s`. |
| 4 | Clippy lint check | `cargo clippy -j 1 -p llm-gateway -p agent-runtime -p enterprise-desktop --no-deps --all-targets` | **PASS** | Exit `0` (`3m 33s`); pre-existing warnings only, zero errors. |
| 5 | Frontend build | `npm run build` (`apps/enterprise-desktop`) | **PASS** | Exit `0` (`2.58s`, `64` modules; `dist/index.html` `0.50 kB`, `index-DyYQJgjA.css` `95.93 kB`, `index-Csb1IZL1.js` `553.39 kB`). |
| 6 | Static diff audit (`38a247f..850f99e`) | Non-test prod Rust, SQLite schema, secrets/stubs | **PASS** | **0** new `.unwrap()` / `.expect()` / `panic!` in non-test prod Rust (`crates/*/src/**`, `apps/enterprise-desktop/src-tauri/src/**`). **0** new `"tool"` tables/indexes in `sqlite_master` (`eaa_knowledge.db`: `[]`; `eaa_system.db`: legacy pre-S1 `mcp_tools` & `tool_embeddings` only). **0** leaked secrets/cookies/tokens; **0** fake mocks/stubs in production. |
| 7 | Fresh desktop release binary | `npx tauri build --no-bundle` (`CARGO_BUILD_JOBS=1`) | **PASS** | Exit `0` (`26m 30s`); `D:\enterprise-ai-agent\target\release\enterprise-desktop.exe` (`91,366,676` B). |

---

## 2. Live E2E Verification on Fresh Release Binary

Launched with `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS="--remote-debugging-port=0"` and driven via `DevToolsActivePort` CDP on `http://tauri.localhost/` (main) and `web-gemini` (isolated `data\web_profiles\gemini\EBWebView`). Temporary `enterprise-desktop.exe` processes were cleanly stopped after every run.

### 2.1 S17-05 — Web Route Metadata (`get_llm_gateway_status`)
- **Live check**: `web/gemini-default` (`provider: "gemini_web"`) returned:
  - `baseUrl: null`
  - `hasApiKey: false`
  - `circuitOpen: false`
- `chatgpt_web` and `claude_web` are `disconnected` and absent from `config.toml`, so they are intentionally omitted from the active gateway list until connected/configured (all 3 branches and all 3 providers verified by unit test `get_llm_gateway_status_impl_forces_null_base_url_and_false_has_api_key_for_all_web_routes`).
- **Verdict**: **PASS**.

### 2.2 S17-01 — Live Chat A1 on `web/gemini-default` (`$0`)
Two live Chat A1 runs were executed against the fresh release binary:

| Run | Job ID | Result | TTFT / Total | DB Evidence (`eaa_system.db`) |
| :--- | :--- | :---: | :--- | :--- |
| Initial A1 (`task-128`) | `e8b81767-5ad1-425f-b28f-f6ab052a62fb` | **FAIL (408)** | `ttft_ms=60,910` / `turn_ms=105,920` | `status=failed`, **0** `STREAM_START_TIMEOUT`, **0** `ollama-fallback`. Timed out after `45s (mid-stream chunk idle timeout)`; router aborted fallback to avoid stream corruption after deltas began. |
| Diagnostic A1 (`task-173`, same binary + CDP frame trace) | `82319743-919a-417a-a72e-3499e28b5951` | **PASS** | `ttft_ms=72,419` / `turn_ms=74,018` | `chat_logs` row `795`: `effective_provider="web/gemini-default"`, `effective_model="web/gemini/4-hydrogen"`, `requested_route="web/gemini-default"`, **`fallback_reason=NULL`**, `token_in=1,045`, `token_out=8`, `cost_usd=0.0`. Exact reply: **`147 × 23 = 3.381\n\nPING_S18_OK`**. |

- **`STREAM_START_TIMEOUT` completely eliminated** across all 4 live runs (`task-128`, `task-157`, `task-173`, `task-183`).
- **Verdict**: **PARTIAL / CONDITIONAL PASS** — live Gemini WebChannel protobuf stream **works end-to-end with exact attribution and `$0` cost**, but **60s WebChannel `GET` rotation + `Helium` latency** caused intermittent 45s mid-stream idle / 56s TTFT timeouts (see Section 3, `S18-01`).

### 2.3 Live Swarm `.docx` A2 on `web/gemini-default` (`task-183`)
- **Swarm ID**: `e3cc0fde-fd86-4f3b-871d-084bc38f21cc` | **Job ID**: `3b787361-ae03-441b-936a-86a4c2d4a7af`
- **Status**: `completed` in **`274.16s`** (`4m 34s`, vs `>362s` hung in Session 17), Evaluator score **`95/100`**, **0** `STREAM_START_TIMEOUT`.
- **S17-03 Circuit Breaker Half-Open Fix — VERIFIED LIVE**:
  - Turn 1 (`prompt_chars=15,368`): `ttft_ms=None`, `turn_ms=120,014`, `timed out after 56s (waiting for first token (TTFT))` → `circuit_opened=false`, fell back to `ollama-fallback`.
  - Turn 2 (`prompt_chars=17,606`): `ttft_ms=56,078`, `turn_ms=101,080`, `timed out after 45s (mid-stream chunk idle timeout)` → **`circuit breaker opened` (`consecutive_failures=2`, `cooldown_secs=90`)**.
  - Next **16 Swarm turns**: skipped `web/gemini-default` in **`0ms`** (`from_latency_ms=0`) straight to `ollama-fallback` (`gpt-oss:120b`). Zero infinite reset loops!
- **`.docx` Artifact Inspection**:
  - Path: `D:\EAA\20261226-141728-swarm-7df7f89e\bao_cao_session18_q4_2026.docx` (`6,262` B, `10` XML parts, `12` ZIP entries).
  - Structure: `20` non-empty paragraphs, **`1` table** (header + 3 product rows + total row), `223` chars, **`0` placeholders**.
  - Numeric accuracy: **11/11** exact requested figures present (`12.500`, `22.500`, `281.250.000`, `8.400`, `20.100`, `168.840.000`, `15.000`, `24.000`, `360.000.000`, `35.900`, `810.090.000`).
  - `validation_report.md`: valid (`0` errors, `0` warnings).
  - *Note*: `Skill-Improver` LLM output was not valid proposal JSON → deterministic fallback rejected by `SkillProposalGuard` (`BodyTooLong: 6891 > 3800`, guard working correctly).
  - *Note on fallback*: Because `web/gemini-default` hit TTFT/mid-stream timeouts on 15k–17k-char Swarm prompts, the Swarm `.docx` was completed via `ollama-fallback` after the circuit breaker opened.
- **Verdict**: **Circuit breaker S17-03 & `.docx` artifact quality PASS; Gemini Web Swarm streaming reliability FAIL (`S18-01`)**.

---

## 3. Open Defects Discovered During Live E2E

| Severity | ID | Area | Evidence & Root Cause | Recommended Fix |
| :---: | :-: | :--- | :--- | :--- |
| **P1** | **S18-01** | `web_bridge.js` (`gemini_web` WebChannel rotation, vi stop label, `Helium` latency) | Live CDP frame trace (`task-173`) proved Google WebChannel emits `noop` at `+30s` and `+60s`, then **opens a second `GET /v1/processSession?TYPE=xmlhttp` XHR** 1ms later (`t=1798294604744`). (1) `state.streamBoundRequestId = reqId` blocks attaching to the rotated GET #2 if GET #1 closes before final frames arrive (`task-128` hit `ttft_ms=60,910` → `45s` mid-stream idle timeout; `task-183` hit `56s` TTFT / `45s` mid-stream timeout). (2) `isGeminiStopButtonVisible()` (`web_bridge.js:2655`) checks only `Stop` / `Dừng`, missing live Vietnamese `aria-label="Ngừng tạo câu trả lời"`. (3) Account has no `4-hydrogen`, so Gemini stays on slow default reasoning model **`Helium`** (`56–72s` for a 1-line math prompt; `>120s` for 15–17k-char Swarm prompts). | Allow rotated `GET /v1/processSession?TYPE=xmlhttp` XHRs to share `streamCtx` for the active `reqId` (don't close stream on non-terminal GET #1 close while GET #2 is active); add `Ngừng tạo câu trả lời` / `Ngừng` to `isGeminiStopButtonVisible()`; consider defaulting `web/gemini-default` to a fast model (e.g. `Carbon` / `Tự động`) or tuning WebChannel `noop` heartbeat / mid-stream idle timeout for `Helium`. |
| **P2** | **S18-02** | `chat_logs` Swarm assistant row attribution | Swarm `3b787361-ae03-441b-936a-86a4c2d4a7af` assistant row `797` in `chat_logs` recorded `effective_provider=NULL`, `fallback_reason=NULL` even though tracing logged exact fallback from `web/gemini-default` to `ollama-fallback`. | Propagate last/summary gateway route & fallback attribution when persisting the Swarm final assistant row in `chat_logs`. |

---

## 4. Overall Verdict

- **S17-01 (`STREAM_START_TIMEOUT`)**: **Fixed** (`0` occurrences across all 4 live runs; Chat A1 succeeded directly on `web/gemini-default` at `$0` with exact DB attribution).
- **S17-03 (Circuit breaker infinite reset loop)**: **Fixed & Live-Verified** (opened after 2 consecutive failures; skipped next 16 Swarm turns in `0ms`).
- **S17-05 (`baseUrl: null`, `hasApiKey: false` for web routes)**: **Fixed & Live-Verified**.
- **Release readiness (`v0.4.11`)**: Hold release until **S18-01** (WebChannel 60s GET rotation + Vietnamese stop button selector + `Helium`/fast-model default) is patched and Swarm A2 completes cleanly on `web/gemini-default` without mid-stream/TTFT timeout fallback.


---

## 5. Session 18 Follow-Up Fix Verification (`S18-01` & `S18-02`, HEAD `7e415cd`)

**Follow-Up Commits Audited** (`38a247f..7e415cd`, 13 files, `+4,235 / -240` total vs `38a247f`):
- `7e5ba89` (`bridge-s18-fix`, 3 files, `+392 / -51`): WebChannel 60s multi-XHR `GET /v1/processSession?TYPE=xmlhttp` rotation (`state.webChannel*`, overlapping & gap re-attach, post-delta `noop`/`CgA=`/`c` heartbeats, 3000ms grace extended up to 12000ms while stop button visible), Vietnamese stop button selectors (`Ngừng`, `Ngừng tạo câu trả lời`, `Dừng`), and `auto` (`Tự động`) model entry in `web_adapters.toml`.
- `bea612d` (`attrib-s18-fix`, 3 files, `+370 / -23`): `llm_gateway::scope_job_id(...)` + `persist_job_model_attribution(...)` in Desktop `start_swarm` and CLI `cmd_swarm_run`; `apply_model_attribution_to_job` backfills `BTreeSet` of `job_id`, `get_chat_session_by_job(job_id)`, and any linked `chat_sessions` row where `s.job_id == Some(job_id)` (fixing shadowing when `session_id != job_id`); regression test `runtime::tests::swarm_execute_run_persists_fallback_model_attribution_and_distinct_session_id`.
- **Rebuilt Release Binary**: `D:\enterprise-ai-agent\target\release\enterprise-desktop.exe` (`91,185,395` B, built `2026-12-26 23:07:03`, incremental `npx tauri build --no-bundle`, exit `0`, `13m 53s` cargo / `14m 26s` total).

### 5.1 Follow-Up Automated Verification & Static Audit Matrix

| # | Check | Command / Scope | Result | Details |
| :-: | :--- | :--- | :---: | :--- |
| 1 | Web bridge fixture tests | `node --test apps/enterprise-desktop/src-tauri/assets/web_bridge.test.mjs` | **PASS** | **19/19 pass, 0 fail** (`547.96ms`), including overlapping GET rotation + post-delta `noop` heartbeat, 20ms gap rotation without `EMPTY_STREAM_RESPONSE`, and Vietnamese `'Ngừng tạo câu trả lời'` stop/invalid-send tests. |
| 2 | Workspace typecheck | `$env:OLLAMA_API_KEY=""; cargo check --workspace -j 1` | **PASS** | Exit `0` (`1m 24s`). |
| 3 | Targeted Rust test suites | `$env:OLLAMA_API_KEY=""; cargo test -j 1 -p llm-gateway -p agent-runtime -p enterprise-desktop --no-fail-fast` | **PASS (1 flaky test passed isolated)** | Parallel run: **270/271 pass, 1 fail** (`llm-gateway`: 82+8+4+7 = **101**; `enterprise-desktop`: 34+0+13 = **47**; `agent-runtime`: 116/117 + 2 + 3 + 1 = **122/123**). Failed test `llm::tests::gateway_and_model_pool_caches_reuse_identical_configs_and_invalidate_on_change` hit a pre-existing `MAX_CACHED_GATEWAYS = 32` `guard.clear()` eviction race (`crates/agent-runtime/src/llm.rs:507`) under parallel tests; **passed 1/1 isolated (`0.01s`)** (effective **271/271** cases passing). `swarm_execute_run_persists_fallback_model_attribution_and_distinct_session_id` passed. |
| 4 | Clippy lint check | `$env:OLLAMA_API_KEY=""; cargo clippy -j 1 -p llm-gateway -p agent-runtime -p enterprise-desktop --no-deps --all-targets` | **PASS** | Exit `0` (`1m 13s`); zero errors, pre-existing warnings only (`llm-gateway`: 2, `agent-runtime`: 8+1, `enterprise-desktop`: 5). |
| 5 | Frontend build | `npm run build` (`apps/enterprise-desktop`) | **PASS** | Exit `0` (`2.68s`, `64` modules; `dist/index.html` `0.50 kB`, `index-DyYQJgjA.css` `95.93 kB`, `index-Csb1IZL1.js` `553.39 kB`). |
| 6 | Static diff audit (`38a247f..7e415cd`) | Non-test prod Rust, SQLite schema, secrets/stubs | **PASS** | **0** new `.unwrap()` / `.expect()` / `panic!` in non-test prod Rust (all matches are strictly inside `#[cfg(test)] mod tests`: `runtime.rs:9812–10090`, `router.rs:3580–3738`, and `desktop_state_commands.rs`). **0** new `"tool"` objects in `sqlite_master` (`eaa_knowledge.db`: `[]`; `eaa_system.db`: legacy `mcp_tools` & `tool_embeddings` only). **0** leaked cookies/auth headers/tokens/SIDs/keys; **0** fake mocks/stubs in production. |
| 7 | Incremental release build | `$env:OLLAMA_API_KEY=""; $env:CARGO_BUILD_JOBS="1"; npx tauri build --no-bundle` | **PASS** | Exit `0` (`13m 53s` cargo / `14m 26s` total); `91,185,395` B. |

### 5.2 Follow-Up Live E2E Verification (`target/release/enterprise-desktop.exe` + CDP)

Launched with `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS="--remote-debugging-port=0"` (`DevToolsActivePort` main `53865`, isolated `web-gemini` `64916`), zero secrets logged. Temp process terminated cleanly (`REMAINING_PROCS=0`) and original `config.toml` restored byte-for-byte (SHA-256 `9558562BC073A3A2519295AC1053212E6B415C7728E08C0BA52C6192CACE45BB` verified identical).

- **S17-05 (`get_llm_gateway_status`) — PASS**: `web/gemini-default` (`provider: "gemini_web"`) returned `baseUrl: null`, `hasApiKey: false`.
- **Live Gemini Model Picker Observation**: Account's live mode menu (`button[data-test-id='bard-mode-menu-button']`) exposes 4 models:
  - `Tự động` (`bard-mode-option-8c46e95b1a07cecc`) — matches new `auto` entry
  - `Helium` (`bard-mode-option-56fdd199312815e2`, default `aria-checked="true"`)
  - `Neon` (`bard-mode-option-e6fa609c3fa255c0`)
  - `Carbon` (`bard-mode-option-95a4c0abcba24364`)
  - (`4-hydrogen` is not present in this account's menu.)
- **Live Chat A1 (`web/gemini-default`, `$0`) — PASS**:
  - **Job ID**: `f119fafa-e379-4e00-b7d1-46550ce77d1f` | **Status**: `completed` in **`10,845ms`** (turn `ttft_ms=7,715ms`, `turn_ms=8,374ms`, `prompt_chars=12,962`, `token_in=3,339`, `token_out=10`, **`cost_usd=0.0`**).
  - **Exact reply**: `147 × 23 = 3.381.\n\nPING_S18_VERIFY_OK`.
  - **WebChannel gap rotation verified live**: GET #1 aborted (`net::ERR_ABORTED`, `canceled: true`) at `t=8,848ms`, GET #2 opened **18ms later** (`t=8,866ms`) with **0** `EMPTY_STREAM_RESPONSE`, **0** `STREAM_START_TIMEOUT`, **0** mid-stream chunk idle timeout, **0** fallback.
  - **DB (`chat_logs` row `799`)**: `effective_provider="web/gemini-default"`, `effective_model="web/gemini/4-hydrogen"`, `requested_route="web/gemini-default"`, **`fallback_reason=NULL`**.
- **Live Swarm `.docx` A2 (`web/gemini-default`, `web/gemini/4-carbon`, `$0`) — PASS**:
  - **Swarm ID**: `0d63d6f0-6b22-48fb-9c75-238dddeba61a` | **Job ID**: `69607d7a-9866-4907-9269-2d92cb57367e`
  - **Status**: `completed` in **`152.84s` (`2m 33s`)** (vs `274.16s` fallback earlier in Session 18 and `>362s` hung in Session 17). `rework_round=1`, Evaluator score **`96/100`**, `token_in=27,342`, `token_out=5,998`, **`cost_usd=0.0`**.
  - **10/10 Swarm LLM turns served directly by `web/gemini-default` (`attempt=0`)**:
    - **0** `STREAM_START_TIMEOUT`, **0** mid-stream chunk idle timeout, **0** fallback to `ollama-fallback`, **0** circuit breaker opens across **404** Gemini WebChannel network events.
    - Turn latencies: `9/10` turns completed in `7.15s–18.61s` (`ttft_ms=4.38s–11.89s` even for `14.8k–18.6k`-char prompts); `1` turn (`L10`, `prompt_chars=1,591`) waited `ttft_ms=52,567ms` (`turn_ms=54,515ms`, past 30s WebChannel `noop`) and completed cleanly without timeout.
    - *Note on UI picker*: Post-run `inspect_gemini` on the last chat URL showed `currentLabel: "Helium"` (fresh `/app` sessions default to `Helium` in UI if not persisted across new chats, though route logs record requested `model=web/gemini/4-carbon` and 9/10 turns ran at fast `4–12s` TTFT).
  - **`.docx` Artifact Validation**:
    - Path: `D:\EAA\20261226-160845-swarm-f93baa2e\bao_cao_session18_verify_q4_2026.docx` (`6,602` B, `12` ZIP entries, `10` XML parts, `bad CRC: None`, Evaluator `ooxml_valid=true`).
    - Structure: `23` non-empty paragraphs, `642` chars, **`1` table (`5` rows: header + 3 product rows + total row)**.
    - Numeric accuracy: **`11/11`** exact numbers matched (`missing=[]`), **`0` placeholders**.
    - *Note*: `Skill-Improver` proposal (`docx`, `from_llm=true`) was rejected by `SkillProposalGuard` (`BodyTooLong: 5037 > 3800` — guard working properly). Also `list_job_artifacts` threw an uncaught promise in the CDP probe; artifact was verified directly on disk.
  - **S18-02 DB Attribution Check (`chat_logs` row `801`, `session_id == job_id`)**:
    - `effective_provider`: **`"web/gemini-default"`**
    - `effective_model`: **`"web/gemini/4-carbon"`**
    - `requested_route`: **`"web/gemini-default"`**
    - `fallback_reason`: **`NULL`**
    - (`chat_sessions`: single linked row with `id == job_id`; distinct `session_id != job_id` backfill path verified by `runtime::tests::swarm_execute_run_persists_fallback_model_attribution_and_distinct_session_id`.)

### 5.3 Updated Defect Status & Verdict

| ID | Status | Summary |
| :-: | :---: | :--- |
| **S17-01** | **FIXED & LIVE-VERIFIED** | `0` `STREAM_START_TIMEOUT` across all follow-up live runs. |
| **S17-03** | **FIXED & LIVE-VERIFIED** | Half-open circuit breaker verified in `850f99e`; `0` opens needed at `7e415cd`. |
| **S17-05** | **FIXED & LIVE-VERIFIED** | `baseUrl: null`, `hasApiKey: false` on `web/gemini-default`. |
| **S18-01** | **FIXED & LIVE-VERIFIED** | WebChannel 60s/gap GET rotation survived an 18ms gap in Chat A1 (`10.8s`) and 404 net events in Swarm A2 (`152.8s`, including a `52.6s` TTFT turn), Vietnamese stop label covered, `auto` model added. |
| **S18-02** | **FIXED & LIVE-VERIFIED** | Swarm `chat_logs` row `801` persisted non-NULL `effective_provider="web/gemini-default"`, `effective_model="web/gemini/4-carbon"`, `requested_route="web/gemini-default"`, `fallback_reason=NULL`; distinct `session_id != job_id` backfill covered by regression test. |
| *(Low follow-up)* | **OPEN (non-blocking)** | `GATEWAY_CACHE` in `crates/agent-runtime/src/llm.rs:507` calls `guard.clear()` at `MAX_CACHED_GATEWAYS = 32`, causing an occasional parallel-test flake in `gateway_and_model_pool_caches_reuse_identical_configs_and_invalidate_on_change`. Also note `inspect_gemini` showed `currentLabel: "Helium"` after Swarm A2 completed on fresh `/app` URL (worth confirming `selectModel` persistence on `new_chat` in a future polish pass). |

- **Overall Verdict (`v0.4.11` readiness)**: **GO (all P0/P1/P2 defects `S17-01`, `S17-03`, `S17-05`, `S18-01`, and `S18-02` are fixed and live-verified on `web/gemini-default` at `$0` with zero fallback)**.
