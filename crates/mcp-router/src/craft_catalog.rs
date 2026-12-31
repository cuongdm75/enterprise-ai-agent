//! Bundled Craft MCP tool catalog and bilingual metadata overrides.
//!
//! Embeds the live-verified 11-app Craft tool catalog (`craft_tools_catalog.json`)
//! and bilingual Vietnamese + English overrides (`craft_tool_overrides.toml`) via
//! `include_str!` so `ToolRegistry` can be seeded offline without spawning all 11
//! binaries first and `sync_tools` always benefits from curated base overrides.

use std::collections::HashSet;

use agent_mcp::{McpToolAnnotations, McpToolInfo};
use serde::Deserialize;
use serde_json::Value;

use crate::embedder::Embedder;
use crate::error::Result;
use crate::overrides::ToolOverrides;
use crate::registry::ToolRegistry;

const CRAFT_TOOLS_CATALOG_JSON: &str = include_str!("../assets/craft_tools_catalog.json");
const CRAFT_TOOL_OVERRIDES_TOML: &str = include_str!("../assets/craft_tool_overrides.toml");

#[derive(Debug, Deserialize)]
struct BundledCraftToolSpec {
    server_id: String,
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default, alias = "inputSchema")]
    input_schema: Value,
    #[serde(default)]
    annotations: Option<McpToolAnnotations>,
}

/// Returns all bundled live-verified Craft MCP tool specs as `(server_id, McpToolInfo)` pairs.
pub fn bundled_craft_tools() -> Result<Vec<(String, McpToolInfo)>> {
    let parsed: Vec<BundledCraftToolSpec> = serde_json::from_str(CRAFT_TOOLS_CATALOG_JSON)?;
    Ok(parsed
        .into_iter()
        .map(|spec| {
            (
                spec.server_id,
                McpToolInfo {
                    name: spec.name,
                    description: spec.description,
                    input_schema: spec.input_schema,
                    annotations: spec.annotations,
                },
            )
        })
        .collect())
}

/// Returns bundled Craft MCP tool specs filtered to the requested `servers` (case-insensitive).
pub fn bundled_craft_tools_for_servers<S: AsRef<str>>(
    servers: &[S],
) -> Result<Vec<(String, McpToolInfo)>> {
    let allowed: HashSet<String> = servers
        .iter()
        .map(|s| s.as_ref().trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if allowed.is_empty() {
        return Ok(Vec::new());
    }
    let all = bundled_craft_tools()?;
    Ok(all
        .into_iter()
        .filter(|(server_id, _)| allowed.contains(&server_id.to_ascii_lowercase()))
        .collect())
}

/// Parses and returns the bundled bilingual Craft [`ToolOverrides`].
pub fn bundled_craft_overrides() -> Result<ToolOverrides> {
    ToolOverrides::from_toml_str(CRAFT_TOOL_OVERRIDES_TOML)
}

impl ToolRegistry {
    /// Builds a [`ToolRegistry`] pre-seeded with all 11 bundled Craft apps and
    /// bundled bilingual [`ToolOverrides`].
    pub fn bundled_craft_registry(embedder: &dyn Embedder) -> Result<Self> {
        let tools = bundled_craft_tools()?;
        let overrides = bundled_craft_overrides()?;
        Self::build_from_tools_with_overrides(tools, embedder, Some(&overrides))
    }

    /// Builds a [`ToolRegistry`] pre-seeded with bundled Craft apps matching `servers`
    /// and bundled bilingual [`ToolOverrides`].
    pub fn bundled_craft_registry_for_servers<S: AsRef<str>>(
        servers: &[S],
        embedder: &dyn Embedder,
    ) -> Result<Self> {
        Self::bundled_craft_registry_for_servers_with_overrides(servers, embedder, None)
    }

    /// Builds a [`ToolRegistry`] pre-seeded with bundled Craft apps matching `servers`,
    /// layering optional `user_overrides` on top of [`bundled_craft_overrides`].
    pub fn bundled_craft_registry_for_servers_with_overrides<S: AsRef<str>>(
        servers: &[S],
        embedder: &dyn Embedder,
        user_overrides: Option<&ToolOverrides>,
    ) -> Result<Self> {
        let tools = bundled_craft_tools_for_servers(servers)?;
        let base_overrides = bundled_craft_overrides()?;
        let effective_overrides = match user_overrides {
            Some(user) => ToolOverrides::merge_layers(&base_overrides, user),
            None => base_overrides,
        };
        Self::build_from_tools_with_overrides(tools, embedder, Some(&effective_overrides))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::AppDomain;
    use crate::embedder::default_embedder;
    use crate::overrides::ToolOverride;

    #[test]
    fn bundled_catalog_and_overrides_cover_all_fifteen_craft_apps() {
        let tools = bundled_craft_tools().unwrap();
        assert_eq!(tools.len(), 310);

        let overrides = bundled_craft_overrides().unwrap();
        assert_eq!(overrides.len(), 233);

        let embedder = default_embedder();
        let registry = ToolRegistry::bundled_craft_registry(embedder.as_ref()).unwrap();
        assert_eq!(registry.len(), 310);
        assert_eq!(registry.embedder_dim, 384);

        for app in [
            "word",
            "grid",
            "deck",
            "mail",
            "note",
            "pdf",
            "cad",
            "fig",
            "photo",
            "film",
            "effect",
            "solid",
            "vector",
            "craft-anything",
            "zalo",
        ] {
            let count = registry.entries.iter().filter(|e| e.server_id == app).count();
            assert!(count > 0, "expected bundled tools for app `{app}`");
        }
        // Specialized apps outside AppDomain (currently `craft-anything`) are explicitly
        // allowlisted as `domain: None`; every other bundled Craft server (including `zalo`)
        // MUST map to an AppDomain.
        for entry in &registry.entries {
            if entry.server_id == "craft-anything" {
                assert!(
                    entry.domain.is_none(),
                    "expected non-AppDomain server `{}` tool `{}` to stay domain=None",
                    entry.server_id,
                    entry.full_name
                );
            } else {
                assert!(
                    entry.domain.is_some(),
                    "bundled Tier-1 Craft tool `{}` (server `{}`) must map to an AppDomain",
                    entry.full_name,
                    entry.server_id
                );
            }
        }

        // Core execution/lifecycle tools are marked core; discovery/UI tools are non-core.
        assert!(registry.get_entry("photo__command_run").unwrap().is_core);
        assert!(registry.get_entry("photo__doc_open").unwrap().is_core);
        assert!(!registry.get_entry("photo__command_list").unwrap().is_core);
        assert!(!registry.get_entry("photo__session_list").unwrap().is_core);
        assert!(!registry.get_entry("word__list_commands").unwrap().is_core);
        assert!(!registry.get_entry("grid__list_functions").unwrap().is_core);
        assert!(!registry.get_entry("fig__screenshot").unwrap().is_core);
        assert!(!registry.get_entry("word__click").unwrap().is_core);
        assert!(!registry.get_entry("word__key").unwrap().is_core);
        assert!(!registry.get_entry("deck__pointer").unwrap().is_core);
        assert!(!registry.get_entry("film__ui_click").unwrap().is_core);
        assert!(!registry.get_entry("mail__parity").unwrap().is_core);

        assert!(registry.get_entry("effect__execute_command").unwrap().is_core);
        assert!(registry.get_entry("effect__add_effect").unwrap().is_core);
        assert!(registry.get_entry("effect__add_keyframe").unwrap().is_core);
        assert!(registry.get_entry("effect__render_frame").unwrap().is_core);
        assert!(!registry.get_entry("effect__list_commands").unwrap().is_core);
        assert!(!registry.get_entry("effect__command_run").unwrap().is_core);
        assert!(!registry.get_entry("effect__command_batch").unwrap().is_core);
        assert!(!registry.get_entry("effect__render_preview").unwrap().is_core);
        assert!(registry.get_entry("effect__run_script").unwrap().is_destructive);
        assert!(registry.get_entry("effect__script_ui").unwrap().is_destructive);
        assert_eq!(
            registry.get_entry("effect__doc_inspect").unwrap().domain,
            Some(AppDomain::Effect)
        );

        assert!(registry.get_entry("mail__send_message").unwrap().is_destructive);
        assert_eq!(
            registry.get_entry("grid__write_range").unwrap().domain,
            Some(AppDomain::Excel)
        );

        // Zalo domain mapping, core flags, and destructive flags cover all 13 bundled tools.
        let zalo_entries: Vec<_> = registry
            .entries
            .iter()
            .filter(|e| e.server_id == "zalo")
            .collect();
        assert_eq!(zalo_entries.len(), 13);
        assert!(zalo_entries.iter().all(|e| e.domain == Some(AppDomain::Zalo)));
        for core in [
            "zalo__zalo_status",
            "zalo__zalo_list_threads",
            "zalo__zalo_list_unread",
            "zalo__zalo_get_messages",
            "zalo__zalo_search_messages",
            "zalo__zalo_send_message",
            "zalo__zalo_send_file",
            "zalo__zalo_schedule_message",
        ] {
            assert!(
                registry.get_entry(core).unwrap().is_core,
                "expected {core} to be is_core"
            );
        }
        for non_core in [
            "zalo__zalo_list_scheduled",
            "zalo__zalo_cancel_scheduled",
            "zalo__zalo_mark_read",
            "zalo__zalo_privacy",
            "zalo__zalo_configure_autoreply",
        ] {
            assert!(
                !registry.get_entry(non_core).unwrap().is_core,
                "expected {non_core} to be non-core"
            );
        }
        for dest in [
            "zalo__zalo_send_message",
            "zalo__zalo_send_file",
            "zalo__zalo_schedule_message",
            "zalo__zalo_cancel_scheduled",
            "zalo__zalo_mark_read",
            "zalo__zalo_configure_autoreply",
            "zalo__zalo_privacy",
        ] {
            assert!(
                registry.get_entry(dest).unwrap().is_destructive,
                "expected {dest} to be is_destructive"
            );
        }
        for ro in [
            "zalo__zalo_status",
            "zalo__zalo_list_threads",
            "zalo__zalo_get_messages",
            "zalo__zalo_search_messages",
            "zalo__zalo_list_unread",
            "zalo__zalo_list_scheduled",
        ] {
            assert!(
                !registry.get_entry(ro).unwrap().is_destructive,
                "expected {ro} to be non-destructive"
            );
        }
    }

    #[test]
    fn bundled_craft_registry_for_servers_filters_cleanly_and_layers_user_overrides() {
        let embedder = default_embedder();
        let filtered =
            ToolRegistry::bundled_craft_registry_for_servers(&["photo", "word"], embedder.as_ref())
                .unwrap();
        assert_eq!(filtered.len(), 39);
        assert!(filtered
            .entries
            .iter()
            .all(|e| e.server_id == "photo" || e.server_id == "word"));

        let empty =
            ToolRegistry::bundled_craft_registry_for_servers(&["nonexistent"], embedder.as_ref())
                .unwrap();
        assert!(empty.is_empty());

        let mut user = ToolOverrides::default();
        user.tools.insert(
            "photo__doc_open".to_string(),
            ToolOverride {
                append_description: Some("Custom user photo hint.".to_string()),
                tags: vec!["custom-user-tag".to_string()],
                ..Default::default()
            },
        );
        let layered = ToolRegistry::bundled_craft_registry_for_servers_with_overrides(
            &["photo"],
            embedder.as_ref(),
            Some(&user),
        )
        .unwrap();
        let entry = layered.get_entry("photo__doc_open").unwrap();
        assert!(entry.description.contains("Custom user photo hint."));
        assert!(entry.tags.iter().any(|t| t == "custom-user-tag"));
        assert!(entry.tags.iter().any(|t| t == "photocraft"));
        assert!(entry.is_core);
    }
}
