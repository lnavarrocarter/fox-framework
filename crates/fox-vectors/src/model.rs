//! Collections, records, queries, matches and the portable filter language.

use crate::VectorError;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Largest accepted vector dimension (pgvector's `vector` type limit).
pub const MAX_DIMENSION: usize = 16_000;
/// Most records accepted by one `upsert` call. Backends split it further
/// when their own request limits are lower.
pub const MAX_BATCH: usize = 1_000;
/// Most ids accepted by one `delete` call.
pub const MAX_DELETE: usize = 1_000;
/// Largest `top_k` of a query.
pub const MAX_TOP_K: usize = 1_000;
/// Largest serialized metadata of one record, in bytes (Pinecone's limit).
pub const MAX_METADATA_BYTES: usize = 40 * 1024;
/// Longest record id, in bytes.
pub const MAX_ID_BYTES: usize = 256;
/// Deepest filter nesting.
pub const MAX_FILTER_DEPTH: usize = 8;
/// Most nodes in one filter.
pub const MAX_FILTER_NODES: usize = 64;
/// Most values in one `In` filter.
pub const MAX_IN_VALUES: usize = 256;
/// Metadata keys with this prefix are reserved for the backends.
pub const RESERVED_PREFIX: &str = "_fox";

/// How similarity is measured in a collection.
///
/// [`Match::score`] follows the metric: cosine similarity in `[-1, 1]` and
/// dot product are "higher is closer"; Euclidean distance is "lower is
/// closer". Results are always ordered closest first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Metric {
    /// Cosine similarity. Zero vectors are rejected.
    Cosine,
    /// Dot (inner) product.
    Dot,
    /// Euclidean (L2) distance.
    Euclidean,
}

impl Metric {
    /// Stable lowercase name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cosine => "cosine",
            Self::Dot => "dot",
            Self::Euclidean => "euclidean",
        }
    }

    /// Whether a higher score means closer.
    pub fn higher_is_closer(self) -> bool {
        !matches!(self, Self::Euclidean)
    }

    /// The score of `candidate` against `query` under this metric.
    pub fn score(self, query: &[f32], candidate: &[f32]) -> f32 {
        match self {
            Self::Dot => dot(query, candidate),
            Self::Cosine => {
                let norms = norm(query) * norm(candidate);
                if norms == 0.0 {
                    0.0
                } else {
                    dot(query, candidate) / norms
                }
            }
            Self::Euclidean => query
                .iter()
                .zip(candidate)
                .map(|(a, b)| (a - b) * (a - b))
                .sum::<f32>()
                .sqrt(),
        }
    }

    /// Order two scores closest first.
    pub fn compare(self, a: f32, b: f32) -> std::cmp::Ordering {
        if self.higher_is_closer() {
            b.total_cmp(&a)
        } else {
            a.total_cmp(&b)
        }
    }
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}

fn norm(a: &[f32]) -> f32 {
    dot(a, a).sqrt()
}

/// A named collection of vectors with a fixed dimension and metric.
///
/// Names are 3–63 bytes of lowercase ASCII letters, digits, `_` or `-`,
/// starting with a letter and ending with a letter or digit, so the same name
/// is valid in every backend (as a table, collection or namespace).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Collection {
    name: String,
    dimension: usize,
    metric: Metric,
}

impl Collection {
    /// Validate and build a collection description.
    pub fn new(
        name: impl Into<String>,
        dimension: usize,
        metric: Metric,
    ) -> Result<Self, VectorError> {
        let name = name.into();
        let bytes = name.as_bytes();
        let valid = (3..=63).contains(&bytes.len())
            && bytes[0].is_ascii_lowercase()
            && bytes[bytes.len() - 1].is_ascii_alphanumeric()
            && bytes
                .iter()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'));
        if !valid {
            return Err(VectorError::invalid(
                "collection",
                "name must be 3-63 bytes of a-z, 0-9, '_' or '-', start with a letter and end with a letter or digit",
            ));
        }
        if dimension == 0 || dimension > MAX_DIMENSION {
            return Err(VectorError::invalid(
                "dimension",
                "must be between 1 and 16000",
            ));
        }
        Ok(Self {
            name,
            dimension,
            metric,
        })
    }

    /// The collection name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Number of components of every vector.
    pub fn dimension(&self) -> usize {
        self.dimension
    }

    /// The similarity metric.
    pub fn metric(&self) -> Metric {
        self.metric
    }

    /// Check one vector against this collection.
    pub fn check_vector(&self, vector: &[f32]) -> Result<(), VectorError> {
        if vector.len() != self.dimension {
            return Err(VectorError::invalid(
                "vector",
                "length does not match the collection dimension",
            ));
        }
        if !vector.iter().all(|v| v.is_finite()) {
            return Err(VectorError::invalid(
                "vector",
                "components must be finite numbers",
            ));
        }
        if self.metric == Metric::Cosine && vector.iter().all(|v| *v == 0.0) {
            return Err(VectorError::invalid(
                "vector",
                "cosine collections reject zero vectors",
            ));
        }
        Ok(())
    }

    /// Check an upsert batch: size, ids, vectors and metadata.
    pub fn check_records(&self, records: &[Record]) -> Result<(), VectorError> {
        if records.is_empty() || records.len() > MAX_BATCH {
            return Err(VectorError::invalid(
                "records",
                "batch must hold 1 to 1000 records",
            ));
        }
        for record in records {
            check_id(&record.id)?;
            self.check_vector(&record.vector)?;
            check_metadata(&record.metadata)?;
        }
        Ok(())
    }

    /// Check a delete batch.
    pub fn check_ids(&self, ids: &[String]) -> Result<(), VectorError> {
        if ids.is_empty() || ids.len() > MAX_DELETE {
            return Err(VectorError::invalid("ids", "batch must hold 1 to 1000 ids"));
        }
        ids.iter().try_for_each(|id| check_id(id))
    }

    /// Check a query: vector, `top_k` and filter.
    pub fn check_query(&self, query: &Query) -> Result<(), VectorError> {
        self.check_vector(&query.vector)?;
        if query.top_k == 0 || query.top_k > MAX_TOP_K {
            return Err(VectorError::invalid("top_k", "must be between 1 and 1000"));
        }
        if let Some(filter) = &query.filter {
            filter.validate()?;
        }
        Ok(())
    }
}

/// Check a record id: 1–256 bytes without control characters.
pub fn check_id(id: &str) -> Result<(), VectorError> {
    if id.is_empty() || id.len() > MAX_ID_BYTES || id.chars().any(char::is_control) {
        return Err(VectorError::invalid(
            "id",
            "must be 1-256 bytes without control characters",
        ));
    }
    Ok(())
}

/// Check a metadata field name: 1–64 bytes of ASCII letters, digits, `_`,
/// `-` or `.`, not starting with the reserved `_fox` prefix.
pub fn check_field(field: &str) -> Result<(), VectorError> {
    let valid = (1..=64).contains(&field.len())
        && field
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
        && !field.starts_with(RESERVED_PREFIX);
    if !valid {
        return Err(VectorError::invalid(
            "metadata",
            "field names must be 1-64 bytes of letters, digits, '_', '-' or '.' and must not start with '_fox'",
        ));
    }
    Ok(())
}

/// Check metadata: valid field names, values that are booleans, finite
/// numbers, strings or arrays of strings, and at most 40 KiB serialized.
pub fn check_metadata(metadata: &Map<String, Value>) -> Result<(), VectorError> {
    for (field, value) in metadata {
        check_field(field)?;
        let portable = match value {
            Value::Bool(_) | Value::String(_) => true,
            Value::Number(number) => number.as_f64().is_some_and(f64::is_finite),
            Value::Array(items) => items.iter().all(Value::is_string),
            Value::Null | Value::Object(_) => false,
        };
        if !portable {
            return Err(VectorError::invalid(
                "metadata",
                "values must be booleans, finite numbers, strings or arrays of strings",
            ));
        }
    }
    let bytes = serde_json::to_vec(metadata).map(|v| v.len()).unwrap_or(0);
    if bytes > MAX_METADATA_BYTES {
        return Err(VectorError::invalid(
            "metadata",
            "serialized metadata exceeds 40 KiB",
        ));
    }
    Ok(())
}

/// One vector to store.
#[derive(Clone, Debug, PartialEq)]
pub struct Record {
    /// Caller-chosen id, 1–256 bytes. Upserting an existing id replaces it.
    pub id: String,
    /// The vector; its length must equal the collection dimension.
    pub vector: Vec<f32>,
    /// Filterable metadata. See [`check_metadata`] for the portable subset.
    pub metadata: Map<String, Value>,
}

impl Record {
    /// A record without metadata.
    pub fn new(id: impl Into<String>, vector: Vec<f32>) -> Self {
        Self {
            id: id.into(),
            vector,
            metadata: Map::new(),
        }
    }

    /// Add one metadata field.
    pub fn with(mut self, field: impl Into<String>, value: impl Into<Value>) -> Self {
        self.metadata.insert(field.into(), value.into());
        self
    }
}

/// A nearest-neighbour query.
#[derive(Clone, Debug, PartialEq)]
pub struct Query {
    /// The query vector.
    pub vector: Vec<f32>,
    /// How many matches to return, 1–1000.
    pub top_k: usize,
    /// Only consider records whose metadata matches.
    pub filter: Option<Filter>,
}

impl Query {
    /// A query for the `top_k` nearest records.
    pub fn new(vector: Vec<f32>, top_k: usize) -> Self {
        Self {
            vector,
            top_k,
            filter: None,
        }
    }

    /// Restrict the query with a metadata filter.
    pub fn filter(mut self, filter: Filter) -> Self {
        self.filter = Some(filter);
        self
    }
}

/// A query result.
#[derive(Clone, Debug, PartialEq)]
pub struct Match {
    /// The record id.
    pub id: String,
    /// Similarity under the collection [`Metric`].
    pub score: f32,
    /// The stored metadata.
    pub metadata: Map<String, Value>,
}

/// A scalar compared by [`Filter::Eq`] and [`Filter::In`].
#[derive(Clone, Debug, PartialEq)]
pub enum Scalar {
    /// A boolean.
    Bool(bool),
    /// An integer.
    Int(i64),
    /// A finite floating-point number.
    Float(f64),
    /// A string.
    Str(String),
}

impl Scalar {
    /// The JSON form.
    pub fn to_json(&self) -> Value {
        match self {
            Self::Bool(value) => Value::Bool(*value),
            Self::Int(value) => Value::from(*value),
            Self::Float(value) => Value::from(*value),
            Self::Str(value) => Value::String(value.clone()),
        }
    }

    /// Whether `value` equals this scalar (numbers compare numerically).
    pub fn matches(&self, value: &Value) -> bool {
        match (self, value) {
            (Self::Bool(a), Value::Bool(b)) => a == b,
            (Self::Str(a), Value::String(b)) => a == b,
            (Self::Int(a), Value::Number(b)) => b.as_f64() == Some(*a as f64),
            (Self::Float(a), Value::Number(b)) => b.as_f64() == Some(*a),
            _ => false,
        }
    }
}

impl From<bool> for Scalar {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}
impl From<i64> for Scalar {
    fn from(value: i64) -> Self {
        Self::Int(value)
    }
}
impl From<i32> for Scalar {
    fn from(value: i32) -> Self {
        Self::Int(value.into())
    }
}
impl From<f64> for Scalar {
    fn from(value: f64) -> Self {
        Self::Float(value)
    }
}
impl From<&str> for Scalar {
    fn from(value: &str) -> Self {
        Self::Str(value.to_owned())
    }
}
impl From<String> for Scalar {
    fn from(value: String) -> Self {
        Self::Str(value)
    }
}

/// Bounds of a [`Filter::Range`]; at least one must be set.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Bounds {
    /// Exclusive lower bound.
    pub gt: Option<f64>,
    /// Inclusive lower bound.
    pub gte: Option<f64>,
    /// Exclusive upper bound.
    pub lt: Option<f64>,
    /// Inclusive upper bound.
    pub lte: Option<f64>,
}

impl Bounds {
    /// Whether `value` lies within every set bound.
    pub fn contains(&self, value: f64) -> bool {
        self.gt.is_none_or(|b| value > b)
            && self.gte.is_none_or(|b| value >= b)
            && self.lt.is_none_or(|b| value < b)
            && self.lte.is_none_or(|b| value <= b)
    }

    fn set(&self) -> impl Iterator<Item = (&'static str, f64)> + '_ {
        [
            ("gt", self.gt),
            ("gte", self.gte),
            ("lt", self.lt),
            ("lte", self.lte),
        ]
        .into_iter()
        .filter_map(|(name, bound)| bound.map(|bound| (name, bound)))
    }

    /// The set bounds as `(operator, value)` pairs: `gt`, `gte`, `lt`, `lte`.
    pub fn pairs(&self) -> Vec<(&'static str, f64)> {
        self.set().collect()
    }
}

/// A portable metadata filter. Every backend translates it to its own
/// filter language; the in-memory store evaluates it directly.
///
/// Comparisons apply to scalar metadata fields. A record without the field
/// never matches `Eq`, `In` or `Range`.
#[derive(Clone, Debug, PartialEq)]
pub enum Filter {
    /// The field equals the value.
    Eq(String, Scalar),
    /// The field equals one of 1–256 values.
    In(String, Vec<Scalar>),
    /// The numeric field lies within the bounds.
    Range(String, Bounds),
    /// Every sub-filter matches (at least one).
    And(Vec<Filter>),
    /// At least one sub-filter matches (at least one).
    Or(Vec<Filter>),
}

impl Filter {
    /// `field == value`.
    pub fn eq(field: impl Into<String>, value: impl Into<Scalar>) -> Self {
        Self::Eq(field.into(), value.into())
    }

    /// `field ∈ values`.
    pub fn is_in<V: Into<Scalar>>(
        field: impl Into<String>,
        values: impl IntoIterator<Item = V>,
    ) -> Self {
        Self::In(field.into(), values.into_iter().map(Into::into).collect())
    }

    /// `field >= min` (and optionally `field <= max`).
    pub fn between(field: impl Into<String>, min: Option<f64>, max: Option<f64>) -> Self {
        Self::Range(
            field.into(),
            Bounds {
                gte: min,
                lte: max,
                ..Bounds::default()
            },
        )
    }

    /// A range with explicit bounds.
    pub fn range(field: impl Into<String>, bounds: Bounds) -> Self {
        Self::Range(field.into(), bounds)
    }

    /// All of `filters`.
    pub fn and(filters: impl IntoIterator<Item = Filter>) -> Self {
        Self::And(filters.into_iter().collect())
    }

    /// Any of `filters`.
    pub fn or(filters: impl IntoIterator<Item = Filter>) -> Self {
        Self::Or(filters.into_iter().collect())
    }

    /// Check field names, sizes, depth (≤ 8) and node count (≤ 64).
    pub fn validate(&self) -> Result<(), VectorError> {
        let mut nodes = 0;
        self.check(1, &mut nodes)
    }

    fn check(&self, depth: usize, nodes: &mut usize) -> Result<(), VectorError> {
        *nodes += 1;
        if depth > MAX_FILTER_DEPTH {
            return Err(VectorError::invalid(
                "filter",
                "nested deeper than 8 levels",
            ));
        }
        if *nodes > MAX_FILTER_NODES {
            return Err(VectorError::invalid("filter", "has more than 64 nodes"));
        }
        match self {
            Self::Eq(field, value) => {
                check_field(field)?;
                check_scalar(value)
            }
            Self::In(field, values) => {
                check_field(field)?;
                if values.is_empty() || values.len() > MAX_IN_VALUES {
                    return Err(VectorError::invalid("filter", "In needs 1 to 256 values"));
                }
                values.iter().try_for_each(check_scalar)
            }
            Self::Range(field, bounds) => {
                check_field(field)?;
                let mut set = bounds.set().peekable();
                if set.peek().is_none() {
                    return Err(VectorError::invalid(
                        "filter",
                        "Range needs at least one bound",
                    ));
                }
                if set.any(|(_, bound)| !bound.is_finite()) {
                    return Err(VectorError::invalid(
                        "filter",
                        "Range bounds must be finite",
                    ));
                }
                Ok(())
            }
            Self::And(filters) | Self::Or(filters) => {
                if filters.is_empty() {
                    return Err(VectorError::invalid(
                        "filter",
                        "And/Or need at least one sub-filter",
                    ));
                }
                filters
                    .iter()
                    .try_for_each(|filter| filter.check(depth + 1, nodes))
            }
        }
    }

    /// Evaluate against a record's metadata (used by the in-memory store and
    /// by tests of backend translations).
    pub fn matches(&self, metadata: &Map<String, Value>) -> bool {
        match self {
            Self::Eq(field, value) => metadata.get(field).is_some_and(|v| value.matches(v)),
            Self::In(field, values) => metadata
                .get(field)
                .is_some_and(|v| values.iter().any(|value| value.matches(v))),
            Self::Range(field, bounds) => metadata
                .get(field)
                .and_then(Value::as_f64)
                .is_some_and(|v| bounds.contains(v)),
            Self::And(filters) => filters.iter().all(|filter| filter.matches(metadata)),
            Self::Or(filters) => filters.iter().any(|filter| filter.matches(metadata)),
        }
    }

    /// Translate to the MongoDB-style operator language shared by Chroma and
    /// Pinecone: `{"field": {"$eq": v}}`, `$in`, `$gt`/`$gte`/`$lt`/`$lte`,
    /// `$and`, `$or`. Ranges with two bounds become an `$and` of two
    /// conditions, and single-element `And`/`Or` are unwrapped, because
    /// Chroma requires `$and`/`$or` to hold at least two operands.
    pub fn to_operator_json(&self) -> Value {
        match self {
            Self::Eq(field, value) => {
                serde_json::json!({ field: { "$eq": value.to_json() } })
            }
            Self::In(field, values) => serde_json::json!({
                field: { "$in": values.iter().map(Scalar::to_json).collect::<Vec<_>>() }
            }),
            Self::Range(field, bounds) => {
                let mut conditions: Vec<Value> = bounds
                    .set()
                    .map(|(op, bound)| serde_json::json!({ field: { format!("${op}"): number(bound) } }))
                    .collect();
                if conditions.len() == 1 {
                    conditions.remove(0)
                } else {
                    serde_json::json!({ "$and": conditions })
                }
            }
            Self::And(filters) | Self::Or(filters) if filters.len() == 1 => {
                filters[0].to_operator_json()
            }
            Self::And(filters) => serde_json::json!({
                "$and": filters.iter().map(Filter::to_operator_json).collect::<Vec<_>>()
            }),
            Self::Or(filters) => serde_json::json!({
                "$or": filters.iter().map(Filter::to_operator_json).collect::<Vec<_>>()
            }),
        }
    }
}

/// An integral bound as a JSON integer, so stores with typed numeric
/// indexes (Chroma 1.x keeps ints and floats apart) compare it with integer
/// metadata; other bounds stay floats.
pub fn number(bound: f64) -> Value {
    const SAFE: f64 = 9_007_199_254_740_992.0; // 2^53
    if bound.fract() == 0.0 && bound.abs() <= SAFE {
        Value::from(bound as i64)
    } else {
        Value::from(bound)
    }
}

fn check_scalar(value: &Scalar) -> Result<(), VectorError> {
    match value {
        Scalar::Float(value) if !value.is_finite() => {
            Err(VectorError::invalid("filter", "numbers must be finite"))
        }
        Scalar::Str(value) if value.len() > 1024 => Err(VectorError::invalid(
            "filter",
            "strings must be at most 1024 bytes",
        )),
        _ => Ok(()),
    }
}
