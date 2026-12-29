//! ACEF v2.0 Architectural & Regression Contract Gate for Enterprise AI Agent (EAA).
//!
//! Fast, 100% offline, secretless, cross-platform (Windows & Linux CI) contract tests
//! encoding EAA's recurring historical bug classes and internal IPC/RPC boundaries:
//!
//! 1. Pure-Rust workspace DAG isolation (zero `tauri*` dependencies in non-desktop crates).
//! 2. Tauri v2 remote-origin ACL & `build.rs` `InlinedPlugin` contract.
//! 3. Frontend (`src/api.ts`) <-> Backend (`src-tauri/src/lib.rs`) Tauri IPC command parity.
//! 4. Desktop minimum window size parity (`tauri.conf.json` <-> `src-tauri/src/lib.rs`).
//! 5. Swarm worker `tokio::task_local!` `scope_job_id` propagation guard.
//! 6. Flow `tainted_input` parity (`flows/*.toml` <-> `agent-flows/src/templates.rs`) &
//!    embedded `skills/**/SKILL.md` anti-corruption hygiene.
//! 7. Cross-platform Windows path & SemVer CLI discovery invariants (runs on Linux & Windows).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use agent_harness::cli_discovery::{discover_highest_semver_cli, parse_semver_dir_key};
use agent_mcp::path_jail::{is_windows_drive_relative_path, strip_windows_verbatim_prefix};
use agent_mcp::sandbox::validate_docker_mount_path;
use serde_json::Value;
use tempfile::TempDir;

fn repo_root() -> PathBuf {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest_dir
        .parent()
        .and_then(Path::parent)
        .expect("eval-suite must live under <repo>/crates/eval-suite")
        .to_path_buf()
}

fn read_repo_file(rel: &str) -> String {
    let path = repo_root().join(rel);
    fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("failed to read `{}`: {e}", path.display()))
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_double => escaped = true,
            '"' if !in_single => in_double = !in_double,
            '\'' if !in_double => in_single = !in_single,
            '#' if !in_single && !in_double => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn parse_workspace_members(cargo_toml: &str) -> Vec<String> {
    let mut members = Vec::new();
    let mut in_workspace = false;
    let mut in_members = false;
    for raw_line in cargo_toml.lines() {
        let line = strip_toml_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            in_workspace = line == "[workspace]";
            in_members = false;
            continue;
        }
        if !in_workspace {
            continue;
        }
        if !in_members && line.starts_with("members") && line.contains('[') {
            in_members = true;
        }
        if in_members {
            let mut rest = line;
            while let Some(start) = rest.find('"') {
                let after = &rest[start + 1..];
                if let Some(end) = after.find('"') {
                    members.push(after[..end].to_string());
                    rest = &after[end + 1..];
                } else {
                    break;
                }
            }
            if line.contains(']') {
                in_members = false;
            }
        }
    }
    members
}

#[test]
fn pure_rust_workspace_dag_has_zero_tauri_dependencies() {
    let root_toml = read_repo_file("Cargo.toml");
    let members = parse_workspace_members(&root_toml);
    assert!(
        members.len() >= 10,
        "expected >= 10 workspace members in Cargo.toml, found {}",
        members.len()
    );

    let mut checked_crates = 0usize;
    let mut violations = Vec::new();

    for member in &members {
        if member.starts_with("apps/") {
            continue;
        }
        checked_crates += 1;
        let toml_rel = format!("{member}/Cargo.toml");
        let content = read_repo_file(&toml_rel);
        let mut in_dep_section = false;
        for raw_line in content.lines() {
            let line = strip_toml_comment(raw_line).trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                let header = &line[1..line.len() - 1];
                in_dep_section = header == "dependencies"
                    || header == "dev-dependencies"
                    || header == "build-dependencies"
                    || header.ends_with(".dependencies")
                    || header.ends_with(".dev-dependencies")
                    || header.ends_with(".build-dependencies");
                continue;
            }
            if !in_dep_section {
                continue;
            }
            if let Some((key, _)) = line.split_once('=') {
                let dep = key.trim().trim_matches('"').to_ascii_lowercase();
                if dep == "tauri" || dep.starts_with("tauri-") || dep.starts_with("tauri_") {
                    violations.push(format!("{toml_rel}: forbidden dependency `{dep}`"));
                }
            }
        }
    }

    assert!(
        checked_crates >= 10,
        "expected >= 10 non-desktop crates checked, got {checked_crates}"
    );
    assert!(
        violations.is_empty(),
        "Pure-Rust core crates must not depend on Tauri/WebView:\n{}",
        violations.join("\n")
    );
}

fn parse_inlined_plugins_from_build_rs(build_rs: &str) -> BTreeMap<String, Vec<String>> {
    let mut plugins: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut cursor = build_rs;
    while let Some(idx) = cursor.find(".plugin(") {
        let after = &cursor[idx + ".plugin(".len()..];
        let Some(first_q) = after.find('"') else {
            break;
        };
        let after_q = &after[first_q + 1..];
        let Some(end_q) = after_q.find('"') else {
            break;
        };
        let plugin_name = after_q[..end_q].to_string();
        let rest = &after_q[end_q + 1..];
        // Limit command search to before the next `.plugin(` call.
        let segment = match rest.find(".plugin(") {
            Some(next) => &rest[..next],
            None => rest,
        };
        if segment.contains("InlinedPlugin::new()") {
            let mut cmds = Vec::new();
            if let Some(cmd_idx) = segment.find(".commands(&[") {
                let after_cmds = &segment[cmd_idx + ".commands(&[".len()..];
                if let Some(close_bracket) = after_cmds.find("])") {
                    let mut list = &after_cmds[..close_bracket];
                    while let Some(qs) = list.find('"') {
                        let a = &list[qs + 1..];
                        if let Some(qe) = a.find('"') {
                            cmds.push(a[..qe].to_string());
                            list = &a[qe + 1..];
                        } else {
                            break;
                        }
                    }
                }
            }
            plugins.insert(plugin_name, cmds);
        }
        cursor = rest;
    }
    plugins
}

fn json_str_array(val: &Value, key: &str, ctx: &str) -> Vec<String> {
    val.get(key)
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("{ctx}: missing array field `{key}`"))
        .iter()
        .map(|v| {
            v.as_str()
                .unwrap_or_else(|| panic!("{ctx}: non-string entry in `{key}`"))
                .to_string()
        })
        .collect()
}

#[test]
fn tauri_v2_remote_origin_acl_and_inlined_plugin_contract() {
    let build_rs = read_repo_file("apps/enterprise-desktop/src-tauri/build.rs");
    let inlined_plugins = parse_inlined_plugins_from_build_rs(&build_rs);
    assert!(
        inlined_plugins.contains_key("web-bridge"),
        "build.rs must declare InlinedPlugin `web-bridge`"
    );
    assert!(
        inlined_plugins.contains_key("research-bridge"),
        "build.rs must declare InlinedPlugin `research-bridge`"
    );

    // 1. default.json: main window only, zero remote origins.
    let default_cap: Value = serde_json::from_str(&read_repo_file(
        "apps/enterprise-desktop/src-tauri/capabilities/default.json",
    ))
    .expect("valid default.json");
    assert_eq!(
        json_str_array(&default_cap, "windows", "default.json"),
        vec!["main".to_string()]
    );
    assert!(
        default_cap.get("remote").is_none(),
        "default.json for main window must NOT expose remote origins"
    );

    // 2. research-browser.json: write-only research-bridge, NEVER core/dialog/opener/shell/fs.
    let research_cap: Value = serde_json::from_str(&read_repo_file(
        "apps/enterprise-desktop/src-tauri/capabilities/research-browser.json",
    ))
    .expect("valid research-browser.json");
    assert_eq!(
        json_str_array(&research_cap, "windows", "research-browser.json"),
        vec!["research-hidden-browser".to_string()]
    );
    let research_perms = json_str_array(&research_cap, "permissions", "research-browser.json");
    assert_eq!(
        research_perms,
        vec!["research-bridge:default".to_string()],
        "research-browser.json must ONLY grant `research-bridge:default` (never core/dialog/opener)"
    );

    // 3. web-providers.json: strict allowlisted provider hosts, zero wildcard `*` hosts,
    //    ONLY `web-bridge:default` (forbid `core:default`, matching `research-browser.json`).
    let web_cap: Value = serde_json::from_str(&read_repo_file(
        "apps/enterprise-desktop/src-tauri/capabilities/web-providers.json",
    ))
    .expect("valid web-providers.json");
    let web_windows = json_str_array(&web_cap, "windows", "web-providers.json");
    assert_eq!(
        web_windows,
        vec![
            "web-chatgpt".to_string(),
            "web-claude".to_string(),
            "web-gemini".to_string()
        ]
    );
    let web_perms = json_str_array(&web_cap, "permissions", "web-providers.json");
    assert!(
        !web_perms.iter().any(|p| p == "core:default"),
        "web-providers.json must NOT grant `core:default` (remote WebView ACL hardening)"
    );
    assert_eq!(
        web_perms,
        vec!["web-bridge:default".to_string()],
        "web-providers.json must ONLY grant `web-bridge:default`"
    );

    let remote_urls = web_cap
        .pointer("/remote/urls")
        .and_then(Value::as_array)
        .expect("web-providers.json must declare remote.urls");
    assert!(!remote_urls.is_empty());
    let allowed_domains = [
        "chatgpt.com",
        "chat.openai.com",
        "claude.ai",
        "gemini.google.com",
    ];
    for url_val in remote_urls {
        let u = url_val
            .as_str()
            .expect("web-providers.json remote.urls entries must be strings");
        assert!(
            u.starts_with("https://"),
            "web-providers.json remote URL `{u}` must use https://"
        );
        let host_and_path = &u["https://".len()..];
        let host = host_and_path.split('/').next().unwrap_or("");
        assert!(
            host != "*" && !host.is_empty(),
            "web-providers.json must never allow wildcard host `{u}`"
        );
        let normalized_host = host.strip_prefix("*.").unwrap_or(host);
        assert!(
            allowed_domains
                .iter()
                .any(|d| normalized_host.eq_ignore_ascii_case(d)),
            "web-providers.json remote URL `{u}` has non-allowlisted host `{host}`"
        );
    }

    // 4. Every capability file with `remote` must map its non-core `<plugin>:default`
    //    permissions to an InlinedPlugin declared in `build.rs`.
    let cap_dir = repo_root().join("apps/enterprise-desktop/src-tauri/capabilities");
    for entry in fs::read_dir(&cap_dir).expect("read capabilities dir") {
        let path = entry.expect("cap entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let raw = fs::read_to_string(&path).expect("read cap json");
        let parsed: Value = serde_json::from_str(&raw).expect("parse cap json");
        if parsed.get("remote").is_none() {
            continue;
        }
        let perms = json_str_array(&parsed, "permissions", &path.display().to_string());
        for perm in perms {
            if perm.starts_with("core:") {
                continue;
            }
            let plugin_name = perm.split(':').next().unwrap_or("");
            assert!(
                inlined_plugins.contains_key(plugin_name),
                "remote capability `{}` references permission `{perm}` without matching InlinedPlugin `{plugin_name}` in build.rs",
                path.display()
            );
        }
    }

    // 5. Verify `plugin:<name>|<cmd>` invocations in web_bridge.js & hidden_browser.rs
    //    are declared in build.rs.
    let web_bridge_js = read_repo_file("apps/enterprise-desktop/src-tauri/assets/web_bridge.js");
    for cmd in inlined_plugins.get("web-bridge").expect("web-bridge cmds") {
        let token = format!("plugin:web-bridge|{cmd}");
        assert!(
            web_bridge_js.contains(&token),
            "web_bridge.js must invoke declared plugin command `{token}`"
        );
    }
    let hidden_browser_rs =
        read_repo_file("apps/enterprise-desktop/src-tauri/src/hidden_browser.rs");
    for cmd in inlined_plugins
        .get("research-bridge")
        .expect("research-bridge cmds")
    {
        let token = format!("plugin:research-bridge|{cmd}");
        assert!(
            hidden_browser_rs.contains(&token),
            "hidden_browser.rs must invoke declared plugin command `{token}`"
        );
    }
}

fn extract_ts_invoke_commands(src: &str) -> BTreeSet<String> {
    let mut cmds = BTreeSet::new();
    let bytes = src.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // Skip single-line comments `// ...`
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        // Skip block comments `/* ... */`
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i += 2;
            continue;
        }
        // Match identifier `invoke`
        if src[i..].starts_with("invoke") {
            let prev_ok = i == 0 || {
                let prev = bytes[i - 1] as char;
                !(prev.is_ascii_alphanumeric() || prev == '_' || prev == '.')
            };
            let after_idx = i + "invoke".len();
            let next_ok = after_idx < bytes.len() && {
                let ch = bytes[after_idx] as char;
                ch == '(' || ch == '<' || ch.is_ascii_whitespace()
            };
            if prev_ok && next_ok {
                let mut j = after_idx;
                while j < bytes.len() && (bytes[j] as char).is_ascii_whitespace() {
                    j += 1;
                }
                // Optional generic type parameter `<...>` (supports nested `<...>`).
                if j < bytes.len() && bytes[j] == b'<' {
                    let mut depth = 0usize;
                    while j < bytes.len() {
                        match bytes[j] {
                            b'<' => depth += 1,
                            b'>' => {
                                depth = depth.saturating_sub(1);
                                if depth == 0 {
                                    j += 1;
                                    break;
                                }
                            }
                            _ => {}
                        }
                        j += 1;
                    }
                    while j < bytes.len() && (bytes[j] as char).is_ascii_whitespace() {
                        j += 1;
                    }
                }
                if j < bytes.len() && bytes[j] == b'(' {
                    j += 1;
                    while j < bytes.len() && (bytes[j] as char).is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < bytes.len() && (bytes[j] == b'"' || bytes[j] == b'\'') {
                        let quote = bytes[j];
                        j += 1;
                        let start = j;
                        while j < bytes.len() && bytes[j] != quote {
                            j += 1;
                        }
                        if j > start && j < bytes.len() {
                            cmds.insert(src[start..j].to_string());
                        }
                    }
                }
            }
        }
        i += 1;
    }
    cmds
}

fn extract_tauri_handler_commands(lib_rs: &str) -> BTreeSet<String> {
    let mut cmds = BTreeSet::new();
    let needle = "tauri::generate_handler![";
    let start = lib_rs
        .find(needle)
        .expect("src-tauri/src/lib.rs must contain `tauri::generate_handler![`")
        + needle.len();
    let rest = &lib_rs[start..];
    let end = rest
        .find("])")
        .expect("unterminated `tauri::generate_handler![` in src-tauri/src/lib.rs");
    let body = &rest[..end];
    for raw_line in body.lines() {
        let line = raw_line.split("//").next().unwrap_or("").trim();
        for token in line.split(',') {
            let trimmed = token.trim();
            if trimmed.is_empty() {
                continue;
            }
            // Support either bare `cmd_name` or `module::cmd_name`.
            let ident = trimmed.rsplit("::").next().unwrap_or(trimmed).trim();
            if !ident.is_empty() {
                cmds.insert(ident.to_string());
            }
        }
    }
    cmds
}

#[test]
fn frontend_backend_tauri_ipc_command_parity() {
    let api_ts = read_repo_file("apps/enterprise-desktop/src/api.ts");
    let lib_rs = read_repo_file("apps/enterprise-desktop/src-tauri/src/lib.rs");

    let frontend_cmds = extract_ts_invoke_commands(&api_ts);
    let backend_cmds = extract_tauri_handler_commands(&lib_rs);

    assert!(
        frontend_cmds.len() >= 50,
        "expected >= 50 frontend invoke() commands in api.ts, parsed {}",
        frontend_cmds.len()
    );
    assert!(
        backend_cmds.len() >= 50,
        "expected >= 50 backend commands in generate_handler![], parsed {}",
        backend_cmds.len()
    );

    let missing_on_backend: Vec<&String> = frontend_cmds
        .iter()
        .filter(|cmd| !backend_cmds.contains(*cmd))
        .collect();

    assert!(
        missing_on_backend.is_empty(),
        "Frontend src/api.ts invokes Tauri commands not registered in src-tauri/src/lib.rs generate_handler![]: {:?}",
        missing_on_backend
    );
}

fn extract_f64_const(src: &str, name: &str) -> f64 {
    for line in src.lines() {
        let trimmed = line.trim();
        if trimmed.contains(name) && trimmed.contains("const ") && trimmed.contains('=') {
            let rhs = trimmed
                .split_once('=')
                .map(|(_, r)| r)
                .unwrap_or("")
                .trim()
                .trim_end_matches(';')
                .trim();
            if let Ok(val) = rhs.parse::<f64>() {
                return val;
            }
        }
    }
    panic!("failed to extract numeric const `{name}` from src-tauri/src/lib.rs");
}

#[test]
fn desktop_min_window_size_parity_between_conf_and_rust() {
    let conf: Value = serde_json::from_str(&read_repo_file(
        "apps/enterprise-desktop/src-tauri/tauri.conf.json",
    ))
    .expect("valid tauri.conf.json");

    let win = conf
        .pointer("/app/windows/0")
        .expect("tauri.conf.json must define app.windows[0]");
    let conf_min_w = win
        .get("minWidth")
        .and_then(Value::as_f64)
        .expect("tauri.conf.json must define minWidth");
    let conf_min_h = win
        .get("minHeight")
        .and_then(Value::as_f64)
        .expect("tauri.conf.json must define minHeight");

    let lib_rs = read_repo_file("apps/enterprise-desktop/src-tauri/src/lib.rs");
    let rust_min_w = extract_f64_const(&lib_rs, "MAIN_WINDOW_MIN_WIDTH");
    let rust_min_h = extract_f64_const(&lib_rs, "MAIN_WINDOW_MIN_HEIGHT");

    assert_eq!(
        conf_min_w, rust_min_w,
        "tauri.conf.json minWidth ({conf_min_w}) drifted from MAIN_WINDOW_MIN_WIDTH ({rust_min_w})"
    );
    assert_eq!(
        conf_min_h, rust_min_h,
        "tauri.conf.json minHeight ({conf_min_h}) drifted from MAIN_WINDOW_MIN_HEIGHT ({rust_min_h})"
    );
    assert!(conf_min_w >= 1024.0 && conf_min_h >= 680.0);
}

#[test]
fn swarm_spawned_workers_are_scoped_with_job_id() {
    let swarm_rs = read_repo_file("crates/agent-harness/src/swarm.rs");
    // Only inspect production code before `#[cfg(test)]`.
    let prod_src = swarm_rs.split("#[cfg(test)]").next().unwrap_or(&swarm_rs);
    let lines: Vec<&str> = prod_src.lines().collect();

    let mut spawn_sites = 0usize;
    let mut unscoped = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        let code = line.split("//").next().unwrap_or("");
        if code.contains("join_set.spawn(") || code.contains("tokio::spawn(") {
            spawn_sites += 1;
            let window_end = (idx + 6).min(lines.len());
            let window = lines[idx..window_end].join("\n");
            if !window.contains("scope_job_id(") {
                unscoped.push(format!("swarm.rs:{}: {}", idx + 1, line.trim()));
            }
        }
    }

    assert!(
        spawn_sites >= 2,
        "expected >= 2 worker spawn sites in swarm.rs, found {spawn_sites}"
    );
    assert!(
        unscoped.is_empty(),
        "Every spawned worker task in swarm.rs must wrap execution in `llm_gateway::scope_job_id(...)`:\n{}",
        unscoped.join("\n")
    );
}

fn parse_top_level_flow_id_and_taint(toml_src: &str, path: &Path) -> (String, bool) {
    let mut id: Option<String> = None;
    let mut tainted: Option<bool> = None;
    for raw_line in toml_src.lines() {
        let line = strip_toml_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            break;
        }
        if let Some((k, v)) = line.split_once('=') {
            let key = k.trim();
            let val = v.trim();
            if key == "id" {
                id = Some(val.trim_matches('"').to_string());
            } else if key == "tainted_input" {
                tainted = Some(
                    val.parse::<bool>()
                        .unwrap_or_else(|_| panic!("invalid tainted_input in {}", path.display())),
                );
            }
        }
    }
    (
        id.unwrap_or_else(|| panic!("missing top-level `id` in {}", path.display())),
        tainted.unwrap_or(false),
    )
}

fn parse_template_flow_taints(templates_rs: &str) -> BTreeMap<String, bool> {
    let prod = templates_rs
        .split("#[cfg(test)]")
        .next()
        .unwrap_or(templates_rs);
    let mut out = BTreeMap::new();
    let lines: Vec<&str> = prod.lines().collect();
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if trimmed.starts_with("FlowGraph {") {
            let window_end = (idx + 12).min(lines.len());
            let mut id: Option<String> = None;
            let mut tainted: Option<bool> = None;
            for w in &lines[idx..window_end] {
                let wt = w.trim();
                if wt.starts_with("nodes:") {
                    break;
                }
                if id.is_none()
                    && let Some(rest) = wt.strip_prefix("id:")
                    && let Some(qs) = rest.find('"')
                {
                    let a = &rest[qs + 1..];
                    if let Some(qe) = a.find('"') {
                        id = Some(a[..qe].to_string());
                    }
                } else if tainted.is_none()
                    && let Some(rest) = wt.strip_prefix("tainted_input:")
                {
                    let val = rest.trim().trim_end_matches(',').trim();
                    if let Ok(b) = val.parse::<bool>() {
                        tainted = Some(b);
                    }
                }
            }
            if let (Some(flow_id), Some(flag)) = (id, tainted) {
                out.insert(flow_id, flag);
            }
        }
    }
    out
}

fn collect_skill_md_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_skill_md_files(&path, out);
        } else if path.file_name().and_then(|n| n.to_str()) == Some("SKILL.md") {
            out.push(path);
        }
    }
}

#[test]
fn flow_tainted_input_parity_and_skill_hygiene() {
    // 1. Flow tainted_input parity between flows/*.toml and crates/agent-flows/src/templates.rs
    let templates_rs = read_repo_file("crates/agent-flows/src/templates.rs");
    let template_taints = parse_template_flow_taints(&templates_rs);
    assert!(
        template_taints.len() >= 6,
        "expected >= 6 builtin FlowGraph templates in templates.rs, found {}",
        template_taints.len()
    );

    let flows_dir = repo_root().join("flows");
    let mut checked_flows = 0usize;
    for entry in fs::read_dir(&flows_dir).expect("read flows/ dir") {
        let path = entry.expect("flow entry").path();
        if path.extension().and_then(|e| e.to_str()) != Some("toml") {
            continue;
        }
        checked_flows += 1;
        let raw = fs::read_to_string(&path).expect("read flow toml");
        let (flow_id, toml_tainted) = parse_top_level_flow_id_and_taint(&raw, &path);
        let tmpl_tainted = template_taints.get(&flow_id).unwrap_or_else(|| {
            panic!(
                "flow `{flow_id}` in {} is missing from crates/agent-flows/src/templates.rs",
                path.display()
            )
        });
        assert_eq!(
            toml_tainted,
            *tmpl_tainted,
            "tainted_input mismatch for flow `{flow_id}`: {} has {toml_tainted}, templates.rs has {tmpl_tainted}",
            path.display()
        );
    }
    assert!(
        checked_flows >= 6,
        "expected >= 6 flows/*.toml checked, got {checked_flows}"
    );

    // 2. Embedded skills/**/SKILL.md anti-corruption hygiene (guards against skill-improver
    //    duplicate `## Checklist` appends and Python pypdf/reportlab drift in pdf/SKILL.md).
    let mut skill_files = Vec::new();
    collect_skill_md_files(&repo_root().join("skills"), &mut skill_files);
    assert!(
        !skill_files.is_empty(),
        "expected embedded SKILL.md files under skills/"
    );

    for skill_path in &skill_files {
        let content = fs::read_to_string(skill_path).expect("read SKILL.md");
        assert!(
            content.starts_with("---\n") || content.starts_with("---\r\n"),
            "{} must start with YAML frontmatter `---`",
            skill_path.display()
        );

        let mut seen_h2 = BTreeSet::new();
        let mut checklist_count = 0usize;
        let mut in_code_fence = false;
        for line in content.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("```") {
                in_code_fence = !in_code_fence;
                continue;
            }
            if in_code_fence {
                continue;
            }
            if let Some(heading) = trimmed.strip_prefix("## ") {
                let norm = heading.trim().to_ascii_lowercase();
                if norm.contains("checklist") {
                    checklist_count += 1;
                }
                assert!(
                    seen_h2.insert(norm.clone()),
                    "duplicate `## {heading}` section detected in {} (possible skill-improver corruption)",
                    skill_path.display()
                );
            }
        }
        assert!(
            checklist_count <= 1,
            "{} has {checklist_count} `## Checklist` sections (max 1 allowed)",
            skill_path.display()
        );

        if skill_path
            .to_string_lossy()
            .replace('\\', "/")
            .ends_with("skills/document-skills/pdf/SKILL.md")
        {
            let lower = content.to_ascii_lowercase();
            assert!(
                !lower.contains("pypdf") && !lower.contains("reportlab"),
                "skills/document-skills/pdf/SKILL.md must not reference unavailable Python `pypdf`/`reportlab` libraries"
            );
        }
    }
}

#[test]
fn cross_platform_windows_path_parsing_invariants() {
    // 1. Windows verbatim & UNC prefix stripping (runs unconditionally on Linux & Windows).
    assert_eq!(
        strip_windows_verbatim_prefix(Path::new(r"\\?\C:\workspace\report.docx")),
        PathBuf::from(r"C:\workspace\report.docx")
    );
    assert_eq!(
        strip_windows_verbatim_prefix(Path::new(r"\\?\UNC\fileserver\share\doc.pdf")),
        PathBuf::from(r"\\fileserver\share\doc.pdf")
    );

    // 2. Drive-relative path detection (e.g. `C:rel`, `C:..\escape`).
    assert!(is_windows_drive_relative_path(Path::new("C:rel")));
    assert!(is_windows_drive_relative_path(Path::new(r"C:..\escape")));
    assert!(is_windows_drive_relative_path(Path::new("D:")));
    assert!(!is_windows_drive_relative_path(Path::new(
        r"C:\tools\mock-craft-mcp.exe"
    )));
    assert!(!is_windows_drive_relative_path(Path::new(
        "C:/tools/mock-craft-mcp.exe"
    )));
    assert!(!is_windows_drive_relative_path(Path::new(
        "/usr/local/bin/mock-craft-mcp"
    )));

    // 3. Docker --mount CSV injection guard (commas, quotes, newlines).
    assert!(validate_docker_mount_path(Path::new("/tmp/safe_workspace")).is_ok());
    assert!(validate_docker_mount_path(Path::new("/tmp/evil,readonly=false")).is_err());
    assert!(validate_docker_mount_path(Path::new(r"C:\dir,src=/etc")).is_err());

    // 4. SemVer CLI discovery: 0.10.0 > 0.9.0, stable > prerelease, skips `.staging-*`.
    assert!(parse_semver_dir_key("0.10.0") > parse_semver_dir_key("0.9.0"));
    assert!(parse_semver_dir_key("1.0.0") > parse_semver_dir_key("1.0.0-alpha.10"));
    assert!(parse_semver_dir_key("1.0.0-alpha.10") > parse_semver_dir_key("1.0.0-alpha.2"));

    let tmp = TempDir::new().expect("tempdir");
    let app_dir = tmp.path().join("word");
    for ver in ["0.9.0", "0.10.0", "0.10.0-rc.1", ".staging-9.9.9"] {
        let dir = app_dir.join(ver);
        fs::create_dir_all(&dir).expect("mkdir ver");
        let bin_name = if cfg!(windows) {
            "wordcraft-cli.exe"
        } else {
            "wordcraft-cli"
        };
        fs::write(dir.join(bin_name), b"stub").expect("write stub bin");
    }
    let chosen = discover_highest_semver_cli(&app_dir, "wordcraft-cli")
        .expect("must discover highest stable semver CLI");
    assert!(
        chosen
            .to_string_lossy()
            .replace('\\', "/")
            .contains("/0.10.0/"),
        "expected 0.10.0 to win over 0.9.0, 0.10.0-rc.1, and .staging-9.9.9; got {}",
        chosen.display()
    );
}
