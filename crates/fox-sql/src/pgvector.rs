//! pgvector: a [`VectorStore`] in PostgreSQL (feature `pgvector`).
//!
//! Each [`Collection`] is a table `<prefix><name>` with columns
//! `id text PRIMARY KEY`, `embedding vector(<dimension>)` and
//! `metadata jsonb`, plus an HNSW index for the collection metric when the
//! dimension is at most 2000 (pgvector's HNSW limit). The metric is recorded
//! in the table comment so a later `ensure_collection` can detect a
//! mismatch.
//!
//! Every statement goes through [`Database::run_idempotent`] (all vector
//! operations are idempotent), so the pool, timeouts, retries, bulkhead and
//! `fox::db` spans of the database apply; each operation also opens a
//! `fox::vectors` span with `db.system = "postgresql"` and the collection
//! name. Filters are translated to SQL over `jsonb` with **every** field name
//! and value bound as a parameter; table names come only from validated
//! collection names and are quoted.
//!
//! ```no_run
//! # async fn demo() -> Result<(), Box<dyn std::error::Error>> {
//! use fox_sql::{PgDatabase, SqlConfig, pgvector::PgVectorStore};
//! use fox_vectors::{Collection, Metric, Query, Record, VectorStore};
//!
//! let db = PgDatabase::connect(SqlConfig::new("postgres://app:secret@db/app")).await?;
//! let store = PgVectorStore::new(db);
//! let docs = Collection::new("docs", 3, Metric::Cosine)?;
//! store.ensure_collection(&docs).await?;
//! store.upsert(&docs, &[Record::new("a", vec![1.0, 0.0, 0.0])]).await?;
//! let found = store.query(&docs, &Query::new(vec![1.0, 0.0, 0.0], 5)).await?;
//! # let _ = found; Ok(()) }
//! ```

use crate::{PgDatabase, SqlError};
use fox_vectors::{
    BoxFuture, Collection, Filter, Match, Metric, Probe, Query, Record, StoreHealth, VectorError,
    VectorStore,
};
use serde_json::{Map, Value};
use sqlx::{AssertSqlSafe, Postgres, Row, postgres::PgArguments, query::Query as SqlQuery};
use std::{
    collections::HashMap,
    fmt::Write as _,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tracing::{Instrument, Span, field::Empty};

/// Default table-name prefix.
pub const DEFAULT_PREFIX: &str = "fox_vectors_";
/// Largest dimension that gets an HNSW index.
pub const MAX_INDEXED_DIMENSION: usize = 2000;
const COMMENT_PREFIX: &str = "fox-vectors metric=";

/// A pgvector-backed [`VectorStore`] over a [`PgDatabase`]. Cheap to clone;
/// clones share the pool and lifecycle.
#[derive(Clone, Debug)]
pub struct PgVectorStore {
    db: PgDatabase,
    prefix: String,
    create_extension: bool,
    closed: Arc<AtomicBool>,
}

impl PgVectorStore {
    /// A store using tables prefixed [`DEFAULT_PREFIX`] that runs
    /// `CREATE EXTENSION IF NOT EXISTS vector` in `ensure_collection`.
    pub fn new(db: PgDatabase) -> Self {
        Self {
            db,
            prefix: DEFAULT_PREFIX.to_owned(),
            create_extension: true,
            closed: Arc::default(),
        }
    }

    /// Use another table prefix: 0–32 bytes of `a-z`, `0-9` or `_`.
    pub fn with_prefix(mut self, prefix: impl Into<String>) -> Result<Self, VectorError> {
        let prefix = prefix.into();
        let valid = prefix.len() <= 32
            && prefix
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        if !valid {
            return Err(VectorError::invalid(
                "prefix",
                "must be at most 32 bytes of a-z, 0-9 or '_'",
            ));
        }
        self.prefix = prefix;
        Ok(self)
    }

    /// Do not run `CREATE EXTENSION` (for roles without the privilege, when
    /// the extension is installed by a migration).
    pub fn without_create_extension(mut self) -> Self {
        self.create_extension = false;
        self
    }

    /// The database, for [`PgDatabase::close`] at shutdown.
    pub fn database(&self) -> &PgDatabase {
        &self.db
    }

    /// A readiness check, named `pgvector`, that the `vector` extension is
    /// installed and the database answers.
    pub fn health_check(&self) -> StoreHealth<PgVectorStore> {
        StoreHealth::new(self.clone(), "pgvector", Duration::from_secs(5))
    }

    /// The quoted table name of a collection.
    pub fn table(&self, collection: &Collection) -> Result<String, VectorError> {
        let table = format!("{}{}", self.prefix, collection.name());
        // PostgreSQL silently truncates longer identifiers.
        if table.len() > 63 {
            return Err(VectorError::invalid(
                "collection",
                "prefix plus name exceed PostgreSQL's 63-byte identifier limit",
            ));
        }
        Ok(format!("\"{table}\""))
    }

    fn open(&self) -> Result<(), VectorError> {
        if self.closed.load(Ordering::SeqCst) {
            Err(VectorError::Closed)
        } else {
            Ok(())
        }
    }

    async fn traced<T>(
        &self,
        operation: &'static str,
        collection: Option<&str>,
        work: impl Future<Output = Result<T, VectorError>>,
    ) -> Result<T, VectorError> {
        self.open()?;
        let span = tracing::info_span!(
            target: "fox::vectors",
            "db.vector",
            otel.kind = "client",
            otel.name = operation,
            db.system = "postgresql",
            db.system.name = "postgresql",
            db.operation.name = operation,
            db.collection.name = Empty,
            error.type = Empty,
            otel.status_code = Empty,
        );
        if let Some(collection) = collection {
            span.record("db.collection.name", collection);
        }
        let result = work.instrument(span.clone()).await;
        if let Err(error) = &result {
            failed(&span, error);
        }
        result
    }

    async fn execute(
        &self,
        operation: &'static str,
        sql: String,
        binds: Vec<Bind>,
    ) -> Result<(), VectorError> {
        self.db
            .run_idempotent(operation, |pool| {
                let sql = sql.clone();
                let binds = binds.clone();
                async move {
                    bind_all(sqlx::query(AssertSqlSafe(sql)), &binds)
                        .execute(&pool)
                        .await
                        .map(drop)
                }
            })
            .await
            .map_err(vector_error)
    }

    async fn ensure(&self, collection: &Collection) -> Result<(), VectorError> {
        let table = self.table(collection)?;
        if self.create_extension {
            self.execute(
                "create_extension",
                "CREATE EXTENSION IF NOT EXISTS vector".to_owned(),
                vec![],
            )
            .await?;
        }
        let create = format!(
            "CREATE TABLE IF NOT EXISTS {table} (id text PRIMARY KEY, embedding vector({}) NOT NULL, metadata jsonb NOT NULL DEFAULT '{{}}'::jsonb)",
            collection.dimension()
        );
        self.execute("create_collection", create, vec![]).await?;
        let raw_table = table.trim_matches('"').to_owned();
        let (dimension, comment) = self
            .db
            .run_idempotent("describe_collection", |pool| {
                let raw_table = raw_table.clone();
                async move {
                    let row = sqlx::query(
                        "SELECT a.atttypmod, obj_description(c.oid, 'pg_class') \
                         FROM pg_class c JOIN pg_attribute a ON a.attrelid = c.oid \
                         WHERE c.oid = to_regclass(quote_ident($1)) AND a.attname = 'embedding'",
                    )
                    .bind(raw_table)
                    .fetch_one(&pool)
                    .await?;
                    Ok((
                        row.try_get::<i32, _>(0)?,
                        row.try_get::<Option<String>, _>(1)?,
                    ))
                }
            })
            .await
            .map_err(vector_error)?;
        if usize::try_from(dimension).ok() != Some(collection.dimension()) {
            return Err(VectorError::Mismatch { what: "dimension" });
        }
        let expected = format!("{COMMENT_PREFIX}{}", collection.metric().as_str());
        match comment {
            Some(comment) if comment == expected => {}
            Some(comment) if comment.starts_with(COMMENT_PREFIX) => {
                return Err(VectorError::Mismatch { what: "metric" });
            }
            _ => {
                self.execute(
                    "comment_collection",
                    format!("COMMENT ON TABLE {table} IS '{expected}'"),
                    vec![],
                )
                .await?;
            }
        }
        if collection.dimension() <= MAX_INDEXED_DIMENSION {
            let index = format!("\"{raw_table}_hnsw\"");
            let ops = match collection.metric() {
                Metric::Cosine => "vector_cosine_ops",
                Metric::Dot => "vector_ip_ops",
                Metric::Euclidean => "vector_l2_ops",
            };
            if raw_table.len() + 5 <= 63 {
                self.execute(
                    "create_index",
                    format!(
                        "CREATE INDEX IF NOT EXISTS {index} ON {table} USING hnsw (embedding {ops})"
                    ),
                    vec![],
                )
                .await?;
            }
        }
        Ok(())
    }

    async fn put(&self, collection: &Collection, records: &[Record]) -> Result<(), VectorError> {
        collection.check_records(records)?;
        let table = self.table(collection)?;
        // ON CONFLICT cannot touch a row twice: keep the last record per id.
        let mut last: HashMap<&str, &Record> = HashMap::new();
        for record in records {
            last.insert(&record.id, record);
        }
        let mut ids = Vec::with_capacity(last.len());
        let mut vectors = Vec::with_capacity(last.len());
        let mut metadata = Vec::with_capacity(last.len());
        for record in last.values() {
            ids.push(record.id.clone());
            vectors.push(vector_literal(&record.vector));
            metadata.push(Value::Object(record.metadata.clone()).to_string());
        }
        let sql = format!(
            "INSERT INTO {table} (id, embedding, metadata) \
             SELECT * FROM UNNEST($1::text[], $2::text[]::vector[], $3::text[]::jsonb[]) \
             ON CONFLICT (id) DO UPDATE SET embedding = EXCLUDED.embedding, metadata = EXCLUDED.metadata"
        );
        self.execute(
            "upsert",
            sql,
            vec![
                Bind::Texts(ids),
                Bind::Texts(vectors),
                Bind::Texts(metadata),
            ],
        )
        .await
    }

    async fn remove(&self, collection: &Collection, ids: &[String]) -> Result<(), VectorError> {
        collection.check_ids(ids)?;
        let table = self.table(collection)?;
        self.execute(
            "delete",
            format!("DELETE FROM {table} WHERE id = ANY($1)"),
            vec![Bind::Texts(ids.to_vec())],
        )
        .await
    }

    async fn search(
        &self,
        collection: &Collection,
        query: &Query,
    ) -> Result<Vec<Match>, VectorError> {
        collection.check_query(query)?;
        let table = self.table(collection)?;
        let (sql, binds) = select_sql(&table, collection.metric(), query);
        let metric = collection.metric();
        let rows = self
            .db
            .run_idempotent("query", |pool| {
                let sql = sql.clone();
                let binds = binds.clone();
                async move {
                    bind_all(sqlx::query(AssertSqlSafe(sql)), &binds)
                        .fetch_all(&pool)
                        .await
                }
            })
            .await
            .map_err(vector_error)?;
        rows.iter()
            .map(|row| {
                let id: String = row.try_get(0).map_err(|_| VectorError::Decode)?;
                let metadata: String = row.try_get(1).map_err(|_| VectorError::Decode)?;
                let distance: f64 = row.try_get(2).map_err(|_| VectorError::Decode)?;
                let metadata: Map<String, Value> =
                    serde_json::from_str(&metadata).map_err(|_| VectorError::Decode)?;
                Ok(Match {
                    id,
                    score: score(metric, distance),
                    metadata,
                })
            })
            .collect()
    }

    async fn total(&self, collection: &Collection) -> Result<u64, VectorError> {
        let table = self.table(collection)?;
        let sql = format!("SELECT count(*) FROM {table}");
        let count: i64 = self
            .db
            .run_idempotent("count", |pool| {
                let sql = sql.clone();
                async move {
                    sqlx::query_scalar(AssertSqlSafe(sql))
                        .fetch_one(&pool)
                        .await
                }
            })
            .await
            .map_err(vector_error)?;
        u64::try_from(count).map_err(|_| VectorError::Decode)
    }
}

fn failed(span: &Span, error: &VectorError) {
    span.record("error.type", error.kind());
    span.record("otel.status_code", "ERROR");
}

/// A bound parameter.
#[derive(Clone, Debug, PartialEq)]
pub enum Bind {
    /// `text`.
    Text(String),
    /// `float8`.
    Float(f64),
    /// `int8`.
    Int(i64),
    /// `text[]`.
    Texts(Vec<String>),
}

// Every dynamic statement is built only from quoted table names that come
// from validated collection names (`Collection::new`) and a validated
// prefix, plus `$n` placeholders: values never enter the SQL text, hence
// `AssertSqlSafe` at the call sites.
fn bind_all<'q>(
    mut query: SqlQuery<'q, Postgres, PgArguments>,
    binds: &[Bind],
) -> SqlQuery<'q, Postgres, PgArguments> {
    for bind in binds {
        query = match bind {
            Bind::Text(value) => query.bind(value.clone()),
            Bind::Float(value) => query.bind(*value),
            Bind::Int(value) => query.bind(*value),
            Bind::Texts(values) => query.bind(values.clone()),
        };
    }
    query
}

/// pgvector's text form of a vector: `[1,2,3]`.
pub fn vector_literal(vector: &[f32]) -> String {
    let mut text = String::with_capacity(vector.len() * 8 + 2);
    text.push('[');
    for (index, value) in vector.iter().enumerate() {
        if index > 0 {
            text.push(',');
        }
        let _ = write!(text, "{value}");
    }
    text.push(']');
    text
}

fn operator(metric: Metric) -> &'static str {
    match metric {
        Metric::Cosine => "<=>",
        Metric::Dot => "<#>",
        Metric::Euclidean => "<->",
    }
}

/// Convert a pgvector distance into the portable score: `<=>` is
/// `1 - cosine similarity`, `<#>` is the negative inner product and `<->`
/// is the Euclidean distance.
pub fn score(metric: Metric, distance: f64) -> f32 {
    match metric {
        Metric::Cosine => (1.0 - distance) as f32,
        Metric::Dot => (-distance) as f32,
        Metric::Euclidean => distance as f32,
    }
}

/// The nearest-neighbour `SELECT` and its parameters: `$1` is the query
/// vector, `$2` the limit, then the filter's parameters.
pub fn select_sql(table: &str, metric: Metric, query: &Query) -> (String, Vec<Bind>) {
    let mut binds = vec![
        Bind::Text(vector_literal(&query.vector)),
        Bind::Int(query.top_k as i64),
    ];
    let op = operator(metric);
    let filter = match &query.filter {
        Some(filter) => format!(" WHERE {}", filter_sql(filter, &mut binds)),
        None => String::new(),
    };
    let sql = format!(
        "SELECT id, metadata::text, (embedding {op} $1::vector)::float8 AS distance \
         FROM {table}{filter} ORDER BY embedding {op} $1::vector, id LIMIT $2"
    );
    (sql, binds)
}

fn param(binds: &mut Vec<Bind>, bind: Bind) -> String {
    binds.push(bind);
    format!("${}", binds.len())
}

/// Translate a portable filter into an SQL condition over the `metadata`
/// column. Field names and values are always bound parameters.
pub fn filter_sql(filter: &Filter, binds: &mut Vec<Bind>) -> String {
    match filter {
        Filter::Eq(field, value) => {
            let field = param(binds, Bind::Text(field.clone()));
            let value = param(binds, Bind::Text(value.to_json().to_string()));
            format!("(metadata -> {field}) = {value}::jsonb")
        }
        Filter::In(field, values) => {
            let field = param(binds, Bind::Text(field.clone()));
            let values = param(
                binds,
                Bind::Texts(values.iter().map(|v| v.to_json().to_string()).collect()),
            );
            format!("(metadata -> {field}) = ANY({values}::text[]::jsonb[])")
        }
        Filter::Range(field, bounds) => {
            let field = param(binds, Bind::Text(field.clone()));
            let number = format!(
                "(CASE WHEN jsonb_typeof(metadata -> {field}) = 'number' THEN (metadata ->> {field})::float8 END)"
            );
            let conditions: Vec<String> = bounds
                .pairs()
                .into_iter()
                .map(|(op, bound)| {
                    let sql_op = match op {
                        "gt" => ">",
                        "gte" => ">=",
                        "lt" => "<",
                        _ => "<=",
                    };
                    let bound = param(binds, Bind::Float(bound));
                    format!("{number} {sql_op} {bound}::float8")
                })
                .collect();
            format!("({})", conditions.join(" AND "))
        }
        Filter::And(filters) => join(filters, " AND ", binds),
        Filter::Or(filters) => join(filters, " OR ", binds),
    }
}

fn join(filters: &[Filter], separator: &str, binds: &mut Vec<Bind>) -> String {
    let parts: Vec<String> = filters.iter().map(|f| filter_sql(f, binds)).collect();
    format!("({})", parts.join(separator))
}

/// Map a database error to a vector error. An undefined table (`42P01`) is
/// a missing collection; other request errors (wrong dimension, bad data)
/// are rejections.
pub fn vector_error(error: SqlError) -> VectorError {
    match error {
        SqlError::Timeout => VectorError::Timeout,
        SqlError::Contention { .. } => VectorError::unavailable("transaction contention"),
        SqlError::Unavailable { reason, source } => VectorError::Unavailable { reason, source },
        SqlError::Invalid { field, reason } => VectorError::Invalid { field, reason },
        SqlError::NotFound => VectorError::NotFound,
        SqlError::Other(source) => {
            let code = source
                .downcast_ref::<sqlx::postgres::PgDatabaseError>()
                .map(|e| e.code());
            match code {
                Some("42P01") => VectorError::NotFound,
                _ => VectorError::Rejected,
            }
        }
        _ => VectorError::Rejected,
    }
}

impl Probe for PgVectorStore {
    fn probe(&self) -> BoxFuture<'_, Result<(), VectorError>> {
        Box::pin(async move {
            self.open()?;
            let installed: bool = self
                .db
                .run("pgvector_ready", |pool| async move {
                    sqlx::query_scalar(
                        "SELECT EXISTS (SELECT 1 FROM pg_extension WHERE extname = 'vector')",
                    )
                    .fetch_one(&pool)
                    .await
                })
                .await
                .map_err(vector_error)?;
            if installed {
                Ok(())
            } else {
                Err(VectorError::unavailable("vector extension not installed"))
            }
        })
    }
}

impl VectorStore for PgVectorStore {
    fn system(&self) -> &'static str {
        "postgresql"
    }

    fn ensure_collection<'a>(
        &'a self,
        collection: &'a Collection,
    ) -> BoxFuture<'a, Result<(), VectorError>> {
        Box::pin(self.traced(
            "ensure_collection",
            Some(collection.name()),
            self.ensure(collection),
        ))
    }

    fn upsert<'a>(
        &'a self,
        collection: &'a Collection,
        records: &'a [Record],
    ) -> BoxFuture<'a, Result<(), VectorError>> {
        Box::pin(self.traced(
            "upsert",
            Some(collection.name()),
            self.put(collection, records),
        ))
    }

    fn delete<'a>(
        &'a self,
        collection: &'a Collection,
        ids: &'a [String],
    ) -> BoxFuture<'a, Result<(), VectorError>> {
        Box::pin(self.traced(
            "delete",
            Some(collection.name()),
            self.remove(collection, ids),
        ))
    }

    fn query<'a>(
        &'a self,
        collection: &'a Collection,
        query: &'a Query,
    ) -> BoxFuture<'a, Result<Vec<Match>, VectorError>> {
        Box::pin(self.traced(
            "query",
            Some(collection.name()),
            self.search(collection, query),
        ))
    }

    fn count<'a>(&'a self, collection: &'a Collection) -> BoxFuture<'a, Result<u64, VectorError>> {
        Box::pin(self.traced("count", Some(collection.name()), self.total(collection)))
    }

    /// Stop accepting vector operations. The pool stays open for other users
    /// of the [`PgDatabase`]; close it with [`PgDatabase::close`].
    fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fox_vectors::{Bounds, Scalar};

    #[test]
    fn filters_become_parameterized_sql() {
        let mut binds = Vec::new();
        let sql = filter_sql(
            &Filter::and([
                Filter::eq("lang", "es"),
                Filter::or([
                    Filter::is_in("tag", ["a", "b"]),
                    Filter::range(
                        "year",
                        Bounds {
                            gte: Some(2020.0),
                            lt: Some(2025.0),
                            ..Bounds::default()
                        },
                    ),
                ]),
            ]),
            &mut binds,
        );
        assert_eq!(
            sql,
            "((metadata -> $1) = $2::jsonb AND ((metadata -> $3) = ANY($4::text[]::jsonb[]) OR \
             ((CASE WHEN jsonb_typeof(metadata -> $5) = 'number' THEN (metadata ->> $5)::float8 END) >= $6::float8 AND \
             (CASE WHEN jsonb_typeof(metadata -> $5) = 'number' THEN (metadata ->> $5)::float8 END) < $7::float8)))"
        );
        assert_eq!(
            binds,
            [
                Bind::Text("lang".into()),
                Bind::Text("\"es\"".into()),
                Bind::Text("tag".into()),
                Bind::Texts(vec!["\"a\"".into(), "\"b\"".into()]),
                Bind::Text("year".into()),
                Bind::Float(2020.0),
                Bind::Float(2025.0),
            ]
        );
    }

    #[test]
    fn hostile_values_stay_in_parameters() {
        let mut binds = Vec::new();
        let sql = filter_sql(
            &Filter::Eq("x".into(), Scalar::Str("'; DROP TABLE t; --".into())),
            &mut binds,
        );
        assert!(!sql.contains("DROP"));
        assert_eq!(binds[1], Bind::Text("\"'; DROP TABLE t; --\"".into()));
    }

    #[test]
    fn select_uses_the_metric_operator() {
        let query = Query::new(vec![1.0, 0.5], 3);
        let (sql, binds) = select_sql("\"t\"", Metric::Dot, &query);
        assert!(sql.contains("embedding <#> $1::vector"));
        assert!(sql.ends_with("LIMIT $2"));
        assert_eq!(binds, [Bind::Text("[1,0.5]".into()), Bind::Int(3)]);
        assert!((score(Metric::Dot, -2.0) - 2.0).abs() < 1e-6);
        assert!((score(Metric::Cosine, 0.25) - 0.75).abs() < 1e-6);
    }

    #[test]
    fn undefined_tables_are_missing_collections() {
        assert!(matches!(
            vector_error(SqlError::Timeout),
            VectorError::Timeout
        ));
        assert!(matches!(
            vector_error(SqlError::Other("boom".into())),
            VectorError::Rejected
        ));
    }
}
