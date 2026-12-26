# Session 19 — Installed `v0.4.11` Full E2E Verification & Independent Audit Report

**Date**: 2026-12-26 / 2026-12-27 (local UTC+7)  
**Repository**: `https://github.com/cuongdm75/enterprise-ai-agent.git` (HEAD: `2f47d11`)  
**Release Tested**: **`v0.4.11`** (installed Windows NSIS bundle: `C:\Users\cuong\AppData\Local\Enterprise AI Agent\enterprise-desktop.exe`)  
**Host**: Windows (Intel Core Ultra 5 225H, 14 logical cores, 15.4 GB RAM, Intel Arc 130T 8GB, **Ollama not installed**)  
**Default Mode**: Web LLM (`$0`) preserved as default; zero forced Ollama.  
**Secrets Hygiene**: Zero API keys, tokens, cookies, SIDs, auth headers, or raw emails printed or recorded in this report or in `D:\EAA\session19-e2e\`.

---

## 1. Release Installation, SHA-256 & Pre/Post Integrity Audit

### 1.1 Installer Download & SHA-256 Verification
- **Download path**: `C:\Users\cuong\Downloads\eaa-release\v0.4.11\` (via `gh release download v0.4.11 --repo cuongdm75/enterprise-ai-agent`)
- **Installer**: `Enterprise.AI.Agent_0.4.11_x64-setup.exe` (`14,601,536` bytes)
- **Checksums file**: `checksums-sha256.txt` (`320` bytes)
  - `Enterprise AI Agent_0.4.11_aarch64.dmg`: `72137a7bd1c389fea8a918cefb45bd904eab719afd33ee88ace8953cf4cfc8dd`
  - `Enterprise AI Agent_0.4.11_amd64.AppImage`: `e3d8087fca82df969a0bde8758adc8c961d522a7f15f841ab3eaadca7f4007dd`
  - `Enterprise AI Agent_0.4.11_x64-setup.exe`: **`ab78446ff52f019e75ecaa18e9c1f3c4d7a3d733b5a0fd16aa9a67d1746f5705`**
- **Independently computed SHA-256**: `ab78446ff52f019e75ecaa18e9c1f3c4d7a3d733b5a0fd16aa9a67d1746f5705` (**EXACT MATCH** to `checksums-sha256.txt` and release brief).

### 1.2 Backup, Silent Install, Binary & Registry Verification
- **Pre-install backup**: `C:\Users\cuong\AppData\Local\EnterpriseAIAgent\data\backups\session19-pre-install-20261226-234313`
  - Contains `config.toml` (`6,120` B), `tool_overrides.toml` (`80,620` B), `eaa_system.db` (`9,359,360` B + `-shm`/`-wal`), `eaa_knowledge.db` (`14,098,432` B + `-shm`/`-wal`), and `skills\.seeded_versions.json`.
- **Silent install**: NSIS `/S` exit code **`0`**.
- **Installed desktop binary** (`C:\Users\cuong\AppData\Local\Enterprise AI Agent\enterprise-desktop.exe`):
  - Size: `63,649,792` bytes (vs `63,786,496` bytes on `v0.4.10`)
  - LastWriteTime: `2026-12-26T23:33:36`
  - `FileVersion`: **`0.4.11`** | `ProductVersion`: **`0.4.11`**
- **Uninstall registry** (`HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\Enterprise AI Agent`):
  - `DisplayName`: `Enterprise AI Agent` | `DisplayVersion`: **`0.4.11`**
- **Local CLI release binary** (`d:\enterprise-ai-agent\target\release\eaa.exe`): rebuilt from HEAD `2f47d11` (`66,966,651` bytes, `2026-12-26T23:58:39`, `cargo build --release -j 1 -p agent-cli`, exit `0`, `779.15s`).
- **Config restoration & post-audit state**:
  - Original `config.toml` SHA-256: **`9558562bc073a3a2519295ac1053212e6b415c7728e08c0ba52c6192cace45bb`**
  - Backup `config.toml` SHA-256: **`9558562bc073a3a2519295ac1053212e6b415c7728e08c0ba52c6192cace45bb`**
  - Current live `config.toml` SHA-256 (independently verified): **`9558562bc073a3a2519295ac1053212e6b415c7728e08c0ba52c6192cace45bb`** (**EXACT MATCH**).
  - Running `enterprise-desktop*` processes after cleanup (independently verified): **`0`**.
- **Craft Apps auto-update note**: On first smoke launch of `v0.4.11`, Craft Apps auto-updater upgraded `notecraft-cli.exe` from `0.0.43` → **`0.0.44`** (`C:\Users\cuong\AppData\Local\EnterpriseAIAgent\data\apps\note\0.0.44\notecraft-cli.exe`, `12,642,640` bytes, `FileVersion=0.0.44`). Because original `config.toml` was restored byte-for-byte after testing, NoteCraft `0.0.44` remains on disk while `config.toml` matches the pre-install backup hash.

### 1.3 Skills & Backups Integrity
- `C:\Users\cuong\AppData\Local\EnterpriseAIAgent\data\skills\.seeded_versions.json`: **INTACT** (`cad-quantity-takeoff: 1.0.0`, `docx: 2.3.0`, `executive-word-report: 1.1.0`, `mail-triage-coordination: 1.0.0`, `media-campaign-production: 1.0.0`, `pdf: 2.2.0`, `pptx: 2.3.0`, `quote-budget-report: 1.0.0`, `visual-card-and-chart: 1.0.0`, `xlsx: 2.3.0`).
- **8/8 custom skills present with `SKILL.md`**: `brand-guidelines`, `cad-equipment-takeoff-pipeline`, `canvas-design`, `doc-coauthoring`, `frontend-design`, `internal-comms`, `slack-gif-creator`, `swarm-quality-checklist`.
- **`.backups\` intact**: `7` snapshots (`docx-v2.0.4`, `docx-v2.1.0`, `pdf-v1.0.0`, `pptx-v2.0.0`, `pptx-v2.2.0`, `xlsx-v2.1.0`, `xlsx-v2.2.0`).

### 1.4 Smoke Launch Verification
- Launched with `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS="--remote-debugging-port=0"` and `RUST_LOG=info` (PID `576`).
- Mounted cleanly (`MainWindowTitle='Enterprise AI Agent'`, `WorkingSetMB=340`, `Threads=49`, `STDERR: 0 lines`).
- Isolated `web-gemini` WebView launched cleanly (`https://gemini.google.com/app`, `DevToolsActivePort` active, target `title='Google Gemini'`).

---

## 2. Full Verification Matrix (Installed `v0.4.11` + Rebuilt CLI)

### 2.1 Group A — Web LLM (`$0`: Installed `v0.4.11` Desktop App via CDP)

| Check | Status | Duration / Tokens / Cost | Independently Verified Evidence & Artifacts |
| :--- | :---: | :--- | :--- |
| **A0** Web Route Metadata (`S17-05`) & 3 Web Providers | **PASS** | Live CDP | `get_llm_gateway_status`: `web/gemini-default` (`gemini_web`) returned `baseUrl: null`, `hasApiKey: false`, `isPrimary: false`, `isFallback: false` *(note: `GatewayRouteInfoDto` omits `circuitOpen`)*. `get_all_web_providers_status`: zero crashes across all 3 providers (`chatgpt_web`: `disconnected`, 6 models; `claude_web`: `disconnected`, 4 models; `gemini_web`: `connected`, `activeModel: "Helium"`, 8 models). Screenshot: [02-model-selector.png](file:///D:/EAA/session19-e2e/screenshots/02-model-selector.png), [04-settings-web-accounts.png](file:///D:/EAA/session19-e2e/screenshots/04-settings-web-accounts.png). |
| **A1** Live Chat on `web/gemini-default` (`$0`) | **PASS** | `23,146ms` (`ttft=22,686ms`) / `in=1,068`, `out=48`, **`$0.0`** | Job `8b3646b0-20dd-40d1-8758-2e1915f743fb` (`status=completed`). Reply: `163 × 29 = **4,727**` + runtime identity (`web/gemini-default`, `web/gemini/4-hydrogen`) + `PING_S19_OK`. **0** `STREAM_START_TIMEOUT`, **0** `EMPTY_STREAM_RESPONSE`, **0** mid-stream idle timeout, **0** fallback. Prod `eaa_system.db` `chat_logs` row **`803`**: `effective_provider="web/gemini-default"`, `effective_model="web/gemini/4-hydrogen"`, `requested_route="web/gemini-default"`, **`fallback_reason=NULL`**. Screenshot: [05-a1-chat-gemini.png](file:///D:/EAA/session19-e2e/screenshots/05-a1-chat-gemini.png). |
| **A2** Live Swarm `.docx` on `web/gemini-default` (`web/gemini/4-carbon`, `$0`) | **PARTIAL (Core PASS; Turn 11 Fallback)** | `255.6s` (`4m 15.6s`) / `in=28,558`, `out=7,051`, **`$0.0`** | Swarm `f902478d-3ec6-4dbd-9e1d-0131ed5b1bfa` / Job `c21a75fa-add8-4647-adb3-dd2ca063846d` (`status=completed`, `rework_round=1`, Evaluator **`96/100`**). **10/10 core Swarm turns** (Planner, Word-Reporter R1+R2 + tool calls, Evaluator R1+R2) completed directly on `web/gemini-default` (`attempt=0`, `4.1s–25.7s`/turn, `0` timeouts, `0` circuit opens). **Turn 11 caveat**: optional post-eval `Skill-Improver` (`prompt_chars=15,206`) waited `120,010ms` (`ttft_ms=None`), fell back cleanly to `ollama-fallback` (`gpt-oss:120b`, `8.5s`, `circuit_opened=false`); non-JSON output triggered deterministic fallback rejected by `SkillProposalGuard` (`BodyTooLong: 6891 > 3800`). **Prod `eaa_system.db` `chat_logs` row `805`** accurately recorded fallback attribution (`effective_provider="ollama-fallback"`, `effective_model="gpt-oss:120b"`, `requested_route="web/gemini-default"`, `fallback_reason="provider \`web/gemini-default\` timed out after 29s (waiting for first token (TTFT) from WebView tab)"`). **`.docx` verified independently**: [bao_cao_session19_q4_2026.docx](file:///D:/EAA/20261226-164945-swarm-df854540/bao_cao_session19_q4_2026.docx) (`7,469` B, SHA-256 `25d9b20aa32ab480478afd5b6f5b6d33baffd78a75cc2f6a601a76193c149499`, `12` ZIP entries, `10` XML parts, `bad_crc=None`, `8` paras, **`1` table `5×4`**, `1,968` body chars, **`11/11` exact numbers**, **`0` placeholders**). Screenshot: [06-a2-swarm-docx.png](file:///D:/EAA/session19-e2e/screenshots/06-a2-swarm-docx.png). |
| **A3** UI Features (Readiness Probe, Control Board, `.eaa-opt`) | **PASS** | Live CDP | Local Readiness Probe: `Intel(R) Core(TM) Ultra 5 225H` (`14` cores), `15.4` GB RAM (`0.7–0.9` GB free), `Intel(R) Arc(TM) 130T GPU (8GB)` (`2.0` GB reported via 32-bit WMI), Ollama `not_installed`, `recommendedDefaultMode: "web_llm"` ([03-settings-readiness.png](file:///D:/EAA/session19-e2e/screenshots/03-settings-readiness.png)). Control Board: `53` Kanban jobs + `33` Swarm runs incl. Session 19 `96/100` / `35.6K` tokens ([07-a3-control-board.png](file:///D:/EAA/session19-e2e/screenshots/07-a3-control-board.png), [08-a3-control-board-swarm.png](file:///D:/EAA/session19-e2e/screenshots/08-a3-control-board-swarm.png)). Optimization Pack: [session19.eaa-opt](file:///D:/EAA/session19-e2e/session19.eaa-opt) (`17,250` B, SHA-256 `45dd231b5d6bab00144d4fde962120e8166489a28a6cd47e310093a61c217bf4`, `bad_crc=None`, `manifest.json` + `tool_overrides.toml` + `routing_hints.json`, `tool_override_count=192`, `routing_hint_count=40`, `embedder_fingerprint="local-hash-vi-v1-384::dim=384"`, `preview_optimization_pack` `sha256Verified: true`, `exact_match`). |

*Note on screenshot locations*: All 8 captures exist under `D:\EAA\session19-e2e\screenshots\` (`01-main-ui.png` `646,996` B through `08-a3-control-board-swarm.png` `488,917` B); worker brain folder `C:\Users\cuong\.gemini\antigravity\brain\24bc2544-2895-49a5-948f-dce74ab3b1db\` holds matching copies of `02`–`08`.

### 2.2 Group B — API LLM & CLI (`target\release\eaa.exe` rebuilt at `2f47d11`)

| Check | Status | Duration / Tokens / Cost | Evidence / Artifact |
| :--- | :---: | :--- | :--- |
| `OLLAMA_API_KEY` env presence (values never read/printed) | **INFO** | — | `Process=SET`, `User=SET`, `Machine=UNSET`. |
| `eaa llm routes --json` (isolated copy of backup `config.toml`) | **PASS** | `1.32s` (exit `0`) | Emitted 3 Ollama Cloud routes (`ollama-primary`: `deepseek-v4.1-flash`, `ollama-fallback`: `gpt-oss:120b`, `ollama-vision`: `gemma4:31b`). `web/gemini-default` omitted as expected (Session 17 P1 fix `S17-02`, `crates/agent-runtime/src/llm.rs:823`). Artifact: [llm_routes.json](file:///D:/EAA/session19-e2e/llm_routes.json) (`2,052` B, SHA-256 `ee5ab17e36a8b86e04a550c48a22bfcad12ab23e4b8ff718739e5b7fdcfea2d7`). |
| `eaa llm ping` (live Ollama Cloud API) | **PASS** | `1.21s` (exit `0`) | `Model: deepseek-v4.1-flash`, `Reply: pong`. |
| Live `eaa chat --llm gateway` tool-calling `.docx` | **PASS** | `10.77s` / `in=20,772`, `out=2,251`, **`$0.0`** | Job `3b5e6b49-fe5e-4c6d-81f7-941faeda9e09` (`completed`, `3` `job_steps`). Artifact: [session19_cli_report.docx](file:///D:/EAA/session19-e2e/cli-api/session19_cli_report.docx) (`6,795` B, SHA-256 `3c514755aafa007b8ba93d1fe8b9869700efa4b618460da2b6ee7f8cb70450ba`, `12` ZIP entries, `10` XML parts, `bad_crc=None`, `10` paras, **`1` table `4×4`**, `727` chars, `8/8` numbers, `0` placeholders). Isolated `cli-api-data\eaa_system.db` assistant `chat_logs` rows `2, 4, 7`: all `effective_provider="ollama-primary"`, `effective_model="deepseek-v4.1-flash"`, `requested_route="ollama-primary"`, `fallback_reason=NULL`. |

### 2.3 Full System Feature Matrix (10/10 Suites — **97/97 Automated Tests Passed**)

| # | Subsystem | Status | Duration | Evidence / Artifact |
| :-: | :--- | :---: | ---: | :--- |
| 1 | **Web Bridge JS (`web_bridge.test.mjs`)** | **PASS** | `0.40s` (`264.58ms` suite) | **19/19 pass, 0 fail** (Gemini WebChannel rotation, post-delta `noop` heartbeats, Vietnamese `'Ngừng tạo câu trả lời'` stop label, Claude SSE, ChatGPT delta-encoding). |
| 2 | **API LLM & CLI (`eaa.exe`)** | **PASS** | `13.30s` (runs) | `llm routes --json`, `llm ping`, live `chat --llm gateway` `.docx` verified (see Section 2.2). |
| 3 | **System 1 Pre-MCP Command Guard** | **PASS** | `5.51s` + `74.93s` wall | `mcp-router command_guard`: **14/14** (`0.01s`); `agent-harness --test command_guard_e2e`: **2/2** (`0.59s`). |
| 4 | **Context Engineering & Sub-Agent Isolation** | **PASS** | `42.13s` wall | `context_engineering_e2e`: **3/3** (`0.47s`); `swarm_isolation_e2e`: **4/4** (`0.31s`). |
| 5 | **0-Token QA Gate & Offline Benchmark** | **PASS** *(baseline note)* | `21.30s` + `0.89s` | `zero_token_qa_gate_e2e`: **4/4** (`0.78s`). `eaa eval-local --mode offline --suite all --json` exit `0` ([eval_local_report.json](file:///D:/EAA/session19-e2e/eval_local_report.json), `9,575` B, SHA-256 `add58825e685b18efe16ad4d1bde8e835b3fcb96aa0bc1739905becdd01e305a`): **`sqlite_tool_table_count: 0`**, `13` tasks / `15` tool calls, `schema_compliance_rate=0.7333`, `valid_subcommand_rate=0.7333`, `first_try_tool_success=0.4545`, `placeholder_leak_rate=0.0769`, `avg_tokens_per_task=1030.23`, `p95_latency_ms=79.42`, `fallback_rate=0.0385`, `task_pass_rate=0.2308` (`3/13` passed: `stb-07`, `stb-09`, `bfcl-10`; 7 legacy raw-tool scripted fixtures + 3 intentional adversarial negative fixtures `adv-01..03`). |
| 6 | **MCP Security, Taint & Sandboxing** | **PASS** | `4.92s` + `27.28s` wall | `agent-mcp --test security_sandbox_e2e`: **3/3** (`1.73s`); `agent-harness --test security_taint_sandbox_e2e`: **7/7** (`0.27s`). |
| 7 | **Skill-Improver Hardening** | **PASS** | `25.90s` wall | `agent-harness --test skill_improver_guard_e2e`: **7/7** (`0.29s`). Live `data\skills\.backups\` intact (`7` snapshots). |
| 8 | **Gateway, Circuit Breaker & Desktop State** | **PASS** | `38.80s` + `30.62s` + `99.99s` wall | `gateway_http_e2e`: **8/8** (`0.15s`); `guided_decoding_e2e`: **4/4** (`0.03s`); `web_account_e2e`: **7/7** (`0.01s`); `desktop_state_commands`: **13/13** (`23.43s`); `session10_optimization_pack_e2e`: **1/1** (`8.88s`); `sqlite_isolation`: **1/1** (`1.75s`). |
| 9 | **Knowledge RAG & Dual-DB Isolation** | **PASS** | `0.15s` | Isolated CLI `knowledge index` + `knowledge search "COBALT-ORCHID-7341-VERIFIED"` returned exact hit (`sample_policy.md > Calibration Marker`). Read-only `sqlite_master` check: prod `eaa_knowledge.db` (`14,098,432` B, `37` objects) → **`0` `"tool"` objects**; [kb-test/eaa_knowledge.db](file:///D:/EAA/session19-e2e/kb-test/eaa_knowledge.db) (`1,728,512` B, `37` objects) → **`0` `"tool"` objects**. |
| 10 | **Trace-to-LoRA Exporter** (live prod `eaa_system.db`) | **PASS** | `0.18s` | `--dry-run --json` ([dry_run.json](file:///D:/EAA/session19-e2e/export/dry_run.json), `550` B) & real export ([real_export.json](file:///D:/EAA/session19-e2e/export/real_export.json), `502` B) both exit `0`: `exported_records=3`, `skipped_failed_qa=33`, `skipped_placeholder_leak=0`, `skipped_no_tool_calls=17`, `redactions_applied=14`. Output: [training_export.jsonl](file:///D:/EAA/session19-e2e/export/training_export.jsonl) (`14,764` B, SHA-256 `9541c4eeb5d585c0ebea90e1597f6192a57cf1d0a24cd64b59c9eeb5ad6a0a5e`, `3` lines, `0` `C:\Users\` lines, `0` placeholders). |

- **Cargo log independently parsed**: [cargo_tests.log](file:///D:/EAA/session19-e2e/cargo_tests.log) (`33,553` B, SHA-256 `5c82787a6f08448937ba59390b31a144d3ced5209803a6976710ad298bfa0980`) confirmed **`78 passed, 0 failed, 0 ignored`** across 14 Rust test targets (+ **`19/19`** JS = **`97/97`**).

### 2.4 Independent Secrets / PII Hygiene Audit (`D:\EAA\session19-e2e\`)
Scanned **`23`** text/json/jsonl/log/md/toml files (auto-handling UTF-8 & UTF-16LE BOMs) with regexes for `sk-` tokens, `ghp_`/`gho_`/`ghu_`/`ghs_`/`github_pat_` tokens, `Bearer` headers, auth cookies (`__Secure-1PSID`, `__Secure-3PSID`, `SAPISID`, `HSID`, `SSID`, `APISID`, `SIDCC`, `sessionKey=`, `__cf_bm=`, `cf_clearance=`), API key assignments, and raw email addresses:
- `SCANNED_FILES`: **`23`**
- `sk_token`: **`0`** | `ghp_token`: **`0`** | `bearer_hdr`: **`0`** | `auth_cookie`: **`0`** | `api_key_assign`: **`0`** | `raw_email`: **`0`**
- `FILES_WITH_HITS`: **`NONE`**

---

## 3. Progression Comparison: Session 17 → Session 18 → Session 19

| Metric / Capability | Session 17 (Installed `v0.4.10`) | Session 18 (Local `7e415cd` Build) | Session 19 (Installed `v0.4.11` NSIS) |
| :--- | :--- | :--- | :--- |
| **Release Binary Verified** | `v0.4.10` (`63,786,496` B) | Local `--no-bundle` (`91,185,395` B) | **`v0.4.11` (`63,649,792` B, SHA-256 exact)** |
| **A1 Live Chat (`web/gemini-default`, `$0`)** | **PARTIAL** (`STREAM_START_TIMEOUT` 15s → `39.53s` fallback to `ollama-fallback`) | **PASS** (`10.85s`, `0` fallback, row `799`) | **PASS** (`23.15s`, `0` fallback, row **`803`**, `$0.0`) |
| **A2 Swarm `.docx` (`web/gemini-default`, `$0`)** | **FAIL** (`>362s` hung, `reset_count=5` loop, `0` tables / generic text) | **PASS** (`152.84s`, `10/10` Gemini turns, `96/100`, `11/11` nums, row `801`) | **CORE PASS / PARTIAL** (`255.6s`, **`10/10` core Gemini turns**, `96/100`, **`11/11` nums**, `0` placeholders; Turn 11 optional `Skill-Improver` timed out at `120s` → clean fallback, row **`805`**) |
| **Swarm Attribution (`S18-02`)** | N/A | **PASS** (non-fallback row `801` populated) | **PASS** (live **fallback** attribution row `805` populated with exact `effective_provider`, `effective_model`, `requested_route`, `fallback_reason`) |
| **Circuit Breaker (`S17-03`)** | **FAIL** (infinite `record_success()` reset loop) | **PASS** (verified open at `850f99e`; `0` opens needed at `7e415cd`) | **PASS** (`0` opens across 10 core turns + Turn 11 TTFT miss) |
| **Web Route Metadata (`S17-05`)** | **FAIL** (`baseUrl: "https://ollama.com"`, `hasApiKey: true`) | **PASS** (`baseUrl: null`, `hasApiKey: false`) | **PASS** (`baseUrl: null`, `hasApiKey: false`, 3 providers queried cleanly) |
| **CLI `llm routes --json` (`S17-02`)** | **FAIL** (crashed on unmodified `config.toml`; patched locally) | Local patch only | **PASS** (rebuilt `eaa.exe` exit `0`, emits 3 Ollama routes; `web/gemini-default` omitted as expected) |
| **Live API CLI `.docx`** | **PASS** (`9.27s`, `8,067` B, `2` tables, `0` placeholders) | Not re-run | **PASS** (`10.77s`, `6,795` B, `1` table `4×4`, `8/8` nums, `0` placeholders) |
| **Regression & JS Tests** | Separate Phase 4 runs | `19/19` JS + `271/271` Rust* | **`19/19` JS + `78/78` targeted Rust (`97/97`, `0` fail)** |
| **Dual-DB Isolation (`eaa_knowledge.db`)** | `0` `"tool"` objects | `0` `"tool"` objects | **`0` `"tool"` objects** (prod `37` objs, `kb-test` `37` objs) |
| **Trace-to-LoRA Export** | `3` records, `14` redactions, `0` leaks | Not re-run | **`3` records, `14` redactions, `0` leaks** (`skipped_failed_qa=33`, `skipped_no_tool_calls=17`) |

*\*In Session 18 parallel test execution, 1 pre-existing `GATEWAY_CACHE` race flake passed isolated (`1/1` in `0.01s`).*

---

## 4. Non-Blocking Notes & Minor Defects Found

1. **Turn 11 `Skill-Improver` TTFT Timeout Fallback & `29s` Message (`web_provider.rs:655-659`)**: Optional post-eval `Skill-Improver` turn (`15,206` chars) waited `120,010ms` with no first token and cleanly fell back to `ollama-fallback` (`8.5s`, `circuit_opened=false`). Error text reported `29s` because `step_timeout = remaining.min(per_step_cap)` is formatted instead of total elapsed `turn_ms` (`120s`) after ~90s of WebChannel `noop` heartbeats.
2. **`ModelSelector.tsx` Pill Overlap**: In [02-model-selector.png](file:///D:/EAA/session19-e2e/screenshots/02-model-selector.png), Gemini sub-model pills slightly overlap the green `Gói Web • $0` row text.
3. **`CopilotChat.tsx` Raw Markdown**: Single-turn chat bubble renders literal markdown markers (`**4,727**`, backticks) in [05-a1-chat-gemini.png](file:///D:/EAA/session19-e2e/screenshots/05-a1-chat-gemini.png).
4. **`GatewayRouteInfoDto` Missing `circuitOpen` Field (`desktop_v2.rs:132-140`)**: `get_llm_gateway_status` DTO returns `id`, `provider`, `model`, `baseUrl`, `isPrimary`, `isFallback`, and `hasApiKey`, but omits `circuitOpen` (worth adding if UI should visualize live breaker state).
5. **Offline `eval-local` Legacy Scripted Baseline (`3/13`)**: `eaa eval-local --mode offline --suite all --json` exited `0` with `sqlite_tool_table_count: 0`, scoring `0.2308` (`3/13`) because 7 scripted fixtures still invoke hidden Tier-3 raw tools without `unlock_raw_craft_tools` and 3 cases (`adv-01..03`) are intentional adversarial negatives.
6. **`web/gemini-default` Omitted from CLI `eaa llm routes --json`**: Expected behavior from Session 17 P1 fix `S17-02` (`crates/agent-runtime/src/llm.rs:823`), which skips non-primary desktop-only `WebAccount` routes when `web_transport.is_none()`.
7. **`GATEWAY_CACHE` Eviction Note (`crates/agent-runtime/src/llm.rs:507-508`)**: Pre-existing `guard.clear()` when `guard.len() >= MAX_CACHED_GATEWAYS` (`32`) remains open (can cause occasional parallel-test flakes, unaffected in runtime use).
8. **`notecraft-cli.exe` `0.0.44` vs Restored `config.toml`**: Auto-updater left `notecraft-cli.exe` `0.0.44` on disk; restoring original pre-install `config.toml` (`9558562b...`) means `config.toml` matches the pre-install backup hash (will cleanly sync version on next desktop launch).
9. **Ambient `OLLAMA_API_KEY` Env Var Status**: Verified as `Process=SET`, `User=SET`, `Machine=UNSET` (value never read or printed).
10. **Cosmetic Encoding Notes**: `llm_routes.json` and parts of `cargo_tests.log` use UTF-16LE from PowerShell 5.1 redirection/teeing; parsed cleanly without data loss. Also note post-Swarm Gemini WebView UI still showed `modeBtn: "Helium"` on fresh `/app` (though 10/10 core Swarm turns ran fast at `4.1s–25.7s`), and `local_readiness.rs` still reports Intel Arc 130T VRAM as `2.0` GB via 32-bit WMI.

---

## 5. Final Verdict

- **PASS — `v0.4.11` PRODUCTION-VERIFIED (with minor non-blocking follow-ups)**
- Installed NSIS `v0.4.11` passed SHA-256 verification, silent install, binary/registry checks, skills integrity, **Web LLM (`$0`) Chat A1** (`23.15s`, `0` fallback), **Swarm `.docx` A2** (`10/10` core Gemini turns, `96/100`, `11/11` exact numbers, `0` placeholders, clean Turn-11 fallback attribution on `chat_logs` row `805`), **UI Readiness / Control Board / `.eaa-opt`**, **API CLI `.docx`** (`10.77s`, `8/8` numbers, `0` placeholders), **97/97 automated tests (`19/19` JS + `78/78` Rust)**, **Dual-DB isolation (`0` `"tool"` objects in `eaa_knowledge.db`)**, **Trace-to-LoRA export (`0` leaks)**, and **23-file secrets/PII hygiene audit (`0` hits)**.
- Workspace and host left clean: `0` running `enterprise-desktop*` processes, live `config.toml` restored to exact pre-install SHA-256 `9558562bc073a3a2519295ac1053212e6b415c7728e08c0ba52c6192cace45bb`, zero production code modified.
