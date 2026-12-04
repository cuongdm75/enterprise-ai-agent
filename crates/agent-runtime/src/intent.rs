use std::collections::{BTreeMap, BTreeSet};

use agent_types::{McpServerConfig, Role};

use crate::roles::role_packs;

const KEYWORD_RULES: &[(&str, &[&str])] = &[
    (
        "cad",
        &[
            "bản vẽ",
            "ban ve",
            "cad",
            "dwg",
            "dxf",
            "mặt bằng",
            "mat bang",
            "khối lượng",
            "khoi luong",
        ],
    ),
    (
        "solid",
        &[
            "3d",
            "solid",
            "lắp ráp",
            "lap rap",
            "bom",
            "chi tiết máy",
            "chi tiet may",
        ],
    ),
    ("photo", &["ảnh", "anh", "photo", "resize", "crop"]),
    ("vector", &["vector", "svg", "logo", "banner", "icon"]),
    (
        "film",
        &["video", "phim", "phụ đề", "phu de", "subtitle", "clip"],
    ),
    ("fig", &["figma", "mockup", "frame", "ui"]),
    ("deck", &["slide", "deck", "thuyết trình", "thuyet trinh"]),
    ("pdf", &["pdf", "báo giá", "bao gia", "hóa đơn", "hoa don"]),
    (
        "grid",
        &[
            "bảng tính",
            "bang tinh",
            "excel",
            "xlsx",
            "csv",
            "dự toán",
            "du toan",
        ],
    ),
    ("word", &["word", "báo cáo", "bao cao", "docx"]),
    ("mail", &["email", "mail", "thư", "thu"]),
    ("note", &["ghi chú", "ghi chu", "note"]),
];

fn contains_keyword(haystack: &str, kw: &str) -> bool {
    if kw.len() <= 3 && kw.is_ascii() {
        // Match short ASCII tokens on non-alphanumeric boundaries to avoid substring false hits.
        let bytes = haystack.as_bytes();
        let kw_bytes = kw.as_bytes();
        let mut idx = 0usize;
        while let Some(rel) = haystack[idx..].find(kw) {
            let start = idx + rel;
            let end = start + kw_bytes.len();
            let left_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
            let right_ok = end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
            if left_ok && right_ok {
                return true;
            }
            idx = start + 1;
        }
        false
    } else {
        haystack.contains(kw)
    }
}

pub fn route_chat_servers(
    prompt: &str,
    roles: &[Role],
    configured: &BTreeMap<String, McpServerConfig>,
) -> Vec<String> {
    let lower = prompt.to_lowercase();
    let mut selected: Vec<String> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();

    for (server, keywords) in KEYWORD_RULES {
        if configured.contains_key(*server)
            && keywords.iter().any(|kw| contains_keyword(&lower, kw))
            && seen.insert((*server).to_string())
        {
            selected.push((*server).to_string());
        }
    }

    if selected.is_empty() {
        let packs = role_packs();
        for role in roles {
            if let Some(pack) = packs.iter().find(|p| p.role == *role) {
                for app in &pack.apps {
                    if configured.contains_key(app) && seen.insert(app.clone()) {
                        selected.push(app.clone());
                    }
                }
            }
        }
    }

    if selected.is_empty() {
        for app in ["pdf", "grid", "word", "mail"] {
            if configured.contains_key(app) && seen.insert(app.to_string()) {
                selected.push(app.to_string());
            }
        }
    }

    if seen.insert("board".to_string()) {
        selected.push("board".to_string());
    }

    for (name, srv) in configured {
        if srv.is_business && srv.enabled && seen.insert(name.clone()) {
            selected.push(name.clone());
        }
    }

    selected
}

#[cfg(test)]
mod tests {
    use super::*;

    fn configured_all() -> BTreeMap<String, McpServerConfig> {
        let mut map = BTreeMap::new();
        for s in [
            "pdf", "grid", "word", "mail", "deck", "note", "cad", "solid", "photo", "vector",
            "fig", "film",
        ] {
            map.insert(
                s.to_string(),
                McpServerConfig::stdio("mock", vec!["--app".into(), s.into()]),
            );
        }
        let mut jira = McpServerConfig::http("http://127.0.0.1:9999/mcp", Default::default());
        jira.enabled = true;
        map.insert("jira".to_string(), jira);
        map
    }

    #[test]
    fn matches_cad_and_grid_from_prompt() {
        let cfg = configured_all();
        let servers = route_chat_servers(
            "Kiểm tra bản vẽ mặt bằng và lập bảng tính khối lượng",
            &[Role::Office],
            &cfg,
        );
        assert!(servers.contains(&"cad".to_string()));
        assert!(servers.contains(&"grid".to_string()));
        assert!(servers.contains(&"board".to_string()));
        assert!(servers.contains(&"jira".to_string()));
        assert!(!servers.contains(&"film".to_string()));
    }

    #[test]
    fn falls_back_to_role_apps_when_no_keyword_matches() {
        let cfg = configured_all();
        let servers = route_chat_servers("Xin chào, tóm tắt giúp tôi", &[Role::Designer], &cfg);
        assert!(servers.contains(&"photo".to_string()));
        assert!(servers.contains(&"vector".to_string()));
        assert!(servers.contains(&"film".to_string()));
        assert!(!servers.contains(&"cad".to_string()));
    }

    #[test]
    fn falls_back_to_core_four_when_no_roles() {
        let cfg = configured_all();
        let servers = route_chat_servers("Làm giúp việc này", &[], &cfg);
        for app in ["pdf", "grid", "word", "mail", "board"] {
            assert!(servers.contains(&app.to_string()), "missing {app}");
        }
    }
}
