# Bases documentales: MongoDB y DynamoDB

[Guía](index.md) | [English](../en/documents.md)

**Disponible** en los crates `fox-mongo` y `fox-dynamodb` ([#109](https://github.com/lnavarrocarter/fox-framework/issues/109)).
Ambos siguen el [contrato de adaptadores](adapters.md): configuración
explícita, [health checks](health.md), [políticas de resiliencia](resilience.md)
y las [convenciones de telemetría](telemetry.md).

## Modelo común

Los dos crates ofrecen un `Repository<T>` tipado para cualquier
`T: Serialize + DeserializeOwned`. Cada registro tiene un id de texto y una
versión que empieza en 1:

| Operación | Comportamiento | Reintentada por Fox |
| --- | --- | --- |
| `get(id)` | `Ok(None)` si no existe | Sí, ante errores transitorios |
| `insert(id, &data)` | Versión 1; `Conflict` si el id existe | No |
| `update(id, expected_version, &data)` | Reemplaza solo si la versión guardada coincide; si no, `NotFound` o `Conflict` | No |
| `delete(id, None)` | Incondicional; indica si se borró algo | Sí |
| `delete(id, Some(version))` | Solo si la versión coincide; `Conflict` si no | No |
| `list`/`find` (MongoDB), `scan` (DynamoDB) | Páginas acotadas con cursor `next` opaco | Sí |

Los errores son un enum tipado: `NotFound`, `Conflict`, `Throttled`,
`Timeout`, `Unavailable`, `Invalid`, `Serialization` y `Other`. Solo
`Throttled`, `Timeout` y `Unavailable` son transitorios. Los mensajes nunca
incluyen datos de registros, cadenas de conexión, credenciales ni ids de
petición.

Los límites son explícitos y se validan: ids (1 KiB en MongoDB, 2 KiB en
DynamoDB), tamaños de página (`default_page_size`, `max_page_size` hasta
1000), tamaño de registro (`max_document_bytes` hasta 16 MiB,
`max_item_bytes` hasta 400 KiB) y cada timeout en `(0, 300s]`.

## MongoDB (`fox-mongo`)

```rust,ignore
use fox_mongo::{ConnectionString, MongoConfig, MongoStore, PageRequest, bson::doc};

let store = MongoStore::connect(MongoConfig::new(
    ConnectionString::new("mongodb://127.0.0.1:27017"),
    "app",
)).await?;
let posts = store.repository::<Post>("posts")?;
let page = posts.find(doc! { "data.published": true }, PageRequest::default()).await?;
let app = app.health_check(store.health_check())?;
```

- Los documentos se guardan como `{ _id, version, data }`; los filtros usan
  `data.<campo>` y no pueden restringir `_id`, que pertenece a la
  paginación. Las páginas van ordenadas por `_id`.
- La cadena de conexión va en `ConnectionString` y se oculta en `Debug`. TLS
  solo con `rustls`; `mongodb+srv://` resuelve DNS al conectar.
- Los reintentos de lectura del driver están desactivados para que Fox sea la
  única capa de reintentos de lecturas. Las escrituras reintentables del driver
  siguen activas: el servidor las deduplica.
- El health check ejecuta `ping`. `close()` cierra el pool compartido para
  todos los clones, repositorios y health checks: las llamadas posteriores
  fallan con `Unavailable` y el check falla.

## DynamoDB (`fox-dynamodb`)

```rust,ignore
use fox_dynamodb::{DynamoConfig, DynamoStore, StaticCredentials};

let store = DynamoStore::new(DynamoConfig::new("eu-west-1", Some(StaticCredentials {
    access_key_id, secret_access_key, session_token: None,
})))?;
let posts = store.repository::<Post>("posts")?;
let app = app.health_check(posts.health_check())?;
```

- Las tablas necesitan una clave de partición de texto llamada
  `key_attribute` (`id` por defecto) y sin clave de ordenación. Los items son
  `{ id: S, version: N, data: M }`, convertidos con `serde_dynamo`.
- `DynamoStore::new` usa solo las credenciales, la región y el endpoint
  opcional de la configuración. La feature opcional `default-chain` añade
  `DynamoStore::from_default_chain`, que lee la cadena de proveedores por
  defecto de AWS (entorno, perfiles, metadatos de contenedor e instancia; los
  perfiles SSO no se compilan).
- Los reintentos propios del SDK están desactivados; las políticas de Fox
  reintentan las llamadas idempotentes. Las lecturas son fuertemente
  consistentes por defecto (`consistent_reads`).
- Los scans no tienen orden y una página puede venir vacía con `next` todavía
  presente: hay que seguir leyendo hasta que `next` sea `None`.
- El health check ejecuta `DescribeTable` y exige que la tabla esté `ACTIVE`.
  Renómbralo con `named()` al registrar varias tablas.
- Un `TransactionConflictException` (contención con una transacción
  concurrente) se informa como `Throttled`, así que las llamadas idempotentes
  lo reintentan; solo una condición fallida se convierte en `Conflict` o
  `NotFound`.
- `close()` se aplica a todos los clones, repositorios y health checks: las
  llamadas nuevas fallan con `Unavailable` y el check falla. El SDK no tiene
  tareas en segundo plano que detener.
- Huella: unos 160 crates con las features por defecto (el núcleo solo, unos
  84), todo el TLS con `rustls`; sin OpenSSL ni native-tls.

## Telemetría

Cada llamada corre en un span cliente `db.operation` con `otel.name` igual a
`<operación> <colección>`, `db.system` (`mongodb` o `dynamodb`),
`db.collection.name`, `db.operation.name` y `db.namespace` (base de datos de
MongoDB) o `cloud.region` (DynamoDB). Los fallos distintos de `NotFound` y
`Conflict` marcan `error.type` y `otel.status_code = ERROR`. Nunca se registran
contenidos, ids ni filtros.

## Pruebas

Los tests unitarios no usan red. Los de integración corren contra servicios
reales solo si se activan:

| Variable | Por defecto |
| --- | --- |
| `FOX_IT_MONGO=1`, `FOX_MONGO_URI` | `mongodb://127.0.0.1:27017` |
| `FOX_IT_DYNAMODB=1`, `FOX_DYNAMODB_ENDPOINT` | `http://localhost:8000` (DynamoDB Local) |

En CI corren en el job `documents` con los service containers `mongo:7` y
`amazon/dynamodb-local`.
