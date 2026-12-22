use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::{Result, Storage, parse_dt};

const WEB_PROVIDER_COLS: &str =
    "provider, status, display_name, last_verified_at, last_account_url, updated_at";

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
    #[serde(default)]
    pub last_account_url: Option<String>,
    pub updated_at: DateTime<Utc>,
}

pub(crate) fn seed_default_web_provider_accounts(conn: &Connection) -> Result<()> {
    let now = Utc::now().to_rfc3339();
    let defaults = ["chatgpt_web", "claude_web", "gemini_web"];
    let mut stmt = conn.prepare(
        r#"
        INSERT OR IGNORE INTO web_provider_accounts (
            provider, status, display_name, last_verified_at, last_account_url, updated_at
        ) VALUES (?1, 'disconnected', NULL, NULL, NULL, ?2)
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
    let updated_raw: String = row.get(5)?;
    Ok(WebProviderAccountRecord {
        provider: row.get(0)?,
        status: row.get(1)?,
        display_name: row.get(2)?,
        last_verified_at: row.get(3)?,
        last_account_url: row.get(4)?,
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
    /// Preserves any existing `last_account_url` on conflict.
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
                provider, status, display_name, last_verified_at, last_account_url, updated_at
            ) VALUES (?1, ?2, ?3, ?4, NULL, ?5)
            ON CONFLICT(provider) DO UPDATE SET
                status = excluded.status,
                display_name = COALESCE(excluded.display_name, web_provider_accounts.display_name),
                last_verified_at = COALESCE(excluded.last_verified_at, web_provider_accounts.last_verified_at),
                last_account_url = web_provider_accounts.last_account_url,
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

    /// Updates `last_account_url` and `updated_at` without clobbering `status`,
    /// `display_name`, or `last_verified_at`. Inserts a `disconnected` row if missing.
    /// Trims whitespace and converts empty strings to `NULL`.
    pub fn set_web_provider_account_url(
        &self,
        provider: &str,
        last_account_url: Option<&str>,
    ) -> Result<WebProviderAccountRecord> {
        let key = normalize_provider_key(provider);
        let clean_url = last_account_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let now = Utc::now();
        let now_str = now.to_rfc3339();

        let conn = self.lock_conn()?;
        conn.execute(
            r#"
            INSERT INTO web_provider_accounts (
                provider, status, display_name, last_verified_at, last_account_url, updated_at
            ) VALUES (?1, 'disconnected', NULL, NULL, ?2, ?3)
            ON CONFLICT(provider) DO UPDATE SET
                last_account_url = excluded.last_account_url,
                updated_at = excluded.updated_at
            "#,
            params![key, clean_url, now_str],
        )?;

        let sql = format!(
            "SELECT {WEB_PROVIDER_COLS} FROM web_provider_accounts WHERE provider = ?1"
        );
        let record = conn.query_row(&sql, params![key], row_to_web_provider_account)?;
        Ok(record)
    }

    /// Resets a web provider account back to `disconnected` (clears `display_name`,
    /// `last_verified_at`, and `last_account_url`).
    pub fn reset_web_provider_account(&self, provider: &str) -> Result<WebProviderAccountRecord> {
        let key = normalize_provider_key(provider);
        let now = Utc::now();
        let now_str = now.to_rfc3339();
        let conn = self.lock_conn()?;
        conn.execute(
            r#"
            INSERT INTO web_provider_accounts (
                provider, status, display_name, last_verified_at, last_account_url, updated_at
            ) VALUES (?1, 'disconnected', NULL, NULL, NULL, ?2)
            ON CONFLICT(provider) DO UPDATE SET
                status = 'disconnected',
                display_name = NULL,
                last_verified_at = NULL,
                last_account_url = NULL,
                updated_at = excluded.updated_at
            "#,
            params![key, now_str],
        )?;
        Ok(WebProviderAccountRecord {
            provider: key,
            status: "disconnected".to_string(),
            display_name: None,
            last_verified_at: None,
            last_account_url: None,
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
        assert!(seeded.iter().all(|r| r.last_account_url.is_none()));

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
        assert_eq!(updated.last_account_url, None);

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
        assert_eq!(reset.last_account_url, None);
    }

    #[test]
    fn last_account_url_trimmed_preserved_on_upsert_and_cleared_on_reset() {
        let tmp = tempdir().unwrap();
        let storage = Storage::open(
            &tmp.path().join("eaa_system.db"),
            &tmp.path().join("snapshots"),
        )
        .unwrap();

        storage
            .upsert_web_provider_account(
                "gemini_web",
                "connected",
                Some("alice@corp.com"),
                Some(1_735_000_123),
            )
            .unwrap();

        // Set with surrounding whitespace -> trimmed, existing fields preserved
        let with_url = storage
            .set_web_provider_account_url(
                "web/gemini-default",
                Some("  https://gemini.google.com/u/1/app  "),
            )
            .unwrap();
        assert_eq!(with_url.provider, "gemini_web");
        assert_eq!(with_url.status, "connected");
        assert_eq!(with_url.display_name.as_deref(), Some("alice@corp.com"));
        assert_eq!(with_url.last_verified_at, Some(1_735_000_123));
        assert_eq!(
            with_url.last_account_url.as_deref(),
            Some("https://gemini.google.com/u/1/app")
        );

        // upsert_web_provider_account preserves last_account_url
        let after_upsert = storage
            .upsert_web_provider_account(
                "gemini_web",
                "connected",
                Some("alice-updated@corp.com"),
                Some(1_735_000_456),
            )
            .unwrap();
        assert_eq!(
            after_upsert.last_account_url.as_deref(),
            Some("https://gemini.google.com/u/1/app")
        );
        assert_eq!(
            after_upsert.display_name.as_deref(),
            Some("alice-updated@corp.com")
        );

        // set_web_provider_status preserves last_account_url
        let after_status = storage
            .set_web_provider_status("gemini_web", "requires_attention", None)
            .unwrap();
        assert_eq!(after_status.status, "requires_attention");
        assert_eq!(
            after_status.last_account_url.as_deref(),
            Some("https://gemini.google.com/u/1/app")
        );

        // Empty/whitespace URL converts to None
        let cleared_whitespace = storage
            .set_web_provider_account_url("gemini_web", Some("   "))
            .unwrap();
        assert_eq!(cleared_whitespace.last_account_url, None);
        assert_eq!(cleared_whitespace.status, "requires_attention");

        // Re-set URL then verify reset clears it
        storage
            .set_web_provider_account_url("gemini_web", Some("https://gemini.google.com/u/2/app"))
            .unwrap();
        let after_reset = storage.reset_web_provider_account("gemini_web").unwrap();
        assert_eq!(after_reset.status, "disconnected");
        assert_eq!(after_reset.display_name, None);
        assert_eq!(after_reset.last_verified_at, None);
        assert_eq!(after_reset.last_account_url, None);

        // Missing provider row is inserted as disconnected with last_account_url
        let inserted = storage
            .set_web_provider_account_url("custom_web", Some("https://example.com/u/0"))
            .unwrap();
        assert_eq!(inserted.provider, "custom_web");
        assert_eq!(inserted.status, "disconnected");
        assert_eq!(inserted.display_name, None);
        assert_eq!(inserted.last_verified_at, None);
        assert_eq!(
            inserted.last_account_url.as_deref(),
            Some("https://example.com/u/0")
        );
    }

    #[test]
    fn legacy_web_provider_accounts_table_migrates_last_account_url() {
        let tmp = tempdir().unwrap();
        let db_path = tmp.path().join("legacy_system.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                r#"
                CREATE TABLE web_provider_accounts (
                    provider TEXT PRIMARY KEY,
                    status TEXT NOT NULL DEFAULT 'disconnected',
                    display_name TEXT,
                    last_verified_at INTEGER,
                    updated_at TEXT NOT NULL
                );
                INSERT INTO web_provider_accounts (
                    provider, status, display_name, last_verified_at, updated_at
                ) VALUES (
                    'gemini_web', 'connected', 'legacy@corp.com', 1735000000, '2025-01-01T00:00:00Z'
                );
                "#,
            )
            .unwrap();
        }

        let storage = Storage::open(&db_path, &tmp.path().join("snapshots")).unwrap();
        let rec = storage
            .get_web_provider_account("gemini_web")
            .unwrap()
            .unwrap();
        assert_eq!(rec.status, "connected");
        assert_eq!(rec.display_name.as_deref(), Some("legacy@corp.com"));
        assert_eq!(rec.last_verified_at, Some(1_735_000_000));
        assert_eq!(rec.last_account_url, None);

        let updated = storage
            .set_web_provider_account_url("gemini_web", Some("https://gemini.google.com/u/3/app"))
            .unwrap();
        assert_eq!(updated.status, "connected");
        assert_eq!(
            updated.last_account_url.as_deref(),
            Some("https://gemini.google.com/u/3/app")
        );
    }
}
