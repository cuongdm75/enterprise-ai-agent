use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::{Result, Storage, parse_dt};

const RESEARCH_PROVIDER_COLS: &str =
    "provider_id, enabled, endpoint_url, priority, default_ttl_hours, updated_at";

/// Non-secret configuration record for a web research search provider persisted in
/// `eaa_system.db` (`research_providers`).
///
/// API keys are NEVER stored in SQLite; they live exclusively in OS Keychain via
/// [`crate::secrets`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResearchProviderRecord {
    pub provider_id: String,
    pub enabled: bool,
    pub endpoint_url: Option<String>,
    pub priority: i64,
    pub default_ttl_hours: i64,
    pub updated_at: DateTime<Utc>,
}

pub(crate) fn seed_default_research_providers(conn: &Connection) -> Result<()> {
    let now = Utc::now().to_rfc3339();
    let defaults: &[(&str, i64, Option<&str>, i64, i64)] = &[
        ("browser", 1, None, 50, 24),
        ("duckduckgo", 1, None, 100, 24),
        ("searxng", 0, None, 40, 24),
        ("tavily", 0, None, 10, 24),
        ("exa", 0, None, 20, 24),
        ("brave", 0, None, 30, 24),
    ];

    let mut stmt = conn.prepare(
        r#"
        INSERT OR IGNORE INTO research_providers (
            provider_id, enabled, endpoint_url, priority, default_ttl_hours, updated_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
        "#,
    )?;
    for &(provider_id, enabled, endpoint_url, priority, default_ttl_hours) in defaults {
        stmt.execute(params![
            provider_id,
            enabled,
            endpoint_url,
            priority,
            default_ttl_hours,
            &now
        ])?;
    }
    Ok(())
}

impl Storage {
    /// Lists all configured web research search providers ordered by `priority ASC, provider_id ASC`.
    pub fn list_research_providers(&self) -> Result<Vec<ResearchProviderRecord>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {RESEARCH_PROVIDER_COLS} FROM research_providers \
             ORDER BY priority ASC, provider_id ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], row_to_research_provider)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Fetches a single web research provider configuration by `provider_id`.
    pub fn get_research_provider(
        &self,
        provider_id: &str,
    ) -> Result<Option<ResearchProviderRecord>> {
        let normalized = provider_id.trim().to_ascii_lowercase();
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {RESEARCH_PROVIDER_COLS} FROM research_providers WHERE provider_id = ?1"
        );
        let row = conn
            .query_row(&sql, params![normalized], row_to_research_provider)
            .optional()?;
        Ok(row)
    }

    /// Inserts or updates a non-secret web research provider configuration in `eaa_system.db`.
    pub fn upsert_research_provider(&self, record: &ResearchProviderRecord) -> Result<()> {
        let normalized_id = record.provider_id.trim().to_ascii_lowercase();
        let endpoint = record
            .endpoint_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let ttl = record.default_ttl_hours.max(1);
        let conn = self.lock_conn()?;
        conn.execute(
            r#"
            INSERT INTO research_providers (
                provider_id, enabled, endpoint_url, priority, default_ttl_hours, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
            ON CONFLICT(provider_id) DO UPDATE SET
                enabled = excluded.enabled,
                endpoint_url = excluded.endpoint_url,
                priority = excluded.priority,
                default_ttl_hours = excluded.default_ttl_hours,
                updated_at = excluded.updated_at
            "#,
            params![
                normalized_id,
                if record.enabled { 1 } else { 0 },
                endpoint,
                record.priority,
                ttl,
                record.updated_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }
}

fn row_to_research_provider(r: &rusqlite::Row<'_>) -> rusqlite::Result<ResearchProviderRecord> {
    let enabled_int: i64 = r.get(1)?;
    let updated_str: String = r.get(5)?;
    Ok(ResearchProviderRecord {
        provider_id: r.get(0)?,
        enabled: enabled_int != 0,
        endpoint_url: r.get(2)?,
        priority: r.get(3)?,
        default_ttl_hours: r.get(4)?,
        updated_at: parse_dt(&updated_str),
    })
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn research_providers_seeded_idempotently_and_crud_works() {
        let tmp = TempDir::new().expect("tempdir");
        let db_path = tmp.path().join("eaa_system.db");
        let snaps = tmp.path().join("snaps");

        {
            let storage = Storage::open(&db_path, &snaps).expect("open storage");
            let providers = storage
                .list_research_providers()
                .expect("list seeded providers");
            assert_eq!(providers.len(), 6);
            assert_eq!(providers[0].provider_id, "tavily");
            assert!(!providers[0].enabled);

            let browser = providers
                .iter()
                .find(|p| p.provider_id == "browser")
                .expect("browser seeded");
            assert!(browser.enabled);
            assert_eq!(browser.priority, 50);
            assert_eq!(browser.default_ttl_hours, 24);
            assert_eq!(browser.endpoint_url, None);

            let ddg = providers
                .iter()
                .find(|p| p.provider_id == "duckduckgo")
                .expect("duckduckgo seeded");
            assert!(ddg.enabled);
            assert_eq!(ddg.priority, 100);
            assert_eq!(ddg.default_ttl_hours, 24);
            assert_eq!(ddg.endpoint_url, None);

            // Update tavily endpoint & enable it
            storage
                .upsert_research_provider(&ResearchProviderRecord {
                    provider_id: "Tavily".to_string(),
                    enabled: true,
                    endpoint_url: Some("https://api.tavily.com/search".to_string()),
                    priority: 5,
                    default_ttl_hours: 48,
                    updated_at: Utc::now(),
                })
                .expect("upsert tavily");

            let fetched = storage
                .get_research_provider("tavily")
                .expect("get tavily")
                .expect("tavily present");
            assert!(fetched.enabled);
            assert_eq!(
                fetched.endpoint_url.as_deref(),
                Some("https://api.tavily.com/search")
            );
            assert_eq!(fetched.priority, 5);
            assert_eq!(fetched.default_ttl_hours, 48);
        }

        // Re-opening storage must preserve updated provider settings (idempotent seeding).
        let reopened = Storage::open(&db_path, &snaps).expect("reopen storage");
        let tavily = reopened
            .get_research_provider("tavily")
            .expect("get tavily after reopen")
            .expect("tavily still present");
        assert!(tavily.enabled);
        assert_eq!(tavily.priority, 5);
        assert_eq!(tavily.default_ttl_hours, 48);
    }
}
