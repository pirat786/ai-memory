//! Local static multilingual embeddings with dynamic model dimensions, quantized
//! vector encoding, OOV gibberish guards, and chunked memory similarity.
//! No model or network access is required for lexical search.
mod lexicon;
use crate::{
    context::split_camel_and_snake,
    db::{Memory, SearchResult},
};
use lexicon::Lexicon;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::OnceLock,
};

type Vector = Vec<f32>;
const MODEL: &str = "potion-multilingual-128M";
const MIN_DIM: usize = 16;
const MAX_DIM: usize = 4096;

#[derive(Deserialize)]
struct Tokenizer {
    model: Vocabulary,
}
#[derive(Deserialize)]
struct Vocabulary {
    vocab: Vec<(String, f32)>,
}
struct Model {
    words: Lexicon,
    path: PathBuf,
    offset: u64,
    dim: usize,
    fingerprint: String,
}

fn directory() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("AIMEM_MODEL_DIR") {
        return (!path.is_empty() && path != "off").then(|| PathBuf::from(path));
    }
    if let Some(cfg_dir) = crate::db::load_config().model_dir {
        let trimmed = cfg_dir.trim();
        if trimmed == "off" {
            return None;
        }
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    let base = if cfg!(windows) && std::env::var_os("AIMEM_DATA_DIR").is_none() {
        PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("ai-memory")
    } else {
        crate::db::data_dir()
    };
    Some(base.join("models").join(MODEL))
}

fn compute_fingerprint(rows: u64, dim: usize, model_len: u64, tok_len: u64) -> String {
    let digest = Sha256::new()
        .chain_update(rows.to_le_bytes())
        .chain_update((dim as u64).to_le_bytes())
        .chain_update(model_len.to_le_bytes())
        .chain_update(tok_len.to_le_bytes())
        .finalize();
    format!("{:x}", digest)[..16].to_string()
}

fn read_header(path: &Path) -> Option<(u64, u64, usize, u64)> {
    let mut file = File::open(path).ok()?;
    let file_len = file.metadata().ok()?.len();
    let mut size = [0; 8];
    file.read_exact(&mut size).ok()?;
    let length = u64::from_le_bytes(size);
    if length > 65536 {
        return None;
    }
    let header: serde_json::Value = serde_json::from_reader((&mut file).take(length)).ok()?;
    let meta = &header["embeddings"];
    let rows = meta["shape"][0].as_u64()?;
    let dim = meta["shape"][1].as_u64()? as usize;
    if !(1..=1_000_000).contains(&rows)
        || !(MIN_DIM..=MAX_DIM).contains(&dim)
        || meta["dtype"] != "F32"
        || meta["data_offsets"][0] != 0
        || meta["data_offsets"][1] != rows * dim as u64 * 4
        || file_len != 8 + length + rows * dim as u64 * 4
    {
        return None;
    }
    Some((8 + length, rows, dim, file_len))
}

/// Cheap check describing whether local semantic embeddings are configured and present without loading weights.
pub fn model_mode() -> &'static str {
    if let Some(path) = std::env::var_os("AIMEM_MODEL_DIR") {
        if path.is_empty() || path == "off" {
            return "off";
        }
    }
    match directory() {
        Some(dir)
            if dir.join("model.safetensors").is_file() && dir.join("tokenizer.json").is_file() =>
        {
            "semantic"
        }
        _ => "lexical",
    }
}

/// Lightweight fingerprint of the currently configured model without loading the vocabulary.
pub fn model_fingerprint() -> Option<String> {
    let dir = directory()?;
    let model_path = dir.join("model.safetensors");
    let tok_path = dir.join("tokenizer.json");
    let (_, rows, dim, model_len) = read_header(&model_path)?;
    let tok_len = fs::metadata(&tok_path).ok()?.len();
    if tok_len > 32 * 1024 * 1024 {
        return None;
    }
    Some(compute_fingerprint(rows, dim, model_len, tok_len))
}

impl Model {
    fn load(dir: PathBuf) -> Option<Self> {
        let path = dir.join("model.safetensors");
        let (offset, rows, dim, model_len) = read_header(&path)?;
        let tokenizer = dir.join("tokenizer.json");
        let tok_len = fs::metadata(&tokenizer).ok()?.len();
        if tok_len > 32 * 1024 * 1024 {
            return None;
        }
        let words = Lexicon::load(&tokenizer, rows as usize)?;
        let fingerprint = compute_fingerprint(rows, dim, model_len, tok_len);
        Some(Self {
            words,
            path,
            offset,
            dim,
            fingerprint,
        })
    }

    // Highest likelihood Unigram segmentation within each identifier component.
    fn pieces_checked(&self, word: &str) -> (Vec<usize>, bool) {
        let text = format!("▁{word}");
        let mut best = vec![(f32::NEG_INFINITY, 0, None); text.len() + 1];
        best[0].0 = 0.;
        for (start, ch) in text.char_indices() {
            let score = best[start].0;
            let next = start + ch.len_utf8();
            if score - 30. > best[next].0 {
                best[next] = (score - 30., start, None);
            }
            for (end, last) in text[start..].char_indices().take(64) {
                let end = start + end + last.len_utf8();
                if let Some((id, weight)) = self.words.get(&text[start..end]) {
                    if score + weight > best[end].0 {
                        best[end] = (score + weight, start, Some(id));
                    }
                }
            }
        }
        let mut result = Vec::new();
        let mut unknown_steps = 0usize;
        let mut piece_bytes = 0usize;
        let mut end = text.len();
        while end > 0 {
            let (_, start, id) = best[end];
            if let Some(id) = id {
                let piece = &text[start..end];
                if piece != "▁" {
                    piece_bytes += piece.trim_start_matches('▁').len();
                    result.push(id);
                }
            } else {
                unknown_steps += 1;
            }
            end = start;
        }
        let shattered = word.is_ascii()
            && word.len() >= 6
            && !result.is_empty()
            && (piece_bytes as f32 / result.len() as f32) < 2.0;
        let known = !result.is_empty() && unknown_steps == 0 && !shattered;
        (result, known)
    }

    #[cfg(test)]
    fn pieces(&self, word: &str) -> Vec<usize> {
        self.pieces_checked(word).0
    }
}

fn model_instance() -> Option<&'static Model> {
    static INSTANCE: OnceLock<Option<Model>> = OnceLock::new();
    INSTANCE
        .get_or_init(|| Model::load(directory()?))
        .as_ref()
}

/// Preload the local semantic model and lexicon into memory once (used by daemon warmup).
pub fn warmup() -> bool {
    model_instance().is_some()
}

fn normalize(mut v: Vector) -> Option<Vector> {
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if !norm.is_finite() || norm < 1e-8 {
        return None;
    }
    for x in &mut v {
        *x /= norm;
    }
    Some(v)
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// Quantize a unit-length f32 vector into `[scale: f32 LE][i8; dim]`.
pub(crate) fn quantize(v: &[f32]) -> Vec<u8> {
    let max_abs = v.iter().map(|x| x.abs()).fold(0.0f32, f32::max);
    let scale = if max_abs > 1e-8 && max_abs.is_finite() {
        max_abs / 127.0
    } else {
        1.0
    };
    let inv = 1.0 / scale;
    let mut out = Vec::with_capacity(4 + v.len());
    out.extend_from_slice(&scale.to_le_bytes());
    for &x in v {
        let q = (x * inv).round().clamp(-127.0, 127.0) as i8;
        out.push(q as u8);
    }
    out
}

/// Compute clamped cosine similarity between a normalized f32 query and a quantized blob.
pub(crate) fn dot_quantized(query: &[f32], blob: &[u8]) -> f32 {
    if blob.len() != 4 + query.len() {
        return 0.0;
    }
    let scale = f32::from_le_bytes([blob[0], blob[1], blob[2], blob[3]]);
    if !scale.is_finite() {
        return 0.0;
    }
    let sum: f32 = query
        .iter()
        .zip(&blob[4..])
        .map(|(&q, &b)| q * (b as i8) as f32)
        .sum();
    (sum * scale).clamp(0.0, 1.0)
}

/// Compute clamped cosine similarity between two quantized `[scale: f32 LE][i8; dim]` blobs.
pub(crate) fn cosine_quantized(a: &[u8], b: &[u8]) -> f32 {
    if a.len() != b.len() || a.len() <= 4 {
        return 0.0;
    }
    let mut dot = 0i64;
    let mut na = 0i64;
    let mut nb = 0i64;
    for (&x, &y) in a[4..].iter().zip(&b[4..]) {
        let xi = x as i8 as i64;
        let yi = y as i8 as i64;
        dot += xi * yi;
        na += xi * xi;
        nb += yi * yi;
    }
    if na == 0 || nb == 0 {
        0.0
    } else {
        (dot as f32 / ((na as f32).sqrt() * (nb as f32).sqrt())).clamp(0.0, 1.0)
    }
}

fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .flat_map(split_camel_and_snake)
        .take(128)
}

fn read_word_vector(
    model: &Model,
    file: &mut File,
    cache: &mut HashMap<String, (Vector, bool)>,
    word: &str,
    max_cache: usize,
) -> Option<bool> {
    if cache.len() >= max_cache {
        cache.clear();
    }
    if let Some((_, known)) = cache.get(word) {
        return Some(*known);
    }
    let (pieces, known) = model.pieces_checked(word);
    let mut vector = vec![0.0f32; model.dim];
    let row_bytes = model.dim * 4;
    let mut row = vec![0u8; row_bytes];
    for id in pieces {
        file.seek(SeekFrom::Start(model.offset + (id * row_bytes) as u64))
            .ok()?;
        file.read_exact(&mut row).ok()?;
        for (dst, bytes) in vector.iter_mut().zip(row.as_chunks::<4>().0) {
            *dst += f32::from_le_bytes(*bytes);
        }
    }
    cache.insert(word.to_string(), (vector, known));
    Some(known)
}

/// Reusable batch encoder for pre-indexing file and symbol vectors into SQLite.
pub(crate) struct Encoder {
    model: &'static Model,
    file: File,
    cache: HashMap<String, (Vector, bool)>,
}

impl Encoder {
    pub(crate) fn new() -> Option<Self> {
        let model = model_instance()?;
        Some(Self {
            model,
            file: File::open(&model.path).ok()?,
            cache: HashMap::new(),
        })
    }

    pub(crate) fn fingerprint(&self) -> &str {
        &self.model.fingerprint
    }

    pub(crate) fn encode_quantized(&mut self, text: &str) -> Option<Vec<u8>> {
        let mut sum = vec![0.0f32; self.model.dim];
        for word in words(text) {
            read_word_vector(self.model, &mut self.file, &mut self.cache, &word, 65_536)?;
            if let Some((vec, _)) = self.cache.get(&word) {
                for (dst, src) in sum.iter_mut().zip(vec) {
                    *dst += *src;
                }
            }
        }
        let norm = normalize(sum)?;
        Some(quantize(&norm))
    }
}

pub(crate) struct Query {
    model: &'static Model,
    file: File,
    cache: HashMap<String, (Vector, bool)>,
    query: Vector,
    terms: Vec<Vector>,
    similarities: HashMap<String, Vec<f32>>,
    pub(crate) confidence: f32,
}

impl Query {
    pub(crate) fn new(text: &str) -> Option<Self> {
        if text.trim().is_empty() {
            return None;
        }
        let model = model_instance()?;
        let mut state = Self {
            model,
            file: File::open(&model.path).ok()?,
            cache: HashMap::new(),
            query: Vec::new(),
            terms: Vec::new(),
            similarities: HashMap::new(),
            confidence: 0.0,
        };
        let all_words: Vec<String> = words(text).collect();
        let sig_words: Vec<String> = {
            let filtered: Vec<String> = all_words
                .iter()
                .filter(|w| !crate::text::is_noise_token(w))
                .cloned()
                .collect();
            if filtered.is_empty() {
                all_words
            } else {
                filtered
            }
        };
        let mut known_words = 0usize;
        let mut total_words = 0usize;
        let mut sum = vec![0.0f32; model.dim];
        for word in &sig_words {
            total_words += 1;
            let known =
                read_word_vector(state.model, &mut state.file, &mut state.cache, word, 32_768)?;
            if known {
                known_words += 1;
            }
            if let Some((vec, _)) = state.cache.get(word) {
                for (dst, src) in sum.iter_mut().zip(vec) {
                    *dst += *src;
                }
            }
        }
        state.confidence = if total_words == 0 {
            0.0
        } else {
            known_words as f32 / total_words as f32
        };
        state.query = normalize(sum)?;
        state.terms = sig_words
            .into_iter()
            .take(16)
            .filter_map(|word| {
                let (v, known) = state.cache.get(&word)?;
                if !*known {
                    return None;
                }
                normalize(v.clone())
            })
            .collect();
        Some(state)
    }

    pub(crate) fn query_vector(&self) -> &[f32] {
        &self.query
    }

    pub(crate) fn fingerprint(&self) -> &str {
        &self.model.fingerprint
    }

    pub(crate) fn ensure_words_cached(&mut self, text: &str) {
        for word in words(text) {
            let _ = read_word_vector(self.model, &mut self.file, &mut self.cache, &word, 32_768);
        }
    }

    fn encode(&mut self, text: &str) -> Option<Vector> {
        let mut sum = vec![0.0f32; self.model.dim];
        for word in words(text) {
            read_word_vector(self.model, &mut self.file, &mut self.cache, &word, 32_768)?;
            if let Some((vec, _)) = self.cache.get(&word) {
                for (dst, src) in sum.iter_mut().zip(vec) {
                    *dst += *src;
                }
            }
        }
        normalize(sum)
    }

    pub(crate) fn similarity(&mut self, text: &str) -> f32 {
        self.encode(text)
            .map_or(0., |v| dot(&self.query, &v).clamp(0., 1.))
    }

    /// Late interaction preserves matches split between a directory and an identifier.
    pub(crate) fn coverage(&mut self, text: &str, mut best: Vec<f32>) -> Vec<f32> {
        if self.terms.len() < 2 {
            return best;
        }
        best.resize(self.terms.len(), 0.);
        for word in words(text) {
            if self.similarities.len() >= 32_768 {
                self.similarities.clear();
            }
            if let Some(scores) = self.similarities.get(&word) {
                for (hit, similarity) in best.iter_mut().zip(scores) {
                    *hit = hit.max(*similarity);
                }
                continue;
            }
            let Some((vector, _)) = self.cache.get(&word) else {
                continue;
            };
            let scores: Vec<f32> = match normalize(vector.clone()) {
                Some(v) => self.terms.iter().map(|term| dot(term, &v)).collect(),
                None => Vec::new(),
            };
            for (hit, similarity) in best.iter_mut().zip(&scores) {
                *hit = hit.max(*similarity);
            }
            self.similarities.insert(word, scores);
        }
        best
    }

    /// Chunked memory similarity with OOV rejection and late-interaction term coverage.
    pub(crate) fn memory_similarity(&mut self, m: &Memory) -> (f32, usize) {
        if self.confidence < 0.35 {
            return (0.0, 0);
        }
        let doc_sim = self.similarity(&m.content);
        let mut best_chunk_sim = doc_sim;
        for chunk in crate::text::split_chunks(&m.content).into_iter().take(8) {
            best_chunk_sim = best_chunk_sim.max(self.similarity(chunk));
        }
        if !m.tags.trim().is_empty() {
            best_chunk_sim = best_chunk_sim.max(self.similarity(&m.tags) * 0.9);
        }
        let cov = self.coverage(&m.content, Vec::new());
        let strong_terms = cov.iter().filter(|&&v| v >= 0.38).count();
        let eff = doc_sim.max(best_chunk_sim * 0.96);

        let accepted = if self.confidence < 0.55 {
            // Query contains OOV gibberish alongside real words; demand strong multi-term evidence.
            strong_terms >= 2 && best_chunk_sim >= 0.45
        } else if self.terms.len() <= 1 {
            eff >= 0.40
        } else {
            (best_chunk_sim >= 0.35 && strong_terms >= 2)
                || (doc_sim >= 0.48 && strong_terms >= 1)
        };
        if accepted {
            (eff, strong_terms)
        } else {
            (0.0, 0)
        }
    }

    pub(crate) fn memory_score(&mut self, m: &Memory) -> i32 {
        let (eff, strong_terms) = self.memory_similarity(m);
        if eff == 0.0 {
            0
        } else {
            ((eff * 38.0) as i32 + (strong_terms.min(4) as i32 * 4)).min(55)
        }
    }

    pub(crate) fn supplement<'a>(
        &mut self,
        result: &mut SearchResult,
        items: impl Iterator<Item = &'a Memory>,
        limit: usize,
    ) {
        if result.memories.len() >= limit || self.confidence < 0.35 {
            return;
        }
        let existing_ids: std::collections::HashSet<&str> =
            result.memories.iter().map(|hit| hit.id.as_str()).collect();
        let mut ranked: Vec<_> = items
            .filter(|m| !existing_ids.contains(m.id.as_str()))
            .filter_map(|m| {
                let (eff, strong) = self.memory_similarity(m);
                (eff > 0.0).then_some(((eff * 1000.0) as i32 + strong as i32 * 20, m))
            })
            .collect();
        ranked.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        if result.memories.is_empty() && !ranked.is_empty() {
            result.relaxed = true;
        }
        result.memories.extend(
            ranked
                .into_iter()
                .take((limit - result.memories.len()).min(5))
                .map(|(_, m)| m.clone()),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identifiers_are_not_language_stopwords() {
        let terms = crate::context::tokenize_query("how the на или go id");
        assert_eq!(terms, ["how", "the", "на", "или", "go", "id"]);
        assert_eq!(crate::context::tokenize_query("я"), ["я"]);
    }

    #[test]
    fn segmentation_uses_global_likelihood_and_handles_unknown_unicode() {
        let model = Model {
            path: PathBuf::new(),
            offset: 0,
            dim: 64,
            fingerprint: "test".into(),
            words: Lexicon::build(vec![
                ("unused".to_owned(), 0.),
                ("▁ab".to_owned(), -1.),
                ("▁a".to_owned(), -2.),
                ("bc".to_owned(), -1.),
                ("c".to_owned(), -8.),
            ])
            .unwrap(),
        };
        let mut ids = model.pieces("abc");
        ids.sort();
        assert_eq!(ids, [2, 3]);
        assert!(model.pieces("🪐").is_empty());
        assert!(!model.pieces_checked("🪐").1);
        assert!(normalize(vec![0.; 64]).is_none());
        assert!(normalize(vec![f32::NAN; 64]).is_none());
    }

    #[test]
    fn quantized_vectors_preserve_cosine_similarity() {
        let a = normalize((0..256).map(|i| (i as f32 * 0.13).sin()).collect()).unwrap();
        let b = normalize((0..256).map(|i| (i as f32 * 0.13).sin() + 0.05).collect()).unwrap();
        let qa = quantize(&a);
        let qb = quantize(&b);
        let exact = dot(&a, &b).clamp(0.0, 1.0);
        let approx = dot_quantized(&a, &qb);
        let pair = cosine_quantized(&qa, &qb);
        assert!((exact - approx).abs() < 0.005, "exact={exact} approx={approx}");
        assert!((exact - pair).abs() < 0.01, "exact={exact} pair={pair}");
        assert_eq!(cosine_quantized(&[1, 2, 3, 4], &[1, 2, 3, 4]), 0.0);
    }

    #[test]
    fn oov_guard_flags_shattered_gibberish_ascii() {
        let model = Model {
            path: PathBuf::new(),
            offset: 0,
            dim: 64,
            fingerprint: "test".into(),
            words: Lexicon::build(vec![
                ("▁z".to_owned(), -2.),
                ("z".to_owned(), -2.),
                ("q".to_owned(), -2.),
                ("x".to_owned(), -2.),
                ("▁wheel".to_owned(), -1.),
            ])
            .unwrap(),
        };
        assert!(!model.pieces_checked("zzqqxx").1);
        assert!(model.pieces_checked("wheel").1);
    }

    #[test]
    fn dynamic_dimension_model_loads_cleanly() {
        let dir = std::env::temp_dir().join(format!("aimem-dim64-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let vocab = serde_json::json!({"model":{"vocab":[["▁alpha",-1.0],["▁beta",-1.0]]}});
        fs::write(dir.join("tokenizer.json"), vocab.to_string()).unwrap();
        let header = serde_json::json!({"embeddings":{"dtype":"F32","shape":[2,64],"data_offsets":[0,512]}}).to_string();
        let mut data = (header.len() as u64).to_le_bytes().to_vec();
        data.extend(header.as_bytes());
        for idx in [0usize, 1usize] {
            let mut row = vec![0.0f32; 64];
            row[idx] = 1.0;
            for v in row {
                data.extend(v.to_le_bytes());
            }
        }
        fs::write(dir.join("model.safetensors"), &data).unwrap();
        let loaded = Model::load(dir.clone()).unwrap();
        assert_eq!(loaded.dim, 64);
        assert_eq!(loaded.fingerprint.len(), 16);
        let _ = fs::remove_dir_all(dir);
    }
}
