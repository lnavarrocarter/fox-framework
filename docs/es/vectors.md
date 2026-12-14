# Almacenes vectoriales: pgvector, Qdrant, Chroma y Pinecone

[Guía](index.md) | [English](../en/vectors.md)

**Estado:** disponible en los crates `fox-vectors`, `fox-qdrant`,
`fox-chroma` y `fox-pinecone` y en la feature `pgvector` de `fox-sql`.
Seguimiento en [#112](https://github.com/lnavarrocarter/fox-framework/issues/112);
sigue el [ADR de adaptadores](adapters.md).

Todos los backends implementan un solo trait, `fox_vectors::VectorStore`, así
que una aplicación puede empezar con el almacén en memoria y pasar a un
servidor sin cambiar su código de recuperación:

| Backend | Crate | `db.system` | Una colección es | Probado contra |
| --- | --- | --- | --- | --- |
| En memoria (exacto) | `fox-vectors` | `memory` | un mapa | tests unitarios |
| pgvector | `fox-sql`, feature `pgvector` | `postgresql` | una tabla | `pgvector/pgvector:0.8.0-pg16` (también probado en 0.7.4 y 1.0.0) |
| Qdrant | `fox-qdrant` | `qdrant` | una colección | `qdrant/qdrant` |
| Chroma (1.x, API v2) | `fox-chroma` | `chroma` | una colección | `chromadb/chroma` |
| Pinecone | `fox-pinecone` | `pinecone` | un namespace de un índice | dobles HTTP |

## Colecciones, registros y consultas

Una `Collection` declara un nombre, una dimensión y una `Metric` (`Cosine`,
`Dot` o `Euclidean`). Los nombres tienen 3–63 bytes de `a-z`, `0-9`, `_` o
`-`, así el mismo nombre es válido como tabla, colección o namespace.

```rust
use fox_vectors::{Collection, Filter, MemoryStore, Metric, Query, Record, VectorStore};

let store = MemoryStore::new();
let docs = Collection::new("docs", 3, Metric::Cosine)?;
store.ensure_collection(&docs).await?;
store
    .upsert(&docs, &[
        Record::new("a", vec![1.0, 0.0, 0.0]).with("lang", "es").with("year", 2024),
        Record::new("b", vec![0.0, 1.0, 0.0]).with("lang", "en").with("year", 2021),
    ])
    .await?;
let found = store
    .query(&docs, &Query::new(vec![0.9, 0.1, 0.0], 5).filter(Filter::and([
        Filter::eq("lang", "es"),
        Filter::between("year", Some(2022.0), None),
    ])))
    .await?;
```

El trait tiene cinco operaciones: `ensure_collection` (crear o comprobar),
`upsert`, `delete`, `query` y `count`, además de `close`. Todas son
idempotentes —los upserts van por id—, así que cada backend reintenta los
fallos transitorios (timeouts, errores de conexión, HTTP 429 y 5xx) con su
política de reintentos.

`Match::score` sigue la métrica, del más cercano al más lejano: similitud
coseno, producto punto (mayor es más cercano) o distancia euclidiana (menor
es más cercano). Los backends convierten sus distancias nativas para que la
misma consulta dé puntuaciones comparables en todos los almacenes.

### Límites

Los argumentos se comprueban contra la colección **antes** de cualquier
petición, así un backend nunca recibe un vector del tamaño equivocado:

| Qué | Límite |
| --- | --- |
| Dimensión | 1–16000 (el índice HNSW de pgvector cubre hasta 2000) |
| Registros por `upsert`, ids por `delete` | 1–1000 (Qdrant y Chroma envían 256 por petición, Pinecone 100 y menos de 2 MB) |
| `top_k` | 1–1000 |
| Id de registro | 1–256 bytes, sin caracteres de control |
| Metadatos | booleanos, números finitos, strings o arrays de strings; máximo 40 KiB; nombres de campo de 1–64 bytes de letras, dígitos, `_`, `-`, `.`; el prefijo `_fox` está reservado |
| Filtro | máximo 8 niveles y 64 nodos; `In` con 1–256 valores |

Los vectores deben ser finitos; las colecciones coseno rechazan vectores
cero. Chroma solo guarda metadatos escalares, así que `fox-chroma` rechaza
arrays con `VectorError::Invalid`.

### Filtros portables

`Filter` tiene `Eq`, `In`, `Range` (`gt`, `gte`, `lt`, `lte`), `And` y `Or`.
Cada backend lo traduce, con tests unitarios para cada traducción:

| Backend | Traducción |
| --- | --- |
| pgvector | SQL sobre `jsonb`; nombres de campo y valores siempre como parámetros |
| Qdrant | condiciones `must` / `should` con `match.value`, `match.any` y `range` |
| Chroma, Pinecone | `$eq`, `$in`, `$gt`/`$gte`/`$lt`/`$lte`, `$and`, `$or` |

Un registro sin el campo nunca coincide. Los números se comparan
numéricamente (`2024` es igual a `2024.0`) en todos los backends: Qdrant
recibe la igualdad numérica como un rango cerrado, y los límites enteros de
un rango se envían como enteros JSON para los índices tipados de Chroma.

## Backends

### pgvector

```rust
use fox_sql::{PgDatabase, SqlConfig, pgvector::PgVectorStore};

let db = PgDatabase::connect(SqlConfig::new("postgres://app:secret@db/app")).await?;
let store = PgVectorStore::new(db).with_prefix("app_vectors_")?;
```

Cada colección es una tabla `<prefijo><nombre>` (`id text`, `embedding
vector(n)`, `metadata jsonb`) con un índice HNSW para la métrica. La métrica
se guarda en el comentario de la tabla, así un `ensure_collection` posterior
con otra métrica falla con `VectorError::Mismatch`. Cada sentencia pasa por
`Database::run_idempotent`, así aplican el pool, los timeouts, los
reintentos y los spans `fox::db` de [`fox-sql`](sql.md). `ensure_collection`
ejecuta `CREATE EXTENSION IF NOT EXISTS vector`; usa
`without_create_extension()` cuando una migración la instala. `close()`
detiene las operaciones vectoriales; cierra el pool con
`store.database().close().await`.

`ensure_collection` ejecuta su DDL en una transacción bajo un advisory lock
de PostgreSQL, así las llamadas concurrentes desde varios procesos no
compiten en `CREATE ... IF NOT EXISTS`. Cada consulta sube `hnsw.ef_search` a
`top_k` (un scan HNSW devuelve como máximo esa cantidad de candidatos) y, en
pgvector 0.8 o posterior, activa `hnsw.iterative_scan = strict_order` para que
las consultas filtradas sigan buscando hasta que `top_k` filas pasen el
filtro. Antes de 0.8 una consulta filtrada usa el `ef_search` máximo (1000) y
aún puede devolver menos de `top_k` filas en tablas grandes con filtros muy
selectivos.

pgvector vive en `fox-sql`, como decidió el ADR, porque es PostgreSQL:
reutiliza el pool, TLS, migraciones y el mapeo de errores en vez de abrir un
segundo pool de conexiones.

### Qdrant

```rust
use fox_qdrant::{QdrantConfig, QdrantStore};

let store = QdrantStore::new(QdrantConfig::new("http://127.0.0.1:6333"))?;
```

Los ids de punto de Qdrant deben ser enteros o UUID, así que cada id de
registro se convierte en un UUID determinista (desde su SHA-256) y el id
original se guarda en el campo reservado `_fox_id` del payload. Configura
`api_key` para Qdrant Cloud.

### Chroma

```rust
use fox_chroma::{ChromaConfig, ChromaStore};

let store = ChromaStore::new(ChromaConfig::new("http://127.0.0.1:8000"))?;
```

Usa la API REST v2 de Chroma 1.x con `default_tenant` y `default_database`
salvo que se configuren; `token` se envía como `x-chroma-token`. Los ids de
colección se cachean y se vuelven a buscar si una colección se recrea.
Chroma fusiona los metadatos en un upsert, así que `fox-chroma` primero lee
los metadatos guardados del lote y envía `null` para los campos que el nuevo
registro ya no tiene: un upsert reemplaza los metadatos, como en los demás
backends.

### Pinecone

```rust
use fox_pinecone::{PineconeConfig, PineconeStore};
use fox_vectors::Metric;

let config = PineconeConfig::new("https://docs-abc123.svc.aped-4627-b74a.pinecone.io", api_key, Metric::Cosine);
let store = PineconeStore::new(config)?;
```

Un `PineconeStore` habla con un índice a través de su host; cada colección es
un namespace de ese índice. Pinecone no informa la métrica en el data plane,
así que la configuración la declara y las colecciones con otra métrica
fallan con `Mismatch`. `require_tls` está activo por defecto. Los índices
serverless son eventualmente consistentes: una consulta justo después de un
upsert puede no verlo todavía.

## Contrato

| Requisito | Cómo |
| --- | --- |
| Configuración explícita | `QdrantConfig`, `ChromaConfig`, `PineconeConfig` y los builders de `PgVectorStore`, cada uno con `validate()`; no se lee nada del entorno y se ignoran los proxies HTTP del entorno |
| Secretos | las API keys y tokens son `Secret`: ocultos en `Debug`, enviados como cabeceras sensibles; se rechazan URLs con credenciales |
| TLS | solo rustls; `require_tls` rechaza URLs `http://` |
| Resiliencia | timeout por intento, reintentos con backoff para fallos transitorios, bulkhead (`HttpSettings`; pgvector usa la política de la base de datos) |
| Respuestas | los cuerpos mayores que `max_response_bytes` (64 MiB por defecto, por encima de la mayor respuesta válida de unos 41 MiB) fallan con `VectorError::TooLarge` |
| Trazas | un span `fox::vectors` por operación (`db.vector`) con `db.system`, `db.operation.name`, `db.collection.name`, `server.address` y `error.type`; nunca vectores, metadatos, ids ni claves |
| Errores | `VectorError` con mensajes fijos: `Invalid`, `NotFound`, `Mismatch`, `Rejected`, `Unauthorized`, `Throttled`, `Timeout`, `Unavailable`, `Decode`, `TooLarge`, `Closed` |
| Salud | `health_check()` en cada almacén: Qdrant `/readyz`, heartbeat de Chroma, `describe_index_stats` de Pinecone, pgvector comprueba la extensión |
| Cierre | `close()` hace que las llamadas posteriores fallen con `Closed`, en todos los clones |

## Embeddings y recuperación

`fox-vectors` define un trait `Embedder` pequeño (dimensión y `embed` de
hasta 256 textos) para que los almacenes no dependan de ningún proveedor de
modelos; los proveedores de
[#110](https://github.com/lnavarrocarter/fox-framework/issues/110) pueden
implementarlo. `HashingEmbedder` es un embedder determinista y sin
dependencias para tests y demos: no tiene conocimiento semántico.

`Retriever` combina un embedder, un almacén y una colección: `add` genera
embeddings y hace upsert de documentos (su texto queda en el campo de
metadatos `text`) y `retrieve` devuelve los más cercanos a una pregunta,
opcionalmente filtrados. El ejemplo `rag` arma un prompt con el contexto
recuperado:

```sh
cargo run -p fox-vectors --example rag -- "how do I retry failed requests?"
```

## Pruebas

`fox_vectors::conformance::run` es una sola suite de comportamiento para
todos los almacenes (upsert, reemplazo, conteo, orden, cada tipo de filtro,
comparación entero/decimal, reemplazo de metadatos, `top_k` mayor que 40 y
filtros selectivos sobre 120 registros, borrado, dimensión distinta). Corre contra `MemoryStore` en los tests
unitarios y contra servidores reales en los tests de integración, que solo
corren cuando se activan:

```sh
FOX_IT_PGVECTOR=1 FOX_IT_PGVECTOR_URL=postgres://postgres:fox@127.0.0.1:5432/fox cargo test -p fox-sql --all-features --test pgvector
FOX_IT_QDRANT=1 cargo test -p fox-qdrant --test integration
FOX_IT_CHROMA=1 cargo test -p fox-chroma --test integration
```

`FOX_IT_QDRANT_URL` y `FOX_IT_CHROMA_URL` reemplazan
`http://127.0.0.1:6333` y `http://127.0.0.1:8000`. CI los ejecuta en el job
`vectors` con contenedores de servicio fijados por versión. Pinecone no tiene
servidor local: `fox-pinecone` se prueba con dobles HTTP que comprueban el
troceo, las cabeceras, los filtros, los reintentos y el mapeo de errores.
