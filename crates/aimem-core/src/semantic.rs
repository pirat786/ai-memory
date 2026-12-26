//! Local static multilingual embeddings. No model or network access is required for lexical search.
use crate::{
    context::split_camel_and_snake,
    db::{Memory, SearchResult},
};
use serde::Deserialize;
use std::{
    collections::HashMap,
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::PathBuf,
    sync::OnceLock,
};

const DIM: usize = 256;
type Vector = [f32; DIM];
const MODEL: &str = "potion-multilingual-128M";
#[derive(Deserialize)]
struct Tokenizer {
    model: Vocabulary,
}
#[derive(Deserialize)]
struct Vocabulary {
    vocab: Vec<(String, f32)>,
}
struct Model {
    words: HashMap<String, (usize, f32)>,
    path: PathBuf,
    offset: u64,
}

fn directory() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("AIMEM_MODEL_DIR") {
        return (!path.is_empty() && path != "off").then(|| PathBuf::from(path));
    }
    let base = if cfg!(windows) && std::env::var_os("AIMEM_DATA_DIR").is_none() {
        PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("ai-memory")
    } else {
        crate::db::data_dir()
    };
    Some(base.join("models").join(MODEL))
}

impl Model {
    fn load(dir: PathBuf) -> Option<Self> {
        let path = dir.join("model.safetensors");
        let mut file = File::open(&path).ok()?;
        let mut size = [0; 8];
        file.read_exact(&mut size).ok()?;
        let length = u64::from_le_bytes(size);
        if length > 65536 {
            return None;
        }
        let header: serde_json::Value = serde_json::from_reader((&mut file).take(length)).ok()?;
        let meta = &header["embeddings"];
        let rows = meta["shape"][0].as_u64()?;
        if !(1..=1_000_000).contains(&rows)
            || meta["dtype"] != "F32"
            || meta["shape"][1] != DIM
            || meta["data_offsets"][0] != 0
            || meta["data_offsets"][1] != rows * DIM as u64 * 4
            || file.metadata().ok()?.len() != 8 + length + rows * DIM as u64 * 4
        {
            return None;
        }
        let tokenizer = dir.join("tokenizer.json");
        if fs::metadata(&tokenizer).ok()?.len() > 32 * 1024 * 1024 {
            return None;
        }
        let tokens: Tokenizer = serde_json::from_slice(&fs::read(tokenizer).ok()?).ok()?;
        if tokens.model.vocab.len() as u64 != rows {
            return None;
        }
        let words = tokens
            .model
            .vocab
            .into_iter()
            .enumerate()
            .map(|(index, (piece, score))| (piece, (index, score)))
            .collect();
        Some(Self {
            words,
            path,
            offset: 8 + length,
        })
    }

    // Highest likelihood Unigram segmentation within each identifier component.
    fn pieces(&self, word: &str) -> Vec<usize> {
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
                if let Some(&(id, weight)) = self.words.get(&text[start..end]) {
                    if score + weight > best[end].0 {
                        best[end] = (score + weight, start, Some(id));
                    }
                }
            }
        }
        let mut result = Vec::new();
        let mut end = text.len();
        while end > 0 {
            let (_, start, id) = best[end];
            if let Some(id) = id {
                if &text[start..end] != "▁" {
                    result.push(id);
                }
            }
            end = start;
        }
        result
    }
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
fn dot(a: &Vector, b: &Vector) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}
fn words(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|ch: char| !ch.is_alphanumeric())
        .filter(|s| !s.is_empty() && s.len() <= 256)
        .flat_map(split_camel_and_snake)
        .take(128)
}

pub(crate) struct Query {
    model: &'static Model,
    file: File,
    cache: HashMap<String, Vector>,
    query: Vector,
    terms: Vec<Vector>,
    similarities: HashMap<String, Vec<f32>>,
}

impl Query {
    pub(crate) fn new(text: &str) -> Option<Self> {
        if text.trim().is_empty() {
            return None;
        }
        static INSTANCE: OnceLock<Option<Model>> = OnceLock::new();
        let model = INSTANCE
            .get_or_init(|| Model::load(directory()?))
            .as_ref()?;
        let mut state = Self {
            model,
            file: File::open(&model.path).ok()?,
            cache: HashMap::new(),
            query: [0.; DIM],
            terms: Vec::new(),
            similarities: HashMap::new(),
        };
        state.query = state.encode(text)?;
        state.terms = words(text)
            .take(16)
            .filter_map(|word| state.cache.get(&word).copied().and_then(normalize))
            .collect();
        Some(state)
    }
    fn encode(&mut self, text: &str) -> Option<Vector> {
        let mut sum = [0.; DIM];
        for word in words(text) {
            if self.cache.len() >= 32768 {
                self.cache.clear();
            }
            if !self.cache.contains_key(&word) {
                let mut vector = [0.; DIM];
                for id in self.model.pieces(&word) {
                    let mut row = [0; DIM * 4];
                    self.file
                        .seek(SeekFrom::Start(self.model.offset + (id * DIM * 4) as u64))
                        .ok()?;
                    self.file.read_exact(&mut row).ok()?;
                    for (dst, bytes) in vector.iter_mut().zip(row.as_chunks::<4>().0) {
                        *dst += f32::from_le_bytes(*bytes);
                    }
                }
                self.cache.insert(word.clone(), vector);
            }
            for (dst, src) in sum.iter_mut().zip(&self.cache[&word]) {
                *dst += src;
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
            if self.similarities.len() >= 32768 {
                self.similarities.clear();
            }
            let Some(vector) = self.cache.get(&word) else {
                continue;
            };
            let scores = self.similarities.entry(word).or_insert_with(|| {
                let Some(v) = normalize(*vector) else {
                    return Vec::new();
                };
                self.terms.iter().map(|term| dot(term, &v)).collect()
            });
            for (hit, similarity) in best.iter_mut().zip(scores) {
                *hit = hit.max(*similarity);
            }
        }
        best
    }

    pub(crate) fn memory_score(&mut self, m: &Memory) -> i32 {
        let similarity = self.similarity(&m.content);
        if similarity < 0.39 {
            0
        } else {
            (similarity * 45.) as i32
        }
    }
    pub(crate) fn supplement<'a>(
        &mut self,
        result: &mut SearchResult,
        items: impl Iterator<Item = &'a Memory>,
        limit: usize,
    ) {
        if result.memories.len() >= limit {
            return;
        }
        let mut ranked: Vec<_> = items
            .filter(|m| !result.memories.iter().any(|hit| hit.id == m.id))
            .filter_map(|m| {
                let score = self.memory_score(m);
                (score > 0).then_some((score, m))
            })
            .collect();
        ranked.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        if !ranked.is_empty() && result.memories.is_empty() {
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
            words: HashMap::from([
                ("▁ab".to_owned(), (1, -1.)),
                ("▁a".to_owned(), (2, -2.)),
                ("bc".to_owned(), (3, -1.)),
                ("c".to_owned(), (4, -8.)),
            ]),
        };
        let mut ids = model.pieces("abc");
        ids.sort();
        assert_eq!(ids, [2, 3]);
        assert!(model.pieces("🪐").is_empty());
        assert!(normalize([0.; DIM]).is_none());
        assert!(normalize([f32::NAN; DIM]).is_none());
    }
}
