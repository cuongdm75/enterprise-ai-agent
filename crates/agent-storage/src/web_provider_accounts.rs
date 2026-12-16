use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::{Result, Storage, parse_dt};

const WEB_PROVIDER_COLS: &str = "provider, status, display_name, last_verified_at, updated_at";

/// Persisted connection state for a consumer Web AI account (ChatGPT, Claude, Gemini)
/// stored exclusively in `eaa_system.db` (`web_provider_accounts`).
///
/// Session cookies live in isolated OS WebView profiles (`app_data_dir/web_profiles/<provider>`);
/// this table stores only non-secret status metadata and NEVER touches `eaa_knowledge.db`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebProviderAccountRecord {
    pub provider: String,
    pub status: String,
    pub display_name: Option<String>,
    pub last_verified_at: Option<i64>,
    pub updated_at: DateTime<Utc>,
}

pub(crate) fn seed_default_web_provider_accounts(conn: &Connection) -> Result<()> {
    let now = Utc::now().to_rfc3339();
    let defaults = ["chatgpt_web", "claude_web", "gemini_web"];
    let mut stmt = conn.prepare(
        r#"
        INSERT OR IGNORE INTO web_provider_accounts (
            provider, status, display_name, last_verified_at, updated_at
        ) VALUES (?1, 'disconnected', NULL, NULL, ?2)
        "#,
    )?;
    for provider in defaults {
        stmt.execute(params![provider, &now])?;
    }
    Ok(())
}

fn normalize_provider_key(provider: &str) -> String {
    match provider.trim().to_ascii_lowercase().as_str() {
        "chatgpt_web" | "chat_gpt_web" | "chatgpt-web" | "chatgpt" | "web/chatgpt-default" => {
            "chatgpt_web".to_string()
        }
        "claude_web" | "claude-web" | "claude" | "web/claude-default" => "claude_web".to_string(),
        "gemini_web" | "gemini-web" | "gemini" | "web/gemini-default" => "gemini_web".to_string(),
        other => other.to_string(),
    }
}

fn normalize_status(status: &str) -> &'static str {
    match status.trim().to_ascii_lowercase().as_str() {
        "logging_in" | "logging-in" | "loggingin" => "logging_in",
        "connected" => "connected",
        "requires_attention" | "requires-attention" | "requiresattention" => "requires_attention",
        _ => "disconnected",
    }
}

fn row_to_web_provider_account(row: &rusqlite::Row<'_>) -> rusqlite::Result<WebProviderAccountRecord> {
    let updated_raw: String = row.get(4)?;
    Ok(WebProviderAccountRecord {
        provider: row.get(0)?,
        status: row.get(1)?,
        display_name: row.get(2)?,
        last_verified_at: row.get(3)?,
        updated_at: parse_dt(&updated_raw),
    })
}

impl Storage {
    /// Lists all web provider accounts in canonical order (`chatgpt_web`, `claude_web`, `gemini_web`).
    pub fn list_web_provider_accounts(&self) -> Result<Vec<WebProviderAccountRecord>> {
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {WEB_PROVIDER_COLS} FROM web_provider_accounts \
             ORDER BY CASE provider \
                 WHEN 'chatgpt_web' THEN 1 \
                 WHEN 'claude_web' THEN 2 \
                 WHEN 'gemini_web' THEN 3 \
                 ELSE 99 END, provider ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map([], row_to_web_provider_account)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Fetches a single web provider account record by provider key (or alias).
    pub fn get_web_provider_account(
        &self,
        provider: &str,
    ) -> Result<Option<WebProviderAccountRecord>> {
        let key = normalize_provider_key(provider);
        let conn = self.lock_conn()?;
        let sql = format!(
            "SELECT {WEB_PROVIDER_COLS} FROM web_provider_accounts WHERE provider = ?1"
        );
        let row = conn
            .query_row(&sql, params![key], row_to_web_provider_account)
            .optional()?;
        Ok(row)
    }

    /// Inserts or updates a web provider account record in `eaa_system.db`.
    pub fn upsert_web_provider_account(
        &self,
        provider: &str,
        status: &str,
        display_name: Option<&str>,
        last_verified_at: Option<i64>,
    ) -> Result<WebProviderAccountRecord> {
        let key = normalize_provider_key(provider);
        let norm_status = normalize_status(status);
        let clean_name = display_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let now = Utc::now();
        let now_str = now.to_rfc3339();

        let conn = self.lock_conn()?;
        conn.execute(
            r#"
            INSERT INTO web_provider_accounts (
                provider, status, display_name, last_verified_at, updated_at
            ) VALUES (?1, ?2, ?3, ?4, ?5)
            ON CONFLICT(provider) DO UPDATE SET
                status = excluded.status,
                display_name = COALESCE(excluded.display_name, web_provider_accounts.display_name),
                last_verified_at = COALESCE(excluded.last_verified_at, web_provider_accounts.last_verified_at),
                updated_at = excluded.updated_at
            "#,
            params![key, norm_status, clean_name, last_verified_at, now_str],
        )?;

        let sql = format!(
            "SELECT {WEB_PROVIDER_COLS} FROM web_provider_accounts WHERE provider = ?1"
        );
        let record = conn.query_row(&sql, params![key], row_to_web_provider_account)?;
        Ok(record)
    }

    /// Updates only the status (and optional `last_verified_at`) of a web provider account.
    pub fn set_web_provider_status(
        &self,
        provider: &str,
        status: &str,
        last_verified_at: Option<i64>,
    ) -> Result<WebProviderAccountRecord> {
        self.upsert_web_provider_account(provider, status, None, last_verified_at)
    }

    /// Resets a web provider account back to `disconnected` (clears `display_name` and `last_verified_at`).
    pub fn reset_web_provider_account(&self, provider: &str) -> Result<WebProviderAccountRecord> {
        let key = normalize_provider_key(provider);
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let conn = self.lock_conn()?;
        conn.execute(
            r#"
            INSERT INTO web_provider_accounts (
                provider, status, display_name, last_verified_at, updated_at
            ) VALUES (?1, 'disconnected', NULL, NULL, ?2)
            ON CONFLICT(provider) DO UPDATE SET
                status = 'disconnected',
                display_name = NULL,
                last_verified_at = NULL,
                updated_at = excluded.updated_at
            "#,
            params![key, now_str],
        )?;
        Ok(WebProviderAccountRecord {
            provider: key,
            status: "disconnected".to_string(),
            display_name: None,
            last_verified_at: None,
            updated_at: now,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn web_provider_accounts_seeded_and_crud_roundtrip() {
        let tmp = tempdir().unwrap();
        let storage = Storage::open(
            &tmp.path().join("eaa_system.db"),
            &tmp.path().join("snapshots"),
        )
        .unwrap();

        let seeded = storage.list_web_provider_accounts().unwrap();
        assert_eq!(seeded.len(), 3);
        assert_eq!(seeded[0].provider, "chatgpt_web");
        assert_eq!(seeded[1].provider, "claude_web");
        assert_eq!(seeded[2].provider, "gemini_web");
        assert!(seeded.iter().all(|r| r.status == "disconnected"));

        let updated = storage
            .upsert_web_provider_account(
                "web/chatgpt-default",
                "connected",
                Some("user@corp.com"),
                Some(1_735_000_000),
            )
            .unwrap();
        assert_eq!(updated.provider, "chatgpt_web");
        assert_eq!(updated.status, "connected");
        assert_eq!(updated.display_name.as_deref(), Some("user@corp.com"));
        assert_eq!(updated.last_verified_at, Some(1_735_000_000));

        let attention = storage
            .set_web_provider_status("chatgpt_web", "requires_attention", None)
            .unwrap();
        assert_eq!(attention.status, "requires_attention");
        assert_eq!(attention.display_name.as_deref(), Some("user@corp.com"));
        assert_eq!(attention.last_verified_at, Some(1_735_000_000));

        let reset = storage.reset_web_provider_account("chatgpt_web").unwrap();
        assert_eq!(reset.status, "disconnected");
        assert_eq!(reset.display_name, None);
        assert_eq!(reset.last_verified_at, None);
    }
}
