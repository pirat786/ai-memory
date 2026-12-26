//! Derived Unigram lookup table. Only vocabulary pieces, scores and row indices are cached.
use super::Tokenizer;
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

const SIGNATURE: &[u8] = b"AIMEMUT1";
const HEADER: usize = 8 + 32 + 32;
const MAX_SIZE: u64 = 64 * 1024 * 1024;

pub(super) struct Lexicon {
    data: Vec<u8>,
    slots: usize,
    rows: usize,
}

fn number(bytes: &[u8], offset: usize) -> Option<usize> {
    Some(u32::from_le_bytes(bytes.get(offset..offset + 4)?.try_into().ok()?) as usize)
}

impl Lexicon {
    pub(super) fn load(path: &Path, rows: usize) -> Option<Self> {
        let source = fs::read(path).ok()?;
        let key = Sha256::new()
            .chain_update((rows as u64).to_le_bytes())
            .chain_update(&source)
            .finalize();
        let cache = path.with_file_name("tokenizer.aimem-v1");
        let slots = (rows * 2).next_power_of_two();
        if fs::metadata(&cache).is_ok_and(|info| info.len() <= MAX_SIZE) {
            if let Ok(data) = fs::read(&cache) {
                if data.len() >= HEADER + slots * 4
                    && data.starts_with(SIGNATURE)
                    && data[8..40] == key[..]
                    && data[40..HEADER] == Sha256::digest(&data[HEADER..])[..]
                {
                    crate::telemetry::record_cache(crate::telemetry::CacheKind::LexiconCache, true);
                    return Some(Self { data, slots, rows });
                }
            }
        }
        crate::telemetry::record_cache(crate::telemetry::CacheKind::LexiconCache, false);
        let tokenizer: Tokenizer = serde_json::from_slice(&source).ok()?;
        if tokenizer.model.vocab.len() != rows {
            return None;
        }
        let mut table = Self::build(tokenizer.model.vocab)?;
        table.data[8..40].copy_from_slice(&key);
        let hash = Sha256::digest(&table.data[HEADER..]);
        table.data[40..HEADER].copy_from_slice(&hash);
        // A read-only installation can still search with the in-memory table.
        let _ = crate::inbox::write_atomic(&cache, &table.data);
        Some(table)
    }

    fn slot(&self, piece: &str) -> usize {
        // Linear probing always checks the full UTF-8 key, including on hash collisions.
        let hash = piece.bytes().fold(2166136261u32, |hash, byte| {
            (hash ^ u32::from(byte)).wrapping_mul(16777619)
        });
        hash as usize & (self.slots - 1)
    }

    pub(super) fn build(vocab: Vec<(String, f32)>) -> Option<Self> {
        let rows = vocab.len();
        let slots = (rows * 2).next_power_of_two();
        let mut table = Self {
            data: vec![0; HEADER + slots * 4],
            slots,
            rows,
        };
        table.data[..8].copy_from_slice(SIGNATURE);
        for (index, (piece, score)) in vocab.into_iter().enumerate() {
            let mut slot = table.slot(&piece);
            while number(&table.data, HEADER + slot * 4)? != 0 {
                slot = (slot + 1) & (slots - 1);
            }
            let offset = HEADER + slot * 4;
            let position = u32::try_from(table.data.len()).ok()?;
            table.data[offset..offset + 4].copy_from_slice(&position.to_le_bytes());
            table.data.extend((index as u32).to_le_bytes());
            table.data.extend(score.to_le_bytes());
            table.data.extend((piece.len() as u32).to_le_bytes());
            table.data.extend(piece.as_bytes());
        }
        Some(table)
    }

    pub(super) fn get(&self, piece: &str) -> Option<(usize, f32)> {
        let mut slot = self.slot(piece);
        for _ in 0..self.slots {
            let at = number(&self.data, HEADER + slot * 4)?;
            if at == 0 {
                return None;
            }
            let end = at + 12 + number(&self.data, at + 8)?;
            if self.data.get(at + 12..end)? == piece.as_bytes() {
                let id = number(&self.data, at)?;
                let score = f32::from_le_bytes(self.data.get(at + 4..at + 8)?.try_into().ok()?);
                return (id < self.rows && score.is_finite()).then_some((id, score));
            }
            slot = (slot + 1) & (self.slots - 1);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cache_tracks_content_and_recovers_from_damage() {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        fs::create_dir(&dir).unwrap();
        let path = dir.join("tokenizer.json");
        let cache = dir.join("tokenizer.aimem-v1");
        for key in ["東", "東", "西", "西"] {
            let vocab = serde_json::json!({"model":{"vocab":[[key,-3.0],["abc",-2.0]]}});
            fs::write(&path, vocab.to_string()).unwrap();
            let index = Lexicon::load(&path, 2).unwrap();
            assert_eq!(index.get(key), Some((0, -3.0)));
            assert_eq!(index.get("abc"), Some((1, -2.0)));
            assert!(index.get("unknown").is_none());
            if key == "西" {
                assert!(index.get("東").is_none());
                assert!(Lexicon::load(&path, 3).is_none());
                let mut data = fs::read(&cache).unwrap();
                *data.last_mut().unwrap() ^= 1;
                fs::write(&cache, data).unwrap();
            }
        }
        assert!(Lexicon::load(&path, 3).is_none());
        fs::remove_dir_all(dir).unwrap();
    }
}
