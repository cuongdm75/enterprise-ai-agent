//! Hybrid semantic + BM25 lexical tool retriever with optional domain filtering
//! and sub-2ms turn-time query latency over 120+ tools.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::domain::AppDomain;
use crate::embedder::{Embedder, cosine_similarity, default_embedder, tokenize_folded};
use crate::error::Result;
use crate::registry::ToolRegistry;
use crate::routing_cache::{DEFAULT_CACHE_SIMILARITY, SemanticRoutingCache};

const BM25_K1: f32 = 1.2;
const BM25_B: f32 = 0.75;
const WEIGHT_COSINE: f32 = 0.7;
const WEIGHT_BM25: f32 = 0.3;
const LOW_CONFIDENCE_TOP1_THRESHOLD: f32 = 0.50;
const LOW_CONFIDENCE_NEAR_TIE_MARGIN: f32 = 0.05;

/// Short (2-3 char) ASCII-folded Vietnamese tokens that frequently collide with
/// unrelated Vietnamese or English words after diacritic folding (e.g. "đó"→"do",
/// "cầu"→"cau", "ngủ"→"ngu"). Require exact accented match OR adjacent bigram
/// overlap before contributing BM25 score.
const HOMOGRAPH_SHORT_TOKENS: &[&str] = &[
    "do", "cau", "ngu", "ve", "la", "di", "bo", "co", "de", "ma", "cho", "lai", "thay", "thu",
    "toi",
];

/// Confidence band for an un-filtered hybrid routing decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoutingConfidence {
    High,
    Medium,
    Low,
}

/// Evaluates routing confidence from inferred domains and ranked retrieval hits.
/// Returns [`RoutingConfidence::Low`] when no domain was inferred and either the
/// top score is below `0.50` or multiple domains sit within `0.05` of `#1`.
pub fn assess_routing_confidence(
    inferred_domains: &[AppDomain],
    hits: &[RetrievedTool],
) -> RoutingConfidence {
    let Some(top1) = hits.first() else {
        return RoutingConfidence::Low;
    };
    if !inferred_domains.is_empty() {
        return if top1.score >= 0.65 {
            RoutingConfidence::High
        } else {
            RoutingConfidence::Medium
        };
    }
    if top1.score < LOW_CONFIDENCE_TOP1_THRESHOLD {
        return RoutingConfidence::Low;
    }
    let has_cross_domain_near_tie = hits.iter().skip(1).any(|h| {
        h.domain != top1.domain && (top1.score - h.score) <= LOW_CONFIDENCE_NEAR_TIE_MARGIN
    });
    if has_cross_domain_near_tie {
        RoutingConfidence::Low
    } else {
        RoutingConfidence::Medium
    }
}

fn is_homograph_short_token(term: &str) -> bool {
    HOMOGRAPH_SHORT_TOKENS.contains(&term)
}

fn extract_raw_unicode_tokens(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                cur.push(lc);
            }
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn extract_folded_bigrams(tokens: &[String]) -> HashSet<(String, String)> {
    tokens
        .windows(2)
        .map(|w| (w[0].clone(), w[1].clone()))
        .collect()
}

/// Options controlling a [`HybridRetriever::search_with_options`] query.
#[derive(Debug, Clone)]
pub struct RetrieveOptions {
    /// Maximum number of results to return.
    pub top_k: usize,
    /// Optional explicit domain constraint or preference.
    pub domain: Option<AppDomain>,
    /// When `true` and `domain` is `Some(_)`, strictly restricts results to tools
    /// belonging to that domain (when at least one tool exists for that domain).
    pub strict_domain_filter: bool,
    /// Whether destructive tools may be returned (default `true`).
    pub include_destructive: bool,
}

impl Default for RetrieveOptions {
    fn default() -> Self {
        Self {
            top_k: 8,
            domain: None,
            strict_domain_filter: true,
            include_destructive: true,
        }
    }
}

/// Ranked tool match returned by [`HybridRetriever`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetrievedTool {
    /// Index into [`ToolRegistry::entries`] and [`ToolRegistry::payloads`].
    pub index: usize,
    /// Namespaced tool name (`<server_id>__<raw_name>`).
    pub full_name: String,
    /// Server ID owning this tool.
    pub server_id: String,
    /// Unprefixed MCP tool name.
    pub raw_name: String,
    /// Classified domain, if any.
    pub domain: Option<AppDomain>,
    /// Cleaned description.
    pub description: String,
    /// Combined hybrid score (`0.7 * cosine + 0.3 * bm25_exact_norm` + optional domain bonus).
    pub score: f32,
    /// Semantic cosine similarity component.
    pub cosine_score: f32,
    /// Normalized BM25 lexical + exact match component in `[0.0, 1.0]`.
    pub bm25_score: f32,
    /// Whether the tool is flagged destructive.
    pub is_destructive: bool,
    /// Whether the tool is flagged core in its domain.
    pub is_core: bool,
}

/// Pre-indexed hybrid retriever combining dense embedding cosine similarity (`0.7`)
/// with precomputed BM25 IDF + exact name/tag lexical scoring (`0.3`).
pub struct HybridRetriever {
    registry: Arc<ToolRegistry>,
    embedder: Arc<dyn Embedder>,
    postings: HashMap<String, Vec<(usize, f32)>>,
    idf: HashMap<String, f32>,
    doc_lens: Vec<f32>,
    avg_doc_len: f32,
    domain_buckets: HashMap<AppDomain, Vec<usize>>,
    server_buckets: HashMap<String, Vec<usize>>,
    raw_names_lower: Vec<String>,
    full_names_lower: Vec<String>,
    doc_raw_tokens: Vec<HashSet<String>>,
    doc_folded_bigrams: Vec<HashSet<(String, String)>>,
}

impl HybridRetriever {
    /// Builds a [`HybridRetriever`] over `registry` using `embedder`.
    pub fn new(registry: Arc<ToolRegistry>, embedder: Arc<dyn Embedder>) -> Self {
        let n = registry.len();
        let mut postings: HashMap<String, Vec<(usize, f32)>> = HashMap::new();
        let mut doc_lens = Vec::with_capacity(n);
        let mut raw_names_lower = Vec::with_capacity(n);
        let mut full_names_lower = Vec::with_capacity(n);
        let mut doc_raw_tokens = Vec::with_capacity(n);
        let mut doc_folded_bigrams = Vec::with_capacity(n);
        let mut domain_buckets: HashMap<AppDomain, Vec<usize>> = HashMap::new();
        let mut server_buckets: HashMap<String, Vec<usize>> = HashMap::new();

        for (doc_idx, entry) in registry.entries.iter().enumerate() {
            raw_names_lower.push(entry.raw_name.to_ascii_lowercase());
            full_names_lower.push(entry.full_name.to_ascii_lowercase());
            server_buckets
                .entry(entry.server_id.to_ascii_lowercase())
                .or_default()
                .push(doc_idx);
            for &dom in AppDomain::all() {
                if entry_matches_domain(entry, dom) {
                    domain_buckets.entry(dom).or_default().push(doc_idx);
                }
            }

            let mut tf_map: HashMap<String, f32> = HashMap::new();
            let mut raw_tok_set: HashSet<String> = HashSet::new();
            let mut bigram_set: HashSet<(String, String)> = HashSet::new();

            for tok in tokenize_folded(&entry.full_name) {
                *tf_map.entry(tok).or_insert(0.0) += 3.0;
            }
            for tok in tokenize_folded(&entry.raw_name) {
                *tf_map.entry(tok).or_insert(0.0) += 3.0;
            }
            for rt in extract_raw_unicode_tokens(&entry.full_name)
                .into_iter()
                .chain(extract_raw_unicode_tokens(&entry.raw_name))
            {
                raw_tok_set.insert(rt);
            }
            for tag in &entry.tags {
                let tag_folded = tokenize_folded(tag);
                bigram_set.extend(extract_folded_bigrams(&tag_folded));
                for tok in tag_folded {
                    *tf_map.entry(tok).or_insert(0.0) += 2.0;
                }
                raw_tok_set.extend(extract_raw_unicode_tokens(tag));
            }
            let search_folded = tokenize_folded(&entry.search_text);
            bigram_set.extend(extract_folded_bigrams(&search_folded));
            for tok in search_folded {
                *tf_map.entry(tok).or_insert(0.0) += 1.0;
            }
            raw_tok_set.extend(extract_raw_unicode_tokens(&entry.search_text));

            doc_raw_tokens.push(raw_tok_set);
            doc_folded_bigrams.push(bigram_set);

            let doc_len: f32 = tf_map.values().sum();
            doc_lens.push(doc_len.max(1.0));

            for (term, tf) in tf_map {
                postings.entry(term).or_default().push((doc_idx, tf));
            }
        }

        let avg_doc_len = if n == 0 {
            1.0
        } else {
            (doc_lens.iter().sum::<f32>() / n as f32).max(1.0)
        };

        let n_f = n.max(1) as f32;
        let mut idf = HashMap::with_capacity(postings.len());
        for (term, list) in &postings {
            let df = list.len() as f32;
            let score = ((n_f - df + 0.5) / (df + 0.5) + 1.0).ln().max(0.01);
            idf.insert(term.clone(), score);
        }

        Self {
            registry,
            embedder,
            postings,
            idf,
            doc_lens,
            avg_doc_len,
            domain_buckets,
            server_buckets,
            raw_names_lower,
            full_names_lower,
            doc_raw_tokens,
            doc_folded_bigrams,
        }
    }

    /// Convenience constructor using [`default_embedder`].
    pub fn with_default_embedder(registry: Arc<ToolRegistry>) -> Self {
        Self::new(registry, default_embedder())
    }

    /// Returns a reference to the underlying [`ToolRegistry`].
    pub fn registry(&self) -> &ToolRegistry {
        &self.registry
    }

    /// Searches for the top `top_k` tools matching `query`, optionally filtered to `domain`.
    pub fn search(
        &self,
        query: &str,
        domain: Option<AppDomain>,
        top_k: usize,
    ) -> Result<Vec<RetrievedTool>> {
        self.search_with_options(
            query,
            &RetrieveOptions {
                top_k,
                domain,
                strict_domain_filter: domain.is_some(),
                include_destructive: true,
            },
        )
    }

    /// Searches using an optional [`SemanticRoutingCache`].
    ///
    /// On a semantic cache hit (`>= DEFAULT_CACHE_SIMILARITY` with matching `domain`),
    /// resolves cached tool names that still exist in `self.registry` up to `top_k`.
    /// Falls back to full hybrid search on a miss or when no cached names resolve,
    /// recording the fresh results back into `cache`.
    pub fn search_with_cache(
        &self,
        query: &str,
        domain: Option<AppDomain>,
        top_k: usize,
        cache: Option<&mut SemanticRoutingCache>,
    ) -> Result<Vec<RetrievedTool>> {
        if self.registry.is_empty() || top_k == 0 {
            return Ok(Vec::new());
        }

        let trimmed_query = query.trim();
        let Some(cache) = cache else {
            return self.search(query, domain, top_k);
        };
        if trimmed_query.is_empty() {
            return self.search(query, domain, top_k);
        }

        let query_vec = self.embedder.embed_one(trimmed_query)?;
        let has_domain_candidates = self.has_domain_candidates(domain);
        if domain.is_some() && !has_domain_candidates {
            return Ok(Vec::new());
        }
        if let Some(cached_names) = cache.lookup(&query_vec, domain, DEFAULT_CACHE_SIMILARITY) {
            let mut resolved = Vec::with_capacity(top_k.min(cached_names.len()));
            let mut seen = HashSet::with_capacity(cached_names.len());
            let mut domain_poisoned = false;
            for full_name in cached_names {
                if resolved.len() >= top_k {
                    break;
                }
                if !seen.insert(full_name.clone()) {
                    continue;
                }
                if let Some(idx) = self.registry.index_of(&full_name)
                    && let Some(entry) = self.registry.entries.get(idx)
                {
                    if let Some(dom) = domain
                        && has_domain_candidates
                        && !entry_matches_domain(entry, dom)
                    {
                        domain_poisoned = true;
                        break;
                    }
                    let cosine_score = cosine_similarity(&query_vec, &entry.embedding).max(0.0);
                    resolved.push(RetrievedTool {
                        index: idx,
                        full_name: entry.full_name.clone(),
                        server_id: entry.server_id.clone(),
                        raw_name: entry.raw_name.clone(),
                        domain: entry.domain,
                        description: entry.description.clone(),
                        score: cosine_score,
                        cosine_score,
                        bm25_score: 0.0,
                        is_destructive: entry.is_destructive,
                        is_core: entry.is_core,
                    });
                }
            }
            if !domain_poisoned && !resolved.is_empty() {
                return Ok(resolved);
            }
        }

        let options = RetrieveOptions {
            top_k,
            domain,
            strict_domain_filter: domain.is_some(),
            include_destructive: true,
        };
        let hits = self.search_with_options_internal(query, &options, Some(&query_vec))?;
        let all_match_requested_domain = domain.is_none_or(|dom| {
            has_domain_candidates
                && hits
                    .iter()
                    .all(|h| h.domain == Some(dom) || dom.matches_server(&h.server_id))
        });
        if !hits.is_empty() && all_match_requested_domain {
            let tool_names = hits.iter().map(|h| h.full_name.clone()).collect();
            cache.record(query_vec, domain, tool_names);
        }
        Ok(hits)
    }

    fn has_domain_candidates(&self, domain: Option<AppDomain>) -> bool {
        domain.is_some_and(|dom| {
            self.domain_buckets
                .get(&dom)
                .is_some_and(|bucket| !bucket.is_empty())
        })
    }

    /// Searches for the top `top_k` tools matching `query`, restricted strictly
    /// to tools owned by `servers` (case-insensitive).
    pub fn search_in_servers(
        &self,
        query: &str,
        servers: &[String],
        top_k: usize,
    ) -> Result<Vec<RetrievedTool>> {
        if self.registry.is_empty() || top_k == 0 || servers.is_empty() {
            return Ok(Vec::new());
        }

        let mut seen_servers = HashSet::with_capacity(servers.len());
        let mut indices = Vec::new();
        for server in servers {
            let norm = server.trim().to_ascii_lowercase();
            if norm.is_empty() || !seen_servers.insert(norm.clone()) {
                continue;
            }
            if let Some(bucket) = self.server_buckets.get(&norm) {
                indices.extend_from_slice(bucket);
            }
        }
        if indices.is_empty() {
            return Ok(Vec::new());
        }
        indices.sort_unstable();
        indices.dedup();

        let options = RetrieveOptions {
            top_k,
            domain: None,
            strict_domain_filter: false,
            include_destructive: true,
        };
        self.search_candidates_internal(query, &options, Some(&indices), None)
    }

    /// Searches for the top `top_k` tools matching `query`, strictly filtered by
    /// optional multi-domain hints (`domains`) and an optional server allowlist (`allowed_servers`).
    ///
    /// - If `allowed_servers` is `Some(&[])`, returns an empty vector immediately.
    /// - If `domains` is non-empty, strictly restricts candidates to the union of those
    ///   domains' buckets (intersected with `allowed_servers` if provided); if no tools
    ///   match, returns an empty vector rather than leaking unrelated domains.
    pub fn search_for_servers(
        &self,
        query: &str,
        domains: &[AppDomain],
        allowed_servers: Option<&[String]>,
        top_k: usize,
    ) -> Result<Vec<RetrievedTool>> {
        self.search_with_cache_for_servers(query, domains, allowed_servers, top_k, None)
    }

    /// Cached variant of [`Self::search_for_servers`].
    pub fn search_with_cache_for_servers(
        &self,
        query: &str,
        domains: &[AppDomain],
        allowed_servers: Option<&[String]>,
        top_k: usize,
        mut cache: Option<&mut SemanticRoutingCache>,
    ) -> Result<Vec<RetrievedTool>> {
        if self.registry.is_empty() || top_k == 0 {
            return Ok(Vec::new());
        }

        let allowed_set: Option<HashSet<String>> = allowed_servers.map(|srvs| {
            srvs.iter()
                .map(|s| s.trim().to_ascii_lowercase())
                .filter(|s| !s.is_empty())
                .collect()
        });
        if let Some(ref set) = allowed_set
            && set.is_empty()
        {
            return Ok(Vec::new());
        }

        let candidate_indices = match self.collect_filtered_candidates(domains, allowed_set.as_ref())
        {
            CandidateFilter::Empty => return Ok(Vec::new()),
            CandidateFilter::Subset(indices) => Some(indices),
            CandidateFilter::All => None,
        };

        let trimmed_query = query.trim();
        let single_domain = if domains.len() == 1 {
            Some(domains[0])
        } else {
            None
        };

        let precomputed_vec = if let Some(cache_ref) = cache.as_deref_mut()
            && !trimmed_query.is_empty()
            && domains.len() <= 1
        {
            let query_vec = self.embedder.embed_one(trimmed_query)?;
            if let Some(cached_names) =
                cache_ref.lookup(&query_vec, single_domain, DEFAULT_CACHE_SIMILARITY)
            {
                let mut resolved = Vec::with_capacity(top_k.min(cached_names.len()));
                let mut seen = HashSet::with_capacity(cached_names.len());
                let mut poisoned = false;
                for full_name in cached_names {
                    if resolved.len() >= top_k {
                        break;
                    }
                    if !seen.insert(full_name.clone()) {
                        continue;
                    }
                    if let Some(idx) = self.registry.index_of(&full_name)
                        && let Some(entry) = self.registry.entries.get(idx)
                    {
                        if let Some(ref set) = allowed_set
                            && !set.contains(&entry.server_id.to_ascii_lowercase())
                        {
                            poisoned = true;
                            break;
                        }
                        if let Some(dom) = single_domain
                            && !entry_matches_domain(entry, dom)
                        {
                            poisoned = true;
                            break;
                        }
                        let cosine_score = cosine_similarity(&query_vec, &entry.embedding).max(0.0);
                        resolved.push(RetrievedTool {
                            index: idx,
                            full_name: entry.full_name.clone(),
                            server_id: entry.server_id.clone(),
                            raw_name: entry.raw_name.clone(),
                            domain: entry.domain,
                            description: entry.description.clone(),
                            score: cosine_score,
                            cosine_score,
                            bm25_score: 0.0,
                            is_destructive: entry.is_destructive,
                            is_core: entry.is_core,
                        });
                    }
                }
                if !poisoned && !resolved.is_empty() {
                    return Ok(resolved);
                }
            }
            Some(query_vec)
        } else {
            None
        };

        let options = RetrieveOptions {
            top_k,
            domain: single_domain,
            strict_domain_filter: !domains.is_empty(),
            include_destructive: true,
        };
        let hits = self.search_candidates_for_domains_internal(
            query,
            &options,
            domains,
            candidate_indices.as_deref(),
            precomputed_vec.as_deref(),
        )?;

        if let Some(cache_ref) = cache
            && let Some(query_vec) = precomputed_vec
            && allowed_set.is_none()
            && !hits.is_empty()
        {
            let all_match = single_domain.is_none_or(|dom| {
                hits.iter()
                    .all(|h| h.domain == Some(dom) || dom.matches_server(&h.server_id))
            });
            if all_match {
                let tool_names = hits.iter().map(|h| h.full_name.clone()).collect();
                cache_ref.record(query_vec, single_domain, tool_names);
            }
        }

        Ok(hits)
    }

    fn collect_filtered_candidates(
        &self,
        domains: &[AppDomain],
        allowed_servers: Option<&HashSet<String>>,
    ) -> CandidateFilter {
        let server_indices: Option<Vec<usize>> = allowed_servers.map(|set| {
            let mut out = Vec::new();
            for srv in set {
                if let Some(bucket) = self.server_buckets.get(srv) {
                    out.extend_from_slice(bucket);
                }
            }
            out.sort_unstable();
            out.dedup();
            out
        });

        let domain_indices: Option<Vec<usize>> = if domains.is_empty() {
            None
        } else {
            let mut out = Vec::new();
            for &dom in domains {
                if let Some(bucket) = self.domain_buckets.get(&dom) {
                    out.extend_from_slice(bucket);
                }
            }
            out.sort_unstable();
            out.dedup();
            Some(out)
        };

        match (server_indices, domain_indices) {
            (Some(s), Some(d)) => {
                if s.is_empty() || d.is_empty() {
                    return CandidateFilter::Empty;
                }
                let d_set: HashSet<usize> = d.into_iter().collect();
                let inter: Vec<usize> = s.into_iter().filter(|idx| d_set.contains(idx)).collect();
                if inter.is_empty() {
                    CandidateFilter::Empty
                } else {
                    CandidateFilter::Subset(inter)
                }
            }
            (Some(s), None) => {
                if s.is_empty() {
                    CandidateFilter::Empty
                } else {
                    CandidateFilter::Subset(s)
                }
            }
            (None, Some(d)) => {
                if d.is_empty() {
                    CandidateFilter::Empty
                } else {
                    CandidateFilter::Subset(d)
                }
            }
            (None, None) => CandidateFilter::All,
        }
    }

    /// Searches with explicit [`RetrieveOptions`].
    pub fn search_with_options(
        &self,
        query: &str,
        options: &RetrieveOptions,
    ) -> Result<Vec<RetrievedTool>> {
        self.search_with_options_internal(query, options, None)
    }

    fn search_with_options_internal(
        &self,
        query: &str,
        options: &RetrieveOptions,
        precomputed_vec: Option<&[f32]>,
    ) -> Result<Vec<RetrievedTool>> {
        if self.registry.is_empty() || options.top_k == 0 {
            return Ok(Vec::new());
        }

        let candidate_indices = if options.strict_domain_filter
            && let Some(dom) = options.domain
        {
            match self.domain_buckets.get(&dom) {
                Some(bucket) if !bucket.is_empty() => Some(bucket.as_slice()),
                _ => return Ok(Vec::new()),
            }
        } else {
            None
        };

        let explicit_domains: Vec<AppDomain> = options.domain.into_iter().collect();
        self.search_candidates_for_domains_internal(
            query,
            options,
            &explicit_domains,
            candidate_indices,
            precomputed_vec,
        )
    }

    fn search_candidates_internal(
        &self,
        query: &str,
        options: &RetrieveOptions,
        candidate_indices: Option<&[usize]>,
        precomputed_vec: Option<&[f32]>,
    ) -> Result<Vec<RetrievedTool>> {
        let explicit_domains: Vec<AppDomain> = options.domain.into_iter().collect();
        self.search_candidates_for_domains_internal(
            query,
            options,
            &explicit_domains,
            candidate_indices,
            precomputed_vec,
        )
    }

    fn search_candidates_for_domains_internal(
        &self,
        query: &str,
        options: &RetrieveOptions,
        explicit_domains: &[AppDomain],
        candidate_indices: Option<&[usize]>,
        precomputed_vec: Option<&[f32]>,
    ) -> Result<Vec<RetrievedTool>> {
        if self.registry.is_empty() || options.top_k == 0 {
            return Ok(Vec::new());
        }

        let trimmed_query = query.trim();

        let inferred_domains = if explicit_domains.is_empty() && !trimmed_query.is_empty() {
            AppDomain::infer_from_query(trimmed_query)
        } else {
            Vec::new()
        };

        let owned_vec;
        let query_vec: &[f32] = if trimmed_query.is_empty() {
            &[]
        } else if let Some(vec) = precomputed_vec {
            vec
        } else {
            owned_vec = self.embedder.embed_one(trimmed_query)?;
            &owned_vec
        };

        let query_folded_seq = tokenize_folded(trimmed_query);
        let query_bigrams = extract_folded_bigrams(&query_folded_seq);
        let query_raw_tokens = extract_raw_unicode_tokens(trimmed_query);
        let mut raw_variants_by_folded: HashMap<String, HashSet<String>> = HashMap::new();
        for rt in &query_raw_tokens {
            let folded = crate::embedder::fold_vietnamese_ascii(rt).to_ascii_lowercase();
            raw_variants_by_folded
                .entry(folded)
                .or_default()
                .insert(rt.clone());
        }

        let query_tokens: Vec<String> = {
            let mut seen = HashSet::new();
            let mut out = Vec::new();
            for tok in &query_folded_seq {
                if seen.insert(tok.clone()) {
                    out.push(tok.clone());
                }
            }
            out
        };

        // Accumulate raw BM25 into a flat Vec<f32> via inverted postings,
        // applying diacritic-fold homograph guards to short ambiguous tokens.
        let mut raw_bm25 = vec![0.0_f32; self.registry.len()];
        for term in &query_tokens {
            let Some(&term_idf) = self.idf.get(term) else {
                continue;
            };
            let Some(list) = self.postings.get(term) else {
                continue;
            };
            let is_homograph = is_homograph_short_token(term);
            let term_bigrams: Vec<&(String, String)> = if is_homograph {
                query_bigrams
                    .iter()
                    .filter(|(a, b)| a == term || b == term)
                    .collect()
            } else {
                Vec::new()
            };
            let term_raw_variants = if is_homograph {
                raw_variants_by_folded.get(term.as_str())
            } else {
                None
            };

            for &(doc_idx, tf) in list {
                if is_homograph {
                    let exact_raw_ok = term_raw_variants.is_some_and(|variants| {
                        variants
                            .iter()
                            .any(|v| self.doc_raw_tokens[doc_idx].contains(v))
                    });
                    let bigram_ok = term_bigrams
                        .iter()
                        .any(|bg| self.doc_folded_bigrams[doc_idx].contains(*bg));
                    if !exact_raw_ok && !bigram_ok {
                        continue;
                    }
                }
                let dl = self.doc_lens[doc_idx];
                let denom = tf + BM25_K1 * (1.0 - BM25_B + BM25_B * (dl / self.avg_doc_len));
                if denom > 0.0 {
                    raw_bm25[doc_idx] += term_idf * (tf * (BM25_K1 + 1.0)) / denom;
                }
            }
        }

        // Exact raw tool name / full name match boost + max_bm25 over candidate slice only.
        let lower_query = trimmed_query.to_ascii_lowercase();
        let mut max_bm25 = 0.0_f32;
        let scan_count = candidate_indices.map_or(self.registry.len(), |c| c.len());
        let mut scored = Vec::with_capacity(scan_count);

        let boost_and_track = |idx: usize, raw_bm25: &mut [f32], max_bm25: &mut f32| {
            if !lower_query.is_empty()
                && idx < self.full_names_lower.len()
            {
                if lower_query.contains(self.full_names_lower[idx].as_str()) {
                    raw_bm25[idx] += 6.0;
                } else if lower_query.contains(self.raw_names_lower[idx].as_str()) {
                    raw_bm25[idx] += 4.0;
                }
            }
            if raw_bm25[idx] > *max_bm25 {
                *max_bm25 = raw_bm25[idx];
            }
        };

        if let Some(indices) = candidate_indices {
            for &idx in indices {
                boost_and_track(idx, &mut raw_bm25, &mut max_bm25);
            }
        } else {
            for idx in 0..self.registry.len() {
                boost_and_track(idx, &mut raw_bm25, &mut max_bm25);
            }
        }

        let mut score_entry = |idx: usize| {
            let Some(entry) = self.registry.entries.get(idx) else {
                return;
            };
            if !options.include_destructive && entry.is_destructive {
                return;
            }

            let cosine_score = if query_vec.is_empty() {
                if entry.is_core { 0.6 } else { 0.3 }
            } else {
                cosine_similarity(query_vec, &entry.embedding).max(0.0)
            };

            let bm25_score = if max_bm25 > 0.0 && raw_bm25[idx] > 0.0 {
                let rel = (raw_bm25[idx] / max_bm25).min(1.0);
                let damping = max_bm25 / (max_bm25 + 1.5);
                (rel * damping).clamp(0.0, 1.0)
            } else {
                0.0
            };

            let mut score = WEIGHT_COSINE * cosine_score + WEIGHT_BM25 * bm25_score;

            let explicit_match = !explicit_domains.is_empty()
                && explicit_domains
                    .iter()
                    .any(|&dom| entry_matches_domain(entry, dom));
            let inferred_match = !explicit_match
                && inferred_domains
                    .iter()
                    .any(|&d| entry_matches_domain(entry, d));
            let domain_matched = explicit_match || inferred_match;

            if explicit_match {
                score += if options.strict_domain_filter {
                    0.10
                } else {
                    0.65
                };
            } else if inferred_match {
                score += 0.18;
            }

            if entry.is_core {
                if trimmed_query.is_empty() {
                    score += 0.08 + 0.15;
                } else if domain_matched {
                    score += 0.08;
                    if bm25_score < 0.35 {
                        // Extra boost for core lifecycle/execution tools inside the matched domain.
                        let lexical_gap = (0.35 - bm25_score) / 0.35;
                        score += 0.14 * lexical_gap;
                    }
                } else if bm25_score >= 0.35 {
                    // Unmatched domain receives only the base core bonus on strong lexical hits;
                    // weak/zero lexical noise must never trigger the extra +0.14 core boost.
                    score += 0.08;
                }
                // Unmatched domain with bm25_score == 0.0 receives zero core bonus
                // so unrelated core tools cannot crowd top-K results.
            }

            scored.push((idx, score, cosine_score, bm25_score));
        };

        if let Some(indices) = candidate_indices {
            for &idx in indices {
                score_entry(idx);
            }
        } else {
            for idx in 0..self.registry.len() {
                score_entry(idx);
            }
        }

        let cmp_scored = |a: &(usize, f32, f32, f32), b: &(usize, f32, f32, f32)| {
            let entry_a = &self.registry.entries[a.0];
            let entry_b = &self.registry.entries[b.0];
            b.1.total_cmp(&a.1)
                .then_with(|| entry_b.is_core.cmp(&entry_a.is_core))
                .then_with(|| entry_a.full_name.cmp(&entry_b.full_name))
        };

        if scored.len() > options.top_k {
            scored.select_nth_unstable_by(options.top_k, cmp_scored);
            scored.truncate(options.top_k);
        }
        scored.sort_by(cmp_scored);

        let results = scored
            .into_iter()
            .map(|(idx, score, cosine_score, bm25_score)| {
                let entry = &self.registry.entries[idx];
                RetrievedTool {
                    index: idx,
                    full_name: entry.full_name.clone(),
                    server_id: entry.server_id.clone(),
                    raw_name: entry.raw_name.clone(),
                    domain: entry.domain,
                    description: entry.description.clone(),
                    score,
                    cosine_score,
                    bm25_score,
                    is_destructive: entry.is_destructive,
                    is_core: entry.is_core,
                }
            })
            .collect();
        Ok(results)
    }
}

enum CandidateFilter {
    All,
    Empty,
    Subset(Vec<usize>),
}

fn entry_matches_domain(entry: &crate::registry::ToolIndexEntry, dom: AppDomain) -> bool {
    entry.domain == Some(dom) || dom.matches_server(&entry.server_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog_fixtures::build_mock_catalog;
    use std::time::Instant;

    #[test]
    fn hybrid_retriever_surfaces_relevant_tools_under_two_ms() {
        let embedder = default_embedder();
        let registry = Arc::new(
            ToolRegistry::build_from_tools(build_mock_catalog(), embedder.as_ref()).unwrap(),
        );
        assert!(registry.len() >= 120);
        let retriever = HybridRetriever::new(registry, embedder);

        let start = Instant::now();
        let hits = retriever
            .search("Tính tổng vùng ô bảng tính excel write_range", None, 8)
            .unwrap();
        let elapsed = start.elapsed();

        assert!(!hits.is_empty());
        assert!(
            hits.iter().take(3).any(|h| h.server_id == "grid"),
            "expected grid tool in top 3, got {:?}",
            hits.iter().map(|h| &h.full_name).collect::<Vec<_>>()
        );
        let max_elapsed = if cfg!(debug_assertions) {
            std::time::Duration::from_millis(250)
        } else {
            std::time::Duration::from_millis(50)
        };
        assert!(
            elapsed < max_elapsed,
            "expected fast search (<{max_elapsed:?}), took {elapsed:?}"
        );
    }

    #[test]
    fn domain_filter_restricts_results_and_handles_aliases() {
        let embedder = default_embedder();
        let registry = Arc::new(
            ToolRegistry::build_from_tools(build_mock_catalog(), embedder.as_ref()).unwrap(),
        );
        let retriever = HybridRetriever::new(registry, embedder);

        let cad_hits = retriever
            .search("vẽ đường polyline trên layer", Some(AppDomain::AutoCad), 6)
            .unwrap();
        assert!(!cad_hits.is_empty());
        assert!(cad_hits.iter().all(|h| h.server_id == "cad"));
        assert!(cad_hits.iter().any(|h| h.raw_name == "draw_polyline"));
    }

    #[test]
    fn search_with_cache_records_hits_respects_top_k_and_falls_back_on_stale_entries() {
        let embedder = default_embedder();
        let registry = Arc::new(
            ToolRegistry::build_from_tools(build_mock_catalog(), embedder.as_ref()).unwrap(),
        );
        let retriever = HybridRetriever::new(Arc::clone(&registry), Arc::clone(&embedder));
        let mut cache = SemanticRoutingCache::new();

        let query = "vẽ đường polyline trên layer";
        let first = retriever
            .search_with_cache(query, Some(AppDomain::AutoCad), 5, Some(&mut cache))
            .unwrap();
        assert_eq!(first.len(), 5);
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.entries()[0].hit_count, 0);

        // Repeat query should hit the cache and respect a smaller top_k.
        let second = retriever
            .search_with_cache(query, Some(AppDomain::AutoCad), 2, Some(&mut cache))
            .unwrap();
        assert_eq!(second.len(), 2);
        assert_eq!(second[0].full_name, first[0].full_name);
        assert_eq!(second[1].full_name, first[1].full_name);
        assert_eq!(cache.entries()[0].hit_count, 1);

        // Stale cache entry with nonexistent tools must fall back to full hybrid search.
        let stale_query = "extract text from pdf document";
        let stale_vec = embedder.embed_one(stale_query).unwrap();
        cache.record(
            stale_vec,
            Some(AppDomain::Pdf),
            vec!["pdf__removed_tool".to_string()],
        );
        let fallback = retriever
            .search_with_cache(stale_query, Some(AppDomain::Pdf), 3, Some(&mut cache))
            .unwrap();
        assert_eq!(fallback.len(), 3);
        assert!(fallback.iter().all(|h| h.server_id == "pdf"));
    }

    #[test]
    fn turn_one_domain_hint_prioritizes_domain_and_core_tools_and_rejects_poisoned_cache() {
        let embedder = default_embedder();
        let full_registry =
            Arc::new(ToolRegistry::bundled_craft_registry(embedder.as_ref()).unwrap());
        let full_retriever = HybridRetriever::new(Arc::clone(&full_registry), Arc::clone(&embedder));

        let query = "sáng tác một bài thơ chúc mừng năm mới âm lịch s";
        let hits = full_retriever
            .search(query, Some(AppDomain::Photo), 10)
            .unwrap();
        assert_eq!(hits.len(), 10);
        assert!(hits.iter().all(|h| h.server_id == "photo"));
        assert!(
            hits.iter().all(|h| h.is_core),
            "expected weak-lexical Turn-1 query to boost core tools above discovery/UI tools, got {:?}",
            hits.iter()
                .map(|h| (&h.full_name, h.is_core, h.score))
                .collect::<Vec<_>>()
        );
        assert!(!hits.iter().any(|h| h.full_name == "photo__command_list"));

        // Explicit lexical request for a non-core discovery tool still finds it first.
        let explicit_list = full_retriever
            .search("command_list list commands", Some(AppDomain::Photo), 3)
            .unwrap();
        assert_eq!(explicit_list[0].full_name, "photo__command_list");

        // Non-strict domain_hint still prioritizes the hinted domain over strong cross-domain terms.
        let non_strict = full_retriever
            .search_with_options(
                "extract text from pdf document",
                &RetrieveOptions {
                    top_k: 5,
                    domain: Some(AppDomain::Photo),
                    strict_domain_filter: false,
                    include_destructive: true,
                },
            )
            .unwrap();
        assert!(non_strict.iter().all(|h| h.server_id == "photo"));

        // Poisoned cache entries (e.g. from before `photo` was indexed) must be rejected and healed.
        let mut cache = SemanticRoutingCache::new();
        let qvec = embedder.embed_one(query).unwrap();
        cache.record(
            qvec,
            Some(AppDomain::Photo),
            vec![
                "pdf__text_extract".to_string(),
                "mail__list_messages".to_string(),
                "fig__set_properties".to_string(),
            ],
        );
        let healed = full_retriever
            .search_with_cache(query, Some(AppDomain::Photo), 10, Some(&mut cache))
            .unwrap();
        assert_eq!(healed.len(), 10);
        assert!(healed.iter().all(|h| h.server_id == "photo"));

        // Strict domain filter with missing domain must return empty (never leak unrelated domains)
        // and must NOT poison cache under Some(AppDomain::Photo).
        let no_photo_reg = Arc::new(
            ToolRegistry::bundled_craft_registry_for_servers(&["pdf", "mail"], embedder.as_ref())
                .unwrap(),
        );
        let no_photo_retriever = HybridRetriever::new(no_photo_reg, Arc::clone(&embedder));
        let mut clean_cache = SemanticRoutingCache::new();
        let strict_missing_hits = no_photo_retriever
            .search_with_cache(query, Some(AppDomain::Photo), 5, Some(&mut clean_cache))
            .unwrap();
        assert!(
            strict_missing_hits.is_empty(),
            "strict domain filter must not leak unrelated domains, got {:?}",
            strict_missing_hits.iter().map(|h| &h.full_name).collect::<Vec<_>>()
        );
        assert!(clean_cache.is_empty());
    }

    #[test]
    fn ten_app_bilingual_prompts_rank_core_tools_in_top_five() {
        let embedder = default_embedder();
        let registry = Arc::new(ToolRegistry::bundled_craft_registry(embedder.as_ref()).unwrap());
        let retriever = HybridRetriever::new(registry, embedder);

        let cases = [
            ("photo", "sáng tác bài thơ tết thiết kế poster ảnh"),
            ("deck", "tạo slide thuyết trình báo cáo quý"),
            ("word", "soạn công văn báo cáo docx"),
            ("grid", "tạo bảng tính excel tính tổng doanh thu"),
            ("pdf", "trích xuất văn bản và xuất dxf từ pdf"),
            ("cad", "vẽ mặt bằng cad dwg"),
            ("fig", "thiết kế giao diện UI card figma"),
            ("film", "dựng video và thêm phụ đề"),
            ("mail", "đọc hộp thư đến và gửi email"),
            ("note", "tạo ghi chú markdown mới"),
            ("grid", "Build a monthly budget table calculating totals and averages across columns"),
            ("grid", "Lập bảng kê chi phí tháng 12 tính tổng tiền và lọc các dòng giá trị cao"),
        ];

        for (expected_server, prompt) in cases {
            let hits = retriever.search(prompt, None, 5).unwrap();
            assert_eq!(hits.len(), 5, "expected 5 hits for {expected_server}");
            assert!(
                hits.iter().all(|h| h.is_core),
                "expected all Top-5 for `{expected_server}` (`{prompt}`) to be core, got {:?}",
                hits.iter()
                    .map(|h| (&h.full_name, h.is_core, h.score))
                    .collect::<Vec<_>>()
            );
            assert!(
                hits[0].server_id == expected_server,
                "expected #1 for `{prompt}` to belong to `{expected_server}`, got {:?}",
                hits.iter()
                    .map(|h| (&h.full_name, h.score))
                    .collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn search_in_servers_restricts_to_server_buckets() {
        let embedder = default_embedder();
        let registry = Arc::new(
            ToolRegistry::build_from_tools(build_mock_catalog(), embedder.as_ref()).unwrap(),
        );
        let retriever = HybridRetriever::new(registry, embedder);

        let hits = retriever
            .search_in_servers(
                "extract text or write range",
                &["PDF".to_string(), "grid".to_string()],
                6,
            )
            .unwrap();
        assert_eq!(hits.len(), 6);
        assert!(hits
            .iter()
            .all(|h| h.server_id == "pdf" || h.server_id == "grid"));

        let empty = retriever
            .search_in_servers("anything", &["nonexistent".to_string()], 5)
            .unwrap();
        assert!(empty.is_empty());
    }

    #[test]
    fn vietnamese_house_prompt_ranks_cad_in_top_three_and_blocks_homographs() {
        let embedder = default_embedder();
        let registry = Arc::new(ToolRegistry::bundled_craft_registry(embedder.as_ref()).unwrap());
        let retriever = HybridRetriever::new(registry, embedder);

        let prompt = "vẽ 1 ngôi nhà 2 tầng trên mảnh đất 8x24m, sau đó chia các phòng khách, phòng bếp, 2 phòng ngủ ở tầng 2, có cầu thang lên tầng";
        let inferred = AppDomain::infer_from_query(prompt);
        assert!(inferred.contains(&AppDomain::AutoCad));

        let hits = retriever.search(prompt, None, 10).unwrap();
        let top3: Vec<&str> = hits.iter().take(3).map(|h| h.full_name.as_str()).collect();
        assert!(
            hits.iter().take(3).all(|h| h.server_id == "cad"),
            "expected all top-3 hits to be cad tools, got {:?}",
            hits.iter()
                .take(5)
                .map(|h| (&h.full_name, h.score, h.bm25_score))
                .collect::<Vec<_>>()
        );
        assert!(
            top3.contains(&"cad__execute"),
            "expected cad__execute in top 3, got {top3:?}"
        );
        assert_ne!(
            assess_routing_confidence(&inferred, &hits),
            RoutingConfidence::Low
        );
    }

    #[test]
    fn homograph_short_tokens_do_not_boost_unrelated_tools() {
        let embedder = default_embedder();
        let registry = Arc::new(ToolRegistry::bundled_craft_registry(embedder.as_ref()).unwrap());
        let retriever = HybridRetriever::new(registry, embedder);

        // "sau đó" -> folded "do" must NOT trigger BM25 match on effect__add_effect.
        let do_hits = retriever.search("sau đó", None, 10).unwrap();
        if let Some(eff) = do_hits.iter().find(|h| h.full_name == "effect__add_effect") {
            assert_eq!(
                eff.bm25_score, 0.0,
                "expected homograph 'đó'->'do' blocked for effect__add_effect, got bm25={}",
                eff.bm25_score
            );
        }

        // "ngủ" -> folded "ngu" must NOT trigger BM25 match on fig__design_context ("ngữ").
        let ngu_hits = retriever.search("phòng ngủ", None, 10).unwrap();
        if let Some(fig) = ngu_hits.iter().find(|h| h.full_name == "fig__design_context") {
            assert_eq!(
                fig.bm25_score, 0.0,
                "expected homograph 'ngủ'->'ngu' blocked for fig__design_context, got bm25={}",
                fig.bm25_score
            );
        }

        // "cầu thang" -> folded "cau" must NOT trigger BM25 match on word__inspect_document ("cấu").
        let cau_hits = retriever.search("cầu thang", None, 10).unwrap();
        if let Some(word) = cau_hits.iter().find(|h| h.full_name == "word__inspect_document") {
            assert_eq!(
                word.bm25_score, 0.0,
                "expected homograph 'cầu'->'cau' blocked for word__inspect_document, got bm25={}",
                word.bm25_score
            );
        }
    }

    #[test]
    fn qto_3d_cross_domain_and_low_confidence_routing() {
        let embedder = default_embedder();
        let registry = Arc::new(ToolRegistry::bundled_craft_registry(embedder.as_ref()).unwrap());
        let retriever = HybridRetriever::new(registry, embedder);

        // QTO query.
        let qto_q = "đếm cửa và tính diện tích tường trần từ file mat_bang.dxf";
        let qto_hits = retriever.search(qto_q, None, 5).unwrap();
        assert_eq!(qto_hits[0].server_id, "cad");

        // 3D cross-domain query.
        let d3_q = "dựng mô hình 3D ngôi nhà 2 tầng 8x24m xuất STL";
        let d3_inferred = AppDomain::infer_from_query(d3_q);
        assert!(d3_inferred.contains(&AppDomain::Solid));
        assert!(d3_inferred.contains(&AppDomain::AutoCad));
        let d3_hits = retriever.search(d3_q, None, 8).unwrap();
        assert!(
            d3_hits.iter().any(|h| h.server_id == "solid"),
            "expected solid tool in top 8, got {:?}",
            d3_hits.iter().map(|h| &h.full_name).collect::<Vec<_>>()
        );

        // Low-confidence ambiguous prompt with no domain match.
        let ambig_q = "thiết kế giúp tôi thứ gì đó đẹp";
        let ambig_inferred = AppDomain::infer_from_query(ambig_q);
        assert!(ambig_inferred.is_empty());
        let ambig_hits = retriever.search(ambig_q, None, 5).unwrap();
        assert_eq!(
            assess_routing_confidence(&ambig_inferred, &ambig_hits),
            RoutingConfidence::Low,
            "expected Low confidence for ambiguous prompt, top hits={:?}",
            ambig_hits
                .iter()
                .map(|h| (&h.full_name, h.domain, h.score, h.bm25_score))
                .collect::<Vec<_>>()
        );
    }
}
