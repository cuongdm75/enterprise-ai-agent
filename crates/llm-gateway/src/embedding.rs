use std::sync::Arc;
use std::time::Instant;

use chrono::Utc;
use serde::{Deserialize, Serialize};

use crate::accounting::{CallRecord, UsageLedger};
use crate::router::LlmGateway;
use crate::types::{
    EmbeddingRequest, EmbeddingResponse, GatewayError, GatewayResult, ProviderKind, UsageStats,
};

pub const DEFAULT_LOCAL_EMBEDDING_DIM: usize = 384;
pub const DEFAULT_EMBEDDING_BATCH_SIZE: usize = 64;
pub const LOCAL_FALLBACK_MODEL_NAME: &str = "local-fallback-384";

/// Normalizes `vec` in-place to unit L2 norm and returns the original L2 norm.
/// Zero vectors (or non-finite norms) are left unchanged and return `0.0`.
pub fn l2_normalize(vec: &mut [f32]) -> f32 {
    let sum_sq: f64 = vec.iter().map(|&v| f64::from(v) * f64::from(v)).sum();
    if !sum_sq.is_finite() || sum_sq <= 0.0 {
        return 0.0;
    }
    let norm = sum_sq.sqrt() as f32;
    if !norm.is_finite() || norm <= 0.0 {
        return 0.0;
    }
    for v in vec.iter_mut() {
        *v /= norm;
    }
    norm
}

/// Returns an L2-normalized copy of `vec`.
pub fn l2_normalized(mut vec: Vec<f32>) -> Vec<f32> {
    l2_normalize(&mut vec);
    vec
}

/// Computes cosine similarity between two slices.
/// Returns `0.0` if lengths differ, either slice is empty, or either norm is zero.
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let mut dot = 0.0_f64;
    let mut norm_a = 0.0_f64;
    let mut norm_b = 0.0_f64;
    for (&x, &y) in a.iter().zip(b.iter()) {
        let xf = f64::from(x);
        let yf = f64::from(y);
        dot += xf * yf;
        norm_a += xf * xf;
        norm_b += yf * yf;
    }
    let denom = (norm_a * norm_b).sqrt();
    if !denom.is_finite() || denom <= 0.0 {
        return 0.0;
    }
    (dot / denom) as f32
}

/// Deterministic Vietnamese-aware ASCII folding to lowercase.
/// Maps all Vietnamese vowels with tone/diacritic marks and `đ/Đ` to plain ASCII.
pub fn fold_vietnamese_ascii(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            'a' | 'à' | 'á' | 'ả' | 'ã' | 'ạ' | 'ă' | 'ằ' | 'ắ' | 'ẳ' | 'ẵ' | 'ặ' | 'â' | 'ầ'
            | 'ấ' | 'ẩ' | 'ẫ' | 'ậ' | 'A' | 'À' | 'Á' | 'Ả' | 'Ã' | 'Ạ' | 'Ă' | 'Ằ' | 'Ắ' | 'Ẳ'
            | 'Ẵ' | 'Ặ' | 'Â' | 'Ầ' | 'Ấ' | 'Ẩ' | 'Ẫ' | 'Ậ' | 'ä' | 'Ä' | 'å' | 'Å' => {
                out.push('a')
            }
            'e' | 'è' | 'é' | 'ẻ' | 'ẽ' | 'ẹ' | 'ê' | 'ề' | 'ế' | 'ể' | 'ễ' | 'ệ' | 'E' | 'È'
            | 'É' | 'Ẻ' | 'Ẽ' | 'Ẹ' | 'Ê' | 'Ề' | 'Ế' | 'Ể' | 'Ễ' | 'Ệ' | 'ë' | 'Ë' => {
                out.push('e')
            }
            'i' | 'ì' | 'í' | 'ỉ' | 'ĩ' | 'ị' | 'I' | 'Ì' | 'Í' | 'Ỉ' | 'Ĩ' | 'Ị' | 'î' | 'Î'
            | 'ï' | 'Ï' => out.push('i'),
            'o' | 'ò' | 'ó' | 'ỏ' | 'õ' | 'ọ' | 'ô' | 'ồ' | 'ố' | 'ổ' | 'ỗ' | 'ộ' | 'ơ' | 'ờ'
            | 'ớ' | 'ở' | 'ỡ' | 'ợ' | 'O' | 'Ò' | 'Ó' | 'Ỏ' | 'Õ' | 'Ọ' | 'Ô' | 'Ồ' | 'Ố' | 'Ổ'
            | 'Ỗ' | 'Ộ' | 'Ơ' | 'Ờ' | 'Ớ' | 'Ở' | 'Ỡ' | 'Ợ' | 'ö' | 'Ö' => out.push('o'),
            'u' | 'ù' | 'ú' | 'ủ' | 'ũ' | 'ụ' | 'ư' | 'ừ' | 'ứ' | 'ử' | 'ữ' | 'ự' | 'U' | 'Ù'
            | 'Ú' | 'Ủ' | 'Ũ' | 'Ụ' | 'Ư' | 'Ừ' | 'Ứ' | 'Ử' | 'Ữ' | 'Ự' | 'û' | 'Û' | 'ü' | 'Ü' => {
                out.push('u')
            }
            'y' | 'ỳ' | 'ý' | 'ỷ' | 'ỹ' | 'ỵ' | 'Y' | 'Ỳ' | 'Ý' | 'Ỷ' | 'Ỹ' | 'Ỵ' | 'ÿ' | 'Ÿ' => {
                out.push('y')
            }
            'đ' | 'Đ' => out.push('d'),
            'ç' | 'Ç' => out.push('c'),
            'ñ' | 'Ñ' => out.push('n'),
            c if c.is_ascii() => out.push(c.to_ascii_lowercase()),
            // Ignore Unicode combining diacritical marks (NFD decomposed Vietnamese)
            '\u{0300}'..='\u{036F}' => {}
            other => {
                for lower in other.to_lowercase() {
                    out.push(lower);
                }
            }
        }
    }
    out
}

pub(crate) fn estimate_prompt_tokens(inputs: &[String]) -> u64 {
    inputs
        .iter()
        .map(|s| {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                0
            } else {
                let words = trimmed.split_whitespace().count();
                let by_bytes = trimmed.len().div_ceil(4);
                words.max(by_bytes).max(1) as u64
            }
        })
        .sum()
}

const FNV_OFFSET: u64 = 0xcbf29ce484222325;
const FNV_PRIME: u64 = 0x00000100000001b3;

#[inline]
fn fnv1a_64_step(mut hash: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(FNV_PRIME);
    }
    hash
}

#[inline]
fn fnv1a_64(seed: u64, bytes: &[u8]) -> u64 {
    fnv1a_64_step(FNV_OFFSET ^ seed, bytes)
}

#[inline]
fn add_hashed_feature_hash(vec: &mut [f32], h: u64, weight: f32) {
    let idx = (h as usize) % vec.len();
    let sign = if ((h >> 32) & 1) == 0 { 1.0_f32 } else { -1.0_f32 };
    vec[idx] += sign * weight;
}

#[inline]
fn add_hashed_feature(vec: &mut [f32], seed: u64, feature: &[u8], weight: f32) {
    if vec.is_empty() || feature.is_empty() {
        return;
    }
    add_hashed_feature_hash(vec, fnv1a_64(seed, feature), weight);
}

/// Deterministic, zero-network 384-dim feature-hash/n-gram embedder with
/// Vietnamese ASCII-folding awareness and L2 normalization.
#[derive(Debug, Clone)]
pub struct LocalFallbackEmbedder {
    dim: usize,
    model: String,
}

impl Default for LocalFallbackEmbedder {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalFallbackEmbedder {
    pub fn new() -> Self {
        Self {
            dim: DEFAULT_LOCAL_EMBEDDING_DIM,
            model: LOCAL_FALLBACK_MODEL_NAME.to_string(),
        }
    }

    pub fn with_dim(dim: usize) -> Self {
        let safe_dim = dim.max(1);
        let model = if safe_dim == DEFAULT_LOCAL_EMBEDDING_DIM {
            LOCAL_FALLBACK_MODEL_NAME.to_string()
        } else {
            format!("local-fallback-{safe_dim}")
        };
        Self {
            dim: safe_dim,
            model,
        }
    }

    pub fn dim(&self) -> usize {
        self.dim
    }

    pub fn model_name(&self) -> &str {
        &self.model
    }

    pub fn embed_one(&self, text: &str) -> Vec<f32> {
        self.embed_one_with_dim(text, self.dim)
    }

    pub fn embed_one_with_dim(&self, text: &str, dim: usize) -> Vec<f32> {
        let safe_dim = dim.max(1);
        let mut vec = vec![0.0_f32; safe_dim];

        let folded = fold_vietnamese_ascii(text);
        let tokens: Vec<&str> = folded
            .split(|c: char| !c.is_alphanumeric())
            .filter(|t| !t.is_empty())
            .collect();

        if tokens.is_empty() {
            return vec;
        }

        // 1. Folded word unigrams (primary semantic signal)
        for token in &tokens {
            add_hashed_feature(&mut vec, 0x11, token.as_bytes(), 2.0);

            // 2. Character trigrams on folded tokens for morphological & typo resilience
            let bytes = token.as_bytes();
            if bytes.len() >= 2 {
                let first = [b'^', bytes[0], bytes[1]];
                add_hashed_feature(&mut vec, 0x22, &first, 0.55);
                for trigram in bytes.windows(3) {
                    add_hashed_feature(&mut vec, 0x22, trigram, 0.55);
                }
                let last = [bytes[bytes.len() - 2], bytes[bytes.len() - 1], b'$'];
                add_hashed_feature(&mut vec, 0x22, &last, 0.55);
            }
        }

        // 3. Folded word bigrams (phrase order signal) — streamed FNV-1a with zero heap alloc
        for pair in tokens.windows(2) {
            let mut h = fnv1a_64_step(FNV_OFFSET ^ 0x33, pair[0].as_bytes());
            h = fnv1a_64_step(h, b" ");
            h = fnv1a_64_step(h, pair[1].as_bytes());
            add_hashed_feature_hash(&mut vec, h, 1.5);
        }

        // 4. Lightweight original lowercase UTF-8 token signal to preserve slight diacritic nuance
        let lower_orig = text.to_lowercase();
        for raw_tok in lower_orig
            .split(|c: char| !c.is_alphanumeric())
            .filter(|t| !t.is_empty())
        {
            add_hashed_feature(&mut vec, 0x44, raw_tok.as_bytes(), 0.35);
        }

        l2_normalize(&mut vec);
        vec
    }

    pub fn embed_batch(&self, req: EmbeddingRequest) -> GatewayResult<EmbeddingResponse> {
        let target_dim = req.dimensions.filter(|&d| d > 0).unwrap_or(self.dim);
        let embeddings: Vec<Vec<f32>> = req
            .inputs
            .iter()
            .map(|text| self.embed_one_with_dim(text, target_dim))
            .collect();

        let usage = UsageStats {
            prompt_tokens: estimate_prompt_tokens(&req.inputs),
            completion_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
        };

        let model = if target_dim == self.dim {
            self.model.clone()
        } else {
            format!("local-fallback-{target_dim}")
        };

        Ok(EmbeddingResponse {
            embeddings,
            dim: target_dim,
            model,
            usage,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmbeddingMode {
    ApiWithFallback,
    LocalOnly,
    ApiOnly,
}

/// Unified dual-mode embedding facade supporting remote API providers via `LlmGateway`
/// and seamless deterministic 384-dim local fallback when offline or in tests.
#[derive(Clone)]
pub struct EmbeddingService {
    mode: EmbeddingMode,
    gateway: Option<Arc<LlmGateway>>,
    local: LocalFallbackEmbedder,
    default_model: String,
    default_dimensions: Option<usize>,
    ledger: Option<UsageLedger>,
}

impl EmbeddingService {
    pub fn local_only() -> Self {
        let local = LocalFallbackEmbedder::new();
        let default_model = local.model_name().to_string();
        Self {
            mode: EmbeddingMode::LocalOnly,
            gateway: None,
            local,
            default_model,
            default_dimensions: None,
            ledger: None,
        }
    }

    pub fn local_only_with_dim(dim: usize) -> Self {
        let local = LocalFallbackEmbedder::with_dim(dim);
        let resolved_dim = local.dim();
        let default_model = local.model_name().to_string();
        Self {
            mode: EmbeddingMode::LocalOnly,
            gateway: None,
            local,
            default_model,
            default_dimensions: Some(resolved_dim),
            ledger: None,
        }
    }

    pub fn api_with_fallback(
        gateway: Arc<LlmGateway>,
        default_model: impl Into<String>,
    ) -> Self {
        let ledger = Some(gateway.ledger().clone());
        Self {
            mode: EmbeddingMode::ApiWithFallback,
            gateway: Some(gateway),
            local: LocalFallbackEmbedder::new(),
            default_model: default_model.into(),
            default_dimensions: None,
            ledger,
        }
    }

    pub fn api_only(gateway: Arc<LlmGateway>, default_model: impl Into<String>) -> Self {
        let ledger = Some(gateway.ledger().clone());
        Self {
            mode: EmbeddingMode::ApiOnly,
            gateway: Some(gateway),
            local: LocalFallbackEmbedder::new(),
            default_model: default_model.into(),
            default_dimensions: None,
            ledger,
        }
    }

    pub fn new(
        mode: EmbeddingMode,
        gateway: Option<Arc<LlmGateway>>,
        local: LocalFallbackEmbedder,
        default_model: impl Into<String>,
    ) -> Self {
        let ledger = gateway.as_ref().map(|g| g.ledger().clone());
        Self {
            mode,
            gateway,
            local,
            default_model: default_model.into(),
            default_dimensions: None,
            ledger,
        }
    }

    pub fn with_dimensions(mut self, dimensions: usize) -> Self {
        if dimensions > 0 {
            self.default_dimensions = Some(dimensions);
        }
        self
    }

    pub fn with_ledger(mut self, ledger: UsageLedger) -> Self {
        self.ledger = Some(ledger);
        self
    }

    pub fn mode(&self) -> EmbeddingMode {
        self.mode
    }

    pub fn local_dim(&self) -> usize {
        self.local.dim()
    }

    pub fn default_model(&self) -> &str {
        &self.default_model
    }

    pub fn ledger(&self) -> Option<&UsageLedger> {
        self.ledger.as_ref()
    }

    pub async fn embed_batch(&self, mut req: EmbeddingRequest) -> GatewayResult<EmbeddingResponse> {
        if req.model.trim().is_empty() {
            req.model = self.default_model.clone();
        }
        if req.dimensions.is_none() {
            req.dimensions = self.default_dimensions;
        }

        match self.mode {
            EmbeddingMode::LocalOnly => self.run_local(req, false).await,
            EmbeddingMode::ApiOnly => {
                let gw = self.gateway.as_ref().ok_or_else(|| {
                    GatewayError::InvalidConfig(
                        "EmbeddingMode::ApiOnly requires a configured LlmGateway".to_string(),
                    )
                })?;
                gw.embed_batch(req).await
            }
            EmbeddingMode::ApiWithFallback => {
                if let Some(gw) = &self.gateway {
                    match gw.embed_batch(req.clone()).await {
                        Ok(resp) => return Ok(resp),
                        Err(err) => {
                            tracing::warn!(
                                error = %err,
                                model = %req.model,
                                inputs = req.inputs.len(),
                                "remote embedding failed; falling back to local embedder"
                            );
                        }
                    }
                }
                self.run_local(req, true).await
            }
        }
    }

    pub async fn embed_texts(&self, inputs: Vec<String>) -> GatewayResult<EmbeddingResponse> {
        self.embed_batch(EmbeddingRequest {
            model: self.default_model.clone(),
            inputs,
            dimensions: self.default_dimensions,
        })
        .await
    }

    pub async fn embed_one(&self, text: impl Into<String>) -> GatewayResult<Vec<f32>> {
        let resp = self.embed_texts(vec![text.into()]).await?;
        resp.embeddings.into_iter().next().ok_or_else(|| {
            GatewayError::InvalidConfig("embedding response contained no vectors".to_string())
        })
    }

    async fn run_local(
        &self,
        req: EmbeddingRequest,
        fallback_used: bool,
    ) -> GatewayResult<EmbeddingResponse> {
        let started = Instant::now();
        let total_bytes: usize = req.inputs.iter().map(String::len).sum();
        let resp = if req.inputs.len() > 4 || total_bytes > 4_096 {
            let local = self.local.clone();
            tokio::task::spawn_blocking(move || local.embed_batch(req))
                .await
                .map_err(|e| {
                    GatewayError::InvalidConfig(format!("local embedding worker failed: {e}"))
                })??
        } else {
            self.local.embed_batch(req)?
        };
        let latency_ms = started.elapsed().as_millis() as u64;

        if let Some(ledger) = &self.ledger {
            ledger.record(CallRecord {
                timestamp: Utc::now(),
                provider_id: "local-fallback".to_string(),
                provider_kind: ProviderKind::LocalBridge,
                model: resp.model.clone(),
                prompt_tokens: resp.usage.prompt_tokens,
                completion_tokens: 0,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                cost_usd: 0.0,
                cost_label: None,
                latency_ms,
                success: true,
                fallback_used,
                error: None,
            });
        }

        Ok(resp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fold_vietnamese_ascii_handles_tones_and_d_stroke() {
        assert_eq!(
            fold_vietnamese_ascii("Báo cáo tài chính quý 4 - Đường Độc Lập"),
            "bao cao tai chinh quy 4 - duong doc lap"
        );
        assert_eq!(
            fold_vietnamese_ascii("Ứng dụng trí tuệ nhân tạo & xử lý ngôn ngữ"),
            "ung dung tri tue nhan tao & xu ly ngon ngu"
        );
    }

    #[test]
    fn local_fallback_embedder_batch_dimensions_norm_and_determinism() {
        let embedder = LocalFallbackEmbedder::new();
        assert_eq!(embedder.dim(), 384);

        let req = EmbeddingRequest::new(
            "local-fallback-384",
            vec![
                "Enterprise AI agent knowledge base architecture".to_string(),
                "Kiến trúc cơ sở tri thức cho trợ lý AI doanh nghiệp".to_string(),
                String::new(),
            ],
        );

        let resp1 = embedder.embed_batch(req.clone()).unwrap();
        let resp2 = embedder.embed_batch(req).unwrap();

        assert_eq!(resp1.dim, 384);
        assert_eq!(resp1.embeddings.len(), 3);
        assert_eq!(resp1.embeddings, resp2.embeddings);
        assert!(resp1.usage.prompt_tokens > 0);
        assert_eq!(resp1.usage.completion_tokens, 0);

        for vec in &resp1.embeddings[..2] {
            assert_eq!(vec.len(), 384);
            let norm: f32 = vec.iter().map(|v| v * v).sum::<f32>().sqrt();
            assert!(
                (norm - 1.0).abs() < 1e-5,
                "expected L2 norm ~1.0, got {norm}"
            );
        }

        // Empty text produces zero vector
        assert!(resp1.embeddings[2].iter().all(|&v| v == 0.0));
    }

    #[test]
    fn local_fallback_cosine_similarity_sanity_vietnamese_and_english() {
        let embedder = LocalFallbackEmbedder::new();

        // Vietnamese diacritics vs ASCII-folded query should have high similarity
        let vn_diacritics = embedder.embed_one("Báo cáo doanh thu quý 4 năm 2026");
        let vn_ascii = embedder.embed_one("bao cao doanh thu quy 4 nam 2026");
        let vn_unrelated = embedder.embed_one("Hướng dẫn cài đặt máy in laser văn phòng");

        let sim_vn_match = cosine_similarity(&vn_diacritics, &vn_ascii);
        let sim_vn_unrelated = cosine_similarity(&vn_diacritics, &vn_unrelated);
        assert!(
            sim_vn_match > 0.85,
            "expected high Vietnamese folded similarity, got {sim_vn_match}"
        );
        assert!(
            sim_vn_match > sim_vn_unrelated + 0.4,
            "expected related ({sim_vn_match}) >> unrelated ({sim_vn_unrelated})"
        );

        // English semantic overlap vs unrelated
        let en_doc = embedder.embed_one("SQLite WAL mode full-text search and vector index");
        let en_query = embedder.embed_one("vector index and full-text search in SQLite");
        let en_unrelated = embedder.embed_one("banana smoothie recipe with almond milk");

        let sim_en_match = cosine_similarity(&en_doc, &en_query);
        let sim_en_unrelated = cosine_similarity(&en_doc, &en_unrelated);
        assert!(
            sim_en_match > 0.45,
            "expected strong English overlap similarity, got {sim_en_match}"
        );
        assert!(
            sim_en_match > sim_en_unrelated + 0.3,
            "expected related ({sim_en_match}) >> unrelated ({sim_en_unrelated})"
        );
    }

    #[tokio::test]
    async fn embedding_service_local_only_records_usage() {
        let ledger = UsageLedger::new();
        let service = EmbeddingService::local_only().with_ledger(ledger.clone());

        let resp = service
            .embed_texts(vec![
                "First document chunk".to_string(),
                "Second document chunk".to_string(),
            ])
            .await
            .unwrap();

        assert_eq!(resp.dim, 384);
        assert_eq!(resp.embeddings.len(), 2);
        assert_eq!(resp.model, LOCAL_FALLBACK_MODEL_NAME);

        let snap = ledger.snapshot();
        assert_eq!(snap.total_calls, 1);
        assert_eq!(snap.successful_calls, 1);
        assert_eq!(snap.fallback_calls, 0);
        assert_eq!(snap.total_cost_usd, 0.0);
        assert!(snap.total_prompt_tokens > 0);
    }

    #[tokio::test]
    async fn embedding_service_api_only_errors_without_gateway() {
        let service = EmbeddingService::new(
            EmbeddingMode::ApiOnly,
            None,
            LocalFallbackEmbedder::new(),
            "text-embedding-3-small",
        );
        let err = service
            .embed_texts(vec!["hello".to_string()])
            .await
            .unwrap_err();
        assert!(matches!(err, GatewayError::InvalidConfig(_)));
    }
}
