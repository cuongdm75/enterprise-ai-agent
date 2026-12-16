//! Disk-backed, zero-SQLite semantic routing cache with LRU eviction and
//! atomic bincode persistence.

use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::domain::AppDomain;
use crate::embedder::cosine_similarity;
use crate::error::{Result, RouterError};
use crate::registry::split_namespaced;

/// Magic header bytes identifying a serialized semantic routing cache file.
pub const ROUTING_CACHE_MAGIC: &[u8; 8] = b"EAARTC\0\0";

/// Current binary format version for the semantic routing cache.
/// Bumped to `2` after P1-2 domain inference & subtool affinity updates so stale
/// v1 `routing_cache.bin` files invalidate cleanly instead of serving poisoned hits.
pub const ROUTING_CACHE_VERSION: u32 = 2;

/// Default minimum cosine similarity required for a semantic routing cache hit.
pub const DEFAULT_CACHE_SIMILARITY: f32 = 0.92;

/// Default maximum number of entries retained in [`SemanticRoutingCache`].
pub const DEFAULT_CACHE_CAPACITY: usize = 256;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Single cached routing entry mapping a normalized query embedding and optional
/// domain constraint to previously selected tool full names.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RoutingCacheEntry {
    /// Query embedding vector produced by the active [`crate::embedder::Embedder`].
    pub query_embedding: Vec<f32>,
    /// Optional explicit domain filter associated with the cached query.
    pub domain: Option<AppDomain>,
    /// Ordered list of selected tool full names (`<server_id>__<raw_name>`).
    pub selected_tools: Vec<String>,
    /// Number of times this entry served a cache hit.
    pub hit_count: u64,
    /// Unix timestamp (seconds) when this entry was last created or hit.
    pub last_used_epoch_secs: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RoutingCacheFile {
    capacity: usize,
    entries: Vec<RoutingCacheEntry>,
}

/// Bounded LRU semantic cache mapping query embeddings (within an exact domain
/// partition) to previously selected MCP tool full names.
///
/// Entries are maintained in least-recently-used order (oldest at index `0`,
/// most-recently-used at the back) and persisted atomically via bincode without
/// any database dependency.
#[derive(Debug, Clone)]
pub struct SemanticRoutingCache {
    capacity: usize,
    entries: Vec<RoutingCacheEntry>,
}

impl Default for SemanticRoutingCache {
    fn default() -> Self {
        Self::new()
    }
}

impl SemanticRoutingCache {
    /// Creates an empty [`SemanticRoutingCache`] with [`DEFAULT_CACHE_CAPACITY`].
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_CACHE_CAPACITY)
    }

    /// Creates an empty [`SemanticRoutingCache`] bounded to `capacity` entries.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            capacity,
            entries: Vec::with_capacity(capacity.min(DEFAULT_CACHE_CAPACITY)),
        }
    }

    /// Maximum number of entries this cache will hold before evicting the LRU entry.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Current number of cached entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if the cache contains no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Removes all entries from the cache.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Selectively removes cache entries belonging to `domain` without disturbing
    /// entries from other domains.
    ///
    /// An entry is invalidated when `entry.domain == Some(domain)`, or when
    /// `entry.domain.is_none()` and at least one tool in `entry.selected_tools`
    /// resolves to `domain`. Returns the number of evicted entries.
    pub fn invalidate_by_domain(&mut self, domain: AppDomain) -> usize {
        let before = self.entries.len();
        self.entries.retain(|entry| {
            if entry.domain == Some(domain) {
                return false;
            }
            if entry.domain.is_none()
                && entry.selected_tools.iter().any(|tool| {
                    split_namespaced(tool)
                        .and_then(|(srv, _)| AppDomain::from_server_id(srv))
                        == Some(domain)
                })
            {
                return false;
            }
            true
        });
        before.saturating_sub(self.entries.len())
    }

    /// Selectively removes cache entries associated with `app_name` (server ID,
    /// canonical domain alias, or app identifier) without clearing unrelated domains.
    ///
    /// Matches entries whose `selected_tools` reference `app_name` (or an alias in the
    /// same [`AppDomain`]), or whose `entry.domain` matches `AppDomain::from_server_id(app_name)`.
    /// Returns the number of evicted entries.
    pub fn invalidate_by_app(&mut self, app_name: &str) -> usize {
        let norm = app_name.trim().to_ascii_lowercase();
        if norm.is_empty() {
            return 0;
        }
        let target_domain = AppDomain::parse_alias(&norm);
        let norm_compact = norm.replace(['-', '_'], "");
        let before = self.entries.len();

        self.entries.retain(|entry| {
            if let Some(dom) = target_domain
                && entry.domain == Some(dom)
            {
                return false;
            }

            let tool_matches = entry.selected_tools.iter().any(|tool| {
                if let Some((srv, _)) = split_namespaced(tool) {
                    let srv_norm = srv.trim().to_ascii_lowercase();
                    if srv_norm == norm || srv_norm.replace(['-', '_'], "") == norm_compact {
                        return true;
                    }
                    if let Some(dom) = target_domain
                        && AppDomain::from_server_id(&srv_norm) == Some(dom)
                    {
                        return true;
                    }
                }
                false
            });

            !tool_matches
        });

        before.saturating_sub(self.entries.len())
    }

    /// Returns a read-only slice of entries ordered from least-recently-used to
    /// most-recently-used.
    pub fn entries(&self) -> &[RoutingCacheEntry] {
        &self.entries
    }

    /// Looks up cached tool names using [`DEFAULT_CACHE_SIMILARITY`] (`0.92`).
    pub fn lookup_default(
        &mut self,
        query_embedding: &[f32],
        domain: Option<AppDomain>,
    ) -> Option<Vec<String>> {
        self.lookup(query_embedding, domain, DEFAULT_CACHE_SIMILARITY)
    }

    /// Looks up the highest-similarity cached entry matching `domain` with cosine
    /// similarity `>= min_similarity`.
    ///
    /// On a hit, increments `hit_count`, updates `last_used_epoch_secs`, promotes
    /// the entry to most-recently-used, and returns its `selected_tools`.
    pub fn lookup(
        &mut self,
        query_embedding: &[f32],
        domain: Option<AppDomain>,
        min_similarity: f32,
    ) -> Option<Vec<String>> {
        if query_embedding.is_empty() || self.entries.is_empty() || min_similarity.is_nan() {
            return None;
        }

        let mut best: Option<(usize, f32)> = None;
        for (idx, entry) in self.entries.iter().enumerate() {
            if entry.domain != domain {
                continue;
            }
            let sim = cosine_similarity(query_embedding, &entry.query_embedding);
            if sim < min_similarity {
                continue;
            }
            match best {
                None => best = Some((idx, sim)),
                Some((_, best_sim)) if sim >= best_sim => {
                    // On exact ties, `>=` prefers the more recently used entry (higher idx).
                    best = Some((idx, sim));
                }
                _ => {}
            }
        }

        let (best_idx, _) = best?;
        let mut entry = self.entries.remove(best_idx);
        entry.hit_count = entry.hit_count.saturating_add(1);
        entry.last_used_epoch_secs = current_epoch_secs();
        let selected = entry.selected_tools.clone();
        self.entries.push(entry);
        Some(selected)
    }

    /// Records `selected_tools` for `(query_embedding, domain)`, evicting the
    /// least-recently-used entry if at capacity.
    pub fn record(
        &mut self,
        query_embedding: Vec<f32>,
        domain: Option<AppDomain>,
        selected_tools: Vec<String>,
    ) {
        if self.capacity == 0 || query_embedding.is_empty() {
            return;
        }

        let now = current_epoch_secs();

        if let Some(existing_idx) = self
            .entries
            .iter()
            .position(|e| e.domain == domain && e.query_embedding == query_embedding)
        {
            let mut existing = self.entries.remove(existing_idx);
            existing.selected_tools = selected_tools;
            existing.last_used_epoch_secs = now;
            self.entries.push(existing);
            return;
        }

        while self.entries.len() >= self.capacity {
            self.entries.remove(0);
        }

        self.entries.push(RoutingCacheEntry {
            query_embedding,
            domain,
            selected_tools,
            hit_count: 0,
            last_used_epoch_secs: now,
        });
    }

    /// Persists the routing cache atomically to `path` using magic header
    /// `b"EAARTC\0\0"`, format version [`ROUTING_CACHE_VERSION`], and bincode
    /// serialization (write-temp + sync + rename).
    pub fn save_bincode(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        let file_data = RoutingCacheFile {
            capacity: self.capacity,
            entries: self.entries.clone(),
        };
        let encoded = bincode::serialize(&file_data)?;

        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("routing_cache.bin");
        let tmp_name = format!(".{file_name}.tmp.{}.{seq}", std::process::id());
        let tmp_path = path.with_file_name(tmp_name);

        let write_result = (|| -> Result<()> {
            let mut file = fs::File::create(&tmp_path)?;
            file.write_all(ROUTING_CACHE_MAGIC)?;
            file.write_all(&ROUTING_CACHE_VERSION.to_le_bytes())?;
            file.write_all(&encoded)?;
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

    /// Loads a [`SemanticRoutingCache`] from a binary file written by [`Self::save_bincode`].
    pub fn load_bincode(path: &Path) -> Result<Self> {
        let bytes = fs::read(path)?;
        if bytes.len() < 12 {
            return Err(RouterError::InvalidIndexFormat(
                "routing cache file is shorter than 12-byte header".to_string(),
            ));
        }
        if &bytes[..8] != ROUTING_CACHE_MAGIC {
            return Err(RouterError::InvalidIndexFormat(
                "invalid routing cache magic bytes (expected EAARTC)".to_string(),
            ));
        }
        let version = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        if version != ROUTING_CACHE_VERSION {
            return Err(RouterError::InvalidIndexFormat(format!(
                "unsupported routing cache version {version} (expected {ROUTING_CACHE_VERSION})"
            )));
        }

        let mut file_data: RoutingCacheFile = bincode::deserialize(&bytes[12..])?;
        if file_data.capacity == 0 {
            file_data.entries.clear();
        } else if file_data.entries.len() > file_data.capacity {
            let excess = file_data.entries.len() - file_data.capacity;
            file_data.entries.drain(..excess);
        }

        Ok(Self {
            capacity: file_data.capacity,
            entries: file_data.entries,
        })
    }
}

fn current_epoch_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn unit_vec(dim: usize, hot_idx: usize) -> Vec<f32> {
        let mut v = vec![0.0_f32; dim];
        v[hot_idx] = 1.0;
        v
    }

    fn rotated_vec(dim: usize, angle_rad: f32) -> Vec<f32> {
        let mut v = vec![0.0_f32; dim];
        v[0] = angle_rad.cos();
        v[1] = angle_rad.sin();
        v
    }

    #[test]
    fn miss_and_hit_above_threshold() {
        let mut cache = SemanticRoutingCache::new();
        assert_eq!(cache.capacity(), DEFAULT_CACHE_CAPACITY);
        assert!(cache.is_empty());

        let base = unit_vec(8, 0);
        assert_eq!(cache.lookup(&base, None, DEFAULT_CACHE_SIMILARITY), None);

        cache.record(
            base.clone(),
            None,
            vec!["grid__read_range".into(), "grid__write_range".into()],
        );
        assert_eq!(cache.len(), 1);

        // cos(0.25 rad) ~= 0.9689 >= 0.92 -> hit
        let near = rotated_vec(8, 0.25);
        let hit = cache.lookup(&near, None, DEFAULT_CACHE_SIMILARITY);
        assert_eq!(
            hit,
            Some(vec!["grid__read_range".into(), "grid__write_range".into()])
        );
        assert_eq!(cache.entries()[0].hit_count, 1);

        // cos(0.60 rad) ~= 0.8253 < 0.92 -> miss
        let far = rotated_vec(8, 0.60);
        assert_eq!(cache.lookup(&far, None, DEFAULT_CACHE_SIMILARITY), None);
    }

    #[test]
    fn picks_highest_similarity_entry_and_enforces_domain_isolation() {
        let mut cache = SemanticRoutingCache::new();
        let a = rotated_vec(8, 0.0);
        let b = rotated_vec(8, 0.15);

        cache.record(a.clone(), Some(AppDomain::Excel), vec!["grid__sum".into()]);
        cache.record(b.clone(), Some(AppDomain::Excel), vec!["grid__chart".into()]);
        cache.record(
            b.clone(),
            Some(AppDomain::Word),
            vec!["word__insert_table".into()],
        );

        // Query closest to `b` in Excel must pick `grid__chart`, not `grid__sum` or Word.
        let query_near_b = rotated_vec(8, 0.14);
        assert_eq!(
            cache.lookup(&query_near_b, Some(AppDomain::Excel), DEFAULT_CACHE_SIMILARITY),
            Some(vec!["grid__chart".into()])
        );

        // Same embedding with `None` domain must not match `Some(Excel)` or `Some(Word)`.
        assert_eq!(
            cache.lookup(&query_near_b, None, DEFAULT_CACHE_SIMILARITY),
            None
        );
        assert_eq!(
            cache.lookup(&query_near_b, Some(AppDomain::AutoCad), DEFAULT_CACHE_SIMILARITY),
            None
        );
        assert_eq!(
            cache.lookup(&query_near_b, Some(AppDomain::Word), DEFAULT_CACHE_SIMILARITY),
            Some(vec!["word__insert_table".into()])
        );
    }

    #[test]
    fn lru_eviction_retains_recently_hit_entries() {
        let mut cache = SemanticRoutingCache::with_capacity(2);
        let v0 = unit_vec(4, 0);
        let v1 = unit_vec(4, 1);
        let v2 = unit_vec(4, 2);

        cache.record(v0.clone(), None, vec!["tool_0".into()]);
        cache.record(v1.clone(), None, vec!["tool_1".into()]);
        assert_eq!(cache.len(), 2);

        // Touch v0 so v1 becomes the least-recently-used entry.
        assert_eq!(
            cache.lookup(&v0, None, DEFAULT_CACHE_SIMILARITY),
            Some(vec!["tool_0".into()])
        );

        // Inserting v2 must evict v1, keeping v0 and v2.
        cache.record(v2.clone(), None, vec!["tool_2".into()]);
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.lookup(&v1, None, DEFAULT_CACHE_SIMILARITY), None);
        assert_eq!(
            cache.lookup(&v0, None, DEFAULT_CACHE_SIMILARITY),
            Some(vec!["tool_0".into()])
        );
        assert_eq!(
            cache.lookup(&v2, None, DEFAULT_CACHE_SIMILARITY),
            Some(vec!["tool_2".into()])
        );
    }

    #[test]
    fn bincode_save_load_roundtrip_preserves_entries_and_stats() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("routing_cache.bin");

        let mut cache = SemanticRoutingCache::with_capacity(16);
        let v0 = unit_vec(4, 0);
        let v1 = unit_vec(4, 1);
        cache.record(v0.clone(), Some(AppDomain::Pdf), vec!["pdf__extract".into()]);
        cache.record(v1.clone(), None, vec!["mail__send".into()]);
        assert_eq!(
            cache.lookup(&v0, Some(AppDomain::Pdf), DEFAULT_CACHE_SIMILARITY),
            Some(vec!["pdf__extract".into()])
        );

        cache.save_bincode(&path).unwrap();
        let mut loaded = SemanticRoutingCache::load_bincode(&path).unwrap();

        assert_eq!(loaded.capacity(), 16);
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded.entries()[1].hit_count, 1);
        assert_eq!(
            loaded.lookup(&v0, Some(AppDomain::Pdf), DEFAULT_CACHE_SIMILARITY),
            Some(vec!["pdf__extract".into()])
        );
        assert_eq!(loaded.entries()[1].hit_count, 2);
    }

    #[test]
    fn load_bincode_rejects_bad_magic_and_short_header() {
        let dir = TempDir::new().unwrap();
        let bad_magic = dir.path().join("bad_magic.bin");
        fs::write(&bad_magic, b"NOTMAGIC12345678").unwrap();
        let err = SemanticRoutingCache::load_bincode(&bad_magic).unwrap_err();
        assert!(matches!(err, RouterError::InvalidIndexFormat(_)));

        let short_file = dir.path().join("short.bin");
        fs::write(&short_file, b"EAARTC").unwrap();
        let err = SemanticRoutingCache::load_bincode(&short_file).unwrap_err();
        assert!(matches!(err, RouterError::InvalidIndexFormat(_)));
    }

    #[test]
    fn load_bincode_rejects_stale_v1_cache_version() {
        let dir = TempDir::new().unwrap();
        let stale_path = dir.path().join("routing_cache.bin");

        let file_data = RoutingCacheFile {
            capacity: 16,
            entries: vec![RoutingCacheEntry {
                query_embedding: unit_vec(4, 0),
                domain: Some(AppDomain::AutoCad),
                selected_tools: vec!["cad__render".to_string()],
                hit_count: 1,
                last_used_epoch_secs: 100,
            }],
        };
        let encoded = bincode::serialize(&file_data).unwrap();
        let mut bytes = Vec::new();
        bytes.extend_from_slice(ROUTING_CACHE_MAGIC);
        bytes.extend_from_slice(&1_u32.to_le_bytes());
        bytes.extend_from_slice(&encoded);
        fs::write(&stale_path, bytes).unwrap();

        let err = SemanticRoutingCache::load_bincode(&stale_path).unwrap_err();
        assert!(
            matches!(err, RouterError::InvalidIndexFormat(ref msg) if msg.contains("unsupported routing cache version 1")),
            "expected InvalidIndexFormat for stale v1 cache, got {err:?}"
        );
    }

    #[test]
    fn selective_invalidation_by_domain_preserves_other_domains() {
        let mut cache = SemanticRoutingCache::new();
        let v_excel = unit_vec(8, 0);
        let v_word = unit_vec(8, 1);
        let v_cad = unit_vec(8, 2);
        let v_unscoped_excel = unit_vec(8, 3);
        let v_unscoped_word = unit_vec(8, 4);

        cache.record(
            v_excel.clone(),
            Some(AppDomain::Excel),
            vec!["grid__write_range".into()],
        );
        cache.record(
            v_word.clone(),
            Some(AppDomain::Word),
            vec!["word__insert_table".into()],
        );
        cache.record(
            v_cad.clone(),
            Some(AppDomain::AutoCad),
            vec!["cad__draw_polyline".into()],
        );
        cache.record(
            v_unscoped_excel.clone(),
            None,
            vec!["grid__read_range".into()],
        );
        cache.record(
            v_unscoped_word.clone(),
            None,
            vec!["word__read_document".into()],
        );

        let removed = cache.invalidate_by_domain(AppDomain::Excel);
        assert_eq!(removed, 2);
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.lookup_default(&v_excel, Some(AppDomain::Excel)), None);
        assert_eq!(cache.lookup_default(&v_unscoped_excel, None), None);
        assert!(cache.lookup_default(&v_word, Some(AppDomain::Word)).is_some());
        assert!(cache.lookup_default(&v_cad, Some(AppDomain::AutoCad)).is_some());
        assert!(cache.lookup_default(&v_unscoped_word, None).is_some());
    }

    #[test]
    fn selective_invalidation_by_app_handles_aliases_and_custom_apps() {
        let mut cache = SemanticRoutingCache::new();
        let v_grid = unit_vec(8, 0);
        let v_word = unit_vec(8, 1);
        let v_re = unit_vec(8, 2);

        cache.record(
            v_grid.clone(),
            Some(AppDomain::Excel),
            vec!["grid__write_range".into()],
        );
        cache.record(
            v_word.clone(),
            Some(AppDomain::Word),
            vec!["word__insert_table".into()],
        );
        cache.record(
            v_re.clone(),
            None,
            vec!["craft-anything__decompile".into()],
        );

        // Invalidate by domain alias ("excel") removes "grid__*" entries without touching Word or Craft Anything.
        assert_eq!(cache.invalidate_by_app("excel"), 1);
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.lookup_default(&v_grid, Some(AppDomain::Excel)), None);
        assert!(cache.lookup_default(&v_word, Some(AppDomain::Word)).is_some());
        assert!(cache.lookup_default(&v_re, None).is_some());

        // Invalidate custom app ("craft_anything" matches "craft-anything__decompile") without touching Word.
        assert_eq!(cache.invalidate_by_app("craft_anything"), 1);
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.lookup_default(&v_re, None), None);
        assert!(cache.lookup_default(&v_word, Some(AppDomain::Word)).is_some());

        // Blank app name is a no-op.
        assert_eq!(cache.invalidate_by_app("   "), 0);
        assert_eq!(cache.len(), 1);
    }
}
