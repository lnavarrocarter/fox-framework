# Bases de datos SQL: PostgreSQL y MySQL/MariaDB

[Guía](index.md) | [English](../en/sql.md)

**Estado:** disponible en el crate `fox-sql`. Es H9-A, seguido en
[#107](https://github.com/lnavarrocarter/fox-framework/issues/107), y sigue el
[ADR de adaptadores](adapters.md).

`fox-sql` envuelve [`sqlx`](https://docs.rs/sqlx) con el contrato común de
adaptadores: configuración explícita y acotada, las políticas de
[resiliencia](resilience.md) del núcleo en cada llamada, spans de
[telemetría](telemetry.md), un [check de readiness](health.md) y errores
tipados que nunca llevan la URL de conexión.

## Drivers y features

| Feature | Driver | Notas |
| --- | --- | --- |
| `postgres` (por defecto) | `fox_sql::sqlx::Postgres` | PostgreSQL 12+ |
| `mysql` | `fox_sql::sqlx::MySql` | MySQL 8 y MariaDB 10.6+ |

Activa al menos uno; sin driver el crate no compila. Para usar solo
MySQL/MariaDB: `default-features = false, features = ["mysql"]`.

TLS usa solo `rustls`. El soporte RSA de `sqlx` no está activado (su
dependencia `rsa` tiene una advisory abierta), así que las cuentas de MySQL 8
con `caching_sha2_password` deben conectar por TLS (`?ssl-mode=required`).

Las consultas usan la API en tiempo de ejecución de `sqlx`: `sqlx::query`,
`query_as` con `#[derive(sqlx::FromRow)]` y `query_scalar`. No hacen falta las
macros comprobadas en compilación ni su `DATABASE_URL`. Usa el reexport
`fox_sql::sqlx` en vez de una dependencia aparte, para que las versiones
coincidan siempre.

## Configuración

`SqlConfig::new(url)` fija los valores por defecto siguientes; `validate()`
(que también corre al conectar) comprueba cada límite. No se lee nada del
entorno: carga la URL desde tu propia fuente de secretos.

| Campo | Por defecto | Límites |
| --- | --- | --- |
| URL | obligatoria | no vacía, hasta 4096 bytes; privada, `Debug` muestra `<redacted>` |
| `max_connections` | 10 | 1–1000 |
| `min_connections` | 0 | como mucho `max_connections` |
| `acquire_timeout` | 5 s | mayor que cero, hasta 5 min |
| `query_timeout` | 30 s | plazo del cliente por intento, hasta un día |
| `statement_timeout` | ninguno | plazo del servidor, al menos 1 ms, hasta un día |
| `migration_timeout` | ninguno | plazo del cliente para una ejecución completa de migraciones, hasta un día |
| `idle_timeout` | 10 min | hasta un día |
| `max_lifetime` | 30 min | hasta un día |
| `health_check_name` | nombre del driver | reglas de nombres de los health checks del núcleo |

`statement_timeout` se aplica a cada conexión nueva: `statement_timeout` en
PostgreSQL (en el paquete de arranque), `max_execution_time` en MySQL (solo
sentencias SELECT) y `max_statement_time` en MariaDB.

## Conectar y consultar

```rust
use fox_sql::{Database, SqlConfig, SqlError, sqlx, sqlx::Postgres};

#[derive(sqlx::FromRow)]
struct User { id: i64, email: String }

let db = Database::<Postgres>::connect(SqlConfig::new(url)).await?;

let user: Option<User> = db
    .run_idempotent("find_user", |pool| async move {
        sqlx::query_as("SELECT id, email FROM users WHERE id = $1")
            .bind(7_i64)
            .fetch_optional(&pool)
            .await
    })
    .await?;

let id: i64 = db
    .run("insert_user", |pool| async move {
        sqlx::query_scalar("INSERT INTO users (email) VALUES ($1) RETURNING id")
            .bind("ana@example.com")
            .fetch_one(&pool)
            .await
    })
    .await?;
```

- `Database::connect` abre el pool y comprueba una conexión;
  `Database::connect_lazy` lo crea sin conectar, así la aplicación puede
  arrancar y declararse no lista mientras la base de datos está caída.
- El primer argumento de cada llamada es un nombre de operación estático. Se
  convierte en `db.operation.name` del span y no debe contener SQL ni valores.
- `db.pool()` expone el pool de `sqlx` para las APIs que este crate no envuelve;
  las llamadas directas sobre él se saltan las políticas y los spans.

## Resiliencia

Cada llamada corre bajo una política `fox_framework::resilience::Resilience`
con el nombre del driver:

- **`run`** hace un intento acotado por `query_timeout`. Nunca reintenta: una
  escritura que agotó el plazo puede haberse aplicado igualmente.
- **`run_idempotent`** reintenta timeouts y errores transitorios (`Timeout`,
  `Contention`, `Unavailable`) con la política de reintentos por defecto: tres
  intentos con backoff exponencial y jitter desde 100 ms. Not found, conflictos
  y el resto de errores se devuelven al momento.
- **`transaction`** y `ping` hacen un intento.

Sustituye los valores por defecto con `db.with_resilience(policy)`, por
ejemplo para añadir un circuit breaker o un bulkhead compartido por todos los
clones del handle. Solo los fallos de infraestructura (`Timeout`,
`Contention`, `Unavailable`) cuentan para el circuit breaker; `NotFound`,
`Conflict`, `Invalid` y el resto de errores sobre la propia petición se
devuelven al llamador pero cuentan como llamadas completadas, así que una
racha de filas inexistentes nunca abre el circuito.

Las migraciones no usan estas políticas (ver [Migraciones](#migraciones)).

## Transacciones

```rust
db.transaction("transfer", |tx| {
    Box::pin(async move {
        sqlx::query("UPDATE accounts SET balance = balance - 10 WHERE id = 1")
            .execute(&mut **tx)
            .await?;
        sqlx::query("UPDATE accounts SET balance = balance + 10 WHERE id = 2")
            .execute(&mut **tx)
            .await?;
        Ok::<_, SqlError>(())
    })
})
.await?;
```

El cuerpo hace commit cuando devuelve `Ok` y rollback cuando devuelve `Err`,
cuando el intento agota el plazo o cuando se descarta el future. El tipo de
error es tuyo, siempre que implemente `From<SqlError>`; los errores que
devuelve el cuerpo no cuentan para el circuit breaker. Las transacciones nunca
se reintentan solas: ante `SqlError::Contention` (fallo de serialización o
deadlock) vuelve a llamar a `transaction` si el trabajo se puede repetir.

## Migraciones

Las migraciones nunca corren solas. Llama a una de:

- `db.migrate_dir("migrations")` lee archivos `<versión>_<descripción>.sql` en
  tiempo de ejecución (la estructura que crea `sqlx migrate add`).
- `db.migrate(&MIGRATOR)` ejecuta un `sqlx::migrate::Migrator`, por ejemplo uno
  embebido con `sqlx::migrate!` (para eso activa la feature `macros` de `sqlx`
  en tu crate).

Las versiones aplicadas quedan en `_sqlx_migrations`. Cada ejecución:

- hace un intento, fuera de las políticas de resiliencia;
- usa una conexión propia que se cierra al terminar, así que el lock de
  migraciones (`pg_advisory_lock`, `GET_LOCK`) se libera aunque falle una
  migración;
- ignora `query_timeout` y `statement_timeout`, porque cancelar DDL a medias
  puede dejar el esquema aplicado a medias. El único plazo es
  `migration_timeout` (ninguno por defecto). Cuando vence, el cliente suelta la
  conexión, pero el servidor puede terminar antes la sentencia en curso.

PostgreSQL aplica cada migración en una transacción, así que una migración
fallida no deja rastro: corrígela y vuelve a ejecutar. MySQL y MariaDB no
pueden deshacer DDL, así que la versión fallida queda marcada como sucia y la
siguiente ejecución falla con `SqlError::Migration` hasta que repares el
esquema y borres esa fila de `_sqlx_migrations`.

Ejecuta las migraciones desde un solo proceso (un paso de release o una
réplica). En MariaDB el lock de `sqlx` no hace nada (el `GET_LOCK` de MariaDB
rechaza la espera infinita que pide `sqlx`), así que las ejecuciones
concurrentes no se serializan.

## Errores

`SqlError` nunca contiene la URL de conexión: los errores de configuración del
driver se convierten en `SqlError::Invalid` con un mensaje fijo.

| Variante | Cuándo | `is_transient()` |
| --- | --- | --- |
| `NotFound` | `fetch_one` no encontró filas | no |
| `Conflict { constraint }` | violación de clave única o primaria; el nombre de la restricción en PostgreSQL | no |
| `Timeout` | plazo de adquisición del pool, `query_timeout` o el statement timeout del servidor | sí |
| `Contention { code }` | fallo de serialización, deadlock, espera de lock agotada | sí |
| `Unavailable { reason, .. }` | fallo de red o TLS, servidor apagándose, demasiadas conexiones, pool cerrado, circuito abierto, bulkhead lleno | sí |
| `Invalid { field, reason }` | configuración o argumento rechazado | no |
| `Migration(_)` | falló una migración | no |
| `Other(_)` | cualquier otro error de base de datos o de decodificación | no |

`kind()` devuelve un nombre estable y de baja cardinalidad para métricas.

## Salud y apagado

```rust
let app = FoxFactory::create(ServerConfig::default())?
    .health_check(db.health_check())?
    .health_endpoints(HealthConfig::default())?;
// … serve_until(shutdown) …
db.close().await;
```

El check ejecuta `SELECT 1` con su propio plazo (2 s por defecto;
`.with_timeout(…)`); `.optional()` informa los fallos como `degraded` en vez de
no listo. Solo el nombre del check llega a la respuesta de readiness; el error
se registra en el log. Llama a `close()` después del apagado ordenado del
servidor para cerrar todas las conexiones.

## Como plugin

Con la feature `plugin`, `fox_sql::plugin::SqlPlugin<D>` (`sql`) abre,
comprueba y cierra el pool como un [plugin](plugin-api.md#plugins-para-los-crates-de-integración),
y `fox_sql::plugin::migrate` aplica las migraciones antes de atender:

```rust,ignore
use fox_framework::plugins::Started;
use fox_sql::{PgDatabase, SqlConfig, plugin::{Migrations, SqlPlugin, SqlPluginConfig, migrate}, sqlx::Postgres};

let sql = SqlConfig::new(database_url);
// Espera hasta 30 s para conectar y luego migra sin plazo.
migrate::<Postgres>(&sql, &Migrations::Dir("migrations".into()), Duration::from_secs(30)).await?;
let app = FoxFactory::create(config)?
    .plugin(SqlPlugin::<Postgres>::new(SqlPluginConfig::new(sql))?)?
    .route(Method::GET, "/users/count", |request| async move {
        let db = request.service::<Started<PgDatabase>>()?.get()?.clone();
        let count: i64 = db
            .run_idempotent("count_users", |pool| async move {
                sqlx::query_scalar("SELECT COUNT(*) FROM users").fetch_one(&pool).await
            })
            .await
            .map_err(|_| HttpError::internal("database unavailable"))?;
        Ok(text(count.to_string()))
    })?;
```

`SqlPluginConfig` contiene el `SqlConfig`; `start_timeout` (30 s por defecto,
como mucho 10 min); `connect`: `Eager` (reintenta los fallos transitorios con
backoff hasta abrir una conexión) o `Lazy` (atiende con la base caída,
declarada no lista); y `readiness` (`Required`, `Optional` u `Off`).
`shutdown` cierra el pool dentro del plazo. El plugin siempre es `sql`: abre
tú una segunda base de datos.

El plugin nunca migra. Un arranque que supera su plazo se descarta, y una
migración descartada a medias puede dejar un esquema aplicado a medias (MySQL
y MariaDB no deshacen el DDL). `migrate` reintenta la conexión solo durante
su propia espera y luego corre hasta el final, acotada solo por
`migration_timeout` (ninguno por defecto). Llámala antes de `bind`, o como un
job único antes de arrancar la app (un servicio de Compose, un Job de
Kubernetes o hook de Helm, `ExecStartPre=`).

## Telemetría

Cada llamada corre dentro de un span con target `fox::db` (`fox_sql::TARGET`):

| Campo | Valor |
| --- | --- |
| Nombre del span | `db.operation`; `otel.name` es el nombre de la operación |
| `otel.kind` | `client` |
| `db.system` | `postgresql` o `mysql` |
| `db.operation.name` | el nombre estático de la operación |
| `error.type` | `SqlError::kind()` si falla; `rolled_back` cuando el cuerpo de una transacción devolvió `Err` |
| `otel.status_code` | `ERROR` si falla, salvo `not_found` |

No se registra texto SQL, valores enlazados, URL, host ni usuario. Los
reintentos y cambios del breaker aparecen como eventos `fox.resilience.*` del
núcleo dentro del span.

## Pruebas

Los tests unitarios y sin red corren en cualquier sitio. Los de integración
necesitan un servidor real y solo corren si se activan:

```sh
FOX_IT_POSTGRES=1 FOX_IT_POSTGRES_URL=postgres://postgres:fox@127.0.0.1:5432/fox \
  cargo test -p fox-sql --all-features --test postgres
FOX_IT_MYSQL=1 FOX_IT_MYSQL_URL=mysql://root:fox@127.0.0.1:3306/fox \
  cargo test -p fox-sql --all-features --test mysql
FOX_IT_POSTGRES=1 FOX_IT_POSTGRES_URL=postgres://postgres:fox@127.0.0.1:5432/fox \
  cargo test -p fox-sql --all-features --test plugin postgres
```

El CI los ejecuta en el job `sql` contra contenedores de servicio de
PostgreSQL 16, MariaDB 11 y MySQL 8.4 (por TLS).

## Todavía no incluido

- La feature `auth` sigue guardando identidades en SQLite; llevarla a
  PostgreSQL queda como trabajo posterior.
- No hay query builder ni ORM: la interfaz son las consultas de `sqlx`.
- No hay métricas de conexiones por ruta; el tamaño del pool se ve con `Debug`
  y `db.pool()`.
