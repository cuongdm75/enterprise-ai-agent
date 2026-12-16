//! Personal Documents RAG (`documents_rag`) facade.
//!
//! # Architectural Separation (Dual-DB Isolation)
//! SQLite FTS5 (`chunks_fts`) and `sqlite-vec` vector embeddings (`chunks_vec`)
//! live in the dedicated `eaa_knowledge.db` database and are **strictly scoped to
//! personal and enterprise documents** (`documents_rag`). They are **never** used
//! to store or index MCP tool schemas, tool embeddings, or tool discovery tables
//! (`tools_index`, `mcp_tools`, etc.).

use std::path::Path;

pub use crate::{KnowledgeError, KnowledgeHit, KnowledgeStore, Result};

/// SQLite-backed personal document search store (`documents_rag`).
///
/// Strictly scoped to personal documents; never used for MCP tool indexing.
pub type DocumentsRagStore = KnowledgeStore;

/// A single ranked document chunk hit returned from [`DocumentsRagStore`].
pub type DocumentRagHit = KnowledgeHit;

/// Indexes a directory of personal documents into `store`.
///
/// Strictly scoped to `documents_rag` personal documents; never indexes MCP tools.
pub fn index_documents_dir(store: &DocumentsRagStore, dir: &Path) -> Result<usize> {
    store.index_documents_dir(dir)
}

/// Searches indexed personal documents in `store` using hybrid FTS5 + vector RRF.
///
/// Strictly scoped to `documents_rag` personal documents; never queries MCP tool schemas.
pub fn search_documents(
    store: &DocumentsRagStore,
    query: &str,
    limit: usize,
) -> Result<Vec<DocumentRagHit>> {
    store.search_documents(query, limit)
}

/// Searches indexed personal documents in `store` within a character budget (`max_chars`).
///
/// Strictly scoped to `documents_rag` personal documents; never queries MCP tool schemas.
pub fn search_documents_with_budget(
    store: &DocumentsRagStore,
    query: &str,
    tag_filter: Option<&str>,
    limit: usize,
    max_chars: usize,
) -> Result<Vec<DocumentRagHit>> {
    store.search_documents_with_budget(query, tag_filter, limit, max_chars)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use agent_storage::Storage;
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn documents_rag_indexes_searches_and_contains_zero_tool_index_tables() {
        let tmp = TempDir::new().unwrap();
        let storage = Storage::open(
            &tmp.path().join("docs_rag.db"),
            &tmp.path().join("snaps"),
        )
        .unwrap();
        let store = DocumentsRagStore::new(storage.clone()).unwrap();

        let docs_dir = tmp.path().join("personal_docs");
        fs::create_dir_all(&docs_dir).unwrap();
        fs::write(
            docs_dir.join("onboarding.md"),
            "# Employee Handbook\n\n## Expense Policy\nTravel receipts must be submitted within 14 days.\n\n## Security Policy\nEnable MFA on all corporate accounts.\n",
        )
        .unwrap();

        let indexed = index_documents_dir(&store, &docs_dir).unwrap();
        assert_eq!(indexed, 2);

        // Exercise both free-function facade and store methods.
        let hits: Vec<DocumentRagHit> = search_documents(&store, "travel receipts 14 days", 3).unwrap();
        assert!(!hits.is_empty());
        assert_eq!(hits[0].citation(), "onboarding.md > Expense Policy");

        let method_hits = store.search_documents("MFA corporate accounts", 3).unwrap();
        assert!(!method_hits.is_empty());
        assert_eq!(method_hits[0].citation(), "onboarding.md > Security Policy");

        let budgeted =
            search_documents_with_budget(&store, "travel receipts MFA", None, 5, 160).unwrap();
        assert_eq!(budgeted.len(), 1);

        let method_budgeted = store
            .search_documents_with_budget("travel receipts", Some("SOP"), 5, 200)
            .unwrap();
        assert_eq!(method_budgeted.len(), 1);

        // Verify Dual-DB Isolation: eaa_knowledge.db contains knowledge tables and ZERO tool-index tables.
        let tables: Vec<String> = store
            .with_conn(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT name FROM sqlite_master WHERE type IN ('table', 'view') ORDER BY name",
                )?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                let mut names = Vec::new();
                for row in rows {
                    names.push(row?);
                }
                Ok(names)
            })
            .unwrap();

        assert!(tables.iter().any(|t| t == "kb_meta"));
        assert!(tables.iter().any(|t| t == "workspaces"));
        assert!(tables.iter().any(|t| t == "documents"));
        assert!(tables.iter().any(|t| t == "document_chunks"));
        assert!(tables.iter().any(|t| t == "chunks_fts"));
        assert!(tables.iter().any(|t| t == "chunks_vec"));
        assert!(tables.iter().any(|t| t == "indexing_queue"));

        let forbidden = [
            "tools_index",
            "mcp_tools",
            "tool_index",
            "tool_schemas",
            "tool_embeddings",
            "mcp_tool_index",
            "mcp_tool_schemas",
        ];
        for table in &tables {
            let lower = table.to_ascii_lowercase();
            assert!(
                !forbidden.contains(&lower.as_str()) && !lower.contains("tool"),
                "unexpected tool-index table found in sqlite_master: {table}"
            );
        }
    }
}
