//! Embedding backends for semantic MCP tool indexing and retrieval.
//!
//! Provides:
//! - [`Embedder`]: trait abstracting local hash embeddings and optional ONNX embeddings.
//! - [`LocalHashEmbedder`]: 384-dim deterministic, zero-download, L2-normalized
//!   Vietnamese-folded + domain-synonym + token + bigram + char-trigram embedder.
//! - `FastEmbedder` (behind `--features onnx-fastembed`): ONNX Runtime embedder
//!   wrapping `fastembed::TextEmbedding`.

use std::sync::Arc;

use crate::error::Result;

/// Dimensionality of [`LocalHashEmbedder`] and MiniLM/BGE-small ONNX vectors.
pub const DEFAULT_EMBED_DIM: usize = 384;

/// Text embedding provider used to vectorize tool descriptions and user queries.
pub trait Embedder: Send + Sync {
    /// Stable identifier describing the embedder implementation and model.
    fn id(&self) -> &str;

    /// Vector dimensionality returned by [`Embedder::embed_one`].
    fn dim(&self) -> usize;

    /// Embeds a single input string into an L2-normalized vector of length [`Embedder::dim`].
    fn embed_one(&self, text: &str) -> Result<Vec<f32>>;

    /// Embeds a batch of texts into vectors of length [`Embedder::dim`].
    fn embed_batch(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        texts.iter().map(|t| self.embed_one(t)).collect()
    }
}

/// Folds Vietnamese Unicode diacritics (including `đ`/`Đ`) into plain ASCII characters.
pub fn fold_vietnamese_ascii(input: &str) -> String {
    input
        .chars()
        .map(|c| match c {
            'à' | 'á' | 'ạ' | 'ả' | 'ã' | 'â' | 'ầ' | 'ấ' | 'ậ' | 'ẩ' | 'ẫ' | 'ă' | 'ằ' | 'ắ'
            | 'ặ' | 'ẳ' | 'ẵ' | 'À' | 'Á' | 'Ạ' | 'Ả' | 'Ã' | 'Â' | 'Ầ' | 'Ấ' | 'Ậ' | 'Ẩ' | 'Ẫ'
            | 'Ă' | 'Ằ' | 'Ắ' | 'Ặ' | 'Ẳ' | 'Ẵ' => 'a',
            'è' | 'é' | 'ẹ' | 'ẻ' | 'ẽ' | 'ê' | 'ề' | 'ế' | 'ệ' | 'ể' | 'ễ' | 'È' | 'É' | 'Ẹ'
            | 'Ẻ' | 'Ẽ' | 'Ê' | 'Ề' | 'Ế' | 'Ệ' | 'Ể' | 'Ễ' => 'e',
            'ì' | 'í' | 'ị' | 'ỉ' | 'ĩ' | 'Ì' | 'Í' | 'Ị' | 'Ỉ' | 'Ĩ' => 'i',
            'ò' | 'ó' | 'ọ' | 'ỏ' | 'õ' | 'ô' | 'ồ' | 'ố' | 'ộ' | 'ổ' | 'ỗ' | 'ơ' | 'ờ' | 'ớ'
            | 'ợ' | 'ở' | 'ỡ' | 'Ò' | 'Ó' | 'Ọ' | 'Ỏ' | 'Õ' | 'Ô' | 'Ồ' | 'Ố' | 'Ộ' | 'Ổ' | 'Ỗ'
            | 'Ơ' | 'Ờ' | 'Ớ' | 'Ợ' | 'Ở' | 'Ỡ' => 'o',
            'ù' | 'ú' | 'ụ' | 'ủ' | 'ũ' | 'ư' | 'ừ' | 'ứ' | 'ự' | 'ử' | 'ữ' | 'Ù' | 'Ú' | 'Ụ'
            | 'Ủ' | 'Ũ' | 'Ư' | 'Ừ' | 'Ứ' | 'Ự' | 'Ử' | 'Ữ' => 'u',
            'ỳ' | 'ý' | 'ỵ' | 'ỷ' | 'ỹ' | 'Ỳ' | 'Ý' | 'Ỵ' | 'Ỷ' | 'Ỹ' => 'y',
            'đ' | 'Đ' => 'd',
            other => other,
        })
        .collect()
}

/// Tokenizes text into normalized ASCII lowercase terms, splitting camelCase and punctuation.
pub(crate) fn tokenize_folded(text: &str) -> Vec<String> {
    let folded = fold_vietnamese_ascii(text);
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut prev_was_lower = false;

    for ch in folded.chars() {
        if ch.is_ascii_alphanumeric() {
            if prev_was_lower && ch.is_ascii_uppercase() && !current.is_empty() {
                if current.len() >= 2 {
                    tokens.push(current.to_ascii_lowercase());
                }
                current.clear();
            }
            prev_was_lower = ch.is_ascii_lowercase();
            current.push(ch.to_ascii_lowercase());
        } else {
            prev_was_lower = false;
            if current.len() >= 2 {
                tokens.push(std::mem::take(&mut current));
            } else {
                current.clear();
            }
        }
    }
    if current.len() >= 2 {
        tokens.push(current);
    }
    tokens
}

/// Pure-Rust 384-dimensional feature-hashing embedder with Vietnamese diacritic folding,
/// bilingual domain synonym expansion, token hashing, adjacent word bigrams, and
/// character trigrams.
#[derive(Debug, Clone)]
pub struct LocalHashEmbedder {
    dim: usize,
    id: String,
}

impl Default for LocalHashEmbedder {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalHashEmbedder {
    /// Creates a 384-dim [`LocalHashEmbedder`].
    pub fn new() -> Self {
        Self {
            dim: DEFAULT_EMBED_DIM,
            id: format!("local-hash-vi-v1-{DEFAULT_EMBED_DIM}"),
        }
    }

    fn accumulate_weighted(&self, vec: &mut [f32], key: &[u8], weight: f32) {
        if self.dim == 0 || key.is_empty() {
            return;
        }
        let idx = (fnv1a_hash(key) as usize) % self.dim;
        vec[idx] += weight;
    }
}

impl Embedder for LocalHashEmbedder {
    fn id(&self) -> &str {
        &self.id
    }

    fn dim(&self) -> usize {
        self.dim
    }

    fn embed_one(&self, text: &str) -> Result<Vec<f32>> {
        let mut vec = vec![0.0_f32; self.dim];
        let tokens = tokenize_folded(text);

        for token in &tokens {
            self.accumulate_weighted(&mut vec, token.as_bytes(), 2.5);

            // Inject canonical cross-lingual / server-alias synonyms for stronger semantic overlap.
            for &syn in expand_token_synonyms(token) {
                self.accumulate_weighted(&mut vec, syn.as_bytes(), 1.35);
            }

            let bytes = token.as_bytes();
            if bytes.len() >= 3 {
                for w in bytes.windows(3) {
                    let mut trigram_key = Vec::with_capacity(5);
                    trigram_key.extend_from_slice(b"3g:");
                    trigram_key.extend_from_slice(w);
                    self.accumulate_weighted(&mut vec, &trigram_key, 1.0);
                }
            }
        }

        // Adjacent token bigrams capture multi-word Vietnamese and English concepts.
        for pair in tokens.windows(2) {
            let bigram = format!("bg:{}_{}", pair[0], pair[1]);
            self.accumulate_weighted(&mut vec, bigram.as_bytes(), 1.8);
            for &syn in expand_bigram_synonyms(&pair[0], &pair[1]) {
                self.accumulate_weighted(&mut vec, syn.as_bytes(), 1.6);
            }
        }

        l2_normalize(&mut vec);
        Ok(vec)
    }
}

/// Computes cosine similarity between two L2-normalized vectors.
/// Returns `0.0` if dimensions differ or either vector has zero norm.
pub fn cosine_similarity(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0_f32;
    let mut norm_a = 0.0_f32;
    let mut norm_b = 0.0_f32;
    for (&x, &y) in a.iter().zip(b.iter()) {
        dot += x * y;
        norm_a += x * x;
        norm_b += y * y;
    }
    let denom = (norm_a * norm_b).sqrt();
    if denom > 1e-8 {
        (dot / denom).clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

fn l2_normalize(vec: &mut [f32]) {
    let norm = vec.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 1e-8 {
        for x in vec.iter_mut() {
            *x /= norm;
        }
    }
}

fn fnv1a_hash(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn expand_token_synonyms(token: &str) -> &'static [&'static str] {
    match token {
        "excel" | "grid" | "xlsx" | "xls" | "csv" | "spreadsheet" | "sheets" => {
            &["excel", "grid", "spreadsheet", "workbook", "cell", "range"]
        }
        "powerpoint" | "deck" | "pptx" | "ppt" | "slide" | "slides" => {
            &["powerpoint", "deck", "slide", "presentation"]
        }
        "autocad" | "cad" | "dwg" | "dxf" | "floorplan" | "blueprint" | "stair" | "stairs" => {
            &["autocad", "cad", "drawing", "layer", "polyline"]
        }
        "qto" | "takeoff" => &["autocad", "cad", "dxf", "qto"],
        "word" | "docx" => &["word", "document", "paragraph", "heading"],
        "doc" => &["word", "document", "read", "inspect", "get", "extract"],
        "pdf" => &["pdf", "page", "document", "extract", "redact"],
        "fig" | "figma" => &["fig", "figma", "frame", "component", "ui"],
        "photo" | "photoshop" | "psd" | "anh" => &["photo", "image", "raster", "crop", "filter"],
        "vector" | "svg" => &["vector", "svg", "path", "stroke"],
        "film" | "filmcraft" | "video" | "mp4" | "mkv" | "webm" | "fcproj" | "srt" | "vtt"
        | "subtitle" | "subtitles" | "caption" | "captions" | "lumetri" => {
            &["film", "video", "timeline", "clip", "subtitle", "render"]
        }
        "effect" | "effectcraft" | "aftereffects" | "vfx" | "compositing" | "keyframe"
        | "keyframes" | "precomp" | "precompose" | "rotoscope" | "roto" | "lottie"
        | "ecproj" | "aep" => &[
            "effect",
            "effectcraft",
            "vfx",
            "compositing",
            "keyframe",
            "motion",
        ],
        "solid" | "solidworks" | "solidcraft" | "step" | "stl" | "3mf" | "glb" | "usdz" | "3d" => {
            &["solid", "3d", "extrude", "assembly"]
        }
        "mail" | "email" | "thu" => &["mail", "email", "inbox", "send", "reply"],
        "note" | "markdown" | "md" => &["note", "markdown", "memo", "checklist"],
        "xoa" | "delete" | "remove" | "purge" => &["delete", "remove", "purge", "clear"],
        "read" | "inspect" | "get" => &["read", "inspect", "get", "extract"],
        "ghi" | "write" | "insert" | "add" | "append" => &["write", "insert", "add", "update"],
        "ve" | "draw" | "sketch" => &["draw", "polyline", "line", "shape"],
        "xuat" | "export" | "render" => &["export", "render", "save", "convert"],
        "tim" | "search" | "find" | "query" => &["search", "find", "query", "filter"],
        "bang" | "table" => &["table", "range", "grid", "cell"],
        "cong" | "formula" | "sum" => &["formula", "evaluate", "calculate"],
        _ => &[],
    }
}

fn expand_bigram_synonyms(a: &str, b: &str) -> &'static [&'static str] {
    match (a, b) {
        ("bang", "tinh") | ("o", "tinh") | ("trang", "tinh") => {
            &["excel", "grid", "spreadsheet", "worksheet", "range"]
        }
        ("cong", "thuc") => &["formula", "evaluate", "excel", "grid"],
        ("ban", "ve")
        | ("mat", "bang")
        | ("ngoi", "nha")
        | ("nha", "pho")
        | ("nha", "ong")
        | ("biet", "thu")
        | ("manh", "dat")
        | ("lo", "dat")
        | ("khu", "dat")
        | ("phong", "khach")
        | ("phong", "bep")
        | ("phong", "ngu")
        | ("cau", "thang")
        | ("kien", "truc")
        | ("floor", "plan")
        | ("room", "layout")
        | ("ve", "nha")
        | ("len", "tang")
        | ("tang", "tret")
        | ("tang", "1")
        | ("tang", "2")
        | ("tang", "3") => &["autocad", "cad", "drawing", "floorplan", "mat", "bang"],
        ("boc", "tach") | ("khoi", "luong") | ("dem", "cua") => {
            &["autocad", "cad", "dxf", "qto"]
        }
        ("dung", "3d") | ("phoi", "canh") | ("mo", "hinh") | ("nha", "3d") | ("khoi", "3d") => {
            &["solid", "3d", "extrude"]
        }
        ("thuyet", "trinh") | ("trinh", "chieu") => &["powerpoint", "deck", "slide", "presentation"],
        ("van", "ban") | ("hop", "dong") => &["word", "document", "paragraph"],
        ("che", "mo") => &["redact", "pdf"],
        ("trich", "xuat") => &["extract", "tables", "text"],
        ("gui", "mail") | ("hop", "thu") => &["mail", "email", "send", "inbox"],
        ("ghi", "chu") => &["note", "markdown", "memo"],
        ("phu", "de") => &["film", "video", "subtitle", "caption", "srt"],
        ("dung", "phim") | ("ghep", "video") | ("noi", "video") | ("cat", "ghep") => {
            &["film", "video", "timeline", "clip", "trim"]
        }
        ("chuyen", "canh") => &["film", "video", "transition"],
        ("chinh", "mau") => &["film", "lumetri", "color"],
        ("ky", "xao") | ("xoa", "phong") | ("tach", "nen") => {
            &["effect", "effectcraft", "vfx", "compositing"]
        }
        ("chuyen", "dong") | ("motion", "graphics") => {
            &["effect", "effectcraft", "motion", "keyframe"]
        }
        ("chroma", "key") | ("green", "screen") | ("track", "matte") => {
            &["effect", "effectcraft", "vfx", "compositing"]
        }
        _ => &[],
    }
}

/// Returns the default offline [`Embedder`] (`LocalHashEmbedder`, 384-dim).
///
/// Using [`LocalHashEmbedder`] as the default keeps `sync_tools` and turn-time
/// routing deterministic, sub-millisecond, and independent of external model
/// downloads. When the `onnx-fastembed` feature is enabled, callers may construct
/// [`FastEmbedder`] explicitly when local ONNX weights are available.
pub fn default_embedder() -> Arc<dyn Embedder> {
    Arc::new(LocalHashEmbedder::new())
}

/// ONNX-backed semantic embedder powered by `fastembed::TextEmbedding`.
#[cfg(feature = "onnx-fastembed")]
pub struct FastEmbedder {
    id: String,
    dim: usize,
    inner: std::sync::Mutex<fastembed::TextEmbedding>,
}

#[cfg(feature = "onnx-fastembed")]
impl FastEmbedder {
    /// Initializes `FastEmbedder` with `AllMiniLML6V2` (384 dimensions).
    pub fn try_new_minilm() -> Result<Self> {
        Self::try_new_with_model(
            fastembed::EmbeddingModel::AllMiniLML6V2,
            "fastembed-all-minilm-l6-v2",
            384,
        )
    }

    /// Initializes `FastEmbedder` with `BGESmallENV15` (384 dimensions).
    pub fn try_new_bge_small() -> Result<Self> {
        Self::try_new_with_model(
            fastembed::EmbeddingModel::BGESmallENV15,
            "fastembed-bge-small-en-v1.5",
            384,
        )
    }

    /// Initializes `FastEmbedder` with a custom `fastembed::EmbeddingModel`.
    pub fn try_new_with_model(
        model: fastembed::EmbeddingModel,
        id: impl Into<String>,
        dim: usize,
    ) -> Result<Self> {
        let options = fastembed::InitOptions::new(model).with_show_download_progress(false);
        let text_embedding = fastembed::TextEmbedding::try_new(options)
            .map_err(|e| crate::error::RouterError::Embedder(e.to_string()))?;
        Ok(Self {
            id: id.into(),
            dim,
            inner: std::sync::Mutex::new(text_embedding),
        })
    }
}

#[cfg(feature = "onnx-fastembed")]
impl Embedder for FastEmbedder {
    fn id(&self) -> &str {
        &self.id
    }

    fn dim(&self) -> usize {
        self.dim
    }

    fn embed_one(&self, text: &str) -> Result<Vec<f32>> {
        let mut batch = self.embed_batch(&[text])?;
        batch
            .pop()
            .ok_or_else(|| crate::error::RouterError::Embedder("empty embedding batch".into()))
    }

    fn embed_batch(&self, texts: &[&str]) -> Result<Vec<Vec<f32>>> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let owned: Vec<String> = texts.iter().map(|s| (*s).to_string()).collect();
        let guard = self.inner.lock().map_err(|_| {
            crate::error::RouterError::Embedder("fastembed mutex poisoned".to_string())
        })?;
        let mut vectors = guard
            .embed(owned, None)
            .map_err(|e| crate::error::RouterError::Embedder(e.to_string()))?;
        for v in &mut vectors {
            l2_normalize(v);
        }
        Ok(vectors)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_hash_embedder_is_384_dim_and_normalized() {
        let embedder = LocalHashEmbedder::new();
        assert_eq!(embedder.dim(), 384);
        let v = embedder
            .embed_one("Ghi dữ liệu vào bảng tính Excel range A1:C10")
            .unwrap();
        assert_eq!(v.len(), 384);
        let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((norm - 1.0).abs() < 1e-4, "norm was {norm}");
    }

    #[test]
    fn vietnamese_and_alias_overlap_exceeds_unrelated() {
        let embedder = LocalHashEmbedder::new();
        let q = embedder.embed_one("Cập nhật công thức bảng tính excel").unwrap();
        let excel_doc = embedder
            .embed_one("grid__write_range Write values and formula to spreadsheet worksheet range")
            .unwrap();
        let film_doc = embedder
            .embed_one("film__trim_clip Trim video timeline clip and export mp4")
            .unwrap();

        let sim_excel = cosine_similarity(&q, &excel_doc);
        let sim_film = cosine_similarity(&q, &film_doc);
        assert!(
            sim_excel > sim_film,
            "expected excel similarity ({sim_excel}) > film similarity ({sim_film})"
        );
    }
}
