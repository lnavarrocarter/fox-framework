//! Retrieval for RAG with an in-memory store and a fake embedder.
//!
//! `cargo run -p fox-vectors --example rag -- "how do I retry requests?"`
//!
//! Swap `MemoryStore` for `fox_qdrant::QdrantStore`, `fox_chroma::ChromaStore`,
//! `fox_pinecone::PineconeStore` or `fox_sql::pgvector::PgVectorStore`, and
//! `HashingEmbedder` for a model provider's embedder, without touching the
//! rest: everything goes through the `VectorStore` and `Embedder` traits.

use fox_vectors::{Collection, Document, Filter, HashingEmbedder, MemoryStore, Metric, Retriever};
use std::sync::Arc;

#[tokio::main]
async fn main() -> Result<(), fox_vectors::VectorError> {
    let question = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "how do I retry failed requests?".to_owned());

    let embedder = Arc::new(HashingEmbedder::new(256)?);
    let store = Arc::new(MemoryStore::new());
    let collection = Collection::new("handbook", 256, Metric::Cosine)?;
    let retriever = Retriever::new(embedder, store, collection)?;
    retriever.ensure().await?;

    retriever
        .add(&[
            Document::new("resilience", "Retry idempotent requests with backoff; use a circuit breaker for failing dependencies")
                .with("section", "operations"),
            Document::new("health", "Expose liveness and readiness endpoints; mark required checks for databases")
                .with("section", "operations"),
            Document::new("routing", "Register routes with a method and a path; path parameters use a colon prefix")
                .with("section", "http"),
            Document::new("templates", "Render HTML templates with escaping on by default")
                .with("section", "http"),
        ])
        .await?;

    let context = retriever
        .retrieve(&question, 2, Some(Filter::eq("section", "operations")))
        .await?;

    // A real application would send `prompt` to a model provider.
    let mut prompt = String::from("Answer using only this context:\n");
    for (rank, found) in context.iter().enumerate() {
        prompt.push_str(&format!("{}. [{}] {}\n", rank + 1, found.id, found.text));
    }
    prompt.push_str(&format!("\nQuestion: {question}\n"));
    println!("{prompt}");
    Ok(())
}
