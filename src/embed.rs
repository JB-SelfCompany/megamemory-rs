//! Embeddings: fastembed wrapper, cosine, top-k.

use std::path::PathBuf;
use std::sync::Mutex;

use anyhow::{Result, anyhow};
use fastembed::{EmbeddingModel, TextEmbedding, TextInitOptions};

/// Lazily-loaded multilingual-e5-small model. Only a loaded model is kept: after a
/// failed load (e.g. a network blip during the first download) the next call retries.
pub struct Embedder {
    model: Mutex<Option<TextEmbedding>>,
    dir: PathBuf,
}

impl Default for Embedder {
    fn default() -> Self {
        Self::new()
    }
}

fn model_dir() -> PathBuf {
    match std::env::var_os("MEGAMEMORY_MODEL_DIR").filter(|v| !v.is_empty()) {
        Some(d) => PathBuf::from(d),
        None => dirs::cache_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("megamemory")
            .join("models"),
    }
}

impl Embedder {
    pub fn new() -> Embedder {
        Embedder::at(model_dir())
    }

    fn at(dir: PathBuf) -> Embedder {
        Embedder {
            model: Mutex::new(None),
            dir,
        }
    }

    pub fn embed(&self, text: &str) -> Result<Vec<f32>> {
        let mut slot = self
            .model
            .lock()
            .map_err(|_| anyhow!("embedding model lock poisoned"))?;
        let m = match slot.as_mut() {
            Some(m) => m,
            None => slot.insert(
                TextEmbedding::try_new(
                    TextInitOptions::new(EmbeddingModel::MultilingualE5Small)
                        .with_cache_dir(self.dir.clone())
                        .with_show_download_progress(false),
                )
                .map_err(|e| anyhow!("embedding model load failed: {e}"))?,
            ),
        };
        m.embed(vec![text], None)?
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("model returned no embedding"))
    }
}

/// 0.0 if either norm is 0 or lengths differ.
pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() {
        return 0.0;
    }
    let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
    let na = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let nb = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    if na == 0.0 || nb == 0.0 {
        0.0
    } else {
        dot / (na * nb)
    }
}

// ponytail: brute-force cosine scan, add an ANN index if graphs reach tens of thousands of nodes
pub fn top_k(query: &[f32], items: &[(String, Vec<f32>)], k: usize) -> Vec<(String, f32)> {
    let mut scored: Vec<(String, f32)> = items
        .iter()
        .map(|(id, v)| (id.clone(), cosine(query, v)))
        .collect();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1));
    scored.truncate(k);
    scored
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cosine_basics() {
        assert!((cosine(&[1.0, 2.0], &[1.0, 2.0]) - 1.0).abs() < 1e-6);
        assert_eq!(cosine(&[1.0, 0.0], &[0.0, 1.0]), 0.0);
        assert_eq!(cosine(&[0.0, 0.0], &[1.0, 1.0]), 0.0);
        assert_eq!(cosine(&[1.0], &[1.0, 1.0]), 0.0);
    }

    #[test]
    fn top_k_orders_and_truncates() {
        let items = vec![
            ("far".to_string(), vec![0.0, 1.0]),
            ("near".to_string(), vec![1.0, 0.1]),
            ("mid".to_string(), vec![1.0, 1.0]),
        ];
        let r = top_k(&[1.0, 0.0], &items, 2);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].0, "near");
        assert_eq!(r[1].0, "mid");
    }

    #[test]
    #[ignore]
    fn real_model_embeds_384() {
        let e = Embedder::new();
        assert_eq!(e.embed("passage: тест").unwrap().len(), 384);
        let q = e.embed("query: авторизация пользователей").unwrap();
        let auth = e
            .embed("passage: module: Auth — вход и проверка пароля")
            .unwrap();
        let rend = e
            .embed("passage: module: Renderer — рисует графики")
            .unwrap();
        assert!(cosine(&q, &auth) > cosine(&q, &rend));
    }

    // A failed load must not stick: once the cause is gone the next call loads.
    // The cache dir starts as a plain file (load fails), then the file is removed.
    #[test]
    #[ignore]
    fn failed_load_is_retried() {
        let dir = std::env::temp_dir().join(format!("mm-retry-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::write(&dir, b"not a dir").unwrap();
        let e = Embedder::at(dir.clone());
        assert!(e.embed("query: тест").is_err());
        std::fs::remove_file(&dir).unwrap();
        assert_eq!(e.embed("query: тест").unwrap().len(), 384);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
