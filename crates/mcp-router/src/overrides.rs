//! Per-tool metadata overrides loaded from `tool_overrides.toml`.
//!
//! Allows operators to patch vague MCP tool descriptions, add bilingual
//! English/Vietnamese keywords/tags, override domain classification, or adjust
//! `is_core` / `is_destructive` flags before building `tools_index.bin`.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::domain::AppDomain;
use crate::error::{Result, RouterError};
use crate::registry::{ToolRegistry, split_namespaced};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Turn-1 exposure tier controlling whether a tool is exposed by default,
/// reserved for targeted stateless patches, or hidden behind an explicit escape hatch.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolExposureTier {
    /// Exposed by default during Turn-1 retrieval.
    #[default]
    Default,
    /// Targeted semantic patch tool (stateless, path-based).
    Patch,
    /// Raw Craft MCP tool hidden at Turn 1 until explicitly unlocked via escape hatch.
    EscapeHatch,
}

/// Returns the default [`ToolExposureTier`] for tools belonging to `server_id`.
///
/// Raw `word__*`, `grid__*`, `deck__*`, and `pdf__*` MCP tools default to
/// [`ToolExposureTier::EscapeHatch`] so Turn 1 prioritizes atomic high-level builders.
pub fn default_exposure_tier_for_server(server_id: &str) -> ToolExposureTier {
    match server_id.trim().to_ascii_lowercase().as_str() {
        "word" | "grid" | "deck" | "pdf" => ToolExposureTier::EscapeHatch,
        _ => ToolExposureTier::Default,
    }
}

/// Metadata patch applied to a matching tool during [`ToolRegistry`] indexing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolOverride {
    /// Replacement description (takes precedence over server-advertised description).
    #[serde(default)]
    pub description: Option<String>,
    /// Additional text appended to the description (after `description` replacement, if any).
    #[serde(default)]
    pub append_description: Option<String>,
    /// Extra tags/keywords merged with (or replacing) auto-extracted tags.
    #[serde(default)]
    pub tags: Vec<String>,
    /// When `true`, replaces auto-extracted tags with `tags` instead of merging.
    #[serde(default)]
    pub replace_tags: bool,
    /// Optional override for [`crate::registry::ToolIndexEntry::is_core`].
    #[serde(default)]
    pub is_core: Option<bool>,
    /// Optional override for [`crate::registry::ToolIndexEntry::is_destructive`].
    #[serde(default)]
    pub is_destructive: Option<bool>,
    /// Optional override for [`crate::registry::ToolIndexEntry::domain`].
    #[serde(default)]
    pub domain: Option<AppDomain>,
    /// Optional override for [`crate::registry::ToolIndexEntry::exposure_tier`].
    #[serde(default)]
    pub exposure_tier: Option<ToolExposureTier>,
    /// When `true`, this override is stored for an uninstalled app and ignored
    /// during indexing until activated via [`ToolOverrides::activate_app_overrides`].
    #[serde(default, skip_serializing_if = "is_false")]
    pub dormant: bool,
}

fn is_false(v: &bool) -> bool {
    !*v
}

/// Collection of [`ToolOverride`] entries keyed by `<server>__<tool>` (or raw `<tool>`).
///
/// Supports TOML tables under `[tools."<server>__<tool>"]` as well as the
/// `[overrides."<server>__<tool>"]` alias.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolOverrides {
    /// Map from tool identifier (`<server>__<tool>` or `<tool>`) to override patch.
    #[serde(default, alias = "overrides")]
    pub tools: BTreeMap<String, ToolOverride>,
}

impl ToolOverrides {
    /// Parses [`ToolOverrides`] from a TOML string.
    pub fn from_toml_str(raw: &str) -> Result<Self> {
        Ok(toml::from_str(raw)?)
    }

    /// Loads and parses [`ToolOverrides`] from a TOML file on disk.
    pub fn load_from_path(path: &Path) -> Result<Self> {
        let raw = fs::read_to_string(path)?;
        Self::from_toml_str(&raw)
    }

    /// Serializes [`ToolOverrides`] to a pretty-printed TOML string.
    pub fn to_toml_string(&self) -> Result<String> {
        Ok(toml::to_string_pretty(self)?)
    }

    /// Atomically persists [`ToolOverrides`] to `path` (create parent dirs, write temp file,
    /// `sync_all`, and rename into place).
    pub fn save_to_path(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        let encoded = self.to_toml_string()?;
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("tool_overrides.toml");
        let tmp_name = format!(".{file_name}.tmp.{}.{seq}", std::process::id());
        let tmp_path = path.with_file_name(tmp_name);

        let write_result = (|| -> Result<()> {
            let mut file = fs::File::create(&tmp_path)?;
            file.write_all(encoded.as_bytes())?;
            file.sync_all()?;
            Ok(())
        })();

        if let Err(err) = write_result {
            let _ = fs::remove_file(&tmp_path);
            return Err(err);
        }

        if let Err(err) = fs::rename(&tmp_path, path) {
            let _ = fs::remove_file(&tmp_path);
            return Err(RouterError::Io(err));
        }

        Ok(())
    }

    /// Merges learned routing improvements into the [`ToolOverride`] entry for `full_name`,
    /// creating it if absent.
    ///
    /// Deduplicates `proposed_tags` case-insensitively (trimmed, skipping empty items) against
    /// existing `ov.tags` and returns `(added_tags, desc_updated)`. If
    /// `proposed_append_description` contains non-empty trimmed text not already present as a
    /// case-insensitive substring in `ov.append_description`, sets or appends it with `" "`.
    pub fn merge_improvement(
        &mut self,
        full_name: &str,
        proposed_tags: &[String],
        proposed_append_description: Option<&str>,
    ) -> (Vec<String>, bool) {
        let ov = self.tools.entry(full_name.to_string()).or_default();

        let mut seen_tags: HashSet<String> = ov
            .tags
            .iter()
            .map(|t| t.trim().to_lowercase())
            .filter(|t| !t.is_empty())
            .collect();
        let mut added_tags = Vec::new();
        for tag in proposed_tags {
            let trimmed = tag.trim();
            if trimmed.is_empty() {
                continue;
            }
            let key = trimmed.to_lowercase();
            if seen_tags.insert(key) {
                let owned = trimmed.to_string();
                ov.tags.push(owned.clone());
                added_tags.push(owned);
            }
        }

        let mut desc_updated = false;
        if let Some(raw_desc) = proposed_append_description {
            let trimmed = raw_desc.trim();
            if !trimmed.is_empty() {
                let needle = trimmed.to_lowercase();
                match ov.append_description.as_mut() {
                    Some(existing) if !existing.trim().is_empty() => {
                        if !existing.to_lowercase().contains(&needle) {
                            let base = existing.trim_end();
                            *existing = format!("{base} {trimmed}");
                            desc_updated = true;
                        }
                    }
                    _ => {
                        ov.append_description = Some(trimmed.to_string());
                        desc_updated = true;
                    }
                }
            }
        }

        (added_tags, desc_updated)
    }

    /// Layers `user` overrides on top of `base` overrides without mutating either input.
    ///
    /// Entries only in `base` or only in `user` are preserved. When a tool key exists in
    /// both layers, `user`'s `description`, `is_core`, `is_destructive`, and `domain` override
    /// `base`'s when `Some(...)`, `user.append_description` is appended if novel, and
    /// `user.tags` are merged case-insensitively (or replace `base.tags` when
    /// `user.replace_tags` is `true`).
    pub fn merge_layers(base: &Self, user: &Self) -> Self {
        let mut merged = base.clone();
        for (full_name, user_ov) in &user.tools {
            if user_ov.replace_tags {
                {
                    let entry = merged.tools.entry(full_name.clone()).or_default();
                    entry.tags = deduplicate_tags_preserve_case(&user_ov.tags);
                    entry.replace_tags = true;
                }
                merged.merge_improvement(
                    full_name,
                    &[],
                    user_ov.append_description.as_deref(),
                );
            } else {
                merged.merge_improvement(
                    full_name,
                    &user_ov.tags,
                    user_ov.append_description.as_deref(),
                );
            }

            if let Some(entry) = merged.tools.get_mut(full_name) {
                if let Some(desc) = &user_ov.description {
                    entry.description = Some(desc.clone());
                }
                if user_ov.is_core.is_some() {
                    entry.is_core = user_ov.is_core;
                }
                if user_ov.is_destructive.is_some() {
                    entry.is_destructive = user_ov.is_destructive;
                }
                if user_ov.domain.is_some() {
                    entry.domain = user_ov.domain;
                }
                if user_ov.exposure_tier.is_some() {
                    entry.exposure_tier = user_ov.exposure_tier;
                }
                entry.dormant = user_ov.dormant;
            }
        }
        merged
    }

    /// Returns `true` if no tool overrides are configured.
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    /// Returns the number of configured override entries.
    pub fn len(&self) -> usize {
        self.tools.len()
    }

    /// Looks up an override by exact `full_name` (`<server>__<tool>`) first,
    /// falling back to `raw_name` (`<tool>`), including dormant entries.
    pub fn get(&self, full_name: &str, raw_name: &str) -> Option<&ToolOverride> {
        self.tools
            .get(full_name)
            .or_else(|| self.tools.get(raw_name))
    }

    /// Looks up an active (non-dormant) override by exact `full_name` first,
    /// falling back to `raw_name`. Returns `None` if the matching entry is dormant.
    pub fn get_active(&self, full_name: &str, raw_name: &str) -> Option<&ToolOverride> {
        self.get(full_name, raw_name).filter(|ov| !ov.dormant)
    }

    /// Activates all dormant overrides belonging to `app_name` (setting `dormant = false`).
    ///
    /// Matches overrides whose `<server>__<tool>` key prefix matches `app_name`
    /// (case-insensitively or via [`AppDomain`] alias equivalence), or whose explicit
    /// `domain` matches `AppDomain::parse_alias(app_name)`.
    /// Returns the number of overrides transitioned from dormant to active.
    pub fn activate_app_overrides(&mut self, app_name: &str) -> usize {
        self.set_app_dormant_state(app_name, false)
    }

    /// Marks all active overrides belonging to `app_name` as dormant (`dormant = true`).
    /// Returns the number of overrides transitioned from active to dormant.
    pub fn deactivate_app_overrides(&mut self, app_name: &str) -> usize {
        self.set_app_dormant_state(app_name, true)
    }

    /// Returns the number of currently dormant override entries.
    pub fn dormant_count(&self) -> usize {
        self.tools.values().filter(|ov| ov.dormant).count()
    }

    fn set_app_dormant_state(&mut self, app_name: &str, target_dormant: bool) -> usize {
        let norm = app_name.trim().to_ascii_lowercase();
        if norm.is_empty() {
            return 0;
        }
        let target_domain = AppDomain::parse_alias(&norm);
        let norm_compact = norm.replace(['-', '_'], "");
        let mut changed = 0usize;

        for (key, ov) in &mut self.tools {
            if ov.dormant == target_dormant {
                continue;
            }
            let prefix_matches = split_namespaced(key).is_some_and(|(srv, _)| {
                let srv_norm = srv.trim().to_ascii_lowercase();
                if srv_norm == norm || srv_norm.replace(['-', '_'], "") == norm_compact {
                    return true;
                }
                target_domain.is_some() && AppDomain::from_server_id(&srv_norm) == target_domain
            });
            let domain_matches = target_domain.is_some() && ov.domain == target_domain;

            if prefix_matches || domain_matches {
                ov.dormant = target_dormant;
                changed += 1;
            }
        }

        changed
    }

    /// Counts how many entries in `registry` match an active (non-dormant) override in `self`.
    pub fn count_matching(&self, registry: &ToolRegistry) -> usize {
        if self.is_empty() {
            return 0;
        }
        registry
            .entries
            .iter()
            .filter(|entry| self.get_active(&entry.full_name, &entry.raw_name).is_some())
            .count()
    }
}

fn deduplicate_tags_preserve_case(tags: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for tag in tags {
        let trimmed = tag.trim();
        if trimmed.is_empty() {
            continue;
        }
        if seen.insert(trimmed.to_lowercase()) {
            out.push(trimmed.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embedder::default_embedder;
    use agent_mcp::McpToolInfo;
    use serde_json::json;
    use tempfile::TempDir;

    #[test]
    fn parses_tools_and_overrides_alias_from_toml() {
        let toml_tools = r#"
[tools."grid__write_range"]
description = "Ghi dữ liệu vào vùng ô Excel"
append_description = "Hỗ trợ công thức và bảng tính."
tags = ["bang tinh", "nhap lieu", ".xlsx"]
replace_tags = false
is_core = true
is_destructive = false
domain = "excel"

[tools."raw_only_tool"]
append_description = "Fallback by raw name."
tags = ["custom"]
replace_tags = true
"#;
        let parsed = ToolOverrides::from_toml_str(toml_tools).unwrap();
        assert!(!parsed.is_empty());
        assert_eq!(parsed.len(), 2);

        let ov = parsed.get("grid__write_range", "write_range").unwrap();
        assert_eq!(ov.description.as_deref(), Some("Ghi dữ liệu vào vùng ô Excel"));
        assert_eq!(
            ov.append_description.as_deref(),
            Some("Hỗ trợ công thức và bảng tính.")
        );
        assert_eq!(ov.tags, vec!["bang tinh", "nhap lieu", ".xlsx"]);
        assert!(!ov.replace_tags);
        assert_eq!(ov.is_core, Some(true));
        assert_eq!(ov.is_destructive, Some(false));
        assert_eq!(ov.domain, Some(AppDomain::Excel));

        // Exact full_name match takes precedence; raw_name acts as fallback.
        let fallback = parsed.get("word__raw_only_tool", "raw_only_tool").unwrap();
        assert!(fallback.replace_tags);
        assert_eq!(fallback.tags, vec!["custom"]);
        assert!(parsed.get("word__other", "other").is_none());

        let toml_alias = r#"
[overrides."word__insert_table"]
description = "Chèn bảng biểu vào tài liệu Word"
tags = ["bang bieu", "docx"]
domain = "word"
"#;
        let parsed_alias = ToolOverrides::from_toml_str(toml_alias).unwrap();
        assert_eq!(parsed_alias.len(), 1);
        let word_ov = parsed_alias
            .get("word__insert_table", "insert_table")
            .unwrap();
        assert_eq!(word_ov.domain, Some(AppDomain::Word));
        assert_eq!(
            word_ov.description.as_deref(),
            Some("Chèn bảng biểu vào tài liệu Word")
        );
    }

    #[test]
    fn empty_and_invalid_toml_handling() {
        let empty = ToolOverrides::from_toml_str("").unwrap();
        assert!(empty.is_empty());
        assert_eq!(empty.len(), 0);

        let bad_toml = "[tools.\"unterminated";
        let err = ToolOverrides::from_toml_str(bad_toml).unwrap_err();
        assert!(matches!(err, crate::error::RouterError::Toml(_)));
    }

    #[test]
    fn load_from_path_and_count_matching_registry_entries() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("tool_overrides.toml");
        fs::write(
            &path,
            r#"
[tools."grid__write_range"]
append_description = "Ghi vùng ô nhanh"

[tools."nonexistent__tool"]
description = "Not in registry"
"#,
        )
        .unwrap();

        let overrides = ToolOverrides::load_from_path(&path).unwrap();
        assert_eq!(overrides.len(), 2);

        let embedder = default_embedder();
        let registry = ToolRegistry::build_from_tools(
            vec![
                (
                    "grid".to_string(),
                    McpToolInfo {
                        name: "write_range".to_string(),
                        description: "Write values to a range".to_string(),
                        input_schema: json!({ "type": "object", "properties": {} }),
                        annotations: None,
                    },
                ),
                (
                    "word".to_string(),
                    McpToolInfo {
                        name: "read_document".to_string(),
                        description: "Read a Word document".to_string(),
                        input_schema: json!({ "type": "object", "properties": {} }),
                        annotations: None,
                    },
                ),
            ],
            embedder.as_ref(),
        )
        .unwrap();

        assert_eq!(overrides.count_matching(&registry), 1);
    }

    #[test]
    fn to_toml_string_and_save_to_path_roundtrip() {
        let mut overrides = ToolOverrides::default();
        overrides.tools.insert(
            "pdf__extract_tables".to_string(),
            ToolOverride {
                description: Some("Extract invoice tables from PDF".to_string()),
                append_description: Some("Hỗ trợ trích xuất bảng hóa đơn.".to_string()),
                tags: vec!["hóa đơn".to_string(), "invoice".to_string()],
                replace_tags: false,
                is_core: Some(true),
                is_destructive: Some(false),
                domain: Some(AppDomain::Pdf),
                exposure_tier: None,
                dormant: false,
            },
        );

        let toml_text = overrides.to_toml_string().unwrap();
        let reparsed = ToolOverrides::from_toml_str(&toml_text).unwrap();
        assert_eq!(reparsed, overrides);

        let dir = TempDir::new().unwrap();
        let nested_path = dir.path().join("nested").join("cfg").join("tool_overrides.toml");
        overrides.save_to_path(&nested_path).unwrap();
        assert!(nested_path.exists());

        let loaded = ToolOverrides::load_from_path(&nested_path).unwrap();
        assert_eq!(loaded, overrides);

        // Overwrite existing file atomically and confirm no leftover .tmp files.
        overrides.merge_improvement(
            "pdf__extract_tables",
            &["bang bieu".to_string()],
            Some("Supports multi-page tables."),
        );
        overrides.save_to_path(&nested_path).unwrap();
        let reloaded = ToolOverrides::load_from_path(&nested_path).unwrap();
        assert_eq!(reloaded, overrides);

        let parent = nested_path.parent().unwrap();
        let leftovers: Vec<_> = fs::read_dir(parent)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
            .collect();
        assert!(leftovers.is_empty());
    }

    #[test]
    fn merge_improvement_deduplicates_tags_and_description() {
        let mut overrides = ToolOverrides::default();

        // First merge creates entry, trims tags, skips empty, and sets append_description.
        let (added1, desc1) = overrides.merge_improvement(
            "grid__write_range",
            &[
                "  ".to_string(),
                " Hóa đơn ".to_string(),
                "hóa đơn".to_string(),
                "Invoice".to_string(),
            ],
            Some("  Dùng cho bảng tính Excel.  "),
        );
        assert_eq!(added1, vec!["Hóa đơn".to_string(), "Invoice".to_string()]);
        assert!(desc1);

        let ov = overrides.get("grid__write_range", "write_range").unwrap();
        assert_eq!(ov.tags, vec!["Hóa đơn", "Invoice"]);
        assert_eq!(
            ov.append_description.as_deref(),
            Some("Dùng cho bảng tính Excel.")
        );

        // Second merge ignores case-insensitive duplicate tags & substring description.
        let (added2, desc2) = overrides.merge_improvement(
            "grid__write_range",
            &[
                "INVOICE".to_string(),
                "HÓA ĐƠN".to_string(),
                "  bảng kê  ".to_string(),
                "".to_string(),
            ],
            Some("bảng tính excel"),
        );
        assert_eq!(added2, vec!["bảng kê".to_string()]);
        assert!(!desc2);

        // Third merge with novel description appends with a single space.
        let (added3, desc3) = overrides.merge_improvement(
            "grid__write_range",
            &["Bảng Kê".to_string()],
            Some("Hỗ trợ công thức tài chính."),
        );
        assert!(added3.is_empty());
        assert!(desc3);

        let ov = overrides.get("grid__write_range", "write_range").unwrap();
        assert_eq!(ov.tags, vec!["Hóa đơn", "Invoice", "bảng kê"]);
        assert_eq!(
            ov.append_description.as_deref(),
            Some("Dùng cho bảng tính Excel. Hỗ trợ công thức tài chính.")
        );

        // Empty/whitespace or None description never marks desc_updated.
        let (added4, desc4) =
            overrides.merge_improvement("grid__write_range", &[], Some("   "));
        assert!(added4.is_empty());
        assert!(!desc4);
    }

    #[test]
    fn merge_layers_preserves_base_and_applies_user_precedence() {
        let mut base = ToolOverrides::default();
        base.tools.insert(
            "photo__doc_open".to_string(),
            ToolOverride {
                description: Some("Base open photo".to_string()),
                append_description: Some("Base hint.".to_string()),
                tags: vec!["photo".to_string(), "ảnh".to_string()],
                replace_tags: false,
                is_core: Some(true),
                is_destructive: Some(false),
                domain: Some(AppDomain::Photo),
                exposure_tier: None,
                dormant: false,
            },
        );
        base.tools.insert(
            "word__new_document".to_string(),
            ToolOverride {
                append_description: Some("Base word hint.".to_string()),
                tags: vec!["word".to_string()],
                is_core: Some(true),
                ..Default::default()
            },
        );

        let mut user = ToolOverrides::default();
        user.tools.insert(
            "photo__doc_open".to_string(),
            ToolOverride {
                description: None,
                append_description: Some("User custom hint.".to_string()),
                tags: vec!["Ảnh".to_string(), "psd".to_string()],
                replace_tags: false,
                is_core: Some(false),
                is_destructive: None,
                domain: None,
                exposure_tier: None,
                dormant: false,
            },
        );
        user.tools.insert(
            "custom__tool".to_string(),
            ToolOverride {
                description: Some("User only tool".to_string()),
                tags: vec!["custom".to_string()],
                replace_tags: true,
                ..Default::default()
            },
        );

        let merged = ToolOverrides::merge_layers(&base, &user);
        assert_eq!(merged.len(), 3);
        assert!(merged.tools.contains_key("word__new_document"));
        assert!(merged.tools.contains_key("custom__tool"));

        let photo = merged.tools.get("photo__doc_open").unwrap();
        assert_eq!(photo.description.as_deref(), Some("Base open photo"));
        assert_eq!(
            photo.append_description.as_deref(),
            Some("Base hint. User custom hint.")
        );
        assert_eq!(photo.tags, vec!["photo", "ảnh", "psd"]);
        assert_eq!(photo.is_core, Some(false));
        assert_eq!(photo.is_destructive, Some(false));
        assert_eq!(photo.domain, Some(AppDomain::Photo));
    }

    #[test]
    fn dormant_overrides_roundtrip_skip_until_activated() {
        let raw_toml = r#"
[tools."grid__write_range"]
description = "Dormant Excel patch"
tags = ["dormant_boq"]
domain = "excel"
dormant = true

[tools."word__read_document"]
description = "Active Word patch"
tags = ["active_word"]
domain = "word"
"#;
        let mut overrides = ToolOverrides::from_toml_str(raw_toml).unwrap();
        assert_eq!(overrides.dormant_count(), 1);
        assert!(overrides.get("grid__write_range", "write_range").is_some());
        assert!(overrides.get_active("grid__write_range", "write_range").is_none());
        assert!(overrides.get_active("word__read_document", "read_document").is_some());

        // Roundtrip TOML preserves dormant = true and omits dormant = false.
        let encoded = overrides.to_toml_string().unwrap();
        assert!(encoded.contains("dormant = true"));
        let reparsed = ToolOverrides::from_toml_str(&encoded).unwrap();
        assert_eq!(reparsed, overrides);

        // Building registry ignores dormant override while applying active override.
        let embedder = default_embedder();
        let tools = vec![
            (
                "grid".to_string(),
                McpToolInfo {
                    name: "write_range".to_string(),
                    description: "Original write range".to_string(),
                    input_schema: json!({ "type": "object", "properties": {} }),
                    annotations: None,
                },
            ),
            (
                "word".to_string(),
                McpToolInfo {
                    name: "read_document".to_string(),
                    description: "Original read document".to_string(),
                    input_schema: json!({ "type": "object", "properties": {} }),
                    annotations: None,
                },
            ),
        ];

        let reg_before = ToolRegistry::build_from_tools_with_overrides(
            tools.clone(),
            embedder.as_ref(),
            Some(&overrides),
        )
        .unwrap();
        assert_eq!(overrides.count_matching(&reg_before), 1);
        assert_eq!(
            reg_before.get_entry("grid__write_range").unwrap().description,
            "Original write range"
        );
        assert_eq!(
            reg_before.get_entry("word__read_document").unwrap().description,
            "Active Word patch"
        );

        // Activate using domain alias ("excel") or server id ("grid").
        let activated = overrides.activate_app_overrides("excel");
        assert_eq!(activated, 1);
        assert_eq!(overrides.dormant_count(), 0);
        // Second call is idempotent.
        assert_eq!(overrides.activate_app_overrides("grid"), 0);

        let reg_after = ToolRegistry::build_from_tools_with_overrides(
            tools,
            embedder.as_ref(),
            Some(&overrides),
        )
        .unwrap();
        assert_eq!(overrides.count_matching(&reg_after), 2);
        assert_eq!(
            reg_after.get_entry("grid__write_range").unwrap().description,
            "Dormant Excel patch"
        );
    }
}
