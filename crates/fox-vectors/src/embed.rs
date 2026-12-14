//! Embedders and a small retrieval helper for RAG.

use crate::{BoxFuture, Collection, Filter, Match, Query, Record, VectorError, VectorStore};
use serde_json::Value;
use std::sync::Arc;

/// Most texts accepted by one [`Embedder::embed`] call.
pub const MAX_EMBED_BATCH: usize = 256;

/// Turns texts into vectors of a fixed dimension.
///
/// Model providers (H10-A) implement this trait; it is defined here so
/// vector stores do not depend on any provider.
pub trait Embedder: Send + Sync {
    /// Length of every returned vector.
    fn dimension(&self) -> usize;

    /// One vector per input text, in order. Implementations should reject
    /// more than [`MAX_EMBED_BATCH`] texts with [`VectorError::Invalid`].
    fn embed<'a>(
        &'a self,
        texts: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, VectorError>>;
}

/// A deterministic, dependency-free embedder for tests and demos: hashes
/// lowercase words into buckets (the "hashing trick") and L2-normalizes.
/// Texts sharing words get similar vectors; it has no semantic knowledge.
#[derive(Clone, Debug)]
pub struct HashingEmbedder {
    dimension: usize,
}

impl HashingEmbedder {
    /// An embedder producing vectors of `dimension` components (1–16000).
    pub fn new(dimension: usize) -> Result<Self, VectorError> {
        if dimension == 0 || dimension > crate::MAX_DIMENSION {
            return Err(VectorError::invalid(
                "dimension",
                "must be between 1 and 16000",
            ));
        }
        Ok(Self { dimension })
    }

    /// Embed one text synchronously.
    pub fn embed_one(&self, text: &str) -> Vec<f32> {
        let mut vector = vec![0.0f32; self.dimension];
        for word in text
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
        {
            let word = word.to_lowercase();
            // FNV-1a: stable across runs and platforms.
            let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
            for byte in word.bytes() {
                hash ^= u64::from(byte);
                hash = hash.wrapping_mul(0x0100_0000_01b3);
            }
            let bucket = (hash % self.dimension as u64) as usize;
            let sign = if hash >> 63 == 0 { 1.0 } else { -1.0 };
            vector[bucket] += sign;
        }
        let norm = vector.iter().map(|v| v * v).sum::<f32>().sqrt();
        if norm == 0.0 {
            // Keep cosine collections happy with an empty text.
            vector[0] = 1.0;
        } else {
            vector.iter_mut().for_each(|v| *v /= norm);
        }
        vector
    }
}

impl Embedder for HashingEmbedder {
    fn dimension(&self) -> usize {
        self.dimension
    }

    fn embed<'a>(
        &'a self,
        texts: &'a [String],
    ) -> BoxFuture<'a, Result<Vec<Vec<f32>>, VectorError>> {
        Box::pin(async move {
            if texts.len() > MAX_EMBED_BATCH {
                return Err(VectorError::invalid("texts", "at most 256 texts per call"));
            }
            Ok(texts.iter().map(|text| self.embed_one(text)).collect())
        })
    }
}

/// A document to index with a [`Retriever`].
#[derive(Clone, Debug, PartialEq)]
pub struct Document {
    /// Stable id, used as the record id.
    pub id: String,
    /// The text that is embedded and returned on retrieval.
    pub text: String,
    /// Extra filterable metadata.
    pub metadata: serde_json::Map<String, Value>,
}

impl Document {
    /// A document without extra metadata.
    pub fn new(id: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            text: text.into(),
            metadata: serde_json::Map::new(),
        }
    }

    /// Add one metadata field.
    pub fn with(mut self, field: impl Into<String>, value: impl Into<Value>) -> Self {
        self.metadata.insert(field.into(), value.into());
        self
    }
}

/// A retrieved document.
#[derive(Clone, Debug, PartialEq)]
pub struct Retrieved {
    /// The document id.
    pub id: String,
    /// The stored text.
    pub text: String,
    /// Similarity under the collection metric.
    pub score: f32,
    /// The stored metadata (without the text field).
    pub metadata: serde_json::Map<String, Value>,
}

/// Metadata field holding the document text.
pub const TEXT_FIELD: &str = "text";

/// Embeds documents into a collection and retrieves the closest ones for a
/// question: the retrieval half of retrieval-augmented generation.
#[derive(Clone)]
pub struct Retriever {
    embedder: Arc<dyn Embedder>,
    store: Arc<dyn VectorStore>,
    collection: Collection,
}

impl std::fmt::Debug for Retriever {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Retriever")
            .field("store", &self.store.system())
            .field("collection", &self.collection)
            .finish_non_exhaustive()
    }
}

impl Retriever {
    /// Combine an embedder, a store and a collection whose dimension matches
    /// the embedder.
    pub fn new(
        embedder: Arc<dyn Embedder>,
        store: Arc<dyn VectorStore>,
        collection: Collection,
    ) -> Result<Self, VectorError> {
        if embedder.dimension() != collection.dimension() {
            return Err(VectorError::Mismatch { what: "dimension" });
        }
        Ok(Self {
            embedder,
            store,
            collection,
        })
    }

    /// Create the collection if needed.
    pub async fn ensure(&self) -> Result<(), VectorError> {
        self.store.ensure_collection(&self.collection).await
    }

    /// Embed and upsert documents, in batches of [`MAX_EMBED_BATCH`].
    pub async fn add(&self, documents: &[Document]) -> Result<(), VectorError> {
        for chunk in documents.chunks(MAX_EMBED_BATCH) {
            let texts: Vec<String> = chunk.iter().map(|d| d.text.clone()).collect();
            let vectors = self.embedder.embed(&texts).await?;
            if vectors.len() != chunk.len() {
                return Err(VectorError::Decode);
            }
            let records: Vec<Record> = chunk
                .iter()
                .zip(vectors)
                .map(|(document, vector)| {
                    let mut metadata = document.metadata.clone();
                    metadata.insert(TEXT_FIELD.to_owned(), Value::String(document.text.clone()));
                    Record {
                        id: document.id.clone(),
                        vector,
                        metadata,
                    }
                })
                .collect();
            self.store.upsert(&self.collection, &records).await?;
        }
        Ok(())
    }

    /// The `top_k` documents closest to `question`, optionally filtered.
    pub async fn retrieve(
        &self,
        question: &str,
        top_k: usize,
        filter: Option<Filter>,
    ) -> Result<Vec<Retrieved>, VectorError> {
        let mut vectors = self.embedder.embed(&[question.to_owned()]).await?;
        let vector = vectors.pop().ok_or(VectorError::Decode)?;
        let mut query = Query::new(vector, top_k);
        query.filter = filter;
        let matches = self.store.query(&self.collection, &query).await?;
        Ok(matches.into_iter().map(retrieved).collect())
    }
}

fn retrieved(mut found: Match) -> Retrieved {
    let text = match found.metadata.remove(TEXT_FIELD) {
        Some(Value::String(text)) => text,
        _ => String::new(),
    };
    Retrieved {
        id: found.id,
        text,
        score: found.score,
        metadata: found.metadata,
    }
}
